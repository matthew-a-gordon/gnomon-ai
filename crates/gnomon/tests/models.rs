//! Seam 1 for the chat model roles (#27): a call by name reaches its role's
//! [`ModelClient`], and its reply comes back typed. A recorded client stands
//! in for the model, so nothing here needs a database, a key or a network.

#![allow(clippy::unwrap_used)]

#[path = "support/endpoint.rs"]
mod endpoint;

use std::collections::{BTreeMap, VecDeque};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};
use std::time::{Duration, SystemTime};

use gnomon::StageUsage;
use gnomon::config::{Config, process_env};
use gnomon::embed::{EmbedError, InputKind};
use gnomon::model::{
    AttemptBudget, Author, Call, ChatRequest, HttpError, Message, ModelClient, ModelError,
    ModelFuture, ModelReply, ModelRequest, ModelRole, Models, RECORD_FLAG, RecordedClient,
    ReplyUsage, UsageMeter,
};
use gnomon::pipeline::{Callbacks, Roles};
use gnomon::rerank::RerankError;
use serde::Deserialize;
use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::{TcpListener, TcpStream};
use tokio::time::Instant;

/// The recordings checked in beside this file.
fn recordings() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/recordings/models")
}

/// A model that gives scripted answers in order and keeps what it was sent.
#[derive(Default)]
struct Scripted {
    answers: Mutex<VecDeque<Result<ModelReply, ModelError>>>,
    sent: Mutex<Vec<ModelRequest>>,
}

impl Scripted {
    fn new(answers: impl IntoIterator<Item = Result<&'static str, ModelError>>) -> Arc<Scripted> {
        let answers = answers
            .into_iter()
            .map(|answer| answer.map(ModelReply::new));
        Arc::new(Scripted {
            answers: Mutex::new(answers.collect()),
            sent: Mutex::default(),
        })
    }

    /// As [`new`](Self::new), with replies given whole.
    fn replying(replies: impl IntoIterator<Item = ModelReply>) -> Arc<Scripted> {
        Arc::new(Scripted {
            answers: Mutex::new(replies.into_iter().map(Ok).collect()),
            sent: Mutex::default(),
        })
    }

    fn sent(&self) -> Vec<ModelRequest> {
        self.sent.lock().unwrap().clone()
    }
}

impl ModelClient for Scripted {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        self.sent.lock().unwrap().push(request.clone());
        let answer = self.answers.lock().unwrap().pop_front();
        Box::pin(async move { answer.expect("the model was sent more than its script answers") })
    }
}

fn model_request(input: &str) -> ModelRequest {
    ModelRequest {
        role: ModelRole::Main,
        instructions: "Name the Node.".into(),
        messages: vec![Message {
            author: Author::User,
            text: input.into(),
        }],
        schema: json!({"type": "object", "properties": {"name": {"type": "string"}}}),
    }
}

fn files(directory: &Path) -> usize {
    std::fs::read_dir(directory).map_or(0, |entries| entries.count())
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

fn mentions_request() -> ChatRequest {
    ChatRequest::new(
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
    )
}

#[tokio::test]
async fn a_call_to_the_main_role_returns_the_recorded_reply_as_its_type() {
    // To record it again, name the models in `GNOMON_MODELS__` variables.
    let client = Arc::new(RecordedClient::open(recordings(), || {
        let config = Config::from_value(json!({}), process_env().unwrap()).unwrap();
        Arc::new(Models::from_config(&config.models, |name| std::env::var(name).ok()).unwrap())
    }));
    let models = Models::new(client.clone(), client);

    let reply: Mentions = models
        .call(Call::MentionExtraction, mentions_request())
        .await
        .unwrap();

    assert_eq!(
        reply.mentions,
        [("Ada", "person"), ("Acme", "company")].map(|(name, kind)| Mention {
            name: name.into(),
            kind: kind.into()
        })
    );
}

#[tokio::test]
async fn a_missing_recording_fails_the_test_and_says_how_to_record_it() {
    let directory = tempfile::tempdir().unwrap();
    let client = RecordedClient::replay(directory.path());

    let failed = tokio::spawn(async move {
        // A test that expects an error must fail too, so this is no `Err`.
        let _ = client.complete(&model_request("Ada")).await;
    })
    .await
    .unwrap_err();

    let message = failed.into_panic().downcast::<String>().unwrap();
    for part in [
        "no recording",
        "main role",
        directory.path().to_str().unwrap(),
        "RecordedClient::open",
        "GNOMON_TEST_RECORD=1",
    ] {
        assert!(message.contains(part), "{part:?} is not in: {message}");
    }
}

#[tokio::test]
async fn a_recording_that_cannot_be_read_is_not_called_missing() {
    let directory = tempfile::tempdir().unwrap();
    let request = model_request("Ada");
    let recorder = RecordedClient::record(directory.path(), Scripted::new([Ok("{}")]));
    recorder.complete(&request).await.unwrap();
    let file = std::fs::read_dir(directory.path())
        .unwrap()
        .next()
        .unwrap()
        .unwrap()
        .path();
    std::fs::remove_file(&file).unwrap();
    std::fs::create_dir(&file).unwrap();
    let client = RecordedClient::replay(directory.path());

    let failed = tokio::spawn(async move {
        let _ = client.complete(&request).await;
    })
    .await
    .unwrap_err();

    let message = failed.into_panic().downcast::<String>().unwrap();
    assert!(message.contains("cannot be read"), "{message}");
}

#[tokio::test]
async fn a_recording_is_found_by_role_prompt_and_schema_alone() {
    let directory = tempfile::tempdir().unwrap();
    let first = model_request("Ada");
    let mut other_role = first.clone();
    other_role.role = ModelRole::Small;
    let mut other_instructions = first.clone();
    other_instructions.instructions = "Name the Edge.".into();
    let other_input = model_request("Acme");
    let mut other_schema = first.clone();
    other_schema.schema["required"] = json!(["name"]);
    let requests = [
        first,
        other_role,
        other_instructions,
        other_input,
        other_schema,
    ];
    let replies = ["0", "1", "2", "3", "4"];

    let recorder = RecordedClient::record(directory.path(), Scripted::new(replies.map(Ok)));
    for request in &requests {
        recorder.complete(request).await.unwrap();
    }

    assert_eq!(files(directory.path()), requests.len());
    let replay = RecordedClient::replay(directory.path());
    for (request, reply) in requests.iter().zip(replies) {
        assert_eq!(replay.complete(request).await.unwrap().text, reply);
    }
}

#[tokio::test]
async fn recording_again_replaces_the_stored_reply_and_stores_no_failure() {
    let directory = tempfile::tempdir().unwrap();
    let request = model_request("Ada");
    for reply in ["old", "new"] {
        let live = Scripted::new([Err(network()), Ok(reply)]);
        let recorder = RecordedClient::record(directory.path(), live.clone());
        let failed = recorder.complete(&request).await;
        assert_eq!(failed, Err(network()));
        assert_eq!(recorder.complete(&request).await.unwrap().text, reply);
        // The replay gives one reply to one request, so the recording run
        // sees the same one again.
        assert_eq!(recorder.complete(&request).await.unwrap().text, reply);
        assert_eq!(live.sent().len(), 2);
    }

    let replay = RecordedClient::replay(directory.path());
    assert_eq!(replay.complete(&request).await.unwrap().text, "new");
}

/// Run by the next test in a process of its own, where it can set the flag.
/// On its own it does nothing.
#[tokio::test]
async fn child_opens_a_recorded_client() {
    let Some(directory) = std::env::var_os("CHILD_RECORDINGS") else {
        return;
    };
    let client = RecordedClient::open(directory, || {
        Scripted::new([Ok("live")]) as Arc<dyn ModelClient>
    });
    let reply = client.complete(&model_request("Ada")).await.unwrap();
    println!("reply: {}", reply.text);
}

#[tokio::test]
async fn only_the_environment_flag_makes_an_opened_client_record_again() {
    let directory = tempfile::tempdir().unwrap();
    RecordedClient::record(directory.path(), Scripted::new([Ok("stored")]))
        .complete(&model_request("Ada"))
        .await
        .unwrap();
    let reply_with = |flag: Option<&str>| {
        let mut child = Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", "child_opens_a_recorded_client", "--nocapture"])
            .env("CHILD_RECORDINGS", directory.path())
            .env_remove(RECORD_FLAG);
        if let Some(flag) = flag {
            child.env(RECORD_FLAG, flag);
        }
        let output = child.output().unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(output.status.success(), "{text}");
        let (_, reply) = text.split_once("reply: ").expect("the child replied");
        reply.lines().next().unwrap().to_owned()
    };

    assert_eq!(reply_with(None), "stored");
    assert_eq!(reply_with(Some("0")), "stored");
    assert_eq!(reply_with(Some("1")), "live");
    assert_eq!(reply_with(None), "live");
}

/// A request whose reply has an age from 0 to 150.
fn age_request() -> ChatRequest {
    ChatRequest::new(
        "Give the age.",
        "Ada is 36.",
        json!({
            "type": "object",
            "properties": {"age": {"type": "integer", "minimum": 0, "maximum": 150}},
            "required": ["age"]
        }),
    )
}

fn seconds(seconds: u64) -> Duration {
    Duration::from_secs(seconds)
}

fn network() -> ModelError {
    ModelError::Network {
        reason: "timed out".into(),
    }
}

fn status(status: u16) -> ModelError {
    ModelError::Status {
        status,
        code: None,
        retry_after: None,
    }
}

#[tokio::test]
async fn each_call_goes_to_its_role_unless_the_configuration_names_another() {
    use ModelRole::{Main, Small};
    // The table of calls in #23.
    let calls = [
        (Call::MentionExtraction, Main),
        (Call::ResolutionJudgement, Main),
        (Call::NodePropertyExtraction, Small),
        (Call::EdgeExtraction, Main),
        (Call::RepeatJudgement, Main),
        (Call::ContradictionLabelling, Main),
        (Call::Sentence, Small),
        (Call::NodeSummary, Small),
        (Call::CommunitySummary, Main),
    ];
    for (call, role) in calls {
        let other = if role == Main { Small } else { Main };
        for (overrides, expected) in [
            (BTreeMap::new(), role),
            (BTreeMap::from([(call, other)]), other),
        ] {
            let (main, small) = (Scripted::new([Ok("{}")]), Scripted::new([Ok("{}")]));
            let models = Models::new(main.clone(), small.clone()).with_call_roles(overrides);

            let request = ChatRequest::new("", "", json!({"type": "object"}));
            let _: Value = models.call(call, request).await.unwrap();

            let (used, unused) = if expected == Main {
                (main, small)
            } else {
                (small, main)
            };
            assert_eq!(used.sent()[0].role, expected, "{call:?}");
            assert!(unused.sent().is_empty(), "{call:?}");
        }
    }
}

/// A model that fails as often as its errors say and then replies `{}`, and
/// keeps when each request came.
struct Failing {
    errors: Mutex<VecDeque<ModelError>>,
    came: Mutex<Vec<Instant>>,
}

impl ModelClient for Failing {
    fn complete<'a>(&'a self, _: &'a ModelRequest) -> ModelFuture<'a> {
        self.came.lock().unwrap().push(Instant::now());
        let error = self.errors.lock().unwrap().pop_front();
        Box::pin(async move { error.map_or_else(|| Ok(ModelReply::new("{}")), Err) })
    }
}

/// The waits of one call whose first four attempts fail, under `budget`.
async fn waits(budget: AttemptBudget) -> Vec<Duration> {
    let model = Arc::new(Failing {
        errors: Mutex::new([network(), status(429), status(503), ModelError::CutOff].into()),
        came: Mutex::default(),
    });
    let models = Models::new(model.clone(), model.clone()).with_budget(budget);
    let reply: Value = models
        .call(Call::MentionExtraction, any_object())
        .await
        .unwrap();
    assert_eq!(reply, json!({}));
    let came = model.came.lock().unwrap();
    came.windows(2).map(|pair| pair[1] - pair[0]).collect()
}

/// Full jitter: each wait is anywhere from nothing to its bound, which doubles
/// up to the longest wait.
#[tokio::test(start_paused = true)]
async fn a_transient_failure_is_retried_after_a_random_wait_under_a_bound_that_doubles() {
    let budget = AttemptBudget {
        retries: 4,
        first_wait: seconds(1),
        longest_wait: seconds(3),
    };
    let mut runs = Vec::new();
    for _ in 0..200 {
        runs.push(waits(budget).await);
    }

    assert_ne!(runs[0], runs[1], "the same failures, the same waits");
    for (retry, bound) in [1, 2, 3, 3].map(seconds).into_iter().enumerate() {
        let seen = runs.iter().map(|run| run[retry]);
        let (least, most) = (seen.clone().min().unwrap(), seen.max().unwrap());
        // The paused clock counts in whole milliseconds. 200 waits that leave
        // either quarter of the range empty happen once in 10^24 runs.
        assert!(
            most <= bound + Duration::from_millis(2) && most > bound * 3 / 4,
            "retry {retry}: {most:?}"
        );
        assert!(least < bound / 4, "retry {retry}: {least:?}");
    }
}

#[tokio::test(start_paused = true)]
async fn a_transient_failure_is_returned_once_the_attempt_budget_is_spent() {
    for error in [
        network(),
        ModelError::CutOff,
        status(429),
        status(500),
        status(529),
    ] {
        let model = Scripted::new(vec![Err(error.clone()); 3]);
        let models = Models::new(model.clone(), model.clone()).with_budget(AttemptBudget {
            retries: 2,
            ..AttemptBudget::default()
        });

        let failed = models
            .call::<Value>(Call::EdgeExtraction, age_request())
            .await;

        assert_eq!(failed, Err(error));
        assert_eq!(model.sent().len(), 3);
    }
}

#[tokio::test(start_paused = true)]
async fn a_refusal_or_a_refused_request_is_never_retried() {
    let refusal = ModelError::Refused {
        reason: "cyber".into(),
    };
    assert!(refusal.to_string().contains("cyber"));
    for error in [
        refusal,
        status(400),
        status(401),
        status(307),
        ModelError::UnexpectedResponse("it is not JSON"),
    ] {
        let model = Scripted::new([Err(error.clone())]);
        let models = Models::new(model.clone(), model.clone());

        let started = Instant::now();
        let failed = models
            .call::<Value>(Call::EdgeExtraction, age_request())
            .await;

        assert_eq!(failed, Err(error));
        assert_eq!(started.elapsed(), seconds(0));
        assert_eq!(model.sent().len(), 1);
    }
}

#[tokio::test]
async fn a_reply_that_breaks_a_bound_is_repaired_once_with_the_violation() {
    let model = Scripted::new([Ok(r#"{"age": 151}"#), Ok(r#"{"age": 36}"#)]);
    let models = Models::new(model.clone(), model.clone());

    let reply: Value = models
        .call(Call::EdgeExtraction, age_request())
        .await
        .unwrap();

    assert_eq!(reply, json!({"age": 36}));
    let sent = model.sent();
    assert_eq!(sent.len(), 2);
    let repair = &sent[1];
    assert_eq!(repair.messages[0], sent[0].messages[0]);
    assert_eq!(
        repair.messages[1],
        Message {
            author: Author::Assistant,
            text: r#"{"age": 151}"#.into()
        }
    );
    assert_eq!(repair.messages[2].author, Author::User);
    assert!(
        repair.messages[2].text.contains("/age must be at most 150"),
        "{}",
        repair.messages[2].text
    );
    assert_eq!(repair.messages.len(), 3);
}

#[tokio::test]
async fn a_repair_that_breaks_a_bound_too_fails_the_call() {
    let model = Scripted::new([Ok(r#"{"age": 151}"#), Ok(r#"{"age": -1}"#)]);
    let models = Models::new(model.clone(), model.clone());

    let failed = models
        .call::<Value>(Call::EdgeExtraction, age_request())
        .await;

    let violation = "/age must be at least 0".to_owned();
    assert_eq!(failed, Err(ModelError::InvalidReply { violation }));
    assert_eq!(model.sent().len(), 2);
}

#[tokio::test(start_paused = true)]
async fn a_call_and_its_repair_share_one_attempt_budget() {
    let model = Scripted::new([
        Err(network()),
        Ok(r#"{"age": 151}"#),
        Err(ModelError::CutOff),
    ]);
    let models = Models::new(model.clone(), model.clone()).with_budget(AttemptBudget {
        retries: 1,
        ..AttemptBudget::default()
    });

    let failed = models
        .call::<Value>(Call::EdgeExtraction, age_request())
        .await;

    assert_eq!(failed, Err(ModelError::CutOff));
    assert_eq!(model.sent().len(), 3);
}

#[tokio::test]
async fn an_empty_reply_is_repaired_with_no_empty_turn() {
    let model = Scripted::new([Ok(" "), Ok(r#"{"age": 36}"#)]);
    let models = Models::new(model.clone(), model.clone());

    let _: Value = models
        .call(Call::EdgeExtraction, age_request())
        .await
        .unwrap();

    let authors: Vec<_> = model.sent()[1].messages.iter().map(|m| m.author).collect();
    assert_eq!(authors, [Author::User, Author::User]);
}

/// Every keyword of the profile of ADR-0002 that a reply is checked against,
/// each with a value that satisfies it and one that breaks it. A violation
/// is logged and so repeats nothing the model wrote.
#[tokio::test]
async fn a_reply_is_checked_against_the_schema_it_was_asked_for() {
    let cases = [
        (
            json!({"minimum": 2}),
            json!(2),
            json!(1),
            "must be at least 2",
        ),
        (
            json!({"maximum": 2.5}),
            json!(2.5),
            json!(3),
            "must be at most 2.5",
        ),
        (
            json!({"exclusiveMinimum": 2}),
            json!(2.1),
            json!(2),
            "must be more than 2",
        ),
        (
            json!({"exclusiveMaximum": 2}),
            json!(1),
            json!(2.0),
            "must be less than 2",
        ),
        (
            json!({"minimum": 0}),
            json!(-0.0),
            json!(-1),
            "must be at least 0",
        ),
        // 2^53 and 2^53 + 1 are one f64.
        (
            json!({"maximum": 9007199254740992_i64}),
            json!(9007199254740992_i64),
            json!(9007199254740993_i64),
            "must be at most 9007199254740992",
        ),
        // A length counts characters. "é" is two bytes.
        (
            json!({"maxLength": 2}),
            json!("éé"),
            json!("secret"),
            "must be at most 2 characters long",
        ),
        (
            json!({"minLength": 2}),
            json!("ab"),
            json!("é"),
            "must be at least 2 characters long",
        ),
        (
            json!({"maxItems": 1}),
            json!([1]),
            json!([1, 2]),
            "must have at most 1 items",
        ),
        (
            json!({"minItems": 2}),
            json!([1, 2]),
            json!([1]),
            "must have at least 2 items",
        ),
        (
            json!({"type": "integer"}),
            json!(2.0),
            json!(2.5),
            "must be of type integer",
        ),
        (
            json!({"type": ["string", "null"]}),
            json!(null),
            json!(1),
            "must be of type string or null",
        ),
        (
            json!({"enum": ["a", 1]}),
            json!(1.0),
            json!("secret"),
            "must be one of [\"a\",1]",
        ),
        (
            json!({"const": "a"}),
            json!("a"),
            json!("secret"),
            "must be \"a\"",
        ),
        (
            json!({"anyOf": [{"type": "null"}, {"type": "string", "maxLength": 1}]}),
            json!("a"),
            json!("secret"),
            "fits none of its anyOf schemas: (/a~1b/0 must be of type null) or \
             (/a~1b/0 must be at most 1 characters long)",
        ),
        (
            json!({"type": "object", "properties": {"minimum": {"type": "string"}}, "required": ["minimum"]}),
            json!({"minimum": "a"}),
            json!({}),
            "must have the property \"minimum\"",
        ),
        (
            json!({"type": "object", "properties": {"a": {}}, "additionalProperties": false}),
            json!({}),
            json!({"secret": 1}),
            "must have only the properties its schema names",
        ),
    ];
    for (schema, fits, breaks, violation) in cases {
        let request = || {
            ChatRequest::new(
                "",
                "",
                json!({
                    "type": "object",
                    "properties": {"a/b": {"type": "array", "items": schema}}
                }),
            )
        };
        let reply = |value: &Value| json!({"a/b": [value]}).to_string();
        let answer = |value: &Value| Ok(ModelReply::new(reply(value)));

        let model = Arc::new(Scripted {
            answers: Mutex::new(VecDeque::from([answer(&fits)])),
            sent: Mutex::default(),
        });
        let models = Models::new(model.clone(), model);
        let got: Value = models.call(Call::EdgeExtraction, request()).await.unwrap();
        assert_eq!(got, json!({"a/b": [fits]}));

        let model = Arc::new(Scripted {
            answers: Mutex::new(VecDeque::from([answer(&breaks), answer(&breaks)])),
            sent: Mutex::default(),
        });
        let models = Models::new(model.clone(), model);
        let failed = models.call::<Value>(Call::EdgeExtraction, request()).await;
        let violation = format!("/a~1b/0 {violation}");
        assert!(!violation.contains("secret"));
        assert_eq!(failed, Err(ModelError::InvalidReply { violation }));
    }
}

#[tokio::test]
async fn a_reply_that_is_not_json_or_not_its_type_is_not_repeated_in_the_error() {
    for (reply, violation) in [
        ("secret", "the reply must be JSON and nothing else"),
        (
            r#"{"mentions": "secret"}"#,
            "the reply does not fit the type the call returns",
        ),
    ] {
        let model = Scripted::new([Ok(reply), Ok(reply)]);
        let models = Models::new(model.clone(), model);
        let request = ChatRequest::new("", "", json!({"type": "object"}));

        let failed = models
            .call::<Mentions>(Call::MentionExtraction, request)
            .await;

        let violation = violation.to_owned();
        assert_eq!(failed, Err(ModelError::InvalidReply { violation }));
    }
}

/// The one repair must fix every violation, and the model may never have seen
/// the bounds. Only the limits on a repair's length leave any out.
#[tokio::test]
async fn a_repair_is_told_every_violation_within_the_limits() {
    let schema = json!({
        "type": "object",
        "properties": {
            "age": {"anyOf": [{"type": "integer", "maximum": 150}, {"type": "null"}]},
            "kind": {"type": "string"},
            "names": {"type": "array", "maxItems": 1, "items": {"type": "string", "minLength": 2}}
        },
        "required": ["age", "kind"]
    });
    let model = Scripted::new([
        Ok(r#"{"age": 151, "names": ["a", "b"]}"#),
        Ok(r#"{"age": 36, "kind": "person"}"#),
    ]);
    let models = Models::new(model.clone(), model.clone());

    let _: Value = models
        .call(Call::EdgeExtraction, ChatRequest::new("", "", schema))
        .await
        .unwrap();

    let repair = &model.sent()[1].messages[2].text;
    for violation in [
        "the reply must have the property \"kind\"",
        "/age must be at most 150",
        "/age must be of type null",
        "/names must have at most 1 items",
        "/names/0 must be at least 2 characters long",
        "/names/1 must be at least 2 characters long",
    ] {
        assert!(
            repair.contains(violation),
            "{violation} is not in: {repair}"
        );
    }
}

/// Sends `reply`, which must break `schema`, and returns what the repair is
/// told.
async fn repair(schema: Value, reply: Value) -> String {
    let answer = || ModelReply::new(reply.to_string());
    let model = Scripted::replying([answer(), answer()]);
    let models = Models::new(model.clone(), model.clone());
    let got = models
        .call::<Value>(Call::EdgeExtraction, ChatRequest::new("", "", schema))
        .await;
    assert!(
        matches!(got, Err(ModelError::InvalidReply { .. })),
        "{got:?}"
    );
    model.sent()[1].messages[2].text.clone()
}

/// Sends `reply`, which must fit `schema`, and returns it as the call does.
async fn accepted(schema: Value, reply: &'static str) -> Value {
    let model = Scripted::new([Ok(reply)]);
    let models = Models::new(model.clone(), model);
    models
        .call(Call::EdgeExtraction, ChatRequest::new("", "", schema))
        .await
        .unwrap()
}

#[track_caller]
fn assert_names(repair: &str, violation: &str) {
    assert!(
        repair.contains(violation),
        "{violation} is not in: {repair}"
    );
}

/// Anthropic is never sent a bound, so one that the repair does not name has
/// to be guessed.
#[tokio::test]
async fn a_long_enum_in_an_any_of_does_not_hide_a_broken_bound() {
    let names: Vec<String> = (0..60).map(|i| format!("name{i:05}")).collect();
    let schema = json!({"type": "object", "properties": {"value": {
        "anyOf": [{"enum": names}, {"type": "integer", "maximum": 150}]
    }}});

    let repair = repair(schema, json!({"value": 151})).await;

    assert_names(&repair, "/value must be at most 150");
}

/// The reply was written for the last of these, and breaks only its bound.
#[tokio::test]
async fn the_other_schemas_of_an_any_of_do_not_hide_a_broken_bound() {
    let event = |kind: &str, first: &str, second: &str| {
        json!({
            "type": "object",
            "properties": {
                "kind": {"const": kind},
                first: {"type": "string"},
                second: {"type": "string"}
            },
            "required": ["kind", first, second]
        })
    };
    let mut events = vec![
        event("appointment", "appointed_by", "appointed_on"),
        event("registration", "registered_by", "registered_on"),
        event("cancellation", "cancelled_by", "cancelled_on"),
    ];
    let measurement = json!({
        "type": "object",
        "properties": {"kind": {"const": "measurement"}, "value": {"type": "number", "maximum": 100}},
        "required": ["kind", "value"]
    });
    let reply = json!({"event_payload": {"kind": "measurement", "value": 101}});
    for more in [0, 20] {
        for i in 0..more {
            let kind = format!("event_number_{i}");
            events.push(event(&kind, "requested_by", "requested_on"));
        }
        let mut schemas = events.clone();
        schemas.push(measurement.clone());
        let schema = json!({"type": "object", "properties": {"event_payload": {"anyOf": schemas}}});

        let repair = repair(schema, reply.clone()).await;

        assert_names(&repair, "/event_payload/value must be at most 100");
        assert!(repair.len() < 700, "{repair}");
    }
}

#[tokio::test]
async fn one_array_does_not_hide_another_broken_rule() {
    let title = json!({"type": "string", "maxLength": 5});
    let of = |items: Value| {
        json!({"type": "object", "properties": {
            "ages": {"type": "array", "items": items},
            "title": title
        }})
    };

    let ages = of(json!({"type": "integer", "maximum": 150}));
    let repair_of_ages = repair(ages, json!({"ages": vec![151; 20], "title": "Doctor"})).await;
    assert_names(&repair_of_ages, "/ages/0 must be at most 150");
    assert_names(&repair_of_ages, "/title must be at most 5 characters long");
    assert_names(&repair_of_ages, "; and 1 more");

    // Each element breaks several rules.
    let objects = of(json!({"type": "object", "required": ["a", "b", "c", "d", "e"]}));
    let reply = json!({"ages": vec![json!({}); 20], "title": "Doctor"});
    let repair_of_objects = repair(objects, reply).await;
    assert_names(
        &repair_of_objects,
        "/title must be at most 5 characters long",
    );

    // All but the last element break the same bound of an `anyOf`.
    let either = of(json!({"anyOf": [
        {"type": "integer", "maximum": 150},
        {"type": "string", "maxLength": 3}
    ]}));
    let mut ages = vec![json!(151); 20];
    ages.push(json!("young"));
    let repair_of_either = repair(either, json!({"ages": ages, "title": "Doctor"})).await;
    for violation in [
        "/ages/0 must be at most 150",
        "/ages/20 must be at most 3 characters long",
        "/title must be at most 5 characters long",
    ] {
        assert_names(&repair_of_either, violation);
    }
}

#[tokio::test]
async fn a_deep_or_long_place_does_not_hide_a_broken_bound() {
    let property = "property_of_21_letters";
    for other in [
        json!({"type": "null"}),
        json!({"type": "object", "properties": {"kind": {}}, "required": ["kind"]}),
    ] {
        let mut schema = json!({"type": "integer", "maximum": 100});
        let mut reply = json!(101);
        for _ in 0..30 {
            schema = json!({
                "type": "object",
                "properties": {property: {"anyOf": [other, schema]}}
            });
            reply = json!({property: reply});
            let deep = repair(schema.clone(), reply.clone()).await;
            assert_names(&deep, "must be at most 100");
            assert!(deep.len() < 700, "{deep}");
        }
    }

    let name = format!("{}_value", "long".repeat(200));
    let schema = json!({"type": "object", "properties": {&name: {"maximum": 100}}});
    let long = repair(schema, json!({name: 101})).await;
    assert_names(&long, "_value must be at most 100");
    assert!(long.len() < 700, "{long}");
}

/// Other schemas of an `anyOf` are not nearer because the reply leaves out a
/// required property, or has another of the wrong type.
#[tokio::test]
async fn a_bound_is_named_though_the_reply_breaks_its_schema_in_another_way() {
    let names: Vec<String> = (0..60).map(|i| format!("name{i:05}")).collect();
    let measurement = json!({
        "type": "object",
        "properties": {
            "kind": {"const": "measurement"},
            "value": {"type": "number", "maximum": 100},
            "unit": {"type": "string"}
        },
        "required": ["value", "unit"]
    });
    let mut events: Vec<Value> = (0..20)
        .map(|i| {
            let kind = json!({"const": format!("event_number_{i}")});
            json!({"type": "object", "properties": {"kind": kind}, "required": ["kind"]})
        })
        .collect();
    events.push(measurement.clone());
    for (schemas, payload) in [
        (json!([{"enum": names}, measurement]), json!({"value": 101})),
        (json!(events), json!({"kind": "measurement", "value": 101})),
        (
            json!(events),
            json!({"kind": "measurement", "value": 101, "unit": 1}),
        ),
    ] {
        let schema = json!({"type": "object", "properties": {"event_payload": {"anyOf": schemas}}});
        let repair = repair(schema, json!({"event_payload": payload})).await;
        assert_names(&repair, "/event_payload/value must be at most 100");
    }
}

/// The reply was written for the second schema, and the first is open.
#[tokio::test]
async fn a_bound_inside_an_any_of_is_not_hidden_by_one_beside_it() {
    let place = json!({
        "type": "object",
        "properties": {"lat": {"type": "number", "maximum": 100}},
        "anyOf": [
            {"properties": {"city": {"type": "string"}}},
            {
                "properties": {"lat": {"maximum": 90}, "lon": {"type": "number"}},
                "required": ["lat", "lon"]
            }
        ]
    });
    let schema = json!({"type": "object", "properties": {"place": place}});

    let repair = repair(schema, json!({"place": {"lat": 101, "lon": 1}})).await;

    assert_names(&repair, "/place/lat must be at most 100");
    assert_names(&repair, "/place/lat must be at most 90");
}

/// The model was sent a shape and may not have been sent a bound.
#[tokio::test]
async fn many_missing_properties_do_not_hide_a_broken_bound() {
    let names: Vec<String> = (0..25).map(|i| format!("property{i:02}")).collect();
    let schema = json!({
        "type": "object",
        "properties": {"title": {"type": "string", "maxLength": 5}},
        "required": names
    });
    let either = json!({"type": "object", "properties": {
        "either": {"anyOf": [schema, {"type": "null"}]}
    }});

    let alone = repair(schema, json!({"title": "Doctor"})).await;
    let inside = repair(either, json!({"either": {"title": "Doctor"}})).await;

    assert_names(&alone, "/title must be at most 5 characters long");
    assert_names(&inside, "/either/title must be at most 5 characters long");
}

/// The Store refuses a property the Kind does not have, and a Kind cannot
/// close itself.
#[tokio::test]
async fn a_reply_with_a_property_its_kind_does_not_have_is_repaired() {
    let kind = json!({"type": "object", "properties": {"age": {"type": "integer"}}});
    let repair_of_kind = repair(kind, json!({"age": 36, "nickname": "A"})).await;
    let closed = "the reply must have only the properties its schema names";
    assert_names(&repair_of_kind, closed);

    let none = json!({"type": "object", "properties": {}, "required": []});
    assert_names(&repair(none, json!({"nickname": "A"})).await, closed);

    // Each schema of an `anyOf` takes its own properties and those beside it.
    let either = json!({
        "type": "object",
        "properties": {"age": {"type": "integer"}},
        "anyOf": [{"properties": {"b": {}}, "required": ["b"]}, {"properties": {"c": {}}}]
    });
    for reply in [r#"{"age":36,"b":1}"#, r#"{"age":36,"c":1}"#] {
        let model = Scripted::new([Ok(reply)]);
        let models = Models::new(model.clone(), model);
        let request = ChatRequest::new("", "", either.clone());
        let got: Value = models.call(Call::EdgeExtraction, request).await.unwrap();
        assert_eq!(got.to_string(), reply);
    }
    let repair_of_either = repair(either, json!({"age": 36, "b": 1, "c": 1})).await;
    assert_names(&repair_of_either, closed);

    // One that its schema closes takes only its own.
    let own = json!({
        "type": "object",
        "properties": {"a": {}},
        "anyOf": [{"properties": {"b": {}}, "additionalProperties": false}]
    });
    assert_names(&repair(own, json!({"a": 1, "b": 1})).await, closed);
}

/// The Store refuses a property the Kind does not have. Inside a property's
/// value, it accepts an object with a property its schema does not name, and
/// one whose properties are named both beside an `anyOf` and inside it.
#[tokio::test]
async fn a_reply_may_have_other_properties_unless_its_schema_closes_the_object() {
    let home = json!({
        "type": "object",
        "properties": {"a": {"type": "string"}},
        "anyOf": [
            {"properties": {"b": {"type": "string"}}, "required": ["b"]},
            {"properties": {"c": {"type": "string"}}, "required": ["c"]}
        ]
    });
    let schema = json!({"type": "object", "properties": {"home": home}});
    let reply = r#"{"home":{"a":"1","c":"2","d":"3"}}"#;
    let model = Scripted::new([Ok(reply)]);
    let models = Models::new(model.clone(), model);

    let got: Value = models
        .call(
            Call::EdgeExtraction,
            ChatRequest::new("", "", schema.clone()),
        )
        .await
        .unwrap();

    assert_eq!(got.to_string(), reply);

    let closed = "must have only the properties its schema names";
    let top = repair(schema, json!({"home": {"a": "1", "c": "2"}, "d": "3"})).await;
    assert_names(&top, &format!("the reply {closed}"));
    let home = json!({"type": "object", "properties": {"a": {}}, "additionalProperties": false});
    let schema = json!({"type": "object", "properties": {"home": home}});
    let inside = repair(schema, json!({"home": {"a": "1", "d": "3"}})).await;
    assert_names(&inside, &format!("/home {closed}"));
}

/// A long enum could otherwise be repeated for each element of a long reply.
#[tokio::test]
async fn a_long_reply_with_many_violations_gets_a_short_repair() {
    let names: Vec<String> = (0..2_000).map(|i| format!("name{i}")).collect();
    let schema = json!({"type": "object", "properties": {"names": {
        "type": "array",
        "items": {"anyOf": [{"enum": names}, {"type": "null"}]}
    }}});
    let reply = json!({"names": vec![1; 2_000]}).to_string();
    let answer = || Ok(ModelReply::new(reply.clone()));
    let model = Arc::new(Scripted {
        answers: Mutex::new(VecDeque::from([answer(), answer()])),
        sent: Mutex::default(),
    });
    let models = Models::new(model.clone(), model.clone());

    let failed = models
        .call::<Value>(Call::EdgeExtraction, ChatRequest::new("", "", schema))
        .await;

    let Err(ModelError::InvalidReply { violation }) = failed else {
        panic!("the reply was taken: {failed:?}");
    };
    assert!(violation.len() < 20_000, "{} bytes", violation.len());
    assert!(violation.starts_with("/names/0 fits none"), "{violation}");
    assert!(violation.ends_with("; and 1980 more"), "{violation}");
    assert_names(&violation, "(/names/0 must be of type null)");
    assert!(model.sent()[1].messages[2].text.len() < 20_000);
}

/// The models of a configuration whose roles are both Anthropic's API at
/// `base_url`, with a key, built as a deployment builds them.
fn configured(base_url: &str) -> Models {
    let role = json!({
        "adapter": "anthropic",
        "base_url": base_url,
        "model": "claude-opus-5-5",
        "api_key_env": "MODEL_KEY"
    });
    let config = Config::from_value(json!({"models": {"main": role, "small": role}}), []).unwrap();
    Models::from_config(&config.models, |_| Some("sk-secret".to_owned())).unwrap()
}

/// Answers the next request `vendor` gets with `response`.
async fn answer_once(vendor: &TcpListener, response: &str) {
    let (stream, _) = vendor.accept().await.unwrap();
    answer(stream, response).await;
}

/// Writes `response` to a connection, and waits for the client to close it.
async fn answer(mut stream: TcpStream, response: &str) {
    // The request is read first, so closing does not reset the connection
    // before the client has the response.
    let mut sent = [0; 4096];
    assert_ne!(stream.read(&mut sent).await.unwrap(), 0);
    stream.write_all(response.as_bytes()).await.unwrap();
    stream.shutdown().await.unwrap();
    while stream.read(&mut sent).await.is_ok_and(|read| read > 0) {}
}

/// reqwest keeps `x-api-key` on a redirect to another host, so a client that
/// followed one would hand the key to whatever the redirect names.
#[tokio::test]
async fn a_configured_model_follows_no_redirect_with_its_key() {
    let vendor = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let elsewhere = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let redirect = format!(
        "HTTP/1.1 307 Temporary Redirect\r\nlocation: http://{}/\r\n\
         content-length: 0\r\nconnection: close\r\n\r\n",
        elsewhere.local_addr().unwrap()
    );
    let models = configured(&format!("http://{}", vendor.local_addr().unwrap()));
    let answer = answer_once(&vendor, &redirect);

    let request = model_request("Ada");
    let call = async { tokio::join!(models.complete(&request), answer).0 };
    let reply = tokio::select! {
        reply = call => reply,
        _ = elsewhere.accept() => panic!("the redirect was followed"),
    };

    assert_eq!(reply, Err(status(307)));
}

/// The cause says what to fix, and the URL could hold a secret path.
#[tokio::test]
async fn a_configured_model_that_cannot_be_reached_says_why_without_its_url() {
    // Bound and dropped, so that nothing listens there.
    let address = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap()
        .local_addr()
        .unwrap();
    let models = configured(&format!("http://{address}/private-path"));

    let reply = models.complete(&model_request("Ada")).await;

    let Err(ModelError::Network { reason }) = &reply else {
        panic!("not a network error: {reply:?}");
    };
    assert!(reason.contains("Connection refused"), "{reason}");
    assert!(!reason.contains("private-path"), "{reason}");
}

/// A full context window does not clear on a resend, and the error has to say
/// that it was the cause.
#[tokio::test]
async fn a_reply_that_filled_the_context_window_says_so() {
    let vendor = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let body = r#"{"content": [], "stop_reason": "model_context_window_exceeded"}"#;
    let response = format!(
        "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\n\
         content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    );
    let models = configured(&format!("http://{}", vendor.local_addr().unwrap()));

    let request = model_request("Ada");
    let (reply, ()) = tokio::join!(models.complete(&request), answer_once(&vendor, &response));

    assert_eq!(
        reply,
        Err(ModelError::UnexpectedResponse(
            "the reply filled the model's context window"
        ))
    );
}

#[test]
fn a_status_error_shows_the_vendors_name_for_it_when_it_gave_one() {
    let named = ModelError::Status {
        status: 400,
        code: Some("invalid_request_error".to_owned()),
        retry_after: None,
    };

    assert_eq!(
        named.to_string(),
        "the model's vendor answered with status 400 (invalid_request_error)"
    );
    assert_eq!(
        status(400).to_string(),
        "the model's vendor answered with status 400"
    );
}

/// Of violations that tell the model as little as each other, the first found
/// are kept.
#[tokio::test]
async fn a_repair_keeps_the_first_of_the_violations_that_tell_as_much() {
    let schema = json!({"type": "object", "properties": {
        "n": {"type": "array", "items": {"type": "string"}}
    }});

    let repair = repair(schema, json!({"n": vec![1; 30]})).await;

    let first: Vec<String> = (0..20)
        .map(|i| format!("/n/{i} must be of type string"))
        .collect();
    assert_names(&repair, &format!("{}; and 10 more", first.join("; ")));
}

/// A rule that is new keeps its place among the violations, however late it
/// is found: another property that is required, or the same rule of another
/// schema.
#[tokio::test]
async fn a_new_rule_is_named_though_many_of_another_were_found_first() {
    let schema = json!({"type": "object", "properties": {"n": {
        "type": "array",
        "items": {"type": "object", "required": ["a", "b"]}
    }}});
    let mut elements = vec![json!({"b": 1}); 25];
    elements.push(json!({"a": 1}));

    let required = repair(schema, json!({"n": elements})).await;

    assert_names(&required, "/n/25 must have the property \"b\"");

    let schema = json!({"type": "object", "properties": {
        "a": {"type": "array", "items": {"type": "string"}},
        "b": {"type": "string"}
    }});

    let types = repair(schema, json!({"a": vec![1; 25], "b": 1})).await;

    assert_names(&types, "/b must be of type string");
}

/// An open object takes any name, so only the schema that has a place for all
/// of a reply says that it was written for another and breaks a bound there.
#[tokio::test]
async fn a_reply_with_a_name_no_bounded_schema_has_is_taken_by_the_open_one() {
    let schema = json!({"type": "object", "properties": {"place": {"anyOf": [
        {"type": "object"},
        {"type": "object", "properties": {"lat": {"type": "number", "maximum": 90}}}
    ]}}});
    let reply = r#"{"place":{"kind":"x","lat":91}}"#;
    assert_eq!(accepted(schema, reply).await.to_string(), reply);
}

#[tokio::test]
async fn a_boolean_reply_fits_a_boolean_schema() {
    let schema = json!({"type": "object", "properties": {"ended": {"type": "boolean"}}});
    let got = accepted(schema, r#"{"ended":false}"#).await;

    assert_eq!(got, json!({"ended": false}));
}

#[tokio::test]
async fn a_bound_beside_an_any_of_is_named_once() {
    let schema = json!({"type": "object", "properties": {
        "n": {"maximum": 5, "anyOf": [{"type": "number"}]}
    }});

    let repair = repair(schema, json!({"n": 6})).await;

    assert_names(&repair, "schema: /n must be at most 5. Reply again");
}

/// The `type` beside the inner `anyOf` is broken, which hides its bound. The
/// outer `anyOf` finds the bound, whatever was found before it.
#[tokio::test]
async fn a_bound_hidden_by_a_type_is_named_after_another_bound() {
    let schema = json!({"type": "object", "properties": {
        "a": {"maximum": 0},
        "b": {"anyOf": [{}], "properties": {
            "c": {"type": "array", "maximum": 1, "anyOf": [{"type": "number"}]}
        }}
    }});

    let repair = repair(schema, json!({"a": 7, "b": {"c": 2}})).await;

    assert_names(
        &repair,
        "/a must be at most 0; /b/c must be of type array; ",
    );
    assert_names(&repair, "(/b/c must be at most 1)");
}

/// An open object takes names it does not have, but a reply with them was not
/// written for it, so a nearer schema gets room in the violation first.
#[tokio::test]
async fn an_open_object_the_reply_was_not_written_for_does_not_crowd_out_a_nearer_one() {
    let name = "n".repeat(400);
    let schema = json!({"type": "object", "properties": {"v": {"anyOf": [
        {"type": "object", "required": [name]},
        {"type": "object", "properties": {"y": {"type": "string"}, "z": {}}}
    ]}}});

    let repair = repair(schema, json!({"v": {"y": 1, "z": 1}})).await;

    assert_names(&repair, "(/v/y must be of type string)");
}

/// A vendor may never have been sent a bound, so of two schemas that a reply
/// fits as well, the one whose bound it breaks gets room first.
#[tokio::test]
async fn a_long_missing_property_does_not_crowd_out_a_bound_of_another_schema() {
    let name = "n".repeat(400);
    let schema = json!({"type": "object", "properties": {"v": {"anyOf": [
        {"required": [name]},
        {"properties": {"x": {"maximum": 1}}}
    ]}}});

    let repair = repair(schema, json!({"v": {"x": 2}})).await;

    assert_names(&repair, "(/v/x must be at most 1)");
}

/// A place is cut to leave room for the rules, and never so far that the
/// `anyOf` is not named.
#[tokio::test]
async fn a_long_place_of_an_any_of_is_cut_to_leave_room_for_its_schemas() {
    let name = "p".repeat(200);
    let schema = json!({"type": "object", "properties": {&name: {"anyOf": [{"type": "null"}]}}});

    let repair = repair(schema, json!({&name: 1})).await;

    let cut = format!("...{}", "p".repeat(122));
    assert_names(
        &repair,
        &format!("schema: {cut} fits none of its anyOf schemas: "),
    );
}

/// The fifth `anyOf` has just the room that a part is given at the least, so
/// it is still named as one.
#[tokio::test]
async fn an_any_of_with_just_the_least_room_is_still_named() {
    let mut any = json!({"type": "null"});
    for _ in 0..5 {
        any = json!({"anyOf": [any]});
    }
    let name = "p".repeat(60);
    let schema = json!({"type": "object", "properties": {&name: any}});

    let repair = repair(schema, json!({&name: 1})).await;

    let named = repair.matches("fits none of its anyOf schemas").count();
    assert_eq!(named, 5, "{repair}");
}

/// Sends a reply that satisfies none of `alternatives` schemas of an `anyOf`,
/// each of which requires `required` properties, at a property whose name has
/// `place` characters, or at the top for 0. The property `j` of schema `i` has
/// the name `ij` followed by `length` `n`s. Returns what each schema is told:
/// for each property named, `j` and as many of its `n`s as are given, and
/// `None` where the rest are left out.
async fn told(
    alternatives: usize,
    required: usize,
    length: usize,
    place: usize,
) -> Vec<Vec<Option<(usize, usize)>>> {
    let name = |i, j| format!("{i}{j}{}", "n".repeat(length));
    let any: Vec<Value> = (0..alternatives)
        .map(|i| json!({"required": (0..required).map(|j| name(i, j)).collect::<Vec<_>>()}))
        .collect();
    let any = json!({"anyOf": any});
    let (schema, reply, at) = if place == 0 {
        (any, json!({}), "the reply".to_owned())
    } else {
        let property = "p".repeat(place);
        (
            json!({"type": "object", "properties": {&property: any}}),
            json!({&property: {}}),
            format!("/{property}"),
        )
    };

    let repair = repair(schema, reply).await;

    let start = format!("{at} fits none of its anyOf schemas: (");
    let (_, rest) = repair.split_once(&start).expect("the anyOf is named");
    let (rest, _) = rest.rsplit_once("). Reply again").unwrap();
    rest.split(") or (")
        .enumerate()
        .map(|(i, schema)| {
            schema
                .split("; ")
                .map(|violation| {
                    if violation == "..." {
                        return None;
                    }
                    let start = format!("{at} must have the property \"{i}");
                    let named = violation.strip_prefix(&start).expect(violation);
                    let j = named[..1].parse().unwrap();
                    Some((j, named.matches('n').count()))
                })
                .collect()
        })
        .collect()
}

/// The schemas of an `anyOf` share the room of one violation, and so do the
/// violations of each. A part that needs less than its share leaves the rest
/// to those after it, and one with less than the least share left is left out,
/// with "...".
#[tokio::test]
async fn the_room_of_a_violation_is_shared_among_its_parts() {
    // Names of `length` characters, given whole.
    let all = |count: usize, length| (0..count).map(|j| Some((j, length))).collect::<Vec<_>>();
    let first = |length| vec![Some((0, length))];
    let first_and_more = |length| vec![Some((0, length)), None];

    // One schema has all the room, and its two violations just fit in it.
    assert_eq!(told(1, 2, 167, 20).await, [all(2, 167)]);
    // The first is cut to its half, and the second has what it leaves.
    assert_eq!(
        told(1, 2, 170, 20).await,
        [vec![Some((0, 167)), Some((1, 170))]]
    );
    assert_eq!(
        told(1, 2, 171, 20).await,
        [vec![Some((0, 167)), Some((1, 168))]]
    );

    assert_eq!(told(3, 2, 1, 0).await, vec![all(2, 1); 3]);
    assert_eq!(told(3, 3, 1, 0).await, vec![all(3, 1); 3]);
    assert_eq!(
        told(3, 3, 2, 0).await,
        [vec![Some((0, 2)), Some((1, 2)), None], all(3, 2), all(3, 2)]
    );

    let mut seven = vec![first(1), first(1)];
    seven.extend(vec![first_and_more(1); 4]);
    seven.push(all(2, 1));
    assert_eq!(told(7, 2, 1, 0).await, seven);

    let mut seven = vec![first(2); 4];
    seven.extend(vec![first_and_more(2); 3]);
    assert_eq!(told(7, 2, 2, 20).await, seven);
}

/// The usage of one call for each of `reported`, whose replies report it.
async fn metered(reported: impl IntoIterator<Item = ReplyUsage>) -> Vec<StageUsage> {
    let meter = UsageMeter::default();
    for usage in reported {
        let mut reply = ModelReply::new("{}");
        reply.usage = Some(usage);
        let model = Scripted::replying([reply]);
        let _: Value = Models::new(model.clone(), model)
            .call_metered(&meter, Call::EdgeExtraction, any_object())
            .await
            .unwrap();
    }
    meter.usage()
}

fn any_object() -> ChatRequest {
    ChatRequest::new("", "", json!({"type": "object"}))
}

fn reported(model: &str, cost_usd: f64) -> ReplyUsage {
    ReplyUsage {
        model: Some(model.to_owned()),
        input_tokens: 1,
        output_tokens: 1,
        cost_usd: Some(cost_usd),
    }
}

/// The Store refuses any other name, so usage under one goes to the model of
/// the role instead.
#[tokio::test]
async fn a_model_name_the_store_would_refuse_is_not_kept() {
    let longest = "a".repeat(128);
    for (name, kept) in [
        (longest.as_str(), true),
        ("vendor/model-1.0:free@eu_a", true),
        (&format!("{longest}a"), false),
        ("", false),
        (".model", false),
        ("a model", false),
        ("model\n", false),
    ] {
        let usage = metered([reported(name, 0.0)]).await;
        let models: Vec<&str> = usage.iter().map(|u| u.model.as_str()).collect();
        assert_eq!(models, [if kept { name } else { "main" }], "{name:?}");
    }
}

/// A total of a billion dollars is already dropped, so that adding it to a
/// stored total cannot overflow.
#[tokio::test]
async fn a_cost_total_that_reaches_its_limit_is_dropped() {
    let below = metered([reported("m", 5e8), reported("m", 4e8)]).await;
    assert_eq!(below[0].cost_usd, Some(9e8));

    let at = metered([reported("m", 5e8), reported("m", 5e8)]).await;
    assert_eq!((at[0].calls, at[0].cost_usd), (2, None));
}

/// A vendor that takes each request and never answers it, on 127.0.0.1.
async fn never_answers() -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let address = listener.local_addr().unwrap();
    tokio::spawn(async move {
        let mut open = Vec::new();
        loop {
            open.push(listener.accept().await.unwrap());
        }
    });
    format!("http://{address}/v1")
}

/// How long `attempt` took to fail, which fails the test when it does not
/// end.
async fn ended<T>(attempt: impl Future<Output = T>) -> (T, Duration) {
    let started = Instant::now();
    let outcome = tokio::time::timeout(Duration::from_secs(30), attempt)
        .await
        .expect("the attempt ended");
    (outcome, started.elapsed())
}

#[tokio::test]
async fn an_attempt_that_is_never_answered_ends_at_the_configured_timeout() {
    let url = never_answers().await;
    let chat = |adapter: &str| json!({"adapter": adapter, "base_url": url, "model": "m"});
    let config = Config::from_value(
        json!({"models": {
            "request_timeout_seconds": 1,
            "main": chat("anthropic"),
            "small": chat("openai"),
            "embedder": {
                "adapter": "openai", "base_url": url, "model": "m",
                "max_batch": 2, "max_input_tokens": 100
            },
            "reranker": {
                "adapter": "cohere", "base_url": url, "model": "m",
                "max_documents": 2, "max_input_tokens": 100
            }
        }}),
        [],
    )
    .unwrap();
    let roles = Roles::from_config(&config.models, Callbacks::default(), |_| None).unwrap();
    let texts = ["a".to_owned()];
    let to_main = model_request("Ada");
    let to_small = ModelRequest {
        role: ModelRole::Small,
        ..model_request("Ada")
    };

    let ((main, main_took), (small, small_took), (embedded, embed_took), (ranked, rerank_took)) = tokio::join!(
        ended(roles.models.complete(&to_main)),
        ended(roles.models.complete(&to_small)),
        ended(
            roles
                .embedder
                .as_ref()
                .unwrap()
                .embed(&texts, InputKind::Query)
        ),
        ended(roles.reranker.as_ref().unwrap().rerank("Ada", &texts)),
    );

    assert!(matches!(main, Err(ModelError::Network { .. })), "{main:?}");
    assert!(
        matches!(small, Err(ModelError::Network { .. })),
        "{small:?}"
    );
    assert!(
        matches!(embedded, Err(EmbedError::Network { .. })),
        "{embedded:?}"
    );
    assert!(
        matches!(ranked, Err(RerankError::Http(HttpError::Network { .. }))),
        "{ranked:?}"
    );
    for took in [main_took, small_took, embed_took, rerank_took] {
        assert!(
            (Duration::from_secs(1)..Duration::from_secs(15)).contains(&took),
            "{took:?}"
        );
    }
}

/// The most bytes of a chat response that is read: 4 MiB.
const CHAT_CAP: usize = 4 * 1024 * 1024;

/// What a configured model makes of a response of `length` bytes, of which
/// the endpoint sends `sent` and no more.
async fn reply_of_size(sent: usize, length: usize) -> Result<ModelReply, ModelError> {
    let reply =
        r#"{"content":[{"type":"text","text":"{\"name\":\"Ada\"}"}],"stop_reason":"end_turn"}"#;
    let url = endpoint::answering("200 OK", endpoint::padded(reply, sent), length).await;
    let models = configured(&url);
    let request = model_request("Ada");
    tokio::time::timeout(Duration::from_secs(30), models.complete(&request))
        .await
        .expect("the client read past its cap")
}

#[tokio::test]
async fn a_chat_response_of_4_mib_passes_and_one_byte_more_is_unreadable() {
    let whole = reply_of_size(CHAT_CAP, CHAT_CAP).await.unwrap();
    assert_eq!(whole.text, r#"{"name":"Ada"}"#);

    // The response goes on without end, so an answer means reading stopped.
    let error = reply_of_size(CHAT_CAP + 1, 1 << 30).await.unwrap_err();

    assert_eq!(
        error,
        ModelError::UnexpectedResponse("it is larger than the size limit")
    );
    assert!(!format!("{error} {error:?}").contains("Ada"));
}

/// A response with `status`, the given extra header lines and a JSON `body`.
fn response(status: &str, headers: &str, body: &str) -> String {
    format!(
        "HTTP/1.1 {status}\r\n{headers}content-type: application/json\r\n\
         content-length: {}\r\nconnection: close\r\n\r\n{body}",
        body.len()
    )
}

/// An Anthropic reply of `{}`.
fn an_empty_reply() -> String {
    let body = json!({"content": [{"type": "text", "text": "{}"}], "stop_reason": "end_turn"});
    response("200 OK", "", &body.to_string())
}

/// A vendor that answers each request with the next of `responses`, and the
/// last one again after that. It returns its base URL, and when each request
/// came.
async fn vendor(responses: Vec<String>) -> (String, Arc<Mutex<Vec<Instant>>>) {
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    let came = Arc::new(Mutex::new(Vec::new()));
    let seen = came.clone();
    tokio::spawn(async move {
        let mut next = 0;
        loop {
            let response = &responses[next.min(responses.len() - 1)];
            next += 1;
            // It waits for the request before it says when that came.
            let (stream, _) = listener.accept().await.unwrap();
            seen.lock().unwrap().push(Instant::now());
            answer(stream, response).await;
        }
    });
    (url, came)
}

/// How long after the first request the second came.
fn waited(came: &Mutex<Vec<Instant>>) -> Duration {
    let came = came.lock().unwrap();
    assert_eq!(came.len(), 2);
    came[1] - came[0]
}

/// The first wait of these tests' budget, far under any `Retry-After` they send.
fn quick(models: Models) -> Models {
    models.with_budget(AttemptBudget {
        retries: 3,
        first_wait: Duration::from_millis(10),
        longest_wait: Duration::from_secs(30),
    })
}

#[tokio::test]
async fn a_retry_waits_the_seconds_the_vendor_asks_for() {
    let busy = response("429 Too Many Requests", "retry-after: 2\r\n", "{}");
    let (url, came) = vendor(vec![busy, an_empty_reply()]).await;
    let models = quick(configured(&url));

    let reply: Value = models
        .call(Call::MentionExtraction, any_object())
        .await
        .unwrap();

    assert_eq!(reply, json!({}));
    let waited = waited(&came);
    assert!(
        (Duration::from_secs(2)..Duration::from_secs(15)).contains(&waited),
        "{waited:?}"
    );
}

#[tokio::test]
async fn a_retry_waits_until_the_date_the_vendor_asks_for() {
    // An HTTP date holds whole seconds, so this one is over 3 seconds away.
    let until = httpdate::fmt_http_date(SystemTime::now() + Duration::from_secs(4));
    let busy = response(
        "503 Service Unavailable",
        &format!("retry-after: {until}\r\n"),
        "{}",
    );
    let (url, came) = vendor(vec![busy, an_empty_reply()]).await;
    let models = quick(configured(&url));

    let _: Value = models
        .call(Call::MentionExtraction, any_object())
        .await
        .unwrap();

    let waited = waited(&came);
    assert!(
        (Duration::from_secs(2)..Duration::from_secs(15)).contains(&waited),
        "{waited:?}"
    );
}

fn asking(seconds_asked: u64) -> ModelError {
    ModelError::Status {
        status: 429,
        code: None,
        retry_after: Some(seconds(seconds_asked)),
    }
}

/// What a call with one attempt answered `error` returns outside a stage, how
/// long it took, and how often it was sent.
async fn once_failed(error: ModelError) -> (Result<Value, ModelError>, Duration, usize) {
    let model = Arc::new(Failing {
        errors: Mutex::new([error].into()),
        came: Mutex::default(),
    });
    let models = Models::new(model.clone(), model.clone()).with_budget(AttemptBudget {
        retries: 3,
        first_wait: seconds(1),
        longest_wait: seconds(30),
    });
    let started = Instant::now();
    let reply = models.call(Call::MentionExtraction, any_object()).await;
    let sent = model.came.lock().unwrap().len();
    (reply, started.elapsed(), sent)
}

/// Outside a stage no deadline bounds a call, so the budget's longest wait is
/// the most it sleeps.
#[tokio::test(start_paused = true)]
async fn outside_a_stage_a_retry_after_past_the_longest_wait_ends_the_retries() {
    assert_eq!(
        once_failed(asking(31)).await,
        (Err(asking(31)), Duration::ZERO, 1)
    );

    let (reply, waited, sent) = once_failed(asking(30)).await;
    assert_eq!((reply, sent), (Ok(json!({})), 2));
    assert_eq!(waited.as_secs(), 30);
}

/// The vendor's codes for a spend or quota cap.
const CAPS: [&str; 6] = [
    "insufficient_quota",
    "credit_balance_exhausted",
    "organization_spend_limit_exceeded",
    "project_spend_limit_exceeded",
    "api_key_spend_limit_exceeded",
    "organization_usage_limit_exceeded",
];

#[tokio::test]
async fn a_429_that_reports_a_spend_or_quota_cap_is_sent_once() {
    for cap in CAPS {
        let body = json!({"type": "error", "error": {"type": cap, "message": "Ada"}});
        let refused = response("429 Too Many Requests", "", &body.to_string());
        let (url, came) = vendor(vec![refused, an_empty_reply()]).await;
        let models = quick(configured(&url));

        let failed = models
            .call::<Value>(Call::MentionExtraction, any_object())
            .await
            .unwrap_err();

        assert_eq!(
            failed,
            ModelError::Status {
                status: 429,
                code: Some(cap.into()),
                retry_after: None,
            }
        );
        assert!(!failed.is_transient());
        assert_eq!(came.lock().unwrap().len(), 1, "{cap}");
    }
}

/// OpenAI names the cap in `code` or in `type`, beside a broader name in the
/// other, so the cap is the code kept whichever holds it.
#[tokio::test]
async fn a_cap_is_found_whichever_field_of_the_error_names_it() {
    for (error, cap) in [
        (
            json!({"code": "project_spend_limit_exceeded", "type": "insufficient_quota"}),
            "project_spend_limit_exceeded",
        ),
        (
            json!({"code": "rate_limit_exceeded", "type": "insufficient_quota"}),
            "insufficient_quota",
        ),
    ] {
        let body = json!({"error": error}).to_string();
        let refused = response("429 Too Many Requests", "", &body);
        let (url, _) = vendor(vec![refused]).await;
        let role = json!({"adapter": "openai", "base_url": url, "model": "m"});
        let config =
            Config::from_value(json!({"models": {"main": role, "small": role}}), []).unwrap();
        let models = Models::from_config(&config.models, |_| None).unwrap();

        let failed = models.complete(&model_request("Ada")).await;

        let Err(ModelError::Status { code, .. }) = &failed else {
            panic!("not a status: {failed:?}");
        };
        assert_eq!(code.as_deref(), Some(cap));
    }
}

#[tokio::test]
async fn an_embedder_and_a_reranker_report_what_their_endpoint_asks_and_its_cap() {
    let body = json!({"error": {"code": "insufficient_quota"}}).to_string();
    let refused = response("429 Too Many Requests", "retry-after: 7\r\n", &body);
    let (url, _) = vendor(vec![refused]).await;
    let config = Config::from_value(
        json!({"models": {
            "main": {"adapter": "openai", "base_url": url, "model": "m"},
            "small": {"adapter": "openai", "base_url": url, "model": "m"},
            "embedder": {
                "adapter": "openai", "base_url": url, "model": "m",
                "max_batch": 2, "max_input_tokens": 100
            },
            "reranker": {
                "adapter": "cohere", "base_url": url, "model": "m",
                "max_documents": 2, "max_input_tokens": 100
            }
        }}),
        [],
    )
    .unwrap();
    let roles = Roles::from_config(&config.models, Callbacks::default(), |_| None).unwrap();
    let texts = ["a".to_owned()];
    let expected = HttpError::Status {
        status: 429,
        code: Some("insufficient_quota".into()),
        retry_after: Some(seconds(7)),
    };

    let embedded = roles
        .embedder
        .unwrap()
        .embed(&texts, InputKind::Query)
        .await;
    let ranked = roles.reranker.unwrap().rerank("Ada", &texts).await;

    assert_eq!(embedded.unwrap_err(), expected);
    let Err(RerankError::Http(ranked)) = ranked else {
        panic!("not an HTTP error: {ranked:?}");
    };
    assert_eq!(ranked, expected);
    assert!(!expected.is_transient());
}
