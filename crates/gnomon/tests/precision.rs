//! Seam 1, bound precision, Refinement and the `uncertain` marker: writing a
//! Valid-time bound at a precision, reading it back, and stating a bound that
//! an earlier Version left unknown or coarse, through the Rust core's Store
//! API against real Postgres (ADR-0004, ADR-0007, ADR-0008). The adversarial
//! cases live in sql_boundary.rs.

mod support;

use gnomon::{
    AsOf, Bound, BoundChange, BoundSide, BoundStatement, EdgeId, EdgeVersion, EndOfValidity,
    EpisodeId, NewEdge, NewEpisode, NewNode, NodeId, NodeVersion, Patch, Precision, ROOT_EDGE_KIND,
    ROOT_NODE_KIND, Scope, Store, TenantId, ValidTime,
};
use jiff::{SignedDuration, Timestamp};
use serde_json::{Map, Value, json};
use support::TestDb;

const SCOPE: &str = "support";

fn at(y: i16, m: i8, d: i8, h: i64) -> Timestamp {
    support::utc(y, m, d) + SignedDuration::from_hours(h)
}

fn values(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        other => panic!("not an object: {other}"),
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

    /// A Node named `name` over `valid_time`, written by a fresh Episode.
    async fn node(&self, name: &str, valid_time: ValidTime) -> (NodeId, gnomon::WriteOutcome) {
        let ep = self.episode(at(2024, 1, 1, 0)).await;
        self.caller()
            .create_node(
                &NewNode {
                    tenant: Some(self.tenant),
                    scope: Scope::new(SCOPE),
                    kind: ROOT_NODE_KIND.to_owned(),
                },
                &Patch::new(ep, valid_time, values(json!({ "name": name }))),
            )
            .await
            .unwrap()
    }

    async fn read(&self, node: NodeId, as_of: AsOf) -> Option<NodeVersion> {
        self.caller()
            .read_node(self.tenant, node, as_of)
            .await
            .unwrap()
    }

    /// States `bound` for one side of `version`, citing a new Episode.
    async fn state(
        &self,
        node: NodeId,
        version: gnomon::VersionId,
        side: BoundSide,
        bound: Bound,
    ) -> gnomon::BoundOutcome {
        let episode = self.episode(at(2024, 6, 1, 0)).await;
        self.state_citing(episode, node, version, side, bound).await
    }

    /// States `bound` for one side of `version`, citing `episode`.
    async fn state_citing(
        &self,
        episode: EpisodeId,
        node: NodeId,
        version: gnomon::VersionId,
        side: BoundSide,
        bound: Bound,
    ) -> gnomon::BoundOutcome {
        self.caller()
            .state_bound(
                self.tenant,
                node,
                &BoundStatement {
                    episode,
                    version,
                    side,
                    bound,
                },
            )
            .await
            .unwrap()
    }
}

impl World {
    /// Ends what the Node's current Version states at `at`, citing a new
    /// Episode.
    async fn end(&self, node: NodeId, at: Bound) -> gnomon::WriteOutcome {
        let episode = self.episode(self::at(2024, 8, 1, 0)).await;
        self.caller()
            .end_node_validity(self.tenant, node, &EndOfValidity { episode, at })
            .await
            .unwrap()
    }

    /// An Edge of the root Kind between two new Nodes, holding over
    /// `valid_time`.
    async fn edge(&self, valid_time: ValidTime) -> (EdgeId, gnomon::WriteOutcome) {
        let (source, _) = self.node("Acme", ValidTime::UNKNOWN).await;
        let (target, _) = self.node("Globex", ValidTime::UNKNOWN).await;
        let episode = self.episode(at(2024, 1, 1, 0)).await;
        self.caller()
            .create_edge(
                &NewEdge {
                    tenant: Some(self.tenant),
                    scope: Scope::new(SCOPE),
                    kind: ROOT_EDGE_KIND.to_owned(),
                    source,
                    target,
                },
                &Patch::new(episode, valid_time, Map::new()),
            )
            .await
            .unwrap()
    }

    async fn end_edge(&self, edge: EdgeId, at: Bound) -> gnomon::WriteOutcome {
        let episode = self.episode(self::at(2024, 8, 1, 0)).await;
        self.caller()
            .end_edge_validity(self.tenant, edge, &EndOfValidity { episode, at })
            .await
            .unwrap()
    }

    async fn read_edge(&self, edge: EdgeId, as_of: AsOf) -> Option<EdgeVersion> {
        self.caller()
            .read_edge(self.tenant, edge, as_of)
            .await
            .unwrap()
    }

    /// A Node named "Acme" from 2020 until March 2024 and "Acme Corp" from
    /// March 2024 on, with both March bounds stated at `month`. A later
    /// Episode writes "Acme Corp", so the two Contributions meet at 1 March
    /// and the later one wins wherever they overlap.
    async fn renamed_in_march(&self) -> NodeId {
        let (node, _) = self
            .node(
                "Acme",
                ValidTime {
                    from: Bound::At(at(2020, 1, 1, 0)),
                    to: period(Precision::Month, at(2024, 3, 1, 0)),
                },
            )
            .await;
        let ep = self.episode(at(2024, 7, 1, 0)).await;
        self.caller()
            .write_node(
                self.tenant,
                node,
                &Patch::new(
                    ep,
                    ValidTime::since_bound(period(Precision::Month, at(2024, 3, 1, 0))),
                    values(json!({ "name": "Acme Corp" })),
                ),
            )
            .await
            .unwrap();
        node
    }

    /// Asserts that "Acme" holds until 15 March 2024 and "Acme Corp" from
    /// then on, and that each of those bounds reads at `day`.
    async fn assert_renamed_on_the_15th(&self, node: NodeId) {
        let before = self
            .read(node, AsOf::current(at(2024, 3, 14, 12)))
            .await
            .unwrap();
        assert_eq!(before.values["name"], "Acme");
        assert_eq!(
            before.valid_time.to,
            period(Precision::Day, at(2024, 3, 15, 0))
        );
        let after = self
            .read(node, AsOf::current(at(2024, 3, 15, 12)))
            .await
            .unwrap();
        assert_eq!(after.values["name"], "Acme Corp");
        assert_eq!(
            after.valid_time.from,
            period(Precision::Day, at(2024, 3, 15, 0))
        );
    }
}

fn period(precision: Precision, when: Timestamp) -> Bound {
    Bound::Period {
        at: when,
        precision,
    }
}

#[tokio::test]
async fn a_bound_stated_at_a_precision_is_stored_as_the_start_of_its_period_in_utc() {
    let w = World::new().await;
    let cases = [
        (Precision::Year, at(2023, 8, 17, 13), at(2023, 1, 1, 0)),
        (Precision::Month, at(2023, 8, 17, 13), at(2023, 8, 1, 0)),
        (Precision::Day, at(2023, 8, 17, 13), at(2023, 8, 17, 0)),
        (Precision::Instant, at(2023, 8, 17, 13), at(2023, 8, 17, 13)),
    ];
    for (precision, stated, start) in cases {
        let (node, _) = w
            .node("Acme", ValidTime::since_bound(period(precision, stated)))
            .await;
        let read = w
            .read(node, AsOf::current(at(2030, 1, 1, 0)))
            .await
            .expect("the Version holds in 2030");
        let expected = match precision {
            Precision::Instant => Bound::At(start),
            _ => period(precision, start),
        };
        assert_eq!(read.valid_time.from, expected, "{precision:?}");
        assert_eq!(read.valid_time.to, Bound::Unknown, "{precision:?}");
    }
}

#[tokio::test]
async fn an_unknown_start_reads_as_open_and_returns_its_precision() {
    let w = World::new().await;
    let (node, _) = w.node("Acme", ValidTime::UNKNOWN).await;
    for when in [at(1066, 10, 14, 0), at(2024, 6, 1, 0), at(2999, 1, 1, 0)] {
        let read = w
            .read(node, AsOf::current(when))
            .await
            .unwrap_or_else(|| panic!("an unknown start reads as open at {when}"));
        assert_eq!(read.valid_time, ValidTime::UNKNOWN);
        assert!(!read.uncertain, "an open bound is not imprecise");
    }
}

#[tokio::test]
async fn a_read_inside_an_imprecise_bounds_period_is_uncertain_and_a_read_outside_it_is_not() {
    let w = World::new().await;
    // "In March 2024" through "in 2026".
    let (node, _) = w
        .node(
            "Acme",
            ValidTime {
                from: period(Precision::Month, at(2024, 3, 17, 0)),
                to: period(Precision::Year, at(2026, 5, 5, 0)),
            },
        )
        .await;

    let uncertain = |v: Option<NodeVersion>| v.expect("the Version holds").uncertain;
    // Inside March 2024: the start is not pinned down.
    assert!(uncertain(
        w.read(node, AsOf::current(at(2024, 3, 1, 0))).await
    ));
    assert!(uncertain(
        w.read(node, AsOf::current(at(2024, 3, 31, 23))).await
    ));
    // From April 2024 the Version certainly holds.
    assert!(!uncertain(
        w.read(node, AsOf::current(at(2024, 4, 1, 0))).await
    ));
    assert!(!uncertain(
        w.read(node, AsOf::current(at(2025, 6, 1, 0))).await
    ));
    // Before the period there is no Version at all, certain or not.
    assert_eq!(w.read(node, AsOf::current(at(2024, 2, 28, 23))).await, None);
}

#[tokio::test]
async fn a_bound_at_the_precision_of_an_instant_is_never_uncertain() {
    let w = World::new().await;
    let (node, _) = w
        .node(
            "Acme",
            ValidTime::between(at(2024, 3, 1, 0), at(2024, 4, 1, 0)),
        )
        .await;
    for when in [at(2024, 3, 1, 0), at(2024, 3, 15, 0), at(2024, 3, 31, 23)] {
        assert!(!w.read(node, AsOf::current(when)).await.unwrap().uncertain);
    }
}

#[tokio::test]
async fn stating_an_unknown_start_is_a_refinement_that_keeps_the_old_version_readable() {
    let w = World::new().await;
    let (node, first) = w.node("Acme", ValidTime::UNKNOWN).await;
    let earlier = w
        .read(node, AsOf::current(at(2024, 3, 15, 0)))
        .await
        .unwrap();

    let outcome = w
        .state(
            node,
            first.opened[0],
            BoundSide::Start,
            period(Precision::Month, at(2024, 3, 1, 0)),
        )
        .await;
    assert_eq!(outcome.change, BoundChange::Refinement);
    assert_eq!(outcome.opened.len(), 1);

    let now = w
        .read(node, AsOf::current(at(2024, 3, 15, 0)))
        .await
        .unwrap();
    assert_eq!(now.id, outcome.opened[0]);
    assert_eq!(now.values, earlier.values);
    assert_eq!(
        now.valid_time,
        ValidTime {
            from: period(Precision::Month, at(2024, 3, 1, 0)),
            to: Bound::Unknown
        }
    );
    assert!(
        now.uncertain,
        "March 15 is inside the month the start names"
    );
    // Before the Refinement the earlier Version is still what gnomon knew:
    // it was incomplete, not wrong, and it is not rewritten.
    let known = outcome.recorded_at - SignedDuration::from_micros(1);
    let then = w
        .read(node, AsOf::at(at(2024, 3, 15, 0), known))
        .await
        .unwrap();
    assert_eq!(then.id, earlier.id);
    assert_eq!(then.valid_time, ValidTime::UNKNOWN);
    assert_eq!(then.recorded_to, Some(outcome.recorded_at));
    // And the Version before the stated start no longer holds.
    assert_eq!(w.read(node, AsOf::current(at(2024, 2, 1, 0))).await, None);
}

#[tokio::test]
async fn narrowing_a_precision_within_the_same_period_is_a_refinement() {
    let w = World::new().await;
    let (node, first) = w
        .node(
            "Acme",
            ValidTime::since_bound(period(Precision::Year, at(2024, 1, 1, 0))),
        )
        .await;
    let to_month = w
        .state(
            node,
            first.opened[0],
            BoundSide::Start,
            period(Precision::Month, at(2024, 3, 9, 0)),
        )
        .await;
    assert_eq!(to_month.change, BoundChange::Refinement);
    let to_day = w
        .state(
            node,
            to_month.opened[0],
            BoundSide::Start,
            period(Precision::Day, at(2024, 3, 14, 0)),
        )
        .await;
    assert_eq!(to_day.change, BoundChange::Refinement);
    let read = w
        .read(node, AsOf::current(at(2024, 3, 14, 12)))
        .await
        .unwrap();
    assert_eq!(
        read.valid_time.from,
        period(Precision::Day, at(2024, 3, 14, 0))
    );
    assert!(read.uncertain);
    assert!(
        !w.read(node, AsOf::current(at(2024, 3, 15, 0)))
            .await
            .unwrap()
            .uncertain
    );
}

#[tokio::test]
async fn an_end_that_was_unknown_can_be_refined_too() {
    let w = World::new().await;
    let (node, first) = w
        .node(
            "Acme",
            ValidTime::since_bound(period(Precision::Instant, at(2020, 1, 1, 0))),
        )
        .await;
    let outcome = w
        .state(
            node,
            first.opened[0],
            BoundSide::End,
            period(Precision::Year, at(2024, 6, 1, 0)),
        )
        .await;
    assert_eq!(outcome.change, BoundChange::Refinement);
    let read = w
        .read(node, AsOf::current(at(2023, 12, 31, 0)))
        .await
        .unwrap();
    assert_eq!(
        read.valid_time.to,
        period(Precision::Year, at(2024, 1, 1, 0))
    );
    assert_eq!(w.read(node, AsOf::current(at(2024, 1, 1, 0))).await, None);
}

#[tokio::test]
async fn a_bound_outside_the_earlier_period_is_recorded_as_a_correction_not_a_refinement() {
    let w = World::new().await;
    let (node, first) = w
        .node(
            "Acme",
            ValidTime::since_bound(period(Precision::Month, at(2024, 3, 1, 0))),
        )
        .await;
    // April is not within March: the source contradicts the earlier Version.
    let outcome = w
        .state(
            node,
            first.opened[0],
            BoundSide::Start,
            period(Precision::Day, at(2024, 4, 2, 0)),
        )
        .await;
    assert_eq!(outcome.change, BoundChange::Correction);
    assert_eq!(outcome.opened.len(), 1);

    // The wrong Version stays readable as-of before the Correction.
    let known = outcome.recorded_at - SignedDuration::from_micros(1);
    let wrong = w
        .read(node, AsOf::at(at(2024, 3, 15, 0), known))
        .await
        .expect("the earlier belief is still readable");
    assert_eq!(wrong.id, first.opened[0]);
    assert_eq!(
        wrong.valid_time.from,
        period(Precision::Month, at(2024, 3, 1, 0))
    );
    assert_eq!(w.read(node, AsOf::current(at(2024, 3, 15, 0))).await, None);
    let now = w
        .read(node, AsOf::current(at(2024, 4, 2, 0)))
        .await
        .unwrap();
    assert_eq!(
        now.valid_time.from,
        period(Precision::Day, at(2024, 4, 2, 0))
    );

    // A coarser statement is no narrowing either.
    let coarser = w
        .state(
            node,
            now.id,
            BoundSide::Start,
            period(Precision::Year, at(2024, 1, 1, 0)),
        )
        .await;
    assert_eq!(coarser.change, BoundChange::Correction);
}

#[tokio::test]
async fn restating_the_same_bound_is_unchanged() {
    let w = World::new().await;
    let (node, first) = w
        .node(
            "Acme",
            ValidTime::since_bound(period(Precision::Month, at(2024, 3, 1, 0))),
        )
        .await;
    let outcome = w
        .state(
            node,
            first.opened[0],
            BoundSide::Start,
            period(Precision::Month, at(2024, 3, 20, 0)),
        )
        .await;
    assert_eq!(outcome.change, BoundChange::Unchanged);
    assert!(outcome.opened.is_empty());
    let read = w
        .read(node, AsOf::current(at(2024, 5, 1, 0)))
        .await
        .unwrap();
    assert_eq!(read.id, first.opened[0]);
}

#[tokio::test]
async fn a_later_write_to_the_node_keeps_a_refined_bound() {
    let w = World::new().await;
    let (node, first) = w.node("Acme", ValidTime::UNKNOWN).await;
    w.state(
        node,
        first.opened[0],
        BoundSide::Start,
        period(Precision::Month, at(2024, 3, 1, 0)),
    )
    .await;
    // Another Episode states a second property over a window inside it.
    let ep = w.episode(at(2024, 7, 1, 0)).await;
    w.caller()
        .write_node(
            w.tenant,
            node,
            &Patch::new(
                ep,
                ValidTime::between(at(2024, 5, 1, 0), at(2024, 6, 1, 0)),
                values(json!({ "aliases": ["ACME"] })),
            ),
        )
        .await
        .unwrap();
    let before = w
        .read(node, AsOf::current(at(2024, 4, 1, 0)))
        .await
        .unwrap();
    assert_eq!(
        before.valid_time.from,
        period(Precision::Month, at(2024, 3, 1, 0))
    );
    assert_eq!(w.read(node, AsOf::current(at(2024, 2, 1, 0))).await, None);
}

#[tokio::test]
async fn a_statement_that_would_empty_the_valid_time_is_refused() {
    let w = World::new().await;
    let (node, first) = w
        .node(
            "Acme",
            ValidTime::between(at(2024, 3, 1, 0), at(2024, 4, 1, 0)),
        )
        .await;
    let ep = w.episode(at(2024, 6, 1, 0)).await;
    let err = w
        .caller()
        .state_bound(
            w.tenant,
            node,
            &BoundStatement {
                episode: ep,
                version: first.opened[0],
                side: BoundSide::Start,
                bound: period(Precision::Year, at(2025, 1, 1, 0)),
            },
        )
        .await
        .unwrap_err();
    match err {
        gnomon::Error::InvalidWrite(m) => assert!(m.contains("is empty"), "{m}"),
        other => panic!("expected a refused write, got {other:?}"),
    }
}

// A Version's bound takes the precision of what ends or begins there (#94).

#[tokio::test]
async fn an_end_of_validity_gives_the_ended_version_an_end_at_its_precision() {
    for (precision, stated, start) in [
        (Precision::Year, at(2024, 7, 9, 0), at(2024, 1, 1, 0)),
        (Precision::Month, at(2024, 3, 9, 0), at(2024, 3, 1, 0)),
        (Precision::Day, at(2024, 3, 9, 15), at(2024, 3, 9, 0)),
    ] {
        let w = World::new().await;
        let (node, _) = w.node("Acme", ValidTime::since(at(2020, 1, 1, 0))).await;
        w.end(node, period(precision, stated)).await;
        let ended = w
            .read(node, AsOf::current(at(2023, 6, 1, 0)))
            .await
            .unwrap();
        assert_eq!(
            ended.valid_time.to,
            period(precision, start),
            "{precision:?}"
        );
        assert_eq!(w.read(node, AsOf::current(start)).await, None);
    }
}

#[tokio::test]
async fn an_end_of_validity_of_an_edge_gives_the_ended_version_an_end_at_its_precision() {
    for (precision, stated, start) in [
        (Precision::Year, at(2024, 7, 9, 0), at(2024, 1, 1, 0)),
        (Precision::Month, at(2024, 3, 9, 0), at(2024, 3, 1, 0)),
        (Precision::Day, at(2024, 3, 9, 15), at(2024, 3, 9, 0)),
    ] {
        let w = World::new().await;
        let (edge, _) = w.edge(ValidTime::since(at(2020, 1, 1, 0))).await;
        w.end_edge(edge, period(precision, stated)).await;
        let ended = w
            .read_edge(edge, AsOf::current(at(2023, 6, 1, 0)))
            .await
            .unwrap();
        assert_eq!(
            ended.valid_time.to,
            period(precision, start),
            "{precision:?}"
        );
        assert_eq!(w.read_edge(edge, AsOf::current(start)).await, None);
    }
}

#[tokio::test]
async fn a_later_value_from_a_period_ends_the_earlier_version_at_that_precision() {
    let w = World::new().await;
    let (node, _) = w.node("Acme", ValidTime::since(at(2020, 1, 1, 0))).await;
    let ep = w.episode(at(2024, 7, 1, 0)).await;
    w.caller()
        .write_node(
            w.tenant,
            node,
            &Patch::new(
                ep,
                ValidTime::since_bound(period(Precision::Month, at(2024, 3, 9, 0))),
                values(json!({ "name": "Acme Corp" })),
            ),
        )
        .await
        .unwrap();
    let earlier = w
        .read(node, AsOf::current(at(2023, 6, 1, 0)))
        .await
        .unwrap();
    assert_eq!(
        earlier.valid_time.to,
        period(Precision::Month, at(2024, 3, 1, 0))
    );
}

#[tokio::test]
async fn a_value_written_inside_a_version_cuts_both_neighbours_at_its_own_precisions() {
    let w = World::new().await;
    let (node, _) = w.node("Acme", ValidTime::since(at(2020, 1, 1, 0))).await;
    let ep = w.episode(at(2024, 7, 1, 0)).await;
    w.caller()
        .write_node(
            w.tenant,
            node,
            &Patch::new(
                ep,
                ValidTime {
                    from: period(Precision::Year, at(2022, 1, 1, 0)),
                    to: period(Precision::Month, at(2023, 5, 1, 0)),
                },
                values(json!({ "name": "Acme Corp" })),
            ),
        )
        .await
        .unwrap();
    let before = w
        .read(node, AsOf::current(at(2021, 6, 1, 0)))
        .await
        .unwrap();
    assert_eq!(
        before.valid_time.to,
        period(Precision::Year, at(2022, 1, 1, 0))
    );
    let after = w
        .read(node, AsOf::current(at(2023, 5, 9, 0)))
        .await
        .unwrap();
    assert_eq!(after.values["name"], "Acme");
    assert_eq!(
        after.valid_time.from,
        period(Precision::Month, at(2023, 5, 1, 0))
    );
    // A read inside the start period that now keeps its precision is
    // uncertain, and one past it is not.
    assert!(after.uncertain);
    assert!(
        !w.read(node, AsOf::current(at(2023, 6, 1, 0)))
            .await
            .unwrap()
            .uncertain
    );
}

#[tokio::test]
async fn the_end_an_end_of_validity_gave_can_be_refined_within_its_period() {
    let w = World::new().await;
    let (node, _) = w.node("Acme", ValidTime::since(at(2020, 1, 1, 0))).await;
    w.end(node, period(Precision::Month, at(2024, 3, 1, 0)))
        .await;
    let ended = w
        .read(node, AsOf::current(at(2023, 6, 1, 0)))
        .await
        .unwrap();
    let outcome = w
        .state(
            node,
            ended.id,
            BoundSide::End,
            period(Precision::Day, at(2024, 3, 15, 0)),
        )
        .await;
    assert_eq!(outcome.change, BoundChange::Refinement);
    let refined = w
        .read(node, AsOf::current(at(2024, 3, 14, 12)))
        .await
        .unwrap();
    assert_eq!(refined.values["name"], "Acme");
    assert_eq!(
        refined.valid_time.to,
        period(Precision::Day, at(2024, 3, 15, 0))
    );
    assert_eq!(w.read(node, AsOf::current(at(2024, 3, 15, 0))).await, None);
}

#[tokio::test]
async fn a_start_a_cut_gave_can_be_refined_within_its_period() {
    let w = World::new().await;
    let (node, _) = w.node("Acme", ValidTime::since(at(2020, 1, 1, 0))).await;
    let ep = w.episode(at(2024, 7, 1, 0)).await;
    w.caller()
        .write_node(
            w.tenant,
            node,
            &Patch::new(
                ep,
                ValidTime {
                    from: period(Precision::Year, at(2022, 1, 1, 0)),
                    to: period(Precision::Month, at(2023, 5, 1, 0)),
                },
                values(json!({ "name": "Acme Corp" })),
            ),
        )
        .await
        .unwrap();
    let after = w
        .read(node, AsOf::current(at(2023, 6, 1, 0)))
        .await
        .unwrap();
    let outcome = w
        .state(
            node,
            after.id,
            BoundSide::Start,
            period(Precision::Day, at(2023, 5, 20, 0)),
        )
        .await;
    assert_eq!(outcome.change, BoundChange::Refinement);
    let inside = w
        .read(node, AsOf::current(at(2023, 5, 19, 12)))
        .await
        .unwrap();
    assert_eq!(inside.values["name"], "Acme Corp");
    assert_eq!(
        inside.valid_time.to,
        period(Precision::Day, at(2023, 5, 20, 0))
    );
    let refined = w
        .read(node, AsOf::current(at(2023, 5, 20, 12)))
        .await
        .unwrap();
    assert_eq!(refined.values["name"], "Acme");
    assert_eq!(
        refined.valid_time.from,
        period(Precision::Day, at(2023, 5, 20, 0))
    );
    assert!(refined.uncertain);
}

#[tokio::test]
async fn refining_an_end_where_two_contributions_meet_moves_the_end_and_the_neighbours_start() {
    let w = World::new().await;
    let node = w.renamed_in_march().await;
    let ended = w
        .read(node, AsOf::current(at(2023, 6, 1, 0)))
        .await
        .unwrap();
    assert_eq!(
        ended.valid_time.to,
        period(Precision::Month, at(2024, 3, 1, 0))
    );
    let outcome = w
        .state(
            node,
            ended.id,
            BoundSide::End,
            period(Precision::Day, at(2024, 3, 15, 0)),
        )
        .await;
    assert_eq!(outcome.change, BoundChange::Refinement);
    w.assert_renamed_on_the_15th(node).await;
}

#[tokio::test]
async fn refining_a_start_where_two_contributions_meet_moves_the_start_and_the_neighbours_end() {
    let w = World::new().await;
    let node = w.renamed_in_march().await;
    let begun = w
        .read(node, AsOf::current(at(2024, 6, 1, 0)))
        .await
        .unwrap();
    assert_eq!(
        begun.valid_time.from,
        period(Precision::Month, at(2024, 3, 1, 0))
    );
    let outcome = w
        .state(
            node,
            begun.id,
            BoundSide::Start,
            period(Precision::Day, at(2024, 3, 15, 0)),
        )
        .await;
    assert_eq!(outcome.change, BoundChange::Refinement);
    w.assert_renamed_on_the_15th(node).await;
}

#[tokio::test]
async fn the_end_an_end_of_validity_gave_an_edge_can_be_refined_within_its_period() {
    let w = World::new().await;
    let (edge, _) = w.edge(ValidTime::since(at(2020, 1, 1, 0))).await;
    w.end_edge(edge, period(Precision::Year, at(2024, 1, 1, 0)))
        .await;
    let ended = w
        .read_edge(edge, AsOf::current(at(2023, 6, 1, 0)))
        .await
        .unwrap();
    let episode = w.episode(at(2024, 9, 1, 0)).await;
    let outcome = w
        .caller()
        .state_edge_bound(
            w.tenant,
            edge,
            &BoundStatement {
                episode,
                version: ended.id,
                side: BoundSide::End,
                bound: period(Precision::Month, at(2024, 4, 1, 0)),
            },
        )
        .await
        .unwrap();
    assert_eq!(outcome.change, BoundChange::Refinement);
    let refined = w
        .read_edge(edge, AsOf::current(at(2024, 3, 15, 0)))
        .await
        .unwrap();
    assert_eq!(
        refined.valid_time.to,
        period(Precision::Month, at(2024, 4, 1, 0))
    );
    assert_eq!(
        w.read_edge(edge, AsOf::current(at(2024, 4, 1, 0))).await,
        None
    );
}

#[tokio::test]
async fn erasing_an_unrelated_episode_keeps_the_precisions_of_cuts_and_ends() {
    let w = World::new().await;
    w.db.grant_erasure("gnomon_worker").await;
    let (node, _) = w.node("Acme", ValidTime::since(at(2020, 1, 1, 0))).await;
    // An unrelated Episode takes part in the history before the cut and the
    // end, so its Erasure replays both.
    let unrelated = w.episode(at(2024, 2, 1, 0)).await;
    w.caller()
        .write_node(
            w.tenant,
            node,
            &Patch::new(
                unrelated,
                ValidTime::since(at(2021, 1, 1, 0)),
                values(json!({ "aliases": ["ACME"] })),
            ),
        )
        .await
        .unwrap();
    let ep = w.episode(at(2024, 7, 1, 0)).await;
    w.caller()
        .write_node(
            w.tenant,
            node,
            &Patch::new(
                ep,
                ValidTime {
                    from: period(Precision::Year, at(2022, 1, 1, 0)),
                    to: period(Precision::Month, at(2023, 5, 1, 0)),
                },
                values(json!({ "name": "Acme Corp" })),
            ),
        )
        .await
        .unwrap();
    w.end(node, period(Precision::Month, at(2024, 3, 1, 0)))
        .await;

    w.caller().erase_episode(w.tenant, unrelated).await.unwrap();

    let before = w
        .read(node, AsOf::current(at(2021, 6, 1, 0)))
        .await
        .unwrap();
    assert!(!before.values.contains_key("aliases"));
    assert_eq!(
        before.valid_time.to,
        period(Precision::Year, at(2022, 1, 1, 0))
    );
    let after = w
        .read(node, AsOf::current(at(2023, 6, 1, 0)))
        .await
        .unwrap();
    assert_eq!(after.values["name"], "Acme");
    assert_eq!(
        after.valid_time.from,
        period(Precision::Month, at(2023, 5, 1, 0))
    );
    assert_eq!(
        after.valid_time.to,
        period(Precision::Month, at(2024, 3, 1, 0))
    );
    assert_eq!(w.read(node, AsOf::current(at(2024, 3, 1, 0))).await, None);
}

#[tokio::test]
async fn a_bound_a_retracted_episode_stated_does_not_hide_the_bound_the_version_has() {
    let w = World::new().await;
    let (node, _) = w
        .node(
            "Acme",
            ValidTime {
                from: Bound::At(at(2020, 1, 1, 0)),
                to: period(Precision::Month, at(2024, 3, 1, 0)),
            },
        )
        .await;
    let version = w
        .read(node, AsOf::current(at(2023, 6, 1, 0)))
        .await
        .unwrap();
    // An Episode states the end as 15 March and is then retracted, so the
    // Version ends at March again.
    let retracted = w.episode(at(2024, 6, 1, 0)).await;
    let stated_then_retracted = w
        .state_citing(
            retracted,
            node,
            version.id,
            BoundSide::End,
            period(Precision::Day, at(2024, 3, 15, 0)),
        )
        .await;
    w.caller()
        .retract_episode(w.tenant, retracted)
        .await
        .unwrap();
    let restored = w
        .read(node, AsOf::current(at(2023, 6, 1, 0)))
        .await
        .unwrap();
    assert_eq!(stated_then_retracted.change, BoundChange::Refinement);
    assert_eq!(
        restored.valid_time.to,
        period(Precision::Month, at(2024, 3, 1, 0))
    );

    let outcome = w
        .state(
            node,
            restored.id,
            BoundSide::End,
            period(Precision::Day, at(2024, 3, 20, 0)),
        )
        .await;

    assert_eq!(outcome.change, BoundChange::Refinement);
    let refined = w
        .read(node, AsOf::current(at(2024, 3, 19, 12)))
        .await
        .unwrap();
    assert_eq!(refined.values["name"], "Acme");
    assert_eq!(
        refined.valid_time.to,
        period(Precision::Day, at(2024, 3, 20, 0))
    );
    assert_eq!(w.read(node, AsOf::current(at(2024, 3, 20, 0))).await, None);
}

#[tokio::test]
async fn refining_where_two_contributions_meet_leaves_out_a_retracted_episodes_correction() {
    let w = World::new().await;
    let node = w.renamed_in_march().await;
    // A Correction from March to 10 March, from an Episode older than the
    // rename, so it loses to the rename, and its Episode is then retracted.
    // It begins where the two Versions meet, and its 10 March end is before
    // the bound stated below.
    let retracted = w.episode(at(2024, 6, 15, 0)).await;
    w.caller()
        .correct_node(
            w.tenant,
            node,
            &Patch::new(
                retracted,
                ValidTime {
                    from: period(Precision::Month, at(2024, 3, 1, 0)),
                    to: period(Precision::Day, at(2024, 3, 10, 0)),
                },
                values(json!({ "name": "Acme Inc" })),
            ),
        )
        .await
        .unwrap();
    w.caller()
        .retract_episode(w.tenant, retracted)
        .await
        .unwrap();
    let ended = w
        .read(node, AsOf::current(at(2023, 6, 1, 0)))
        .await
        .unwrap();
    assert_eq!(
        ended.valid_time.to,
        period(Precision::Month, at(2024, 3, 1, 0))
    );

    let outcome = w
        .state(
            node,
            ended.id,
            BoundSide::End,
            period(Precision::Day, at(2024, 3, 15, 0)),
        )
        .await;

    assert_eq!(outcome.change, BoundChange::Refinement);
    w.assert_renamed_on_the_15th(node).await;
}

// The bound statement insert check reads a Contribution's bound as the
// merge does, leaving out the bound statements of a retracted Episode
// (#181).

#[tokio::test]
async fn a_live_episode_can_state_the_bound_a_retracted_episode_stated() {
    let w = World::new().await;
    let (node, _) = w
        .node(
            "Acme",
            ValidTime {
                from: Bound::At(at(2020, 1, 1, 0)),
                to: period(Precision::Month, at(2024, 3, 1, 0)),
            },
        )
        .await;
    let version = w
        .read(node, AsOf::current(at(2023, 6, 1, 0)))
        .await
        .unwrap();
    // An Episode states the end as 15 March and is then retracted, so the
    // Version ends at March again.
    let retracted = w.episode(at(2024, 6, 1, 0)).await;
    w.state_citing(
        retracted,
        node,
        version.id,
        BoundSide::End,
        period(Precision::Day, at(2024, 3, 15, 0)),
    )
    .await;
    w.caller()
        .retract_episode(w.tenant, retracted)
        .await
        .unwrap();
    let restored = w
        .read(node, AsOf::current(at(2023, 6, 1, 0)))
        .await
        .unwrap();
    assert_eq!(
        restored.valid_time.to,
        period(Precision::Month, at(2024, 3, 1, 0))
    );

    let outcome = w
        .state(
            node,
            restored.id,
            BoundSide::End,
            period(Precision::Day, at(2024, 3, 15, 0)),
        )
        .await;

    assert_eq!(outcome.change, BoundChange::Refinement);
    let refined = w
        .read(node, AsOf::current(at(2024, 3, 14, 12)))
        .await
        .unwrap();
    assert_eq!(
        refined.valid_time.to,
        period(Precision::Day, at(2024, 3, 15, 0))
    );
    assert_eq!(w.read(node, AsOf::current(at(2024, 3, 15, 0))).await, None);
}

#[tokio::test]
async fn a_live_episode_can_state_the_bound_a_retracted_episode_stated_of_an_edge() {
    let w = World::new().await;
    let (edge, _) = w
        .edge(ValidTime {
            from: Bound::At(at(2020, 1, 1, 0)),
            to: period(Precision::Month, at(2024, 3, 1, 0)),
        })
        .await;
    let state_end_on_the_15th = |episode, version| {
        let caller = w.caller();
        async move {
            caller
                .state_edge_bound(
                    w.tenant,
                    edge,
                    &BoundStatement {
                        episode,
                        version,
                        side: BoundSide::End,
                        bound: period(Precision::Day, at(2024, 3, 15, 0)),
                    },
                )
                .await
                .unwrap()
        }
    };
    let version = w
        .read_edge(edge, AsOf::current(at(2023, 6, 1, 0)))
        .await
        .unwrap();
    // An Episode states the end as 15 March and is then retracted, so the
    // Edge holds until March again.
    let retracted = w.episode(at(2024, 6, 1, 0)).await;
    state_end_on_the_15th(retracted, version.id).await;
    w.caller()
        .retract_episode(w.tenant, retracted)
        .await
        .unwrap();
    let restored = w
        .read_edge(edge, AsOf::current(at(2023, 6, 1, 0)))
        .await
        .unwrap();
    assert_eq!(
        restored.valid_time.to,
        period(Precision::Month, at(2024, 3, 1, 0))
    );

    let live = w.episode(at(2024, 9, 1, 0)).await;
    let outcome = state_end_on_the_15th(live, restored.id).await;

    assert_eq!(outcome.change, BoundChange::Refinement);
    let refined = w
        .read_edge(edge, AsOf::current(at(2024, 3, 14, 12)))
        .await
        .unwrap();
    assert_eq!(
        refined.valid_time.to,
        period(Precision::Day, at(2024, 3, 15, 0))
    );
    assert_eq!(
        w.read_edge(edge, AsOf::current(at(2024, 3, 15, 0))).await,
        None
    );
}

// The empty-Valid-time refusal reads the other bound through the same
// function, `gnomon.contribution_bound`, for a Node and for an Edge alike,
// so the Node case covers both.
#[tokio::test]
async fn a_start_a_retracted_episode_stated_does_not_make_a_new_end_empty() {
    let w = World::new().await;
    let (node, _) = w
        .node(
            "Acme",
            ValidTime {
                from: Bound::At(at(2020, 1, 1, 0)),
                to: period(Precision::Month, at(2024, 3, 1, 0)),
            },
        )
        .await;
    let version = w
        .read(node, AsOf::current(at(2023, 6, 1, 0)))
        .await
        .unwrap();
    // An Episode corrects the start to 1 February 2024 and is then
    // retracted, so the Version starts in 2020 again.
    let retracted = w.episode(at(2024, 6, 1, 0)).await;
    let moved = w
        .state_citing(
            retracted,
            node,
            version.id,
            BoundSide::Start,
            Bound::At(at(2024, 2, 1, 0)),
        )
        .await;
    assert_eq!(moved.change, BoundChange::Correction);
    w.caller()
        .retract_episode(w.tenant, retracted)
        .await
        .unwrap();
    let restored = w
        .read(node, AsOf::current(at(2023, 6, 1, 0)))
        .await
        .unwrap();
    assert_eq!(restored.valid_time.from, Bound::At(at(2020, 1, 1, 0)));

    // An end on 1 January 2023 is before the retracted start but after the
    // start the Version has.
    let outcome = w
        .state(
            node,
            restored.id,
            BoundSide::End,
            period(Precision::Day, at(2023, 1, 1, 0)),
        )
        .await;

    assert_eq!(outcome.change, BoundChange::Correction);
    let corrected = w
        .read(node, AsOf::current(at(2022, 6, 1, 0)))
        .await
        .unwrap();
    assert_eq!(corrected.valid_time.from, Bound::At(at(2020, 1, 1, 0)));
    assert_eq!(
        corrected.valid_time.to,
        period(Precision::Day, at(2023, 1, 1, 0))
    );
    assert_eq!(w.read(node, AsOf::current(at(2023, 6, 1, 0))).await, None);
}
