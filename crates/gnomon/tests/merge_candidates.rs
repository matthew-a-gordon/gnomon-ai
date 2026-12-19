//! Seam 1, the merge's compute step, `gnomon.merge_candidates`, against real
//! Postgres (ADR-0007). `gnomon.merge_versions` widens the caller's window to
//! the open Versions it touches, has the compute step give the Versions over
//! that window, and writes them. The compute step reads the Contributions,
//! bound statements and Episode Retractions recorded by its Recorded time, and
//! no Version, so it can be called on its own and writes no row. It takes the
//! window as it is given, and states a bound's precision only where a
//! Contribution does; the merge fills the rest from the open Version there.

#![allow(clippy::unwrap_used)]

mod support;

use gnomon::{
    AsOf, Bound, BoundSide, BoundStatement, EpisodeId, NewEpisode, NewNode, NodeId, Patch,
    Precision, ROOT_NODE_KIND, Scope, Store, TenantId, ValidTime,
};
use jiff::Timestamp;
use serde_json::{Map, Value, json};
use support::TestDb;
use tokio_postgres::types::Type;
use tokio_postgres::{Client, error::SqlState};

const SCOPE: &str = "support";

fn at(y: i16, m: i8, d: i8) -> Timestamp {
    support::utc(y, m, d)
}

fn values(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        other => panic!("not an object: {other}"),
    }
}

fn month(when: Timestamp) -> Bound {
    Bound::Period {
        at: when,
        precision: Precision::Month,
    }
}

/// A candidate or a Version, as text: its bounds, each with its precision
/// (`None` where the compute step leaves it unstated), its values and its
/// Citations, each as the property and the Episode.
#[derive(Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Row {
    from: String,
    from_precision: Option<String>,
    to: String,
    to_precision: Option<String>,
    props: String,
    citations: Vec<String>,
}

fn row(r: &tokio_postgres::Row) -> Row {
    Row {
        from: r.get(0),
        from_precision: r.get(1),
        to: r.get(2),
        to_precision: r.get(3),
        props: r.get(4),
        citations: r.get(5),
    }
}

struct World {
    db: TestDb,
    store: Store,
    tenant: TenantId,
}

impl World {
    async fn new() -> World {
        let db = TestDb::migrated().await;
        let store = Store::connect(&db.login_url(), &support::connect_options())
            .await
            .unwrap();
        World {
            db,
            store,
            tenant: support::tenant(),
        }
    }

    fn caller(&self) -> gnomon::Caller<'_> {
        self.store.as_worker(self.tenant, Scope::new(SCOPE), None)
    }

    async fn episode(&self, reference_time: Timestamp) -> EpisodeId {
        self.caller()
            .record_episode(&NewEpisode {
                tenant: Some(self.tenant),
                scope: Scope::new(SCOPE),
                content: format!("an Episode from {reference_time}"),
                reference_time,
                authority: None,
            })
            .await
            .unwrap()
    }

    /// A Node whose name is `old` from 2020 on, then `new` from 2022, at the
    /// year, to March 2024, at the month, stated by a later Episode. So its
    /// first Version ends in 2022 at the year, where no Contribution ends,
    /// and its last starts in March 2024 at the month, where none starts.
    async fn node(&self) -> (NodeId, [EpisodeId; 2]) {
        let first = self.episode(at(2024, 1, 1)).await;
        let (node, _) = self
            .caller()
            .create_node(
                &NewNode {
                    tenant: Some(self.tenant),
                    scope: Scope::new(SCOPE),
                    kind: ROOT_NODE_KIND.to_owned(),
                },
                &Patch::new(
                    first,
                    ValidTime::since(at(2020, 1, 1)),
                    values(json!({ "name": "old" })),
                ),
            )
            .await
            .unwrap();
        let second = self.episode(at(2024, 7, 1)).await;
        self.caller()
            .write_node(
                self.tenant,
                node,
                &Patch::new(
                    second,
                    ValidTime {
                        from: Bound::Period {
                            at: at(2022, 1, 1),
                            precision: Precision::Year,
                        },
                        to: month(at(2024, 3, 1)),
                    },
                    values(json!({ "name": "new" })),
                ),
            )
            .await
            .unwrap();
        (node, [first, second])
    }

    /// A connection in a transaction as `gnomon_writer`, the role the write
    /// functions run as, with the claims of a caller of the Scope, and UTC
    /// for the bounds as text.
    async fn writer(&self) -> Client {
        let client = self.db.admin().await;
        client
            .batch_execute("begin; set local role gnomon_writer; set local timezone = 'UTC'")
            .await
            .unwrap();
        let claims = json!({
            "role": "authenticated",
            "app_metadata": { "tenant_id": self.tenant.0.to_string(), "scopes": [SCOPE] }
        })
        .to_string();
        client
            .query_typed(
                "select set_config('request.jwt.claims', $1, true)",
                &[(&claims, Type::TEXT)],
            )
            .await
            .unwrap();
        client
    }

    async fn version_rows(&self, client: &Client, node: NodeId) -> Vec<Row> {
        let mut rows: Vec<Row> = client
            .query_typed(
                "select v.valid_from::text, v.valid_from_precision::text, v.valid_to::text,
                        v.valid_to_precision::text, v.props::text,
                        array(select c.property || ' ' || c.episode_id from gnomon.citation c
                              where c.tenant_id = v.tenant_id and c.version_id = v.id
                              order by 1)
                 from gnomon.version v
                 where v.tenant_id = $1 and v.node_id = $2 and v.recorded_to = 'infinity'",
                &[(&self.tenant.0, Type::UUID), (&node.0, Type::UUID)],
            )
            .await
            .unwrap()
            .iter()
            .map(row)
            .collect();
        rows.sort();
        rows
    }

    async fn written(&self, client: &Client) -> i64 {
        client
            .query_typed(
                "select (select count(*) from gnomon.version where tenant_id = $1)
                      + (select count(*) from gnomon.citation where tenant_id = $1)",
                &[(&self.tenant.0, Type::UUID)],
            )
            .await
            .unwrap()[0]
            .get(0)
    }
}

/// The candidates of `node` over `[from, to)`, at the start of the
/// transaction, sorted.
async fn candidates(
    client: &Client,
    tenant: TenantId,
    node: NodeId,
    from: &str,
    to: &str,
) -> Result<Vec<Row>, tokio_postgres::Error> {
    let mut rows: Vec<Row> = client
        .query_typed(
            "select c.valid_from::text, c.valid_from_precision::text, c.valid_to::text,
                    c.valid_to_precision::text, c.props::text,
                    array(select x.property || ' ' || x.episode_id from unnest(c.citations) x
                          order by 1)
             from unnest(gnomon.merge_candidates($1, $2, $3, false, $4::timestamptz,
                                                 $5::timestamptz, transaction_timestamp())) c",
            &[
                (&tenant.0, Type::UUID),
                (&SCOPE, Type::TEXT),
                (&node.0, Type::UUID),
                (&from, Type::TEXT),
                (&to, Type::TEXT),
            ],
        )
        .await?
        .iter()
        .map(row)
        .collect();
    rows.sort();
    Ok(rows)
}

#[tokio::test]
async fn the_candidates_over_the_whole_timeline_are_the_versions_the_merge_wrote_and_writing_none()
{
    let w = World::new().await;
    let (node, _) = w.node().await;
    let client = w.writer().await;
    let before = w.written(&client).await;
    let versions = w.version_rows(&client, node).await;
    assert_eq!(versions.len(), 3, "{versions:#?}");
    let found = candidates(&client, w.tenant, node, "-infinity", "infinity")
        .await
        .unwrap();
    // Over the whole timeline every bound is one a Contribution states.
    assert_eq!(found, versions);
    assert_eq!(w.written(&client).await, before);
}

#[tokio::test]
async fn the_candidates_cover_the_window_given_and_state_no_precision_no_contribution_states() {
    let w = World::new().await;
    let (node, [first, _]) = w.node().await;
    let client = w.writer().await;
    // Inside the last Version, which runs from March 2024: the compute step
    // does not widen the window to it, and neither bound of the window is
    // one a Contribution states.
    let found = candidates(
        &client,
        w.tenant,
        node,
        "2025-01-01 00:00:00+00",
        "2025-02-01 00:00:00+00",
    )
    .await
    .unwrap();
    assert_eq!(
        found,
        [Row {
            from: "2025-01-01 00:00:00+00".into(),
            from_precision: None,
            to: "2025-02-01 00:00:00+00".into(),
            to_precision: None,
            props: r#"{"name": "old"}"#.into(),
            citations: vec![format!("name {}", first.0)],
        }]
    );
    // Up to where `new` starts: a Contribution that starts at the window's
    // end is not in the window, so it states no precision there.
    let found = candidates(
        &client,
        w.tenant,
        node,
        "2021-01-01 00:00:00+00",
        "2022-01-01 00:00:00+00",
    )
    .await
    .unwrap();
    assert_eq!(
        found,
        [Row {
            from: "2021-01-01 00:00:00+00".into(),
            from_precision: None,
            to: "2022-01-01 00:00:00+00".into(),
            to_precision: None,
            props: r#"{"name": "old"}"#.into(),
            citations: vec![format!("name {}", first.0)],
        }]
    );
    // Over the whole of that Version, as the merge widens a write inside it:
    // the Contribution of `new` ends where the window starts, so it is not
    // in the window, and the start's precision is left to the merge.
    let found = candidates(
        &client,
        w.tenant,
        node,
        "2024-03-01 00:00:00+00",
        "infinity",
    )
    .await
    .unwrap();
    assert_eq!(
        found,
        [Row {
            from: "2024-03-01 00:00:00+00".into(),
            from_precision: None,
            to: "infinity".into(),
            to_precision: Some("unknown".into()),
            props: r#"{"name": "old"}"#.into(),
            citations: vec![format!("name {}", first.0)],
        }]
    );
}

#[tokio::test]
async fn writes_inside_a_version_keep_the_precisions_of_its_own_bounds() {
    let w = World::new().await;
    // Another Node, whose Versions end in 2022 and start in March 2024 at
    // the instant, where the Node below has its imprecise bounds.
    let bystander = w.episode(at(2024, 1, 1)).await;
    let (other, _) = w
        .caller()
        .create_node(
            &NewNode {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: ROOT_NODE_KIND.to_owned(),
            },
            &Patch::new(
                bystander,
                ValidTime::between(at(2019, 1, 1), at(2022, 1, 1)),
                values(json!({ "name": "other" })),
            ),
        )
        .await
        .unwrap();
    w.caller()
        .write_node(
            w.tenant,
            other,
            &Patch::new(
                bystander,
                ValidTime::since(at(2024, 3, 1)),
                values(json!({ "name": "other" })),
            ),
        )
        .await
        .unwrap();
    let (node, [first, _]) = w.node().await;
    // A Refinement of the last Version's start, from the month to its first
    // day, closes that Version and opens one that starts at the same instant.
    let last = w
        .caller()
        .read_node(w.tenant, node, AsOf::current(at(2024, 6, 1)))
        .await
        .unwrap()
        .unwrap();
    let refiner = w.episode(at(2024, 8, 1)).await;
    w.caller()
        .state_bound(
            w.tenant,
            node,
            &BoundStatement {
                episode: refiner,
                version: last.id,
                side: BoundSide::Start,
                bound: Bound::Period {
                    at: at(2024, 3, 1),
                    precision: Precision::Day,
                },
            },
        )
        .await
        .unwrap();
    let write = async |from: Timestamp, to: Timestamp| {
        let episode = w.episode(at(2024, 8, 1)).await;
        w.caller()
            .write_node(
                w.tenant,
                node,
                &Patch::new(
                    episode,
                    ValidTime::between(from, to),
                    values(json!({ "name": "mid" })),
                ),
            )
            .await
            .unwrap();
    };
    // Each write's window widens to the Version it falls in, and no
    // Contribution in the window states that Version's imprecise bound, so
    // the merge takes it from the Version: from the open one that starts
    // there, not from the one the Refinement or a write closed, nor from
    // the other Node's.
    write(at(2025, 1, 1), at(2025, 2, 1)).await;
    write(at(2024, 6, 1), at(2024, 7, 1)).await;
    write(at(2021, 1, 1), at(2021, 2, 1)).await;
    let client = w.writer().await;
    let versions = w.version_rows(&client, node).await;
    let old = |from: &str, from_precision: &str, to: &str, to_precision: &str| Row {
        from: from.into(),
        from_precision: Some(from_precision.into()),
        to: to.into(),
        to_precision: Some(to_precision.into()),
        props: r#"{"name": "old"}"#.into(),
        citations: vec![format!("name {}", first.0)],
    };
    for expected in [
        old(
            "2021-02-01 00:00:00+00",
            "instant",
            "2022-01-01 00:00:00+00",
            "year",
        ),
        old(
            "2024-03-01 00:00:00+00",
            "day",
            "2024-06-01 00:00:00+00",
            "instant",
        ),
    ] {
        assert!(
            versions.contains(&expected),
            "{expected:#?} in {versions:#?}"
        );
    }
}

#[tokio::test]
async fn the_candidates_read_no_version() {
    let w = World::new().await;
    let (node, _) = w.node().await;
    let client = w.writer().await;
    let expected = candidates(&client, w.tenant, node, "-infinity", "infinity")
        .await
        .unwrap();
    client.batch_execute("rollback").await.unwrap();
    drop(client);
    // A new session, so no plan of an earlier call is cached, with the
    // Version table out of reach under its name: a statement of the compute
    // step that read it would fail, as the merge's own read does.
    let client = w.db.admin().await;
    client
        .batch_execute("begin; alter table gnomon.version rename to version_out_of_reach")
        .await
        .unwrap();
    let claims = json!({
        "role": "authenticated",
        "app_metadata": { "tenant_id": w.tenant.0.to_string(), "scopes": [SCOPE] }
    })
    .to_string();
    client
        .query_typed(
            "select set_config('request.jwt.claims', $1, true)",
            &[(&claims, Type::TEXT)],
        )
        .await
        .unwrap();
    client
        .batch_execute("set local role gnomon_writer; set local timezone = 'UTC'")
        .await
        .unwrap();
    let found = candidates(&client, w.tenant, node, "-infinity", "infinity")
        .await
        .unwrap();
    assert_eq!(found, expected);
    // The replay's merge, which skips the write path's lock and checks, so
    // that its first statement to fail is its own read of the Versions.
    client
        .batch_execute("set local role gnomon_eraser")
        .await
        .unwrap();
    let merge = client
        .query_typed(
            "select gnomon.merge_versions($1, $2, $3, false, '-infinity', 'infinity',
                                          transaction_timestamp(), true)",
            &[
                (&w.tenant.0, Type::UUID),
                (&SCOPE, Type::TEXT),
                (&node.0, Type::UUID),
            ],
        )
        .await;
    match merge {
        Err(e) => assert_eq!(e.code(), Some(&SqlState::UNDEFINED_TABLE), "{e:?}"),
        Ok(r) => panic!("the merge ran without the Version table: {r:?}"),
    }
    client.batch_execute("rollback").await.unwrap();
}

#[tokio::test]
async fn a_merge_runs_the_compute_step_once() {
    let w = World::new().await;
    let (node, _) = w.node().await;
    // A new session, so the merge's statements get custom plans, in which
    // the planner knows the arguments of the compute step. It may evaluate
    // a stable function then, to estimate the rows it gives (#583).
    let client = w.writer().await;
    client
        .batch_execute("reset role; set local track_functions = 'pl'; set local role gnomon_writer")
        .await
        .unwrap();
    client
        .query_typed(
            "select gnomon.merge_versions($1, $2, $3, false, '-infinity', 'infinity',
                                          transaction_timestamp(), false)",
            &[
                (&w.tenant.0, Type::UUID),
                (&SCOPE, Type::TEXT),
                (&node.0, Type::UUID),
            ],
        )
        .await
        .unwrap();
    let calls: Vec<(String, i64)> = client
        .query_typed(
            "select funcname::text, calls from pg_stat_xact_user_functions
             where schemaname = 'gnomon' and funcname in ('merge_versions', 'merge_candidates')
             order by funcname",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();
    assert_eq!(
        calls,
        [
            ("merge_candidates".to_owned(), 1),
            ("merge_versions".to_owned(), 1)
        ]
    );
    client.batch_execute("rollback").await.unwrap();
}
