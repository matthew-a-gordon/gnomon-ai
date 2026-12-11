//! The request deadline (#290, ADR-0030): an Operation with no bound of its
//! own ends after `server.request_deadline_seconds` and answers
//! `unavailable`, on HTTP and on MCP. `maintain` and `run_queue` keep their
//! own deadlines, and `add_episode` and the Erasures have none for now.
//! Driven over real HTTP against an in-process server on a database.

#[path = "../../gnomon/tests/issuer/mod.rs"]
mod issuer;
mod running;
#[path = "../../gnomon/tests/support/mod.rs"]
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use gnomon::embed::{EmbedFuture, Embedded, Embedder, InputKind};
use gnomon::model::{ModelClient, ModelFuture, ModelReply, ModelRequest};
use gnomon_conformance::script::scripted_reply;
use gnomon_server::{App, Components};
use rmcp::model::{CallToolRequestParams, ProtocolVersion};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{ClientLifecycleMode, ClientServiceExt};
use running::Running;
use serde_json::{Value, json};
use support::TestDb;

/// The deadline of every server here.
const DEADLINE: Duration = Duration::from_secs(1);

/// The scripted model, which takes `delay` over each call, or never answers
/// once `hang` is set.
struct Model {
    delay: Duration,
    hang: AtomicBool,
}

impl Model {
    fn after(delay: Duration) -> Arc<Model> {
        Arc::new(Model {
            delay,
            hang: AtomicBool::new(false),
        })
    }
}

impl ModelClient for Model {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        let reply = scripted_reply(&request.schema, &request.messages[0].text);
        Box::pin(async move {
            if self.hang.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            tokio::time::sleep(self.delay).await;
            Ok(ModelReply::new(reply.to_string()))
        })
    }
}

/// An embedder that takes far longer than [`DEADLINE`] over each call.
struct Sleeping;

impl Embedder for Sleeping {
    fn max_batch(&self) -> usize {
        8
    }

    fn embed<'a>(&'a self, _texts: &'a [String], _kind: InputKind) -> EmbedFuture<'a> {
        Box::pin(async {
            tokio::time::sleep(DEADLINE * 5).await;
            Ok(Embedded::default())
        })
    }
}

/// A server with the whole API on, a request deadline of [`DEADLINE`], the
/// embedder [`Sleeping`] and `model`.
async fn server(db: &TestDb, model: Arc<Model>) -> Running {
    Running::start_with_embedder(
        &db.login_url(),
        Components {
            api: true,
            mcp: true,
            worker: false,
        },
        model,
        Some(Arc::new(Sleeping)),
        |app: App| app.with_request_deadline(DEADLINE),
        std::future::pending(),
    )
    .await
}

fn context_body(tenant: &str) -> Value {
    json!({"tenant": tenant, "query": "gizmo"})
}

#[tokio::test]
async fn a_bounded_operation_whose_embedder_sleeps_past_the_deadline_gets_unavailable_over_http() {
    let db = TestDb::migrated().await;
    let server = server(&db, Model::after(Duration::ZERO)).await;
    let tenant = db.default_tenant().await.to_string();
    let token = server.token(&tenant, &["support"]);

    let started = Instant::now();
    let reply = server
        .post("context", Some(&token), &context_body(&tenant).to_string())
        .await;
    let elapsed = started.elapsed();

    assert_eq!(reply.status, 503, "{}", reply.body);
    assert_eq!(reply.content_type, "application/problem+json");
    assert_eq!(reply.body["code"], "unavailable");
    assert!(elapsed >= DEADLINE, "{elapsed:?}");
    assert!(elapsed < DEADLINE * 4, "{elapsed:?}");

    // The call ended and gave back its connection: the next one runs.
    let reply = server
        .post(
            "search",
            Some(&token),
            &json!({"tenant": tenant, "text": "gizmo"}).to_string(),
        )
        .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
}

#[tokio::test]
async fn a_bounded_tool_whose_embedder_sleeps_past_the_deadline_gets_unavailable_over_mcp() {
    let db = TestDb::migrated().await;
    let server = server(&db, Model::after(Duration::ZERO)).await;
    let tenant = db.default_tenant().await.to_string();
    let token = server.mcp_token(&tenant, &["support"]);
    let config = StreamableHttpClientTransportConfig::with_uri(server.mcp_url()).auth_header(token);
    let client = ()
        .serve_with_lifecycle(
            StreamableHttpClientTransport::from_config(config),
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .unwrap();
    let Value::Object(arguments) = context_body(&tenant) else {
        unreachable!("an object");
    };

    let started = Instant::now();
    let result = client
        .call_tool(CallToolRequestParams::new("context").with_arguments(arguments))
        .await
        .unwrap();
    let elapsed = started.elapsed();

    assert_eq!(result.is_error, Some(true), "{result:?}");
    let body = result.structured_content.expect("structured content");
    assert_eq!(body["code"], "unavailable", "{body}");
    assert!(elapsed >= DEADLINE, "{elapsed:?}");
    assert!(elapsed < DEADLINE * 4, "{elapsed:?}");
}

/// `add_episode` with `wait` runs every stage inline, so a slow model takes
/// it past the deadline. It has none, so the call still succeeds.
#[tokio::test]
async fn an_exempt_operation_whose_model_sleeps_past_the_deadline_still_succeeds() {
    let db = TestDb::migrated().await;
    let model = Model::after(DEADLINE + Duration::from_millis(500));
    let server = server(&db, model).await;
    let tenant = db.default_tenant().await.to_string();
    let token = server.token(&tenant, &["support"]);
    let body = json!({
        "scope": "support",
        "content": "[Jo] reported a billing problem with [Acme].",
        "reference_time": "2026-03-01T09:00:00Z",
    });

    let started = Instant::now();
    let reply = server
        .post("add_episode", Some(&token), &body.to_string())
        .await;
    let elapsed = started.elapsed();

    assert_eq!(reply.status, 200, "{}", reply.body);
    assert!(elapsed > DEADLINE, "{elapsed:?}");
}

/// `maintain` ends at the `deadline_ms` it carries, 2.5 seconds here, and
/// the request deadline of one second does not cut it short.
#[tokio::test]
async fn maintain_ends_at_its_own_deadline_and_not_at_the_request_deadline() {
    let db = TestDb::migrated().await;
    let model = Model::after(Duration::ZERO);
    let server = server(&db, model.clone()).await;
    let tenant = db.default_tenant().await.to_string();
    let token = server.token(&tenant, &["support"]);
    let body = json!({
        "scope": "support",
        "content": "[Jo] reported a billing problem with [Acme].",
        "reference_time": "2026-03-01T09:00:00Z",
    });
    let reply = server
        .post("add_episode", Some(&token), &body.to_string())
        .await;
    assert_eq!(reply.status, 200, "{}", reply.body);

    // The two Nodes have no Summary, so the run calls the model, which now
    // never answers.
    model.hang.store(true, Ordering::SeqCst);
    let started = Instant::now();
    let reply = server
        .post(
            "maintain",
            Some(&token),
            r#"{"scope": "support", "deadline_ms": 2500}"#,
        )
        .await;
    let elapsed = started.elapsed();

    assert_eq!(reply.status, 503, "{}", reply.body);
    assert_eq!(reply.body["code"], "unavailable");
    assert!(elapsed >= Duration::from_millis(2400), "{elapsed:?}");
    // Its own deadline's answer, not the request deadline's.
    let detail = reply.body["detail"].as_str().unwrap();
    assert!(detail.contains("deadline of 2.5s"), "{detail}");
}

/// An MCP tool takes the class of the Operation it runs: `add_episode` runs
/// its stages inline there, as no worker claims the Scope, and has no
/// request deadline.
#[tokio::test]
async fn an_exempt_tool_whose_model_sleeps_past_the_deadline_still_succeeds_over_mcp() {
    let db = TestDb::migrated().await;
    let model = Model::after(DEADLINE + Duration::from_millis(500));
    let server = server(&db, model).await;
    let tenant = db.default_tenant().await.to_string();
    let token = server.mcp_token(&tenant, &["support"]);
    let config = StreamableHttpClientTransportConfig::with_uri(server.mcp_url()).auth_header(token);
    let client = ()
        .serve_with_lifecycle(
            StreamableHttpClientTransport::from_config(config),
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .unwrap();
    let Value::Object(arguments) = json!({
        "tenant": tenant,
        "scope": "support",
        "content": "[Jo] reported a billing problem with [Acme].",
        "reference_time": "2026-03-01T09:00:00Z",
    }) else {
        unreachable!("an object");
    };

    let started = Instant::now();
    let result = client
        .call_tool(CallToolRequestParams::new("add_episode").with_arguments(arguments))
        .await
        .unwrap();
    let elapsed = started.elapsed();

    assert_ne!(result.is_error, Some(true), "{result:?}");
    assert!(elapsed > DEADLINE, "{elapsed:?}");
}
