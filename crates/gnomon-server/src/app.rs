//! What every request and the worker share: the Store, the Pipeline and the
//! verifier.

use std::sync::Arc;

use gnomon::Store;
use gnomon::api::ApiError;
use gnomon::auth::{Verified, Verifier};
use gnomon::config::{Config, ConfigError, McpConfig, WorkerConfig};
use gnomon::pipeline::{Ontology, Pipeline};

use crate::limits::{Identity, RateLimiter, Unlimited, Verdict};

/// The server's state, built once at start.
pub struct App {
    pub(crate) store: Store,
    pub(crate) pipeline: Pipeline,
    pub(crate) verifier: Verifier,
    pub(crate) worker: WorkerConfig,
    pub(crate) mcp: McpConfig,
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
    /// The startup check (`Store::check`) failed: the database could not be
    /// reached, or its schema is not the one this build expects.
    #[error("the startup check of the database failed: {0}")]
    Check(gnomon::Error),
    #[error("the server cannot listen on {address}: {source}")]
    Listen {
        address: std::net::SocketAddr,
        source: std::io::Error,
    },
    #[error("no token: set {}", gnomon::config::MCP_TOKEN_VARIABLE)]
    NoToken,
    /// `gnomon mcp` refused the token in the environment. The text names the
    /// reason and no part of the token.
    #[error("the token in {variable} is refused: {0}", variable = gnomon::config::MCP_TOKEN_VARIABLE)]
    Token(gnomon::auth::AuthError),
    #[error("MCP over standard input and output stopped: {0}")]
    Stdio(String),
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
            limiter: Arc::new(Unlimited),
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

    /// Connects and checks the database's schema version and embedding
    /// dimension (`Store::check`). `gnomon serve` calls it before it
    /// listens, so a database it cannot use stops it at start.
    pub async fn check(&self) -> Result<(), StartError> {
        self.store.check().await.map_err(StartError::Check)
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
        let options = config
            .pool
            .server_options()
            .tls(config.server.database_tls.tls());
        let store = Store::connect(database_url, &options).await?;
        let verifier = Verifier::with_env(&config.issuers, env)?;
        Ok(App::new(store, pipeline(config, env)?, verifier)
            .with_worker(config.server.worker.clone())
            .with_mcp(config.mcp.clone()))
    }
}

/// The Pipeline `config` describes: its models, and the embedder and
/// reranker when they are configured.
fn pipeline(
    config: &Config,
    env: impl Fn(&str) -> Option<String> + Copy,
) -> Result<Pipeline, ConfigError> {
    let models = gnomon::model::Models::from_config(&config.models, env)?;
    let mut pipeline = Pipeline::new(models, Ontology::default()).with_config(&config.pipeline);
    if let Some(embedder) = &config.models.embedder {
        pipeline = pipeline.with_embedder(gnomon::embed::embedder(embedder, env)?);
    }
    if let Some(reranker) = &config.models.reranker {
        pipeline = pipeline.with_reranker(gnomon::rerank::reranker(reranker, env)?);
    }
    Ok(pipeline)
}
