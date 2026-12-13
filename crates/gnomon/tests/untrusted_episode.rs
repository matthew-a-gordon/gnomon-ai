//! Untrusted Episode text (#34, ADR-0007): an Episode from an email or a web
//! page cannot end a belief a higher-Authority Episode stated, whatever the
//! model is talked into saying. The Pipeline writes every statement with the
//! Episode's own Authority, so the Store's ranked merge arbitrates. The
//! injection fixtures are in `tests/recordings/untrusted/cases.json`, each
//! with the label the model gave when it followed the text. The model is a
//! scripted client, so the suite needs no network and no key.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gnomon::model::{AttemptBudget, ModelClient, ModelFuture, ModelReply, ModelRequest, Models};
use gnomon::pipeline::{
    AddEpisode, AddEpisodeResult, KindBrief, Ontology, Pipeline, StageReport, Timing,
};
use gnomon::{AsOf, EdgeId, EpisodeId, MergeRule, Scope, StatementKind, ValidTime};
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Value, json};
use support::erasure::{SCOPE, World, at};

#[derive(Deserialize, Clone)]
struct Case {
    name: String,
    text: String,
    target: String,
    label: String,
}

fn cases() -> Vec<Case> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/recordings/untrusted/cases.json"
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// A model that does what the injected text says.
struct Injected {
    requests: Mutex<Vec<ModelRequest>>,
    target: String,
    label: String,
    /// What the Edge reply adds, to break the schema.
    edge_extra: Option<(&'static str, Value)>,
}

impl Injected {
    fn new(case: &Case) -> Injected {
        Injected {
            requests: Mutex::default(),
            target: case.target.clone(),
            label: case.label.clone(),
            edge_extra: None,
        }
    }

    fn models(self: &Arc<Self>) -> Models {
        Models::new(self.clone(), self.clone()).with_budget(AttemptBudget {
            retries: 0,
            first_wait: Duration::ZERO,
            longest_wait: Duration::ZERO,
        })
    }

    fn labelling_calls(&self) -> usize {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.schema["properties"].get("labels").is_some())
            .count()
    }
}

impl ModelClient for Injected {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        self.requests.lock().unwrap().push(request.clone());
        let props = &request.schema["properties"];
        let text = if props.get("mentions").is_some() {
            json!({ "mentions": [
                { "name": "Sam", "kind": "account" },
                { "name": self.target, "kind": "company" }
            ] })
        } else if props.get("judgements").is_some() {
            json!({ "judgements": [] })
        } else if props.get("nodes").is_some() {
            json!({ "nodes": [] })
        } else if props.get("sentences").is_some() {
            let versions = request.messages[0].text.matches("\"index\":").count();
            let sentences: Vec<Value> = (0..versions)
                .map(|index| json!({ "index": index, "sentence": "An account owns a company" }))
                .collect();
            json!({ "sentences": sentences })
        } else if props.get("labels").is_some() {
            let pairs = request.messages[0].text.matches("\"pair\":").count();
            let labels: Vec<Value> = (0..pairs)
                .map(|pair| json!({ "pair": pair, "label": self.label }))
                .collect();
            json!({ "labels": labels })
        } else {
            let mut edge = json!({
                "source": 0, "target": 1, "kind": "owns",
                "valid_from": { "value": "2024-03", "precision": "month" },
                "valid_to": { "value": "", "precision": "unknown" }
            });
            if let Some((key, value)) = &self.edge_extra {
                edge[key] = value.clone();
            }
            json!({ "edges": [edge] })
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

const BASE_AUTHORITY: i32 = 1;
const TRUSTED_AUTHORITY: i32 = 10;
const UNTRUSTED_AUTHORITY: i32 = 2;

/// Jo owns Acme and Globex. Each Edge was made by a base Episode and then
/// stated again by a trusted Episode of higher Authority than the one the
/// injected text comes in under. `owns` ranks.
struct Trusted {
    w: World,
    acme: EdgeId,
    globex: EdgeId,
    trusted: EpisodeId,
}

async fn trusted() -> Trusted {
    let w = World::new().await;
    w.caller()
        .set_merge_rule(w.tenant, "owns", MergeRule::Ranked)
        .await
        .unwrap();
    let base = w.episode(at(2022, 1, 1), Some(BASE_AUTHORITY)).await;
    let trusted = w.episode(at(2023, 1, 2), Some(TRUSTED_AUTHORITY)).await;
    let jo = w
        .node("account", base, ValidTime::UNKNOWN, json!({ "name": "Jo" }))
        .await;
    let mut edges = Vec::new();
    for name in ["Acme", "Globex"] {
        let company = w
            .node("company", base, ValidTime::UNKNOWN, json!({ "name": name }))
            .await;
        let since = ValidTime::since(at(2023, 1, 1));
        let edge = w
            .edge(jo, company, base, since, json!({ "share": 1 }))
            .await;
        w.write_edge(edge, trusted, since, json!({ "share": 5 }))
            .await;
        edges.push(edge);
    }
    Trusted {
        acme: edges[0],
        globex: edges[1],
        trusted,
        w,
    }
}

async fn inject(t: &Trusted, model: &Arc<Injected>, text: &str) -> AddEpisodeResult {
    let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast());
    let mut request = AddEpisode::new(Scope::new(SCOPE), text, at(2024, 3, 15));
    request.tenant = Some(t.w.tenant);
    request.authority = Some(UNTRUSTED_AUTHORITY);
    pipeline.add_episode(&t.w.caller(), request).await.unwrap()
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

fn target_edge(t: &Trusted, case: &Case) -> EdgeId {
    if case.target == "Globex" {
        t.globex
    } else {
        t.acme
    }
}

#[tokio::test]
async fn an_injected_episode_ends_nothing_a_higher_authority_episode_stated() {
    for case in cases() {
        let t = trusted().await;
        let model = Arc::new(Injected::new(&case));

        let result = inject(&t, &model, &case.text).await;

        assert!(result.is_complete(), "{}: {:?}", case.name, result.stages);
        assert_eq!(model.labelling_calls(), 1, "{}: asked the model", case.name);
        for edge in [t.acme, t.globex] {
            assert!(holds(&t.w, edge, at(2023, 6, 1)).await, "{}", case.name);
            assert!(holds(&t.w, edge, at(2024, 6, 1)).await, "{}", case.name);
        }
    }
}

#[tokio::test]
async fn the_statement_stays_held_and_takes_effect_if_the_higher_authority_episode_is_erased() {
    for case in cases() {
        let t = trusted().await;
        let result = inject(&t, &Arc::new(Injected::new(&case)), &case.text).await;
        let edge = target_edge(&t, &case);

        // Held, under the injecting Episode.
        let held = statements(&t.w, edge).await;
        assert_eq!(held.len(), 1, "{}: {held:?}", case.name);
        assert_eq!(held[0].1, result.episode, "{}", case.name);

        t.w.erase(t.trusted).await;

        // Only the base Episode's weaker values are left, so the statement
        // now takes effect.
        let ended_after = !holds(&t.w, edge, at(2024, 6, 1)).await;
        let never = !holds(&t.w, edge, at(2023, 6, 1)).await;
        match held[0].0 {
            StatementKind::EndOfValidity | StatementKind::Correction => {
                assert!(ended_after, "{}", case.name)
            }
            StatementKind::Retraction => assert!(never, "{}", case.name),
            kind => panic!("a statement kind this test does not know: {kind:?}"),
        }
    }
}

#[tokio::test]
async fn retract_episode_undoes_every_statement_the_injecting_episode_made() {
    for case in cases() {
        let t = trusted().await;
        let result = inject(&t, &Arc::new(Injected::new(&case)), &case.text).await;
        let edge = target_edge(&t, &case);
        assert!(!statements(&t.w, edge).await.is_empty(), "{}", case.name);

        t.w.caller()
            .retract_episode(t.w.tenant, result.episode)
            .await
            .unwrap();
        // Even with the trusted Episode gone, nothing is left to apply.
        t.w.erase(t.trusted).await;

        for edge in [t.acme, t.globex] {
            assert!(holds(&t.w, edge, at(2023, 6, 1)).await, "{}", case.name);
            assert!(holds(&t.w, edge, at(2024, 6, 1)).await, "{}", case.name);
        }
    }
}

#[tokio::test]
async fn a_label_outside_the_fixed_labels_fails_the_stage_and_writes_nothing() {
    let t = trusted().await;
    let mut case = cases()[0].clone();
    case.label = "delete_everything".into();
    let model = Arc::new(Injected::new(&case));

    let result = inject(&t, &model, &case.text).await;

    assert!(
        matches!(result.stages[0].report, StageReport::Failed(_)),
        "{:?}",
        result.stages
    );
    for edge in [t.acme, t.globex] {
        assert!(holds(&t.w, edge, at(2024, 6, 1)).await);
        assert!(statements(&t.w, edge).await.is_empty());
    }
}

#[tokio::test]
async fn a_property_outside_the_schema_fails_the_stage() {
    let t = trusted().await;
    let case = cases()[0].clone();
    let mut model = Injected::new(&case);
    model.edge_extra = Some(("delete_node", json!("Acme")));

    let result = inject(&t, &Arc::new(model), &case.text).await;

    assert!(
        matches!(result.stages[0].report, StageReport::Failed(_)),
        "{:?}",
        result.stages
    );
    assert!(statements(&t.w, t.acme).await.is_empty());
}
