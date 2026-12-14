//! The place for a rate limit (ADR-0017).
//!
//! The first release has no policy. Every call that passed verification goes
//! through [`App::admit`](crate::App::admit) before its handler, on HTTP and
//! on MCP alike, and `admit` asks the app's [`RateLimiter`]. The default
//! limiter, [`Unlimited`], allows everything. `gnomon serve` uses
//! [`TenantCalls`] instead when `[limits] tenant_calls` is set. A limit that
//! refuses calls is a [`RateLimiter`] and a key under `[limits]`, and no
//! route, error code or existing key changes. Not every key there is one:
//! `tenant_model_calls` shares out the model slots and refuses nothing. A
//! refusal is [`ApiError::RateLimited`], which is
//! `rate_limited`: HTTP 429 with `Retry-After`, a tool error on MCP, and
//! `RateLimitedError` in the Python binding.

use std::collections::HashMap;
use std::fmt;
use std::future::Future;
use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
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

/// What an allowed call holds until it returns. It is dropped when the call
/// succeeds, fails, panics or is cancelled, and the value in it is dropped
/// with it, so a limiter counts a call out in that value's [`Drop`]. The
/// default permit holds nothing.
#[derive(Default)]
pub struct Permit {
    _held: Option<Box<dyn Send>>,
}

impl Permit {
    /// A permit that holds `held`.
    pub fn new(held: impl Send + 'static) -> Permit {
        Permit {
            _held: Some(Box::new(held)),
        }
    }
}

impl fmt::Debug for Permit {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Permit").finish_non_exhaustive()
    }
}

/// What a limiter says about one call.
#[derive(Debug)]
pub enum Verdict {
    /// The call runs, and holds the permit until it returns.
    Allow(Permit),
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
        Box::pin(async { Verdict::Allow(Permit::default()) })
    }
}

/// The operations [`TenantCalls`] counts.
const COUNTED_OPERATIONS: [&str; 2] = ["add_episode", "maintain"];

/// What a refused call is told to wait. An in-flight cap frees as calls end,
/// not on a clock, so this is only the shortest wait `Retry-After` can name.
const RETRY_AFTER: Duration = Duration::from_secs(1);

/// The calls each Tenant has in flight. `None` is the one bucket of every
/// token with no Tenant. A Tenant with no call in flight has no entry.
type Counts = Arc<Mutex<HashMap<Option<TenantId>, usize>>>;

/// Caps how many `add_episode` and `maintain` calls one Tenant has in flight
/// (`[limits] tenant_calls`), and allows every other operation. A token with
/// no Tenant counts in one bucket that all such tokens share. A call is
/// counted until it returns, so stages that `add_episode` leaves for the
/// worker are not.
#[derive(Debug)]
pub struct TenantCalls {
    cap: NonZeroUsize,
    counts: Counts,
}

impl TenantCalls {
    /// A limiter that runs at most `cap` counted calls of one Tenant at once.
    pub fn new(cap: NonZeroUsize) -> TenantCalls {
        TenantCalls {
            cap,
            counts: Counts::default(),
        }
    }
}

impl RateLimiter for TenantCalls {
    fn check<'a>(&'a self, identity: &'a Identity<'a>, operation: &'a str) -> VerdictFuture<'a> {
        let verdict = if !COUNTED_OPERATIONS.contains(&operation) {
            Verdict::Allow(Permit::default())
        } else {
            let mut counts = lock(&self.counts);
            let count = counts.entry(identity.tenant).or_default();
            if *count < self.cap.get() {
                *count += 1;
                Verdict::Allow(Permit::new(Counted {
                    counts: Arc::clone(&self.counts),
                    tenant: identity.tenant,
                }))
            } else {
                Verdict::Deny {
                    retry_after: RETRY_AFTER,
                }
            }
        };
        Box::pin(async move { verdict })
    }
}

/// One counted call, which leaves its Tenant's count when it is dropped.
struct Counted {
    counts: Counts,
    tenant: Option<TenantId>,
}

impl Drop for Counted {
    fn drop(&mut self) {
        let mut counts = lock(&self.counts);
        if let Some(count) = counts.get_mut(&self.tenant) {
            *count -= 1;
            if *count == 0 {
                counts.remove(&self.tenant);
            }
        }
    }
}

/// Nothing that holds this lock can panic half way through a change.
fn lock(counts: &Counts) -> MutexGuard<'_, HashMap<Option<TenantId>, usize>> {
    counts.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<T: RateLimiter + ?Sized> RateLimiter for Arc<T> {
    fn check<'a>(&'a self, identity: &'a Identity<'a>, operation: &'a str) -> VerdictFuture<'a> {
        (**self).check(identity, operation)
    }
}
