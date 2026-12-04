//! The Pipeline's `maintain` (#39, ADR-0025): one idempotent call per Scope
//! that writes the Sentences, embeddings, Node Summaries, Communities and
//! Community Summaries that are missing or stale, in that order, ignoring the
//! minimum number of changes. The chat model and the embedder are scripted,
//! so the suite needs no network and no key.

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gnomon::embed::{EmbedError, EmbedFuture, Embedded, Embedder, InputKind};
use gnomon::model::{
    AttemptBudget, ModelClient, ModelError, ModelFuture, ModelReply, ModelRequest, Models,
};
use gnomon::pipeline::{CommunityOutcome, MaintainReport, Pipeline, SummaryOutcome};
use gnomon::{AsOf, EpisodeId, Gap, GapKey, NewEdge, NodeId, Patch, Scope, ValidTime};
use serde_json::{Value, json};
use support::erasure::{SCOPE, World, at, values};

const DIM: usize = support::DEFAULT_DIMENSION as usize;

type Events = Arc<Mutex<Vec<&'static str>>>;

/// A chat model that writes a Sentence, a Node Summary or a Community
/// Summary from what it is given, refuses what mentions `REFUSE`, and logs
/// each call in the order it was made.
struct Chat {
    events: Events,
    inputs: Mutex<Vec<String>>,
}

impl ModelClient for Chat {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        let text = request.messages[0].text.clone();
        self.inputs.lock().unwrap().push(text.clone());
        let events = self.events.clone();
        let sentences = request.schema["properties"].get("sentences").is_some();
        Box::pin(async move {
            if text.contains("REFUSE") {
                return Err(ModelError::Refused {
                    reason: "no".into(),
                });
            }
            let data: Value =
                serde_json::from_str(text.split_once('\n').unwrap().1).expect("JSON input");
            let reply = if sentences {
                events.lock().unwrap().push("sentence");
                let sentences: Vec<Value> = data
                    .as_array()
                    .unwrap()
                    .iter()
                    .map(|v| {
                        json!({
                            "index": v["index"],
                            "sentence": format!("{} {} {}", v["source"].as_str().unwrap(),
                                v["edge_kind"].as_str().unwrap(), v["target"].as_str().unwrap())
                        })
                    })
                    .collect();
                json!({ "sentences": sentences })
            } else if data.get("node").is_some() {
                events.lock().unwrap().push("summary");
                json!({ "summary": format!("Profile {} {}", data["node"], data["sentences"]) })
            } else {
                events.lock().unwrap().push("community");
                json!({ "summary": format!("Group {} {}", data["summaries"], data["sentences"]) })
            };
            Ok(ModelReply::new(reply.to_string()))
        })
    }
}

/// An embedder that gives each text a vector made from it, logs each call,
/// and answers status 400 to a call with a text that mentions `REJECT`.
struct Vectors {
    events: Events,
    calls: Mutex<Vec<Vec<String>>>,
    max_batch: usize,
}

impl Embedder for Vectors {
    fn max_batch(&self) -> usize {
        self.max_batch
    }

    fn model_name(&self) -> String {
        "scripted-embedder".to_owned()
    }

    fn embed<'a>(&'a self, texts: &'a [String], _kind: InputKind) -> EmbedFuture<'a> {
        self.events.lock().unwrap().push("embed");
        self.calls.lock().unwrap().push(texts.to_vec());
        Box::pin(async move {
            if texts.iter().any(|t| t.contains("REJECT")) {
                return Err(EmbedError::Status {
                    status: 400,
                    code: None,
                });
            }
            Ok(Embedded {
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
                usage: None,
            })
        })
    }
}

struct Rig {
    events: Events,
    chat: Arc<Chat>,
    embedder: Arc<Vectors>,
}

impl Rig {
    fn new() -> Rig {
        let events: Events = Arc::default();
        Rig {
            chat: Arc::new(Chat {
                events: events.clone(),
                inputs: Mutex::default(),
            }),
            embedder: Arc::new(Vectors {
                events: events.clone(),
                calls: Mutex::default(),
                max_batch: 50,
            }),
            events,
        }
    }

    fn pipeline(&self) -> Pipeline {
        let models = Models::new(self.chat.clone(), self.chat.clone()).with_budget(AttemptBudget {
            retries: 0,
            first_wait: Duration::ZERO,
            longest_wait: Duration::ZERO,
        });
        Pipeline::new(models, gnomon::pipeline::Ontology::default())
            .with_embedder(self.embedder.clone())
    }

    fn events(&self) -> Vec<&'static str> {
        self.events.lock().unwrap().clone()
    }

    fn model_calls(&self) -> usize {
        self.chat.inputs.lock().unwrap().len()
    }

    fn embedder_calls(&self) -> usize {
        self.embedder.calls.lock().unwrap().len()
    }

    fn embedded_texts(&self) -> Vec<String> {
        self.embedder
            .calls
            .lock()
            .unwrap()
            .iter()
            .flatten()
            .cloned()
            .collect()
    }
}

fn now() -> jiff::Timestamp {
    at(2025, 1, 1)
}

async fn maintain(p: &Pipeline, w: &World) -> MaintainReport {
    p.maintain(&w.caller(), w.tenant, &Scope::new(SCOPE), now())
        .await
        .unwrap()
}

async fn gaps(w: &World) -> Vec<Gap> {
    let mut out = Vec::new();
    let mut after = None;
    loop {
        let page = w
            .caller()
            .list_gaps(w.tenant, &Scope::new(SCOPE), after.as_ref(), 500)
            .await
            .unwrap();
        out.extend(page.gaps);
        match page.next {
            Some(next) => after = Some(next),
            None => return out,
        }
    }
}

async fn account(w: &World, ep: EpisodeId, name: &str) -> NodeId {
    w.node(
        "account",
        ep,
        ValidTime::UNKNOWN,
        json!({ "name": name, "plan": "pro" }),
    )
    .await
}

/// A `same_as` Edge of the Scope with no Sentence, written straight to the
/// Store as a consumer would.
async fn link(w: &World, a: NodeId, b: NodeId, ep: EpisodeId) {
    w.caller()
        .create_edge(
            &NewEdge {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: "same_as".into(),
                source: a,
                target: b,
            },
            &Patch::new(ep, ValidTime::UNKNOWN, values(json!({}))),
        )
        .await
        .unwrap();
}

/// Three accounts that every pair of Edges joins, with nothing derived.
async fn triangle(w: &World, ep: EpisodeId, names: [&str; 3]) -> Vec<NodeId> {
    let mut nodes = Vec::new();
    for name in names {
        nodes.push(account(w, ep, name).await);
    }
    link(w, nodes[0], nodes[1], ep).await;
    link(w, nodes[1], nodes[2], ep).await;
    link(w, nodes[0], nodes[2], ep).await;
    nodes
}

async fn count(w: &World, sql: &str) -> i64 {
    w.db.admin().await.query_one(sql, &[]).await.unwrap().get(0)
}

fn position(events: &[&str], what: &str, last: bool) -> usize {
    let found = if last {
        events.iter().rposition(|e| *e == what)
    } else {
        events.iter().position(|e| *e == what)
    };
    found.unwrap_or_else(|| panic!("no {what} in {events:?}"))
}

#[tokio::test]
async fn it_repairs_every_gap_in_order_and_a_second_run_changes_nothing() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let nodes = triangle(&w, ep, ["Ann", "Bob", "Cy"]).await;
    let rig = Rig::new();
    let p = rig.pipeline();
    // Written straight to the Store: no Sentence, no embedding, no Summary.
    assert!(gaps(&w).await.len() > 6);

    let report = maintain(&p, &w).await;

    assert_eq!(report.sentences.len(), 3);
    assert!(report.failures.is_empty(), "{:?}", report.failures);
    assert!(report.failed_permanently.is_empty());
    for n in &nodes {
        assert!(matches!(
            report.summaries.outcome(*n),
            Some(SummaryOutcome::Written(_))
        ));
    }
    assert!(matches!(
        report.communities.outcome_of(nodes[0]),
        Some(CommunityOutcome::Written(_))
    ));
    assert_eq!(gaps(&w).await, vec![], "nothing is left to repair");
    assert_eq!(
        w.caller()
            .read_scope_communities(w.tenant, &Scope::new(SCOPE))
            .await
            .unwrap()
            .len(),
        1
    );
    assert!(
        report
            .usage
            .iter()
            .any(|u| u.model == "scripted-embedder" && u.calls > 0),
        "{:?}",
        report.usage
    );

    // The order: Sentences, embeddings, Node Summaries, the Community, then
    // the embeddings of what those wrote.
    let events = rig.events();
    let embed_first = position(&events, "embed", false);
    assert!(
        position(&events, "sentence", true) < embed_first,
        "{events:?}"
    );
    assert!(
        embed_first < position(&events, "summary", false),
        "{events:?}"
    );
    assert!(position(&events, "summary", true) < position(&events, "community", false));
    assert!(position(&events, "community", true) < position(&events, "embed", true));

    // The Summary of a Node and the Community carry their own embeddings.
    assert_eq!(
        count(
            &w,
            "select count(*) from gnomon.search_text where q is null and text_hash is not null"
        )
        .await,
        0
    );

    // A second run, with no write between, changes nothing and calls nothing.
    let (model, embed) = (rig.model_calls(), rig.embedder_calls());
    let again = maintain(&p, &w).await;
    assert!(again.is_empty(), "{again:?}");
    assert_eq!((rig.model_calls(), rig.embedder_calls()), (model, embed));
}

#[tokio::test]
async fn it_ignores_the_minimum_number_of_changes() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let nodes = triangle(&w, ep, ["Ann", "Bob", "Cy"]).await;
    let rig = Rig::new();
    let p = rig
        .pipeline()
        .with_summary_min_changes(100)
        .with_community_min_changes(100);
    maintain(&p, &w).await;
    let community_before = w
        .caller()
        .read_scope_communities(w.tenant, &Scope::new(SCOPE))
        .await
        .unwrap();

    // One change to a member: its name is stated again, which is one change
    // to the Node Version.
    let ep2 = w.episode(at(2024, 2, 1), None).await;
    w.write(
        nodes[0],
        ep2,
        ValidTime::UNKNOWN,
        json!({ "name": "Ann", "plan": "free" }),
    )
    .await;

    // The refresh of a deployment that raised the minimum waits for it.
    let deferred = p
        .refresh_summaries(
            &w.caller(),
            w.tenant,
            &Scope::new(SCOPE),
            &[nodes[0]],
            now(),
        )
        .await
        .unwrap();
    assert!(matches!(
        deferred.outcome(nodes[0]),
        Some(SummaryOutcome::Deferred { .. })
    ));

    let report = maintain(&p, &w).await;

    assert!(matches!(
        report.summaries.outcome(nodes[0]),
        Some(SummaryOutcome::Written(_))
    ));
    assert_eq!(
        report.summaries.outcome(nodes[1]),
        Some(&SummaryOutcome::Fresh)
    );
    // The Community follows its member's new Summary, though one change is
    // below the minimum.
    assert!(
        matches!(
            report.communities.outcome_of(nodes[0]),
            Some(CommunityOutcome::Written(_))
        ),
        "{:?}",
        report.communities
    );
    let after = w
        .caller()
        .read_scope_communities(w.tenant, &Scope::new(SCOPE))
        .await
        .unwrap();
    assert_eq!(after.len(), 1);
    assert_ne!(after[0].id, community_before[0].id);
    assert_eq!(after[0].lasting_id, community_before[0].lasting_id);
    assert!(after[0].content.contains("free") || after[0].content != community_before[0].content);
    assert!(again_is_quiet(&p, &w).await);
}

async fn again_is_quiet(p: &Pipeline, w: &World) -> bool {
    maintain(p, w).await.is_empty()
}

#[tokio::test]
async fn it_clears_a_backlog_larger_than_one_run_of_a_stage_writes() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let hub = account(&w, ep, "Hub").await;
    // More Edge Versions than the Sentence stage writes in one call (200).
    for i in 0..230 {
        let other = account(&w, ep, &format!("Leaf{i}")).await;
        link(&w, hub, other, ep).await;
    }
    let rig = Rig::new();
    let p = rig.pipeline();

    let report = maintain(&p, &w).await;

    assert_eq!(report.sentences.len(), 230);
    assert_eq!(count(&w, "select count(*) from gnomon.sentence").await, 230);
    assert!(
        gaps(&w)
            .await
            .iter()
            .all(|g| !matches!(g, Gap::Sentence { .. } | Gap::Embedding { .. })),
    );
}

#[tokio::test]
async fn after_an_erasure_it_rebuilds_only_from_the_remaining_episodes() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let secret = w.episode(at(2024, 1, 2), None).await;
    let nodes = triangle(&w, ep, ["Ann", "Bob", "Cy"]).await;
    // A fourth member, stated only by the Episode that is erased.
    let spy = account(&w, secret, "Quasimodo").await;
    link(&w, spy, nodes[0], secret).await;
    link(&w, spy, nodes[1], secret).await;
    let rig = Rig::new();
    let p = rig.pipeline();
    maintain(&p, &w).await;
    assert!(
        count(
            &w,
            "select count(*) from gnomon.summary where content like '%Quasimodo%'"
        )
        .await
            + count(
                &w,
                "select count(*) from gnomon.sentence where sentence like '%Quasimodo%'"
            )
            .await
            > 0,
        "the secret is in what was derived"
    );

    w.erase(secret).await;
    let calls_before = rig.model_calls();
    let texts_before = rig.embedded_texts().len();
    let report = maintain(&p, &w).await;
    assert!(!report.is_empty());

    // No text derived from the Store holds the erased value, and no model
    // call after the Erasure was given it.
    for sql in [
        "select count(*) from gnomon.summary where content like '%Quasimodo%'",
        "select count(*) from gnomon.community where content like '%Quasimodo%'",
        "select count(*) from gnomon.sentence where sentence like '%Quasimodo%'",
    ] {
        assert_eq!(count(&w, sql).await, 0, "{sql}");
    }
    let inputs = rig.chat.inputs.lock().unwrap().clone();
    assert!(
        inputs[calls_before..]
            .iter()
            .all(|i| !i.contains("Quasimodo"))
    );
    assert!(
        rig.embedded_texts()
            .iter()
            .skip(texts_before)
            .all(|t| !t.contains("Quasimodo")),
        "the erased name was embedded again"
    );
    assert!(gaps(&w).await.is_empty());
    // The rebuilt Community holds the three that remain.
    let communities = w
        .caller()
        .read_scope_communities(w.tenant, &Scope::new(SCOPE))
        .await
        .unwrap();
    assert_eq!(communities.len(), 1);
    assert!(!communities[0].members.contains(&spy));
}

#[tokio::test]
async fn a_gap_a_model_refuses_is_recorded_and_skipped_until_it_is_reset() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let fine = account(&w, ep, "Fine").await;
    let other = account(&w, ep, "Other").await;
    let bad = account(&w, ep, "REFUSE").await;
    link(&w, fine, other, ep).await;
    link(&w, fine, bad, ep).await;
    let rig = Rig::new();
    let p = rig.pipeline();

    let report = maintain(&p, &w).await;

    // The batch was refused as a whole and then Version by Version. Only the
    // Version about REFUSE has no Sentence, and a record says why.
    assert_eq!(report.sentences.len(), 1);
    let refused: Vec<&GapKey> = report
        .failed_permanently
        .iter()
        .filter(|(k, _)| matches!(k, GapKey::Sentence(_)))
        .map(|(k, _)| k)
        .collect();
    assert_eq!(refused.len(), 1, "{:?}", report.failed_permanently);
    assert!(
        report
            .failed_permanently
            .iter()
            .all(|(_, code)| code == "model.refused")
    );
    let records = w
        .caller()
        .read_gap_failures(w.tenant, &Scope::new(SCOPE))
        .await
        .unwrap();
    assert!(records.iter().any(|r| &r.key == refused[0]));
    assert!(records.iter().all(|r| r.error_code == "model.refused"));

    // The Node whose Summary the model refuses is recorded too, and the next
    // run calls the model for none of them.
    let calls = rig.model_calls();
    let second = maintain(&p, &w).await;
    assert_eq!(rig.model_calls(), calls, "a refusal is not paid for again");
    assert!(second.failed_permanently.is_empty());
    assert!(second.sentences.is_empty());

    // Reset, and the gap is tried again.
    let n = w
        .caller()
        .reset_gap_failures(w.tenant, &Scope::new(SCOPE), None)
        .await
        .unwrap();
    assert_eq!(n as usize, records.len());
    let third = maintain(&p, &w).await;
    assert!(rig.model_calls() > calls);
    assert_eq!(third.failed_permanently.len(), records.len());
}

#[tokio::test]
async fn a_text_the_embedder_rejects_is_recorded_and_the_rest_are_embedded() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    account(&w, ep, "Fine").await;
    account(&w, ep, "REJECT me").await;
    account(&w, ep, "Also fine").await;
    let rig = Rig::new();
    let p = rig.pipeline();

    let report = maintain(&p, &w).await;

    let hash = support::vectors::text_hash(&w, "REJECT me").await;
    assert!(
        report
            .failed_permanently
            .contains(&(GapKey::Embedding(hash.clone()), "embedder.rejected".into())),
        "{:?}",
        report.failed_permanently
    );
    assert!(report.failures.is_empty());
    let left = gaps(&w).await;
    assert!(
        left.iter().all(|g| !matches!(g, Gap::Embedding { .. })),
        "{left:?}"
    );
    let calls = rig.embedder_calls();
    maintain(&p, &w).await;
    assert_eq!(
        rig.embedder_calls(),
        calls,
        "the rejected text is not sent again"
    );
}

#[tokio::test]
async fn a_failure_that_may_pass_ends_its_step_and_leaves_the_gaps_for_the_next_run() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    account(&w, ep, "Fine").await;
    let rig = Rig::new();
    let broken = Arc::new(Mutex::new(true));
    struct Flaky(Arc<Vectors>, Arc<Mutex<bool>>);
    impl Embedder for Flaky {
        fn max_batch(&self) -> usize {
            self.0.max_batch()
        }
        fn model_name(&self) -> String {
            self.0.model_name()
        }
        fn embed<'a>(&'a self, texts: &'a [String], kind: InputKind) -> EmbedFuture<'a> {
            if *self.1.lock().unwrap() {
                return Box::pin(async {
                    Err(EmbedError::Status {
                        status: 503,
                        code: None,
                    })
                });
            }
            self.0.embed(texts, kind)
        }
    }
    let p = rig
        .pipeline()
        .with_embedder(Arc::new(Flaky(rig.embedder.clone(), broken.clone())))
        .with_embed_budget(AttemptBudget {
            retries: 0,
            first_wait: Duration::ZERO,
            longest_wait: Duration::ZERO,
        });

    let report = maintain(&p, &w).await;

    assert!(!report.failures.is_empty());
    assert_eq!(report.failures[0].error.code, "embedder.status");
    assert!(report.failed_permanently.is_empty());
    assert!(
        w.caller()
            .read_gap_failures(w.tenant, &Scope::new(SCOPE))
            .await
            .unwrap()
            .is_empty()
    );

    *broken.lock().unwrap() = false;
    maintain(&p, &w).await;
    assert!(gaps(&w).await.is_empty());
}

#[tokio::test]
async fn a_back_fill_embeds_the_texts_a_new_embedding_column_lacks() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    triangle(&w, ep, ["Ann", "Bob", "Cy"]).await;
    let rig = Rig::new();
    let p = rig.pipeline();
    maintain(&p, &w).await;
    let embedded = rig.embedded_texts().len();
    assert!(embedded > 0);

    // What a change of embedding model leaves: no vector, and no bits.
    let admin = w.db.admin().await;
    admin
        .batch_execute(
            "begin;
             set local session_replication_role = replica;
             update gnomon.search_text set q = null;
             update gnomon.node_name set q = null;
             delete from gnomon.embedding;
             commit;",
        )
        .await
        .unwrap();
    assert!(
        gaps(&w)
            .await
            .iter()
            .any(|g| matches!(g, Gap::Embedding { .. }))
    );

    let report = maintain(&p, &w).await;

    assert_eq!(report.embeddings.len(), embedded);
    assert!(gaps(&w).await.is_empty());
    assert!(report.sentences.is_empty());
}

#[tokio::test]
async fn it_repairs_a_version_a_consumer_wrote_straight_to_the_store() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let node = w
        .node(
            "account",
            ep,
            ValidTime::UNKNOWN,
            json!({ "name": "Zelda", "plan": "pro" }),
        )
        .await;
    let rig = Rig::new();
    let p = rig.pipeline();

    maintain(&p, &w).await;

    let hit = w
        .caller()
        .read_summaries(w.tenant, node, AsOf::current(now()))
        .await
        .unwrap();
    assert_eq!(hit.len(), 1);
    assert!(hit[0].content.contains("Zelda"));
    assert!(gaps(&w).await.is_empty());
}
