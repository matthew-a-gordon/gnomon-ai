//! What Node and Edge writes and reads share: a batch of writes, bound
//! statements, Ends of validity and Retractions, Erasure of a Node, an Edge
//! or a Scope, and a Version's statements and Citations.

use serde_json::Value;

use tokio_postgres::types::{ToSql, Type};

use super::Transaction;
use super::columns::{ColumnSource, Columns, only_row, scalar};
use crate::{
    BoundChange, BoundOutcome, BoundSide, BoundStatement, Citation, EdgeId, EndOfValidity,
    EpisodeId, Error, GraphErasure, NewEdge, NewNode, NodeId, Patch, Retraction, Scope,
    StatementKind, TenantId, ValidTime, VersionId, Versioned, WriteOutcome, WriteStatus,
};

/// One write of a batch: to a new Node or Edge, or to an existing one. Every
/// write of a batch is in the batch's one Tenant.
pub(super) enum Target<'a> {
    NewNode(&'a NewNode),
    Node(NodeId),
    NewEdge(&'a NewEdge),
    Edge(EdgeId),
}

/// Graph writes and statements.
impl Transaction {
    /// Runs a batch of writes, in order.
    pub(super) async fn writes(
        &mut self,
        named: Option<TenantId>,
        writes: &[(Target<'_>, &Patch)],
        correct: bool,
    ) -> Result<Vec<(Versioned, WriteOutcome)>, Error> {
        let call = self.call();
        self.in_tenant(named)?;
        let tenant = self.tenant;
        let mut done = Vec::with_capacity(writes.len());
        for (target, patch) in writes {
            let of = match target {
                Target::Node(node) => Versioned::Node(*node),
                Target::Edge(edge) => Versioned::Edge(*edge),
                Target::NewNode(new) => {
                    let rows = self
                        .query(
                            "select gnomon.create_node($1, $2, $3)",
                            &[
                                (&tenant.0, Type::UUID),
                                (&new.scope.as_str(), Type::TEXT),
                                (&new.kind, Type::TEXT),
                            ],
                        )
                        .await?;
                    Versioned::Node(NodeId(scalar(&rows, "gnomon.create_node")?))
                }
                Target::NewEdge(new) => {
                    let rows = self
                        .query(
                            "select gnomon.create_edge($1, $2, $3, $4, $5)",
                            &[
                                (&tenant.0, Type::UUID),
                                (&new.scope.as_str(), Type::TEXT),
                                (&new.kind, Type::TEXT),
                                (&new.source.0, Type::UUID),
                                (&new.target.0, Type::UUID),
                            ],
                        )
                        .await?;
                    Versioned::Edge(EdgeId(scalar(&rows, "gnomon.create_edge")?))
                }
            };
            done.push((of, write_patch(self, of, patch, correct).await?));
        }
        self.done(call, done)
    }

    pub(super) async fn state_bound_of(
        &mut self,
        of: Versioned,
        statement: &BoundStatement,
    ) -> Result<BoundOutcome, Error> {
        let call = self.call();
        let id = of.id();
        let (at, precision) = statement.bound.parts();
        let side = match statement.side {
            BoundSide::Start => "from",
            BoundSide::End => "to",
        };
        let function = of.state_bound_function();
        let rows = self
            .query(
                &format!(
                    "select {} from {function}($1, $2, $3, $4, $5, $6, $7)",
                    BOUND_OUTCOME.join(", ")
                ),
                &[
                    (&self.tenant.0, Type::UUID),
                    (&id, Type::UUID),
                    (&statement.episode.0, Type::UUID),
                    (&statement.version.0, Type::UUID),
                    (&side, Type::TEXT),
                    (&at, Type::TIMESTAMPTZ),
                    (&precision, Type::TEXT),
                ],
            )
            .await?;
        let row = only_row(&rows, function)?;
        let outcome = bound_outcome(&Columns::new(row, 0, &BOUND_OUTCOME, function))?;
        self.done(call, outcome)
    }

    pub(super) async fn write_ending(
        &mut self,
        of: Versioned,
        ending: Ending<'_>,
    ) -> Result<WriteOutcome, Error> {
        let call = self.call();
        let id = of.id();
        let is_edge = of.is_edge();
        let (function, rows) = match ending {
            Ending::End(end) => {
                let (at, precision) = end.at.parts();
                let function = "gnomon.end_validity";
                let rows = self
                    .query(
                        &format!(
                            "select {} from {function}($1, $2, $3, $4, $5, $6)",
                            WRITE_OUTCOME.join(", ")
                        ),
                        &[
                            (&self.tenant.0, Type::UUID),
                            (&id, Type::UUID),
                            (&is_edge, Type::BOOL),
                            (&end.episode.0, Type::UUID),
                            (&at, Type::TIMESTAMPTZ),
                            (&precision, Type::TEXT),
                        ],
                    )
                    .await?;
                (function, rows)
            }
            Ending::Retract(r) => {
                let function = "gnomon.retract_version";
                let rows = self
                    .query(
                        &format!(
                            "select {} from {function}($1, $2, $3, $4, $5)",
                            WRITE_OUTCOME.join(", ")
                        ),
                        &[
                            (&self.tenant.0, Type::UUID),
                            (&id, Type::UUID),
                            (&is_edge, Type::BOOL),
                            (&r.episode.0, Type::UUID),
                            (&r.version.0, Type::UUID),
                        ],
                    )
                    .await?;
                (function, rows)
            }
        };
        let row = only_row(&rows, function)?;
        let outcome = write_outcome(&Columns::new(row, 0, &WRITE_OUTCOME, function))?;
        self.done(call, outcome)
    }

    /// As [`Caller::erase_scope`](crate::Caller::erase_scope), in this
    /// transaction.
    pub async fn erase_scope(&mut self, scope: &Scope) -> Result<GraphErasure, Error> {
        self.erase_graph("gnomon.erase_scope", &scope.as_str(), Type::TEXT)
            .await
    }

    /// Runs `function`, one of the Erasures of a Node, an Edge or a Scope,
    /// under the long statement timeout.
    pub(super) async fn erase_graph(
        &mut self,
        function: &'static str,
        target: &(dyn ToSql + Sync),
        target_type: Type,
    ) -> Result<GraphErasure, Error> {
        self.under_long_statement_timeout(async |tx| {
            let call = tx.call();
            let rows = tx
                .query(
                    &format!(
                        "select {} from {function}($1, $2)",
                        GRAPH_ERASURE.join(", ")
                    ),
                    &[(&tx.tenant.0, Type::UUID), (target, target_type)],
                )
                .await?;
            let row = only_row(&rows, function)?;
            let erasure = graph_erasure(&Columns::new(row, 0, &GRAPH_ERASURE, function))?;
            tx.done(call, erasure)
        })
        .await
    }
}

/// Reads of the graph.
impl Transaction {
    pub(super) async fn list_statements(
        &mut self,
        id: uuid::Uuid,
    ) -> Result<Vec<crate::Statement>, Error> {
        let call = self.call();
        let rows = self
            .query(
                &format!(
                    "select {} from gnomon.list_statements($1, $2)",
                    STATEMENT.join(", ")
                ),
                &[(&self.tenant.0, Type::UUID), (&id, Type::UUID)],
            )
            .await?;
        let statements = rows
            .iter()
            .map(|r| statement_record(&Columns::new(r, 0, &STATEMENT, "gnomon.list_statements")))
            .collect::<Result<_, _>>()?;
        self.done(call, statements)
    }

    /// As [`Caller::list_citations`](crate::Caller::list_citations), in this
    /// transaction.
    pub async fn list_citations(&mut self, version: VersionId) -> Result<Vec<Citation>, Error> {
        let call = self.call();
        let rows = self
            .query(
                &format!(
                    "select {} from gnomon.list_citations($1, $2)",
                    CITATION.join(", ")
                ),
                &[(&self.tenant.0, Type::UUID), (&version.0, Type::UUID)],
            )
            .await?;
        let citations = rows
            .iter()
            .map(|r| citation(&Columns::new(r, 0, &CITATION, "gnomon.list_citations")))
            .collect::<Result<_, _>>()?;
        self.done(call, citations)
    }
}

/// What an End of validity or a Retraction is made of.
#[derive(Clone, Copy)]
pub(super) enum Ending<'a> {
    End(&'a EndOfValidity),
    Retract(&'a Retraction),
}

/// The Store functions that write the Node or Edge a write or a bound
/// statement is about.
impl Versioned {
    fn id(self) -> uuid::Uuid {
        match self {
            Versioned::Node(node) => node.0,
            Versioned::Edge(edge) => edge.0,
        }
    }

    fn write_function(self) -> &'static str {
        match self {
            Versioned::Node(_) => "gnomon.write_node",
            Versioned::Edge(_) => "gnomon.write_edge",
        }
    }

    fn correct_function(self) -> &'static str {
        match self {
            Versioned::Node(_) => "gnomon.correct_node",
            Versioned::Edge(_) => "gnomon.correct_edge",
        }
    }

    fn is_edge(self) -> bool {
        matches!(self, Versioned::Edge(_))
    }

    fn state_bound_function(self) -> &'static str {
        match self {
            Versioned::Node(_) => "gnomon.state_bound",
            Versioned::Edge(_) => "gnomon.state_edge_bound",
        }
    }
}

async fn write_patch(
    tx: &Transaction,
    of: Versioned,
    patch: &Patch,
    correct: bool,
) -> Result<WriteOutcome, Error> {
    let id = of.id();
    let (from, to) = patch.valid_time.bounds();
    let ((from, from_precision), (to, to_precision)) = (from.parts(), to.parts());
    let values = Value::Object(patch.values.clone());
    let places = (!patch.places.is_empty()).then(|| {
        Value::Object(
            patch
                .places
                .iter()
                .map(|(k, v)| (k.clone(), Value::String(v.clone())))
                .collect(),
        )
    });
    let function = if correct {
        of.correct_function()
    } else {
        of.write_function()
    };
    let rows = tx
        .query(
            &format!(
                "select {} from {function}($1, $2, $3, $4, $5, $6, $7, $8, $9)",
                WRITE_OUTCOME.join(", ")
            ),
            &[
                (&tx.tenant.0, Type::UUID),
                (&id, Type::UUID),
                (&patch.episode.0, Type::UUID),
                (&from, Type::TIMESTAMPTZ),
                (&from_precision, Type::TEXT),
                (&to, Type::TIMESTAMPTZ),
                (&to_precision, Type::TEXT),
                (&values, Type::JSONB),
                (&places, Type::JSONB),
            ],
        )
        .await?;
    let row = only_row(&rows, function)?;
    write_outcome(&Columns::new(row, 0, &WRITE_OUTCOME, function))
}

/// The columns of a write, an End of validity or a Retraction, in the order
/// [`write_outcome`] reads them.
const WRITE_OUTCOME: [&str; 3] = ["status", "recorded_at", "versions"];

/// The columns of `gnomon.state_bound` and `gnomon.state_edge_bound`, in the
/// order [`bound_outcome`] reads them.
const BOUND_OUTCOME: [&str; 3] = ["change", "recorded_at", "versions"];

/// The columns of the Erasure of a Node, an Edge or a Scope, in the order
/// [`graph_erasure`] reads them.
const GRAPH_ERASURE: [&str; 4] = [
    "erased_at",
    "erased_episodes",
    "erased_nodes",
    "erased_edges",
];

/// The columns of `gnomon.list_statements`, in the order [`statement_record`]
/// reads them. Open bounds read as nulls.
const STATEMENT: [&str; 8] = [
    "kind",
    "episode_id",
    "version_id",
    "nullif(valid_from, '-infinity')",
    "valid_from_precision::text",
    "nullif(valid_to, 'infinity')",
    "valid_to_precision::text",
    "recorded_at",
];

/// The columns of `gnomon.list_citations`, in the order [`citation`] reads
/// them.
const CITATION: [&str; 5] = [
    "episode_id",
    "property",
    "place",
    "recorded_at",
    "episode_recorded_at",
];

/// What a write did, from `columns`, a shape of [`WRITE_OUTCOME`].
fn write_outcome<R: ColumnSource>(columns: &Columns<'_, R>) -> Result<WriteOutcome, Error> {
    let status = match columns.get::<&str>(0)? {
        "written" => WriteStatus::Written,
        "unchanged" => WriteStatus::Unchanged,
        other => {
            return Err(columns.unexpected(0, format!("no write status is named {other:?}")));
        }
    };
    Ok(WriteOutcome {
        status,
        recorded_at: columns.get(1)?,
        opened: columns.ids(2, VersionId)?,
    })
}

/// What a bound statement did, from `columns`, a shape of [`BOUND_OUTCOME`].
fn bound_outcome<R: ColumnSource>(columns: &Columns<'_, R>) -> Result<BoundOutcome, Error> {
    let change = match columns.get::<&str>(0)? {
        "refinement" => BoundChange::Refinement,
        "correction" => BoundChange::Correction,
        "unchanged" => BoundChange::Unchanged,
        other => {
            return Err(columns.unexpected(0, format!("no bound change is named {other:?}")));
        }
    };
    Ok(BoundOutcome {
        change,
        recorded_at: columns.get(1)?,
        opened: columns.ids(2, VersionId)?,
    })
}

/// What an Erasure of a Node, an Edge or a Scope did, from `columns`, a
/// shape of [`GRAPH_ERASURE`].
fn graph_erasure<R: ColumnSource>(columns: &Columns<'_, R>) -> Result<GraphErasure, Error> {
    Ok(GraphErasure {
        erased_at: columns.get(0)?,
        erased_episodes: columns.ids(1, EpisodeId)?,
        erased_nodes: columns.ids(2, NodeId)?,
        erased_edges: columns.ids(3, EdgeId)?,
    })
}

/// A statement about a Node or an Edge, from `columns`, a shape of
/// [`STATEMENT`].
fn statement_record<R: ColumnSource>(columns: &Columns<'_, R>) -> Result<crate::Statement, Error> {
    let kind = match columns.get::<&str>(0)? {
        "correction" => StatementKind::Correction,
        "end_of_validity" => StatementKind::EndOfValidity,
        "retraction" => StatementKind::Retraction,
        other => {
            return Err(columns.unexpected(0, format!("no statement kind is named {other:?}")));
        }
    };
    Ok(crate::Statement {
        kind,
        episode: EpisodeId(columns.get(1)?),
        version: columns.get::<Option<uuid::Uuid>>(2)?.map(VersionId),
        valid_time: ValidTime {
            from: columns.bound(3, 4)?,
            to: columns.bound(5, 6)?,
        },
        recorded_at: columns.get(7)?,
    })
}

/// A Citation of a Version, from `columns`, a shape of [`CITATION`].
fn citation<R: ColumnSource>(columns: &Columns<'_, R>) -> Result<Citation, Error> {
    Ok(Citation {
        episode: EpisodeId(columns.get(0)?),
        property: columns.get(1)?,
        place: columns.get(2)?,
        recorded_at: columns.get(3)?,
        episode_recorded_at: columns.get(4)?,
    })
}

#[cfg(test)]
mod tests {
    use jiff::Timestamp;
    use tokio_postgres::types::Type;

    use super::*;
    use crate::transaction::columns::{FakeRow, assert_refuses, at, id, unexpected};
    use crate::{Bound, Precision};

    /// A row of a write's or a bound statement's outcome, `name` first.
    fn outcome_row(name: &str) -> FakeRow {
        FakeRow::default()
            .with(&name, Type::TEXT)
            .with(&at("2024-03-01T00:00:00Z"), Type::TIMESTAMPTZ)
            .with(&vec![id(1), id(2)], Type::UUID_ARRAY)
    }

    fn decode_write(row: &FakeRow) -> Result<WriteOutcome, Error> {
        write_outcome(&Columns::new(row, 0, &WRITE_OUTCOME, "gnomon.write_node"))
    }

    fn decode_bound(row: &FakeRow) -> Result<BoundOutcome, Error> {
        bound_outcome(&Columns::new(row, 0, &BOUND_OUTCOME, "gnomon.state_bound"))
    }

    #[test]
    fn each_write_status_decodes() {
        for (name, status) in [
            ("written", WriteStatus::Written),
            ("unchanged", WriteStatus::Unchanged),
        ] {
            assert_eq!(
                decode_write(&outcome_row(name)).unwrap(),
                WriteOutcome {
                    status,
                    recorded_at: at("2024-03-01T00:00:00Z"),
                    opened: vec![VersionId(id(1)), VersionId(id(2))],
                },
                "{name}"
            );
        }
    }

    #[test]
    fn each_bound_change_decodes() {
        for (name, change) in [
            ("refinement", BoundChange::Refinement),
            ("correction", BoundChange::Correction),
            ("unchanged", BoundChange::Unchanged),
        ] {
            assert_eq!(
                decode_bound(&outcome_row(name)).unwrap(),
                BoundOutcome {
                    change,
                    recorded_at: at("2024-03-01T00:00:00Z"),
                    opened: vec![VersionId(id(1)), VersionId(id(2))],
                },
                "{name}"
            );
        }
    }

    #[test]
    fn an_outcome_row_that_does_not_match_is_refused() {
        assert_refuses(
            &outcome_row("written"),
            "gnomon.write_node",
            &WRITE_OUTCOME,
            &[],
            &[],
            decode_write,
        );
        assert_refuses(
            &outcome_row("correction"),
            "gnomon.state_bound",
            &BOUND_OUTCOME,
            &[],
            &[],
            decode_bound,
        );
    }

    #[test]
    fn an_unknown_write_status_or_bound_change_is_refused_by_name() {
        assert_eq!(
            unexpected(decode_write(&outcome_row("queued"))),
            "gnomon.write_node, column status: no write status is named \"queued\""
        );
        assert_eq!(
            unexpected(decode_bound(&outcome_row("widened"))),
            "gnomon.state_bound, column change: no bound change is named \"widened\""
        );
    }

    #[test]
    fn an_erasure_decodes_and_refuses_a_row_that_does_not_match() {
        let row = FakeRow::default()
            .with(&at("2024-03-01T00:00:00Z"), Type::TIMESTAMPTZ)
            .with(&vec![id(1)], Type::UUID_ARRAY)
            .with(&vec![id(2)], Type::UUID_ARRAY)
            .with(&vec![id(3)], Type::UUID_ARRAY);
        let decode = |row: &FakeRow| {
            graph_erasure(&Columns::new(row, 0, &GRAPH_ERASURE, "gnomon.erase_scope"))
        };

        assert_eq!(
            decode(&row).unwrap(),
            GraphErasure {
                erased_at: at("2024-03-01T00:00:00Z"),
                erased_episodes: vec![EpisodeId(id(1))],
                erased_nodes: vec![NodeId(id(2))],
                erased_edges: vec![EdgeId(id(3))],
            }
        );
        assert_refuses(&row, "gnomon.erase_scope", &GRAPH_ERASURE, &[], &[], decode);
    }

    /// A statement of `kind`, from March 2024 to an open end.
    fn statement_row(kind: &str) -> FakeRow {
        FakeRow::default()
            .with(&kind, Type::TEXT)
            .with(&id(1), Type::UUID)
            .with(&Some(id(2)), Type::UUID)
            .with(&Some(at("2024-03-01T00:00:00Z")), Type::TIMESTAMPTZ)
            .with(&"month", Type::TEXT)
            .with(&None::<Timestamp>, Type::TIMESTAMPTZ)
            .with(&"unknown", Type::TEXT)
            .with(&at("2024-04-01T00:00:00Z"), Type::TIMESTAMPTZ)
    }

    fn decode_statement(row: &FakeRow) -> Result<crate::Statement, Error> {
        statement_record(&Columns::new(row, 0, &STATEMENT, "gnomon.list_statements"))
    }

    #[test]
    fn each_kind_of_statement_decodes() {
        for (name, kind) in [
            ("correction", StatementKind::Correction),
            ("end_of_validity", StatementKind::EndOfValidity),
            ("retraction", StatementKind::Retraction),
        ] {
            assert_eq!(
                decode_statement(&statement_row(name)).unwrap(),
                crate::Statement {
                    kind,
                    episode: EpisodeId(id(1)),
                    version: Some(VersionId(id(2))),
                    valid_time: ValidTime {
                        from: Bound::Period {
                            at: at("2024-03-01T00:00:00Z"),
                            precision: Precision::Month,
                        },
                        to: Bound::Unknown,
                    },
                    recorded_at: at("2024-04-01T00:00:00Z"),
                },
                "{name}"
            );
        }
    }

    #[test]
    fn a_statement_row_that_does_not_match_is_refused() {
        assert_refuses(
            &statement_row("correction"),
            "gnomon.list_statements",
            &STATEMENT,
            &[2, 3, 5],
            &[],
            decode_statement,
        );
    }

    #[test]
    fn an_unknown_statement_kind_or_precision_is_refused_by_name() {
        assert_eq!(
            unexpected(decode_statement(&statement_row("endorsement"))),
            "gnomon.list_statements, column kind: no statement kind is named \"endorsement\""
        );
        assert_eq!(
            unexpected(decode_statement(&statement_row("correction").replaced(
                4,
                &"decade",
                Type::TEXT
            ))),
            "gnomon.list_statements, column valid_from_precision::text: \
             no precision is named \"decade\""
        );
    }

    #[test]
    fn a_citation_decodes_and_refuses_a_row_that_does_not_match() {
        let row = FakeRow::default()
            .with(&id(1), Type::UUID)
            .with(&"name", Type::TEXT)
            .with(&Some("line 2"), Type::TEXT)
            .with(&at("2024-03-01T00:00:00Z"), Type::TIMESTAMPTZ)
            .with(&at("2024-02-01T00:00:00Z"), Type::TIMESTAMPTZ);
        let decode =
            |row: &FakeRow| citation(&Columns::new(row, 0, &CITATION, "gnomon.list_citations"));

        assert_eq!(
            decode(&row).unwrap(),
            Citation {
                episode: EpisodeId(id(1)),
                property: "name".into(),
                place: Some("line 2".into()),
                recorded_at: at("2024-03-01T00:00:00Z"),
                episode_recorded_at: at("2024-02-01T00:00:00Z"),
            }
        );
        assert_refuses(&row, "gnomon.list_citations", &CITATION, &[2], &[], decode);
    }
}
