//! The Pipeline's Node Summaries (#37, ADR-0014, ADR-0015): a Summary is
//! written from a Node's Versions and the Sentences of its Edges, belongs to
//! one Scope, closes its predecessor when regenerated, and is found by no
//! Search at a valid-at before the one it was written for. The model is a
//! scripted client, so the suite needs no network and no key.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gnomon::model::{
    AttemptBudget, ModelClient, ModelError, ModelFuture, ModelReply, ModelRequest, Models,
};
use gnomon::pipeline::{Ontology, Pipeline, SummaryOutcome};
use gnomon::{
    AsOf, DerivedCitation, EpisodeId, NodeId, Scope, SearchHit, SearchRequest, Summary, ValidTime,
};
use serde_json::{Value, json};
use support::erasure::{ALL_SCOPES, SCOPE, World, at};

const BILLING: &str = "billing";

/// A model that writes a Summary naming the values and sentences it was
/// given, and keeps every request.
struct Script {
    requests: Mutex<Vec<ModelRequest>>,
    fail: bool,
}

impl Script {
    fn new() -> Arc<Self> {
        Arc::new(Script {
            requests: Mutex::default(),
            fail: false,
        })
    }

    fn failing() -> Arc<Self> {
        Arc::new(Script {
            requests: Mutex::default(),
            fail: true,
        })
    }

    fn models(self: &Arc<Self>) -> Models {
        Models::new(self.clone(), self.clone()).with_budget(AttemptBudget {
            retries: 0,
            first_wait: Duration::ZERO,
            longest_wait: Duration::ZERO,
        })
    }

    /// What each request sent the model, as JSON.
    fn inputs(&self) -> Vec<Value> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|r| serde_json::from_str(r.messages[0].text.split_once('\n').unwrap().1).unwrap())
            .collect()
    }

    /// The requests about Nodes of `account`, which the gap listing leaves
    /// the company Nodes out of by their Kind alone.
    fn calls(&self) -> usize {
        self.inputs()
            .iter()
            .filter(|i| i["node"]["kind"] == "account")
            .count()
    }

    /// The last request whose input satisfies `pick`.
    fn last_where(&self, pick: impl Fn(&Value) -> bool) -> Value {
        self.inputs().into_iter().rfind(pick).expect("a request")
    }

    /// What the last request about an `account` Node sent the model.
    fn last_input(&self) -> Value {
        self.inputs()
            .into_iter()
            .rfind(|i| i["node"]["kind"] == "account")
            .expect("a request")
    }
}

impl ModelClient for Script {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        self.requests.lock().unwrap().push(request.clone());
        let fail = self.fail;
        let text = request.messages[0].text.clone();
        Box::pin(async move {
            if fail {
                return Err(ModelError::Network {
                    reason: "dropped".into(),
                });
            }
            let data: Value =
                serde_json::from_str(text.split_once('\n').unwrap().1).expect("JSON input");
            let summary = format!("Zyzzyva profile {} {}", data["node"], data["sentences"]);
            Ok(ModelReply::new(json!({ "summary": summary }).to_string()))
        })
    }
}

fn pipeline(model: &Arc<Script>) -> Pipeline {
    Pipeline::new(model.models(), Ontology::default())
}

fn now() -> jiff::Timestamp {
    at(2025, 1, 1)
}

/// A Node of `account` in the worker's Scope, an Edge `owns` to a company
/// with a Sentence, and the Episodes that stated them.
struct Fixture {
    node: NodeId,
    node_episode: EpisodeId,
    edge_episode: EpisodeId,
}

async fn fixture(w: &World) -> Fixture {
    let node_episode = w.episode(at(2024, 1, 1), None).await;
    let edge_episode = w.episode(at(2024, 1, 2), None).await;
    let node = w
        .node(
            "account",
            node_episode,
            ValidTime::UNKNOWN,
            json!({ "name": "Jo", "plan": "pro" }),
        )
        .await;
    let acme = w
        .node(
            "company",
            edge_episode,
            ValidTime::UNKNOWN,
            json!({ "name": "Acme" }),
        )
        .await;
    let edge = w
        .edge(
            node,
            acme,
            edge_episode,
            ValidTime::UNKNOWN,
            json!({ "share": 5 }),
        )
        .await;
    let version = w.current_edge_version(edge, now()).await;
    w.store_sentence(version, "Jo owns 5 percent of Acme").await;
    Fixture {
        node,
        node_episode,
        edge_episode,
    }
}

async fn refresh(
    p: &Pipeline,
    w: &World,
    scope: &str,
    node: NodeId,
) -> gnomon::pipeline::SummaryRefresh {
    p.refresh_summaries(
        &w.seeing(ALL_SCOPES),
        w.tenant,
        &Scope::new(scope),
        &[node],
        now(),
    )
    .await
    .unwrap()
}

async fn summaries(w: &World, node: NodeId, as_of: AsOf) -> Vec<Summary> {
    w.seeing(ALL_SCOPES)
        .read_summaries(w.tenant, node, as_of)
        .await
        .unwrap()
}

fn episodes(s: &Summary) -> Vec<EpisodeId> {
    let mut ids: Vec<EpisodeId> = s.citations.iter().map(|c| c.episode).collect();
    ids.dedup();
    ids
}

#[tokio::test]
async fn a_summary_is_written_from_the_versions_and_edge_sentences_and_cites_their_episodes() {
    let w = World::new().await;
    let f = fixture(&w).await;
    let model = Script::new();
    let p = pipeline(&model);

    let r = refresh(&p, &w, SCOPE, f.node).await;

    let Some(SummaryOutcome::Written(id)) = r.outcome(f.node) else {
        panic!("{r:?}")
    };
    let input = model.last_input();
    assert_eq!(input["node"]["kind"], "account");
    assert_eq!(input["node"]["values"]["plan"], "pro");
    assert_eq!(input["sentences"], json!(["Jo owns 5 percent of Acme"]));
    let held = summaries(&w, f.node, AsOf::current(now())).await;
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].id, *id);
    assert!(held[0].content.starts_with("Zyzzyva profile"));
    assert_eq!(held[0].as_of_valid, now());
    assert_eq!(held[0].scope, Scope::new(SCOPE));
    // The union of the Citations of the Node's Version and the Edge's.
    let mut want = vec![f.node_episode, f.edge_episode];
    want.sort_by_key(|e| e.0);
    assert_eq!(episodes(&held[0]), want);
    assert!(
        held[0].citations.contains(&DerivedCitation {
            episode: f.node_episode,
            property: Some("plan".into()),
            place: None
        }),
        "{:?}",
        held[0].citations
    );
    // The model's calls are counted.
    // One call for the account, one for the company the gap listing names.
    assert_eq!(r.usage.iter().map(|u| u.calls).sum::<i32>(), 2);
}

#[tokio::test]
async fn a_node_cited_from_two_scopes_has_one_summary_per_scope_built_from_that_scope_alone() {
    let w = World::new().await;
    let f = fixture(&w).await;
    let b = w.episode_in(BILLING, at(2024, 1, 3), "billing's").await;
    let globex = w
        .node_in(BILLING, "company", b, json!({ "name": "Globex" }))
        .await;
    let edge = w
        .edge_in(BILLING, f.node, globex, b, json!({ "share": 9 }))
        .await;
    let version = w
        .seeing(ALL_SCOPES)
        .read_edge(w.tenant, edge, AsOf::current(now()))
        .await
        .unwrap()
        .unwrap()
        .id;
    w.store_sentence_in(BILLING, version.0, "Jo owns 9 percent of Globex")
        .await;
    let model = Script::new();
    let p = pipeline(&model);

    let support = refresh(&p, &w, SCOPE, f.node).await;
    let support_input = model.last_where(|i| i["node"]["kind"] == "account");
    let billing = refresh(&p, &w, BILLING, f.node).await;
    // The Node's Versions are in the support Scope, so billing reads none.
    let billing_input = model.last_where(|i| i["node"]["kind"].is_null());

    assert!(matches!(
        support.outcome(f.node),
        Some(SummaryOutcome::Written(_))
    ));
    assert!(matches!(
        billing.outcome(f.node),
        Some(SummaryOutcome::Written(_))
    ));
    // The support Summary reads no billing sentence, and the billing Summary
    // reads no support value or sentence.
    assert_eq!(
        support_input["sentences"],
        json!(["Jo owns 5 percent of Acme"])
    );
    assert_eq!(
        billing_input["sentences"],
        json!(["Jo owns 9 percent of Globex"])
    );
    assert_eq!(billing_input["node"]["values"], json!({}));
    let both = summaries(&w, f.node, AsOf::current(now())).await;
    let seen: Vec<&str> = both.iter().map(|s| s.scope.as_str()).collect();
    assert_eq!(seen, vec![BILLING, SCOPE]);
    for s in &both {
        assert!(!s.citations.is_empty());
        let scope = if s.scope.as_str() == SCOPE {
            vec![f.node_episode, f.edge_episode]
        } else {
            vec![b]
        };
        assert!(
            episodes(s).iter().all(|e| scope.contains(e)),
            "{}: {:?}",
            s.scope,
            s.citations
        );
    }
    assert!(!both[1].content.contains("Globex"));
    assert!(!both[0].content.contains("Acme"));
}

#[tokio::test]
async fn regenerating_closes_the_old_row_and_a_fresh_summary_costs_no_call() {
    let w = World::new().await;
    let f = fixture(&w).await;
    let model = Script::new();
    let p = pipeline(&model);
    refresh(&p, &w, SCOPE, f.node).await;
    let first = summaries(&w, f.node, AsOf::current(now())).await.remove(0);

    // Nothing changed: nothing is written and the model is not called.
    let r = refresh(&p, &w, SCOPE, f.node).await;
    assert_eq!(r.outcome(f.node), Some(&SummaryOutcome::Fresh));
    assert_eq!(model.calls(), 1);

    let later = w.episode(at(2024, 5, 1), None).await;
    w.write(f.node, later, ValidTime::UNKNOWN, json!({ "plan": "team" }))
        .await;
    let r = refresh(&p, &w, SCOPE, f.node).await;
    assert!(matches!(
        r.outcome(f.node),
        Some(SummaryOutcome::Written(_))
    ));
    assert_eq!(model.calls(), 2);

    let current = summaries(&w, f.node, AsOf::current(now())).await;
    assert_eq!(current.len(), 1);
    assert_ne!(current[0].id, first.id);
    assert!(current[0].content.contains("team"));
    assert!(current[0].recorded_to.is_none());
    // The old row is closed where the new one begins, and an earlier known-at
    // still reads it.
    let known_before = AsOf::at(now(), first.recorded_from);
    let old = summaries(&w, f.node, known_before).await;
    assert_eq!(old.len(), 1);
    assert_eq!(old[0].id, first.id);
    assert!(old[0].content.contains("pro"));
    let rows =
        w.db.admin()
            .await
            .query(
                "select recorded_to from gnomon.summary where node_id = $1",
                &[&f.node.0],
            )
            .await
            .unwrap();
    assert_eq!(rows.len(), 2);
}

#[tokio::test]
async fn a_refresh_waits_for_the_minimum_number_of_changes() {
    let w = World::new().await;
    let f = fixture(&w).await;
    let model = Script::new();
    let p = pipeline(&model).with_summary_min_changes(2);
    // A Node with no Summary gets one whatever the minimum.
    assert!(matches!(
        refresh(&p, &w, SCOPE, f.node).await.outcome(f.node),
        Some(SummaryOutcome::Written(_))
    ));

    let e1 = w.episode(at(2024, 5, 1), None).await;
    w.write(f.node, e1, ValidTime::UNKNOWN, json!({ "plan": "team" }))
        .await;
    let r = refresh(&p, &w, SCOPE, f.node).await;
    assert_eq!(
        r.outcome(f.node),
        Some(&SummaryOutcome::Deferred {
            changes: 1,
            minimum: 2
        })
    );
    assert_eq!(model.calls(), 1);

    // The second change is an Edge's, which has no Sentence yet.
    let edge = {
        let rows =
            w.db.admin()
                .await
                .query("select id from gnomon.edge", &[])
                .await
                .unwrap();
        gnomon::EdgeId(rows[0].get(0))
    };
    let e2 = w.episode(at(2024, 6, 1), None).await;
    w.write_edge(edge, e2, ValidTime::UNKNOWN, json!({ "share": 6 }))
        .await;
    let r = refresh(&p, &w, SCOPE, f.node).await;
    assert_eq!(r.outcome(f.node), Some(&SummaryOutcome::SentencesPending));
    assert_eq!(model.calls(), 1);

    let version = w.current_edge_version(edge, now()).await;
    w.store_sentence(version, "Jo owns 6 percent of Acme").await;
    let r = refresh(&p, &w, SCOPE, f.node).await;
    assert!(matches!(
        r.outcome(f.node),
        Some(SummaryOutcome::Written(_))
    ));
    assert_eq!(
        model.last_input()["sentences"],
        json!(["Jo owns 6 percent of Acme"])
    );
}

#[tokio::test]
async fn erasing_an_episode_removes_the_summary_and_it_is_rebuilt_only_from_the_rest() {
    let w = World::new().await;
    let named = w.episode(at(2024, 1, 1), None).await;
    let planned = w.episode(at(2024, 1, 2), None).await;
    let node = w
        .node(
            "account",
            named,
            ValidTime::UNKNOWN,
            json!({ "name": "Jo" }),
        )
        .await;
    w.write(
        node,
        planned,
        ValidTime::UNKNOWN,
        json!({ "plan": "secret-plan" }),
    )
    .await;
    let model = Script::new();
    let p = pipeline(&model);
    refresh(&p, &w, SCOPE, node).await;
    let before = summaries(&w, node, AsOf::current(now())).await;
    assert!(before[0].content.contains("secret-plan"));
    assert!(episodes(&before[0]).contains(&planned));

    w.erase(planned).await;

    // The Store removed the Summary with the Episode, so it is a gap, and the
    // refresh finds it without being told.
    assert!(summaries(&w, node, AsOf::current(now())).await.is_empty());
    let r = p
        .refresh_summaries(&w.caller(), w.tenant, &Scope::new(SCOPE), &[], now())
        .await
        .unwrap();
    assert!(matches!(r.outcome(node), Some(SummaryOutcome::Written(_))));
    let after = summaries(&w, node, AsOf::current(now())).await;
    assert_eq!(episodes(&after[0]), vec![named]);
    assert!(!after[0].content.contains("secret-plan"));
}

#[tokio::test]
async fn a_summary_that_cites_an_episode_that_is_gone_is_stale_whatever_the_minimum() {
    let w = World::new().await;
    let f = fixture(&w).await;
    let model = Script::new();
    let p = pipeline(&model).with_summary_min_changes(100);
    refresh(&p, &w, SCOPE, f.node).await;
    let first = summaries(&w, f.node, AsOf::current(now())).await.remove(0);
    assert_eq!(episodes(&first), vec![f.node_episode, f.edge_episode]);

    // The Episode goes, and nothing the Summary was written from changes. An
    // Erasure would delete the Summary with it. Here the row is deleted past
    // the foreign keys, as an Erasure between the refresh's two reads would
    // leave it.
    w.db.admin()
        .await
        .batch_execute(&format!(
            "begin;
             set local session_replication_role = replica;
             delete from gnomon.episode where id = '{}';
             commit;",
            f.edge_episode.0
        ))
        .await
        .unwrap();

    let r = refresh(&p, &w, SCOPE, f.node).await;

    assert!(
        matches!(r.outcome(f.node), Some(SummaryOutcome::Written(_))),
        "{r:?}"
    );
    let current = summaries(&w, f.node, AsOf::current(now())).await;
    assert_eq!(episodes(&current[0]), vec![f.node_episode]);
}

#[tokio::test]
async fn a_summary_with_no_surviving_citation_stays_missing_and_is_not_generated() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    // The Node holds only from 2024-03-01, so as of 2023 nothing of it holds
    // and nothing in the Scope can be cited.
    let node = w
        .node(
            "account",
            e,
            ValidTime::since(at(2024, 3, 1)),
            json!({ "name": "Jo" }),
        )
        .await;
    let model = Script::new();
    let p = pipeline(&model);
    let r = p
        .refresh_summaries(
            &w.caller(),
            w.tenant,
            &Scope::new(SCOPE),
            &[],
            at(2023, 1, 1),
        )
        .await
        .unwrap();
    assert_eq!(r.outcome(node), Some(&SummaryOutcome::Missing));
    assert_eq!(model.inputs().len(), 0);
    assert!(summaries(&w, node, AsOf::current(now())).await.is_empty());

    // A Node whose every Episode is erased has nothing left to write from.
    let f = fixture(&w).await;
    refresh(&p, &w, SCOPE, f.node).await;
    let calls = model.inputs().len();
    w.erase(f.node_episode).await;
    w.erase(f.edge_episode).await;
    let r = refresh(&p, &w, SCOPE, f.node).await;
    assert_eq!(r.outcome(f.node), Some(&SummaryOutcome::Missing));
    assert_eq!(model.inputs().len(), calls);
    assert!(summaries(&w, f.node, AsOf::current(now())).await.is_empty());
}

#[tokio::test]
async fn a_search_at_a_past_valid_at_returns_no_summary() {
    let w = World::new().await;
    let f = fixture(&w).await;
    let model = Script::new();
    let p = pipeline(&model);
    refresh(&p, &w, SCOPE, f.node).await;

    let summaries_at = |valid_at| {
        let w = &w;
        async move {
            w.caller()
                .search(
                    w.tenant,
                    &SearchRequest::text("zyzzyva", AsOf::current(valid_at)),
                    20,
                )
                .await
                .unwrap()
                .into_iter()
                .filter(|r| matches!(r.hit, SearchHit::Summary { node, .. } if node == f.node))
                .count()
        }
    };
    assert_eq!(summaries_at(at(2024, 6, 1)).await, 0);
    assert_eq!(summaries_at(at(2025, 6, 1)).await, 1);
}

#[tokio::test]
async fn a_model_failure_leaves_the_node_as_it_was() {
    let w = World::new().await;
    let f = fixture(&w).await;
    let model = Script::failing();
    let p = pipeline(&model);

    let r = refresh(&p, &w, SCOPE, f.node).await;

    assert!(matches!(r.outcome(f.node), Some(SummaryOutcome::Failed(_))));
    assert!(summaries(&w, f.node, AsOf::current(now())).await.is_empty());
}

#[tokio::test]
async fn regenerating_a_summary_over_a_retracted_episode_succeeds_and_cites_it_nowhere() {
    // A retracted Episode takes no new Citation (#258). Here it states the
    // same name as another Episode, so the Node's Version stays current and
    // still cites it after the Episode Retraction. The Summary written before it
    // cites it too, which makes that Summary stale whatever the minimum, as
    // an Erasure of the Episode would have removed it.
    let w = World::new().await;
    let named = w.episode(at(2024, 1, 1), None).await;
    let retracted = w.episode(at(2024, 1, 2), None).await;
    let node = w
        .node(
            "account",
            named,
            ValidTime::UNKNOWN,
            json!({ "name": "Jo" }),
        )
        .await;
    w.write(node, retracted, ValidTime::UNKNOWN, json!({ "name": "Jo" }))
        .await;
    let model = Script::new();
    let p = pipeline(&model).with_summary_min_changes(100);
    refresh(&p, &w, SCOPE, node).await;
    let first = summaries(&w, node, AsOf::current(now())).await.remove(0);
    let mut both = vec![named, retracted];
    both.sort_by_key(|e| e.0);
    assert_eq!(episodes(&first), both);

    w.caller()
        .retract_episode(w.tenant, retracted)
        .await
        .unwrap();
    let version = w.read(node, now()).await.unwrap();
    assert!(
        w.caller()
            .list_citations(w.tenant, version.id)
            .await
            .unwrap()
            .iter()
            .any(|c| c.episode == retracted),
        "the Version, kept current, still cites the retracted Episode"
    );

    let r = refresh(&p, &w, SCOPE, node).await;

    assert!(
        matches!(r.outcome(node), Some(SummaryOutcome::Written(_))),
        "{r:?}"
    );
    let current = summaries(&w, node, AsOf::current(now())).await;
    assert_eq!(current.len(), 1);
    assert_ne!(current[0].id, first.id);
    assert_eq!(episodes(&current[0]), vec![named]);
}
