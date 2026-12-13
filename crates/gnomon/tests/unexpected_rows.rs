//! Seam 1, rows the Store cannot read: a gnomon read function replaced by
//! hand, in a test's own database, with a copy whose result no longer
//! matches this build. Each Store call here fails with an error naming the
//! function and the column, and does not panic, so one bad row fails one call
//! and not the caller's task (spec #278). Each case runs the call on the
//! test's own task, so a panic would fail the test.

#![allow(clippy::unwrap_used)]

mod support;

use gnomon::{
    AsOf, Error, NewEdge, NewEpisode, NewNode, NodeId, Patch, ROOT_EDGE_KIND, ROOT_NODE_KIND,
    Scope, Store, TenantId, Traversal, ValidTime,
};
use jiff::Timestamp;
use serde_json::{Map, Value, json};
use support::TestDb;

const SCOPE: &str = "support";

/// The columns `gnomon.read_node` returns, as migration 0003 declares them,
/// with `uncertain` last.
const READ_NODE_COLUMNS: &[(&str, &str)] = &[
    ("id", "uuid"),
    ("node_id", "uuid"),
    ("scope", "text"),
    ("kind", "text"),
    ("props", "jsonb"),
    ("valid_from", "timestamptz"),
    ("valid_from_precision", "gnomon.time_precision"),
    ("valid_to", "timestamptz"),
    ("valid_to_precision", "gnomon.time_precision"),
    ("recorded_from", "timestamptz"),
    ("recorded_to", "timestamptz"),
    ("merge_rule", "gnomon.merge_rule"),
    ("uncertain", "boolean"),
];

/// The columns `gnomon.traverse` returns, as migration 0003 declares them.
const TRAVERSE_COLUMNS: &[(&str, &str)] = &[
    ("direction", "text"),
    ("id", "uuid"),
    ("edge_id", "uuid"),
    ("scope", "text"),
    ("kind", "text"),
    ("source_id", "uuid"),
    ("target_id", "uuid"),
    ("props", "jsonb"),
    ("valid_from", "timestamptz"),
    ("valid_from_precision", "gnomon.time_precision"),
    ("valid_to", "timestamptz"),
    ("valid_to_precision", "gnomon.time_precision"),
    ("recorded_from", "timestamptz"),
    ("recorded_to", "timestamptz"),
    ("merge_rule", "gnomon.merge_rule"),
    ("uncertain", "boolean"),
    ("sentence", "text"),
    ("neighbour_id", "uuid"),
    ("neighbour_scope", "text"),
    ("neighbour_kind", "text"),
    ("neighbour_version_id", "uuid"),
    ("neighbour_props", "jsonb"),
    ("neighbour_valid_from", "timestamptz"),
    ("neighbour_valid_from_precision", "gnomon.time_precision"),
    ("neighbour_valid_to", "timestamptz"),
    ("neighbour_valid_to_precision", "gnomon.time_precision"),
    ("neighbour_recorded_from", "timestamptz"),
    ("neighbour_recorded_to", "timestamptz"),
    ("neighbour_merge_rule", "gnomon.merge_rule"),
    ("neighbour_uncertain", "boolean"),
];

fn name(name: &str) -> Map<String, Value> {
    Map::from_iter([("name".to_owned(), json!(name))])
}

fn instant(rfc_3339: &str) -> Timestamp {
    rfc_3339.parse().unwrap()
}

struct World {
    db: TestDb,
    store: Store,
    tenant: TenantId,
}

impl World {
    async fn new() -> World {
        let db = TestDb::migrated().await;
        let store = db.store().await;
        World {
            db,
            store,
            tenant: support::tenant(),
        }
    }

    fn caller(&self) -> gnomon::Caller<'_> {
        self.store.as_worker(self.tenant, Scope::new(SCOPE), None)
    }

    /// A Node named `named`, from an Episode of its own.
    async fn node(&self, named: &str) -> NodeId {
        let episode = self
            .caller()
            .record_episode(&NewEpisode {
                tenant: Some(self.tenant),
                scope: Scope::new(SCOPE),
                content: format!("an Episode about {named}"),
                reference_time: instant("2024-01-01T00:00:00Z"),
                authority: None,
            })
            .await
            .unwrap();
        let (node, _) = self
            .caller()
            .create_node(
                &NewNode {
                    tenant: Some(self.tenant),
                    scope: Scope::new(SCOPE),
                    kind: ROOT_NODE_KIND.into(),
                },
                &Patch::new(episode, ValidTime::UNKNOWN, name(named)),
            )
            .await
            .unwrap();
        node
    }

    /// Ada, with an Edge from her to Acme.
    async fn works_at(&self) -> NodeId {
        let ada = self.node("Ada").await;
        let acme = self.node("Acme").await;
        let episode = self
            .caller()
            .record_episode(&NewEpisode {
                tenant: Some(self.tenant),
                scope: Scope::new(SCOPE),
                content: "Ada works at Acme".into(),
                reference_time: instant("2024-01-01T00:00:00Z"),
                authority: None,
            })
            .await
            .unwrap();
        self.caller()
            .create_edge(
                &NewEdge {
                    tenant: Some(self.tenant),
                    scope: Scope::new(SCOPE),
                    kind: ROOT_EDGE_KIND.into(),
                    source: ada,
                    target: acme,
                },
                &Patch::new(episode, ValidTime::UNKNOWN, Map::new()),
            )
            .await
            .unwrap();
        ada
    }

    /// Replaces `function`, whose arguments are `arguments` and whose
    /// result is `columns`, with a copy that returns `returns` and selects
    /// `select` from the function as the migrations built it, as an operator
    /// might replace it by hand.
    async fn replace(
        &self,
        function: &str,
        arguments: &str,
        returns: &[(&str, &str)],
        select: &str,
    ) {
        let declared: Vec<String> = returns.iter().map(|(n, t)| format!("{n} {t}")).collect();
        let count = arguments.split(',').count();
        let passed: Vec<String> = (1..=count).map(|i| format!("${i}")).collect();
        self.db
            .operator()
            .await
            .batch_execute(&format!(
                "alter function gnomon.{function}({arguments}) rename to {function}_as_built;
                 create function gnomon.{function}({arguments})
                   returns table ({declared})
                   language sql stable security invoker
                   set search_path = pg_catalog, pg_temp
                   as $$ select {select} from gnomon.{function}_as_built({passed}) $$;
                 grant execute on function gnomon.{function}({arguments})
                   to authenticated, gnomon_worker;",
                declared = declared.join(", "),
                passed = passed.join(", "),
            ))
            .await
            .unwrap();
    }
}

/// The columns of `columns` by name, each in the place named in `changed`
/// replaced by its expression there.
fn select(columns: &[(&str, &str)], changed: &[(&str, &str)]) -> String {
    columns
        .iter()
        .map(|(column, _)| {
            changed
                .iter()
                .find(|(c, _)| c == column)
                .map_or_else(|| (*column).to_owned(), |(_, e)| (*e).to_owned())
        })
        .collect::<Vec<_>>()
        .join(", ")
}

/// `columns` with the column named `column` given the type `ty`.
fn retyped<'a>(
    columns: &[(&'a str, &'a str)],
    column: &str,
    ty: &'a str,
) -> Vec<(&'a str, &'a str)> {
    columns
        .iter()
        .map(|&(c, t)| if c == column { (c, ty) } else { (c, t) })
        .collect()
}

/// The message of the [`Error::UnexpectedRow`] `read` must be. The error
/// is not one to run again, and carries no SQLSTATE.
fn unexpected<T: std::fmt::Debug>(read: Result<T, Error>) -> String {
    match read {
        Err(e @ Error::UnexpectedRow(_)) => {
            assert!(!e.can_run_again(), "{e}");
            assert_eq!(e.sqlstate(), None);
            match e {
                Error::UnexpectedRow(message) => message,
                _ => unreachable!(),
            }
        }
        other => panic!("expected an unexpected row, got {other:?}"),
    }
}

const READ_NODE_ARGUMENTS: &str = "uuid, uuid, timestamptz, timestamptz";
const TRAVERSE_ARGUMENTS: &str = "uuid, uuid, timestamptz, timestamptz, text, text[]";

#[tokio::test]
async fn a_read_node_that_returns_a_column_of_another_type_fails_the_read_naming_the_column() {
    let w = World::new().await;
    let ada = w.node("Ada").await;
    w.replace(
        "read_node",
        READ_NODE_ARGUMENTS,
        &retyped(READ_NODE_COLUMNS, "uncertain", "text"),
        &select(READ_NODE_COLUMNS, &[("uncertain", "uncertain::text")]),
    )
    .await;

    let read = w
        .caller()
        .read_node(w.tenant, ada, AsOf::current(Timestamp::now()))
        .await;

    let message = unexpected(read);
    assert!(
        message.starts_with("gnomon.read_node, column uncertain: cannot convert"),
        "{message}"
    );
}

#[tokio::test]
async fn a_read_node_that_returns_a_null_where_none_belongs_fails_the_read_naming_the_column() {
    let w = World::new().await;
    let ada = w.node("Ada").await;
    w.replace(
        "read_node",
        READ_NODE_ARGUMENTS,
        READ_NODE_COLUMNS,
        &select(READ_NODE_COLUMNS, &[("scope", "null::text")]),
    )
    .await;

    let read = w
        .caller()
        .read_node(w.tenant, ada, AsOf::current(Timestamp::now()))
        .await;

    assert_eq!(
        unexpected(read),
        "gnomon.read_node, column scope: null, which the column cannot hold"
    );
}

#[tokio::test]
async fn a_read_node_that_returns_an_unknown_merge_rule_fails_the_read_naming_it() {
    let w = World::new().await;
    let ada = w.node("Ada").await;
    w.replace(
        "read_node",
        READ_NODE_ARGUMENTS,
        &retyped(READ_NODE_COLUMNS, "merge_rule", "text"),
        &select(READ_NODE_COLUMNS, &[("merge_rule", "'loudest'::text")]),
    )
    .await;

    let read = w
        .caller()
        .read_node(w.tenant, ada, AsOf::current(Timestamp::now()))
        .await;

    assert_eq!(
        unexpected(read),
        "gnomon.read_node, column merge_rule::text: no merge rule is named \"loudest\""
    );
}

/// The Store names the columns it reads, so a function that returns a
/// column fewer fails in Postgres, before any row reaches the decoder: SQLSTATE
/// 42703, with a message naming the column. It is a database error like
/// any other statement Postgres refuses, and nothing panics.
#[tokio::test]
async fn a_read_node_that_returns_a_column_fewer_fails_the_read_naming_the_column() {
    let w = World::new().await;
    let ada = w.node("Ada").await;
    let fewer = &READ_NODE_COLUMNS[..READ_NODE_COLUMNS.len() - 1];
    w.replace("read_node", READ_NODE_ARGUMENTS, fewer, &select(fewer, &[]))
        .await;

    let read = w
        .caller()
        .read_node(w.tenant, ada, AsOf::current(Timestamp::now()))
        .await;

    match read {
        Err(e @ Error::Database(_)) => {
            assert_eq!(e.sqlstate(), Some("42703"), "{e}");
            let reason = support::chain(&e);
            assert!(reason.contains("column \"uncertain\""), "{reason}");
        }
        other => panic!("expected the read to fail in Postgres, got {other:?}"),
    }
}

#[tokio::test]
async fn a_traverse_that_returns_an_unknown_merge_rule_fails_the_traversal_naming_it() {
    let w = World::new().await;
    let ada = w.works_at().await;
    w.replace(
        "traverse",
        TRAVERSE_ARGUMENTS,
        &retyped(TRAVERSE_COLUMNS, "merge_rule", "text"),
        &select(TRAVERSE_COLUMNS, &[("merge_rule", "'loudest'::text")]),
    )
    .await;

    let steps = w
        .caller()
        .traverse(
            w.tenant,
            ada,
            AsOf::current(Timestamp::now()),
            &Traversal::all(),
        )
        .await;

    assert_eq!(
        unexpected(steps),
        "gnomon.traverse, column merge_rule::text: no merge rule is named \"loudest\""
    );
}

#[tokio::test]
async fn a_traverse_that_returns_an_unknown_merge_rule_of_the_neighbour_fails_naming_its_column() {
    let w = World::new().await;
    let ada = w.works_at().await;
    w.replace(
        "traverse",
        TRAVERSE_ARGUMENTS,
        &retyped(TRAVERSE_COLUMNS, "neighbour_merge_rule", "text"),
        &select(
            TRAVERSE_COLUMNS,
            &[("neighbour_merge_rule", "'loudest'::text")],
        ),
    )
    .await;

    let steps = w
        .caller()
        .traverse(
            w.tenant,
            ada,
            AsOf::current(Timestamp::now()),
            &Traversal::all(),
        )
        .await;

    assert_eq!(
        unexpected(steps),
        "gnomon.traverse, column neighbour_merge_rule::text: no merge rule is named \"loudest\""
    );
}
