//! The rate limiter seam (#68, ADR-0017): a limiter that refuses a call
//! gets 429 with `Retry-After` on HTTP and a `rate_limited` tool error on
//! MCP, after verification and before the handler. None of these tests
//! needs a database: the server's Store points at nothing, so a call that
//! reaches the handler fails with a database error, which tells it apart
//! from one the limiter stopped.

#![allow(clippy::unwrap_used)]

#[path = "../../gnomon/tests/issuer/mod.rs"]
mod issuer;
mod running;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gnomon::TenantId;
use gnomon::config::Config;
use gnomon_server::{Identity, Permit, RateLimiter, Verdict, VerdictFuture};
use rmcp::model::{CallToolRequestParams, ProtocolVersion};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{ClientLifecycleMode, ClientServiceExt};
use running::Running;
use serde_json::{Value, json};

const NO_DATABASE: &str = "postgres://nobody@127.0.0.1:1/none";
const TENANT: &str = "0192e5a0-0000-7000-8000-0000000000aa";

/// One call the limiter was asked about.
#[derive(Debug, Clone, PartialEq)]
struct Seen {
    issuer: String,
    subject: Option<String>,
    tenant: Option<TenantId>,
    operation: String,
}

/// Records every call, and refuses it when `deny` says how long to wait.
struct Recording {
    deny: Option<Duration>,
    seen: Mutex<Vec<Seen>>,
}

impl Recording {
    fn new(deny: Option<Duration>) -> Arc<Recording> {
        Arc::new(Recording {
            deny,
            seen: Mutex::new(Vec::new()),
        })
    }

    fn denying(seconds: f64) -> Arc<Recording> {
        Recording::new(Some(Duration::from_secs_f64(seconds)))
    }

    fn seen(&self) -> Vec<Seen> {
        self.seen.lock().unwrap().clone()
    }
}

impl RateLimiter for Recording {
    fn check<'a>(&'a self, identity: &'a Identity<'a>, operation: &'a str) -> VerdictFuture<'a> {
        self.seen.lock().unwrap().push(Seen {
            issuer: identity.issuer.to_owned(),
            subject: identity.subject.map(str::to_owned),
            tenant: identity.tenant,
            operation: operation.to_owned(),
        });
        let verdict = match self.deny {
            Some(retry_after) => Verdict::Deny { retry_after },
            None => Verdict::Allow(Permit::default()),
        };
        Box::pin(async move { verdict })
    }
}

fn get_as_of_body() -> String {
    json!({"tenant": TENANT, "target": {"type": "episode", "id": "0192e5a0-0000-7000-8000-000000000001"}})
        .to_string()
}

async fn post_api(server: &Running, token: Option<&str>) -> reqwest::Response {
    let mut request = server
        .http
        .post(format!("{}/v1/get_as_of", server.base))
        .header("content-type", "application/json")
        .body(get_as_of_body());
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    request.send().await.unwrap()
}

#[tokio::test]
async fn a_denied_http_call_gets_429_with_retry_after() {
    let limiter = Recording::denying(1.2);
    let server = Running::start_with_limiter(NO_DATABASE, limiter.clone()).await;
    let token = server.token(TENANT, &["support"]);

    let response = post_api(&server, Some(&token)).await;

    assert_eq!(response.status(), 429);
    // 1.2 seconds rounds up to a whole second count.
    assert_eq!(response.headers()["retry-after"], "2");
    assert_eq!(
        response.headers()["content-type"],
        "application/problem+json"
    );
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["code"], "rate_limited");
    assert_eq!(body["status"], 429);
    let seen = limiter.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].operation, "get_as_of");
    assert_eq!(
        seen[0].subject.as_deref(),
        Some("5b0a9c1e-0000-4000-8000-000000000001")
    );
    assert_eq!(seen[0].tenant, Some(TenantId(TENANT.parse().unwrap())));
}

#[tokio::test]
async fn an_allowed_http_call_reaches_the_handler() {
    let limiter = Recording::new(None);
    let server = Running::start_with_limiter(NO_DATABASE, limiter.clone()).await;
    let token = server.token(TENANT, &["support"]);

    let response = post_api(&server, Some(&token)).await;

    // The handler ran and could not reach the database.
    assert_eq!(response.status(), 503);
    assert_eq!(limiter.seen().len(), 1);
}

#[tokio::test]
async fn a_call_that_fails_verification_never_asks_the_limiter() {
    let limiter = Recording::denying(1.0);
    let server = Running::start_with_limiter(NO_DATABASE, limiter.clone()).await;

    let missing = post_api(&server, None).await;
    let forged = post_api(&server, Some("not.a.token")).await;

    assert_eq!(missing.status(), 401);
    assert_eq!(forged.status(), 401);
    assert!(limiter.seen().is_empty());
}

#[tokio::test]
async fn the_default_limiter_allows_every_call() {
    let server = Running::without_database().await;
    let token = server.token(TENANT, &["support"]);

    let response = post_api(&server, Some(&token)).await;

    assert_eq!(response.status(), 503);
}

#[tokio::test]
async fn a_denied_mcp_call_is_a_rate_limited_tool_error() {
    let limiter = Recording::denying(3.0);
    let server = Running::start_with_limiter(NO_DATABASE, limiter.clone()).await;
    let token = server.mcp_token(TENANT, &["support"]);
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
    let Value::Object(arguments) = json!({"query": "anything"}) else {
        unreachable!()
    };

    let result = client
        .call_tool(CallToolRequestParams::new("context").with_arguments(arguments))
        .await
        .unwrap();

    assert_eq!(result.is_error, Some(true));
    let structured = result.structured_content.expect("structured content");
    assert_eq!(structured["code"], "rate_limited");
    let seen = limiter.seen();
    assert_eq!(seen.len(), 1);
    assert_eq!(seen[0].operation, "context");
    assert_eq!(seen[0].tenant, Some(TenantId(TENANT.parse().unwrap())));
}

#[test]
fn the_configuration_reserves_a_limits_section() {
    let config = Config::from_toml("[limits]\n", []).unwrap();
    assert_eq!(config.limits, Default::default());
    // An unknown key is refused like any other.
    let refused = Config::from_toml("[limits]\nrequests_per_second = 5\n", []).unwrap_err();
    assert!(
        refused
            .to_string()
            .contains("unknown field `requests_per_second`"),
        "{refused}"
    );
}

/// A limiter's verdict can be logged, and the log says nothing of what the
/// permit holds.
#[test]
fn a_permit_prints_without_the_value_it_holds() {
    let verdict = Verdict::Allow(Permit::new("a lease token"));
    assert_eq!(format!("{verdict:?}"), "Allow(Permit { .. })");
}
