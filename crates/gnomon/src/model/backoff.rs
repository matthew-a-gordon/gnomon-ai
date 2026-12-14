//! The waits before a failed call is sent again.

use std::time::Duration;

use rand::Rng;

/// Exponential backoff with full jitter: each wait is a random time from zero
/// to a bound, and the bound doubles from one wait to the next. So callers
/// that failed together do not all come back together. Nothing in it is
/// particular to a model call.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Backoff {
    bound: Duration,
    longest: Duration,
}

impl Backoff {
    /// The first wait is at most `first`, and no wait is over `longest`.
    pub(crate) fn new(first: Duration, longest: Duration) -> Backoff {
        Backoff {
            bound: first,
            longest,
        }
    }

    /// The next wait.
    pub(crate) fn wait(&mut self) -> Duration {
        let bound = self.bound.min(self.longest);
        self.bound = self.bound.saturating_mul(2);
        rand::rng().random_range(Duration::ZERO..=bound)
    }
}
