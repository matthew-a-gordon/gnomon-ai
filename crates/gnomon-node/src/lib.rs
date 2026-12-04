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

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use gnomon::api::{self, ApiError, ErrorCode};
use gnomon::callback::{
    Callback, CallbackEmbedder, CallbackError, CallbackFuture, CallbackModel, CallbackReranker,
    DEFAULT_DEADLINE, DEFAULT_EMBED_BATCH,
};
use gnomon::config::{Config, ConfigError, process_env};
use gnomon::model::Models;
use gnomon::pipeline::{Ontology, Pipeline};
use gnomon::{Scope, Store, TenantId, Tls};
use napi::bindgen_prelude::{Promise, block_on};
use napi::threadsafe_function::ThreadsafeFunction;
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

/// Every operation, in the documented order, so that a test can check the
/// methods in `index.js` against the core's list.
#[napi]
pub fn operations() -> Vec<&'static str> {
    api::OPERATIONS.to_vec()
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

/// A JS function a role calls (#59). `index.js` wraps the consumer's async
/// function in one that takes the arguments as an array and settles with
/// `{ ok: <result> }` or `{ error: { status } | { refused } | { notJson } |
/// { name } }`, so that it never rejects. The function is weak: it does not
/// keep Node running.
type JsFunction = ThreadsafeFunction<Value, Promise<Value>, Value, Status, false, true>;

/// How the Client connects, beside its configuration, and the roles that
/// are JS functions.
#[napi(object, object_to_js = false)]
pub struct ClientOptions {
    /// The connection string. Left out, it is `GNOMON_DATABASE_URL`.
    pub database_url: Option<String>,
    /// `"verify"` (the default) checks the server's certificate against the
    /// platform's roots; `"unverified"` and `"plaintext"` are for tests.
    pub tls: Option<String>,
    /// The chat model, for both roles, in place of `models.main` and
    /// `models.small`. Its arguments are `[request]`.
    #[napi(ts_type = "(args: any[]) => Promise<any>")]
    pub model: Option<JsFunction>,
    /// The embedder, in place of `models.embedder`. Its arguments are
    /// `[texts, kind]`.
    #[napi(ts_type = "(args: any[]) => Promise<any>")]
    pub embedder: Option<JsFunction>,
    /// The reranker, in place of `models.reranker`. Its arguments are
    /// `[query, documents]`.
    #[napi(ts_type = "(args: any[]) => Promise<any>")]
    pub reranker: Option<JsFunction>,
    /// The most texts one embedder call gets. Left out, it is 64.
    pub embedder_max_batch: Option<u32>,
    /// How long a role's function may take before it is cut off, in
    /// milliseconds. Left out, it is 120000.
    pub callback_deadline_ms: Option<f64>,
}

/// A JS function as a [`Callback`].
struct JsCallback(Arc<JsFunction>);

impl Callback for JsCallback {
    fn call(&self, arguments: Vec<Value>) -> CallbackFuture {
        let function = self.0.clone();
        Box::pin(async move {
            // A rejection is the conversion of the result failing: the
            // wrapper in index.js catches what the function throws.
            let settled = function
                .call_async_catch(Value::Array(arguments))
                .await
                .map_err(|_| CallbackError::Raised("napi".to_owned()))?;
            let outcome = settled.await.map_err(|_| CallbackError::NotJson)?;
            outcome_of(outcome)
        })
    }
}

/// What the wrapper in `index.js` settled with.
fn outcome_of(mut outcome: Value) -> std::result::Result<Value, CallbackError> {
    if let Some(ok) = outcome.get_mut("ok") {
        return Ok(ok.take());
    }
    let error = &outcome["error"];
    if let Some(status) = error["status"].as_u64().and_then(|s| u16::try_from(s).ok()) {
        return Err(CallbackError::Status(status));
    }
    if let Some(reason) = error["refused"].as_str() {
        return Err(CallbackError::Refused(reason.to_owned()));
    }
    if error["notJson"] == true {
        return Err(CallbackError::NotJson);
    }
    let name = error["name"].as_str().unwrap_or("an error").to_owned();
    Err(CallbackError::Raised(name))
}

/// The roles a Client's options replace, and the deadline of each call.
struct Roles {
    model: Option<Arc<dyn Callback>>,
    embedder: Option<Arc<dyn Callback>>,
    reranker: Option<Arc<dyn Callback>>,
    max_batch: NonZeroUsize,
    deadline: Duration,
}

impl Roles {
    fn from_options(options: &mut ClientOptions) -> std::result::Result<Roles, Error<String>> {
        let wrap = |f: Option<JsFunction>| {
            f.map(|f| Arc::new(JsCallback(Arc::new(f))) as Arc<dyn Callback>)
        };
        let deadline = match options.callback_deadline_ms {
            None => DEFAULT_DEADLINE,
            Some(ms) => Duration::try_from_secs_f64(ms / 1000.0)
                .ok()
                .filter(|d| !d.is_zero())
                .ok_or_else(|| invalid_arg("callbackDeadlineMs must be a positive number"))?,
        };
        let max_batch = match options.embedder_max_batch {
            None => DEFAULT_EMBED_BATCH,
            Some(n) => NonZeroUsize::new(n as usize)
                .ok_or_else(|| invalid_arg("embedderMaxBatch must be at least 1"))?,
        };
        Ok(Roles {
            model: wrap(options.model.take()),
            embedder: wrap(options.embedder.take()),
            reranker: wrap(options.reranker.take()),
            max_batch,
            deadline,
        })
    }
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

/// The Pipeline the configuration describes, with the roles that are JS
/// functions in place of the configured ones.
fn pipeline(config: &Config, roles: Roles) -> std::result::Result<Pipeline, ConfigError> {
    let key = |name: &str| std::env::var(name).ok();
    let models = match roles.model {
        Some(model) => {
            let client = Arc::new(CallbackModel::new(model, roles.deadline));
            Models::new(client.clone(), client).with_call_roles(config.models.calls.clone())
        }
        None => Models::from_config(&config.models, key)?,
    };
    let mut pipeline =
        Pipeline::new(models, Ontology::default()).with_config(&config.pipeline.binding());
    if let Some(embedder) = roles.embedder {
        pipeline = pipeline.with_embedder(Arc::new(CallbackEmbedder::new(
            embedder,
            roles.deadline,
            roles.max_batch,
        )));
    } else if let Some(embedder) = &config.models.embedder {
        pipeline = pipeline.with_embedder(gnomon::embed::embedder(embedder, key)?);
    }
    if let Some(reranker) = roles.reranker {
        pipeline =
            pipeline.with_reranker(Arc::new(CallbackReranker::new(reranker, roles.deadline)));
    } else if let Some(reranker) = &config.models.reranker {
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
        let mut options = options.unwrap_or(ClientOptions {
            database_url: None,
            tls: None,
            model: None,
            embedder: None,
            reranker: None,
            embedder_max_batch: None,
            callback_deadline_ms: None,
        });
        let roles = Roles::from_options(&mut options)?;
        let config = settings(config)?;
        let url = options
            .database_url
            .or_else(|| std::env::var(DATABASE_URL_VAR).ok())
            .ok_or_else(|| {
                invalid_arg(format!(
                    "no database: pass databaseUrl or set {DATABASE_URL_VAR}"
                ))
            })?;
        let pipeline = pipeline(&config, roles).map_err(invalid_arg)?;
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
    /// Tenant of a single-tenant deployment. `user` is the person a
    /// background job works for, if any: an Episode the worker records names
    /// them in `recorded_by`, which is null without one.
    #[napi]
    pub fn as_worker(
        &self,
        tenant: Option<String>,
        scope: String,
        user: Option<String>,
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
                user,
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
        user: Option<String>,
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
        Who::Worker {
            tenant,
            scope,
            user,
        } => inner
            .store
            .as_worker(*tenant, scope.clone(), user.as_deref()),
    };
    // A body the request type refuses, or an operation that does not
    // exist, is `invalid_request`, as the server answers it.
    api::call(&inner.pipeline, &caller, operation, request).await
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
