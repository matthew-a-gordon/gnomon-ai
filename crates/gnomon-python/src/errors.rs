//! The exceptions are Python classes, in `python/gnomon/errors.py`: one base
//! class, `GnomonError`, and one subclass for each stable error code
//! (ADR-0016, ADR-0017). Each carries the code as `code`.
//!
//! ADR-0016 asks for `#[pyclass(extends = PyException)]`. PyO3 refuses it at
//! the `abi3-py310` floor, because subclassing a native type through the
//! stable ABI needs Python 3.12. So Rust looks the class up by code and
//! raises an instance of it. [`codes`] gives the Python tests the list of
//! codes to check `errors.py` against.

use gnomon::api::{ApiError, ErrorCode};
use pyo3::prelude::*;

/// Every stable error code, in declaration order.
pub fn codes() -> Vec<&'static str> {
    ErrorCode::ALL.iter().map(|c| c.as_str()).collect()
}

/// The exception for `code`, which is `GnomonError` itself for a code that
/// `errors.py` has no class for.
fn exception(py: Python<'_>, code: &str, message: &str) -> PyResult<PyErr> {
    let errors = py.import("gnomon.errors")?;
    let class = errors.getattr("BY_CODE")?.get_item(code)?;
    Ok(PyErr::from_value(class.call1((message,))?))
}

/// The Python exception for an API error.
pub fn to_py_err(error: &ApiError) -> PyErr {
    Python::attach(|py| {
        exception(py, error.code().as_str(), &error.to_string()).unwrap_or_else(|e| e)
    })
}
