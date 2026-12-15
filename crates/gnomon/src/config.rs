//! The deployment configuration.
//!
//! A deployment has one [`Config`]. The server reads it from a TOML file with
//! [`Config::from_file`]. A binding passes a dict or an object, as JSON, to
//! [`Config::from_value`]. A key that [`Config`] does not have fails either,
//! so a misspelt one is found at start.
//!
//! ```toml
//! [models.main]
//! adapter = "openai"
//! base_url = "https://openrouter.ai/api/v1"
//! model = "vendor/model"
//! api_key_env = "OPENROUTER_API_KEY"
//!
//! [models.small]
//! adapter = "anthropic"
//! base_url = "https://api.anthropic.com"
//! model = "claude-haiku-5-5"
//! api_key_env = "ANTHROPIC_API_KEY"
//!
//! [models.calls]
//! sentence = "main"
//!
//! [models.reranker]
//! adapter = "cohere"
//! base_url = "https://openrouter.ai/api/v1"
//! model = "cohere/rerank-v3.5"
//! api_key_env = "OPENROUTER_API_KEY"
//! max_documents = 100
//! max_input_tokens = 4096
//!
//! [models.embedder]
//! adapter = "openai"
//! base_url = "https://openrouter.ai/api/v1"
//! model = "openai/text-embedding-3-small"
//! api_key_env = "OPENROUTER_API_KEY"
//! dimensions = 1536
//! max_batch = 256
//! max_input_tokens = 8192
//!
//! [[issuers]]
//! iss = "https://project.example/auth/v1"
//! jwks_url = "https://project.example/auth/v1/.well-known/jwks.json"
//! audiences = ["authenticated"]
//! mcp_audience = "https://gnomon.example/mcp"
//! algorithms = ["ES256"]
//!
//! [pool]
//! max = 4
//!
//! [server]
//! listen = "0.0.0.0:8080"
//!
//! [server.worker]
//! scopes = ["support"]
//! ```
//!
//! Each `[[issuers]]` entry is a source of tokens the server accepts. Its
//! keys are in [`IssuerConfig`](crate::auth::IssuerConfig), and
//! [`auth`](crate::auth) says how a token is checked.
//!
//! # The environment overlay
//!
//! An environment variable whose name starts with `GNOMON_` replaces the
//! value at the path its name gives. The rest of the name is the path in
//! capitals, with `__` between its keys: `GNOMON_MODELS__MAIN__MODEL` is
//! `models.main.model`. A variable that names no key fails, as a key in the
//! file does. Names that start with `GNOMON_TEST_` are the test suite's, and
//! the overlay leaves them alone. Give a variable that holds a model's key a
//! name that does not start with `GNOMON_`, or the overlay reads it as a
//! setting. The overlay also leaves [`DATABASE_URL_VARIABLE`] and
//! [`WORKER_SIGNING_KEY_VARIABLE`] and [`MCP_TOKEN_VARIABLE`] alone.
//!
//! A value that is JSON is read as JSON, such as `5`, `true` or
//! `{"sentence": "main"}`. Any other is a string. Put double quotes around a
//! string that would be read as something else: `"5"`.
//!
//! # Keys
//!
//! The configuration holds the name of the variable a key is in, and never
//! the key. No [`ConfigError`] repeats a value, because a value can be a key
//! put in the wrong place.

use std::collections::BTreeMap;
use std::fmt;
use std::num::NonZeroUsize;
use std::path::Path;
use std::time::Duration;

use serde::Deserialize;
use serde_json::{Map, Value};

use crate::auth::{IssuerConfig, validate_issuers};
use crate::model::{Call, ModelRole};

/// The prefix of a variable that the overlay reads.
const PREFIX: &str = "GNOMON_";

/// The prefix of the test suite's own variables.
const TEST_PREFIX: &str = "GNOMON_TEST_";

/// The variable that holds the database's connection string for the server
/// and the bindings. The string holds a password, so it is never a setting,
/// and the overlay leaves this variable alone.
pub const DATABASE_URL_VARIABLE: &str = "GNOMON_DATABASE_URL";

/// The variable that holds the caller's JWT for `gnomon mcp`, which serves
/// MCP over standard input and output (ADR-0019). The token is a
/// credential, so it is never a setting, and the overlay leaves this
/// variable alone.
pub const MCP_TOKEN_VARIABLE: &str = "GNOMON_MCP_TOKEN";

/// The variable that holds a worker issuer's private key, as PEM, for
/// `gnomon token mint-worker` (ADR-0018). The server never reads it, and the
/// overlay leaves it alone.
pub const WORKER_SIGNING_KEY_VARIABLE: &str = "GNOMON_WORKER_SIGNING_KEY";

/// The configuration of one deployment.
#[derive(Debug, Clone, Default, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: the deployment's configuration, which a consumer may build"
)]
pub struct Config {
    /// The chat models, the embedder and the reranker.
    pub models: ModelsConfig,
    /// The Pipeline's settings.
    pub pipeline: PipelineConfig,
    /// The issuers whose tokens the server accepts (ADR-0018). With none,
    /// the server accepts no token.
    pub issuers: Vec<IssuerConfig>,
    /// The connection pool of the server and the bindings (ADR-0016).
    pub pool: PoolConfig,
    /// The settings only `gnomon serve` reads. A binding ignores them.
    pub server: ServerConfig,
    /// The MCP endpoint of `gnomon serve` (ADR-0019). A binding ignores it.
    pub mcp: McpConfig,
    /// The rate limits of `gnomon serve` (ADR-0017). Reserved: it takes no
    /// key yet, so a file that sets one is refused until a limit exists.
    pub limits: LimitsConfig,
}

/// The most connections a binding keeps open when `pool.max` is not set
/// (ADR-0016), so that many concurrent function instances do not exhaust a
/// pooler. The server keeps [`DEFAULT_MAX_CONNECTIONS`](crate::DEFAULT_MAX_CONNECTIONS).
pub const BINDING_MAX_CONNECTIONS: usize = 2;

/// The settings of the connection pool (ADR-0016). Times are whole seconds.
///
/// ```toml
/// [pool]
/// max = 4
/// idle_timeout = 300
/// wait_timeout = 30
/// connect_timeout = 10
/// statement_timeout = 30
/// idle_in_transaction_timeout = 60
/// connection_check_interval = 5
/// long_statement_timeout = 0
/// ```
///
/// The pool opens a connection only when a call needs one and runs no
/// keepalive or reaper task, whatever these say.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: the deployment's configuration, which a consumer may build"
)]
pub struct PoolConfig {
    /// The most connections open at once. Left out, a binding keeps
    /// [`BINDING_MAX_CONNECTIONS`] and the server
    /// [`DEFAULT_MAX_CONNECTIONS`](crate::DEFAULT_MAX_CONNECTIONS).
    pub max: Option<std::num::NonZeroUsize>,
    /// Seconds a connection may sit idle in the pool before the next call
    /// that would take it opens a new one instead. `0` closes none for
    /// being idle. The default, 300, is below the idle timeouts of common
    /// NAT gateways and load balancers (AWS's NAT gateway drops a flow idle
    /// for 350 seconds), so a call does not take a connection that a
    /// middlebox has dropped without telling either end.
    pub idle_timeout: u64,
    /// Seconds a call waits for a free connection when every one is in
    /// use, before it fails with `Unavailable`. The default is 30.
    pub wait_timeout: u64,
    /// Seconds that opening a connection may take, from the DNS lookup to
    /// the login, before the call fails with `Unavailable` and reason
    /// `Connect`. The default is 10.
    pub connect_timeout: std::num::NonZeroU64,
    /// Seconds one statement of a Store transaction may run. The default is
    /// 30. See
    /// [`ConnectOptions::statement_timeout`](crate::ConnectOptions::statement_timeout),
    /// which says what the limit does not cover. `0` sets nothing, so the
    /// login role's own setting applies, as for the two limits below.
    pub statement_timeout: u64,
    /// Seconds a Store transaction may sit idle between two statements
    /// before PostgreSQL ends its session. The default is 60. See
    /// [`ConnectOptions::idle_in_transaction_timeout`](crate::ConnectOptions::idle_in_transaction_timeout).
    pub idle_in_transaction_timeout: u64,
    /// Seconds between the checks PostgreSQL makes, while a statement runs,
    /// that the Store is still connected. The default is 5. Only a server on
    /// Linux, macOS, illumos or a BSD can run the check: one on another
    /// system, such as Windows, refuses any value but `0`, so every call
    /// fails there unless this is `0`. See
    /// [`ConnectOptions::connection_check_interval`](crate::ConnectOptions::connection_check_interval).
    pub connection_check_interval: u64,
    /// Seconds one statement of an Erasure may run, in place of
    /// `statement_timeout`. The default is 0, no limit, and unlike the other
    /// limits `0` here sets `statement_timeout` to 0 for the Erasure, which
    /// also overrides a limit on the login role. See
    /// [`ConnectOptions::long_statement_timeout`](crate::ConnectOptions::long_statement_timeout).
    pub long_statement_timeout: u64,
}

impl Default for PoolConfig {
    fn default() -> Self {
        PoolConfig {
            max: None,
            idle_timeout: 300,
            wait_timeout: crate::DEFAULT_WAIT_TIMEOUT.as_secs(),
            connect_timeout: std::num::NonZeroU64::new(crate::DEFAULT_CONNECT_TIMEOUT.as_secs())
                .expect("the default connect timeout is not zero"),
            statement_timeout: crate::DEFAULT_STATEMENT_TIMEOUT.as_secs(),
            idle_in_transaction_timeout: crate::DEFAULT_IDLE_IN_TRANSACTION_TIMEOUT.as_secs(),
            connection_check_interval: crate::DEFAULT_CONNECTION_CHECK_INTERVAL.as_secs(),
            long_statement_timeout: crate::DEFAULT_LONG_STATEMENT_TIMEOUT.as_secs(),
        }
    }
}

impl PoolConfig {
    /// How long a connection may sit idle, or `None` for no limit.
    pub fn idle_timeout(&self) -> Option<Duration> {
        (self.idle_timeout > 0).then(|| Duration::from_secs(self.idle_timeout))
    }

    /// How long a call waits for a free connection.
    pub fn wait_timeout(&self) -> Duration {
        Duration::from_secs(self.wait_timeout)
    }

    /// How long opening a connection may take.
    pub fn connect_timeout(&self) -> Duration {
        Duration::from_secs(self.connect_timeout.get())
    }

    /// The pool settings of a binding, with TLS left at its default.
    pub fn binding_options(&self) -> crate::ConnectOptions {
        self.options(BINDING_MAX_CONNECTIONS)
    }

    /// The pool settings of the server, with TLS left at its default.
    pub fn server_options(&self) -> crate::ConnectOptions {
        self.options(crate::DEFAULT_MAX_CONNECTIONS)
    }

    fn options(&self, default_max: usize) -> crate::ConnectOptions {
        crate::ConnectOptions::default()
            .max_connections(self.max.map_or(default_max, |max| max.get()))
            .idle_timeout(self.idle_timeout())
            .wait_timeout(self.wait_timeout())
            .connect_timeout(self.connect_timeout())
            .statement_timeout(Duration::from_secs(self.statement_timeout))
            .idle_in_transaction_timeout(Duration::from_secs(self.idle_in_transaction_timeout))
            .connection_check_interval(Duration::from_secs(self.connection_check_interval))
            .long_statement_timeout(Duration::from_secs(self.long_statement_timeout))
    }
}

/// The `[limits]` section (ADR-0017). It takes no key it does not know.
///
/// ```toml
/// [limits]
/// tenant_calls = 8
/// tenant_model_calls = 4
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: the deployment's configuration, which a consumer may build"
)]
pub struct LimitsConfig {
    /// The most `add_episode` and `maintain` calls `gnomon serve` runs for one
    /// Tenant at once, over its HTTP API and MCP. A call over it is refused
    /// as `rate_limited`. Left out, no call is refused.
    pub tenant_calls: Option<NonZeroUsize>,
    /// The most of the server's `max_model_calls` slots one Tenant holds at
    /// once. Left out, it is half of them, and at least one.
    pub tenant_model_calls: Option<NonZeroUsize>,
}

impl LimitsConfig {
    /// [`tenant_model_calls`](Self::tenant_model_calls) on a server that
    /// makes at most `max_model_calls` at once.
    pub fn tenant_model_calls(&self, max_model_calls: NonZeroUsize) -> NonZeroUsize {
        self.tenant_model_calls.unwrap_or_else(|| {
            NonZeroUsize::new(max_model_calls.get() / 2).unwrap_or(NonZeroUsize::MIN)
        })
    }
}

/// The settings of the MCP endpoint, `/mcp` (ADR-0019).
///
/// ```toml
/// [mcp]
/// resource = "https://gnomon.example/mcp"
/// allowed_origins = ["https://app.example"]
/// erasure = false
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: the deployment's configuration, which a consumer may build"
)]
pub struct McpConfig {
    /// The URL clients connect to, which the protected resource metadata
    /// names as the resource (RFC 9728 section 3.3). Left out, it is
    /// `http://<listen address>/mcp`, which fits a server on a loopback
    /// address and nothing else: a deployment behind a proxy or on a public
    /// name sets it. Set, it is every user issuer's `mcp_audience` too, and
    /// the configuration is refused when one differs.
    pub resource: Option<ResourceUrl>,
    /// The browser origins whose requests the endpoint takes. A request
    /// that carries any other `Origin` is refused with 403, before its
    /// token is read, so a web page cannot drive the server (DNS rebinding).
    /// A request with no `Origin`, as a client that is not a browser sends,
    /// is not refused. Empty, the default, refuses every `Origin`.
    pub allowed_origins: Vec<AllowedOrigin>,
    /// The `Host` values the endpoint takes, as `host` or `host:port`.
    /// Empty, the default, takes the host of `resource` when it is set and
    /// `localhost`, `127.0.0.1` and `::1` when it is not.
    pub allowed_hosts: Vec<String>,
    /// Whether `erase_episode` is a tool. Off, the default, it is not in the
    /// tool list and a call of it is refused as a call of a tool that does
    /// not exist, so a model cannot erase unless the deployment chose to let
    /// it (ADR-0003). The deployment must also grant EXECUTE on the Erasure
    /// to the caller's role (ADR-0009). The list changes only on a restart.
    pub erasure: bool,
}

impl McpConfig {
    /// When `resource` is set, every user issuer's `mcp_audience` must be
    /// it (#49). A client asks for a token for the resource the metadata
    /// names (RFC 8707), so its token's `aud` is that resource, and an
    /// issuer whose `mcp_audience` differs would refuse every such token.
    /// Left out, the resource is the listen address's, which only a server
    /// on a loopback address uses, and no audience is checked against it.
    fn check_audiences(&self, issuers: &[IssuerConfig]) -> Result<(), ConfigError> {
        let Some(resource) = &self.resource else {
            return Ok(());
        };
        for (i, issuer) in issuers.iter().enumerate() {
            if issuer
                .mcp_audience
                .as_ref()
                .is_some_and(|audience| audience != resource.as_str())
            {
                return Err(ConfigError::new(format_args!(
                    "issuers[{i}]: its `mcp_audience` is not `mcp.resource`, the URL the \
                     server advertises to MCP clients"
                )));
            }
        }
        Ok(())
    }
}

/// The URL of the MCP endpoint: `http` or `https`, with a host, and no user
/// name, password, query or fragment.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct ResourceUrl(String);

impl ResourceUrl {
    /// The URL, as it was written.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Where the endpoint's protected resource metadata is: the well-known
    /// path goes between the host and the endpoint's path (RFC 9728 section
    /// 3.1).
    pub fn metadata_url(&self) -> String {
        let url = reqwest::Url::parse(&self.0).expect("checked when read");
        let path = url.path().trim_end_matches('/');
        let mut origin = url.origin().ascii_serialization();
        origin.push_str("/.well-known/oauth-protected-resource");
        origin.push_str(path);
        origin
    }

    /// The host of the URL, with its port when the URL names one: the `Host`
    /// a request to it carries.
    pub fn authority(&self) -> String {
        let url = reqwest::Url::parse(&self.0).expect("checked when read");
        let host = url.host_str().expect("checked when read");
        match url.port() {
            Some(port) => format!("{host}:{port}"),
            None => host.to_owned(),
        }
    }
}

impl TryFrom<String> for ResourceUrl {
    type Error = &'static str;

    fn try_from(url: String) -> Result<ResourceUrl, &'static str> {
        let parsed = reqwest::Url::parse(&url).map_err(|_| "it must be a URL")?;
        if !matches!(parsed.scheme(), "http" | "https") || parsed.host_str().is_none() {
            return Err("it must be an http or https URL with a host");
        }
        if !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err("it must have no user name, password, query or fragment");
        }
        Ok(ResourceUrl(url))
    }
}

/// A browser origin (RFC 6454): an `http` or `https` scheme, a host and a
/// port, with no path. A port left out is the scheme's default, so
/// `https://app.example` is `https://app.example:443` and nothing else.
/// `null`, the origin of a sandboxed frame or a local file, is not one: a
/// page of any site can send it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct AllowedOrigin {
    scheme: String,
    host: String,
    port: u16,
}

impl AllowedOrigin {
    /// Reads the value of an `Origin` header, or `None` when it is not an
    /// origin of this form, such as `null`.
    pub fn parse(origin: &str) -> Option<AllowedOrigin> {
        let parsed = reqwest::Url::parse(origin.trim()).ok()?;
        if !matches!(parsed.scheme(), "http" | "https")
            || !parsed.username().is_empty()
            || parsed.password().is_some()
            || !matches!(parsed.path(), "" | "/")
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return None;
        }
        Some(AllowedOrigin {
            scheme: parsed.scheme().to_owned(),
            host: parsed.host_str()?.to_owned(),
            port: parsed.port_or_known_default()?,
        })
    }

    /// The origin with its port written out, as `scheme://host:port`.
    pub fn as_explicit(&self) -> String {
        format!("{}://{}:{}", self.scheme, self.host, self.port)
    }
}

impl TryFrom<String> for AllowedOrigin {
    type Error = &'static str;

    fn try_from(origin: String) -> Result<AllowedOrigin, &'static str> {
        AllowedOrigin::parse(&origin)
            .ok_or("it must be an origin: an http or https scheme, a host and an optional port")
    }
}

/// The settings of `gnomon serve` (ADR-0017).
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: the deployment's configuration, which a consumer may build"
)]
pub struct ServerConfig {
    /// The address and port the server listens on. The default,
    /// `127.0.0.1:8080`, takes no connection from another host, so a server
    /// started by mistake is not reachable. A container sets `0.0.0.0:8080`.
    pub listen: std::net::SocketAddr,
    /// How the server's connections to the database use TLS.
    pub database_tls: DatabaseTls,
    /// What the queue worker claims, when `gnomon serve` runs it.
    pub worker: WorkerConfig,
    /// How long, after SIGTERM, the server waits for requests in flight and
    /// the stage it is running before it exits. A stage still running then
    /// is abandoned, and its lease running out lets another worker retry it
    /// (ADR-0011). The default, 20, ends the drain inside the 30 seconds an
    /// orchestrator such as Kubernetes waits before it kills the process.
    pub shutdown_grace_seconds: u64,
    /// The largest request body the server reads, in bytes, on the HTTP API
    /// and on MCP. A larger one is refused with 413. The default, 2 MiB,
    /// holds an Episode of a long document.
    pub max_body_bytes: std::num::NonZeroUsize,
    /// The most model, embedder and reranker calls the process makes at
    /// once. A call over it waits for one to end. The default is 16.
    pub max_model_calls: std::num::NonZeroUsize,
    /// The most requests the server runs at once, over the HTTP API and MCP
    /// together. `/healthz` and `/readyz` do not count. A request over it is
    /// refused at once with 503, the code `unavailable` and
    /// `Retry-After: 1`, and is not queued (ADR-0030). The default is 256.
    pub max_requests_in_flight: std::num::NonZeroUsize,
    /// How long, in seconds, an Operation with no bound of its own runs
    /// before the server ends it and answers `unavailable` (ADR-0030). A
    /// call it cuts off rolls back what it had not committed. `maintain` and
    /// `run_queue` keep their own deadlines, and `add_episode` and the four
    /// Erasures have no request deadline. The default is 60, and it is at
    /// least 1.
    pub request_deadline_seconds: std::num::NonZeroU64,
    /// OpenTelemetry export over OTLP/HTTP. Left out, nothing is exported.
    /// A binary built without the `otlp` feature refuses to start with it
    /// set (ADR-0016).
    pub otlp: Option<OtlpConfig>,
}

impl ServerConfig {
    /// The default of [`shutdown_grace_seconds`](Self::shutdown_grace_seconds).
    pub const DEFAULT_SHUTDOWN_GRACE_SECONDS: u64 = 20;
    /// The default of [`max_body_bytes`](Self::max_body_bytes).
    pub const DEFAULT_MAX_BODY_BYTES: usize = 2 * 1024 * 1024;
    /// The default of [`max_model_calls`](Self::max_model_calls).
    pub const DEFAULT_MAX_MODEL_CALLS: usize = 16;
    /// The default of [`max_requests_in_flight`](Self::max_requests_in_flight).
    pub const DEFAULT_MAX_REQUESTS_IN_FLIGHT: usize = 256;
    /// The default of [`request_deadline_seconds`](Self::request_deadline_seconds).
    pub const DEFAULT_REQUEST_DEADLINE_SECONDS: u64 = 60;
}

impl Default for ServerConfig {
    fn default() -> Self {
        let nonzero = |n| std::num::NonZeroUsize::new(n).expect("not zero");
        ServerConfig {
            listen: std::net::SocketAddr::from(([127, 0, 0, 1], 8080)),
            database_tls: DatabaseTls::default(),
            worker: WorkerConfig::default(),
            shutdown_grace_seconds: Self::DEFAULT_SHUTDOWN_GRACE_SECONDS,
            max_body_bytes: nonzero(Self::DEFAULT_MAX_BODY_BYTES),
            max_model_calls: nonzero(Self::DEFAULT_MAX_MODEL_CALLS),
            max_requests_in_flight: nonzero(Self::DEFAULT_MAX_REQUESTS_IN_FLIGHT),
            request_deadline_seconds: std::num::NonZeroU64::new(
                Self::DEFAULT_REQUEST_DEADLINE_SECONDS,
            )
            .expect("not zero"),
            otlp: None,
        }
    }
}

/// Where `gnomon serve` sends its traces over OTLP/HTTP.
///
/// ```toml
/// [server.otlp]
/// endpoint = "http://collector:4318"
/// ```
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: the deployment's configuration, which a consumer may build"
)]
pub struct OtlpConfig {
    /// The collector's base URL. Traces go to `<endpoint>/v1/traces`.
    pub endpoint: BaseUrl,
}

impl OtlpConfig {
    /// The URL traces are posted to.
    pub fn traces_url(&self) -> String {
        self.endpoint.join("v1/traces")
    }
}

/// How a connection to the database uses TLS.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum DatabaseTls {
    /// TLS, with the server's certificate checked against the platform's
    /// roots.
    #[default]
    Verify,
    /// TLS without a certificate check.
    Unverified,
    /// No TLS, for a database on the same host or a private network.
    Plaintext,
}

impl DatabaseTls {
    /// The [`Tls`](crate::Tls) setting this names.
    pub fn tls(self) -> crate::Tls {
        match self {
            DatabaseTls::Verify => crate::Tls::platform_roots(),
            DatabaseTls::Unverified => crate::Tls::unverified(),
            DatabaseTls::Plaintext => crate::Tls::plaintext(),
        }
    }
}

/// What the server's queue worker claims. It runs one polling loop for each
/// Scope, as `as_worker(tenant, scope)` (ADR-0011). With no Scopes it claims
/// nothing.
#[derive(Debug, Clone, Default, PartialEq, Eq, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: the deployment's configuration, which a consumer may build"
)]
pub struct WorkerConfig {
    /// The Tenant to work in. Left out, it is the default Tenant of a
    /// single-tenant deployment.
    pub tenant: Option<uuid::Uuid>,
    /// The Scopes the worker claims work in.
    pub scopes: Vec<String>,
    /// Whether a worker runs in another process, such as a worker-only
    /// replica, and claims the Scopes this replica's callers write. An
    /// API-only replica (`gnomon serve --no-worker`) sets it, so MCP's
    /// `add_episode` returns the Episode ID at once and leaves the stages to
    /// that worker, as it does when this replica's own worker claims the
    /// Episode's Scope (ADR-0019). Off, the default, MCP's `add_episode`
    /// waits for the stages unless this replica's own worker claims them.
    pub elsewhere: bool,
}

/// The Pipeline's settings.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: the deployment's configuration, which a consumer may build"
)]
pub struct PipelineConfig {
    /// One string appended to the prompt of each stage, to add rules without
    /// replacing the Pipeline's prompts.
    pub instructions: Option<String>,
    /// The most earlier Episodes one `add_episode` call may pass as
    /// background.
    pub max_background_episodes: usize,
    /// Whether the Pipeline may write a Retraction because the model labelled
    /// a current Edge `retracted_by_source`. A deployment with sources it does
    /// not trust sets it to false. It defaults to true.
    pub allow_source_retractions: bool,
    /// How many changes to a Node's Versions or Edges a refresh waits for
    /// before it regenerates the Node's Summary. A Node with no Summary gets
    /// one at once. It defaults to 1.
    pub summary_min_changes: usize,
    /// How many changes to a Community's members, to a member's Summary or to
    /// a Sentence between members a refresh waits for before it regenerates
    /// the Community's Summary. A new Community is written at once. It
    /// defaults to 1.
    pub community_min_changes: usize,
    /// The most Nodes in a Community the default detector builds. It defaults
    /// to 100.
    pub community_size_cap: usize,
    /// The longest one stage may run, in seconds. A stage that runs longer
    /// fails and is retried after a backoff. It defaults to 300.
    pub stage_deadline: std::num::NonZeroU64,
    /// How much longer than [`stage_deadline`](Self::stage_deadline) the
    /// lease on a claimed stage lasts, in seconds. A stage whose worker
    /// stopped, or was frozen, is claimed by another worker once its lease
    /// ends. It defaults to 60.
    pub lease_margin: u64,
    /// How long a stage still running when a `run_queue` deadline passes may
    /// go on to finish, in seconds. After it the stage is abandoned to its
    /// lease. 0 abandons it at the deadline, so that `run_queue` returns by
    /// its deadline, as a serverless function with a time limit needs. Left
    /// out, it is 30 in the server and [`BINDING_QUEUE_GRACE`] in a binding
    /// ([`binding`](Self::binding)).
    pub queue_grace: Option<u64>,
    /// How long a graph write or a Community write waits for its Scope's
    /// lock before it rolls back and runs again, in seconds. It defaults to
    /// 5. It is at least 1, because PostgreSQL's `lock_timeout` of 0 waits
    /// forever. Configuration refuses a value at or above a non-zero
    /// [`pool.statement_timeout`](PoolConfig::statement_timeout), so the
    /// lock's own limit always ends the wait first.
    pub scope_lock_timeout_seconds: std::num::NonZeroU64,
}

/// The Scope lock timeout of a Pipeline built with and without the
/// configuration: 5 seconds (#32).
pub(crate) const DEFAULT_SCOPE_LOCK_TIMEOUT: std::num::NonZeroU64 =
    std::num::NonZeroU64::new(5).expect("5 is not zero");

/// The `pipeline.queue_grace` of a binding when the configuration sets none:
/// 0, so a binding's `run_queue` returns by its deadline, inside a
/// function's time limit (#49, story 31). A stage cut off at the deadline
/// is retried once its lease ends (story 34). The server keeps the
/// Pipeline's own default of 30 seconds.
pub const BINDING_QUEUE_GRACE: u64 = 0;

impl PipelineConfig {
    /// [`stage_deadline`](Self::stage_deadline) as a duration.
    pub fn stage_deadline(&self) -> Duration {
        Duration::from_secs(self.stage_deadline.get())
    }

    /// [`lease_margin`](Self::lease_margin) as a duration.
    pub fn lease_margin(&self) -> Duration {
        Duration::from_secs(self.lease_margin)
    }

    /// [`scope_lock_timeout_seconds`](Self::scope_lock_timeout_seconds) as a
    /// duration.
    pub fn scope_lock_timeout(&self) -> Duration {
        Duration::from_secs(self.scope_lock_timeout_seconds.get())
    }

    /// [`queue_grace`](Self::queue_grace) as a duration, or the Pipeline's
    /// own default of 30 seconds when it is left out.
    pub fn queue_grace(&self) -> Duration {
        self.queue_grace.map_or_else(
            || crate::pipeline::QueueSettings::default().deadline_grace,
            Duration::from_secs,
        )
    }

    /// The settings of a binding: these, with [`BINDING_QUEUE_GRACE`] for a
    /// `queue_grace` left out.
    pub fn binding(&self) -> PipelineConfig {
        PipelineConfig {
            queue_grace: Some(self.queue_grace.unwrap_or(BINDING_QUEUE_GRACE)),
            ..self.clone()
        }
    }
}

impl Default for PipelineConfig {
    fn default() -> Self {
        // The timing defaults are the Pipeline's own, so that a Pipeline
        // built with and without the configuration behaves the same.
        let timing = crate::pipeline::Timing::default();
        PipelineConfig {
            instructions: None,
            max_background_episodes: 5,
            allow_source_retractions: true,
            summary_min_changes: 1,
            community_min_changes: 1,
            community_size_cap: 100,
            stage_deadline: std::num::NonZeroU64::new(timing.stage_deadline.as_secs())
                .expect("the default stage deadline is at least a second"),
            lease_margin: timing.lease_margin.as_secs(),
            queue_grace: None,
            scope_lock_timeout_seconds: DEFAULT_SCOPE_LOCK_TIMEOUT,
        }
    }
}

/// The chat models, and the calls that do not use their default role.
#[derive(Debug, Clone, PartialEq, Deserialize)]
#[serde(default, deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: the deployment's configuration, which a consumer may build"
)]
pub struct ModelsConfig {
    /// [`ModelRole::Main`], or `None` when gnomon calls no model.
    pub main: Option<ChatModelConfig>,
    /// [`ModelRole::Small`], or `None` when gnomon calls no model.
    pub small: Option<ChatModelConfig>,
    /// The role each call named here uses, in place of its
    /// [`default_role`](Call::default_role).
    pub calls: BTreeMap<Call, ModelRole>,
    /// The reranker, or `None` when Search results are used in their fused
    /// order.
    pub reranker: Option<RerankerConfig>,
    /// The embedder, or `None` when gnomon stores no embeddings.
    pub embedder: Option<EmbedderConfig>,
    /// The longest one attempt on a chat model, the embedder or the
    /// reranker may take, in seconds, from connecting to the end of the
    /// response. A stage gives an attempt no longer than the time it has
    /// left. It must be less than
    /// [`stage_deadline`](PipelineConfig::stage_deadline). It defaults to
    /// 120.
    pub request_timeout_seconds: std::num::NonZeroU64,
}

/// `models.request_timeout_seconds` when the configuration sets none.
pub(crate) const DEFAULT_REQUEST_TIMEOUT: std::num::NonZeroU64 =
    std::num::NonZeroU64::new(120).expect("120 is not zero");

impl ModelsConfig {
    /// [`request_timeout_seconds`](Self::request_timeout_seconds) as a
    /// duration.
    pub fn request_timeout(&self) -> Duration {
        Duration::from_secs(self.request_timeout_seconds.get())
    }
}

impl Default for ModelsConfig {
    fn default() -> Self {
        ModelsConfig {
            main: None,
            small: None,
            calls: BTreeMap::new(),
            reranker: None,
            embedder: None,
            request_timeout_seconds: DEFAULT_REQUEST_TIMEOUT,
        }
    }
}

/// The embedder, where it is reached and what one call to it may hold.
///
/// OpenRouter states no limits and the vendors' differ by model, so the
/// configuration gives them.
///
/// A text is embedded as a document or as a query. A model that takes an
/// input type needs `document_input_type` and `query_input_type`, the
/// strings it knows: Cohere's are `search_document` and `search_query`,
/// Voyage's `document` and `query`. A model that takes a text prefix, such as
/// `gemini-embedding-2`, needs `document_prefix` and `query_prefix`. A value
/// that is not set is not sent, so the endpoint gets no `input_type` at all
/// from a configuration that sets none.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: the deployment's configuration, which a consumer may build"
)]
pub struct EmbedderConfig {
    /// The API the endpoint has.
    pub adapter: EmbedAdapter,
    /// The URL that `embeddings` is added to, such as
    /// `https://api.openai.com/v1` or `https://openrouter.ai/api/v1`.
    pub base_url: BaseUrl,
    /// The model's name, as the endpoint knows it.
    pub model: String,
    /// The environment variable that holds the key, or `None` for an
    /// endpoint that needs none.
    #[serde(default)]
    pub api_key_env: Option<KeyVariable>,
    /// The length of the vectors to ask for, for a model that can give
    /// several. It must be the Store's embedding dimension. `None` leaves it
    /// to the model.
    #[serde(default)]
    pub dimensions: Option<std::num::NonZeroUsize>,
    /// The most texts one call to the endpoint may hold.
    pub max_batch: std::num::NonZeroUsize,
    /// The most tokens one text may hold, with its prefix.
    pub max_input_tokens: std::num::NonZeroUsize,
    /// The `input_type` of a document, or `None` to send none.
    #[serde(default)]
    pub document_input_type: Option<String>,
    /// The `input_type` of a query, or `None` to send none.
    #[serde(default)]
    pub query_input_type: Option<String>,
    /// Text put before each document, or `None` to put none.
    #[serde(default)]
    pub document_prefix: Option<String>,
    /// Text put before each query, or `None` to put none.
    #[serde(default)]
    pub query_prefix: Option<String>,
}

/// The API an embedder endpoint has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum EmbedAdapter {
    /// OpenAI's Embeddings, which OpenRouter and most local servers also
    /// have. It posts to `<base_url>/embeddings`, so the base URL ends in the
    /// version, such as `https://openrouter.ai/api/v1`.
    Openai,
}

/// The reranker, where it is reached and what one call to it may hold.
///
/// OpenRouter states no limits and the vendors' differ by model, so the
/// configuration gives them.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: the deployment's configuration, which a consumer may build"
)]
pub struct RerankerConfig {
    /// The API the endpoint has.
    pub adapter: RerankAdapter,
    /// The URL that `rerank` is added to, such as `https://api.cohere.com/v2`
    /// or `https://openrouter.ai/api/v1`.
    pub base_url: BaseUrl,
    /// The model's name, as the endpoint knows it. A TEI server serves one
    /// model and takes none. Every other adapter needs it.
    #[serde(default)]
    pub model: Option<String>,
    /// The environment variable that holds the key, or `None` for an
    /// endpoint that needs none.
    #[serde(default)]
    pub api_key_env: Option<KeyVariable>,
    /// The most documents one call to the endpoint may hold.
    pub max_documents: std::num::NonZeroUsize,
    /// The most tokens the query and one document may hold together.
    pub max_input_tokens: std::num::NonZeroUsize,
}

/// The API a reranker endpoint has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum RerankAdapter {
    /// Cohere's Rerank v2, which OpenRouter also has: set the base URL.
    Cohere,
    /// Voyage AI's Rerank.
    Voyage,
    /// Jina AI's Rerank.
    Jina,
    /// Hugging Face's text-embeddings-inference.
    Tei,
    /// vLLM's `/rerank`, which conforms to Jina's API, so it is the Jina
    /// adapter with another base URL.
    Vllm,
}

/// The model of one chat role, and where it is reached.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: the deployment's configuration, which a consumer may build"
)]
pub struct ChatModelConfig {
    /// The API the endpoint has.
    pub adapter: ChatAdapter,
    /// The URL the adapter adds its path to. [`ChatAdapter`] says what each one
    /// needs.
    pub base_url: BaseUrl,
    /// The model's name, as the endpoint knows it.
    pub model: String,
    /// The environment variable that holds the key, or `None` for an
    /// endpoint that needs none, such as a local server.
    #[serde(default)]
    pub api_key_env: Option<KeyVariable>,
}

/// The API a chat endpoint has.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ChatAdapter {
    /// OpenAI's Chat Completions, which OpenRouter and most local servers
    /// also have. It posts to `<base_url>/chat/completions`, so the base URL
    /// ends in the version, such as `https://openrouter.ai/api/v1`.
    Openai,
    /// Anthropic's Messages. It posts to `<base_url>/v1/messages`, so the
    /// base URL has no version, such as `https://api.anthropic.com`.
    Anthropic,
}

/// An `http` or `https` URL that a path can be added to. It has no user name,
/// password, query or fragment, so no key can be in one.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct BaseUrl(String);

impl BaseUrl {
    /// The URL, as it was written.
    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// The URL of `path`, which has no leading slash.
    pub(crate) fn join(&self, path: &str) -> String {
        format!("{}/{path}", self.0.trim_end_matches('/'))
    }
}

impl TryFrom<String> for BaseUrl {
    type Error = &'static str;

    fn try_from(url: String) -> Result<BaseUrl, &'static str> {
        let parsed = reqwest::Url::parse(&url).map_err(|_| "it must be a URL")?;
        if !matches!(parsed.scheme(), "http" | "https") {
            return Err("it must be an http or https URL");
        }
        if !parsed.username().is_empty()
            || parsed.password().is_some()
            || parsed.query().is_some()
            || parsed.fragment().is_some()
        {
            return Err("it must have no user name, password, query or fragment");
        }
        Ok(BaseUrl(url))
    }
}

/// The name of an environment variable that holds a key. It has only
/// capitals, digits and underscores, and does not start with a digit, which
/// refuses most keys put there by mistake.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub struct KeyVariable(String);

impl KeyVariable {
    /// The variable's name.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for KeyVariable {
    type Error = &'static str;

    fn try_from(name: String) -> Result<KeyVariable, &'static str> {
        let allowed = |c: char| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_';
        if name.is_empty()
            || name.starts_with(|c: char| c.is_ascii_digit())
            || !name.chars().all(allowed)
        {
            return Err(
                "it must be the name of an environment variable, in capitals, digits and \
                 underscores, and not the key",
            );
        }
        Ok(KeyVariable(name))
    }
}

/// Why a configuration was refused, or the models it describes could not be
/// set up. It repeats no value.
#[derive(Debug, thiserror::Error)]
#[error("configuration error: {0}")]
pub struct ConfigError(String);

impl ConfigError {
    pub(crate) fn new(message: impl fmt::Display) -> ConfigError {
        ConfigError(message.to_string())
    }
}

impl Config {
    /// Reads a TOML file, and lays this process's environment over it.
    pub fn from_file(path: impl AsRef<Path>) -> Result<Config, ConfigError> {
        let path = path.as_ref();
        let toml = std::fs::read_to_string(path).map_err(|e| {
            ConfigError::new(format_args!("{} cannot be read: {e}", path.display()))
        })?;
        Config::from_toml(&toml, process_env()?)
    }

    /// Reads TOML, and lays `env`, pairs of a variable's name and value, over
    /// it.
    pub fn from_toml(
        toml: &str,
        env: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Config, ConfigError> {
        let value = toml::from_str(toml).map_err(|e| {
            // The error's `Display` quotes the line it is on, so this gives
            // the line's number and leaves out the text.
            let line = e.span().map_or(1, |span| {
                1 + toml.as_bytes()[..span.start.min(toml.len())]
                    .iter()
                    .filter(|byte| **byte == b'\n')
                    .count()
            });
            ConfigError::new(format_args!("line {line} is not valid TOML"))
        })?;
        Config::from_value(value, env)
    }

    /// Reads a dict or an object, as JSON, and lays `env`, pairs of a
    /// variable's name and value, over it. [`process_env`] gives this
    /// process's.
    pub fn from_value(
        mut value: Value,
        env: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Config, ConfigError> {
        // In order of name, so a variable that sets a whole table comes
        // before one that sets a key inside it.
        let env: BTreeMap<String, String> = env.into_iter().collect();
        for (name, text) in env {
            if let Some(path) = overlay_path(&name) {
                set(&mut value, &name, path, &text)?;
            }
        }
        let config: Config = serde_path_to_error::deserialize(value).map_err(|e| {
            ConfigError::new(format_args!(
                "{}: {}",
                e.path(),
                without_value(&e.inner().to_string())
            ))
        })?;
        config.check_request_timeout()?;
        config.check_scope_lock_timeout()?;
        validate_issuers(&config.issuers)?;
        config.mcp.check_audiences(&config.issuers)?;
        Ok(config)
    }

    /// A lock wait that could outlast the statement limit would be cut off by
    /// that limit, not by its own. A statement timeout of 0 is no limit.
    fn check_scope_lock_timeout(&self) -> Result<(), ConfigError> {
        let statement = self.pool.statement_timeout;
        if statement == 0 || self.pipeline.scope_lock_timeout_seconds.get() < statement {
            return Ok(());
        }
        Err(ConfigError::new(
            "pipeline.scope_lock_timeout_seconds must be less than pool.statement_timeout",
        ))
    }

    /// An attempt that could outlast its stage would never be cut off by its
    /// own timeout.
    fn check_request_timeout(&self) -> Result<(), ConfigError> {
        if self.models.request_timeout_seconds < self.pipeline.stage_deadline {
            return Ok(());
        }
        Err(ConfigError::new(
            "models.request_timeout_seconds must be less than pipeline.stage_deadline",
        ))
    }
}

/// This process's environment variables that the overlay reads. It fails when
/// one of their values is not Unicode.
pub fn process_env() -> Result<Vec<(String, String)>, ConfigError> {
    std::env::vars_os()
        .filter_map(|(name, value)| Some((name.into_string().ok()?, value)))
        .filter(|(name, _)| overlay_path(name).is_some())
        .map(|(name, value)| match value.into_string() {
            Ok(value) => Ok((name, value)),
            Err(_) => Err(ConfigError::new(format_args!("{name} is not Unicode"))),
        })
        .collect()
}

/// The path part of a variable's name, or `None` when the overlay leaves the
/// variable alone.
fn overlay_path(name: &str) -> Option<&str> {
    if name.starts_with(TEST_PREFIX)
        || name == DATABASE_URL_VARIABLE
        || name == WORKER_SIGNING_KEY_VARIABLE
        || name == MCP_TOKEN_VARIABLE
    {
        return None;
    }
    name.strip_prefix(PREFIX)
}

/// Sets the value at `path` in `value` to what the variable `name` holds.
fn set(value: &mut Value, name: &str, path: &str, text: &str) -> Result<(), ConfigError> {
    let mut place = value;
    for key in path.split("__") {
        if key.is_empty() {
            return Err(ConfigError::new(format_args!(
                "{name} names no key: a key is missing after {PREFIX} or __"
            )));
        }
        let Value::Object(table) = place else {
            return Err(ConfigError::new(format_args!(
                "{name} names a key inside a value that is not a table"
            )));
        };
        place = table
            .entry(key.to_ascii_lowercase())
            .or_insert_with(|| Value::Object(Map::new()));
    }
    *place = serde_json::from_str(text).unwrap_or_else(|_| Value::from(text));
    Ok(())
}

/// serde's message without the value it quotes: what it expected, and nothing
/// of what it found. An unknown key's message quotes only the key's name.
fn without_value(message: &str) -> String {
    let quotes_value = [
        "invalid type",
        "invalid value",
        "invalid length",
        "unknown variant",
    ]
    .iter()
    .any(|start| message.starts_with(start));
    if !quotes_value {
        return message.to_owned();
    }
    match message.rsplit_once(", expected ") {
        Some((_, expected)) => format!("expected {expected}"),
        None => "the value is not valid".to_owned(),
    }
}
