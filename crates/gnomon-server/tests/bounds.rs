//! What bounds the server's own work (#285, ADR-0030): the listener's timer
//! for a client that sends no complete header, the cap on requests in
//! flight, and a panic in a handler.

#![allow(clippy::unwrap_used)]

#[path = "../../gnomon/tests/issuer/mod.rs"]
mod issuer;
mod running;
#[path = "../../gnomon/tests/support/mod.rs"]
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gnomon::model::{ModelClient, ModelFuture, ModelReply, ModelRequest};
use gnomon_conformance::script::scripted_reply;
use gnomon_server::Components;
use running::Running;
use support::TestDb;
use tokio::io::{AsyncReadExt, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::Semaphore;
use tokio::time::Instant;

const NO_DATABASE: &str = "postgres://nobody@127.0.0.1:1/none";

/// A client that sends part of a header and then nothing is disconnected
/// after 30 seconds, hyper's default, and not before. The clock is paused,
/// so the 30 seconds pass at once: the runtime moves the clock to the next
/// timer when every task waits.
#[tokio::test(start_paused = true)]
async fn a_connection_that_sends_no_complete_header_is_closed_after_30_seconds() {
    let server = Running::without_database().await;
    let address = server.base.trim_start_matches("http://").to_owned();

    let mut client = TcpStream::connect(&address).await.unwrap();
    client
        .write_all(b"GET /healthz HTTP/1.1\r\nHost: gnomon\r\n")
        .await
        .unwrap();
    let sent = Instant::now();

    let mut buffer = Vec::new();
    let closed = tokio::time::timeout(Duration::from_secs(120), client.read_to_end(&mut buffer))
        .await
        .expect("the server held the connection open");
    // The server closes the connection, with or without a last word.
    let _ = closed;

    let waited = sent.elapsed();
    assert!(
        waited >= Duration::from_secs(30),
        "closed after {waited:?}, before the 30 seconds"
    );
    assert!(
        waited < Duration::from_secs(60),
        "closed after {waited:?}, long after the 30 seconds"
    );
}

/// The scripted model, which can hold a call until the test lets it go, and
/// can panic in the next call.
struct HoldingModel {
    /// Calls that have reached the model and are held there.
    entered: Semaphore,
    /// Permits that let a held call go.
    release: Semaphore,
    hold: AtomicBool,
    panic_next: AtomicBool,
}

impl HoldingModel {
    fn new() -> Arc<HoldingModel> {
        Arc::new(HoldingModel {
            entered: Semaphore::new(0),
            release: Semaphore::new(0),
            hold: AtomicBool::new(false),
            panic_next: AtomicBool::new(false),
        })
    }
}

impl ModelClient for HoldingModel {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        assert!(
            !self.panic_next.swap(false, Ordering::SeqCst),
            "the model panicked"
        );
        let reply = scripted_reply(&request.schema, &request.messages[0].text);
        Box::pin(async move {
            if self.hold.load(Ordering::SeqCst) {
                self.entered.add_permits(1);
                self.release.acquire().await.unwrap().forget();
            }
            Ok(ModelReply::new(reply.to_string()))
        })
    }
}

const EPISODE: &str = r#"{
    "scope": "support",
    "content": "[Jo] reported a billing problem with [Acme].",
    "reference_time": "2026-03-01T09:00:00Z"
}"#;

/// `add_episode` over HTTP, started in the background: the call, once the
/// model holds it, stays in flight until the test lets the model go.
fn hold_add_episode(server: &Running, token: &str) -> tokio::task::JoinHandle<u16> {
    let (http, url, token) = (
        server.http.clone(),
        format!("{}/v1/add_episode", server.base),
        token.to_owned(),
    );
    tokio::spawn(async move {
        http.post(url)
            .bearer_auth(token)
            .header("content-type", "application/json")
            .body(EPISODE)
            .send()
            .await
            .unwrap()
            .status()
            .as_u16()
    })
}

/// A server on `db` whose model is `model`, with the API and MCP on, and at
/// most `cap` requests in flight.
async fn capped(db: &TestDb, model: Arc<HoldingModel>, cap: usize) -> Running {
    Running::start_custom(
        &db.login_url(),
        Components::all(),
        model,
        move |app| app.with_max_requests_in_flight(cap.try_into().unwrap()),
        std::future::pending(),
    )
    .await
}

#[tokio::test]
async fn a_request_over_the_cap_is_refused_at_once_and_the_probes_still_answer() {
    let db = TestDb::migrated().await;
    let model = HoldingModel::new();
    let server = capped(&db, model.clone(), 1).await;
    let tenant = db.default_tenant().await.to_string();
    let token = server.token(&tenant, &["support"]);

    // One call, held in the model.
    model.hold.store(true, Ordering::SeqCst);
    let held = hold_add_episode(&server, &token);
    model.entered.acquire().await.unwrap().forget();

    // A second call over HTTP.
    let second = server.post("search", Some(&token), "{}").await;
    assert_eq!(second.status, 503, "{}", second.body);
    assert_eq!(second.body["code"], "unavailable");
    assert_eq!(second.retry_after.as_deref(), Some("1"));
    assert_eq!(second.content_type, "application/problem+json");

    // A second call over MCP, which shares the cap.
    let mcp = server
        .http
        .post(server.mcp_url())
        .bearer_auth(server.mcp_token(&tenant, &["support"]))
        .header("accept", "application/json, text/event-stream")
        .header("content-type", "application/json")
        .body(r#"{"jsonrpc": "2.0", "id": 1, "method": "tools/list"}"#)
        .send()
        .await
        .unwrap();
    assert_eq!(mcp.status().as_u16(), 503);
    assert_eq!(mcp.headers()["retry-after"], "1");
    let problem: serde_json::Value = mcp.json().await.unwrap();
    assert_eq!(problem["code"], "unavailable", "{problem}");

    // The probes do not count toward the cap.
    assert_eq!(server.get("/healthz").await.status, 200);
    assert_eq!(server.get("/readyz").await.status, 200);

    // Once the held call ends, its slot is free.
    model.hold.store(false, Ordering::SeqCst);
    model.release.add_permits(1);
    assert_eq!(held.await.unwrap(), 200);
    let after = server.post("add_episode", Some(&token), EPISODE).await;
    assert_eq!(after.status, 200, "{}", after.body);
}

#[tokio::test]
async fn the_cap_allows_as_many_requests_as_it_names() {
    let db = TestDb::migrated().await;
    let model = HoldingModel::new();
    let server = capped(&db, model.clone(), 2).await;
    let tenant = db.default_tenant().await.to_string();
    let token = server.token(&tenant, &["support"]);

    model.hold.store(true, Ordering::SeqCst);
    let mut held = Vec::new();
    for _ in 0..2 {
        held.push(hold_add_episode(&server, &token));
        model.entered.acquire().await.unwrap().forget();
    }

    let third = server.post("search", Some(&token), "{}").await;
    assert_eq!(third.status, 503, "{}", third.body);
    assert_eq!(third.body["code"], "unavailable", "{}", third.body);

    model.hold.store(false, Ordering::SeqCst);
    model.release.add_permits(2);
    for call in held {
        assert_eq!(call.await.unwrap(), 200);
    }
}

#[tokio::test]
async fn a_panic_in_a_call_gets_a_500_and_the_next_call_succeeds() {
    let db = TestDb::migrated().await;
    let model = HoldingModel::new();
    let server = capped(&db, model.clone(), 1).await;
    let tenant = db.default_tenant().await.to_string();
    let token = server.token(&tenant, &["support"]);

    model.panic_next.store(true, Ordering::SeqCst);
    let panicked = server.post("add_episode", Some(&token), EPISODE).await;

    assert_eq!(panicked.status, 500, "{}", panicked.body);
    assert_eq!(panicked.content_type, "application/problem+json");
    assert_eq!(panicked.body["code"], "database");
    assert_eq!(panicked.body["detail"], "the call could not be completed");
    assert!(
        !panicked.body.to_string().contains("the model panicked"),
        "the panic's text reached the caller: {}",
        panicked.body
    );

    // The same server answers the next call. The cap is 1, so the panicked
    // call's slot came back too.
    let next = server.post("add_episode", Some(&token), EPISODE).await;
    assert_eq!(next.status, 200, "{}", next.body);
}

/// An Operation over MCP is a request like any other: a panic in it does not
/// end the server, and the next call succeeds.
#[tokio::test]
async fn a_panic_in_an_operation_over_mcp_does_not_stop_the_next_call() {
    use rmcp::model::{CallToolRequestParams, ProtocolVersion};
    use rmcp::transport::StreamableHttpClientTransport;
    use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
    use rmcp::{ClientLifecycleMode, ClientServiceExt};

    let db = TestDb::migrated().await;
    let model = HoldingModel::new();
    let server = capped(&db, model.clone(), 4).await;
    let tenant = db.default_tenant().await.to_string();
    let config = StreamableHttpClientTransportConfig::with_uri(server.mcp_url())
        .auth_header(server.mcp_token(&tenant, &["support"]));
    let client = ()
        .serve_with_lifecycle(
            StreamableHttpClientTransport::from_config(config),
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .unwrap();
    let call = || {
        let serde_json::Value::Object(arguments) = serde_json::from_str(EPISODE).unwrap() else {
            unreachable!()
        };
        CallToolRequestParams::new("add_episode").with_arguments(arguments)
    };

    model.panic_next.store(true, Ordering::SeqCst);
    let panicked = tokio::time::timeout(Duration::from_secs(20), client.call_tool(call()))
        .await
        .expect("the panicked call never answered");
    let panicked = panicked.unwrap();
    assert_eq!(panicked.is_error, Some(true), "{panicked:?}");
    let structured = panicked.structured_content.expect("structured content");
    assert_eq!(structured["code"], "database");
    assert_eq!(structured["detail"], "the call could not be completed");
    let next = client.call_tool(call()).await.unwrap();
    assert_ne!(next.is_error, Some(true), "{next:?}");
}

/// A rate limiter that panics, which is outside the call itself.
struct Panicking;

impl gnomon_server::RateLimiter for Panicking {
    fn check<'a>(
        &'a self,
        _identity: &'a gnomon_server::Identity<'a>,
        _operation: &'a str,
    ) -> gnomon_server::VerdictFuture<'a> {
        panic!("the limiter panicked")
    }
}

/// A panic that the gate does not catch, here in the rate limiter, is still a
/// 500 with the connection and the server standing.
#[tokio::test]
async fn a_panic_outside_the_call_gets_a_500_and_the_server_goes_on() {
    let server = Running::start_with_limiter(NO_DATABASE, Arc::new(Panicking)).await;
    let token = server.token("0192e5a0-0000-7000-8000-0000000000aa", &["support"]);

    let panicked = server.post("search", Some(&token), "{}").await;

    assert_eq!(panicked.status, 500, "{}", panicked.body);
    assert_eq!(panicked.body["code"], "database", "{}", panicked.body);
    assert_eq!(panicked.content_type, "application/problem+json");
    assert_eq!(panicked.body["detail"], "the call could not be completed");
    // The same server, on a new request, answers.
    assert_eq!(server.get("/healthz").await.status, 200);
    let refused = server.post("search", None, "{}").await;
    assert_eq!(refused.status, 401, "{}", refused.body);
    assert_eq!(refused.body["code"], "unauthenticated", "{}", refused.body);
}
