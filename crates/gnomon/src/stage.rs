//! Stage records (ADR-0011, `0003_reads_and_writes.sql`).
//!
//! The Pipeline's `add_episode` commits each stage's output together with the
//! stage's record, so a retry resumes at the first unfinished stage. A stage
//! writes its records with [`Transaction::write_stages`](crate::Transaction::write_stages)
//! in the transaction that writes its output, so the record and the output
//! commit or fail together. The optional server queue claims due records
//! with [`Caller::claim_stage`](crate::Caller::claim_stage).
//!
//! A stage record holds no model output and no text (ADR-0011). Its stage
//! name, model names and error code are identifiers, which the database
//! refuses unless they match a fixed pattern with no spaces and a fixed
//! maximum length of at most 128 characters. An error is a code and an optional number, never a
//! message, because a provider's or a parser's message often quotes its
//! input or the model's output.

use std::time::Duration;

use jiff::Timestamp;

use crate::{EpisodeId, Error, Scope, TenantId};

/// Where a stage record stands.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[non_exhaustive]
pub enum StageStatus {
    /// Written, and not yet claimed.
    Pending,
    /// Claimed, with a lease until [`StageRecord::lease_until`].
    Running,
    /// Failed, and due again at [`StageRecord::retry_at`].
    Retry,
    /// Finished, in the transaction that committed the stage's output.
    Succeeded,
    /// Failed for the last time. It stays visible as failed.
    Failed,
}

impl StageStatus {
    pub(crate) fn as_sql(self) -> &'static str {
        match self {
            StageStatus::Pending => "pending",
            StageStatus::Running => "running",
            StageStatus::Retry => "retry",
            StageStatus::Succeeded => "succeeded",
            StageStatus::Failed => "failed",
        }
    }
}

impl TryFrom<&str> for StageStatus {
    type Error = Error;

    /// A stage status by its name in SQL, a value of `gnomon.stage_status`.
    /// Any other name fails with [`Error::UnexpectedRow`].
    fn try_from(name: &str) -> Result<StageStatus, Error> {
        match name {
            "pending" => Ok(StageStatus::Pending),
            "running" => Ok(StageStatus::Running),
            "retry" => Ok(StageStatus::Retry),
            "succeeded" => Ok(StageStatus::Succeeded),
            "failed" => Ok(StageStatus::Failed),
            other => Err(Error::UnexpectedRow(format!(
                "no stage status is named {other:?}"
            ))),
        }
    }
}

/// The last error of a stage: a code and an optional number, and no text.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it in a StageOutcome, and a record returns it"
)]
pub struct StageError {
    /// An identifier such as `rate_limited` or `output.invalid_json`: a
    /// lowercase letter, then up to 62 lowercase letters, digits, `_` or `.`.
    pub code: String,
    /// A number the error carries, such as the provider's HTTP status.
    pub status: Option<i32>,
}

/// One model's usage within a stage record.
#[derive(Debug, Clone, PartialEq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it in a StageWrite, and a record returns it"
)]
pub struct StageUsage {
    /// The model's name as the provider gives it, such as
    /// `claude-sonnet-5-5`: a letter or digit, then up to 127 letters,
    /// digits or `.`, `_`, `:`, `/`, `@`, `-`.
    pub model: String,
    /// The calls made.
    pub calls: i32,
    /// The input tokens the calls used.
    pub input_tokens: i64,
    /// The output tokens the calls used.
    pub output_tokens: i64,
    /// The cost in US dollars the provider reported, or `None` when it
    /// reported none. Writing usage adds it to the record's total, which is
    /// the sum of the costs reported: a call without one adds nothing, so a
    /// total is `None` only when no call of the model reported a cost.
    pub cost_usd: Option<f64>,
}

/// A stage record, with its usage counts.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct StageRecord {
    /// The Tenant of the record.
    pub tenant: TenantId,
    /// The Episode's Scope.
    pub scope: Scope,
    /// The Episode the stage belongs to.
    pub episode: EpisodeId,
    /// An identifier such as `graph`: a lowercase letter, then up to 62
    /// lowercase letters, digits or `_`.
    pub stage: String,
    /// Where the record stands.
    pub status: StageStatus,
    /// How many times the record has been claimed.
    pub attempts: i32,
    /// The error of the latest failed attempt, if one failed. A later success
    /// keeps it.
    pub last_error: Option<StageError>,
    /// When a [`StageStatus::Retry`] record is due, by the database's clock.
    pub retry_at: Option<Timestamp>,
    /// When a [`StageStatus::Running`] record's lease ends, by the
    /// database's clock. After it the record may be claimed again.
    pub lease_until: Option<Timestamp>,
    /// When the record was written.
    pub created_at: Timestamp,
    /// When the record last changed.
    pub updated_at: Timestamp,
    /// By model, in order of name.
    pub usage: Vec<StageUsage>,
}

/// How a claimed stage ended.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum StageOutcome {
    /// The stage's output commits in the same transaction.
    Succeeded,
    /// The stage failed and is due again `after` from now, by the database's
    /// clock. A delay that ends after [`jiff::Timestamp::MAX`] is refused
    /// with [`Error::InvalidWrite`](crate::Error::InvalidWrite).
    Retry {
        /// Why the attempt failed.
        error: StageError,
        /// How long from now the record is due again.
        after: Duration,
    },
    /// The stage failed for the last time.
    Failed {
        /// Why the attempt failed.
        error: StageError,
    },
}

/// A write of a stage record.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum StageWrite {
    /// A pending record of `stage`, unless the Episode has a record of that
    /// stage already, which stays as it is.
    Pending {
        /// The Episode the stage belongs to.
        episode: EpisodeId,
        /// The stage's name.
        stage: String,
    },
    /// Finishes a record this caller claimed, at the attempt its claim
    /// returned, and adds the usage of the attempt. It fails with
    /// [`Error::StageClaimLost`](crate::Error::StageClaimLost), and the
    /// transaction rolls back, once another claim has taken the record.
    Finish {
        /// The Episode the stage belongs to.
        episode: EpisodeId,
        /// The stage's name.
        stage: String,
        /// The attempt the claim returned, [`StageRecord::attempts`].
        attempt: i32,
        /// How the attempt ended.
        outcome: StageOutcome,
        /// What the attempt used, by model.
        usage: Vec<StageUsage>,
    },
}

impl StageWrite {
    /// A [`StageWrite::Pending`] of `stage` for `episode`.
    pub fn pending(episode: EpisodeId, stage: impl Into<String>) -> StageWrite {
        StageWrite::Pending {
            episode,
            stage: stage.into(),
        }
    }

    /// Finishes the record `claim` returned.
    pub fn finish(
        claim: &StageRecord,
        outcome: StageOutcome,
        usage: Vec<StageUsage>,
    ) -> StageWrite {
        StageWrite::Finish {
            episode: claim.episode,
            stage: claim.stage.clone(),
            attempt: claim.attempts,
            outcome,
            usage,
        }
    }
}

/// A claimed `maintain` request: the Scope to run it on, and the attempt
/// the claim counted, which the finish names (#43).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct MaintainClaim {
    /// The Scope to run `maintain` on.
    pub scope: Scope,
    /// The attempt the claim counted, which the finish names.
    pub attempt: i32,
}

/// How a claimed `maintain` run ended.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum MaintainOutcome {
    /// The run finished. The Scope is next due `next` from now, by the
    /// database's clock, or not until something asks for it when `None`. An
    /// Erasure that asked since the claim makes it due at once.
    Succeeded {
        /// How long from now the Scope is next due, or `None` until something
        /// asks.
        next: Option<Duration>,
    },
    /// The run failed. The Scope is due again `retry_after` from now. The
    /// error code stays on the request until a run succeeds.
    Failed {
        /// A stable code for the failure.
        error_code: String,
        /// How long from now the Scope is due again.
        retry_after: Duration,
    },
}

/// What a claim would take now in the caller's writable Scopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct DueCount {
    /// Stage records that are pending, retry-due or running with an expired
    /// lease.
    pub stages: u64,
    /// Scopes with a `maintain` request that is due and not leased.
    pub maintains: u64,
}

#[cfg(test)]
mod stage_status_tests {
    use super::*;

    #[test]
    fn each_stage_status_parses_from_its_name() {
        for (name, status) in [
            ("pending", StageStatus::Pending),
            ("running", StageStatus::Running),
            ("retry", StageStatus::Retry),
            ("succeeded", StageStatus::Succeeded),
            ("failed", StageStatus::Failed),
        ] {
            assert_eq!(StageStatus::try_from(name).unwrap(), status);
        }
    }

    #[test]
    fn an_unknown_stage_status_is_an_unexpected_row() {
        match StageStatus::try_from("paused") {
            Err(Error::UnexpectedRow(why)) => {
                assert_eq!(why, "no stage status is named \"paused\"");
            }
            other => panic!("expected an unexpected row, got {other:?}"),
        }
    }
}
