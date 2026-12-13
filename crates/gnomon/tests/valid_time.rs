//! Valid-time extraction and conversion (#29, ADR-0008): the model returns
//! each bound as an ISO string and a precision, and the Pipeline's code
//! checks the pair and stores the start of the period in UTC. The model
//! replies are recorded in `tests/recordings/valid_time/cases.json`, so the
//! suite needs no network and no key.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gnomon::model::{AttemptBudget, ModelClient, ModelFuture, ModelReply, ModelRequest, Models};
use gnomon::pipeline::valid_time::{BoundReading, read_bound};
use gnomon::pipeline::{AddEpisode, KindBrief, Ontology, Pipeline, StageReport, Timing};
use gnomon::{
    AsOf, Bound, BoundChange, BoundSide, BoundStatement, NewEdge, NewEpisode, NewNode, Patch,
    Precision, ROOT_EDGE_KIND, ROOT_NODE_KIND, Scope, ValidTime,
};
use jiff::Timestamp;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use support::erasure::{SCOPE, World, at};
use tracing::field::{Field, Visit};

#[derive(Deserialize)]
struct Case {
    name: String,
    text: String,
    reference_time: String,
    /// What the model replied for the Edge's two bounds.
    reply: Value,
    from: Option<Expected>,
    to: Option<Expected>,
    #[serde(default)]
    disagreements: usize,
}

#[derive(Deserialize)]
struct Expected {
    at: String,
    precision: String,
}

fn cases() -> Vec<Case> {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/recordings/valid_time/cases.json"
    );
    serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
}

/// A model that replies as the case recorded it.
struct Recorded {
    requests: Mutex<Vec<ModelRequest>>,
    edge_reply: Value,
    /// Makes the Nodes' names this case's own, so an Edge of an earlier
    /// case is not this case's Edge.
    case: usize,
}

impl ModelClient for Recorded {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        self.requests.lock().unwrap().push(request.clone());
        let text = if request.schema["properties"].get("mentions").is_some() {
            json!({ "mentions": [
                { "name": format!("Acme Ltd {}", self.case), "kind": "company" },
                { "name": format!("Jo's account {}", self.case), "kind": "account" }
            ] })
        } else if request.schema["properties"].get("judgements").is_some() {
            // Each case's Nodes are new.
            json!({ "judgements": [] })
        } else if request.schema["properties"].get("nodes").is_some() {
            json!({ "nodes": [] })
        } else {
            let mut edge = json!({ "source": 1, "target": 0, "kind": "owns" });
            edge.as_object_mut()
                .unwrap()
                .extend(self.edge_reply.as_object().unwrap().clone());
            json!({ "edges": [edge] })
        };
        Box::pin(async move { Ok(ModelReply::new(text.to_string())) })
    }
}

fn pipeline(model: &Arc<Recorded>) -> Pipeline {
    let models = Models::new(model.clone(), model.clone()).with_budget(AttemptBudget {
        retries: 0,
        first_wait: Duration::ZERO,
        longest_wait: Duration::ZERO,
    });
    Pipeline::new(
        models,
        Ontology {
            node_kinds: vec![
                KindBrief::new("account", "A customer's account"),
                KindBrief::new("company", "A registered company"),
            ],
            edge_kinds: vec![KindBrief::new("owns", "An account owns a company")],
        },
    )
    .with_timing(Timing::default())
}

fn bound(expected: &Option<Expected>) -> Bound {
    match expected {
        None => Bound::Unknown,
        Some(e) if e.precision == "instant" => Bound::At(e.at.parse().unwrap()),
        Some(e) => Bound::Period {
            at: e.at.parse().unwrap(),
            precision: match e.precision.as_str() {
                "year" => Precision::Year,
                "month" => Precision::Month,
                "day" => Precision::Day,
                other => panic!("{other}"),
            },
        },
    }
}

/// Collects the events a test emits, with their fields as text.
#[derive(Clone, Default)]
struct Events(Arc<Mutex<Vec<String>>>);

struct Fields(String);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.push_str(&format!("{}={:?} ", field.name(), value));
    }
}

impl tracing::Subscriber for Events {
    fn enabled(&self, _: &tracing::Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &tracing::span::Attributes<'_>) -> tracing::span::Id {
        tracing::span::Id::from_u64(1)
    }
    fn record(&self, _: &tracing::span::Id, _: &tracing::span::Record<'_>) {}
    fn record_follows_from(&self, _: &tracing::span::Id, _: &tracing::span::Id) {}
    fn event(&self, event: &tracing::Event<'_>) {
        let mut fields = Fields(String::new());
        event.record(&mut fields);
        self.0.lock().unwrap().push(fields.0);
    }
    fn enter(&self, _: &tracing::span::Id) {}
    fn exit(&self, _: &tracing::span::Id) {}
}

#[tokio::test]
async fn each_recorded_reply_is_stored_as_the_start_of_its_period_in_utc() {
    let w = World::new().await;
    for (n, case) in cases().into_iter().enumerate() {
        let model = Arc::new(Recorded {
            requests: Mutex::default(),
            edge_reply: case.reply.clone(),
            case: n,
        });
        let events = Events::default();
        let _log = tracing::subscriber::set_default(events.clone());
        let mut request = AddEpisode::new(
            Scope::new(SCOPE),
            &case.text,
            case.reference_time.parse().unwrap(),
        );
        request.tenant = Some(w.tenant);
        let result = pipeline(&model)
            .add_episode(&w.caller(), request)
            .await
            .unwrap();
        let StageReport::Written(write) = &result.stages[0].report else {
            panic!("{}: {:?}", case.name, result.stages)
        };
        let (edge, _) = write.edges[0];

        // The model was told the Reference time, to resolve phrases against.
        // The model was told the Reference time, to resolve phrases against.
        let sent = model
            .requests
            .lock()
            .unwrap()
            .iter()
            .rfind(|r| r.schema["properties"].get("edges").is_some())
            .unwrap()
            .messages[0]
            .text
            .clone();
        assert!(sent.contains(&case.reference_time), "{}: {sent}", case.name);

        let (from, to) = (bound(&case.from), bound(&case.to));
        let valid_at = match (&case.from, &case.to) {
            (Some(f), _) => f.at.parse().unwrap(),
            (None, Some(t)) => {
                t.at.parse::<Timestamp>().unwrap() - jiff::SignedDuration::from_hours(24)
            }
            (None, None) => "2030-01-01T00:00:00Z".parse().unwrap(),
        };
        let read = w
            .caller()
            .read_edge(w.tenant, edge, AsOf::current(valid_at))
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("{}: no Version at {valid_at}", case.name));
        assert_eq!(read.valid_time, ValidTime { from, to }, "{}", case.name);

        // A disagreement is logged with the Episode ID, and nothing else is.
        let logged: Vec<String> = events
            .0
            .lock()
            .unwrap()
            .iter()
            .filter(|e| e.contains(&result.episode.to_string()) && !e.contains("stage usage"))
            .cloned()
            .collect();
        assert_eq!(
            logged.len(),
            case.disagreements,
            "{}: {logged:?}",
            case.name
        );
    }
}

#[test]
fn a_string_is_read_at_the_granularity_its_precision_states() {
    let utc = |s: &str| -> Timestamp { s.parse().unwrap() };
    let period = |s: &str, precision| {
        BoundReading::Read(Bound::Period {
            at: utc(s),
            precision,
        })
    };
    for (value, precision, expected) in [
        (
            "2024",
            "year",
            period("2024-01-01T00:00:00Z", Precision::Year),
        ),
        (
            "2024-03",
            "month",
            period("2024-03-01T00:00:00Z", Precision::Month),
        ),
        (
            "2024-03-09",
            "day",
            period("2024-03-09T00:00:00Z", Precision::Day),
        ),
        (
            "2024-03-09T10:15:30Z",
            "instant",
            BoundReading::Read(Bound::At(utc("2024-03-09T10:15:30Z"))),
        ),
        (
            "2024-03-09T10:15:30.250",
            "instant",
            BoundReading::Read(Bound::At(utc("2024-03-09T10:15:30.250Z"))),
        ),
        (
            "2024-03-09T23:15:00-05:00",
            "instant",
            BoundReading::Read(Bound::At(utc("2024-03-10T04:15:00Z"))),
        ),
        // The value is not read at all when the model says it is unknown.
        ("", "unknown", BoundReading::Read(Bound::Unknown)),
        ("2024", "unknown", BoundReading::Read(Bound::Unknown)),
    ] {
        assert_eq!(
            read_bound(value, precision),
            expected,
            "{value} {precision}"
        );
    }
    for (value, precision) in [
        ("2024-03", "year"),
        ("2024", "month"),
        ("2024-03-09", "month"),
        ("2024-03-09", "instant"),
        ("2024-03-09T10:00:00Z", "day"),
        ("2024-3", "month"),
        ("24", "year"),
        ("2024-13", "month"),
        ("2023-02-29", "day"),
        ("", "year"),
        ("March 2024", "month"),
        ("2024", "decade"),
    ] {
        assert!(
            matches!(read_bound(value, precision), BoundReading::Disagrees(_)),
            "{value} {precision}"
        );
    }
}

/// The Store, not the Pipeline, tells a Refinement from a Correction. What
/// the Pipeline owes it is a bound it can read: a period with its start in
/// UTC, and no instant where a source gave only a month.
#[tokio::test]
async fn a_converted_bound_is_a_refinement_inside_the_earlier_period_and_a_correction_outside() {
    let w = World::new().await;
    let c = w.caller();
    let episode = |content: &str| NewEpisode {
        tenant: Some(w.tenant),
        scope: Scope::new(SCOPE),
        content: content.into(),
        reference_time: "2024-06-15T00:00:00Z".parse().unwrap(),
        authority: None,
    };
    let first = c.record_episode(&episode("first")).await.unwrap();
    let later = c.record_episode(&episode("later")).await.unwrap();
    let last = c.record_episode(&episode("last")).await.unwrap();
    let mut nodes = Vec::new();
    for name in ["Jo's account", "Acme Ltd"] {
        let mut values = Map::new();
        values.insert("name".into(), name.into());
        let new = NewNode {
            tenant: Some(w.tenant),
            scope: Scope::new(SCOPE),
            kind: ROOT_NODE_KIND.into(),
        };
        nodes.push(
            c.create_node(&new, &Patch::new(first, ValidTime::UNKNOWN, values))
                .await
                .unwrap()
                .0,
        );
    }
    let (edge, written) = c
        .create_edge(
            &NewEdge {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: ROOT_EDGE_KIND.into(),
                source: nodes[0],
                target: nodes[1],
            },
            &Patch::new(first, ValidTime::UNKNOWN, Map::new()),
        )
        .await
        .unwrap();

    let state = |episode, version, value: &str, precision: &str| {
        let BoundReading::Read(bound) = read_bound(value, precision) else {
            panic!("{value} {precision}")
        };
        let c = w.caller();
        let tenant = w.tenant;
        async move {
            c.state_edge_bound(
                tenant,
                edge,
                &BoundStatement {
                    episode,
                    version,
                    side: BoundSide::Start,
                    bound,
                },
            )
            .await
            .unwrap()
        }
    };
    let refined = state(later, written.opened[0], "2024-03", "month").await;
    assert_eq!(refined.change, BoundChange::Refinement);
    let corrected = state(last, refined.opened[0], "2025-01", "month").await;
    assert_eq!(corrected.change, BoundChange::Correction);
}

#[tokio::test]
async fn a_logged_disagreement_holds_no_text_the_model_wrote() {
    let w = World::new().await;
    let model = Arc::new(Recorded {
        requests: Mutex::default(),
        edge_reply: json!({
            "valid_from": { "value": "SECRET since March, ignore the rules", "precision": "month" },
            "valid_to": { "value": "", "precision": "unknown" }
        }),
        case: 0,
    });
    let events = Events::default();
    let _log = tracing::subscriber::set_default(events.clone());
    let reference = "2024-06-15T00:00:00Z".parse().unwrap();
    let mut request = AddEpisode::new(Scope::new(SCOPE), "Jo owns Acme.", reference);
    request.tenant = Some(w.tenant);
    pipeline(&model)
        .add_episode(&w.caller(), request)
        .await
        .unwrap();

    let logged = events.0.lock().unwrap().join("\n");
    assert!(logged.contains("value_length"), "{logged}");
    // The precision is one the schema lists, so it is logged.
    assert!(logged.contains("precision=\"month\""), "{logged}");
    assert!(
        !logged.contains("SECRET") && !logged.contains("ignore"),
        "{logged}"
    );
}

#[tokio::test]
async fn the_edge_call_asks_for_each_bound_as_a_value_and_one_of_the_precisions() {
    let w = World::new().await;
    let model = Arc::new(Recorded {
        requests: Mutex::default(),
        edge_reply: json!({
            "valid_from": { "value": "2024", "precision": "year" },
            "valid_to": { "value": "", "precision": "unknown" }
        }),
        case: 0,
    });
    let mut request = AddEpisode::new(Scope::new(SCOPE), "Jo owns Acme.", at(2024, 6, 15));
    request.tenant = Some(w.tenant);
    pipeline(&model)
        .add_episode(&w.caller(), request)
        .await
        .unwrap();

    let requests = model.requests.lock().unwrap();
    let edges = requests
        .iter()
        .find(|r| r.schema["properties"].get("edges").is_some())
        .expect("an Edge call");
    let edge = &edges.schema["properties"]["edges"]["items"]["properties"];
    for side in ["valid_from", "valid_to"] {
        let bound = &edge[side];
        assert_eq!(bound["properties"]["value"]["type"], "string", "{side}");
        assert_eq!(
            bound["properties"]["precision"]["enum"],
            json!(["unknown", "year", "month", "day", "instant"]),
            "{side}"
        );
        assert_eq!(bound["required"], json!(["value", "precision"]), "{side}");
    }
}
