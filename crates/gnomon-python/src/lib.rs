//! The Python binding of gnomon (#51, ADR-0016).
//!
//! `gnomon.Client(...)` is built once, at module scope. It reads its
//! configuration and opens no connection. `client.as_user(claims)` gives a
//! [`Caller`](client::Caller) that runs each call as that user under row-level
//! security. Each call has an async form and a sync form named with a `_sync`
//! suffix. Both return the same plain `dict` that the Rust API returns for
//! the same request, and fail with a `gnomon.GnomonError` that carries the
//! stable `code`.
//!
//! The binding owns one process-global tokio runtime, built on first use. It
//! starts no timer, worker or keepalive: everything happens inside a call.
//! At exit it waits for the runtime to leave Python (`runtime`), so that no
//! thread of it runs Python code while the interpreter finalizes.

mod callbacks;
mod client;
mod errors;
mod hints;
mod runtime;

use pyo3::prelude::*;

#[pymodule]
mod _gnomon {
    use pyo3::prelude::*;

    #[pymodule_export]
    use super::callbacks::ModelRefused;
    #[pymodule_export]
    use super::client::{Caller, Client};

    // Each exception is exported by name, not added from a `#[pymodule_init]`
    // function that takes the module, so that the generated stubs are complete.
    #[pymodule_export]
    use super::errors::{
        BackgroundOtherScopeError, BackgroundUnreadableError, ConflictError, DatabaseError,
        EpisodeIdReusedError, ForbiddenError, GnomonError, InvalidConnectionError,
        InvalidEmbeddingDimensionError, InvalidKindError, InvalidRequestError, InvalidWriteError,
        KindConflictError, RateLimitedError, RolledBackError, SchemaVersionError,
        StageClaimLostError, TenantMismatchError, TenantRequiredError, TooMuchBackgroundError,
        UnauthenticatedError, UnavailableError,
    };

    /// The stable error codes, in the core's order.
    #[pyfunction]
    fn error_codes() -> Vec<&'static str> {
        gnomon::api::ErrorCode::ALL
            .iter()
            .map(|c| c.as_str())
            .collect()
    }

    /// The exception class of each code, in the order of `error_codes()`.
    #[pyfunction]
    fn exception_classes(py: Python<'_>) -> super::errors::Classes<'_> {
        super::errors::classes(py)
    }

    /// Every operation, which is also the name of its `Caller` method, so
    /// that a test can check that each has a method and a `_sync` twin.
    #[pyfunction]
    fn operations() -> Vec<&'static str> {
        gnomon::api::OPERATIONS.to_vec()
    }

    /// The release this build belongs to, which the wheel shares (#69).
    #[pyfunction]
    fn version() -> &'static str {
        gnomon::VERSION
    }

    /// The oldest and newest `gnomon.schema_version` this build runs
    /// against, both included.
    #[pyfunction]
    fn schema_versions() -> (i32, i32) {
        let range = &gnomon::migrations::ACCEPTED_SCHEMA_VERSIONS;
        (*range.start(), *range.end())
    }
}
