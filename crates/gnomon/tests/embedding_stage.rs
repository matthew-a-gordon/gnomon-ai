//! The Pipeline's embeddings stage (#36, ADR-0010): after the Sentences, each
//! text of the Scope that has no vector is embedded as a document, in batches
//! of at most the embedder's `max_batch`, and stored by Scope and text hash.
//! The chat model and the embedder are scripted, so the suite needs no
//! network and no key.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gnomon::embed::{EmbedError, EmbedFuture, Embedded, Embedder, InputKind};
use gnomon::model::{
    AttemptBudget, ModelClient, ModelError, ModelFuture, ModelReply, ModelRequest, Models,
    ReplyUsage,
};
use gnomon::pipeline::{
    AddEpisode, AddEpisodeResult, KindBrief, Ontology, Pipeline, StageReport, Timing,
};
use gnomon::{Gap, Scope, StageError, StageStatus, ValidTime};
use serde_json::{Value, json};
use support::erasure::{SCOPE, World, at};

const DIM: usize = support::DEFAULT_DIMENSION as usize;

/// A chat model that answers the stages the Pipeline runs before this one.
struct Chat;

impl ModelClient for Chat {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        let props = &request.schema["properties"];
        let text = if props.get("mentions").is_some() {
            json!({ "mentions": [
                { "name": "Acme Ltd", "kind": "company" },
                { "name": "Jo's account", "kind": "account" }
            ] })
        } else if props.get("edges").is_some() {
            json!({ "edges": [{
                "source": 1, "target": 0, "kind": "owns",
                "valid_from": { "value": "", "precision": "unknown" },
                "valid_to": { "value": "", "precision": "unknown" }
            }] })
        } else if props.get("nodes").is_some() {
            json!({ "nodes": [] })
        } else if props.get("judgements").is_some() {
            json!({ "judgements": [] })
        } else if props.get("labels").is_some() {
            json!({ "labels": [] })
        } else {
            let text = &request.messages[0].text;
            let versions: Vec<Value> =
                serde_json::from_str(text.split_once('\n').unwrap().1).unwrap();
            let sentences: Vec<Value> = versions
                .iter()
                .map(|v| {
                    json!({
                        "index": v["index"],
                        "sentence": format!("{} owns {}", v["source"].as_str().unwrap(),
                                            v["target"].as_str().unwrap())
                    })
                })
                .collect();
            json!({ "sentences": sentences })
        };
        let reply = ModelReply::new(text.to_string());
        Box::pin(async move { Ok(reply) })
    }
}

type Handler = Box<dyn Fn(usize) -> Option<EmbedError> + Send + Sync>;

/// An embedder that gives each text a vector made from the text, keeps every
/// call for a document, and fails the calls its handler names.
struct Script {
    calls: Mutex<Vec<(Vec<String>, InputKind)>>,
    max_batch: usize,
    fail: Handler,
}

impl Script {
    fn new(max_batch: usize) -> Arc<Script> {
        Script::failing(max_batch, |_| None)
    }

    /// An embedder whose nth call (from 0) fails with the error the handler
    /// returns for n.
    fn failing(
        max_batch: usize,
        fail: impl Fn(usize) -> Option<EmbedError> + Send + Sync + 'static,
    ) -> Arc<Script> {
        Arc::new(Script {
            calls: Mutex::default(),
            max_batch,
            fail: Box::new(fail),
        })
    }

    fn calls(&self) -> Vec<(Vec<String>, InputKind)> {
        self.calls.lock().unwrap().clone()
    }

    fn embedded_texts(&self) -> Vec<String> {
        self.calls().into_iter().flat_map(|(t, _)| t).collect()
    }
}

fn vector_of(text: &str) -> Vec<f32> {
    let mut v = vec![0.0; DIM];
    v[0] = 1.0;
    v[1] = (text.len() % 17) as f32 / 17.0;
    v[2] = text.bytes().map(u32::from).sum::<u32>() as f32 / 10_000.0;
    v
}

impl Embedder for Script {
    fn max_batch(&self) -> usize {
        self.max_batch
    }

    fn model_name(&self) -> String {
        "scripted-embedder".to_owned()
    }

    fn embed<'a>(&'a self, texts: &'a [String], kind: InputKind) -> EmbedFuture<'a> {
        // The graph stage embeds the mentions' names as queries for
        // Resolution. They are not this stage's calls, so they are not kept
        // and the handler never sees them.
        let n = (kind == InputKind::Document).then(|| {
            let mut calls = self.calls.lock().unwrap();
            calls.push((texts.to_vec(), kind));
            calls.len() - 1
        });
        Box::pin(async move {
            if let Some(error) = n.and_then(|n| (self.fail)(n)) {
                return Err(error);
            }
            Ok(Embedded {
                vectors: texts.iter().map(|t| vector_of(t)).collect(),
                usage: Some(ReplyUsage {
                    model: Some("scripted-embedder".into()),
                    input_tokens: texts.len() as u64 * 3,
                    output_tokens: 0,
                    cost_usd: Some(0.5),
                }),
            })
        })
    }
}

fn models() -> Models {
    Models::new(Arc::new(Chat), Arc::new(Chat)).with_budget(AttemptBudget {
        retries: 0,
        first_wait: Duration::ZERO,
        longest_wait: Duration::ZERO,
    })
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
        stage_deadline: Duration::from_secs(20),
        lease_margin: Duration::from_secs(20),
        poll_interval: Duration::from_millis(20),
        max_attempts: 5,
        conflict_reruns: 3,
        conflict_backoff: Duration::from_millis(5),
    }
}

fn no_wait() -> AttemptBudget {
    AttemptBudget {
        retries: 2,
        first_wait: Duration::ZERO,
        longest_wait: Duration::ZERO,
    }
}

fn pipeline(embedder: &Arc<Script>) -> Pipeline {
    Pipeline::new(models(), ontology())
        .with_timing(fast())
        .with_embedder(embedder.clone())
        .with_embed_budget(no_wait())
}

const TEXT: &str = "Jo's account owns Acme Ltd.";

fn request(w: &World) -> AddEpisode {
    let mut r = AddEpisode::new(Scope::new(SCOPE), TEXT, at(2024, 3, 1));
    r.tenant = Some(w.tenant);
    r
}

fn embeddings(result: &AddEpisodeResult) -> &StageReport {
    assert_eq!(result.stages.len(), 3);
    assert_eq!(result.stages[2].stage, "embeddings");
    &result.stages[2].report
}

/// The texts of the Scope that still have no embedding.
async fn missing(w: &World) -> Vec<String> {
    let mut texts = Vec::new();
    let mut after = None;
    loop {
        let page = w
            .caller()
            .list_gaps(w.tenant, &Scope::new(SCOPE), after.as_ref(), 500)
            .await
            .unwrap();
        for gap in &page.gaps {
            if let Gap::Embedding { text, .. } = gap {
                texts.push(text.clone());
            }
        }
        match page.next {
            Some(next) if !page.gaps.is_empty() => after = Some(next),
            _ => return texts,
        }
    }
}

fn sorted(mut texts: Vec<String>) -> Vec<String> {
    texts.sort();
    texts
}

#[tokio::test]
async fn the_stage_embeds_each_missing_text_as_a_document_and_records_its_usage() {
    let w = World::new().await;
    let embedder = Script::new(100);

    let result = pipeline(&embedder)
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    assert!(result.is_complete(), "{result:?}");
    let StageReport::Embeddings(write) = embeddings(&result) else {
        panic!("{result:?}")
    };
    // The names of the two Nodes and the Edge's Sentence.
    assert_eq!(
        sorted(embedder.embedded_texts()),
        sorted(vec![
            "Acme Ltd".into(),
            "Jo's account".into(),
            "Jo's account owns Acme Ltd".into()
        ])
    );
    assert_eq!(write.texts.len(), 3);
    let calls = embedder.calls();
    assert_eq!(calls.len(), 1);
    assert_eq!(calls[0].1, InputKind::Document);
    assert_eq!(missing(&w).await, Vec::<String>::new());
    let records = w
        .caller()
        .stage_records(w.tenant, result.episode)
        .await
        .unwrap();
    assert_eq!(records.len(), 3);
    assert!(records.iter().all(|r| r.status == StageStatus::Succeeded));
    let record = records.iter().find(|r| r.stage == "embeddings").unwrap();
    assert_eq!(record.usage.len(), 1);
    assert_eq!(record.usage[0].model, "scripted-embedder");
    assert_eq!(record.usage[0].calls, 1);
    assert_eq!(record.usage[0].input_tokens, 9);
    assert_eq!(record.usage[0].cost_usd, Some(0.5));
}

#[tokio::test]
async fn an_embedder_that_names_no_model_is_counted_as_embedder() {
    // A consumer's embedder that keeps the trait's model_name, and whose
    // endpoint reports no usage, is counted under the trait's default name.
    struct Unnamed;
    impl Embedder for Unnamed {
        fn max_batch(&self) -> usize {
            100
        }
        fn embed<'a>(&'a self, texts: &'a [String], _: InputKind) -> EmbedFuture<'a> {
            let vectors = texts.iter().map(|t| vector_of(t)).collect();
            Box::pin(async move {
                Ok(Embedded {
                    vectors,
                    usage: None,
                })
            })
        }
    }
    let w = World::new().await;
    let pipeline = Pipeline::new(models(), ontology())
        .with_timing(fast())
        .with_embedder(Arc::new(Unnamed));

    let result = pipeline
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    assert!(result.is_complete(), "{result:?}");
    let records = w
        .caller()
        .stage_records(w.tenant, result.episode)
        .await
        .unwrap();
    let record = records.iter().find(|r| r.stage == "embeddings").unwrap();
    let models: Vec<&str> = record.usage.iter().map(|u| u.model.as_str()).collect();
    assert_eq!(models, ["embedder"]);
    assert_eq!(record.usage[0].calls, 1);
}

#[tokio::test]
async fn a_repeated_text_and_a_retry_cost_no_call() {
    let w = World::new().await;
    let embedder = Script::new(100);
    let pipeline = pipeline(&embedder);
    let first = pipeline
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();
    assert_eq!(embedder.calls().len(), 1);

    // The same Episode again: the stage is committed.
    let mut retry = request(&w);
    retry.id = Some(first.episode);
    let again = pipeline.add_episode(&w.caller(), retry).await.unwrap();
    assert!(matches!(again.stages[2].report, StageReport::Unchanged));

    // Another Episode that says the same: its Nodes, Edge and Sentence have
    // texts the Scope has vectors for, so the stage has nothing to embed.
    let mut other = request(&w);
    other.reference_time = at(2024, 4, 1);
    let second = pipeline.add_episode(&w.caller(), other).await.unwrap();

    assert!(second.is_complete(), "{second:?}");
    let StageReport::Embeddings(write) = embeddings(&second) else {
        panic!("{second:?}")
    };
    assert!(write.texts.is_empty());
    assert_eq!(embedder.calls().len(), 1, "no second call");
}

#[tokio::test]
async fn texts_go_in_batches_no_larger_than_max_batch() {
    let w = World::new().await;
    let embedder = Script::new(2);

    let result = pipeline(&embedder)
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    assert!(result.is_complete(), "{result:?}");
    let sizes: Vec<usize> = embedder.calls().iter().map(|(t, _)| t.len()).collect();
    assert_eq!(sizes, vec![2, 1]);
    assert_eq!(missing(&w).await, Vec::<String>::new());
}

#[tokio::test]
async fn a_failed_batch_keeps_the_vectors_stored_and_a_retry_skips_them() {
    let w = World::new().await;
    // The second call fails for good.
    let embedder = Script::failing(2, |n| {
        (n == 1).then_some(EmbedError::Status {
            status: 400,
            code: None,
            retry_after: None,
        })
    });
    let pipeline = pipeline(&embedder);

    let failed = pipeline
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    let StageReport::Failed(error) = embeddings(&failed) else {
        panic!("{failed:?}")
    };
    assert_eq!(error.code, "embedder.status");
    assert_eq!(error.status, Some(400));
    // The first batch's two vectors are stored, and the third text is not.
    let first_batch = embedder.calls()[0].0.clone();
    let left = missing(&w).await;
    assert_eq!(left.len(), 1);
    assert!(!first_batch.contains(&left[0]));

    let mut again = request(&w);
    again.id = Some(failed.episode);
    let result = pipeline.add_episode(&w.caller(), again).await.unwrap();

    assert!(result.is_complete(), "{result:?}");
    let calls = embedder.calls();
    assert_eq!(calls.len(), 3);
    assert_eq!(
        calls[2].0, left,
        "the retry sends only what is still missing"
    );
    assert_eq!(missing(&w).await, Vec::<String>::new());
    // The failed attempt's stage record kept what the stored batch cost.
    let records = w
        .caller()
        .stage_records(w.tenant, result.episode)
        .await
        .unwrap();
    let record = records.iter().find(|r| r.stage == "embeddings").unwrap();
    assert_eq!(record.attempts, 2);
    assert_eq!(
        record.usage[0].calls, 2,
        "the first attempt's call and the retry's"
    );
}

#[tokio::test]
async fn a_call_that_fails_in_a_way_that_can_pass_is_sent_again_within_the_call() {
    let w = World::new().await;
    // The first two calls are rate limited.
    let embedder = Script::failing(100, |n| {
        (n < 2).then_some(EmbedError::Status {
            status: 429,
            code: Some("rate_limit_error".into()),
            retry_after: None,
        })
    });

    let result = pipeline(&embedder)
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    assert!(result.is_complete(), "{result:?}");
    assert_eq!(embedder.calls().len(), 3);
    assert_eq!(missing(&w).await, Vec::<String>::new());
}

#[tokio::test]
async fn a_conflict_in_the_store_transaction_runs_it_again_with_no_second_embedder_call() {
    let w = World::new().await;
    let admin = w.db.admin().await;
    // The first two finishes of the embeddings record deadlock.
    admin
        .batch_execute(
            "create sequence public.forced_conflicts;
             grant usage on sequence public.forced_conflicts to public;
             create function public.force_conflict() returns trigger language plpgsql as $$
               begin
                 if new.status = 'succeeded' and new.stage = 'embeddings'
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
    let embedder = Script::new(100);

    let result = pipeline(&embedder)
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    assert!(result.is_complete(), "{result:?}");
    assert_eq!(embedder.calls().len(), 1, "no second embedder call");
    let ran: i64 = admin
        .query_one("select last_value from public.forced_conflicts", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(ran, 3, "the transaction ran three times");
    assert_eq!(missing(&w).await, Vec::<String>::new());
}

#[tokio::test]
async fn a_transaction_that_keeps_conflicting_fails_the_stage_and_stores_no_vector() {
    let w = World::new().await;
    let admin = w.db.admin().await;
    admin
        .batch_execute(
            "create function public.always_conflict() returns trigger language plpgsql as $$
               begin
                 if new.status = 'succeeded' and new.stage = 'embeddings' then
                   raise exception using errcode = '40P01', message = 'forced deadlock';
                 end if;
                 return new;
               end $$;
             create trigger always_conflict before update on gnomon.stage_record
               for each row execute function public.always_conflict();",
        )
        .await
        .unwrap();
    let embedder = Script::new(100);

    let result = pipeline(&embedder)
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    let StageReport::Failed(error) = embeddings(&result) else {
        panic!("{result:?}")
    };
    assert_eq!(error.code, "store.conflict");
    assert_eq!(missing(&w).await.len(), 3);
}

#[tokio::test]
async fn a_pipeline_without_an_embedder_runs_two_stages_and_one_that_gains_an_embedder_catches_up()
{
    let w = World::new().await;
    let without = Pipeline::new(models(), ontology()).with_timing(fast());
    let first = without.add_episode(&w.caller(), request(&w)).await.unwrap();
    assert_eq!(first.stages.len(), 2);
    assert!(first.is_complete(), "{first:?}");
    assert_eq!(missing(&w).await.len(), 3);

    let embedder = Script::new(100);
    let mut again = request(&w);
    again.id = Some(first.episode);
    let result = pipeline(&embedder)
        .add_episode(&w.caller(), again)
        .await
        .unwrap();

    assert!(result.is_complete(), "{result:?}");
    assert!(matches!(
        embeddings(&result),
        StageReport::Embeddings(write) if write.texts.len() == 3
    ));
    assert_eq!(missing(&w).await, Vec::<String>::new());
}

/// A chat model that refuses the Sentence call, which fails the stage for
/// good, and answers the rest as [`Chat`] does.
struct RefusesSentences;

impl ModelClient for RefusesSentences {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        if request.schema["properties"].get("sentences").is_some() {
            return Box::pin(async {
                Err(ModelError::Refused {
                    reason: "refused".into(),
                })
            });
        }
        Chat.complete(request)
    }
}

#[tokio::test]
async fn an_episode_whose_sentence_stage_failed_gains_no_embeddings_stage_from_a_retry() {
    let w = World::new().await;
    let refusing = Models::new(Arc::new(RefusesSentences), Arc::new(RefusesSentences)).with_budget(
        AttemptBudget {
            retries: 0,
            first_wait: Duration::ZERO,
            longest_wait: Duration::ZERO,
        },
    );
    let without = Pipeline::new(refusing, ontology()).with_timing(fast());
    let first = without.add_episode(&w.caller(), request(&w)).await.unwrap();
    let refused = StageReport::Failed(StageError {
        code: "model.refused".into(),
        status: None,
    });
    assert_eq!(first.stages[1].report, refused, "{first:?}");

    // The graph stage committed, and the Sentence stage did not.
    let embedder = Script::new(100);
    let mut again = request(&w);
    again.id = Some(first.episode);
    let result = pipeline(&embedder)
        .add_episode(&w.caller(), again)
        .await
        .unwrap();

    assert_eq!(result.stages[0].report, StageReport::Unchanged);
    assert_eq!(result.stages[1].report, refused);
    assert_eq!(*embeddings(&result), StageReport::Pending);
    assert!(embedder.calls().is_empty());
}

#[tokio::test]
async fn a_reply_with_the_wrong_number_of_vectors_fails_the_stage() {
    struct Short;
    impl Embedder for Short {
        fn max_batch(&self) -> usize {
            100
        }
        fn embed<'a>(&'a self, texts: &'a [String], _: InputKind) -> EmbedFuture<'a> {
            let vectors = texts.iter().skip(1).map(|t| vector_of(t)).collect();
            Box::pin(async move {
                Ok(Embedded {
                    vectors,
                    usage: None,
                })
            })
        }
    }
    let w = World::new().await;
    let pipeline = Pipeline::new(models(), ontology())
        .with_timing(fast())
        .with_embedder(Arc::new(Short));

    let result = pipeline
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    let StageReport::Failed(error) = embeddings(&result) else {
        panic!("{result:?}")
    };
    assert_eq!(error.code, "embedder.unexpected_response");
    assert_eq!(missing(&w).await.len(), 3, "nothing is stored");
}

#[tokio::test]
async fn the_stage_embeds_this_episodes_texts_and_leaves_the_rest_of_the_scope_to_maintain() {
    let w = World::new().await;
    // Texts of another Episode, with no vector.
    let other = w.episode(at(2024, 1, 1), None).await;
    for i in 0..30 {
        w.node(
            "company",
            other,
            ValidTime::UNKNOWN,
            json!({ "name": format!("Backlog {i}") }),
        )
        .await;
    }
    let embedder = Script::new(100);

    let result = pipeline(&embedder)
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    assert!(result.is_complete(), "{result:?}");
    // Only the texts of this Episode's Versions are embedded.
    assert_eq!(
        sorted(embedder.embedded_texts()),
        sorted(vec![
            "Acme Ltd".into(),
            "Jo's account".into(),
            "Jo's account owns Acme Ltd".into()
        ])
    );
    let left = missing(&w).await;
    assert_eq!(left.len(), 30, "{left:?}");
    assert!(left.iter().all(|t| t.starts_with("Backlog ")));
}

#[tokio::test]
async fn a_store_that_refuses_the_usage_counts_still_gets_the_embeddings_and_their_record() {
    let w = World::new().await;
    w.refuse_usage_counts().await;
    let embedder = Script::new(100);

    let result = pipeline(&embedder)
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    assert!(result.is_complete(), "{result:?}");
    assert_eq!(missing(&w).await, Vec::<String>::new());
    let records = w
        .caller()
        .stage_records(w.tenant, result.episode)
        .await
        .unwrap();
    assert!(records.iter().all(|r| r.usage.is_empty()), "{records:?}");
}

/// An embedder that, on its first call, erases the company Node whose name it
/// was asked to embed, as an Erasure running at the same time would.
struct ErasesWhileEmbedding {
    world: Arc<World>,
    done: std::sync::atomic::AtomicBool,
}

impl Embedder for ErasesWhileEmbedding {
    fn max_batch(&self) -> usize {
        100
    }

    fn embed<'a>(&'a self, texts: &'a [String], kind: InputKind) -> EmbedFuture<'a> {
        Box::pin(async move {
            if kind == InputKind::Document
                && !self.done.swap(true, std::sync::atomic::Ordering::SeqCst)
            {
                let id: uuid::Uuid = self
                    .world
                    .db
                    .admin()
                    .await
                    .query_one("select id from gnomon.node where kind = 'company'", &[])
                    .await
                    .unwrap()
                    .get(0);
                self.world.erase_node(gnomon::NodeId(id)).await;
            }
            Ok(Embedded {
                vectors: texts.iter().map(|t| vector_of(t)).collect(),
                usage: None,
            })
        })
    }
}

#[tokio::test]
async fn a_text_erased_after_the_listing_fails_the_stage_as_stale_and_a_retry_lists_again() {
    let w = Arc::new(World::new().await);
    let embedder = Arc::new(ErasesWhileEmbedding {
        world: w.clone(),
        done: std::sync::atomic::AtomicBool::new(false),
    });
    let pipeline = Pipeline::new(models(), ontology())
        .with_timing(fast())
        .with_embedder(embedder)
        .with_embed_budget(no_wait());

    let first = pipeline
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    // The Store refused a vector for a text that is gone. Nothing was stored,
    // and the stage is due again.
    let StageReport::Failed(error) = embeddings(&first) else {
        panic!("{first:?}")
    };
    assert_eq!(error.code, "embedding.stale");
    let records = w
        .caller()
        .stage_records(w.tenant, first.episode)
        .await
        .unwrap();
    let record = records.iter().find(|r| r.stage == "embeddings").unwrap();
    assert_eq!(record.status, StageStatus::Retry);
    let vectors: i64 =
        w.db.admin()
            .await
            .query_one("select count(*) from gnomon.embedding", &[])
            .await
            .unwrap()
            .get(0);
    assert_eq!(vectors, 0);

    // The retry lists what is left and embeds it.
    let mut again = request(&w);
    again.id = Some(first.episode);
    let second = pipeline.add_episode(&w.caller(), again).await.unwrap();
    assert!(second.is_complete(), "{second:?}");
    assert_eq!(missing(&w).await, Vec::<String>::new());
}

/// A spend cap is not sent again, though the budget has retries left, and the
/// stage record names it.
#[tokio::test]
async fn a_spend_cap_is_tried_once_and_the_stage_record_keeps_its_code() {
    let w = World::new().await;
    let embedder = Script::failing(100, |_| {
        Some(EmbedError::Status {
            status: 429,
            code: Some("insufficient_quota".into()),
            retry_after: None,
        })
    });

    let result = pipeline(&embedder)
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    let StageReport::Failed(error) = embeddings(&result) else {
        panic!("{result:?}")
    };
    assert_eq!(
        (error.code.as_str(), error.status),
        ("embedder.insufficient_quota", Some(429))
    );
    assert_eq!(embedder.calls().len(), 1);
}

/// The stage has time for the wait, so the budget's longest wait, here
/// nothing, does not bound what the endpoint asks for.
#[tokio::test]
async fn an_embed_call_waits_as_long_as_the_endpoint_asks() {
    let w = World::new().await;
    let embedder = Script::failing(100, |n| {
        (n == 0).then_some(EmbedError::Status {
            status: 429,
            code: None,
            retry_after: Some(Duration::from_secs(2)),
        })
    });

    let started = std::time::Instant::now();
    let result = pipeline(&embedder)
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    assert!(result.is_complete(), "{result:?}");
    assert_eq!(embedder.calls().len(), 2);
    assert!(started.elapsed() >= Duration::from_secs(2));
}
