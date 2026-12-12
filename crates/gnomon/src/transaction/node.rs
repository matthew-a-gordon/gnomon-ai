//! Nodes: their writes, reads and statements, and the Node Version
//! decoder.

use tokio_postgres::Row;
use tokio_postgres::types::Type;

use super::Transaction;
use super::columns::{bound, object, optional_time, time};
use super::graph::{Ending, Target};
use crate::{
    AsOf, BoundOutcome, BoundStatement, EndOfValidity, EpisodeId, Error, GraphErasure, MergeRule,
    NewNode, NodeEpisode, NodeId, NodeVersion, Patch, Retraction, Scope, ValidTime, VersionId,
    Versioned, WriteOutcome,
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
        self.erase_graph(
            "select erased_at, erased_episodes, erased_nodes, erased_edges
             from gnomon.erase_node($1, $2)",
            &node.0,
            Type::UUID,
        )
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
                "select id, node_id, scope, kind, props,
                        nullif(valid_from, '-infinity'), valid_from_precision::text,
                        nullif(valid_to, 'infinity'), valid_to_precision::text,
                        recorded_from, nullif(recorded_to, 'infinity'), uncertain,
                        merge_rule::text
                 from gnomon.read_node($1, $2, $3, $4)",
                &[
                    (&self.tenant.0, Type::UUID),
                    (&node.0, Type::UUID),
                    (&as_of.valid_at, Type::TIMESTAMPTZ),
                    (&as_of.known_at, Type::TIMESTAMPTZ),
                ],
            )
            .await?;
        let version = rows.first().map(|r| node_version(r, 0)).transpose()?;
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
                "select id, node_id, scope, kind, props,
                        nullif(valid_from, '-infinity'), valid_from_precision::text,
                        nullif(valid_to, 'infinity'), valid_to_precision::text,
                        recorded_from, nullif(recorded_to, 'infinity'), uncertain,
                        merge_rule::text
                 from gnomon.read_nodes($1, $2, $3, $4)",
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
            .map(|r| node_version(r, 0))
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
                "select episode_id, scope from gnomon.list_node_episodes($1, $2)",
                &[(&self.tenant.0, Type::UUID), (&node.0, Type::UUID)],
            )
            .await?;
        let episodes = rows
            .iter()
            .map(|r| NodeEpisode {
                episode: EpisodeId(r.get(0)),
                scope: Scope::new(r.get::<_, String>(1)),
            })
            .collect();
        self.done(call, episodes)
    }
}

/// A Node Version from the 13 columns of `row` from `at` on: ID, Node,
/// Scope, Kind, values, the four bounds with their precisions, the two
/// Recorded-time bounds, the `uncertain` marker and the merge rule, with open
/// bounds as nulls.
pub(super) fn node_version(row: &Row, at: usize) -> Result<NodeVersion, Error> {
    Ok(NodeVersion {
        id: VersionId(row.get(at)),
        node: NodeId(row.get(at + 1)),
        scope: Scope::new(row.get::<_, String>(at + 2)),
        kind: row.get(at + 3),
        values: object(row.get(at + 4)),
        valid_time: ValidTime {
            from: bound(optional_time(row, at + 5)?, row.get(at + 6)),
            to: bound(optional_time(row, at + 7)?, row.get(at + 8)),
        },
        recorded_from: time(row, at + 9)?,
        recorded_to: optional_time(row, at + 10)?,
        uncertain: row.get(at + 11),
        merge_rule: MergeRule::from_sql(row.get(at + 12)),
    })
}
