//! The Rust runner of the conformance suite (#49, ADR-0017): every case in
//! `crates/gnomon-conformance/cases` replays through `gnomon::api` on a fresh
//! database with the migration files applied. The model follows
//! `gnomon_conformance::script` (a name in square brackets is a Node), so
//! the cases need no network and no key. A case's `grants` are applied to
//! `authenticated`, the role every user call runs as, before it runs.
//!
//! Every call carries a JWT, as a request to the server does. The runner mints
//! it from a test issuer, verifies it with `gnomon::auth::Verifier`, checks a
//! Tenant the call names against the token's (ADR-0018), and runs the call
//! as `Store::as_user` with the verified claims. The cases in `cases/tokens`
//! need no database: they only reach it when a token is accepted and the
//! request is valid, and their requests are not.
//!
//! Every test here also holds what gnomon emitted while it ran to the
//! Telemetry allowlist of ADR-0051 (`support/telemetry.rs`).
//!
//! A runner for another surface implements `gnomon_conformance::Surface`
//! the same way and replays the same files; see `docs/testing/conformance.md`.

#![allow(clippy::unwrap_used)]

mod issuer;
mod support;
#[path = "support/telemetry.rs"]
mod telemetry;

use std::future::Future;

use gnomon::api::{self, ApiError};
use gnomon::auth::Route;
use gnomon::model::{ModelClient, ModelFuture, ModelReply, ModelRequest, Models};
use gnomon::pipeline::{Ontology, Pipeline};
use gnomon::{Store, TenantId};
use gnomon_conformance::script::scripted_reply;
use gnomon_conformance::{
    Caller, GRANT_ERASURE, GRANT_KIND_REGISTRATION, Outcome, Ran, Reply, Surface, SurfaceName,
    cases_dir, default_token, is_queue_operation, load_cases, run_case, tokens_dir,
};
use issuer::TestIssuer;
use opentelemetry::metrics::{Meter, MeterProvider};
use opentelemetry::{InstrumentationScope, KeyValue};
use serde::Serialize;
use serde_json::{Value, json};
use support::TestDb;
use telemetry::{Capture, Emitted, Kind};

/// The conformance suite's scripted model.
struct Scripted;

impl ModelClient for Scripted {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        let reply = scripted_reply(&request.schema, &request.messages[0].text);
        let reply = ModelReply::new(reply.to_string());
        Box::pin(async move { Ok(reply) })
    }
}

/// What a deployment grants before a case runs: the case's `grants`, to the
/// role every user call runs as.
async fn grant(db: &TestDb, grants: &[String]) {
    for g in grants {
        match g.as_str() {
            GRANT_ERASURE => db.grant_erasure("authenticated").await,
            GRANT_KIND_REGISTRATION => db.grant_kind_registration("authenticated").await,
            other => panic!("no grant {other}"),
        }
    }
}

/// The Rust API as a surface: a token verified, then `gnomon::api` called on
/// a Store as the verified caller.
struct Rust {
    store: Store,
    pipeline: Pipeline,
    issuer: TestIssuer,
}

impl Rust {
    async fn on(url: &str) -> Rust {
        let store = Store::connect(url, &support::connect_options())
            .await
            .unwrap();
        let models = Models::new(std::sync::Arc::new(Scripted), std::sync::Arc::new(Scripted));
        Rust {
            store,
            pipeline: Pipeline::new(models, Ontology::default()),
            issuer: TestIssuer::start().await,
        }
    }

    /// A surface with a database behind it.
    async fn with_database(db: &TestDb) -> Rust {
        Rust::on(&db.login_url()).await
    }

    /// A surface whose Store points at nothing. A call that reaches the
    /// database fails, which the cases that use this never expect.
    async fn without_database() -> Rust {
        Rust::on("postgres://nobody@127.0.0.1:1/none").await
    }
}

fn outcome<T: Serialize>(result: Result<T, ApiError>) -> Outcome {
    match result {
        Ok(v) => Outcome::Ok(serde_json::to_value(v).unwrap()),
        Err(e) => Outcome::Error(e.code().as_str().to_owned()),
    }
}

impl Rust {
    /// The Rust API's answer to one call: the token verified, the Tenant it
    /// names checked, then `gnomon::api` on a Store as the caller.
    async fn answer(&self, caller: &Caller, operation: &str, input: Value) -> Outcome {
        let kind = caller.token.as_deref().unwrap_or(default_token(operation));
        let token = self.issuer.token(kind, &caller.tenant, &caller.scopes);
        // A queue operation takes a worker token, and every other a user
        // token (ADR-0018).
        let route = if is_queue_operation(operation) {
            Route::Queue
        } else {
            Route::Api
        };
        let verified = match self.issuer.verifier.verify(&token, route).await {
            Ok(verified) => verified,
            Err(e) => return outcome::<Value>(Err(e.into())),
        };
        let named = input
            .get("tenant")
            .and_then(Value::as_str)
            .and_then(|t| t.parse().ok())
            .map(TenantId);
        // A Tenant left out is the token's, as the server fills it.
        let mut input = input;
        match verified.call_tenant(named) {
            Ok(tenant) => api::fill_tenant(&mut input, tenant),
            Err(e) => return outcome::<Value>(Err(e.into())),
        }
        let claims = match route {
            Route::Queue => self.store.as_worker_with_claims(verified.into_claims()),
            _ => self.store.as_user(verified.into_claims()),
        };
        assert!(
            api::OPERATIONS.contains(&operation),
            "the Rust runner has no operation {operation}"
        );
        // A body the request type refuses is `invalid_request`, as the
        // server answers it.
        outcome(api::call(&self.pipeline, &claims, operation, input).await)
    }
}

impl Surface for Rust {
    fn call(&self, caller: &Caller, operation: &str, input: Value) -> impl Future<Output = Reply> {
        let operation = operation.to_owned();
        async move {
            if operation == "rotate_keys" {
                self.issuer.rotate();
                return Reply {
                    outcome: Outcome::Ok(json!({})),
                    ran: Ran::by_the_runner(),
                };
            }
            self.answer(caller, &operation, input)
                .await
                .on(SurfaceName::Rust)
        }
    }
}

#[tokio::test]
async fn every_case_passes_on_the_rust_api() {
    let telemetry = Capture::install();
    let cases = load_cases(&cases_dir()).unwrap();
    assert!(cases.len() >= 2, "the suite lost its cases");
    for (file, case) in cases {
        let db = TestDb::migrated().await;
        grant(&db, &case.grants).await;
        let surface = Rust::with_database(&db).await;
        let tenant = support::tenant();
        match run_case(&surface, &case, &tenant.to_string()).await {
            Ok(report) => assert_eq!(
                report,
                vec![Ran::on(SurfaceName::Rust); case.steps.len()],
                "{file}"
            ),
            Err(e) => panic!("{file}: {e}"),
        }
        telemetry.assert_only_allowed(&file);
    }
    // A capture that saw nothing would pass every case.
    assert!(
        telemetry
            .emitted()
            .iter()
            .any(|e| e.target == "gnomon::pipeline::usage"),
        "the capture missed the usage events"
    );
}

/// The token cases: an expired token, a wrong audience, `alg: none`, a
/// shared secret, a Tenant the token does not carry, a key rotation, and
/// each refusal between user and worker tokens. No database is started.
#[tokio::test]
async fn every_token_case_passes_on_the_rust_api() {
    let telemetry = Capture::install();
    let cases = load_cases(&tokens_dir()).unwrap();
    assert!(cases.len() >= 8, "the token cases were lost");
    for (file, case) in cases {
        let surface = Rust::without_database().await;
        let tenant = support::tenant();
        if let Err(e) = run_case(&surface, &case, &tenant.to_string()).await {
            panic!("tokens/{file}: {e}");
        }
        telemetry.assert_only_allowed(&file);
    }
}

/// Tenant isolation under concurrency (#63): 24 callers in 12 Tenants at
/// once, on two Stores, as `gnomon_conformance::isolation` describes, with
/// raw login-role connections watching beside them. Lane 4 runs it behind
/// both poolers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tenants_stay_apart_under_concurrency_on_the_rust_api() {
    let telemetry = Capture::install();
    let db = TestDb::migrated().await;
    let surfaces = [
        Rust::with_database(&db).await,
        Rust::with_database(&db).await,
    ];
    support::isolation::tenants_stay_apart(&db, &surfaces).await;
    telemetry.assert_only_allowed("the isolation run");
}

// The tests below prove the capture fails on what the list does not name.
// Each emits into a capture of its own, so the runner's never holds it.

/// Runs `emit` with a capture of its own as the thread's subscriber, then
/// checks what it captured.
fn check_emitted(emit: impl FnOnce()) {
    Capture::install();
    let capture = Capture::new();
    tracing::subscriber::with_default(capture.subscriber(), emit);
    capture.assert_only_allowed("a test emitter");
}

#[test]
#[should_panic(expected = "event of gnomon::test: field `scope`")]
fn an_event_with_a_scope_name_fails_the_capture() {
    check_emitted(|| tracing::info!(target: "gnomon::test", scope = "user:42", "a test event"));
}

/// A field a span declares and records later counts too.
#[test]
#[should_panic(expected = "span of gnomon::test: field `content`")]
fn a_span_with_episode_text_fails_the_capture() {
    check_emitted(|| {
        let span = tracing::info_span!(
            target: "gnomon::test",
            "a test span",
            operation = "add_episode",
            content = tracing::field::Empty,
        );
        span.record("content", "Jo's account owns Acme Ltd.");
    });
}

#[test]
#[should_panic(expected = "metric gnomon.test: attribute `token`")]
fn a_metric_attribute_with_a_token_fails_the_capture() {
    check_metric(|meter| {
        let attribute = KeyValue::new("token", "eyJhbGciOi");
        meter
            .u64_counter("gnomon.test")
            .build()
            .add(1, &[attribute]);
    });
}

/// An ID may be in an event or a span and never in a metric label, where
/// each one is a new series.
#[test]
#[should_panic(expected = "metric gnomon.test: attribute `episode`")]
fn a_metric_attribute_with_an_id_fails_the_capture() {
    check_metric(|meter| {
        let attribute = KeyValue::new("episode", "0199f0c2");
        meter
            .u64_counter("gnomon.test")
            .build()
            .add(1, &[attribute]);
    });
}

#[test]
#[should_panic(expected = "metric gnomon.test: attribute `content`")]
fn a_histogram_attribute_with_episode_text_fails_the_capture() {
    check_metric(|meter| {
        let attribute = KeyValue::new("content", "Jo's account owns Acme Ltd.");
        meter
            .f64_histogram("gnomon.test")
            .build()
            .record(0.5, &[attribute]);
    });
}

#[test]
#[should_panic(expected = "metric gnomon.test: attribute `scope`")]
fn a_gauge_attribute_with_a_scope_name_fails_the_capture() {
    check_metric(|meter| {
        let attribute = KeyValue::new("scope", "user:42");
        meter
            .i64_gauge("gnomon.test")
            .build()
            .record(1, &[attribute]);
    });
}

/// The attributes of a meter label every series it records.
#[test]
#[should_panic(expected = "metric gnomon.test: attribute `sub`")]
fn an_attribute_of_the_meter_itself_fails_the_capture() {
    let capture = Capture::new();
    let scope = InstrumentationScope::builder("gnomon")
        .with_attributes([KeyValue::new("sub", "42")])
        .build();
    let meter = capture.meters().meter_with_scope(scope);
    meter.u64_counter("gnomon.test").build().add(1, &[]);
    capture.assert_only_allowed("a test emitter");
}

/// Records on a meter of a capture of its own, then checks it.
fn check_metric(record: impl FnOnce(&Meter)) {
    let capture = Capture::new();
    record(&capture.meters().meter("gnomon"));
    capture.assert_only_allowed("a test emitter");
}

/// An event of gnomon's with a target of its own is still checked, and a
/// dependency's is not.
#[test]
fn the_capture_checks_what_gnomon_names_by_target_or_by_module() {
    assert!(telemetry::is_gnomons("gnomon::pipeline::usage", None));
    assert!(telemetry::is_gnomons("audit", Some("gnomon::pipeline")));
    assert!(!telemetry::is_gnomons("sqlx::query", Some("sqlx::query")));
    assert!(!telemetry::is_gnomons("audit", None));
}

/// The server runners need what a spawned task emits, on another thread,
/// and what gnomon records through the global meter provider.
#[test]
fn the_installed_capture_sees_other_threads_and_the_global_meter() {
    let telemetry = Capture::install();
    std::thread::spawn(|| tracing::info!(target: "gnomon::test::thread", code = "database"))
        .join()
        .unwrap();
    opentelemetry::global::meter("gnomon")
        .u64_counter("gnomon.test.global")
        .build()
        .add(1, &[KeyValue::new("operation", "search")]);
    let emitted = telemetry.emitted();
    for expected in [
        Emitted::new(Kind::Event, "gnomon::test::thread", ["code"]),
        Emitted::new(Kind::Metric, "gnomon.test.global", ["operation"]),
    ] {
        assert!(emitted.contains(&expected), "{expected:?} in {emitted:?}");
    }
}
