//! The performance suite's harness (ticket #21, ADR-0010, ADR-0020): the run
//! record, percentiles, and the data sets of prototype 5 built with set-based
//! SQL, one with its texts' words and one with realistic word frequencies
//! (#85).
//!
//! A data set is built once per server: in a database named for its
//! vocabulary, its size and the migration files, which stays on the server,
//! so a rerun against the same container skips the build. The cases only
//! read it.

use std::collections::hash_map::DefaultHasher;
use std::hash::{Hash, Hasher};
use std::path::{Path, PathBuf};
use std::time::Duration;

use serde_json::{Value, json};
use tokio_postgres::types::Type;

use super::vectors::Rng;
use super::{DEFAULT_DIMENSION, Server, TestDb, plans};

/// The Scope the data set lives in.
pub const SCOPE: &str = "perf";

/// Percentiles of a sample, in milliseconds.
#[derive(Debug, Clone)]
pub struct Stats {
    pub n: usize,
    pub p50: f64,
    pub p95: f64,
    pub p99: f64,
    pub max: f64,
}

impl Stats {
    pub fn of(times: &[Duration]) -> Stats {
        let mut ms: Vec<f64> = times.iter().map(|t| t.as_secs_f64() * 1000.0).collect();
        ms.sort_by(|a, b| a.partial_cmp(b).unwrap());
        let at = |q: f64| ms[((ms.len() as f64 * q).ceil() as usize).clamp(1, ms.len()) - 1];
        Stats {
            n: ms.len(),
            p50: at(0.5),
            p95: at(0.95),
            p99: at(0.99),
            max: *ms.last().unwrap(),
        }
    }

    pub fn to_json(&self) -> Value {
        json!({ "n": self.n, "p50_ms": self.p50, "p95_ms": self.p95,
                "p99_ms": self.p99, "max_ms": self.max })
    }
}

/// The machine's load at one instant.
#[derive(Debug, Clone)]
pub struct Load {
    pub loadavg: String,
    pub load1: f64,
    pub io_pressure: Option<String>,
    /// The `some avg10` share of time tasks waited on I/O.
    pub io_some_avg10: Option<f64>,
}

impl Load {
    pub fn now() -> Load {
        let loadavg = std::fs::read_to_string("/proc/loadavg").unwrap_or_default();
        let load1 = loadavg
            .split_whitespace()
            .next()
            .and_then(|l| l.parse().ok())
            .unwrap_or(0.0);
        let io_pressure = std::fs::read_to_string("/proc/pressure/io").ok();
        let io_some_avg10 = io_pressure.as_deref().and_then(|p| {
            p.lines()
                .find(|l| l.starts_with("some"))?
                .split_whitespace()
                .find_map(|f| f.strip_prefix("avg10=")?.parse().ok())
        });
        Load {
            loadavg: loadavg.trim().to_owned(),
            load1,
            io_pressure: io_pressure.map(|p| p.trim().to_owned()),
            io_some_avg10,
        }
    }

    pub fn to_json(&self) -> Value {
        json!({ "loadavg": self.loadavg, "io_pressure": self.io_pressure })
    }
}

pub fn cpus() -> usize {
    std::thread::available_parallelism().map_or(1, |n| n.get())
}

/// The one-minute load at which a run is flagged for load: half the CPUs.
pub fn load_flag_threshold() -> f64 {
    cpus() as f64 / 2.0
}

/// The `some avg10` I/O pressure, in percent, at which a run is flagged for
/// I/O: tasks waited on I/O a tenth of the time.
pub const IO_FLAG_THRESHOLD: f64 = 10.0;

/// How often a record's sampler reads the load. The one-minute load average
/// changes every five seconds and `avg10` every two, so one second sees each
/// change.
pub const SAMPLE_INTERVAL: Duration = Duration::from_secs(1);

/// What a sampler saw between its first read and its last (#139): the peaks
/// of the one-minute load and of the I/O pressure, and the two flags set from
/// them. The old reading, before and after only, missed a peak in the middle:
/// a log taken during #86 reached loads of 33.3 and 27.1 in runs that flagged
/// nothing for load.
///
/// A peak can come from the suite itself, because some timed parts load Nodes
/// or write Episodes through the Store. The one-minute load also lags, so the
/// build of a data set just before a timed part can carry into it. The flag
/// says the machine was busy, not who made it so.
#[derive(Debug, Clone)]
pub struct Sample {
    pub interval: Duration,
    /// Reads taken, the first and the last included.
    pub reads: usize,
    pub peak_load1: f64,
    pub peak_io_some_avg10: f64,
    /// The peak one-minute load reached half the CPUs.
    pub load_flag: bool,
    /// The peak I/O pressure reached [`IO_FLAG_THRESHOLD`].
    pub io_flag: bool,
}

impl Sample {
    fn new(interval: Duration) -> Sample {
        Sample {
            interval,
            reads: 0,
            peak_load1: 0.0,
            peak_io_some_avg10: 0.0,
            load_flag: false,
            io_flag: false,
        }
    }

    fn observe(&mut self, load: &Load) {
        self.reads += 1;
        self.peak_load1 = self.peak_load1.max(load.load1);
        self.peak_io_some_avg10 = self
            .peak_io_some_avg10
            .max(load.io_some_avg10.unwrap_or(0.0));
        self.load_flag = self.peak_load1 >= load_flag_threshold();
        self.io_flag = self.peak_io_some_avg10 >= IO_FLAG_THRESHOLD;
    }

    /// Whether either flag is set.
    pub fn loaded(&self) -> bool {
        self.load_flag || self.io_flag
    }

    pub fn to_json(&self) -> Value {
        json!({
            "interval_seconds": self.interval.as_secs_f64(),
            "reads": self.reads,
            "peak_load1": self.peak_load1,
            "peak_io_some_avg10": self.peak_io_some_avg10,
            "load_flag": self.load_flag,
            "io_flag": self.io_flag,
        })
    }
}

/// Reads the load every `interval` on a thread of its own while a timed part
/// runs. [`Sampler::finish`] stops it, takes the last read and returns the
/// peaks over all reads.
pub struct Sampler {
    stop: std::sync::mpsc::Sender<()>,
    thread: std::thread::JoinHandle<Sample>,
}

impl Sampler {
    /// Takes the first read now and the next ones every `interval`.
    pub fn start(interval: Duration, mut read: impl FnMut() -> Load + Send + 'static) -> Sampler {
        let (stop, stopped) = std::sync::mpsc::channel::<()>();
        let mut sample = Sample::new(interval);
        sample.observe(&read());
        let thread = std::thread::spawn(move || {
            while let Err(std::sync::mpsc::RecvTimeoutError::Timeout) =
                stopped.recv_timeout(interval)
            {
                sample.observe(&read());
            }
            sample
        });
        Sampler { stop, thread }
    }

    pub fn finish(self, last: Load) -> Sample {
        let _ = self.stop.send(());
        let mut sample = self.thread.join().expect("the sampler thread panicked");
        sample.observe(&last);
        sample
    }
}

/// One case's record: its environment, the machine load around it and its
/// numbers. [`Record::finish`] writes it under the test output directory and
/// prints a summary.
pub struct Record {
    case: String,
    db: String,
    environment: Value,
    before: Load,
    sampler: Sampler,
    started: std::time::Instant,
}

/// A record on disk, which takes the query plans of the case's calls.
pub struct Written {
    db: String,
    record: Value,
    pub path: PathBuf,
    /// Whether either flag was set.
    pub loaded: bool,
    pub load_flag: bool,
    pub io_flag: bool,
}

impl Record {
    pub async fn start(case: &str, db: &str) -> Record {
        let before = Load::now();
        let sampler = Sampler::start(SAMPLE_INTERVAL, Load::now);
        let server = Server::get().await;
        let admin = server.admin(db).await;
        let setting = |name: &'static str| {
            let admin = &admin;
            async move {
                let row = admin
                    .query_typed(&format!("show {name}"), &[])
                    .await
                    .unwrap();
                row[0].get::<_, String>(0)
            }
        };
        let version = setting("server_version").await;
        let pgvector: String = admin
            .query_typed(
                "select extversion from pg_extension where extname = 'vector'",
                &[],
            )
            .await
            .unwrap()[0]
            .get(0);
        let mut settings = serde_json::Map::new();
        for name in [
            "shared_buffers",
            "effective_cache_size",
            "work_mem",
            "maintenance_work_mem",
            "max_parallel_workers_per_gather",
            "fsync",
            "synchronous_commit",
            "autovacuum",
            "jit",
        ] {
            settings.insert(name.into(), setting(name).await.into());
        }
        let mem_total_kib: u64 = std::fs::read_to_string("/proc/meminfo")
            .ok()
            .and_then(|m| {
                m.lines().find_map(|l| {
                    l.strip_prefix("MemTotal:")?
                        .split_whitespace()
                        .next()?
                        .parse()
                        .ok()
                })
            })
            .unwrap_or(0);
        let container = std::env::var("GNOMON_TEST_CONTAINER_PREFIX")
            .unwrap_or_else(|_| "gnomon-test".into())
            + "-"
            + &std::env::var("GNOMON_TEST_IMAGE").unwrap_or_else(|_| "pgvector".into());
        let inspected = std::process::Command::new("docker")
            .args([
                "inspect",
                &container,
                "--format",
                "memory={{.HostConfig.Memory}} swap={{.HostConfig.MemorySwap}} mounts={{range .Mounts}}{{.Type}}:{{.Destination}} {{end}}tmpfs={{.HostConfig.Tmpfs}}",
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
        let environment = json!({
            "date": jiff::Timestamp::now().to_string(),
            "image": server.image,
            "postgres": version,
            "pgvector": pgvector,
            "cpus": cpus(),
            "host_memory_gib": mem_total_kib as f64 / 1024.0 / 1024.0,
            "container_memory_cap": server.memory_cap.clone().unwrap_or_else(|| "none".into()),
            "container": container,
            "container_inspect": inspected,
            "postgres_settings": settings,
            "embedding_dimension": DEFAULT_DIMENSION,
            "commit": commit(),
            "dataset": dataset_name_of(db),
            "dataset_content": dataset_content_of(db, case),
        });
        Record {
            case: case.to_owned(),
            db: db.to_owned(),
            environment,
            before,
            sampler,
            started: std::time::Instant::now(),
        }
    }

    /// Writes the record to `<target tmp>/performance/` and prints a
    /// summary. A case calls it after its last timed call.
    pub fn finish(self, results: Value) -> Written {
        let after = Load::now();
        let sample = self.sampler.finish(after.clone());
        let was_loaded = sample.loaded();
        let record = json!({
            "case": self.case,
            "environment": self.environment,
            "machine_load": {
                "before": self.before.to_json(),
                "after": after.to_json(),
                "loaded": was_loaded,
                "load_flag": sample.load_flag,
                "io_flag": sample.io_flag,
                "sampling": sample.to_json(),
            },
            "wall_seconds": self.started.elapsed().as_secs_f64(),
            "results": results,
        });
        let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join("performance");
        std::fs::create_dir_all(&dir).unwrap();
        let stamp = jiff::Timestamp::now().strftime("%Y%m%dT%H%M%SZ");
        let cap = self.environment["container_memory_cap"].as_str().unwrap();
        let image = self.environment["image"]
            .as_str()
            .unwrap()
            .replace(['/', ':'], "_");
        let path = dir.join(format!("{stamp}-{}-{image}-cap-{cap}.json", self.case));
        write_record(&path, &record);
        println!("--- performance record: {}", self.case);
        println!(
            "environment: {}",
            serde_json::to_string(&self.environment).unwrap()
        );
        println!(
            "machine load before: {} | io pressure: {}",
            self.before.loadavg,
            self.before
                .io_pressure
                .as_deref()
                .unwrap_or("n/a")
                .replace('\n', " / ")
        );
        println!(
            "machine load after:  {} | io pressure: {}",
            after.loadavg,
            after
                .io_pressure
                .as_deref()
                .unwrap_or("n/a")
                .replace('\n', " / ")
        );
        println!(
            "load sampled every {:.0}s, {} reads: peak load {:.1}, peak io pressure {:.1}",
            sample.interval.as_secs_f64(),
            sample.reads,
            sample.peak_load1,
            sample.peak_io_some_avg10
        );
        if sample.load_flag {
            println!(
                "THIS RUN WAS LOADED: the one-minute load average peaked at {:.1} on a machine \
                 with {} CPUs (the flag starts at {:.1}), so its numbers may be worse than an \
                 idle machine's. Rerun when the load is lower before judging a failed budget.",
                sample.peak_load1,
                cpus(),
                load_flag_threshold()
            );
        }
        if sample.io_flag {
            println!(
                "THIS RUN HAD I/O PRESSURE: it peaked at {:.1} (the flag starts at {}). The run \
                 still counts.",
                sample.peak_io_some_avg10, IO_FLAG_THRESHOLD
            );
        }
        println!("results: {}", serde_json::to_string(&results).unwrap());
        println!("record written to {}", path.display());
        Written {
            db: self.db,
            record,
            path,
            loaded: was_loaded,
            load_flag: sample.load_flag,
            io_flag: sample.io_flag,
        }
    }
}

impl Written {
    /// Takes the plans of one call of `class`, whose query text or mention is
    /// `text`, on the case's database (see [`plans::of_call`]), and writes the
    /// record again with them under `plans`. Taking them runs the call again,
    /// which is why only a written record can: its numbers, machine load and
    /// wall time are settled, and stay on disk if taking a plan fails.
    pub async fn take_plans(
        &mut self,
        class: &str,
        text: &str,
        call: impl AsyncFnOnce(&gnomon::Store),
    ) {
        let statements = plans::of_call(&self.db, call).await;
        println!(
            "query plans of {class}: {} statements saved",
            statements.len()
        );
        let entry = json!({ "class": class, "text": text, "statements": statements });
        match self.record["plans"].as_array_mut() {
            Some(saved) => saved.push(entry),
            None => self.record["plans"] = json!([entry]),
        }
        write_record(&self.path, &self.record);
    }

    /// Writes the record again with `value` under `key`. Like the plans,
    /// what is added here is measured after the timed calls.
    pub fn add(&mut self, key: &str, value: Value) {
        self.record[key] = value;
        write_record(&self.path, &self.record);
    }
}

/// The commit the suite ran at, with `-dirty` when the tree has changes, so
/// `scripts/perf-compare.py` can tell which side of a pair a record belongs to.
fn commit() -> String {
    let git = |args: &[&str]| {
        std::process::Command::new("git")
            .args(args)
            .current_dir(env!("CARGO_MANIFEST_DIR"))
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
    };
    let Some(head) = git(&["rev-parse", "HEAD"]) else {
        return "unknown".into();
    };
    match git(&["status", "--porcelain", "--untracked-files=no"]) {
        Some(changes) if !changes.is_empty() => format!("{head}-dirty"),
        _ => head,
    }
}

/// The database of a data set built by [`Dataset::get`], or `None` for a case
/// that builds its Stores itself.
fn dataset_name_of(db: &str) -> Option<String> {
    db.starts_with("gnomon_perf_").then(|| db.to_owned())
}

/// What a record's data holds, apart from the hash of the migrations in the
/// data set's name: an edit to a migration file, even to a comment, renames the
/// data set, and the seeded generator makes the same content under the new
/// name. A pair is made on this and not on the name. A case that builds its
/// Stores itself is seeded and named by the case.
fn dataset_content_of(db: &str, case: &str) -> String {
    match dataset_name_of(db) {
        Some(name) => match name.rsplit_once('_') {
            Some((content, hash)) if hash.len() == 16 => content.to_owned(),
            _ => name,
        },
        None => case.to_owned(),
    }
}

fn write_record(path: &Path, record: &Value) {
    std::fs::write(path, serde_json::to_string_pretty(record).unwrap()).unwrap();
}

/// One branch of Search alone, for the records. The Store has no call for
/// one branch, so this opens a transaction as the Store does, with the
/// caller role and the claims, and calls the branch's SQL function, which
/// covers Versions, Summaries and Communities as a Search does.
pub struct Branches {
    client: tokio_postgres::Client,
    tenant: gnomon::TenantId,
}

impl Branches {
    /// How many results the full-text branch finds.
    pub async fn full_text(&self, text: &str, limit: i32) -> i64 {
        self.call(
            "select count(*) from gnomon.search_full_text($1, $2, $3, null, $4)",
            (&text, Type::TEXT),
            limit,
        )
        .await
    }

    /// How many results the vector branch finds.
    pub async fn vector(&self, embedding: &[f32], limit: i32) -> i64 {
        self.call(
            "select count(*) from gnomon.search_vector($1, $2, $3, null, $4)",
            (&embedding, Type::FLOAT4_ARRAY),
            limit,
        )
        .await
    }

    /// How many Nodes the vector half of Resolution finds, at every Valid
    /// time.
    pub async fn resolve_vector(&self, embedding: &[f32], limit: i32) -> i64 {
        self.begin().await;
        let found = self
            .client
            .query_typed(
                "select count(*) from gnomon.resolve_vector($1, $2, null, $3)",
                &[
                    (&self.tenant.0, Type::UUID),
                    (&embedding, Type::FLOAT4_ARRAY),
                    (&limit, Type::INT4),
                ],
            )
            .await
            .unwrap()[0]
            .get(0);
        self.client.batch_execute("commit").await.unwrap();
        found
    }

    /// The IDs `function`, the full-text branch or the unpruned BM25 of
    /// `super::bm25`, returns for `text`, best first.
    pub async fn full_text_ids(&self, function: &str, text: &str, limit: i32) -> Vec<uuid::Uuid> {
        self.begin().await;
        let ids = self
            .client
            .query_typed(
                &format!("select id from {function}($1, $2, $3, null, $4)"),
                &[
                    (&self.tenant.0, Type::UUID),
                    (&text, Type::TEXT),
                    (&valid_at(), Type::TIMESTAMPTZ),
                    (&limit, Type::INT4),
                ],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        self.client.batch_execute("commit").await.unwrap();
        ids
    }

    /// Opens a transaction as the Store does, with the caller role and the
    /// claims of the data set's worker.
    async fn begin(&self) {
        let claims = json!({ "role": "gnomon_worker",
            "app_metadata": { "tenant_id": self.tenant.0.to_string(), "scopes": [SCOPE] } })
        .to_string();
        self.client
            .batch_execute("begin; set local role gnomon_worker")
            .await
            .unwrap();
        self.client
            .query_typed(
                "select set_config('request.jwt.claims', $1, true)",
                &[(&claims, Type::TEXT)],
            )
            .await
            .unwrap();
    }

    async fn call(
        &self,
        sql: &str,
        query: (&(dyn tokio_postgres::types::ToSql + Sync), Type),
        limit: i32,
    ) -> i64 {
        self.begin().await;
        let found = self
            .client
            .query_typed(
                sql,
                &[
                    (&self.tenant.0, Type::UUID),
                    query,
                    (&valid_at(), Type::TIMESTAMPTZ),
                    (&limit, Type::INT4),
                ],
            )
            .await
            .unwrap()[0]
            .get(0);
        self.client.batch_execute("commit").await.unwrap();
        found
    }
}

/// The words a data set's texts hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Vocabulary {
    /// Prototype 5's: each Version is named `perf text <n>`, so the number
    /// is in one text and the other two words are in every text.
    Numbers,
    /// Realistic word frequencies (#85): a name of two words and a body,
    /// 41 words in all on average, drawn from a Zipf vocabulary of 50,000
    /// words whose commonest is in about 82% of texts, and a Summary of every
    /// tenth Node. Its Nodes, Versions, times, vectors and IDs are the same
    /// as [`Vocabulary::Numbers`] gives.
    Words,
    /// The texts of [`Vocabulary::Numbers`], and a Sentence with an
    /// embedding on each Edge the data set holds, one from each Node, so
    /// Search has Edge texts to check (ADR-0057).
    Sentences,
}

/// A loaded data set, ready to search.
pub struct Dataset {
    pub db: String,
    pub texts: usize,
    pub vocabulary: Vocabulary,
    /// Node Versions held at `valid_at` at the current belief: the rows a
    /// Search over the Scope can reach.
    pub visible: i64,
    pub versions: i64,
}

/// Visible rows are counted at this instant.
pub fn valid_at() -> jiff::Timestamp {
    super::erasure::at(2025, 1, 1)
}

/// Ratio of visible Versions to texts that the generator below produces
/// (about 54%, as prototype 5's: 92,000 texts leave about 50,000 visible).
pub fn texts_for_visible(visible: usize) -> usize {
    (visible as f64 / 0.54).round() as usize
}

/// [`texts_for_visible`] for [`Vocabulary::Sentences`], whose Edge texts,
/// one for each of its Nodes, two Nodes for every three texts, are visible
/// too.
pub fn texts_for_visible_with_sentences(visible: usize) -> usize {
    (visible as f64 / 1.207).round() as usize
}

/// A word of the Zipf vocabulary of [`Vocabulary::Words`], drawn as
/// `perf_data.sql` draws one: `w1` is the commonest of 50,000.
pub fn zipf_word(rng: &mut Rng) -> String {
    let a = 0.07_f64;
    let rank = (1.0 + rng.uniform() * (50_001_f64.powf(a) - 1.0)).powf(1.0 / a);
    format!("w{}", (rank.floor() as u32).min(50_000))
}

/// A text of `words` distinct words of the Zipf vocabulary.
pub fn distinct_words(rng: &mut Rng, words: usize) -> String {
    let mut seen = std::collections::BTreeSet::new();
    let mut text = vec![];
    while text.len() < words {
        let w = zipf_word(rng);
        if seen.insert(w.clone()) {
            text.push(w);
        }
    }
    text.join(" ")
}

/// The one Tenant every data set is built for, so a data set found in the
/// server by a later run belongs to the Tenant that run names.
fn data_tenant() -> gnomon::TenantId {
    gnomon::TenantId(uuid::Uuid::from_u128(
        0x2100_0000_0000_4000_8000_0000_0000_0021,
    ))
}

fn dataset_name(texts: usize, vocabulary: Vocabulary) -> String {
    let mut h = DefaultHasher::new();
    super::migration_files(DEFAULT_DIMENSION).hash(&mut h);
    BUILDER_SQL.hash(&mut h);
    let words = match vocabulary {
        Vocabulary::Numbers => "",
        Vocabulary::Words => "words_",
        Vocabulary::Sentences => "sentences_",
    };
    format!("gnomon_perf_{words}{texts}_{:016x}", h.finish())
}

impl Dataset {
    /// The data set of `texts` texts with `vocabulary`, built into a
    /// database that stays on the server, or found there when this run or an
    /// earlier one on the same container built it.
    pub async fn get(texts: usize, vocabulary: Vocabulary) -> Dataset {
        let server = Server::get().await;
        let name = dataset_name(texts, vocabulary);
        let admin = server.admin("postgres").await;
        let exists = !admin
            .query_typed(
                "select 1 from pg_database where datname = $1",
                &[(&name, Type::TEXT)],
            )
            .await
            .unwrap()
            .is_empty();
        if !exists {
            build(texts, vocabulary, &name).await;
        }
        let db = server.admin(&name).await;
        let sources = match vocabulary {
            Vocabulary::Numbers | Vocabulary::Words => "where node_id is not null",
            // Every Edge Version has a Sentence, so it is a text to find.
            Vocabulary::Sentences => "",
        };
        let row = db
            .query_typed(
                &format!(
                    "select count(*) filter (where valid_from <= $1 and $1 < valid_to
                                             and recorded_to = 'infinity'),
                            count(*)
                     from gnomon.version {sources}"
                ),
                &[(&valid_at(), Type::TIMESTAMPTZ)],
            )
            .await
            .unwrap();
        Dataset {
            db: name,
            texts,
            vocabulary,
            visible: row[0].get(0),
            versions: row[0].get(1),
        }
    }

    /// The Store's worker connection to the data set.
    pub async fn store(&self) -> gnomon::Store {
        gnomon::Store::connect(
            &super::login_url_to(&self.db).await,
            &super::connect_options(),
        )
        .await
        .unwrap()
    }

    pub fn tenant(&self) -> gnomon::TenantId {
        data_tenant()
    }

    /// The caller the cases search as: a worker of the data set's Scope.
    pub fn worker<'s>(&self, store: &'s gnomon::Store) -> gnomon::Caller<'s> {
        store.as_worker(self.tenant(), gnomon::Scope::new(SCOPE), None)
    }

    /// Creates unpruned BM25 (`super::bm25`) in the data set's database.
    pub async fn install_unpruned_bm25(&self) {
        super::bm25::install(&Server::get().await.admin(&self.db).await).await;
    }

    /// A connection that calls one branch of Search alone, as the worker.
    pub async fn branches(&self) -> Branches {
        let (client, connection) =
            tokio_postgres::connect(&super::login_url_to(&self.db).await, tokio_postgres::NoTls)
                .await
                .unwrap();
        tokio::spawn(connection);
        Branches {
            client,
            tenant: self.tenant(),
        }
    }

    /// The subtopic centres of the data set, to draw query vectors near.
    pub async fn centres(&self) -> Vec<Vec<f32>> {
        let admin = Server::get().await.admin(&self.db).await;
        admin
            .query_typed("select centre::real[] from perf.centre order by id", &[])
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect()
    }

    pub fn query_for(&self, rng: &mut Rng, centres: &[Vec<f32>]) -> (String, Vec<f32>) {
        let c = rng.below(centres.len());
        let q = rng.near(&centres[c], 0.6);
        // The word is a number that one text holds. The generated texts have
        // no word-frequency structure, so this suite cannot query the
        // mid-frequency words prototype 5 did, and its full-text branch is
        // cheaper than a real vocabulary's.
        (rng.below(self.texts).to_string(), q)
    }

    /// The query words of a [`Vocabulary::Words`] data set, by how many
    /// visible texts and current names hold them.
    pub async fn query_words(&self) -> QueryWords {
        assert_eq!(self.vocabulary, Vocabulary::Words);
        let admin = Server::get().await.admin(&self.db).await;
        let words = |sql: String| {
            let admin = &admin;
            async move {
                admin
                    .query_typed(&sql, &[])
                    .await
                    .unwrap()
                    .iter()
                    .map(|r| r.get::<_, String>(0))
                    .collect::<Vec<_>>()
            }
        };
        let (mid_from, mid_to) = (self.visible * 6 / 1000, self.visible * 15 / 1000);
        let q = QueryWords {
            rare: words(format!(
                "select token from perf.word_df
                 where visible_texts between {RARE_FROM} and {RARE_TO} order by token"
            ))
            .await,
            mid: words(format!(
                "select token from perf.word_df
                 where visible_texts between {mid_from} and {mid_to} order by token"
            ))
            .await,
            commonest: words(
                "select token from perf.word_df order by visible_texts desc, token limit 10".into(),
            )
            .await,
            common_names: words(
                "select token from perf.name_word_df order by current_names desc, token limit 3"
                    .into(),
            )
            .await,
            rare_names: words(format!(
                "select n.token from perf.name_word_df n join perf.word_df w using (token)
                 where w.visible_texts between {RARE_FROM} and {RARE_TO} order by n.token"
            ))
            .await,
            commonest_share: admin
                .query_typed("select max(visible_texts) from perf.word_df", &[])
                .await
                .unwrap()[0]
                .get::<_, i64>(0) as f64
                / self.visible as f64,
            vocabulary: admin
                .query_typed("select count(*) from perf.word_df", &[])
                .await
                .unwrap()[0]
                .get(0),
        };
        for (class, pool) in [
            ("rare", &q.rare),
            ("mid", &q.mid),
            ("rare name", &q.rare_names),
        ] {
            assert!(!pool.is_empty(), "the data set has no {class} word");
        }
        assert_eq!(q.commonest.len(), 10);
        assert_eq!(q.common_names.len(), 3);
        q
    }
}

/// How many visible texts a rare word is in (#85).
const RARE_FROM: i64 = 8;
const RARE_TO: i64 = 40;

/// The words the cases on a [`Vocabulary::Words`] data set query, counted
/// over the texts visible at [`valid_at`] at the current belief.
#[derive(Debug, Clone)]
pub struct QueryWords {
    /// In 8 to 40 visible texts.
    pub rare: Vec<String>,
    /// In 0.6% to 1.5% of the visible texts.
    pub mid: Vec<String>,
    /// The ten words the most visible texts hold, the commonest first.
    pub commonest: Vec<String>,
    /// The three words the most current names hold.
    pub common_names: Vec<String>,
    /// In a current name, and in 8 to 40 visible texts.
    pub rare_names: Vec<String>,
    /// The share of visible texts the commonest word is in.
    pub commonest_share: f64,
    /// How many distinct words the visible texts hold.
    pub vocabulary: i64,
}

/// Everything the build runs, in order, as one string so a change to it names
/// a new data set.
const BUILDER_SQL: &str = include_str!("perf_data.sql");

async fn build(texts: usize, vocabulary: Vocabulary, name: &str) {
    let started = std::time::Instant::now();
    let db = TestDb::migrated().await;
    db.grant_kind_registration("gnomon_worker").await;
    let tenant = data_tenant();
    {
        let store = gnomon::Store::connect(&db.login_url(), &super::connect_options())
            .await
            .unwrap();
        store
            .as_worker(tenant, gnomon::Scope::new(SCOPE), None)
            .register_kind(&gnomon::NewKind {
                tenant: Some(tenant),
                name: "company".into(),
                of: gnomon::KindOf::Node,
                parent: None,
                properties: match vocabulary {
                    Vocabulary::Numbers | Vocabulary::Sentences => {
                        json!({ "type": "object", "properties": {} })
                    }
                    Vocabulary::Words => json!({ "type": "object",
                        "properties": { "text": { "type": "string" } } }),
                },
                search: match vocabulary {
                    Vocabulary::Numbers | Vocabulary::Sentences => vec![],
                    Vocabulary::Words => vec!["text".into()],
                },
            })
            .await
            .unwrap();
        // The Edges' Episode.
        store
            .as_worker(tenant, gnomon::Scope::new(SCOPE), None)
            .record_episode(&gnomon::NewEpisode {
                tenant: Some(tenant),
                scope: gnomon::Scope::new(SCOPE),
                content: "the performance data set's Episode".into(),
                reference_time: super::erasure::at(2024, 1, 1),
                authority: None,
            })
            .await
            .unwrap();
    }
    let admin = db.admin().await;
    let ext: String = admin
        .query_typed(
            "select n.nspname from pg_extension e join pg_namespace n on n.oid = e.extnamespace
             where e.extname = 'vector'",
            &[],
        )
        .await
        .unwrap()[0]
        .get(0);
    let (props, words_join) = match vocabulary {
        Vocabulary::Numbers | Vocabulary::Sentences => (
            "jsonb_build_object('name', '{{scope}} text ' || v.text_id)",
            "",
        ),
        Vocabulary::Words => (
            "jsonb_build_object('name', w.name, 'text', w.body)",
            " join perf.words w on w.id = v.text_id",
        ),
    };
    let sections: Vec<&str> = BUILDER_SQL
        .split("-- @@\n")
        .filter(|s| vocabulary == Vocabulary::Words || !s.starts_with("-- words only\n"))
        .filter(|s| vocabulary == Vocabulary::Sentences || !s.starts_with("-- sentences only\n"))
        .collect();
    let mut step = 0;
    for section in &sections {
        let sql = section
            .replace("{{props}}", props)
            .replace("{{words_join}}", words_join)
            .replace("{{ext}}", &super::quote_ident(&ext))
            .replace("{{texts}}", &texts.to_string())
            .replace("{{tenant}}", &tenant.0.to_string())
            .replace("{{scope}}", SCOPE)
            .replace("{{valid_at}}", &valid_at().to_string())
            .replace("{{dim}}", &DEFAULT_DIMENSION.to_string());
        step += 1;
        let t = std::time::Instant::now();
        if sql.contains("@@embeddings@@") || sql.contains("@@name-embeddings@@") {
            embeddings(&db, &sql, tenant).await;
        } else if sql.contains("@@sentences@@") {
            sentences(&db, &sql, tenant).await;
        } else if sql.contains("@@index-search-text@@") {
            index_search_text(&db, tenant).await;
        } else {
            admin
                .batch_execute(&sql)
                .await
                .unwrap_or_else(|e| panic!("data set step {step}: {e:?}\n{sql}"));
        }
        eprintln!(
            "data set of {texts} texts: step {step}/{} took {:.1}s",
            sections.len(),
            t.elapsed().as_secs_f64()
        );
    }
    drop(admin);
    db.keep_as(name).await;
    eprintln!(
        "data set of {texts} texts ({vocabulary:?}) built in {:.0}s",
        started.elapsed().as_secs_f64()
    );
}

/// Gives each Edge Version its Sentence, its search text and its embedding.
/// The section holds three statements, each after a marker line: the
/// Sentences, then per batch of Versions the full vectors and the bits.
async fn sentences(db: &TestDb, sql: &str, tenant: gnomon::TenantId) {
    let (_, statements) = sql.split_once("-- sentence rows\n").unwrap();
    let (rows, per_batch) = statements.split_once("-- per batch\n").unwrap();
    let (vectors, bits) = per_batch.split_once("-- then\n").unwrap();
    let mut admin = db.admin().await;
    admin.batch_execute(rows).await.unwrap();
    let ids: Vec<uuid::Uuid> = admin
        .query_typed(
            "select version_id from gnomon.sentence order by version_id",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    let claims = json!({ "role": "gnomon_worker",
        "app_metadata": { "tenant_id": tenant.0.to_string(), "scopes": [SCOPE] } })
    .to_string();
    for chunk in ids.chunks(500) {
        super::vectors::index(&mut admin, tenant, SCOPE, "version", chunk).await;
        let tx = admin.transaction().await.unwrap();
        tx.query_typed(
            "select set_config('request.jwt.claims', $1, true)",
            &[(&claims, Type::TEXT)],
        )
        .await
        .unwrap();
        for statement in [vectors, bits] {
            tx.execute_typed(
                statement,
                &[(&tenant.0, Type::UUID), (&chunk, Type::UUID_ARRAY)],
            )
            .await
            .unwrap_or_else(|e| panic!("store the embeddings of the Sentences: {e:?}"));
        }
        tx.commit().await.unwrap();
    }
}

/// The search texts and token rows, which the inserts with triggers off did
/// not write, through the function the search index trigger calls, in chunks:
/// those of the Versions, then those of the Summaries.
async fn index_search_text(db: &TestDb, tenant: gnomon::TenantId) {
    let mut admin = db.admin().await;
    for source in ["version", "summary"] {
        let ids: Vec<uuid::Uuid> = admin
            .query_typed(&format!("select id from gnomon.{source} order by id"), &[])
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        for chunk in ids.chunks(50_000) {
            super::vectors::index(&mut admin, tenant, SCOPE, source, chunk).await;
        }
    }
}

/// Stores every Version's embedding on one connection, in batches of
/// Versions. Each batch is two statements in one transaction: the full
/// vectors, then the bits of the search texts, or of the names (#561). The
/// vector of a text is computed from the pools in `perf` inside the
/// statement. The claims are those of the Scope's worker, because the commit
/// checks that each full vector is used under them.
async fn embeddings(db: &TestDb, sql: &str, tenant: gnomon::TenantId) {
    let claims = json!({ "role": "gnomon_worker",
        "app_metadata": { "tenant_id": tenant.0.to_string(), "scopes": [SCOPE] } })
    .to_string();
    let mut admin = db.admin().await;
    // The section holds the statements to run per batch, after a marker line.
    let (_, per_batch) = sql.split_once("-- per batch\n").unwrap();
    let (vectors, bits) = per_batch.split_once("-- then\n").unwrap();
    let batches: i32 = admin
        .query_typed("select max(batch) + 1 from perf.vers", &[])
        .await
        .unwrap()[0]
        .get(0);
    for batch in 0..batches {
        let tx = admin.transaction().await.unwrap();
        tx.query_typed(
            "select set_config('request.jwt.claims', $1, true)",
            &[(&claims, Type::TEXT)],
        )
        .await
        .unwrap();
        for statement in [vectors, bits] {
            tx.execute_typed(statement, &[(&tenant.0, Type::UUID), (&batch, Type::INT4)])
                .await
                .unwrap_or_else(|e| panic!("store embeddings of batch {batch}: {e:?}"));
        }
        tx.commit().await.unwrap();
    }
}

/// The rows that make a Store large for the patch cases (#84): for each of
/// `nodes` Nodes of the Scope, one Episode, two Contributions, two Versions
/// (the first closed by the second) and a Citation of each Version. None of
/// them is a Node a case writes. They are inserted as the superuser with
/// `session_replication_role = replica`, so no trigger runs, and analyzed.
const UNRELATED_ROWS_SQL: &str = "
begin;
set local session_replication_role = replica;
create temporary table unrelated on commit drop as
  select i,
         md5('unrelated node ' || i)::uuid as node,
         md5('unrelated episode ' || i)::uuid as episode,
         timestamptz '2021-01-01 00:00:00+00' + (i % 1500) * interval '1 day' as reference_time,
         timestamptz '2024-01-01 00:00:00+00' + (i % 50000) * interval '1 minute' as recorded_at,
         timestamptz '2020-01-01 00:00:00+00' + (i % 2000) * interval '1 day' as valid_from
  from generate_series(1, {{nodes}}) i;
insert into gnomon.node (tenant_id, scope, id, kind)
  select '{{tenant}}', '{{scope}}', node, 'node' from unrelated;
insert into gnomon.episode (tenant_id, scope, id, content, reference_time, recorded_at)
  select '{{tenant}}', '{{scope}}', episode, 'an unrelated Episode ' || i, reference_time,
         recorded_at
  from unrelated;
insert into gnomon.contribution (tenant_id, scope, node_id, episode_id, property, value,
                                 valid_from, valid_from_precision, valid_to, valid_to_precision,
                                 recorded_at, episode_reference_time, episode_recorded_at,
                                 merge_rule)
  select '{{tenant}}', '{{scope}}', u.node, u.episode, 'name',
         to_jsonb('unrelated ' || u.i || ' ' || k), u.valid_from, 'instant', 'infinity', 'unknown',
         u.recorded_at + k * interval '1 second', u.reference_time, u.recorded_at, 'recency'
  from unrelated u, generate_series(1, 2) k;
insert into gnomon.version (tenant_id, scope, id, node_id, props, valid_from,
                            valid_from_precision, valid_to, valid_to_precision,
                            recorded_from, recorded_to, merge_rule, closed_in)
  select '{{tenant}}', '{{scope}}', md5('unrelated version ' || u.i || ' ' || k)::uuid, u.node,
         jsonb_build_object('name', 'unrelated ' || u.i || ' ' || k),
         u.valid_from, 'instant', 'infinity', 'unknown',
         u.recorded_at + k * interval '1 second',
         case k when 1 then u.recorded_at + 2 * interval '1 second' else 'infinity' end,
         'recency', case k when 1 then '0'::xid8 end
  from unrelated u, generate_series(1, 2) k;
insert into gnomon.citation (tenant_id, scope, version_id, episode_id, property, recorded_at,
                             episode_reference_time, episode_recorded_at)
  select '{{tenant}}', '{{scope}}', md5('unrelated version ' || u.i || ' ' || k)::uuid,
         u.episode, 'name', u.recorded_at + k * interval '1 second', u.reference_time,
         u.recorded_at
  from unrelated u, generate_series(1, 2) k;
commit;
analyze;
";

/// The tables [`add_unrelated_rows`] fills.
pub const UNRELATED_TABLES: [&str; 5] = ["node", "episode", "contribution", "version", "citation"];

/// Makes the Store of `db` large: [`UNRELATED_ROWS_SQL`] for `nodes` Nodes
/// in `scope` of `tenant`. Returns the rows each of [`UNRELATED_TABLES`]
/// then holds.
pub async fn add_unrelated_rows(
    db: &TestDb,
    tenant: gnomon::TenantId,
    scope: &str,
    nodes: usize,
) -> Vec<(&'static str, i64)> {
    let admin = db.admin().await;
    admin
        .batch_execute(
            &UNRELATED_ROWS_SQL
                .replace("{{tenant}}", &tenant.0.to_string())
                .replace("{{scope}}", scope)
                .replace("{{nodes}}", &nodes.to_string()),
        )
        .await
        .unwrap_or_else(|e| panic!("unrelated rows: {e:?}"));
    let mut counts = vec![];
    for table in UNRELATED_TABLES {
        let n: i64 = admin
            .query_typed(&format!("select count(*) from gnomon.{table}"), &[])
            .await
            .unwrap()[0]
            .get(0);
        counts.push((table, n));
    }
    counts
}
