//! No residue across the Pipeline's tables (#46, ADR-0003, ADR-0011, ADR-0013,
//! ADR-0025). Random Episodes go through `add_episode` with a scripted chat
//! model and embedder, `maintain` writes the Sentences, embeddings, Node
//! Summaries and Community Summaries, and random Erasures follow. After each
//! Erasure, and after the `maintain` that rebuilds what it deleted, an
//! independent check reads every table of the schema from the catalog
//! (`support::erasure::assert_no_residue`), past RLS:
//!
//! - no stage record, usage row, Sentence, token row, embedding, Summary,
//!   Community or failure record names the erased Episode or holds a value
//!   only it stated;
//! - every Version has a Citation to an Episode that stated its name and its
//!   plan;
//! - no stage record or usage row holds text, only a short code and counts;
//! - the model and the embedder are never given the erased Episode's values
//!   after the Erasure, so what `maintain` rebuilds comes from the Episodes
//!   that remain.
//!
//! The suite runs on the same images as the Store's no-residue suite, because
//! it uses the same `TestDb` and `World`.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gnomon::embed::{EmbedError, EmbedFuture, Embedded, Embedder, InputKind};
use gnomon::model::{
    AttemptBudget, ModelClient, ModelFuture, ModelReply, ModelRequest, Models, ReplyUsage,
};
use gnomon::pipeline::{AddEpisode, KindBrief, Ontology, Pipeline, Timing};
use gnomon::{EpisodeId, Scope};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use serde_json::{Value, json};
use support::erasure::{Residue, SCOPE, World, assert_no_residue, at};
use tokio_postgres::types::Type;
use uuid::Uuid;

const DIM: usize = support::DEFAULT_DIMENSION as usize;
const ACCOUNTS: [&str; 4] = ["Ann", "Bob", "Cyd", "Dee"];
const COMPANIES: [&str; 3] = ["Alpha", "Beta", "Gamma"];

/// The value an Episode alone states, so no other row can hold it.
fn marker(n: usize) -> String {
    format!("zqmark{n:02}x")
}

/// An Episode of a case: an account owns a company and has a plan.
#[derive(Debug, Clone)]
struct Said {
    account: usize,
    company: usize,
    day: i8,
}

#[derive(Debug, Clone)]
struct Case {
    episodes: Vec<Said>,
    /// Indexes of the Episodes to erase, in order. A repeat is skipped.
    erasures: Vec<usize>,
    /// Whether `maintain` runs after every Erasure or only after the last.
    maintain_each: bool,
}

fn case() -> impl Strategy<Value = Case> {
    (
        prop::collection::vec(
            (0..ACCOUNTS.len(), 0..COMPANIES.len(), 1..28i8).prop_map(|(account, company, day)| {
                Said {
                    account,
                    company,
                    day,
                }
            }),
            3..8,
        ),
        prop::collection::vec(0..8usize, 1..5),
        any::<bool>(),
    )
        .prop_map(|(episodes, erasures, maintain_each)| Case {
            erasures: erasures.into_iter().map(|e| e % episodes.len()).collect(),
            episodes,
            maintain_each,
        })
}

fn usage(model: &str) -> Option<ReplyUsage> {
    Some(ReplyUsage {
        model: Some(model.to_owned()),
        input_tokens: 120,
        output_tokens: 30,
        cost_usd: Some(0.001),
    })
}

/// The text a request carries after its header, the header being the line
/// that names the data.
fn after<'a>(text: &'a str, header: &str) -> &'a str {
    text.split_once(header)
        .unwrap_or_else(|| panic!("no {header:?} in {text}"))
        .1
}

/// The Episode's content from a prompt: the line that is a JSON string.
fn content_of(text: &str) -> String {
    let line = text.lines().find(|l| l.starts_with('"')).unwrap();
    serde_json::from_str(line).unwrap()
}

/// What the scripted chat model gave and was given, in order.
#[derive(Default)]
struct Log {
    chat: Vec<String>,
    embedded: Vec<String>,
}

type Shared = Arc<Mutex<Log>>;

/// A chat model that reads an Episode written as `account|company|marker`
/// and answers every step of the Pipeline from it, and a Node Summary, a
/// Community Summary or a Sentence from what it is given.
struct Chat {
    log: Shared,
}

impl ModelClient for Chat {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        let text = request.messages[0].text.clone();
        self.log.lock().unwrap().chat.push(text.clone());
        let has = |p: &str| request.schema["properties"].get(p).is_some();
        let reply = if has("mentions") {
            let content = content_of(&text);
            let parts: Vec<&str> = content.split('|').collect();
            json!({ "mentions": [
                { "name": parts[0], "kind": "account" },
                { "name": parts[1], "kind": "company" },
            ] })
        } else if has("nodes") {
            let content = content_of(&text);
            let plan = content.split('|').nth(2).unwrap().to_owned();
            let nodes: Vec<Value> = serde_json::from_str(after(&text, "The Nodes:\n")).unwrap();
            json!({ "nodes": nodes.iter()
                .map(|n| json!({ "index": n["index"], "values": { "plan": plan } }))
                .collect::<Vec<_>>() })
        } else if has("edges") {
            let nodes: Vec<Value> = serde_json::from_str(after(&text, "The Nodes:\n")).unwrap();
            let of = |kind: &str| nodes.iter().position(|n| n["kind"] == kind).unwrap();
            json!({ "edges": [{
                "source": of("account"), "target": of("company"), "kind": "owns",
                "valid_from": { "value": "", "precision": "unknown" },
                "valid_to": { "value": "", "precision": "unknown" }
            }] })
        } else if has("judgements") {
            json!({ "judgements": [] })
        } else if has("labels") {
            // Every second Episode ends what it contradicts.
            let content = content_of(&text);
            let n: usize = content.split('|').nth(2).unwrap()[6..8].parse().unwrap();
            let pairs: Vec<Value> = serde_json::from_str(after(&text, "The pairs:\n")).unwrap();
            let label = if n % 2 == 1 {
                "contradicts_and_ended"
            } else {
                "unrelated"
            };
            json!({ "labels": (0..pairs.len())
                .map(|i| json!({ "pair": i, "label": label }))
                .collect::<Vec<_>>() })
        } else if has("sentences") {
            let data: Value =
                serde_json::from_str(text.split_once('\n').unwrap().1).expect("JSON input");
            json!({ "sentences": data.as_array().unwrap().iter().map(|v| json!({
                "index": v["index"],
                "sentence": format!("{} {} {}", v["source"].as_str().unwrap(),
                    v["edge_kind"].as_str().unwrap(), v["target"].as_str().unwrap())
            })).collect::<Vec<_>>() })
        } else {
            let data: Value =
                serde_json::from_str(text.split_once('\n').unwrap().1).expect("JSON input");
            if data.get("node").is_some() {
                json!({ "summary": format!("Profile {} {}", data["node"], data["sentences"]) })
            } else {
                json!({ "summary": format!("Group {} {}", data["summaries"], data["sentences"]) })
            }
        };
        let mut reply = ModelReply::new(reply.to_string());
        reply.usage = usage("scripted-chat");
        Box::pin(async move { Ok(reply) })
    }
}

/// An embedder that makes a vector from each text and reports usage.
struct Vectors {
    log: Shared,
}

impl Embedder for Vectors {
    fn max_batch(&self) -> usize {
        50
    }

    fn model_name(&self) -> String {
        "scripted-embedder".to_owned()
    }

    fn embed<'a>(&'a self, texts: &'a [String], _kind: InputKind) -> EmbedFuture<'a> {
        self.log.lock().unwrap().embedded.extend(texts.to_vec());
        Box::pin(async move {
            Ok::<_, EmbedError>(Embedded {
                vectors: texts
                    .iter()
                    .map(|t| {
                        let mut v = vec![0.0; DIM];
                        v[0] = 1.0;
                        v[1] = (t.len() % 17) as f32 / 17.0;
                        v[2] = t.bytes().map(u32::from).sum::<u32>() as f32 / 10_000.0;
                        v
                    })
                    .collect(),
                usage: usage("scripted-embedder"),
            })
        })
    }
}

fn pipeline(log: &Shared) -> Pipeline {
    let chat = Arc::new(Chat { log: log.clone() });
    let models = Models::new(chat.clone(), chat).with_budget(AttemptBudget {
        retries: 0,
        first_wait: Duration::ZERO,
        longest_wait: Duration::ZERO,
    });
    let ontology = Ontology {
        node_kinds: vec![
            KindBrief::new("account", "A customer's account"),
            KindBrief::new("company", "A registered company"),
        ],
        edge_kinds: vec![KindBrief::new("owns", "An account owns a company")],
    };
    Pipeline::new(models, ontology)
        .with_timing(Timing {
            stage_deadline: Duration::from_secs(20),
            lease_margin: Duration::from_secs(20),
            poll_interval: Duration::from_millis(20),
            max_attempts: 5,
            conflict_reruns: 3,
            conflict_backoff: Duration::from_millis(5),
        })
        .with_embedder(Arc::new(Vectors { log: log.clone() }))
}

async fn ids(w: &World, table: &str) -> Vec<Uuid> {
    w.db.admin()
        .await
        .query_typed(
            &format!("select id from gnomon.{table} where tenant_id = $1"),
            &[(&w.tenant.0, Type::UUID)],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

async fn count(w: &World, sql: &str) -> i64 {
    w.db.admin().await.query_one(sql, &[]).await.unwrap().get(0)
}

/// What the tests of a case saw in the tables, to show the case reached them.
#[derive(Default, Clone, Copy)]
struct Reached {
    erasures: usize,
    summaries: i64,
    community_summaries: i64,
    sentences: i64,
    embeddings: i64,
    usage_rows: i64,
    stage_records: i64,
}

/// Checks that hold at any time, whether or not an Erasure just ran.
async fn assert_invariants(w: &World) {
    let admin = w.db.admin().await;

    // Every Version has a Citation to an Episode that stated its name and its
    // plan: the Episode's content holds the value.
    for property in ["name", "plan"] {
        let uncited: Vec<String> = admin
            .query_typed(
                &format!(
                    "select v.id::text from gnomon.version v
                     where v.props ->> '{property}' is not null
                       and not exists (
                         select from gnomon.citation c
                         join gnomon.episode e
                           on e.tenant_id = c.tenant_id and e.id = c.episode_id
                         where c.tenant_id = v.tenant_id and c.version_id = v.id
                           and strpos(e.content, v.props ->> '{property}') > 0)"
                ),
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        assert!(
            uncited.is_empty(),
            "Versions with a {property} no Episode that cites them stated: {uncited:?}"
        );
    }
    // Every Version has some Citation at all, an Edge Version and a bare
    // one included.
    let bare = count(
        w,
        "select count(*) from gnomon.version v
         where not exists (select from gnomon.citation c
                           where c.tenant_id = v.tenant_id and c.version_id = v.id)",
    )
    .await;
    assert_eq!(bare, 0, "Versions with no Citation");

    // No stage record holds text. Its columns are a stage name, a status,
    // counts, times and an error code, and a usage row is a model name and
    // counts.
    let wide: i64 = admin
        .query_one(
            "select count(*) from gnomon.stage_record
             where stage !~ '^[a-z][a-z0-9_]{0,62}$'
                or coalesce(last_error_code, 'a') !~ '^[a-z][a-z0-9_.]{0,62}$'",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(wide, 0);
    let text_columns: Vec<String> = admin
        .query_typed(
            "select c.relname || '.' || a.attname
             from pg_attribute a
             join pg_class c on c.oid = a.attrelid
             join pg_namespace n on n.oid = c.relnamespace
             where n.nspname = 'gnomon' and c.relname in ('stage_record', 'stage_usage')
               and a.attnum > 0 and not a.attisdropped
               and a.atttypid in ('text'::regtype, 'varchar'::regtype, 'jsonb'::regtype,
                                  'json'::regtype)
             order by 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(
        text_columns,
        [
            "stage_record.last_error_code",
            "stage_record.scope",
            "stage_record.stage",
            "stage_usage.model",
            "stage_usage.scope",
            "stage_usage.stage"
        ],
        "a text column the shape checks of the stage tables do not cover"
    );
    let models: Vec<String> = admin
        .query_typed("select distinct model from gnomon.stage_usage", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert!(
        models
            .iter()
            .all(|m| m == "scripted-chat" || m == "scripted-embedder"),
        "{models:?}"
    );
}

/// One case: write, derive, erase, derive again, checking after each step.
async fn run(case: &Case) -> Reached {
    let w = World::new().await;
    let log: Shared = Arc::default();
    let pipeline = pipeline(&log);
    let scope = Scope::new(SCOPE);
    let now = at(2025, 1, 1);

    let mut episodes: Vec<EpisodeId> = Vec::new();
    for (i, said) in case.episodes.iter().enumerate() {
        let mut request = AddEpisode::new(
            scope.clone(),
            format!(
                "{}|{}|{}",
                ACCOUNTS[said.account],
                COMPANIES[said.company],
                marker(i)
            ),
            at(2024, 1, said.day),
        );
        request.tenant = Some(w.tenant);
        let result = pipeline.add_episode(&w.caller(), request).await.unwrap();
        assert!(result.is_complete(), "{:?}", result.stages);
        episodes.push(result.episode);
    }
    let first = pipeline
        .maintain(&w.caller(), w.tenant, &scope, now)
        .await
        .unwrap();
    assert!(first.failures.is_empty(), "{:?}", first.failures);
    assert_invariants(&w).await;

    let mut reached = Reached {
        summaries: count(&w, "select count(*) from gnomon.summary").await,
        community_summaries: count(&w, "select count(*) from gnomon.community").await,
        sentences: count(
            &w,
            "select count(*) from gnomon.search_text t
             join gnomon.version v on v.tenant_id = t.tenant_id and v.id = t.version_id
             where v.edge_id is not null",
        )
        .await,
        embeddings: count(&w, "select count(*) from gnomon.embedding").await,
        usage_rows: count(&w, "select count(*) from gnomon.stage_usage").await,
        stage_records: count(&w, "select count(*) from gnomon.stage_record").await,
        ..Reached::default()
    };

    let mut erased: Vec<usize> = Vec::new();
    for (step, &e) in case.erasures.iter().enumerate() {
        if erased.contains(&e) {
            continue;
        }
        let before = [
            ids(&w, "episode").await,
            ids(&w, "node").await,
            ids(&w, "edge").await,
            ids(&w, "version").await,
        ];
        let done = w.erase(episodes[e]).await;
        erased.push(e);
        reached.erasures += 1;
        let after = [
            ids(&w, "episode").await,
            ids(&w, "node").await,
            ids(&w, "edge").await,
            ids(&w, "version").await,
        ];
        let gone: Vec<Vec<Uuid>> = before
            .iter()
            .zip(&after)
            .map(|(b, a)| b.iter().filter(|id| !a.contains(id)).copied().collect())
            .collect();
        let recomputed_of: Vec<Uuid> = done
            .recomputed_nodes
            .iter()
            .map(|n| n.0)
            .chain(done.recomputed_edges.iter().map(|k| k.0))
            .collect();
        let recomputed: Vec<Uuid> =
            w.db.admin()
                .await
                .query_typed(
                    "select id from gnomon.version
                 where tenant_id = $1 and versioned_id = any($2) and id = any($3)",
                    &[
                        (&w.tenant.0, Type::UUID),
                        (&recomputed_of, Type::UUID_ARRAY),
                        (&before[3], Type::UUID_ARRAY),
                    ],
                )
                .await
                .unwrap()
                .iter()
                .map(|r| r.get(0))
                .collect();
        let markers: Vec<String> = erased.iter().map(|&i| marker(i)).collect();
        let marker_refs: Vec<&str> = markers.iter().map(String::as_str).collect();
        let residue = Residue {
            episodes: &gone[0],
            nodes: &gone[1],
            edges: &gone[2],
            versions: &gone[3],
            recomputed: &recomputed,
            markers: &marker_refs,
        };
        assert_no_residue(&w.db.admin().await, &residue).await;
        assert_invariants(&w).await;

        // What maintain rebuilds comes from the Episodes that remain: from
        // here on neither model is given an erased value.
        let calls = {
            let log = log.lock().unwrap();
            (log.chat.len(), log.embedded.len())
        };
        if case.maintain_each || step + 1 == case.erasures.len() {
            let report = pipeline
                .maintain(&w.caller(), w.tenant, &scope, now)
                .await
                .unwrap();
            assert!(report.failures.is_empty(), "{:?}", report.failures);
            // A recomputed Version may have its Sentence and embedding
            // written again now, from the Episodes that remain.
            let rebuilt = Residue {
                recomputed: &[],
                ..residue
            };
            assert_no_residue(&w.db.admin().await, &rebuilt).await;
            assert_invariants(&w).await;
            {
                let log = log.lock().unwrap();
                for given in log.chat[calls.0..].iter().chain(&log.embedded[calls.1..]) {
                    for m in &marker_refs {
                        assert!(
                            !given.contains(m),
                            "maintain gave a model the erased value {m}: {given}"
                        );
                    }
                }
            }
            // A second run finds nothing to do.
            let again = pipeline
                .maintain(&w.caller(), w.tenant, &scope, now)
                .await
                .unwrap();
            assert!(again.is_empty(), "{again:?}");
        }
    }
    reached
}

#[test]
fn after_random_episodes_and_erasures_no_table_the_pipeline_wrote_holds_what_was_erased() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let mut runner = TestRunner::new(Config {
        cases: 12,
        max_shrink_iters: 6,
        failure_persistence: None,
        ..Config::default()
    });
    let total = std::cell::Cell::new(Reached::default());
    let result = runner.run(&case(), |case| {
        let r = rt
            .block_on(async { tokio::time::timeout(Duration::from_secs(120), run(&case)).await })
            .unwrap_or_else(|_| panic!("timed out: {case:?}"));
        let mut t = total.get();
        t.erasures += r.erasures;
        t.summaries += r.summaries;
        t.community_summaries += r.community_summaries;
        t.sentences += r.sentences;
        t.embeddings += r.embeddings;
        t.usage_rows += r.usage_rows;
        t.stage_records += r.stage_records;
        total.set(t);
        Ok(())
    });
    result.unwrap();
    let t = total.get();
    println!(
        "{} Erasures; before them {} Summaries, {} Communities, {} Sentences, {} embeddings, \
         {} usage rows and {} stage records were checked",
        t.erasures,
        t.summaries,
        t.community_summaries,
        t.sentences,
        t.embeddings,
        t.usage_rows,
        t.stage_records
    );
    // The cases reached every table the Erasures are checked against.
    assert!(t.erasures > 0);
    assert!(t.summaries > 0, "no case wrote a Node Summary");
    assert!(t.community_summaries > 0, "no case wrote a Community");
    assert!(t.sentences > 0, "no case wrote a Sentence");
    assert!(t.embeddings > 0, "no case wrote an embedding");
    assert!(t.usage_rows > 0, "no case wrote a usage row");
    assert!(t.stage_records > 0, "no case wrote a stage record");
}
