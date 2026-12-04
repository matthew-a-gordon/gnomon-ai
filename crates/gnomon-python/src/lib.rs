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

mod client;
mod errors;

use pyo3::prelude::*;

#[pymodule]
mod _gnomon {
    use pyo3::pyfunction;

    #[pymodule_export]
    use super::client::{Caller, Client};

    /// The stable error codes, so that a test can check `gnomon.errors`
    /// against the core's list.
    #[pyfunction]
    fn error_codes() -> Vec<&'static str> {
        super::errors::codes()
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
