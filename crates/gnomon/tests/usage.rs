//! Usage and cost records (#44, ADR-0011): each stage record keeps the model
//! name, the call count, the tokens and the provider's reported cost, and
//! never text.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gnomon::model::{
    AttemptBudget, ModelClient, ModelError, ModelFuture, ModelReply, ModelRequest, Models,
    ReplyUsage,
};
use gnomon::pipeline::{
    AddEpisode, GRAPH_STAGE, KindBrief, Ontology, Pipeline, SENTENCE_STAGE, StageReport, Timing,
};
use gnomon::{Scope, StageRecord, StageUsage};
use serde_json::json;
use support::erasure::{SCOPE, World, at};
use tokio_postgres::types::Type;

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
                retry_after: None,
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
                retry_after: None,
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

/// A model name the Store refuses as a usage count: it is not an
/// identifier. The Pipeline's meter never sends one.
const REFUSED_MODEL: &str = "a model, with spaces";

/// The arguments of one call of `gnomon.add_stage_usage` after the Tenant
/// and the Episode.
#[derive(Debug, Clone, Copy)]
struct Usage {
    stage: Option<&'static str>,
    model: Option<&'static str>,
    calls: Option<i32>,
    input: Option<i64>,
    output: Option<i64>,
    cost: Option<f64>,
}

/// Usage of the graph stage that the Store keeps.
const KEPT: Usage = Usage {
    stage: Some("graph"),
    model: Some("m1"),
    calls: Some(1),
    input: Some(10),
    output: Some(1),
    cost: Some(0.5),
};

/// Adds usage to a stage record of `episode` in raw SQL, as the worker, and
/// commits.
async fn add_usage_in_raw_sql(
    w: &World,
    episode: gnomon::EpisodeId,
    u: Usage,
) -> Result<(), tokio_postgres::Error> {
    let mut client = w.db.login().await;
    let tx = w.raw(&mut client).await;
    tx.query_typed(
        "select gnomon.add_stage_usage($1, $2, $3, $4, $5, $6, $7, $8::numeric)",
        &[
            (&w.tenant.0, Type::UUID),
            (&episode.0, Type::UUID),
            (&u.stage, Type::TEXT),
            (&u.model, Type::TEXT),
            (&u.calls, Type::INT4),
            (&u.input, Type::INT8),
            (&u.output, Type::INT8),
            (&u.cost, Type::FLOAT8),
        ],
    )
    .await?;
    tx.commit().await
}

/// `gnomon.add_stage_usage` checks each argument by the rules of the
/// table's checks before it inserts, and refuses one that breaks them with
/// its own SQLSTATE, so the Pipeline knows the refusal by its code alone.
/// Nothing is inserted or added. Zero counts and a zero cost are kept.
#[tokio::test]
async fn usage_with_an_argument_the_table_would_refuse_is_refused_with_its_own_sqlstate() {
    let w = World::new().await;
    let episode = w.episode(at(2024, 1, 1), None).await;
    w.write_stage_records(SCOPE, episode, "m1").await;
    let long_stage: &'static str = "g".repeat(64).leak();
    let long_model: &'static str = "m".repeat(129).leak();
    let refused = [
        (
            "no stage",
            Usage {
                stage: None,
                ..KEPT
            },
        ),
        (
            "an upper-case stage",
            Usage {
                stage: Some("Graph"),
                ..KEPT
            },
        ),
        (
            "a stage of 64 characters",
            Usage {
                stage: Some(long_stage),
                ..KEPT
            },
        ),
        (
            "an empty stage",
            Usage {
                stage: Some(""),
                ..KEPT
            },
        ),
        (
            "no model",
            Usage {
                model: None,
                ..KEPT
            },
        ),
        (
            "an empty model",
            Usage {
                model: Some(""),
                ..KEPT
            },
        ),
        (
            "a model with spaces",
            Usage {
                model: Some(REFUSED_MODEL),
                ..KEPT
            },
        ),
        (
            "a model led by a dash",
            Usage {
                model: Some("-m1"),
                ..KEPT
            },
        ),
        (
            "a model of 129 characters",
            Usage {
                model: Some(long_model),
                ..KEPT
            },
        ),
        (
            "no calls",
            Usage {
                calls: None,
                ..KEPT
            },
        ),
        (
            "calls below zero",
            Usage {
                calls: Some(-1),
                ..KEPT
            },
        ),
        (
            "no input tokens",
            Usage {
                input: None,
                ..KEPT
            },
        ),
        (
            "input tokens below zero",
            Usage {
                input: Some(-1),
                ..KEPT
            },
        ),
        (
            "no output tokens",
            Usage {
                output: None,
                ..KEPT
            },
        ),
        (
            "output tokens below zero",
            Usage {
                output: Some(-1),
                ..KEPT
            },
        ),
        (
            "a cost below zero",
            Usage {
                cost: Some(-0.01),
                ..KEPT
            },
        ),
    ];
    let before = usage_rows(&w).await;
    for (what, usage) in refused {
        let err = add_usage_in_raw_sql(&w, episode, usage)
            .await
            .expect_err(what);
        assert_eq!(
            err.code().map(|c| c.code()),
            Some(gnomon::USAGE_REJECTED),
            "{what}: {err:?}"
        );
        assert_eq!(usage_rows(&w).await, before, "{what}");
    }

    // Zero counts, a zero or absent cost and the longest model name are
    // usage the Store keeps. A stage name of the longest shape passes the
    // check and is refused only because no record of it exists.
    let zero = Usage {
        calls: Some(0),
        input: Some(0),
        output: Some(0),
        cost: Some(0.0),
        ..KEPT
    };
    let longest_model: &'static str = "m".repeat(128).leak();
    for usage in [
        zero,
        Usage {
            model: Some(longest_model),
            cost: None,
            ..zero
        },
    ] {
        add_usage_in_raw_sql(&w, episode, usage)
            .await
            .unwrap_or_else(|e| panic!("{usage:?}: {e:?}"));
    }
    let longest_stage: &'static str = "g".repeat(63).leak();
    let unknown = add_usage_in_raw_sql(
        &w,
        episode,
        Usage {
            stage: Some(longest_stage),
            ..zero
        },
    )
    .await
    .unwrap_err();
    assert_eq!(
        unknown.code().map(|c| c.code()),
        Some(gnomon::INVALID_WRITE),
        "{unknown:?}"
    );
    assert_eq!(usage_rows(&w).await.len(), before.len() + 1);
}

/// Every usage row, in key order.
async fn usage_rows(w: &World) -> Vec<String> {
    w.db.admin()
        .await
        .query(
            "select u::text from gnomon.stage_usage u order by u.stage, u.model",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

#[tokio::test]
async fn stage_records_are_written_without_usage_when_the_store_refuses_the_counts() {
    let w = World::new().await;
    w.refuse_usage_counts().await;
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
    w.refuse_usage_counts().await;
    let models = models(|r| {
        if r.schema["properties"].get("mentions").is_some() {
            Ok(canned(r, used(Some("m1"), 100, 10, Some(0.5))))
        } else {
            Err(ModelError::Status {
                status: 400,
                code: None,
                retry_after: None,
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

/// Makes finishing the stage record of `stage` fail with `raise`, a
/// PL/pgSQL `raise` statement, and counts the attempts at it.
async fn refuse_finishing_the_stage_record(
    admin: &tokio_postgres::Client,
    stage: &str,
    raise: &str,
) {
    admin
        .batch_execute(&format!(
            "create sequence public.finish_attempts;
             grant usage on sequence public.finish_attempts to public;
             create function public.refuse_finish() returns trigger language plpgsql as $$
               begin
                 if new.status = 'succeeded' and new.stage = '{stage}' then
                   perform nextval('public.finish_attempts');
                   {raise};
                 end if;
                 return new;
               end $$;
             create trigger refuse_finish before update on gnomon.stage_record
               for each row execute function public.refuse_finish();"
        ))
        .await
        .unwrap();
}

/// How many times the refused stage record was finished.
async fn finish_attempts(admin: &tokio_postgres::Client) -> i64 {
    admin
        .query_one("select last_value from public.finish_attempts", &[])
        .await
        .unwrap()
        .get(0)
}

/// Only `gnomon::USAGE_REJECTED` refuses the usage counts. Another refused
/// write, a check that a gnomon table fails, `gnomon.stage_usage`'s own
/// included, or another error that names `gnomon.stage_usage` says nothing
/// of them: the stage fails with that error, and the write is not made again
/// without the counts. The Store reads no table or constraint name from an
/// error (ADR-0032). No such error is a conflict, so it is not run again
/// either. The graph stage
/// keeps its own rerun loop, and the Sentence stage commits through the one
/// the other stages share, so each case runs on both.
#[tokio::test]
async fn a_refusal_other_than_the_usage_sqlstate_is_not_written_again_without_the_counts() {
    let refusals = [
        (
            "raise exception using errcode = '9GW01', message = 'forced refusal'",
            "store.invalid_write",
        ),
        (
            "raise exception using errcode = 'check_violation', message = 'forced check', \
             schema = 'gnomon', table = 'stage_record'",
            "store.error",
        ),
        (
            "raise exception using errcode = 'not_null_violation', message = 'forced null', \
             schema = 'gnomon', table = 'stage_usage'",
            "store.error",
        ),
        (
            "raise exception using errcode = 'check_violation', message = 'forced check', \
             schema = 'gnomon', table = 'stage_usage', constraint = 'stage_usage_model_shape'",
            "store.error",
        ),
    ];
    for stage in [GRAPH_STAGE, SENTENCE_STAGE] {
        for (raise, code) in refusals {
            let w = World::new().await;
            let admin = w.db.admin().await;
            refuse_finishing_the_stage_record(&admin, stage, raise).await;
            let models = models(|r| Ok(canned(r, used(Some("m1"), 100, 10, Some(0.25)))));

            let result = Pipeline::new(models, ontology())
                .with_timing(fast())
                .add_episode(&w.caller(), request(&w))
                .await
                .unwrap();

            let report = result
                .stages
                .iter()
                .find(|s| s.stage == stage)
                .map(|s| &s.report);
            let Some(StageReport::Failed(error)) = report else {
                panic!("{stage}, {raise}: {result:?}")
            };
            assert_eq!(error.code, code, "{stage}, {raise}");
            assert_eq!(
                finish_attempts(&admin).await,
                1,
                "{stage}, {raise}: the write was neither run again nor repeated without usage"
            );
        }
    }
}
