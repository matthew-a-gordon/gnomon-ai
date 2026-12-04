//! What every request and the worker share: the Store, the Pipeline and the
//! verifier.

use std::sync::Arc;
use std::time::Duration;

use gnomon::api::ApiError;
use gnomon::auth::{Verified, Verifier};
use gnomon::config::{Config, ConfigError, McpConfig, ServerConfig, WorkerConfig};
use gnomon::pipeline::{Ontology, Pipeline};
use gnomon::{ConnectOptions, Store};

use crate::cap::CallCap;
use crate::health::{DatabaseState, Readiness};
use crate::limits::{Identity, RateLimiter, Unlimited, Verdict};

/// The server's state, built once at start.
pub struct App {
    pub(crate) store: Store,
    pub(crate) pipeline: Pipeline,
    pub(crate) verifier: Verifier,
    pub(crate) worker: WorkerConfig,
    pub(crate) mcp: McpConfig,
    /// How long the drain after SIGTERM lasts.
    pub(crate) grace: Duration,
    /// The largest request body the server reads.
    pub(crate) max_body_bytes: usize,
    limiter: Arc<dyn RateLimiter>,
}

/// Why the server did not start. It repeats no secret: a configuration
/// error repeats no value, and the connection string is never shown.
#[derive(Debug, thiserror::Error)]
pub enum StartError {
    #[error(transparent)]
    Config(#[from] ConfigError),
    #[error("no database: set {}", gnomon::config::DATABASE_URL_VARIABLE)]
    NoDatabase,
    #[error("the database settings are not valid: {0}")]
    Database(#[from] gnomon::Error),
    /// The database answered with a schema this build does not accept.
    #[error("the database's schema is not one this build accepts: {0}")]
    Schema(#[source] gnomon::Error),
    #[error("the server cannot listen on {address}: {source}")]
    Listen {
        address: std::net::SocketAddr,
        source: std::io::Error,
    },
}

impl App {
    /// A server's state from its parts, with a worker that claims nothing.
    pub fn new(store: Store, pipeline: Pipeline, verifier: Verifier) -> App {
        App {
            store,
            pipeline,
            verifier,
            worker: WorkerConfig::default(),
            mcp: McpConfig::default(),
            grace: Duration::from_secs(ServerConfig::DEFAULT_SHUTDOWN_GRACE_SECONDS),
            max_body_bytes: ServerConfig::DEFAULT_MAX_BODY_BYTES,
            limiter: Arc::new(Unlimited),
        }
    }

    /// Sets how long, after the shutdown signal, the server waits for
    /// requests in flight and the running stage before it abandons them.
    pub fn with_shutdown_grace(mut self, grace: Duration) -> App {
        self.grace = grace;
        self
    }

    /// Sets the largest request body the server reads, on the HTTP API and
    /// on MCP.
    pub fn with_max_body_bytes(mut self, bytes: usize) -> App {
        self.max_body_bytes = bytes;
        self
    }

    /// Whether the server can take traffic: the database answers with a
    /// schema version this build accepts, and every JWKS issuer has loaded
    /// its keys at least once. An issuer whose keys never loaded is asked
    /// for them again here, within its refresh cooldown.
    pub async fn readiness(&self) -> Readiness {
        if !self.verifier.is_loaded() {
            self.verifier.warm().await;
        }
        let database = match tokio::time::timeout(READY_CHECK_TIMEOUT, self.store.check()).await {
            Ok(Ok(())) => DatabaseState::Ok,
            Ok(Err(gnomon::Error::SchemaVersion { .. })) => DatabaseState::SchemaVersion,
            Ok(Err(gnomon::Error::InvalidEmbeddingDimension(_))) => DatabaseState::SchemaVersion,
            Ok(Err(_)) | Err(_) => DatabaseState::Unavailable,
        };
        Readiness {
            database,
            keys_loaded: self.verifier.is_loaded(),
        }
    }

    /// Checks the database at start. It fails only when the database
    /// answers with a schema this build does not accept (#49, story 50). A
    /// database that does not answer is logged and left to readiness, so a
    /// server can start before its database.
    pub async fn check_schema(&self) -> Result<(), gnomon::Error> {
        match tokio::time::timeout(READY_CHECK_TIMEOUT, self.store.check()).await {
            Ok(Err(e @ gnomon::Error::SchemaVersion { .. }))
            | Ok(Err(e @ gnomon::Error::InvalidEmbeddingDimension(_))) => Err(e),
            Ok(Err(e)) => {
                tracing::warn!(
                    code = gnomon::api::ApiError::Store(e).code().as_str(),
                    "the database did not answer at start; /readyz reports not ready until it does"
                );
                Ok(())
            }
            Err(_) => {
                tracing::warn!(
                    "the database did not answer within {READY_CHECK_TIMEOUT:?} at start; \
                     /readyz reports not ready until it does"
                );
                Ok(())
            }
            Ok(Ok(())) => Ok(()),
        }
    }

    /// Sets what the worker claims when it runs.
    pub fn with_worker(mut self, worker: WorkerConfig) -> App {
        self.worker = worker;
        self
    }

    /// Sets the MCP endpoint's resource URL, Origins and hosts.
    pub fn with_mcp(mut self, mcp: McpConfig) -> App {
        self.mcp = mcp;
        self
    }

    /// Sets the rate limiter. The default allows every call.
    pub fn with_limiter(mut self, limiter: impl RateLimiter + 'static) -> App {
        self.limiter = Arc::new(limiter);
        self
    }

    /// Asks the rate limiter whether `verified` may run `operation` now. HTTP
    /// and MCP both call this after verification and before the handler
    /// reads the request (ADR-0017).
    pub(crate) async fn admit(&self, verified: &Verified, operation: &str) -> Result<(), ApiError> {
        match self.limiter.check(&Identity::of(verified), operation).await {
            Verdict::Allow => Ok(()),
            Verdict::Deny { retry_after } => Err(ApiError::RateLimited { retry_after }),
        }
    }

    /// The verifier of every request's token.
    pub fn verifier(&self) -> &Verifier {
        &self.verifier
    }

    /// The state `config` describes, on the database at `database_url`.
    /// `env` returns the value of the variable it is given: a model's key or
    /// an issuer's shared secret. It opens no connection.
    pub async fn from_config(
        config: &Config,
        database_url: &str,
        env: impl Fn(&str) -> Option<String> + Copy,
    ) -> Result<App, StartError> {
        let options = ConnectOptions::default().tls(config.server.database_tls.tls());
        let store = Store::connect(database_url, &options).await?;
        let verifier = Verifier::with_env(&config.issuers, env)?;
        let server = &config.server;
        Ok(App::new(store, pipeline(config, env)?, verifier)
            .with_worker(server.worker.clone())
            .with_mcp(config.mcp.clone())
            .with_shutdown_grace(Duration::from_secs(server.shutdown_grace_seconds))
            .with_max_body_bytes(server.max_body_bytes.get()))
    }
}

/// How long a readiness probe, or the check at start, waits for the
/// database.
const READY_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// The Pipeline `config` describes: its models, and the embedder and
/// reranker when they are configured. Every call to one of them shares one
/// cap of `server.max_model_calls` (#49, story 47).
fn pipeline(
    config: &Config,
    env: impl Fn(&str) -> Option<String> + Copy,
) -> Result<Pipeline, ConfigError> {
    let cap = CallCap::new(config.server.max_model_calls.get());
    let models = gnomon::model::Models::from_config(&config.models, env)?
        .map_clients(|client| cap.model(client));
    let mut pipeline = Pipeline::new(models, Ontology::default()).with_config(&config.pipeline);
    if let Some(embedder) = &config.models.embedder {
        pipeline = pipeline.with_embedder(cap.embedder(gnomon::embed::embedder(embedder, env)?));
    }
    if let Some(reranker) = &config.models.reranker {
        pipeline = pipeline.with_reranker(cap.reranker(gnomon::rerank::reranker(reranker, env)?));
    }
    Ok(pipeline)
}
