//! The Rust runner of the conformance suite (#49, ADR-0017): every case in
//! `crates/gnomon-conformance/cases` replays through `gnomon::api` on a fresh
//! database with the migration files applied. The model is a scripted client
//! that extracts nothing, so the cases need no network and no key.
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

use gnomon::api::{self, AddEpisodeRequest, ApiError, GetAsOfRequest};
use gnomon::auth::Route;
use gnomon::model::{ModelClient, ModelFuture, ModelReply, ModelRequest, Models};
use gnomon::pipeline::{Ontology, Pipeline};
use gnomon::{Store, TenantId};
use gnomon_conformance::{Caller, Outcome, Surface, cases_dir, load_cases, run_case, tokens_dir};
use issuer::TestIssuer;
use serde::Serialize;
use serde_json::{Value, json};
use support::TestDb;

/// A model that finds nothing in any Episode.
struct Nothing;

impl ModelClient for Nothing {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        let props = &request.schema["properties"];
        let key = ["mentions", "nodes", "sentences", "edges"]
            .into_iter()
            .find(|k| props.get(k).is_some())
            .expect("a known extraction step");
        let reply = ModelReply::new(json!({ key: [] }).to_string());
        Box::pin(async move { Ok(reply) })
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
        let models = Models::new(std::sync::Arc::new(Nothing), std::sync::Arc::new(Nothing));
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
            let kind = caller.token.as_deref().unwrap_or("valid");
            let token = self.issuer.token(kind, &caller.tenant, &caller.scopes);
            let verified = match self.issuer.verifier.verify(&token, Route::Api).await {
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
            let claims = self.store.as_user(verified.into_claims());
            match operation.as_str() {
                api::ADD_EPISODE => {
                    let request: AddEpisodeRequest = serde_json::from_value(input).unwrap();
                    outcome(api::add_episode(&self.pipeline, &claims, &request).await)
                }
                api::GET_AS_OF => {
                    let request: GetAsOfRequest = serde_json::from_value(input).unwrap();
                    outcome(api::get_as_of(&claims, &request).await)
                }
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
        let surface = Rust::with_database(&db).await;
        let tenant = support::tenant();
        if let Err(e) = run_case(&surface, &case, &tenant.to_string()).await {
            panic!("{file}: {e}");
        }
    }
}

/// The token cases: an expired token, a wrong audience, `alg: none`, a
/// shared secret, a Tenant the token does not carry and a key rotation. No
/// database is started.
#[tokio::test]
async fn every_token_case_passes_on_the_rust_api() {
    let cases = load_cases(&tokens_dir()).unwrap();
    assert!(cases.len() >= 5, "the token cases were lost");
    for (file, case) in cases {
        let surface = Rust::without_database().await;
        let tenant = support::tenant();
        if let Err(e) = run_case(&surface, &case, &tenant.to_string()).await {
            panic!("tokens/{file}: {e}");
        }
    }
}
