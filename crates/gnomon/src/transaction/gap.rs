//! Gaps and their failure records.

use tokio_postgres::Row;
use tokio_postgres::types::Type;

use super::Transaction;
use super::columns::{ColumnSource, Columns, scalar};
use crate::{
    CommunityId, EdgeId, EpisodeId, Error, Gap, GapCursor, GapFailure, GapKey, GapPage, NodeId,
    Scope, VersionId,
};

/// Gaps.
impl Transaction {
    /// As [`Caller::list_gaps`](crate::Caller::list_gaps), in this
    /// transaction.
    pub async fn list_gaps(
        &mut self,
        scope: &Scope,
        after: Option<&GapCursor>,
        limit: i32,
    ) -> Result<GapPage, Error> {
        let call = self.call();
        let rows = self
            .query(
                &format!(
                    "select {} from gnomon.list_gaps($1, $2, $3, $4, $5, $6)",
                    GAP.join(", ")
                ),
                &[
                    (&self.tenant.0, Type::UUID),
                    (&scope.as_str(), Type::TEXT),
                    (&after.map(GapCursor::kind), Type::TEXT),
                    (&after.and_then(GapCursor::id), Type::UUID),
                    (&after.and_then(GapCursor::text_hash), Type::TEXT),
                    (&limit, Type::INT4),
                ],
            )
            .await?;
        let gaps = gaps_of(&rows, "gnomon.list_gaps")?;
        let next = match gaps.last() {
            Some(last) if gaps.len() == limit as usize => Some(last.cursor()),
            _ => None,
        };
        self.done(call, GapPage { gaps, next })
    }

    /// As [`Caller::list_episode_gaps`](crate::Caller::list_episode_gaps), in
    /// this transaction.
    pub async fn list_episode_gaps(
        &mut self,
        scope: &Scope,
        episode: EpisodeId,
        limit: i32,
    ) -> Result<Vec<Gap>, Error> {
        let call = self.call();
        let rows = self
            .query(
                &format!(
                    "select {} from gnomon.list_episode_gaps($1, $2, $3, $4)",
                    GAP.join(", ")
                ),
                &[
                    (&self.tenant.0, Type::UUID),
                    (&scope.as_str(), Type::TEXT),
                    (&episode.0, Type::UUID),
                    (&limit, Type::INT4),
                ],
            )
            .await?;
        self.done(call, gaps_of(&rows, "gnomon.list_episode_gaps")?)
    }
}

/// Failure records of gaps (#39).
impl Transaction {
    /// As [`Caller::record_gap_failure`](crate::Caller::record_gap_failure),
    /// in this transaction.
    pub async fn record_gap_failure(
        &mut self,
        scope: &Scope,
        gap: &GapKey,
        error_code: &str,
    ) -> Result<(), Error> {
        let call = self.call();
        let (kind, id, hash) = key_parts(gap);
        self.query(
            "select gnomon.record_gap_failure($1, $2, $3, $4, $5, $6)",
            &[
                (&self.tenant.0, Type::UUID),
                (&scope.as_str(), Type::TEXT),
                (&kind, Type::TEXT),
                (&id, Type::UUID),
                (&hash, Type::TEXT),
                (&error_code, Type::TEXT),
            ],
        )
        .await?;
        self.done(call, ())
    }

    /// As [`Caller::reset_gap_failures`](crate::Caller::reset_gap_failures),
    /// in this transaction.
    pub async fn reset_gap_failures(
        &mut self,
        scope: &Scope,
        gap: Option<&GapKey>,
    ) -> Result<u64, Error> {
        let call = self.call();
        let (kind, id, hash) = match gap {
            Some(gap) => {
                let (kind, id, hash) = key_parts(gap);
                (Some(kind), id, hash)
            }
            None => (None, None, None),
        };
        let rows = self
            .query(
                "select gnomon.reset_gap_failures($1, $2, $3, $4, $5)",
                &[
                    (&self.tenant.0, Type::UUID),
                    (&scope.as_str(), Type::TEXT),
                    (&kind, Type::TEXT),
                    (&id, Type::UUID),
                    (&hash, Type::TEXT),
                ],
            )
            .await?;
        let count: i32 = scalar(&rows, "gnomon.reset_gap_failures")?;
        self.done(call, u64::try_from(count).unwrap_or(0))
    }

    /// As [`Caller::read_gap_failures`](crate::Caller::read_gap_failures), in
    /// this transaction.
    pub async fn read_gap_failures(&mut self, scope: &Scope) -> Result<Vec<GapFailure>, Error> {
        let call = self.call();
        let rows = self
            .query(
                &format!(
                    "select {} from gnomon.read_gap_failures($1, $2)",
                    GAP_FAILURE.join(", ")
                ),
                &[(&self.tenant.0, Type::UUID), (&scope.as_str(), Type::TEXT)],
            )
            .await?;
        let out = rows
            .iter()
            .map(|r| {
                gap_failure(&Columns::new(
                    r,
                    0,
                    &GAP_FAILURE,
                    "gnomon.read_gap_failures",
                ))
            })
            .collect::<Result<_, _>>()?;
        self.done(call, out)
    }
}

/// A gap's kind and the ID or hash that names it, as the Store takes them.
fn key_parts(gap: &GapKey) -> (&'static str, Option<uuid::Uuid>, Option<&str>) {
    match gap {
        GapKey::Sentence(v) => ("sentence", Some(v.0), None),
        GapKey::Embedding(hash) => ("embedding", None, Some(hash.as_str())),
        GapKey::Summary(n) => ("summary", Some(n.0), None),
        GapKey::Community(c) => ("community", Some(c.0), None),
    }
}

/// The columns of `gnomon.list_gaps` and `gnomon.list_episode_gaps`, in the
/// order [`gap`] reads them.
const GAP: [&str; 5] = ["kind", "id", "text_hash", "embed_text", "edge_id"];

/// The columns of `gnomon.read_gap_failures`, in the order [`gap_failure`]
/// reads them.
const GAP_FAILURE: [&str; 5] = ["kind", "id", "text_hash", "error_code", "recorded_at"];

/// The gaps in `rows`, each a shape of [`GAP`] that `function` returned.
fn gaps_of(rows: &[Row], function: &'static str) -> Result<Vec<Gap>, Error> {
    rows.iter()
        .map(|r| gap(&Columns::new(r, 0, &GAP, function)))
        .collect()
}

/// A gap from `columns`, a shape of [`GAP`]. A missing embedding has a hash
/// and a text, and no ID.
fn gap<R: ColumnSource>(columns: &Columns<'_, R>) -> Result<Gap, Error> {
    Ok(match columns.get::<&str>(0)? {
        "sentence" => Gap::Sentence {
            version: VersionId(columns.get(1)?),
            edge: EdgeId(columns.get(4)?),
        },
        "embedding" => Gap::Embedding {
            text_hash: columns.get(2)?,
            text: columns.get(3)?,
        },
        "summary" => Gap::Summary {
            node: NodeId(columns.get(1)?),
        },
        "community" => Gap::Community {
            community: CommunityId(columns.get(1)?),
        },
        other => return Err(columns.unexpected(0, format!("no gap kind is named {other:?}"))),
    })
}

/// A gap's failure record from `columns`, a shape of [`GAP_FAILURE`].
fn gap_failure<R: ColumnSource>(columns: &Columns<'_, R>) -> Result<GapFailure, Error> {
    let key = match columns.get::<&str>(0)? {
        "sentence" => GapKey::Sentence(VersionId(columns.get(1)?)),
        "embedding" => GapKey::Embedding(columns.get(2)?),
        "summary" => GapKey::Summary(NodeId(columns.get(1)?)),
        "community" => GapKey::Community(CommunityId(columns.get(1)?)),
        other => return Err(columns.unexpected(0, format!("no gap kind is named {other:?}"))),
    };
    Ok(GapFailure {
        key,
        error_code: columns.get(3)?,
        recorded_at: columns.get(4)?,
    })
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use tokio_postgres::types::Type;

    use super::*;
    use crate::transaction::columns::{FakeRow, assert_refuses, unexpected};

    fn id(n: u128) -> uuid::Uuid {
        uuid::Uuid::from_u128(n)
    }

    /// A row of `gnomon.list_gaps` of `kind`, with every column set.
    fn row(kind: &str) -> FakeRow {
        FakeRow::default()
            .with(&kind, Type::TEXT)
            .with(&Some(id(1)), Type::UUID)
            .with(&Some("a hash"), Type::TEXT)
            .with(&Some("a text"), Type::TEXT)
            .with(&Some(id(2)), Type::UUID)
    }

    fn decode(row: &FakeRow) -> Result<Gap, Error> {
        gap(&Columns::new(row, 0, &GAP, "gnomon.list_gaps"))
    }

    fn failure_row(kind: &str) -> FakeRow {
        FakeRow::default()
            .with(&kind, Type::TEXT)
            .with(&Some(id(1)), Type::UUID)
            .with(&Some("a hash"), Type::TEXT)
            .with(&"model.network", Type::TEXT)
            .with(
                &"2024-03-01T00:00:00Z".parse::<Timestamp>().unwrap(),
                Type::TIMESTAMPTZ,
            )
    }

    fn decode_failure(row: &FakeRow) -> Result<GapFailure, Error> {
        gap_failure(&Columns::new(
            row,
            0,
            &GAP_FAILURE,
            "gnomon.read_gap_failures",
        ))
    }

    /// Each kind of gap, with the columns it does not read.
    #[test]
    fn each_kind_of_gap_decodes_and_refuses_a_row_that_does_not_match() {
        for (kind, expected, unread) in [
            (
                "sentence",
                Gap::Sentence {
                    version: VersionId(id(1)),
                    edge: EdgeId(id(2)),
                },
                &[2, 3][..],
            ),
            (
                "embedding",
                Gap::Embedding {
                    text_hash: "a hash".into(),
                    text: "a text".into(),
                },
                &[1, 4][..],
            ),
            (
                "summary",
                Gap::Summary {
                    node: NodeId(id(1)),
                },
                &[2, 3, 4][..],
            ),
            (
                "community",
                Gap::Community {
                    community: CommunityId(id(1)),
                },
                &[2, 3, 4][..],
            ),
        ] {
            assert_eq!(decode(&row(kind)).unwrap(), expected, "{kind}");
            assert_refuses(&row(kind), "gnomon.list_gaps", &GAP, &[], unread, decode);
        }
    }

    #[test]
    fn each_kind_of_gap_failure_decodes_and_refuses_a_row_that_does_not_match() {
        for (kind, key, unread) in [
            ("sentence", GapKey::Sentence(VersionId(id(1))), 2),
            ("embedding", GapKey::Embedding("a hash".into()), 1),
            ("summary", GapKey::Summary(NodeId(id(1))), 2),
            ("community", GapKey::Community(CommunityId(id(1))), 2),
        ] {
            assert_eq!(
                decode_failure(&failure_row(kind)).unwrap(),
                GapFailure {
                    key,
                    error_code: "model.network".into(),
                    recorded_at: "2024-03-01T00:00:00Z".parse().unwrap(),
                },
                "{kind}"
            );
            assert_refuses(
                &failure_row(kind),
                "gnomon.read_gap_failures",
                &GAP_FAILURE,
                &[],
                &[unread],
                decode_failure,
            );
        }
    }

    #[test]
    fn an_unknown_gap_kind_names_the_column_and_the_kind() {
        assert_eq!(
            unexpected(decode(&row("alias"))),
            "gnomon.list_gaps, column kind: no gap kind is named \"alias\""
        );
        assert_eq!(
            unexpected(decode_failure(&failure_row("alias"))),
            "gnomon.read_gap_failures, column kind: no gap kind is named \"alias\""
        );
    }
}
