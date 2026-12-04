//! `Client`, which holds the Store and the Pipeline, and `Caller`, which runs
//! calls as one user.

use std::future::Future;
use std::sync::Arc;

use gnomon::api::{self, ApiError};
use gnomon::config::{Config, process_env};
use gnomon::pipeline::{Ontology, Pipeline};
use gnomon::{ConnectOptions, Store, Tls};
use pyo3::exceptions::{PyRuntimeError, PyTypeError, PyValueError};
use pyo3::prelude::*;
use pyo3::types::PyDict;
use pyo3_async_runtimes::tokio::{future_into_py, get_runtime};
use serde_json::{Map, Value, json};

use crate::errors::to_py_err;

/// The variable that holds the connection string when `database_url` is not
/// given. The configuration's environment overlay would read it as a setting,
/// so [`settings`] leaves it out of the overlay.
const DATABASE_URL_VAR: &str = "GNOMON_DATABASE_URL";

/// The bindings keep at most 2 connections by default (ADR-0016), so many
/// concurrent function instances do not exhaust a pooler.
const DEFAULT_MAX_CONNECTIONS: usize = 2;

/// What a call needs: the Store and the Pipeline. A `Client` and every
/// `Caller` made from it share one.
struct Inner {
    store: Store,
    pipeline: Pipeline,
}

/// A response body as a plain Python value: the JSON it is, parsed by
/// `json.loads`.
struct Json(Value);

impl<'py> IntoPyObject<'py> for Json {
    type Target = PyAny;
    type Output = Bound<'py, PyAny>;
    type Error = PyErr;

    fn into_pyobject(self, py: Python<'py>) -> PyResult<Self::Output> {
        let text = serde_json::to_string(&self.0).expect("a JSON value serializes");
        py.import("json")?.call_method1("loads", (text,))
    }
}

/// A Python value as JSON, through `json.dumps`, so a `dict` of plain values
/// is all a request needs.
fn to_json(value: &Bound<'_, PyAny>) -> PyResult<Value> {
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

/// How the Store uses TLS: `"verify"` checks the server's certificate
/// against the platform's roots, and is the default.
fn tls(name: &str) -> PyResult<Tls> {
    match name {
        "verify" => Ok(Tls::platform_roots()),
        "unverified" => Ok(Tls::unverified()),
        "plaintext" => Ok(Tls::plaintext()),
        other => Err(PyValueError::new_err(format!(
            "tls must be \"verify\", \"unverified\" or \"plaintext\", not {other:?}"
        ))),
    }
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
    #[new]
    #[pyo3(signature = (config = None, *, database_url = None, max_connections = DEFAULT_MAX_CONNECTIONS, tls = "verify"))]
    fn new(
        config: Option<&Bound<'_, PyAny>>,
        database_url: Option<String>,
        max_connections: usize,
        tls: &str,
    ) -> PyResult<Client> {
        let config = settings(config)?;
        let url = database_url
            .or_else(|| std::env::var(DATABASE_URL_VAR).ok())
            .ok_or_else(|| {
                PyValueError::new_err(format!(
                    "no database: pass database_url or set {DATABASE_URL_VAR}"
                ))
            })?;
        let key = |name: &str| std::env::var(name).ok();
        let bad = |e: gnomon::config::ConfigError| PyValueError::new_err(e.to_string());
        let models = gnomon::model::Models::from_config(&config.models, key).map_err(bad)?;
        let mut pipeline = Pipeline::new(models, Ontology::default()).with_config(&config.pipeline);
        if let Some(embedder) = &config.models.embedder {
            pipeline = pipeline.with_embedder(gnomon::embed::embedder(embedder, key).map_err(bad)?);
        }
        if let Some(reranker) = &config.models.reranker {
            pipeline =
                pipeline.with_reranker(gnomon::rerank::reranker(reranker, key).map_err(bad)?);
        }
        let options = ConnectOptions::default()
            .tls(self::tls(tls)?)
            .max_connections(max_connections);
        // `Store::connect` opens no connection: the pool is lazy.
        let store = get_runtime()
            .block_on(Store::connect(&url, &options))
            .map_err(|e| to_py_err(&ApiError::Store(e)))?;
        Ok(Client {
            inner: Arc::new(Inner { store, pipeline }),
        })
    }

    /// A caller that runs each call as the user `claims` names, under
    /// row-level security. `claims` are the verified claims of the user, such
    /// as the claims of a JWT that the application has checked.
    fn as_user(&self, claims: &Bound<'_, PyAny>) -> PyResult<Caller> {
        let Value::Object(claims) = to_json(claims)? else {
            return Err(PyTypeError::new_err("claims must be a dict"));
        };
        Ok(Caller {
            inner: self.inner.clone(),
            claims,
        })
    }
}

/// A [`Client`] acting as one user. Every call has an async form, which
/// returns an awaitable, and a sync form with the suffix `_sync`.
#[pyclass(frozen, module = "gnomon")]
pub struct Caller {
    inner: Arc<Inner>,
    claims: Map<String, Value>,
}

/// Runs one operation on the Store and the Pipeline.
async fn execute(
    inner: Arc<Inner>,
    claims: Map<String, Value>,
    operation: &'static str,
    request: Value,
) -> Result<Value, ApiError> {
    fn read<T: for<'de> serde::Deserialize<'de>>(request: Value) -> Result<T, ApiError> {
        serde_json::from_value(request).map_err(|e| ApiError::InvalidRequest(e.to_string()))
    }
    let caller = inner.store.as_user(claims);
    let body = match operation {
        api::ADD_EPISODE => {
            let response = api::add_episode(&inner.pipeline, &caller, &read(request)?).await?;
            serde_json::to_value(response)
        }
        api::GET_AS_OF => serde_json::to_value(api::get_as_of(&caller, &read(request)?).await?),
        other => unreachable!("the binding has no operation {other}"),
    };
    Ok(body.expect("a response serializes"))
}

/// The request body of `add_episode`: the arguments the call was given.
#[allow(clippy::too_many_arguments)]
fn add_episode_request(
    scope: String,
    content: String,
    reference_time: String,
    tenant: Option<String>,
    authority: Option<i32>,
    episode_id: Option<String>,
    wait: bool,
    background: Option<Vec<String>>,
) -> Value {
    let mut request = json!({
        "scope": scope, "content": content, "reference_time": reference_time, "wait": wait,
    });
    let fields = request.as_object_mut().expect("an object");
    for (name, value) in [
        ("tenant", tenant.map(Value::from)),
        ("authority", authority.map(Value::from)),
        ("episode_id", episode_id.map(Value::from)),
        ("background", background.map(Value::from)),
    ] {
        if let Some(value) = value {
            fields.insert(name.to_owned(), value);
        }
    }
    request
}

/// The request body of `get_as_of`.
fn get_as_of_request(
    target: &Bound<'_, PyAny>,
    tenant: Option<String>,
    known_at: Option<String>,
) -> PyResult<Value> {
    let mut request = json!({ "target": to_json(target)? });
    let fields = request.as_object_mut().expect("an object");
    for (name, value) in [("tenant", tenant), ("known_at", known_at)] {
        if let Some(value) = value {
            fields.insert(name.to_owned(), Value::from(value));
        }
    }
    Ok(request)
}

/// The awaitable of one operation. Dropping it, as cancelling the awaiting
/// task does, drops the Rust future, which stops its work.
fn start<'py>(
    py: Python<'py>,
    caller: &Caller,
    operation: &'static str,
    request: Value,
) -> PyResult<Bound<'py, PyAny>> {
    let call = execute(
        caller.inner.clone(),
        caller.claims.clone(),
        operation,
        request,
    );
    future_into_py(py, async move {
        call.await.map(Json).map_err(|e| to_py_err(&e))
    })
}

/// Runs `call` to its end on the binding's runtime, with the GIL released, for
/// a plain script. It refuses to run in a thread that has a running event
/// loop, because it would block the loop: use the async form there.
fn block_on(
    py: Python<'_>,
    call: impl Future<Output = Result<Value, ApiError>> + Send,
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
    let runtime = get_runtime();
    py.detach(|| runtime.block_on(call))
        .map(Json)
        .map_err(|e| to_py_err(&e))
}

#[pymethods]
impl Caller {
    /// Stores an Episode and runs its stages. Returns the `add_episode`
    /// response as a dict. `wait` defaults to true.
    #[pyo3(signature = (scope, content, reference_time, *, tenant = None, authority = None, episode_id = None, wait = true, background = None))]
    #[allow(clippy::too_many_arguments)]
    fn add_episode<'py>(
        &self,
        py: Python<'py>,
        scope: String,
        content: String,
        reference_time: String,
        tenant: Option<String>,
        authority: Option<i32>,
        episode_id: Option<String>,
        wait: bool,
        background: Option<Vec<String>>,
    ) -> PyResult<Bound<'py, PyAny>> {
        let request = add_episode_request(
            scope,
            content,
            reference_time,
            tenant,
            authority,
            episode_id,
            wait,
            background,
        );
        start(py, self, api::ADD_EPISODE, request)
    }

    /// [`add_episode`](Self::add_episode) for a plain script.
    #[pyo3(signature = (scope, content, reference_time, *, tenant = None, authority = None, episode_id = None, wait = true, background = None))]
    #[allow(clippy::too_many_arguments)]
    fn add_episode_sync(
        &self,
        py: Python<'_>,
        scope: String,
        content: String,
        reference_time: String,
        tenant: Option<String>,
        authority: Option<i32>,
        episode_id: Option<String>,
        wait: bool,
        background: Option<Vec<String>>,
    ) -> PyResult<Json> {
        let request = add_episode_request(
            scope,
            content,
            reference_time,
            tenant,
            authority,
            episode_id,
            wait,
            background,
        );
        let call = execute(
            self.inner.clone(),
            self.claims.clone(),
            api::ADD_EPISODE,
            request,
        );
        block_on(py, call)
    }

    /// Reads as of what gnomon believed at `known_at`. `target` is
    /// `{"type": "episode", "id": ...}`. Returns the `get_as_of` response as
    /// a dict.
    #[pyo3(signature = (target, *, tenant = None, known_at = None))]
    fn get_as_of<'py>(
        &self,
        py: Python<'py>,
        target: &Bound<'py, PyAny>,
        tenant: Option<String>,
        known_at: Option<String>,
    ) -> PyResult<Bound<'py, PyAny>> {
        start(
            py,
            self,
            api::GET_AS_OF,
            get_as_of_request(target, tenant, known_at)?,
        )
    }

    /// [`get_as_of`](Self::get_as_of) for a plain script.
    #[pyo3(signature = (target, *, tenant = None, known_at = None))]
    fn get_as_of_sync(
        &self,
        py: Python<'_>,
        target: &Bound<'_, PyAny>,
        tenant: Option<String>,
        known_at: Option<String>,
    ) -> PyResult<Json> {
        let request = get_as_of_request(target, tenant, known_at)?;
        let call = execute(
            self.inner.clone(),
            self.claims.clone(),
            api::GET_AS_OF,
            request,
        );
        block_on(py, call)
    }
}
