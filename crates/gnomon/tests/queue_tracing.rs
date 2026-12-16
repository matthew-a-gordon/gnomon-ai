//! The queue worker's warning for a queue call that fails (#489, ADR-0030,
//! ADR-0051): the error's code, its SQLSTATE where it has one, and none of
//! its text.
//!
//! This is a test binary of its own, as `usage_tracing.rs` is and for the
//! reason it gives: tracing caches whether a callsite is enabled.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gnomon::model::{ModelClient, ModelFuture, ModelRequest, Models};
use gnomon::pipeline::{Ontology, Pipeline, Stop, WorkerSettings};
use support::erasure::World;
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

/// The queue has nothing to run, so no call reaches a model.
struct NoModel;

impl ModelClient for NoModel {
    fn complete<'a>(&'a self, _: &'a ModelRequest) -> ModelFuture<'a> {
        unreachable!("no stage is due")
    }
}

type EventFields = Vec<(&'static str, String)>;

/// The fields of each of gnomon's events, the message among them.
#[derive(Default, Clone)]
struct Events(Arc<Mutex<Vec<EventFields>>>);

struct Fields(EventFields);

impl Visit for Fields {
    fn record_debug(&mut self, field: &Field, value: &dyn std::fmt::Debug) {
        self.0.push((field.name(), format!("{value:?}")));
    }
}

impl Subscriber for Events {
    fn enabled(&self, _: &Metadata<'_>) -> bool {
        true
    }
    fn new_span(&self, _: &Attributes<'_>) -> Id {
        Id::from_u64(1)
    }
    fn record(&self, _: &Id, _: &Record<'_>) {}
    fn record_follows_from(&self, _: &Id, _: &Id) {}
    fn event(&self, event: &Event<'_>) {
        // The driver and the container library log through tracing too.
        if !event.metadata().target().starts_with("gnomon") {
            return;
        }
        let mut fields = Fields(Vec::new());
        event.record(&mut fields);
        self.0.lock().unwrap().push(fields.0);
    }
    fn enter(&self, _: &Id) {}
    fn exit(&self, _: &Id) {}
}

/// Makes every claim of a stage fail with the PL/pgSQL statement `raise`.
async fn refuse_claims(w: &World, raise: &str) {
    w.db.admin()
        .await
        .batch_execute(&format!(
            "create or replace function public.refuse_claim() returns trigger
               language plpgsql as $$ begin {raise}; end $$;
             create or replace trigger refuse_claim before update on gnomon.stage_record
               for each statement execute function public.refuse_claim();"
        ))
        .await
        .unwrap();
}

/// Runs a worker until a queue call of it has failed, and returns the fields
/// of the first warning.
async fn first_warning(w: &World) -> EventFields {
    let events = Events::default();
    let _guard = tracing::subscriber::set_default(events.clone());
    let model = Arc::new(NoModel);
    let pipeline = Pipeline::new(
        Models::new(model.clone(), model),
        Ontology {
            node_kinds: Vec::new(),
            edge_kinds: Vec::new(),
        },
    );
    let caller = w.caller();
    let worker = WorkerSettings {
        batch_deadline: Duration::from_secs(20),
        batch_stages: 1,
        poll_interval: Duration::from_millis(20),
    };
    let stop = Stop::new();
    let until_logged = async {
        while events.0.lock().unwrap().is_empty() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        stop.stop();
    };
    tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(
            pipeline.work(&caller, w.tenant, &worker, &stop),
            until_logged
        )
    })
    .await
    .expect("the failed call is logged");
    let events = events.0.lock().unwrap();
    // No event of gnomon's carries the text, under whatever target.
    let all = format!("{events:?}");
    assert!(
        !all.contains("marker-7f3a9c"),
        "an event holds the text: {all}"
    );
    events[0].clone()
}

#[tokio::test]
async fn a_failed_queue_call_logs_its_code_and_sqlstate_and_no_text() {
    let w = World::new().await;
    let message = ("message", "the queue call failed".to_owned());

    // gnomon's own SQLSTATE: the Store error's text is the raised message.
    refuse_claims(
        &w,
        "raise exception using errcode = '9GW01', message = 'marker-7f3a9c'",
    )
    .await;
    assert_eq!(
        first_warning(&w).await,
        [message.clone(), ("code", "\"invalid_write\"".to_owned())]
    );

    // Any other database error carries its SQLSTATE.
    refuse_claims(&w, "raise exception 'marker-7f3a9c'").await;
    assert_eq!(
        first_warning(&w).await,
        [
            message,
            ("code", "\"database\"".to_owned()),
            ("sqlstate", "\"P0001\"".to_owned()),
        ]
    );
}
