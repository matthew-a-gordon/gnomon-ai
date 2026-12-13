//! Edges, traversal and the batch As-of read (ADR-0007, ADR-0008,
//! ADR-0013).
//!
//! An Edge is a stable identity for a directed relationship between two
//! Nodes, of an Edge Kind, in one Scope. A write to an Edge goes through the
//! same Contribution and Version model as a write to a Node, and also states
//! that the Edge holds over the write's Valid time, so a write may state no
//! property value at all. Each Edge Version may carry a Sentence, which the
//! Pipeline stores after the Version commits.

use std::fmt;

use jiff::Timestamp;
use serde_json::{Map, Value};
use uuid::Uuid;

use crate::{
    EpisodeId, Error, MergeRule, NodeId, NodeVersion, Scope, TenantId, ValidTime, VersionId,
};

/// The ID of an Edge, a UUID v7.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: built from a UUID the caller holds"
)]
pub struct EdgeId(pub Uuid);

impl fmt::Display for EdgeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// An Edge to create: a stable identity of an Edge Kind, in one Scope, from
/// a source Node to a target Node.
///
/// Both Nodes must be in the Edge's Tenant and visible to the caller, in any
/// of the caller's Scopes, and the Edge Kind must allow their Kinds at each
/// end. The Store checks nothing about the Nodes' Valid times (ADR-0008).
///
/// An Edge of a symmetric Kind joins two different Nodes in no direction.
/// The Store keeps one per Kind, pair of Nodes and Scope, and stores the
/// lower Node ID as its source, so creating it from B to A after it was
/// created from A to B addresses the same Edge.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it to pass to a call"
)]
pub struct NewEdge {
    /// `None` names no Tenant: the default Tenant in single-tenant mode.
    pub tenant: Option<TenantId>,
    /// The Scope of the Edge.
    pub scope: Scope,
    /// The root Kind [`ROOT_EDGE_KIND`](crate::ROOT_EDGE_KIND), a reserved
    /// Edge Kind such as [`SAME_AS_KIND`](crate::SAME_AS_KIND), or an Edge
    /// Kind the Tenant registered.
    pub kind: String,
    /// The Node the Edge is from.
    pub source: NodeId,
    /// The Node the Edge is to.
    pub target: NodeId,
}

/// One Version of an Edge.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct EdgeVersion {
    /// The Version's ID.
    pub id: VersionId,
    /// The Edge's ID.
    pub edge: EdgeId,
    /// The Edge's Scope.
    pub scope: Scope,
    /// The Edge's Kind.
    pub kind: String,
    /// The source Node.
    pub source: NodeId,
    /// The target Node.
    pub target: NodeId,
    /// `{property: value}` of the Edge Kind's properties, with no nulls. It
    /// may be empty: an Edge holds over its Valid time whether or not any
    /// write stated a property value.
    pub values: Map<String, Value>,
    /// When the Version was true in the world.
    pub valid_time: ValidTime,
    /// When gnomon began to hold this Version as its belief.
    pub recorded_from: Timestamp,
    /// When it stopped, or `None` while it is current.
    pub recorded_to: Option<Timestamp>,
    /// Whether the read's valid-at instant falls inside the period of this
    /// Version's imprecise start bound (ADR-0008).
    pub uncertain: bool,
    /// The rule that chose this Version's values (ADR-0007).
    pub merge_rule: MergeRule,
    /// What this Version says in plain language, or `None` until the
    /// Pipeline stores it after the Version commits (ADR-0013).
    pub sentence: Option<String>,
}

/// One Edge Version of a Scope's graph, as a read of the whole Scope returns
/// it (ADR-0022). It holds what the Pipeline needs to build the graph its
/// Community detector reads, and the Sentence the Community's Summary is
/// written from.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct ScopeEdge {
    /// The Version's ID.
    pub version: VersionId,
    /// The Edge's ID.
    pub edge: EdgeId,
    /// The Edge's Kind.
    pub kind: String,
    /// The source Node.
    pub source: NodeId,
    /// The target Node.
    pub target: NodeId,
    /// When gnomon began to hold this Version as its belief.
    pub recorded_from: Timestamp,
    /// `None` until the Pipeline stores it (ADR-0013).
    pub sentence: Option<String>,
}

/// Which Edges of a Node a traversal follows.
///
/// An Edge of a symmetric Kind, [`SAME_AS_KIND`](crate::SAME_AS_KIND) or
/// [`DIFFERENT_FROM_KIND`](crate::DIFFERENT_FROM_KIND), has no direction:
/// each of the three follows it from either of its Nodes, and
/// [`Both`](Direction::Both) follows it once, outgoing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum Direction {
    /// Edges whose source is the Node.
    Outgoing,
    /// Edges whose target is the Node.
    Incoming,
    /// Both. An Edge from the Node to itself is followed once, outgoing.
    Both,
}

impl Direction {
    pub(crate) fn as_sql(self) -> &'static str {
        match self {
            Direction::Outgoing => "out",
            Direction::Incoming => "in",
            Direction::Both => "both",
        }
    }
}

impl TryFrom<&str> for Direction {
    type Error = Error;

    /// The direction a traversal followed an Edge in, by its name in SQL:
    /// `out` or `in`. Any other name fails with [`Error::UnexpectedRow`].
    /// `both` is a direction to ask for, never one a Step has.
    fn try_from(name: &str) -> Result<Direction, Error> {
        match name {
            "out" => Ok(Direction::Outgoing),
            "in" => Ok(Direction::Incoming),
            other => Err(Error::UnexpectedRow(format!(
                "no Step direction is named {other:?}"
            ))),
        }
    }
}

/// What a traversal follows from a Node.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it to pass to a call"
)]
pub struct Traversal {
    /// Which of the Node's Edges to follow.
    pub direction: Direction,
    /// Only Edges of these Edge Kinds or of Kinds below them. Empty follows
    /// every Edge.
    pub kinds: Vec<String>,
}

impl Traversal {
    /// Every Edge from or to the Node.
    pub fn all() -> Traversal {
        Traversal {
            direction: Direction::Both,
            kinds: Vec::new(),
        }
    }
}

/// One Edge a traversal followed, with the Node at its other end.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Step {
    /// [`Direction::Outgoing`] or [`Direction::Incoming`]: how the Edge was
    /// followed from the Node. An Edge of a symmetric Kind has no direction,
    /// so this is the direction the traversal asked for, or outgoing for
    /// [`Direction::Both`], whichever end the Node is.
    pub direction: Direction,
    /// The Edge's Version at the traversal's As-of instants.
    pub edge: EdgeVersion,
    /// The Node at the Edge's other end.
    pub neighbour: NodeId,
    /// The neighbour's Version at the same instants, or `None` where it held
    /// none, as a Node with no Versions does. Temporal referential integrity
    /// is not enforced, so an Edge may hold where its neighbour does not
    /// (ADR-0008).
    pub neighbour_version: Option<NodeVersion>,
}

/// What Erase Episode removed and recomputed (ADR-0003, ADR-0007).
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct EpisodeErasure {
    /// When the Erasure ran: when the call's transaction started. History is
    /// rewritten up to this instant from what remains once the Episode's
    /// rows are gone.
    pub erased_at: Timestamp,
    /// The Nodes the Episode touched whose Versions were recomputed from the
    /// Contributions that remain, in order of ID.
    pub recomputed_nodes: Vec<NodeId>,
    /// The Edges the Episode touched whose Versions were recomputed, in order
    /// of ID.
    pub recomputed_edges: Vec<EdgeId>,
    /// The Nodes erased because nothing was left of them and no Edge joined
    /// them, in order of ID.
    pub erased_nodes: Vec<NodeId>,
    /// The Edges erased because nothing was left of them, in order of ID.
    pub erased_edges: Vec<EdgeId>,
}

/// What the Erasure of a Node, an Edge or a Scope removed (ADR-0003). It
/// recomputes nothing: no Version of another Node or Edge was derived from
/// what it erases.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct GraphErasure {
    /// When the Erasure ran: when the call's transaction started.
    pub erased_at: Timestamp,
    /// The Episodes erased, in order of ID. Only a Scope's Erasure erases
    /// Episodes: those of the Scope.
    pub erased_episodes: Vec<EpisodeId>,
    /// The Nodes erased, in order of ID: the Node named, or every Node of the
    /// Scope named, and each endpoint of an erased Edge that was left with
    /// nothing, that no Edge joins and that is in a Scope the caller sees.
    pub erased_nodes: Vec<NodeId>,
    /// The Edges erased that are in a Scope the caller sees, in order of ID:
    /// the Edge named, or each Edge that joins an erased Node, and every Edge
    /// of the Scope named. An Edge of a Scope the caller cannot see that
    /// joins an erased Node is erased too, but not named, so the caller
    /// learns no ID of that Scope.
    pub erased_edges: Vec<EdgeId>,
}

#[cfg(test)]
mod direction_tests {
    use super::*;

    #[test]
    fn each_direction_a_step_can_have_parses_from_its_name() {
        assert_eq!(Direction::try_from("out").unwrap(), Direction::Outgoing);
        assert_eq!(Direction::try_from("in").unwrap(), Direction::Incoming);
    }

    /// `both` is a direction to ask for, never one a Step has.
    #[test]
    fn an_unknown_direction_is_an_unexpected_row() {
        for name in ["sideways", "both"] {
            match Direction::try_from(name) {
                Err(Error::UnexpectedRow(why)) => {
                    assert_eq!(why, format!("no Step direction is named {name:?}"));
                }
                other => panic!("expected an unexpected row, got {other:?}"),
            }
        }
    }
}
