//! Liveness and readiness (#49, stories 42 to 44, ADR-0017).
//!
//! `GET /healthz` answers `200 {"status": "ok"}` while the process serves,
//! whatever the database does, so an orchestrator does not kill a healthy
//! process over a database outage.
//!
//! `GET /readyz` answers `200 {"status": "ready", ...}` when the database
//! answers, its `gnomon.schema_version` is the one this build accepts, and
//! every JWKS issuer has loaded its keys at least once, and `503` with
//! `"status": "not_ready"` otherwise. The body names the state of each check
//! and nothing more: no host, no error text. A JWKS refresh that fails after
//! the first load does not drop readiness, because the cached keys still
//! verify.
//!
//! Both routes take no token and are served whichever components run, so a
//! worker-only replica is probed like any other.

use std::sync::Arc;

use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde_json::json;

use crate::App;

/// The path of the liveness probe.
pub const HEALTHZ: &str = "/healthz";
/// The path of the readiness probe.
pub const READYZ: &str = "/readyz";

/// What a readiness probe found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Readiness {
    pub database: DatabaseState,
    /// Every JWKS issuer has loaded its keys at least once.
    pub keys_loaded: bool,
}

impl Readiness {
    /// Whether the server can take traffic.
    pub fn is_ready(&self) -> bool {
        self.database == DatabaseState::Ok && self.keys_loaded
    }
}

/// What the database check found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DatabaseState {
    /// It answered, with a schema this build accepts.
    Ok,
    /// It answered with a schema version this build does not accept, or an
    /// embedding dimension it cannot use.
    SchemaVersion,
    /// It did not answer in time, or refused the connection.
    Unavailable,
}

impl DatabaseState {
    fn as_str(self) -> &'static str {
        match self {
            DatabaseState::Ok => "ok",
            DatabaseState::SchemaVersion => "schema_version",
            DatabaseState::Unavailable => "unavailable",
        }
    }
}

/// The two probes.
pub(crate) fn router(app: Arc<App>) -> Router {
    Router::new()
        .route(
            HEALTHZ,
            get(|| async { json_body(StatusCode::OK, &json!({"status": "ok"})) }),
        )
        .route(READYZ, get(ready))
        .with_state(app)
}

async fn ready(State(app): State<Arc<App>>) -> Response {
    let found = app.readiness().await;
    let (status, word) = if found.is_ready() {
        (StatusCode::OK, "ready")
    } else {
        (StatusCode::SERVICE_UNAVAILABLE, "not_ready")
    };
    let body = json!({
        "status": word,
        "database": found.database.as_str(),
        "keys": if found.keys_loaded { "loaded" } else { "not_loaded" },
    });
    json_body(status, &body)
}

fn json_body(status: StatusCode, body: &serde_json::Value) -> Response {
    (
        status,
        [(header::CONTENT_TYPE, "application/json")],
        body.to_string(),
    )
        .into_response()
}
