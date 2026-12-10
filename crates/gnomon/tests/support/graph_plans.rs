//! The graph the plan tests of keyed Node, Edge and Version reads share
//! (#221, #224), and their assertion of a call's reads of one table.

use gnomon::{EdgeId, NodeId, ValidTime};
use serde_json::json;
use tokio_postgres::types::{ToSql, Type};

use super::erasure::World;
pub use super::texts::RunAs;

/// One Scope of 60 Nodes and 120 Edges: each of 30 accounts owns 4 of 30
/// companies, account `i` the companies `i` to `i + 3`, modulo 30. Each Node
/// and Edge has one Version and no Edge has a Sentence. The tables have no
/// statistics, so under RLS the planner estimates one row for every scan
/// (ADR-0010).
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
    for (setting, r, count) in super::texts::reads_of_call_as(w, who, table, call, params).await {
        assert_eq!(count, found, "with {setting:?}, {what}");
        assert_eq!(
            (
                r.sequential_scans,
                r.index_scans,
                r.index_entries,
                r.rows_fetched
            ),
            expected,
            "with {setting:?}, {what} read {table} by {r:?}; the Scope holds 60 Nodes and \
             120 Edges"
        );
    }
}
