//! Seam 1, rows the Store cannot read: a gnomon read function replaced by
//! hand, in a test's own database, with a copy whose result no longer
//! matches this build. Each Store call here fails with an error naming the
//! function and the column, and does not panic, so one bad row fails one call
//! and not the caller's task (spec #278). Each case runs the call on the
//! test's own task, so a panic would fail the test.

#![allow(clippy::unwrap_used)]

mod support;

use gnomon::{
    AsOf, DerivedCitation, EpisodeId, Error, NewEdge, NewEpisode, NewNode, NewSummary, NodeId,
    Patch, ROOT_EDGE_KIND, ROOT_NODE_KIND, Scope, SearchRequest, StageWrite, Store, TenantId,
    Traversal, ValidTime,
};
use jiff::Timestamp;
use serde_json::{Map, Value, json};
use support::TestDb;
use support::wrong_shape::{replace_column, replace_function};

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

    async fn episode(&self, content: &str) -> EpisodeId {
        self.caller()
            .record_episode(&NewEpisode {
                tenant: Some(self.tenant),
                scope: Scope::new(SCOPE),
                content: content.into(),
                reference_time: instant("2024-01-01T00:00:00Z"),
                authority: None,
            })
            .await
            .unwrap()
    }

    /// A Node named `named`, from an Episode of its own.
    async fn node(&self, named: &str) -> NodeId {
        let episode = self.episode(&format!("an Episode about {named}")).await;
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
        let episode = self.episode("Ada works at Acme").await;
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

    /// Replaces `function`, whose arguments are `arguments`, with a copy
    /// that returns `returns` and selects `select` from the function as the
    /// migrations built it.
    async fn replace(
        &self,
        function: &str,
        arguments: &str,
        returns: &[(&str, &str)],
        select: &str,
    ) {
        let declared: Vec<String> = returns.iter().map(|(n, t)| format!("{n} {t}")).collect();
        replace_function(&self.db, function, arguments, &declared.join(", "), select).await;
    }

    /// Replaces `function` with a copy whose column `column` is `expression`,
    /// of type `ty`.
    async fn replace_column(
        &self,
        function: &str,
        arguments: &str,
        column: &str,
        ty: &str,
        expression: &str,
    ) {
        replace_column(&self.db, function, arguments, column, ty, expression).await;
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

#[tokio::test]
async fn a_read_episode_that_returns_a_null_where_none_belongs_fails_the_read() {
    let w = World::new().await;
    let episode = w.episode("Ada works at Acme").await;
    w.replace_column(
        "read_episode",
        "uuid, uuid",
        "content",
        "text",
        "null::text",
    )
    .await;

    let read = w.caller().read_episode(w.tenant, episode).await;

    assert_eq!(
        unexpected(read),
        "gnomon.read_episode, column content: null, which the column cannot hold"
    );
}

#[tokio::test]
async fn a_read_kind_that_returns_an_unknown_kind_of_fails_the_read_and_the_list() {
    let w = World::new().await;
    w.replace_column(
        "read_kind",
        "uuid, text",
        "kind_of",
        "text",
        "'hyperedge'::text",
    )
    .await;

    let read = w.caller().read_kind(w.tenant, ROOT_NODE_KIND).await;

    assert_eq!(
        unexpected(read),
        "gnomon.read_kind, column kind_of: no kind of Kind is named \"hyperedge\""
    );
}

#[tokio::test]
async fn a_read_summaries_that_returns_a_column_of_another_type_fails_the_read() {
    let w = World::new().await;
    let ada = w.node("Ada").await;
    let source = w.episode("Ada is an engineer").await;
    w.caller()
        .write_summary(
            w.tenant,
            &NewSummary {
                scope: Scope::new(SCOPE),
                node: ada,
                content: "Ada is an engineer.".into(),
                as_of_valid: instant("2024-01-01T00:00:00Z"),
                citations: vec![DerivedCitation::of(source)],
            },
        )
        .await
        .unwrap();
    w.replace_column(
        "read_summaries",
        "uuid, uuid, timestamptz, timestamptz",
        "content",
        "integer",
        "1",
    )
    .await;

    let read = w
        .caller()
        .read_summaries(w.tenant, ada, AsOf::current(Timestamp::now()))
        .await;

    let message = unexpected(read);
    assert!(
        message.starts_with("gnomon.read_summaries, column content: cannot convert"),
        "{message}"
    );
}

#[tokio::test]
async fn a_read_stage_records_that_returns_an_unknown_status_fails_the_read() {
    let w = World::new().await;
    let episode = w.episode("Ada works at Acme").await;
    w.caller()
        .write_stages(w.tenant, &[StageWrite::pending(episode, "graph")])
        .await
        .unwrap();
    w.replace_column(
        "read_stage_records",
        "uuid, uuid",
        "status",
        "text",
        "'paused'::text",
    )
    .await;

    let read = w.caller().stage_records(w.tenant, episode).await;

    assert_eq!(
        unexpected(read),
        "gnomon.read_stage_records, column status::text: no stage status is named \"paused\""
    );
}

const LIST_GAPS_ARGUMENTS: &str = "uuid, text, text, uuid, text, integer";

#[tokio::test]
async fn a_list_gaps_that_returns_an_unknown_gap_kind_fails_the_listing() {
    let w = World::new().await;
    // A Node's name with no full vector is a gap.
    w.node("Ada").await;
    w.replace_column(
        "list_gaps",
        LIST_GAPS_ARGUMENTS,
        "kind",
        "text",
        "'alias'::text",
    )
    .await;

    let read = w
        .caller()
        .list_gaps(w.tenant, &Scope::new(SCOPE), None, 10)
        .await;

    assert_eq!(
        unexpected(read),
        "gnomon.list_gaps, column kind: no gap kind is named \"alias\""
    );
}

#[tokio::test]
async fn a_search_that_returns_an_unknown_result_kind_fails_the_search() {
    let w = World::new().await;
    w.node("Ada").await;
    w.replace_column(
        "search",
        "uuid, text, real[], timestamptz, timestamptz, uuid[], integer, \
         double precision, double precision, double precision, double precision, \
         double precision, integer",
        "kind",
        "text",
        "'alias'::text",
    )
    .await;

    let read = w
        .caller()
        .search(
            w.tenant,
            &SearchRequest::text("Ada", AsOf::current(Timestamp::now())),
            10,
        )
        .await;

    assert_eq!(
        unexpected(read),
        "gnomon.search, column kind: no search result kind is named \"alias\""
    );
}

/// A function replaced by hand may return no row where one belongs, which is
/// an error too and not a panic.
#[tokio::test]
async fn a_count_due_that_returns_no_row_fails_the_count_naming_the_function() {
    let w = World::new().await;
    // A definer function, which the operator does not own on the Supabase
    // image.
    w.db.admin()
        .await
        .batch_execute(
            "create or replace function gnomon.count_due(p_tenant_id uuid)
               returns table (stages bigint, maintains bigint)
               language sql stable security invoker
               set search_path = pg_catalog, pg_temp
               as $$ select 0::bigint, 0::bigint where false $$;",
        )
        .await
        .unwrap();

    let read = w.caller().count_due(w.tenant).await;

    assert_eq!(unexpected(read), "gnomon.count_due: it returned no row");
}

/// The schema check reads the ledger's highest version before a Store's
/// first call, so a ledger whose version column is of another type fails the
/// check naming the column, and does not panic.
#[tokio::test]
async fn a_schema_version_of_another_type_fails_the_schema_check_naming_the_column() {
    let db = TestDb::migrated().await;
    db.admin()
        .await
        .batch_execute("alter table gnomon.schema_version alter column version type bigint")
        .await
        .unwrap();
    let store = db.store().await;

    let message = unexpected(store.check().await);

    assert!(
        message.starts_with("the schema check, column max(version): cannot convert"),
        "{message}"
    );
}

/// The schema check also reads the embedding dimension, and a
/// `gnomon.embedding_dimension()` replaced by one that returns null fails
/// the check naming it.
#[tokio::test]
async fn an_embedding_dimension_that_returns_null_fails_the_schema_check_naming_it() {
    let db = TestDb::migrated().await;
    db.admin()
        .await
        .batch_execute(
            "create or replace function gnomon.embedding_dimension() returns integer
               language sql immutable set search_path = '' as $$ select null::integer $$",
        )
        .await
        .unwrap();
    let store = db.store().await;

    assert_eq!(
        unexpected(store.check().await),
        "the schema check, column gnomon.embedding_dimension(): null, which the column cannot hold"
    );
}

/// Every call starts by checking its Tenant with `gnomon.call_tenant`, and
/// one replaced by a copy that returns null fails the call naming it.
#[tokio::test]
async fn a_call_tenant_that_returns_null_fails_the_call_naming_the_function() {
    let w = World::new().await;
    let episode = w.episode("Ada works at Acme").await;
    w.db.admin()
        .await
        .batch_execute(
            "create or replace function gnomon.call_tenant(p_tenant_id uuid) returns uuid
               language sql stable security invoker
               set search_path = pg_catalog, pg_temp
               as $$ select null::uuid $$;",
        )
        .await
        .unwrap();

    let read = w.caller().read_episode(w.tenant, episode).await;

    assert_eq!(
        unexpected(read),
        "gnomon.call_tenant, column result: null, which the column cannot hold"
    );
}
