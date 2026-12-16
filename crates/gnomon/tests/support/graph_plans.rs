//! The graph the plan tests of keyed Node, Edge and Version reads share
//! (#221, #224), and their assertion of a call's reads of one table.

use gnomon::{EdgeId, NodeId, ValidTime};
use serde_json::json;
use tokio_postgres::types::{ToSql, Type};

use super::erasure::World;
pub use super::texts::RunAs;

/// The tables a `PlanScope` test may assert reads of.
const ASSERTED_TABLES: [&str; 5] = [
    "gnomon.node",
    "gnomon.edge",
    "gnomon.version",
    "gnomon.sentence",
    "gnomon.citation",
];

/// One Scope of 60 Nodes and 120 Edges: each of 30 accounts owns 4 of 30
/// companies, account `i` the companies `i` to `i + 3`, modulo 30. Each Node
/// and Edge has one Version and no Edge has a Sentence.
///
/// The tables have no statistics, so under RLS the planner estimates one row
/// for every scan (ADR-0010). The load passes autovacuum's analyze threshold
/// of `node`, `edge`, `version` and `citation`, and an autovacuum worker can
/// visit the test's database while the test runs (#228). With statistics, a
/// sequential scan of these few pages costs less than the keyed reads the
/// tests assert. `citation` is on the list because the neighbourhood branch
/// reads each Citation to rank Edges, and statistics on it change how that
/// reads `version` (#358). So [`PlanScope::load`] turns autovacuum off for
/// each table a test may assert reads of, in this database alone, before it
/// inserts any row. Their `pg_class.reltuples` then stays -1, unless the test
/// itself analyzes them, as [`super::texts::load`] does.
pub struct PlanScope {
    pub accounts: Vec<NodeId>,
    pub companies: Vec<NodeId>,
    /// Account `i`'s Edges are `4 * i` to `4 * i + 3`, in the order of their
    /// companies.
    pub edges: Vec<EdgeId>,
}

impl PlanScope {
    pub async fn load() -> (World, PlanScope) {
        let w = World::new().await;
        let off: String = ASSERTED_TABLES
            .iter()
            .map(|t| format!("alter table {t} set (autovacuum_enabled = off);"))
            .collect();
        w.db.admin().await.batch_execute(&off).await.unwrap();
        let episode = w.episode(super::utc(2024, 1, 1), None).await;
        let mut accounts = vec![];
        let mut companies = vec![];
        for i in 0..30 {
            let name = json!({ "name": format!("n{i}") });
            accounts.push(
                w.node("account", episode, ValidTime::UNKNOWN, name.clone())
                    .await,
            );
            companies.push(w.node("company", episode, ValidTime::UNKNOWN, name).await);
        }
        let mut edges = vec![];
        for (i, account) in accounts.iter().enumerate() {
            for k in 0..4 {
                edges.push(
                    w.edge(
                        *account,
                        companies[(i + k) % companies.len()],
                        episode,
                        ValidTime::UNKNOWN,
                        json!({}),
                    )
                    .await,
                );
            }
        }
        let scope = PlanScope {
            accounts,
            companies,
            edges,
        };
        (w, scope)
    }
}

/// Asserts that `call`, a query returning one count, run as `w`'s worker
/// under each of the plan settings, counted `found` and read `table` by
/// `expected`: (sequential scans, index scans, index entries, rows fetched).
/// `what` names the call in the failure.
pub async fn assert_reads(
    w: &World,
    table: &str,
    call: &str,
    params: &[(&(dyn ToSql + Sync), Type)],
    found: i64,
    expected: (i64, i64, i64, i64),
    what: &str,
) {
    assert_reads_as(w, RunAs::Worker, table, call, params, found, expected, what).await;
}

/// As [`assert_reads`], with the call run as `who`.
#[allow(clippy::too_many_arguments)]
pub async fn assert_reads_as(
    w: &World,
    who: RunAs,
    table: &str,
    call: &str,
    params: &[(&(dyn ToSql + Sync), Type)],
    found: i64,
    expected: (i64, i64, i64, i64),
    what: &str,
) {
    assert!(
        ASSERTED_TABLES.contains(&table),
        "PlanScope::load keeps autovacuum off {ASSERTED_TABLES:?} alone, not {table}"
    );
    for (setting, r, count) in super::texts::reads_of_call_as(w, who, table, call, params).await {
        assert_eq!(count, found, "with {setting:?}, {what}");
        let read = (
            r.sequential_scans,
            r.index_scans,
            r.index_entries,
            r.rows_fetched,
        );
        if read != expected {
            let reltuples = reltuples(w).await;
            assert_eq!(
                read, expected,
                "with {setting:?}, {what} read {table} by {r:?}; the Scope holds 60 Nodes and \
                 120 Edges, and the tables have reltuples {reltuples:?}, where -1 means no \
                 statistics"
            );
        }
    }
}

/// Each of [`ASSERTED_TABLES`] with its `pg_class.reltuples`, which is -1
/// until the table is first analyzed or vacuumed. Statistics on any of them
/// can change the plan of a read of another.
pub async fn reltuples(w: &World) -> Vec<(&'static str, f32)> {
    let admin = w.db.admin().await;
    let mut out = vec![];
    for table in ASSERTED_TABLES {
        let n: f32 = admin
            .query_typed(
                "select reltuples from pg_class where oid = $1::regclass",
                &[(&table, Type::TEXT)],
            )
            .await
            .unwrap()[0]
            .get(0);
        out.push((table, n));
    }
    out
}
