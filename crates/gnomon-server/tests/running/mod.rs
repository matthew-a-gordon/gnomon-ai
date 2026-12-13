//! A server running in the test process, on a port of its own, with a model
//! that follows the conformance script and the test issuer's keys.
#![allow(dead_code)] // Each test binary uses a different part.
#![allow(clippy::unwrap_used)]

use std::sync::Arc;

use gnomon::auth::{IssuerConfig, Verifier};
use gnomon::config::{McpConfig, WorkerConfig};
use gnomon::embed::Embedder;
use gnomon::model::{ModelClient, ModelFuture, ModelReply, ModelRequest, Models};
use gnomon::pipeline::{Ontology, Pipeline};
use gnomon::{ConnectOptions, Store, Tls};
use gnomon_conformance::script::scripted_reply;
use gnomon_server::{App, Components, RateLimiter, ServeError};
use serde_json::Value;

use crate::issuer::TestIssuer;

/// The conformance suite's scripted model, as the Rust runner's: a name in
/// square brackets is a Node, and content without one writes nothing.
pub struct Scripted;

impl ModelClient for Scripted {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        let reply = scripted_reply(&request.schema, &request.messages[0].text);
        let reply = ModelReply::new(reply.to_string());
        Box::pin(async move { Ok(reply) })
    }
}

/// A running server and the issuer whose tokens it accepts.
pub struct Running {
    pub base: String,
    pub issuer: TestIssuer,
    pub http: reqwest::Client,
    server: tokio::task::JoinHandle<Result<(), ServeError>>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.server.abort();
    }
}

/// What a response said: its status, its `content-type` and its body.
pub struct Reply {
    pub status: u16,
    pub content_type: String,
    pub www_authenticate: Option<String>,
    pub retry_after: Option<String>,
    pub body: Value,
}

impl Running {
    /// A server on the database at `url`, with `components` on and a worker
    /// that claims nothing.
    pub async fn start(url: &str, components: Components) -> Running {
        Running::start_with(url, components, WorkerConfig::default()).await
    }

    /// A server whose worker, when it is on, claims what `worker` says.
    pub async fn start_with(url: &str, components: Components, worker: WorkerConfig) -> Running {
        Running::launch(url, components, worker, McpConfig::default(), None).await
    }

    /// A server with every component on that asks `limiter` before each call.
    pub async fn start_with_limiter(url: &str, limiter: Arc<dyn RateLimiter>) -> Running {
        let (worker, mcp) = (WorkerConfig::default(), McpConfig::default());
        Running::launch(url, Components::all(), worker, mcp, Some(limiter)).await
    }

    /// A server with every component on and these MCP settings.
    pub async fn start_with_mcp(url: &str, mcp: McpConfig) -> Running {
        Running::launch(url, Components::all(), WorkerConfig::default(), mcp, None).await
    }

    /// A server with `components` on, whose worker settings are `worker`
    /// and whose MCP settings are `mcp`.
    pub async fn start_configured(
        url: &str,
        components: Components,
        worker: WorkerConfig,
        mcp: McpConfig,
    ) -> Running {
        Running::launch(url, components, worker, mcp, None).await
    }

    async fn launch(
        url: &str,
        components: Components,
        worker: WorkerConfig,
        mcp: McpConfig,
        limiter: Option<Arc<dyn RateLimiter>>,
    ) -> Running {
        let configure = move |app: App| {
            let app = app.with_worker(worker).with_mcp(mcp);
            match limiter {
                Some(limiter) => app.with_limiter(limiter),
                None => app,
            }
        };
        let pending = std::future::pending();
        Running::start_custom(url, components, Arc::new(Scripted), configure, pending).await
    }

    /// A server whose two model roles are `model`, whose App `configure`
    /// finishes, and which shuts down when `shutdown` resolves.
    pub async fn start_custom(
        url: &str,
        components: Components,
        model: Arc<dyn ModelClient>,
        configure: impl FnOnce(App) -> App,
        shutdown: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> Running {
        Running::start_with_embedder(url, components, model, None, configure, shutdown).await
    }

    /// As [`start_custom`](Running::start_custom), with `embedder` as the
    /// Pipeline's embedder when there is one.
    pub async fn start_with_embedder(
        url: &str,
        components: Components,
        model: Arc<dyn ModelClient>,
        embedder: Option<Arc<dyn Embedder>>,
        configure: impl FnOnce(App) -> App,
        shutdown: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> Running {
        let pool = ConnectOptions::default();
        Running::start_pooled(url, components, model, embedder, pool, configure, shutdown).await
    }

    /// A server with every component on whose Store keeps one connection and
    /// waits `wait` for it, so a call that queues behind others fails.
    pub async fn start_with_one_connection(url: &str, wait: std::time::Duration) -> Running {
        let pool = ConnectOptions::default()
            .max_connections(1)
            .wait_timeout(wait);
        let model = Arc::new(Scripted);
        let shutdown = std::future::pending();
        let all = Components::all();
        Running::start_pooled(url, all, model, None, pool, |app| app, shutdown).await
    }

    /// As [`start_with_embedder`](Running::start_with_embedder), with the
    /// Store's pool as `pool` says.
    async fn start_pooled(
        url: &str,
        components: Components,
        model: Arc<dyn ModelClient>,
        embedder: Option<Arc<dyn Embedder>>,
        pool: ConnectOptions,
        configure: impl FnOnce(App) -> App,
        shutdown: impl std::future::Future<Output = ()> + Send + 'static,
    ) -> Running {
        let issuer = TestIssuer::start().await;
        // The user issuer and the worker issuer.
        let issuers: Vec<IssuerConfig> = serde_json::from_value(issuer.entries()).unwrap();
        let verifier = Verifier::with_env(&issuers, |_| None).unwrap();
        let store = Store::connect(url, &pool.tls(Tls::plaintext()))
            .await
            .unwrap();
        let models = Models::new(model.clone(), model);
        let pipeline = Pipeline::new(models, Ontology::default());
        let pipeline = match embedder {
            Some(embedder) => pipeline.with_embedder(embedder),
            None => pipeline,
        };
        let app = Arc::new(configure(App::new(store, pipeline, verifier)));
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server =
            tokio::spawn(
                async move { gnomon_server::serve(listener, app, components, shutdown).await },
            );
        Running {
            base,
            issuer,
            http: reqwest::Client::new(),
            server,
        }
    }

    /// Whether `serve` returned within `limit`.
    pub async fn stops_within(&mut self, limit: std::time::Duration) -> bool {
        self.result_within(limit).await.is_some()
    }

    /// What `serve` returned, if it returned within `limit`.
    pub async fn result_within(
        &mut self,
        limit: std::time::Duration,
    ) -> Option<Result<(), ServeError>> {
        let joined = tokio::time::timeout(limit, &mut self.server).await.ok()?;
        Some(joined.expect("serve did not panic"))
    }

    /// `GET <path>`: its status and body.
    pub async fn get(&self, path: &str) -> Reply {
        let response = self
            .http
            .get(format!("{}{path}", self.base))
            .send()
            .await
            .unwrap();
        Reply::of(response).await
    }

    /// A server whose Store points at nothing, for calls that never reach the
    /// database.
    pub async fn without_database() -> Running {
        Running::start("postgres://nobody@127.0.0.1:1/none", Components::all()).await
    }

    /// `POST /v1/<operation>` with `body` and, when given, a bearer token.
    pub async fn post(&self, operation: &str, token: Option<&str>, body: &str) -> Reply {
        let mut request = self
            .http
            .post(format!("{}/v1/{operation}", self.base))
            .header("content-type", "application/json")
            .body(body.to_owned());
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        Reply::of(request.send().await.unwrap()).await
    }
}

impl Reply {
    async fn of(response: reqwest::Response) -> Reply {
        let status = response.status().as_u16();
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .map(|v| v.to_str().unwrap().to_owned())
        };
        let content_type = header("content-type").unwrap_or_default();
        let www_authenticate = header("www-authenticate");
        let retry_after = header("retry-after");
        let text = response.text().await.unwrap();
        let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
        Reply {
            status,
            content_type,
            www_authenticate,
            retry_after,
            body,
        }
    }
}

impl Running {
    /// The URL of the MCP endpoint.
    pub fn mcp_url(&self) -> String {
        format!("{}/mcp", self.base)
    }

    /// A user token for `tenant` with `scopes`, issued for the MCP server.
    pub fn mcp_token(&self, tenant: &str, scopes: &[&str]) -> String {
        let scopes: Vec<String> = scopes.iter().map(|s| s.to_string()).collect();
        self.issuer.mcp_token("valid", tenant, &scopes)
    }

    /// A worker token for `tenant` and `scope`, for the queue routes.
    pub fn worker_token(&self, tenant: &str, scope: &str) -> String {
        self.issuer.worker_token("worker", tenant, scope)
    }

    /// A user token for `tenant` with `scopes`.
    pub fn token(&self, tenant: &str, scopes: &[&str]) -> String {
        let scopes: Vec<String> = scopes.iter().map(|s| s.to_string()).collect();
        self.issuer.token("valid", tenant, &scopes)
    }
}
