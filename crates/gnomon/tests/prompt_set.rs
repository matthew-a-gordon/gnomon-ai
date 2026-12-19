//! The prompt set (#47): hand-labelled cases run through the real Pipeline
//! against real models, scored for Valid-time bounds and precision,
//! Resolution decisions, contradiction labels and whether a statement
//! repeats a root Edge.
//!
//! It is on demand. The `prompt-set` feature builds it, and `scripts/prompt-set.sh`
//! runs it with the key in the environment. See `docs/testing/prompt-set.md`.
//! The grading code is `tests/prompt_set/grade.rs`, tested offline by
//! `tests/prompt_set_grading.rs`.
//!
//! Each case gets a fresh database, so no case sees another's Nodes. The
//! records of a case are appended to `<out>/<section>.jsonl` as the case
//! finishes, and a case with a record is skipped on the next run, as
//! prototype 3's run script skips a finished call. Every model call goes
//! through a tap that appends its token counts and cost to
//! `<out>/calls.jsonl`, and stops the run when the total reaches the budget.
//! A request holds no key, so nothing written here does.
//!
//! Variables, all optional:
//!
//! - `GNOMON_TEST_PROMPT_SET_OUT`: the directory for the records, default
//!   `target/prompt-set`.
//! - `GNOMON_TEST_PROMPT_SET_ONLY`: case IDs separated by commas.
//! - `GNOMON_TEST_PROMPT_SET_LIMIT`: the most cases for each section.
//! - `GNOMON_TEST_PROMPT_SET_BUDGET_USD`: stops when the cost reaches this,
//!   default 4.
//! - `GNOMON_TEST_PROMPT_SET_MAIN` and `_SMALL`: the OpenRouter model names.
//! - `GNOMON_TEST_PROMPT_SET_NO_EMBEDDER`: any value runs the Resolution
//!   section with no embedder, as the first recorded run did.
//!
//! The Resolution section has a live embedder (`openai/text-embedding-3-small`
//! through OpenRouter, 1536 dimensions), so candidates come by vector as well
//! as by text, as in a Pipeline that has one. The seeded names and Aliases are
//! embedded before the Episode is added. Embedding calls cost a few
//! thousandths of a cent and are not counted against the budget.

#![allow(clippy::unwrap_used)]

mod support;

#[path = "prompt_set/grade.rs"]
mod grade;

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use gnomon::config::Config;
use gnomon::model::{ModelClient, ModelError, ModelFuture, ModelRequest, Models};
use gnomon::pipeline::{AddEpisode, KindBrief, Ontology, Pipeline, StageReport};
use gnomon::{
    AsOf, Bound, EdgeId, KindOf, NewEdge, NewKind, NodeId, Patch, Precision, Scope, ValidTime,
};
use grade::{
    ContradictionCase, ContradictionRecord, Record, RelationCase, RelationRecord, ResolutionCase,
    ResolutionRecord, ValidTimeCase, ValidTimeRecord,
};
use jiff::Timestamp;
use serde_json::{Value, json};
use support::erasure::{SCOPE, World};

const MAIN: &str = "anthropic/claude-sonnet-5.5";
const SMALL: &str = "anthropic/claude-haiku-5.5";

fn var(name: &str) -> Option<String> {
    std::env::var(format!("GNOMON_TEST_PROMPT_SET_{name}")).ok()
}

fn out_dir() -> PathBuf {
    let dir = var("OUT").map_or_else(
        || {
            PathBuf::from(concat!(
                env!("CARGO_MANIFEST_DIR"),
                "/../../target/prompt-set"
            ))
        },
        PathBuf::from,
    );
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

/// Micro-dollars spent by every case of this process.
static SPENT: AtomicU64 = AtomicU64::new(0);

/// Wraps the live models: logs each call's usage and stops at the budget.
struct Tap {
    inner: Arc<Models>,
    case: String,
    replies: Mutex<Vec<(String, String)>>,
}

impl Tap {
    /// The reply to the call whose schema has `property`.
    fn reply_with(&self, property: &str) -> Option<Value> {
        self.replies
            .lock()
            .unwrap()
            .iter()
            .find(|(p, _)| p == property)
            .and_then(|(_, text)| serde_json::from_str(text).ok())
    }
}

impl ModelClient for Tap {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        Box::pin(async move {
            let budget = var("BUDGET_USD")
                .and_then(|v| v.parse::<f64>().ok())
                .unwrap_or(4.0);
            let spent = SPENT.load(Ordering::SeqCst) as f64 / 1e6;
            assert!(spent < budget, "the budget of US${budget} is spent");
            let reply = self.inner.complete(request).await?;
            let property = [
                "mentions",
                "judgements",
                "nodes",
                "edges",
                "repeats",
                "labels",
                "sentences",
            ]
            .into_iter()
            .find(|p| request.schema["properties"].get(p).is_some())
            .unwrap_or("other");
            let usage = reply.usage.clone();
            let cost = usage.as_ref().and_then(|u| u.cost_usd).unwrap_or(0.0);
            SPENT.fetch_add((cost * 1e6) as u64, Ordering::SeqCst);
            self.replies
                .lock()
                .unwrap()
                .push((property.to_owned(), reply.text.clone()));
            let line = json!({
                "case": self.case,
                "call": property,
                "role": request.role.to_string(),
                "model": usage.as_ref().and_then(|u| u.model.clone()),
                "input_tokens": usage.as_ref().map(|u| u.input_tokens),
                "output_tokens": usage.as_ref().map(|u| u.output_tokens),
                "cost_usd": usage.as_ref().and_then(|u| u.cost_usd),
                "reply": reply.text,
            });
            append("calls.jsonl", &line.to_string());
            Ok::<_, ModelError>(reply)
        })
    }
}

fn append(file: &str, line: &str) {
    use std::io::Write;
    let mut f = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(out_dir().join(file))
        .unwrap();
    writeln!(f, "{line}").unwrap();
}

fn live_models() -> Arc<Models> {
    let main = var("MAIN").unwrap_or_else(|| MAIN.into());
    let small = var("SMALL").unwrap_or_else(|| SMALL.into());
    let toml = format!(
        r#"
        [models.main]
        adapter = "openai"
        base_url = "https://openrouter.ai/api/v1"
        model = "{main}"
        api_key_env = "OPENROUTER_API_KEY"

        [models.small]
        adapter = "openai"
        base_url = "https://openrouter.ai/api/v1"
        model = "{small}"
        api_key_env = "OPENROUTER_API_KEY"
        "#
    );
    let config = Config::from_toml(&toml, []).unwrap();
    Arc::new(Models::from_config(&config.models, |name| std::env::var(name).ok()).unwrap())
}

/// The live embedder of the Resolution section, or `None` when
/// `GNOMON_TEST_PROMPT_SET_NO_EMBEDDER` is set.
fn live_embedder() -> Option<Arc<dyn gnomon::embed::Embedder>> {
    if var("NO_EMBEDDER").is_some() {
        return None;
    }
    let toml = r#"
        [models.main]
        adapter = "openai"
        base_url = "https://openrouter.ai/api/v1"
        model = "unused"

        [models.small]
        adapter = "openai"
        base_url = "https://openrouter.ai/api/v1"
        model = "unused"

        [models.embedder]
        adapter = "openai"
        base_url = "https://openrouter.ai/api/v1"
        model = "openai/text-embedding-3-small"
        api_key_env = "OPENROUTER_API_KEY"
        dimensions = 1536
        max_batch = 64
        max_input_tokens = 512
        "#;
    let config = Config::from_toml(toml, []).unwrap();
    let embedder = config.models.embedder.expect("an embedder is configured");
    Some(gnomon::embed::embedder(&embedder, |name| std::env::var(name).ok()).unwrap())
}

fn tap(live: &Arc<Models>, case: &str) -> Arc<Tap> {
    Arc::new(Tap {
        inner: live.clone(),
        case: case.into(),
        replies: Mutex::default(),
    })
}

fn pipeline(tap: &Arc<Tap>) -> Pipeline {
    let models = Models::new(tap.clone(), tap.clone());
    Pipeline::new(
        models,
        Ontology {
            node_kinds: vec![
                KindBrief::new("person", "A person"),
                KindBrief::new("company", "A company or other organisation"),
                KindBrief::new("city", "A city or town"),
            ],
            edge_kinds: vec![
                KindBrief::new("works_at", "A person works, or worked, at a company"),
                KindBrief::new("lives_in", "A person lives, or lived, in a city"),
            ],
        },
    )
}

/// The World with this suite's Kinds.
async fn world() -> World {
    let w = World::new().await;
    let kinds = [
        ("person", KindOf::Node),
        ("city", KindOf::Node),
        (
            "works_at",
            KindOf::Edge {
                source: vec!["person".into()],
                target: vec!["company".into()],
            },
        ),
        (
            "lives_in",
            KindOf::Edge {
                source: vec!["person".into()],
                target: vec!["city".into()],
            },
        ),
    ];
    for (name, of) in kinds {
        w.caller()
            .register_kind(&NewKind {
                tenant: Some(w.tenant),
                name: name.into(),
                of,
                parent: None,
                properties: json!({ "type": "object", "properties": {} }),
                search: vec![],
            })
            .await
            .unwrap();
    }
    w
}

fn ts(s: &str) -> Timestamp {
    s.parse().unwrap_or_else(|e| panic!("{s}: {e}"))
}

fn to_bound(b: &Option<grade::Bound>) -> Bound {
    let Some(b) = b else { return Bound::Unknown };
    let at = ts(&b.at);
    match b.precision.as_str() {
        "instant" => Bound::At(at),
        "year" => Bound::Period {
            at,
            precision: Precision::Year,
        },
        "month" => Bound::Period {
            at,
            precision: Precision::Month,
        },
        "day" => Bound::Period {
            at,
            precision: Precision::Day,
        },
        other => panic!("{other}"),
    }
}

fn selected<T>(cases: Vec<T>, id: impl Fn(&T) -> &str, section: &str) -> Vec<T> {
    let only: Option<Vec<String>> = var("ONLY").map(|v| v.split(',').map(str::to_owned).collect());
    let limit = var("LIMIT")
        .and_then(|v| v.parse().ok())
        .unwrap_or(usize::MAX);
    let done =
        std::fs::read_to_string(out_dir().join(format!("{section}.jsonl"))).unwrap_or_default();
    let done: Vec<String> = done
        .lines()
        .filter_map(|l| grade::from_line(l).ok())
        .map(|r| r.id().to_owned())
        .collect();
    cases
        .into_iter()
        .filter(|c| only.as_ref().is_none_or(|o| o.iter().any(|i| i == id(c))))
        .filter(|c| !done.iter().any(|d| d == id(c)))
        .take(limit)
        .collect()
}

/// The Valid time stored for an Edge's current Version, as the case states
/// it, or `None` for an Edge with no Version.
async fn stored_bounds(
    w: &World,
    edge: EdgeId,
) -> Option<(Option<grade::Bound>, Option<grade::Bound>)> {
    let admin = w.db.admin().await;
    let fmt = r#"'YYYY-MM-DD"T"HH24:MI:SS"Z"'"#;
    let sql = format!(
        "select to_char(valid_from at time zone 'utc', {fmt}), valid_from_precision::text, \
         to_char(valid_to at time zone 'utc', {fmt}), valid_to_precision::text \
         from gnomon.version where edge_id = $1 and recorded_to = 'infinity' \
         order by valid_from limit 1"
    );
    let rows = admin.query(&sql, &[&edge.0]).await.unwrap();
    let row = rows.first()?;
    let bound = |at: Option<String>, precision: String| {
        (precision != "unknown").then(|| grade::Bound {
            at: at.unwrap(),
            precision,
        })
    };
    Some((bound(row.get(0), row.get(1)), bound(row.get(2), row.get(3))))
}

fn written_edges(result: &gnomon::pipeline::AddEpisodeResult) -> Vec<EdgeId> {
    match result.stages.first().map(|s| &s.report) {
        Some(StageReport::Written(write)) => write.edges.iter().map(|(e, _)| *e).collect(),
        _ => Vec::new(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn valid_time() {
    let live = live_models();
    for case in selected(grade::load_cases().valid_time, |c| &c.id, "valid_time") {
        let record = run_valid_time(&live, &case).await;
        append(
            "valid_time.jsonl",
            &grade::to_line(&Record::ValidTime(record)),
        );
    }
}

async fn run_valid_time(live: &Arc<Models>, case: &ValidTimeCase) -> ValidTimeRecord {
    let w = world().await;
    let tap = tap(live, &case.id);
    let mut request = AddEpisode::new(Scope::new(SCOPE), &case.text, ts(&case.reference_time));
    request.tenant = Some(w.tenant);
    let result = pipeline(&tap).add_episode(&w.caller(), request).await;
    let found = match &result {
        Ok(r) => written_edges(r).first().copied(),
        Err(_) => None,
    };
    let bounds = match found {
        Some(edge) => stored_bounds(&w, edge).await,
        None => None,
    };
    let (actual_from, actual_to) = bounds.clone().unwrap_or((None, None));
    ValidTimeRecord {
        id: case.id.clone(),
        expected_from: case.from.clone(),
        expected_to: case.to.clone(),
        actual_from,
        actual_to,
        edge_found: bounds.is_some(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn resolution() {
    let live = live_models();
    for case in selected(grade::load_cases().resolution, |c| &c.id, "resolution") {
        let record = run_resolution(&live, &case).await;
        append(
            "resolution.jsonl",
            &grade::to_line(&Record::Resolution(record)),
        );
    }
}

async fn run_resolution(live: &Arc<Models>, case: &ResolutionCase) -> ResolutionRecord {
    let w = world().await;
    let old = w.episode(ts("2023-01-01T00:00:00Z"), None).await;
    let mut seeded: Vec<(String, NodeId)> = Vec::new();
    for s in &case.seeded {
        let id = w
            .node(
                "company",
                old,
                ValidTime::UNKNOWN,
                json!({ "name": s.name, "aliases": s.aliases }),
            )
            .await;
        seeded.push((s.key.clone(), id));
    }
    let embedder = live_embedder();
    if let Some(embedder) = &embedder {
        // The Pipeline's embeddings stage would give the seeded names a
        // vector. They are stored directly, as the Episode that wrote them
        // is not run here.
        let texts: Vec<String> = case
            .seeded
            .iter()
            .flat_map(|s| std::iter::once(s.name.clone()).chain(s.aliases.iter().cloned()))
            .collect::<std::collections::BTreeSet<_>>()
            .into_iter()
            .collect();
        let embedded = embedder
            .embed(&texts, gnomon::embed::InputKind::Document)
            .await
            .unwrap();
        for (text, vector) in texts.iter().zip(&embedded.vectors) {
            support::vectors::embed_text(&w, SCOPE, text, vector)
                .await
                .unwrap();
        }
    }
    let tap = tap(live, &case.id);
    let mut request = AddEpisode::new(Scope::new(SCOPE), &case.text, ts(&case.reference_time));
    request.tenant = Some(w.tenant);
    let mut pipeline = pipeline(&tap);
    if let Some(embedder) = embedder {
        pipeline = pipeline.with_embedder(embedder);
    }
    let result = pipeline.add_episode(&w.caller(), request).await;
    let actual = match result
        .as_ref()
        .ok()
        .and_then(|r| written_edges(r).first().copied())
    {
        None => "error".to_owned(),
        Some(edge) => {
            let admin = w.db.admin().await;
            let row = admin
                .query_one(
                    "select target_id from gnomon.edge where id = $1",
                    &[&edge.0],
                )
                .await
                .unwrap();
            let target: uuid::Uuid = row.get(0);
            seeded
                .iter()
                .find(|(_, id)| id.0 == target)
                .map_or_else(|| "new".to_owned(), |(key, _)| key.clone())
        }
    };
    ResolutionRecord {
        id: case.id.clone(),
        expected: case.expected.clone(),
        actual,
        judged: tap.reply_with("judgements").is_some(),
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn contradiction() {
    let live = live_models();
    for case in selected(
        grade::load_cases().contradiction,
        |c| &c.id,
        "contradiction",
    ) {
        let record = run_contradiction(&live, &case).await;
        append(
            "contradiction.jsonl",
            &grade::to_line(&Record::Contradiction(record)),
        );
    }
}

async fn run_contradiction(live: &Arc<Models>, case: &ContradictionCase) -> ContradictionRecord {
    let w = world().await;
    let s = &case.seeded;
    let (source_kind, target_kind) = match s.kind.as_str() {
        "works_at" => ("person", "company"),
        "lives_in" => ("person", "city"),
        other => panic!("{other}"),
    };
    let old_episode = w.episode(ts("2020-01-01T00:00:00Z"), None).await;
    let source = w
        .node(
            source_kind,
            old_episode,
            ValidTime::UNKNOWN,
            json!({ "name": s.source }),
        )
        .await;
    let target = w
        .node(
            target_kind,
            old_episode,
            ValidTime::UNKNOWN,
            json!({ "name": s.target }),
        )
        .await;
    let valid_time = ValidTime {
        from: to_bound(&s.from),
        to: to_bound(&s.to),
    };
    let (old, _) = w
        .caller()
        .create_edge(
            &NewEdge {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: s.kind.clone(),
                source,
                target,
            },
            &Patch::new(old_episode, valid_time, Default::default()),
        )
        .await
        .unwrap();
    let held_at = s
        .from
        .as_ref()
        .map_or(ts(&case.reference_time), |b| ts(&b.at));
    let version = w.current_edge_version(old, held_at).await;
    w.store_sentence(version, &s.sentence).await;

    let tap = tap(live, &case.id);
    let mut request = AddEpisode::new(Scope::new(SCOPE), &case.text, ts(&case.reference_time));
    request.tenant = Some(w.tenant);
    let result = pipeline(&tap).add_episode(&w.caller(), request).await;
    let written = result.as_ref().map(written_edges).unwrap_or_default();
    let new = written
        .iter()
        .copied()
        .find(|e| *e != old)
        .or_else(|| written.contains(&old).then_some(old));

    let actual_label = match tap.reply_with("labels") {
        Some(reply) => reply["labels"][0]["label"]
            .as_str()
            .unwrap_or("none")
            .to_owned(),
        None if new == Some(old) => "same".to_owned(),
        None => "none".to_owned(),
    };
    let mut effect_ok = result.is_ok();
    for probe in &case.probes {
        let edge = match probe.edge.as_str() {
            "old" => Some(old),
            _ => new,
        };
        let holds = match edge {
            Some(edge) => w
                .caller()
                .read_edge(w.tenant, edge, AsOf::current(ts(&probe.at)))
                .await
                .unwrap()
                .is_some(),
            None => false,
        };
        effect_ok &= holds == probe.holds;
    }
    ContradictionRecord {
        id: case.id.clone(),
        expected_label: case.expected_label.clone(),
        actual_label,
        effect_ok,
    }
}

#[tokio::test(flavor = "multi_thread")]
async fn relation() {
    let live = live_models();
    for case in selected(grade::load_cases().relation, |c| &c.id, "relation") {
        let record = run_relation(&live, &case).await;
        append("relation.jsonl", &grade::to_line(&Record::Relation(record)));
    }
}

/// Runs the Episode with no registered Kinds, over one seeded root Edge.
async fn run_relation(live: &Arc<Models>, case: &RelationCase) -> RelationRecord {
    let w = world().await;
    let s = &case.seeded;
    let old_episode = w.episode(ts("2020-01-01T00:00:00Z"), None).await;
    let mut ends = Vec::new();
    for name in [&s.source, &s.target] {
        let node = w
            .node(
                "node",
                old_episode,
                ValidTime::UNKNOWN,
                json!({ "name": name }),
            )
            .await;
        ends.push(node);
    }
    let valid_time = ValidTime {
        from: to_bound(&s.from),
        to: Bound::Unknown,
    };
    let (old, _) = w
        .caller()
        .create_edge(
            &NewEdge {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: "edge".into(),
                source: ends[0],
                target: ends[1],
            },
            &Patch::new(
                old_episode,
                valid_time,
                support::erasure::values(json!({ "verb": s.verb })),
            ),
        )
        .await
        .unwrap();
    let held_at = s
        .from
        .as_ref()
        .map_or(ts(&case.reference_time), |b| ts(&b.at));
    let version = w.current_edge_version(old, held_at).await;
    w.store_sentence(version, &s.sentence).await;

    let tap = tap(live, &case.id);
    let mut request = AddEpisode::new(Scope::new(SCOPE), &case.text, ts(&case.reference_time));
    request.tenant = Some(w.tenant);
    let models = Models::new(tap.clone(), tap.clone());
    let result = Pipeline::new(models, Ontology::default())
        .add_episode(&w.caller(), request)
        .await;
    let written = result.as_ref().map(written_edges).unwrap_or_default();
    let actual = if written.iter().any(|e| *e != old) {
        "new"
    } else if written.contains(&old) {
        "repeat"
    } else {
        "none"
    };
    let mut effect_ok = result.is_ok();
    for probe in &case.probes {
        let holds = w
            .caller()
            .read_edge(w.tenant, old, AsOf::current(ts(&probe.at)))
            .await
            .unwrap()
            .is_some();
        effect_ok &= holds == probe.holds;
    }
    RelationRecord {
        id: case.id.clone(),
        expected: case.expected.clone(),
        actual: actual.into(),
        effect_ok,
    }
}

/// Scores every record in the output directory, prints the verdicts and
/// writes `report.md` beside them. Run it after the four sections.
#[test]
fn report() {
    let dir = out_dir();
    let mut records = Vec::new();
    for section in ["valid_time", "resolution", "contradiction", "relation"] {
        let text =
            std::fs::read_to_string(dir.join(format!("{section}.jsonl"))).unwrap_or_default();
        records.extend(text.lines().map(|l| grade::from_line(l).unwrap()));
    }
    let verdicts = grade::verdict(&records, &grade::THRESHOLDS);
    let mut md =
        String::from("| score | value | threshold | cases | met |\n|---|---|---|---|---|\n");
    for v in &verdicts {
        let sign = if v.at_least { ">=" } else { "<=" };
        md.push_str(&format!(
            "| {} | {:.3} | {sign} {} | {} | {} |\n",
            v.name, v.value, v.threshold, v.n, v.met
        ));
    }
    let resolution: Vec<_> = records
        .iter()
        .filter_map(|r| match r {
            Record::Resolution(r) => Some(r.clone()),
            _ => None,
        })
        .collect();
    let s = grade::score_resolution(&resolution);
    md.push_str(&format!(
        "\nResolution: {} correct of {}, {} wrong merges, {} wrong splits, of which {} had \
         no judgement call (the right Node was not a candidate).\n",
        s.correct, s.total, s.wrong_merges, s.wrong_splits, s.wrong_splits_without_judgement
    ));
    println!("{md}");
    std::fs::write(dir.join("report.md"), md).unwrap();
}
