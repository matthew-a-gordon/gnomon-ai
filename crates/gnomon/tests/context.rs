//! Context (#41): `Pipeline::context` embeds the query, runs Search, reranks
//! and fills a token budget with typed rows. The embedder and the reranker are
//! scripted, and the chat models fail the test if they are called, because a
//! request makes no model call but those two.

mod support;

use std::sync::{Arc, Mutex};

use gnomon::embed::{EmbedError, EmbedFuture, Embedded, Embedder, InputKind};
use gnomon::model::{HttpError, ModelClient, ModelFuture, ModelRequest, Models};
use gnomon::pipeline::{
    BytesCounter, ContextRequest, ContextRow, Format, Formatter, KindBrief, Ontology, Pipeline,
    TokenCounter,
};
use gnomon::rerank::{Ranked, RerankError, RerankFuture, Reranker};
use gnomon::{
    AsOf, Bound, DerivedCitation, EdgeId, EpisodeId, NewCommunity, NewSummary, NodeId, Precision,
    Scope, SearchHit, SearchRequest, ValidTime, Versioned,
};
use serde_json::{Value, json};
use support::erasure::{SCOPE, World, at};

const DIM: usize = support::DEFAULT_DIMENSION as usize;

struct NoChat;

impl ModelClient for NoChat {
    fn complete<'a>(&'a self, _: &'a ModelRequest) -> ModelFuture<'a> {
        panic!("context made a chat model call");
    }
}

/// An embedder that answers every text with one fixed vector.
struct Fixed {
    calls: Mutex<Vec<(Vec<String>, InputKind)>>,
    fail: bool,
}

impl Embedder for Fixed {
    fn max_batch(&self) -> usize {
        10
    }
    fn model_name(&self) -> String {
        "fixed".into()
    }
    fn embed<'a>(&'a self, texts: &'a [String], kind: InputKind) -> EmbedFuture<'a> {
        self.calls.lock().unwrap().push((texts.to_vec(), kind));
        let fail = self.fail;
        Box::pin(async move {
            if fail {
                return Err(EmbedError::Status {
                    status: 503,
                    code: None,
                });
            }
            let mut v = vec![0.0; DIM];
            v[0] = 1.0;
            Ok(Embedded {
                vectors: texts.iter().map(|_| v.clone()).collect(),
                usage: None,
            })
        })
    }
}

fn fixed(fail: bool) -> Arc<Fixed> {
    Arc::new(Fixed {
        calls: Mutex::default(),
        fail,
    })
}

/// A reranker that scores a document by a function of its text, or fails.
struct Scored {
    calls: Mutex<Vec<(String, Vec<String>)>>,
    score: Option<fn(&str) -> f64>,
}

impl Reranker for Scored {
    fn rerank<'a>(&'a self, query: &'a str, documents: &'a [String]) -> RerankFuture<'a> {
        self.calls
            .lock()
            .unwrap()
            .push((query.to_owned(), documents.to_vec()));
        let result = match self.score {
            None => Err(RerankError::Http(HttpError::Status {
                status: 500,
                code: None,
            })),
            Some(f) => {
                let mut r: Vec<Ranked> = documents
                    .iter()
                    .enumerate()
                    .map(|(index, d)| Ranked { index, score: f(d) })
                    .collect();
                r.sort_by(|a, b| b.score.total_cmp(&a.score));
                Ok(r)
            }
        };
        Box::pin(async move { result })
    }
}

fn scored(score: Option<fn(&str) -> f64>) -> Arc<Scored> {
    Arc::new(Scored {
        calls: Mutex::default(),
        score,
    })
}

fn pipeline() -> Pipeline {
    Pipeline::new(
        Models::new(Arc::new(NoChat), Arc::new(NoChat)),
        Ontology {
            node_kinds: vec![KindBrief::named("account")],
            edge_kinds: vec![],
        },
    )
}

fn request(w: &World, query: &str, max_tokens: usize) -> ContextRequest {
    let mut r = ContextRequest::new(query, max_tokens);
    r.tenant = Some(w.tenant);
    r.valid_at = Some(at(2025, 1, 1));
    r
}

async fn account(w: &World, name: &str) -> (NodeId, EpisodeId) {
    let e = w.episode(at(2024, 1, 1), None).await;
    let n = w
        .node("account", e, ValidTime::UNKNOWN, json!({ "name": name }))
        .await;
    (n, e)
}

async fn company(w: &World, name: &str, e: EpisodeId) -> NodeId {
    w.node("company", e, ValidTime::UNKNOWN, json!({ "name": name }))
        .await
}

async fn owns(
    w: &World,
    a: NodeId,
    c: NodeId,
    e: EpisodeId,
    vt: ValidTime,
    sentence: &str,
) -> EdgeId {
    let edge = w.edge(a, c, e, vt, json!({})).await;
    let version = w.current_edge_version(edge, at(2025, 1, 1)).await;
    w.store_sentence(version, sentence).await;
    edge
}

fn names(rows: &[ContextRow]) -> Vec<String> {
    rows.iter()
        .map(|r| match r {
            ContextRow::Node(n) => n.name.clone().unwrap(),
            ContextRow::Edge(e) => e.sentence.clone().unwrap(),
            ContextRow::Summary(s) => s.content.clone(),
            ContextRow::Community(c) => c.content.clone(),
        })
        .collect()
}

#[tokio::test]
async fn the_reranker_orders_the_rows_and_a_failed_reranker_leaves_the_fused_order() {
    let w = World::new().await;
    for name in ["gizmo one", "gizmo two", "gizmo three"] {
        account(&w, name).await;
    }
    let by_length = scored(Some(|d| d.len() as f64));
    let ranked = pipeline()
        .with_reranker(by_length.clone())
        .context(&w.caller(), request(&w, "gizmo", 10_000))
        .await
        .unwrap();
    assert!(ranked.reranked);
    assert_eq!(
        names(&ranked.rows),
        ["gizmo three", "gizmo one", "gizmo two"]
    );
    assert_eq!(by_length.calls.lock().unwrap()[0].0, "gizmo");

    let none = pipeline()
        .context(&w.caller(), request(&w, "gizmo", 10_000))
        .await
        .unwrap();
    let broken = pipeline()
        .with_reranker(scored(None))
        .context(&w.caller(), request(&w, "gizmo", 10_000))
        .await
        .unwrap();
    assert!(!none.reranked && !broken.reranked);
    assert_eq!(none.rows, broken.rows);
    let mut fused = names(&none.rows);
    fused.sort();
    assert_eq!(fused, ["gizmo one", "gizmo three", "gizmo two"]);
}

/// A reranker that returns the indexes it was given, whatever the documents.
struct Listed(Vec<usize>);

impl Reranker for Listed {
    fn rerank<'a>(&'a self, _query: &'a str, _documents: &'a [String]) -> RerankFuture<'a> {
        let ranked = self
            .0
            .iter()
            .map(|&index| Ranked { index, score: 1.0 })
            .collect();
        Box::pin(async move { Ok(ranked) })
    }
}

#[tokio::test]
async fn a_reranked_index_named_twice_or_out_of_range_is_skipped_and_the_rest_follow_in_fused_order()
 {
    let w = World::new().await;
    for name in ["gizmo one", "gizmo two", "gizmo three"] {
        account(&w, name).await;
    }
    let fused = names(
        &pipeline()
            .context(&w.caller(), request(&w, "gizmo", 10_000))
            .await
            .unwrap()
            .rows,
    );
    assert_eq!(fused.len(), 3, "{fused:?}");

    // The last candidate twice, then one past the end.
    let context = pipeline()
        .with_reranker(Arc::new(Listed(vec![2, 2, 3])))
        .context(&w.caller(), request(&w, "gizmo", 10_000))
        .await
        .unwrap();

    assert!(context.reranked);
    assert_eq!(
        names(&context.rows),
        [fused[2].clone(), fused[0].clone(), fused[1].clone()]
    );
}

#[tokio::test]
async fn one_candidate_is_not_reranked() {
    let w = World::new().await;
    account(&w, "solitary").await;
    let reranker = scored(Some(|_| 1.0));

    let context = pipeline()
        .with_reranker(reranker.clone())
        .context(&w.caller(), request(&w, "solitary", 10_000))
        .await
        .unwrap();

    assert_eq!(names(&context.rows), ["solitary"]);
    assert!(!context.reranked);
    assert!(reranker.calls.lock().unwrap().is_empty());
}

#[tokio::test]
async fn the_reranker_sees_the_top_three_times_the_limit_and_the_limit_caps_the_rows() {
    let w = World::new().await;
    for i in 0..8 {
        account(&w, &format!("widget {i}")).await;
    }
    let reranker = scored(Some(|_| 1.0));
    let mut r = request(&w, "widget", 100_000);
    r.limit = 2;

    let context = pipeline()
        .with_reranker(reranker.clone())
        .context(&w.caller(), r)
        .await
        .unwrap();

    assert_eq!(reranker.calls.lock().unwrap()[0].1.len(), 6);
    assert_eq!(context.rows.len(), 2);
}

#[tokio::test]
async fn rows_are_added_in_rank_order_and_one_that_does_not_fit_is_skipped_whole() {
    let w = World::new().await;
    let (_, e) = account(&w, "alpha short").await;
    let long = format!("alpha {}", "long ".repeat(60));
    w.node(
        "account",
        e,
        ValidTime::UNKNOWN,
        json!({ "name": long.trim() }),
    )
    .await;
    account(&w, "alpha tiny").await;
    // The reranker puts the long row second.
    let reranker = scored(Some(|d| {
        if d.contains("tiny") {
            9.0
        } else if d.contains("long") {
            8.0
        } else {
            7.0
        }
    }));
    let json = |r: ContextRequest| ContextRequest {
        format: Some(Format::JsonCompact),
        ..r
    };
    let all = pipeline()
        .with_reranker(reranker.clone())
        .context(&w.caller(), json(request(&w, "alpha", 100_000)))
        .await
        .unwrap();
    assert_eq!(all.rows.len(), 3);
    assert!(names(&all.rows)[1].starts_with("alpha long"));

    // A budget for the other two rows and the brackets, short of the long one.
    let small: Vec<ContextRow> = vec![all.rows[0].clone(), all.rows[2].clone()];
    assert!(names(&all.rows)[1].starts_with("alpha long"));
    let budget = BytesCounter.count(&serde_json::to_string(&small).unwrap());
    let fitted = pipeline()
        .with_reranker(reranker)
        .context(&w.caller(), json(request(&w, "alpha", budget)))
        .await
        .unwrap();

    assert_eq!(fitted.rows, small);
    // The text holds exactly the rows, in the same order (ADR-0016).
    let parsed: Vec<Value> = serde_json::from_str(&fitted.text).unwrap();
    let expected: Vec<Value> = small
        .iter()
        .map(|r| serde_json::to_value(r).unwrap())
        .collect();
    assert_eq!(parsed, expected);
    assert!(BytesCounter.count(&fitted.text) <= budget);
}

struct Words;
impl TokenCounter for Words {
    fn count(&self, text: &str) -> usize {
        text.split_whitespace().count()
    }
}

#[tokio::test]
async fn a_token_counter_replaces_the_bytes_estimate() {
    let w = World::new().await;
    account(&w, "omega").await;
    // The array "[]" is one word, and so is a row with no white space in it,
    // plus one for the comma.
    let json = |max| {
        let mut r = request(&w, "omega", max);
        r.format = Some(Format::JsonCompact);
        r
    };
    let counted = pipeline()
        .with_token_counter(Arc::new(Words))
        .context(&w.caller(), json(3))
        .await
        .unwrap();
    assert_eq!(counted.rows.len(), 1);
    // A counter the consumer shares counts as the counter it holds: the
    // Markdown of the row is more than three words.
    let shared = Arc::new(Words);
    let over = pipeline()
        .with_token_counter(Arc::new(shared.clone()))
        .context(&w.caller(), request(&w, "omega", 3))
        .await
        .unwrap();
    assert!(over.rows.is_empty(), "{:?}", over.rows);
    let bytes = pipeline().context(&w.caller(), json(3)).await.unwrap();
    assert!(bytes.rows.is_empty());
    assert_eq!(bytes.text, "[]");
}

#[tokio::test]
async fn the_query_is_embedded_as_a_query_and_a_failed_embedding_searches_by_text() {
    let w = World::new().await;
    account(&w, "sigma").await;
    let embedder = fixed(false);
    let context = pipeline()
        .with_embedder(embedder.clone())
        .context(&w.caller(), request(&w, "sigma", 10_000))
        .await
        .unwrap();
    assert!(context.embedded);
    assert_eq!(
        embedder.calls.lock().unwrap().clone(),
        vec![(vec!["sigma".to_owned()], InputKind::Query)]
    );
    assert_eq!(names(&context.rows), ["sigma"]);

    let context = pipeline()
        .with_embedder(fixed(true))
        .context(&w.caller(), request(&w, "sigma", 10_000))
        .await
        .unwrap();
    assert!(!context.embedded);
    assert_eq!(names(&context.rows), ["sigma"]);
}

#[tokio::test]
async fn an_edge_row_has_endpoint_names_valid_time_with_precision_and_the_uncertain_marker() {
    let w = World::new().await;
    let (a, e) = account(&w, "Jo").await;
    let c = company(&w, "Acme", e).await;
    let vt = ValidTime {
        from: Bound::Period {
            at: at(2024, 3, 1),
            precision: Precision::Month,
        },
        to: Bound::Unknown,
    };
    owns(&w, a, c, e, vt, "Jo owns Acme").await;
    let mut r = request(&w, "owns", 10_000);
    r.valid_at = Some(at(2024, 3, 15));

    let context = pipeline().context(&w.caller(), r).await.unwrap();

    let value = serde_json::to_value(&context.rows).unwrap();
    assert_eq!(value.as_array().unwrap().len(), 1, "{value}");
    let row = &value[0];
    assert_eq!(row["type"], "edge");
    assert_eq!(row["source_name"], "Jo");
    assert_eq!(row["target_name"], "Acme");
    assert_eq!(row["kind"], "owns");
    assert_eq!(row["uncertain"], true);
    assert_eq!(row["valid_from"]["precision"], "month");
    assert_eq!(
        row["valid_to"],
        json!({ "at": null, "precision": "unknown" })
    );
    assert!(
        row["valid_from"]["at"]
            .as_str()
            .unwrap()
            .starts_with("2024-03-01")
    );
    assert!(row.get("citations").is_none(), "{row}");
}

#[tokio::test]
async fn citations_appear_only_when_asked_and_name_episodes_without_their_text() {
    let w = World::new().await;
    let (a, e) = account(&w, "Jo").await;
    let c = company(&w, "Acme", e).await;
    owns(&w, a, c, e, ValidTime::UNKNOWN, "Jo owns Acme").await;
    let mut r = request(&w, "owns", 10_000);
    r.include_citations = true;

    let context = pipeline().context(&w.caller(), r).await.unwrap();

    let value = serde_json::to_value(&context.rows).unwrap();
    assert_eq!(value[0]["type"], "edge");
    assert!(value[0]["citations"].is_array(), "{value}");
    assert!(!context.text.contains("an Episode"));

    let mut r = request(&w, "Jo", 10_000);
    r.include_citations = true;
    let node = pipeline().context(&w.caller(), r).await.unwrap();
    let node = node
        .rows
        .iter()
        .find(|r| matches!(r, ContextRow::Node(n) if n.name.as_deref() == Some("Jo")))
        .map(|r| serde_json::to_value(r).unwrap())
        .expect("a Node row for Jo");
    assert_eq!(
        node["citations"][0]["episode"].as_str().unwrap(),
        e.0.to_string()
    );

    // A Summary and a Community cite the Episodes they were derived from.
    w.caller()
        .write_summary(
            w.tenant,
            &NewSummary {
                scope: Scope::new(SCOPE),
                node: a,
                content: "Jo summary prose".into(),
                as_of_valid: at(2024, 6, 1),
                citations: vec![DerivedCitation::of(e)],
            },
        )
        .await
        .unwrap();
    w.caller()
        .write_community(
            w.tenant,
            &NewCommunity {
                scope: Scope::new(SCOPE),
                replaces: vec![],
                inherits: None,
                members: vec![a, c],
                content: "Jo community prose".into(),
                as_of_valid: at(2024, 6, 1),
                citations: vec![DerivedCitation::of(e)],
            },
        )
        .await
        .unwrap();
    for include_citations in [true, false] {
        let mut r = request(&w, "prose", 10_000);
        r.include_citations = include_citations;
        let derived = pipeline().context(&w.caller(), r).await.unwrap();
        let value = serde_json::to_value(&derived.rows).unwrap();
        let rows = value.as_array().unwrap();
        for kind in ["summary", "community"] {
            let row = rows
                .iter()
                .find(|r| r["type"] == kind)
                .unwrap_or_else(|| panic!("a {kind} row: {value}"));
            if include_citations {
                assert_eq!(
                    row["citations"],
                    json!([{ "episode": e.0.to_string(), "property": null, "place": null }]),
                    "{row}"
                );
            } else {
                assert!(row.get("citations").is_none(), "{row}");
            }
        }
    }
}

#[tokio::test]
async fn the_reranker_reads_a_name_with_the_opening_of_its_summary_and_a_summarys_own_text() {
    let w = World::new().await;
    let (a, e) = account(&w, "Quasar").await;
    let long = format!("Quasar {}", "x".repeat(1000));
    w.caller()
        .write_summary(
            w.tenant,
            &NewSummary {
                scope: Scope::new(SCOPE),
                node: a,
                content: long.clone(),
                as_of_valid: at(2024, 6, 1),
                citations: vec![DerivedCitation::of(e)],
            },
        )
        .await
        .unwrap();
    w.caller()
        .write_community(
            w.tenant,
            &NewCommunity {
                scope: Scope::new(SCOPE),
                replaces: vec![],
                inherits: None,
                members: vec![a],
                content: "Quasar community prose".into(),
                as_of_valid: at(2024, 6, 1),
                citations: vec![DerivedCitation::of(e)],
            },
        )
        .await
        .unwrap();
    let reranker = scored(Some(|_| 1.0));

    let context = pipeline()
        .with_reranker(reranker.clone())
        .context(&w.caller(), request(&w, "Quasar", 100_000))
        .await
        .unwrap();

    let docs = reranker.calls.lock().unwrap()[0].1.clone();
    assert_eq!(docs.len(), 3, "{docs:?}");
    assert!(docs.contains(&long));
    assert!(docs.contains(&"Quasar community prose".to_owned()));
    let node_doc = docs.iter().find(|d| d.starts_with("Quasar:")).unwrap();
    assert!(
        node_doc.len() < 400 && node_doc.len() > 100,
        "{}",
        node_doc.len()
    );
    let kinds: Vec<String> = serde_json::to_value(&context.rows)
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|r| r["type"].as_str().unwrap().to_owned())
        .collect();
    for k in ["node", "summary", "community"] {
        assert!(kinds.contains(&k.to_owned()), "{kinds:?}");
    }
}

#[tokio::test]
async fn nodes_joined_by_a_current_same_as_edge_are_one_entry() {
    let w = World::new().await;
    let (x, e) = account(&w, "Quill pen").await;
    let (y, _) = account(&w, "Quill feather").await;
    w.caller()
        .create_edge(
            &gnomon::NewEdge {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: "same_as".into(),
                source: x,
                target: y,
            },
            &gnomon::Patch::new(e, ValidTime::UNKNOWN, serde_json::Map::new()),
        )
        .await
        .unwrap();

    let context = pipeline()
        .context(&w.caller(), request(&w, "quill", 100_000))
        .await
        .unwrap();

    assert_eq!(context.rows.len(), 1, "{:?}", context.rows);
    let ContextRow::Node(entry) = &context.rows[0] else {
        panic!("{:?}", context.rows)
    };
    assert_eq!(entry.same_as.len(), 1);
    let both = [entry.name.clone().unwrap(), entry.same_as[0].clone()];
    assert!(both.contains(&"Quill pen".to_owned()) && both.contains(&"Quill feather".to_owned()));
}

#[tokio::test]
async fn nodes_joined_by_same_as_edges_are_one_entry_under_the_best_ranked_naming_each_other_once()
{
    let w = World::new().await;
    let mut nodes = Vec::new();
    let mut episode = None;
    for name in ["Quill pen", "Quill feather", "Quill nib", "Quill stand"] {
        let (node, e) = account(&w, name).await;
        nodes.push((node, name.to_owned()));
        episode = Some(e);
    }
    let episode = episode.unwrap();
    let [p, f, n, s] = [nodes[0].0, nodes[1].0, nodes[2].0, nodes[3].0];
    // Not every pair is joined, so an entry can absorb a Node before it is
    // itself absorbed into a better ranked one.
    for (x, y) in [(f, n), (s, p), (s, f)] {
        w.caller()
            .create_edge(
                &gnomon::NewEdge {
                    tenant: Some(w.tenant),
                    scope: Scope::new(SCOPE),
                    kind: "same_as".into(),
                    source: x,
                    target: y,
                },
                &gnomon::Patch::new(episode, ValidTime::UNKNOWN, serde_json::Map::new()),
            )
            .await
            .unwrap();
    }
    // The order Search gives the four, as `context` searches.
    let mut hits = w
        .caller()
        .search(
            w.tenant,
            &SearchRequest::text("quill", AsOf::current(at(2025, 1, 1))),
            30,
        )
        .await
        .unwrap();
    hits.sort_by_key(|h| h.rank);
    let ranked: Vec<NodeId> = hits
        .iter()
        .filter_map(|h| match h.hit {
            SearchHit::Version {
                of: Versioned::Node(node),
                ..
            } => Some(node),
            _ => None,
        })
        .collect();
    assert_eq!(ranked.len(), 4, "{hits:?}");

    let context = pipeline()
        .context(&w.caller(), request(&w, "quill", 100_000))
        .await
        .unwrap();

    assert_eq!(context.rows.len(), 1, "{:?}", context.rows);
    let ContextRow::Node(entry) = &context.rows[0] else {
        panic!("{:?}", context.rows)
    };
    assert_eq!(
        entry.node,
        ranked[0].0.to_string(),
        "the best ranked is the entry"
    );
    let mut others: Vec<String> = nodes
        .iter()
        .filter(|(node, _)| *node != ranked[0])
        .map(|(_, name)| name.clone())
        .collect();
    others.sort();
    assert_eq!(entry.same_as, others, "each other Node once");
}

#[tokio::test]
async fn two_groups_joined_by_same_as_edges_stay_two_entries() {
    let w = World::new().await;
    let mut nodes = Vec::new();
    let mut episode = None;
    for name in ["Quill pen", "Quill feather", "Quill nib", "Quill stand"] {
        let (node, e) = account(&w, name).await;
        nodes.push((node, name.to_owned()));
        episode = Some(e);
    }
    let episode = episode.unwrap();
    let pairs = [(nodes[0].0, nodes[2].0), (nodes[1].0, nodes[3].0)];
    for (x, y) in pairs {
        w.caller()
            .create_edge(
                &gnomon::NewEdge {
                    tenant: Some(w.tenant),
                    scope: Scope::new(SCOPE),
                    kind: "same_as".into(),
                    source: x,
                    target: y,
                },
                &gnomon::Patch::new(episode, ValidTime::UNKNOWN, serde_json::Map::new()),
            )
            .await
            .unwrap();
    }
    let mut hits = w
        .caller()
        .search(
            w.tenant,
            &SearchRequest::text("quill", AsOf::current(at(2025, 1, 1))),
            30,
        )
        .await
        .unwrap();
    hits.sort_by_key(|h| h.rank);
    let ranked: Vec<NodeId> = hits
        .iter()
        .filter_map(|h| match h.hit {
            SearchHit::Version {
                of: Versioned::Node(node),
                ..
            } => Some(node),
            _ => None,
        })
        .collect();
    assert_eq!(ranked.len(), 4, "{hits:?}");
    let pos = |n: NodeId| ranked.iter().position(|r| *r == n).unwrap();
    // Each pair in rank order, the pair with the best ranked Node first.
    let mut groups: Vec<(NodeId, NodeId)> = pairs
        .iter()
        .map(|&(x, y)| if pos(x) < pos(y) { (x, y) } else { (y, x) })
        .collect();
    groups.sort_by_key(|g| pos(g.0));
    // The first pair's second Node ranks below the second pair's entry, so
    // the first pair is visited again after the second is joined.
    assert!(pos(groups[0].1) > pos(groups[1].0), "{ranked:?}");

    let context = pipeline()
        .context(&w.caller(), request(&w, "quill", 100_000))
        .await
        .unwrap();

    let name = |n: NodeId| nodes.iter().find(|(m, _)| *m == n).unwrap().1.clone();
    let entries: Vec<(String, Vec<String>)> = context
        .rows
        .iter()
        .filter_map(|r| match r {
            ContextRow::Node(n) => Some((n.node.clone(), n.same_as.clone())),
            _ => None,
        })
        .collect();
    assert_eq!(
        entries,
        groups
            .iter()
            .map(|g| (g.0.0.to_string(), vec![name(g.1)]))
            .collect::<Vec<_>>(),
        "{:?}",
        context.rows
    );
}

#[tokio::test]
async fn center_nodes_seed_the_neighbourhood_and_a_past_known_at_reads_the_past() {
    let w = World::new().await;
    let (a, e) = account(&w, "Seedling").await;
    let c = company(&w, "Neighbour", e).await;
    owns(&w, a, c, e, ValidTime::UNKNOWN, "connects them").await;
    let mut r = request(&w, "zzzz", 100_000);
    r.center_nodes = vec![a];
    let seeded = pipeline().context(&w.caller(), r).await.unwrap();
    assert!(
        names(&seeded.rows).contains(&"connects them".to_owned()),
        "{:?}",
        seeded.rows
    );

    let mut before = request(&w, "Seedling", 100_000);
    before.known_at = Some(at(2000, 1, 1));
    let none = pipeline().context(&w.caller(), before).await.unwrap();
    assert!(none.rows.is_empty());
}

#[tokio::test]
async fn the_default_text_is_markdown_and_a_request_can_name_another_built_in() {
    let w = World::new().await;
    let (a, e) = account(&w, "Jo").await;
    let c = company(&w, "Acme", e).await;
    owns(&w, a, c, e, ValidTime::UNKNOWN, "Jo owns Acme").await;
    let mut r = request(&w, "owns", 10_000);

    let default = pipeline().context(&w.caller(), r.clone()).await.unwrap();
    assert!(
        default.text.starts_with("### owns\n\n| edge |"),
        "{}",
        default.text
    );
    assert!(default.text.contains("Jo owns Acme"));

    r.format = Some(Format::Toon);
    let toon = pipeline().context(&w.caller(), r.clone()).await.unwrap();
    assert!(toon.text.starts_with("owns[1]{edge,source,"));
    assert_eq!(toon.rows, default.rows);

    r.format = None;
    let json = pipeline()
        .with_formatter(Format::JsonPretty.formatter())
        .context(&w.caller(), r)
        .await
        .unwrap();
    assert!(json.text.starts_with("[\n  {"));
}

/// A formatter of one line for each row, with a header.
struct Lines;

impl Formatter for Lines {
    fn format(&self, rows: &[ContextRow]) -> String {
        let mut out = String::from("HEADER-OF-FIFTY-WORDS");
        for row in rows {
            if let ContextRow::Node(n) = row {
                out.push_str(&format!("\nnode {}", n.name.clone().unwrap()));
            }
        }
        out
    }
}

#[tokio::test]
async fn the_budget_is_spent_on_the_chosen_formatters_own_text() {
    let w = World::new().await;
    account(&w, "beta one").await;
    account(&w, "beta two").await;
    let header = Words.count("HEADER-OF-FIFTY-WORDS");
    let pipeline = || {
        pipeline()
            .with_token_counter(Arc::new(Words))
            .with_formatter(Arc::new(Lines))
    };

    // The header and one row, "node beta one", are four words.
    let one = pipeline()
        .context(&w.caller(), request(&w, "beta", header + 2 + 2))
        .await
        .unwrap();
    assert_eq!(one.rows.len(), 1);
    assert_eq!(one.text.lines().count(), 2);

    let none = pipeline()
        .context(&w.caller(), request(&w, "beta", header + 1))
        .await
        .unwrap();
    assert!(none.rows.is_empty());
    assert_eq!(none.text, "HEADER-OF-FIFTY-WORDS");

    let both = pipeline()
        .context(&w.caller(), request(&w, "beta", 100))
        .await
        .unwrap();
    assert_eq!(both.rows.len(), 2);
}
