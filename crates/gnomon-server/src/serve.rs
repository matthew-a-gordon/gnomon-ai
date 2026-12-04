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
/// new connection, lets the worker finish the stage it is running, waits
/// for the requests in flight, and returns.
///
/// The listener stays open with every component off, so a worker-only
/// replica still answers on its port. Dropping the returned future stops
/// the worker too: its loops run inside it.
pub async fn serve(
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
