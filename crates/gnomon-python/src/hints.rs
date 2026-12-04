//! The Python types of the binding's arguments and results, for the `.pyi`
//! stub (ADR-0016).
//!
//! A call's arguments are plain JSON values that go to `json.dumps`
//! unchanged, so each is a `Bound<PyAny>` to Rust. PyO3's stub generator
//! reads an argument's type from [`FromPyObject::INPUT_TYPE`] and a
//! result's from [`IntoPyObject::OUTPUT_TYPE`], and a `Bound<PyAny>` says
//! only `Incomplete`. Each wrapper below holds the value and says what a
//! Python caller may pass, so the stub has `str`, `list[str]` or a
//! `Literal`, and its imports, in place of `Any`.
//!
//! A string in `#[pyo3(signature = ...)]` would do the same but would not
//! add the `import typing` the type needs, so the stub would not check.

use std::convert::Infallible;

use pyo3::inspect::{PyStaticConstant, PyStaticExpr};
use pyo3::prelude::*;
use pyo3::{type_hint_identifier, type_hint_subscript};

macro_rules! builtin {
    ($name:literal) => {
        type_hint_identifier!("builtins", $name)
    };
}

macro_rules! text {
    ($value:literal) => {
        PyStaticExpr::Constant {
            value: PyStaticConstant::Str($value),
        }
    };
}

/// `dict[str, typing.Any]`: a JSON object, which is what every result is.
pub const JSON_OBJECT: PyStaticExpr = type_hint_subscript!(
    builtin!("dict"),
    builtin!("str"),
    type_hint_identifier!("typing", "Any")
);

/// `collections.abc.Callable[[<arguments>], collections.abc.Awaitable[typing.Any]]`:
/// an async function of the arguments. What it returns is JSON the role's
/// adapter checks.
macro_rules! callable {
    ($arguments:expr) => {
        type_hint_subscript!(
            type_hint_identifier!("collections.abc", "Callable"),
            PyStaticExpr::List { elts: $arguments },
            type_hint_subscript!(
                type_hint_identifier!("collections.abc", "Awaitable"),
                type_hint_identifier!("typing", "Any")
            )
        )
    };
}

macro_rules! arguments {
    ($($(#[$meta:meta])* $name:ident = $hint:expr;)*) => {$(
        $(#[$meta])*
        pub struct $name<'py>(pub Bound<'py, PyAny>);

        impl<'a, 'py> FromPyObject<'a, 'py> for $name<'py> {
            type Error = PyErr;
            const INPUT_TYPE: PyStaticExpr = $hint;

            fn extract(object: Borrowed<'a, 'py, PyAny>) -> PyResult<Self> {
                Ok(Self(object.to_owned()))
            }
        }
    )*};
}

arguments! {
    /// An ID, a time as RFC 3339 text, a name or a cursor.
    Text = builtin!("str");
    /// A limit, a count or a number of milliseconds.
    Count = builtin!("int");
    /// A switch.
    Flag = builtin!("bool");
    /// A list of IDs or of Kind names.
    Texts = type_hint_subscript!(builtin!("list"), builtin!("str"));
    /// An embedding.
    Numbers = type_hint_subscript!(builtin!("list"), builtin!("float"));
    /// An object of text values, such as an As-of target.
    TextMap = type_hint_subscript!(builtin!("dict"), builtin!("str"), builtin!("str"));
    /// The weights of a Search.
    NumberMap = type_hint_subscript!(builtin!("dict"), builtin!("str"), builtin!("float"));
    /// A JSON object whose members the request type checks.
    JsonObject = JSON_OBJECT;
    /// The format of a Context's text.
    ContextFormat = type_hint_subscript!(
        type_hint_identifier!("typing", "Literal"),
        text!("toon"),
        text!("json_compact"),
        text!("markdown"),
        text!("json_pretty")
    );
    /// Which Edges of a Node a traversal follows.
    Direction = type_hint_subscript!(
        type_hint_identifier!("typing", "Literal"),
        text!("outgoing"),
        text!("incoming"),
        text!("both")
    );
    /// A model function (#59): it gets the request and returns the reply.
    ModelFunction = callable!(&[JSON_OBJECT]);
    /// An embedder function: it gets the texts and their kind.
    EmbedderFunction = callable!(&[
        type_hint_subscript!(builtin!("list"), builtin!("str")),
        builtin!("str")
    ]);
    /// A reranker function: it gets the query and the documents.
    RerankerFunction = callable!(&[
        builtin!("str"),
        type_hint_subscript!(builtin!("list"), builtin!("str"))
    ]);
    /// A configuration file's path, or its settings.
    ConfigSource = PyStaticExpr::BinOp {
        left: &builtin!("str"),
        op: pyo3::inspect::PyStaticOperator::BitOr,
        right: &PyStaticExpr::BinOp {
            left: &type_hint_subscript!(
                type_hint_identifier!("os", "PathLike"),
                builtin!("str")
            ),
            op: pyo3::inspect::PyStaticOperator::BitOr,
            right: &JSON_OBJECT,
        },
    };
}

/// What an async method returns: a coroutine that finishes with the response
/// body as a `dict`. `future_into_py` gives a `Bound<PyAny>`, which says
/// nothing of that.
pub struct Awaitable<'py>(pub Bound<'py, PyAny>);

impl<'py> IntoPyObject<'py> for Awaitable<'py> {
    type Target = PyAny;
    type Output = Bound<'py, PyAny>;
    type Error = Infallible;
    const OUTPUT_TYPE: PyStaticExpr = type_hint_subscript!(
        type_hint_identifier!("collections.abc", "Coroutine"),
        type_hint_identifier!("typing", "Any"),
        type_hint_identifier!("typing", "Any"),
        JSON_OBJECT
    );

    fn into_pyobject(self, _py: Python<'py>) -> Result<Self::Output, Self::Error> {
        Ok(self.0)
    }
}

/// How the Store uses TLS (`Client(tls=...)`), as the text Python passes.
#[derive(Clone, Copy)]
pub enum TlsMode {
    /// Checks the server's certificate against the platform's roots.
    Verify,
    Unverified,
    Plaintext,
}

impl From<TlsMode> for gnomon::Tls {
    fn from(mode: TlsMode) -> gnomon::Tls {
        match mode {
            TlsMode::Verify => gnomon::Tls::platform_roots(),
            TlsMode::Unverified => gnomon::Tls::unverified(),
            TlsMode::Plaintext => gnomon::Tls::plaintext(),
        }
    }
}

impl<'a, 'py> FromPyObject<'a, 'py> for TlsMode {
    type Error = PyErr;
    const INPUT_TYPE: PyStaticExpr = type_hint_subscript!(
        type_hint_identifier!("typing", "Literal"),
        text!("verify"),
        text!("unverified"),
        text!("plaintext")
    );

    fn extract(object: Borrowed<'a, 'py, PyAny>) -> PyResult<Self> {
        match object.extract::<&str>()? {
            "verify" => Ok(TlsMode::Verify),
            "unverified" => Ok(TlsMode::Unverified),
            "plaintext" => Ok(TlsMode::Plaintext),
            other => Err(pyo3::exceptions::PyValueError::new_err(format!(
                "tls must be \"verify\", \"unverified\" or \"plaintext\", not {other:?}"
            ))),
        }
    }
}
