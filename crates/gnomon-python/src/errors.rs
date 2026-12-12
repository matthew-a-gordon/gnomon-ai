//! The exceptions: one base class, `GnomonError`, and one subclass for each
//! stable error code (ADR-0016, ADR-0017). Each is a Rust class that extends
//! Python's `Exception`, which the stable ABI allows from Python 3.12, the
//! wheel's floor. Each subclass carries its code as the class attribute
//! `code`, the string the HTTP API puts in the `code` of its problem details.
//!
//! An error's `message`, and so its `str`, is the public detail that the core
//! decides (`ApiError::public_detail`, spec #281), so a consumer that shows
//! the message to its own users shows no database or connection text. The
//! full text is on `private_detail`, for a consumer that logs the cause on
//! purpose.
//!
//! The list below names a class for every [`ErrorCode`]. `ErrorCode` is
//! non-exhaustive, so a new code builds without a class, as [`GnomonError`].
//! The test of each exception's code then fails until the list names it.

use gnomon::api::{ApiError, ErrorCode};
use pyo3::PyTypeInfo;
use pyo3::exceptions::PyException;
use pyo3::inspect::PyStaticExpr;
use pyo3::prelude::*;
use pyo3::types::PyType;
use pyo3::{type_hint_identifier, type_hint_subscript};

/// An error gnomon reports. `code` is the stable string. `message` is the
/// public detail, which is safe to show to a user of the consumer, and
/// `private_detail` is the full text of the error, which can name a host, a
/// table or a value from a request, so a consumer logs it and does not show
/// it. A `private_detail` left out is the `message`.
#[pyclass(extends = PyException, subclass, module = "gnomon")]
pub struct GnomonError {
    /// The public detail: the text a consumer may show to its own users.
    #[pyo3(get)]
    message: String,
    /// The full text of the error. It can name a host, a table, a function
    /// or a value from a request, so log it and do not show it.
    #[pyo3(get)]
    private_detail: String,
}

impl GnomonError {
    fn with(message: String, private_detail: Option<String>) -> GnomonError {
        let private_detail = private_detail.unwrap_or_else(|| message.clone());
        GnomonError {
            message,
            private_detail,
        }
    }
}

#[pymethods]
impl GnomonError {
    #[new]
    #[pyo3(signature = (message = String::new(), private_detail = None))]
    fn new(message: String, private_detail: Option<String>) -> GnomonError {
        GnomonError::with(message, private_detail)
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

    /// The public detail alone. Python sets `args` to the arguments the
    /// error was built with, and a logger, `repr(error.args)` or a consumer
    /// that shows them would show the private detail too.
    #[getter]
    fn args(&self) -> (String,) {
        (self.message.clone(),)
    }

    /// Setting `args`, as `BaseException` allows, sets the message to the
    /// first of them, or to nothing for none. The private detail stays.
    #[setter]
    fn set_args(&mut self, args: Vec<String>) {
        self.message = args.into_iter().next().unwrap_or_default();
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
    ($($(#[$meta:meta])* $variant:ident => $class:ident,)*) => {
        $(
            #[doc = concat!("The error with the code `", stringify!($variant), "`.")]
            $(#[$meta])*
            #[pyclass(extends = GnomonError, subclass, module = "gnomon")]
            pub struct $class;

            #[pymethods]
            impl $class {
                #[new]
                #[pyo3(signature = (message = String::new(), private_detail = None))]
                fn new(message: String, private_detail: Option<String>) -> PyClassInitializer<Self> {
                    PyClassInitializer::from(GnomonError::with(message, private_detail))
                        .add_subclass($class)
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
                // `ErrorCode` is non-exhaustive. A code without a class of
                // its own is the base class, and the test that each code has
                // its class fails until it has one.
                _ => py.get_type::<GnomonError>(),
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
    /// Only the server's Surfaces, HTTP and MCP, raise this code. The
    /// Python binding runs in the caller's process, has no rate limiter and
    /// never raises it. The class stays so that a consumer which maps HTTP
    /// errors onto these classes has one for every code.
    RateLimited => RateLimitedError,
    /// Only the server's Surfaces, HTTP and MCP, raise this code. The Python
    /// binding runs in the caller's process, verifies no token and never
    /// raises it. The class stays so that a consumer which maps HTTP errors
    /// onto these classes has one for every code.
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

/// The Python exception for an API error: the public detail as its message,
/// and the error's full text as its `private_detail`.
pub fn to_py_err(error: &ApiError) -> PyErr {
    let details = (error.public_detail(), error.to_string());
    Python::attach(|py| match class(py, error.code()).call1(details) {
        Ok(instance) => PyErr::from_value(instance),
        Err(e) => e,
    })
}
