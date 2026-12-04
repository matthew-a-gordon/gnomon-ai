//! The Node binding of gnomon (#52, ADR-0016).
//!
//! This is the native half. `index.js` wraps it and is the package's entry
//! point: it gives each operation a method and turns a failed call into a
//! `GnomonError` that carries the stable `code`.
//!
//! `new Client(...)` reads its configuration and opens no connection.
//! `client.asUser(claims)` gives a [`Caller`] that runs each call as that
//! user under row-level security, and `client.asWorker(tenant, scope)` one
//! that runs the queue. [`Caller::call`] takes an operation name and the
//! request body the HTTP API takes, and settles with the body it returns.
//!
//! The calls run on the process-global tokio runtime napi-rs owns. The
//! binding starts no timer, worker or keepalive: everything happens inside a
//! call. A JS Promise cannot be cancelled, so a call runs to its end once it
//! starts, whether or not anything still holds its Promise.

use std::sync::Arc;

use gnomon::api::{self, ApiError, ErrorCode};
use gnomon::config::{Config, ConfigError, process_env};
use gnomon::pipeline::{Ontology, Pipeline};
use gnomon::{Scope, Store, TenantId, Tls};
use napi::bindgen_prelude::block_on;
use napi::{Error, Result, Status};
use napi_derive::napi;
use serde_json::{Map, Value, json};

/// The variable that holds the connection string when `databaseUrl` is not
/// given, as in the Python binding.
const DATABASE_URL_VAR: &str = "GNOMON_DATABASE_URL";

/// Every stable error code, in declaration order, so that a test can check
/// the `GnomonError` codes in `index.js` against the core's list.
#[napi]
pub fn error_codes() -> Vec<&'static str> {
    ErrorCode::ALL.iter().map(|c| c.as_str()).collect()
}

/// The release this build belongs to, which the npm packages share (#69).
#[napi]
pub fn version() -> &'static str {
    gnomon::VERSION
}

/// The range of `gnomon.schema_version` a build runs against.
#[napi(object)]
pub struct SchemaVersions {
    /// The oldest version, included.
    pub oldest: i32,
    /// The newest version, included.
    pub newest: i32,
}

/// The oldest and newest `gnomon.schema_version` this build runs against.
/// A database outside them fails each call with `schema_version`.
#[napi]
pub fn schema_versions() -> SchemaVersions {
    let range = &gnomon::migrations::ACCEPTED_SCHEMA_VERSIONS;
    SchemaVersions {
        oldest: *range.start(),
        newest: *range.end(),
    }
}

/// An error a JS caller gets as a `GnomonError`: `index.js` rethrows a
/// native error whose `code` is a stable code as one.
fn gnomon_error(error: &ApiError) -> Error<String> {
    Error::new(error.code().as_str().to_owned(), error.to_string())
}

/// A wrong argument, which is a plain JS error.
fn invalid_arg(reason: impl ToString) -> Error<String> {
    Error::new(Status::InvalidArg.as_ref().to_owned(), reason)
}

/// How the Client connects, beside its configuration.
#[napi(object)]
pub struct ClientOptions {
    /// The connection string. Left out, it is `GNOMON_DATABASE_URL`.
    pub database_url: Option<String>,
    /// `"verify"` (the default) checks the server's certificate against the
    /// platform's roots; `"unverified"` and `"plaintext"` are for tests.
    pub tls: Option<String>,
}

/// What a call needs: the Store and the Pipeline. A `Client` and every
/// `Caller` made from it share one.
struct Inner {
    store: Store,
    pipeline: Pipeline,
}

/// The configuration, from a file path, an object or the environment alone,
/// with `GNOMON_*` variables laid over it.
fn settings(config: Option<Value>) -> std::result::Result<Config, Error<String>> {
    let env = process_env().map_err(invalid_arg)?;
    let loaded = match config {
        None | Some(Value::Null) => Config::from_value(json!({}), env),
        Some(Value::String(path)) => {
            let toml = std::fs::read_to_string(&path)
                .map_err(|e| invalid_arg(format!("{path} cannot be read: {e}")))?;
            Config::from_toml(&toml, env)
        }
        Some(object @ Value::Object(_)) => Config::from_value(object, env),
        Some(_) => return Err(invalid_arg("config must be a file path, an object or null")),
    };
    loaded.map_err(invalid_arg)
}

fn tls(name: Option<&str>) -> std::result::Result<Tls, Error<String>> {
    match name.unwrap_or("verify") {
        "verify" => Ok(Tls::platform_roots()),
        "unverified" => Ok(Tls::unverified()),
        "plaintext" => Ok(Tls::plaintext()),
        other => Err(invalid_arg(format!(
            "tls must be \"verify\", \"unverified\" or \"plaintext\", not {other:?}"
        ))),
    }
}

/// The Pipeline the configuration describes.
fn pipeline(config: &Config) -> std::result::Result<Pipeline, ConfigError> {
    let key = |name: &str| std::env::var(name).ok();
    let models = gnomon::model::Models::from_config(&config.models, key)?;
    let mut pipeline = Pipeline::new(models, Ontology::default()).with_config(&config.pipeline);
    if let Some(embedder) = &config.models.embedder {
        pipeline = pipeline.with_embedder(gnomon::embed::embedder(embedder, key)?);
    }
    if let Some(reranker) = &config.models.reranker {
        pipeline = pipeline.with_reranker(gnomon::rerank::reranker(reranker, key)?);
    }
    Ok(pipeline)
}

/// One client per process, made at module scope. Creating it reads the
/// configuration, opens no connection and starts no task.
#[napi]
pub struct Client {
    inner: Arc<Inner>,
}

#[napi]
impl Client {
    /// `config` is the path of a TOML file, an object, or null for the
    /// environment alone; `GNOMON_*` variables are laid over a file or
    /// object.
    #[napi(constructor)]
    pub fn new(
        config: Option<Value>,
        options: Option<ClientOptions>,
    ) -> std::result::Result<Client, Error<String>> {
        let options = options.unwrap_or(ClientOptions {
            database_url: None,
            tls: None,
        });
        let config = settings(config)?;
        let url = options
            .database_url
            .or_else(|| std::env::var(DATABASE_URL_VAR).ok())
            .ok_or_else(|| {
                invalid_arg(format!(
                    "no database: pass databaseUrl or set {DATABASE_URL_VAR}"
                ))
            })?;
        let pipeline = pipeline(&config).map_err(invalid_arg)?;
        // The pool comes from the `[pool]` section: at most 2 connections
        // unless `pool.max` says otherwise (ADR-0016).
        let connect = config
            .pool
            .binding_options()
            .tls(tls(options.tls.as_deref())?);
        // `Store::connect` opens no connection: the pool is lazy.
        let store = block_on(Store::connect(&url, &connect))
            .map_err(|e| gnomon_error(&ApiError::Store(e)))?;
        Ok(Client {
            inner: Arc::new(Inner { store, pipeline }),
        })
    }

    /// A caller that runs each call as the user `claims` names, under
    /// row-level security. `claims` are the verified claims of the user,
    /// such as the claims of a JWT that the application has checked.
    #[napi]
    pub fn as_user(&self, claims: Map<String, Value>) -> Caller {
        Caller {
            inner: self.inner.clone(),
            who: Who::User(claims),
        }
    }

    /// A caller that runs the queue (`run_queue`, `count_due`) in one Tenant
    /// and Scope, as `gnomon_worker`. Left out, the Tenant is the default
    /// Tenant of a single-tenant deployment.
    #[napi]
    pub fn as_worker(
        &self,
        tenant: Option<String>,
        scope: String,
    ) -> std::result::Result<Caller, Error<String>> {
        let tenant = tenant
            .map(|t| t.parse().map(TenantId))
            .transpose()
            .map_err(|e| invalid_arg(format!("tenant is not a UUID: {e}")))?;
        Ok(Caller {
            inner: self.inner.clone(),
            who: Who::Worker {
                tenant,
                scope: Scope::new(scope),
            },
        })
    }
}

/// Who a [`Caller`] acts as.
enum Who {
    User(Map<String, Value>),
    Worker {
        tenant: Option<TenantId>,
        scope: Scope,
    },
}

/// A [`Client`] acting as one user, or as the worker of one Scope.
#[napi]
pub struct Caller {
    inner: Arc<Inner>,
    who: Who,
}

/// Runs one operation on the Store and the Pipeline.
async fn execute(
    inner: &Inner,
    who: &Who,
    operation: &str,
    request: Value,
) -> std::result::Result<Value, ApiError> {
    let caller = match who {
        Who::User(claims) => inner.store.as_user(claims.clone()),
        Who::Worker { tenant, scope } => inner.store.as_worker(*tenant, scope.clone(), None),
    };
    let c = &caller;
    let p = &inner.pipeline;
    // A body the request type refuses is `invalid_request`, as the server
    // answers it.
    macro_rules! run {
        ($f:path, $($before:expr),*) => {{
            let request = serde_json::from_value(request)
                .map_err(|e| ApiError::InvalidRequest(e.to_string()))?;
            serde_json::to_value($f($($before,)* &request).await?)
        }};
    }
    let body = match operation {
        api::ADD_EPISODE => run!(api::add_episode, p, c),
        api::GET_AS_OF => run!(api::get_as_of, c),
        api::CONTEXT => run!(api::context, p, c),
        api::MAINTAIN => run!(api::maintain, p, c),
        api::RUN_QUEUE => run!(api::run_queue, p, c),
        api::COUNT_DUE => run!(api::count_due, c),
        api::TRAVERSE => run!(api::traverse, c),
        api::SEARCH => run!(api::search, c),
        api::CITATIONS => run!(api::citations, c),
        api::LIST_NODE_EPISODES => run!(api::list_node_episodes, c),
        api::RETRACT_EPISODE => run!(api::retract_episode, c),
        api::ERASE_EPISODE => run!(api::erase_episode, c),
        api::ERASE_NODE => run!(api::erase_node, c),
        api::ERASE_EDGE => run!(api::erase_edge, c),
        api::ERASE_SCOPE => run!(api::erase_scope, c),
        api::REGISTER_KIND => run!(api::register_kind, c),
        api::READ_KIND => run!(api::read_kind, c),
        other => {
            return Err(ApiError::InvalidRequest(format!(
                "there is no operation {other}"
            )));
        }
    };
    Ok(body.expect("a response serializes"))
}

#[napi]
impl Caller {
    /// Runs `operation` with `request`, the body the HTTP route takes.
    /// Settles with `{ ok: <response> }` or `{ error: <code>, message }`:
    /// napi-rs rejects an async call with a fixed `code`, so `index.js`
    /// turns the second into a rejected `GnomonError`.
    #[napi(ts_return_type = "Promise<{ ok: any } | { error: string; message: string }>")]
    pub async fn call(&self, operation: String, request: Value) -> Result<Value> {
        let outcome = execute(&self.inner, &self.who, &operation, request).await;
        Ok(match outcome {
            Ok(body) => json!({ "ok": body }),
            Err(e) => json!({ "error": e.code().as_str(), "message": e.to_string() }),
        })
    }
}
