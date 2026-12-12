//! Summaries and Communities.

use tokio_postgres::Row;
use tokio_postgres::types::{ToSql, Type};

use super::Transaction;
use super::columns::{optional_time, time};
use crate::{
    AsOf, Community, CommunityId, DerivedCitation, EpisodeId, Error, LastingCommunityId,
    NewCommunity, NewSummary, NodeId, Scope, Summary, SummaryId,
};

/// Summaries and Communities (ADR-0014, ADR-0015).
impl Transaction {
    /// As [`Caller::write_summary`](crate::Caller::write_summary), in this
    /// transaction.
    pub async fn write_summary(&mut self, summary: &NewSummary) -> Result<SummaryId, Error> {
        let (episodes, properties, places) = citation_columns(&summary.citations);
        let params: [(&(dyn ToSql + Sync), Type); 7] = [
            (&summary.scope.as_str(), Type::TEXT),
            (&summary.node.0, Type::UUID),
            (&summary.content, Type::TEXT),
            (&summary.as_of_valid, Type::TIMESTAMPTZ),
            (&episodes, Type::UUID_ARRAY),
            (&properties, Type::TEXT_ARRAY),
            (&places, Type::TEXT_ARRAY),
        ];
        let id = self
            .write_derived(
                "select gnomon.write_summary($1, $2, $3, $4, $5, $6, $7, $8)",
                &params,
            )
            .await?;
        Ok(SummaryId(id))
    }

    /// As [`Caller::write_community`](crate::Caller::write_community), in
    /// this transaction.
    pub async fn write_community(
        &mut self,
        community: &NewCommunity,
    ) -> Result<CommunityId, Error> {
        let (episodes, properties, places) = citation_columns(&community.citations);
        let replaces: Vec<uuid::Uuid> = community.replaces.iter().map(|c| c.0).collect();
        let inherits: Option<uuid::Uuid> = community.inherits.map(|c| c.0);
        let members: Vec<uuid::Uuid> = community.members.iter().map(|n| n.0).collect();
        let params: [(&(dyn ToSql + Sync), Type); 9] = [
            (&community.scope.as_str(), Type::TEXT),
            (&replaces, Type::UUID_ARRAY),
            (&inherits, Type::UUID),
            (&members, Type::UUID_ARRAY),
            (&community.content, Type::TEXT),
            (&community.as_of_valid, Type::TIMESTAMPTZ),
            (&episodes, Type::UUID_ARRAY),
            (&properties, Type::TEXT_ARRAY),
            (&places, Type::TEXT_ARRAY),
        ];
        let id = self
            .write_derived(
                "select gnomon.write_community($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
                &params,
            )
            .await?;
        Ok(CommunityId(id))
    }

    /// Runs one Summary or Community write, with the Tenant first.
    async fn write_derived(
        &mut self,
        sql: &'static str,
        params: &[(&(dyn ToSql + Sync), Type)],
    ) -> Result<uuid::Uuid, Error> {
        let call = self.call();
        let tenant = self.tenant;
        let mut all: Vec<(&(dyn ToSql + Sync), Type)> = vec![(&tenant.0, Type::UUID)];
        all.extend(params.iter().cloned());
        let rows = self.query(sql, &all).await?;
        self.done(call, rows[0].get(0))
    }

    /// As [`Caller::read_summaries`](crate::Caller::read_summaries), in this
    /// transaction.
    pub async fn read_summaries(
        &mut self,
        node: NodeId,
        as_of: AsOf,
    ) -> Result<Vec<Summary>, Error> {
        let call = self.call();
        let rows = self
            .query(
                "select id, scope, node_id, content, as_of_valid, recorded_from, recorded_to,
                        cited_episodes, cited_properties, cited_places
                 from gnomon.read_summaries($1, $2, $3, $4)",
                &[
                    (&self.tenant.0, Type::UUID),
                    (&node.0, Type::UUID),
                    (&as_of.valid_at, Type::TIMESTAMPTZ),
                    (&as_of.known_at, Type::TIMESTAMPTZ),
                ],
            )
            .await?;
        let summaries = rows
            .iter()
            .map(|r| {
                Ok(Summary {
                    id: SummaryId(r.get(0)),
                    scope: Scope::new(r.get::<_, String>(1)),
                    node: NodeId(r.get(2)),
                    content: r.get(3),
                    as_of_valid: time(r, 4)?,
                    recorded_from: time(r, 5)?,
                    recorded_to: optional_time(r, 6)?,
                    citations: derived_citations(r, 7),
                })
            })
            .collect::<Result<_, Error>>()?;
        self.done(call, summaries)
    }

    /// As [`Caller::read_communities`](crate::Caller::read_communities), in
    /// this transaction.
    pub async fn read_communities(
        &mut self,
        node: NodeId,
        as_of: AsOf,
    ) -> Result<Vec<Community>, Error> {
        let call = self.call();
        let rows = self
            .query(
                "select id, scope, members, content, as_of_valid, recorded_from, recorded_to,
                        cited_episodes, cited_properties, cited_places, lasting_id
                 from gnomon.read_communities($1, $2, $3, $4)",
                &[
                    (&self.tenant.0, Type::UUID),
                    (&node.0, Type::UUID),
                    (&as_of.valid_at, Type::TIMESTAMPTZ),
                    (&as_of.known_at, Type::TIMESTAMPTZ),
                ],
            )
            .await?;
        let communities = rows.iter().map(community).collect::<Result<_, Error>>()?;
        self.done(call, communities)
    }

    /// As [`Caller::end_community`](crate::Caller::end_community), in this
    /// transaction.
    pub async fn end_community(
        &mut self,
        scope: &Scope,
        community: CommunityId,
    ) -> Result<(), Error> {
        let call = self.call();
        self.query(
            "select gnomon.end_community($1, $2, $3)",
            &[
                (&self.tenant.0, Type::UUID),
                (&scope.as_str(), Type::TEXT),
                (&community.0, Type::UUID),
            ],
        )
        .await?;
        self.done(call, ())
    }

    /// As [`Caller::read_scope_communities`](crate::Caller::read_scope_communities),
    /// in this transaction.
    pub async fn read_scope_communities(&mut self, scope: &Scope) -> Result<Vec<Community>, Error> {
        let call = self.call();
        let rows = self
            .query(
                "select id, scope, members, content, as_of_valid, recorded_from, recorded_to,
                        cited_episodes, cited_properties, cited_places, lasting_id
                 from gnomon.read_scope_communities($1, $2)",
                &[(&self.tenant.0, Type::UUID), (&scope.as_str(), Type::TEXT)],
            )
            .await?;
        let communities = rows.iter().map(community).collect::<Result<_, Error>>()?;
        self.done(call, communities)
    }

    /// As [`Caller::read_scope_summaries`](crate::Caller::read_scope_summaries),
    /// in this transaction.
    pub async fn read_scope_summaries(
        &mut self,
        scope: &Scope,
        as_of: AsOf,
    ) -> Result<Vec<Summary>, Error> {
        let call = self.call();
        let rows = self
            .query(
                "select id, scope, node_id, content, as_of_valid, recorded_from, recorded_to,
                        cited_episodes, cited_properties, cited_places
                 from gnomon.read_scope_summaries($1, $2, $3, $4)",
                &[
                    (&self.tenant.0, Type::UUID),
                    (&scope.as_str(), Type::TEXT),
                    (&as_of.valid_at, Type::TIMESTAMPTZ),
                    (&as_of.known_at, Type::TIMESTAMPTZ),
                ],
            )
            .await?;
        let summaries = rows
            .iter()
            .map(|r| {
                Ok(Summary {
                    id: SummaryId(r.get(0)),
                    scope: Scope::new(r.get::<_, String>(1)),
                    node: NodeId(r.get(2)),
                    content: r.get(3),
                    as_of_valid: time(r, 4)?,
                    recorded_from: time(r, 5)?,
                    recorded_to: optional_time(r, 6)?,
                    citations: derived_citations(r, 7),
                })
            })
            .collect::<Result<_, Error>>()?;
        self.done(call, summaries)
    }

    /// As [`Caller::read_community`](crate::Caller::read_community), in
    /// this transaction.
    pub async fn read_community(
        &mut self,
        id: CommunityId,
        as_of: AsOf,
    ) -> Result<Option<Community>, Error> {
        let call = self.call();
        let rows = self
            .query(
                "select id, scope, members, content, as_of_valid, recorded_from, recorded_to,
                        cited_episodes, cited_properties, cited_places, lasting_id
                 from gnomon.read_community($1, $2, $3, $4)",
                &[
                    (&self.tenant.0, Type::UUID),
                    (&id.0, Type::UUID),
                    (&as_of.valid_at, Type::TIMESTAMPTZ),
                    (&as_of.known_at, Type::TIMESTAMPTZ),
                ],
            )
            .await?;
        let communities: Vec<Community> =
            rows.iter().map(community).collect::<Result<_, Error>>()?;
        self.done(call, communities.into_iter().next())
    }
}

/// A Community from a row of `gnomon.read_communities` or
/// `gnomon.read_scope_communities`: the ID, the Scope, the members, the text,
/// the times and the three Citation arrays, then the lasting ID.
fn community(r: &Row) -> Result<Community, Error> {
    Ok(Community {
        id: CommunityId(r.get(0)),
        lasting_id: LastingCommunityId(r.get(10)),
        scope: Scope::new(r.get::<_, String>(1)),
        members: r
            .get::<_, Vec<uuid::Uuid>>(2)
            .into_iter()
            .map(NodeId)
            .collect(),
        content: r.get(3),
        as_of_valid: time(r, 4)?,
        recorded_from: time(r, 5)?,
        recorded_to: optional_time(r, 6)?,
        citations: derived_citations(r, 7),
    })
}

/// The three parallel arrays the write functions take for Citations.
type CitationColumns = (Vec<uuid::Uuid>, Vec<Option<String>>, Vec<Option<String>>);

pub(super) fn citation_columns(citations: &[DerivedCitation]) -> CitationColumns {
    (
        citations.iter().map(|c| c.episode.0).collect(),
        citations.iter().map(|c| c.property.clone()).collect(),
        citations.iter().map(|c| c.place.clone()).collect(),
    )
}

/// The Citations in the three array columns of `row` from `at` on: the
/// Episodes, the properties and the places.
pub(super) fn derived_citations(row: &Row, at: usize) -> Vec<DerivedCitation> {
    let episodes: Vec<uuid::Uuid> = row.get(at);
    let properties: Vec<Option<String>> = row.get(at + 1);
    let places: Vec<Option<String>> = row.get(at + 2);
    episodes
        .into_iter()
        .zip(properties)
        .zip(places)
        .map(|((episode, property), place)| DerivedCitation {
            episode: EpisodeId(episode),
            property,
            place,
        })
        .collect()
}
