//! Usage and cost records (#44, ADR-0011): each stage record keeps the model
//! name, the call count, the tokens and the provider's reported cost, and
//! never text.

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gnomon::model::{
    AttemptBudget, ModelClient, ModelError, ModelFuture, ModelReply, ModelRequest, Models,
    ReplyUsage,
};
use gnomon::pipeline::{AddEpisode, KindBrief, Ontology, Pipeline, StageReport, Timing};
use gnomon::{Scope, StageRecord, StageUsage};
use serde_json::json;
use support::erasure::{SCOPE, World, at};
use tracing::field::{Field, Visit};
use tracing::span::{Attributes, Id, Record};
use tracing::{Event, Metadata, Subscriber};

type Handler = Box<dyn Fn(&ModelRequest) -> Result<ModelReply, ModelError> + Send + Sync>;

struct Script(Handler);

impl ModelClient for Script {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        let reply = (self.0)(request);
        Box::pin(async move { reply })
    }
}

fn models(
    handler: impl Fn(&ModelRequest) -> Result<ModelReply, ModelError> + Send + Sync + 'static,
) -> Models {
    let script = Arc::new(Script(Box::new(handler)));
    Models::new(script.clone(), script).with_budget(AttemptBudget {
        retries: 0,
        first_wait: Duration::ZERO,
        longest_wait: Duration::ZERO,
    })
}

fn used(model: Option<&str>, input: u64, output: u64, cost: Option<f64>) -> Option<ReplyUsage> {
    Some(ReplyUsage {
        model: model.map(str::to_owned),
        input_tokens: input,
        output_tokens: output,
        cost_usd: cost,
    })
}

/// The reply for each schema the stages ask for, each with `usage`.
fn canned(request: &ModelRequest, usage: Option<ReplyUsage>) -> ModelReply {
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
    ModelReply {
        text: text.to_string(),
        usage,
    }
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

async fn records(w: &World, result: &gnomon::pipeline::AddEpisodeResult) -> Vec<StageRecord> {
    w.caller()
        .stage_records(w.tenant, result.episode)
        .await
        .unwrap()
}

fn usage(model: &str, calls: i32, input: i64, output: i64, cost: Option<f64>) -> StageUsage {
    StageUsage {
        model: model.into(),
        calls,
        input_tokens: input,
        output_tokens: output,
        cost_usd: cost,
    }
}

#[tokio::test]
async fn a_stage_record_holds_the_models_calls_tokens_and_reported_cost() {
    let w = World::new().await;
    let models = models(|r| {
        // The mention call is billed, the Nodes and Edge calls report no cost.
        let usage = if r.schema["properties"].get("mentions").is_some() {
            used(Some("anthropic/claude-sonnet-5-5"), 1000, 200, Some(0.0125))
        } else {
            used(Some("anthropic/claude-sonnet-5-5"), 500, 40, None)
        };
        Ok(canned(r, usage))
    });
    let result = Pipeline::new(models, ontology())
        .with_timing(fast())
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();
    assert!(result.is_complete(), "{result:?}");

    let records = records(&w, &result).await;
    assert_eq!(
        records[0].usage,
        vec![usage(
            "anthropic/claude-sonnet-5-5",
            3,
            2000,
            280,
            Some(0.0125)
        )]
    );
}

#[tokio::test]
async fn a_reply_with_no_usage_still_counts_as_a_call_under_the_configured_role() {
    let w = World::new().await;
    let models = models(|r| Ok(canned(r, None)));
    let result = Pipeline::new(models, ontology())
        .with_timing(fast())
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    let records = records(&w, &result).await;
    assert_eq!(
        records[0].usage,
        vec![usage("main", 2, 0, 0, None), usage("small", 1, 0, 0, None)]
    );
}

#[tokio::test]
async fn the_calls_of_a_failed_attempt_are_recorded_with_the_failure() {
    let w = World::new().await;
    let models = models(|r| {
        if r.schema["properties"].get("mentions").is_some() {
            Ok(canned(r, used(Some("m1"), 100, 10, Some(0.5))))
        } else {
            Err(ModelError::Status {
                status: 400,
                code: None,
            })
        }
    });
    let result = Pipeline::new(models, ontology())
        .with_timing(fast())
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();
    assert!(matches!(result.stages[0].report, StageReport::Failed(_)));

    let records = records(&w, &result).await;
    assert_eq!(records[0].usage, vec![usage("m1", 1, 100, 10, Some(0.5))]);
}

#[tokio::test]
async fn a_retry_adds_to_the_usage_of_the_attempt_before() {
    let w = World::new().await;
    let calls = Arc::new(Mutex::new(0));
    let seen = calls.clone();
    let models = models(move |r| {
        let mut calls = seen.lock().unwrap();
        *calls += 1;
        // The first attempt's Nodes call fails with a status that is retried.
        if *calls == 2 {
            return Err(ModelError::Status {
                status: 503,
                code: None,
            });
        }
        Ok(canned(r, used(Some("m1"), 100, 10, None)))
    });
    let pipeline = Pipeline::new(models, ontology()).with_timing(fast());
    let mut first = request(&w);
    first.id = Some(gnomon::EpisodeId(uuid::Uuid::new_v4()));
    let failed = pipeline
        .add_episode(&w.caller(), first.clone())
        .await
        .unwrap();
    assert!(matches!(failed.stages[0].report, StageReport::Failed(_)));
    let done = pipeline.add_episode(&w.caller(), first).await.unwrap();
    assert!(done.is_complete(), "{done:?}");

    let records = records(&w, &done).await;
    // One call before the failure, three on the attempt that finished.
    assert_eq!(records[0].usage, vec![usage("m1", 4, 400, 40, None)]);
}

#[tokio::test]
async fn erasing_the_episode_removes_its_usage_counts() {
    let w = World::new().await;
    let models = models(|r| Ok(canned(r, used(Some("m1"), 100, 10, Some(0.01)))));
    let result = Pipeline::new(models, ontology())
        .with_timing(fast())
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();
    // One row for the graph stage and one for the sentences stage.
    assert_eq!(count(&w).await, 2);

    w.erase(result.episode).await;

    assert_eq!(count(&w).await, 0);
}

async fn count(w: &World) -> i64 {
    w.db.admin()
        .await
        .query_one("select count(*) from gnomon.stage_usage", &[])
        .await
        .unwrap()
        .get(0)
}

/// A usage row holds identifiers and numbers. This fails when a column is
/// added, so that adding one means deciding it holds no text.
#[tokio::test]
async fn no_usage_column_can_hold_text() {
    let w = World::new().await;
    let columns: Vec<(String, String)> =
        w.db.admin()
            .await
            .query(
                "select column_name::text, data_type::text
               from information_schema.columns
              where table_schema = 'gnomon' and table_name = 'stage_usage'
              order by ordinal_position",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|row| (row.get(0), row.get(1)))
            .collect();
    let columns: Vec<(&str, &str)> = columns
        .iter()
        .map(|(name, kind)| (name.as_str(), kind.as_str()))
        .collect();
    assert_eq!(
        columns,
        [
            ("tenant_id", "uuid"),
            ("scope", "text"),
            ("episode_id", "uuid"),
            ("stage", "text"),
            ("model", "text"),
            ("calls", "integer"),
            ("input_tokens", "bigint"),
            ("output_tokens", "bigint"),
            ("cost_usd", "numeric"),
        ],
        "a new column: say what it holds, and that it holds no text"
    );
    // Each text column is an identifier the database checks for its shape.
    let unchecked: i64 =
        w.db.admin()
            .await
            .query_one(
                "select count(*) from (values ('stage'), ('model')) c(name)
              where not exists (
                select from pg_constraint k
                 where k.conrelid = 'gnomon.stage_usage'::regclass
                   and k.contype = 'c'
                   and k.conname = 'stage_usage_' || c.name || '_shape')",
                &[],
            )
            .await
            .unwrap()
            .get(0);
    assert_eq!(unchecked, 0);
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
    let models = models(|r| Ok(canned(r, used(Some("m1"), 100, 10, Some(0.25)))));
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

/// What a meter totals after one call for each of `replies`, in order.
async fn metered(replies: Vec<ReplyUsage>) -> Vec<StageUsage> {
    let calls = replies.len();
    let queue = Mutex::new(replies);
    let models = models(move |_| {
        let usage = queue.lock().unwrap().remove(0);
        Ok(ModelReply {
            text: "{}".into(),
            usage: Some(usage),
        })
    });
    let meter = gnomon::model::UsageMeter::default();
    for _ in 0..calls {
        let request = gnomon::model::ChatRequest::new("i", "x", json!({}));
        let _: serde_json::Value = models
            .call_metered(&meter, gnomon::model::Call::Sentence, request)
            .await
            .unwrap();
    }
    meter.usage()
}

fn reported(input: u64, output: u64, cost: Option<f64>) -> ReplyUsage {
    ReplyUsage {
        model: Some("m1".into()),
        input_tokens: input,
        output_tokens: output,
        cost_usd: cost,
    }
}

#[tokio::test]
async fn a_cost_the_database_could_not_hold_is_dropped_and_the_rest_kept() {
    for bad in [f64::NAN, f64::INFINITY, -1.0, 1e10, 1e300] {
        let total = metered(vec![reported(10, 5, Some(bad))]).await;
        assert_eq!(total, vec![usage("m1", 1, 10, 5, None)], "{bad}");
    }
}

#[tokio::test]
async fn a_total_that_could_overflow_is_dropped_and_stays_dropped() {
    let total = metered(vec![
        reported(1, 1, Some(9e9)),
        reported(1, 1, Some(9e9)),
        reported(1, 1, Some(0.5)),
    ])
    .await;
    assert_eq!(total, vec![usage("m1", 3, 3, 3, None)]);
}

#[tokio::test]
async fn token_counts_stay_far_below_what_the_sql_addition_could_overflow() {
    let total = metered(vec![
        reported(u64::MAX, u64::MAX, None),
        reported(u64::MAX, u64::MAX, None),
    ])
    .await;
    let u = &total[0];
    assert!(
        u.input_tokens > 0 && u.input_tokens <= i64::MAX / 1000,
        "{u:?}"
    );
    assert!(
        u.output_tokens > 0 && u.output_tokens <= i64::MAX / 1000,
        "{u:?}"
    );
}

/// Makes the Store refuse every usage count, as a check of its own would.
async fn refuse_usage_counts(w: &World) {
    w.db.admin()
        .await
        .batch_execute(
            "alter table gnomon.stage_usage
               add constraint stage_usage_refused check (calls < 0)",
        )
        .await
        .unwrap();
}

#[tokio::test]
async fn stage_records_are_written_without_usage_when_the_store_refuses_the_counts() {
    let w = World::new().await;
    refuse_usage_counts(&w).await;
    let models = models(|r| Ok(canned(r, used(Some("m1"), 100, 10, Some(0.25)))));

    let result = Pipeline::new(models, ontology())
        .with_timing(fast())
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    // The stages are written, so the Episode's data is kept. Their counts
    // are not.
    assert!(result.is_complete(), "{result:?}");
    let records = records(&w, &result).await;
    assert_eq!(records.len(), 2);
    assert!(records.iter().all(|r| r.usage.is_empty()), "{records:?}");
}

#[tokio::test]
async fn a_failed_attempt_is_recorded_without_usage_when_the_store_refuses_the_counts() {
    let w = World::new().await;
    refuse_usage_counts(&w).await;
    let models = models(|r| {
        if r.schema["properties"].get("mentions").is_some() {
            Ok(canned(r, used(Some("m1"), 100, 10, Some(0.5))))
        } else {
            Err(ModelError::Status {
                status: 400,
                code: None,
            })
        }
    });

    let result = Pipeline::new(models, ontology())
        .with_timing(fast())
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    assert!(matches!(result.stages[0].report, StageReport::Failed(_)));
    let records = records(&w, &result).await;
    assert_eq!(records[0].status, gnomon::StageStatus::Retry);
    assert!(records[0].usage.is_empty());
}

#[tokio::test]
async fn an_invalid_write_that_is_not_about_usage_is_not_written_again_without_it() {
    let w = World::new().await;
    let admin = w.db.admin().await;
    // Finishing the graph record is refused as an invalid write, and the
    // attempts at it are counted.
    admin
        .batch_execute(
            "create sequence public.finish_attempts;
             grant usage on sequence public.finish_attempts to public;
             create function public.refuse_finish() returns trigger language plpgsql as $$
               begin
                 if new.status = 'succeeded' and new.stage = 'graph' then
                   perform nextval('public.finish_attempts');
                   raise exception using errcode = 'GNW01', message = 'forced refusal';
                 end if;
                 return new;
               end $$;
             create trigger refuse_finish before update on gnomon.stage_record
               for each row execute function public.refuse_finish();",
        )
        .await
        .unwrap();
    let models = models(|r| Ok(canned(r, used(Some("m1"), 100, 10, Some(0.25)))));

    let result = Pipeline::new(models, ontology())
        .with_timing(fast())
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    let StageReport::Failed(error) = &result.stages[0].report else {
        panic!("{result:?}")
    };
    assert_eq!(error.code, "store.invalid_write");
    let attempts: i64 = admin
        .query_one("select last_value from public.finish_attempts", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(attempts, 1, "the write was not repeated without usage");
}
