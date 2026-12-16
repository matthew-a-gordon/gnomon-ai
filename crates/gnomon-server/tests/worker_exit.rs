//! A worker loop that panics stops the server (#288, ADR-0030): it drains as
//! it does on SIGTERM, lets the requests in flight and the other Scopes'
//! running stages finish, and `serve` returns an error once the drain ends.

#![allow(clippy::unwrap_used)]

#[path = "../../gnomon/tests/issuer/mod.rs"]
mod issuer;
mod running;
#[path = "../../gnomon/tests/support/mod.rs"]
mod support;
#[path = "../../gnomon/tests/support/telemetry.rs"]
mod telemetry;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use gnomon::config::WorkerConfig;
use gnomon::model::{ModelClient, ModelFuture, ModelReply, ModelRequest};
use gnomon_conformance::script::scripted_reply;
use gnomon_server::{Components, ServeError};
use running::Running;
use support::TestDb;
use telemetry::Capture;
use tokio::net::TcpStream;
use tokio::sync::Semaphore;

/// The scripted model, which can hold a call until the test lets it go, and
/// can panic in the next call.
struct Model {
    /// Calls that have reached the model and are held there.
    entered: Semaphore,
    /// Permits that let a held call go.
    release: Semaphore,
    hold: AtomicBool,
    panic_next: AtomicBool,
}

impl Model {
    fn new() -> Arc<Model> {
        Arc::new(Model {
            entered: Semaphore::new(0),
            release: Semaphore::new(0),
            hold: AtomicBool::new(false),
            panic_next: AtomicBool::new(false),
        })
    }

    /// Lets every call held now, and every call after, go.
    fn let_go(&self) {
        self.hold.store(false, Ordering::SeqCst);
        self.release.add_permits(64);
    }
}

impl ModelClient for Model {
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

fn episode(scope: &str, wait: bool) -> String {
    format!(
        r#"{{
            "scope": "{scope}",
            "content": "[Jo] reported a billing problem with [Acme].",
            "reference_time": "2026-03-01T09:00:00Z",
            "wait": {wait}
        }}"#
    )
}

/// A server on `db` whose model is `model` and whose worker works `scopes`.
async fn serving(db: &TestDb, model: &Arc<Model>, scopes: &[&str], grace: Duration) -> Running {
    // Before the server emits anything.
    Capture::install();
    let worker = WorkerConfig {
        scopes: scopes.iter().map(|s| (*s).to_owned()).collect(),
        ..WorkerConfig::default()
    };
    Running::start_custom(
        &db.login_url(),
        Components::all(),
        model.clone(),
        move |app| app.with_worker(worker).with_shutdown_grace(grace),
        std::future::pending(),
    )
    .await
}

/// An `add_episode` that waits for its stages, started in the background:
/// once the model holds it, it stays in flight until the test lets the model
/// go. It answers with its status.
fn in_flight(server: &Running, token: &str, scope: &str) -> tokio::task::JoinHandle<Option<u16>> {
    let (http, url, bearer) = (
        server.http.clone(),
        format!("{}/v1/add_episode", server.base),
        token.to_owned(),
    );
    let body = episode(scope, true);
    tokio::spawn(async move {
        let sent = http
            .post(url)
            .bearer_auth(bearer)
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await;
        sent.ok().map(|response| response.status().as_u16())
    })
}

/// A worker whose model panics stops the server. A request that was in
/// flight at the time still completes, no new connection is accepted while
/// it runs, and `serve` returns an error naming the Scope once it is done.
#[tokio::test]
async fn a_worker_whose_model_panics_drains_the_server_and_serve_returns_an_error() {
    let db = TestDb::migrated().await;
    let model = Model::new();
    let mut server = serving(&db, &model, &["support"], Duration::from_secs(20)).await;
    let tenant = db.default_tenant().await.to_string();
    let token = server.token(&tenant, &["support", "other"]);
    let address = server.base.trim_start_matches("http://").to_owned();

    // A request in flight: an `add_episode` in a Scope the worker does not
    // work, held in the model.
    model.hold.store(true, Ordering::SeqCst);
    let held = in_flight(&server, &token, "other");
    model.entered.acquire().await.unwrap().forget();

    // A stage in the worker's Scope. The worker claims it, and its model
    // call panics.
    model.panic_next.store(true, Ordering::SeqCst);
    let added = server
        .post("add_episode", Some(&token), &episode("support", false))
        .await;
    assert_eq!(added.status, 200, "{}", added.body);

    // The drain starts: the listener takes no new connection.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while TcpStream::connect(&address).await.is_ok() {
        assert!(
            tokio::time::Instant::now() < deadline,
            "the server still accepts connections 20 s after its worker panicked"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    // The request in flight keeps `serve` from returning.
    assert!(
        server
            .result_within(Duration::from_millis(500))
            .await
            .is_none(),
        "serve returned while a request was still in flight"
    );

    // The request in flight completes, and then `serve` returns the error.
    model.let_go();
    assert_eq!(held.await.unwrap(), Some(200));
    let served = server
        .result_within(Duration::from_secs(20))
        .await
        .expect("serve did not return after the drain");
    match &served {
        Err(error @ ServeError::WorkerPanicked { scope }) => {
            assert_eq!(scope.as_str(), "support");
            // The error reaches the log, so it names no Scope (ADR-0051) and
            // carries nothing the panic said.
            let text = error.to_string();
            assert!(!text.contains("support"), "{text}");
            assert!(!text.contains("the model panicked"), "{text}");
        }
        other => panic!("serve returned {other:?}, not a worker panic"),
    }
    // The names of what the panic and the drain logged. The unit test in
    // `serve.rs` reads the values of the panic's line.
    let telemetry = Capture::install();
    assert!(
        telemetry
            .emitted()
            .iter()
            .any(|e| e.target == "gnomon_server::serve"),
        "the capture missed the server's events"
    );
    telemetry.assert_only_allowed("a worker panic");
}

/// The loop of another Scope finishes the stage it is running before the
/// server stops, and claims no stage after it.
#[tokio::test]
async fn another_scopes_running_stage_finishes_before_serve_returns() {
    let db = TestDb::migrated().await;
    let model = Model::new();
    let mut server = serving(&db, &model, &["support", "other"], Duration::from_secs(20)).await;
    let tenant = db.default_tenant().await.to_string();
    let token = server.token(&tenant, &["support", "other"]);

    // The loop of `other` claims a stage and the model holds it.
    model.hold.store(true, Ordering::SeqCst);
    let added = server
        .post("add_episode", Some(&token), &episode("other", false))
        .await;
    assert_eq!(added.status, 200, "{}", added.body);
    let episode_id = added.body["episode_id"].as_str().unwrap().to_owned();
    model.entered.acquire().await.unwrap().forget();

    // The loop of `support` panics.
    model.panic_next.store(true, Ordering::SeqCst);
    let added = server
        .post("add_episode", Some(&token), &episode("support", false))
        .await;
    assert_eq!(added.status, 200, "{}", added.body);
    assert!(
        server.result_within(Duration::from_secs(1)).await.is_none(),
        "serve returned while another Scope's stage was still running"
    );

    // The held stage ends, and then `serve` returns.
    model.let_go();
    let served = server
        .result_within(Duration::from_secs(20))
        .await
        .expect("serve did not return after the drain");
    assert!(
        matches!(&served, Err(ServeError::WorkerPanicked { scope, .. }) if scope.as_str() == "support"),
        "{served:?}"
    );
    let stages: i64 = db
        .operator()
        .await
        .query_one(
            "select count(*) from gnomon.stage_record \
             where episode_id = $1::text::uuid and status = 'succeeded'",
            &[&episode_id],
        )
        .await
        .unwrap()
        .get(0);
    assert!(stages >= 1, "the running stage did not finish: {stages}");
}

/// A request that outlasts the grace period is abandoned, and `serve` still
/// reports the panic that started the drain.
#[tokio::test]
async fn a_worker_panic_is_reported_when_the_grace_period_ends_the_drain() {
    let db = TestDb::migrated().await;
    let model = Model::new();
    let mut server = serving(&db, &model, &["support"], Duration::from_secs(1)).await;
    let tenant = db.default_tenant().await.to_string();
    let token = server.token(&tenant, &["support", "other"]);

    // A call that never ends: the model holds it and the test never lets go.
    model.hold.store(true, Ordering::SeqCst);
    let _held = in_flight(&server, &token, "other");
    model.entered.acquire().await.unwrap().forget();
    model.panic_next.store(true, Ordering::SeqCst);
    let added = server
        .post("add_episode", Some(&token), &episode("support", false))
        .await;
    assert_eq!(added.status, 200, "{}", added.body);

    let served = server
        .result_within(Duration::from_secs(20))
        .await
        .expect("serve did not return when the grace period ended");
    assert!(
        matches!(&served, Err(ServeError::WorkerPanicked { scope, .. }) if scope.as_str() == "support"),
        "serve returned {served:?}"
    );
}

/// A shutdown signal with no panic is a clean stop: `serve` returns `Ok`.
#[tokio::test]
async fn a_shutdown_signal_with_no_panic_returns_ok() {
    Capture::install();
    let db = TestDb::migrated().await;
    let (signal, signalled) = tokio::sync::oneshot::channel::<()>();
    let worker = WorkerConfig {
        scopes: vec!["support".to_owned()],
        ..WorkerConfig::default()
    };
    let mut server = Running::start_custom(
        &db.login_url(),
        Components::all(),
        Arc::new(running::Scripted),
        move |app| app.with_worker(worker),
        async move {
            let _ = signalled.await;
        },
    )
    .await;
    assert_eq!(server.get("/healthz").await.status, 200);

    signal.send(()).unwrap();

    let served = server
        .result_within(Duration::from_secs(20))
        .await
        .expect("serve did not stop on the signal");
    assert!(served.is_ok(), "{served:?}");
}
