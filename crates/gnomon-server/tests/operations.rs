//! The server as an operator runs it (#67, ADR-0017): liveness and
//! readiness, the drain after SIGTERM, the body size limit, and the bounds
//! on `maintain`, driven over real HTTP against an in-process server.

#[path = "../../gnomon/tests/issuer/mod.rs"]
mod issuer;
mod running;
#[path = "../../gnomon/tests/support/mod.rs"]
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use gnomon::config::WorkerConfig;
use gnomon::model::{ModelClient, ModelFuture, ModelReply, ModelRequest};
use gnomon_conformance::script::scripted_reply;
use gnomon_server::Components;
use running::Running;
use serde_json::json;
use support::TestDb;

/// The scripted model, which can be made to hang, count its calls and
/// take a while over each.
#[derive(Default)]
struct Model {
    hang: AtomicBool,
    calls: AtomicUsize,
    delay: Option<Duration>,
}

impl Model {
    fn slow(delay: Duration) -> Model {
        Model {
            delay: Some(delay),
            ..Model::default()
        }
    }
}

impl ModelClient for Model {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        self.calls.fetch_add(1, Ordering::SeqCst);
        let reply = scripted_reply(&request.schema, &request.messages[0].text);
        Box::pin(async move {
            if self.hang.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            if let Some(delay) = self.delay {
                tokio::time::sleep(delay).await;
            }
            Ok(ModelReply::new(reply.to_string()))
        })
    }
}

/// The API alone, with `model`.
async fn api(url: &str, model: Arc<Model>) -> Running {
    let components = Components {
        api: true,
        mcp: false,
        worker: false,
    };
    Running::start_custom(url, components, model, |app| app, std::future::pending()).await
}

/// Adds an Episode that mentions two Nodes and waits for its stages.
async fn add_episode(server: &Running, token: &str) {
    let body = json!({
        "scope": "support",
        "content": "[Jo] reported a billing problem with [Acme].",
        "reference_time": "2026-03-01T09:00:00Z",
    });
    let reply = server
        .post("add_episode", Some(token), &body.to_string())
        .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
}

/// A deployment's `gnomon.writable_scopes()` that reads the claim
/// `app_metadata.writable_scopes` when the token carries one.
const WRITABLE_FROM_CLAIMS: &str = "
create or replace function gnomon.writable_scopes() returns text[]
  language sql stable parallel safe security invoker set search_path = pg_catalog, pg_temp
  as $$
    select case
      when c -> 'app_metadata' ? 'writable_scopes' then
        array(select pg_catalog.jsonb_array_elements_text(c -> 'app_metadata' -> 'writable_scopes'))
      else gnomon.allowed_scopes()
    end
    from (select nullif(pg_catalog.current_setting('request.jwt.claims', true), '')::jsonb as c) x
  $$";

#[tokio::test]
async fn maintain_refuses_a_scope_the_caller_only_reads_before_any_model_call() {
    let db = TestDb::migrated().await;
    db.operator()
        .await
        .batch_execute(WRITABLE_FROM_CLAIMS)
        .await
        .unwrap();
    let model = Arc::new(Model::default());
    let server = api(&db.login_url(), model.clone()).await;
    let tenant = db.default_tenant().await.to_string();
    add_episode(&server, &server.token(&tenant, &["support"])).await;

    let mut claims = issuer::claims(
        &server.issuer.iss,
        &server.issuer.audience,
        &tenant,
        &["support"],
    );
    claims["app_metadata"]["writable_scopes"] = json!([]);
    let reader = server.issuer.sign(&claims);
    let before = model.calls.load(Ordering::SeqCst);
    let reply = server
        .post("maintain", Some(&reader), r#"{"scope": "support"}"#)
        .await;
    assert_eq!(reply.status, 403, "{}", reply.body);
    assert_eq!(reply.body["code"], "forbidden");
    assert_eq!(
        model.calls.load(Ordering::SeqCst),
        before,
        "a model was called"
    );

    // A Scope the caller cannot see is refused as every write to one is.
    let outsider = server.token(&tenant, &["billing"]);
    let reply = server
        .post("maintain", Some(&outsider), r#"{"scope": "support"}"#)
        .await;
    assert_eq!(reply.status, 422, "{}", reply.body);
    assert_eq!(reply.body["code"], "invalid_write");
    assert_eq!(
        model.calls.load(Ordering::SeqCst),
        before,
        "a model was called"
    );

    // The writer gets its run.
    let writer = server.token(&tenant, &["support"]);
    let reply = server
        .post("maintain", Some(&writer), r#"{"scope": "support"}"#)
        .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
}

#[tokio::test]
async fn maintain_returns_at_its_deadline() {
    let db = TestDb::migrated().await;
    let model = Arc::new(Model::default());
    let server = api(&db.login_url(), model.clone()).await;
    let tenant = db.default_tenant().await.to_string();
    let token = server.token(&tenant, &["support"]);
    add_episode(&server, &token).await;

    // The two Nodes have no Summary, so the run calls the model, which now
    // never answers.
    model.hang.store(true, Ordering::SeqCst);
    let started = Instant::now();
    let reply = server
        .post(
            "maintain",
            Some(&token),
            r#"{"scope": "support", "deadline_ms": 300}"#,
        )
        .await;
    assert!(
        started.elapsed() < Duration::from_secs(10),
        "{:?}",
        started.elapsed()
    );
    assert!(model.calls.load(Ordering::SeqCst) > 0);
    assert_eq!(reply.status, 503, "{}", reply.body);
    assert_eq!(reply.body["code"], "unavailable");

    let reply = server
        .post(
            "maintain",
            Some(&token),
            r#"{"scope": "support", "deadline_ms": 0}"#,
        )
        .await;
    assert_eq!(reply.status, 400, "{}", reply.body);
    assert_eq!(reply.body["code"], "invalid_request");
}

#[tokio::test]
async fn a_body_over_the_limit_is_refused_with_413() {
    let db = TestDb::migrated().await;
    let components = Components::all();
    let configure = |app: gnomon_server::App| app.with_max_body_bytes(1024);
    let server = Running::start_custom(
        &db.login_url(),
        components,
        Arc::new(Model::default()),
        configure,
        std::future::pending(),
    )
    .await;
    let tenant = db.default_tenant().await.to_string();
    let token = server.token(&tenant, &["support"]);
    let body = json!({
        "scope": "support",
        "content": "x".repeat(2048),
        "reference_time": "2026-03-01T09:00:00Z",
        "wait": false,
    });
    let reply = server
        .post("add_episode", Some(&token), &body.to_string())
        .await;
    assert_eq!(reply.status, 413, "{}", reply.body);
    assert_eq!(reply.content_type, "application/problem+json");
    assert_eq!(reply.body["code"], "invalid_request");

    // MCP reads no more either.
    let mcp = server
        .http
        .post(server.mcp_url())
        .bearer_auth(server.mcp_token(&tenant, &["support"]))
        .header("content-type", "application/json")
        .header("accept", "application/json, text/event-stream")
        .body("x".repeat(2048))
        .send()
        .await
        .unwrap();
    assert_eq!(mcp.status().as_u16(), 413);

    // A body under it is read.
    let body = json!({
        "scope": "support",
        "content": "Jo reported a billing problem.",
        "reference_time": "2026-03-01T09:00:00Z",
        "wait": false,
    });
    let reply = server
        .post("add_episode", Some(&token), &body.to_string())
        .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
}

/// A body that cannot be read is `invalid_request` with a 400, not the 413
/// of a body over the limit: only the limit says the body is too large.
/// The chunk size here is not hexadecimal, so the body cannot be read. The
/// token is valid, because the gate reads no body before it has verified
/// one (#283).
#[tokio::test]
async fn a_body_that_cannot_be_read_is_refused_with_400() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let server = Running::without_database().await;
    let token = server.token(&support::tenant().to_string(), &["support"]);
    let address = server.base.trim_start_matches("http://");
    let mut stream = tokio::net::TcpStream::connect(address).await.unwrap();
    let request = format!(
        "POST /v1/add_episode HTTP/1.1\r\nHost: {address}\r\nContent-Type: application/json\r\n\
         Authorization: Bearer {token}\r\n\
         Transfer-Encoding: chunked\r\nConnection: close\r\n\r\nzz\r\n{{}}\r\n0\r\n\r\n"
    );
    stream.write_all(request.as_bytes()).await.unwrap();
    let mut response = Vec::new();
    stream.read_to_end(&mut response).await.unwrap();
    let response = String::from_utf8_lossy(&response);
    let (head, body) = response.split_once("\r\n\r\n").unwrap();
    assert!(head.starts_with("HTTP/1.1 400 "), "{head}");
    let body: serde_json::Value = serde_json::from_str(body).unwrap();
    assert_eq!(body["code"], "invalid_request", "{body}");
    assert_eq!(
        body["detail"], "invalid request: the body could not be read",
        "{body}"
    );
}

/// Longer than the second a readiness result is kept (ADR-0030), so the next
/// probe runs a new check.
const AFTER_THE_CACHE: Duration = Duration::from_millis(1100);

impl Running {
    /// `GET <path>` once the last readiness result has gone stale.
    async fn get_after_the_cache(&self, path: &str) -> running::Reply {
        tokio::time::sleep(AFTER_THE_CACHE).await;
        self.get(path).await
    }
}

#[tokio::test]
async fn healthz_reports_liveness_without_a_database() {
    let server = Running::without_database().await;
    let reply = server.get("/healthz").await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.body["status"], "ok");

    let reply = server.get("/readyz").await;
    assert_eq!(reply.status, 503, "{}", reply.body);
    assert_eq!(reply.body["database"], "unavailable");
}

#[tokio::test]
async fn readyz_needs_the_database_the_schema_version_and_each_issuers_keys() {
    let db = TestDb::migrated().await;
    let server = api(&db.login_url(), Arc::new(Model::default())).await;

    // The keys cannot be fetched yet.
    server.issuer.keys().fail_with(503);
    let reply = server.get("/readyz").await;
    assert_eq!(reply.status, 503, "{}", reply.body);
    assert_eq!(reply.body["database"], "ok");
    assert_eq!(reply.body["keys"], "not_loaded");

    // The keys come back, and a probe within the second still has the
    // answer of the last check.
    server.issuer.rotate();
    let reply = server.get("/readyz").await;
    assert_eq!(reply.status, 503, "{}", reply.body);
    assert_eq!(reply.body["keys"], "not_loaded");
    assert_eq!(reply.body["database"], "ok");
    let reply = server.get_after_the_cache("/readyz").await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    assert_eq!(reply.body["status"], "ready");

    // A refresh that fails later leaves it ready: the cached keys still
    // verify.
    server.issuer.keys().fail_with(500);
    let tenant = db.default_tenant().await.to_string();
    let unknown_kid = issuer::SigningKey::es256("key-3").sign(&issuer::claims(
        &server.issuer.iss,
        &server.issuer.audience,
        &tenant,
        &[],
    ));
    let reply = server.post("get_as_of", Some(&unknown_kid), "{}").await;
    assert_eq!(reply.status, 401, "{}", reply.body);
    let reply = server.get_after_the_cache("/readyz").await;
    assert_eq!(reply.status, 200, "{}", reply.body);

    // A schema from a later release is not one this binary accepts.
    let next = gnomon::migrations::SCHEMA_VERSION + 1;
    db.operator()
        .await
        .batch_execute(&format!(
            "insert into gnomon.schema_version (version, name) values ({next}, 'later')"
        ))
        .await
        .unwrap();
    let reply = server.get_after_the_cache("/readyz").await;
    assert_eq!(reply.status, 503, "{}", reply.body);
    assert_eq!(reply.body["database"], "schema_version");
}

/// SIGTERM, as `serve` sees it: the shutdown future resolves.
fn signal() -> (
    tokio::sync::oneshot::Sender<()>,
    impl Future<Output = ()> + Send,
) {
    let (tx, rx) = tokio::sync::oneshot::channel::<()>();
    (tx, async move {
        let _ = rx.await;
    })
}

#[tokio::test]
async fn a_request_in_flight_at_shutdown_gets_its_answer() {
    let db = TestDb::migrated().await;
    let (term, shutdown) = signal();
    let components = Components {
        api: true,
        mcp: false,
        worker: false,
    };
    let model = Arc::new(Model::slow(Duration::from_millis(200)));
    let configure = |app: gnomon_server::App| app.with_shutdown_grace(Duration::from_secs(20));
    let mut server =
        Running::start_custom(&db.login_url(), components, model, configure, shutdown).await;
    let tenant = db.default_tenant().await.to_string();
    let token = server.token(&tenant, &["support"]);

    let (http, url) = (
        server.http.clone(),
        format!("{}/v1/add_episode", server.base),
    );
    let body = json!({
        "scope": "support",
        "content": "[Jo] reported a billing problem with [Acme].",
        "reference_time": "2026-03-01T09:00:00Z",
    });
    let in_flight = tokio::spawn(async move {
        http.post(url)
            .bearer_auth(token)
            .json(&body)
            .send()
            .await
            .map(|r| r.status().as_u16())
    });
    tokio::time::sleep(Duration::from_millis(100)).await;
    term.send(()).unwrap();
    assert_eq!(in_flight.await.unwrap().unwrap(), 200);
    assert!(server.stops_within(Duration::from_secs(10)).await);

    // It takes no new connection.
    let refused = reqwest::Client::new()
        .get(format!("{}/healthz", server.base))
        .send()
        .await
        .unwrap_err();
    assert!(refused.is_connect(), "{refused:?}");
}

#[tokio::test]
async fn a_stage_running_past_the_grace_period_is_abandoned_to_its_lease() {
    let db = TestDb::migrated().await;
    let (term, shutdown) = signal();
    let model = Arc::new(Model::default());
    model.hang.store(true, Ordering::SeqCst);
    let worker = WorkerConfig {
        tenant: None,
        scopes: vec!["support".into()],
        ..WorkerConfig::default()
    };
    let configure = |app: gnomon_server::App| {
        app.with_worker(worker)
            .with_shutdown_grace(Duration::from_millis(500))
    };
    let mut server = Running::start_custom(
        &db.login_url(),
        Components::all(),
        model.clone(),
        configure,
        shutdown,
    )
    .await;
    let tenant = db.default_tenant().await.to_string();
    let token = server.token(&tenant, &["support"]);
    let body = json!({
        "scope": "support",
        "content": "[Jo] reported a billing problem with [Acme].",
        "reference_time": "2026-03-01T09:00:00Z",
        "wait": false,
    });
    let reply = server
        .post("add_episode", Some(&token), &body.to_string())
        .await;
    assert_eq!(reply.status, 200, "{}", reply.body);
    let episode = reply.body["episode_id"].as_str().unwrap().to_owned();

    // Wait until the worker has claimed the first stage and is stuck in it.
    let deadline = Instant::now() + Duration::from_secs(20);
    while model.calls.load(Ordering::SeqCst) == 0 {
        assert!(
            Instant::now() < deadline,
            "the worker never called the model"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let signalled = Instant::now();
    term.send(()).unwrap();
    assert!(
        server.stops_within(Duration::from_secs(10)).await,
        "serve did not return after its grace period"
    );
    assert!(signalled.elapsed() >= Duration::from_millis(500));

    // The stage stays running until its lease runs out, when another worker
    // claims it again.
    let rows = db
        .operator()
        .await
        .query(
            "select status::text from gnomon.stage_record where episode_id = $1::text::uuid",
            &[&episode],
        )
        .await
        .unwrap();
    let statuses: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
    assert!(statuses.iter().any(|s| s == "running"), "{statuses:?}");
}
