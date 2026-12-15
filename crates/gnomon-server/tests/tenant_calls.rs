//! The per-Tenant cap on `add_episode` and `maintain` calls in flight
//! (#305), on a server whose limiter is `TenantCalls` and whose model holds
//! each call until the test lets it go.

#![allow(clippy::unwrap_used)]

#[path = "../../gnomon/tests/issuer/mod.rs"]
mod issuer;
mod running;
#[path = "../../gnomon/tests/support/mod.rs"]
mod support;

use std::num::NonZeroUsize;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gnomon::config::Config;
use gnomon::model::{ModelClient, ModelFuture, ModelReply, ModelRequest};
use gnomon_conformance::script::scripted_reply;
use gnomon_server::{App, Components, TenantCalls};
use issuer::TestIssuer;
use rmcp::model::{CallToolRequestParams, ProtocolVersion};
use rmcp::transport::StreamableHttpClientTransport;
use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
use rmcp::{ClientLifecycleMode, ClientServiceExt};
use running::{Reply, Running};
use serde_json::{Value, json};
use support::TestDb;
use tokio::net::TcpListener;
use tokio::sync::{Semaphore, oneshot};
use tokio::task::JoinHandle;

/// How the test ends a model call it holds.
enum Ending {
    Reply,
    Panic,
}

/// The scripted model. While it holds, each call waits for the test to say
/// how it ends.
struct HoldingModel {
    held: Mutex<Vec<oneshot::Sender<Ending>>>,
    /// One permit for each call the model has taken and holds.
    entered: Semaphore,
    open: std::sync::atomic::AtomicBool,
}

impl HoldingModel {
    fn new() -> Arc<HoldingModel> {
        Arc::new(HoldingModel {
            held: Mutex::default(),
            entered: Semaphore::new(0),
            open: std::sync::atomic::AtomicBool::new(false),
        })
    }

    /// Waits for the next call the model holds.
    async fn entered(&self) {
        let entered = tokio::time::timeout(Duration::from_secs(30), self.entered.acquire()).await;
        entered
            .expect("no call reached the model")
            .unwrap()
            .forget();
    }

    /// Ends the oldest held call.
    fn end(&self, ending: Ending) {
        let oldest = self.held.lock().unwrap().remove(0);
        let _ = oldest.send(ending);
    }

    /// Lets every held call reply, and every later call at once.
    fn open(&self) {
        self.open.store(true, std::sync::atomic::Ordering::SeqCst);
        for held in self.held.lock().unwrap().drain(..) {
            let _ = held.send(Ending::Reply);
        }
    }
}

impl ModelClient for HoldingModel {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        let reply = scripted_reply(&request.schema, &request.messages[0].text).to_string();
        Box::pin(async move {
            if self.open.load(std::sync::atomic::Ordering::SeqCst) {
                return Ok(ModelReply::new(reply));
            }
            let (end, ending) = oneshot::channel();
            self.held.lock().unwrap().push(end);
            self.entered.add_permits(1);
            match ending.await.unwrap_or(Ending::Reply) {
                Ending::Reply => Ok(ModelReply::new(reply)),
                Ending::Panic => panic!("the model panicked"),
            }
        })
    }
}

/// A server on `db` that runs at most `cap` calls of one Tenant at once.
async fn capped(db: &TestDb, model: Arc<HoldingModel>, cap: usize) -> Running {
    let cap = NonZeroUsize::new(cap).unwrap();
    Running::start_custom(
        &db.login_url(),
        Components::all(),
        model,
        move |app| app.with_limiter(TenantCalls::new(cap)),
        std::future::pending(),
    )
    .await
}

fn episode(tenant: &str) -> String {
    json!({
        "tenant": tenant,
        "scope": "support",
        "content": "[Jo] reported a billing problem with [Acme].",
        "reference_time": "2026-03-01T09:00:00Z"
    })
    .to_string()
}

/// `add_episode` over HTTP, started in the background.
fn add_episode(server: &Running, token: &str, tenant: &str) -> JoinHandle<u16> {
    start_add_episode(server, token, episode(tenant))
}

fn start_add_episode(server: &Running, token: &str, body: String) -> JoinHandle<u16> {
    let request = server
        .http
        .post(format!("{}/v1/add_episode", server.base))
        .bearer_auth(token)
        .header("content-type", "application/json")
        .body(body);
    tokio::spawn(async move { request.send().await.unwrap().status().as_u16() })
}

/// `POST /v1/<operation>` for a call that must end at once, so one the
/// server admits by mistake fails the test rather than wait in the model.
async fn at_once(server: &Running, operation: &str, token: &str, body: &str) -> Reply {
    let reply = server.post(operation, Some(token), body);
    let reply = tokio::time::timeout(Duration::from_secs(20), reply).await;
    reply.expect("the call was not refused")
}

fn assert_rate_limited(reply: &Reply) {
    assert_eq!(reply.status, 429, "{}", reply.body);
    assert_eq!(reply.body["code"], "rate_limited");
    assert_eq!(reply.retry_after.as_deref(), Some("1"));
}

#[tokio::test]
async fn a_tenant_over_its_cap_is_refused_while_another_tenants_call_goes_through() {
    let db = TestDb::migrated().await;
    db.switch_to_multi_tenant().await;
    let model = HoldingModel::new();
    let server = capped(&db, model.clone(), 2).await;
    let (a, b) = (
        support::tenant().0.to_string(),
        support::tenant().0.to_string(),
    );
    let token_a = server.token(&a, &["support"]);
    let token_b = server.token(&b, &["support"]);

    let mut held = Vec::new();
    for _ in 0..2 {
        held.push(add_episode(&server, &token_a, &a));
        model.entered().await;
    }

    let over = at_once(&server, "add_episode", &token_a, &episode(&a)).await;
    assert_rate_limited(&over);

    // One call that ends frees one place, and no more.
    model.end(Ending::Panic);
    assert_eq!(held.remove(0).await.unwrap(), 500);
    held.push(add_episode(&server, &token_a, &a));
    model.entered().await;
    let over = at_once(&server, "add_episode", &token_a, &episode(&a)).await;
    assert_rate_limited(&over);

    held.push(add_episode(&server, &token_b, &b));
    model.entered().await;

    model.open();
    for call in held {
        assert_eq!(call.await.unwrap(), 200);
    }
}

fn maintain(tenant: &str) -> String {
    json!({"tenant": tenant, "scope": "support"}).to_string()
}

/// A call of `operation` whose body never comes to an end. The gate admits it
/// before it reads the body, so it stays in flight until the caller aborts it.
fn unfinished(base: &str, operation: &str, token: &str) -> JoinHandle<()> {
    let body = futures_util::stream::pending::<Result<Vec<u8>, std::io::Error>>();
    let request = reqwest::Client::new()
        .post(format!("{base}/v1/{operation}"))
        .bearer_auth(token)
        .header("content-type", "application/json")
        .body(reqwest::Body::wrap_stream(body));
    tokio::spawn(async move {
        let _ = request.send().await;
    })
}

/// The reply to a call once the server has noticed that an earlier one was
/// cancelled, which takes it a moment after the client goes away.
async fn once_admitted(server: &Running, token: &str, tenant: &str) -> Reply {
    let admitted = async {
        loop {
            let reply = server
                .post("add_episode", Some(token), &episode(tenant))
                .await;
            if reply.status != 429 {
                return reply;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let admitted = tokio::time::timeout(Duration::from_secs(20), admitted).await;
    admitted.expect("the cancelled call was never released")
}

#[tokio::test]
async fn a_refused_call_over_mcp_is_a_rate_limited_tool_error() {
    let db = TestDb::migrated().await;
    let model = HoldingModel::new();
    let server = capped(&db, model.clone(), 1).await;
    let tenant = db.default_tenant().await.to_string();
    let held = add_episode(&server, &server.token(&tenant, &["support"]), &tenant);
    model.entered().await;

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
    let Value::Object(mut arguments) = serde_json::from_str(&episode(&tenant)).unwrap() else {
        unreachable!()
    };
    arguments.remove("tenant");
    let call = CallToolRequestParams::new("add_episode").with_arguments(arguments);
    let result = tokio::time::timeout(Duration::from_secs(20), client.call_tool(call))
        .await
        .expect("the call was not refused")
        .unwrap();

    assert_eq!(result.is_error, Some(true), "{result:?}");
    let structured = result.structured_content.expect("structured content");
    assert_eq!(structured["code"], "rate_limited");

    model.open();
    assert_eq!(held.await.unwrap(), 200);
}

#[tokio::test]
async fn only_add_episode_and_maintain_are_counted() {
    let db = TestDb::migrated().await;
    let model = HoldingModel::new();
    let server = capped(&db, model.clone(), 1).await;
    let tenant = db.default_tenant().await.to_string();
    let token = server.token(&tenant, &["support"]);
    let held = add_episode(&server, &token, &tenant);
    model.entered().await;

    let context = json!({"tenant": tenant, "query": "billing", "max_tokens": 100}).to_string();
    let reply = server.post("context", Some(&token), &context).await;
    assert_eq!(reply.status, 200, "{}", reply.body);

    let refused = at_once(&server, "maintain", &token, &maintain(&tenant)).await;
    assert_rate_limited(&refused);

    model.open();
    assert_eq!(held.await.unwrap(), 200);
}

#[tokio::test]
async fn a_maintain_in_flight_counts_against_add_episode() {
    let db = TestDb::migrated().await;
    let model = HoldingModel::new();
    model.open();
    let server = capped(&db, model, 1).await;
    let tenant = db.default_tenant().await.to_string();
    let token = server.token(&tenant, &["support"]);

    let held = unfinished(&server.base, "maintain", &token);
    // Until the server has admitted it, a call is allowed.
    let refused = async {
        loop {
            let reply = server
                .post("add_episode", Some(&token), &episode(&tenant))
                .await;
            if reply.status == 429 {
                return reply;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let refused = tokio::time::timeout(Duration::from_secs(20), refused)
        .await
        .expect("the maintain in flight was never counted");
    assert_rate_limited(&refused);

    held.abort();
    let after = once_admitted(&server, &token, &tenant).await;
    assert_eq!(after.status, 200, "{}", after.body);
}

#[tokio::test]
async fn the_count_is_released_after_a_call_that_fails_or_panics() {
    let db = TestDb::migrated().await;
    let model = HoldingModel::new();
    let server = capped(&db, model.clone(), 1).await;
    let tenant = db.default_tenant().await.to_string();
    let token = server.token(&tenant, &["support"]);

    // The handler refuses a body that names nothing to add.
    let body = json!({"tenant": tenant}).to_string();
    let failed = server.post("add_episode", Some(&token), &body).await;
    assert_eq!(failed.status, 400, "{}", failed.body);

    let panicked = add_episode(&server, &token, &tenant);
    model.entered().await;
    model.end(Ending::Panic);
    assert_eq!(panicked.await.unwrap(), 500);

    model.open();
    let next = server
        .post("add_episode", Some(&token), &episode(&tenant))
        .await;
    assert_eq!(next.status, 200, "{}", next.body);
}

#[tokio::test]
async fn the_count_is_released_after_a_call_that_is_cancelled() {
    let db = TestDb::migrated().await;
    let model = HoldingModel::new();
    let server = capped(&db, model.clone(), 1).await;
    let tenant = db.default_tenant().await.to_string();
    let token = server.token(&tenant, &["support"]);

    let held = add_episode(&server, &token, &tenant);
    model.entered().await;
    // The client goes away, and the server drops the call.
    held.abort();
    model.open();

    let after = once_admitted(&server, &token, &tenant).await;
    assert_eq!(after.status, 200, "{}", after.body);
}

#[tokio::test]
async fn tokens_with_no_tenant_share_one_bucket() {
    let db = TestDb::migrated().await;
    let model = HoldingModel::new();
    let server = capped(&db, model.clone(), 1).await;
    let tenant = db.default_tenant().await.to_string();
    // Two users whose tokens name no Tenant.
    let token = |subject: &str| {
        let mut claims = issuer::claims(
            &server.issuer.iss,
            &server.issuer.audience,
            &tenant,
            &["support"],
        );
        claims["sub"] = json!(subject);
        claims["app_metadata"]
            .as_object_mut()
            .unwrap()
            .remove("tenant_id");
        server.issuer.sign(&claims)
    };
    let first = token("5b0a9c1e-0000-4000-8000-000000000001");
    let second = token("5b0a9c1e-0000-4000-8000-000000000002");

    // Such a token names no Tenant in the body either.
    let mut body: Value = serde_json::from_str(&episode(&tenant)).unwrap();
    body.as_object_mut().unwrap().remove("tenant");
    let body = body.to_string();

    let held = start_add_episode(&server, &first, body.clone());
    model.entered().await;
    let refused = at_once(&server, "add_episode", &second, &body).await;
    assert_rate_limited(&refused);

    model.open();
    assert_eq!(held.await.unwrap(), 200);
}

/// The status of an `add_episode` sent while another of the same Tenant is in
/// flight, on a server built from its configuration as `gnomon serve` builds
/// it, with this `[limits]` section. It has no database, so a call that is
/// admitted gets 503.
async fn second_call_status(limits: Value) -> u16 {
    let issuer = TestIssuer::start().await;
    let chat = json!({"adapter": "openai", "base_url": "http://127.0.0.1:1", "model": "local"});
    let config = Config::from_value(
        json!({
            "models": {"main": chat, "small": chat},
            "server": {"database_tls": "plaintext"},
            "limits": limits,
            "issuers": issuer.entries()
        }),
        [],
    )
    .unwrap();
    let database = "postgres://nobody@127.0.0.1:1/none";
    let app = App::from_config(&config, database, |_| None).await.unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let base = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(gnomon_server::serve(
        listener,
        Arc::new(app),
        Components::all(),
        std::future::pending(),
    ));

    let tenant = support::tenant().0.to_string();
    let token = issuer.token("valid", &tenant, &["support".to_owned()]);
    let held = unfinished(&base, "add_episode", &token);
    // Long enough for the server to admit it.
    tokio::time::sleep(Duration::from_millis(500)).await;
    let second = reqwest::Client::new()
        .post(format!("{base}/v1/add_episode"))
        .bearer_auth(&token)
        .header("content-type", "application/json")
        .body(episode(&tenant))
        .send()
        .await
        .unwrap();
    held.abort();
    second.status().as_u16()
}

#[tokio::test]
async fn gnomon_serve_caps_calls_only_when_tenant_calls_is_set() {
    assert_eq!(second_call_status(json!({"tenant_calls": 1})).await, 429);
    assert_eq!(second_call_status(json!({})).await, 503);
}
