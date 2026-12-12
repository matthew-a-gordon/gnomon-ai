//! Edges: their writes, reads, traversal, statements and Sentences, and
//! the Edge Version decoder.

use tokio_postgres::Row;
use tokio_postgres::types::Type;

use super::Transaction;
use super::columns::{bound, object, optional_time, time};
use super::graph::{Ending, Target};
use super::node::node_version;
use crate::{
    AsOf, BoundOutcome, BoundStatement, Direction, EdgeId, EdgeVersion, EndOfValidity, Error,
    GraphErasure, MergeRule, NewEdge, NodeId, Patch, Retraction, Scope, ScopeEdge, Step, Traversal,
    ValidTime, VersionId, Versioned, WriteOutcome,
};

/// Edge writes and statements.
impl Transaction {
    /// As [`Caller::create_edge`](crate::Caller::create_edge), in this
    /// transaction. An Edge that names another Tenant than the transaction's
    /// fails with [`Error::TenantMismatch`].
    pub async fn create_edge(
        &mut self,
        edge: &NewEdge,
        patch: &Patch,
    ) -> Result<(EdgeId, WriteOutcome), Error> {
        let (id, outcome) = self
            .writes(edge.tenant, &[(Target::NewEdge(edge), patch)], false)
            .await?
            .remove(0);
        match id {
            Versioned::Edge(edge) => Ok((edge, outcome)),
            Versioned::Node(_) => unreachable!("a new Edge's write is about the Edge"),
        }
    }

    /// As [`Caller::write_edge`](crate::Caller::write_edge), in this
    /// transaction.
    pub async fn write_edge(&mut self, edge: EdgeId, patch: &Patch) -> Result<WriteOutcome, Error> {
        let mut done = self
            .writes(None, &[(Target::Edge(edge), patch)], false)
            .await?;
        Ok(done.remove(0).1)
    }

    /// As [`Caller::write_edges`](crate::Caller::write_edges), in this
    /// transaction.
    pub async fn write_edges(
        &mut self,
        writes: &[(EdgeId, Patch)],
    ) -> Result<Vec<WriteOutcome>, Error> {
        let targets: Vec<_> = writes
            .iter()
            .map(|(edge, patch)| (Target::Edge(*edge), patch))
            .collect();
        Ok(self
            .writes(None, &targets, false)
            .await?
            .into_iter()
            .map(|(_, outcome)| outcome)
            .collect())
    }

    /// As [`Caller::correct_edge`](crate::Caller::correct_edge), in this
    /// transaction.
    pub async fn correct_edge(
        &mut self,
        edge: EdgeId,
        patch: &Patch,
    ) -> Result<WriteOutcome, Error> {
        let mut done = self
            .writes(None, &[(Target::Edge(edge), patch)], true)
            .await?;
        Ok(done.remove(0).1)
    }

    /// As [`Caller::state_edge_bound`](crate::Caller::state_edge_bound), in
    /// this transaction.
    pub async fn state_edge_bound(
        &mut self,
        edge: EdgeId,
        statement: &BoundStatement,
    ) -> Result<BoundOutcome, Error> {
        self.state_bound_of(Versioned::Edge(edge), statement).await
    }

    /// As [`Caller::end_edge_validity`](crate::Caller::end_edge_validity), in
    /// this transaction.
    pub async fn end_edge_validity(
        &mut self,
        edge: EdgeId,
        end: &EndOfValidity,
    ) -> Result<WriteOutcome, Error> {
        self.write_ending(Versioned::Edge(edge), Ending::End(end))
            .await
    }

    /// As [`Caller::retract_edge_version`](crate::Caller::retract_edge_version),
    /// in this transaction.
    pub async fn retract_edge_version(
        &mut self,
        edge: EdgeId,
        retraction: &Retraction,
    ) -> Result<WriteOutcome, Error> {
        self.write_ending(Versioned::Edge(edge), Ending::Retract(retraction))
            .await
    }

    /// As [`Caller::erase_edge`](crate::Caller::erase_edge), in this
    /// transaction.
    pub async fn erase_edge(&mut self, edge: EdgeId) -> Result<GraphErasure, Error> {
        self.erase_graph(
            "select erased_at, erased_episodes, erased_nodes, erased_edges
             from gnomon.erase_edge($1, $2)",
            &edge.0,
            Type::UUID,
        )
        .await
    }
}

/// Edge reads.
impl Transaction {
    /// As [`Caller::read_edge`](crate::Caller::read_edge), in this
    /// transaction.
    pub async fn read_edge(
        &mut self,
        edge: EdgeId,
        as_of: AsOf,
    ) -> Result<Option<EdgeVersion>, Error> {
        let call = self.call();
        let rows = self
            .query(
                "select id, edge_id, scope, kind, source_id, target_id, props,
                        nullif(valid_from, '-infinity'), valid_from_precision::text,
                        nullif(valid_to, 'infinity'), valid_to_precision::text,
                        recorded_from, nullif(recorded_to, 'infinity'), uncertain,
                        merge_rule::text, sentence
                 from gnomon.read_edge($1, $2, $3, $4)",
                &[
                    (&self.tenant.0, Type::UUID),
                    (&edge.0, Type::UUID),
                    (&as_of.valid_at, Type::TIMESTAMPTZ),
                    (&as_of.known_at, Type::TIMESTAMPTZ),
                ],
            )
            .await?;
        let version = rows.first().map(|r| edge_version(r, 0)).transpose()?;
        self.done(call, version)
    }

    /// As [`Caller::read_edge_version`](crate::Caller::read_edge_version), in
    /// this transaction.
    pub async fn read_edge_version(
        &mut self,
        version: VersionId,
    ) -> Result<Option<EdgeVersion>, Error> {
        let call = self.call();
        let rows = self
            .query(
                "select id, edge_id, scope, kind, source_id, target_id, props,
                        nullif(valid_from, '-infinity'), valid_from_precision::text,
                        nullif(valid_to, 'infinity'), valid_to_precision::text,
                        recorded_from, nullif(recorded_to, 'infinity'), uncertain,
                        merge_rule::text, sentence
                 from gnomon.read_edge_version($1, $2)",
                &[(&self.tenant.0, Type::UUID), (&version.0, Type::UUID)],
            )
            .await?;
        let version = rows.first().map(|r| edge_version(r, 0)).transpose()?;
        self.done(call, version)
    }

    /// As [`Caller::traverse`](crate::Caller::traverse), in this transaction.
    pub async fn traverse(
        &mut self,
        node: NodeId,
        as_of: AsOf,
        traversal: &Traversal,
    ) -> Result<Vec<Step>, Error> {
        let call = self.call();
        let kinds = (!traversal.kinds.is_empty()).then_some(&traversal.kinds);
        let direction = traversal.direction.as_sql();
        let rows = self
            .query(
                "select id, edge_id, scope, kind, source_id, target_id, props,
                        nullif(valid_from, '-infinity'), valid_from_precision::text,
                        nullif(valid_to, 'infinity'), valid_to_precision::text,
                        recorded_from, nullif(recorded_to, 'infinity'), uncertain,
                        merge_rule::text, sentence,
                        neighbour_version_id, neighbour_id, neighbour_scope, neighbour_kind,
                        neighbour_props,
                        nullif(neighbour_valid_from, '-infinity'),
                        neighbour_valid_from_precision::text,
                        nullif(neighbour_valid_to, 'infinity'),
                        neighbour_valid_to_precision::text,
                        neighbour_recorded_from, nullif(neighbour_recorded_to, 'infinity'),
                        neighbour_uncertain, neighbour_merge_rule::text,
                        direction
                 from gnomon.traverse($1, $2, $3, $4, $5, $6)",
                &[
                    (&self.tenant.0, Type::UUID),
                    (&node.0, Type::UUID),
                    (&as_of.valid_at, Type::TIMESTAMPTZ),
                    (&as_of.known_at, Type::TIMESTAMPTZ),
                    (&direction, Type::TEXT),
                    (&kinds, Type::TEXT_ARRAY),
                ],
            )
            .await?;
        let steps = rows
            .iter()
            .map(|r| {
                Ok(Step {
                    direction: Direction::from_sql(r.get(29)),
                    edge: edge_version(r, 0)?,
                    neighbour: NodeId(r.get(17)),
                    neighbour_version: r
                        .get::<_, Option<uuid::Uuid>>(16)
                        .map(|_| node_version(r, 16))
                        .transpose()?,
                })
            })
            .collect::<Result<_, Error>>()?;
        self.done(call, steps)
    }

    /// As [`Caller::list_edge_statements`](crate::Caller::list_edge_statements),
    /// in this transaction.
    pub async fn list_edge_statements(
        &mut self,
        edge: EdgeId,
    ) -> Result<Vec<crate::Statement>, Error> {
        self.list_statements(edge.0).await
    }

    /// As [`Caller::read_scope_edges`](crate::Caller::read_scope_edges), in
    /// this transaction.
    pub async fn read_scope_edges(
        &mut self,
        scope: &Scope,
        as_of: AsOf,
    ) -> Result<Vec<ScopeEdge>, Error> {
        let call = self.call();
        let rows = self
            .query(
                "select version_id, edge_id, kind, source_id, target_id, recorded_from, sentence
                 from gnomon.read_scope_edges($1, $2, $3, $4)",
                &[
                    (&self.tenant.0, Type::UUID),
                    (&scope.as_str(), Type::TEXT),
                    (&as_of.valid_at, Type::TIMESTAMPTZ),
                    (&as_of.known_at, Type::TIMESTAMPTZ),
                ],
            )
            .await?;
        let edges = rows
            .iter()
            .map(|r| {
                Ok(ScopeEdge {
                    version: VersionId(r.get(0)),
                    edge: EdgeId(r.get(1)),
                    kind: r.get(2),
                    source: NodeId(r.get(3)),
                    target: NodeId(r.get(4)),
                    recorded_from: time(r, 5)?,
                    sentence: r.get(6),
                })
            })
            .collect::<Result<_, Error>>()?;
        self.done(call, edges)
    }
}

/// Sentences.
impl Transaction {
    /// As [`Caller::store_sentence`](crate::Caller::store_sentence), in this
    /// transaction.
    pub async fn store_sentence(
        &mut self,
        version: VersionId,
        sentence: &str,
    ) -> Result<(), Error> {
        let call = self.call();
        self.query(
            "select gnomon.store_sentence($1, $2, $3)",
            &[
                (&self.tenant.0, Type::UUID),
                (&version.0, Type::UUID),
                (&sentence, Type::TEXT),
            ],
        )
        .await?;
        self.done(call, ())
    }
}

/// An Edge Version from the 16 columns of `row` from `at` on: ID, Edge,
/// Scope, Kind, source, target, then as [`node_version`] from the values on,
/// and last the Sentence.
pub(super) fn edge_version(row: &Row, at: usize) -> Result<EdgeVersion, Error> {
    Ok(EdgeVersion {
        id: VersionId(row.get(at)),
        edge: EdgeId(row.get(at + 1)),
        scope: Scope::new(row.get::<_, String>(at + 2)),
        kind: row.get(at + 3),
        source: NodeId(row.get(at + 4)),
        target: NodeId(row.get(at + 5)),
        values: object(row.get(at + 6)),
        valid_time: ValidTime {
            from: bound(optional_time(row, at + 7)?, row.get(at + 8)),
            to: bound(optional_time(row, at + 9)?, row.get(at + 10)),
        },
        recorded_from: time(row, at + 11)?,
        recorded_to: optional_time(row, at + 12)?,
        uncertain: row.get(at + 13),
        merge_rule: MergeRule::from_sql(row.get(at + 14)),
        sentence: row.get(at + 15),
    })
}
