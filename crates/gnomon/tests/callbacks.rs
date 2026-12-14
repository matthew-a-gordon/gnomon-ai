//! The callback adapters (#59, ADR-0016): a binding replaces the chat model,
//! the embedder or the reranker with a function in its own language, and
//! [`gnomon::callback`] turns that function into the role's trait.
//!
//! These tests put a Rust function where a binding would put a Python or JS
//! one. The model callback replays the recorded client of #27, so the
//! substituted role meets the contract the built-in adapters meet. Nothing
//! here needs a database, a key or a network.

#![allow(clippy::unwrap_used)]

use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gnomon::callback::{
    Callback, CallbackEmbedder, CallbackError, CallbackFuture, CallbackModel, CallbackReranker,
};
use gnomon::embed::{Embedder, InputKind};
use gnomon::model::{
    AttemptBudget, Author, Call, ChatRequest, Message, ModelClient, ModelError, ModelRequest,
    Models, RecordedClient, ReplyUsage,
};
use gnomon::pipeline::Callbacks;
use gnomon::rerank::{RerankError, Reranker};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::time::Instant;

/// A callback that a Rust closure answers, standing in for a binding's.
struct Function<F>(F);

impl<F> Callback for Function<F>
where
    F: Fn(Vec<Value>) -> CallbackFuture + Send + Sync,
{
    fn call(&self, arguments: Vec<Value>) -> CallbackFuture {
        (self.0)(arguments)
    }
}

fn callback(f: impl Fn(Vec<Value>) -> CallbackFuture + Send + Sync + 'static) -> Arc<dyn Callback> {
    Arc::new(Function(f))
}

/// A callback that gives `answers` in order and counts its calls.
fn scripted(answers: Vec<Result<Value, CallbackError>>) -> (Arc<dyn Callback>, Arc<AtomicUsize>) {
    let calls = Arc::new(AtomicUsize::new(0));
    let answers = Mutex::new(answers.into_iter());
    let counted = calls.clone();
    let callback = callback(move |_| {
        counted.fetch_add(1, Ordering::SeqCst);
        let answer = answers
            .lock()
            .unwrap()
            .next()
            .expect("the callback was called more than its script answers");
        Box::pin(async move { answer })
    });
    (callback, calls)
}

/// A callback that never returns.
fn stuck() -> Arc<dyn Callback> {
    callback(|_| Box::pin(std::future::pending()))
}

const DEADLINE: Duration = Duration::from_secs(5);

fn models(callback: Arc<dyn Callback>, retries: u32) -> Models {
    let client = Arc::new(CallbackModel::new(callback, DEADLINE));
    Models::new(client.clone(), client).with_budget(AttemptBudget {
        retries,
        first_wait: Duration::from_secs(1),
        longest_wait: Duration::from_secs(30),
    })
}

fn request() -> ChatRequest {
    ChatRequest::new(
        "Give the age.",
        "Ada is 36.",
        json!({"type": "object", "properties": {"age": {"type": "integer"}}}),
    )
}

/// The request a callback was given, back as a [`ModelRequest`]: it is the
/// request's JSON.
fn model_request(value: &Value) -> ModelRequest {
    ModelRequest {
        role: serde_json::from_value(value["role"].clone()).unwrap(),
        instructions: value["instructions"].as_str().unwrap().to_owned(),
        messages: value["messages"]
            .as_array()
            .unwrap()
            .iter()
            .map(|m| Message {
                author: match m["author"].as_str().unwrap() {
                    "user" => Author::User,
                    "assistant" => Author::Assistant,
                    other => panic!("no author {other}"),
                },
                text: m["text"].as_str().unwrap().to_owned(),
            })
            .collect(),
        schema: value["schema"].clone(),
    }
}

#[derive(Debug, Deserialize, PartialEq)]
struct Mentions {
    mentions: Vec<Mention>,
}

#[derive(Debug, Deserialize, PartialEq)]
struct Mention {
    name: String,
    kind: String,
}

#[tokio::test]
async fn a_model_callback_that_replays_the_recording_returns_the_recorded_reply() {
    let recordings = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/recordings/models");
    let recorded = Arc::new(RecordedClient::replay(recordings));
    let models = models(
        callback(move |arguments| {
            let recorded = recorded.clone();
            Box::pin(async move {
                assert_eq!(arguments.len(), 1, "the callback takes the request alone");
                let reply = recorded
                    .complete(&model_request(&arguments[0]))
                    .await
                    .unwrap();
                Ok(json!({ "text": reply.text }))
            })
        }),
        0,
    );
    // The request of the recorded client's own test (#27).
    let request = ChatRequest::new(
        "List every mention of a Node in the Episode, with its Kind.",
        "<episode>Ada joined Acme.</episode>",
        json!({
            "type": "object",
            "properties": {
                "mentions": {
                    "type": "array",
                    "items": {
                        "type": "object",
                        "properties": {
                            "name": {"type": "string", "minLength": 1},
                            "kind": {"type": "string", "enum": ["person", "company"]}
                        },
                        "required": ["name", "kind"]
                    }
                }
            },
            "required": ["mentions"]
        }),
    );

    let reply: Mentions = models.call(Call::MentionExtraction, request).await.unwrap();

    assert_eq!(
        reply.mentions,
        [("Ada", "person"), ("Acme", "company")].map(|(name, kind)| Mention {
            name: name.into(),
            kind: kind.into()
        })
    );
}

#[tokio::test]
async fn a_model_callback_gets_the_request_as_json_and_may_answer_with_a_string() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = seen.clone();
    let models = models(
        callback(move |arguments| {
            kept.lock().unwrap().push(arguments);
            Box::pin(async { Ok(json!(r#"{"age": 36}"#)) })
        }),
        0,
    );

    let reply: Value = models.call(Call::EdgeExtraction, request()).await.unwrap();

    assert_eq!(reply, json!({"age": 36}));
    let seen = seen.lock().unwrap();
    let request = &seen[0][0];
    assert_eq!(request["role"], "main");
    assert_eq!(request["instructions"], "Give the age.");
    assert_eq!(
        request["messages"],
        json!([{"author": "user", "text": "Ada is 36."}])
    );
    assert_eq!(request["schema"]["properties"]["age"]["type"], "integer");
}

#[tokio::test(start_paused = true)]
async fn an_error_raised_in_a_model_callback_is_retried_by_the_adapters_rules() {
    // A status of 429 or 5xx, and an error with no status, are transient.
    let (callback, calls) = scripted(vec![
        Err(CallbackError::Status(429)),
        Err(CallbackError::Raised("ConnectError".into())),
        Err(CallbackError::Status(503)),
        Ok(json!({"text": r#"{"age": 36}"#})),
    ]);
    let started = Instant::now();

    let reply: Value = models(callback, 3)
        .call(Call::EdgeExtraction, request())
        .await
        .unwrap();

    assert_eq!(reply, json!({"age": 36}));
    assert_eq!(calls.load(Ordering::SeqCst), 4);
    // Each wait is under 1, 2 and 4 seconds, in whole milliseconds here.
    assert!(started.elapsed() <= Duration::from_secs(1 + 2 + 4) + Duration::from_millis(10));
}

#[tokio::test(start_paused = true)]
async fn an_error_raised_in_a_model_callback_reaches_the_pipeline_as_a_typed_error() {
    let cases = [
        (
            CallbackError::Status(400),
            ModelError::Status {
                status: 400,
                code: None,
                retry_after: None,
            },
        ),
        (
            CallbackError::Refused("policy".into()),
            ModelError::Refused {
                reason: "policy".into(),
            },
        ),
        (
            CallbackError::NotJson,
            ModelError::UnexpectedResponse("the callback returned a value that is not JSON"),
        ),
    ];
    for (raised, expected) in cases {
        let (callback, calls) = scripted(vec![Err(raised)]);

        let failed = models(callback, 3)
            .call::<Value>(Call::EdgeExtraction, request())
            .await;

        assert_eq!(failed, Err(expected.clone()));
        assert!(!expected.is_transient());
        assert_eq!(
            calls.load(Ordering::SeqCst),
            1,
            "{expected:?} is not retried"
        );
    }

    // An error with no status is transient, and names only the error's
    // class, whose message could repeat the Episode.
    let (callback, _) = scripted(vec![Err(CallbackError::Raised("Value Error!\n".into()))]);
    let failed = models(callback, 0)
        .call::<Value>(Call::EdgeExtraction, request())
        .await;
    assert_eq!(
        failed,
        Err(ModelError::Network {
            reason: "the callback raised ValueError".into()
        })
    );
}

#[tokio::test(start_paused = true)]
async fn a_model_reply_of_the_wrong_shape_is_an_unexpected_response() {
    for reply in [json!(36), json!({"age": 36}), json!(null)] {
        let (callback, _) = scripted(vec![Ok(reply)]);
        let failed = models(callback, 3)
            .call::<Value>(Call::EdgeExtraction, request())
            .await;
        assert_eq!(
            failed,
            Err(ModelError::UnexpectedResponse(
                "the model callback returned neither a string nor an object with text"
            ))
        );
    }
}

#[tokio::test(start_paused = true)]
async fn a_model_callback_that_never_returns_is_cut_off_at_its_deadline() {
    let started = Instant::now();

    let failed = models(stuck(), 0)
        .call::<Value>(Call::EdgeExtraction, request())
        .await;

    assert_eq!(
        failed,
        Err(ModelError::Network {
            reason: "the callback did not return within its deadline of 5000 ms".into()
        })
    );
    assert_eq!(started.elapsed(), DEADLINE);
}

#[tokio::test(start_paused = true)]
async fn a_model_callback_cut_off_is_retried_within_the_budget() {
    let started = Instant::now();

    let failed = models(stuck(), 1)
        .call::<Value>(Call::EdgeExtraction, request())
        .await;

    assert!(matches!(failed, Err(ModelError::Network { .. })));
    let waited = started.elapsed() - DEADLINE * 2;
    assert!(
        waited <= Duration::from_secs(1) + Duration::from_millis(10),
        "{waited:?}"
    );
}

fn embedder(callback: Arc<dyn Callback>) -> CallbackEmbedder {
    CallbackEmbedder::new(callback, DEADLINE, NonZeroUsize::new(2).unwrap())
}

#[tokio::test]
async fn an_embedder_callback_gets_the_texts_and_their_kind() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = seen.clone();
    let embedder = embedder(callback(move |arguments| {
        kept.lock().unwrap().push(arguments);
        Box::pin(async { Ok(json!([[1.0, 0.0], [0.5, 0.5]])) })
    }));
    assert_eq!(embedder.max_batch(), 2);

    let texts = ["Ada".to_owned(), "Acme".to_owned()];
    let document = embedder.embed(&texts, InputKind::Document).await.unwrap();
    let query = embedder.embed(&texts, InputKind::Query).await.unwrap();

    assert_eq!(document.vectors, [vec![1.0, 0.0], vec![0.5, 0.5]]);
    assert_eq!(query, document);
    assert_eq!(document.usage, None);
    assert_eq!(
        *seen.lock().unwrap(),
        [
            vec![json!(["Ada", "Acme"]), json!("document")],
            vec![json!(["Ada", "Acme"]), json!("query")],
        ]
    );
}

#[tokio::test]
async fn an_embedder_callback_may_report_its_usage_with_the_vectors() {
    let texts = ["Ada".to_owned()];
    let (callback, _) = scripted(vec![
        Ok(json!({
            "vectors": [[1.0, 0.0]],
            "usage": {"model": "e", "input_tokens": 3, "output_tokens": 0, "cost_usd": null}
        })),
        Ok(json!({"vectors": [[1.0, 0.0]], "usage": null})),
    ]);
    let embedder = embedder(callback);

    let reported = embedder.embed(&texts, InputKind::Document).await.unwrap();
    let unreported = embedder.embed(&texts, InputKind::Document).await.unwrap();

    assert_eq!(reported.vectors, [vec![1.0, 0.0]]);
    assert_eq!(
        reported.usage,
        Some(ReplyUsage {
            model: Some("e".into()),
            input_tokens: 3,
            output_tokens: 0,
            cost_usd: None,
        })
    );
    assert_eq!(unreported.vectors, [vec![1.0, 0.0]]);
    assert_eq!(unreported.usage, None);
}

#[tokio::test(start_paused = true)]
async fn an_embedder_callback_error_is_typed_and_a_stuck_one_is_cut_off() {
    use gnomon::model::HttpError;
    let texts = ["Ada".to_owned()];
    for (answer, expected) in [
        (
            Err(CallbackError::Status(503)),
            HttpError::Status {
                status: 503,
                code: None,
                retry_after: None,
            },
        ),
        (
            Err(CallbackError::Raised("OSError".into())),
            HttpError::Network {
                reason: "the callback raised OSError".into(),
            },
        ),
        // A class's module path and an underscore are part of its name.
        (
            Err(CallbackError::Raised("socket.Read_Timeout".into())),
            HttpError::Network {
                reason: "the callback raised socket.Read_Timeout".into(),
            },
        ),
        (
            Ok(json!({"vectors": "no"})),
            HttpError::UnexpectedResponse(
                "the embedder callback returned no list of vectors of numbers",
            ),
        ),
    ] {
        let (callback, _) = scripted(vec![answer]);
        let failed = embedder(callback).embed(&texts, InputKind::Document).await;
        assert_eq!(failed, Err(expected));
    }

    let started = Instant::now();
    let failed = embedder(stuck()).embed(&texts, InputKind::Query).await;
    assert_eq!(
        failed,
        Err(HttpError::Network {
            reason: "the callback did not return within its deadline of 5000 ms".into()
        })
    );
    assert_eq!(started.elapsed(), DEADLINE);
}

fn reranker(callback: Arc<dyn Callback>) -> CallbackReranker {
    CallbackReranker::new(callback, DEADLINE)
}

#[tokio::test]
async fn a_reranker_callback_gets_the_query_and_documents_and_its_ranking_is_sorted() {
    let seen = Arc::new(Mutex::new(Vec::new()));
    let kept = seen.clone();
    let reranker = reranker(callback(move |arguments| {
        kept.lock().unwrap().push(arguments);
        Box::pin(async {
            Ok(json!([
                {"index": 0, "score": 0.1},
                {"index": 2, "score": 0.9},
                {"index": 1, "score": 0.5}
            ]))
        })
    }));
    let documents = ["a", "b", "c"].map(String::from);

    let ranked = reranker.rerank("q", &documents).await.unwrap();

    assert_eq!(
        ranked.iter().map(|r| r.index).collect::<Vec<_>>(),
        [2, 1, 0]
    );
    assert_eq!(ranked[0].score, 0.9);
    assert_eq!(
        *seen.lock().unwrap(),
        [vec![json!("q"), json!(["a", "b", "c"])]]
    );
}

#[tokio::test(start_paused = true)]
async fn a_reranker_callback_error_is_typed_and_a_stuck_one_is_cut_off() {
    use gnomon::model::HttpError;
    let documents = ["a", "b"].map(String::from);
    for (answer, expected) in [
        (
            Err(CallbackError::Status(429)),
            RerankError::Http(HttpError::Status {
                status: 429,
                code: None,
                retry_after: None,
            }),
        ),
        (
            Ok(json!([{"index": 2, "score": 1.0}])),
            RerankError::Http(HttpError::UnexpectedResponse(
                "the reranker callback returned no list of {index, score} for the documents",
            )),
        ),
    ] {
        let (callback, _) = scripted(vec![answer]);
        let failed = reranker(callback).rerank("q", &documents).await;
        assert_eq!(failed, Err(expected));
    }

    let started = Instant::now();
    let failed = reranker(stuck()).rerank("q", &documents).await;
    assert!(matches!(
        failed,
        Err(RerankError::Http(HttpError::Network { .. }))
    ));
    assert_eq!(started.elapsed(), DEADLINE);
}

#[test]
fn the_default_deadline_is_two_minutes() {
    assert_eq!(gnomon::callback::DEFAULT_DEADLINE, Duration::from_secs(120));
    assert_eq!(gnomon::callback::DEFAULT_EMBED_BATCH.get(), 64);
}

#[test]
fn callbacks_replace_a_role_when_any_one_of_the_three_is_a_function() {
    assert!(!Callbacks::default().any(), "the default replaces no role");
    let some_callback = || Some(stuck());
    for (role, callbacks) in [
        (
            "model",
            Callbacks {
                model: some_callback(),
                ..Callbacks::default()
            },
        ),
        (
            "embedder",
            Callbacks {
                embedder: some_callback(),
                ..Callbacks::default()
            },
        ),
        (
            "reranker",
            Callbacks {
                reranker: some_callback(),
                ..Callbacks::default()
            },
        ),
    ] {
        assert!(callbacks.any(), "only the {role} is a function");
    }
}
