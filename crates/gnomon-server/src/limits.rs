//! The place for a rate limit (ADR-0017).
//!
//! The first release has no policy. Every call that passed verification goes
//! through [`App::admit`](crate::App::admit) before its handler, on HTTP and
//! on MCP alike, and `admit` asks the app's [`RateLimiter`]. The default
//! limiter, [`Unlimited`], allows everything. A limit added later is a
//! [`RateLimiter`] and a key under `[limits]`, and no route, error code or
//! existing key changes. A refusal is [`ApiError::RateLimited`], which is
//! `rate_limited`: HTTP 429 with `Retry-After`, a tool error on MCP, and
//! `RateLimitedError` in the Python binding.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use gnomon::TenantId;
use gnomon::auth::Verified;
use serde_json::{Map, Value};

/// Who is calling, as the verified token says. A limiter keys its counters
/// on this.
#[derive(Debug, Clone, Copy)]
pub struct Identity<'a> {
    /// The configured `iss` the token matched.
    pub issuer: &'a str,
    /// The token's `sub`, when it has one.
    pub subject: Option<&'a str>,
    /// The Tenant at the issuer's `tenant_claim` path, when there is one.
    pub tenant: Option<TenantId>,
    /// Every claim of the token. The Scopes are in here: the deployment's
    /// `gnomon.allowed_scopes()` resolves them from these claims
    /// (ADR-0005), so the server does not pick a claim for them.
    pub claims: &'a Map<String, Value>,
}

impl<'a> Identity<'a> {
    pub(crate) fn of(verified: &'a Verified) -> Identity<'a> {
        Identity {
            issuer: verified.issuer(),
            subject: verified.claims().get("sub").and_then(Value::as_str),
            tenant: verified.tenant(),
            claims: verified.claims(),
        }
    }
}

/// What a limiter says about one call.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Verdict {
    /// The call runs.
    Allow,
    /// The call is refused, and the caller may try again after this long.
    Deny { retry_after: Duration },
}

/// The future of [`RateLimiter::check`].
pub type VerdictFuture<'a> = Pin<Box<dyn Future<Output = Verdict> + Send + 'a>>;

/// Decides whether a verified caller may run an operation now. `operation`
/// is the operation's name from [`gnomon::api`] (`add_episode`, `context`).
/// The future lets a limiter that keeps its counters elsewhere await them.
pub trait RateLimiter: Send + Sync {
    fn check<'a>(&'a self, identity: &'a Identity<'a>, operation: &'a str) -> VerdictFuture<'a>;
}

/// The default limiter: no limit.
#[derive(Debug, Clone, Copy, Default)]
pub struct Unlimited;

impl RateLimiter for Unlimited {
    fn check<'a>(&'a self, _: &'a Identity<'a>, _: &'a str) -> VerdictFuture<'a> {
        Box::pin(async { Verdict::Allow })
    }
}

impl<T: RateLimiter + ?Sized> RateLimiter for Arc<T> {
    fn check<'a>(&'a self, identity: &'a Identity<'a>, operation: &'a str) -> VerdictFuture<'a> {
        (**self).check(identity, operation)
    }
}
