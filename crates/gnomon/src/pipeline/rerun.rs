//! Running a stage's Store transaction again after a conflict.
//!
//! A write that conflicts with another (a serialization failure, a deadlock)
//! can succeed when it runs again, and the Pipeline keeps what it computed
//! first, so a rerun costs no second model call. Every stage commit goes
//! through [`rerun_on_conflict`], and a stage record that carries usage
//! counts through [`commit_with_usage`]. A caller that cannot lend its state
//! to a closure, as the graph write cannot, keeps a [`Reruns`] of its own.

use std::future::Future;

use super::graph::Failure;
use super::{Stage, Timing};
use crate::{Caller, Error, StageRecord, StageUsage, TenantId};

/// Where a stage commits: the caller and tenant whose transaction it is, and
/// how the commit reruns after a conflict.
pub(super) struct Committer<'a> {
    pub caller: &'a Caller<'a>,
    pub tenant: TenantId,
    pub timing: &'a Timing,
}

/// The stage record a commit finishes.
pub(super) struct Finish<'a> {
    /// The record the stage claimed.
    pub claim: &'a StageRecord,
    /// The stage to queue after this one, if any.
    pub then: Option<Stage>,
    /// The usage counts that go with the record.
    pub usage: &'a [StageUsage],
}

/// An error that may say the call conflicted with another.
pub(super) trait Conflict {
    fn is_conflict(&self) -> bool;
}

impl Conflict for Error {
    fn is_conflict(&self) -> bool {
        Error::is_conflict(self)
    }
}

impl Conflict for Failure {
    fn is_conflict(&self) -> bool {
        matches!(self, Failure::Store(e) if e.is_conflict())
    }
}

/// How many reruns a transaction has had.
pub(super) struct Reruns<'a> {
    timing: &'a Timing,
    done: u32,
}

impl<'a> Reruns<'a> {
    pub(super) fn new(timing: &'a Timing) -> Self {
        Reruns { timing, done: 0 }
    }

    /// Waits, and says to run again, when `error` is a conflict and
    /// `timing.conflict_reruns` reruns have not been used. The wait before the
    /// first rerun is `timing.conflict_backoff`, and each later wait is twice
    /// the one before.
    pub(super) async fn after(&mut self, error: &impl Conflict) -> bool {
        if !error.is_conflict() || self.done >= self.timing.conflict_reruns {
            return false;
        }
        tokio::time::sleep(self.timing.conflict_backoff * 2u32.pow(self.done)).await;
        self.done += 1;
        true
    }
}

/// Runs `attempt`, and again after each conflict. It returns the first result
/// that is not a conflict, or the last conflict.
pub(super) async fn rerun_on_conflict<T, E, F, Fut>(timing: &Timing, mut attempt: F) -> Result<T, E>
where
    E: Conflict,
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<T, E>>,
{
    let mut reruns = Reruns::new(timing);
    loop {
        match attempt().await {
            Err(e) if reruns.after(&e).await => {}
            other => return other,
        }
    }
}

/// [`rerun_on_conflict`] for a write that finishes a stage record with usage
/// counts. `store` is given the counts to write, `usage`, and writes them with
/// the rest. When the Store refuses the counts, which no retry changes, it is
/// called again with none, since the record matters more than its counts.
pub(super) async fn commit_with_usage<'u, F, Fut>(
    timing: &Timing,
    usage: Option<&'u [StageUsage]>,
    mut store: F,
) -> Result<(), Error>
where
    F: FnMut(Option<&'u [StageUsage]>) -> Fut,
    Fut: Future<Output = Result<(), Error>>,
{
    let mut usage = usage;
    loop {
        match rerun_on_conflict(timing, || store(usage)).await {
            Err(e) if e.is_usage_rejection() && usage.is_some_and(|u| !u.is_empty()) => {
                usage = Some(&[]);
            }
            other => return other,
        }
    }
}
