//! The exceptions: one base class, `GnomonError`, and one subclass for each
//! stable error code (ADR-0016, ADR-0017). Each is a Rust class that extends
//! Python's `Exception`, which the stable ABI allows from Python 3.12, the
//! wheel's floor. Each subclass carries its code as the class attribute
//! `code`, the string the HTTP API puts in the `code` of its problem details.
//!
//! The list below names a class for every [`ErrorCode`]. The match in
//! [`to_py_err`] has no wildcard, so a new code cannot ship without a class.

use gnomon::api::{ApiError, ErrorCode};
use pyo3::PyTypeInfo;
use pyo3::exceptions::PyException;
use pyo3::inspect::PyStaticExpr;
use pyo3::prelude::*;
use pyo3::types::PyType;
use pyo3::{type_hint_identifier, type_hint_subscript};

/// An error gnomon reports. `code` is the stable string, and `message` the
/// text the error was raised with.
#[pyclass(extends = PyException, subclass, module = "gnomon")]
pub struct GnomonError {
    #[pyo3(get)]
    message: String,
}

#[pymethods]
impl GnomonError {
    #[new]
    #[pyo3(signature = (message = String::new()))]
    fn new(message: String) -> GnomonError {
        GnomonError { message }
    }

    /// The code of an error that has no more particular class. Every code
    /// has one, so gnomon never raises `GnomonError` itself.
    ///
    /// This is a property and each subclass has a class attribute of the
    /// same name, so `ForbiddenError.code` and `error.code` both give the
    /// code. A class attribute here would be `Final` in the stub, and a
    /// subclass could not override it.
    #[getter]
    fn code(&self) -> &'static str {
        "unknown"
    }

    fn __str__(&self) -> String {
        self.message.clone()
    }

    fn __repr__(slf: &Bound<'_, Self>) -> PyResult<String> {
        let name = slf.get_type().name()?;
        Ok(format!("{name}({:?})", slf.borrow().message))
    }
}

/// The subclass of each code, and the function that maps a code to its
/// class.
macro_rules! exceptions {
    ($($variant:ident => $class:ident,)*) => {
        $(
            #[doc = concat!("The error with the code `", stringify!($variant), "`.")]
            #[pyclass(extends = GnomonError, subclass, module = "gnomon")]
            pub struct $class;

            #[pymethods]
            impl $class {
                #[new]
                #[pyo3(signature = (message = String::new()))]
                fn new(message: String) -> PyClassInitializer<Self> {
                    PyClassInitializer::from(GnomonError { message }).add_subclass($class)
                }

                #[classattr]
                fn code() -> &'static str {
                    ErrorCode::$variant.as_str()
                }
            }
        )*

        /// The class of `code`.
        fn class(py: Python<'_>, code: ErrorCode) -> Bound<'_, PyType> {
            match code {
                $(ErrorCode::$variant => py.get_type::<$class>(),)*
            }
        }
    };
}

exceptions! {
    SchemaVersion => SchemaVersionError,
    InvalidEmbeddingDimension => InvalidEmbeddingDimensionError,
    InvalidKind => InvalidKindError,
    KindConflict => KindConflictError,
    InvalidWrite => InvalidWriteError,
    TenantRequired => TenantRequiredError,
    TenantMismatch => TenantMismatchError,
    InvalidConnection => InvalidConnectionError,
    StageClaimLost => StageClaimLostError,
    Forbidden => ForbiddenError,
    Conflict => ConflictError,
    Unavailable => UnavailableError,
    RolledBack => RolledBackError,
    Database => DatabaseError,
    EpisodeIdReused => EpisodeIdReusedError,
    BackgroundUnreadable => BackgroundUnreadableError,
    BackgroundOtherScope => BackgroundOtherScopeError,
    TooMuchBackground => TooMuchBackgroundError,
    InvalidRequest => InvalidRequestError,
    RateLimited => RateLimitedError,
    Unauthenticated => UnauthenticatedError,
}

/// Every exception class, in the order of [`ErrorCode::ALL`], so that a
/// test can check that each code has its class.
pub fn classes(py: Python<'_>) -> Classes<'_> {
    Classes(ErrorCode::ALL.iter().map(|code| class(py, *code)).collect())
}

/// A list of exception classes. Its type for the stub is
/// `list[type[GnomonError]]`, which `Vec<Bound<PyType>>` cannot say.
pub struct Classes<'py>(Vec<Bound<'py, PyType>>);

impl<'py> IntoPyObject<'py> for Classes<'py> {
    type Target = PyAny;
    type Output = Bound<'py, PyAny>;
    type Error = PyErr;
    const OUTPUT_TYPE: PyStaticExpr = type_hint_subscript!(
        type_hint_identifier!("builtins", "list"),
        type_hint_subscript!(
            type_hint_identifier!("builtins", "type"),
            <GnomonError as PyTypeInfo>::TYPE_HINT
        )
    );

    fn into_pyobject(self, py: Python<'py>) -> PyResult<Self::Output> {
        self.0.into_pyobject(py)
    }
}

/// The Python exception for an API error.
pub fn to_py_err(error: &ApiError) -> PyErr {
    let message = error.to_string();
    Python::attach(|py| match class(py, error.code()).call1((message,)) {
        Ok(instance) => PyErr::from_value(instance),
        Err(e) => e,
    })
}
