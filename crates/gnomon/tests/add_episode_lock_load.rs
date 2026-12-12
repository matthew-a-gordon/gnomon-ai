//! A measurement of the Scope's lock (#32, #194) and of the deadlocks on
//! stored full vectors (#131, #178), not a pass or fail suite. Its one test
//! that runs by default is the control for the holds it prints, and asserts
//! no time budget.
//!
//! It loads one Scope with `add_episode` calls through one worker and then
//! through several, with a scripted model that takes a fixed time per call,
//! and prints how long the graph writes waited for the lock. It repeats both
//! with Erasures running beside the load, and prints how many transactions
//! the server rolled back as deadlocks.
//!
//! Then it runs the same cases with the embeddings stage on, so that every
//! searched text has a stored full vector, and adds the shapes of #131's
//! table: Erasures of Episodes that share a name, beside writes that state
//! the same name, and two Sentence replacements on different Edges at once,
//! each taking the vector the other drops. Two Erasures run at once in the
//! last load cases, as in #131's first row.
//!
//! The shared-name case reaches a stored vector from both sides only in a
//! race: a write whose mention resolves to an existing company writes no
//! name, so it takes the name's vector only when an Erasure has just dropped
//! the company and the mention resolves to a new one. A count of 0 there
//! says the shape is rare in this load, not that it cannot happen.
//!
//! For each case it prints:
//!
//! - `deadlock`: the change in `pg_stat_database.deadlocks`;
//! - `raised`: the conflicts the server logged while the case ran, that is
//!   deadlocks (40P01), serialization failures (40001), a full vector's
//!   foreign key failing (23503) and the Scope lock's timeout (55P03). It is
//!   read from `docker logs` of the harness's container, and is `-` when the
//!   server is not one (`GNOMON_TEST_DATABASE_URL`) or `docker` fails. Each
//!   needs the case to run alone on the server;
//! - `returned`: the calls that returned `Error::Conflict` to the load, as
//!   `<Erasures>/<add_episode or Sentence calls>`;
//! - `rerun`: `raised` less the conflicts returned, so the times a conflict
//!   was run again by the Store's single call or the Pipeline's rerun
//!   instead of being returned.
//!
//! Each case prints the holds too (#194): how many graph writes took the
//! Scope's lock, the mean of their repeated lookup and of the write after
//! it, and the longest whole hold. `hold_of_each_write` prints the hold of
//! every write in order, split by part, with the Nodes in the Scope before
//! it, to show whether the hold grows with the Scope.
//!
//! The loads are ignored by default. Run them with
//!
//! ```text
//! GNOMON_TEST_CONTAINER_PREFIX=gnomon-t32 cargo test -p gnomon \
//!     --test add_episode_lock_load -- --ignored --nocapture
//! ```
//!
//! and add `hold_of_each_write` or `bulk_load_into_one_scope` after
//! `--ignored` to run one of the two. Timed numbers need `--release`.
//!
//! `LOAD_EPISODES`, `LOAD_WORKERS`, `LOAD_MODEL_MS`, `LOAD_SWAPS` and
//! `LOAD_BULK` change the size, the number of concurrent workers, the time
//! of each model call, the rounds of Sentence replacements and the Nodes
//! seeded before `hold_of_each_write`. The Store's pool keeps its default of
//! 10 connections, so above 10 workers the rest queue for a connection
//! before they reach the lock, and at most 10 writes run at once.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use gnomon::embed::{EmbedFuture, Embedded, Embedder, InputKind};
use gnomon::model::{AttemptBudget, ModelClient, ModelFuture, ModelReply, ModelRequest, Models};
use gnomon::pipeline::{
    AddEpisode, HoldOutcome, KindBrief, Ontology, Pipeline, PipelineError, ScopeLockHold,
    StageReport, Timing,
};
use gnomon::{EpisodeId, Scope, ValidTime};
use serde_json::json;
use support::erasure::{SCOPE, World, at};

const SEEDED: usize = 12;
/// How many Episodes of each seeded company an Erasure removes.
const ERASABLE: usize = 4;
const DIM: usize = support::DEFAULT_DIMENSION as usize;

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
            } else if request.schema["properties"].get("labels").is_some() {
                json!({ "labels": [] })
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

/// A vector made from the text, as the embeddings stage test makes one, so
/// the same text always has the same vector. Texts repeat across Episodes
/// because names and the scripted Sentence repeat, and a full vector is
/// stored once per text, so writes and Erasures reach the same stored
/// vector.
fn vector_of(text: &str) -> Vec<f32> {
    let mut v = vec![0.0; DIM];
    v[0] = 1.0;
    v[1] = (text.len() % 17) as f32 / 17.0;
    v[2] = text.bytes().map(u32::from).sum::<u32>() as f32 / 10_000.0;
    v
}

struct Embed;

impl Embedder for Embed {
    fn max_batch(&self) -> usize {
        64
    }

    fn model_name(&self) -> String {
        "scripted-embedder".to_owned()
    }

    fn embed<'a>(&'a self, texts: &'a [String], _kind: InputKind) -> EmbedFuture<'a> {
        Box::pin(async move {
            Ok(Embedded {
                vectors: texts.iter().map(|t| vector_of(t)).collect(),
                usage: None,
            })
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

/// Which companies the seeded Episodes name, and so what an Erasure drops.
#[derive(Clone, Copy)]
enum Seeds {
    /// Each company is cited by one Episode that stays and four that an
    /// Erasure removes, so erasing them leaves the Node and its name.
    Kept,
    /// Each company is cited only by Episodes that an Erasure removes, so
    /// erasing them all drops the Node and, unless the load has stated the
    /// name meanwhile, its name's full vector. The load names these
    /// companies.
    Shared,
}

impl Seeds {
    /// The name of seeded company `i`.
    fn company(self, i: usize) -> String {
        match self {
            Seeds::Kept => format!("corp-seed{i}"),
            Seeds::Shared => format!("corp-share{i}"),
        }
    }
}

struct Case {
    name: &'static str,
    workers: usize,
    /// How many Erasure tasks run beside the load at once, 0 for none. Two
    /// at once is the shape of #131's first row.
    erasers: usize,
    vectors: bool,
    seeds: Seeds,
    /// Companies seeded before the load beyond the `SEEDED` ones, to make
    /// the Scope larger (#194).
    bulk: usize,
}

#[derive(Default)]
struct Outcome {
    wall: Duration,
    waits: u64,
    total_wait: Duration,
    longest_wait: Duration,
    not_complete: usize,
    erasures: usize,
    erasure_conflicts: usize,
    /// The Sentence replacements that committed.
    replacements: usize,
    call_conflicts: usize,
    deadlocks: i64,
    raised: Option<usize>,
    /// The model calls the load made, which grow when a mention gains
    /// candidates and Resolution asks for a judgement.
    model_calls: usize,
    /// The full vectors stored before the load and after it.
    vectors_before: i64,
    vectors_after: i64,
    /// The Nodes in the Scope when the load started.
    nodes_before: i64,
    /// Each graph write's hold of the Scope's lock, in the order the holds
    /// ended (#194).
    holds: Vec<ScopeLockHold>,
}

async fn stat(w: &World, column: &str) -> i64 {
    w.db.admin()
        .await
        .query_one(
            &format!("select {column} from pg_stat_database where datname = current_database()"),
            &[],
        )
        .await
        .unwrap()
        .get(0)
}

async fn nodes_in_scope(w: &World) -> i64 {
    w.db.admin()
        .await
        .query_one(
            "select count(*) from gnomon.node where scope = $1",
            &[&SCOPE],
        )
        .await
        .unwrap()
        .get(0)
}

/// Seeds `n` companies named `corp-bulk<i>`. Their names share the word
/// `corp` with the load's companies, so Resolution's lookup finds them as it
/// finds the seeded ones, and the Scope grows where the lookup reads.
async fn seed_bulk(w: &World, n: usize) {
    if n == 0 {
        return;
    }
    let e = w.episode(at(2024, 1, 1), None).await;
    for i in 0..n {
        w.node(
            "company",
            e,
            ValidTime::UNKNOWN,
            json!({ "name": format!("corp-bulk{i}") }),
        )
        .await;
    }
}

async fn vectors_stored(w: &World) -> i64 {
    w.db.admin()
        .await
        .query_one("select count(*) from gnomon.embedding", &[])
        .await
        .unwrap()
        .get(0)
}

/// The harness's container, as `support::server` names it, unless the run
/// uses a server of its own.
fn container() -> Option<String> {
    if std::env::var_os("GNOMON_TEST_DATABASE_URL").is_some() {
        return None;
    }
    Some(
        std::env::var("GNOMON_TEST_CONTAINER_PREFIX").unwrap_or_else(|_| "gnomon-test".into())
            + "-"
            + &std::env::var("GNOMON_TEST_IMAGE").unwrap_or_else(|_| "pgvector".into()),
    )
}

fn unix(t: SystemTime) -> String {
    format!("{:.3}", t.duration_since(UNIX_EPOCH).unwrap().as_secs_f64())
}

/// How many conflicts the server logged from `since` to `until`: each ERROR
/// line that `gnomon::Error::Conflict` would carry. Postgres logs every
/// error at the default `log_min_messages`.
fn conflicts_logged(since: SystemTime, until: SystemTime) -> Option<usize> {
    let output = std::process::Command::new("docker")
        .args([
            "logs",
            "--since",
            &unix(since),
            "--until",
            &unix(until),
            &container()?,
        ])
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    let mut text = String::from_utf8_lossy(&output.stdout).into_owned();
    text.push_str(&String::from_utf8_lossy(&output.stderr));
    Some(
        text.lines()
            .filter(|l| l.contains("ERROR:"))
            .filter(|l| {
                l.contains("deadlock detected")
                    || l.contains("could not serialize access")
                    || l.contains("canceling statement due to lock timeout")
                    || (l.contains("violates foreign key constraint") && l.contains("embedding"))
            })
            .count(),
    )
}

/// Episode `i` says which company it names: every other one a company that
/// is already there, the rest a new one that two Episodes name together.
fn company(i: usize, seeds: Seeds) -> String {
    if i.is_multiple_of(2) {
        seeds.company((i / 2) % SEEDED)
    } else {
        format!("corp-new{}", i / 4)
    }
}

/// Seeds the companies, and returns the Episodes an Erasure removes, spread
/// so that neighbours in the list name different companies.
async fn seed(w: &World, seeds: Seeds) -> Vec<EpisodeId> {
    let mut erasable: Vec<EpisodeId> = Vec::new();
    for i in 0..SEEDED {
        let name = seeds.company(i);
        let first = w.episode(at(2024, 1, 1), None).await;
        let node = w
            .node(
                "company",
                first,
                ValidTime::UNKNOWN,
                json!({ "name": name }),
            )
            .await;
        let erasable_here = match seeds {
            Seeds::Kept => ERASABLE,
            Seeds::Shared => {
                erasable.push(first);
                ERASABLE - 1
            }
        };
        for _ in 0..erasable_here {
            let e = w.episode(at(2024, 1, 2), None).await;
            w.write(node, e, ValidTime::UNKNOWN, json!({ "name": name }))
                .await;
            erasable.push(e);
        }
    }
    (0..ERASABLE)
        .flat_map(|k| (0..SEEDED).map(move |i| i * ERASABLE + k))
        .map(|j| erasable[j])
        .collect()
}

/// Stores a full vector for every text that has none, as the embeddings
/// stage would, so the seeded names hold one before the load starts.
async fn embed_gaps(w: &World) {
    let caller = w.caller();
    let scope = Scope::new(SCOPE);
    let mut after = None;
    loop {
        let page = caller
            .list_gaps(w.tenant, &scope, after.as_ref(), 100)
            .await
            .unwrap();
        for gap in page.gaps {
            if let gnomon::Gap::Embedding { text_hash, text } = gap {
                caller
                    .store_embedding(w.tenant, &scope, &text_hash, &vector_of(&text))
                    .await
                    .unwrap();
            }
        }
        match page.next {
            Some(next) => after = Some(next),
            None => return,
        }
    }
}

async fn run(case: &Case, episodes: usize, model: Duration) -> Outcome {
    let w = Arc::new(World::new().await);
    let erasable = seed(&w, case.seeds).await;
    seed_bulk(&w, case.bulk).await;
    if case.vectors {
        embed_gaps(&w).await;
    }
    let script = Arc::new(Script {
        latency: model,
        calls: AtomicUsize::new(0),
    });
    let models = Models::new(script.clone(), script.clone()).with_budget(AttemptBudget {
        retries: 0,
        first_wait: Duration::ZERO,
        longest_wait: Duration::ZERO,
    });
    let mut pipeline = Pipeline::new(models, ontology())
        .with_timing(Timing {
            stage_deadline: Duration::from_secs(120),
            lease_margin: Duration::from_secs(60),
            poll_interval: Duration::from_millis(50),
            max_attempts: 5,
            conflict_reruns: 3,
            conflict_backoff: Duration::from_millis(50),
        })
        .with_scope_lock_timeout(Duration::from_secs(30));
    if case.vectors {
        pipeline = pipeline.with_embedder(Arc::new(Embed));
    }
    let pipeline = Arc::new(pipeline);
    let vectors_before = vectors_stored(&w).await;
    let nodes_before = nodes_in_scope(&w).await;
    let deadlocks_before = stat(&w, "deadlocks").await;
    let next = Arc::new(AtomicUsize::new(0));
    let since = SystemTime::now();
    let started = Instant::now();
    let mut load = tokio::task::JoinSet::new();
    for _ in 0..case.workers {
        let (w, pipeline, next) = (w.clone(), pipeline.clone(), next.clone());
        let seeds = case.seeds;
        load.spawn(async move {
            let caller = w.caller();
            let (mut not_complete, mut conflicts) = (0, 0);
            loop {
                let i = next.fetch_add(1, Ordering::SeqCst);
                if i >= episodes {
                    return (not_complete, conflicts);
                }
                let text = format!("acct-{} owns {}", i % 5, company(i, seeds));
                let mut request = AddEpisode::new(Scope::new(SCOPE), text, at(2024, 3, 1));
                request.tenant = Some(w.tenant);
                match pipeline.add_episode(&caller, request).await {
                    Ok(result) => {
                        // A stage whose commit still conflicted after the
                        // Pipeline's reruns fails with this code.
                        if result.stages.iter().any(|s| {
                            matches!(&s.report, StageReport::Failed(e) if e.code == "store.conflict")
                        }) {
                            conflicts += 1;
                        }
                        if !result.is_complete()
                            || !matches!(
                                result.stages[0].report,
                                StageReport::Written(_) | StageReport::Unchanged
                            )
                        {
                            not_complete += 1;
                        }
                    }
                    Err(PipelineError::Store(gnomon::Error::Conflict(_))) => {
                        conflicts += 1;
                        not_complete += 1;
                    }
                    Err(e) => panic!("{e}"),
                }
            }
        });
    }
    // Each eraser takes every `erasers`th Episode of the list, so two run
    // on different companies at once.
    let mut erasers = tokio::task::JoinSet::new();
    for k in 0..case.erasers {
        let (w, next) = (w.clone(), next.clone());
        let mine: Vec<EpisodeId> = erasable
            .iter()
            .skip(k)
            .step_by(case.erasers)
            .copied()
            .collect();
        erasers.spawn(async move {
            let caller = w.caller();
            let (mut done, mut conflicts) = (0, 0);
            for e in mine {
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
        });
    }
    let (mut not_complete, mut call_conflicts) = (0, 0);
    while let Some(n) = load.join_next().await {
        let (n, c) = n.unwrap();
        not_complete += n;
        call_conflicts += c;
    }
    let wall = started.elapsed();
    let (mut erasures, mut erasure_conflicts) = (0, 0);
    while let Some(n) = erasers.join_next().await {
        let (d, c) = n.unwrap();
        erasures += d;
        erasure_conflicts += c;
    }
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
        call_conflicts,
        deadlocks: stat(&w, "deadlocks").await - deadlocks_before,
        raised: conflicts_logged(since, SystemTime::now()),
        model_calls: script.calls.load(Ordering::SeqCst),
        vectors_before,
        vectors_after: vectors_stored(&w).await,
        replacements: 0,
        nodes_before,
        holds: pipeline.scope_lock_holds(),
    }
}

/// Two Edges whose Sentences swap texts in each round, at once: each
/// replacement takes the stored vector of the text the other drops. Before
/// each round every text without a full vector gets one, so both texts are
/// stored when the round starts. Not paused, as in #131's table.
async fn sentence_swaps(rounds: usize) -> Outcome {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let mut versions = Vec::new();
    for i in 0..2 {
        let account = w
            .node(
                "account",
                e,
                ValidTime::UNKNOWN,
                json!({ "name": format!("acct-swap{i}") }),
            )
            .await;
        let company = w
            .node(
                "company",
                e,
                ValidTime::UNKNOWN,
                json!({ "name": format!("corp-swap{i}") }),
            )
            .await;
        let edge = w
            .edge(account, company, e, ValidTime::UNKNOWN, json!({}))
            .await;
        versions.push(w.current_edge_version(edge, at(2024, 6, 1)).await);
    }
    let texts = [
        "One account owns a company",
        "Another account owns a company",
    ];
    w.store_sentence(versions[0], texts[0]).await;
    w.store_sentence(versions[1], texts[1]).await;
    embed_gaps(&w).await;
    let vectors_before = vectors_stored(&w).await;
    let deadlocks_before = stat(&w, "deadlocks").await;
    let since = SystemTime::now();
    let started = Instant::now();
    let caller = w.caller();
    let (mut done, mut conflicts) = (0, 0);
    for round in 0..rounds {
        embed_gaps(&w).await;
        // In even rounds Edge 0 holds text 0, and the swap gives it text 1.
        let (a, b) = if round.is_multiple_of(2) {
            (texts[1], texts[0])
        } else {
            (texts[0], texts[1])
        };
        let (r0, r1) = tokio::join!(
            caller.store_sentence(w.tenant, versions[0], a),
            caller.store_sentence(w.tenant, versions[1], b),
        );
        for r in [r0, r1] {
            match r {
                Ok(()) => done += 1,
                Err(gnomon::Error::Conflict(_)) => conflicts += 1,
                Err(e) => panic!("{e}"),
            }
        }
        if conflicts > 0 && w.sentence_of(versions[0]).await == w.sentence_of(versions[1]).await {
            // A returned conflict left both Edges with one text. Put the
            // other back, so the next round swaps two texts again.
            let held = w.sentence_of(versions[0]).await.unwrap();
            let other = if held == texts[0] { texts[1] } else { texts[0] };
            caller
                .store_sentence(w.tenant, versions[1], other)
                .await
                .unwrap();
        }
    }
    let wall = started.elapsed();
    // The server reports a deadlock to its statistics a moment later.
    tokio::time::sleep(Duration::from_secs(2)).await;
    Outcome {
        wall,
        replacements: done,
        call_conflicts: conflicts,
        deadlocks: stat(&w, "deadlocks").await - deadlocks_before,
        raised: conflicts_logged(since, SystemTime::now()),
        vectors_before,
        vectors_after: vectors_stored(&w).await,
        ..Outcome::default()
    }
}

fn header() {
    println!(
        "{:<36} {:>7} {:>8} {:>6} {:>6} {:>9} {:>8} {:>8} {:>6} {:>9} {:>9} {:>9} {:>8} {:>9} {:>8} {:>7} {:>9} {:>6}",
        "case",
        "vectors",
        "wall ms",
        "calls",
        "waits",
        "wait ms",
        "mean ms",
        "max ms",
        "holds",
        "lookup ms",
        "write ms",
        "hold max",
        "incompl.",
        "done",
        "deadlock",
        "raised",
        "returned",
        "rerun"
    );
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}

/// The mean in milliseconds, 0 for none.
fn mean_ms(ds: impl Iterator<Item = Duration>) -> f64 {
    let (n, total) = ds.fold((0u32, Duration::ZERO), |(n, t), d| (n + 1, t + d));
    if n == 0 {
        0.0
    } else {
        ms(total) / f64::from(n)
    }
}

fn row(name: &str, o: &Outcome) {
    let mean = if o.waits == 0 {
        0.0
    } else {
        o.total_wait.as_secs_f64() * 1000.0 / o.waits as f64
    };
    let returned = o.erasure_conflicts + o.call_conflicts;
    let (raised, rerun) = match o.raised {
        Some(r) => (r.to_string(), r.saturating_sub(returned).to_string()),
        None => ("-".into(), "-".into()),
    };
    println!(
        "{:<36} {:>7} {:>8} {:>6} {:>6} {:>9.1} {:>8.2} {:>8.1} {:>6} {:>9.2} {:>9.2} {:>9.1} {:>8} {:>9} {:>8} {:>7} {:>9} {:>6}",
        name,
        format!("{}>{}", o.vectors_before, o.vectors_after),
        o.wall.as_millis(),
        o.model_calls,
        o.waits,
        ms(o.total_wait),
        mean,
        ms(o.longest_wait),
        o.holds.len(),
        mean_ms(o.holds.iter().map(|h| h.lookup)),
        mean_ms(o.holds.iter().map(ScopeLockHold::write)),
        o.holds.iter().map(|h| ms(h.total)).fold(0.0, f64::max),
        o.not_complete,
        format!("{}+{}", o.erasures + o.replacements, o.erasure_conflicts),
        o.deadlocks,
        raised,
        format!("{}/{}", o.erasure_conflicts, o.call_conflicts),
        rerun,
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "a measurement: run it on demand"]
async fn bulk_load_into_one_scope() {
    let episodes = env("LOAD_EPISODES", 32) as usize;
    let workers = env("LOAD_WORKERS", 4) as usize;
    let model = Duration::from_millis(env("LOAD_MODEL_MS", 100));
    let swaps = env("LOAD_SWAPS", 30) as usize;
    println!(
        "{episodes} Episodes into one Scope, {} ms per model call, image key {}, container {}",
        model.as_millis(),
        std::env::var("GNOMON_TEST_IMAGE").unwrap_or_else(|_| "pgvector".into()),
        container().unwrap_or_else(|| "none".into()),
    );
    let load_average = || std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
    println!("load average at start: {}", load_average().trim());
    header();
    let case = |name, workers, erasers, vectors, seeds| Case {
        name,
        workers,
        erasers,
        vectors,
        seeds,
        bulk: 0,
    };
    for case in [
        case("1 worker", 1, 0, false, Seeds::Kept),
        case("workers", workers, 0, false, Seeds::Kept),
        case("1 worker + Erasures", 1, 1, false, Seeds::Kept),
        case("workers + Erasures", workers, 1, false, Seeds::Kept),
        case("vectors, 1 worker", 1, 0, true, Seeds::Kept),
        case("vectors, workers", workers, 0, true, Seeds::Kept),
        case("vectors, 1 worker + Erasures", 1, 1, true, Seeds::Kept),
        case("vectors, workers + Erasures", workers, 1, true, Seeds::Kept),
        case(
            "vectors, workers + 2 Erasures",
            workers,
            2,
            true,
            Seeds::Kept,
        ),
        case(
            "vectors, shared names + 2 Erasures",
            workers,
            2,
            true,
            Seeds::Shared,
        ),
    ] {
        let o = run(&case, episodes, model).await;
        row(&format!("{} ({})", case.name, case.workers), &o);
    }
    let o = sentence_swaps(swaps).await;
    row(&format!("Sentence swaps ({swaps} rounds)"), &o);
    println!(
        "vectors: stored before > after the case. done: Erasures, or for the Sentence swaps \
         the replacements, that committed, + those that returned Error::Conflict. holds: \
         graph writes that took the Scope's lock; lookup ms and write ms are their means, \
         hold max the longest whole hold."
    );
    println!("load average at end: {}", load_average().trim());
}

/// Each graph write's hold of the Scope's lock, in order (#194): whether the
/// hold of a write that creates a Node grows with the Nodes in the Scope.
/// One worker and 100 Episodes by default, with no Erasures and no vectors.
/// `LOAD_EPISODES`, `LOAD_WORKERS`, `LOAD_MODEL_MS` and `LOAD_BULK` (Nodes
/// seeded before the load) change the case.
///
/// `nodes` is the Nodes in the Scope before the write: the Nodes when the
/// load started plus those that earlier holds created. It is exact with one
/// worker; with several it counts only the writes whose holds ended first.
#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
#[ignore = "a measurement: run it on demand"]
async fn hold_of_each_write() {
    let episodes = env("LOAD_EPISODES", 100) as usize;
    let workers = env("LOAD_WORKERS", 1) as usize;
    let model = Duration::from_millis(env("LOAD_MODEL_MS", 100));
    let bulk = env("LOAD_BULK", 0) as usize;
    let load_average = || std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
    println!(
        "{episodes} Episodes into one Scope, {workers} workers, {bulk} Nodes seeded beyond the \
         {SEEDED} companies, {} ms per model call, image key {}, container {}",
        model.as_millis(),
        std::env::var("GNOMON_TEST_IMAGE").unwrap_or_else(|_| "pgvector".into()),
        container().unwrap_or_else(|| "none".into()),
    );
    println!("load average at start: {}", load_average().trim());
    let case = Case {
        name: "holds",
        workers,
        erasers: 0,
        vectors: false,
        seeds: Seeds::Kept,
        bulk,
    };
    let o = run(&case, episodes, model).await;
    println!(
        "{:>5} {:>6} {:>7} {:>10} {:>10} {:>9} {:>9} {:>9} {:>9} {:>9}",
        "write",
        "nodes",
        "created",
        "outcome",
        "lookup ms",
        "nodes ms",
        "edges ms",
        "stage ms",
        "end ms",
        "hold ms"
    );
    let mut nodes = o.nodes_before;
    for (i, h) in o.holds.iter().enumerate() {
        println!(
            "{:>5} {:>6} {:>7} {:>10} {:>10.2} {:>9.2} {:>9.2} {:>9.2} {:>9.2} {:>9.2}",
            i,
            nodes,
            h.nodes_created,
            format!("{:?}", h.outcome),
            ms(h.lookup),
            ms(h.nodes),
            ms(h.edges),
            ms(h.stage),
            ms(h.end),
            ms(h.total),
        );
        nodes += h.nodes_created as i64;
    }
    header();
    row(&format!("holds ({workers})"), &o);
    println!("load average at end: {}", load_average().trim());
}

/// The control for the holds the load prints (#194): a graph write whose
/// Node insert waits behind another session's table lock records that wait
/// in the write part of its hold, not in the lookup, and the hold covers both.
#[tokio::test]
async fn the_graph_write_records_its_hold_split_into_lookup_and_write() {
    const BLOCKED: Duration = Duration::from_millis(300);
    let w = World::new().await;
    let script = Arc::new(Script {
        latency: Duration::ZERO,
        calls: AtomicUsize::new(0),
    });
    let models = Models::new(script.clone(), script.clone()).with_budget(AttemptBudget {
        retries: 0,
        first_wait: Duration::ZERO,
        longest_wait: Duration::ZERO,
    });
    let pipeline = Pipeline::new(models, ontology());
    // SHARE lets the lookup read Nodes and makes the first Node insert wait.
    let mut blocker = w.db.admin().await;
    let holder = blocker.transaction().await.unwrap();
    holder
        .batch_execute("lock table gnomon.node in share mode")
        .await
        .unwrap();
    let watcher = w.db.admin().await;
    let caller = w.caller();
    let mut request = AddEpisode::new(Scope::new(SCOPE), "acct-1 owns corp-held", at(2024, 3, 1));
    request.tenant = Some(w.tenant);

    let (result, ()) = tokio::join!(pipeline.add_episode(&caller, request), async {
        // Release the table only once the write is seen waiting on it. The
        // catalog read is a sync point, not an assertion: no public call
        // shows that a write is waiting.
        loop {
            let waiting: i64 = watcher
                .query_one(
                    "select count(*) from pg_locks \
                     where relation = 'gnomon.node'::regclass and not granted",
                    &[],
                )
                .await
                .unwrap()
                .get(0);
            if waiting > 0 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        tokio::time::sleep(BLOCKED).await;
        holder.commit().await.unwrap();
    });

    assert!(result.unwrap().is_complete());
    let holds = pipeline.scope_lock_holds();
    assert_eq!(holds.len(), 1, "one graph write: {holds:?}");
    let hold = holds[0];
    assert_eq!(hold.outcome, HoldOutcome::Committed);
    assert_eq!(hold.nodes_created, 2, "the account and the company");
    assert!(
        hold.nodes >= BLOCKED,
        "the wait is in the Node part: {hold:?}"
    );
    assert!(hold.nodes > hold.lookup, "and not in the lookup: {hold:?}");
    assert!(
        hold.total >= hold.lookup + hold.write(),
        "the hold covers the lookup and the write: {hold:?}"
    );
}
