//! Stage records and the `maintain` queue.

use jiff::Timestamp;
use std::collections::HashMap;
use std::time::Duration;

use tokio_postgres::types::Type;

use super::Transaction;
use super::columns::{ColumnSource, Columns, only_row};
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
                &format!(
                    "select {} from gnomon.claim_stage($1, $2, $3 * interval '1 second')",
                    STAGE_RECORD.join(", ")
                ),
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
                let columns = Columns::new(row, 0, &STAGE_RECORD, "gnomon.claim_stage");
                let mut record = stage_record(&columns)?;
                let mut usage = read_stage_usage(self, record.episode).await?;
                record.usage = usage.remove(&record.stage).unwrap_or_default();
                Some(record)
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
                &format!(
                    "select {} from gnomon.read_stage_records($1, $2)",
                    STAGE_RECORD.join(", ")
                ),
                &[(&self.tenant.0, Type::UUID), (&episode.0, Type::UUID)],
            )
            .await?;
        let mut usage = read_stage_usage(self, episode).await?;
        let records = rows
            .iter()
            .map(|row| {
                let columns = Columns::new(row, 0, &STAGE_RECORD, "gnomon.read_stage_records");
                let mut record = stage_record(&columns)?;
                record.usage = usage.remove(&record.stage).unwrap_or_default();
                Ok(record)
            })
            .collect::<Result<_, Error>>()?;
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
                &format!(
                    "select {} from gnomon.claim_maintain($1, $2 * interval '1 second')",
                    MAINTAIN_CLAIM.join(", ")
                ),
                &[
                    (&self.tenant.0, Type::UUID),
                    (&lease.as_secs_f64(), Type::FLOAT8),
                ],
            )
            .await?;
        let claim = rows
            .first()
            .map(|r| {
                maintain_claim(&Columns::new(
                    r,
                    0,
                    &MAINTAIN_CLAIM,
                    "gnomon.claim_maintain",
                ))
            })
            .transpose()?;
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
                &format!("select {} from gnomon.count_due($1)", DUE_COUNT.join(", ")),
                &[(&self.tenant.0, Type::UUID)],
            )
            .await?;
        let row = only_row(&rows, "gnomon.count_due")?;
        let count = due_count(&Columns::new(row, 0, &DUE_COUNT, "gnomon.count_due"))?;
        self.done(call, count)
    }
}

/// The columns of a stage record, as `gnomon.claim_stage` and
/// `gnomon.read_stage_records` return it, in the order [`stage_record`] reads
/// them.
const STAGE_RECORD: [&str; 12] = [
    "tenant_id",
    "scope",
    "episode_id",
    "stage",
    "status::text",
    "attempts",
    "last_error_code",
    "last_error_status",
    "retry_at",
    "lease_until",
    "created_at",
    "updated_at",
];

/// The columns of `gnomon.read_stage_usage`, in the order [`stage_usage`]
/// reads them.
const STAGE_USAGE: [&str; 6] = [
    "stage",
    "model",
    "calls",
    "input_tokens",
    "output_tokens",
    "cost_usd::float8",
];

/// The columns of `gnomon.claim_maintain`, in the order [`maintain_claim`]
/// reads them.
const MAINTAIN_CLAIM: [&str; 2] = ["scope", "attempts"];

/// The columns of `gnomon.count_due`, in the order [`due_count`] reads them.
const DUE_COUNT: [&str; 2] = ["stages", "maintains"];

/// A stage record from `columns`, a shape of [`STAGE_RECORD`], with no usage
/// counts, which another function returns.
fn stage_record<R: ColumnSource>(columns: &Columns<'_, R>) -> Result<StageRecord, Error> {
    let last_error = match columns.get::<Option<String>>(6)? {
        Some(code) => Some(StageError {
            code,
            status: columns.get(7)?,
        }),
        None => None,
    };
    Ok(StageRecord {
        tenant: TenantId(columns.get(0)?),
        scope: Scope::new(columns.get::<String>(1)?),
        episode: EpisodeId(columns.get(2)?),
        stage: columns.get(3)?,
        status: columns.parse(4)?,
        attempts: columns.get(5)?,
        last_error,
        retry_at: columns.get(8)?,
        lease_until: columns.get(9)?,
        created_at: columns.get(10)?,
        updated_at: columns.get(11)?,
        usage: Vec::new(),
    })
}

/// One model's usage and the stage it is of, from `columns`, a shape of
/// [`STAGE_USAGE`].
fn stage_usage<R: ColumnSource>(columns: &Columns<'_, R>) -> Result<(String, StageUsage), Error> {
    Ok((
        columns.get(0)?,
        StageUsage {
            model: columns.get(1)?,
            calls: columns.get(2)?,
            input_tokens: columns.get(3)?,
            output_tokens: columns.get(4)?,
            cost_usd: columns.get(5)?,
        },
    ))
}

/// A claim of a `maintain` run from `columns`, a shape of
/// [`MAINTAIN_CLAIM`].
fn maintain_claim<R: ColumnSource>(columns: &Columns<'_, R>) -> Result<MaintainClaim, Error> {
    Ok(MaintainClaim {
        scope: Scope::new(columns.get::<String>(0)?),
        attempt: columns.get(1)?,
    })
}

/// The queue's due work from `columns`, a shape of [`DUE_COUNT`].
fn due_count<R: ColumnSource>(columns: &Columns<'_, R>) -> Result<DueCount, Error> {
    Ok(DueCount {
        stages: columns.count::<i64>(0)?,
        maintains: columns.count::<i64>(1)?,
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
            &format!(
                "select {} from gnomon.read_stage_usage($1, $2)",
                STAGE_USAGE.join(", ")
            ),
            &[(&tx.tenant.0, Type::UUID), (&episode.0, Type::UUID)],
        )
        .await?;
    let mut by_stage: HashMap<String, Vec<StageUsage>> = HashMap::new();
    for row in &rows {
        let columns = Columns::new(row, 0, &STAGE_USAGE, "gnomon.read_stage_usage");
        let (stage, usage) = stage_usage(&columns)?;
        by_stage.entry(stage).or_default().push(usage);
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

#[cfg(test)]
mod tests {
    use tokio_postgres::types::Type;

    use super::*;
    use crate::transaction::columns::{FakeRow, assert_refuses, at, id, unexpected};

    /// A stage record due again, with its last error.
    fn record_row() -> FakeRow {
        FakeRow::default()
            .with(&id(1), Type::UUID)
            .with(&"people", Type::TEXT)
            .with(&id(2), Type::UUID)
            .with(&"graph", Type::TEXT)
            .with(&"retry", Type::TEXT)
            .with(&2_i32, Type::INT4)
            .with(&Some("model.status"), Type::TEXT)
            .with(&Some(503_i32), Type::INT4)
            .with(&Some(at("2024-03-04T00:00:00Z")), Type::TIMESTAMPTZ)
            .with(&Some(at("2024-03-03T00:00:00Z")), Type::TIMESTAMPTZ)
            .with(&at("2024-03-01T00:00:00Z"), Type::TIMESTAMPTZ)
            .with(&at("2024-03-02T00:00:00Z"), Type::TIMESTAMPTZ)
    }

    fn decode_record(row: &FakeRow) -> Result<StageRecord, Error> {
        stage_record(&Columns::new(
            row,
            0,
            &STAGE_RECORD,
            "gnomon.read_stage_records",
        ))
    }

    #[test]
    fn a_well_formed_row_decodes_to_its_stage_record() {
        assert_eq!(
            decode_record(&record_row()).unwrap(),
            StageRecord {
                tenant: TenantId(id(1)),
                scope: Scope::new("people"),
                episode: EpisodeId(id(2)),
                stage: "graph".into(),
                status: StageStatus::Retry,
                attempts: 2,
                last_error: Some(StageError {
                    code: "model.status".into(),
                    status: Some(503),
                }),
                retry_at: Some(at("2024-03-04T00:00:00Z")),
                lease_until: Some(at("2024-03-03T00:00:00Z")),
                created_at: at("2024-03-01T00:00:00Z"),
                updated_at: at("2024-03-02T00:00:00Z"),
                usage: Vec::new(),
            }
        );
        let fresh = decode_record(&record_row().nulled(6).nulled(8).nulled(9)).unwrap();
        assert_eq!(fresh.last_error, None);
        assert_eq!(fresh.retry_at, None);
        assert_eq!(fresh.lease_until, None);
    }

    #[test]
    fn a_stage_record_row_that_does_not_match_is_refused() {
        assert_refuses(
            &record_row(),
            "gnomon.read_stage_records",
            &STAGE_RECORD,
            &[6, 7, 8, 9],
            &[],
            decode_record,
        );
    }

    #[test]
    fn an_unknown_stage_status_names_the_column_and_the_status() {
        assert_eq!(
            unexpected(decode_record(&record_row().replaced(
                4,
                &"paused",
                Type::TEXT
            ))),
            "gnomon.read_stage_records, column status::text: no stage status is named \"paused\""
        );
    }

    #[test]
    fn a_usage_row_decodes_and_refuses_a_row_that_does_not_match() {
        let row = FakeRow::default()
            .with(&"graph", Type::TEXT)
            .with(&"a-model", Type::TEXT)
            .with(&1_i32, Type::INT4)
            .with(&200_i64, Type::INT8)
            .with(&30_i64, Type::INT8)
            .with(&Some(0.5_f64), Type::FLOAT8);
        let decode = |row: &FakeRow| {
            stage_usage(&Columns::new(
                row,
                0,
                &STAGE_USAGE,
                "gnomon.read_stage_usage",
            ))
        };

        assert_eq!(
            decode(&row).unwrap(),
            (
                "graph".to_owned(),
                StageUsage {
                    model: "a-model".into(),
                    calls: 1,
                    input_tokens: 200,
                    output_tokens: 30,
                    cost_usd: Some(0.5),
                }
            )
        );
        assert_refuses(
            &row,
            "gnomon.read_stage_usage",
            &STAGE_USAGE,
            &[5],
            &[],
            decode,
        );
    }

    #[test]
    fn a_maintain_claim_decodes_and_refuses_a_row_that_does_not_match() {
        let row = FakeRow::default()
            .with(&"people", Type::TEXT)
            .with(&3_i32, Type::INT4);
        let decode = |row: &FakeRow| {
            maintain_claim(&Columns::new(
                row,
                0,
                &MAINTAIN_CLAIM,
                "gnomon.claim_maintain",
            ))
        };

        assert_eq!(
            decode(&row).unwrap(),
            MaintainClaim {
                scope: Scope::new("people"),
                attempt: 3,
            }
        );
        assert_refuses(
            &row,
            "gnomon.claim_maintain",
            &MAINTAIN_CLAIM,
            &[],
            &[],
            decode,
        );
    }

    #[test]
    fn a_due_count_decodes_and_refuses_a_row_that_does_not_match() {
        let row = FakeRow::default()
            .with(&4_i64, Type::INT8)
            .with(&5_i64, Type::INT8);
        let decode =
            |row: &FakeRow| due_count(&Columns::new(row, 0, &DUE_COUNT, "gnomon.count_due"));

        assert_eq!(
            decode(&row).unwrap(),
            DueCount {
                stages: 4,
                maintains: 5,
            }
        );
        assert_refuses(&row, "gnomon.count_due", &DUE_COUNT, &[], &[], decode);
        for (i, name) in DUE_COUNT.iter().enumerate() {
            assert_eq!(
                unexpected(decode(&row.clone().replaced(i, &-1_i64, Type::INT8))),
                format!(
                    "gnomon.count_due, column {name}: a negative number, where a count belongs"
                )
            );
        }
    }
}
