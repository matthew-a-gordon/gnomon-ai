//! Kinds and the Ontology (ADR-0002).
//!
//! A Kind is a named class of Node or of Edge. Its properties are written in
//! a profile of JSON Schema 2020-12, and registering it compiles one jsonpath
//! rule per property, which the Store's writes evaluate in the database.

use std::collections::BTreeMap;

use serde_json::Value;

use crate::{Error, TenantId};

/// The root Kind for Nodes, which every Ontology has.
pub const ROOT_NODE_KIND: &str = "node";

/// The root Kind for Edges, which every Ontology has.
pub const ROOT_EDGE_KIND: &str = "edge";

/// The reserved Edge Kind that records that two Nodes are one thing
/// (ADR-0012). Every Ontology has it below [`ROOT_EDGE_KIND`], joining any
/// Node to any other Node, and it is symmetric. No consumer can register,
/// redefine or specialize it.
pub const SAME_AS_KIND: &str = "same_as";

/// The reserved Edge Kind that records that two Nodes are not one thing
/// (ADR-0012), as [`SAME_AS_KIND`] is for one that is.
pub const DIFFERENT_FROM_KIND: &str = "different_from";

/// Whether a Kind classes Nodes or Edges, and for an Edge Kind, which Node
/// Kinds it may join.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum KindOf {
    /// A Kind of Node.
    Node,
    /// An Edge Kind joins a Node of a `source` Kind to a Node of a `target`
    /// Kind. A Node of a Kind below one of these qualifies too.
    ///
    /// When registering, an empty list inherits the parent's, and each Kind
    /// named must be equal to or below one the parent allows. A Kind read
    /// back holds the lists in effect.
    Edge {
        /// The Node Kinds an Edge of this Kind may start at.
        source: Vec<String>,
        /// The Node Kinds an Edge of this Kind may end at.
        target: Vec<String>,
    },
}

impl KindOf {
    /// The value of `kind_of` in the Store's SQL.
    pub(crate) fn sql_name(&self) -> &'static str {
        match self {
            KindOf::Node => "node",
            KindOf::Edge { .. } => "edge",
        }
    }
}

/// The rule that chooses a Version's values from its Contributions
/// (ADR-0007).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MergeRule {
    /// The latest Reference time wins, then the latest Recorded time. This is
    /// the rule of every Kind until it turns ranked merge on.
    Recency,
    /// The highest Authority wins, then the latest Reference time, then the
    /// latest Recorded time. Authority decides only between Contributions
    /// whose Valid times overlap, and it ranks a Correction, an End of
    /// validity and a Retraction as it ranks a value.
    Ranked,
}

impl MergeRule {
    pub(crate) fn as_sql(self) -> &'static str {
        match self {
            MergeRule::Recency => "recency",
            MergeRule::Ranked => "ranked",
        }
    }
}

impl TryFrom<&str> for MergeRule {
    type Error = Error;

    /// A merge rule by its name in SQL: `recency` or `ranked`. Any other
    /// name fails with [`Error::UnexpectedRow`].
    fn try_from(name: &str) -> Result<MergeRule, Error> {
        match name {
            "recency" => Ok(MergeRule::Recency),
            "ranked" => Ok(MergeRule::Ranked),
            other => Err(Error::UnexpectedRow(format!(
                "no merge rule is named {other:?}"
            ))),
        }
    }
}

/// A Kind to register in one Tenant's Ontology.
#[derive(Debug, Clone, PartialEq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it to pass to a call"
)]
pub struct NewKind {
    /// `None` names no Tenant: the default Tenant in single-tenant mode.
    pub tenant: Option<TenantId>,
    /// A letter followed by at most 62 letters, digits or underscores. `node`
    /// and `edge` are the root Kinds, and `same_as` and `different_from` the
    /// reserved Edge Kinds, which cannot be registered.
    pub name: String,
    /// Whether it classes Nodes or Edges.
    pub of: KindOf,
    /// The Kind this one specializes, a Kind of Node for a Kind of Node and
    /// of Edge for a Kind of Edge. `None` is the root Kind, [`ROOT_NODE_KIND`]
    /// or [`ROOT_EDGE_KIND`]. A reserved Edge Kind cannot be specialized.
    pub parent: Option<String>,
    /// The Kind's own properties, as a JSON Schema object:
    /// `{"type": "object", "properties": {...}, "required": [...]}`.
    ///
    /// Each property's schema uses the JSON Schema profile of ADR-0002, and
    /// registration refuses any keyword outside it with
    /// [`Error::InvalidKind`](crate::Error::InvalidKind). A child Kind cannot
    /// declare a property its ancestors declare.
    pub properties: Value,
    /// The properties this Kind adds to Search. It also inherits every mark
    /// of its ancestors: Node Kinds search the name and Aliases, and Edge
    /// Kinds the Sentence.
    pub search: Vec<String>,
}

/// A Kind as the Ontology holds it: flattened with its ancestors.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct Kind {
    /// The Tenant whose Ontology holds it.
    pub tenant: TenantId,
    /// The Kind's name.
    pub name: String,
    /// Whether it classes Nodes or Edges.
    pub of: KindOf,
    /// `None` only for a root Kind.
    pub parent: Option<String>,
    /// Every ancestor, the root first and the parent last. Empty for a root
    /// Kind.
    pub ancestors: Vec<String>,
    /// The flattened property schema, the Kind's own properties with its
    /// ancestors': `{"type": "object", "properties": {...}, "required":
    /// [...]}`.
    pub properties: Value,
    /// One compiled jsonpath rule per property of the flattened Kind.
    /// `jsonb_path_match(value, rule)` is true exactly when the value
    /// satisfies that property's schema.
    pub rules: BTreeMap<String, String>,
    /// Everything that feeds Search, inherited marks first.
    pub search: Vec<String>,
    /// Whether an Edge of this Kind joins its two Nodes in no direction:
    /// true only for [`SAME_AS_KIND`] and [`DIFFERENT_FROM_KIND`]. An Edge
    /// from A to B and one from B to A are then the same Edge, and a
    /// traversal follows it from either Node in either direction.
    pub symmetric: bool,
}

impl Kind {
    /// Whether this is a root Kind, which has no parent.
    pub fn is_root(&self) -> bool {
        self.parent.is_none()
    }
}

#[cfg(test)]
mod merge_rule_tests {
    use super::*;

    #[test]
    fn each_merge_rule_parses_from_its_name() {
        for rule in [MergeRule::Recency, MergeRule::Ranked] {
            assert_eq!(MergeRule::try_from(rule.as_sql()).unwrap(), rule);
        }
    }

    #[test]
    fn an_unknown_merge_rule_is_an_unexpected_row() {
        match MergeRule::try_from("loudest") {
            Err(Error::UnexpectedRow(why)) => {
                assert_eq!(why, "no merge rule is named \"loudest\"");
            }
            other => panic!("expected an unexpected row, got {other:?}"),
        }
    }
}
