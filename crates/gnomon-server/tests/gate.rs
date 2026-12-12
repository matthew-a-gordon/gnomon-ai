//! The request gate (#283, ADR-0030): every call on the HTTP API, each MCP
//! tool and `gnomon mcp` over stdio passes one gate, which verifies the
//! token, asks the rate limiter, and only then reads the body. None of
//! these tests needs a database: the server's Store points at nothing, so a
//! call that gets past the gate fails with `unavailable`.

#![allow(clippy::unwrap_used)]

#[path = "../../gnomon/tests/issuer/mod.rs"]
mod issuer;
mod running;

use std::sync::Arc;
use std::time::Duration;

use gnomon_server::{App, Components, RateLimiter, Verdict};
use rmcp::model::{CallToolRequestParams, ProtocolVersion};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{ClientLifecycleMode, ClientServiceExt};
use running::{Running, Scripted};
use serde_json::{Value, json};

const NO_DATABASE: &str = "postgres://nobody@127.0.0.1:1/none";
const TENANT: &str = "0192e5a0-0000-7000-8000-0000000000aa";
/// A Tenant other than the tokens' [`TENANT`].
const OTHER_TENANT: &str = "0192e5a0-0000-7000-8000-0000000000bb";

/// The body size limit of these servers, small so an oversized body still
/// fits in the socket buffers and the client reads the whole answer.
const LIMIT: usize = 256;

/// A server that reads at most [`LIMIT`] bytes of a body, and asks
/// `limiter`, when there is one, before each call.
async fn server(limiter: Option<Arc<dyn RateLimiter>>) -> Running {
    let configure = move |app: App| {
        let app = app.with_max_body_bytes(LIMIT);
        match limiter {
            Some(limiter) => app.with_limiter(limiter),
            None => app,
        }
    };
    let pending = std::future::pending();
    Running::start_custom(
        NO_DATABASE,
        Components::all(),
        Arc::new(Scripted),
        configure,
        pending,
    )
    .await
}

/// A JSON body over [`LIMIT`] bytes.
fn oversized() -> String {
    format!(r#"{{"query": "{}"}}"#, "x".repeat(LIMIT * 4))
}

#[tokio::test]
async fn a_refused_token_with_a_body_over_the_limit_gets_401() {
    let server = server(None).await;

    let missing = server.post("search", None, &oversized()).await;
    let forged = server
        .post("search", Some("not.a.token"), &oversized())
        .await;

    assert_eq!(missing.status, 401, "{}", missing.body);
    assert_eq!(missing.body["code"], "unauthenticated");
    assert_eq!(forged.status, 401, "{}", forged.body);
    assert_eq!(forged.body["code"], "unauthenticated");
}

#[tokio::test]
async fn a_refused_token_with_a_body_that_is_not_json_gets_401() {
    let server = server(None).await;

    let missing = server.post("search", None, "{not json").await;
    let forged = server
        .post("search", Some("not.a.token"), "{not json")
        .await;

    assert_eq!(missing.status, 401, "{}", missing.body);
    assert_eq!(missing.body["code"], "unauthenticated");
    assert_eq!(forged.status, 401, "{}", forged.body);
    assert_eq!(forged.body["code"], "unauthenticated");
}

#[tokio::test]
async fn a_verified_caller_with_a_body_over_the_limit_gets_413() {
    let server = server(None).await;
    let token = server.token(TENANT, &["support"]);

    let reply = server.post("search", Some(&token), &oversized()).await;

    assert_eq!(reply.status, 413, "{}", reply.body);
    assert_eq!(reply.body["code"], "invalid_request");
}

/// A limiter that refuses every call.
struct Denying;

impl RateLimiter for Denying {
    fn check<'a>(
        &'a self,
        _identity: &'a gnomon_server::Identity<'a>,
        _operation: &'a str,
    ) -> gnomon_server::VerdictFuture<'a> {
        Box::pin(async {
            Verdict::Deny {
                retry_after: Duration::from_secs(1),
            }
        })
    }
}

/// The limiter answers before the body is read, so a caller it refuses
/// gets 429 whatever its body holds.
#[tokio::test]
async fn the_rate_limiter_answers_before_the_body_is_read() {
    let server = server(Some(Arc::new(Denying))).await;
    let token = server.token(TENANT, &["support"]);

    let too_large = server.post("search", Some(&token), &oversized()).await;
    let not_json = server.post("search", Some(&token), "{not json").await;

    assert_eq!(too_large.status, 429, "{}", too_large.body);
    assert_eq!(too_large.body["code"], "rate_limited");
    assert_eq!(not_json.status, 429, "{}", not_json.body);
    assert_eq!(not_json.body["code"], "rate_limited");
}

/// Over MCP the limiter answers before a tool reads its arguments, so a
/// caller it refuses gets `rate_limited` whatever the arguments hold, and a
/// tool's own refusals, such as `add_episode`'s of `wait`, come after it.
#[tokio::test]
async fn the_rate_limiter_answers_before_a_tool_reads_its_arguments() {
    // The default body limit: an MCP request is larger than [`LIMIT`].
    let server = Running::start_with_limiter(NO_DATABASE, Arc::new(Denying)).await;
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

    for (tool, arguments) in [
        ("search", json!({"colour": "red"})),
        ("add_episode", json!({"wait": true})),
    ] {
        let Value::Object(arguments) = arguments else {
            unreachable!()
        };
        let result = client
            .call_tool(CallToolRequestParams::new(tool).with_arguments(arguments))
            .await
            .unwrap();
        assert_eq!(result.is_error, Some(true), "{tool}");
        let structured = result.structured_content.expect("structured content");
        assert_eq!(structured["code"], "rate_limited", "{tool}");
    }
}

/// The detail of every refused token (#289, ADR-0030).
const REFUSED: &str = "the token was refused";

/// The detail of a request that carries no bearer token.
const NO_TOKEN: &str = "the request has no bearer token";

/// A token whose signature is another token's, so only the signature check
/// fails.
fn with_a_bad_signature(token: &str, other: &str) -> String {
    let (signed, _) = token.rsplit_once('.').unwrap();
    let (_, signature) = other.rsplit_once('.').unwrap();
    format!("{signed}.{signature}")
}

/// `POST /mcp` with `token`. MCP's guard answers before the request is
/// read, so the body need not be a JSON-RPC message.
async fn post_mcp(server: &Running, token: Option<&str>) -> (u16, Option<String>, Value) {
    let mut request = server.http.post(server.mcp_url()).body("{}");
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    let response = request.send().await.unwrap();
    let status = response.status().as_u16();
    let challenge = response
        .headers()
        .get("www-authenticate")
        .map(|v| v.to_str().unwrap().to_owned());
    (status, challenge, response.json().await.unwrap())
}

/// The refusal does not say which check failed, so a caller probing tokens
/// cannot tell an expired token from a wrong audience, an unknown key, an
/// unknown issuer, a bad signature or a token for the other trust set.
#[tokio::test]
async fn every_refused_token_gets_the_same_detail_on_http_and_mcp() {
    let server = Running::start(NO_DATABASE, Components::all()).await;
    let scopes = ["support".to_owned()];
    let api = |kind| server.issuer.token(kind, TENANT, &scopes);
    let mcp = |kind| server.issuer.mcp_token(kind, TENANT, &scopes);
    let api_signature = with_a_bad_signature(
        &api("valid"),
        &server.issuer.token("valid", OTHER_TENANT, &scopes),
    );
    let mcp_signature = with_a_bad_signature(
        &mcp("valid"),
        &server.issuer.mcp_token("valid", OTHER_TENANT, &scopes),
    );
    let worker = server.worker_token(TENANT, "support");
    let refused = [
        ("expired", api("expired"), mcp("expired")),
        ("wrong audience", api("wrong_audience"), api("valid")),
        ("unknown key", api("rotated_key"), mcp("rotated_key")),
        (
            "unknown issuer",
            api("unknown_issuer"),
            mcp("unknown_issuer"),
        ),
        ("bad signature", api_signature, mcp_signature),
        ("wrong route", worker.clone(), worker),
    ];

    for (what, on_api, on_mcp) in refused {
        let reply = server
            .post("search", Some(&on_api), r#"{"query": "q"}"#)
            .await;
        assert_eq!(reply.status, 401, "{what}: {}", reply.body);
        assert_eq!(reply.body["code"], "unauthenticated", "{what}");
        assert_eq!(reply.body["detail"], REFUSED, "{what}");
        assert_eq!(reply.www_authenticate.as_deref(), Some("Bearer"), "{what}");

        let (status, challenge, body) = post_mcp(&server, Some(&on_mcp)).await;
        assert_eq!(status, 401, "{what}: {body}");
        assert_eq!(body["code"], "unauthenticated", "{what}");
        assert_eq!(body["detail"], REFUSED, "{what}");
        let challenge = challenge.unwrap_or_default();
        assert!(
            challenge.starts_with(r#"Bearer error="invalid_token", resource_metadata=""#),
            "{what}: {challenge}"
        );
    }
}

/// A request with no token gets its own detail, and the challenges are the
/// ones it had before.
#[tokio::test]
async fn a_missing_token_gets_the_no_bearer_token_detail() {
    let server = Running::start(NO_DATABASE, Components::all()).await;

    let reply = server.post("search", None, r#"{"query": "q"}"#).await;
    let (status, challenge, body) = post_mcp(&server, None).await;

    assert_eq!(reply.status, 401, "{}", reply.body);
    assert_eq!(reply.body["code"], "unauthenticated");
    assert_eq!(reply.body["detail"], NO_TOKEN);
    assert_eq!(reply.www_authenticate.as_deref(), Some("Bearer"));
    assert_eq!(status, 401, "{body}");
    assert_eq!(body["code"], "unauthenticated");
    assert_eq!(body["detail"], NO_TOKEN);
    assert_eq!(
        challenge.as_deref(),
        Some(
            format!(
                r#"Bearer resource_metadata="{}/.well-known/oauth-protected-resource/mcp""#,
                server.base
            )
            .as_str()
        )
    );
}

/// A Tenant other than the token's is not a refused token: it keeps its
/// code, its status and its detail, on HTTP and on an MCP tool.
#[tokio::test]
async fn a_tenant_mismatch_keeps_its_403_and_its_detail() {
    let server = Running::start(NO_DATABASE, Components::all()).await;
    let detail = "the Tenant does not match the token's Tenant";

    let token = server.token(TENANT, &["support"]);
    let body = json!({"tenant": OTHER_TENANT, "query": "q"}).to_string();
    let reply = server.post("search", Some(&token), &body).await;
    assert_eq!(reply.status, 403, "{}", reply.body);
    assert_eq!(reply.body["code"], "tenant_mismatch");
    assert_eq!(reply.body["detail"], detail);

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
    let Value::Object(arguments) = json!({"tenant": OTHER_TENANT, "query": "q"}) else {
        unreachable!()
    };
    let result = client
        .call_tool(CallToolRequestParams::new("search").with_arguments(arguments))
        .await
        .unwrap();
    assert_eq!(result.is_error, Some(true));
    let structured = result.structured_content.expect("structured content");
    assert_eq!(structured["code"], "tenant_mismatch");
    assert_eq!(structured["detail"], detail);
}
