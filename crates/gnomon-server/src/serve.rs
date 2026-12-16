//! Running the server: the listener, the worker and the shutdown.

use std::collections::HashMap;
use std::future::Future;
use std::io::ErrorKind;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::Router;
use gnomon::pipeline::{Stop, WorkerReport, WorkerSettings};
use gnomon::{Scope, TenantId};
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use hyper_util::service::TowerToHyperService;
use tokio::net::TcpListener;
use tokio::task::{JoinError, JoinSet};

use crate::App;
use crate::http::{catch_panics, limit_in_flight, router};

/// Which parts of the server run. `gnomon serve` runs all three, and each
/// has a flag that turns it off, so API-only replicas and a worker-only
/// replica can share one configuration document (ADR-0017).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Components {
    /// The HTTP API's routes.
    pub api: bool,
    /// The MCP endpoint, `/mcp`, and its protected resource metadata
    /// (ADR-0019).
    pub mcp: bool,
    /// The queue worker: one polling loop for each Scope of
    /// `server.worker.scopes`.
    pub worker: bool,
}

impl Components {
    /// The HTTP API, MCP and the worker.
    pub fn all() -> Components {
        Components {
            api: true,
            mcp: true,
            worker: true,
        }
    }
}

/// Why [`serve`] ended in an error.
#[derive(Debug, thiserror::Error)]
pub enum ServeError {
    /// The listener failed.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// A worker loop panicked. The server drained as on SIGTERM and then
    /// stopped, so the orchestrator restarts it (ADR-0030).
    ///
    /// The error reaches the log, so its text names no Scope, which can name
    /// a person (ADR-0051), and carries no message from the panic, which can
    /// hold a stored value.
    #[error("a worker loop panicked")]
    WorkerPanicked {
        /// The Scope that loop worked, for the caller of [`serve`]. It is
        /// not part of the error's text.
        scope: Scope,
    },
}

/// Serves `app` on `listener` until `shutdown` resolves, or until a worker
/// loop panics. Then it takes no new connection and the worker claims no new
/// stage. It waits for the requests in flight and the stage the worker is
/// running for the grace period ([`App::with_shutdown_grace`]), and returns.
/// A request or a stage still running then is dropped: the stage record stays
/// running until its lease runs out, and another worker claims it again
/// (ADR-0011).
///
/// A worker loop that ends with a panic is logged at `error`, with neither
/// its Scope nor the panic's message, and starts the same drain. Once the
/// drain ends, or its grace period has, `serve` returns [`ServeError::WorkerPanicked`]
/// where a signal makes it return `Ok`, so the process can exit non-zero and
/// its orchestrator restart it (ADR-0030). Readiness does not change.
///
/// The listener stays open with every component off, so a worker-only
/// replica still answers its health probes. Dropping the returned future
/// stops the worker too: its loops run inside it.
pub async fn serve(
    listener: TcpListener,
    app: Arc<App>,
    components: Components,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> Result<(), ServeError> {
    let grace = app.grace;
    let (drain_began, drain_started) = tokio::sync::oneshot::channel::<()>();
    // The first worker loop to panic, kept outside the drain so that the
    // grace period, which drops the drain, still reports it.
    let first_panic = Arc::new(Mutex::new(None));
    let drained = drain(
        listener,
        app,
        components,
        shutdown,
        drain_began,
        first_panic.clone(),
    );
    let grace_ended = async move {
        match drain_started.await {
            Ok(()) => tokio::time::sleep(grace).await,
            // The server ended without a drain: nothing to time.
            Err(_) => std::future::pending().await,
        }
    };
    let served = tokio::select! {
        served = drained => served,
        () = grace_ended => {
            // Dropping the drain closes the connections still open and
            // aborts the worker's loops mid-stage.
            tracing::warn!("the grace period ended; abandoning the requests and the stage still running");
            Ok(())
        }
    };
    served?;
    match first_panic.lock().unwrap_or_else(|p| p.into_inner()).take() {
        Some(panic) => Err(panic),
        None => Ok(()),
    }
}

/// Serves until `shutdown` resolves or a worker loop panics, then waits, with
/// no time limit, for the requests in flight and the worker's running stage.
/// It sends on `drain_began` when the drain begins, for whatever reason, and
/// keeps the first panic of a loop in `first_panic`.
async fn drain(
    listener: TcpListener,
    app: Arc<App>,
    components: Components,
    shutdown: impl Future<Output = ()> + Send + 'static,
    drain_began: tokio::sync::oneshot::Sender<()>,
    first_panic: Arc<Mutex<Option<ServeError>>>,
) -> Result<(), ServeError> {
    let grace = app.grace;
    let stop = Stop::new();
    let mut workers = Workers {
        loops: JoinSet::new(),
        scopes: HashMap::new(),
        first_panic,
    };
    if components.worker {
        if app.worker.scopes.is_empty() {
            tracing::warn!(
                "the worker is on, but server.worker.scopes names no Scope, so it claims nothing"
            );
        }
        let tenant = app.worker.tenant.map(TenantId);
        for scope in app.worker.scopes.clone() {
            let scope = Scope::new(scope);
            let (app, stop, worked) = (app.clone(), stop.clone(), scope.clone());
            let handle = workers.loops.spawn(async move {
                let caller = app.store.as_worker(tenant, worked, None);
                app.pipeline
                    .work(&caller, tenant, &WorkerSettings::default(), &stop)
                    .await
            });
            workers.scopes.insert(handle.id(), scope);
        }
    }
    let mut routes = router(app.clone(), components);
    if components.mcp {
        routes = routes.merge(crate::mcp::router(
            app.clone(),
            listener.local_addr()?,
            components.worker,
        ));
    }
    // The cap counts the API routes and MCP, and the probes, merged in after
    // it, answer whatever the cap holds. The panic layer covers them all.
    let routes = limit_in_flight(routes, &app).merge(crate::health::router(app));
    let routes = catch_panics(routes);
    let draining = stop.clone();
    let served = serve_connections(listener, routes, async {
        tokio::select! {
            () = shutdown => {}
            () = workers.until_one_panics() => {}
        }
        tracing::info!("shutting down: draining for at most {grace:?}");
        let _ = drain_began.send(());
        draining.stop();
    })
    .await;
    stop.stop();
    // The loops finish their running stage. One that panics now is logged
    // like the first, and the first is the one `serve` returns.
    workers.finished().await;
    served.map_err(ServeError::from)
}

/// The worker loops, and the Scope each one works.
struct Workers {
    loops: JoinSet<WorkerReport>,
    scopes: HashMap<tokio::task::Id, Scope>,
    /// The first loop to panic, which [`serve`] returns.
    first_panic: Arc<Mutex<Option<ServeError>>>,
}

impl Workers {
    /// Records a loop that ended. One that panicked is logged at `error`, and
    /// its Scope kept if it is the first. Neither the Scope, which can name a
    /// person, nor the panic's message, which can hold a stored value, is
    /// logged. It returns whether the loop panicked.
    fn record(&self, ended: Result<(tokio::task::Id, WorkerReport), JoinError>) -> bool {
        let Err(error) = ended else { return false };
        if !error.is_panic() {
            // A loop is cancelled only when its JoinSet is dropped, and that
            // ends the whole drain, so this is not news.
            return false;
        }
        // Every loop's Scope is stored when it is spawned.
        let scope = self.scopes[&error.id()].clone();
        tracing::error!("a worker loop panicked");
        self.first_panic
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get_or_insert(ServeError::WorkerPanicked { scope });
        true
    }

    /// Resolves when a loop panics. A loop that ends without one is no news,
    /// and with no loop left it never resolves.
    async fn until_one_panics(&mut self) {
        while let Some(ended) = self.loops.join_next_with_id().await {
            if self.record(ended) {
                return;
            }
        }
        std::future::pending::<()>().await;
    }

    /// Waits for every loop to end.
    async fn finished(&mut self) {
        while let Some(ended) = self.loops.join_next_with_id().await {
            self.record(ended);
        }
    }
}

/// The kind of the IO failure that is `error` or one of its sources.
fn io_kind(error: &(dyn std::error::Error + 'static)) -> Option<ErrorKind> {
    std::iter::successors(Some(error), |e| e.source())
        .find_map(|e| e.downcast_ref::<std::io::Error>())
        .map(std::io::Error::kind)
}

/// How long a client has to send a complete request header before the
/// listener closes its connection. It is hyper's default, set here so it
/// does not change with hyper, and it is not configurable (ADR-0030).
const HEADER_READ_TIMEOUT: Duration = Duration::from_secs(30);

/// Serves `routes` on `listener` over HTTP/1 until `shutdown` resolves, then
/// takes no new connection and waits for the requests in flight.
///
/// This is `axum::serve` with a timer. `axum::serve` gives hyper none, so its
/// header read timeout never fires and a client that sends nothing holds its
/// connection for as long as it likes.
async fn serve_connections(
    listener: TcpListener,
    routes: Router,
    shutdown: impl Future<Output = ()>,
) -> std::io::Result<()> {
    let graceful = GracefulShutdown::new();
    let mut shutdown = std::pin::pin!(shutdown);
    loop {
        let stream = tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => stream,
                Err(error) => {
                    // A client that went away before accept is not the
                    // server's trouble, so the loop goes on at once. Any
                    // other error, such as a full descriptor table, gets a
                    // pause so a table that stays full does not spin the
                    // loop, and the pause gives way to the shutdown.
                    if !matches!(
                        error.kind(),
                        ErrorKind::ConnectionRefused
                            | ErrorKind::ConnectionAborted
                            | ErrorKind::ConnectionReset
                    ) {
                        tracing::warn!(
                            error_kind = ?error.kind(),
                            "the listener could not accept a connection"
                        );
                        tokio::select! {
                            () = tokio::time::sleep(Duration::from_secs(1)) => {}
                            () = &mut shutdown => break,
                        }
                    }
                    continue;
                }
            },
            () = &mut shutdown => break,
        };
        let service = TowerToHyperService::new(routes.clone());
        let connection = http1::Builder::new()
            .timer(TokioTimer::new())
            .header_read_timeout(HEADER_READ_TIMEOUT)
            .serve_connection(TokioIo::new(stream), service);
        let connection = graceful.watch(connection);
        tokio::spawn(async move {
            if let Err(error) = connection.await {
                // The kind of an IO failure and never the error's text
                // (ADR-0051). A failure that is not IO, such as a request
                // that is not HTTP, has none.
                let error_kind = io_kind(&error).map(tracing::field::debug);
                tracing::debug!(error_kind, "a connection ended with an error");
            }
        });
    }
    drop(listener);
    graceful.shutdown().await;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Debug, thiserror::Error)]
    #[error("the connection failed")]
    struct Failed(#[source] Option<std::io::Error>);

    #[test]
    fn the_kind_of_an_io_failure_is_found_among_an_errors_sources() {
        let reset = std::io::Error::from(ErrorKind::ConnectionReset);
        assert_eq!(io_kind(&reset), Some(ErrorKind::ConnectionReset));
        let broken = Failed(Some(ErrorKind::BrokenPipe.into()));
        assert_eq!(io_kind(&broken), Some(ErrorKind::BrokenPipe));
        assert_eq!(io_kind(&Failed(None)), None);
    }

    /// Bytes of a log, written by a subscriber and read by the test.
    #[derive(Clone, Default)]
    struct Log(Arc<Mutex<Vec<u8>>>);

    impl std::io::Write for Log {
        fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
            self.0.lock().unwrap().extend_from_slice(bytes);
            Ok(bytes.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }

    /// The whole line, values among it: the allowlist's capture reads names
    /// only, so it cannot see a Scope in the message or under an allowed
    /// name.
    #[tokio::test]
    async fn the_log_of_a_worker_panic_holds_no_scope_and_no_panic_message() {
        let mut loops: JoinSet<WorkerReport> = JoinSet::new();
        let id = loops.spawn(async { panic!("the model panicked") }).id();
        let scope = Scope::new("user:jo");
        let workers = Workers {
            loops: JoinSet::new(),
            scopes: HashMap::from([(id, scope)]),
            first_panic: Arc::default(),
        };
        let ended = loops.join_next_with_id().await.unwrap();

        let log = Log::default();
        let writer = log.clone();
        let subscriber = tracing_subscriber::fmt()
            .with_writer(move || writer.clone())
            .with_ansi(false)
            .finish();
        let panicked = tracing::subscriber::with_default(subscriber, || workers.record(ended));

        assert!(panicked);
        let line = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
        assert!(line.contains("a worker loop panicked"), "{line}");
        assert!(!line.contains("user:jo"), "{line}");
        assert!(!line.contains("the model panicked"), "{line}");
    }
}
