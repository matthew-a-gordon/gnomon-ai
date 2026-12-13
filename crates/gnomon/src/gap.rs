//! The gaps `maintain` repairs (`0004_search.sql`).
//!
//! For one Scope, the Store lists what the Pipeline has still to write: the
//! Edge Versions without a Sentence, the texts without an embedding, and the
//! Nodes and Communities without a current Summary. A Sentence is held per
//! Edge Version, so a Refinement or an Erasure that recomputes an Edge
//! Version leaves that Version with no Sentence, and it is listed again. A
//! text whose embedding the Scope already has is attached to it when the
//! text is written, so a repeated text is not a gap.
//!
//! The listing is paged by key. Its order is fixed: by kind, in the order of
//! the variants of [`Gap`], then by ID, or by text hash for a missing
//! embedding. A [`GapCursor`], the page token, is the key of the last gap of
//! a page, and the next page starts after it. A gap's key never changes
//! while it is listed, so a gap that is there on every call is listed
//! exactly once however the set changes between pages.

use uuid::Uuid;

use jiff::Timestamp;

use crate::{CommunityId, EdgeId, NodeId, VersionId};

/// One thing `maintain` repairs in a Scope.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Gap {
    /// An Edge Version, open or closed, with no Sentence.
    Sentence {
        /// The Edge Version's ID.
        version: VersionId,
        /// The Edge's ID.
        edge: EdgeId,
    },
    /// A text of the Scope with no embedding, listed once however many rows
    /// have it: the text of a Node Version, the Sentence of an Edge Version,
    /// the text of a Summary or a Community, each open or closed, or a
    /// current name or Alias of a Node. The Pipeline embeds `text` and stores
    /// the vector with `text_hash`, through
    /// [`Caller::store_embedding`](crate::Caller::store_embedding).
    ///
    /// A Node Version's text is the string and number values of the
    /// properties its Kind marks as searchable, in mark order, one on each
    /// line, those inside lists and objects among them.
    Embedding {
        /// SHA-256 of the UTF-8 bytes of `text`, in hex.
        text_hash: String,
        /// The text to embed.
        text: String,
    },
    /// A Node of the Scope with a current Version and no current Summary
    /// in the Scope.
    Summary {
        /// The Node's ID.
        node: NodeId,
    },
    /// A closed Community that lost its replacement: an Erasure removed
    /// every Community written when it closed, and no current Community
    /// holds any of its Nodes. The Pipeline writes a Community of them
    /// again.
    Community {
        /// The closed Community's ID.
        community: CommunityId,
    },
}

impl Gap {
    /// The page token that starts a page after this gap.
    pub fn cursor(&self) -> GapCursor {
        GapCursor(match self {
            Gap::Sentence { version, .. } => Key::Id("sentence", version.0),
            Gap::Embedding { text_hash, .. } => Key::Text(text_hash.clone()),
            Gap::Summary { node } => Key::Id("summary", node.0),
            Gap::Community { community } => Key::Id("community", community.0),
        })
    }
}

/// The name of one gap, with no more than it takes to find it again: what a
/// failure record is keyed by (#39).
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum GapKey {
    /// The Edge Version that has no Sentence.
    Sentence(VersionId),
    /// The hash of the text that has no embedding.
    Embedding(String),
    /// The Node that has no current Summary.
    Summary(NodeId),
    /// The closed Community that lost its replacement.
    Community(CommunityId),
}

impl Gap {
    /// The key a failure record of this gap is stored under.
    pub fn key(&self) -> GapKey {
        match self {
            Gap::Sentence { version, .. } => GapKey::Sentence(*version),
            Gap::Embedding { text_hash, .. } => GapKey::Embedding(text_hash.clone()),
            Gap::Summary { node } => GapKey::Summary(*node),
            Gap::Community { community } => GapKey::Community(*community),
        }
    }
}

/// A gap whose last attempt failed for a reason a retry cannot change, such
/// as a refusal by the model. The gap listing skips it until the record is
/// reset (#39). It holds the name of the error and no text.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct GapFailure {
    /// The gap.
    pub key: GapKey,
    /// A stable name such as `model.refused`.
    pub error_code: String,
    /// When the failure was recorded.
    pub recorded_at: Timestamp,
}

/// The page token of the gap listing: the key of a gap, after which the
/// next page starts. It is the hash of the text for a missing embedding, and
/// the kind and ID for every other gap.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct GapCursor(Key);

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
enum Key {
    Id(&'static str, Uuid),
    Text(String),
}

impl GapCursor {
    /// The gap's kind, as `gnomon.list_gaps` names it.
    pub(crate) fn kind(&self) -> &'static str {
        match &self.0 {
            Key::Id(kind, _) => kind,
            Key::Text(_) => "embedding",
        }
    }

    pub(crate) fn id(&self) -> Option<Uuid> {
        match &self.0 {
            Key::Id(_, id) => Some(*id),
            Key::Text(_) => None,
        }
    }

    pub(crate) fn text_hash(&self) -> Option<&str> {
        match &self.0 {
            Key::Id(..) => None,
            Key::Text(hash) => Some(hash),
        }
    }
}

/// One page of the gap listing.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct GapPage {
    /// The page's gaps, in the listing's order.
    pub gaps: Vec<Gap>,
    /// The token of the next page, when this page is full. A full last page
    /// has one too, and the page after it is empty.
    pub next: Option<GapCursor>,
}
