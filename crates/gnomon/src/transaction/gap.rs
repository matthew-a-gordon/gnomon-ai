//! Gaps and their failure records.

use tokio_postgres::Row;
use tokio_postgres::types::Type;

use super::Transaction;
use super::columns::time;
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
                "select kind, id, text_hash, embed_text, edge_id
                 from gnomon.list_gaps($1, $2, $3, $4, $5, $6)",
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
        let gaps: Vec<Gap> = rows.iter().map(gap).collect();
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
                "select kind, id, text_hash, embed_text, edge_id
                 from gnomon.list_episode_gaps($1, $2, $3, $4)",
                &[
                    (&self.tenant.0, Type::UUID),
                    (&scope.as_str(), Type::TEXT),
                    (&episode.0, Type::UUID),
                    (&limit, Type::INT4),
                ],
            )
            .await?;
        self.done(call, rows.iter().map(gap).collect())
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
        let count: i32 = rows[0].get(0);
        self.done(call, u64::try_from(count).unwrap_or(0))
    }

    /// As [`Caller::read_gap_failures`](crate::Caller::read_gap_failures), in
    /// this transaction.
    pub async fn read_gap_failures(&mut self, scope: &Scope) -> Result<Vec<GapFailure>, Error> {
        let call = self.call();
        let rows = self
            .query(
                "select kind, id, text_hash, error_code, recorded_at
                 from gnomon.read_gap_failures($1, $2)",
                &[(&self.tenant.0, Type::UUID), (&scope.as_str(), Type::TEXT)],
            )
            .await?;
        let mut out = Vec::with_capacity(rows.len());
        for r in &rows {
            let id = || r.get::<_, uuid::Uuid>(1);
            let key = match r.get::<_, &str>(0) {
                "sentence" => GapKey::Sentence(VersionId(id())),
                "embedding" => GapKey::Embedding(r.get(2)),
                "summary" => GapKey::Summary(NodeId(id())),
                "community" => GapKey::Community(CommunityId(id())),
                other => unreachable!("gnomon.read_gap_failures returns no {other} gaps"),
            };
            out.push(GapFailure {
                key,
                error_code: r.get(3),
                recorded_at: time(r, 4)?,
            });
        }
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

fn gap(r: &Row) -> Gap {
    // A missing embedding has a hash and a text, and no ID.
    let id = || r.get::<_, uuid::Uuid>(1);
    match r.get::<_, &str>(0) {
        "sentence" => Gap::Sentence {
            version: VersionId(id()),
            edge: EdgeId(r.get(4)),
        },
        "embedding" => Gap::Embedding {
            text_hash: r.get(2),
            text: r.get(3),
        },
        "summary" => Gap::Summary { node: NodeId(id()) },
        "community" => Gap::Community {
            community: CommunityId(id()),
        },
        other => unreachable!("gnomon.list_gaps returns no {other} gaps"),
    }
}
