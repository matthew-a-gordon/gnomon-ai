//! The Store operations the surfaces share (#55): traversal, Search,
//! Citations, the Episodes behind a Node, Retract Episode, the four
//! Erasures, Kind registration, the Kind read and the Kind schemas. The As-of read of a Node,
//! an Edge or an Episode is [`get_as_of`](super::get_as_of).
//!
//! # Pages
//!
//! A list call (traversal, Citations, the Episodes behind a Node) returns
//! at most `limit` items and a `next_cursor`, which is `null` on the last
//! page. A later page passes it back as `cursor`. The cursor is opaque: it
//! holds the place in the list and, for a traversal, the As-of instants of
//! the first page, so every page of a traversal reads at the same instants
//! even when the first left `valid_at` out. A traversal that leaves
//! `known_at` out reads the current belief on each page, so a write between
//! two pages can move an item across the page boundary. Name `known_at` to
//! page over a fixed belief. The pages are fixed only once every
//! transaction that started at or before that `known_at` has ended, because
//! a write's rows take the start of its transaction as their Recorded time
//! but other transactions see them only at commit. An Erasure can still
//! change them then. A caller that needs the same pages every time picks a
//! `known_at` older than its longest write transaction (ADR-0007).
//!
//! `limit` defaults to [`DEFAULT_PAGE_SIZE`]. A larger one than
//! [`MAX_PAGE_SIZE`] gets a page of that size, and 0 is `invalid_request`.
//! Search returns one ranked list with no cursor, and its `limit` has the
//! same maximum.
//!
//! # Grants
//!
//! Kind registration and the Erasures are definer functions that the
//! migrations grant to no caller role (ADR-0009). These calls succeed only
//! when the deployment has granted EXECUTE on them to the caller's role, and
//! fail with `forbidden` otherwise. Nothing here checks a grant: the
//! database refuses the call.

use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};
use uuid::Uuid;

use super::{ApiError, parse_time};
use crate::{
    AsOf, Bound, BranchRank, Caller, Direction, EdgeId, EdgeVersion, EpisodeId, Kind, KindOf,
    MergeRule, NewKind, NodeId, NodeVersion, Precision, Scope, SearchHit, SearchWeights,
    SignalRank, TenantId, Traversal, ValidTime, VersionId, Versioned,
};

/// The operation name of [`TraverseRequest`].
pub const TRAVERSE: &str = "traverse";
/// The operation name of [`SearchRequest`].
pub const SEARCH: &str = "search";
/// The operation name of [`CitationsRequest`].
pub const CITATIONS: &str = "citations";
/// The operation name of [`ListNodeEpisodesRequest`].
pub const LIST_NODE_EPISODES: &str = "list_node_episodes";
/// The operation name of [`RetractEpisodeRequest`].
pub const RETRACT_EPISODE: &str = "retract_episode";
/// The operation name of [`EraseEpisodeRequest`].
pub const ERASE_EPISODE: &str = "erase_episode";
/// The operation name of [`EraseNodeRequest`].
pub const ERASE_NODE: &str = "erase_node";
/// The operation name of [`EraseEdgeRequest`].
pub const ERASE_EDGE: &str = "erase_edge";
/// The operation name of [`EraseScopeRequest`].
pub const ERASE_SCOPE: &str = "erase_scope";
/// The operation name of [`RegisterKindRequest`].
pub const REGISTER_KIND: &str = "register_kind";
/// The operation name of [`ReadKindRequest`].
pub const READ_KIND: &str = "read_kind";
/// The operation name of [`KindSchemasRequest`].
pub const KIND_SCHEMAS: &str = "kind_schemas";

/// The page size of a list call that names no `limit`.
pub const DEFAULT_PAGE_SIZE: u32 = 50;

/// The largest page a list call returns, and the most results a Search
/// returns. 200 keeps one page of Versions, each with its values, to a
/// response of a few hundred kilobytes.
pub const MAX_PAGE_SIZE: u32 = 200;

/// The number of results of a Search that names no `limit`.
pub const DEFAULT_SEARCH_LIMIT: u32 = 10;

// ---------------------------------------------------------------------------
// Views

/// A bound's precision. `unknown` is a bound the source did not state, and
/// has no `at`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum PrecisionView {
    /// The source did not state the bound.
    Unknown,
    /// The source names a year.
    Year,
    /// The source names a month.
    Month,
    /// The source names a day.
    Day,
    /// The bound is an instant.
    Instant,
}

/// One bound of a Valid time (ADR-0008).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct BoundView {
    /// The bound's instant, the start of its period, as an RFC 3339 time.
    /// `null` for an unknown bound.
    #[schemars(extend("format" = "date-time"))]
    pub at: Option<String>,
    /// How exactly the source states the bound.
    pub precision: PrecisionView,
}

/// When a Version was true in the world, half-open: `[from, to)`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct ValidTimeView {
    /// The start, which the interval includes.
    pub from: BoundView,
    /// The end, which the interval leaves out.
    pub to: BoundView,
}

/// The rule that chose a Version's values (ADR-0007).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum MergeRuleView {
    /// The latest Reference time wins, then the latest Recorded time.
    Recency,
    /// The highest Authority wins, then the latest Reference time, then the
    /// latest Recorded time.
    Ranked,
}

/// A Node's Version As-of the read's instants.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct NodeVersionView {
    /// The Version's ID.
    pub id: Uuid,
    /// The Node's ID.
    pub node: Uuid,
    /// The Version's Scope.
    pub scope: String,
    /// The Node's Kind.
    pub kind: String,
    /// `{property: value}`, with no nulls.
    pub values: Map<String, Value>,
    /// When the Version was true in the world.
    pub valid_time: ValidTimeView,
    /// When gnomon began to hold this Version as its belief.
    #[schemars(extend("format" = "date-time"))]
    pub recorded_from: String,
    /// When it stopped, or `null` while it is current.
    #[schemars(extend("format" = "date-time"))]
    pub recorded_to: Option<String>,
    /// Whether the read's valid-at instant falls inside an imprecise start
    /// bound.
    pub uncertain: bool,
    /// The rule that chose the values.
    pub merge_rule: MergeRuleView,
}

/// An Edge's Version As-of the read's instants.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct EdgeVersionView {
    /// The Version's ID.
    pub id: Uuid,
    /// The Edge's ID.
    pub edge: Uuid,
    /// The Version's Scope.
    pub scope: String,
    /// The Edge's Kind.
    pub kind: String,
    /// The source Node's ID.
    pub source: Uuid,
    /// The target Node's ID.
    pub target: Uuid,
    /// `{property: value}` of the Edge Kind's properties, with no nulls. It may
    /// be empty.
    pub values: Map<String, Value>,
    /// When the Version was true in the world.
    pub valid_time: ValidTimeView,
    /// When gnomon began to hold this Version as its belief.
    #[schemars(extend("format" = "date-time"))]
    pub recorded_from: String,
    /// When it stopped, or `null` while it is current.
    #[schemars(extend("format" = "date-time"))]
    pub recorded_to: Option<String>,
    /// Whether the read's valid-at instant falls inside an imprecise start
    /// bound.
    pub uncertain: bool,
    /// The rule that chose the values.
    pub merge_rule: MergeRuleView,
    /// What the Version says in plain language, or `null` until the
    /// Pipeline stores it (ADR-0013).
    pub sentence: Option<String>,
}

fn time(t: Timestamp) -> String {
    t.to_string()
}

fn bound_view(b: Bound) -> BoundView {
    let precision = |p: Precision| match p {
        Precision::Year => PrecisionView::Year,
        Precision::Month => PrecisionView::Month,
        Precision::Day => PrecisionView::Day,
        Precision::Instant => PrecisionView::Instant,
    };
    match b {
        Bound::Unknown => BoundView {
            at: None,
            precision: PrecisionView::Unknown,
        },
        Bound::At(t) => BoundView {
            at: Some(time(t)),
            precision: PrecisionView::Instant,
        },
        Bound::Period { at, precision: p } => BoundView {
            at: Some(time(at)),
            precision: precision(p),
        },
    }
}

fn valid_time_view(v: ValidTime) -> ValidTimeView {
    ValidTimeView {
        from: bound_view(v.from),
        to: bound_view(v.to),
    }
}

fn merge_rule_view(r: MergeRule) -> MergeRuleView {
    match r {
        MergeRule::Recency => MergeRuleView::Recency,
        MergeRule::Ranked => MergeRuleView::Ranked,
    }
}

pub(super) fn node_version_view(v: NodeVersion) -> NodeVersionView {
    NodeVersionView {
        id: v.id.0,
        node: v.node.0,
        scope: v.scope.to_string(),
        kind: v.kind,
        values: v.values,
        valid_time: valid_time_view(v.valid_time),
        recorded_from: time(v.recorded_from),
        recorded_to: v.recorded_to.map(time),
        uncertain: v.uncertain,
        merge_rule: merge_rule_view(v.merge_rule),
    }
}

pub(super) fn edge_version_view(v: EdgeVersion) -> EdgeVersionView {
    EdgeVersionView {
        id: v.id.0,
        edge: v.edge.0,
        scope: v.scope.to_string(),
        kind: v.kind,
        source: v.source.0,
        target: v.target.0,
        values: v.values,
        valid_time: valid_time_view(v.valid_time),
        recorded_from: time(v.recorded_from),
        recorded_to: v.recorded_to.map(time),
        uncertain: v.uncertain,
        merge_rule: merge_rule_view(v.merge_rule),
        sentence: v.sentence,
    }
}

/// The As-of instants of a read: `valid_at` defaults to now, and a missing
/// `known_at` reads the current belief.
pub(super) fn as_of(valid_at: Option<&str>, known_at: Option<&str>) -> Result<AsOf, ApiError> {
    Ok(AsOf {
        valid_at: valid_at
            .map(|t| parse_time("valid_at", t))
            .transpose()?
            .unwrap_or_else(Timestamp::now),
        known_at: known_at.map(|t| parse_time("known_at", t)).transpose()?,
    })
}

// ---------------------------------------------------------------------------
// Pages

/// What a cursor holds. It travels as base64url JSON, and no caller is meant
/// to read it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct Cursor {
    /// How many items earlier pages returned.
    offset: usize,
    /// The first page's instants, for a list read As-of.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    valid_at: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    known_at: Option<String>,
}

impl Cursor {
    fn encode(&self) -> String {
        URL_SAFE_NO_PAD.encode(serde_json::to_vec(self).expect("a cursor serializes"))
    }

    fn decode(text: &str) -> Result<Cursor, ApiError> {
        let refused =
            || ApiError::InvalidRequest("cursor is not a cursor this API returned".into());
        let bytes = URL_SAFE_NO_PAD.decode(text).map_err(|_| refused())?;
        serde_json::from_slice(&bytes).map_err(|_| refused())
    }
}

/// The page size a request asks for: the default when it names none, and
/// at most [`MAX_PAGE_SIZE`].
fn page_size(limit: Option<u32>, default: u32) -> Result<usize, ApiError> {
    match limit {
        Some(0) => Err(ApiError::InvalidRequest("limit must be at least 1".into())),
        Some(n) => Ok(n.min(MAX_PAGE_SIZE) as usize),
        None => Ok(default as usize),
    }
}

/// One page of `items` from `offset`, and the cursor of the next, if any.
fn page<T>(items: Vec<T>, offset: usize, size: usize, next: Cursor) -> (Vec<T>, Option<String>) {
    let total = items.len();
    let page: Vec<T> = items.into_iter().skip(offset).take(size).collect();
    let end = offset.saturating_add(page.len());
    let next = (end < total).then(|| {
        Cursor {
            offset: end,
            ..next
        }
        .encode()
    });
    (page, next)
}

fn offset_of(cursor: Option<&str>) -> Result<Cursor, ApiError> {
    Ok(cursor.map(Cursor::decode).transpose()?.unwrap_or(Cursor {
        offset: 0,
        valid_at: None,
        known_at: None,
    }))
}

// ---------------------------------------------------------------------------
// Traversal

/// Which Edges of a Node a traversal follows.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DirectionView {
    /// Edges whose source is the Node.
    Outgoing,
    /// Edges whose target is the Node.
    Incoming,
    /// Both. An Edge from the Node to itself is followed once, outgoing.
    #[default]
    Both,
}

/// Traverses the Edges of a Node As-of a valid-at and a known-at instant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a request a consumer builds"
)]
pub struct TraverseRequest {
    /// The Tenant to read in. Left out, it is the caller's, or the default
    /// Tenant of a single-tenant deployment when the claims carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<Uuid>,
    /// The ID of the Node to traverse from.
    pub node_id: Uuid,
    /// Left out, it is `both`.
    #[serde(default)]
    pub direction: DirectionView,
    /// Only Edges of these Edge Kinds or Kinds below them. Empty follows
    /// every Edge.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub kinds: Vec<String>,
    /// When in the world, as an RFC 3339 time. Left out, it is now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "date-time"))]
    pub valid_at: Option<String>,
    /// According to what gnomon believed at this RFC 3339 time. Left out, it
    /// reads the current belief.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "date-time"))]
    pub known_at: Option<String>,
    /// The most steps to return, at most 200. Left out, it is 50.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next_cursor` of the page before. A page after the first reads
    /// at the first page's instants. With `known_at` named, the pages are
    /// fixed only once every transaction that started at or before it has
    /// ended, and an Erasure can still change them then.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// One Edge a traversal followed, with the Node at its other end.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct StepView {
    /// `outgoing` or `incoming`: how the Edge was followed from the Node.
    pub direction: DirectionView,
    /// The Edge's Version at the traversal's instants.
    pub edge: EdgeVersionView,
    /// The ID of the Node at the Edge's other end.
    pub neighbour: Uuid,
    /// The neighbour's Version at the same instants, or `null` where it held
    /// none.
    pub neighbour_version: Option<NodeVersionView>,
}

/// One page of a traversal's steps, in Edge ID order.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct TraverseResponse {
    /// The Edges this page followed.
    pub steps: Vec<StepView>,
    /// The cursor of the next page, or `null` on the last.
    pub next_cursor: Option<String>,
}

/// Traverses the Edges of a Node, one page at a time.
pub async fn traverse(
    caller: &Caller<'_>,
    request: &TraverseRequest,
) -> Result<TraverseResponse, ApiError> {
    let size = page_size(request.limit, DEFAULT_PAGE_SIZE)?;
    let at = offset_of(request.cursor.as_deref())?;
    let as_of = if request.cursor.is_some() {
        as_of(at.valid_at.as_deref(), at.known_at.as_deref())?
    } else {
        as_of(request.valid_at.as_deref(), request.known_at.as_deref())?
    };
    let traversal = Traversal {
        direction: match request.direction {
            DirectionView::Outgoing => Direction::Outgoing,
            DirectionView::Incoming => Direction::Incoming,
            DirectionView::Both => Direction::Both,
        },
        kinds: request.kinds.clone(),
    };
    let steps = caller
        .traverse(
            request.tenant.map(TenantId),
            NodeId(request.node_id),
            as_of,
            &traversal,
        )
        .await?;
    let next = Cursor {
        offset: 0,
        valid_at: Some(time(as_of.valid_at)),
        known_at: as_of.known_at.map(time),
    };
    let (steps, next_cursor) = page(steps, at.offset, size, next);
    Ok(TraverseResponse {
        steps: steps
            .into_iter()
            .map(|s| StepView {
                direction: match s.direction {
                    Direction::Incoming => DirectionView::Incoming,
                    Direction::Outgoing | Direction::Both => DirectionView::Outgoing,
                },
                edge: edge_version_view(s.edge),
                neighbour: s.neighbour.0,
                neighbour_version: s.neighbour_version.map(node_version_view),
            })
            .collect(),
        next_cursor,
    })
}

// ---------------------------------------------------------------------------
// Search

/// The weights of reciprocal rank fusion. A weight left out keeps its
/// default: 1 for each branch and 0.5 for each graph signal.
#[derive(Debug, Clone, Copy, PartialEq, Default, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it in a search request"
)]
pub struct SearchWeightsView {
    /// The weight of the vector branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vector: Option<f64>,
    /// The weight of the full-text branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub full_text: Option<f64>,
    /// The weight of the neighbourhood branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub neighbourhood: Option<f64>,
    /// The weight of the graph signal that counts the Episodes citing a result.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mentions: Option<f64>,
    /// The weight of the graph signal that counts the Edges joining the Nodes a
    /// result is about, other than the Edge the result is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub connectedness: Option<f64>,
}

/// A Search by text, an embedding or both, As-of a valid-at and a known-at
/// instant (ADR-0010).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a request a consumer builds"
)]
pub struct SearchRequest {
    /// The Tenant to search in. Left out, it is the caller's, or the default
    /// Tenant of a single-tenant deployment when the claims carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<Uuid>,
    /// Searched by full text. Empty text matches nothing.
    #[serde(default)]
    pub text: String,
    /// Searched by vector, of the deployment's embedding dimension. Left
    /// out, no vector branch runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub embedding: Option<Vec<f32>>,
    /// When in the world, as an RFC 3339 time. Left out, it is now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "date-time"))]
    pub valid_at: Option<String>,
    /// According to what gnomon believed at this RFC 3339 time. Left out, it
    /// reads the current belief.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "date-time"))]
    pub known_at: Option<String>,
    /// The Nodes the neighbourhood branch expands from. Empty takes the
    /// Nodes the other branches rank best.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub seeds: Vec<Uuid>,
    /// How far the neighbourhood branch expands: 1 or 2. Left out, it is 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub depth: Option<i32>,
    /// The weights of the ranked lists.
    #[serde(default)]
    pub weights: SearchWeightsView,
    /// The most results, at most 200. Left out, it is 10.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
}

/// What a Version is a Version of.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum VersionOf {
    /// A Node.
    Node,
    /// An Edge.
    Edge,
}

/// What a Search result is.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum HitView {
    /// A Version of a Node or an Edge. `id` is the Node's or the Edge's ID.
    Version {
        /// The Version's ID.
        version: Uuid,
        /// Whether it is a Node's or an Edge's.
        of: VersionOf,
        /// The Node's or the Edge's ID.
        id: Uuid,
    },
    /// A Summary, and the Node it describes.
    Summary {
        /// The Summary's ID.
        summary: Uuid,
        /// The ID of the Node it describes.
        node: Uuid,
    },
    /// A Community row, and the ID that lasts across its rows.
    Community {
        /// The Community row's ID.
        community: Uuid,
        /// The ID that lasts across the Community's rows.
        lasting: Option<Uuid>,
    },
}

/// Where a branch ranked a result: its own measure and its place, from 1.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize, JsonSchema)]
#[schemars(rename = "BranchRankView_{T}")]
#[non_exhaustive]
pub struct BranchRankView<T> {
    /// The branch's own measure.
    pub value: T,
    /// The result's place in the branch's list, from 1.
    pub rank: i64,
}

/// What a graph signal counted for a result, and its place, or `null` for
/// a count of 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct SignalRankView {
    /// The Episodes or Edges the signal counted.
    pub count: i64,
    /// The result's place in the signal's list, from 1, or `null` when the
    /// count is 0.
    pub rank: Option<i64>,
}

/// One result of a Search.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct SearchResultView {
    /// What the result is.
    pub hit: HitView,
    /// The result's Scope.
    pub scope: String,
    /// The reciprocal rank fusion score, with k = 60.
    pub score: f64,
    /// The place in the fused list, from 1.
    pub rank: i64,
    /// The cosine distance and rank of the vector branch.
    pub vector: Option<BranchRankView<f64>>,
    /// The BM25 score and rank of the full-text branch.
    pub full_text: Option<BranchRankView<f64>>,
    /// The depth and rank of the neighbourhood branch.
    pub neighbourhood: Option<BranchRankView<i32>>,
    /// The Episodes that cite what the result is about: a Version's Node or
    /// Edge, through any of its Versions valid at the Search's valid-at
    /// instant, or the Summary or Community itself.
    pub mentions: SignalRankView,
    /// The Edges joining the Nodes the result is about, other than the Edge
    /// the result is.
    pub connectedness: SignalRankView,
}

/// A Search's results, best first.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct SearchResponse {
    /// The results, best first.
    pub results: Vec<SearchResultView>,
}

fn branch<T>(b: BranchRank<T>) -> BranchRankView<T> {
    BranchRankView {
        value: b.value,
        rank: b.rank,
    }
}

fn signal(s: SignalRank) -> SignalRankView {
    SignalRankView {
        count: s.count,
        rank: s.rank,
    }
}

/// Runs a Search.
pub async fn search(
    caller: &Caller<'_>,
    request: &SearchRequest,
) -> Result<SearchResponse, ApiError> {
    let limit = page_size(request.limit, DEFAULT_SEARCH_LIMIT)?;
    let defaults = SearchWeights::default();
    let w = request.weights;
    let seeds: Vec<NodeId> = request.seeds.iter().copied().map(NodeId).collect();
    let query = crate::SearchRequest {
        text: &request.text,
        embedding: request.embedding.as_deref(),
        as_of: as_of(request.valid_at.as_deref(), request.known_at.as_deref())?,
        seeds: &seeds,
        depth: request.depth.unwrap_or(1),
        weights: SearchWeights {
            vector: w.vector.unwrap_or(defaults.vector),
            full_text: w.full_text.unwrap_or(defaults.full_text),
            neighbourhood: w.neighbourhood.unwrap_or(defaults.neighbourhood),
            mentions: w.mentions.unwrap_or(defaults.mentions),
            connectedness: w.connectedness.unwrap_or(defaults.connectedness),
        },
    };
    let results = caller
        .search(request.tenant.map(TenantId), &query, limit as i32)
        .await?;
    Ok(SearchResponse {
        results: results
            .into_iter()
            .map(|r| SearchResultView {
                hit: match r.hit {
                    SearchHit::Version { version, of } => match of {
                        Versioned::Node(n) => HitView::Version {
                            version: version.0,
                            of: VersionOf::Node,
                            id: n.0,
                        },
                        Versioned::Edge(e) => HitView::Version {
                            version: version.0,
                            of: VersionOf::Edge,
                            id: e.0,
                        },
                    },
                    SearchHit::Summary { summary, node } => HitView::Summary {
                        summary: summary.0,
                        node: node.0,
                    },
                    SearchHit::Community(c) => HitView::Community {
                        community: c.0,
                        lasting: r.lasting_community.map(|l| l.0),
                    },
                },
                scope: r.scope.to_string(),
                score: r.score,
                rank: r.rank,
                vector: r.vector.map(branch),
                full_text: r.full_text.map(branch),
                neighbourhood: r.neighbourhood.map(branch),
                mentions: signal(r.mentions),
                connectedness: signal(r.connectedness),
            })
            .collect(),
    })
}

// ---------------------------------------------------------------------------
// Citations and the Episodes behind a Node

/// Lists the Citations of a Version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a request a consumer builds"
)]
pub struct CitationsRequest {
    /// The Tenant to read in. Left out, it is the caller's, or the default
    /// Tenant of a single-tenant deployment when the claims carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<Uuid>,
    /// The Version's ID, of a Node or an Edge.
    pub version_id: Uuid,
    /// The most Citations to return, at most 200. Left out, it is 50.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next_cursor` of the page before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// The link from a Version to an Episode it was derived from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct CitationView {
    /// The Episode's ID.
    pub episode: Uuid,
    /// The property whose value the Episode stated.
    pub property: String,
    /// Where in the Episode, if the write said.
    pub place: Option<String>,
    /// When gnomon recorded the Citation, as an RFC 3339 time.
    #[schemars(extend("format" = "date-time"))]
    pub recorded_at: String,
    /// When gnomon recorded the Episode, as an RFC 3339 time.
    #[schemars(extend("format" = "date-time"))]
    pub episode_recorded_at: String,
}

/// One page of a Version's Citations, by property, then by when the
/// Episode was recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct CitationsResponse {
    /// The Citations of this page.
    pub citations: Vec<CitationView>,
    /// The cursor of the next page, or `null` on the last.
    pub next_cursor: Option<String>,
}

/// Lists the Citations of a Version, one page at a time.
pub async fn citations(
    caller: &Caller<'_>,
    request: &CitationsRequest,
) -> Result<CitationsResponse, ApiError> {
    let size = page_size(request.limit, DEFAULT_PAGE_SIZE)?;
    let at = offset_of(request.cursor.as_deref())?;
    let all = caller
        .list_citations(request.tenant.map(TenantId), VersionId(request.version_id))
        .await?;
    let (citations, next_cursor) = page(all, at.offset, size, at.clone());
    Ok(CitationsResponse {
        citations: citations
            .into_iter()
            .map(|c| CitationView {
                episode: c.episode.0,
                property: c.property,
                place: c.place,
                recorded_at: time(c.recorded_at),
                episode_recorded_at: time(c.episode_recorded_at),
            })
            .collect(),
        next_cursor,
    })
}

/// Lists the Episodes behind a Node that the caller can read.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a request a consumer builds"
)]
pub struct ListNodeEpisodesRequest {
    /// The Tenant to read in. Left out, it is the caller's, or the default
    /// Tenant of a single-tenant deployment when the claims carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<Uuid>,
    /// The Node's ID.
    pub node_id: Uuid,
    /// The most Episodes to return, at most 200. Left out, it is 50.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub limit: Option<u32>,
    /// The `next_cursor` of the page before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor: Option<String>,
}

/// An Episode behind a Node, and its Scope.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct NodeEpisodeView {
    /// The Episode's ID.
    pub episode: Uuid,
    /// The Episode's Scope.
    pub scope: String,
}

/// One page of the Episodes behind a Node, in order of ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct ListNodeEpisodesResponse {
    /// The Episodes of this page.
    pub episodes: Vec<NodeEpisodeView>,
    /// The cursor of the next page, or `null` on the last.
    pub next_cursor: Option<String>,
}

/// Lists the Episodes behind a Node, one page at a time.
pub async fn list_node_episodes(
    caller: &Caller<'_>,
    request: &ListNodeEpisodesRequest,
) -> Result<ListNodeEpisodesResponse, ApiError> {
    let size = page_size(request.limit, DEFAULT_PAGE_SIZE)?;
    let at = offset_of(request.cursor.as_deref())?;
    let all = caller
        .list_node_episodes(request.tenant.map(TenantId), NodeId(request.node_id))
        .await?;
    let (episodes, next_cursor) = page(all, at.offset, size, at.clone());
    Ok(ListNodeEpisodesResponse {
        episodes: episodes
            .into_iter()
            .map(|e| NodeEpisodeView {
                episode: e.episode.0,
                scope: e.scope.to_string(),
            })
            .collect(),
        next_cursor,
    })
}

// ---------------------------------------------------------------------------
// Retract Episode and the Erasures

/// Retracts an Episode: withdraws what it stated, and keeps the history.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a request a consumer builds"
)]
pub struct RetractEpisodeRequest {
    /// The Tenant to write in. Left out, it is the caller's, or the default
    /// Tenant of a single-tenant deployment when the claims carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<Uuid>,
    /// The ID of the Episode to retract.
    pub episode_id: Uuid,
}

/// What Retract Episode retracted.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct RetractEpisodeResponse {
    /// When the Retractions were recorded.
    #[schemars(extend("format" = "date-time"))]
    pub recorded_at: String,
    /// The Versions retracted: each current Version that cited the Episode
    /// and changed when its values were withdrawn.
    pub retracted: Vec<Uuid>,
}

/// Retracts an Episode.
pub async fn retract_episode(
    caller: &Caller<'_>,
    request: &RetractEpisodeRequest,
) -> Result<RetractEpisodeResponse, ApiError> {
    let r = caller
        .retract_episode(request.tenant.map(TenantId), EpisodeId(request.episode_id))
        .await?;
    Ok(RetractEpisodeResponse {
        recorded_at: time(r.recorded_at),
        retracted: r.retracted.into_iter().map(|v| v.0).collect(),
    })
}

/// Erases an Episode and everything derived from it alone (ADR-0003). It
/// needs the deployment's EXECUTE grant on `gnomon.erase_episode`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a request a consumer builds"
)]
pub struct EraseEpisodeRequest {
    /// The Tenant to write in. Left out, it is the caller's, or the default
    /// Tenant of a single-tenant deployment when the claims carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<Uuid>,
    /// The ID of the Episode to erase.
    pub episode_id: Uuid,
}

/// What Erase Episode removed and recomputed, each list in order of ID.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct EraseEpisodeResponse {
    /// When the Erasure ran, as an RFC 3339 time.
    #[schemars(extend("format" = "date-time"))]
    pub erased_at: String,
    /// The Nodes whose Versions were recomputed from the Contributions that
    /// remain.
    pub recomputed_nodes: Vec<Uuid>,
    /// The Edges whose Versions were recomputed from the Contributions that
    /// remain.
    pub recomputed_edges: Vec<Uuid>,
    /// The Nodes erased because nothing was left of them and no Edge joined
    /// them.
    pub erased_nodes: Vec<Uuid>,
    /// The Edges erased because nothing was left of them.
    pub erased_edges: Vec<Uuid>,
}

fn ids<T>(items: Vec<T>, id: impl Fn(T) -> Uuid) -> Vec<Uuid> {
    items.into_iter().map(id).collect()
}

/// Erases an Episode.
pub async fn erase_episode(
    caller: &Caller<'_>,
    request: &EraseEpisodeRequest,
) -> Result<EraseEpisodeResponse, ApiError> {
    let e = caller
        .erase_episode(request.tenant.map(TenantId), EpisodeId(request.episode_id))
        .await?;
    Ok(EraseEpisodeResponse {
        erased_at: time(e.erased_at),
        recomputed_nodes: ids(e.recomputed_nodes, |n| n.0),
        recomputed_edges: ids(e.recomputed_edges, |n| n.0),
        erased_nodes: ids(e.erased_nodes, |n| n.0),
        erased_edges: ids(e.erased_edges, |n| n.0),
    })
}

/// Erases a Node, every Edge that joins it, and their rows (ADR-0003). It
/// needs the deployment's EXECUTE grant on `gnomon.erase_node`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a request a consumer builds"
)]
pub struct EraseNodeRequest {
    /// The Tenant to write in. Left out, it is the caller's, or the default
    /// Tenant of a single-tenant deployment when the claims carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<Uuid>,
    /// The ID of the Node to erase.
    pub node_id: Uuid,
}

/// Erases an Edge and its rows. It needs the deployment's EXECUTE grant on
/// `gnomon.erase_edge`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a request a consumer builds"
)]
pub struct EraseEdgeRequest {
    /// The Tenant to write in. Left out, it is the caller's, or the default
    /// Tenant of a single-tenant deployment when the claims carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<Uuid>,
    /// The ID of the Edge to erase.
    pub edge_id: Uuid,
}

/// Erases every row of a Scope, its Episodes among them. It needs the
/// deployment's EXECUTE grant on `gnomon.erase_scope`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a request a consumer builds"
)]
pub struct EraseScopeRequest {
    /// The Tenant to write in. Left out, it is the caller's, or the default
    /// Tenant of a single-tenant deployment when the claims carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<Uuid>,
    /// The Scope to erase.
    pub scope: String,
}

/// What the Erasure of a Node, an Edge or a Scope removed, each list in
/// order of ID. Only what the caller can read is named.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct GraphErasureResponse {
    /// When the Erasure ran, as an RFC 3339 time.
    #[schemars(extend("format" = "date-time"))]
    pub erased_at: String,
    /// The Episodes erased. Only the Erasure of a Scope erases Episodes.
    pub erased_episodes: Vec<Uuid>,
    /// The Nodes erased.
    pub erased_nodes: Vec<Uuid>,
    /// The Edges erased.
    pub erased_edges: Vec<Uuid>,
}

fn graph_erasure(e: crate::GraphErasure) -> GraphErasureResponse {
    GraphErasureResponse {
        erased_at: time(e.erased_at),
        erased_episodes: ids(e.erased_episodes, |n| n.0),
        erased_nodes: ids(e.erased_nodes, |n| n.0),
        erased_edges: ids(e.erased_edges, |n| n.0),
    }
}

/// Erases a Node.
pub async fn erase_node(
    caller: &Caller<'_>,
    request: &EraseNodeRequest,
) -> Result<GraphErasureResponse, ApiError> {
    let tenant = request.tenant.map(TenantId);
    Ok(graph_erasure(
        caller.erase_node(tenant, NodeId(request.node_id)).await?,
    ))
}

/// Erases an Edge.
pub async fn erase_edge(
    caller: &Caller<'_>,
    request: &EraseEdgeRequest,
) -> Result<GraphErasureResponse, ApiError> {
    let tenant = request.tenant.map(TenantId);
    Ok(graph_erasure(
        caller.erase_edge(tenant, EdgeId(request.edge_id)).await?,
    ))
}

/// Erases a Scope.
pub async fn erase_scope(
    caller: &Caller<'_>,
    request: &EraseScopeRequest,
) -> Result<GraphErasureResponse, ApiError> {
    let tenant = request.tenant.map(TenantId);
    let scope = Scope::new(request.scope.clone());
    Ok(graph_erasure(caller.erase_scope(tenant, &scope).await?))
}

// ---------------------------------------------------------------------------
// Kinds

/// Whether a Kind classes Nodes or Edges, and for an Edge Kind, the Node
/// Kinds it may join.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum KindOfView {
    /// A Kind of Node.
    Node,
    /// When registering, an empty list inherits the parent's.
    Edge {
        /// The Node Kinds an Edge of this Kind may start at.
        #[serde(default)]
        source: Vec<String>,
        /// The Node Kinds an Edge of this Kind may end at.
        #[serde(default)]
        target: Vec<String>,
    },
}

/// Registers a Kind in the Tenant's Ontology. It needs the deployment's
/// EXECUTE grant on `gnomon.register_kind`. Registering the same Kind again
/// changes nothing and returns it.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a request a consumer builds"
)]
pub struct RegisterKindRequest {
    /// The Tenant whose Ontology gets the Kind. Left out, it is the caller's,
    /// or the default Tenant of a single-tenant deployment when the claims
    /// carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<Uuid>,
    /// A letter followed by at most 62 letters, digits or underscores.
    pub name: String,
    /// Whether it classes Nodes or Edges.
    pub of: KindOfView,
    /// The Kind this one specializes. Left out, the root Kind.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub parent: Option<String>,
    /// The Kind's own properties, as a JSON Schema object in the profile of
    /// ADR-0002. Left out, the Kind adds no property.
    #[serde(default = "no_properties")]
    pub properties: Value,
    /// The properties this Kind adds to Search.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub search: Vec<String>,
}

fn no_properties() -> Value {
    json!({ "type": "object", "properties": {} })
}

/// Reads a Kind of the Tenant's Ontology, a root Kind included.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a request a consumer builds"
)]
pub struct ReadKindRequest {
    /// The Tenant to read in. Left out, it is the caller's, or the default
    /// Tenant of a single-tenant deployment when the claims carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<Uuid>,
    /// The Kind's name.
    pub name: String,
}

/// A Kind as the Ontology holds it, flattened with its ancestors.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct KindView {
    /// The ID of the Tenant whose Ontology holds it.
    pub tenant: Uuid,
    /// The Kind's name.
    pub name: String,
    /// Whether it classes Nodes or Edges.
    pub of: KindOfView,
    /// `null` only for a root Kind.
    pub parent: Option<String>,
    /// Every ancestor, the root first and the parent last.
    pub ancestors: Vec<String>,
    /// The flattened property schema.
    pub properties: Value,
    /// Everything that feeds Search, inherited marks first.
    pub search: Vec<String>,
    /// Whether an Edge of this Kind joins its Nodes in no direction.
    pub symmetric: bool,
}

/// The answer of a Kind read: `null` when the Tenant has no such Kind.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct ReadKindResponse {
    /// The Kind.
    pub kind: Option<KindView>,
}

fn kind_view(k: Kind) -> KindView {
    KindView {
        tenant: k.tenant.0,
        name: k.name,
        of: match k.of {
            KindOf::Node => KindOfView::Node,
            KindOf::Edge { source, target } => KindOfView::Edge { source, target },
        },
        parent: k.parent,
        ancestors: k.ancestors,
        properties: k.properties,
        search: k.search,
        symmetric: k.symmetric,
    }
}

/// Registers a Kind and returns it as the Ontology holds it.
pub async fn register_kind(
    caller: &Caller<'_>,
    request: &RegisterKindRequest,
) -> Result<KindView, ApiError> {
    let kind = NewKind {
        tenant: request.tenant.map(TenantId),
        name: request.name.clone(),
        of: match &request.of {
            KindOfView::Node => KindOf::Node,
            KindOfView::Edge { source, target } => KindOf::Edge {
                source: source.clone(),
                target: target.clone(),
            },
        },
        parent: request.parent.clone(),
        properties: request.properties.clone(),
        search: request.search.clone(),
    };
    Ok(kind_view(caller.register_kind(&kind).await?))
}

/// Reads a Kind.
pub async fn read_kind(
    caller: &Caller<'_>,
    request: &ReadKindRequest,
) -> Result<ReadKindResponse, ApiError> {
    let kind = caller
        .read_kind(request.tenant.map(TenantId), &request.name)
        .await?;
    Ok(ReadKindResponse {
        kind: kind.map(kind_view),
    })
}

/// The JSON Schema dialect of every document [`kind_schemas`] returns.
pub const KIND_SCHEMA_DIALECT: &str = "https://json-schema.org/draft/2020-12/schema";

/// Asks for the JSON Schema of every Kind the Tenant registered, so that a
/// consumer generates its own types from them (ADR-0016). Kind properties
/// cross every surface as plain JSON, and these schemas describe that JSON.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a request a consumer builds"
)]
pub struct KindSchemasRequest {
    /// The Tenant to read in. Left out, it is the caller's, or the default
    /// Tenant of a single-tenant deployment when the claims carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<Uuid>,
}

/// One Kind's schema.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct KindSchemaView {
    /// The Kind's name.
    pub name: String,
    /// Whether it classes Nodes or Edges.
    pub of: KindOfView,
    /// A JSON Schema 2020-12 document for the `values` of a Node or Edge of
    /// this Kind, flattened with its ancestors' properties: a `$schema`, the
    /// Kind's name as `title`, `type: "object"`, `properties` and `required`.
    /// It uses only the profile of ADR-0002, so it has no `$ref`.
    pub schema: Value,
}

/// The schemas of every registered Kind, by name. A Tenant with no Kind gets
/// an empty list: the root Kinds and the reserved Edge Kinds declare no
/// property.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct KindSchemasResponse {
    /// One schema for each Kind the Tenant registered, by name.
    pub kinds: Vec<KindSchemaView>,
}

/// The JSON Schema document of `kind`: its flattened properties under a
/// `$schema` and a `title`.
pub fn kind_schema(kind: &Kind) -> Value {
    let mut schema = Map::new();
    schema.insert("$schema".into(), json!(KIND_SCHEMA_DIALECT));
    schema.insert("title".into(), json!(kind.name));
    schema.insert("type".into(), json!("object"));
    let flattened = kind.properties.as_object();
    let part =
        |key: &str, empty: Value| flattened.and_then(|f| f.get(key)).cloned().unwrap_or(empty);
    schema.insert("properties".into(), part("properties", json!({})));
    schema.insert("required".into(), part("required", json!([])));
    Value::Object(schema)
}

/// The schema of every Kind the Tenant registered.
pub async fn kind_schemas(
    caller: &Caller<'_>,
    request: &KindSchemasRequest,
) -> Result<KindSchemasResponse, ApiError> {
    let kinds = caller.list_kinds(request.tenant.map(TenantId)).await?;
    Ok(KindSchemasResponse {
        kinds: kinds
            .iter()
            .map(|kind| KindSchemaView {
                name: kind.name.clone(),
                of: kind_view(kind.clone()).of,
                schema: kind_schema(kind),
            })
            .collect(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_kind_schema_is_a_json_schema_document_of_the_flattened_properties() {
        let kind = Kind {
            tenant: TenantId(Uuid::nil()),
            name: "person".into(),
            of: KindOf::Node,
            parent: Some("node".into()),
            ancestors: vec!["node".into()],
            properties: json!({
                "type": "object",
                "properties": { "name": { "type": "string" } },
                "required": ["name"],
            }),
            rules: Default::default(),
            search: vec![],
            symmetric: false,
        };
        assert_eq!(
            kind_schema(&kind),
            json!({
                "$schema": KIND_SCHEMA_DIALECT,
                "title": "person",
                "type": "object",
                "properties": { "name": { "type": "string" } },
                "required": ["name"],
            })
        );
        let bare = Kind {
            properties: json!({}),
            ..kind
        };
        let schema = kind_schema(&bare);
        assert_eq!(schema["properties"], json!({}));
        assert_eq!(schema["required"], json!([]));
    }

    fn cursor_at(offset: usize) -> Cursor {
        Cursor {
            offset,
            valid_at: None,
            known_at: None,
        }
    }

    #[test]
    fn the_page_size_defaults_and_has_a_maximum() {
        assert_eq!(page_size(None, DEFAULT_PAGE_SIZE).unwrap(), 50);
        assert_eq!(page_size(Some(7), DEFAULT_PAGE_SIZE).unwrap(), 7);
        assert_eq!(page_size(Some(10_000), DEFAULT_PAGE_SIZE).unwrap(), 200);
        assert_eq!(
            page_size(Some(0), DEFAULT_PAGE_SIZE).unwrap_err().code(),
            super::super::ErrorCode::InvalidRequest
        );
    }

    #[test]
    fn pages_walk_the_list_and_the_last_has_no_cursor() {
        let items: Vec<u32> = (1..=5).collect();
        let (first, next) = page(items.clone(), 0, 2, cursor_at(0));
        assert_eq!(first, [1, 2]);
        let next = Cursor::decode(&next.unwrap()).unwrap();
        assert_eq!(next.offset, 2);
        let (second, next) = page(items.clone(), next.offset, 2, cursor_at(0));
        assert_eq!(second, [3, 4]);
        let (last, next) = page(
            items.clone(),
            Cursor::decode(&next.unwrap()).unwrap().offset,
            2,
            cursor_at(0),
        );
        assert_eq!(last, [5]);
        assert_eq!(next, None);
        let (exact, next) = page(items, 0, 5, cursor_at(0));
        assert_eq!((exact.len(), next), (5, None));
    }

    #[test]
    fn a_cursor_keeps_the_first_pages_instants() {
        let first = Cursor {
            offset: 0,
            valid_at: Some("2026-03-01T00:00:00Z".into()),
            known_at: None,
        };
        let (_, next) = page(vec![1, 2, 3], 0, 1, first);
        let next = Cursor::decode(&next.unwrap()).unwrap();
        assert_eq!(next.valid_at.as_deref(), Some("2026-03-01T00:00:00Z"));
        assert_eq!(next.known_at, None);
    }

    #[test]
    fn a_string_that_is_not_a_cursor_is_an_invalid_request() {
        for text in ["not a cursor", "", "eyJ4IjoxfQ"] {
            assert_eq!(
                Cursor::decode(text).unwrap_err().code(),
                super::super::ErrorCode::InvalidRequest,
                "{text}"
            );
        }
    }
}
