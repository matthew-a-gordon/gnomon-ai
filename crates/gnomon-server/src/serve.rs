//! Running the server: the listener, the worker and the shutdown.

use std::future::Future;
use std::io::ErrorKind;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use gnomon::pipeline::{Stop, WorkerSettings};
use gnomon::{Scope, TenantId};
use hyper::server::conn::http1;
use hyper_util::rt::{TokioIo, TokioTimer};
use hyper_util::server::graceful::GracefulShutdown;
use hyper_util::service::TowerToHyperService;
use tokio::net::TcpListener;
use tokio::task::JoinSet;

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

/// Serves `app` on `listener` until `shutdown` resolves. Then it takes no
/// new connection and the worker claims no new stage. It waits for the
/// requests in flight and the stage the worker is running for the grace
/// period ([`App::with_shutdown_grace`]), and returns. A request or a stage
/// still running then is dropped: the stage record stays running until its
/// lease runs out, and another worker claims it again (ADR-0011).
///
/// The listener stays open with every component off, so a worker-only
/// replica still answers its health probes. Dropping the returned future
/// stops the worker too: its loops run inside it.
pub async fn serve(
    listener: TcpListener,
    app: Arc<App>,
    components: Components,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let grace = app.grace;
    let (signalled, drain_started) = tokio::sync::oneshot::channel::<()>();
    let shutdown = async move {
        shutdown.await;
        tracing::info!("shutting down: draining for at most {grace:?}");
        let _ = signalled.send(());
    };
    let drained = drain(listener, app, components, shutdown);
    let grace_ended = async move {
        match drain_started.await {
            Ok(()) => tokio::time::sleep(grace).await,
            // The server ended without a signal: nothing to time.
            Err(_) => std::future::pending().await,
        }
    };
    tokio::select! {
        served = drained => served,
        () = grace_ended => {
            // Dropping the drain closes the connections still open and
            // aborts the worker's loops mid-stage.
            tracing::warn!("the grace period ended; abandoning the requests and the stage still running");
            Ok(())
        }
    }
}

/// Serves until `shutdown` resolves, then waits, with no time limit, for the
/// requests in flight and the worker's running stage.
async fn drain(
    listener: TcpListener,
    app: Arc<App>,
    components: Components,
    shutdown: impl Future<Output = ()> + Send + 'static,
) -> std::io::Result<()> {
    let stop = Stop::new();
    let mut workers = JoinSet::new();
    if components.worker {
        if app.worker.scopes.is_empty() {
            tracing::warn!(
                "the worker is on, but server.worker.scopes names no Scope, so it claims nothing"
            );
        }
        let tenant = app.worker.tenant.map(TenantId);
        for scope in app.worker.scopes.clone() {
            let (app, stop) = (app.clone(), stop.clone());
            workers.spawn(async move {
                let caller = app.store.as_worker(tenant, Scope::new(scope), None);
                app.pipeline
                    .work(&caller, tenant, &WorkerSettings::default(), &stop)
                    .await
            });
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
    let served = serve_connections(listener, routes, async move {
        shutdown.await;
        draining.stop();
    })
    .await;
    stop.stop();
    while workers.join_next().await.is_some() {}
    served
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
                        tracing::warn!(%error, "the listener could not accept a connection");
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
                tracing::debug!(%error, "a connection ended with an error");
            }
        });
    }
    drop(listener);
    graceful.shutdown().await;
    Ok(())
}
