//! Seam 1, bound precision, Refinement and the `uncertain` marker: writing a
//! Valid-time bound at a precision, reading it back, and stating a bound that
//! an earlier Version left unknown or coarse, through the Rust core's Store
//! API against real Postgres (ADR-0004, ADR-0007, ADR-0008). The adversarial
//! cases live in sql_boundary.rs.

#![allow(clippy::unwrap_used)]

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
async fn a_finer_bound_at_the_start_of_the_earlier_period_refines_it_and_one_at_its_end_corrects_it()
 {
    let w = World::new().await;
    // Several Nodes and Edges in the Tenant, so each statement must find its
    // own Node's or Edge's Kind among them.
    let mut ends = Vec::new();
    for name in ["Acme", "Initech"] {
        let (node, _) = w.node(name, ValidTime::since(at(2020, 1, 1, 0))).await;
        w.end(node, period(Precision::Year, at(2024, 6, 1, 0)))
            .await;
        let ended = w
            .read(node, AsOf::current(at(2023, 6, 1, 0)))
            .await
            .unwrap();
        ends.push((node, ended.id));
    }
    w.edge(ValidTime::since(at(2020, 1, 1, 0))).await;
    let (edge, _) = w.edge(ValidTime::since(at(2020, 1, 1, 0))).await;
    w.end_edge(edge, period(Precision::Year, at(2024, 6, 1, 0)))
        .await;

    // Each end reads as the year 2024. A month at the year's first instant
    // narrows it.
    let (node, version) = ends[0];
    let outcome = w
        .state(
            node,
            version,
            BoundSide::End,
            period(Precision::Month, at(2024, 1, 1, 0)),
        )
        .await;
    assert_eq!(outcome.change, BoundChange::Refinement);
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
                bound: period(Precision::Month, at(2024, 1, 1, 0)),
            },
        )
        .await
        .unwrap();
    assert_eq!(outcome.change, BoundChange::Refinement);

    // A month at the instant the year ends is outside it.
    let (node, version) = ends[1];
    let outcome = w
        .state(
            node,
            version,
            BoundSide::End,
            period(Precision::Month, at(2025, 1, 1, 0)),
        )
        .await;
    assert_eq!(outcome.change, BoundChange::Correction);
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
async fn a_statement_that_would_empty_the_version_is_refused_even_when_its_contribution_runs_past_it()
 {
    let w = World::new().await;
    let (a, b, d) = (at(2024, 1, 1, 0), at(2024, 2, 1, 0), at(2024, 4, 1, 0));
    let rename = async |node, vt| {
        let later = w.episode(at(2024, 2, 1, 0)).await;
        w.caller()
            .write_node(
                w.tenant,
                node,
                &Patch::new(later, vt, values(json!({ "name": "renamed" }))),
            )
            .await
            .unwrap();
    };
    let refused = async |node, version, side| {
        let episode = w.episode(at(2024, 6, 1, 0)).await;
        let e = w
            .caller()
            .state_bound(
                w.tenant,
                node,
                &BoundStatement {
                    episode,
                    version,
                    side,
                    bound: Bound::At(b),
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(&e, gnomon::Error::InvalidWrite(m) if m.ends_with("is empty")),
            "{side:?}: {e}"
        );
    };

    // Each case's Version is [a, b) or [b, d), cut from a Contribution over
    // [a, d) by a later one, so moving its start or end to b would leave the
    // Contribution a Valid time but the Version none.
    let (node, _) = w.node("first", ValidTime::between(a, d)).await;
    rename(node, ValidTime::between(b, d)).await;
    let cut = w.read(node, AsOf::current(a)).await.unwrap();
    assert_eq!(cut.valid_time.to, Bound::At(b));
    refused(node, cut.id, BoundSide::Start).await;

    let (node, _) = w.node("first", ValidTime::between(a, d)).await;
    rename(node, ValidTime::between(a, b)).await;
    let cut = w.read(node, AsOf::current(b)).await.unwrap();
    assert_eq!(cut.valid_time.from, Bound::At(b));
    refused(node, cut.id, BoundSide::End).await;
}

#[tokio::test]
async fn a_bound_statement_in_a_transaction_that_a_later_bound_statement_or_episode_retraction_overtook_is_refused_and_runs_again()
 {
    // Each statement below names the current Version after another
    // transaction wrote the Node and committed, while this one was open.
    // This one reads the bounds as they stood when it started, so it would
    // judge the statement against bounds that no longer hold. It is refused
    // as overtaken, before any Version or bound is checked, so the caller
    // runs it again and judges it on what the other transaction left (#266,
    // ADR-0026). Run again as a fresh call, each statement holds.
    let w = World::new().await;
    let state_in = async |tx: &mut gnomon::Transaction, node, version, to| {
        let episode = w.episode(at(2024, 6, 1, 0)).await;
        tx.state_bound(
            node,
            &BoundStatement {
                episode,
                version,
                side: BoundSide::End,
                bound: Bound::At(to),
            },
        )
        .await
    };
    let current = async |node| {
        w.read(node, AsOf::current(at(2024, 1, 15, 0)))
            .await
            .unwrap()
            .id
    };
    // Runs the statement again as a fresh call, and returns the Valid time of
    // the Version that holds at `valid_at` after it.
    let again = async |node, side, bound, valid_at| {
        w.state(node, current(node).await, side, bound).await;
        w.read(node, AsOf::current(valid_at))
            .await
            .unwrap()
            .valid_time
    };
    let caller = w.caller();

    // A statement another transaction commits after this one started.
    let (node, _) = w
        .node(
            "Acme",
            ValidTime::between(at(2024, 1, 1, 0), at(2024, 4, 1, 0)),
        )
        .await;
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    w.state(
        node,
        current(node).await,
        BoundSide::End,
        Bound::At(at(2024, 3, 1, 0)),
    )
    .await;
    let r = state_in(&mut tx, node, current(node).await, at(2024, 2, 1, 0)).await;
    assert_overtaken(r);
    drop(tx);
    let feb = Bound::At(at(2024, 2, 1, 0));
    assert_eq!(
        again(node, BoundSide::End, feb, at(2024, 1, 15, 0))
            .await
            .to,
        feb
    );

    // An Episode Retraction of the Episode of a statement, committed after
    // this transaction started.
    let (node, _) = w
        .node(
            "Initech",
            ValidTime::between(at(2024, 1, 1, 0), at(2024, 4, 1, 0)),
        )
        .await;
    let episode = w.episode(at(2024, 6, 1, 0)).await;
    w.state_citing(
        episode,
        node,
        current(node).await,
        BoundSide::End,
        Bound::At(at(2024, 3, 1, 0)),
    )
    .await;
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    w.caller().retract_episode(w.tenant, episode).await.unwrap();
    let r = state_in(&mut tx, node, current(node).await, at(2024, 2, 1, 0)).await;
    assert_overtaken(r);
    drop(tx);
    let feb = Bound::At(at(2024, 2, 1, 0));
    assert_eq!(
        again(node, BoundSide::End, feb, at(2024, 1, 15, 0))
            .await
            .to,
        feb
    );

    // An Episode Retraction of the Episode of an End of validity, committed
    // after this transaction started.
    let (node, _) = w.node("Globex", ValidTime::since(at(2024, 1, 1, 0))).await;
    let ender = w.episode(at(2024, 8, 1, 0)).await;
    w.caller()
        .end_node_validity(
            w.tenant,
            node,
            &EndOfValidity {
                episode: ender,
                at: Bound::At(at(2024, 4, 1, 0)),
            },
        )
        .await
        .unwrap();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    w.caller().retract_episode(w.tenant, ender).await.unwrap();
    let r = state_in(&mut tx, node, current(node).await, at(2024, 2, 1, 0)).await;
    assert_overtaken(r);
    drop(tx);
    let feb = Bound::At(at(2024, 2, 1, 0));
    assert_eq!(
        again(node, BoundSide::End, feb, at(2024, 1, 15, 0))
            .await
            .to,
        feb
    );

    // A start moved past the end a statement gave, where another
    // transaction retracted the statement's Episode after this one started.
    // At the start of this transaction the end still counted, so the start
    // would have emptied the Contribution.
    let (node, first) = w
        .node(
            "Hooli",
            ValidTime::between(at(2024, 1, 1, 0), at(2024, 4, 1, 0)),
        )
        .await;
    let episode = w.episode(at(2024, 6, 1, 0)).await;
    w.state_citing(
        episode,
        node,
        first.opened[0],
        BoundSide::End,
        Bound::At(at(2024, 2, 1, 0)),
    )
    .await;
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    w.caller().retract_episode(w.tenant, episode).await.unwrap();
    let statement = w.episode(at(2024, 6, 1, 0)).await;
    let r = tx
        .state_bound(
            node,
            &BoundStatement {
                episode: statement,
                version: current(node).await,
                side: BoundSide::Start,
                bound: Bound::At(at(2024, 3, 1, 0)),
            },
        )
        .await;
    assert_overtaken(r);
    drop(tx);
    let march = Bound::At(at(2024, 3, 1, 0));
    assert_eq!(
        again(node, BoundSide::Start, march, at(2024, 3, 15, 0))
            .await
            .from,
        march
    );
}

/// The call was refused as the merge refuses a transaction that a later
/// one overtook: a conflict the caller runs again, with SQLSTATE 40001.
fn assert_overtaken<T: std::fmt::Debug>(r: Result<T, gnomon::Error>) {
    let e = r.unwrap_err();
    let gnomon::Error::Conflict(pg) = &e else {
        panic!("not a conflict: {e:?}")
    };
    assert!(e.can_run_again(), "{e:?}");
    assert_eq!(e.sqlstate().map(|c| c.code()), Some("40001"), "{e:?}");
    let message = pg.as_db_error().map(|d| d.message()).unwrap_or_default();
    assert!(
        message.contains("a later transaction wrote") && message.contains("retry the write"),
        "{message}"
    );
}

#[tokio::test]
async fn a_retract_episode_counts_for_later_statements_in_its_transaction_and_after() {
    let w = World::new().await;
    let caller = w.caller();
    let state_in = async |tx: &mut gnomon::Transaction, node, to| {
        let version = tx
            .read_node(node, AsOf::current(at(2024, 1, 15, 0)))
            .await
            .unwrap()
            .unwrap()
            .id;
        let episode = w.episode(at(2024, 6, 1, 0)).await;
        tx.state_bound(
            node,
            &BoundStatement {
                episode,
                version,
                side: BoundSide::End,
                bound: Bound::At(to),
            },
        )
        .await
        .unwrap()
    };

    // The retracted Episode's bound statement no longer gives the end, so
    // stating the end it named is a change.
    let (node, first) = w
        .node(
            "Acme",
            ValidTime::between(at(2024, 1, 1, 0), at(2024, 4, 1, 0)),
        )
        .await;
    let episode = w.episode(at(2024, 6, 1, 0)).await;
    w.state_citing(
        episode,
        node,
        first.opened[0],
        BoundSide::End,
        Bound::At(at(2024, 3, 1, 0)),
    )
    .await;
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    tx.retract_episode(episode).await.unwrap();
    let outcome = state_in(&mut tx, node, at(2024, 3, 1, 0)).await;
    assert_eq!(outcome.change, BoundChange::Correction);
    tx.commit().await.unwrap();
    assert_eq!(w.read(node, AsOf::current(at(2024, 3, 15, 0))).await, None);

    // Nor does the retracted Episode's End of validity.
    let (node, _) = w.node("Initech", ValidTime::since(at(2024, 1, 1, 0))).await;
    let ender = w.episode(at(2024, 8, 1, 0)).await;
    w.caller()
        .end_node_validity(
            w.tenant,
            node,
            &EndOfValidity {
                episode: ender,
                at: Bound::At(at(2024, 4, 1, 0)),
            },
        )
        .await
        .unwrap();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    tx.retract_episode(ender).await.unwrap();
    // The end is unknown again, so stating one is a Refinement, and one
    // before the End of validity's April start is no concern of it.
    let outcome = state_in(&mut tx, node, at(2024, 3, 1, 0)).await;
    assert_eq!(outcome.change, BoundChange::Refinement);
    tx.commit().await.unwrap();
    assert_eq!(w.read(node, AsOf::current(at(2024, 3, 15, 0))).await, None);
}

#[tokio::test]
async fn a_bound_stated_again_in_its_transaction_is_judged_against_the_first_statement() {
    // A transaction moves a Version's end, then states the end back where
    // the Contribution gave it. The second statement is judged against the
    // first, which this transaction recorded, so it is a Correction and not
    // the bound the Contribution already has.
    let w = World::new().await;
    let (node, _) = w
        .node(
            "Acme",
            ValidTime::between(at(2024, 1, 1, 0), at(2024, 4, 1, 0)),
        )
        .await;
    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    let state_end = async |tx: &mut gnomon::Transaction, to| {
        let version = tx
            .read_node(node, AsOf::current(at(2024, 1, 15, 0)))
            .await
            .unwrap()
            .unwrap()
            .id;
        let episode = w.episode(at(2024, 6, 1, 0)).await;
        tx.state_bound(
            node,
            &BoundStatement {
                episode,
                version,
                side: BoundSide::End,
                bound: Bound::At(to),
            },
        )
        .await
        .unwrap()
        .change
    };
    let moved = state_end(&mut tx, at(2024, 3, 1, 0)).await;
    assert_eq!(moved, BoundChange::Correction);
    let back = state_end(&mut tx, at(2024, 4, 1, 0)).await;
    assert_eq!(back, BoundChange::Correction);
    tx.commit().await.unwrap();
    let current = w
        .read(node, AsOf::current(at(2024, 3, 15, 0)))
        .await
        .unwrap();
    assert_eq!(current.valid_time.to, Bound::At(at(2024, 4, 1, 0)));
}

#[tokio::test]
async fn an_end_refined_to_the_precision_its_neighbours_start_already_has_moves_only_the_end() {
    let w = World::new().await;
    // "A" ends in 2024, a year, where "B" starts in January 2024, a month.
    let (node, _) = w
        .node(
            "A",
            ValidTime {
                from: Bound::At(at(2020, 1, 1, 0)),
                to: period(Precision::Year, at(2024, 6, 1, 0)),
            },
        )
        .await;
    let later = w.episode(at(2024, 2, 1, 0)).await;
    w.caller()
        .write_node(
            w.tenant,
            node,
            &Patch::new(
                later,
                ValidTime::since_bound(period(Precision::Month, at(2024, 1, 1, 0))),
                values(json!({ "name": "B" })),
            ),
        )
        .await
        .unwrap();
    let a = w
        .read(node, AsOf::current(at(2023, 1, 1, 0)))
        .await
        .unwrap();
    let b = w
        .read(node, AsOf::current(at(2024, 3, 1, 0)))
        .await
        .unwrap();
    assert_eq!(a.valid_time.to, period(Precision::Year, at(2024, 1, 1, 0)));
    assert_eq!(
        b.valid_time.from,
        period(Precision::Month, at(2024, 1, 1, 0))
    );

    // Stating A's end as January 2024 narrows it to the month B's start
    // already has, so it states A's end alone.
    let outcome = w
        .state(
            node,
            a.id,
            BoundSide::End,
            period(Precision::Month, at(2024, 1, 1, 0)),
        )
        .await;
    assert_eq!(outcome.change, BoundChange::Refinement);
    let a = w
        .read(node, AsOf::current(at(2023, 1, 1, 0)))
        .await
        .unwrap();
    assert_eq!(a.valid_time.to, period(Precision::Month, at(2024, 1, 1, 0)));
}

#[tokio::test]
async fn a_statement_about_another_nodes_version_or_citing_another_scopes_episode_is_refused() {
    let w = World::new().await;
    let (node, _) = w.node("Acme", ValidTime::since(at(2024, 1, 1, 0))).await;
    let (_, other) = w.node("Initech", ValidTime::since(at(2024, 1, 1, 0))).await;
    let episode = w.episode(at(2024, 6, 1, 0)).await;
    let e = w
        .caller()
        .state_bound(
            w.tenant,
            node,
            &BoundStatement {
                episode,
                version: other.opened[0],
                side: BoundSide::Start,
                bound: Bound::At(at(2024, 2, 1, 0)),
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&e, gnomon::Error::InvalidWrite(m) if m.contains("is not a current Version of Node")),
        "{e}"
    );

    // An Episode the caller can see, but in another Scope than the Node's.
    let user = w
        .store
        .as_user(support::user(w.tenant, &[SCOPE, "billing"]));
    let billing = user
        .record_episode(&NewEpisode {
            tenant: Some(w.tenant),
            scope: Scope::new("billing"),
            content: "an Episode in billing".into(),
            reference_time: at(2024, 6, 1, 0),
            authority: None,
        })
        .await
        .unwrap();
    let version = w
        .read(node, AsOf::current(at(2024, 6, 1, 0)))
        .await
        .unwrap()
        .id;
    let e = user
        .state_bound(
            w.tenant,
            node,
            &BoundStatement {
                episode: billing,
                version,
                side: BoundSide::Start,
                bound: Bound::At(at(2024, 2, 1, 0)),
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&e, gnomon::Error::InvalidWrite(m) if m.contains("is not visible in the Node's Scope")),
        "{e}"
    );
}

#[tokio::test]
async fn a_statement_that_would_empty_one_of_two_contributions_behind_a_version_is_refused() {
    let w = World::new().await;
    let (jan, mar, may) = (at(2024, 1, 1, 0), at(2024, 3, 1, 0), at(2024, 5, 1, 0));
    for side in [BoundSide::Start, BoundSide::End] {
        // Two Episodes state the same name over [January, March) and
        // [March, May), so one Version holds it over [January, May).
        let (node, _) = w.node("Acme", ValidTime::between(jan, mar)).await;
        let next = w.episode(at(2024, 2, 1, 0)).await;
        w.caller()
            .write_node(
                w.tenant,
                node,
                &Patch::new(
                    next,
                    ValidTime::between(mar, may),
                    values(json!({ "name": "Acme" })),
                ),
            )
            .await
            .unwrap();
        let v = w.read(node, AsOf::current(jan)).await.unwrap();
        assert_eq!(v.valid_time, ValidTime::between(jan, may));

        // Moving the start or the end to March leaves the Version a Valid
        // time, but not the Contribution whose bound it moves.
        let episode = w.episode(at(2024, 6, 1, 0)).await;
        let e = w
            .caller()
            .state_bound(
                w.tenant,
                node,
                &BoundStatement {
                    episode,
                    version: v.id,
                    side,
                    bound: Bound::At(mar),
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(&e, gnomon::Error::InvalidWrite(m) if m.ends_with("is empty")),
            "{side:?}: {e}"
        );
    }
}

#[tokio::test]
async fn bounds_stated_earlier_in_the_transaction_or_before_an_unrelated_retraction_still_count() {
    let w = World::new().await;
    let (node, first) = w
        .node(
            "Acme",
            ValidTime::between(at(2024, 1, 1, 0), at(2024, 4, 1, 0)),
        )
        .await;
    // Another Episode of the Tenant, with its own Node, is retracted.
    let (other, _) = w.node("Initech", ValidTime::UNKNOWN).await;
    let unrelated = w
        .read(other, AsOf::current(at(2024, 1, 1, 0)))
        .await
        .unwrap();
    let cited = w
        .caller()
        .list_citations(w.tenant, unrelated.id)
        .await
        .unwrap()[0]
        .episode;
    w.caller().retract_episode(w.tenant, cited).await.unwrap();

    // Two statements in one transaction: the second moves the end the first
    // gave.
    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    let end = async |tx: &mut gnomon::Transaction, version, to| {
        let episode = w.episode(at(2024, 6, 1, 0)).await;
        tx.state_bound(
            node,
            &BoundStatement {
                episode,
                version,
                side: BoundSide::End,
                bound: Bound::At(to),
            },
        )
        .await
        .unwrap()
    };
    let march = end(&mut tx, first.opened[0], at(2024, 3, 1, 0)).await;
    let february = end(&mut tx, march.opened[0], at(2024, 2, 1, 0)).await;
    assert_eq!(february.change, BoundChange::Correction);
    tx.commit().await.unwrap();
    let read = w
        .read(node, AsOf::current(at(2024, 1, 15, 0)))
        .await
        .unwrap();
    assert_eq!(read.valid_time.to, Bound::At(at(2024, 2, 1, 0)));
    assert_eq!(w.read(node, AsOf::current(at(2024, 2, 15, 0))).await, None);
    // The April end the Contribution itself gives is a change from there.
    let back = w
        .state(node, read.id, BoundSide::End, Bound::At(at(2024, 4, 1, 0)))
        .await;
    assert_eq!(back.change, BoundChange::Correction);

    // Under recency merge the statement recorded last gives the bound,
    // whatever its Episode's Reference time, so the end the other one named
    // is a change.
    let (node, first) = w
        .node(
            "Hooli",
            ValidTime::between(at(2024, 1, 1, 0), at(2024, 4, 1, 0)),
        )
        .await;
    let late = w.episode(at(2024, 6, 10, 0)).await;
    let march = w
        .state_citing(
            late,
            node,
            first.opened[0],
            BoundSide::End,
            Bound::At(at(2024, 3, 1, 0)),
        )
        .await;
    let early = w.episode(at(2024, 6, 1, 0)).await;
    let february = w
        .state_citing(
            early,
            node,
            march.opened[0],
            BoundSide::End,
            Bound::At(at(2024, 2, 1, 0)),
        )
        .await;
    let again = w
        .state(
            node,
            february.opened[0],
            BoundSide::End,
            Bound::At(at(2024, 3, 1, 0)),
        )
        .await;
    assert_eq!(again.change, BoundChange::Correction);

    // An end an End of validity gave, a statement of a live Episode, can be
    // moved too.
    let (ended, _) = w.node("Globex", ValidTime::since(at(2024, 1, 1, 0))).await;
    w.end(ended, Bound::At(at(2024, 4, 1, 0))).await;
    let version = w
        .read(ended, AsOf::current(at(2024, 2, 1, 0)))
        .await
        .unwrap()
        .id;
    let moved = w
        .state(ended, version, BoundSide::End, Bound::At(at(2024, 3, 1, 0)))
        .await;
    assert_eq!(moved.change, BoundChange::Correction);
    assert_eq!(w.read(ended, AsOf::current(at(2024, 3, 15, 0))).await, None);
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

#[tokio::test]
async fn a_version_split_again_keeps_the_end_precision_it_has_now_not_one_it_had_before() {
    // An End of validity cut the Version at an instant and a later value
    // from a month cuts it there too. Once the End's Episode is retracted
    // the Version ends at the month alone, and a value written inside it
    // keeps that precision, whatever an earlier Version recorded.
    let w = World::new().await;
    let (node, _) = w.node("Acme", ValidTime::since(at(2020, 1, 1, 0))).await;
    let ender = w.episode(at(2024, 8, 1, 0)).await;
    w.caller()
        .end_node_validity(
            w.tenant,
            node,
            &EndOfValidity {
                episode: ender,
                at: Bound::At(at(2024, 3, 1, 0)),
            },
        )
        .await
        .unwrap();
    let write = async |episode, valid_time, name: &str| {
        w.caller()
            .write_node(
                w.tenant,
                node,
                &Patch::new(episode, valid_time, values(json!({ "name": name }))),
            )
            .await
            .unwrap()
    };
    let renamer = w.episode(at(2024, 7, 1, 0)).await;
    write(
        renamer,
        ValidTime::since_bound(period(Precision::Month, at(2024, 3, 9, 0))),
        "Acme Corp",
    )
    .await;
    let end_of = async || {
        w.read(node, AsOf::current(at(2023, 6, 1, 0)))
            .await
            .unwrap()
            .valid_time
            .to
    };
    assert_eq!(end_of().await, Bound::At(at(2024, 3, 1, 0)));
    w.caller().retract_episode(w.tenant, ender).await.unwrap();
    assert_eq!(end_of().await, period(Precision::Month, at(2024, 3, 1, 0)));

    let inside = w.episode(at(2024, 7, 2, 0)).await;
    write(
        inside,
        ValidTime::between(at(2023, 1, 1, 0), at(2023, 2, 1, 0)),
        "Acme Inc",
    )
    .await;
    assert_eq!(end_of().await, period(Precision::Month, at(2024, 3, 1, 0)));
}
