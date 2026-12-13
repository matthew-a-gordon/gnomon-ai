//! The tracing event of a stage's usage (#44, ADR-0011): one event for each
//! model, with the fields of the usage row and no text.
//!
//! This is a test binary of its own on purpose. The event is read through a
//! subscriber scoped to the test's thread. Tracing caches whether a callsite
//! is enabled the first time any thread reaches it, and decides with that
//! thread's own subscriber, so a test of another thread that reached the
//! callsite first, with none set, left it disabled for this one. The binary
//! holds this test alone, so no other thread reaches the callsite.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gnomon::Scope;
use gnomon::model::{
    AttemptBudget, ModelClient, ModelFuture, ModelReply, ModelRequest, Models, ReplyUsage,
};
use gnomon::pipeline::{AddEpisode, KindBrief, Ontology, Pipeline, Timing};
use serde_json::json;
use support::erasure::{SCOPE, World, at};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

/// A model that answers each stage's schema, and reports the same usage for
/// every call.
struct Script;

impl ModelClient for Script {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        let text = if request.schema["properties"].get("mentions").is_some() {
            json!({ "mentions": [
                { "name": "Acme Ltd", "kind": "company" },
                { "name": "Jo's account", "kind": "account" }
            ] })
        } else if request.schema["properties"].get("nodes").is_some() {
            json!({ "nodes": [] })
        } else if request.schema["properties"].get("sentences").is_some() {
            json!({ "sentences": [{ "index": 0, "sentence": "Jo's account owns Acme Ltd" }] })
        } else {
            json!({ "edges": [{
                "source": 1, "target": 0, "kind": "owns",
                "valid_from": { "value": "", "precision": "unknown" },
                "valid_to": { "value": "", "precision": "unknown" }
            }] })
        };
        let reply = ModelReply {
            text: text.to_string(),
            usage: Some(ReplyUsage {
                model: Some("m1".into()),
                input_tokens: 100,
                output_tokens: 10,
                cost_usd: Some(0.25),
            }),
        };
        Box::pin(async move { Ok(reply) })
    }
}

fn models() -> Models {
    let script = Arc::new(Script);
    Models::new(script.clone(), script).with_budget(AttemptBudget {
        retries: 0,
        first_wait: Duration::ZERO,
        longest_wait: Duration::ZERO,
    })
}

fn ontology() -> Ontology {
    Ontology {
        node_kinds: vec![KindBrief::named("account"), KindBrief::named("company")],
        edge_kinds: vec![KindBrief::named("owns")],
    }
}

fn fast() -> Timing {
    Timing {
        stage_deadline: Duration::from_secs(20),
        lease_margin: Duration::from_secs(20),
        poll_interval: Duration::from_millis(20),
        max_attempts: 5,
        conflict_reruns: 3,
        conflict_backoff: Duration::from_millis(5),
    }
}

fn request(w: &World) -> AddEpisode {
    let mut r = AddEpisode::new(
        Scope::new(SCOPE),
        "Jo's account owns Acme Ltd.",
        at(2024, 3, 1),
    );
    r.tenant = Some(w.tenant);
    r
}

type EventFields = Vec<(String, String)>;

#[derive(Default, Clone)]
struct Events(Arc<Mutex<Vec<EventFields>>>);

struct Collect(Events);

struct Fields(Vec<(String, String)>);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.push((field.name().to_owned(), format!("{value:?}")));
    }
}

impl Subscriber for Collect {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, event: &Event<'_>) {
        let mut fields = Fields(Vec::new());
        event.record(&mut fields);
        (self.0).0.lock().unwrap().push(fields.0);
    }
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

#[tokio::test]
async fn a_tracing_event_carries_the_fields_of_the_usage_row_and_no_text() {
    let events = Events::default();
    let _guard = tracing::subscriber::set_default(Collect(events.clone()));
    let w = World::new().await;
    let models = models();
    let result = Pipeline::new(models, ontology())
        .with_timing(fast())
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    let events = events.0.lock().unwrap();
    let event = events
        .iter()
        .find(|fields| fields.iter().any(|(k, v)| k == "model" && v == "m1"))
        .unwrap_or_else(|| panic!("no usage event in {events:?}"));
    let field = |name: &str| {
        event
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
            .unwrap_or_else(|| panic!("no field {name} in {event:?}"))
    };
    assert_eq!(field("episode"), result.episode.to_string());
    assert_eq!(field("stage"), "\"graph\"");
    assert_eq!(field("calls"), "3");
    assert_eq!(field("input_tokens"), "300");
    assert_eq!(field("output_tokens"), "30");
    assert_eq!(field("cost_usd"), "0.75");
    let all = format!("{events:?}");
    assert!(!all.contains("Acme"), "an event repeats the Episode: {all}");
}
