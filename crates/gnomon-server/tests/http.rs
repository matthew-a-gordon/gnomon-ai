//! The HTTP API of `gnomon serve` (#54, ADR-0017), driven over real HTTP.
//!
//! The HTTP runner of the conformance suite replays every case in
//! `crates/gnomon-conformance/cases` and `cases/tokens`, each against a fresh
//! database and a server of its own. A step's token comes from the test
//! issuer, goes in the `Authorization` header, and the server verifies it,
//! checks a Tenant the body names against it, reads the body and runs the
//! call as `Store::as_user` with the verified claims, the order the Rust
//! runner follows.
//!
//! The runners also hold what gnomon emitted to the Telemetry allowlist of
//! ADR-0051 (`support/telemetry.rs`).

#![allow(clippy::unwrap_used)]

#[path = "../../gnomon/tests/issuer/mod.rs"]
mod issuer;
mod running;
#[path = "../../gnomon/tests/support/mod.rs"]
mod support;
#[path = "../../gnomon/tests/support/telemetry.rs"]
mod telemetry;

use std::future::Future;
use std::time::Duration;

use gnomon::auth::Route;
use gnomon::config::WorkerConfig;
use gnomon_conformance::{
    Caller, GRANT_ERASURE, GRANT_KIND_REGISTRATION, Outcome, Ran, Reply, Surface, SurfaceName,
    cases_dir, default_token, load_cases, run_case, tokens_dir,
};
use gnomon_server::Components;
use running::Running;
use serde_json::{Value, json};
use support::TestDb;
use telemetry::Capture;

/// The HTTP API as a surface.
struct Http(Running);

impl Surface for Http {
    fn call(&self, caller: &Caller, operation: &str, input: Value) -> impl Future<Output = Reply> {
        let operation = operation.to_owned();
        async move {
            let server = &self.0;
            if operation == "rotate_keys" {
                server.issuer.rotate();
                return Reply {
                    outcome: Outcome::Ok(json!({})),
                    ran: Ran::by_the_runner(),
                };
            }
            let kind = caller.token.as_deref().unwrap_or(default_token(&operation));
            let token = server.issuer.token(kind, &caller.tenant, &caller.scopes);
            let reply = server
                .post(&operation, Some(&token), &input.to_string())
                .await;
            let outcome = if reply.status == 200 {
                assert_eq!(reply.content_type, "application/json");
                Outcome::Ok(reply.body)
            } else {
                assert_eq!(reply.content_type, "application/problem+json");
                assert_eq!(reply.body["status"], reply.status, "{}", reply.body);
                Outcome::Error(reply.body["code"].as_str().unwrap().to_owned())
            };
            outcome.on(SurfaceName::Http)
        }
    }
}

/// What a deployment grants before a case runs: the case's `grants`, to
/// `authenticated`, the role every user call runs as.
async fn grant(db: &TestDb, grants: &[String]) {
    for g in grants {
        match g.as_str() {
            GRANT_ERASURE => db.grant_erasure("authenticated").await,
            GRANT_KIND_REGISTRATION => db.grant_kind_registration("authenticated").await,
            other => panic!("no grant {other}"),
        }
    }
}

#[tokio::test]
async fn every_case_passes_over_http() {
    let telemetry = Capture::install();
    let cases = load_cases(&cases_dir()).unwrap();
    assert!(cases.len() >= 2, "the suite lost its cases");
    for (file, case) in cases {
        let db = TestDb::migrated().await;
        grant(&db, &case.grants).await;
        let surface = Http(Running::start(&db.login_url(), Components::all()).await);
        let tenant = support::tenant();
        match run_case(&surface, &case, &tenant.to_string()).await {
            Ok(report) => assert_eq!(
                report,
                vec![Ran::on(SurfaceName::Http); case.steps.len()],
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
            .any(|e| e.target == "gnomon_server::http"),
        "the capture missed the request spans"
    );
}

/// Tenant isolation under concurrency (#63): 24 callers in 12 Tenants at
/// once, spread over two servers on one database, each with its own pool,
/// as `gnomon_conformance::isolation` describes, with raw login-role
/// connections watching beside them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tenants_stay_apart_under_concurrency_over_http() {
    let telemetry = Capture::install();
    let db = TestDb::migrated().await;
    let url = db.login_url();
    let surfaces = [
        Http(Running::start(&url, Components::all()).await),
        Http(Running::start(&url, Components::all()).await),
    ];
    support::isolation::tenants_stay_apart(&db, &surfaces).await;
    telemetry.assert_only_allowed("the isolation run");
}

/// The token cases need no database: a request reaches it only when its
/// token is accepted and its body is valid, and their bodies are not.
#[tokio::test]
async fn every_token_case_passes_over_http() {
    let telemetry = Capture::install();
    let cases = load_cases(&tokens_dir()).unwrap();
    assert!(cases.len() >= 8, "the token cases were lost");
    for (file, case) in cases {
        let surface = Http(Running::without_database().await);
        let tenant = support::tenant();
        if let Err(e) = run_case(&surface, &case, &tenant.to_string()).await {
            panic!("tokens/{file}: {e}");
        }
        telemetry.assert_only_allowed(&file);
    }
    // A capture that saw nothing would pass every case.
    assert!(
        telemetry
            .emitted()
            .iter()
            .any(|e| e.target == "gnomon_server::app"),
        "the capture missed the refusals"
    );
}

/// A read whose `known_at` is not a time: an accepted token ends in
/// `invalid_request` before the database is reached.
const PROBE: &str = r#"{"target": {"type": "episode", "id": "0192e5a0-0000-7000-8000-000000000001"}, "known_at": "not a time"}"#;

/// RFC 9457: every error is `application/problem+json` with `type`, `title`
/// and `status`, and gnomon adds the stable `code` and a `detail`.
#[tokio::test]
async fn errors_are_problem_details_with_the_shared_code() {
    Capture::install();
    let server = Running::without_database().await;

    let missing = server.post("get_as_of", None, PROBE).await;
    assert_eq!(missing.status, 401);
    assert_eq!(missing.content_type, "application/problem+json");
    assert_eq!(missing.www_authenticate.as_deref(), Some("Bearer"));
    assert_eq!(missing.body["type"], "about:blank");
    assert_eq!(missing.body["title"], "Unauthorized");
    assert_eq!(missing.body["status"], 401);
    assert_eq!(missing.body["code"], "unauthenticated");
    assert!(missing.body["detail"].is_string());

    let tenant = support::tenant().to_string();
    let token = server.token(&tenant, &["support"]);
    let not_bearer = server
        .http
        .post(format!("{}/v1/get_as_of", server.base))
        .header("authorization", format!("Basic {token}"))
        .body(PROBE)
        .send()
        .await
        .unwrap();
    assert_eq!(not_bearer.status(), 401);

    let bad_time = server.post("get_as_of", Some(&token), PROBE).await;
    assert_eq!(bad_time.status, 400);
    assert_eq!(bad_time.body["code"], "invalid_request");
    assert_eq!(bad_time.body["title"], "Bad Request");

    let not_json = server.post("get_as_of", Some(&token), "{not json").await;
    assert_eq!(not_json.status, 400);
    assert_eq!(not_json.body["code"], "invalid_request");

    let unknown_field = server
        .post(
            "get_as_of",
            Some(&token),
            r#"{"target": {"type": "episode", "id": "0192e5a0-0000-7000-8000-000000000001"}, "colour": "red"}"#,
        )
        .await;
    assert_eq!(unknown_field.status, 400);
    assert_eq!(unknown_field.body["code"], "invalid_request");

    let other_tenant = server
        .post(
            "add_episode",
            Some(&token),
            &json!({
                "tenant": "0192e5a0-0000-7000-8000-0000000000ff",
                "scope": "support",
                "content": "Jo reported a billing problem.",
                "reference_time": "2026-03-01T09:00:00Z"
            })
            .to_string(),
        )
        .await;
    assert_eq!(other_tenant.status, 403);
    assert_eq!(other_tenant.body["code"], "tenant_mismatch");
    assert_eq!(other_tenant.body["title"], "Forbidden");

    let unknown = server.post("no_such_operation", Some(&token), "{}").await;
    assert_eq!(unknown.status, 404);
    assert_eq!(unknown.content_type, "application/problem+json");
    assert_eq!(unknown.body["code"], "invalid_request");

    let get = server
        .http
        .get(format!("{}/v1/get_as_of", server.base))
        .bearer_auth(&token)
        .send()
        .await
        .unwrap();
    assert_eq!(get.status(), 405);
    assert_eq!(get.headers()["content-type"], "application/problem+json");
}

/// A database that cannot be reached is the server's trouble: 503 with
/// `unavailable`, which a caller may try again.
#[tokio::test]
async fn a_database_that_cannot_be_reached_is_unavailable() {
    Capture::install();
    let server = Running::without_database().await;
    let tenant = support::tenant().to_string();
    let token = server.token(&tenant, &["support"]);
    let reply = server
        .post(
            "get_as_of",
            Some(&token),
            &json!({"tenant": tenant, "target": {"type": "episode", "id": "0192e5a0-0000-7000-8000-000000000001"}}).to_string(),
        )
        .await;
    assert_eq!(reply.status, 503, "{}", reply.body);
    assert_eq!(reply.body["code"], "unavailable");
}

/// Postgres refuses a Kind registration that no grant allows, and its
/// message names what it refused. The response says only that the caller may
/// not make the call (spec #281), with the same code and status as before.
#[tokio::test]
async fn a_forbidden_call_carries_the_public_detail() {
    Capture::install();
    let db = TestDb::migrated().await;
    db.switch_to_multi_tenant().await;
    let server = Running::start(&db.login_url(), Components::all()).await;
    let tenant = support::tenant().to_string();
    let token = server.token(&tenant, &["support"]);
    let reply = server
        .post(
            "register_kind",
            Some(&token),
            &json!({"name": "person", "of": {"type": "node"}}).to_string(),
        )
        .await;
    assert_eq!(reply.status, 403, "{}", reply.body);
    assert_eq!(reply.body["code"], "forbidden");
    assert_eq!(reply.body["detail"], "the caller may not make this call");
}

fn episode(tenant: Option<&str>) -> String {
    let mut body = json!({
        "scope": "support",
        "content": "Jo reported a billing problem.",
        "reference_time": "2026-03-01T09:00:00Z",
        "wait": false
    });
    if let Some(tenant) = tenant {
        body["tenant"] = json!(tenant);
    }
    body.to_string()
}

/// Claims with no Tenant, so the Store resolves the Tenant itself.
fn without_tenant(server: &Running) -> String {
    let mut claims = issuer::claims(
        &server.issuer.iss,
        &server.issuer.audience,
        "",
        &["support"],
    );
    claims["app_metadata"]
        .as_object_mut()
        .unwrap()
        .remove("tenant_id");
    server.issuer.sign(&claims)
}

/// ADR-0005 in a single-tenant deployment: a caller may leave the Tenant out
/// and gets the default Tenant, and naming a Tenant the token does not carry,
/// even the default one, is refused (#49, story 66).
#[tokio::test]
async fn a_single_tenant_caller_may_leave_the_tenant_out() {
    Capture::install();
    let db = TestDb::migrated().await;
    let default = db.default_tenant().await.to_string();
    let server = Running::start(&db.login_url(), Components::all()).await;
    let token = without_tenant(&server);

    let left_out = server
        .post("add_episode", Some(&token), &episode(None))
        .await;
    assert_eq!(left_out.status, 200, "{}", left_out.body);
    let id = left_out.body["episode_id"].as_str().unwrap();
    let read = server
        .post(
            "get_as_of",
            Some(&token),
            &json!({"target": {"type": "episode", "id": id}}).to_string(),
        )
        .await;
    assert_eq!(read.body["episode"]["tenant"], default.as_str());

    let named = server
        .post("add_episode", Some(&token), &episode(Some(&default)))
        .await;
    assert_eq!(named.status, 403);
    assert_eq!(named.body["code"], "tenant_mismatch");

    let carried = server.token(&default, &["support"]);
    let named = server
        .post("add_episode", Some(&carried), &episode(Some(&default)))
        .await;
    assert_eq!(named.status, 200, "{}", named.body);
}

/// ADR-0005 in a multi-tenant deployment: a Tenant left out is the token's,
/// as over MCP, a token with no Tenant must name one, which it cannot carry,
/// and a Tenant other than the token's is refused.
#[tokio::test]
async fn a_multi_tenant_caller_runs_in_its_tokens_tenant() {
    Capture::install();
    let db = TestDb::migrated().await;
    db.switch_to_multi_tenant().await;
    let server = Running::start(&db.login_url(), Components::all()).await;
    let tenant = support::tenant().to_string();
    let token = server.token(&tenant, &["support"]);

    let left_out = server
        .post("add_episode", Some(&token), &episode(None))
        .await;
    assert_eq!(left_out.status, 200, "{}", left_out.body);
    let id = left_out.body["episode_id"].as_str().unwrap();
    let read = server
        .post(
            "get_as_of",
            Some(&token),
            &json!({"tenant": null, "target": {"type": "episode", "id": id}}).to_string(),
        )
        .await;
    assert_eq!(read.body["episode"]["tenant"], tenant.as_str());

    let no_tenant = without_tenant(&server);
    let required = server
        .post("add_episode", Some(&no_tenant), &episode(None))
        .await;
    assert_eq!(required.status, 400, "{}", required.body);
    assert_eq!(required.body["code"], "tenant_required");

    let named = server
        .post("add_episode", Some(&token), &episode(Some(&tenant)))
        .await;
    assert_eq!(named.status, 200, "{}", named.body);

    let other = support::tenant().to_string();
    let mismatch = server
        .post("add_episode", Some(&token), &episode(Some(&other)))
        .await;
    assert_eq!(mismatch.status, 403);
    assert_eq!(mismatch.body["code"], "tenant_mismatch");
}

/// With the worker on, an Episode added with `wait: false` has its stages
/// run by the server's worker, and with it off they stay pending.
#[tokio::test]
async fn the_worker_runs_the_stages_of_an_episode_that_did_not_wait() {
    Capture::install();
    let db = TestDb::migrated().await;
    let tenant = db.default_tenant().await.to_string();
    let scopes = WorkerConfig {
        scopes: vec!["support".into()],
        ..WorkerConfig::default()
    };
    let on = Running::start_with(&db.login_url(), Components::all(), scopes.clone()).await;
    let token = on.token(&tenant, &["support"]);
    let added = on
        .post("add_episode", Some(&token), &episode(Some(&tenant)))
        .await;
    assert_eq!(added.status, 200, "{}", added.body);
    let mut again: Value = serde_json::from_str(&episode(Some(&tenant))).unwrap();
    again["episode_id"] = added.body["episode_id"].clone();
    let again = again.to_string();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(30);
    loop {
        let reply = on.post("add_episode", Some(&token), &again).await;
        if reply.body["complete"] == true {
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "the worker did not run the stages: {}",
            reply.body
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }

    // Stopping the first server stops its worker, so nothing else claims
    // the next Episode's stages.
    drop(on);
    let off = Components {
        worker: false,
        ..Components::all()
    };
    let off = Running::start_with(&db.login_url(), off, scopes).await;
    let token = off.token(&tenant, &["support"]);
    let added = off
        .post("add_episode", Some(&token), &episode(Some(&tenant)))
        .await;
    tokio::time::sleep(Duration::from_secs(2)).await;
    let mut again: Value = serde_json::from_str(&episode(Some(&tenant))).unwrap();
    again["episode_id"] = added.body["episode_id"].clone();
    let reply = off
        .post("add_episode", Some(&token), &again.to_string())
        .await;
    assert_eq!(reply.body["complete"], false, "{}", reply.body);
}

/// With the HTTP API off, its routes are not served.
#[tokio::test]
async fn the_http_api_can_be_turned_off() {
    Capture::install();
    let server = Running::start(
        "postgres://nobody@127.0.0.1:1/none",
        Components {
            api: false,
            ..Components::all()
        },
    )
    .await;
    let tenant = support::tenant().to_string();
    let token = server.token(&tenant, &["support"]);
    let reply = server.post("get_as_of", Some(&token), PROBE).await;
    assert_eq!(reply.status, 404);
    let url = format!("{}{}", server.base, gnomon_server::openapi::PATH);
    assert_eq!(server.http.get(&url).send().await.unwrap().status(), 404);
}

/// The OpenAPI document is served without a token, as the server builds it,
/// and every route it lists is served.
#[tokio::test]
async fn the_openapi_document_is_served_without_a_token() {
    Capture::install();
    let server = Running::without_database().await;
    let url = format!("{}{}", server.base, gnomon_server::openapi::PATH);
    let response = server.http.get(&url).send().await.unwrap();
    assert_eq!(response.status(), 200);
    assert_eq!(
        response.headers()["content-type"].to_str().unwrap(),
        "application/json"
    );
    let text = response.text().await.unwrap();
    assert_eq!(text, gnomon_server::openapi::text());
    let document: Value = serde_json::from_str(&text).unwrap();
    let paths = document["paths"].as_object().unwrap();
    assert_eq!(paths.len(), gnomon_server::OPERATIONS.len());
    for path in paths.keys() {
        let operation = path.strip_prefix("/v1/").unwrap();
        // Without a token a served route is refused, where a missing one is
        // 404.
        let reply = server.post(operation, None, "{}").await;
        assert_eq!(reply.status, 401, "{path}");
    }
}

/// A separate worker replica drains the queue over `POST /v1/run_queue`
/// with a worker token (ADR-0018): the call runs as the worker its claims
/// describe, so it runs the stages of its own Scope and none of another's.
#[tokio::test]
async fn a_worker_token_runs_the_queue_in_its_own_scope() {
    Capture::install();
    let db = TestDb::migrated().await;
    let tenant = db.default_tenant().await.to_string();
    let no_worker = Components {
        worker: false,
        ..Components::all()
    };
    let server = Running::start(&db.login_url(), no_worker).await;
    let user = server.token(&tenant, &["support"]);
    let added = server
        .post("add_episode", Some(&user), &episode(Some(&tenant)))
        .await;
    assert_eq!(added.status, 200, "{}", added.body);
    assert_eq!(added.body["complete"], false, "{}", added.body);

    let run = |token: String, body: Value| {
        let server = &server;
        async move {
            server
                .post("run_queue", Some(&token), &body.to_string())
                .await
        }
    };
    let elsewhere = run(
        server.worker_token(&tenant, "sales"),
        json!({"tenant": tenant}),
    )
    .await;
    assert_eq!(elsewhere.status, 200, "{}", elsewhere.body);
    assert_eq!(elsewhere.body["stages"], 0, "{}", elsewhere.body);
    assert_eq!(elsewhere.body["stopped"], "empty");

    // The user's token is refused here, before anything is claimed.
    let refused = run(user.clone(), json!({"tenant": tenant})).await;
    assert_eq!(refused.status, 401, "{}", refused.body);
    assert_eq!(refused.body["code"], "unauthenticated");

    let worked = run(
        server.worker_token(&tenant, "support"),
        json!({"tenant": tenant, "deadline_ms": 20000}),
    )
    .await;
    assert_eq!(worked.status, 200, "{}", worked.body);
    assert!(
        worked.body["succeeded"].as_u64().unwrap() >= 2,
        "{}",
        worked.body
    );
    assert_eq!(worked.body["left_due"]["stages"], 0, "{}", worked.body);

    let mut again: Value = serde_json::from_str(&episode(Some(&tenant))).unwrap();
    again["episode_id"] = added.body["episode_id"].clone();
    let done = server
        .post("add_episode", Some(&user), &again.to_string())
        .await;
    assert_eq!(done.body["complete"], true, "{}", done.body);
}

/// A worker token is refused on every user route, and a user token on each
/// queue route, `run_queue` and `count_due`. The token is read first, so no
/// database is needed.
#[tokio::test]
async fn the_two_trust_sets_are_refused_on_each_others_routes() {
    Capture::install();
    let server = Running::without_database().await;
    let tenant = support::tenant().to_string();
    let worker = server.worker_token(&tenant, "support");
    let user = server.token(&tenant, &["support"]);
    let mut queue = Vec::new();
    for operation in gnomon_server::OPERATIONS {
        let refused = match operation.route {
            Route::Queue => {
                queue.push(operation.name);
                &user
            }
            _ => &worker,
        };
        let reply = server.post(operation.name, Some(refused), PROBE).await;
        assert_eq!(reply.status, 401, "{}: {}", operation.name, reply.body);
        assert_eq!(reply.body["code"], "unauthenticated", "{}", operation.name);
    }
    assert_eq!(queue, ["run_queue", "count_due"]);
    // An accepted worker token reaches the body, which is refused for its
    // own reason before the database is reached.
    for body in [r#"{"deadline_ms": 0}"#, r#"{"max_stages": 0}"#] {
        let reply = server.post("run_queue", Some(&worker), body).await;
        assert_eq!(reply.status, 400, "{body}: {}", reply.body);
        assert_eq!(reply.body["code"], "invalid_request");
    }
}
