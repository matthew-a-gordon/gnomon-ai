//! A measurement of the Scope's lock (#32, #131), not a pass or fail suite.
//!
//! It loads one Scope with `add_episode` calls through one worker and then
//! through several, with a scripted model that takes a fixed time per call,
//! and prints how long the graph writes waited for the lock. It repeats both
//! with Erasures running beside the load, and prints how many transactions
//! the server rolled back as deadlocks.
//!
//! It is ignored by default. Run it with
//!
//! ```text
//! GNOMON_TEST_CONTAINER_PREFIX=gnomon-t32 cargo test -p gnomon \
//!     --test add_episode_lock_load -- --ignored --nocapture
//! ```
//!
//! `LOAD_EPISODES`, `LOAD_WORKERS` and `LOAD_MODEL_MS` change the size, the
//! number of concurrent workers and the time of each model call.

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use gnomon::model::{AttemptBudget, ModelClient, ModelFuture, ModelReply, ModelRequest, Models};
use gnomon::pipeline::{AddEpisode, KindBrief, Ontology, Pipeline, StageReport, Timing};
use gnomon::{EpisodeId, Scope, ValidTime};
use serde_json::{Value, json};
use support::erasure::{SCOPE, World, at};

const SEEDED: usize = 12;
/// How many Episodes of each seeded company an Erasure removes.
const ERASABLE: usize = 4;

/// Reads the account and the company out of the Episode's text, which says
/// `acct-<n> owns corp-<name>`, and answers after `latency`.
struct Script {
    latency: Duration,
    calls: AtomicUsize,
}

impl ModelClient for Script {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        Box::pin(async move {
            self.calls.fetch_add(1, Ordering::SeqCst);
            tokio::time::sleep(self.latency).await;
            let input = &request.messages[0].text;
            let word = |prefix: &str| {
                input
                    .split(|c: char| !(c.is_alphanumeric() || c == '-'))
                    .find(|w| w.starts_with(prefix))
                    .unwrap_or("none")
                    .to_owned()
            };
            let text = if request.schema["properties"].get("mentions").is_some() {
                json!({ "mentions": [
                    { "name": word("acct-"), "kind": "account" },
                    { "name": word("corp-"), "kind": "company" },
                ] })
            } else if request.schema["properties"].get("nodes").is_some() {
                json!({ "nodes": [] })
            } else if request.schema["properties"].get("sentences").is_some() {
                json!({ "sentences": [{ "index": 0, "sentence": "An account owns a company" }] })
            } else if request.schema["properties"].get("judgements").is_some() {
                json!({ "judgements": [] })
            } else {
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
        node_kinds: vec![KindBrief::named("account"), KindBrief::named("company")],
        edge_kinds: vec![KindBrief::named("owns")],
    }
}

fn env(name: &str, default: u64) -> u64 {
    std::env::var(name)
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(default)
}

struct Outcome {
    wall: Duration,
    waits: u64,
    total_wait: Duration,
    longest_wait: Duration,
    not_complete: usize,
    erasures: usize,
    erasure_conflicts: usize,
    deadlocks: i64,
    companies: i64,
}

async fn deadlocks(w: &World) -> i64 {
    w.db.admin()
        .await
        .query_one(
            "select deadlocks from pg_stat_database where datname = current_database()",
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

/// Episode `i` says which company it names: every other one a company that
/// is already there, the rest a new one that two Episodes name together.
fn company(i: usize) -> String {
    if i.is_multiple_of(2) {
        format!("corp-seed{}", (i / 2) % SEEDED)
    } else {
        format!("corp-new{}", i / 4)
    }
}

async fn run(workers: usize, erase: bool, episodes: usize, model: Duration) -> Outcome {
    let w = Arc::new(World::new().await);
    // Companies the load names. Each is cited by one Episode that stays and
    // four that an Erasure removes, so erasing them leaves the Node in place.
    let mut first: Vec<EpisodeId> = Vec::new();
    for i in 0..SEEDED {
        let name = format!("corp-seed{i}");
        let keeper = w.episode(at(2024, 1, 1), None).await;
        let node = w
            .node(
                "company",
                keeper,
                ValidTime::UNKNOWN,
                json!({ "name": name }),
            )
            .await;
        for _ in 0..ERASABLE {
            let e = w.episode(at(2024, 1, 2), None).await;
            w.write(node, e, ValidTime::UNKNOWN, json!({ "name": name }))
                .await;
            first.push(e);
        }
    }
    // Spread the companies so that neighbours in the list are not the same.
    first = (0..ERASABLE)
        .flat_map(|k| (0..SEEDED).map(move |i| i * ERASABLE + k))
        .map(|j| first[j])
        .collect();
    let script = Arc::new(Script {
        latency: model,
        calls: AtomicUsize::new(0),
    });
    let models = Models::new(script.clone(), script).with_budget(AttemptBudget {
        retries: 0,
        first_wait: Duration::ZERO,
        longest_wait: Duration::ZERO,
    });
    let pipeline = Arc::new(
        Pipeline::new(models, ontology())
            .with_timing(Timing {
                stage_deadline: Duration::from_secs(120),
                lease_margin: Duration::from_secs(60),
                poll_interval: Duration::from_millis(50),
                max_attempts: 5,
                conflict_reruns: 3,
                conflict_backoff: Duration::from_millis(50),
            })
            .with_scope_lock_timeout(Duration::from_secs(30)),
    );
    let deadlocks_before = deadlocks(&w).await;
    let next = Arc::new(AtomicUsize::new(0));
    let started = Instant::now();
    let mut load = tokio::task::JoinSet::new();
    for _ in 0..workers {
        let (w, pipeline, next) = (w.clone(), pipeline.clone(), next.clone());
        load.spawn(async move {
            let caller = w.caller();
            let mut not_complete = 0;
            loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= episodes {
                    return not_complete;
                }
                let text = format!("acct-{} owns {}", i % 5, company(i));
                let mut request = AddEpisode::new(Scope::new(SCOPE), text, at(2024, 3, 1));
                request.tenant = Some(w.tenant);
                let result = pipeline.add_episode(&caller, request).await.unwrap();
                if !result.is_complete()
                    || !matches!(
                        result.stages[0].report,
                        StageReport::Written(_) | StageReport::Unchanged
                    )
                {
                    not_complete += 1;
                }
            }
        });
    }
    let eraser = erase.then(|| {
        let (w, next) = (w.clone(), next.clone());
        tokio::spawn(async move {
            let caller = w.caller();
            let (mut done, mut conflicts) = (0, 0);
            for e in first {
                if next.load(Ordering::SeqCst) >= episodes {
                    break;
                }
                match caller.erase_episode(w.tenant, e).await {
                    Ok(_) => done += 1,
                    Err(gnomon::Error::Conflict(_)) => conflicts += 1,
                    Err(e) => panic!("{e}"),
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            (done, conflicts)
        })
    });
    let mut not_complete = 0;
    while let Some(n) = load.join_next().await {
        not_complete += n.unwrap();
    }
    let wall = started.elapsed();
    let (erasures, erasure_conflicts) = match eraser {
        Some(h) => h.await.unwrap(),
        None => (0, 0),
    };
    // The server reports a deadlock to its statistics a moment later.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let waits = pipeline.scope_lock_waits();
    Outcome {
        wall,
        waits: waits.waits,
        total_wait: waits.total,
        longest_wait: waits.longest,
        not_complete,
        erasures,
        erasure_conflicts,
        deadlocks: deadlocks(&w).await - deadlocks_before,
        companies: w
            .db
            .admin()
            .await
            .query_one(
                "select count(distinct n.id) from gnomon.node n where n.kind = 'company'",
                &[],
            )
            .await
            .unwrap()
            .get(0),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "a measurement: run it on demand"]
async fn bulk_load_into_one_scope() {
    let episodes = env("LOAD_EPISODES", 32) as usize;
    let workers = env("LOAD_WORKERS", 4) as usize;
    let model = Duration::from_millis(env("LOAD_MODEL_MS", 100));
    println!(
        "{episodes} Episodes into one Scope, {} ms per model call (3 calls an Episode)",
        model.as_millis()
    );
    println!(
        "{:<24} {:>8} {:>7} {:>10} {:>10} {:>10} {:>9} {:>9} {:>9}",
        "case",
        "wall ms",
        "waits",
        "wait ms",
        "mean ms",
        "max ms",
        "incompl.",
        "erasures",
        "deadlock"
    );
    for (name, workers, erase) in [
        ("1 worker", 1, false),
        ("workers", workers, false),
        ("1 worker + Erasures", 1, true),
        ("workers + Erasures", workers, true),
    ] {
        let o = run(workers, erase, episodes, model).await;
        let mean = if o.waits == 0 {
            0.0
        } else {
            o.total_wait.as_secs_f64() * 1000.0 / o.waits as f64
        };
        println!(
            "{:<24} {:>8} {:>7} {:>10.1} {:>10.2} {:>10.1} {:>9} {:>9} {:>9}",
            format!("{name} ({workers})"),
            o.wall.as_millis(),
            o.waits,
            o.total_wait.as_secs_f64() * 1000.0,
            mean,
            o.longest_wait.as_secs_f64() * 1000.0,
            o.not_complete,
            format!("{}+{}", o.erasures, o.erasure_conflicts),
            o.deadlocks,
        );
        let _ = (o.companies, Value::Null);
    }
}
