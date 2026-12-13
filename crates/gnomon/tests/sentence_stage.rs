//! The Pipeline's Sentence stage (#35, ADR-0013): after the graph write, the
//! small model writes each Edge Version's Sentence from the Version as the
//! Store holds it. The model is a scripted client, so the suite needs no
//! network and no key.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gnomon::model::{
    AttemptBudget, ModelClient, ModelError, ModelFuture, ModelReply, ModelRequest, ModelRole,
    Models,
};
use gnomon::pipeline::{
    AddEpisode, AddEpisodeResult, KindBrief, Ontology, Pipeline, StageReport, Timing,
};
use gnomon::{
    AsOf, Bound, BoundSide, BoundStatement, EdgeId, KindOf, NewKind, Precision, Scope, StageStatus,
    ValidTime, VersionId, Versioned,
};
use serde_json::{Value, json};
use support::branches;
use support::erasure::{SCOPE, World, at};
use tokio::sync::Notify;

type Handler = Box<dyn Fn(&ModelRequest, usize) -> ModelFuture<'static> + Send + Sync>;

/// A model that answers from a closure, given the request and how many
/// Sentence calls came before it, and keeps every request it got.
struct Script {
    requests: Mutex<Vec<ModelRequest>>,
    sentence_calls: AtomicUsize,
    handler: Handler,
}

impl Script {
    fn new(
        handler: impl Fn(&ModelRequest, usize) -> ModelFuture<'static> + Send + Sync + 'static,
    ) -> Arc<Self> {
        Arc::new(Script {
            requests: Mutex::default(),
            sentence_calls: AtomicUsize::new(0),
            handler: Box::new(handler),
        })
    }

    fn steady() -> Arc<Self> {
        Script::new(|r, _| {
            let reply = canned(r);
            Box::pin(async move { Ok(reply) })
        })
    }

    /// The requests of the Sentence calls, in order.
    fn sentence_requests(&self) -> Vec<ModelRequest> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.schema["properties"].get("sentences").is_some())
            .cloned()
            .collect()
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
        let call = if request.schema["properties"].get("sentences").is_some() {
            self.sentence_calls.fetch_add(1, Ordering::SeqCst)
        } else {
            0
        };
        (self.handler)(request, call)
    }
}

/// The Edge Versions a Sentence request lists.
fn versions_of(request: &ModelRequest) -> Vec<Value> {
    let text = &request.messages[0].text;
    let json = text.split_once('\n').expect("a header line").1;
    serde_json::from_str::<Vec<Value>>(json).expect("a JSON array")
}

fn sentence_for(version: &Value) -> String {
    let mut sentence = format!(
        "{} {} {}",
        version["source"].as_str().unwrap(),
        version["edge_kind"].as_str().unwrap(),
        version["target"].as_str().unwrap()
    );
    if let Some(share) = version["values"].get("share") {
        sentence.push_str(&format!(" with share {share}"));
    }
    sentence
}

fn canned(request: &ModelRequest) -> ModelReply {
    let text = if request.schema["properties"].get("mentions").is_some() {
        json!({ "mentions": [
            { "name": "Acme Ltd", "kind": "company" },
            { "name": "Jo's account", "kind": "account" }
        ] })
    } else if request.schema["properties"].get("edges").is_some() {
        json!({ "edges": [{
            "source": 1, "target": 0, "kind": "owns",
            "valid_from": { "value": "", "precision": "unknown" },
            "valid_to": { "value": "", "precision": "unknown" }
        }] })
    } else if request.schema["properties"].get("nodes").is_some() {
        json!({ "nodes": [] })
    } else if request.schema["properties"].get("judgements").is_some() {
        // Doubt makes a new Node.
        json!({ "judgements": [] })
    } else if request.schema["properties"].get("summary").is_some() {
        // `maintain` also writes Summaries.
        json!({ "summary": "A summary." })
    } else {
        assert_eq!(request.role, ModelRole::Small);
        let sentences: Vec<Value> = versions_of(request)
            .iter()
            .map(|v| json!({ "index": v["index"], "sentence": sentence_for(v) }))
            .collect();
        json!({ "sentences": sentences })
    };
    ModelReply::new(text.to_string())
}

const TEXT: &str = "Jo's account owns Acme Ltd.";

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

fn request(w: &World) -> AddEpisode {
    let mut r = AddEpisode::new(Scope::new(SCOPE), TEXT, at(2024, 3, 1));
    r.tenant = Some(w.tenant);
    r
}

async fn the_edge(w: &World, which: usize) -> EdgeId {
    let rows =
        w.db.admin()
            .await
            .query("select id from gnomon.edge order by id", &[])
            .await
            .unwrap();
    EdgeId(rows[which].get(0))
}

async fn sentence_of_current(w: &World, edge: EdgeId) -> (VersionId, Option<String>) {
    let v = w
        .caller()
        .read_edge(w.tenant, edge, AsOf::current(at(2024, 6, 1)))
        .await
        .unwrap()
        .expect("the Edge holds");
    (v.id, v.sentence)
}

fn sentences(result: &AddEpisodeResult) -> &StageReport {
    assert_eq!(result.stages.len(), 2);
    assert_eq!(result.stages[1].stage, "sentences");
    &result.stages[1].report
}

#[tokio::test]
async fn the_sentence_stage_runs_after_the_graph_write_and_records_its_own_stage_record() {
    let w = World::new().await;
    let model = Script::steady();
    let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast());

    let result = pipeline
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    assert!(result.is_complete(), "{result:?}");
    assert!(matches!(result.stages[0].report, StageReport::Written(_)));
    let StageReport::Sentences(write) = sentences(&result) else {
        panic!("{result:?}")
    };
    let edge = the_edge(&w, 0).await;
    let (version, sentence) = sentence_of_current(&w, edge).await;
    assert_eq!(write.versions, vec![version]);
    assert_eq!(sentence.as_deref(), Some("Jo's account owns Acme Ltd"));
    let records = w
        .caller()
        .stage_records(w.tenant, result.episode)
        .await
        .unwrap();
    assert_eq!(records.len(), 2);
    assert!(records.iter().all(|r| r.status == StageStatus::Succeeded));
    // The request holds the Kind's description and the endpoints' names.
    let requests = model.sentence_requests();
    assert_eq!(requests.len(), 1);
    let listed = versions_of(&requests[0]);
    assert_eq!(
        listed[0]["edge_kind_description"],
        "An account owns a company"
    );
    assert_eq!(listed[0]["source"], "Jo's account");
    assert_eq!(listed[0]["target"], "Acme Ltd");

    // A retry repeats nothing.
    let again = pipeline
        .add_episode(&w.caller(), {
            let mut r = request(&w);
            r.id = Some(result.episode);
            r
        })
        .await
        .unwrap();
    assert!(matches!(again.stages[1].report, StageReport::Unchanged));
    assert_eq!(model.sentence_requests().len(), 1);
}

#[tokio::test]
async fn a_sentence_follows_the_value_a_merge_picked_not_the_extraction() {
    let w = World::new().await;
    // The first Sentence call is held while another writer states two values
    // for the Edge, and then fails. The stage runs again and reads what the
    // Store holds after the merge.
    let entered = Arc::new(Notify::new());
    let release = Arc::new(Notify::new());
    let model = {
        let (entered, release) = (entered.clone(), release.clone());
        Script::new(move |r, call| {
            let reply = canned(r);
            let (entered, release) = (entered.clone(), release.clone());
            Box::pin(async move {
                if call == 0 && r_is_sentence(&reply) {
                    entered.notify_one();
                    release.notified().await;
                    return Err(ModelError::Network {
                        reason: "dropped".into(),
                    });
                }
                Ok(reply)
            })
        })
    };
    let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast());

    let caller = w.caller();
    let (result, ()) = tokio::join!(pipeline.add_episode(&caller, request(&w)), async {
        entered.notified().await;
        let edge = the_edge(&w, 0).await;
        let low = w.episode(at(2024, 3, 2), Some(1)).await;
        let high = w.episode(at(2024, 3, 3), Some(10)).await;
        w.write_edge(edge, high, ValidTime::UNKNOWN, json!({ "share": 9 }))
            .await;
        w.write_edge(edge, low, ValidTime::UNKNOWN, json!({ "share": 7 }))
            .await;
        release.notify_one();
    });
    let failed = result.unwrap();
    assert!(
        matches!(sentences(&failed), StageReport::Failed(_)),
        "{failed:?}"
    );
    // The retry resumes at the Sentence stage and reads the merged Version.
    let mut again = request(&w);
    again.id = Some(failed.episode);
    let result = pipeline.add_episode(&caller, again).await.unwrap();

    assert!(result.is_complete(), "{result:?}");
    let edge = the_edge(&w, 0).await;
    let (_, sentence) = sentence_of_current(&w, edge).await;
    assert_eq!(
        sentence.as_deref(),
        Some("Jo's account owns Acme Ltd with share 9")
    );
    let requests = model.sentence_requests();
    let last = versions_of(requests.last().unwrap());
    assert!(
        last.iter().any(|v| v["values"] == json!({ "share": 9 })),
        "{last:?}"
    );
    assert!(
        !requests
            .last()
            .unwrap()
            .messages
            .iter()
            .any(|m| m.text.contains('7')),
        "the losing value is not sent"
    );
}

/// Whether a canned reply answers a Sentence call.
fn r_is_sentence(reply: &ModelReply) -> bool {
    reply.text.contains("\"sentences\"")
}

#[tokio::test]
async fn a_sentence_states_no_valid_time_and_a_refinement_gets_the_same_input() {
    let w = World::new().await;
    let model = Script::steady();
    let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast());
    pipeline
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();
    let edge = the_edge(&w, 0).await;

    // Another Episode states the Edge held from March 2024, then a later one
    // narrows that to a day: a Refinement, and a new Version with no Sentence.
    let stater = w.episode(at(2024, 4, 1), None).await;
    let (version, _) = sentence_of_current(&w, edge).await;
    w.caller()
        .state_edge_bound(
            w.tenant,
            edge,
            &BoundStatement {
                episode: stater,
                version,
                side: BoundSide::Start,
                bound: Bound::Period {
                    at: at(2024, 3, 1),
                    precision: Precision::Month,
                },
            },
        )
        .await
        .unwrap();
    let (month_version, none) = sentence_of_current(&w, edge).await;
    assert_eq!(none, None);

    // The Version cites the Episode that stated the bound, not the one the
    // call added, so `maintain` writes its Sentence. Its input names no time
    // at all.
    let before = model.sentence_requests().len();
    pipeline
        .maintain(&w.caller(), w.tenant, &Scope::new(SCOPE), at(2024, 6, 1))
        .await
        .unwrap();
    let month_input = &model.sentence_requests()[before];
    let month = versions_of(month_input);
    let month_text = month_input.messages[0].text.clone();
    for banned in ["2024", "valid", "march"] {
        assert!(
            !month_text.to_lowercase().contains(banned),
            "{banned} in {month_text}"
        );
    }
    let (_, month_sentence) = sentence_of_current(&w, edge).await;
    assert!(month_sentence.is_some());

    let refiner = w.episode(at(2024, 4, 2), None).await;
    w.caller()
        .state_edge_bound(
            w.tenant,
            edge,
            &BoundStatement {
                episode: refiner,
                version: month_version,
                side: BoundSide::Start,
                bound: Bound::Period {
                    at: at(2024, 3, 9),
                    precision: Precision::Day,
                },
            },
        )
        .await
        .unwrap();
    let (day_version, none) = sentence_of_current(&w, edge).await;
    assert_ne!(day_version, month_version);
    assert_eq!(none, None, "a Refinement is a new Version with no Sentence");

    let before = model.sentence_requests().len();
    pipeline
        .maintain(&w.caller(), w.tenant, &Scope::new(SCOPE), at(2024, 6, 1))
        .await
        .unwrap();
    let day = versions_of(&model.sentence_requests()[before]);
    let (_, day_sentence) = sentence_of_current(&w, edge).await;
    assert_eq!(
        month.iter().find(|v| v["source"] == "Jo's account"),
        day.iter().find(|v| v["source"] == "Jo's account"),
        "the Refinement changes nothing the model sees"
    );
    assert_eq!(day_sentence, month_sentence);
}

#[tokio::test]
async fn sentences_are_written_in_batches_and_a_failed_batch_keeps_the_stored_ones() {
    let w = World::new().await;
    // The Episode is stored first, so Edges the call did not extract can
    // cite it: three Edges, each between its own Nodes, so four Versions of
    // the Episode lack a Sentence.
    let mut stored = request(&w);
    stored.wait = false;
    let e = Pipeline::new(Script::steady().models(), ontology())
        .add_episode(&w.caller(), stored)
        .await
        .unwrap()
        .episode;
    for i in 0..3 {
        let a = w
            .node(
                "account",
                e,
                ValidTime::UNKNOWN,
                json!({ "name": format!("Account {i}") }),
            )
            .await;
        let c = w
            .node(
                "company",
                e,
                ValidTime::UNKNOWN,
                json!({ "name": format!("Company {i}") }),
            )
            .await;
        w.edge(a, c, e, ValidTime::UNKNOWN, json!({})).await;
    }
    // The second Sentence call fails. The others answer.
    let model = Script::new(|r, call| {
        let reply = canned(r);
        Box::pin(async move {
            if call == 1 && r_is_sentence(&reply) {
                return Err(ModelError::Network {
                    reason: "dropped".into(),
                });
            }
            Ok(reply)
        })
    });
    let pipeline = Pipeline::new(model.models(), ontology())
        .with_timing(fast())
        .with_sentence_batch(2);

    let mut first = request(&w);
    first.id = Some(e);
    let failed = pipeline.add_episode(&w.caller(), first).await.unwrap();
    assert!(
        matches!(sentences(&failed), StageReport::Failed(_)),
        "{failed:?}"
    );
    // The first batch's two Sentences are stored, and no others.
    let stored: i64 =
        w.db.admin()
            .await
            .query_one("select count(*) from gnomon.sentence", &[])
            .await
            .unwrap()
            .get(0);
    assert_eq!(stored, 2);

    let mut again = request(&w);
    again.id = Some(failed.episode);
    let result = pipeline.add_episode(&w.caller(), again).await.unwrap();

    assert!(result.is_complete(), "{result:?}");
    let requests = model.sentence_requests();
    // Batch one, the batch that failed, and the retry of what was left.
    assert_eq!(requests.len(), 3);
    let sizes: Vec<usize> = requests.iter().map(|r| versions_of(r).len()).collect();
    assert_eq!(sizes, vec![2, 2, 2]);
    let first: Vec<Value> = versions_of(&requests[0]);
    let retried: Vec<Value> = versions_of(&requests[2]);
    for v in &retried {
        assert!(
            !first.iter().any(|f| f["source"] == v["source"]),
            "the retry repeats no stored Sentence"
        );
    }
    let missing: i64 =
        w.db.admin()
            .await
            .query_one(
                "select count(*) from gnomon.version v
             where v.edge_id is not null and not exists (
               select 1 from gnomon.sentence s where s.version_id = v.id)",
                &[],
            )
            .await
            .unwrap()
            .get(0);
    assert_eq!(missing, 0);
}

#[tokio::test]
async fn a_reply_that_leaves_a_version_without_a_sentence_fails_the_stage_and_keeps_the_rest() {
    let w = World::new().await;
    // Four Versions of the Episode lack a Sentence, as in the test above.
    let mut stored = request(&w);
    stored.wait = false;
    let e = Pipeline::new(Script::steady().models(), ontology())
        .add_episode(&w.caller(), stored)
        .await
        .unwrap()
        .episode;
    for i in 0..3 {
        let a = w
            .node(
                "account",
                e,
                ValidTime::UNKNOWN,
                json!({ "name": format!("Account {i}") }),
            )
            .await;
        let c = w
            .node(
                "company",
                e,
                ValidTime::UNKNOWN,
                json!({ "name": format!("Company {i}") }),
            )
            .await;
        w.edge(a, c, e, ValidTime::UNKNOWN, json!({})).await;
    }
    // The first Sentence call's reply gives its second Version a blank
    // Sentence, and adds one for an index the batch does not have.
    let model = Script::new(|r, call| {
        let mut reply = canned(r);
        if call == 0 && r_is_sentence(&reply) {
            let mut text: Value = serde_json::from_str(&reply.text).unwrap();
            let sentences = text["sentences"].as_array_mut().unwrap();
            sentences[1]["sentence"] = json!("  ");
            sentences.push(json!({ "index": 7, "sentence": "A stray sentence" }));
            reply = ModelReply::new(text.to_string());
        }
        Box::pin(async move { Ok(reply) })
    });
    let pipeline = Pipeline::new(model.models(), ontology())
        .with_timing(fast())
        .with_sentence_batch(2);

    let mut first = request(&w);
    first.id = Some(e);
    let result = pipeline.add_episode(&w.caller(), first).await.unwrap();

    match sentences(&result) {
        StageReport::Failed(error) => assert_eq!(error.code, "model.invalid_reply"),
        other => panic!("{other:?}"),
    }
    // Both batches were stored: one Sentence of the first, two of the second.
    let stored: i64 =
        w.db.admin()
            .await
            .query_one("select count(*) from gnomon.sentence", &[])
            .await
            .unwrap()
            .get(0);
    assert_eq!(stored, 3);
    assert_eq!(model.sentence_requests().len(), 2);
}

#[tokio::test]
async fn a_conflict_in_a_sentence_batch_runs_it_again_with_no_second_model_call() {
    let w = World::new().await;
    let admin = w.db.admin().await;
    // The first two finishes of the Sentence stage's record deadlock.
    admin
        .batch_execute(
            "create sequence public.forced_conflicts;
             grant usage on sequence public.forced_conflicts to public;
             create function public.force_conflict() returns trigger language plpgsql as $$
               begin
                 if new.status = 'succeeded' and new.stage = 'sentences'
                    and nextval('public.forced_conflicts') <= 2 then
                   raise exception using errcode = '40P01', message = 'forced deadlock';
                 end if;
                 return new;
               end $$;
             create trigger force_conflict before update on gnomon.stage_record
               for each row execute function public.force_conflict();",
        )
        .await
        .unwrap();
    let model = Script::steady();
    let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast());

    let result = pipeline
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    assert!(result.is_complete(), "{result:?}");
    assert_eq!(model.sentence_requests().len(), 1, "no second model call");
    let nextval: i64 = admin
        .query_one("select last_value from public.forced_conflicts", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(nextval, 3, "the transaction ran three times");
    let edge = the_edge(&w, 0).await;
    assert!(sentence_of_current(&w, edge).await.1.is_some());
}

#[tokio::test]
async fn a_batch_that_keeps_conflicting_fails_the_stage_and_stores_no_sentence() {
    let w = World::new().await;
    let admin = w.db.admin().await;
    admin
        .batch_execute(
            "create function public.always_conflict() returns trigger language plpgsql as $$
               begin
                 if new.status = 'succeeded' and new.stage = 'sentences' then
                   raise exception using errcode = '40P01', message = 'forced deadlock';
                 end if;
                 return new;
               end $$;
             create trigger always_conflict before update on gnomon.stage_record
               for each row execute function public.always_conflict();",
        )
        .await
        .unwrap();
    let model = Script::steady();
    let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast());

    let result = pipeline
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    let StageReport::Failed(error) = sentences(&result) else {
        panic!("{result:?}")
    };
    assert_eq!(error.code, "store.conflict");
    let stored: i64 = admin
        .query_one("select count(*) from gnomon.sentence", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(stored, 0);
}

#[tokio::test]
async fn until_a_sentence_exists_an_edge_version_is_found_by_its_searchable_properties() {
    let w = World::new().await;
    w.caller()
        .register_kind(&NewKind {
            tenant: Some(w.tenant),
            name: "rates".into(),
            of: KindOf::Edge {
                source: vec!["account".into()],
                target: vec!["company".into()],
            },
            parent: None,
            properties: json!({ "type": "object", "properties": { "note": { "type": "string" } } }),
            search: vec!["note".into()],
        })
        .await
        .unwrap();
    let e = w.episode(at(2024, 1, 1), None).await;
    let a = w
        .node("account", e, ValidTime::UNKNOWN, json!({ "name": "Ada" }))
        .await;
    let c = w
        .node("company", e, ValidTime::UNKNOWN, json!({ "name": "Acme" }))
        .await;
    let rates = w
        .caller()
        .create_edge(
            &gnomon::NewEdge {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: "rates".into(),
                source: a,
                target: c,
            },
            &gnomon::Patch::new(
                e,
                ValidTime::UNKNOWN,
                support::erasure::values(json!({ "note": "unobtainium supplier" })),
            ),
        )
        .await
        .unwrap()
        .0;

    let found = branches::full_text(
        &w.caller(),
        w.tenant,
        "unobtainium",
        AsOf::current(at(2024, 6, 1)),
        10,
    )
    .await
    .unwrap();

    assert_eq!(
        found.into_iter().map(|c| c.of).collect::<Vec<_>>(),
        vec![Versioned::Edge(rates)]
    );
    assert_eq!(sentence_of_current(&w, rates).await.1, None);
}

#[tokio::test]
async fn the_stage_covers_this_episodes_edges_whatever_backlog_the_scope_holds() {
    let w = World::new().await;
    // More Edge Versions without a Sentence than one run of the stage may
    // write (200), all stated by another Episode.
    let other = w.episode(at(2024, 1, 1), None).await;
    let hub = w
        .node(
            "account",
            other,
            ValidTime::UNKNOWN,
            json!({ "name": "Hub" }),
        )
        .await;
    for i in 0..230 {
        let leaf = w
            .node(
                "company",
                other,
                ValidTime::UNKNOWN,
                json!({ "name": format!("Leaf{i}") }),
            )
            .await;
        w.edge(hub, leaf, other, ValidTime::UNKNOWN, json!({}))
            .await;
    }
    let model = Script::steady();
    let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast());

    let result = pipeline
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    assert!(result.is_complete(), "{result:?}");
    // The Episode's own Edge has its Sentence, and no other does.
    let StageReport::Sentences(write) = sentences(&result) else {
        panic!("{result:?}")
    };
    assert_eq!(write.versions.len(), 1);
    let mine = w
        .caller()
        .read_edge_version(w.tenant, write.versions[0])
        .await;
    assert_eq!(
        mine.unwrap().unwrap().sentence.as_deref(),
        Some("Jo's account owns Acme Ltd")
    );
    let stored: i64 =
        w.db.admin()
            .await
            .query_one("select count(*) from gnomon.sentence", &[])
            .await
            .unwrap()
            .get(0);
    assert_eq!(stored, 1);
    // One call for one Version, and the stage record's usage counts only it.
    assert_eq!(model.sentence_requests().len(), 1);
    let records = w
        .caller()
        .stage_records(w.tenant, result.episode)
        .await
        .unwrap();
    let record = records.iter().find(|r| r.stage == "sentences").unwrap();
    assert_eq!(record.usage.len(), 1);
    assert_eq!(record.usage[0].calls, 1);
}
