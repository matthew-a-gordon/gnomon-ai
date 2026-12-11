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
//! `/readyz` answers from the last check when it ended no more than one
//! second ago, and runs one check at a time (#286, ADR-0030). A probe that
//! arrives while a check runs waits for that check's result, so a flood of
//! probes holds at most one pool connection and fetches the keys once. Each
//! check ends within its own 5 second timeout. A waiting probe can still wait
//! up to about two of them: when the probe that ran the check in flight stops
//! waiting, the check is dropped and leaves no result, and the next probe runs
//! its own.
//!
//! Both routes take no token and are served whichever components run, so a
//! worker-only replica is probed like any other.

use std::future::Future;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::extract::State;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use serde_json::json;
use tokio::sync::Mutex;
use tokio::time::Instant;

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

/// How long a readiness result is kept, counted from the end of the check
/// that found it (ADR-0030). It is fixed: a flood of probes costs at most one
/// check a second, and the probe still follows the database closely.
const READY_KEEP: Duration = Duration::from_secs(1);

/// The last readiness result and the one check at a time that makes it
/// (ADR-0030).
///
/// A probe takes the lock first. One that arrives while a check runs waits
/// for the lock, and then finds the result that check stored, so it never
/// reports a state older than the check in flight. The clock is tokio's, so a
/// test with a paused clock moves it with `advance`.
#[derive(Default)]
pub(crate) struct ReadyCache {
    last: Mutex<Option<(Instant, Readiness)>>,
}

impl ReadyCache {
    /// The result of the last check when it ended no more than
    /// [`READY_KEEP`] ago, and otherwise the result of a new `check`, which
    /// no other probe runs meanwhile. A probe that stops waiting leaves no
    /// result, and the next one runs the check.
    pub(crate) async fn get<F, Fut>(&self, check: F) -> Readiness
    where
        F: FnOnce() -> Fut,
        Fut: Future<Output = Readiness>,
    {
        let mut last = self.last.lock().await;
        if let Some((ended, found)) = *last
            && ended.elapsed() <= READY_KEEP
        {
            return found;
        }
        let found = check().await;
        *last = Some((Instant::now(), found));
        found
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

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use super::*;

    const READY: Readiness = Readiness {
        database: DatabaseState::Ok,
        keys_loaded: true,
    };
    const DATABASE_DOWN: Readiness = Readiness {
        database: DatabaseState::Unavailable,
        keys_loaded: true,
    };

    /// A check that counts its runs, takes `takes` over each, and finds
    /// what `finds` returns for the run's number, counted from 1.
    struct Checks<F: Fn(usize) -> Readiness> {
        runs: AtomicUsize,
        takes: Duration,
        finds: F,
    }

    impl<F: Fn(usize) -> Readiness> Checks<F> {
        fn new(takes: Duration, finds: F) -> Checks<F> {
            Checks {
                runs: AtomicUsize::new(0),
                takes,
                finds,
            }
        }

        async fn run(&self) -> Readiness {
            let run = self.runs.fetch_add(1, Ordering::SeqCst) + 1;
            tokio::time::sleep(self.takes).await;
            (self.finds)(run)
        }

        fn runs(&self) -> usize {
            self.runs.load(Ordering::SeqCst)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn probes_that_come_during_a_check_get_that_checks_result_not_the_last() {
        let cache = ReadyCache::default();
        // The first check finds the server ready and the second finds the
        // database down, and each takes 2 seconds.
        let checks = Checks::new(Duration::from_secs(2), |run| {
            if run == 1 { READY } else { DATABASE_DOWN }
        });
        assert_eq!(cache.get(|| checks.run()).await, READY);

        tokio::time::advance(Duration::from_millis(1500)).await;
        let (a, b, c) = tokio::join!(
            cache.get(|| checks.run()),
            cache.get(|| checks.run()),
            cache.get(|| checks.run()),
        );

        assert_eq!([a, b, c], [DATABASE_DOWN; 3]);
        assert_eq!(checks.runs(), 2, "one check for the three probes");
    }

    #[tokio::test(start_paused = true)]
    async fn a_result_is_kept_for_one_second_and_a_probe_after_it_runs_a_new_check() {
        let cache = ReadyCache::default();
        // The database goes down after the first check.
        let checks = Checks::new(
            Duration::ZERO,
            |run| {
                if run == 1 { READY } else { DATABASE_DOWN }
            },
        );
        assert_eq!(cache.get(|| checks.run()).await, READY);

        tokio::time::advance(READY_KEEP).await;
        assert_eq!(cache.get(|| checks.run()).await, READY, "at one second");
        assert_eq!(checks.runs(), 1);

        tokio::time::advance(Duration::from_millis(1)).await;
        assert_eq!(cache.get(|| checks.run()).await, DATABASE_DOWN);
        assert_eq!(checks.runs(), 2);
    }

    #[tokio::test(start_paused = true)]
    async fn the_second_counts_from_the_end_of_the_check() {
        let cache = ReadyCache::default();
        // A check that takes 4 seconds, as one on a slow database can.
        let checks = Checks::new(Duration::from_secs(4), |_| READY);
        cache.get(|| checks.run()).await;

        tokio::time::advance(Duration::from_millis(500)).await;
        cache.get(|| checks.run()).await;
        assert_eq!(checks.runs(), 1, "half a second after the check ended");
    }

    #[tokio::test(start_paused = true)]
    async fn a_probe_that_stops_waiting_leaves_the_check_to_the_next() {
        let cache = ReadyCache::default();
        let checks = Checks::new(Duration::from_secs(2), |_| READY);

        let gave_up =
            tokio::time::timeout(Duration::from_secs(1), cache.get(|| checks.run())).await;
        assert!(gave_up.is_err(), "the first probe stops waiting");

        assert_eq!(cache.get(|| checks.run()).await, READY);
        assert_eq!(checks.runs(), 2, "the next probe runs the check itself");
    }
}
