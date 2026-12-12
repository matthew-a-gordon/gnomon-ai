//! Episodes: recording, reading, Episode Retraction and Erasure.

use jiff::Timestamp;

use tokio_postgres::Row;
use tokio_postgres::types::Type;

use super::Transaction;
use super::columns::{optional_time, time};
use crate::{
    EdgeId, Episode, EpisodeErasure, EpisodeId, EpisodeRetracted, EpisodeRetraction, Error,
    NewEpisode, NodeId, Scope, TenantId, VersionId,
};

/// Episodes.
impl Transaction {
    /// As [`Caller::record_episode`](crate::Caller::record_episode), in this
    /// transaction. An Episode that names another Tenant than the
    /// transaction's fails with [`Error::TenantMismatch`].
    pub async fn record_episode(&mut self, episode: &NewEpisode) -> Result<EpisodeId, Error> {
        let call = self.call();
        self.in_tenant(episode.tenant)?;
        let rows = self
            .query(
                "select gnomon.record_episode($1, $2, $3, $4, $5)",
                &[
                    (&self.tenant.0, Type::UUID),
                    (&episode.scope.as_str(), Type::TEXT),
                    (&episode.content, Type::TEXT),
                    (&episode.reference_time, Type::TIMESTAMPTZ),
                    (&episode.authority, Type::INT4),
                ],
            )
            .await?;
        self.done(call, EpisodeId(rows[0].get(0)))
    }

    /// As [`Caller::record_episode_with_id`](crate::Caller::record_episode_with_id),
    /// in this transaction.
    pub async fn record_episode_with_id(
        &mut self,
        id: EpisodeId,
        episode: &NewEpisode,
    ) -> Result<EpisodeId, Error> {
        let call = self.call();
        self.in_tenant(episode.tenant)?;
        let rows = self
            .query(
                "select gnomon.record_episode_with_id($1, $2, $3, $4, $5, $6)",
                &[
                    (&self.tenant.0, Type::UUID),
                    (&episode.scope.as_str(), Type::TEXT),
                    (&id.0, Type::UUID),
                    (&episode.content, Type::TEXT),
                    (&episode.reference_time, Type::TIMESTAMPTZ),
                    (&episode.authority, Type::INT4),
                ],
            )
            .await?;
        self.done(call, EpisodeId(rows[0].get(0)))
    }

    /// As [`Caller::read_episode`](crate::Caller::read_episode), in this
    /// transaction.
    pub async fn read_episode(&mut self, id: EpisodeId) -> Result<Option<Episode>, Error> {
        let call = self.call();
        let rows = self
            .query(
                "select tenant_id, scope, id, content, reference_time, authority, recorded_at,
                        recorded_by, retracted_at, retracted_by
                 from gnomon.read_episode($1, $2)",
                &[(&self.tenant.0, Type::UUID), (&id.0, Type::UUID)],
            )
            .await?;
        let episode = rows.first().map(episode_record).transpose()?;
        self.done(call, episode)
    }

    /// As [`Caller::retract_episode`](crate::Caller::retract_episode), in
    /// this transaction.
    pub async fn retract_episode(
        &mut self,
        episode: EpisodeId,
    ) -> Result<EpisodeRetraction, Error> {
        let call = self.call();
        let rows = self
            .query(
                "select recorded_at, versions from gnomon.retract_episode($1, $2)",
                &[(&self.tenant.0, Type::UUID), (&episode.0, Type::UUID)],
            )
            .await?;
        let row = &rows[0];
        let retraction = EpisodeRetraction {
            recorded_at: time(row, 0)?,
            retracted: row
                .get::<_, Vec<uuid::Uuid>>(1)
                .into_iter()
                .map(VersionId)
                .collect(),
        };
        self.done(call, retraction)
    }

    /// As [`Caller::erase_episode`](crate::Caller::erase_episode), in this
    /// transaction.
    pub async fn erase_episode(&mut self, episode: EpisodeId) -> Result<EpisodeErasure, Error> {
        let call = self.call();
        let rows = self
            .query(
                "select erased_at, recomputed_nodes, recomputed_edges, erased_nodes, erased_edges
                 from gnomon.erase_episode($1, $2)",
                &[(&self.tenant.0, Type::UUID), (&episode.0, Type::UUID)],
            )
            .await?;
        let row = &rows[0];
        let ids = |i: usize| row.get::<_, Vec<uuid::Uuid>>(i);
        let erasure = EpisodeErasure {
            erased_at: time(row, 0)?,
            recomputed_nodes: ids(1).into_iter().map(NodeId).collect(),
            recomputed_edges: ids(2).into_iter().map(EdgeId).collect(),
            erased_nodes: ids(3).into_iter().map(NodeId).collect(),
            erased_edges: ids(4).into_iter().map(EdgeId).collect(),
        };
        self.done(call, erasure)
    }
}

/// An Episode from a row of `gnomon.read_episode`'s columns, in their order.
fn episode_record(r: &Row) -> Result<Episode, Error> {
    let retracted_at: Option<Timestamp> = optional_time(r, 8)?;
    Ok(Episode {
        tenant: TenantId(r.get(0)),
        scope: Scope::new(r.get::<_, String>(1)),
        id: EpisodeId(r.get(2)),
        content: r.get(3),
        reference_time: time(r, 4)?,
        authority: r.get(5),
        recorded_at: time(r, 6)?,
        recorded_by: r.get(7),
        retracted: retracted_at.map(|recorded_at| EpisodeRetracted {
            recorded_at,
            recorded_by: r.get(9),
        }),
    })
}
