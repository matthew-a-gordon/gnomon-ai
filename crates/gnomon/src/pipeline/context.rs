//! Context: the rows a caller can give a model within a token budget
//! (#41, ADR-0010, ADR-0016).
//!
//! [`Pipeline::context`] embeds the query with the query input type, runs the
//! Store's Search at the requested valid-at and known-at, reranks the best
//! candidates, and adds rows in rank order until the budget is full. It makes
//! no model call except the embedder and the reranker.
//!
//! A reranker outage, or no reranker, leaves the fused order. A failed query
//! embedding leaves a Search by text alone. [`Context::embedded`] and
//! [`Context::reranked`] say which of the two ran.
//!
//! Each candidate becomes a typed [`ContextRow`]. A candidate's text for the
//! reranker is its Sentence (an Edge), its name and the opening of its
//! Summary (a Node), or its own text (a Summary or a Community), and holds no
//! Valid or Recorded time. A row holds no Episode text. Its Citations are
//! there only when the request asks.
//!
//! Nodes that a current `same_as` Edge joins, and that Search found together,
//! are one entry: the best ranked one, which lists the names of the others
//! (ADR-0012). The `same_as` Edge itself is not a row.
//!
//! The text is the rows in the request's [`Format`], or the Pipeline's
//! [`Formatter`] when the request names none (#42). A row is added only if
//! the text of the rows so far and that row fits the budget, so the budget
//! pays for the format's own headers and delimiters.

use std::collections::HashMap;
use std::sync::Arc;

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

use super::format::{Format, Formatter};
use super::{Pipeline, PipelineError};
use crate::embed::InputKind;
use crate::model::for_tenant;
use crate::{
    AsOf, Bound, Community, Direction, EdgeVersion, Error, NodeId, NodeVersion, Precision,
    SAME_AS_KIND, SearchHit, SearchRequest, Summary, TenantId, Transaction, Traversal, Versioned,
};

/// How a [`Context`] request sizes its rows.
///
/// A model's own tokenizer is the only exact count, and a consumer who has
/// one implements this trait. A binding cannot replace it (ADR-0016).
pub trait TokenCounter: Send + Sync {
    /// The tokens `text` takes.
    fn count(&self, text: &str) -> usize;
}

/// The default [`TokenCounter`]: one token for each 3 bytes of UTF-8, rounded
/// up. English takes four bytes or more to a token and JSON about three, so
/// this over-counts for them. Text in which a character takes 4 bytes and
/// more than one token, such as emoji, can still count short.
#[derive(Debug, Clone, Copy, Default)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it to pass to the Pipeline"
)]
pub struct BytesCounter;

impl TokenCounter for BytesCounter {
    fn count(&self, text: &str) -> usize {
        text.len().div_ceil(crate::tokens::BYTES_PER_TOKEN)
    }
}

impl<T: TokenCounter + ?Sized> TokenCounter for Arc<T> {
    fn count(&self, text: &str) -> usize {
        (**self).count(text)
    }
}

/// What a request for Context asks.
#[derive(Debug, Clone, PartialEq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it to pass to a call"
)]
pub struct ContextRequest {
    /// `None` names no Tenant: the default Tenant in single-tenant mode.
    pub tenant: Option<TenantId>,
    /// What the rows should answer, in words.
    pub query: String,
    /// When in the world. `None` is now.
    pub valid_at: Option<Timestamp>,
    /// According to what gnomon believed when. `None` is now.
    pub known_at: Option<Timestamp>,
    /// The most rows to return.
    pub limit: usize,
    /// The budget for the rows, in tokens as the Pipeline's
    /// [`TokenCounter`] counts them.
    pub max_tokens: usize,
    /// The Nodes the neighbourhood expands from. Empty takes the top Node
    /// hits.
    pub center_nodes: Vec<NodeId>,
    /// Whether each row lists the Episodes it was derived from.
    pub include_citations: bool,
    /// A built-in format for the text. `None` takes the Pipeline's
    /// [`Formatter`], which is Markdown unless
    /// [`Pipeline::with_formatter`] replaced it.
    pub format: Option<Format>,
}

impl ContextRequest {
    /// A request at the current valid-at and known-at, for at most 10 rows,
    /// with no centre Nodes and no Citations.
    pub fn new(query: impl Into<String>, max_tokens: usize) -> ContextRequest {
        ContextRequest {
            tenant: None,
            query: query.into(),
            valid_at: None,
            known_at: None,
            limit: 10,
            max_tokens,
            center_nodes: Vec::new(),
            include_citations: false,
            format: None,
        }
    }
}

/// The Context a request returned.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Context {
    /// The rows that fit the budget, in rank order.
    pub rows: Vec<ContextRow>,
    /// The rows as text, holding no others. A flat format groups the rows
    /// by Kind, and keeps rank order within each group.
    pub text: String,
    /// Whether the query was embedded. When it is not, because there is no
    /// embedder or its call failed, Search used the text alone.
    pub embedded: bool,
    /// Whether the reranker ordered the rows. When it did not, because there
    /// is none, its call failed, or fewer than two candidates were found, the
    /// order is Search's fused order.
    pub reranked: bool,
}

/// How exactly a bound of a Valid time is known.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum BoundPrecision {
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

/// One bound of a row's Valid time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct BoundRow {
    /// The bound's instant in RFC 3339, or `None` when it is unknown.
    pub at: Option<String>,
    /// How exactly the source states the bound.
    pub precision: BoundPrecision,
}

impl BoundRow {
    fn of(bound: Bound) -> BoundRow {
        match bound {
            Bound::Unknown => BoundRow {
                at: None,
                precision: BoundPrecision::Unknown,
            },
            Bound::At(at) => BoundRow {
                at: Some(at.to_string()),
                precision: BoundPrecision::Instant,
            },
            Bound::Period { at, precision } => BoundRow {
                at: Some(at.to_string()),
                precision: match precision {
                    Precision::Year => BoundPrecision::Year,
                    Precision::Month => BoundPrecision::Month,
                    Precision::Day => BoundPrecision::Day,
                    Precision::Instant => BoundPrecision::Instant,
                },
            },
        }
    }
}

/// An Episode a row was derived from. Its text is never in a row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct CitationRow {
    /// The Episode's ID.
    pub episode: String,
    /// The property the Episode stated, if the Citation names one.
    pub property: Option<String>,
    /// Where in the Episode, if the write said.
    pub place: Option<String>,
}

/// A Node's Version.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct NodeRow {
    /// The Node's ID.
    pub node: String,
    /// The Node's Kind.
    pub kind: String,
    /// The Node's `name` value, if it has one.
    pub name: Option<String>,
    /// The Version's `{property: value}`, its name and Aliases among them.
    pub properties: Map<String, Value>,
    /// The start of the Version's Valid time.
    pub valid_from: BoundRow,
    /// The end of the Version's Valid time.
    pub valid_to: BoundRow,
    /// Whether the read's valid-at instant falls inside an imprecise start
    /// bound.
    pub uncertain: bool,
    /// The names of the Nodes a current `same_as` Edge joins to this one
    /// that Search found too, which this entry stands for.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub same_as: Vec<String>,
    /// The Episodes the Version was derived from, when the request asks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citations: Option<Vec<CitationRow>>,
}

/// An Edge's Version, with its endpoints' names.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct EdgeRow {
    /// The Edge's ID.
    pub edge: String,
    /// The Edge's Kind.
    pub kind: String,
    /// The source Node's ID.
    pub source: String,
    /// The source Node's name at the read's instants, if it has one.
    pub source_name: Option<String>,
    /// The target Node's ID.
    pub target: String,
    /// The target Node's name at the read's instants, if it has one.
    pub target_name: Option<String>,
    /// What the Version says in plain language, or `None` until the Pipeline
    /// stores it.
    pub sentence: Option<String>,
    /// The Version's `{property: value}`.
    pub properties: Map<String, Value>,
    /// The start of the Version's Valid time.
    pub valid_from: BoundRow,
    /// The end of the Version's Valid time.
    pub valid_to: BoundRow,
    /// Whether the read's valid-at instant falls inside an imprecise start
    /// bound.
    pub uncertain: bool,
    /// The Episodes the Version was derived from, when the request asks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citations: Option<Vec<CitationRow>>,
}

/// A Node's Summary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct SummaryRow {
    /// The ID of the Node the Summary describes.
    pub node: String,
    /// That Node's name, if it has one.
    pub node_name: Option<String>,
    /// The Summary's text.
    pub content: String,
    /// The Episodes the Summary was derived from, when the request asks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citations: Option<Vec<CitationRow>>,
}

/// A Community and its Summary.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct CommunityRow {
    /// The ID of the Community row.
    pub community: String,
    /// The names of the members that have one.
    pub members: Vec<String>,
    /// The Community's Summary.
    pub content: String,
    /// The Episodes the Community was derived from, when the request asks.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub citations: Option<Vec<CitationRow>>,
}

/// One row of Context. Its type is fixed, and its properties are plain JSON.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum ContextRow {
    /// A Node's Version.
    Node(NodeRow),
    /// An Edge's Version.
    Edge(EdgeRow),
    /// A Node's Summary.
    Summary(SummaryRow),
    /// A Community and its Summary.
    Community(CommunityRow),
}

/// A row with the text the reranker reads.
struct Candidate {
    row: ContextRow,
    text: String,
}

fn name_of(version: &NodeVersion) -> Option<String> {
    version
        .values
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_owned)
}

/// The characters of a Summary that go beside a Node's name for the
/// reranker.
const OPENING: usize = 300;

fn opening(text: &str) -> &str {
    match text.char_indices().nth(OPENING) {
        Some((end, _)) => &text[..end],
        None => text,
    }
}

fn cited(c: Vec<crate::Citation>) -> Vec<CitationRow> {
    c.into_iter()
        .map(|c| CitationRow {
            episode: c.episode.0.to_string(),
            property: Some(c.property),
            place: c.place,
        })
        .collect()
}

fn derived(c: &[crate::DerivedCitation]) -> Vec<CitationRow> {
    c.iter()
        .map(|c| CitationRow {
            episode: c.episode.0.to_string(),
            property: c.property.clone(),
            place: c.place.clone(),
        })
        .collect()
}

struct Gather<'a> {
    request: &'a ContextRequest,
    as_of: AsOf,
    embedding: Option<&'a [f32]>,
    candidates: usize,
}

/// Searches and reads what each hit says, in Search's fused order.
async fn gather(tx: &mut Transaction, g: &Gather<'_>) -> Result<Vec<Candidate>, Error> {
    let mut search = SearchRequest::text(&g.request.query, g.as_of).seeds(&g.request.center_nodes);
    if let Some(embedding) = g.embedding {
        search = search.with_embedding(embedding);
    }
    let mut results = tx.search(&search, g.candidates as i32).await?;
    results.sort_by_key(|r| r.rank);

    enum Found {
        Node(NodeId),
        Edge(EdgeVersion),
        Summary(Summary),
        Community(Community),
    }
    let mut found = Vec::new();
    let mut wanted: Vec<NodeId> = Vec::new();
    for r in &results {
        match r.hit {
            SearchHit::Version {
                of: Versioned::Node(node),
                ..
            } => {
                wanted.push(node);
                found.push(Found::Node(node));
            }
            SearchHit::Version {
                of: Versioned::Edge(edge),
                ..
            } => {
                if let Some(v) = tx.read_edge(edge, g.as_of).await?
                    && v.kind != SAME_AS_KIND
                {
                    wanted.extend([v.source, v.target]);
                    found.push(Found::Edge(v));
                }
            }
            SearchHit::Summary { summary, node } => {
                let summaries = tx.read_summaries(node, g.as_of).await?;
                if let Some(s) = summaries.into_iter().find(|s| s.id == summary) {
                    wanted.push(node);
                    found.push(Found::Summary(s));
                }
            }
            SearchHit::Community(id) => {
                if let Some(c) = tx.read_community(id, g.as_of).await? {
                    wanted.extend(c.members.iter().copied());
                    found.push(Found::Community(c));
                }
            }
        }
    }
    wanted.sort_by_key(|n| n.0);
    wanted.dedup();
    let versions: HashMap<NodeId, NodeVersion> = tx
        .read_nodes(&wanted, g.as_of)
        .await?
        .into_iter()
        .map(|v| (v.node, v))
        .collect();
    let name = |n: NodeId| versions.get(&n).and_then(name_of);

    // The Nodes Search found, in rank order, and the ones a `same_as` Edge
    // joins to an earlier one.
    let node_hits: Vec<NodeId> = found
        .iter()
        .filter_map(|f| match f {
            Found::Node(n) if versions.contains_key(n) => Some(*n),
            _ => None,
        })
        .collect();
    let mut entry_of: HashMap<NodeId, NodeId> = HashMap::new();
    let mut absorbed: HashMap<NodeId, Vec<String>> = HashMap::new();
    for node in &node_hits {
        let steps = tx
            .traverse(
                *node,
                g.as_of,
                &Traversal {
                    direction: Direction::Both,
                    kinds: vec![SAME_AS_KIND.to_owned()],
                },
            )
            .await?;
        for step in steps {
            if node_hits.contains(&step.neighbour) {
                // The entry is the better ranked of the two, or the entry
                // the better ranked one already belongs to.
                let a = *entry_of.get(node).unwrap_or(node);
                let b = *entry_of.get(&step.neighbour).unwrap_or(&step.neighbour);
                let pos = |n: &NodeId| node_hits.iter().position(|x| x == n);
                let (keep, drop) = if pos(&a) <= pos(&b) { (a, b) } else { (b, a) };
                if keep != drop {
                    for v in entry_of.values_mut() {
                        if *v == drop {
                            *v = keep;
                        }
                    }
                    entry_of.insert(drop, keep);
                    let mut names = absorbed.remove(&drop).unwrap_or_default();
                    names.extend(name(drop));
                    absorbed.entry(keep).or_default().extend(names);
                }
            }
        }
    }

    let mut out = Vec::new();
    for f in found {
        match f {
            Found::Node(node) => {
                let Some(v) = versions.get(&node) else {
                    continue;
                };
                if entry_of.contains_key(&node) {
                    continue;
                }
                let mut summary = String::new();
                if let Some(s) = tx.read_summaries(node, g.as_of).await?.first() {
                    summary = opening(&s.content).to_owned();
                }
                let n = name_of(v);
                let text = match (&n, summary.is_empty()) {
                    (Some(n), true) => n.clone(),
                    (Some(n), false) => format!("{n}: {summary}"),
                    (None, _) => format!("{} {summary}", v.kind).trim().to_owned(),
                };
                let citations = if g.request.include_citations {
                    Some(cited(tx.list_citations(v.id).await?))
                } else {
                    None
                };
                let mut same_as = absorbed.remove(&node).unwrap_or_default();
                same_as.sort();
                out.push(Candidate {
                    row: ContextRow::Node(NodeRow {
                        node: node.0.to_string(),
                        kind: v.kind.clone(),
                        name: n,
                        properties: v.values.clone(),
                        valid_from: BoundRow::of(v.valid_time.from),
                        valid_to: BoundRow::of(v.valid_time.to),
                        uncertain: v.uncertain,
                        same_as,
                        citations,
                    }),
                    text,
                });
            }
            Found::Edge(v) => {
                let (source_name, target_name) = (name(v.source), name(v.target));
                let text = v.sentence.clone().unwrap_or_else(|| {
                    format!(
                        "{} {} {}",
                        source_name.as_deref().unwrap_or("a Node"),
                        v.kind,
                        target_name.as_deref().unwrap_or("a Node")
                    )
                });
                let citations = if g.request.include_citations {
                    Some(cited(tx.list_citations(v.id).await?))
                } else {
                    None
                };
                out.push(Candidate {
                    row: ContextRow::Edge(EdgeRow {
                        edge: v.edge.0.to_string(),
                        kind: v.kind,
                        source: v.source.0.to_string(),
                        source_name,
                        target: v.target.0.to_string(),
                        target_name,
                        sentence: v.sentence,
                        properties: v.values,
                        valid_from: BoundRow::of(v.valid_time.from),
                        valid_to: BoundRow::of(v.valid_time.to),
                        uncertain: v.uncertain,
                        citations,
                    }),
                    text,
                });
            }
            Found::Summary(s) => {
                out.push(Candidate {
                    text: s.content.clone(),
                    row: ContextRow::Summary(SummaryRow {
                        node: s.node.0.to_string(),
                        node_name: name(s.node),
                        content: s.content,
                        citations: g.request.include_citations.then(|| derived(&s.citations)),
                    }),
                });
            }
            Found::Community(c) => {
                out.push(Candidate {
                    text: c.content.clone(),
                    row: ContextRow::Community(CommunityRow {
                        community: c.id.0.to_string(),
                        members: c.members.iter().filter_map(|m| name(*m)).collect(),
                        content: c.content,
                        citations: g.request.include_citations.then(|| derived(&c.citations)),
                    }),
                });
            }
        }
    }
    Ok(out)
}

/// The order `ranked` gives the candidates, with any it left out, or named
/// twice or out of range, after the others in the fused order.
fn reordered(ranked: &[crate::rerank::Ranked], count: usize) -> Vec<usize> {
    let mut seen = vec![false; count];
    let mut order = Vec::with_capacity(count);
    for r in ranked {
        if r.index < count && !seen[r.index] {
            seen[r.index] = true;
            order.push(r.index);
        }
    }
    order.extend((0..count).filter(|i| !seen[*i]));
    order
}

impl Pipeline {
    /// Answers a request for Context as `caller`.
    ///
    /// The Search, and the reads of what it found, run in one Store
    /// transaction that ends before the reranker is called, so no connection
    /// is held during a model call. A Store error fails the call. An
    /// embedder or reranker that fails does not: see [`Context`].
    pub async fn context(
        &self,
        caller: &crate::Caller<'_>,
        request: ContextRequest,
    ) -> Result<Context, PipelineError> {
        let counter: &dyn TokenCounter = &*self.token_counter;
        let chosen: Arc<dyn Formatter>;
        let formatter: &dyn Formatter = match request.format {
            Some(format) => {
                chosen = format.formatter();
                &*chosen
            }
            None => &*self.formatter,
        };
        if request.limit == 0 {
            return Ok(Context {
                rows: Vec::new(),
                text: formatter.format(&[]),
                embedded: false,
                reranked: false,
            });
        }
        let as_of = AsOf {
            valid_at: request.valid_at.unwrap_or_else(Timestamp::now),
            known_at: request.known_at,
        };

        // The Tenant is checked before a model call is charged to it.
        let mut share = None;
        if self.embedder.is_some() || self.reranker.is_some() {
            let mut probe = caller.transaction(request.tenant).await?;
            let read = probe.share_tenant().await;
            probe.rollback().await?;
            share = read?;
        }
        let mut embedding = None;
        if let Some(embedder) = &self.embedder {
            let texts = [request.query.clone()];
            // The call itself runs inside `for_tenant`, so an embedder or a
            // reranker that reads the Tenant before its future starts sees it.
            let embed = async { embedder.embed(&texts, InputKind::Query).await };
            if let Ok(mut done) = for_tenant(share, embed).await
                && done.vectors.len() == 1
            {
                embedding = done.vectors.pop();
            }
        }
        let embedded = embedding.is_some();

        let g = Gather {
            request: &request,
            as_of,
            embedding: embedding.as_deref(),
            candidates: request.limit.saturating_mul(3).min(100),
        };
        let mut tx = caller.transaction(request.tenant).await?;
        let gathered = gather(&mut tx, &g).await;
        let _ = tx.rollback().await;
        let candidates = gathered?;

        let mut order: Vec<usize> = (0..candidates.len()).collect();
        let mut reranked = false;
        if let (Some(reranker), true) = (&self.reranker, candidates.len() > 1) {
            let texts: Vec<String> = candidates.iter().map(|c| c.text.clone()).collect();
            let rerank = async { reranker.rerank(&request.query, &texts).await };
            if let Ok(ranked) = for_tenant(share, rerank).await {
                order = reordered(&ranked, candidates.len());
                reranked = true;
            }
        }

        let mut slots: Vec<Option<ContextRow>> =
            candidates.into_iter().map(|c| Some(c.row)).collect();
        let mut rows: Vec<ContextRow> = Vec::new();
        let mut text = formatter.format(&rows);
        for index in order.into_iter().take(request.limit) {
            let Some(row) = slots[index].take() else {
                continue;
            };
            rows.push(row);
            let trial = formatter.format(&rows);
            if counter.count(&trial) > request.max_tokens {
                rows.pop();
                continue;
            }
            text = trial;
        }
        Ok(Context {
            rows,
            text,
            embedded,
            reranked,
        })
    }
}
