//! Nodes: their writes, reads and statements, and the Node Version
//! decoder.

use tokio_postgres::types::Type;

use super::Transaction;
use super::columns::{ColumnSource, Columns};
use super::graph::{Ending, Target};
use crate::{
    AsOf, BoundOutcome, BoundStatement, EndOfValidity, EpisodeId, Error, GraphErasure, NewNode,
    NodeEpisode, NodeId, NodeVersion, Patch, Retraction, Scope, ValidTime, VersionId, Versioned,
    WriteOutcome,
};

/// Node writes and statements.
impl Transaction {
    /// As [`Caller::create_node`](crate::Caller::create_node), in this
    /// transaction. A Node that names another Tenant than the transaction's
    /// fails with [`Error::TenantMismatch`].
    pub async fn create_node(
        &mut self,
        node: &NewNode,
        patch: &Patch,
    ) -> Result<(NodeId, WriteOutcome), Error> {
        let (id, outcome) = self
            .writes(node.tenant, &[(Target::NewNode(node), patch)], false)
            .await?
            .remove(0);
        match id {
            Versioned::Node(node) => Ok((node, outcome)),
            Versioned::Edge(_) => unreachable!("a new Node's write is about the Node"),
        }
    }

    /// As [`Caller::write_node`](crate::Caller::write_node), in this
    /// transaction.
    pub async fn write_node(&mut self, node: NodeId, patch: &Patch) -> Result<WriteOutcome, Error> {
        let mut done = self
            .writes(None, &[(Target::Node(node), patch)], false)
            .await?;
        Ok(done.remove(0).1)
    }

    /// As [`Caller::write_nodes`](crate::Caller::write_nodes), in this
    /// transaction.
    pub async fn write_nodes(
        &mut self,
        writes: &[(NodeId, Patch)],
    ) -> Result<Vec<WriteOutcome>, Error> {
        let targets: Vec<_> = writes
            .iter()
            .map(|(node, patch)| (Target::Node(*node), patch))
            .collect();
        Ok(self
            .writes(None, &targets, false)
            .await?
            .into_iter()
            .map(|(_, outcome)| outcome)
            .collect())
    }

    /// As [`Caller::correct_node`](crate::Caller::correct_node), in this
    /// transaction.
    pub async fn correct_node(
        &mut self,
        node: NodeId,
        patch: &Patch,
    ) -> Result<WriteOutcome, Error> {
        let mut done = self
            .writes(None, &[(Target::Node(node), patch)], true)
            .await?;
        Ok(done.remove(0).1)
    }

    /// As [`Caller::state_bound`](crate::Caller::state_bound), in this
    /// transaction.
    pub async fn state_bound(
        &mut self,
        node: NodeId,
        statement: &BoundStatement,
    ) -> Result<BoundOutcome, Error> {
        self.state_bound_of(Versioned::Node(node), statement).await
    }

    /// As [`Caller::end_node_validity`](crate::Caller::end_node_validity), in
    /// this transaction.
    pub async fn end_node_validity(
        &mut self,
        node: NodeId,
        end: &EndOfValidity,
    ) -> Result<WriteOutcome, Error> {
        self.write_ending(Versioned::Node(node), Ending::End(end))
            .await
    }

    /// As [`Caller::retract_node_version`](crate::Caller::retract_node_version),
    /// in this transaction.
    pub async fn retract_node_version(
        &mut self,
        node: NodeId,
        retraction: &Retraction,
    ) -> Result<WriteOutcome, Error> {
        self.write_ending(Versioned::Node(node), Ending::Retract(retraction))
            .await
    }

    /// As [`Caller::erase_node`](crate::Caller::erase_node), in this
    /// transaction.
    pub async fn erase_node(&mut self, node: NodeId) -> Result<GraphErasure, Error> {
        self.erase_graph("gnomon.erase_node", &node.0, Type::UUID)
            .await
    }
}

/// Node reads.
impl Transaction {
    /// As [`Caller::read_node`](crate::Caller::read_node), in this
    /// transaction.
    pub async fn read_node(
        &mut self,
        node: NodeId,
        as_of: AsOf,
    ) -> Result<Option<NodeVersion>, Error> {
        let call = self.call();
        let rows = self
            .query(
                &format!(
                    "select {} from gnomon.read_node($1, $2, $3, $4)",
                    NODE_VERSION.join(", ")
                ),
                &[
                    (&self.tenant.0, Type::UUID),
                    (&node.0, Type::UUID),
                    (&as_of.valid_at, Type::TIMESTAMPTZ),
                    (&as_of.known_at, Type::TIMESTAMPTZ),
                ],
            )
            .await?;
        let version = rows
            .first()
            .map(|r| node_version(&Columns::new(r, 0, &NODE_VERSION, "gnomon.read_node")))
            .transpose()?;
        self.done(call, version)
    }

    /// As [`Caller::read_nodes`](crate::Caller::read_nodes), in this
    /// transaction.
    pub async fn read_nodes(
        &mut self,
        nodes: &[NodeId],
        as_of: AsOf,
    ) -> Result<Vec<NodeVersion>, Error> {
        let call = self.call();
        let ids: Vec<uuid::Uuid> = nodes.iter().map(|n| n.0).collect();
        let rows = self
            .query(
                &format!(
                    "select {} from gnomon.read_nodes($1, $2, $3, $4)",
                    NODE_VERSION.join(", ")
                ),
                &[
                    (&self.tenant.0, Type::UUID),
                    (&ids, Type::UUID_ARRAY),
                    (&as_of.valid_at, Type::TIMESTAMPTZ),
                    (&as_of.known_at, Type::TIMESTAMPTZ),
                ],
            )
            .await?;
        let versions = rows
            .iter()
            .map(|r| node_version(&Columns::new(r, 0, &NODE_VERSION, "gnomon.read_nodes")))
            .collect::<Result<_, _>>()?;
        self.done(call, versions)
    }

    /// As [`Caller::list_node_statements`](crate::Caller::list_node_statements),
    /// in this transaction.
    pub async fn list_node_statements(
        &mut self,
        node: NodeId,
    ) -> Result<Vec<crate::Statement>, Error> {
        self.list_statements(node.0).await
    }

    /// As [`Caller::list_node_episodes`](crate::Caller::list_node_episodes),
    /// in this transaction.
    pub async fn list_node_episodes(&mut self, node: NodeId) -> Result<Vec<NodeEpisode>, Error> {
        let call = self.call();
        let rows = self
            .query(
                &format!(
                    "select {} from gnomon.list_node_episodes($1, $2)",
                    NODE_EPISODE.join(", ")
                ),
                &[(&self.tenant.0, Type::UUID), (&node.0, Type::UUID)],
            )
            .await?;
        let episodes = rows
            .iter()
            .map(|r| {
                node_episode(&Columns::new(
                    r,
                    0,
                    &NODE_EPISODE,
                    "gnomon.list_node_episodes",
                ))
            })
            .collect::<Result<_, _>>()?;
        self.done(call, episodes)
    }
}

/// The columns of a Node Version, as `gnomon.read_node` and
/// `gnomon.read_nodes` return them, in the order [`node_version`] reads them:
/// ID, Node, Scope, Kind, values, the two Valid-time bounds with their
/// precisions, the two Recorded-time bounds, the `uncertain` marker and the
/// merge rule. Open bounds read as nulls.
const NODE_VERSION: [&str; 13] = [
    "id",
    "node_id",
    "scope",
    "kind",
    "props",
    "nullif(valid_from, '-infinity')",
    "valid_from_precision::text",
    "nullif(valid_to, 'infinity')",
    "valid_to_precision::text",
    "recorded_from",
    "nullif(recorded_to, 'infinity')",
    "uncertain",
    "merge_rule::text",
];

/// The same columns of the neighbour's Node Version in a row of
/// `gnomon.traverse`, which names them apart from the Edge Version's, in the
/// same order. The neighbour's ID is the Node's whether or not it has a
/// Version visible, and the rest are null when it has none.
pub(super) const NEIGHBOUR_VERSION: [&str; 13] = [
    "neighbour_version_id",
    "neighbour_id",
    "neighbour_scope",
    "neighbour_kind",
    "neighbour_props",
    "nullif(neighbour_valid_from, '-infinity')",
    "neighbour_valid_from_precision::text",
    "nullif(neighbour_valid_to, 'infinity')",
    "neighbour_valid_to_precision::text",
    "neighbour_recorded_from",
    "nullif(neighbour_recorded_to, 'infinity')",
    "neighbour_uncertain",
    "neighbour_merge_rule::text",
];

/// A Node Version from `columns`, a shape of [`NODE_VERSION`] or
/// [`NEIGHBOUR_VERSION`] at its offset in the row.
pub(super) fn node_version<R: ColumnSource>(
    columns: &Columns<'_, R>,
) -> Result<NodeVersion, Error> {
    Ok(NodeVersion {
        id: VersionId(columns.get(0)?),
        node: NodeId(columns.get(1)?),
        scope: Scope::new(columns.get::<String>(2)?),
        kind: columns.get(3)?,
        values: columns.object(4)?,
        valid_time: ValidTime {
            from: columns.bound(5, 6)?,
            to: columns.bound(7, 8)?,
        },
        recorded_from: columns.get(9)?,
        recorded_to: columns.get(10)?,
        uncertain: columns.get(11)?,
        merge_rule: columns.parse(12)?,
    })
}

/// The columns of `gnomon.list_node_episodes`, in the order [`node_episode`]
/// reads them.
const NODE_EPISODE: [&str; 2] = ["episode_id", "scope"];

/// An Episode a Node draws on, from `columns`, a shape of [`NODE_EPISODE`].
fn node_episode<R: ColumnSource>(columns: &Columns<'_, R>) -> Result<NodeEpisode, Error> {
    Ok(NodeEpisode {
        episode: EpisodeId(columns.get(0)?),
        scope: Scope::new(columns.get::<String>(1)?),
    })
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use serde_json::json;
    use tokio_postgres::types::Type;

    use super::*;
    use crate::transaction::columns::{Columns, FakeRow, assert_refuses, unexpected};
    use crate::{Bound, MergeRule};

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    /// A row of `gnomon.read_node`: a Node Version valid from March 2024 to
    /// an unknown end, recorded on 2 April 2024 and still current, under the
    /// ranked merge rule.
    fn row() -> FakeRow {
        FakeRow::default()
            .with(&uuid::Uuid::from_u128(1), Type::UUID)
            .with(&uuid::Uuid::from_u128(2), Type::UUID)
            .with(&"people", Type::TEXT)
            .with(&"person", Type::TEXT)
            .with(&json!({ "name": "Ada" }), Type::JSONB)
            .with(&Some(at("2024-03-01T00:00:00Z")), Type::TIMESTAMPTZ)
            .with(&"month", Type::TEXT)
            .with(&None::<Timestamp>, Type::TIMESTAMPTZ)
            .with(&"unknown", Type::TEXT)
            .with(&at("2024-04-02T10:00:00Z"), Type::TIMESTAMPTZ)
            .with(&None::<Timestamp>, Type::TIMESTAMPTZ)
            .with(&true, Type::BOOL)
            .with(&"ranked", Type::TEXT)
    }

    fn decode(row: &FakeRow) -> Result<NodeVersion, Error> {
        node_version(&Columns::new(row, 0, &NODE_VERSION, "gnomon.read_node"))
    }

    #[test]
    fn a_well_formed_row_decodes_to_its_node_version() {
        let mut values = serde_json::Map::new();
        values.insert("name".into(), json!("Ada"));
        assert_eq!(
            decode(&row()).unwrap(),
            NodeVersion {
                id: VersionId(uuid::Uuid::from_u128(1)),
                node: NodeId(uuid::Uuid::from_u128(2)),
                scope: Scope::new("people"),
                kind: "person".into(),
                values,
                valid_time: ValidTime {
                    from: Bound::Period {
                        at: at("2024-03-01T00:00:00Z"),
                        precision: crate::Precision::Month,
                    },
                    to: Bound::Unknown,
                },
                recorded_from: at("2024-04-02T10:00:00Z"),
                recorded_to: None,
                uncertain: true,
                merge_rule: MergeRule::Ranked,
            }
        );
    }

    #[test]
    fn a_node_episode_decodes_and_refuses_a_row_that_does_not_match() {
        let row = FakeRow::default()
            .with(&uuid::Uuid::from_u128(1), Type::UUID)
            .with(&"people", Type::TEXT);
        let decode = |row: &FakeRow| {
            node_episode(&Columns::new(
                row,
                0,
                &NODE_EPISODE,
                "gnomon.list_node_episodes",
            ))
        };

        assert_eq!(
            decode(&row).unwrap(),
            NodeEpisode {
                episode: EpisodeId(uuid::Uuid::from_u128(1)),
                scope: Scope::new("people"),
            }
        );
        assert_refuses(
            &row,
            "gnomon.list_node_episodes",
            &NODE_EPISODE,
            &[],
            &[],
            decode,
        );
    }

    #[test]
    fn a_node_version_after_other_columns_decodes_from_its_offset() {
        let mut prefixed = FakeRow::default()
            .with(&"out", Type::TEXT)
            .with(&7_i32, Type::INT4);
        for column in 0..NODE_VERSION.len() {
            prefixed = prefixed.copied_from(&row(), column);
        }

        let read = node_version(&Columns::new(
            &prefixed,
            2,
            &NODE_VERSION,
            "gnomon.read_node",
        ));

        assert_eq!(read.unwrap(), decode(&row()).unwrap());
    }

    #[test]
    fn a_row_one_column_short_names_the_missing_column() {
        let message = unexpected(decode(&row().short()));

        assert_eq!(
            message,
            "gnomon.read_node, column merge_rule::text: the row has no such column"
        );
    }

    #[test]
    fn a_column_of_the_wrong_type_names_the_column() {
        let message = unexpected(decode(&row().replaced(11, &"yes", Type::TEXT)));

        assert!(
            message.starts_with("gnomon.read_node, column uncertain: cannot convert"),
            "{message}"
        );
    }

    #[test]
    fn a_null_in_a_column_that_holds_none_names_the_column() {
        let message = unexpected(decode(&row().replaced(2, &None::<String>, Type::TEXT)));

        assert_eq!(
            message,
            "gnomon.read_node, column scope: null, which the column cannot hold"
        );
    }

    #[test]
    fn an_unknown_merge_rule_names_the_column_and_the_rule() {
        let message = unexpected(decode(&row().replaced(12, &"loudest", Type::TEXT)));

        assert_eq!(
            message,
            "gnomon.read_node, column merge_rule::text: no merge rule is named \"loudest\""
        );
    }

    #[test]
    fn an_unknown_precision_names_the_column_and_the_precision() {
        let message = unexpected(decode(&row().replaced(8, &"decade", Type::TEXT)));

        assert_eq!(
            message,
            "gnomon.read_node, column valid_to_precision::text: no precision is named \"decade\""
        );
    }

    #[test]
    fn values_that_are_not_an_object_name_the_column_and_not_the_values() {
        let message = unexpected(decode(&row().replaced(4, &json!(["Ada"]), Type::JSONB)));

        assert_eq!(
            message,
            "gnomon.read_node, column props: a JSON array, where a JSON object belongs"
        );
    }

    /// A traversal row holds the neighbour's Node Version after the Edge
    /// Version's 16 columns, under the names of [`NEIGHBOUR_VERSION`].
    #[test]
    fn a_neighbour_version_decodes_from_its_offset_and_names_its_own_columns() {
        let mut traversal = FakeRow::default();
        for _ in 0..16 {
            traversal = traversal.with(&"an Edge Version column", Type::TEXT);
        }
        for column in 0..NEIGHBOUR_VERSION.len() {
            traversal = traversal.copied_from(&row(), column);
        }
        let neighbour = |row| Columns::new(row, 16, &NEIGHBOUR_VERSION, "gnomon.traverse");

        assert_eq!(
            node_version(&neighbour(&traversal)).unwrap(),
            decode(&row()).unwrap()
        );
        assert_eq!(
            unexpected(node_version(&neighbour(&traversal.clone().replaced(
                16 + 11,
                &None::<bool>,
                Type::BOOL
            )))),
            "gnomon.traverse, column neighbour_uncertain: null, which the column cannot hold"
        );
    }
}
