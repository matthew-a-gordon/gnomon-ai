//! MCP over Streamable HTTP in `gnomon serve` (#65, ADR-0019), driven by a
//! real MCP client, rmcp's, and by plain HTTP where a test reads a header.
//!
//! The server is an OAuth resource server: it serves RFC 9728 protected
//! resource metadata, answers a request without an accepted token with the
//! 401 challenge, accepts only a token whose `aud` is an issuer's
//! `mcp_audience`, refuses a request from an Origin it does not trust, and
//! runs each tool as `Store::as_user` with the verified claims.

#[path = "../../gnomon/tests/issuer/mod.rs"]
mod issuer;
mod running;
#[path = "../../gnomon/tests/support/mod.rs"]
mod support;

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use gnomon::auth::{IssuerConfig, Verifier};
use gnomon::config::{EmbedderConfig, McpConfig};
use gnomon::model::Models;
use gnomon::pipeline::{ContextRequest, Ontology, Pipeline};
use gnomon::{ConnectOptions, Store, Tls};
use gnomon_server::{App, Components};
use rmcp::model::{CallToolRequestParams, CallToolResult, ProtocolVersion};
use rmcp::service::{RoleClient, RunningService};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{ClientLifecycleMode, ClientServiceExt, service::ClientInitializeError};
use running::{Running, Scripted};
use serde_json::{Map, Value, json};
use support::erasure::{World, at};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

/// Where the metadata of the endpoint at `base` is (RFC 9728 section 3.1).
fn metadata_url(base: &str) -> String {
    format!("{base}/.well-known/oauth-protected-resource/mcp")
}

fn no_database() -> &'static str {
    "postgres://nobody@127.0.0.1:1/none"
}

type Client = RunningService<RoleClient, ()>;

/// An MCP client of the 2026-07-28 revision, connected to `url` with
/// `token` as its bearer token and `origin` as its `Origin`, when given.
async fn connect(
    url: &str,
    token: Option<&str>,
    origin: Option<&str>,
) -> Result<Client, ClientInitializeError> {
    let mut config = StreamableHttpClientTransportConfig::with_uri(url.to_owned());
    if let Some(token) = token {
        config = config.auth_header(token.to_owned());
    }
    if let Some(origin) = origin {
        config = config.custom_headers(HashMap::from([(
            reqwest::header::ORIGIN,
            origin.parse().unwrap(),
        )]));
    }
    ().serve_with_lifecycle(
        StreamableHttpClientTransport::from_config(config),
        ClientLifecycleMode::Discover {
            preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        },
    )
    .await
}

async fn call(client: &Client, tool: &'static str, arguments: Value) -> CallToolResult {
    let Value::Object(arguments) = arguments else {
        panic!("arguments are an object");
    };
    client
        .call_tool(CallToolRequestParams::new(tool).with_arguments(arguments))
        .await
        .unwrap()
}

fn text(result: &CallToolResult) -> &str {
    &result.content[0].as_text().expect("a text block").text
}

/// A JSON-RPC request a client of the 2026-07-28 revision would send, for
/// a test that reads the HTTP answer.
async fn post(server: &Running, token: Option<&str>, origin: Option<&str>) -> reqwest::Response {
    let mut request = server
        .http
        .post(server.mcp_url())
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .header("mcp-protocol-version", "2026-07-28")
        .header("mcp-method", "server/discover")
        .body(
            json!({"jsonrpc": "2.0", "id": 1, "method": "server/discover", "params": {"_meta": {
                "io.modelcontextprotocol/protocolVersion": "2026-07-28",
                "io.modelcontextprotocol/clientInfo": {"name": "plain-http", "version": "0"},
                "io.modelcontextprotocol/clientCapabilities": {}
            }}})
            .to_string(),
        );
    if let Some(token) = token {
        request = request.bearer_auth(token);
    }
    if let Some(origin) = origin {
        request = request.header("origin", origin);
    }
    request.send().await.unwrap()
}

fn header(response: &reqwest::Response, name: &str) -> Option<String> {
    response
        .headers()
        .get(name)
        .map(|v| v.to_str().unwrap().to_owned())
}

/// RFC 9728: the metadata names the endpoint as the resource and lists the
/// deployment's user issuers as its authorization servers. The server also
/// trusts a worker issuer, which is not listed: MCP refuses its tokens.
#[tokio::test]
async fn the_metadata_lists_the_issuers_as_authorization_servers() {
    let server = Running::start(no_database(), Components::all()).await;
    let response = server
        .http
        .get(metadata_url(&server.base))
        .send()
        .await
        .unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        header(&response, "content-type").unwrap(),
        "application/json"
    );
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["resource"], server.mcp_url());
    assert_eq!(
        body["authorization_servers"],
        json!(["https://issuer.test/auth/v1"])
    );
    assert_eq!(body["bearer_methods_supported"], json!(["header"]));

    let configured = Running::start_with_mcp(
        no_database(),
        McpConfig {
            resource: Some("https://gnomon.example/mcp".to_owned().try_into().unwrap()),
            ..McpConfig::default()
        },
    )
    .await;
    let body: Value = configured
        .http
        .get(metadata_url(&configured.base))
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(body["resource"], "https://gnomon.example/mcp");
    let challenge = header(&post(&configured, None, None).await, "www-authenticate").unwrap();
    assert_eq!(
        challenge,
        r#"Bearer resource_metadata="https://gnomon.example/.well-known/oauth-protected-resource/mcp""#
    );
}

/// A request with no token gets the 401 challenge, which names the metadata,
/// and a client that follows it finds the issuers there (ADR-0019).
#[tokio::test]
async fn an_unauthenticated_request_gets_the_challenge() {
    let server = Running::start(no_database(), Components::all()).await;
    let expected = format!(
        r#"Bearer resource_metadata="{}""#,
        metadata_url(&server.base)
    );

    let response = post(&server, None, None).await;
    assert_eq!(response.status(), 401);
    assert_eq!(header(&response, "www-authenticate").unwrap(), expected);
    assert_eq!(
        header(&response, "content-type").unwrap(),
        "application/problem+json"
    );
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["code"], "unauthenticated");

    let get = server.http.get(server.mcp_url()).send().await.unwrap();
    assert_eq!(get.status(), 401);
    assert_eq!(header(&get, "www-authenticate").unwrap(), expected);

    let refused = connect(&server.mcp_url(), None, None).await.unwrap_err();
    let challenge = refused.auth_challenge().expect("a challenge").to_owned();
    assert_eq!(challenge, expected);
    let url = challenge
        .split('"')
        .nth(1)
        .expect("the challenge quotes a URL");
    let metadata: Value = server
        .http
        .get(url)
        .send()
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(metadata["resource"], server.mcp_url());
}

/// Every token the verifier refuses gets the challenge with
/// `invalid_token` (RFC 6750 section 3.1), among them a token issued for
/// the HTTP API and one for another service: only the issuer's
/// `mcp_audience` names this server.
#[tokio::test]
async fn every_refused_token_gets_the_challenge() {
    let server = Running::start(no_database(), Components::all()).await;
    let tenant = support::tenant().to_string();
    let scopes = vec!["support".to_owned()];
    let expected = format!(
        r#"Bearer error="invalid_token", resource_metadata="{}""#,
        metadata_url(&server.base)
    );
    let mut refused = vec![
        (
            "an API token",
            server.issuer.token("valid", &tenant, &scopes),
        ),
        ("not a JWT", "not-a-token".to_owned()),
    ];
    for kind in [
        "wrong_audience",
        "expired",
        "unknown_issuer",
        "alg_none",
        "signed_with_public_key",
        "rotated_key",
        // A worker token, and a user token that claims a worker's role
        // (ADR-0018).
        "worker",
        "user_with_worker_role",
    ] {
        refused.push((kind, server.issuer.mcp_token(kind, &tenant, &scopes)));
    }
    for (what, token) in refused {
        let response = post(&server, Some(&token), None).await;
        assert_eq!(response.status(), 401, "{what}");
        assert_eq!(
            header(&response, "www-authenticate").as_deref(),
            Some(expected.as_str()),
            "{what}"
        );
        let body: Value = response.json().await.unwrap();
        assert_eq!(body["code"], "unauthenticated", "{what}");

        let error = connect(&server.mcp_url(), Some(&token), None)
            .await
            .unwrap_err();
        assert_eq!(error.auth_challenge(), Some(expected.as_str()), "{what}");
    }

    // A scheme other than Bearer carries no bearer token at all.
    let basic = server
        .http
        .post(server.mcp_url())
        .header(
            "authorization",
            format!("Basic {}", server.mcp_token(&tenant, &["support"])),
        )
        .send()
        .await
        .unwrap();
    assert_eq!(basic.status(), 401);
    assert_eq!(
        header(&basic, "www-authenticate").unwrap(),
        format!(
            r#"Bearer resource_metadata="{}""#,
            metadata_url(&server.base)
        )
    );
}

/// The audiences do not overlap the other way either: a token issued for
/// the MCP server is refused by the HTTP API.
#[tokio::test]
async fn a_token_for_the_mcp_server_is_refused_by_the_http_api() {
    let server = Running::start(no_database(), Components::all()).await;
    let tenant = support::tenant().to_string();
    let token = server.mcp_token(&tenant, &["support"]);
    let reply = server
        .post(
            "get_as_of",
            Some(&token),
            r#"{"target": {"type": "episode", "id": "0192e5a0-0000-7000-8000-000000000001"}, "known_at": "not a time"}"#,
        )
        .await;
    assert_eq!(reply.status, 401);
    assert_eq!(reply.body["code"], "unauthenticated");
}

/// Keys that cannot be fetched are the server's trouble: 503, and no
/// challenge, since a new token would not help.
#[tokio::test]
async fn keys_that_cannot_be_fetched_are_unavailable() {
    let server = Running::start(no_database(), Components::all()).await;
    server.issuer.keys().fail_with(500);
    let tenant = support::tenant().to_string();
    let response = post(
        &server,
        Some(&server.mcp_token(&tenant, &["support"])),
        None,
    )
    .await;
    assert_eq!(response.status(), 503);
    assert_eq!(header(&response, "www-authenticate"), None);
    let body: Value = response.json().await.unwrap();
    assert_eq!(body["code"], "unavailable");
}

/// Origin validation is on: a request that carries an Origin the
/// configuration does not list is refused before its token is read, so a
/// web page cannot drive the server. A client that sends no Origin, as a
/// non-browser client does, passes.
#[tokio::test]
async fn a_request_from_an_untrusted_origin_is_refused() {
    let server = Running::start(no_database(), Components::all()).await;
    let tenant = support::tenant().to_string();
    let token = server.mcp_token(&tenant, &["support"]);
    for origin in ["https://attacker.example", "null", "not an origin"] {
        for token in [Some(token.as_str()), None] {
            let response = post(&server, token, Some(origin)).await;
            assert_eq!(response.status(), 403, "{origin}");
            assert_eq!(header(&response, "www-authenticate"), None, "{origin}");
            let body: Value = response.json().await.unwrap();
            assert_eq!(body["code"], "forbidden", "{origin}");
        }
    }
    assert!(
        connect(
            &server.mcp_url(),
            Some(&token),
            Some("https://attacker.example")
        )
        .await
        .is_err()
    );
    connect(&server.mcp_url(), Some(&token), None)
        .await
        .unwrap();

    let trusting = Running::start_with_mcp(
        no_database(),
        McpConfig {
            allowed_origins: vec!["https://app.example".to_owned().try_into().unwrap()],
            ..McpConfig::default()
        },
    )
    .await;
    let token = trusting.mcp_token(&tenant, &["support"]);
    for origin in [
        "https://app.example:8443",
        "http://app.example",
        "https://other.example",
    ] {
        let response = post(&trusting, Some(&token), Some(origin)).await;
        assert_eq!(response.status(), 403, "{origin}");
    }
    for origin in [
        "https://app.example",
        "https://app.example:443",
        "HTTPS://APP.example",
    ] {
        let response = post(&trusting, Some(&token), Some(origin)).await;
        assert_eq!(response.status(), 200, "{origin}");
    }
    connect(
        &trusting.mcp_url(),
        Some(&token),
        Some("https://app.example"),
    )
    .await
    .unwrap();
}

/// An Origin list entry that is not an origin fails at start, so a typo
/// does not leave a list that trusts nothing the operator meant.
#[test]
fn an_origin_that_is_not_one_is_a_configuration_error() {
    for (origin, valid) in [
        ("https://app.example", true),
        ("http://localhost:5173", true),
        ("https://app.example/path", false),
        ("app.example", false),
        ("*", false),
    ] {
        let config =
            gnomon::config::Config::from_value(json!({"mcp": {"allowed_origins": [origin]}}), []);
        assert_eq!(config.is_ok(), valid, "{origin}");
    }
    let bad_resource =
        gnomon::config::Config::from_value(json!({"mcp": {"resource": "gnomon.example/mcp"}}), []);
    assert!(bad_resource.is_err());
}

/// The client speaks 2026-07-28 with the server, which lists `context` as a
/// read-only tool, and serves no session.
#[tokio::test]
async fn the_server_speaks_2026_07_28_and_lists_context_as_read_only() {
    let server = Running::start(no_database(), Components::all()).await;
    let tenant = support::tenant().to_string();
    let token = server.mcp_token(&tenant, &["support"]);
    let client = connect(&server.mcp_url(), Some(&token), None)
        .await
        .unwrap();
    let tools = client.list_all_tools().await.unwrap();
    let names: Vec<&str> = tools.iter().map(|t| t.name.as_ref()).collect();
    assert_eq!(names, ["context"]);
    let context = &tools[0];
    let hints = context.annotations.as_ref().expect("annotations");
    assert_eq!(hints.read_only_hint, Some(true));
    assert_eq!(hints.open_world_hint, Some(false));
    assert_eq!(context.input_schema["required"], json!(["query"]));
    assert!(context.description.as_deref().unwrap().contains("Context"));

    let response = post(&server, Some(&token), None).await;
    assert_eq!(response.status(), 200);
    assert_eq!(header(&response, "mcp-session-id"), None);
    let body = response.text().await.unwrap();
    assert!(body.contains("2026-07-28"), "{body}");

    // A client of an earlier revision starts with `initialize`, which this
    // server does not serve.
    let legacy = server
        .http
        .post(server.mcp_url())
        .bearer_auth(&token)
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body(
            json!({"jsonrpc": "2.0", "id": 1, "method": "initialize", "params": {
                "protocolVersion": "2025-11-25",
                "capabilities": {},
                "clientInfo": {"name": "old", "version": "0"}
            }})
            .to_string(),
        )
        .send()
        .await
        .unwrap();
    let status = legacy.status().as_u16();
    let body = legacy.text().await.unwrap();
    assert!(
        status >= 400 || body.contains("\"error\""),
        "{status}: {body}"
    );
    assert!(!body.contains("\"result\""), "{body}");
}

/// A request the tool cannot read, and a Tenant the token does not carry,
/// are tool errors with the shared code, so the model can read them.
#[tokio::test]
async fn a_tool_error_carries_the_shared_code() {
    let server = Running::start(no_database(), Components::all()).await;
    let tenant = support::tenant().to_string();
    let client = connect(
        &server.mcp_url(),
        Some(&server.mcp_token(&tenant, &["support"])),
        None,
    )
    .await
    .unwrap();
    for (arguments, code) in [
        (
            json!({"tenant": support::tenant().to_string(), "query": "gizmo"}),
            "tenant_mismatch",
        ),
        (
            json!({"query": "gizmo", "valid_at": "not a time"}),
            "invalid_request",
        ),
        (
            json!({"query": "gizmo", "colour": "red"}),
            "invalid_request",
        ),
        (json!({"tenant": tenant, "query": "gizmo"}), "unavailable"),
    ] {
        let result = call(&client, "context", arguments.clone()).await;
        assert_eq!(result.is_error, Some(true), "{arguments}");
        let error = result
            .structured_content
            .clone()
            .expect("a structured error");
        assert_eq!(error["code"], code, "{arguments}");
        assert!(text(&result).starts_with(code), "{arguments}");
    }
}

/// With MCP off, neither the endpoint nor its metadata is served.
#[tokio::test]
async fn mcp_can_be_turned_off() {
    let server = Running::start(
        no_database(),
        Components {
            mcp: false,
            ..Components::all()
        },
    )
    .await;
    let tenant = support::tenant().to_string();
    let token = server.mcp_token(&tenant, &["support"]);
    assert_eq!(post(&server, Some(&token), None).await.status(), 404);
    let metadata = server
        .http
        .get(metadata_url(&server.base))
        .send()
        .await
        .unwrap();
    assert_eq!(metadata.status(), 404);
}

fn claims(w: &World, scopes: &[&str]) -> Map<String, Value> {
    let Value::Object(claims) = json!({
        "role": "authenticated",
        "app_metadata": { "tenant_id": w.tenant.0.to_string(), "scopes": scopes }
    }) else {
        unreachable!()
    };
    claims
}

/// `context` runs as the signed-in caller under row-level security, and its
/// text is the text the core's `Pipeline::context` gives the same caller
/// (#49, story 79). A caller who sees `support` does not get the `hr` Node.
#[tokio::test]
async fn context_runs_as_the_caller_and_matches_the_core() {
    let w = World::new().await;
    let e = w.episode_in("support", at(2024, 1, 1), "an Episode").await;
    w.node_in("support", "account", e, json!({"name": "gizmo one"}))
        .await;
    let h = w.episode_in("hr", at(2024, 1, 1), "an Episode").await;
    w.node_in("hr", "account", h, json!({"name": "gizmo payroll"}))
        .await;
    let server = Running::start(&w.db.login_url(), Components::all()).await;
    let core = Pipeline::new(
        Models::new(Arc::new(Scripted), Arc::new(Scripted)),
        Ontology::default(),
    );
    let tenant = w.tenant.0.to_string();

    for (scopes, sees_hr) in [(vec!["support"], false), (vec!["support", "hr"], true)] {
        let token = server.mcp_token(&tenant, &scopes);
        let client = connect(&server.mcp_url(), Some(&token), None)
            .await
            .unwrap();
        let result = call(
            &client,
            "context",
            json!({
                "tenant": tenant,
                "query": "gizmo",
                "valid_at": "2025-01-01T00:00:00Z",
                "max_tokens": 10000
            }),
        )
        .await;
        assert_ne!(result.is_error, Some(true), "{result:?}");
        let mut request = ContextRequest::new("gizmo", 10_000);
        request.tenant = Some(w.tenant);
        request.valid_at = Some(at(2025, 1, 1));
        let expected = core
            .context(&w.store.as_user(claims(&w, &scopes)), request)
            .await
            .unwrap();
        assert_eq!(text(&result), expected.text, "{scopes:?}");
        assert_eq!(result.content.len(), 1);
        assert!(text(&result).contains("gizmo one"), "{scopes:?}");
        assert_eq!(
            text(&result).contains("gizmo payroll"),
            sees_hr,
            "{scopes:?}"
        );
    }
}

/// What a fake embedding endpoint received, as raw HTTP text.
#[derive(Clone, Default)]
struct Received(Arc<Mutex<Vec<String>>>);

/// An embedding endpoint that records each request and fails it, so Context
/// falls back to a Search by text.
async fn recording_endpoint() -> (String, Received) {
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1", listener.local_addr().unwrap());
    let received = Received::default();
    let log = received.clone();
    tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                return;
            };
            let log = log.clone();
            tokio::spawn(async move {
                let mut seen = Vec::new();
                let mut buffer = [0u8; 4096];
                loop {
                    match socket.read(&mut buffer).await {
                        Ok(0) | Err(_) => break,
                        Ok(n) => seen.extend_from_slice(&buffer[..n]),
                    }
                    let text = String::from_utf8_lossy(&seen);
                    if let Some((head, body)) = text.split_once("\r\n\r\n") {
                        let length = head
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if body.len() >= length {
                            break;
                        }
                    }
                }
                log.0
                    .lock()
                    .unwrap()
                    .push(String::from_utf8_lossy(&seen).into_owned());
                let _ = socket
                    .write_all(b"HTTP/1.1 500 X\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                    .await;
                let _ = socket.shutdown().await;
            });
        }
    });
    (url, received)
}

/// The server never passes the caller's token on (#49, story 76): the
/// embedding call `context` makes carries the endpoint's own key and no
/// part of the token the client sent.
#[tokio::test]
async fn the_token_is_not_passed_through_to_another_service() {
    let w = World::new().await;
    let e = w.episode_in("support", at(2024, 1, 1), "an Episode").await;
    w.node_in("support", "account", e, json!({"name": "gizmo one"}))
        .await;
    let (endpoint, received) = recording_endpoint().await;
    let embedder: EmbedderConfig = serde_json::from_value(json!({
        "adapter": "openai",
        "base_url": endpoint,
        "model": "an-embedding-model",
        "api_key_env": "EMBEDDING_KEY",
        "max_batch": 8,
        "max_input_tokens": 512
    }))
    .unwrap();
    let embedder =
        gnomon::embed::embedder(&embedder, |_| Some("the-endpoints-own-key".into())).unwrap();

    let issuer = issuer::TestIssuer::start().await;
    let issuers: Vec<IssuerConfig> = serde_json::from_value(json!([issuer.entry.clone()])).unwrap();
    let store = Store::connect(
        &w.db.login_url(),
        &ConnectOptions::default().tls(Tls::plaintext()),
    )
    .await
    .unwrap();
    let pipeline = Pipeline::new(
        Models::new(Arc::new(Scripted), Arc::new(Scripted)),
        Ontology::default(),
    )
    .with_embedder(embedder);
    let app = Arc::new(App::new(
        store,
        pipeline,
        Verifier::with_env(&issuers, |_| None).unwrap(),
    ));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/mcp", listener.local_addr().unwrap());
    let server = tokio::spawn(gnomon_server::serve(
        listener,
        app,
        Components::all(),
        std::future::pending(),
    ));

    let tenant = w.tenant.0.to_string();
    let token = issuer.mcp_token("valid", &tenant, &["support".to_owned()]);
    let client = connect(&url, Some(&token), None).await.unwrap();
    let result = call(
        &client,
        "context",
        json!({"tenant": tenant, "query": "gizmo", "valid_at": "2025-01-01T00:00:00Z"}),
    )
    .await;
    assert_ne!(result.is_error, Some(true), "{result:?}");
    assert!(text(&result).contains("gizmo one"));

    let received = received.0.lock().unwrap().clone();
    assert!(!received.is_empty(), "context made no embedding call");
    let signature = token.rsplit('.').next().unwrap();
    for request in &received {
        assert!(request.contains("the-endpoints-own-key"), "{request}");
        assert!(!request.contains(signature), "{request}");
        assert!(!request.contains(&token), "{request}");
    }
    server.abort();
}
