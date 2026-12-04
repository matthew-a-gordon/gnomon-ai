//! Contradiction between Edges inside `add_episode` (#33): a new Edge is
//! compared with the current Edges of its Kind that share an endpoint, and
//! the model's label for each is applied by the code. The model is a
//! scripted client, so the suite needs no network and no key.

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gnomon::model::{AttemptBudget, ModelClient, ModelFuture, ModelReply, ModelRequest, Models};
use gnomon::pipeline::{AddEpisode, KindBrief, Ontology, Pipeline, StageReport, Timing};
use gnomon::{AsOf, EdgeId, EpisodeId, NodeId, Scope, StatementKind, ValidTime};
use jiff::Timestamp;
use serde_json::{Value, json};
use support::erasure::{SCOPE, World, at};

/// Answers mention, Edge and labelling calls from what a test sets.
struct Script {
    requests: Mutex<Vec<ModelRequest>>,
    mentions: Vec<(&'static str, &'static str)>,
    valid_from: (&'static str, &'static str),
    valid_to: (&'static str, &'static str),
    /// The label for every pair the model is asked about.
    label: &'static str,
}

impl Script {
    fn new(label: &'static str) -> Script {
        Script {
            requests: Mutex::default(),
            mentions: vec![("Sam", "account"), ("Acme", "company")],
            valid_from: ("2024-03", "month"),
            valid_to: ("", "unknown"),
            label,
        }
    }

    fn arc(self) -> Arc<Script> {
        Arc::new(self)
    }

    fn labelling(&self) -> Vec<ModelRequest> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.schema["properties"].get("labels").is_some())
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
            json!({ "judgements": [] })
        } else if request.schema["properties"].get("nodes").is_some() {
            json!({ "nodes": [] })
        } else if request.schema["properties"].get("sentences").is_some() {
            // One Sentence for each Version in the input.
            let versions = request.messages[0].text.matches("\"index\":").count();
            let sentences: Vec<Value> = (0..versions)
                .map(|index| json!({ "index": index, "sentence": "An account owns a company" }))
                .collect();
            json!({ "sentences": sentences })
        } else if request.schema["properties"].get("labels").is_some() {
            // The pairs are numbered from 0 in the input.
            let input = &request.messages[0].text;
            let pairs = input.matches("\"pair\":").count();
            let labels: Vec<Value> = (0..pairs)
                .map(|pair| json!({ "pair": pair, "label": self.label }))
                .collect();
            json!({ "labels": labels })
        } else {
            let bound = |(value, precision): (&str, &str)| {
                json!({ "value": value, "precision": precision })
            };
            json!({ "edges": [{
                "source": 0, "target": 1, "kind": "owns",
                "valid_from": bound(self.valid_from),
                "valid_to": bound(self.valid_to)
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
    let mut r = AddEpisode::new(Scope::new(SCOPE), text, at(2024, 3, 15));
    r.tenant = Some(w.tenant);
    r
}

/// What the graph already holds: Jo, an account that owns Acme from
/// `owns_from`, through the Episode `old`.
struct Before {
    owns: EdgeId,
    old: EpisodeId,
}

async fn before(w: &World, owns_from: ValidTime) -> Before {
    let old = w.episode(at(2023, 1, 1), None).await;
    let jo: NodeId = w
        .node("account", old, ValidTime::UNKNOWN, json!({ "name": "Jo" }))
        .await;
    let acme = w
        .node(
            "company",
            old,
            ValidTime::UNKNOWN,
            json!({ "name": "Acme" }),
        )
        .await;
    let owns = w.edge(jo, acme, old, owns_from, json!({})).await;
    Before { owns, old }
}

async fn holds(w: &World, edge: EdgeId, valid_at: Timestamp) -> bool {
    w.caller()
        .read_edge(w.tenant, edge, AsOf::current(valid_at))
        .await
        .unwrap()
        .is_some()
}

async fn statements(w: &World, edge: EdgeId) -> Vec<(StatementKind, EpisodeId)> {
    w.caller()
        .list_edge_statements(w.tenant, edge)
        .await
        .unwrap()
        .into_iter()
        .map(|s| (s.kind, s.episode))
        .collect()
}

fn written(result: &gnomon::pipeline::AddEpisodeResult) -> &gnomon::pipeline::GraphWrite {
    let StageReport::Written(write) = &result.stages[0].report else {
        panic!("{:?}", result.stages)
    };
    write
}

#[tokio::test]
async fn contradicts_and_ended_ends_the_old_edge_at_the_new_edges_start() {
    let w = World::new().await;
    let b = before(&w, ValidTime::since(at(2023, 1, 1))).await;
    let model = Script::new("contradicts_and_ended").arc();
    let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast());

    let result = pipeline
        .add_episode(&w.caller(), request(&w, "Sam owns Acme from March 2024."))
        .await
        .unwrap();

    assert!(result.is_complete(), "{:?}", result.stages);
    // The old Edge held until March 2024 and does not hold after.
    assert!(holds(&w, b.owns, at(2024, 2, 1)).await);
    assert!(!holds(&w, b.owns, at(2024, 3, 2)).await);
    // The new Edge is a second Edge, from its own start.
    let new = written(&result).edges[0].0;
    assert_ne!(new, b.owns);
    assert!(holds(&w, new, at(2024, 3, 2)).await);
    // The End of validity is a statement of the new Episode.
    assert_eq!(
        statements(&w, b.owns).await,
        vec![(StatementKind::EndOfValidity, result.episode)]
    );
    assert_eq!(model.labelling().len(), 1, "one call covers the Episode");
    let _ = b.old;
}

async fn run(
    w: &World,
    model: &Arc<Script>,
    config: &gnomon::config::PipelineConfig,
    text: &str,
) -> gnomon::pipeline::AddEpisodeResult {
    let pipeline = Pipeline::new(model.models(), ontology())
        .with_config(config)
        .with_timing(fast());
    let result = pipeline
        .add_episode(&w.caller(), request(w, text))
        .await
        .unwrap();
    assert!(result.is_complete(), "{:?}", result.stages);
    result
}

fn defaults() -> gnomon::config::PipelineConfig {
    gnomon::config::PipelineConfig::default()
}

#[tokio::test]
async fn contradicts_and_wrong_is_a_correction_over_the_time_the_edges_share() {
    let w = World::new().await;
    let b = before(&w, ValidTime::since(at(2023, 1, 1))).await;
    let model = Script::new("contradicts_and_wrong").arc();

    let result = run(&w, &model, &defaults(), "Sam owns Acme from March 2024.").await;

    assert!(holds(&w, b.owns, at(2024, 2, 1)).await);
    assert!(!holds(&w, b.owns, at(2024, 3, 2)).await);
    assert_eq!(
        statements(&w, b.owns).await,
        vec![(StatementKind::Correction, result.episode)]
    );
}

#[tokio::test]
async fn retracted_by_source_is_a_retraction_of_the_old_edges_version() {
    let w = World::new().await;
    let b = before(&w, ValidTime::since(at(2023, 1, 1))).await;
    let model = Script::new("retracted_by_source").arc();

    let result = run(&w, &model, &defaults(), "Sam owns Acme from March 2024.").await;

    assert!(!holds(&w, b.owns, at(2023, 6, 1)).await, "never true");
    assert_eq!(
        statements(&w, b.owns).await,
        vec![(StatementKind::Retraction, result.episode)]
    );
}

#[tokio::test]
async fn allow_source_retractions_false_writes_no_retraction() {
    let w = World::new().await;
    let b = before(&w, ValidTime::since(at(2023, 1, 1))).await;
    let model = Script::new("retracted_by_source").arc();
    let config = gnomon::config::PipelineConfig {
        allow_source_retractions: false,
        ..defaults()
    };

    run(&w, &model, &config, "Sam owns Acme from March 2024.").await;

    assert!(holds(&w, b.owns, at(2024, 6, 1)).await);
    assert!(statements(&w, b.owns).await.is_empty());
}

#[tokio::test]
async fn unrelated_changes_nothing() {
    let w = World::new().await;
    let b = before(&w, ValidTime::since(at(2023, 1, 1))).await;
    let model = Script::new("unrelated").arc();

    run(&w, &model, &defaults(), "Sam owns Acme from March 2024.").await;

    assert!(holds(&w, b.owns, at(2024, 6, 1)).await);
    assert!(statements(&w, b.owns).await.is_empty());
}

#[tokio::test]
async fn a_new_edge_with_an_unknown_start_closes_nothing() {
    let w = World::new().await;
    let b = before(&w, ValidTime::since(at(2023, 1, 1))).await;
    let mut script = Script::new("retracted_by_source");
    script.valid_from = ("", "unknown");
    let model = script.arc();

    run(&w, &model, &defaults(), "Sam owns Acme.").await;

    assert!(holds(&w, b.owns, at(2024, 6, 1)).await);
    assert!(statements(&w, b.owns).await.is_empty());
}

#[tokio::test]
async fn a_new_edge_that_starts_before_the_candidate_ends_at_the_candidates_start() {
    let w = World::new().await;
    let b = before(&w, ValidTime::since(at(2024, 1, 1))).await;
    let mut script = Script::new("contradicts_and_ended");
    script.valid_from = ("2023-06", "month");
    let model = script.arc();

    let result = run(&w, &model, &defaults(), "Sam owned Acme from June 2023.").await;

    // The candidate is the newer fact, so it keeps its Version.
    assert!(holds(&w, b.owns, at(2024, 6, 1)).await);
    assert!(statements(&w, b.owns).await.is_empty());
    let new = written(&result).edges[0].0;
    assert!(holds(&w, new, at(2023, 7, 1)).await);
    assert!(!holds(&w, new, at(2024, 2, 1)).await);
}

#[tokio::test]
async fn a_model_same_on_an_edge_with_other_ends_is_unrelated_and_the_new_edge_is_written() {
    let w = World::new().await;
    let b = before(&w, ValidTime::since(at(2023, 1, 1))).await;
    let model = Script::new("same").arc();

    let result = run(&w, &model, &defaults(), "Sam owns Acme from March 2024.").await;

    // Sam is not Jo, so the model cannot choose Jo's Edge for Sam's.
    let edges = &written(&result).edges;
    assert_eq!(edges.len(), 1);
    assert_ne!(edges[0].0, b.owns, "a new Edge");
    let version = w.current_edge_version(b.owns, at(2024, 6, 1)).await;
    let cited: Vec<EpisodeId> = w
        .caller()
        .list_citations(w.tenant, version)
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.episode)
        .collect();
    assert_eq!(
        cited,
        vec![b.old],
        "the old Edge cites only its own Episode"
    );
    assert!(statements(&w, b.owns).await.is_empty());
    assert!(holds(&w, edges[0].0, at(2024, 6, 1)).await);
}

#[tokio::test]
async fn an_edge_with_the_same_ends_and_kind_is_the_existing_edge_with_no_model_call() {
    let w = World::new().await;
    let b = before(&w, ValidTime::UNKNOWN).await;
    let mut script = Script::new("contradicts_and_wrong");
    script.mentions = vec![("Jo", "account"), ("Acme", "company")];
    let model = script.arc();

    let result = run(&w, &model, &defaults(), "Jo owns Acme from March 2024.").await;

    assert!(model.labelling().is_empty());
    assert_eq!(written(&result).edges[0].0, b.owns);
    // The later bound is stated for the Version that left its start unknown:
    // a Refinement, so no statement is held.
    let v = w
        .caller()
        .read_edge(w.tenant, b.owns, AsOf::current(at(2024, 6, 1)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        v.valid_time.from,
        gnomon::Bound::Period {
            at: at(2024, 3, 1),
            precision: gnomon::Precision::Month
        }
    );
    assert!(statements(&w, b.owns).await.is_empty());
    assert!(!holds(&w, b.owns, at(2024, 2, 1)).await);
}

#[tokio::test]
async fn the_model_sees_sentences_and_no_dates() {
    let w = World::new().await;
    let b = before(&w, ValidTime::since(at(2023, 1, 1))).await;
    let version = w.current_edge_version(b.owns, at(2024, 1, 1)).await;
    w.store_sentence(version, "Jo owns Acme.").await;
    let model = Script::new("unrelated").arc();

    run(&w, &model, &defaults(), "Sam owns Acme now.").await;

    let call = &model.labelling()[0];
    let input = &call.messages[0].text;
    assert!(input.contains("Jo owns Acme."));
    assert!(!input.contains("2023"));
    assert!(!input.contains("valid_from"));
}

#[tokio::test]
async fn retract_episode_and_erasure_undo_what_the_episode_ended() {
    for erase in [false, true] {
        let w = World::new().await;
        let b = before(&w, ValidTime::since(at(2023, 1, 1))).await;
        let model = Script::new("contradicts_and_ended").arc();
        let result = run(&w, &model, &defaults(), "Sam owns Acme from March 2024.").await;
        assert!(!holds(&w, b.owns, at(2024, 6, 1)).await);

        if erase {
            w.erase(result.episode).await;
        } else {
            w.caller()
                .retract_episode(w.tenant, result.episode)
                .await
                .unwrap();
        }

        assert!(holds(&w, b.owns, at(2024, 6, 1)).await, "erase: {erase}");
    }
}
