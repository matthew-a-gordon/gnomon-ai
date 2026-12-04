//! The Rust runner of the conformance suite (#49, ADR-0017): every case in
//! `crates/gnomon-conformance/cases` replays through `gnomon::api` on a fresh
//! database with the migration files applied. The model is a scripted client
//! that extracts nothing, so the cases need no network and no key.
//!
//! A runner for another surface implements `gnomon_conformance::Surface`
//! the same way and replays the same files; see `docs/testing/conformance.md`.

mod support;

use std::future::Future;

use gnomon::api::{self, AddEpisodeRequest, ApiError, GetAsOfRequest};
use gnomon::model::{ModelClient, ModelFuture, ModelReply, ModelRequest, Models};
use gnomon::pipeline::{Ontology, Pipeline};
use gnomon::{Store, TenantId};
use gnomon_conformance::{Caller, Outcome, Surface, cases_dir, load_cases, run_case};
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

/// The Rust API as a surface: `gnomon::api` called on a Store.
struct Rust {
    store: Store,
    pipeline: Pipeline,
}

impl Rust {
    async fn on(db: &TestDb) -> Rust {
        let store = Store::connect(&db.login_url(), &support::connect_options())
            .await
            .unwrap();
        let models = Models::new(std::sync::Arc::new(Nothing), std::sync::Arc::new(Nothing));
        Rust {
            store,
            pipeline: Pipeline::new(models, Ontology::default()),
        }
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
        let tenant = TenantId(caller.tenant.parse().unwrap());
        let scopes: Vec<&str> = caller.scopes.iter().map(String::as_str).collect();
        let claims = self.store.as_user(support::user(tenant, &scopes));
        async move {
            match operation {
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
        let surface = Rust::on(&db).await;
        let tenant = support::tenant();
        if let Err(e) = run_case(&surface, &case, &tenant.to_string()).await {
            panic!("{file}: {e}");
        }
    }
}
