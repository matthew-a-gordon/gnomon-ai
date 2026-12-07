//! Python async functions in place of the chat model, the embedder and the
//! reranker (#59, ADR-0016). [`PyCallback`] calls the function and reads
//! what it raised; `gnomon::callback` does the rest, the same for both
//! bindings.
//!
//! The function's coroutine runs on the event loop of the call that needs
//! it: the loop that awaits an async call, or the loop a sync call makes for
//! itself. Cancelling the awaiting task drops the Rust call, but not the
//! coroutine, which runs to its end with its result unread.

use std::sync::Arc;

use gnomon::callback::{Callback, CallbackError, CallbackFuture};
use pyo3::exceptions::PyException;
use pyo3::prelude::*;
use pyo3::types::PyTuple;
use serde_json::Value;

use crate::client::{Json, to_json};

/// Raise it in a model function to say the model refused. The Pipeline does
/// not retry a refusal, as it does not retry a vendor's.
#[pyclass(extends = PyException, subclass, module = "gnomon")]
pub struct ModelRefused {
    #[pyo3(get)]
    reason: String,
}

#[pymethods]
impl ModelRefused {
    #[new]
    #[pyo3(signature = (reason = String::new()))]
    fn new(reason: String) -> ModelRefused {
        ModelRefused { reason }
    }

    fn __str__(&self) -> String {
        self.reason.clone()
    }
}

/// A Python function as a [`Callback`]. It may be async, or return a plain
/// value.
pub struct PyCallback {
    function: Py<PyAny>,
}

impl PyCallback {
    /// The callback of `function`, which must be callable.
    pub fn of(function: &Bound<'_, PyAny>) -> PyResult<Arc<dyn Callback>> {
        if !function.is_callable() {
            return Err(pyo3::exceptions::PyTypeError::new_err(
                "a model, embedder or reranker must be an async function",
            ));
        }
        Ok(Arc::new(PyCallback {
            function: function.clone().unbind(),
        }))
    }
}

/// What a function raised, by the rules of `gnomon::callback`: a
/// `ModelRefused`, an error with an HTTP status in `status_code` or
/// `status` (as the OpenAI and Anthropic SDKs' errors have), or any other
/// error by its class's name.
fn raised(py: Python<'_>, error: PyErr) -> CallbackError {
    let value = error.value(py);
    if let Ok(refused) = value.cast::<ModelRefused>() {
        return CallbackError::Refused(refused.borrow().reason.clone());
    }
    for attribute in ["status_code", "status"] {
        if let Ok(status) = value.getattr(attribute).and_then(|s| s.extract::<u16>())
            && (100..600).contains(&status)
        {
            return CallbackError::Status(status);
        }
    }
    let name = error
        .get_type(py)
        .name()
        .map(|n| n.to_string())
        .unwrap_or_default();
    CallbackError::Raised(name)
}

/// What the function returned, as JSON.
fn result(value: &Bound<'_, PyAny>) -> Result<Value, CallbackError> {
    to_json(value).map_err(|_| CallbackError::NotJson)
}

enum Started<F> {
    Awaiting(F),
    Done(Result<Value, CallbackError>),
}

impl Callback for PyCallback {
    fn call(&self, arguments: Vec<Value>) -> CallbackFuture {
        let started = Python::attach(|py| {
            let call = || -> PyResult<_> {
                let arguments = arguments
                    .into_iter()
                    .map(|a| Json(a).into_pyobject(py))
                    .collect::<PyResult<Vec<_>>>()?;
                let returned = self.function.call1(py, PyTuple::new(py, arguments)?)?;
                let returned = returned.into_bound(py);
                if returned.hasattr("__await__")? {
                    // It runs on the loop of the task that made this call.
                    let locals = crate::runtime::current_locals(py)?;
                    Ok(Started::Awaiting(
                        pyo3_async_runtimes::into_future_with_locals(&locals, returned)?,
                    ))
                } else {
                    Ok(Started::Done(result(&returned)))
                }
            };
            call().unwrap_or_else(|e| Started::Done(Err(raised(py, e))))
        });
        Box::pin(async move {
            match started {
                Started::Done(done) => done,
                Started::Awaiting(awaiting) => {
                    let returned = awaiting.await;
                    Python::attach(|py| match returned {
                        Ok(value) => result(value.bind(py)),
                        Err(e) => Err(raised(py, e)),
                    })
                }
            }
        })
    }
}
