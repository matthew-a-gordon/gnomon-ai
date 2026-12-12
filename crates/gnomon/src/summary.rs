//! Summaries and Communities (ADR-0014, ADR-0015, `0003_reads_and_writes.sql`).
//!
//! The Pipeline writes a [`Summary`] of a Node and a [`Community`] of Nodes
//! with its Summary, each with Citations to the Episodes it was derived from.
//! The Store holds the Pipeline's text and makes no model call.
//!
//! Each belongs to one Scope and cites only Episodes of that Scope. A Summary
//! may describe a Node of another Scope the writer sees, so a Node cited from
//! two Scopes has one Summary in each. A Community holds only Nodes of its own
//! Scope. Each row carries a Recorded time and the valid-at instant it was
//! written for, `as_of_valid`. Regenerating one closes the old row and adds a
//! new one, so a read at an earlier known-at instant still finds the old row
//! (ADR-0015). Erasure removes every row, closed or open, that cites an erased
//! Episode, and every Summary of an erased Node and Community that holds one
//! (ADR-0003).

use jiff::Timestamp;

use crate::{EpisodeId, NodeId, Scope};

/// The ID of a Summary row, a UUID v7.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: built from a UUID the caller holds"
)]
pub struct SummaryId(pub uuid::Uuid);

/// The ID of a Community row, a UUID v7. Regenerating a Community adds a row
/// with a new one. [`LastingCommunityId`] is the ID that stays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: built from a UUID the caller holds"
)]
pub struct CommunityId(pub uuid::Uuid);

/// The ID that lasts across the rows of one Community (ADR-0022). A new
/// Community's is the ID of its first row. A row that replaces another and
/// passes the ID on keeps it. Only the Store assigns one.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: built from a UUID the caller holds"
)]
pub struct LastingCommunityId(pub uuid::Uuid);

/// A Citation of a Summary or Community: an Episode of its Scope it was
/// derived from, optionally naming a property and a place in the Episode.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it in a new Summary, and a Summary returns it"
)]
pub struct DerivedCitation {
    /// The Episode cited.
    pub episode: EpisodeId,
    /// The property named, if any.
    pub property: Option<String>,
    /// Where in the Episode, if named.
    pub place: Option<String>,
}

impl DerivedCitation {
    /// A Citation of `episode` that names no property and no place.
    pub fn of(episode: EpisodeId) -> DerivedCitation {
        DerivedCitation {
            episode,
            property: None,
            place: None,
        }
    }
}

/// A Summary to write: prose describing one Node, in one of the writer's
/// Scopes, citing at least one Episode of that Scope.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it to pass to a call"
)]
pub struct NewSummary {
    /// The Scope to write it in.
    pub scope: Scope,
    /// The Node it describes.
    pub node: NodeId,
    /// The prose.
    pub content: String,
    /// The valid-at instant the Pipeline wrote it for.
    pub as_of_valid: Timestamp,
    /// The Episodes of the Scope it was derived from, at least one.
    pub citations: Vec<DerivedCitation>,
}

/// A Summary as the Store holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Summary {
    /// The ID of this row.
    pub id: SummaryId,
    /// The Summary's Scope.
    pub scope: Scope,
    /// The Node it describes.
    pub node: NodeId,
    /// The prose.
    pub content: String,
    /// The valid-at instant it was written for.
    pub as_of_valid: Timestamp,
    /// When gnomon began to hold it.
    pub recorded_from: Timestamp,
    /// When a regeneration closed it, or `None` while it is current.
    pub recorded_to: Option<Timestamp>,
    /// In order of Episode ID, then property and place.
    pub citations: Vec<DerivedCitation>,
}

/// A Community to write: Nodes of one of the writer's Scopes with a
/// generated Summary of the group, citing at least one Episode of that Scope.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it to pass to a call"
)]
pub struct NewCommunity {
    /// The Scope to write it in.
    pub scope: Scope,
    /// The current Communities of the Scope this one regenerates, which the
    /// write closes.
    pub replaces: Vec<CommunityId>,
    /// The one of `replaces`, if any, whose lasting ID the new row keeps.
    /// With `None` the Store gives the new row a lasting ID of its own. A
    /// caller cannot choose one.
    pub inherits: Option<CommunityId>,
    /// At least one Node, each in `scope`.
    pub members: Vec<NodeId>,
    /// The generated Summary of the group.
    pub content: String,
    /// The valid-at instant the Pipeline wrote it for.
    pub as_of_valid: Timestamp,
    /// The Episodes of the Scope it was derived from, at least one.
    pub citations: Vec<DerivedCitation>,
}

/// A Community as the Store holds it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Community {
    /// The ID of this row.
    pub id: CommunityId,
    /// The ID that lasts across the rows of this Community.
    pub lasting_id: LastingCommunityId,
    /// The Community's Scope.
    pub scope: Scope,
    /// In order of Node ID.
    pub members: Vec<NodeId>,
    /// The generated Summary of the group.
    pub content: String,
    /// The valid-at instant it was written for.
    pub as_of_valid: Timestamp,
    /// When gnomon began to hold this row.
    pub recorded_from: Timestamp,
    /// When the row was closed, or `None` while it is current.
    pub recorded_to: Option<Timestamp>,
    /// In order of Episode ID, then property and place.
    pub citations: Vec<DerivedCitation>,
}
