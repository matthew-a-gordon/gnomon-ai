//! What every request and the worker share: the Store, the Pipeline and the
//! verifier.

use std::future::Future;
use std::num::NonZeroUsize;
use std::panic::AssertUnwindSafe;
use std::sync::Arc;
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::{FromRequest, Request};
use axum::http::StatusCode;
use futures_util::FutureExt;
use gnomon::api::{self, ApiError, ErrorCode};
use gnomon::auth::{AuthError, Route, Verified, Verifier};
use gnomon::config::{Config, ConfigError, McpConfig, ServerConfig, WorkerConfig};
use gnomon::pipeline::{Callbacks, Pipeline, Roles};
use gnomon::{Caller, Store, TenantId};
use serde_json::Value;
use tokio::sync::Semaphore;

use crate::cap::CallCap;
use crate::health::{DatabaseState, Readiness, ReadyCache};
use crate::limits::{Identity, Permit, RateLimiter, TenantCalls, Unlimited, Verdict};
use crate::problem::Problem;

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
    /// How long a call of a [`DeadlineClass::Bounded`] Operation runs.
    request_deadline: Duration,
    limiter: Arc<dyn RateLimiter>,
    /// The last readiness result, kept for one second (ADR-0030).
    ready: ReadyCache,
    /// One permit for each request the server may run at once, over the API
    /// routes and MCP (ADR-0030).
    pub(crate) in_flight: Arc<Semaphore>,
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
            grace: Duration::from_secs(ServerConfig::DEFAULT_SHUTDOWN_GRACE_SECONDS),
            max_body_bytes: ServerConfig::DEFAULT_MAX_BODY_BYTES,
            request_deadline: Duration::from_secs(ServerConfig::DEFAULT_REQUEST_DEADLINE_SECONDS),
            limiter: Arc::new(Unlimited),
            ready: ReadyCache::default(),
            in_flight: Arc::new(Semaphore::new(ServerConfig::DEFAULT_MAX_REQUESTS_IN_FLIGHT)),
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

    /// Sets how many requests the server runs at once, over the HTTP API and
    /// MCP together. A request over it is refused with 503 at once. The
    /// probes do not count.
    pub fn with_max_requests_in_flight(mut self, requests: NonZeroUsize) -> App {
        self.in_flight = Arc::new(Semaphore::new(requests.get()));
        self
    }

    /// Sets how long a call of an Operation with no bound of its own runs
    /// before the gate ends it with `unavailable` (ADR-0030).
    pub fn with_request_deadline(mut self, deadline: Duration) -> App {
        self.request_deadline = deadline;
        self
    }

    /// Whether the server can take traffic: the database answers with a
    /// schema version this build accepts, and every JWKS issuer has loaded
    /// its keys at least once.
    ///
    /// The answer is the result of one check that ended no more than a second
    /// ago. A probe that arrives while a check runs waits for that check
    /// rather than start another or take the one before it, so a flood of
    /// probes holds at most one pool connection (ADR-0030).
    pub async fn readiness(&self) -> Readiness {
        self.ready.get(|| self.ready_check()).await
    }

    /// One readiness check. An issuer whose keys never loaded is asked for
    /// them again here, within its refresh cooldown, beside the database
    /// check, so the warm-up of a probe flood is this one too. Both end
    /// within [`READY_CHECK_TIMEOUT`], and a JWKS host that hangs never shows
    /// as a database that does.
    async fn ready_check(&self) -> Readiness {
        let warm = async {
            if !self.verifier.is_loaded() {
                let _ = tokio::time::timeout(READY_CHECK_TIMEOUT, self.verifier.warm()).await;
            }
        };
        // The check `gnomon serve` runs at start.
        let database = async {
            match tokio::time::timeout(READY_CHECK_TIMEOUT, self.check()).await {
                Ok(Ok(())) => DatabaseState::Ok,
                Ok(Err(StartError::Check(
                    gnomon::Error::SchemaVersion { .. }
                    | gnomon::Error::InvalidEmbeddingDimension(_),
                ))) => DatabaseState::SchemaVersion,
                Ok(Err(_)) | Err(_) => DatabaseState::Unavailable,
            }
        };
        let ((), database) = tokio::join!(warm, database);
        Readiness {
            database,
            keys_loaded: self.verifier.is_loaded(),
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

    /// The gate every call passes, the same for the HTTP API, each MCP tool
    /// and `gnomon mcp` over standard input and output (ADR-0030). In this
    /// order, it verifies `token` for `route`, asks the rate limiter, reads
    /// `body` as JSON, checks a Tenant the body names against the token or
    /// fills a left-out one with the token's (ADR-0005), builds the caller
    /// and runs `handler` as that caller. A queue route runs as the worker
    /// its token describes, and every other route as the user (ADR-0018).
    ///
    /// A call whose token is missing or refused never has its body read, and
    /// neither does one the rate limiter refuses.
    ///
    /// A call of an Operation in [`DeadlineClass::Bounded`] ends after the
    /// request deadline (`server.request_deadline_seconds`) with
    /// `unavailable`, wherever it is in the steps above. Dropping what it was
    /// running closes the connection of a Store call that was in a
    /// transaction, so what the call had not committed rolls back (the
    /// Store's cancellation tests, `tests/pool.rs`). A COMMIT already sent
    /// when the deadline falls may still land, as it may when a connection is
    /// lost during commit (`UnavailableReason::LostDuringCommit`).
    pub(crate) async fn invoke<H: Handler>(
        &self,
        route: Route,
        token: Token<'_>,
        handler: &H,
        body: Body,
    ) -> Result<H::Output, Problem> {
        let call = self.pass(route, token, handler, body);
        match handler.deadline() {
            DeadlineClass::Bounded => match tokio::time::timeout(self.request_deadline, call).await
            {
                Ok(done) => done,
                Err(_) => {
                    tracing::warn!(
                        operation = handler.name(),
                        deadline = ?self.request_deadline,
                        "a call ended at the request deadline"
                    );
                    Err(deadline_passed(self.request_deadline))
                }
            },
            DeadlineClass::ExemptOwnDeadline | DeadlineClass::ExemptForNow => call.await,
        }
    }

    /// The steps of the gate, with no deadline of the request's.
    async fn pass<H: Handler>(
        &self,
        route: Route,
        token: Token<'_>,
        handler: &H,
        body: Body,
    ) -> Result<H::Output, Problem> {
        let operation = handler.name();
        let verified = match token {
            Token::Verified(verified) => verified,
            Token::Bearer(token) => self.authenticate(route, token, Some(operation)).await?,
        };
        // Held until the call returns, however it ends.
        let _permit = self.admit(&verified, operation).await?;
        let mut body = self.read_body(body).await?;
        // A `tenant` that is not a UUID string names no Tenant here, and the
        // handler's reading of the body refuses it next.
        let named = body
            .get("tenant")
            .and_then(Value::as_str)
            .and_then(|t| t.parse().ok())
            .map(TenantId);
        let tenant = verified
            .call_tenant(named)
            .map_err(|error| refusal(error, route, Some(operation)))?;
        api::fill_tenant(&mut body, tenant);
        let caller = match route {
            Route::Queue => self.store.as_worker_with_claims(verified.into_claims()),
            Route::Api | Route::Mcp => self.store.as_user(verified.into_claims()),
            // `Route` is non-exhaustive. No operation names a route the
            // server does not know, since the OpenAPI document's test builds
            // a path for each one. A call on such a route is refused, and
            // logged, as a token not for its route is.
            _ => return Err(refusal(AuthError::NotForRoute, route, Some(operation))),
        };
        // A panic in the call ends this call and no other. MCP runs a tool
        // in a task of rmcp's own, where no layer of the router sees a
        // panic and the request would never be answered.
        match AssertUnwindSafe(handler.run(self, &caller, body))
            .catch_unwind()
            .await
        {
            Ok(result) => result.map_err(Problem::from),
            Err(_panic) => Err(Problem::from_panic()),
        }
    }

    /// Verifies `token` for `route`: the gate's first step, and the check
    /// MCP's guard makes before rmcp reads a request. A missing token gets
    /// [`Problem::no_bearer_token`] and every token whose code is
    /// `unauthenticated` gets [`Problem::token_refused`], so the response
    /// never names the check that failed. Each refusal is logged at `info`
    /// with its reason, `route` and `operation` (ADR-0030). `operation` is
    /// `None` at MCP's guard, which refuses before the request, and so the
    /// Operation it names, is read.
    pub(crate) async fn authenticate(
        &self,
        route: Route,
        token: Option<&str>,
        operation: Option<&str>,
    ) -> Result<Verified, Problem> {
        let Some(token) = token else {
            tracing::info!(reason = %"NoBearerToken", ?route, operation, "a call was refused");
            return Err(Problem::no_bearer_token());
        };
        self.verifier
            .verify(token, route)
            .await
            .map_err(|error| refusal(error, route, operation))
    }

    /// Asks the rate limiter whether `verified` may run `operation` now:
    /// after verification and before the body is read (ADR-0017).
    async fn admit(&self, verified: &Verified, operation: &str) -> Result<Permit, ApiError> {
        match self.limiter.check(&Identity::of(verified), operation).await {
            Verdict::Allow(permit) => Ok(permit),
            Verdict::Deny { retry_after } => Err(ApiError::RateLimited { retry_after }),
        }
    }

    /// The body as JSON. An HTTP body is read here, at most
    /// `server.max_body_bytes` of it: the limit is the one `DefaultBodyLimit`
    /// on the router puts on the request, so a request that did not pass the
    /// router would get axum's default limit instead.
    async fn read_body(&self, body: Body) -> Result<Value, Problem> {
        let bytes = match body {
            Body::Json(value) => return Ok(value),
            Body::Unread(request) => match Bytes::from_request(*request, &()).await {
                Ok(bytes) => bytes,
                Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                    return Err(Problem::too_large(self.max_body_bytes));
                }
                Err(_) => {
                    let error = ApiError::InvalidRequest("the body could not be read".into());
                    return Err(Problem::from(error));
                }
            },
        };
        serde_json::from_slice(&bytes).map_err(|e| {
            Problem::from(ApiError::InvalidRequest(format!(
                "the body is not JSON: {e}"
            )))
        })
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
        let server = &config.server;
        let app = App::new(store, pipeline(config, env)?, verifier);
        let app = match config.limits.tenant_calls {
            Some(cap) => app.with_limiter(TenantCalls::new(cap)),
            None => app,
        };
        Ok(app
            .with_worker(server.worker.clone())
            .with_mcp(config.mcp.clone())
            .with_shutdown_grace(Duration::from_secs(server.shutdown_grace_seconds))
            .with_max_body_bytes(server.max_body_bytes.get())
            .with_max_requests_in_flight(server.max_requests_in_flight)
            .with_request_deadline(Duration::from_secs(server.request_deadline_seconds.get())))
    }
}

/// The token a call presents to the gate ([`App::invoke`]).
pub(crate) enum Token<'a> {
    /// A bearer token the gate verifies for the route, or `None` when the
    /// request carries none.
    Bearer(Option<&'a str>),
    /// A token MCP's guard verified for [`Route::Mcp`] before rmcp read the
    /// request, so the token itself never reaches a tool.
    Verified(Verified),
}

/// A call's body, which the gate reads only after it has verified and
/// admitted the caller.
pub(crate) enum Body {
    /// An HTTP request whose body is not read yet.
    Unread(Box<Request>),
    /// An MCP tool's arguments, which rmcp read once MCP's guard had
    /// verified the token.
    Json(Value),
}

/// How the server bounds an Operation in time (ADR-0030). Each entry of
/// [`OPERATIONS`](crate::OPERATIONS) names one, and the type has no default,
/// so an Operation cannot be added without a decision.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeadlineClass {
    /// The Operation has no bound of its own, so the call ends after
    /// `server.request_deadline_seconds` and answers `unavailable`.
    Bounded,
    /// The Operation carries its own deadline, as `maintain` and `run_queue`
    /// do, and a second clock would cut it short.
    ExemptOwnDeadline,
    /// The Operation has no bound yet, and a request deadline would roll
    /// back a long `add_episode` or Erasure every time. Bounding it in time
    /// is the work of the later spec on timeouts and resource bounds (#281).
    ExemptForNow,
}

/// The Operation the gate runs once it has a caller and a body, as one
/// Surface serves it: an entry of the HTTP API's table, or the MCP tool of
/// an Operation. [`App::invoke`] takes it as an argument, so an operation
/// registry can take the table's place here.
pub(crate) trait Handler: Sync {
    /// What a call returns when it succeeds.
    type Output;

    /// The operation's name, which the rate limiter is asked about.
    fn name(&self) -> &'static str;

    /// The Operation's deadline class. It has no default, so a new Handler
    /// states one.
    fn deadline(&self) -> DeadlineClass;

    /// Runs the call as `caller`, with a body whose Tenant the gate has
    /// checked or filled.
    fn run<'a>(
        &'a self,
        app: &'a App,
        caller: &'a Caller<'a>,
        body: Value,
    ) -> impl Future<Output = Result<Self::Output, ApiError>> + Send + 'a;
}

/// The answer to a call the gate refuses for `error`, logged at `info` with
/// the [`AuthError`] variant, `route` and `operation`, and never the token or
/// a claim from it. A refusal whose code is `unauthenticated` gets one fixed
/// detail. `tenant_mismatch` and `unavailable` keep theirs: the first names
/// the caller's own Tenant check, and the second is the server's trouble,
/// which the caller should retry rather than re-authenticate.
fn refusal(error: AuthError, route: Route, operation: Option<&str>) -> Problem {
    tracing::info!(reason = ?error, ?route, operation, "a call was refused");
    let error = ApiError::Auth(error);
    match error.code() {
        ErrorCode::Unauthenticated => Problem::token_refused(),
        _ => Problem::from(error),
    }
}

/// The answer to a call the request deadline ended: `unavailable`, which the
/// caller can retry. It names the deadline and no part of the request.
fn deadline_passed(deadline: Duration) -> Problem {
    Problem::new(
        ErrorCode::Unavailable,
        format!(
            "the call did not end within the server's request deadline of {deadline:?}; \
             what it had not committed was rolled back"
        ),
    )
}

/// How long one readiness check waits for the database, and for the keys.
const READY_CHECK_TIMEOUT: Duration = Duration::from_secs(5);

/// The Pipeline `config` describes: its models, and the embedder and
/// reranker when they are configured. Every call to one of them shares one
/// cap of `server.max_model_calls` (#49, story 47), of which one Tenant holds
/// at most `limits.tenant_model_calls` (#300).
fn pipeline(
    config: &Config,
    env: impl Fn(&str) -> Option<String> + Copy,
) -> Result<Pipeline, ConfigError> {
    let calls = config.server.max_model_calls;
    let cap = CallCap::new(calls.get(), config.limits.tenant_model_calls(calls).get());
    let roles = Roles::from_config(&config.models, Callbacks::default(), env)?;
    let capped = Roles {
        models: roles.models.map_clients(|client| cap.model(client)),
        embedder: roles.embedder.map(|embedder| cap.embedder(embedder)),
        reranker: roles.reranker.map(|reranker| cap.reranker(reranker)),
    };
    Ok(capped.pipeline(&config.pipeline))
}
