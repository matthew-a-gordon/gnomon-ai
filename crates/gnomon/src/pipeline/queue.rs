//! The queue worker (#43, ADR-0011, ADR-0016).
//!
//! The stage table is the queue. [`Pipeline::run_queue`] claims due stage
//! records one at a time, each claim a transaction of its own that commits
//! before the stage runs, so no row lock is held during a model call and the
//! call works through a pooler in transaction mode. It runs the stage, which
//! commits its output with its record and writes the next record, then
//! claims again. It returns when the deadline has passed, the stage limit is
//! reached or nothing is due.
//!
//! A `maintain` run is queued the same way, by Scope, in
//! `gnomon.maintain_request`: an Erasure asks for one in its own transaction,
//! and [`QueueSettings::maintain_every`] makes each Scope of the worker due on
//! a schedule. A run counts as a stage toward the limit.
//!
//! Nothing here starts a task. [`Pipeline::work`] is a loop around
//! `run_queue` that a server or a consumer runs on a task of its own, and
//! stops claiming once its [`Stop`] is set.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use jiff::Timestamp;
use tokio::sync::Notify;
use tokio::time::Instant;

use super::{Pipeline, PipelineError, Recorded, graph, usage};
use crate::api::ApiError;
use crate::model::{deadline, for_tenant};
use crate::{Caller, DueCount, Error, MaintainClaim, MaintainOutcome, StageStatus, TenantId};

/// How the queue backs off, how long it waits for a stage at the deadline,
/// and when it runs `maintain`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a setting a consumer builds"
)]
pub struct QueueSettings {
    /// The wait after a stage's first failed attempt. Each later wait is
    /// twice the one before, up to [`retry_backoff_max`](Self::retry_backoff_max).
    pub retry_backoff: Duration,
    /// The longest wait between attempts.
    pub retry_backoff_max: Duration,
    /// How long a stage running when the deadline passes, or when the
    /// [`Stop`] is set, may go on to finish its transaction. After it the
    /// stage is abandoned, and the record stays running until its lease ends,
    /// when another worker claims it.
    pub deadline_grace: Duration,
    /// How long a `maintain` run's lease lasts, and the longest it runs.
    pub maintain_lease: Duration,
    /// When set, each Scope the worker may write is due for `maintain` this
    /// long after its last run, and at once if it never ran. An Erasure asks
    /// for a run whether this is set or not.
    pub maintain_every: Option<Duration>,
}

impl Default for QueueSettings {
    fn default() -> Self {
        QueueSettings {
            retry_backoff: Duration::from_secs(5),
            retry_backoff_max: Duration::from_secs(3600),
            deadline_grace: Duration::from_secs(30),
            maintain_lease: Duration::from_secs(3600),
            maintain_every: None,
        }
    }
}

impl QueueSettings {
    /// The wait after attempt number `attempt` (counting from 1) failed.
    fn backoff(&self, attempt: i32) -> Duration {
        let doublings = u32::try_from(attempt.saturating_sub(1).clamp(0, 30)).unwrap_or(0);
        self.retry_backoff
            .saturating_mul(2u32.saturating_pow(doublings))
            .min(self.retry_backoff_max)
    }
}

/// Why [`Pipeline::run_queue`] returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum QueueStop {
    /// Nothing was due.
    Empty,
    /// The deadline passed, or the [`Stop`] was set.
    Deadline,
    /// The call ran as many stages as it was allowed.
    StageLimit,
}

/// What one call of [`Pipeline::run_queue`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct QueueReport {
    /// The stages it claimed and ran to the end of their attempt, whether the
    /// attempt succeeded, failed or is to be retried.
    pub stages: usize,
    /// Of those, how many committed.
    pub succeeded: usize,
    /// Of those, how many failed and are due again after a backoff.
    pub retried: usize,
    /// Of those, how many failed for the last time: a refusal, or the last
    /// attempt. Their records stay visible as failed.
    pub failed: usize,
    /// The `maintain` runs it made, whether or not they finished every gap.
    pub maintained: usize,
    /// The stages and `maintain` runs it gave up on at the deadline. Their
    /// leases end later, and then another worker claims them.
    pub abandoned: usize,
    /// What a claim would take after the call, in the worker's Scopes.
    pub left_due: DueCount,
    /// Why the call returned.
    pub stopped: QueueStop,
}

/// A flag that tells [`Pipeline::run_queue_until`] and [`Pipeline::work`] to
/// claim nothing more. A server sets it on SIGTERM (ADR-0017). Clones share
/// the flag.
#[derive(Debug, Clone, Default)]
pub struct Stop {
    inner: Arc<StopInner>,
}

#[derive(Debug, Default)]
struct StopInner {
    stopped: AtomicBool,
    notify: Notify,
}

impl Stop {
    /// A flag that is not set.
    pub fn new() -> Stop {
        Stop::default()
    }

    /// Sets the flag. A stage already running gets
    /// [`QueueSettings::deadline_grace`] to finish.
    pub fn stop(&self) {
        self.inner.stopped.store(true, Ordering::SeqCst);
        self.inner.notify.notify_waiters();
    }

    /// Whether the flag is set.
    pub fn is_stopped(&self) -> bool {
        self.inner.stopped.load(Ordering::SeqCst)
    }

    /// Resolves once the flag is set.
    pub async fn stopped(&self) {
        loop {
            let notified = self.inner.notify.notified();
            tokio::pin!(notified);
            // Register before the check, so a stop between them is not lost.
            notified.as_mut().enable();
            if self.is_stopped() {
                return;
            }
            notified.await;
        }
    }
}

/// How [`Pipeline::work`] polls.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a setting a consumer builds"
)]
pub struct WorkerSettings {
    /// How long one call of `run_queue` may run before the loop looks at its
    /// [`Stop`] and the clock again.
    pub batch_deadline: Duration,
    /// The most stages in one call of `run_queue`.
    pub batch_stages: usize,
    /// How long the loop waits when nothing is due, or after an error.
    pub poll_interval: Duration,
}

impl Default for WorkerSettings {
    fn default() -> Self {
        WorkerSettings {
            batch_deadline: Duration::from_secs(60),
            batch_stages: 100,
            poll_interval: Duration::from_secs(1),
        }
    }
}

/// What [`Pipeline::work`] did in all, when its [`Stop`] was set.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct WorkerReport {
    /// The stages run to the end of an attempt, over every call.
    pub stages: usize,
    /// Of those, how many committed.
    pub succeeded: usize,
    /// Of those, how many failed and were due again after a backoff.
    pub retried: usize,
    /// Of those, how many failed for the last time.
    pub failed: usize,
    /// The `maintain` runs made.
    pub maintained: usize,
    /// The stages and `maintain` runs given up on when the grace ended.
    pub abandoned: usize,
    /// The calls of `run_queue` that ended in an error, which the loop logged
    /// and went on from.
    pub errors: usize,
}

/// A stage or a `maintain` run that did not finish before the grace ended.
struct Abandoned;

impl Pipeline {
    /// Claims due stage records, and `maintain` requests when none is due,
    /// and runs them, until `deadline` from now has passed, `max_stages` have
    /// run or nothing is due. `caller` is a worker, `as_worker(tenant, scope)`
    /// (ADR-0011).
    ///
    /// Each claim is one transaction that commits before the stage runs. A
    /// stage that fails sets a retry after a backoff that doubles with each
    /// attempt ([`QueueSettings`]), and after [`Timing::max_attempts`](super::Timing::max_attempts)
    /// its record stays failed. A refusal is never retried. A stage still
    /// running when the deadline passes gets [`QueueSettings::deadline_grace`]
    /// and is then abandoned to its lease.
    ///
    /// The graph stage runs without background Episodes: the stage record
    /// holds none, because it holds no Episode text (ADR-0011).
    pub async fn run_queue(
        &self,
        caller: &Caller<'_>,
        tenant: impl Into<Option<TenantId>>,
        deadline: Duration,
        max_stages: usize,
    ) -> Result<QueueReport, PipelineError> {
        self.run_queue_until(caller, tenant, deadline, max_stages, &Stop::new())
            .await
    }

    /// As [`run_queue`](Pipeline::run_queue), and it also returns once `stop`
    /// is set: it claims nothing more, and the stage it is running gets the
    /// grace period.
    pub async fn run_queue_until(
        &self,
        caller: &Caller<'_>,
        tenant: impl Into<Option<TenantId>>,
        deadline: Duration,
        max_stages: usize,
        stop: &Stop,
    ) -> Result<QueueReport, PipelineError> {
        let mut probe = caller.transaction(tenant).await?;
        let tenant = probe.tenant();
        let share = probe.share_tenant().await;
        probe.rollback().await?;
        let share = share?;
        let ends = Instant::now() + deadline;
        let mut report = QueueReport {
            stages: 0,
            succeeded: 0,
            retried: 0,
            failed: 0,
            maintained: 0,
            abandoned: 0,
            left_due: DueCount::default(),
            stopped: QueueStop::Empty,
        };
        if let Some(every) = self.queue.maintain_every {
            caller.schedule_maintain(tenant, every).await?;
        }
        loop {
            if report.stages + report.maintained >= max_stages {
                report.stopped = QueueStop::StageLimit;
                break;
            }
            if stop.is_stopped() || Instant::now() >= ends {
                report.stopped = QueueStop::Deadline;
                break;
            }
            if let Some(claim) = caller
                .claim_stage(tenant, None, self.timing.lease())
                .await?
            {
                let stage = self.queue_stage(caller, tenant, claim, ends, stop);
                match for_tenant(share, stage).await? {
                    Ran::Status(Some(StageStatus::Succeeded)) => {
                        report.stages += 1;
                        report.succeeded += 1;
                    }
                    Ran::Status(Some(StageStatus::Retry)) => {
                        report.stages += 1;
                        report.retried += 1;
                    }
                    Ran::Status(Some(_)) => {
                        report.stages += 1;
                        report.failed += 1;
                    }
                    // Another worker took the stage after our lease ended.
                    Ran::Status(None) => {}
                    Ran::Abandoned => {
                        report.abandoned += 1;
                        report.stopped = QueueStop::Deadline;
                        break;
                    }
                }
                continue;
            }
            if let Some(claim) = caller
                .claim_maintain(tenant, self.queue.maintain_lease)
                .await?
            {
                match self
                    .queue_maintain(caller, tenant, claim, ends, stop)
                    .await?
                {
                    Ok(()) => report.maintained += 1,
                    Err(Abandoned) => {
                        report.abandoned += 1;
                        report.stopped = QueueStop::Deadline;
                        break;
                    }
                }
                continue;
            }
            report.stopped = QueueStop::Empty;
            break;
        }
        report.left_due = caller.count_due(tenant).await?;
        Ok(report)
    }

    /// Runs the claimed stage under the stage deadline and records its end.
    async fn queue_stage(
        &self,
        caller: &Caller<'_>,
        tenant: TenantId,
        claim: crate::StageRecord,
        ends: Instant,
        stop: &Stop,
    ) -> Result<Ran, PipelineError> {
        let metered = usage::Metered::new(&self.models);
        let run = deadline::within(
            self.timing.stage_deadline,
            self.run_stage(caller, tenant, claim.episode, &claim, &metered, &[]),
        );
        let Ok(run) = self.within_grace(run, ends, stop).await else {
            return Ok(Ran::Abandoned);
        };
        let failure = match run {
            Some(Ok(_)) => return Ok(Ran::Status(Some(StageStatus::Succeeded))),
            Some(Err(graph::Failure::ClaimLost)) => return Ok(Ran::Status(None)),
            Some(Err(failure)) => failure,
            None => graph::Failure::Deadline,
        };
        let after = self.queue.backoff(claim.attempts);
        Ok(
            match self
                .record_failure(caller, tenant, &claim, failure, &metered, after)
                .await?
            {
                Recorded::Recorded(status) => Ran::Status(Some(status)),
                Recorded::ClaimLost => Ran::Status(None),
            },
        )
    }

    /// Runs `maintain` on the claimed Scope and records how it ended. An
    /// inner error means the grace ended first.
    async fn queue_maintain(
        &self,
        caller: &Caller<'_>,
        tenant: TenantId,
        claim: MaintainClaim,
        ends: Instant,
        stop: &Stop,
    ) -> Result<Result<(), Abandoned>, PipelineError> {
        let run = tokio::time::timeout(
            self.queue.maintain_lease,
            self.maintain(caller, tenant, &claim.scope, Timestamp::now()),
        );
        let Ok(run) = self.within_grace(run, ends, stop).await else {
            return Ok(Err(Abandoned));
        };
        let outcome = match run {
            Ok(Ok(report)) => match report.failures.first() {
                None => MaintainOutcome::Succeeded {
                    next: self.queue.maintain_every,
                },
                Some(failure) => MaintainOutcome::Failed {
                    error_code: failure.error.code.clone(),
                    retry_after: self.queue.backoff(claim.attempt),
                },
            },
            Ok(Err(e)) => MaintainOutcome::Failed {
                error_code: match e {
                    Error::Unavailable { .. } => "store.unavailable",
                    Error::Conflict(_) => "store.conflict",
                    _ => "store.error",
                }
                .into(),
                retry_after: self.queue.backoff(claim.attempt),
            },
            Err(_) => MaintainOutcome::Failed {
                error_code: "maintain.deadline".into(),
                retry_after: self.queue.backoff(claim.attempt),
            },
        };
        match caller.finish_maintain(tenant, &claim, &outcome).await {
            Ok(()) | Err(Error::StageClaimLost(_)) => Ok(Ok(())),
            Err(e) => Err(e.into()),
        }
    }

    /// Waits for `run`, and gives up on it once the grace period after the
    /// deadline, or after the [`Stop`] was set, has passed.
    async fn within_grace<F: Future>(
        &self,
        run: F,
        ends: Instant,
        stop: &Stop,
    ) -> Result<F::Output, Abandoned> {
        let grace = self.queue.deadline_grace;
        tokio::select! {
            out = run => Ok(out),
            () = tokio::time::sleep_until(ends + grace) => Err(Abandoned),
            () = async { stop.stopped().await; tokio::time::sleep(grace).await } => Err(Abandoned),
        }
    }

    /// Polls the queue until `stop` is set: `run_queue` in a loop, with a wait
    /// when nothing is due. A call that fails is logged, counted and tried
    /// again after the wait, so a database restart does not end the loop.
    ///
    /// It starts no task. The caller runs it on one, and sets the [`Stop`]
    /// on SIGTERM (ADR-0017). It returns once the stage it was running has
    /// finished, or its grace has passed.
    pub async fn work(
        &self,
        caller: &Caller<'_>,
        tenant: impl Into<Option<TenantId>>,
        settings: &WorkerSettings,
        stop: &Stop,
    ) -> WorkerReport {
        let tenant = tenant.into();
        let mut total = WorkerReport::default();
        while !stop.is_stopped() {
            let ran = self
                .run_queue_until(
                    caller,
                    tenant,
                    settings.batch_deadline,
                    settings.batch_stages,
                    stop,
                )
                .await;
            let idle = match ran {
                Ok(report) => {
                    total.stages += report.stages;
                    total.succeeded += report.succeeded;
                    total.retried += report.retried;
                    total.failed += report.failed;
                    total.maintained += report.maintained;
                    total.abandoned += report.abandoned;
                    report.stopped == QueueStop::Empty
                }
                Err(e) => {
                    total.errors += 1;
                    // The error's text can name a host, a table or a value
                    // from a request, so the log gets the code and the
                    // SQLSTATE only (ADR-0030, ADR-0051).
                    let error = ApiError::from(e);
                    let sqlstate = match &error {
                        ApiError::Store(e) => e.sqlstate(),
                        _ => None,
                    };
                    tracing::warn!(
                        target: "gnomon::pipeline::queue",
                        code = error.code().as_str(),
                        sqlstate,
                        "the queue call failed"
                    );
                    true
                }
            };
            if idle {
                tokio::select! {
                    () = tokio::time::sleep(settings.poll_interval) => {}
                    () = stop.stopped() => {}
                }
            }
        }
        total
    }
}

/// How a claimed stage ended.
enum Ran {
    /// The status the record took, or `None` when another claim took it.
    Status(Option<StageStatus>),
    Abandoned,
}
