//! What Node and Edge writes and reads share: a batch of writes, bound
//! statements, Ends of validity and Retractions, Erasure of a Node, an Edge
//! or a Scope, and a Version's statements and Citations.

use serde_json::Value;

use tokio_postgres::Row;
use tokio_postgres::types::{ToSql, Type};

use super::Transaction;
use super::columns::{bound, optional_time, time};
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
                    Versioned::Node(NodeId(rows[0].get(0)))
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
                    Versioned::Edge(EdgeId(rows[0].get(0)))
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
        let rows = self
            .query(
                of.state_bound_sql(),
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
        let r = &rows[0];
        let change = match r.get::<_, &str>(0) {
            "refinement" => BoundChange::Refinement,
            "correction" => BoundChange::Correction,
            "unchanged" => BoundChange::Unchanged,
            other => panic!("gnomon.state_bound returned change {other:?}"),
        };
        let opened: Vec<uuid::Uuid> = r.get(2);
        let outcome = BoundOutcome {
            change,
            recorded_at: time(r, 1)?,
            opened: opened.into_iter().map(VersionId).collect(),
        };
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
        let rows = match ending {
            Ending::End(end) => {
                let (at, precision) = end.at.parts();
                self.query(
                    "select status, recorded_at, versions
                     from gnomon.end_validity($1, $2, $3, $4, $5, $6)",
                    &[
                        (&self.tenant.0, Type::UUID),
                        (&id, Type::UUID),
                        (&is_edge, Type::BOOL),
                        (&end.episode.0, Type::UUID),
                        (&at, Type::TIMESTAMPTZ),
                        (&precision, Type::TEXT),
                    ],
                )
                .await?
            }
            Ending::Retract(r) => {
                self.query(
                    "select status, recorded_at, versions
                     from gnomon.retract_version($1, $2, $3, $4, $5)",
                    &[
                        (&self.tenant.0, Type::UUID),
                        (&id, Type::UUID),
                        (&is_edge, Type::BOOL),
                        (&r.episode.0, Type::UUID),
                        (&r.version.0, Type::UUID),
                    ],
                )
                .await?
            }
        };
        let outcome = write_outcome(&rows[0])?;
        self.done(call, outcome)
    }

    /// As [`Caller::erase_scope`](crate::Caller::erase_scope), in this
    /// transaction.
    pub async fn erase_scope(&mut self, scope: &Scope) -> Result<GraphErasure, Error> {
        self.erase_graph(
            "select erased_at, erased_episodes, erased_nodes, erased_edges
             from gnomon.erase_scope($1, $2)",
            &scope.as_str(),
            Type::TEXT,
        )
        .await
    }

    /// Runs one of the Erasures of a Node, an Edge or a Scope.
    pub(super) async fn erase_graph(
        &mut self,
        sql: &'static str,
        target: &(dyn ToSql + Sync),
        target_type: Type,
    ) -> Result<GraphErasure, Error> {
        let call = self.call();
        let rows = self
            .query(sql, &[(&self.tenant.0, Type::UUID), (target, target_type)])
            .await?;
        let row = &rows[0];
        let ids = |i: usize| row.get::<_, Vec<uuid::Uuid>>(i);
        let erasure = GraphErasure {
            erased_at: time(row, 0)?,
            erased_episodes: ids(1).into_iter().map(EpisodeId).collect(),
            erased_nodes: ids(2).into_iter().map(NodeId).collect(),
            erased_edges: ids(3).into_iter().map(EdgeId).collect(),
        };
        self.done(call, erasure)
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
                "select kind, episode_id, version_id, nullif(valid_from, '-infinity'),
                        valid_from_precision::text, nullif(valid_to, 'infinity'),
                        valid_to_precision::text, recorded_at
                 from gnomon.list_statements($1, $2)",
                &[(&self.tenant.0, Type::UUID), (&id, Type::UUID)],
            )
            .await?;
        let statements = rows
            .iter()
            .map(|r| {
                Ok(crate::Statement {
                    kind: match r.get::<_, &str>(0) {
                        "correction" => StatementKind::Correction,
                        "end_of_validity" => StatementKind::EndOfValidity,
                        "retraction" => StatementKind::Retraction,
                        other => panic!("gnomon.list_statements returned kind {other:?}"),
                    },
                    episode: EpisodeId(r.get(1)),
                    version: r.get::<_, Option<uuid::Uuid>>(2).map(VersionId),
                    valid_time: ValidTime {
                        from: bound(optional_time(r, 3)?, r.get(4)),
                        to: bound(optional_time(r, 5)?, r.get(6)),
                    },
                    recorded_at: time(r, 7)?,
                })
            })
            .collect::<Result<_, Error>>()?;
        self.done(call, statements)
    }

    /// As [`Caller::list_citations`](crate::Caller::list_citations), in this
    /// transaction.
    pub async fn list_citations(&mut self, version: VersionId) -> Result<Vec<Citation>, Error> {
        let call = self.call();
        let rows = self
            .query(
                "select episode_id, property, place, recorded_at, episode_recorded_at
                 from gnomon.list_citations($1, $2)",
                &[(&self.tenant.0, Type::UUID), (&version.0, Type::UUID)],
            )
            .await?;
        let citations = rows
            .iter()
            .map(|r| {
                Ok(Citation {
                    episode: EpisodeId(r.get(0)),
                    property: r.get(1),
                    place: r.get(2),
                    recorded_at: time(r, 3)?,
                    episode_recorded_at: time(r, 4)?,
                })
            })
            .collect::<Result<_, Error>>()?;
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

    fn write_sql(self) -> &'static str {
        match self {
            Versioned::Node(_) => {
                "select status, recorded_at, versions
                 from gnomon.write_node($1, $2, $3, $4, $5, $6, $7, $8, $9)"
            }
            Versioned::Edge(_) => {
                "select status, recorded_at, versions
                 from gnomon.write_edge($1, $2, $3, $4, $5, $6, $7, $8, $9)"
            }
        }
    }

    fn correct_sql(self) -> &'static str {
        match self {
            Versioned::Node(_) => {
                "select status, recorded_at, versions
                 from gnomon.correct_node($1, $2, $3, $4, $5, $6, $7, $8, $9)"
            }
            Versioned::Edge(_) => {
                "select status, recorded_at, versions
                 from gnomon.correct_edge($1, $2, $3, $4, $5, $6, $7, $8, $9)"
            }
        }
    }

    fn is_edge(self) -> bool {
        matches!(self, Versioned::Edge(_))
    }

    fn state_bound_sql(self) -> &'static str {
        match self {
            Versioned::Node(_) => {
                "select change, recorded_at, versions
                 from gnomon.state_bound($1, $2, $3, $4, $5, $6, $7)"
            }
            Versioned::Edge(_) => {
                "select change, recorded_at, versions
                 from gnomon.state_edge_bound($1, $2, $3, $4, $5, $6, $7)"
            }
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
    let sql = if correct {
        of.correct_sql()
    } else {
        of.write_sql()
    };
    let rows = tx
        .query(
            sql,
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
    write_outcome(&rows[0])
}

fn write_outcome(r: &Row) -> Result<WriteOutcome, Error> {
    let status = match r.get::<_, &str>(0) {
        "written" => WriteStatus::Written,
        "unchanged" => WriteStatus::Unchanged,
        other => panic!("the Store's write returned status {other:?}"),
    };
    let opened: Vec<uuid::Uuid> = r.get(2);
    Ok(WriteOutcome {
        status,
        recorded_at: time(r, 1)?,
        opened: opened.into_iter().map(VersionId).collect(),
    })
}
