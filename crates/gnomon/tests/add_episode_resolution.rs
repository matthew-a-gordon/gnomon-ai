//! Resolution inside `add_episode` (#31, ADR-0012): a mention that names a
//! Node the graph has resolves to it, and a new name creates a Node. The
//! model is a scripted client, so the suite needs no network and no key.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gnomon::embed::{EmbedError, EmbedFuture, Embedded, Embedder, InputKind};
use gnomon::model::{
    AttemptBudget, ModelClient, ModelFuture, ModelReply, ModelRequest, Models, ReplyUsage,
};
use gnomon::pipeline::{AddEpisode, KindBrief, Ontology, Pipeline, StageReport, Timing};
use gnomon::{
    AsOf, DIFFERENT_FROM_KIND, DerivedCitation, Direction, NewSummary, NodeId, Scope, Traversal,
    ValidTime,
};
use serde_json::{Value, json};
use support::erasure::{SCOPE, World, at};

/// Answers mention, Edge and judgement calls from what a test sets.
struct Script {
    requests: Mutex<Vec<ModelRequest>>,
    mentions: Vec<(&'static str, &'static str)>,
    judgement: Mutex<Value>,
}

impl Script {
    fn new(mentions: Vec<(&'static str, &'static str)>, judgement: Value) -> Arc<Self> {
        Arc::new(Script {
            requests: Mutex::default(),
            mentions,
            judgement: Mutex::new(judgement),
        })
    }

    fn judgements(&self) -> Vec<ModelRequest> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.schema["properties"].get("judgements").is_some())
            .cloned()
            .collect()
    }

    fn models(self: &Arc<Self>) -> Models {
        Models::new(self.clone(), self.clone()).with_budget(AttemptBudget {
            retries: 0,
            first_wait: Duration::ZERO,
            longest_wait: Duration::ZERO,
        })
    }
}

impl ModelClient for Script {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        self.requests.lock().unwrap().push(request.clone());
        let text = if request.schema["properties"].get("mentions").is_some() {
            let list: Vec<Value> = self
                .mentions
                .iter()
                .map(|(name, kind)| json!({ "name": name, "kind": kind }))
                .collect();
            json!({ "mentions": list })
        } else if request.schema["properties"].get("judgements").is_some() {
            self.judgement.lock().unwrap().clone()
        } else if request.schema["properties"].get("nodes").is_some() {
            json!({ "nodes": [] })
        } else {
            // Every Node the Episode names is owned by the first account.
            json!({ "edges": [{
                "source": 0, "target": 1, "kind": "owns",
                "valid_from": { "value": "", "precision": "unknown" },
                "valid_to": { "value": "", "precision": "unknown" }
            }] })
        }
        .to_string();
        Box::pin(async move { Ok(ModelReply::new(text)) })
    }
}

fn ontology() -> Ontology {
    Ontology {
        node_kinds: vec![
            KindBrief::new("account", "A customer's account"),
            KindBrief::new("company", "A registered company"),
        ],
        edge_kinds: vec![KindBrief::new("owns", "An account owns a company")],
    }
}

fn fast() -> Timing {
    Timing {
        stage_deadline: Duration::from_secs(20),
        lease_margin: Duration::from_secs(20),
        poll_interval: Duration::from_millis(20),
        max_attempts: 1,
        conflict_reruns: 3,
        conflict_backoff: Duration::from_millis(5),
    }
}

fn request(w: &World, text: &str) -> AddEpisode {
    let mut r = AddEpisode::new(Scope::new(SCOPE), text, at(2024, 3, 1));
    r.tenant = Some(w.tenant);
    r
}

async fn seed(w: &World, kind: &str, values: Value) -> NodeId {
    let episode = w.episode(at(2024, 1, 1), None).await;
    w.node(kind, episode, ValidTime::UNKNOWN, values).await
}

async fn nodes(w: &World) -> i64 {
    w.db.admin()
        .await
        .query_one("select count(*) from gnomon.node", &[])
        .await
        .unwrap()
        .get(0)
}

async fn aliases(w: &World, node: NodeId) -> Vec<String> {
    let v = w.read(node, at(2024, 3, 1)).await.unwrap();
    v.values
        .get("aliases")
        .and_then(Value::as_array)
        .map(|a| a.iter().map(|s| s.as_str().unwrap().to_owned()).collect())
        .unwrap_or_default()
}

async fn different_from(w: &World, node: NodeId) -> Vec<NodeId> {
    let mut tx = w.caller().transaction(Some(w.tenant)).await.unwrap();
    let steps = tx
        .traverse(
            node,
            AsOf::current(at(2024, 3, 1)),
            &Traversal {
                direction: Direction::Both,
                kinds: vec![DIFFERENT_FROM_KIND.into()],
            },
        )
        .await
        .unwrap();
    tx.rollback().await.unwrap();
    steps.into_iter().map(|s| s.neighbour).collect()
}

fn node_ids(report: &StageReport) -> Vec<NodeId> {
    let StageReport::Written(write) = report else {
        panic!("{report:?}")
    };
    write.nodes.iter().map(|(id, _)| *id).collect()
}

#[tokio::test]
async fn one_exact_match_resolves_with_no_model_call_and_adds_no_alias() {
    let w = World::new().await;
    let acme = seed(
        &w,
        "company",
        json!({ "name": "Acme Ltd", "aliases": ["ACME"] }),
    )
    .await;
    let model = Script::new(vec![("Jo", "account"), ("acme", "company")], json!({}));
    let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast());

    let result = pipeline
        .add_episode(&w.caller(), request(&w, "Jo owns acme."))
        .await
        .unwrap();

    // The Alias "ACME" matches "acme" exactly, ignoring case.
    let ids = node_ids(&result.stages[0].report);
    assert_eq!(ids[1], acme);
    assert!(model.judgements().is_empty(), "no judgement call");
    assert_eq!(nodes(&w).await, 2, "Jo is new, acme is not");
    assert_eq!(aliases(&w, acme).await, vec!["ACME".to_owned()]);
    // The Edge joins the resolved Node.
    let Some(StageReport::Written(write)) = result.stages.first().map(|s| &s.report) else {
        panic!()
    };
    assert_eq!(write.edges.len(), 1);
}

#[tokio::test]
async fn other_mentions_are_judged_in_one_call_with_their_top_candidates_aliases_and_summaries() {
    let w = World::new().await;
    let a = seed(
        &w,
        "company",
        json!({ "name": "Acme Limited", "aliases": ["Acme Co"] }),
    )
    .await;
    let b = seed(&w, "company", json!({ "name": "Acme Holdings" })).await;
    // A Node of another Kind is not a candidate for a company.
    seed(&w, "account", json!({ "name": "Acme account" })).await;
    let episode = w.episode(at(2024, 1, 1), None).await;
    w.caller()
        .write_summary(
            w.tenant,
            &NewSummary {
                scope: Scope::new(SCOPE),
                node: a,
                content: "Acme Limited makes anvils. ".repeat(20),
                as_of_valid: at(2024, 3, 1),
                citations: vec![DerivedCitation::of(episode)],
            },
        )
        .await
        .unwrap();
    let model = Script::new(
        vec![
            ("Acme Ltd", "company"),
            ("Initech", "company"),
            ("Jo", "account"),
        ],
        json!({ "judgements": [{ "mention": 0, "decision": "same", "candidate": 0 }] }),
    );
    let pipeline = Pipeline::new(model.models(), ontology())
        .with_resolution(gnomon::pipeline::ResolutionSettings {
            summary_opening: 40,
            ..Default::default()
        })
        .with_timing(fast());

    pipeline
        .add_episode(&w.caller(), request(&w, "Jo owns Acme Ltd and Initech."))
        .await
        .unwrap();

    let calls = model.judgements();
    assert_eq!(calls.len(), 1, "one batched call for the Episode");
    let input = &calls[0].messages[0].text;
    assert!(input.contains("Acme Limited"), "{input}");
    assert!(input.contains("Acme Holdings"), "{input}");
    assert!(input.contains("Acme Co"), "the candidate's Alias: {input}");
    assert!(input.contains("Acme Limited makes anvils."), "{input}");
    assert!(
        !input.contains(&"Acme Limited makes anvils. ".repeat(3)),
        "only the opening of the Summary: {input}"
    );
    assert!(!input.contains("Acme account"));
    // Initech has no candidate, so it is not sent.
    assert!(!input.contains("\"Initech\""), "{input}");
    let _ = b;
    // The confirmed match adds the mention as an Alias.
    let mut got = aliases(&w, a).await;
    got.sort();
    assert_eq!(got, vec!["Acme Co".to_owned(), "Acme Ltd".to_owned()]);
    // Initech and Jo are new: 3 seeded + 2.
    assert_eq!(nodes(&w).await, 5);
}

#[tokio::test]
async fn a_doubtful_answer_creates_a_new_node_and_records_nothing() {
    let w = World::new().await;
    let a = seed(&w, "company", json!({ "name": "Acme Limited" })).await;
    let model = Script::new(
        vec![("Acme Ltd", "company"), ("Jo", "account")],
        json!({ "judgements": [{ "mention": 0, "decision": "unsure", "candidate": 0 }] }),
    );
    let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast());

    let result = pipeline
        .add_episode(&w.caller(), request(&w, "Jo owns Acme Ltd."))
        .await
        .unwrap();

    let ids = node_ids(&result.stages[0].report);
    assert_ne!(ids[0], a);
    assert_eq!(nodes(&w).await, 3);
    assert!(aliases(&w, a).await.is_empty());
    assert!(different_from(&w, a).await.is_empty());
}

#[tokio::test]
async fn a_reply_that_names_no_such_candidate_is_doubt() {
    // Acme Limited is the only candidate, so 1 is one past the last.
    for candidate in [9, 1] {
        let w = World::new().await;
        let a = seed(&w, "company", json!({ "name": "Acme Limited" })).await;
        let model = Script::new(
            vec![("Acme Ltd", "company")],
            json!({ "judgements": [{ "mention": 0, "decision": "same", "candidate": candidate }] }),
        );
        let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast());

        let result = pipeline
            .add_episode(&w.caller(), request(&w, "Acme Ltd."))
            .await
            .unwrap();

        assert!(result.is_complete(), "{candidate}: {:?}", result.stages);
        assert_eq!(nodes(&w).await, 2, "{candidate}");
        assert!(aliases(&w, a).await.is_empty(), "{candidate}");
    }
}

#[tokio::test]
async fn a_judged_match_that_already_holds_the_mention_as_its_name_or_an_alias_gains_no_alias() {
    // Two Nodes match "Acme" exactly, one by name and one by Alias, so the
    // model judges between them.
    for candidate in [0, 1] {
        let w = World::new().await;
        let named = seed(&w, "company", json!({ "name": "Acme" })).await;
        let aliased = seed(
            &w,
            "company",
            json!({ "name": "Acme Limited", "aliases": ["Acme"] }),
        )
        .await;
        let model = Script::new(
            vec![("Acme", "company")],
            json!({ "judgements": [{ "mention": 0, "decision": "same", "candidate": candidate }] }),
        );
        let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast());

        let result = pipeline
            .add_episode(&w.caller(), request(&w, "Acme."))
            .await
            .unwrap();

        assert_eq!(model.judgements().len(), 1, "{candidate}");
        let StageReport::Written(write) = &result.stages[0].report else {
            panic!("{:?}", result.stages)
        };
        assert_eq!(write.nodes.len(), 1, "{candidate}");
        assert!([named, aliased].contains(&write.nodes[0].0), "{candidate}");
        assert_eq!(
            write.nodes[0].1,
            gnomon::WriteStatus::Unchanged,
            "{candidate}"
        );
        assert!(aliases(&w, named).await.is_empty(), "{candidate}");
        assert_eq!(
            aliases(&w, aliased).await,
            vec!["Acme".to_owned()],
            "{candidate}"
        );
        assert_eq!(nodes(&w).await, 2, "{candidate}");
    }
}

#[tokio::test]
async fn a_rejected_candidate_above_the_threshold_is_recorded_different_from_and_not_proposed_again()
 {
    let w = World::new().await;
    let a = seed(&w, "company", json!({ "name": "Acme Limited" })).await;
    let model = Script::new(
        vec![("Acme Ltd", "company")],
        json!({ "judgements": [{ "mention": 0, "decision": "different", "candidate": 0 }] }),
    );
    let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast());

    let first = pipeline
        .add_episode(&w.caller(), request(&w, "Acme Ltd, the other one."))
        .await
        .unwrap();

    let new = node_ids(&first.stages[0].report)[0];
    assert_ne!(new, a);
    assert_eq!(different_from(&w, new).await, vec![a]);
    assert_eq!(
        different_from(&w, a).await,
        vec![new],
        "it has no direction"
    );

    // The same name again resolves to the new Node with no call.
    let again = pipeline
        .add_episode(&w.caller(), request(&w, "Acme Ltd again."))
        .await
        .unwrap();
    assert_eq!(node_ids(&again.stages[0].report)[0], new);
    assert_eq!(model.judgements().len(), 1);

    // A third spelling finds both Nodes. They are marked different, so
    // the model is shown only the one the mention is closer to.
    let third = Script::new(
        vec![("Acme Ltd.", "company"), ("Zed", "account")],
        json!({ "judgements": [{ "mention": 0, "decision": "unsure", "candidate": 0 }] }),
    );
    let pipeline = Pipeline::new(third.models(), ontology()).with_timing(fast());
    // "Acme Ltd." normalises to no exact match: the trailing dot differs.
    pipeline
        .add_episode(&w.caller(), request(&w, "Zed owns Acme Ltd."))
        .await
        .unwrap();
    let calls = third.judgements();
    assert_eq!(calls.len(), 1);
    let sent: Value = serde_json::from_str(
        calls[0].messages[0]
            .text
            .split("The mentions:\n")
            .nth(1)
            .unwrap(),
    )
    .unwrap();
    assert_eq!(sent[0]["candidates"].as_array().unwrap().len(), 1, "{sent}");
}

#[tokio::test]
async fn a_rejected_candidate_below_the_threshold_is_not_recorded() {
    let w = World::new().await;
    let a = seed(&w, "company", json!({ "name": "Acme Limited" })).await;
    let model = Script::new(
        vec![("Acme Ltd", "company")],
        json!({ "judgements": [{ "mention": 0, "decision": "different", "candidate": 0 }] }),
    );
    let pipeline = Pipeline::new(model.models(), ontology())
        .with_resolution(gnomon::pipeline::ResolutionSettings {
            different_from_score: 1.0,
            ..Default::default()
        })
        .with_timing(fast());

    let result = pipeline
        .add_episode(&w.caller(), request(&w, "Acme Ltd."))
        .await
        .unwrap();

    assert_eq!(nodes(&w).await, 2);
    assert!(different_from(&w, a).await.is_empty());
    let new = node_ids(&result.stages[0].report)[0];
    assert!(different_from(&w, new).await.is_empty());
}

const DIM: usize = support::DEFAULT_DIMENSION as usize;

/// The vector the scripted embedder gives the name "Hooli", and the one the
/// seeded Node's name has stored: the two names share no word.
fn hooli() -> Vec<f32> {
    let mut v = vec![0.0; DIM];
    v[0] = 1.0;
    v
}

/// An embedder that maps "Hooli" to [`hooli`] and every other text to a
/// vector far from it, keeps its calls and fails when told to.
struct Names {
    calls: Mutex<Vec<(Vec<String>, InputKind)>>,
    fail: bool,
}

impl Names {
    fn new(fail: bool) -> Arc<Names> {
        Arc::new(Names {
            calls: Mutex::default(),
            fail,
        })
    }

    fn calls(&self) -> Vec<(Vec<String>, InputKind)> {
        self.calls.lock().unwrap().clone()
    }
}

impl Embedder for Names {
    fn max_batch(&self) -> usize {
        100
    }

    fn model_name(&self) -> String {
        "names-embedder".to_owned()
    }

    fn embed<'a>(&'a self, texts: &'a [String], kind: InputKind) -> EmbedFuture<'a> {
        self.calls.lock().unwrap().push((texts.to_vec(), kind));
        Box::pin(async move {
            if self.fail {
                return Err(EmbedError::Status {
                    status: 500,
                    code: None,
                    retry_after: None,
                });
            }
            let vectors = texts
                .iter()
                .map(|t| {
                    if t == "Hooli" {
                        hooli()
                    } else {
                        let mut v = vec![0.0; DIM];
                        v[1] = 1.0;
                        v
                    }
                })
                .collect();
            Ok(Embedded {
                vectors,
                usage: Some(ReplyUsage {
                    model: None,
                    input_tokens: 7,
                    output_tokens: 0,
                    cost_usd: Some(0.25),
                }),
            })
        })
    }
}

/// A company whose name shares no word with "Hooli" but has the vector the
/// embedder gives "Hooli". The mentions are an account and Hooli.
async fn a_company_only_a_vector_finds(w: &World) -> NodeId {
    let node = seed(w, "company", json!({ "name": "Gavin Belson Industries" })).await;
    support::vectors::embed_text(w, SCOPE, "Gavin Belson Industries", &hooli())
        .await
        .unwrap();
    node
}

fn hooli_script() -> Arc<Script> {
    Script::new(
        vec![("Jo", "account"), ("Hooli", "company")],
        json!({ "judgements": [{ "mention": 1, "decision": "same", "candidate": 0 }] }),
    )
}

#[tokio::test]
async fn candidates_come_by_vector_too_when_the_pipeline_has_an_embedder() {
    let w = World::new().await;
    let company = a_company_only_a_vector_finds(&w).await;
    let model = hooli_script();
    let embedder = Names::new(false);
    let pipeline = Pipeline::new(model.models(), ontology())
        .with_timing(fast())
        .with_embedder(embedder.clone());

    let result = pipeline
        .add_episode(&w.caller(), request(&w, "Jo owns Hooli."))
        .await
        .unwrap();

    // The vector found the company, so the model judged it and said same.
    assert_eq!(model.judgements().len(), 1);
    assert!(
        model.judgements()[0].messages[0]
            .text
            .contains("Gavin Belson Industries")
    );
    assert_eq!(node_ids(&result.stages[0].report)[1], company);
    // The names went in one call, as queries.
    let queries: Vec<_> = embedder
        .calls()
        .into_iter()
        .filter(|(_, kind)| *kind == InputKind::Query)
        .collect();
    assert_eq!(
        queries,
        vec![(vec!["Jo".to_owned(), "Hooli".to_owned()], InputKind::Query)]
    );
    // The call is metered on the graph stage.
    let records = w
        .caller()
        .stage_records(w.tenant, result.episode)
        .await
        .unwrap();
    let graph = records.iter().find(|r| r.stage == "graph").unwrap();
    let used = graph
        .usage
        .iter()
        .find(|u| u.model == "names-embedder")
        .unwrap_or_else(|| panic!("{:?}", graph.usage));
    assert_eq!(used.calls, 1);
    assert_eq!(used.input_tokens, 7);
    assert_eq!(used.cost_usd, Some(0.25));
}

#[tokio::test]
async fn with_no_embedder_candidates_come_by_text_alone() {
    let w = World::new().await;
    a_company_only_a_vector_finds(&w).await;
    let model = hooli_script();
    let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast());

    pipeline
        .add_episode(&w.caller(), request(&w, "Jo owns Hooli."))
        .await
        .unwrap();

    assert!(
        model.judgements().is_empty(),
        "no candidate, so no judgement"
    );
    assert_eq!(nodes(&w).await, 3, "Jo and Hooli are new");
}

#[tokio::test]
async fn a_failed_embed_call_falls_back_to_text_and_the_stage_succeeds() {
    let w = World::new().await;
    a_company_only_a_vector_finds(&w).await;
    let model = hooli_script();
    let embedder = Names::new(true);
    let pipeline = Pipeline::new(model.models(), ontology())
        .with_timing(fast())
        .with_embedder(embedder.clone());

    let result = pipeline
        .add_episode(&w.caller(), request(&w, "Jo owns Hooli."))
        .await
        .unwrap();

    assert!(
        matches!(result.stages[0].report, StageReport::Written(_)),
        "{result:?}"
    );
    assert!(embedder.calls().iter().any(|(_, k)| *k == InputKind::Query));
    assert!(model.judgements().is_empty());
    assert_eq!(nodes(&w).await, 3);
}
