//! Stage records and the `maintain` queue.

use jiff::Timestamp;
use std::collections::HashMap;
use std::time::Duration;

use tokio_postgres::Row;
use tokio_postgres::types::Type;

use super::Transaction;
use super::columns::{optional_time, time};
use crate::{
    DueCount, EpisodeId, Error, MaintainClaim, MaintainOutcome, Scope, StageError, StageOutcome,
    StageRecord, StageStatus, StageUsage, StageWrite, TenantId,
};

/// Stage records (ADR-0011).
impl Transaction {
    /// Writes stage records in this transaction (ADR-0011), such as the
    /// finish of the stage whose output the transaction writes and the
    /// pending record of the next stage, so that they commit with the output
    /// or not at all. Otherwise as
    /// [`Caller::write_stages`](crate::Caller::write_stages). A finish
    /// refused because another claim took the record fails with
    /// [`Error::StageClaimLost`], and the commit then saves nothing.
    pub async fn write_stages(&mut self, writes: &[StageWrite]) -> Result<(), Error> {
        let call = self.call();
        for write in writes {
            write_stage(self, write).await?;
        }
        self.done(call, ())
    }

    /// As [`Caller::claim_stage`](crate::Caller::claim_stage), in this
    /// transaction. The claim holds the record's row lock until the
    /// transaction ends, and its lease counts from the claim.
    pub async fn claim_stage(
        &mut self,
        episode: Option<EpisodeId>,
        lease: Duration,
    ) -> Result<Option<StageRecord>, Error> {
        let call = self.call();
        let rows = self
            .query(
                "select tenant_id, scope, episode_id, stage, status::text, attempts,
                        last_error_code, last_error_status, retry_at, lease_until, created_at,
                        updated_at
                 from gnomon.claim_stage($1, $2, $3 * interval '1 second')",
                &[
                    (&self.tenant.0, Type::UUID),
                    (&episode.map(|e| e.0), Type::UUID),
                    (&lease.as_secs_f64(), Type::FLOAT8),
                ],
            )
            .await?;
        let claimed = match rows.first() {
            None => None,
            Some(row) => {
                let episode = EpisodeId(row.get(2));
                let usage = read_stage_usage(self, episode).await?;
                Some(stage_record(
                    row,
                    usage
                        .get(&row.get::<_, String>(3))
                        .cloned()
                        .unwrap_or_default(),
                )?)
            }
        };
        self.done(call, claimed)
    }

    /// As [`Caller::stage_records`](crate::Caller::stage_records), in this
    /// transaction.
    pub async fn stage_records(&mut self, episode: EpisodeId) -> Result<Vec<StageRecord>, Error> {
        let call = self.call();
        let rows = self
            .query(
                "select tenant_id, scope, episode_id, stage, status::text, attempts,
                        last_error_code, last_error_status, retry_at, lease_until, created_at,
                        updated_at
                 from gnomon.read_stage_records($1, $2)",
                &[(&self.tenant.0, Type::UUID), (&episode.0, Type::UUID)],
            )
            .await?;
        let mut usage = read_stage_usage(self, episode).await?;
        let records = rows
            .iter()
            .map(|row| {
                let of_stage = usage.remove(&row.get::<_, String>(3)).unwrap_or_default();
                stage_record(row, of_stage)
            })
            .collect::<Result<_, _>>()?;
        self.done(call, records)
    }
}

/// The `maintain` queue (#43).
impl Transaction {
    /// As [`Caller::schedule_maintain`](crate::Caller::schedule_maintain),
    /// in this transaction.
    pub async fn schedule_maintain(&mut self, every: Duration) -> Result<(), Error> {
        let call = self.call();
        self.query(
            "select gnomon.schedule_maintain($1, $2 * interval '1 second')",
            &[
                (&self.tenant.0, Type::UUID),
                (&every.as_secs_f64(), Type::FLOAT8),
            ],
        )
        .await?;
        self.done(call, ())
    }

    /// As [`Caller::claim_maintain`](crate::Caller::claim_maintain), in this
    /// transaction. The claim holds the row lock until the transaction ends,
    /// and its lease counts from the claim.
    pub async fn claim_maintain(
        &mut self,
        lease: Duration,
    ) -> Result<Option<MaintainClaim>, Error> {
        let call = self.call();
        let rows = self
            .query(
                "select scope, attempts from gnomon.claim_maintain($1, $2 * interval '1 second')",
                &[
                    (&self.tenant.0, Type::UUID),
                    (&lease.as_secs_f64(), Type::FLOAT8),
                ],
            )
            .await?;
        let claim = rows.first().map(|row| MaintainClaim {
            scope: Scope::new(row.get::<_, String>(0)),
            attempt: row.get(1),
        });
        self.done(call, claim)
    }

    /// As [`Caller::finish_maintain`](crate::Caller::finish_maintain), in
    /// this transaction.
    pub async fn finish_maintain(
        &mut self,
        claim: &MaintainClaim,
        outcome: &MaintainOutcome,
    ) -> Result<(), Error> {
        let call = self.call();
        let (code, retry, next): (Option<&str>, Option<f64>, Option<f64>) = match outcome {
            MaintainOutcome::Succeeded { next } => (None, None, next.map(|d| d.as_secs_f64())),
            MaintainOutcome::Failed {
                error_code,
                retry_after,
            } => (Some(error_code), Some(retry_after.as_secs_f64()), None),
        };
        self.query(
            "select gnomon.finish_maintain($1, $2, $3, $4, $5 * interval '1 second',
                                           $6 * interval '1 second')",
            &[
                (&self.tenant.0, Type::UUID),
                (&claim.scope.as_str(), Type::TEXT),
                (&claim.attempt, Type::INT4),
                (&code, Type::TEXT),
                (&retry, Type::FLOAT8),
                (&next, Type::FLOAT8),
            ],
        )
        .await?;
        self.done(call, ())
    }

    /// As [`Caller::count_due`](crate::Caller::count_due), in this
    /// transaction.
    pub async fn count_due(&mut self) -> Result<DueCount, Error> {
        let call = self.call();
        let rows = self
            .query(
                "select stages, maintains from gnomon.count_due($1)",
                &[(&self.tenant.0, Type::UUID)],
            )
            .await?;
        let count = DueCount {
            stages: u64::try_from(rows[0].get::<_, i64>(0)).unwrap_or(0),
            maintains: u64::try_from(rows[0].get::<_, i64>(1)).unwrap_or(0),
        };
        self.done(call, count)
    }
}

/// A stage record from a row of `tenant_id, scope, episode_id, stage,
/// status, attempts, last_error_code, last_error_status, retry_at,
/// lease_until, created_at, updated_at`, as `gnomon.claim_stage` and
/// `gnomon.read_stage_records` return them.
fn stage_record(row: &Row, usage: Vec<StageUsage>) -> Result<StageRecord, Error> {
    let code: Option<String> = row.get(6);
    Ok(StageRecord {
        tenant: TenantId(row.get(0)),
        scope: Scope::new(row.get::<_, String>(1)),
        episode: EpisodeId(row.get(2)),
        stage: row.get(3),
        status: StageStatus::from_sql(row.get(4)),
        attempts: row.get(5),
        last_error: code.map(|code| StageError {
            code,
            status: row.get(7),
        }),
        retry_at: optional_time(row, 8)?,
        lease_until: optional_time(row, 9)?,
        created_at: time(row, 10)?,
        updated_at: time(row, 11)?,
        usage,
    })
}

/// The usage counts of an Episode's stage records, by stage, each in order
/// of model.
async fn read_stage_usage(
    tx: &Transaction,
    episode: EpisodeId,
) -> Result<HashMap<String, Vec<StageUsage>>, Error> {
    let rows = tx
        .query(
            "select stage, model, calls, input_tokens, output_tokens, cost_usd::float8
             from gnomon.read_stage_usage($1, $2)",
            &[(&tx.tenant.0, Type::UUID), (&episode.0, Type::UUID)],
        )
        .await?;
    let mut by_stage: HashMap<String, Vec<StageUsage>> = HashMap::new();
    for row in &rows {
        by_stage.entry(row.get(0)).or_default().push(StageUsage {
            model: row.get(1),
            calls: row.get(2),
            input_tokens: row.get(3),
            output_tokens: row.get(4),
            cost_usd: row.get(5),
        });
    }
    Ok(by_stage)
}

/// Writes one stage record in `tx`.
async fn write_stage(tx: &Transaction, write: &StageWrite) -> Result<(), Error> {
    let tenant = tx.tenant;
    match write {
        StageWrite::Pending { episode, stage } => {
            tx.query(
                "select gnomon.stage_pending($1, $2, $3)",
                &[
                    (&tenant.0, Type::UUID),
                    (&episode.0, Type::UUID),
                    (stage, Type::TEXT),
                ],
            )
            .await?;
        }
        StageWrite::Finish {
            episode,
            stage,
            attempt,
            outcome,
            usage,
        } => {
            // `retry_at` is read back as a `Timestamp`, so a delay that
            // ends past one would leave the Episode's records unreadable.
            if let StageOutcome::Retry { after, .. } = outcome
                && Timestamp::now().checked_add(*after).is_err()
            {
                return Err(Error::InvalidWrite(format!(
                    "a retry delay of {} seconds ends after {}, the latest time gnomon can read",
                    after.as_secs(),
                    Timestamp::MAX
                )));
            }
            let (status, error, retry_after) = match outcome {
                StageOutcome::Succeeded => (StageStatus::Succeeded, None, None),
                StageOutcome::Retry { error, after } => {
                    (StageStatus::Retry, Some(error), Some(after.as_secs_f64()))
                }
                StageOutcome::Failed { error } => (StageStatus::Failed, Some(error), None),
            };
            tx.query(
                "select gnomon.finish_stage($1, $2, $3, $4, $5::text::gnomon.stage_status,
                                            $6, $7, $8 * interval '1 second')",
                &[
                    (&tenant.0, Type::UUID),
                    (&episode.0, Type::UUID),
                    (stage, Type::TEXT),
                    (attempt, Type::INT4),
                    (&status.as_sql(), Type::TEXT),
                    (&error.map(|e| e.code.as_str()), Type::TEXT),
                    (&error.and_then(|e| e.status), Type::INT4),
                    (&retry_after, Type::FLOAT8),
                ],
            )
            .await?;
            for u in usage {
                tx.query(
                    "select gnomon.add_stage_usage($1, $2, $3, $4, $5, $6, $7, $8::numeric)",
                    &[
                        (&tenant.0, Type::UUID),
                        (&episode.0, Type::UUID),
                        (stage, Type::TEXT),
                        (&u.model, Type::TEXT),
                        (&u.calls, Type::INT4),
                        (&u.input_tokens, Type::INT8),
                        (&u.output_tokens, Type::INT8),
                        (&u.cost_usd, Type::FLOAT8),
                    ],
                )
                .await?;
            }
        }
    }
    Ok(())
}
