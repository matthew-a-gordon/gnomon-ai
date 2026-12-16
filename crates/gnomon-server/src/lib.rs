//! The gnomon server: `gnomon serve` runs the HTTP API, MCP and the queue
//! worker in one process (ADR-0017).
//!
//! # The HTTP API
//!
//! Each operation is one route, `POST /v1/<operation>`, named after the
//! method the bindings expose ([`OPERATIONS`]). The body is the operation's
//! request type from [`gnomon::api`] as JSON, and a `200` answer's body is
//! its response type. A request goes through these steps, in this order:
//!
//! 1. The bearer token in `Authorization` is verified for the API's
//!    audiences ([`gnomon::auth::Verifier`]).
//! 2. The rate limiter ([`RateLimiter`]) allows the call. The default allows
//!    every call, and a refusal is `rate_limited`, 429 with `Retry-After`.
//! 3. A Tenant the body names is checked against the token's, and a body
//!    that names none gets the token's
//!    ([`gnomon::auth::Verified::call_tenant`]). When the token carries no
//!    Tenant either, the Store resolves it (ADR-0005).
//! 4. The body is read as the request type.
//! 5. The call runs as `Store::as_user` with the verified claims, under
//!    row-level security.
//!
//! `GET /v1/openapi.json` serves the OpenAPI 3.1 document of these routes
//! ([`openapi`]), without a token.
//!
//! Every error is an RFC 9457 problem details body ([`problem`]) whose
//! `code` is the stable [`gnomon::api::ErrorCode`] the bindings put on their
//! exceptions.
//!
//! # The queue routes
//!
//! `POST /v1/run_queue` and `POST /v1/count_due`, the entries of
//! [`OPERATIONS`] whose [`Operation::route`] is `Route::Queue`, serve a
//! worker that runs elsewhere and holds a worker token, which
//! `gnomon token mint-worker` mints (ADR-0018). They follow the same steps,
//! but step 1 accepts only a worker issuer's token, and step 5 runs as
//! `Store::as_worker_with_claims` with its claims. A worker token is refused
//! on every other route and on MCP, and a user token is refused here. The
//! server's own worker holds no token: it calls `Store::as_worker`.
//!
//! # MCP
//!
//! `/mcp` serves MCP over Streamable HTTP, revision 2026-07-28, with no
//! session (ADR-0019). It accepts only a token whose `aud` is an issuer's
//! `mcp_audience`, and no worker token, answers a request without one with
//! the 401 challenge
//! that names `/.well-known/oauth-protected-resource/mcp`, refuses an
//! `Origin` that `mcp.allowed_origins` does not list, and runs each tool as
//! `Store::as_user` with the verified claims. The token goes no further than
//! the verifier. The tools are the reads `context`, `search`, `get_as_of`,
//! `traverse` and `citations`, the writes `add_episode` and
//! `retract_episode`, and `erase_episode` when `mcp.erasure` is on.
//!
//! `gnomon mcp` serves the same tools over standard input and output, as
//! the caller whose JWT is in `GNOMON_MCP_TOKEN` ([`serve_stdio`]).
//!
//! # The components
//!
//! [`Components`] says which parts run, so an API-only replica and a
//! worker-only replica share one configuration document. The worker runs
//! [`Pipeline::work`](gnomon::pipeline::Pipeline::work) for each Scope of
//! `server.worker` in the configuration.
//!
//! # Operations
//!
//! - `GET /healthz` is liveness and `GET /readyz` readiness ([`health`]).
//!   Both take no token and are served whichever components run.
//! - `gnomon serve` refuses to start when the database cannot be reached or
//!   answers with a schema version this build does not accept
//!   ([`App::check`]). `/readyz` runs that check too, but answers from a
//!   result that ended no more than one second ago and runs one check at a
//!   time, so a flood of probes holds one pool connection at most.
//! - On SIGTERM the server takes no new connection and the worker claims no
//!   new stage. Requests in flight and the running stage get
//!   `server.shutdown_grace_seconds` (20) to finish. A stage still running
//!   then is abandoned to its lease (ADR-0011).
//! - A worker loop that panics is logged at `error`, and the server shuts
//!   down as on SIGTERM. The log names no Scope, which can name a person
//!   (ADR-0051). No log line or error holds the panic's
//!   message, which could hold a stored value: the panic hook `main`
//!   installs first ([`telemetry::log_panic_location`]) logs its file and
//!   line only. [`serve`] then returns
//!   [`ServeError::WorkerPanicked`] and `gnomon serve` exits non-zero, so the
//!   orchestrator restarts it (ADR-0030). `/readyz` does not change.
//! - A body over `server.max_body_bytes` (2 MiB) is refused with 413, on the
//!   HTTP API and on MCP. At most `server.max_model_calls` (16) model,
//!   embedder and reranker calls run at once; the rest wait. A free slot goes
//!   to the waiting Tenant that holds the fewest, and one Tenant holds at
//!   most `limits.tenant_model_calls` (half of them, at least 1). A
//!   single-tenant deployment's calls are one pool that may take every slot.
//! - With `limits.tenant_calls` set (it is unset by default), one Tenant has
//!   at most that many `add_episode` and `maintain` calls in flight
//!   ([`TenantCalls`]). One over it is refused at once as `rate_limited`,
//!   with 429 and `Retry-After: 1`.
//! - A client that sends no complete request header within 30 seconds is
//!   disconnected (hyper's header read timeout, fixed). At most
//!   `server.max_requests_in_flight` (256) requests run at once over the
//!   HTTP API and MCP together; a request over it is refused at once with
//!   503, `unavailable` and `Retry-After: 1`. `/healthz` and `/readyz` do not
//!   count. A panic in a handler is logged, with its file and line and not its
//!   message, and answered with a 500 problem details response. The process
//!   and the other requests go on (ADR-0030).
//! - An Operation with no bound of its own ends after
//!   `server.request_deadline_seconds` (60) and answers `unavailable`, with
//!   503, on the HTTP API, each MCP tool and `gnomon mcp`. What the call had
//!   not committed is rolled back. Each entry of [`OPERATIONS`] names its
//!   [`DeadlineClass`]: `maintain` and `run_queue` keep their own deadlines,
//!   `add_episode` and the four Erasures have none for now, and every other
//!   Operation is bounded. An MCP tool takes the class of the Operation it
//!   runs.
//! - `maintain` refuses a caller that cannot write the Scope before any
//!   model call, and ends with `unavailable` at its deadline (`deadline_ms`,
//!   25000 by default, at most 120000).
//! - Logs and OTLP export are in [`telemetry`].

#![forbid(unsafe_code)]

mod app;
mod cap;
pub mod health;
mod http;
pub mod kinds;
mod limits;
mod mcp;
pub mod openapi;
pub mod problem;
mod serve;
pub mod telemetry;

pub use app::{App, DeadlineClass, StartError};
pub use health::{DatabaseState, Readiness};
pub use http::{OPERATIONS, Operation, router};
pub use limits::{Identity, Permit, RateLimiter, TenantCalls, Unlimited, Verdict, VerdictFuture};
pub use mcp::serve_stdio;
pub use serve::{Components, ServeError, serve};
