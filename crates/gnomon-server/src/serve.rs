//! Running the server: the listener, the worker and the shutdown.

use std::future::Future;
use std::sync::Arc;

use gnomon::pipeline::{Stop, WorkerSettings};
use gnomon::{Scope, TenantId};
use tokio::net::TcpListener;
use tokio::task::JoinSet;

use crate::App;
use crate::http::router;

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
    let mut routes = router(app.clone(), components).merge(crate::health::router(app.clone()));
    if components.mcp {
        routes = routes.merge(crate::mcp::router(
            app,
            listener.local_addr()?,
            components.worker,
        ));
    }
    let draining = stop.clone();
    let served = axum::serve(listener, routes)
        .with_graceful_shutdown(async move {
            shutdown.await;
            draining.stop();
        })
        .await;
    stop.stop();
    while workers.join_next().await.is_some() {}
    served
}
