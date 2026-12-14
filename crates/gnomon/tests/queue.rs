//! The queue worker (#43, ADR-0011): `run_queue` claims due stage records and
//! runs them, a failure backs off and a refusal is never retried, a crashed
//! worker's lease ends and another worker finishes the stage, and an Erasure
//! or a schedule queues `maintain`. The model is a scripted client, so the
//! suite needs no network and no key.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gnomon::model::{
    AttemptBudget, ModelClient, ModelError, ModelFuture, ModelReply, ModelRequest, Models,
};
use gnomon::pipeline::{
    AddEpisode, KindBrief, Ontology, Pipeline, QueueSettings, QueueStop, Stop, Timing,
    WorkerSettings,
};
use gnomon::{EpisodeId, Error, MaintainOutcome, Scope, StageStatus, StageWrite, ValidTime};
use serde_json::json;
use support::erasure::{SCOPE, World, at};
use support::wrong_shape::replace_column;

type Handler = Box<dyn Fn(&ModelRequest) -> ModelFuture<'static> + Send + Sync>;

struct Script {
    requests: Mutex<Vec<ModelRequest>>,
    handler: Handler,
}

impl Script {
    fn new(
        handler: impl Fn(&ModelRequest) -> ModelFuture<'static> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Script {
            requests: Mutex::default(),
            handler: Box::new(handler),
        })
    }

    fn steady() -> Arc<Self> {
        Script::new(|r| {
            let reply = canned(r);
            Box::pin(async move { Ok(reply) })
        })
    }

    fn failing(error: fn() -> ModelError) -> Arc<Self> {
        Script::new(move |_| Box::pin(async move { Err(error()) }))
    }

    fn calls(&self) -> usize {
        self.requests.lock().unwrap().len()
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
        (self.handler)(request)
    }
}

fn canned(request: &ModelRequest) -> ModelReply {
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
    ModelReply::new(text.to_string())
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
        max_attempts: 5,
        conflict_reruns: 3,
        conflict_backoff: Duration::from_millis(5),
    }
}

fn settings() -> QueueSettings {
    QueueSettings {
        retry_backoff: Duration::ZERO,
        retry_backoff_max: Duration::from_secs(3600),
        deadline_grace: Duration::from_secs(5),
        maintain_lease: Duration::from_secs(60),
        maintain_every: None,
    }
}

fn pipeline(model: &Arc<Script>, timing: Timing, queue: QueueSettings) -> Pipeline {
    Pipeline::new(model.models(), ontology())
        .with_timing(timing)
        .with_queue(queue)
}

/// Stores an Episode and a pending first stage without running either.
async fn queue_episode(w: &World, pipeline: &Pipeline, content: &str) -> EpisodeId {
    let mut r = AddEpisode::new(Scope::new(SCOPE), content, at(2024, 3, 1));
    r.tenant = Some(w.tenant);
    r.wait = false;
    pipeline.add_episode(&w.caller(), r).await.unwrap().episode
}

async fn count(w: &World, table: &str) -> i64 {
    w.db.admin()
        .await
        .query_one(&format!("select count(*) from gnomon.{table}"), &[])
        .await
        .unwrap()
        .get(0)
}

const LONG: Duration = Duration::from_secs(60);

#[tokio::test]
async fn a_queued_episode_is_run_stage_by_stage_and_the_report_counts_them() {
    let w = World::new().await;
    let model = Script::steady();
    let p = pipeline(&model, fast(), settings());
    let episode = queue_episode(&w, &p, "Jo's account owns Acme Ltd.").await;
    assert_eq!(model.calls(), 0, "wait: false runs no stage");

    let report = p.run_queue(&w.caller(), w.tenant, LONG, 10).await.unwrap();

    assert_eq!(report.stages, 2);
    assert_eq!(report.succeeded, 2);
    assert_eq!(report.stopped, QueueStop::Empty);
    assert_eq!(report.left_due.stages, 0);
    assert_eq!(count(&w, "node").await, 2);
    let records = w.stage_records_of(SCOPE, episode).await;
    assert!(records.iter().all(|r| r.status == StageStatus::Succeeded));
    let again = p.run_queue(&w.caller(), w.tenant, LONG, 10).await.unwrap();
    assert_eq!(again.stages, 0);
}

/// A stage that reads a row the Store cannot read, here from a
/// `gnomon.read_episode` replaced by hand, fails like any other failed
/// stage, and the worker goes on to claim the next one (spec #278).
#[tokio::test]
async fn a_stage_that_meets_a_wrong_shaped_function_fails_and_the_worker_claims_the_next() {
    let w = World::new().await;
    let model = Script::steady();
    let timing = Timing {
        max_attempts: 1,
        ..fast()
    };
    let p = pipeline(&model, timing, settings());
    // The older Episode is claimed first.
    let unreadable = queue_episode(&w, &p, "An Episode that reads as no text.").await;
    let readable = queue_episode(&w, &p, "Jo's account owns Acme Ltd.").await;
    replace_column(
        &w.db,
        "read_episode",
        "uuid, uuid",
        "content",
        "text",
        "nullif(content, 'An Episode that reads as no text.')",
    )
    .await;

    let report = p.run_queue(&w.caller(), w.tenant, LONG, 10).await.unwrap();

    assert_eq!(report.failed, 1, "{report:?}");
    assert_eq!(report.succeeded, 2, "{report:?}");
    assert_eq!(report.stopped, QueueStop::Empty);
    let failed = w.stage_records_of(SCOPE, unreadable).await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].status, StageStatus::Failed);
    assert_eq!(failed[0].last_error.as_ref().unwrap().code, "store.error");
    // The record keeps `store.error` for `Error::Database` too, so the read
    // the stage made is made again here: it is a row the Store cannot read,
    // and not a statement Postgres refused.
    match w.caller().read_episode(w.tenant, unreadable).await {
        Err(Error::UnexpectedRow(message)) => assert_eq!(
            message,
            "gnomon.read_episode, column content: null, which the column cannot hold"
        ),
        other => panic!("expected an unexpected row, got {other:?}"),
    }
    let finished = w.stage_records_of(SCOPE, readable).await;
    assert!(finished.iter().all(|r| r.status == StageStatus::Succeeded));
}

/// Queues `stage` alone for a new Episode, as any caller of the public
/// `write_stages` may, and returns the Episode.
async fn queue_stage(w: &World, stage: &str) -> EpisodeId {
    let episode = w.episode(at(2024, 3, 1), None).await;
    w.caller()
        .write_stages(w.tenant, &[StageWrite::pending(episode, stage)])
        .await
        .unwrap();
    episode
}

/// A stage of a name this build runs no stage under is recorded as a failed
/// attempt to run again, as a replica of another build may know the name,
/// and the worker goes on to claim the next stage.
#[tokio::test]
async fn a_stage_of_a_name_no_stage_has_is_retried_and_the_worker_claims_the_next() {
    let w = World::new().await;
    let model = Script::steady();
    let timing = Timing {
        max_attempts: 2,
        ..fast()
    };
    let p = pipeline(&model, timing, settings());
    let unknown = queue_stage(&w, "summaries").await;
    let known = queue_episode(&w, &p, "Jo's account owns Acme Ltd.").await;

    let report = p.run_queue(&w.caller(), w.tenant, LONG, 10).await.unwrap();

    // The first attempt is retried, and the second is the last.
    assert_eq!(report.retried, 1, "{report:?}");
    assert_eq!(report.failed, 1, "{report:?}");
    assert_eq!(report.succeeded, 2, "{report:?}");
    assert_eq!(report.stopped, QueueStop::Empty);
    let failed = w.stage_records_of(SCOPE, unknown).await;
    assert_eq!(failed.len(), 1);
    assert_eq!(failed[0].status, StageStatus::Failed);
    assert_eq!(failed[0].attempts, 2);
    assert_eq!(failed[0].last_error.as_ref().unwrap().code, "stage.unknown");
    let finished = w.stage_records_of(SCOPE, known).await;
    assert!(finished.iter().all(|r| r.status == StageStatus::Succeeded));
}

/// A Pipeline with no embedder that claims an embeddings stage, which one
/// with an embedder queued, records a failed attempt to run again, so a
/// replica with an embedder may take it, and claims the next stage.
#[tokio::test]
async fn an_embeddings_stage_claimed_with_no_embedder_is_retried_and_the_worker_claims_the_next() {
    let w = World::new().await;
    let model = Script::steady();
    // The retry is not due again within the call.
    let queue = QueueSettings {
        retry_backoff: Duration::from_secs(3600),
        ..settings()
    };
    let p = pipeline(&model, fast(), queue);
    let unembedded = queue_stage(&w, "embeddings").await;
    let known = queue_episode(&w, &p, "Jo's account owns Acme Ltd.").await;

    let report = p.run_queue(&w.caller(), w.tenant, LONG, 10).await.unwrap();

    assert_eq!(report.retried, 1, "{report:?}");
    assert_eq!(report.failed, 0, "{report:?}");
    assert_eq!(report.succeeded, 2, "{report:?}");
    assert_eq!(report.stopped, QueueStop::Empty);
    let retried = w.stage_records_of(SCOPE, unembedded).await;
    assert_eq!(retried.len(), 1);
    assert_eq!(retried[0].status, StageStatus::Retry);
    assert_eq!(
        retried[0].last_error.as_ref().unwrap().code,
        "stage.no_embedder"
    );
    let finished = w.stage_records_of(SCOPE, known).await;
    assert!(finished.iter().all(|r| r.status == StageStatus::Succeeded));
}

#[tokio::test]
async fn the_stage_limit_and_the_deadline_stop_the_call_and_report_what_is_left() {
    let w = World::new().await;
    let model = Script::steady();
    let p = pipeline(&model, fast(), settings());
    for i in 0..3 {
        queue_episode(&w, &p, &format!("Episode {i}")).await;
    }

    let limited = p.run_queue(&w.caller(), w.tenant, LONG, 2).await.unwrap();
    assert_eq!(limited.stages, 2);
    assert_eq!(limited.stopped, QueueStop::StageLimit);
    assert!(limited.left_due.stages >= 1, "{limited:?}");

    let late = p
        .run_queue(&w.caller(), w.tenant, Duration::ZERO, 10)
        .await
        .unwrap();
    assert_eq!(late.stages, 0);
    assert_eq!(late.stopped, QueueStop::Deadline);
    assert_eq!(late.left_due, limited.left_due);

    let rest = p.run_queue(&w.caller(), w.tenant, LONG, 100).await.unwrap();
    assert_eq!(rest.stopped, QueueStop::Empty);
    assert_eq!(limited.stages + rest.stages, 6);
}

#[tokio::test]
async fn a_stage_running_at_the_deadline_is_abandoned_and_the_next_worker_finishes_it_after_the_lease()
 {
    let w = World::new().await;
    let hung = Arc::new(AtomicUsize::new(0));
    let model = {
        let hung = hung.clone();
        Script::new(move |r| {
            let reply = canned(r);
            let first = r.schema["properties"].get("mentions").is_some()
                && hung.fetch_add(1, Ordering::SeqCst) == 0;
            Box::pin(async move {
                if first {
                    std::future::pending::<()>().await;
                }
                Ok(reply)
            })
        })
    };
    // The lease is 1.5 seconds, and the stage is given 100 ms and a grace of
    // 100 ms.
    let timing = Timing {
        stage_deadline: Duration::from_millis(1500),
        lease_margin: Duration::ZERO,
        ..fast()
    };
    let queue = QueueSettings {
        deadline_grace: Duration::from_millis(100),
        ..settings()
    };
    let p = pipeline(&model, timing, queue);
    let episode = queue_episode(&w, &p, "Jo's account owns Acme Ltd.").await;

    let report = p
        .run_queue(&w.caller(), w.tenant, Duration::from_millis(100), 10)
        .await
        .unwrap();

    assert_eq!(report.abandoned, 1);
    assert_eq!(report.stopped, QueueStop::Deadline);
    assert_eq!(count(&w, "node").await, 0, "nothing was committed");
    let records = w.stage_records_of(SCOPE, episode).await;
    assert_eq!(records[0].status, StageStatus::Running);
    // The lease has not ended, so the stage is not due.
    assert_eq!(report.left_due.stages, 0);
    let early = p.run_queue(&w.caller(), w.tenant, LONG, 10).await.unwrap();
    assert_eq!(early.stages, 0);

    tokio::time::sleep(Duration::from_millis(1600)).await;
    let next = p.run_queue(&w.caller(), w.tenant, LONG, 10).await.unwrap();
    assert_eq!(next.succeeded, 2, "{next:?}");
    assert_eq!(count(&w, "node").await, 2);
}

#[tokio::test]
async fn a_lease_that_a_crashed_worker_left_ends_and_another_worker_finishes_the_stage() {
    let w = World::new().await;
    let model = Script::steady();
    let p = pipeline(&model, fast(), settings());
    let episode = queue_episode(&w, &p, "Jo's account owns Acme Ltd.").await;
    // A worker claims the stage and dies: it never finishes the record.
    let dead = w
        .caller()
        .claim_stage(w.tenant, None, Duration::from_millis(300))
        .await
        .unwrap()
        .expect("a stage is due");
    assert_eq!(dead.attempts, 1);

    let early = p.run_queue(&w.caller(), w.tenant, LONG, 10).await.unwrap();
    assert_eq!(early.stages, 0, "the lease has not ended");

    tokio::time::sleep(Duration::from_millis(400)).await;
    let late = p.run_queue(&w.caller(), w.tenant, LONG, 10).await.unwrap();
    assert_eq!(late.succeeded, 2);
    let records = w.stage_records_of(SCOPE, episode).await;
    assert_eq!(records[0].attempts, 2, "the second claim counted");
    assert!(records.iter().all(|r| r.status == StageStatus::Succeeded));
}

#[tokio::test]
async fn a_failure_waits_twice_as_long_each_time_and_the_last_attempt_stays_failed() {
    let w = World::new().await;
    let model = Script::failing(|| ModelError::Network {
        reason: "down".into(),
    });
    let timing = Timing {
        max_attempts: 3,
        ..fast()
    };
    let queue = QueueSettings {
        retry_backoff: Duration::from_millis(400),
        ..settings()
    };
    let p = pipeline(&model, timing, queue);
    let episode = queue_episode(&w, &p, "Jo's account owns Acme Ltd.").await;

    let first = p.run_queue(&w.caller(), w.tenant, LONG, 10).await.unwrap();
    assert_eq!((first.stages, first.retried), (1, 1));
    assert_eq!(first.left_due.stages, 0, "the retry is not due yet");
    let record = &w.stage_records_of(SCOPE, episode).await[0];
    assert_eq!(record.status, StageStatus::Retry);
    let wait = |r: &gnomon::StageRecord| {
        (r.retry_at.unwrap().as_millisecond() - r.updated_at.as_millisecond()) as f64 / 1000.0
    };
    assert!((wait(record) - 0.4).abs() < 0.01, "{}", wait(record));

    assert_eq!(
        p.run_queue(&w.caller(), w.tenant, LONG, 10)
            .await
            .unwrap()
            .stages,
        0
    );
    tokio::time::sleep(Duration::from_millis(450)).await;
    let second = p.run_queue(&w.caller(), w.tenant, LONG, 10).await.unwrap();
    assert_eq!((second.stages, second.retried), (1, 1));
    let record = &w.stage_records_of(SCOPE, episode).await[0];
    assert!((wait(record) - 0.8).abs() < 0.01, "{}", wait(record));

    tokio::time::sleep(Duration::from_millis(850)).await;
    let third = p.run_queue(&w.caller(), w.tenant, LONG, 10).await.unwrap();
    assert_eq!((third.stages, third.failed), (1, 1));
    let record = &w.stage_records_of(SCOPE, episode).await[0];
    assert_eq!(record.status, StageStatus::Failed);
    assert_eq!(record.attempts, 3);
    assert_eq!(record.last_error.as_ref().unwrap().code, "model.network");

    // It stays failed, and visible.
    tokio::time::sleep(Duration::from_millis(100)).await;
    let after = p.run_queue(&w.caller(), w.tenant, LONG, 10).await.unwrap();
    assert_eq!(after.stages, 0);
    assert_eq!(after.left_due.stages, 0);
    assert_eq!(
        model.calls(),
        3,
        "the Mentions call of each attempt, and nothing after"
    );
}

#[tokio::test]
async fn a_refusal_is_never_retried() {
    let w = World::new().await;
    let model = Script::failing(|| ModelError::Refused {
        reason: "no".into(),
    });
    let p = pipeline(&model, fast(), settings());
    let episode = queue_episode(&w, &p, "Jo's account owns Acme Ltd.").await;

    let report = p.run_queue(&w.caller(), w.tenant, LONG, 10).await.unwrap();

    assert_eq!((report.stages, report.failed, report.retried), (1, 1, 0));
    let record = &w.stage_records_of(SCOPE, episode).await[0];
    assert_eq!(record.status, StageStatus::Failed);
    assert_eq!(record.attempts, 1);
    assert_eq!(record.last_error.as_ref().unwrap().code, "model.refused");
    let calls = model.calls();
    assert_eq!(
        p.run_queue(&w.caller(), w.tenant, LONG, 10)
            .await
            .unwrap()
            .stages,
        0
    );
    assert_eq!(model.calls(), calls);
}

#[tokio::test]
async fn two_workers_never_run_a_stage_twice() {
    let w = World::new().await;
    let model = Script::steady();
    let p = pipeline(&model, fast(), settings());
    let mut episodes = Vec::new();
    for i in 0..4 {
        episodes.push(queue_episode(&w, &p, &format!("Episode {i}")).await);
    }
    let (a, b) = (w.caller(), w.caller());

    let (one, two) = tokio::join!(
        p.run_queue(&a, w.tenant, LONG, 100),
        p.run_queue(&b, w.tenant, LONG, 100),
    );

    let (one, two) = (one.unwrap(), two.unwrap());
    // Two graph writes in one Scope may conflict. That attempt is retried.
    let rest = p.run_queue(&a, w.tenant, LONG, 100).await.unwrap();
    assert_eq!(one.succeeded + two.succeeded + rest.succeeded, 8);
    assert_eq!(one.failed + two.failed + rest.failed, 0);
    // A stage claimed twice would have an attempt no retry accounts for.
    let mut extra = 0;
    for e in episodes {
        for r in w.stage_records_of(SCOPE, e).await {
            assert_eq!(r.status, StageStatus::Succeeded);
            extra += usize::try_from(r.attempts - 1).unwrap();
        }
    }
    assert_eq!(extra, one.retried + two.retried + rest.retried);
}

#[tokio::test]
async fn an_erasure_queues_maintain_once_and_a_run_clears_the_request() {
    let w = World::new().await;
    let model = Script::steady();
    let p = pipeline(&model, fast(), settings());
    let first = queue_episode(&w, &p, "Jo's account owns Acme Ltd.").await;
    let _second = queue_episode(&w, &p, "Jo's account owns Acme Ltd, again.").await;
    p.run_queue(&w.caller(), w.tenant, LONG, 100).await.unwrap();
    assert_eq!(w.caller().count_due(w.tenant).await.unwrap().maintains, 0);

    w.erase(first).await;

    assert_eq!(w.caller().count_due(w.tenant).await.unwrap().maintains, 1);
    let report = p.run_queue(&w.caller(), w.tenant, LONG, 100).await.unwrap();
    assert_eq!(report.maintained, 1);
    assert_eq!(report.stopped, QueueStop::Empty);
    assert_eq!(report.left_due.maintains, 0);
    let again = p.run_queue(&w.caller(), w.tenant, LONG, 100).await.unwrap();
    assert_eq!(again.maintained, 0);
}

#[tokio::test]
async fn an_erasure_that_leaves_episodes_and_no_node_queues_maintain() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    // F stays and writes nothing.
    w.episode(at(2024, 1, 2), None).await;
    w.node("account", e, ValidTime::UNKNOWN, json!({ "plan": "basic" }))
        .await;

    let erased = w.erase(e).await;

    assert_eq!(erased.erased_nodes.len(), 1);
    assert_eq!(w.caller().count_due(w.tenant).await.unwrap().maintains, 1);
}

#[tokio::test]
async fn an_erasure_that_leaves_a_node_and_no_episode_queues_maintain() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    w.node("account", e, ValidTime::UNKNOWN, json!({ "plan": "basic" }))
        .await;
    // A Node no Episode describes stays.
    w.bare_node_in(SCOPE, "account").await;

    w.erase(e).await;

    assert_eq!(w.caller().count_due(w.tenant).await.unwrap().maintains, 1);
}

#[tokio::test]
async fn an_erasure_of_a_scope_clears_its_maintain_request_and_no_other_scopes() {
    let w = World::new().await;
    // An Erasure in each Scope that leaves the Scope something queues
    // maintain for it.
    let s1 = w.episode(at(2024, 1, 1), None).await;
    w.episode(at(2024, 1, 2), None).await;
    w.node(
        "account",
        s1,
        ValidTime::UNKNOWN,
        json!({ "plan": "basic" }),
    )
    .await;
    let b1 = w
        .episode_in("billing", at(2024, 1, 3), "billing's Episode")
        .await;
    w.episode_in("billing", at(2024, 1, 4), "billing's other Episode")
        .await;
    w.node_in("billing", "company", b1, json!({ "name": "Acme" }))
        .await;
    w.erase(s1).await;
    w.worker_in("billing")
        .erase_episode(w.tenant, b1)
        .await
        .unwrap();
    // A user of both Scopes sees both requests.
    let both = w.seeing(&[SCOPE, "billing"]);
    assert_eq!(both.count_due(w.tenant).await.unwrap().maintains, 2);

    w.erase_scope("billing").await;

    // billing has nothing left to rebuild, and support's request stays.
    let claim = both
        .claim_maintain(w.tenant, Duration::from_secs(600))
        .await
        .unwrap()
        .expect("support is still due");
    assert_eq!(claim.scope, Scope::new(SCOPE));
    assert!(
        both.claim_maintain(w.tenant, Duration::from_secs(600))
            .await
            .unwrap()
            .is_none()
    );
}

#[tokio::test]
async fn an_erasure_during_a_run_leaves_the_scope_due() {
    let w = World::new().await;
    let model = Script::steady();
    let p = pipeline(&model, fast(), settings());
    let episode = queue_episode(&w, &p, "Jo's account owns Acme Ltd.").await;
    queue_episode(&w, &p, "Another Episode keeps the Scope.").await;
    p.run_queue(&w.caller(), w.tenant, LONG, 100).await.unwrap();
    w.caller()
        .schedule_maintain(w.tenant, Duration::from_secs(3600))
        .await
        .unwrap();
    let claim = w
        .caller()
        .claim_maintain(w.tenant, LONG)
        .await
        .unwrap()
        .expect("a never-run Scope is due");
    assert_eq!(claim.scope, Scope::new(SCOPE));
    assert!(
        w.caller()
            .claim_maintain(w.tenant, LONG)
            .await
            .unwrap()
            .is_none()
    );

    w.erase(episode).await;
    w.caller()
        .finish_maintain(
            w.tenant,
            &claim,
            &MaintainOutcome::Succeeded {
                next: Some(Duration::from_secs(3600)),
            },
        )
        .await
        .unwrap();

    assert_eq!(w.caller().count_due(w.tenant).await.unwrap().maintains, 1);
    // A finish for a claim that another has replaced is refused.
    let err = w
        .caller()
        .finish_maintain(w.tenant, &claim, &MaintainOutcome::Succeeded { next: None })
        .await
        .unwrap_err();
    assert!(matches!(err, gnomon::Error::StageClaimLost(_)), "{err:?}");
}

#[tokio::test]
async fn a_schedule_runs_maintain_for_a_new_scope_and_again_after_the_interval() {
    let w = World::new().await;
    let model = Script::steady();
    let queue = QueueSettings {
        maintain_every: Some(Duration::from_millis(500)),
        ..settings()
    };
    let p = pipeline(&model, fast(), queue);

    let first = p.run_queue(&w.caller(), w.tenant, LONG, 10).await.unwrap();
    assert_eq!(first.maintained, 1);
    let second = p.run_queue(&w.caller(), w.tenant, LONG, 10).await.unwrap();
    assert_eq!(second.maintained, 0, "not due again yet");

    tokio::time::sleep(Duration::from_millis(600)).await;
    let third = p.run_queue(&w.caller(), w.tenant, LONG, 10).await.unwrap();
    assert_eq!(third.maintained, 1);
}

#[tokio::test]
async fn the_worker_loop_stops_claiming_when_it_is_told_to_and_leaves_no_stage_running() {
    let w = World::new().await;
    let slow = Script::new(|r| {
        let reply = canned(r);
        Box::pin(async move {
            tokio::time::sleep(Duration::from_millis(120)).await;
            Ok(reply)
        })
    });
    let p = pipeline(&slow, fast(), settings());
    let mut episodes = Vec::new();
    for i in 0..3 {
        episodes.push(queue_episode(&w, &p, &format!("Episode {i}")).await);
    }
    let stop = Stop::new();
    let worker = WorkerSettings {
        batch_deadline: LONG,
        batch_stages: 100,
        poll_interval: Duration::from_millis(20),
    };
    let caller = w.caller();

    let (report, ()) = tokio::join!(p.work(&caller, w.tenant, &worker, &stop), async {
        tokio::time::sleep(Duration::from_millis(500)).await;
        stop.stop();
    });

    assert!(report.stages >= 1 && report.stages < 6, "{report:?}");
    assert_eq!(report.abandoned, 0);
    let mut unfinished = 0;
    for e in episodes {
        for r in w.stage_records_of(SCOPE, e).await {
            assert_ne!(r.status, StageStatus::Running, "{r:?}");
            unfinished += usize::from(r.status != StageStatus::Succeeded);
        }
    }
    assert!(unfinished > 0, "it stopped before the queue was empty");

    // A worker with a fresh flag finishes the rest.
    let fresh = Stop::new();
    let finish = async {
        loop {
            if w.caller().count_due(w.tenant).await.unwrap().stages == 0 {
                fresh.stop();
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    let (rest, ()) = tokio::join!(p.work(&caller, w.tenant, &worker, &fresh), finish);
    assert_eq!(report.succeeded + rest.succeeded, 6);
}

/// A model that writes any Node Summary it is asked for.
fn summarizer() -> Arc<Script> {
    Script::new(|r| {
        assert!(r.schema["properties"].get("summary").is_some(), "{r:?}");
        Box::pin(async {
            Ok(ModelReply::new(
                json!({ "summary": "Jo's account." }).to_string(),
            ))
        })
    })
}

/// A Scope with one Node that has no Summary, due for `maintain`.
async fn due_for_maintain(w: &World) {
    let ep = w.episode(at(2024, 1, 1), None).await;
    w.node("account", ep, ValidTime::UNKNOWN, json!({ "name": "Jo" }))
        .await;
    w.caller()
        .schedule_maintain(w.tenant, Duration::from_secs(3600))
        .await
        .unwrap();
}

#[tokio::test]
async fn a_maintain_run_the_store_fails_records_a_conflict_and_a_lost_connection_apart() {
    let w = World::new().await;
    due_for_maintain(&w).await;
    let model = summarizer();
    let p = pipeline(&model, fast(), settings());
    let admin = w.db.admin().await;
    // Each insert of a Summary fails, first with a serialization failure,
    // then by losing its connection.
    for (fail, code) in [
        (
            "raise exception using errcode = 'serialization_failure'",
            "store.conflict",
        ),
        (
            "perform pg_terminate_backend(pg_backend_pid())",
            "store.unavailable",
        ),
    ] {
        admin
            .batch_execute(&format!(
                "create or replace function public.fail_summary() returns trigger
                   language plpgsql security definer as $$ begin {fail}; return new; end $$;
                 create or replace trigger fail_summary before insert on gnomon.summary
                   for each row execute function public.fail_summary();"
            ))
            .await
            .unwrap();

        let report = p.run_queue(&w.caller(), w.tenant, LONG, 1).await.unwrap();

        assert_eq!(report.maintained, 1, "{report:?}");
        let recorded: Option<String> = admin
            .query_one("select last_error_code from gnomon.maintain_request", &[])
            .await
            .unwrap()
            .get(0);
        assert_eq!(recorded.as_deref(), Some(code));
    }
}

#[tokio::test]
async fn a_maintain_run_at_the_deadline_is_abandoned() {
    let w = World::new().await;
    due_for_maintain(&w).await;
    let hung = Script::new(|_| Box::pin(std::future::pending()));
    let p = pipeline(
        &hung,
        fast(),
        QueueSettings {
            deadline_grace: Duration::from_millis(100),
            ..settings()
        },
    );

    let report = p
        .run_queue(&w.caller(), w.tenant, Duration::from_millis(200), 10)
        .await
        .unwrap();

    assert_eq!((report.maintained, report.abandoned), (0, 1), "{report:?}");
    assert_eq!(report.stopped, QueueStop::Deadline);
}

#[tokio::test]
async fn the_worker_loop_adds_up_what_each_call_ran() {
    let w = World::new().await;
    // The model refuses the first Episode, which fails for good. Its first
    // call for the second fails in a way that may pass, so that stage runs
    // twice, and then both of its stages succeed. `maintain` runs once.
    let flaked = Arc::new(AtomicUsize::new(0));
    let flakes = flaked.clone();
    let model = Script::new(move |r| {
        let text = &r.messages[0].text;
        let refused = text.contains("REFUSE");
        let flaky = text.contains("FLAKY") && flakes.fetch_add(1, Ordering::SeqCst) == 0;
        let reply = if r.schema["properties"].get("summary").is_some() {
            ModelReply::new(json!({ "summary": "A summary." }).to_string())
        } else {
            canned(r)
        };
        Box::pin(async move {
            if refused {
                return Err(ModelError::Refused {
                    reason: "no".into(),
                });
            }
            if flaky {
                return Err(ModelError::Network {
                    reason: "dropped".into(),
                });
            }
            Ok(reply)
        })
    });
    let p = pipeline(&model, fast(), settings());
    let refused = queue_episode(&w, &p, "REFUSE this one.").await;
    let fine = queue_episode(&w, &p, "FLAKY: Jo's account owns Acme Ltd.").await;
    w.caller()
        .schedule_maintain(w.tenant, Duration::from_secs(3600))
        .await
        .unwrap();
    let stop = Stop::new();
    // The loop waits only after a call that found nothing due, so this wait
    // comes once, at the end, and the stop cuts it short.
    let worker = WorkerSettings {
        batch_deadline: LONG,
        batch_stages: 1,
        poll_interval: LONG,
    };
    let caller = w.caller();
    // Stop once every stage has ended and nothing is due.
    let until_done = async {
        loop {
            let ended = |records: Vec<gnomon::StageRecord>, n: usize| {
                records.len() == n
                    && records
                        .iter()
                        .all(|r| matches!(r.status, StageStatus::Succeeded | StageStatus::Failed))
            };
            let due = w.caller().count_due(w.tenant).await.unwrap();
            if ended(w.stage_records_of(SCOPE, refused).await, 1)
                && ended(w.stage_records_of(SCOPE, fine).await, 2)
                && (due.stages, due.maintains) == (0, 0)
            {
                stop.stop();
                return;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };

    let (report, ()) = tokio::time::timeout(Duration::from_secs(30), async {
        tokio::join!(p.work(&caller, w.tenant, &worker, &stop), until_done)
    })
    .await
    .expect("no wait between calls that ran something");

    assert_eq!(
        (
            report.stages,
            report.succeeded,
            report.retried,
            report.failed,
            report.maintained,
            report.abandoned,
            report.errors
        ),
        (4, 2, 1, 1, 1, 0, 0),
        "{report:?}"
    );
}

#[tokio::test]
async fn the_worker_loop_counts_the_stages_it_abandons_and_the_calls_that_fail() {
    let w = World::new().await;
    let hung = Script::new(|_| Box::pin(std::future::pending()));
    let p = pipeline(
        &hung,
        fast(),
        QueueSettings {
            deadline_grace: Duration::from_millis(50),
            ..settings()
        },
    );
    queue_episode(&w, &p, "Jo's account owns Acme Ltd.").await;
    let worker = WorkerSettings {
        batch_deadline: Duration::from_millis(100),
        batch_stages: 10,
        poll_interval: Duration::from_millis(20),
    };
    let caller = w.caller();
    let stop_after = |stop: &Stop, wait: u64| {
        let stop = stop.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(wait)).await;
            stop.stop();
        }
    };

    // The stage is still running at the deadline, and its lease outlasts the
    // rest of the loop.
    let stop = Stop::new();
    let (report, ()) = tokio::join!(
        p.work(&caller, w.tenant, &worker, &stop),
        stop_after(&stop, 1000)
    );
    assert_eq!((report.stages, report.abandoned), (0, 1), "{report:?}");
    assert_eq!(report.errors, 0);

    // A call for a Tenant the worker is not for fails, each time.
    let stop = Stop::new();
    let other = gnomon::TenantId(uuid::Uuid::new_v4());
    let (report, ()) = tokio::join!(
        p.work(&caller, other, &worker, &stop),
        stop_after(&stop, 300)
    );
    assert!(report.errors >= 1, "{report:?}");
    assert_eq!(report.stages, 0);
    // Each of those calls failed as this one does.
    let err = p.run_queue(&caller, other, LONG, 10).await.unwrap_err();
    assert!(
        matches!(
            err,
            gnomon::pipeline::PipelineError::Store(gnomon::Error::TenantMismatch(_))
        ),
        "{err:?}"
    );
}

/// As in `add_episode.rs`, for the stage the queue runs.
#[tokio::test]
async fn a_queued_stage_does_not_sleep_past_its_deadline_for_a_retry_after() {
    let w = World::new().await;
    let model = Script::failing(|| ModelError::Status {
        status: 429,
        code: None,
        retry_after: Some(Duration::from_secs(20)),
    });
    let timing = Timing {
        stage_deadline: Duration::from_secs(10),
        ..fast()
    };
    // The default budget, whose longest wait is over the 20 seconds.
    let p = Pipeline::new(Models::new(model.clone(), model.clone()), ontology())
        .with_timing(timing)
        .with_queue(settings());
    let episode = queue_episode(&w, &p, "Jo's account owns Acme Ltd.").await;

    let report = p.run_queue(&w.caller(), w.tenant, LONG, 1).await.unwrap();

    assert_eq!(report.stages, 1);
    let record = &w.stage_records_of(SCOPE, episode).await[0];
    let error = record.last_error.as_ref().unwrap();
    assert_eq!(
        (error.code.as_str(), error.status),
        ("model.status", Some(429))
    );
    assert_eq!(model.calls(), 1);
}
