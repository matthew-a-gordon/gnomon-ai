//! `Client`, which holds the Store and the Pipeline, and `Caller`, which runs
//! calls as one user or as the worker of one Scope.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use gnomon::api::{self, ApiError};
use gnomon::callback::{
    CallbackEmbedder, CallbackModel, CallbackReranker, DEFAULT_DEADLINE, DEFAULT_EMBED_BATCH,
};
use gnomon::config::{Config, process_env};
use gnomon::model::Models;
use gnomon::pipeline::{Ontology, Pipeline};
use gnomon::{Scope, Store, TenantId};
use pyo3::exceptions::{PyRuntimeError, PyTypeError, PyValueError};
use pyo3::inspect::PyStaticExpr;
use pyo3::prelude::*;
use pyo3::types::PyDict;
use pyo3_async_runtimes::tokio::{future_into_py, get_runtime};
use serde_json::{Map, Value, json};

use crate::callbacks::PyCallback;
use crate::errors::to_py_err;
use crate::hints::{
    Awaitable, ConfigSource, ContextFormat, Count, Direction, EmbedderFunction, Flag, JSON_OBJECT,
    JsonObject, ModelFunction, NumberMap, Numbers, RerankerFunction, Text, TextMap, Texts, TlsMode,
};

/// The variable that holds the connection string when `database_url` is not
/// given. The configuration's environment overlay would read it as a setting,
/// so [`settings`] leaves it out of the overlay.
const DATABASE_URL_VAR: &str = "GNOMON_DATABASE_URL";

/// What a call needs: the Store and the Pipeline. A `Client` and every
/// `Caller` made from it share one.
struct Inner {
    store: Store,
    pipeline: Pipeline,
    /// Whether a role is a Python function, whose coroutines a sync call
    /// needs an event loop for.
    callbacks: bool,
}

/// A response body as a plain Python value: the JSON it is, parsed by
/// `json.loads`.
pub(crate) struct Json(pub(crate) Value);

impl<'py> IntoPyObject<'py> for Json {
    type Target = PyAny;
    type Output = Bound<'py, PyAny>;
    type Error = PyErr;
    const OUTPUT_TYPE: PyStaticExpr = JSON_OBJECT;

    fn into_pyobject(self, py: Python<'py>) -> PyResult<Self::Output> {
        let text = serde_json::to_string(&self.0).expect("a JSON value serializes");
        py.import("json")?.call_method1("loads", (text,))
    }
}

/// A Python value as JSON, through `json.dumps`, so a `dict` of plain values
/// is all a request needs.
pub(crate) fn to_json(value: &Bound<'_, PyAny>) -> PyResult<Value> {
    let text: String = value
        .py()
        .import("json")?
        .call_method1("dumps", (value,))?
        .extract()?;
    serde_json::from_str(&text).map_err(|e| PyValueError::new_err(e.to_string()))
}

/// The configuration, from a file path, a dict or the environment alone,
/// with `GNOMON_*` variables laid over it.
fn settings(config: Option<&Bound<'_, PyAny>>) -> PyResult<Config> {
    let env = process_env()
        .map_err(|e| PyValueError::new_err(e.to_string()))?
        .into_iter()
        .filter(|(name, _)| name != DATABASE_URL_VAR);
    let loaded = match config {
        None => Config::from_value(json!({}), env),
        Some(c) if c.is_instance_of::<PyDict>() => Config::from_value(to_json(c)?, env),
        Some(path) => {
            let path: String = path
                .py()
                .import("os")?
                .call_method1("fspath", (path,))?
                .extract()
                .map_err(|_| PyTypeError::new_err("config must be a file path, a dict or None"))?;
            let toml = std::fs::read_to_string(&path)
                .map_err(|e| PyValueError::new_err(format!("{path} cannot be read: {e}")))?;
            Config::from_toml(&toml, env)
        }
    };
    loaded.map_err(|e| PyValueError::new_err(e.to_string()))
}

/// One client per process, made at module scope. Creating it reads the
/// configuration and opens no connection and starts no task.
#[pyclass(frozen, module = "gnomon")]
pub struct Client {
    inner: Arc<Inner>,
}

#[pymethods]
impl Client {
    /// `config` is the path of a TOML file, a dict, or `None` for the
    /// environment alone; `GNOMON_*` variables are laid over a file or dict.
    /// The connection string is `database_url`, else `GNOMON_DATABASE_URL`.
    /// The pool's settings are the configuration's `pool` section, and it
    /// keeps at most 2 connections unless `pool.max` says otherwise
    /// (ADR-0016).
    ///
    /// `model`, `embedder` and `reranker` replace a role with an async
    /// function, in place of the configuration's `models` entry (#59):
    ///
    /// - `model(request)` gets `{"role", "instructions", "messages":
    ///   [{"author", "text"}], "schema"}` and returns the reply's JSON text,
    ///   or `{"text": ..., "usage": ...}`. It serves both chat roles.
    /// - `embedder(texts, kind)` gets a list of texts and `"document"` or
    ///   `"query"`, and returns one vector for each text. It gets at most
    ///   `embedder_max_batch` texts at once (default 64).
    /// - `reranker(query, documents)` returns `[{"index", "score"}]`.
    ///
    /// Raise `ModelRefused` for a refusal, which is not retried. An error
    /// with an HTTP status in `status_code` or `status` is retried after 429
    /// or 5xx only; any other error is retried as a network error. Each call
    /// is cut off after `callback_deadline` seconds (default 120).
    #[new]
    #[pyo3(signature = (
        config = None, *, database_url = None, tls = TlsMode::Verify, model = None,
        embedder = None, reranker = None, embedder_max_batch = None, callback_deadline = None
    ))]
    #[allow(clippy::too_many_arguments)]
    fn new(
        config: Option<ConfigSource<'_>>,
        database_url: Option<String>,
        tls: TlsMode,
        model: Option<ModelFunction<'_>>,
        embedder: Option<EmbedderFunction<'_>>,
        reranker: Option<RerankerFunction<'_>>,
        embedder_max_batch: Option<usize>,
        callback_deadline: Option<f64>,
    ) -> PyResult<Client> {
        let deadline = match callback_deadline {
            None => DEFAULT_DEADLINE,
            Some(seconds) => Duration::try_from_secs_f64(seconds)
                .ok()
                .filter(|d| !d.is_zero())
                .ok_or_else(|| {
                    PyValueError::new_err("callback_deadline must be a positive number of seconds")
                })?,
        };
        let max_batch = match embedder_max_batch {
            None => DEFAULT_EMBED_BATCH,
            Some(n) => NonZeroUsize::new(n)
                .ok_or_else(|| PyValueError::new_err("embedder_max_batch must be at least 1"))?,
        };
        let config = settings(config.as_ref().map(|c| &c.0))?;
        let url = database_url
            .or_else(|| std::env::var(DATABASE_URL_VAR).ok())
            .ok_or_else(|| {
                PyValueError::new_err(format!(
                    "no database: pass database_url or set {DATABASE_URL_VAR}"
                ))
            })?;
        let key = |name: &str| std::env::var(name).ok();
        let bad = |e: gnomon::config::ConfigError| PyValueError::new_err(e.to_string());
        let callbacks = model.is_some() || embedder.is_some() || reranker.is_some();
        let models = match model {
            Some(model) => {
                let client = Arc::new(CallbackModel::new(PyCallback::of(&model.0)?, deadline));
                Models::new(client.clone(), client).with_call_roles(config.models.calls.clone())
            }
            None => Models::from_config(&config.models, key).map_err(bad)?,
        };
        let mut pipeline =
            Pipeline::new(models, Ontology::default()).with_config(&config.pipeline.binding());
        if let Some(embedder) = embedder {
            let callback = PyCallback::of(&embedder.0)?;
            pipeline = pipeline.with_embedder(Arc::new(CallbackEmbedder::new(
                callback, deadline, max_batch,
            )));
        } else if let Some(embedder) = &config.models.embedder {
            pipeline = pipeline.with_embedder(gnomon::embed::embedder(embedder, key).map_err(bad)?);
        }
        if let Some(reranker) = reranker {
            let callback = PyCallback::of(&reranker.0)?;
            pipeline = pipeline.with_reranker(Arc::new(CallbackReranker::new(callback, deadline)));
        } else if let Some(reranker) = &config.models.reranker {
            pipeline =
                pipeline.with_reranker(gnomon::rerank::reranker(reranker, key).map_err(bad)?);
        }
        let options = config.pool.binding_options().tls(tls.into());
        // `Store::connect` opens no connection: the pool is lazy.
        let store = get_runtime()
            .block_on(Store::connect(&url, &options))
            .map_err(|e| to_py_err(&ApiError::Store(e)))?;
        Ok(Client {
            inner: Arc::new(Inner {
                store,
                pipeline,
                callbacks,
            }),
        })
    }

    /// A caller that runs each call as the user `claims` names, under
    /// row-level security. `claims` are the verified claims of the user, such
    /// as the claims of a JWT that the application has checked.
    fn as_user(&self, claims: JsonObject<'_>) -> PyResult<Caller> {
        let Value::Object(claims) = to_json(&claims.0)? else {
            return Err(PyTypeError::new_err("claims must be a dict"));
        };
        Ok(Caller {
            inner: self.inner.clone(),
            who: Who::User(claims),
        })
    }

    /// A caller that runs the queue (`run_queue`, `count_due`) in one Tenant
    /// and Scope, as `gnomon_worker`. A `tenant` of `None` is the default
    /// Tenant of a single-tenant deployment. `user` is the person a
    /// background job works for, if any: an Episode the worker records names
    /// them in `recorded_by`, which is null without one.
    #[pyo3(signature = (tenant, scope, user = None))]
    fn as_worker(
        &self,
        tenant: Option<String>,
        scope: String,
        user: Option<String>,
    ) -> PyResult<Caller> {
        let tenant = tenant
            .map(|t| t.parse().map(TenantId))
            .transpose()
            .map_err(|e| PyValueError::new_err(format!("tenant is not a UUID: {e}")))?;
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
#[derive(Clone)]
enum Who {
    User(Map<String, Value>),
    Worker {
        tenant: Option<TenantId>,
        scope: Scope,
        user: Option<String>,
    },
}

/// A [`Client`] acting as one user, or as the worker of one Scope. Every
/// call has an async form, which returns an awaitable, and a sync form with
/// the suffix `_sync`. Both take the fields of the operation's request as
/// keyword arguments, the required ones also by position, and return the
/// response as a dict.
#[pyclass(frozen, module = "gnomon")]
pub struct Caller {
    inner: Arc<Inner>,
    who: Who,
}

/// Runs one operation on the Store and the Pipeline.
async fn execute(
    inner: Arc<Inner>,
    who: Who,
    operation: &'static str,
    request: Value,
) -> Result<Value, ApiError> {
    let caller = match who {
        Who::User(claims) => inner.store.as_user(claims),
        Who::Worker {
            tenant,
            scope,
            user,
        } => inner.store.as_worker(tenant, scope, user.as_deref()),
    };
    api::call(&inner.pipeline, &caller, operation, request).await
}

/// A request body from the arguments a method was given. An argument left
/// out, or given as `None`, is left out of the body, so the request type's
/// default applies.
fn request(fields: &[(&str, Option<&Bound<'_, PyAny>>)]) -> PyResult<Value> {
    let mut body = Map::new();
    for (name, value) in fields {
        if let Some(value) = value
            && !value.is_none()
        {
            body.insert((*name).to_owned(), to_json(value)?);
        }
    }
    Ok(Value::Object(body))
}

/// The awaitable of one operation. Dropping it, as cancelling the awaiting
/// task does, drops the Rust future, which stops its work.
fn start<'py>(
    py: Python<'py>,
    caller: &Caller,
    operation: &'static str,
    request: Value,
) -> PyResult<Bound<'py, PyAny>> {
    let call = execute(caller.inner.clone(), caller.who.clone(), operation, request);
    future_into_py(py, async move {
        call.await.map(Json).map_err(|e| to_py_err(&e))
    })
}

/// Runs one operation to its end on the binding's runtime, with the GIL
/// released, for a plain script. It refuses to run in a thread that has a
/// running event loop, because it would block the loop: use the async form
/// there. When a role is a Python function, the call runs on an event loop
/// of its own, made for it and closed after it, where the function's
/// coroutines run.
fn finish(
    py: Python<'_>,
    caller: &Caller,
    operation: &'static str,
    request: Value,
) -> PyResult<Json> {
    if py
        .import("asyncio")?
        .call_method0("get_running_loop")
        .is_ok()
    {
        return Err(PyRuntimeError::new_err(
            "a sync call would block the running event loop: await the async form instead",
        ));
    }
    let call = execute(caller.inner.clone(), caller.who.clone(), operation, request);
    if caller.inner.callbacks {
        return pyo3_async_runtimes::tokio::run(py, async move {
            call.await.map(Json).map_err(|e| to_py_err(&e))
        });
    }
    let runtime = get_runtime();
    py.detach(|| runtime.block_on(call))
        .map(Json)
        .map_err(|e| to_py_err(&e))
}

/// The methods of [`Caller`]: for each operation, an async method and its
/// `_sync` twin. `required` arguments may be given by position; `optional`
/// ones are keyword-only and default to `None`. Each argument is the request
/// field of the same name, so a value the request type refuses fails with
/// `InvalidRequestError`, as the server answers it.
///
/// An argument's type is one of the wrappers of [`crate::hints`]: it holds
/// the value for `json.dumps` and names the Python type for the stub.
macro_rules! operations {
    ($(
        $(#[doc = $doc:expr])*
        $method:ident, $sync:ident = $operation:path;
        required($($required:ident: $rty:ident),*);
        optional($($optional:ident: $oty:ident),*);
    )*) => {
        #[pymethods]
        impl Caller {
            $(
                $(#[doc = $doc])*
                #[pyo3(signature = ($($required,)* *, $($optional = None),*))]
                #[allow(clippy::too_many_arguments)]
                fn $method<'py>(
                    &self,
                    py: Python<'py>,
                    $($required: $rty<'py>,)*
                    $($optional: Option<$oty<'py>>,)*
                ) -> PyResult<Awaitable<'py>> {
                    let body = request(&[
                        $((stringify!($required), Some(&$required.0)),)*
                        $((stringify!($optional), $optional.as_ref().map(|a| &a.0)),)*
                    ])?;
                    start(py, self, $operation, body).map(Awaitable)
                }

                #[doc = concat!("The sync form of `", stringify!($method), "`, for a plain script.")]
                #[pyo3(signature = ($($required,)* *, $($optional = None),*))]
                #[allow(clippy::too_many_arguments)]
                fn $sync<'py>(
                    &self,
                    py: Python<'py>,
                    $($required: $rty<'py>,)*
                    $($optional: Option<$oty<'py>>,)*
                ) -> PyResult<Json> {
                    let body = request(&[
                        $((stringify!($required), Some(&$required.0)),)*
                        $((stringify!($optional), $optional.as_ref().map(|a| &a.0)),)*
                    ])?;
                    finish(py, self, $operation, body)
                }
            )*
        }
    };
}

// The Pipeline calls come first: they are the entry point (ADR-0016). The
// Store calls follow.
operations! {
    /// Stores an Episode and runs its stages. `wait` defaults to true: the
    /// call returns when every stage has run. With `wait=False` it returns
    /// once the Episode is stored and `run_queue` runs the stages.
    add_episode, add_episode_sync = api::ADD_EPISODE;
    required(scope: Text, content: Text, reference_time: Text);
    optional(tenant: Text, authority: Count, episode_id: Text, wait: Flag, background: Texts);

    /// Repairs a Scope: fills the Sentences, embeddings, Node summaries and
    /// Communities that are missing or stale, as of `valid_at` (default now).
    /// It stops with `UnavailableError` once `deadline_ms` passes.
    maintain, maintain_sync = api::MAINTAIN;
    required(scope: Text);
    optional(tenant: Text, valid_at: Text, deadline_ms: Count);

    /// The rows the caller may read that answer `query`, within a token
    /// budget, as of a valid time and a known time, with the rows rendered as
    /// `text` for a model's context.
    context, context_sync = api::CONTEXT;
    required(query: Text);
    optional(tenant: Text, valid_at: Text, known_at: Text, limit: Count, max_tokens: Count, center_nodes: Texts, include_citations: Flag, format: ContextFormat);

    /// Runs queued stages until the queue is empty, `deadline_ms` passes or
    /// `max_stages` have run. Call it on a caller from `Client.as_worker`.
    /// A stage still running at the deadline gets the `pipeline.queue_grace`
    /// setting to finish, then is abandoned, and another worker finishes it
    /// once its lease ends. In a binding it is 0 unless set, so the call
    /// returns by its deadline.
    run_queue, run_queue_sync = api::RUN_QUEUE;
    required();
    optional(tenant: Text, deadline_ms: Count, max_stages: Count);

    /// How many stages and Maintain runs are due in the worker's Scope.
    count_due, count_due_sync = api::COUNT_DUE;
    required();
    optional(tenant: Text);

    /// Reads an Episode, a Node or an Edge as of a valid time and a known
    /// time. `target` is `{"type": "episode" | "node" | "edge", "id": ...}`.
    get_as_of, get_as_of_sync = api::GET_AS_OF;
    required(target: TextMap);
    optional(tenant: Text, valid_at: Text, known_at: Text);

    /// The Edges from and to a Node, a page at a time: pass the
    /// `next_cursor` of one page as the `cursor` of the next.
    traverse, traverse_sync = api::TRAVERSE;
    required(node_id: Text);
    optional(tenant: Text, direction: Direction, kinds: Texts, valid_at: Text, known_at: Text, limit: Count, cursor: Text);

    /// Searches the graph by `text`, an `embedding`, or `seeds` and their
    /// neighbourhood, with the signals weighted by `weights`.
    search, search_sync = api::SEARCH;
    required();
    optional(tenant: Text, text: Text, embedding: Numbers, valid_at: Text, known_at: Text, seeds: Texts, depth: Count, weights: NumberMap, limit: Count);

    /// The Episodes a Node or Edge Version cites, a page at a time.
    citations, citations_sync = api::CITATIONS;
    required(version_id: Text);
    optional(tenant: Text, limit: Count, cursor: Text);

    /// The Episodes that mention a Node, a page at a time.
    list_node_episodes, list_node_episodes_sync = api::LIST_NODE_EPISODES;
    required(node_id: Text);
    optional(tenant: Text, limit: Count, cursor: Text);

    /// Retracts an Episode: it stays in history, and what only it supported
    /// stops being believed from now on.
    retract_episode, retract_episode_sync = api::RETRACT_EPISODE;
    required(episode_id: Text);
    optional(tenant: Text);

    /// Erases an Episode and everything only it supported. Fails with
    /// `ForbiddenError` unless the deployment granted Erasure.
    erase_episode, erase_episode_sync = api::ERASE_EPISODE;
    required(episode_id: Text);
    optional(tenant: Text);

    /// Erases a Node, its Versions and its Edges. Needs the Erasure grant.
    erase_node, erase_node_sync = api::ERASE_NODE;
    required(node_id: Text);
    optional(tenant: Text);

    /// Erases an Edge and its Versions. Needs the Erasure grant.
    erase_edge, erase_edge_sync = api::ERASE_EDGE;
    required(edge_id: Text);
    optional(tenant: Text);

    /// Erases a whole Scope. Needs the Erasure grant.
    erase_scope, erase_scope_sync = api::ERASE_SCOPE;
    required(scope: Text);
    optional(tenant: Text);

    /// Registers a Node or Edge Kind. `of` is `{"type": "node"}`, or
    /// `{"type": "edge", "source": [...], "target": [...]}`. Fails with
    /// `ForbiddenError` unless the deployment granted Kind registration.
    register_kind, register_kind_sync = api::REGISTER_KIND;
    required(name: Text, of: JsonObject);
    optional(tenant: Text, parent: Text, properties: JsonObject, search: Texts);

    /// Reads a Kind by name.
    read_kind, read_kind_sync = api::READ_KIND;
    required(name: Text);
    optional(tenant: Text);

    /// The JSON Schema of every Kind the Tenant registered, flattened with
    /// its ancestors: `{"kinds": [{"name", "of", "schema"}, ...]}`. A
    /// consumer runs its own generator over the schemas.
    kind_schemas, kind_schemas_sync = api::KIND_SCHEMAS;
    required();
    optional(tenant: Text);
}
