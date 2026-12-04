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
//! A runner for another surface implements `gnomon_conformance::Surface`
//! the same way and replays the same files; see `docs/testing/conformance.md`.

mod issuer;
mod support;

use std::future::Future;

use gnomon::api::{self, ApiError};
use gnomon::auth::Route;
use gnomon::model::{ModelClient, ModelFuture, ModelReply, ModelRequest, Models};
use gnomon::pipeline::{Ontology, Pipeline};
use gnomon::{Store, TenantId};
use gnomon_conformance::script::scripted_reply;
use gnomon_conformance::{
    Caller, GRANT_ERASURE, GRANT_KIND_REGISTRATION, Outcome, Surface, cases_dir, default_token,
    is_queue_operation, load_cases, run_case, tokens_dir,
};
use issuer::TestIssuer;
use serde::Serialize;
use serde_json::{Value, json};
use support::TestDb;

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

impl Surface for Rust {
    fn call(
        &self,
        caller: &Caller,
        operation: &str,
        input: Value,
    ) -> impl Future<Output = Outcome> {
        let operation = operation.to_owned();
        async move {
            if operation == "rotate_keys" {
                self.issuer.rotate();
                return Outcome::Ok(json!({}));
            }
            let kind = caller.token.as_deref().unwrap_or(default_token(&operation));
            let token = self.issuer.token(kind, &caller.tenant, &caller.scopes);
            // A queue operation takes a worker token, and every other a user
            // token (ADR-0018).
            let route = if is_queue_operation(&operation) {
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
            if let Err(e) = verified.check_tenant(named) {
                return outcome::<Value>(Err(e.into()));
            }
            let claims = match route {
                Route::Queue => self.store.as_worker_with_claims(verified.into_claims()),
                _ => self.store.as_user(verified.into_claims()),
            };
            // A body the request type refuses is `invalid_request`, as the
            // server answers it.
            macro_rules! run {
                ($f:path, $($before:expr),*) => {
                    match serde_json::from_value(input) {
                        Ok(request) => outcome($f($($before,)* &request).await),
                        Err(e) => outcome::<Value>(Err(ApiError::InvalidRequest(e.to_string()))),
                    }
                };
            }
            let c = &claims;
            match operation.as_str() {
                api::ADD_EPISODE => run!(api::add_episode, &self.pipeline, c),
                api::GET_AS_OF => run!(api::get_as_of, c),
                api::CONTEXT => run!(api::context, &self.pipeline, c),
                api::MAINTAIN => run!(api::maintain, &self.pipeline, c),
                api::RUN_QUEUE => run!(api::run_queue, &self.pipeline, c),
                api::COUNT_DUE => run!(api::count_due, c),
                api::TRAVERSE => run!(api::traverse, c),
                api::SEARCH => run!(api::search, c),
                api::CITATIONS => run!(api::citations, c),
                api::LIST_NODE_EPISODES => run!(api::list_node_episodes, c),
                api::RETRACT_EPISODE => run!(api::retract_episode, c),
                api::ERASE_EPISODE => run!(api::erase_episode, c),
                api::ERASE_NODE => run!(api::erase_node, c),
                api::ERASE_EDGE => run!(api::erase_edge, c),
                api::ERASE_SCOPE => run!(api::erase_scope, c),
                api::REGISTER_KIND => run!(api::register_kind, c),
                api::READ_KIND => run!(api::read_kind, c),
                other => panic!("the Rust runner has no operation {other}"),
            }
        }
    }
}

#[tokio::test]
async fn every_case_passes_on_the_rust_api() {
    let cases = load_cases(&cases_dir()).unwrap();
    assert!(cases.len() >= 2, "the suite lost its cases");
    for (file, case) in cases {
        let db = TestDb::migrated().await;
        grant(&db, &case.grants).await;
        let surface = Rust::with_database(&db).await;
        let tenant = support::tenant();
        if let Err(e) = run_case(&surface, &case, &tenant.to_string()).await {
            panic!("{file}: {e}");
        }
    }
}

/// The token cases: an expired token, a wrong audience, `alg: none`, a
/// shared secret, a Tenant the token does not carry, a key rotation, and
/// each refusal between user and worker tokens. No database is started.
#[tokio::test]
async fn every_token_case_passes_on_the_rust_api() {
    let cases = load_cases(&tokens_dir()).unwrap();
    assert!(cases.len() >= 8, "the token cases were lost");
    for (file, case) in cases {
        let surface = Rust::without_database().await;
        let tenant = support::tenant();
        if let Err(e) = run_case(&surface, &case, &tenant.to_string()).await {
            panic!("tokens/{file}: {e}");
        }
    }
}

/// Tenant isolation under concurrency (#63): 24 callers in 12 Tenants at
/// once, on two Stores, as `gnomon_conformance::isolation` describes, with
/// raw login-role connections watching beside them. Lane 4 runs it behind
/// both poolers.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn tenants_stay_apart_under_concurrency_on_the_rust_api() {
    let db = TestDb::migrated().await;
    let surfaces = [
        Rust::with_database(&db).await,
        Rust::with_database(&db).await,
    ];
    support::isolation::tenants_stay_apart(&db, &surfaces).await;
}
