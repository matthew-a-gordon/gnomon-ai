//! A contradiction plan that went stale under the Scope's lock (#33, #32).
//!
//! The graph write repeats the lookup of each mention that resolved to a new
//! Node, under the Scope's lock. A mention that now matches a Node exactly
//! resolves to it, and the contradiction labels planned for the old
//! resolution no longer describe the write. A pass that may still go back
//! through the judgement plans again. The last pass has none left, so the
//! stage ends as a retryable failure with nothing written. The model is a
//! scripted client, so the suite needs no network and no key.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use gnomon::model::{AttemptBudget, ModelClient, ModelFuture, ModelReply, ModelRequest, Models};
use gnomon::pipeline::{AddEpisode, KindBrief, Ontology, Pipeline, StageReport, Timing};
use gnomon::{Scope, StageStatus, ValidTime};
use serde_json::json;
use support::erasure::{SCOPE, World, at};

/// Answers each call, and between the calls makes the Scope gain Nodes the
/// way concurrent Episodes do: one more candidate for "Acme" at the Edge call
/// and at each of the first two judgements, and a Node named exactly "Acme"
/// at the third. The write then goes back through the judgement three times,
/// which is every pass it allows, and its last pass finds the exact match.
struct Script {
    world: Arc<World>,
    edge_calls: AtomicBool,
    judgements: AtomicUsize,
    /// Whether the Scope still gains Nodes.
    racing: AtomicBool,
}

impl Script {
    async fn gain(&self, name: &str) {
        if self.racing.load(Ordering::SeqCst) {
            let e = self.world.episode(at(2024, 1, 1), None).await;
            self.world
                .node("company", e, ValidTime::UNKNOWN, json!({ "name": name }))
                .await;
        }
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
            let props = &request.schema["properties"];
            let text = if props.get("mentions").is_some() {
                json!({ "mentions": [
                    { "name": "Jo", "kind": "account" },
                    { "name": "Acme", "kind": "company" }
                ] })
            } else if props.get("edges").is_some() {
                if !self.edge_calls.swap(true, Ordering::SeqCst) {
                    self.gain("Acme Holdings").await;
                }
                json!({ "edges": [{
                    "source": 0, "target": 1, "kind": "owns",
                    "valid_from": { "value": "", "precision": "unknown" },
                    "valid_to": { "value": "", "precision": "unknown" }
                }] })
            } else if props.get("judgements").is_some() {
                match self.judgements.fetch_add(1, Ordering::SeqCst) {
                    0 => self.gain("Acme Partners").await,
                    1 => self.gain("Acme Group").await,
                    2 => self.gain("Acme").await,
                    _ => {}
                }
                json!({ "judgements": [] })
            } else if props.get("labels").is_some() {
                json!({ "labels": [] })
            } else if props.get("sentences").is_some() {
                json!({ "sentences": [{ "index": 0, "sentence": "Jo owns Acme" }] })
            } else {
                json!({ "nodes": [] })
            };
            Ok(ModelReply::new(text.to_string()))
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

fn fast() -> Timing {
    Timing {
        stage_deadline: Duration::from_secs(30),
        lease_margin: Duration::from_secs(30),
        poll_interval: Duration::from_millis(20),
        max_attempts: 5,
        conflict_reruns: 1,
        conflict_backoff: Duration::from_millis(10),
    }
}

fn request(w: &World) -> AddEpisode {
    let mut r = AddEpisode::new(Scope::new(SCOPE), "Jo owns Acme.", at(2024, 3, 1));
    r.tenant = Some(w.tenant);
    r
}

async fn count(w: &World, kind: &str) -> i64 {
    w.db.admin()
        .await
        .query_one("select count(*) from gnomon.node where kind = $1", &[&kind])
        .await
        .unwrap()
        .get(0)
}

#[tokio::test]
async fn a_resolution_that_changes_on_the_last_pass_fails_the_stage_for_a_retry_and_writes_nothing()
{
    let w = Arc::new(World::new().await);
    let script = Arc::new(Script {
        world: w.clone(),
        edge_calls: AtomicBool::new(false),
        judgements: AtomicUsize::new(0),
        racing: AtomicBool::new(true),
    });
    let pipeline = Pipeline::new(script.models(), ontology()).with_timing(fast());

    let first = pipeline
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    // Four companies: the three candidates and the exact match the race made.
    // The Episode wrote nothing, not even its new Jo.
    let StageReport::Failed(error) = &first.stages[0].report else {
        panic!("{:?}", first.stages)
    };
    assert_eq!(error.code, "graph.stale_plan");
    let records = w.stage_records_of(SCOPE, first.episode).await;
    assert_eq!(records[0].status, StageStatus::Retry);
    assert_eq!(count(&w, "company").await, 4);
    assert_eq!(count(&w, "account").await, 0);
    let edges: i64 =
        w.db.admin()
            .await
            .query_one("select count(*) from gnomon.edge", &[])
            .await
            .unwrap()
            .get(0);
    assert_eq!(edges, 0);

    // The Scope is quiet. A retry looks "Acme" up afresh and finds the Node.
    script.racing.store(false, Ordering::SeqCst);
    let mut again = request(&w);
    again.id = Some(first.episode);
    let second = pipeline.add_episode(&w.caller(), again).await.unwrap();

    assert!(second.is_complete(), "{:?}", second.stages);
    assert_eq!(count(&w, "company").await, 4, "no second Acme");
    assert_eq!(count(&w, "account").await, 1);
}

#[tokio::test]
async fn a_resolution_that_changes_before_the_last_pass_is_planned_again_and_the_stage_succeeds() {
    let w = Arc::new(World::new().await);
    // The count starts at 1, so the exact match appears at the second
    // judgement and the write finds it with a pass to spare.
    let script = Arc::new(Script {
        world: w.clone(),
        edge_calls: AtomicBool::new(false),
        judgements: AtomicUsize::new(1),
        racing: AtomicBool::new(true),
    });
    let pipeline = Pipeline::new(script.models(), ontology()).with_timing(fast());

    let result = pipeline
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    assert!(result.is_complete(), "{:?}", result.stages);
    assert_eq!(count(&w, "company").await, 3, "no second Acme");
    assert_eq!(count(&w, "account").await, 1);
    let target: uuid::Uuid =
        w.db.admin()
            .await
            .query_one("select target_id from gnomon.edge", &[])
            .await
            .unwrap()
            .get(0);
    let node = w
        .read(gnomon::NodeId(target), at(2024, 3, 1))
        .await
        .unwrap();
    assert_eq!(node.values["name"], "Acme");
}
