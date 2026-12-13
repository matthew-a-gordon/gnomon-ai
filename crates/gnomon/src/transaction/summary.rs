//! Summaries and Communities.

use tokio_postgres::Row;
use tokio_postgres::types::{ToSql, Type};

use super::Transaction;
use super::columns::{ColumnSource, Columns, scalar};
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
                "gnomon.write_summary",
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
                "gnomon.write_community",
                "select gnomon.write_community($1, $2, $3, $4, $5, $6, $7, $8, $9, $10)",
                &params,
            )
            .await?;
        Ok(CommunityId(id))
    }

    /// Runs one Summary or Community write, with the Tenant first.
    async fn write_derived(
        &mut self,
        function: &'static str,
        sql: &'static str,
        params: &[(&(dyn ToSql + Sync), Type)],
    ) -> Result<uuid::Uuid, Error> {
        let call = self.call();
        let tenant = self.tenant;
        let mut all: Vec<(&(dyn ToSql + Sync), Type)> = vec![(&tenant.0, Type::UUID)];
        all.extend(params.iter().cloned());
        let rows = self.query(sql, &all).await?;
        self.done(call, scalar(&rows, function)?)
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
                &format!(
                    "select {} from gnomon.read_summaries($1, $2, $3, $4)",
                    SUMMARY.join(", ")
                ),
                &[
                    (&self.tenant.0, Type::UUID),
                    (&node.0, Type::UUID),
                    (&as_of.valid_at, Type::TIMESTAMPTZ),
                    (&as_of.known_at, Type::TIMESTAMPTZ),
                ],
            )
            .await?;
        let summaries = summaries_of(&rows, "gnomon.read_summaries")?;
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
                &format!(
                    "select {} from gnomon.read_communities($1, $2, $3, $4)",
                    COMMUNITY.join(", ")
                ),
                &[
                    (&self.tenant.0, Type::UUID),
                    (&node.0, Type::UUID),
                    (&as_of.valid_at, Type::TIMESTAMPTZ),
                    (&as_of.known_at, Type::TIMESTAMPTZ),
                ],
            )
            .await?;
        let communities = communities_of(&rows, "gnomon.read_communities")?;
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
                &format!(
                    "select {} from gnomon.read_scope_communities($1, $2)",
                    COMMUNITY.join(", ")
                ),
                &[(&self.tenant.0, Type::UUID), (&scope.as_str(), Type::TEXT)],
            )
            .await?;
        let communities = communities_of(&rows, "gnomon.read_scope_communities")?;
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
                &format!(
                    "select {} from gnomon.read_scope_summaries($1, $2, $3, $4)",
                    SUMMARY.join(", ")
                ),
                &[
                    (&self.tenant.0, Type::UUID),
                    (&scope.as_str(), Type::TEXT),
                    (&as_of.valid_at, Type::TIMESTAMPTZ),
                    (&as_of.known_at, Type::TIMESTAMPTZ),
                ],
            )
            .await?;
        let summaries = summaries_of(&rows, "gnomon.read_scope_summaries")?;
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
                &format!(
                    "select {} from gnomon.read_community($1, $2, $3, $4)",
                    COMMUNITY.join(", ")
                ),
                &[
                    (&self.tenant.0, Type::UUID),
                    (&id.0, Type::UUID),
                    (&as_of.valid_at, Type::TIMESTAMPTZ),
                    (&as_of.known_at, Type::TIMESTAMPTZ),
                ],
            )
            .await?;
        let communities = communities_of(&rows, "gnomon.read_community")?;
        self.done(call, communities.into_iter().next())
    }
}

/// The columns of a Summary, as `gnomon.read_summaries` and
/// `gnomon.read_scope_summaries` return it, in the order [`summary_record`]
/// reads them. The last three are its Citations.
const SUMMARY: [&str; 10] = [
    "id",
    "scope",
    "node_id",
    "content",
    "as_of_valid",
    "recorded_from",
    "recorded_to",
    "cited_episodes",
    "cited_properties",
    "cited_places",
];

/// The columns of a Community, as `gnomon.read_communities`,
/// `gnomon.read_scope_communities` and `gnomon.read_community` return it, in
/// the order [`community`] reads them.
const COMMUNITY: [&str; 11] = [
    "id",
    "scope",
    "members",
    "content",
    "as_of_valid",
    "recorded_from",
    "recorded_to",
    "cited_episodes",
    "cited_properties",
    "cited_places",
    "lasting_id",
];

/// The Summaries in `rows`, each a shape of [`SUMMARY`] that `function`
/// returned.
fn summaries_of(rows: &[Row], function: &'static str) -> Result<Vec<Summary>, Error> {
    rows.iter()
        .map(|r| summary_record(&Columns::new(r, 0, &SUMMARY, function)))
        .collect()
}

/// The Communities in `rows`, each a shape of [`COMMUNITY`] that `function`
/// returned.
fn communities_of(rows: &[Row], function: &'static str) -> Result<Vec<Community>, Error> {
    rows.iter()
        .map(|r| community(&Columns::new(r, 0, &COMMUNITY, function)))
        .collect()
}

/// A Summary from `columns`, a shape of [`SUMMARY`].
fn summary_record<R: ColumnSource>(columns: &Columns<'_, R>) -> Result<Summary, Error> {
    Ok(Summary {
        id: SummaryId(columns.get(0)?),
        scope: Scope::new(columns.get::<String>(1)?),
        node: NodeId(columns.get(2)?),
        content: columns.get(3)?,
        as_of_valid: columns.get(4)?,
        recorded_from: columns.get(5)?,
        recorded_to: columns.get(6)?,
        citations: derived_citations(columns, 7)?,
    })
}

/// A Community from `columns`, a shape of [`COMMUNITY`].
fn community<R: ColumnSource>(columns: &Columns<'_, R>) -> Result<Community, Error> {
    Ok(Community {
        id: CommunityId(columns.get(0)?),
        lasting_id: LastingCommunityId(columns.get(10)?),
        scope: Scope::new(columns.get::<String>(1)?),
        members: columns.ids(2, NodeId)?,
        content: columns.get(3)?,
        as_of_valid: columns.get(4)?,
        recorded_from: columns.get(5)?,
        recorded_to: columns.get(6)?,
        citations: derived_citations(columns, 7)?,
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

/// The Citations in the three array columns of `columns` from `at` on: the
/// Episodes, the properties and the places.
fn derived_citations<R: ColumnSource>(
    columns: &Columns<'_, R>,
    at: usize,
) -> Result<Vec<DerivedCitation>, Error> {
    let episodes = columns.ids(at, EpisodeId)?;
    let properties: Vec<Option<String>> = columns.get(at + 1)?;
    let places: Vec<Option<String>> = columns.get(at + 2)?;
    Ok(episodes
        .into_iter()
        .zip(properties)
        .zip(places)
        .map(|((episode, property), place)| DerivedCitation {
            episode,
            property,
            place,
        })
        .collect())
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use tokio_postgres::types::Type;

    use super::*;
    use crate::transaction::columns::{FakeRow, assert_refuses};

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn id(n: u128) -> uuid::Uuid {
        uuid::Uuid::from_u128(n)
    }

    /// `row` with the times of a Summary or a Community no longer current,
    /// and its Citations of two Episodes.
    fn with_times_and_citations(row: FakeRow) -> FakeRow {
        row.with(&at("2024-01-01T00:00:00Z"), Type::TIMESTAMPTZ)
            .with(&at("2024-02-01T00:00:00Z"), Type::TIMESTAMPTZ)
            .with(&Some(at("2024-03-01T00:00:00Z")), Type::TIMESTAMPTZ)
            .with(&vec![id(5), id(6)], Type::UUID_ARRAY)
            .with(&vec![Some("name"), None], Type::TEXT_ARRAY)
            .with(&vec![None, Some("line 2")], Type::TEXT_ARRAY)
    }

    fn citations() -> Vec<DerivedCitation> {
        vec![
            DerivedCitation {
                episode: EpisodeId(id(5)),
                property: Some("name".into()),
                place: None,
            },
            DerivedCitation {
                episode: EpisodeId(id(6)),
                property: None,
                place: Some("line 2".into()),
            },
        ]
    }

    #[test]
    fn a_summary_decodes_and_refuses_a_row_that_does_not_match() {
        let row = with_times_and_citations(
            FakeRow::default()
                .with(&id(1), Type::UUID)
                .with(&"people", Type::TEXT)
                .with(&id(2), Type::UUID)
                .with(&"Ada is an engineer.", Type::TEXT),
        );
        let decode = |row: &FakeRow| {
            summary_record(&Columns::new(row, 0, &SUMMARY, "gnomon.read_summaries"))
        };

        assert_eq!(
            decode(&row).unwrap(),
            Summary {
                id: SummaryId(id(1)),
                scope: Scope::new("people"),
                node: NodeId(id(2)),
                content: "Ada is an engineer.".into(),
                as_of_valid: at("2024-01-01T00:00:00Z"),
                recorded_from: at("2024-02-01T00:00:00Z"),
                recorded_to: Some(at("2024-03-01T00:00:00Z")),
                citations: citations(),
            }
        );
        assert_refuses(&row, "gnomon.read_summaries", &SUMMARY, &[6], &[], decode);
    }

    #[test]
    fn a_community_decodes_and_refuses_a_row_that_does_not_match() {
        let row = with_times_and_citations(
            FakeRow::default()
                .with(&id(1), Type::UUID)
                .with(&"people", Type::TEXT)
                .with(&vec![id(2), id(3)], Type::UUID_ARRAY)
                .with(&"The engineers.", Type::TEXT),
        )
        .with(&id(4), Type::UUID);
        let decode =
            |row: &FakeRow| community(&Columns::new(row, 0, &COMMUNITY, "gnomon.read_community"));

        assert_eq!(
            decode(&row).unwrap(),
            Community {
                id: CommunityId(id(1)),
                lasting_id: LastingCommunityId(id(4)),
                scope: Scope::new("people"),
                members: vec![NodeId(id(2)), NodeId(id(3))],
                content: "The engineers.".into(),
                as_of_valid: at("2024-01-01T00:00:00Z"),
                recorded_from: at("2024-02-01T00:00:00Z"),
                recorded_to: Some(at("2024-03-01T00:00:00Z")),
                citations: citations(),
            }
        );
        assert_refuses(&row, "gnomon.read_community", &COMMUNITY, &[6], &[], decode);
    }
}
