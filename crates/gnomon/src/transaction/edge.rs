//! Edges: their writes, reads, traversal, statements and Sentences, and
//! the Edge Version decoder.

use tokio_postgres::types::Type;

use super::Transaction;
use super::columns::{ColumnSource, Columns};
use super::graph::{Ending, Target};
use super::node::{NEIGHBOUR_VERSION, node_version};
use crate::{
    AsOf, BoundOutcome, BoundStatement, EdgeId, EdgeVersion, EndOfValidity, Error, GraphErasure,
    NewEdge, NodeId, Patch, Retraction, Scope, ScopeEdge, Step, Traversal, ValidTime, VersionId,
    Versioned, WriteOutcome,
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
        self.erase_graph("gnomon.erase_edge", &edge.0, Type::UUID)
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
                &format!(
                    "select {} from gnomon.read_edge($1, $2, $3, $4)",
                    EDGE_VERSION.join(", ")
                ),
                &[
                    (&self.tenant.0, Type::UUID),
                    (&edge.0, Type::UUID),
                    (&as_of.valid_at, Type::TIMESTAMPTZ),
                    (&as_of.known_at, Type::TIMESTAMPTZ),
                ],
            )
            .await?;
        let version = rows
            .first()
            .map(|r| edge_version(&Columns::new(r, 0, &EDGE_VERSION, "gnomon.read_edge")))
            .transpose()?;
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
                &format!(
                    "select {} from gnomon.read_edge_version($1, $2)",
                    EDGE_VERSION.join(", ")
                ),
                &[(&self.tenant.0, Type::UUID), (&version.0, Type::UUID)],
            )
            .await?;
        let version = rows
            .first()
            .map(|r| {
                edge_version(&Columns::new(
                    r,
                    0,
                    &EDGE_VERSION,
                    "gnomon.read_edge_version",
                ))
            })
            .transpose()?;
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
                &format!(
                    "select {}, {}, {} from gnomon.traverse($1, $2, $3, $4, $5, $6)",
                    EDGE_VERSION.join(", "),
                    NEIGHBOUR_VERSION.join(", "),
                    STEP_DIRECTION[0]
                ),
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
        let steps = rows.iter().map(step).collect::<Result<_, Error>>()?;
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
                &format!(
                    "select {} from gnomon.read_scope_edges($1, $2, $3, $4)",
                    SCOPE_EDGE.join(", ")
                ),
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
            .map(|r| scope_edge(&Columns::new(r, 0, &SCOPE_EDGE, "gnomon.read_scope_edges")))
            .collect::<Result<_, _>>()?;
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

/// The columns of an Edge Version, as `gnomon.read_edge`,
/// `gnomon.read_edge_version` and `gnomon.traverse` return them, in the order
/// [`edge_version`] reads them: ID, Edge, Scope, Kind, source, target, then
/// the columns of a Node Version from the values on, and last the Sentence.
/// Open bounds read as nulls.
const EDGE_VERSION: [&str; 16] = [
    "id",
    "edge_id",
    "scope",
    "kind",
    "source_id",
    "target_id",
    "props",
    "nullif(valid_from, '-infinity')",
    "valid_from_precision::text",
    "nullif(valid_to, 'infinity')",
    "valid_to_precision::text",
    "recorded_from",
    "nullif(recorded_to, 'infinity')",
    "uncertain",
    "merge_rule::text",
    "sentence",
];

/// An Edge Version from `columns`, a shape of [`EDGE_VERSION`] at its offset
/// in the row.
fn edge_version<R: ColumnSource>(columns: &Columns<'_, R>) -> Result<EdgeVersion, Error> {
    Ok(EdgeVersion {
        id: VersionId(columns.get(0)?),
        edge: EdgeId(columns.get(1)?),
        scope: Scope::new(columns.get::<String>(2)?),
        kind: columns.get(3)?,
        source: NodeId(columns.get(4)?),
        target: NodeId(columns.get(5)?),
        values: columns.object(6)?,
        valid_time: ValidTime {
            from: columns.bound(7, 8)?,
            to: columns.bound(9, 10)?,
        },
        recorded_from: columns.get(11)?,
        recorded_to: columns.get(12)?,
        uncertain: columns.get(13)?,
        merge_rule: columns.parse(14)?,
        sentence: columns.get(15)?,
    })
}

/// The column of `gnomon.traverse` that holds which way a Step followed its
/// Edge. A traversal's row is an [`EDGE_VERSION`], then a
/// [`NEIGHBOUR_VERSION`], then this.
const STEP_DIRECTION: [&str; 1] = ["direction"];

/// A Step of a traversal from a row of `gnomon.traverse`. A neighbour with no
/// Version visible has its ID and nulls.
fn step<R: ColumnSource>(row: &R) -> Result<Step, Error> {
    let edge = Columns::new(row, 0, &EDGE_VERSION, "gnomon.traverse");
    let neighbour = Columns::new(
        row,
        EDGE_VERSION.len(),
        &NEIGHBOUR_VERSION,
        "gnomon.traverse",
    );
    let direction = Columns::new(
        row,
        EDGE_VERSION.len() + NEIGHBOUR_VERSION.len(),
        &STEP_DIRECTION,
        "gnomon.traverse",
    );
    Ok(Step {
        direction: direction.parse(0)?,
        edge: edge_version(&edge)?,
        neighbour: NodeId(neighbour.get(1)?),
        neighbour_version: neighbour
            .get::<Option<uuid::Uuid>>(0)?
            .map(|_| node_version(&neighbour))
            .transpose()?,
    })
}

/// The columns of `gnomon.read_scope_edges`, in the order [`scope_edge`]
/// reads them.
const SCOPE_EDGE: [&str; 7] = [
    "version_id",
    "edge_id",
    "kind",
    "source_id",
    "target_id",
    "recorded_from",
    "sentence",
];

/// One Edge of a Scope from `columns`, a shape of [`SCOPE_EDGE`].
fn scope_edge<R: ColumnSource>(columns: &Columns<'_, R>) -> Result<ScopeEdge, Error> {
    Ok(ScopeEdge {
        version: VersionId(columns.get(0)?),
        edge: EdgeId(columns.get(1)?),
        kind: columns.get(2)?,
        source: NodeId(columns.get(3)?),
        target: NodeId(columns.get(4)?),
        recorded_from: columns.get(5)?,
        sentence: columns.get(6)?,
    })
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use serde_json::json;
    use tokio_postgres::types::Type;

    use super::*;
    use crate::transaction::columns::{FakeRow, assert_refuses, unexpected};
    use crate::{Bound, Direction, MergeRule, Precision};

    fn at(text: &str) -> Timestamp {
        text.parse().unwrap()
    }

    fn id(n: u128) -> uuid::Uuid {
        uuid::Uuid::from_u128(n)
    }

    /// A row of `gnomon.read_edge`: an Edge Version valid from an instant
    /// to the year 2030, recorded on 2 April 2024 and ended on 3 April,
    /// under the recency merge rule, with its Sentence.
    fn row() -> FakeRow {
        FakeRow::default()
            .with(&id(1), Type::UUID)
            .with(&id(2), Type::UUID)
            .with(&"people", Type::TEXT)
            .with(&"works_at", Type::TEXT)
            .with(&id(3), Type::UUID)
            .with(&id(4), Type::UUID)
            .with(&json!({ "role": "engineer" }), Type::JSONB)
            .with(&Some(at("2024-03-14T09:30:00Z")), Type::TIMESTAMPTZ)
            .with(&"instant", Type::TEXT)
            .with(&Some(at("2030-01-01T00:00:00Z")), Type::TIMESTAMPTZ)
            .with(&"year", Type::TEXT)
            .with(&at("2024-04-02T10:00:00Z"), Type::TIMESTAMPTZ)
            .with(&Some(at("2024-04-03T10:00:00Z")), Type::TIMESTAMPTZ)
            .with(&false, Type::BOOL)
            .with(&"recency", Type::TEXT)
            .with(&Some("Ada works at Acme as an engineer."), Type::TEXT)
    }

    fn decode(row: &FakeRow) -> Result<EdgeVersion, Error> {
        edge_version(&Columns::new(row, 0, &EDGE_VERSION, "gnomon.read_edge"))
    }

    /// A row of `gnomon.traverse`: [`row`], then the neighbour's Node
    /// Version under the recency merge rule, then the direction.
    fn step_row() -> FakeRow {
        row()
            .with(&id(5), Type::UUID)
            .with(&id(4), Type::UUID)
            .with(&"people", Type::TEXT)
            .with(&"company", Type::TEXT)
            .with(&json!({ "name": "Acme" }), Type::JSONB)
            .with(&None::<Timestamp>, Type::TIMESTAMPTZ)
            .with(&"unknown", Type::TEXT)
            .with(&None::<Timestamp>, Type::TIMESTAMPTZ)
            .with(&"unknown", Type::TEXT)
            .with(&at("2024-04-02T10:00:00Z"), Type::TIMESTAMPTZ)
            .with(&None::<Timestamp>, Type::TIMESTAMPTZ)
            .with(&false, Type::BOOL)
            .with(&"recency", Type::TEXT)
            .with(&"out", Type::TEXT)
    }

    #[test]
    fn a_well_formed_row_decodes_to_its_step() {
        let read = step(&step_row()).unwrap();

        assert_eq!(read.direction, Direction::Outgoing);
        assert_eq!(read.edge, decode(&row()).unwrap());
        assert_eq!(read.neighbour, NodeId(id(4)));
        let neighbour = read.neighbour_version.unwrap();
        assert_eq!(neighbour.id, VersionId(id(5)));
        assert_eq!(neighbour.node, NodeId(id(4)));
        assert_eq!(neighbour.kind, "company");

        // A neighbour with no Version visible has its ID and nulls.
        let mut unseen = step_row();
        for column in (16..29).filter(|c| *c != 17) {
            unseen = unseen.nulled(column);
        }
        let read = step(&unseen).unwrap();
        assert_eq!(read.neighbour, NodeId(id(4)));
        assert_eq!(read.neighbour_version, None);
    }

    #[test]
    fn a_traversal_row_that_does_not_match_is_refused() {
        let names: Vec<&str> = EDGE_VERSION
            .iter()
            .chain(&NEIGHBOUR_VERSION)
            .chain(&STEP_DIRECTION)
            .copied()
            .collect();
        // The neighbour's Version ID is null when it has no Version visible.
        assert_refuses(
            &step_row(),
            "gnomon.traverse",
            &names,
            &[7, 9, 12, 15, 16, 21, 23, 26],
            &[],
            step,
        );
    }

    #[test]
    fn an_unknown_direction_names_the_column_and_the_direction() {
        assert_eq!(
            unexpected(step(&step_row().replaced(29, &"both", Type::TEXT))),
            "gnomon.traverse, column direction: no Step direction is named \"both\""
        );
    }

    #[test]
    fn a_scope_edge_decodes_and_refuses_a_row_that_does_not_match() {
        let row = FakeRow::default()
            .with(&id(1), Type::UUID)
            .with(&id(2), Type::UUID)
            .with(&"works_at", Type::TEXT)
            .with(&id(3), Type::UUID)
            .with(&id(4), Type::UUID)
            .with(&at("2024-04-02T10:00:00Z"), Type::TIMESTAMPTZ)
            .with(&Some("Ada works at Acme."), Type::TEXT);
        let decode = |row: &FakeRow| {
            scope_edge(&Columns::new(
                row,
                0,
                &SCOPE_EDGE,
                "gnomon.read_scope_edges",
            ))
        };

        assert_eq!(
            decode(&row).unwrap(),
            ScopeEdge {
                version: VersionId(id(1)),
                edge: EdgeId(id(2)),
                kind: "works_at".into(),
                source: NodeId(id(3)),
                target: NodeId(id(4)),
                recorded_from: at("2024-04-02T10:00:00Z"),
                sentence: Some("Ada works at Acme.".into()),
            }
        );
        assert_refuses(
            &row,
            "gnomon.read_scope_edges",
            &SCOPE_EDGE,
            &[6],
            &[],
            decode,
        );
    }

    #[test]
    fn a_well_formed_row_decodes_to_its_edge_version() {
        let mut values = serde_json::Map::new();
        values.insert("role".into(), json!("engineer"));
        assert_eq!(
            decode(&row()).unwrap(),
            EdgeVersion {
                id: VersionId(id(1)),
                edge: EdgeId(id(2)),
                scope: Scope::new("people"),
                kind: "works_at".into(),
                source: NodeId(id(3)),
                target: NodeId(id(4)),
                values,
                valid_time: ValidTime {
                    from: Bound::At(at("2024-03-14T09:30:00Z")),
                    to: Bound::Period {
                        at: at("2030-01-01T00:00:00Z"),
                        precision: Precision::Year,
                    },
                },
                recorded_from: at("2024-04-02T10:00:00Z"),
                recorded_to: Some(at("2024-04-03T10:00:00Z")),
                uncertain: false,
                merge_rule: MergeRule::Recency,
                sentence: Some("Ada works at Acme as an engineer.".into()),
            }
        );
    }

    #[test]
    fn nulls_where_the_columns_allow_them_decode() {
        let row = row()
            .replaced(7, &None::<Timestamp>, Type::TIMESTAMPTZ)
            .replaced(9, &None::<Timestamp>, Type::TIMESTAMPTZ)
            .replaced(12, &None::<Timestamp>, Type::TIMESTAMPTZ)
            .replaced(15, &None::<String>, Type::TEXT);

        let version = decode(&row).unwrap();

        assert_eq!(
            version.valid_time,
            ValidTime {
                from: Bound::Unknown,
                to: Bound::Unknown,
            }
        );
        assert_eq!(version.recorded_to, None);
        assert_eq!(version.sentence, None);
    }

    #[test]
    fn a_row_one_column_short_names_the_missing_column() {
        let message = unexpected(decode(&row().short()));

        assert_eq!(
            message,
            "gnomon.read_edge, column sentence: the row has no such column"
        );
    }

    #[test]
    fn a_column_of_the_wrong_type_names_the_column() {
        let message = unexpected(decode(&row().replaced(4, &"Ada", Type::TEXT)));

        assert!(
            message.starts_with("gnomon.read_edge, column source_id: cannot convert"),
            "{message}"
        );
    }

    #[test]
    fn a_null_in_a_column_that_holds_none_names_the_column() {
        let message = unexpected(decode(&row().replaced(
            11,
            &None::<Timestamp>,
            Type::TIMESTAMPTZ,
        )));

        assert_eq!(
            message,
            "gnomon.read_edge, column recorded_from: null, which the column cannot hold"
        );
    }

    #[test]
    fn an_unknown_merge_rule_names_the_column_and_the_rule() {
        let message = unexpected(decode(&row().replaced(14, &"loudest", Type::TEXT)));

        assert_eq!(
            message,
            "gnomon.read_edge, column merge_rule::text: no merge rule is named \"loudest\""
        );
    }
}
