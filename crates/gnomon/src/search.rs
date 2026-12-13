//! Search (ADR-0010).
//!
//! [`Caller::search`](crate::Caller::search) is the one Search call a
//! consumer runs. It fuses the vector, full-text and neighbourhood branches
//! over Versions, Summaries and Communities by reciprocal rank fusion, then
//! reorders the fused candidates by two graph signals, mentions and
//! connectedness, counted over the rows the caller can see. A signal never
//! adds a candidate. Each result reports where each branch and signal ranked
//! it.
//!
//! The full-text branch ranks by BM25 the rows whose searchable text holds a
//! word of the query text. The text is what each Kind marks as searchable:
//! the properties a Kind names, a Node's name and Aliases, and an Edge
//! Version's Sentence once the Pipeline has stored one (ADR-0013). A
//! Summary's or a Community's is its own text.
//!
//! The full-text branch bounds the work it spends on common words (#87). It
//! scores the rarest query words first, and skips the texts that hold only
//! commoner words when they cannot reach the results, which leaves BM25's
//! ranking unchanged. When a query would still read too many rows, each word
//! in more than a tenth of the texts the caller may read is left out of
//! scoring, or every word but the rarest when all of them are. So a common
//! word may be left out of scoring and change the ranking, and a result does
//! not say when that happened. A query of one word is always scored.
//! `0004_search.sql` gives the limits and ADR-0010 their measurements.
//!
//! The vector branch finds the rows whose stored embeddings are nearest a
//! query embedding, by cosine distance at full precision. The Pipeline stores
//! each embedding after the write commits, with
//! [`Caller::store_embedding`](crate::Caller::store_embedding).
//!
//! `0004_search.sql` says how both stay exact over the rows the caller can
//! see.

use crate::{AsOf, CommunityId, EdgeId, LastingCommunityId, NodeId, Scope, SummaryId, VersionId};

/// What a Version is a Version of: a Node or an Edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum Versioned {
    /// A Node.
    Node(NodeId),
    /// An Edge.
    Edge(EdgeId),
}

/// What a Search result is: a Version, a Summary or a Community.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum SearchHit {
    /// A Version of a Node or an Edge.
    Version {
        /// The Version's ID.
        version: VersionId,
        /// The Node or Edge it is a Version of.
        of: Versioned,
    },
    /// A Summary, and the Node it describes.
    Summary {
        /// The Summary's ID.
        summary: SummaryId,
        /// The Node it describes.
        node: NodeId,
    },
    /// A Community row.
    Community(CommunityId),
}

/// The weights reciprocal rank fusion gives each ranked list of a Search:
/// each list that ranks a result at `r` adds `weight / (60 + r)` to its
/// score. A branch weighted 0 adds no result, though the vector and
/// full-text branches still give the neighbourhood its seeds when the
/// request names none. A signal weighted 0 adds nothing to a score, and its
/// count is still reported.
#[derive(Debug, Clone, Copy, PartialEq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it to pass to a call"
)]
pub struct SearchWeights {
    /// The weight of the vector branch.
    pub vector: f64,
    /// The weight of the full-text branch.
    pub full_text: f64,
    /// The weight of the neighbourhood branch.
    pub neighbourhood: f64,
    /// The graph signal that counts the Episodes citing a result. For a
    /// Node or Edge Version it counts the Citations of every Version of that
    /// Node or Edge valid at the valid-at instant, not only the result's own.
    pub mentions: f64,
    /// The graph signal that counts the Edges joining the Nodes a result is
    /// about. For an Edge Version it leaves out the result's own Edge.
    pub connectedness: f64,
}

impl Default for SearchWeights {
    /// 1 for each branch, and 0.5 for each graph signal, which leaves the
    /// signals on at a lower weight.
    fn default() -> SearchWeights {
        SearchWeights {
            vector: 1.0,
            full_text: 1.0,
            neighbourhood: 1.0,
            mentions: 0.5,
            connectedness: 0.5,
        }
    }
}

/// What one Search matches (ADR-0010): text, an embedding, or both, As-of a
/// valid-at and a known-at instant.
#[derive(Debug, Clone, PartialEq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it to pass to a call"
)]
pub struct SearchRequest<'a> {
    /// Searched by full text. Empty text matches nothing. A common word may
    /// be left out of scoring (see [`Caller::search`](crate::Caller::search)).
    pub text: &'a str,
    /// Searched by vector. `None` runs no vector branch.
    pub embedding: Option<&'a [f32]>,
    /// The instants to search As-of.
    pub as_of: AsOf,
    /// The Nodes the neighbourhood branch expands from. Empty takes the ten
    /// Nodes the vector and full-text branches rank best together.
    pub seeds: &'a [NodeId],
    /// How far the neighbourhood branch expands: 1 or 2.
    pub depth: i32,
    /// The weights of the ranked lists.
    pub weights: SearchWeights,
}

impl<'a> SearchRequest<'a> {
    /// A Search by text alone at `as_of`, with seeds from the top Node hits,
    /// depth 1 and the default weights.
    pub fn text(text: &'a str, as_of: AsOf) -> SearchRequest<'a> {
        SearchRequest {
            text,
            embedding: None,
            as_of,
            seeds: &[],
            depth: 1,
            weights: SearchWeights::default(),
        }
    }

    /// The same Search, also by `embedding`.
    pub fn with_embedding(self, embedding: &'a [f32]) -> SearchRequest<'a> {
        SearchRequest {
            embedding: Some(embedding),
            ..self
        }
    }

    /// The same Search, expanding the neighbourhood from `seeds`.
    pub fn seeds(self, seeds: &'a [NodeId]) -> SearchRequest<'a> {
        SearchRequest { seeds, ..self }
    }

    /// The same Search, expanding the neighbourhood to `depth`.
    pub fn depth(self, depth: i32) -> SearchRequest<'a> {
        SearchRequest { depth, ..self }
    }

    /// The same Search, with these weights.
    pub fn weights(self, weights: SearchWeights) -> SearchRequest<'a> {
        SearchRequest { weights, ..self }
    }
}

/// Where a branch ranked a result.
#[derive(Debug, Clone, Copy, PartialEq)]
#[non_exhaustive]
pub struct BranchRank<T> {
    /// The branch's own measure: a cosine distance, a BM25 score, or a depth.
    pub value: T,
    /// The result's place in the branch's list, from 1.
    pub rank: i64,
}

/// What a graph signal counted for a result.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct SignalRank {
    /// The Episodes or Edges it counted, among the rows the caller sees at
    /// the As-of instants. Mentions count the Episodes citing every Version
    /// of a Node or an Edge valid at the valid-at instant, not only the
    /// result's own. Connectedness leaves out an Edge Version's own Edge.
    pub count: i64,
    /// The result's place in the signal's list, from 1, with equal counts
    /// sharing a place, or `None` when the count is 0.
    pub rank: Option<i64>,
}

/// One result of a Search.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct SearchResult {
    /// What the result is.
    pub hit: SearchHit,
    /// For a Community, the ID that lasts across its rows, which `hit` does
    /// not hold (ADR-0022). `None` for any other result.
    pub lasting_community: Option<LastingCommunityId>,
    /// The result's Scope.
    pub scope: Scope,
    /// The reciprocal rank fusion score, with k = 60 and the query's weights.
    pub score: f64,
    /// Its place in the fused list, from 1, by score and then by ID.
    pub rank: i64,
    /// The cosine distance and rank the vector branch gave it, if it found
    /// it.
    pub vector: Option<BranchRank<f64>>,
    /// The BM25 score and rank the full-text branch gave it.
    pub full_text: Option<BranchRank<f64>>,
    /// The depth, 1 or 2, at which the neighbourhood branch reached it, and
    /// its rank.
    pub neighbourhood: Option<BranchRank<i32>>,
    /// What the mentions signal counted.
    pub mentions: SignalRank,
    /// What the connectedness signal counted.
    pub connectedness: SignalRank,
}
