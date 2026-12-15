//! The Scope's lock inside `add_episode` (#32, stories 41 and 42): two
//! Episodes that mention the same new name make one Node, the lock is held
//! for the lookup and the writes and never across a model call, a lock
//! timeout retries the stage, and the write queues behind an Erasure. The
//! model is a scripted client, so the suite needs no network and no key.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use gnomon::model::{AttemptBudget, ModelClient, ModelFuture, ModelReply, ModelRequest, Models};
use gnomon::pipeline::{
    AddEpisode, HoldOutcome, KindBrief, Ontology, Pipeline, StageReport, Timing,
};
use gnomon::{Scope, ValidTime};
use serde_json::{Value, json};
use support::erasure::{SCOPE, World, at};
use tokio::sync::Barrier;

/// Answers mention, Edge and judgement calls, and notes whether the Scope's
/// lock was held when each call arrived.
struct Script {
    mentions: Vec<(&'static str, &'static str)>,
    judgement: Value,
    /// Both Episodes reach the write together: each waits here at its Edge
    /// call, which follows every lookup and precedes the write.
    gate: Option<Arc<Barrier>>,
    watch: Arc<Watch>,
    judgements: AtomicUsize,
}

/// What a test learns from the Postgres server about the Scope's lock.
struct Watch {
    admin: tokio_postgres::Client,
    key: i64,
    calls_while_held: AtomicUsize,
    calls: Mutex<usize>,
}

impl Watch {
    async fn new(w: &World) -> Arc<Watch> {
        let admin = w.db.admin().await;
        let key: i64 = admin
            .query_one(
                "select hashtextextended($1::text || '/scope/' || $2::text, 0)",
                &[&w.tenant.0.to_string(), &SCOPE],
            )
            .await
            .unwrap()
            .get(0);
        Arc::new(Watch {
            admin,
            key,
            calls_while_held: AtomicUsize::new(0),
            calls: Mutex::new(0),
        })
    }

    /// Whether any session holds the Scope's advisory lock.
    async fn held(&self) -> bool {
        self.sessions(true).await > 0
    }

    /// Whether any session waits for the Scope's advisory lock.
    async fn waited_for(&self) -> bool {
        self.sessions(false).await > 0
    }

    /// The sessions that hold the Scope's advisory lock, or wait for it.
    async fn sessions(&self, granted: bool) -> i64 {
        self.admin
            .query_one(
                "select count(*) from pg_locks where locktype = 'advisory' and granted = $2 \
                 and ((classid::bigint << 32) | objid::bigint) = $1",
                &[&self.key, &granted],
            )
            .await
            .unwrap()
            .get(0)
    }

    async fn note_call(&self) {
        *self.calls.lock().unwrap() += 1;
        if self.held().await {
            self.calls_while_held.fetch_add(1, Ordering::SeqCst);
        }
    }
}

impl Script {
    fn new(
        watch: &Arc<Watch>,
        gate: Option<&Arc<Barrier>>,
        mentions: Vec<(&'static str, &'static str)>,
        judgement: Value,
    ) -> Arc<Self> {
        Arc::new(Script {
            mentions,
            judgement,
            gate: gate.cloned(),
            watch: watch.clone(),
            judgements: AtomicUsize::new(0),
        })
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
        Box::pin(async move {
            // The Sentence stage holds no lock, so a call of it while another
            // Episode's write holds the Scope's lock is not a call under a lock.
            if request.schema["properties"].get("sentences").is_none() {
                self.watch.note_call().await;
            }
            let text = if request.schema["properties"].get("mentions").is_some() {
                let list: Vec<Value> = self
                    .mentions
                    .iter()
                    .map(|(name, kind)| json!({ "name": name, "kind": kind }))
                    .collect();
                json!({ "mentions": list })
            } else if request.schema["properties"].get("nodes").is_some() {
                json!({ "nodes": [] })
            } else if request.schema["properties"].get("sentences").is_some() {
                json!({ "sentences": [{ "index": 0, "sentence": "An account owns a company" }] })
            } else if request.schema["properties"].get("judgements").is_some() {
                self.judgements.fetch_add(1, Ordering::SeqCst);
                self.judgement.clone()
            } else {
                if let Some(gate) = &self.gate {
                    gate.wait().await;
                }
                json!({ "edges": [{
                    "source": 0, "target": 1, "kind": "owns",
                    "valid_from": { "value": "", "precision": "unknown" },
                    "valid_to": { "value": "", "precision": "unknown" }
                }] })
            }
            .to_string();
            Ok(ModelReply::new(text))
        })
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

fn fast(max_attempts: i32) -> Timing {
    Timing {
        stage_deadline: Duration::from_secs(30),
        lease_margin: Duration::from_secs(30),
        poll_interval: Duration::from_millis(20),
        max_attempts,
        conflict_reruns: 1,
        conflict_backoff: Duration::from_millis(10),
    }
}

fn request(w: &World, text: &str) -> AddEpisode {
    let mut r = AddEpisode::new(Scope::new(SCOPE), text, at(2024, 3, 1));
    r.tenant = Some(w.tenant);
    r
}

async fn count_nodes(w: &World, kind: &str) -> i64 {
    w.db.admin()
        .await
        .query_one("select count(*) from gnomon.node where kind = $1", &[&kind])
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
async fn the_watch_sees_a_held_scope_lock() {
    let w = World::new().await;
    let watch = Watch::new(&w).await;
    assert!(!watch.held().await);
    let mut tx = w.caller().transaction(Some(w.tenant)).await.unwrap();
    tx.lock_scope(&Scope::new(SCOPE), Duration::from_secs(1))
        .await
        .unwrap();
    assert!(
        watch.held().await,
        "the control: the lock shows in pg_locks"
    );
    tx.rollback().await.unwrap();
    assert!(!watch.held().await);
}

#[tokio::test]
async fn two_concurrent_episodes_naming_the_same_new_company_make_one_node() {
    let w = World::new().await;
    let watch = Watch::new(&w).await;
    let gate = Arc::new(Barrier::new(2));
    let mentions = vec![("Jo", "account"), ("Initech", "company")];
    let a = Script::new(&watch, Some(&gate), mentions.clone(), json!({}));
    let b = Script::new(&watch, Some(&gate), mentions, json!({}));
    let pa = Pipeline::new(a.models(), ontology()).with_timing(fast(1));
    let pb = Pipeline::new(b.models(), ontology()).with_timing(fast(1));
    let (ca, cb) = (w.caller(), w.caller());

    let (ra, rb) = tokio::join!(
        pa.add_episode(&ca, request(&w, "Jo owns Initech.")),
        pb.add_episode(&cb, request(&w, "Jo owns Initech, as agreed."))
    );

    assert!(ra.unwrap().is_complete());
    assert!(rb.unwrap().is_complete());
    assert_eq!(count_nodes(&w, "company").await, 1, "one Initech");
    assert_eq!(count_nodes(&w, "account").await, 1, "one Jo");
    assert_eq!(watch.calls_while_held.load(Ordering::SeqCst), 0);
    // Both exact matches were found with no judgement.
    assert_eq!(
        a.judgements.load(Ordering::SeqCst) + b.judgements.load(Ordering::SeqCst),
        0
    );
}

#[tokio::test]
async fn a_mention_that_gained_a_match_under_the_lock_is_judged_again_with_no_lock_held() {
    let w = World::new().await;
    let watch = Watch::new(&w).await;
    let gate = Arc::new(Barrier::new(2));
    let judged_same =
        json!({ "judgements": [{ "mention": 0, "decision": "same", "candidate": 0 }] });
    let a = Script::new(
        &watch,
        Some(&gate),
        vec![("Acme Limited", "company"), ("Jo", "account")],
        judged_same.clone(),
    );
    let b = Script::new(
        &watch,
        Some(&gate),
        vec![("Acme Ltd", "company"), ("Jo", "account")],
        judged_same,
    );
    let pa = Pipeline::new(a.models(), ontology()).with_timing(fast(1));
    let pb = Pipeline::new(b.models(), ontology()).with_timing(fast(1));
    let (ca, cb) = (w.caller(), w.caller());

    let (ra, rb) = tokio::join!(
        pa.add_episode(&ca, request(&w, "Jo owns Acme Limited.")),
        pb.add_episode(&cb, request(&w, "Jo owns Acme Ltd."))
    );

    assert!(ra.unwrap().is_complete());
    assert!(rb.unwrap().is_complete());
    assert_eq!(count_nodes(&w, "company").await, 1, "one Acme");
    // Whichever Episode took the lock second judged the other's Node once.
    let judged = a.judgements.load(Ordering::SeqCst) + b.judgements.load(Ordering::SeqCst);
    assert_eq!(judged, 1, "only the mention that gained a match is judged");
    assert_eq!(
        watch.calls_while_held.load(Ordering::SeqCst),
        0,
        "no model call ran while the Scope's lock was held"
    );
    let id: uuid::Uuid =
        w.db.admin()
            .await
            .query_one("select id from gnomon.node where kind = 'company'", &[])
            .await
            .unwrap()
            .get(0);
    let node = w.read(gnomon::NodeId(id), at(2024, 3, 1)).await.unwrap();
    let name = node.values["name"].as_str().unwrap().to_owned();
    let aliases: Vec<&str> = node.values["aliases"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(Value::as_str)
        .collect();
    let mut names = vec![name.as_str()];
    names.extend(aliases);
    names.sort();
    assert_eq!(
        names,
        vec!["Acme Limited", "Acme Ltd"],
        "the loser's name is an Alias"
    );
}

#[tokio::test]
async fn a_lock_timeout_runs_the_write_again_and_does_not_fail_the_episode() {
    let w = World::new().await;
    let watch = Watch::new(&w).await;
    let model = Script::new(
        &watch,
        None,
        vec![("Jo", "account"), ("Initech", "company")],
        json!({}),
    );
    let timing = Timing {
        conflict_reruns: 12,
        conflict_backoff: Duration::from_millis(20),
        ..fast(1)
    };
    let pipeline = Pipeline::new(model.models(), ontology())
        .with_timing(timing)
        .with_scope_lock_timeout(Duration::from_millis(100));
    let mut holder = w.caller().transaction(Some(w.tenant)).await.unwrap();
    holder
        .lock_scope(&Scope::new(SCOPE), Duration::from_secs(1))
        .await
        .unwrap();
    let caller = w.caller();

    let (result, ()) = tokio::join!(
        pipeline.add_episode(&caller, request(&w, "Jo owns Initech.")),
        async {
            tokio::time::sleep(Duration::from_millis(500)).await;
            holder.rollback().await.unwrap();
        }
    );

    let result = result.unwrap();
    assert!(result.is_complete(), "{:?}", result.stages);
    assert!(matches!(result.stages[0].report, StageReport::Written(_)));
    let waits = pipeline.scope_lock_waits();
    assert!(waits.waits >= 2, "the first attempts timed out: {waits:?}");
    assert_eq!(count_nodes(&w, "company").await, 1);
}

/// #303: a Pipeline built from a configuration with a one-second Scope lock
/// timeout gives up on a held lock after about a second and runs the write
/// again, as it does for the setter.
#[tokio::test]
async fn a_pipeline_built_from_configuration_times_out_on_a_held_lock_and_runs_again() {
    let w = World::new().await;
    let watch = Watch::new(&w).await;
    let model = Script::new(
        &watch,
        None,
        vec![("Jo", "account"), ("Initech", "company")],
        json!({}),
    );
    let timing = Timing {
        conflict_reruns: 12,
        conflict_backoff: Duration::from_millis(20),
        ..fast(1)
    };
    let config = gnomon::config::PipelineConfig {
        scope_lock_timeout_seconds: std::num::NonZeroU64::new(1).unwrap(),
        ..Default::default()
    };
    let pipeline = Pipeline::new(model.models(), ontology())
        .with_timing(timing)
        .with_config(&config);
    let mut holder = w.caller().transaction(Some(w.tenant)).await.unwrap();
    holder
        .lock_scope(&Scope::new(SCOPE), Duration::from_secs(1))
        .await
        .unwrap();
    let caller = w.caller();

    let (result, ()) = tokio::join!(
        pipeline.add_episode(&caller, request(&w, "Jo owns Initech.")),
        async {
            tokio::time::sleep(Duration::from_millis(2500)).await;
            holder.rollback().await.unwrap();
        }
    );

    let result = result.unwrap();
    assert!(result.is_complete(), "{:?}", result.stages);
    let waits = pipeline.scope_lock_waits();
    assert!(waits.waits >= 2, "the first attempts timed out: {waits:?}");
    // The default of 5 seconds would have waited the whole 2.5 seconds in one
    // attempt.
    assert!(waits.longest < Duration::from_millis(2000), "{waits:?}");
    assert_eq!(count_nodes(&w, "company").await, 1);
}

#[tokio::test]
async fn each_graph_write_counts_its_wait_for_the_lock_and_keeps_its_hold_oldest_first() {
    const HELD: Duration = Duration::from_millis(300);
    let w = World::new().await;
    let watch = Watch::new(&w).await;
    let model = Script::new(
        &watch,
        None,
        vec![("Jo", "account"), ("Initech", "company")],
        json!({}),
    );
    let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast(1));
    let mut holder = w.caller().transaction(Some(w.tenant)).await.unwrap();
    holder
        .lock_scope(&Scope::new(SCOPE), Duration::from_secs(1))
        .await
        .unwrap();
    let caller = w.caller();

    // The first write waits for the lock until the holder lets it go, at
    // least HELD after the write is seen waiting. The catalog read is a sync
    // point, not an assertion.
    let (first, ()) = tokio::join!(
        pipeline.add_episode(&caller, request(&w, "Jo owns Initech.")),
        async {
            while !watch.waited_for().await {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
            tokio::time::sleep(HELD).await;
            holder.rollback().await.unwrap();
        }
    );
    assert!(first.unwrap().is_complete());
    let waits = pipeline.scope_lock_waits();
    assert_eq!(waits.waits, 1, "{waits:?}");
    assert!(waits.total >= HELD, "{waits:?}");
    assert_eq!(waits.longest, waits.total, "{waits:?}");

    // The second takes it at once.
    let second = pipeline
        .add_episode(&caller, request(&w, "Jo owns Initech, as agreed."))
        .await
        .unwrap();
    assert!(second.is_complete());
    let after = pipeline.scope_lock_waits();
    assert_eq!(after.waits, 2, "{after:?}");
    assert!(after.total >= waits.total, "{after:?}");
    assert!(after.longest >= HELD, "{after:?}");

    let holds = pipeline.scope_lock_holds();
    assert_eq!(holds.len(), 2, "one hold for each write: {holds:?}");
    assert_eq!(
        holds[0].nodes_created, 2,
        "the first write made Jo and Initech"
    );
    assert_eq!(holds[1].nodes_created, 0, "the second found them");
    for hold in &holds {
        assert_eq!(hold.outcome, HoldOutcome::Committed);
        assert!(hold.end > Duration::ZERO, "the commit takes time: {hold:?}");
        assert_eq!(
            hold.write(),
            hold.nodes + hold.edges + hold.stage + hold.end,
            "the write is every part after the lookup: {hold:?}"
        );
        assert!(hold.total >= hold.lookup + hold.write(), "{hold:?}");
    }
}

#[tokio::test]
async fn a_stage_that_keeps_timing_out_is_left_due_again_and_a_retry_finishes_it() {
    let w = World::new().await;
    let watch = Watch::new(&w).await;
    let model = Script::new(
        &watch,
        None,
        vec![("Jo", "account"), ("Initech", "company")],
        json!({}),
    );
    let pipeline = Pipeline::new(model.models(), ontology())
        .with_timing(fast(5))
        .with_scope_lock_timeout(Duration::from_millis(50));
    let mut holder = w.caller().transaction(Some(w.tenant)).await.unwrap();
    holder
        .lock_scope(&Scope::new(SCOPE), Duration::from_secs(1))
        .await
        .unwrap();

    let first = pipeline
        .add_episode(&w.caller(), request(&w, "Jo owns Initech."))
        .await
        .unwrap();
    holder.rollback().await.unwrap();

    // The record is due again with a conflict on it. It is not failed for
    // good, and the Episode is stored.
    let StageReport::Failed(e) = &first.stages[0].report else {
        panic!("{:?}", first.stages)
    };
    assert_eq!(e.code, "store.conflict");
    let records = w.stage_records_of(SCOPE, first.episode).await;
    assert_eq!(records[0].status, gnomon::StageStatus::Retry);
    assert_eq!(count_nodes(&w, "company").await, 0);

    // The same call again, with the lock free, finishes the stage.
    let mut again = request(&w, "Jo owns Initech.");
    again.id = Some(first.episode);
    let second = pipeline.add_episode(&w.caller(), again).await.unwrap();
    assert!(second.is_complete(), "{:?}", second.stages);
    assert_eq!(count_nodes(&w, "company").await, 1);
}

#[tokio::test]
async fn a_write_that_keeps_timing_out_waits_twice_as_long_before_each_rerun() {
    // Long enough that the waits outweigh the rest of the stage under load,
    // about 0.3 s for each run of the write: 5.6 s in all, where a backoff
    // that halved each time would wait 1.4 s. More reruns of a shorter
    // backoff would add a run's work for each.
    const BACKOFF: Duration = Duration::from_millis(800);
    let w = World::new().await;
    let watch = Watch::new(&w).await;
    let model = Script::new(
        &watch,
        None,
        vec![("Jo", "account"), ("Initech", "company")],
        json!({}),
    );
    let timing = Timing {
        conflict_reruns: 3,
        conflict_backoff: BACKOFF,
        ..fast(1)
    };
    let pipeline = Pipeline::new(model.models(), ontology())
        .with_timing(timing)
        .with_scope_lock_timeout(Duration::from_millis(50));
    let mut holder = w.caller().transaction(Some(w.tenant)).await.unwrap();
    holder
        .lock_scope(&Scope::new(SCOPE), Duration::from_secs(1))
        .await
        .unwrap();

    // The lock is held throughout, so every run of the write times out.
    let started = Instant::now();
    let result = tokio::time::timeout(
        Duration::from_secs(30),
        pipeline.add_episode(&w.caller(), request(&w, "Jo owns Initech.")),
    )
    .await
    .expect("the reruns come to an end")
    .unwrap();
    let elapsed = started.elapsed();
    holder.rollback().await.unwrap();

    let StageReport::Failed(e) = &result.stages[0].report else {
        panic!("{:?}", result.stages)
    };
    assert_eq!(e.code, "store.conflict");
    let waits = pipeline.scope_lock_waits();
    assert_eq!(
        waits.waits, 4,
        "the write and its three reruns each waited for the lock: {waits:?}"
    );
    // The waits before the reruns are 0.8, 1.6 and 3.2 s.
    assert!(elapsed >= BACKOFF * 7, "{elapsed:?}");
    assert_eq!(count_nodes(&w, "company").await, 0);
}

#[tokio::test]
async fn the_write_queues_behind_a_running_erasure() {
    let w = World::new().await;
    let watch = Watch::new(&w).await;
    let e1 = w.episode(at(2024, 1, 1), None).await;
    let e2 = w.episode(at(2024, 1, 2), None).await;
    let acme = w
        .node(
            "company",
            e1,
            ValidTime::UNKNOWN,
            json!({ "name": "Acme Limited" }),
        )
        .await;
    w.write(
        acme,
        e2,
        ValidTime::UNKNOWN,
        json!({ "name": "Acme Limited" }),
    )
    .await;
    let judged_same =
        json!({ "judgements": [{ "mention": 0, "decision": "same", "candidate": 0 }] });
    let model = Script::new(
        &watch,
        None,
        vec![("Acme Ltd", "company"), ("Jo", "account")],
        judged_same,
    );
    let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast(1));
    // The Erasure of e1 holds Acme's lock until it commits.
    let mut erasure = w.caller().transaction(Some(w.tenant)).await.unwrap();
    erasure.erase_episode(e1).await.unwrap();
    let caller = w.caller();

    let committed: Arc<Mutex<Option<Instant>>> = Arc::default();
    let (result, finished) = tokio::join!(
        async {
            let r = pipeline
                .add_episode(&caller, request(&w, "Jo owns Acme Ltd."))
                .await;
            (r, Instant::now())
        },
        async {
            tokio::time::sleep(Duration::from_millis(600)).await;
            erasure.commit().await.unwrap();
            *committed.lock().unwrap() = Some(Instant::now());
        }
    );
    let (result, returned) = result;
    let () = finished;

    let result = result.unwrap();
    assert!(result.is_complete(), "{:?}", result.stages);
    assert!(
        returned >= committed.lock().unwrap().unwrap(),
        "the write waited for the Erasure"
    );
    assert_eq!(count_nodes(&w, "company").await, 1);
}
