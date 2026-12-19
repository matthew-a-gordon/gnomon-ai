//! Seam 1, Retract Episode: an Episode Retraction, from which on none of the
//! Episode's Contributions count, which leaves what Erase Episode of it would
//! leave, and history that stays readable (ADR-0003, ADR-0007, ADR-0009), through the Rust core's
//! Store API against real Postgres. The adversarial cases live in
//! sql_boundary.rs.

#![allow(clippy::unwrap_used)]

mod support;

use gnomon::{
    AsOf, Bound, BoundChange, BoundSide, BoundStatement, EdgeId, EndOfValidity, EpisodeId, Error,
    KindOf, MergeRule, NewEdge, NewEpisode, NewKind, NewNode, NodeId, NodeVersion, Patch, Scope,
    Store, TenantId, ValidTime, VersionId, WriteOutcome, WriteStatus,
};
use jiff::Timestamp;
use serde_json::{Map, Value, json};
use support::{TestDb, assert_overtaken};
use tokio_postgres::types::Type;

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

struct World {
    db: TestDb,
    store: Store,
    tenant: TenantId,
}

impl World {
    /// A Tenant with the Node Kinds `account`, which declares `plan`, and
    /// `company`, and the Edge Kind `owns`, which declares `share`.
    async fn new() -> World {
        let db = TestDb::migrated().await;
        db.grant_kind_registration("gnomon_worker").await;
        let store = Store::connect(&db.login_url(), &support::connect_options())
            .await
            .unwrap();
        let w = World {
            db,
            store,
            tenant: support::tenant(),
        };
        for (name, of, properties) in [
            (
                "account",
                KindOf::Node,
                json!({ "plan": { "type": "string" } }),
            ),
            ("company", KindOf::Node, json!({})),
            (
                "owns",
                KindOf::Edge {
                    source: vec!["account".into()],
                    target: vec!["company".into()],
                },
                json!({ "share": { "type": "integer" } }),
            ),
        ] {
            w.caller()
                .register_kind(&NewKind {
                    tenant: Some(w.tenant),
                    name: name.into(),
                    of,
                    parent: None,
                    properties: json!({ "type": "object", "properties": properties }),
                    search: vec![],
                })
                .await
                .unwrap();
        }
        w
    }

    fn caller(&self) -> gnomon::Caller<'_> {
        self.store.as_worker(self.tenant, Scope::new(SCOPE), None)
    }

    async fn set_rule(&self, kind: &str, rule: MergeRule) {
        self.caller()
            .set_merge_rule(self.tenant, kind, rule)
            .await
            .unwrap();
    }

    async fn episode(&self, reference_time: Timestamp, authority: Option<i32>) -> EpisodeId {
        self.caller()
            .record_episode(&NewEpisode {
                tenant: Some(self.tenant),
                scope: Scope::new(SCOPE),
                content: format!("an Episode from {reference_time}"),
                reference_time,
                authority,
            })
            .await
            .unwrap()
    }

    /// An account whose plan `episode` states over `vt`.
    async fn account(&self, episode: EpisodeId, vt: ValidTime, plan: &str) -> NodeId {
        self.caller()
            .create_node(
                &NewNode {
                    tenant: Some(self.tenant),
                    scope: Scope::new(SCOPE),
                    kind: "account".into(),
                },
                &Patch::new(episode, vt, values(json!({ "plan": plan }))),
            )
            .await
            .unwrap()
            .0
    }

    async fn company(&self) -> NodeId {
        let ep = self.episode(at(2024, 1, 1), None).await;
        self.caller()
            .create_node(
                &NewNode {
                    tenant: Some(self.tenant),
                    scope: Scope::new(SCOPE),
                    kind: "company".into(),
                },
                &Patch::new(ep, ValidTime::UNKNOWN, values(json!({ "name": "Acme" }))),
            )
            .await
            .unwrap()
            .0
    }

    /// An `owns` Edge from a new account to a new company, which `episode`
    /// states holds over `vt` with a share of 40.
    async fn edge(&self, episode: EpisodeId, vt: ValidTime) -> EdgeId {
        let account = self.account(episode, ValidTime::UNKNOWN, "basic").await;
        let company = self.company().await;
        self.caller()
            .create_edge(
                &NewEdge {
                    tenant: Some(self.tenant),
                    scope: Scope::new(SCOPE),
                    kind: "owns".into(),
                    source: account,
                    target: company,
                },
                &Patch::new(episode, vt, values(json!({ "share": 40 }))),
            )
            .await
            .unwrap()
            .0
    }

    async fn read(&self, node: NodeId, valid_at: Timestamp) -> Option<NodeVersion> {
        self.caller()
            .read_node(self.tenant, node, AsOf::current(valid_at))
            .await
            .unwrap()
    }

    async fn read_as_of(
        &self,
        node: NodeId,
        valid_at: Timestamp,
        known_at: Timestamp,
    ) -> Option<NodeVersion> {
        self.caller()
            .read_node(self.tenant, node, AsOf::at(valid_at, known_at))
            .await
            .unwrap()
    }

    async fn plan(&self, node: NodeId, valid_at: Timestamp) -> Option<String> {
        self.read(node, valid_at).await.and_then(|v| {
            v.values
                .get("plan")
                .and_then(Value::as_str)
                .map(str::to_owned)
        })
    }

    async fn edge_holds(&self, edge: EdgeId, valid_at: Timestamp) -> bool {
        self.caller()
            .read_edge(self.tenant, edge, AsOf::current(valid_at))
            .await
            .unwrap()
            .is_some()
    }

    async fn write(&self, node: NodeId, episode: EpisodeId, vt: ValidTime, v: Value) {
        self.caller()
            .write_node(self.tenant, node, &Patch::new(episode, vt, values(v)))
            .await
            .unwrap();
    }

    async fn correct(
        &self,
        node: NodeId,
        episode: EpisodeId,
        vt: ValidTime,
        plan: &str,
    ) -> WriteOutcome {
        self.caller()
            .correct_node(
                self.tenant,
                node,
                &Patch::new(episode, vt, values(json!({ "plan": plan }))),
            )
            .await
            .unwrap()
    }

    async fn end(&self, node: NodeId, episode: EpisodeId, when: Timestamp) -> WriteOutcome {
        self.caller()
            .end_node_validity(
                self.tenant,
                node,
                &EndOfValidity {
                    episode,
                    at: Bound::At(when),
                },
            )
            .await
            .unwrap()
    }

    /// Deletes an Episode's Contributions, statements and bound statements
    /// as the operator, and leaves the Episode. A later write to the Node
    /// then recomputes its current Versions from what remains. These tests
    /// predate Erasure (erase_episode.rs), which also rewrites the Node's
    /// closed history.
    async fn erase_rows_of(&self, episode: EpisodeId) {
        let admin = self.db.admin().await;
        for sql in [
            "delete from gnomon.contribution where episode_id = $1",
            "delete from gnomon.statement where episode_id = $1",
            "delete from gnomon.bound_statement where episode_id = $1",
        ] {
            admin
                .execute_typed(sql, &[(&episode.0, Type::UUID)])
                .await
                .unwrap();
        }
    }

    /// Makes the Node recompute, by a write that states another property
    /// over the whole of time.
    async fn recompute(&self, node: NodeId) {
        let ep = self.episode(at(2030, 1, 1), Some(0)).await;
        self.write(
            node,
            ep,
            ValidTime::UNKNOWN,
            json!({ "name": "recomputed" }),
        )
        .await;
    }
}

impl World {
    async fn retract_episode(&self, episode: EpisodeId) -> gnomon::EpisodeRetraction {
        self.caller()
            .retract_episode(self.tenant, episode)
            .await
            .unwrap()
    }

    async fn citing(&self, version: gnomon::VersionId) -> Vec<(EpisodeId, String)> {
        self.caller()
            .list_citations(self.tenant, version)
            .await
            .unwrap()
            .into_iter()
            .map(|c| (c.episode, c.property))
            .collect()
    }

    /// The numbers of rows Retract Episode must leave alone: the Episode's
    /// Contributions and Citations, and its Episode.
    async fn rows_of(&self, episode: EpisodeId) -> (i64, i64, i64, i64) {
        let admin = self.db.admin().await;
        let mut counts = Vec::new();
        for sql in [
            "select count(*) from gnomon.contribution where episode_id = $1",
            "select count(*) from gnomon.citation where episode_id = $1",
            "select count(*) from gnomon.statement where episode_id = $1",
            "select count(*) from gnomon.episode where id = $1",
        ] {
            counts.push(
                admin
                    .query_typed(sql, &[(&episode.0, Type::UUID)])
                    .await
                    .unwrap()[0]
                    .get::<_, i64>(0),
            );
        }
        (counts[0], counts[1], counts[2], counts[3])
    }
}

#[tokio::test]
async fn every_version_cited_only_by_the_retracted_episode_is_retracted() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let node = w
        .account(
            e,
            ValidTime::between(at(2024, 1, 1), at(2024, 6, 1)),
            "gold",
        )
        .await;
    w.write(
        node,
        e,
        ValidTime::between(at(2024, 6, 1), at(2024, 12, 1)),
        json!({ "plan": "silver" }),
    )
    .await;
    let other = w
        .account(e, ValidTime::since(at(2024, 1, 1)), "basic")
        .await;
    let first = w.read(node, at(2024, 3, 1)).await.unwrap();
    let second = w.read(node, at(2024, 9, 1)).await.unwrap();
    let third = w.read(other, at(2024, 9, 1)).await.unwrap();

    let done = w.retract_episode(e).await;

    let mut retracted = done.retracted.clone();
    retracted.sort_by_key(|v| v.0);
    let mut expected = vec![first.id, second.id, third.id];
    expected.sort_by_key(|v| v.0);
    assert_eq!(retracted, expected);
    assert_eq!(w.plan(node, at(2024, 3, 1)).await, None);
    assert_eq!(w.plan(node, at(2024, 9, 1)).await, None);
    assert_eq!(w.plan(other, at(2024, 9, 1)).await, None);

    // An Episode Retraction is no statement about a Version (#258).
    let statements = w
        .caller()
        .list_node_statements(w.tenant, node)
        .await
        .unwrap();
    assert!(statements.is_empty(), "{statements:?}");
    let read = w.caller().read_episode(w.tenant, e).await.unwrap().unwrap();
    assert_eq!(
        read.retracted.map(|r| r.recorded_at),
        Some(done.recorded_at),
        "the Episode Retraction is recorded"
    );
}

#[tokio::test]
async fn a_version_another_episode_corroborates_stays_current_and_is_not_reported() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let vt = ValidTime::between(at(2024, 1, 1), at(2024, 12, 1));
    let node = w.account(e, vt, "gold").await;
    // A later Episode states the same value, so it corroborates the Version.
    let f = w.episode(at(2024, 2, 1), None).await;
    w.write(node, f, vt, json!({ "plan": "gold" })).await;
    let version = w.read(node, at(2024, 3, 1)).await.unwrap();
    assert_eq!(w.citing(version.id).await.len(), 2);

    let done = w.retract_episode(e).await;

    // E's Contribution no longer counts, and F's gives the Version the same
    // values over the same Valid time, so it stays current.
    assert!(done.retracted.is_empty(), "{:?}", done.retracted);
    let now = w.read(node, at(2024, 3, 1)).await.unwrap();
    assert_eq!(now.id, version.id, "the same Version, untouched");
    assert!(now.recorded_to.is_none());
    assert!(
        w.caller()
            .list_node_statements(w.tenant, node)
            .await
            .unwrap()
            .is_empty(),
        "Retract Episode writes no statement"
    );
}

#[tokio::test]
async fn a_version_that_cited_the_episode_and_closed_before_the_retraction_is_not_reported() {
    // E states the plan, and a later Episode states another over the same
    // Valid time, so the Version E's Citation names was closed before the
    // Retraction. Only Versions current at the call are reported.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let vt = ValidTime::since(at(2024, 1, 1));
    let node = w.account(e, vt, "gold").await;
    let closed = w.read(node, at(2024, 3, 1)).await.unwrap();
    let f = w.episode(at(2024, 2, 1), None).await;
    w.write(node, f, vt, json!({ "plan": "silver" })).await;
    let current = w.read(node, at(2024, 3, 1)).await.unwrap();
    assert_ne!(current.id, closed.id, "F's write closed E's Version");
    assert_eq!(w.citing(current.id).await, vec![(f, "plan".to_string())]);

    let done = w.retract_episode(e).await;

    assert!(done.retracted.is_empty(), "{:?}", done.retracted);
    let now = w.read(node, at(2024, 3, 1)).await.unwrap();
    assert_eq!(now.id, current.id, "F's Version stays current");
}

#[tokio::test]
async fn an_episode_whose_citations_overlap_another_retracts_every_version_it_cites() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let node = w
        .account(
            e,
            ValidTime::between(at(2024, 1, 1), at(2024, 6, 1)),
            "gold",
        )
        .await;
    // Another Episode states another property over the second half, so the
    // Valid time splits: the first half only E cites, the second both.
    let f = w.episode(at(2024, 2, 1), None).await;
    w.write(
        node,
        f,
        ValidTime::between(at(2024, 3, 1), at(2024, 6, 1)),
        json!({ "name": "Acme" }),
    )
    .await;
    let early = w.read(node, at(2024, 2, 1)).await.unwrap();
    let late = w.read(node, at(2024, 4, 1)).await.unwrap();
    assert_ne!(early.id, late.id);

    let done = w.retract_episode(e).await;

    let mut retracted = done.retracted.clone();
    retracted.sort_by_key(|v| v.0);
    let mut expected = vec![early.id, late.id];
    expected.sort_by_key(|v| v.0);
    assert_eq!(retracted, expected);
    assert!(w.read(node, at(2024, 2, 1)).await.is_none());
    let now = w.read(node, at(2024, 4, 1)).await.unwrap();
    assert_ne!(now.id, late.id, "a new Version without E's plan");
    assert_eq!(now.values.get("plan"), None);
    assert_eq!(now.values["name"], "Acme", "F's value stays");
    assert_eq!(w.citing(now.id).await, vec![(f, "name".to_string())]);
}

#[tokio::test]
async fn a_version_the_retracted_episode_cites_twice_is_retracted_once() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let node = w
        .caller()
        .create_node(
            &NewNode {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: "account".into(),
            },
            &Patch::new(
                e,
                ValidTime::since(at(2024, 1, 1)),
                values(json!({ "plan": "gold", "name": "Acme" })),
            ),
        )
        .await
        .unwrap()
        .0;
    let version = w.read(node, at(2024, 3, 1)).await.unwrap();
    let citing = w.citing(version.id).await;
    assert_eq!(citing.len(), 2, "one Citation for each property");
    assert!(citing.iter().all(|(episode, _)| *episode == e));

    let done = w.retract_episode(e).await;

    assert_eq!(
        done.retracted,
        vec![version.id],
        "reported once, not for each Citation"
    );
    assert!(w.read(node, at(2024, 3, 1)).await.is_none());
}

#[tokio::test]
async fn as_of_reads_before_the_retraction_still_return_the_retracted_versions_and_nothing_is_deleted()
 {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let node = w.account(e, ValidTime::since(at(2024, 1, 1)), "gold").await;
    let version = w.read(node, at(2024, 3, 1)).await.unwrap();
    let before = version.recorded_from;
    let rows = w.rows_of(e).await;
    assert_eq!(rows.3, 1);

    let done = w.retract_episode(e).await;
    assert_eq!(done.retracted, vec![version.id]);

    let then = w
        .read_as_of(node, at(2024, 3, 1), before)
        .await
        .expect("the retracted Version is readable before the Retraction");
    assert_eq!(then.id, version.id);
    assert_eq!(then.values["plan"], "gold");
    assert_eq!(then.recorded_to, Some(done.recorded_at));
    assert!(w.read(node, at(2024, 3, 1)).await.is_none());

    // Retract Episode is not Erasure. Its Contributions, its Citations and
    // the Episode remain, and it adds no row of the Episode's to them.
    let after = w.rows_of(e).await;
    assert_eq!(after, rows, "no row of the Episode's added or deleted");
    assert_eq!(w.citing(version.id).await.len(), 1);
}

#[tokio::test]
async fn an_edge_version_cited_only_by_the_retracted_episode_is_retracted() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let edge = w.edge(e, ValidTime::since(at(2024, 1, 1))).await;
    assert!(w.edge_holds(edge, at(2024, 6, 1)).await);
    let version = w
        .caller()
        .read_edge(w.tenant, edge, AsOf::current(at(2024, 6, 1)))
        .await
        .unwrap()
        .unwrap();
    let before = version.recorded_from;

    let done = w.retract_episode(e).await;

    assert!(
        done.retracted.contains(&version.id),
        "the Edge Version, retracted by a null for holds"
    );
    assert!(!w.edge_holds(edge, at(2024, 6, 1)).await);
    let then = w
        .caller()
        .read_edge(w.tenant, edge, AsOf::at(at(2024, 6, 1), before))
        .await
        .unwrap()
        .expect("readable before the Retraction");
    assert_eq!(then.id, version.id);
    assert!(
        w.caller()
            .list_edge_statements(w.tenant, edge)
            .await
            .unwrap()
            .is_empty(),
        "Retract Episode writes no statement"
    );
}

#[tokio::test]
async fn an_edge_version_another_episode_also_cites_loses_the_retracted_episodes_values_and_still_holds()
 {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let edge = w.edge(e, ValidTime::since(at(2024, 1, 1))).await;
    let f = w.episode(at(2024, 2, 1), None).await;
    w.caller()
        .write_edge(
            w.tenant,
            edge,
            &Patch::new(f, ValidTime::since(at(2024, 1, 1)), Map::new()),
        )
        .await
        .unwrap();
    let version = w
        .caller()
        .read_edge(w.tenant, edge, AsOf::current(at(2024, 6, 1)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(version.values["share"], 40);

    let done = w.retract_episode(e).await;

    assert!(
        done.retracted.contains(&version.id),
        "E's share is withdrawn, so the Version is retracted: {:?}",
        done.retracted
    );
    let now = w
        .caller()
        .read_edge(w.tenant, edge, AsOf::current(at(2024, 6, 1)))
        .await
        .unwrap()
        .expect("the second Episode also says it holds");
    assert_ne!(now.id, version.id);
    assert_eq!(now.values.get("share"), None, "E's share is gone");
}

#[tokio::test]
async fn retracting_an_episode_again_retracts_nothing_and_an_unknown_episode_is_refused() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let node = w.account(e, ValidTime::since(at(2024, 1, 1)), "gold").await;
    assert_eq!(w.retract_episode(e).await.retracted.len(), 1);
    assert!(w.retract_episode(e).await.retracted.is_empty());
    assert!(w.read(node, at(2024, 3, 1)).await.is_none());

    let missing = w
        .caller()
        .retract_episode(w.tenant, EpisodeId(uuid::Uuid::nil()))
        .await;
    assert!(
        matches!(missing, Err(Error::InvalidWrite(_))),
        "{missing:?}"
    );
}

#[tokio::test]
async fn an_episode_reads_as_retracted_only_once_it_is_retracted_itself() {
    let w = World::new().await;
    let retracted = w.episode(at(2024, 1, 1), None).await;
    let standing = w.episode(at(2024, 1, 2), None).await;
    w.account(retracted, ValidTime::since(at(2024, 1, 1)), "gold")
        .await;
    let retraction = w.retract_episode(retracted).await;

    let read = async |id| {
        w.caller()
            .read_episode(w.tenant, id)
            .await
            .unwrap()
            .unwrap()
    };
    assert_eq!(
        read(retracted).await.retracted.map(|x| x.recorded_at),
        Some(retraction.recorded_at)
    );
    assert_eq!(read(standing).await.retracted, None);
}

// The criteria #11 gives for Retract Episode, under ranked merge.

/// A ranked account whose plan a higher Authority states as gold since
/// January, a peer states as silver since January, and a later Episode of the
/// same lower Authority ends in April. The higher Authority hides both. This
/// returns the Node, the ending Episode and the higher Authority's.
async fn held_end(w: &World) -> (NodeId, EpisodeId, EpisodeId) {
    let high = w.episode(at(2024, 1, 1), Some(10)).await;
    let node = w
        .account(high, ValidTime::since(at(2024, 1, 1)), "gold")
        .await;
    let peer = w.episode(at(2024, 7, 1), Some(0)).await;
    w.write(
        node,
        peer,
        ValidTime::since(at(2024, 1, 1)),
        json!({ "plan": "silver" }),
    )
    .await;
    let low = w.episode(at(2024, 8, 1), Some(0)).await;
    let ended = w.end(node, low, at(2024, 4, 1)).await;
    assert_eq!(
        ended.status,
        WriteStatus::Unchanged,
        "the higher Authority hides it"
    );
    (node, low, high)
}

#[tokio::test]
async fn retract_episode_of_the_lower_authority_episode_removes_the_held_statement() {
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await;
    let (node, low, high) = held_end(&w).await;
    let held_rows = w.rows_of(low).await;

    // Retract Episode of the Episode that holds the End of validity. It cites
    // no Version, so it retracts none.
    let done = w.retract_episode(low).await;
    assert!(done.retracted.is_empty());
    assert_eq!(
        w.plan(node, at(2024, 6, 1)).await.as_deref(),
        Some("gold"),
        "the higher Authority still decides"
    );

    // History stays: the statement and its Contributions are still rows, and
    // Retract Episode deleted none of them.
    let after = w.rows_of(low).await;
    assert_eq!(after, held_rows);
    assert_eq!(
        w.caller()
            .list_node_statements(w.tenant, node)
            .await
            .unwrap()
            .len(),
        1
    );

    // But the held statement no longer counts. Erasing the higher Authority's
    // rows, as the operator until Erasure exists, leaves no End of validity
    // to take effect: the peer's plan runs on.
    w.erase_rows_of(high).await;
    w.recompute(node).await;
    assert_eq!(
        w.plan(node, at(2024, 2, 1)).await.as_deref(),
        Some("silver")
    );
    assert_eq!(
        w.plan(node, at(2024, 6, 1)).await.as_deref(),
        Some("silver"),
        "the retracted Episode's End of validity did not take effect"
    );
}

#[tokio::test]
async fn without_retract_episode_the_same_held_statement_takes_effect() {
    // The control of the test above: the same sequence with no Retract
    // Episode ends the plan in April, so the test above shows the effect of
    // Retract Episode and not of the sequence.
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await;
    let (node, _, high) = held_end(&w).await;
    w.erase_rows_of(high).await;
    w.recompute(node).await;
    assert_eq!(w.plan(node, at(2024, 6, 1)).await, None);
}

#[tokio::test]
async fn a_held_correction_of_the_retracted_episode_stops_counting() {
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await;
    let high = w.episode(at(2024, 1, 1), Some(10)).await;
    let vt = ValidTime::between(at(2024, 1, 1), at(2024, 6, 1));
    let node = w.account(high, vt, "gold").await;
    let peer = w.episode(at(2024, 2, 1), Some(0)).await;
    w.write(node, peer, vt, json!({ "plan": "silver" })).await;
    let low = w.episode(at(2024, 8, 1), Some(0)).await;
    let corrected = w.correct(node, low, vt, "basic").await;
    assert_eq!(corrected.status, WriteStatus::Unchanged, "held");

    w.retract_episode(low).await;
    w.erase_rows_of(high).await;
    w.recompute(node).await;
    assert_eq!(
        w.plan(node, at(2024, 3, 1)).await.as_deref(),
        Some("silver"),
        "the held Correction did not take effect"
    );
}

// The criterion #9 gives: Retract Episode under ranked merge.

#[tokio::test]
async fn with_ranked_merge_on_retracting_a_lower_authority_episode_leaves_the_version_a_higher_authority_supplied()
 {
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await;
    let low = w.episode(at(2024, 9, 1), Some(0)).await;
    let node = w
        .account(
            low,
            ValidTime::between(at(2024, 1, 1), at(2024, 12, 1)),
            "silver",
        )
        .await;
    // A higher Authority, earlier in Reference time, states another plan
    // over the middle, which wins there although it is older.
    let high = w.episode(at(2024, 2, 1), Some(10)).await;
    w.write(
        node,
        high,
        ValidTime::between(at(2024, 4, 1), at(2024, 8, 1)),
        json!({ "plan": "gold" }),
    )
    .await;
    let early = w.read(node, at(2024, 2, 1)).await.unwrap();
    let middle = w.read(node, at(2024, 6, 1)).await.unwrap();
    let late = w.read(node, at(2024, 10, 1)).await.unwrap();
    assert_eq!(middle.values["plan"], "gold");
    assert_eq!(w.citing(middle.id).await, vec![(high, "plan".to_string())]);

    let done = w.retract_episode(low).await;

    let mut retracted = done.retracted.clone();
    retracted.sort_by_key(|v| v.0);
    let mut expected = vec![early.id, late.id];
    expected.sort_by_key(|v| v.0);
    assert_eq!(
        retracted, expected,
        "only the Versions that cite the lower Authority"
    );
    let still = w.read(node, at(2024, 6, 1)).await.unwrap();
    assert_eq!(
        still.id, middle.id,
        "the higher Authority's Version is untouched"
    );
    assert_eq!(still.values["plan"], "gold");
    assert!(still.recorded_to.is_none());
    assert_eq!(w.plan(node, at(2024, 2, 1)).await, None);
    assert_eq!(w.plan(node, at(2024, 10, 1)).await, None);
}

// A write that cites an Episode after its Retraction (#196, ADR-0028).

#[tokio::test]
async fn a_write_that_cites_an_already_retracted_episode_alone_is_refused_at_commit() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    assert!(
        w.retract_episode(e).await.retracted.is_empty(),
        "the Episode cites nothing yet"
    );

    let refused = w
        .caller()
        .create_node(
            &NewNode {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: "account".into(),
            },
            &Patch::new(
                e,
                ValidTime::since(at(2024, 1, 1)),
                values(json!({ "plan": "gold" })),
            ),
        )
        .await;

    assert_retracted(refused);
    assert_eq!(
        w.rows_of(e).await,
        (0, 0, 0, 1),
        "the refused write left no Contribution or Citation of the Episode"
    );
}

#[tokio::test]
async fn a_write_that_cites_an_already_retracted_episode_beside_a_standing_one_is_refused_at_commit()
 {
    // A retracted Episode takes no new rows (#258), even where the write
    // would leave no current Version that only that Episode cites.
    let w = World::new().await;
    let standing = w.episode(at(2024, 1, 1), None).await;
    let node = w
        .account(standing, ValidTime::since(at(2024, 1, 1)), "gold")
        .await;
    let version = w.read(node, at(2024, 3, 1)).await.unwrap();
    let retracted = w.episode(at(2024, 2, 1), None).await;
    w.retract_episode(retracted).await;
    let rows = w.rows_of(retracted).await;

    // The same value again, which the standing Episode's Version holds.
    let refused = w
        .caller()
        .write_node(
            w.tenant,
            node,
            &Patch::new(
                retracted,
                ValidTime::since(at(2024, 1, 1)),
                values(json!({ "plan": "gold" })),
            ),
        )
        .await;

    assert_retracted(refused);
    assert_eq!(w.rows_of(retracted).await, rows, "the write left no row");
    let current = w.read(node, at(2024, 3, 1)).await.unwrap();
    assert_eq!(current.id, version.id);
    assert_eq!(
        w.citing(current.id).await,
        vec![(standing, "plan".to_string())]
    );
}

// A Version another Episode also cites (#251). Retract Episode withdraws the
// Episode's Contributions from it, so it leaves what Erase Episode leaves.

/// What a current read returns on each of `days`: the values and Valid time.
type Timeline = Vec<Option<(Map<String, Value>, ValidTime)>>;

impl World {
    /// A World whose worker may also erase Episodes, for the Erasure controls.
    async fn erasing() -> World {
        let w = World::new().await;
        w.db.grant_erasure("gnomon_worker").await;
        w
    }

    async fn node_timeline(&self, node: NodeId, days: &[Timestamp]) -> Timeline {
        let mut out = Vec::new();
        for day in days {
            out.push(
                self.read(node, *day)
                    .await
                    .map(|v| (v.values, v.valid_time)),
            );
        }
        out
    }

    async fn edge_timeline(&self, edge: EdgeId, days: &[Timestamp]) -> Timeline {
        let mut out = Vec::new();
        for day in days {
            out.push(
                self.caller()
                    .read_edge(self.tenant, edge, AsOf::current(*day))
                    .await
                    .unwrap()
                    .map(|v| (v.values, v.valid_time)),
            );
        }
        out
    }

    async fn retract_or_erase(&self, episode: EpisodeId, retract: bool) {
        if retract {
            self.retract_episode(episode).await;
        } else {
            self.caller()
                .erase_episode(self.tenant, episode)
                .await
                .unwrap();
        }
    }
}

/// An `owns` Edge, ranked, whose share an Episode of Authority 1 states as
/// 40 from January on, with `holds`, and an Episode of Authority 3 states as
/// 60 from April. It returns the Edge and the second Episode.
async fn forty_then_sixty(w: &World) -> (EdgeId, EpisodeId) {
    w.set_rule("owns", MergeRule::Ranked).await;
    let low = w.episode(at(2024, 1, 1), Some(1)).await;
    let edge = w.edge(low, ValidTime::since(at(2024, 1, 1))).await;
    let high = w.episode(at(2024, 2, 1), Some(3)).await;
    w.caller()
        .write_edge(
            w.tenant,
            edge,
            &Patch::new(
                high,
                ValidTime::since(at(2024, 4, 1)),
                values(json!({ "share": 60 })),
            ),
        )
        .await
        .unwrap();
    (edge, high)
}

#[tokio::test]
async fn retracting_the_episode_that_changed_an_edge_brings_back_the_value_it_outranked_as_erasure_does()
 {
    let days = [at(2024, 2, 15), at(2024, 5, 15)];
    let mut timelines = Vec::new();
    for retract in [false, true] {
        let w = World::erasing().await;
        let (edge, high) = forty_then_sixty(&w).await;
        let april = w
            .caller()
            .read_edge(w.tenant, edge, AsOf::current(at(2024, 5, 15)))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(april.values["share"], 60);
        if retract {
            let done = w.retract_episode(high).await;
            assert_eq!(done.retracted, vec![april.id], "the Version from April");
        } else {
            w.retract_or_erase(high, false).await;
        }
        let after = w.edge_timeline(edge, &days).await;
        let may = after[1].as_ref().expect("the Edge holds in May");
        assert_eq!(may.0["share"], 40, "retract {retract}");
        timelines.push(after);
    }
    assert_eq!(
        timelines[0], timelines[1],
        "Retract Episode leaves what Erasure leaves"
    );
}

#[tokio::test]
async fn retracting_one_of_two_episodes_a_node_version_cites_removes_its_property_as_erasure_does()
{
    let days = [at(2024, 3, 1)];
    let mut timelines = Vec::new();
    for retract in [false, true] {
        let w = World::erasing().await;
        let named = w.episode(at(2024, 1, 1), None).await;
        let node = w
            .caller()
            .create_node(
                &NewNode {
                    tenant: Some(w.tenant),
                    scope: Scope::new(SCOPE),
                    kind: "account".into(),
                },
                &Patch::new(
                    named,
                    ValidTime::since(at(2024, 1, 1)),
                    values(json!({ "name": "Acme" })),
                ),
            )
            .await
            .unwrap()
            .0;
        let planned = w.episode(at(2024, 2, 1), None).await;
        w.write(
            node,
            planned,
            ValidTime::since(at(2024, 1, 1)),
            json!({ "plan": "gold" }),
        )
        .await;
        let both = w.read(node, at(2024, 3, 1)).await.unwrap();
        assert_eq!(both.values["plan"], "gold");
        assert_eq!(both.values["name"], "Acme");

        if retract {
            let done = w.retract_episode(planned).await;
            assert_eq!(done.retracted, vec![both.id]);
        } else {
            w.retract_or_erase(planned, false).await;
        }
        let after = w.read(node, at(2024, 3, 1)).await.unwrap();
        assert_eq!(after.values.get("plan"), None, "retract {retract}");
        assert_eq!(after.values["name"], "Acme", "retract {retract}");
        timelines.push(w.node_timeline(node, &days).await);
    }
    assert_eq!(
        timelines[0], timelines[1],
        "Retract Episode leaves what Erasure leaves"
    );
}

#[tokio::test]
async fn a_version_the_episode_alone_cites_that_merges_into_its_neighbour_is_still_retracted() {
    // The Episode states the plan over [Jan, Apr), beside another Episode's
    // name there, and the same name over [Apr, Jun), alone. Retracting the
    // first Version leaves the name alone over [Jan, Apr), the same value as
    // the second, so the recompute can join them.
    let days = [at(2024, 2, 1), at(2024, 5, 1), at(2024, 7, 1)];
    let mut timelines = Vec::new();
    for retract in [false, true] {
        let w = World::erasing().await;
        let other = w.episode(at(2024, 1, 1), None).await;
        let node = w
            .caller()
            .create_node(
                &NewNode {
                    tenant: Some(w.tenant),
                    scope: Scope::new(SCOPE),
                    kind: "account".into(),
                },
                &Patch::new(
                    other,
                    ValidTime::between(at(2024, 1, 1), at(2024, 4, 1)),
                    values(json!({ "name": "Acme" })),
                ),
            )
            .await
            .unwrap()
            .0;
        let e = w.episode(at(2024, 2, 1), None).await;
        w.write(
            node,
            e,
            ValidTime::between(at(2024, 1, 1), at(2024, 4, 1)),
            json!({ "plan": "gold" }),
        )
        .await;
        w.write(
            node,
            e,
            ValidTime::between(at(2024, 4, 1), at(2024, 6, 1)),
            json!({ "name": "Acme" }),
        )
        .await;
        let shared = w.read(node, at(2024, 2, 1)).await.unwrap();
        let alone = w.read(node, at(2024, 5, 1)).await.unwrap();
        assert_eq!(shared.values["plan"], "gold");
        assert_eq!(Value::Object(alone.values), json!({ "name": "Acme" }));
        assert_eq!(w.citing(alone.id).await, vec![(e, "name".to_string())]);
        w.retract_or_erase(e, retract).await;
        assert!(
            w.read(node, at(2024, 5, 1)).await.is_none(),
            "retract {retract}: the name only the Episode stated is gone"
        );
        timelines.push(w.node_timeline(node, &days).await);
    }
    assert_eq!(
        timelines[0], timelines[1],
        "Retract Episode leaves what Erasure leaves"
    );
}

#[tokio::test]
async fn erasing_another_episode_after_retract_episode_replays_the_episode_retraction() {
    // A ranked account: gold and a name from Authority 1 since January, basic
    // from Authority 3 since April, and silver from Authority 5 over
    // [Apr, Jun). When Retract Episode retracts the basic Episode, the
    // Version over [Apr, Jun) does not cite it. Erasing the silver Episode
    // replays the step of the Episode Retraction, where without the silver
    // Episode the basic Episode would win over [Apr, Jun).
    let days = [at(2024, 2, 15), at(2024, 5, 1), at(2024, 7, 1)];
    let mut timelines = Vec::new();
    for retract in [false, true] {
        let w = World::erasing().await;
        w.set_rule("account", MergeRule::Ranked).await;
        let low = w.episode(at(2024, 1, 1), Some(1)).await;
        let node = w
            .account(low, ValidTime::since(at(2024, 1, 1)), "gold")
            .await;
        w.write(
            node,
            low,
            ValidTime::since(at(2024, 1, 1)),
            json!({ "name": "Acme" }),
        )
        .await;
        let high = w.episode(at(2024, 2, 1), Some(3)).await;
        w.write(
            node,
            high,
            ValidTime::since(at(2024, 4, 1)),
            json!({ "plan": "basic" }),
        )
        .await;
        let top = w.episode(at(2024, 3, 1), Some(5)).await;
        w.write(
            node,
            top,
            ValidTime::between(at(2024, 4, 1), at(2024, 6, 1)),
            json!({ "plan": "silver" }),
        )
        .await;
        let middle = w.read(node, at(2024, 5, 1)).await.unwrap();
        assert!(
            !w.citing(middle.id).await.iter().any(|(e, _)| *e == high),
            "the silver Version does not cite the basic Episode"
        );
        w.retract_or_erase(high, retract).await;
        w.retract_or_erase(top, false).await;
        let after = w.node_timeline(node, &days).await;
        for (day, read) in days.iter().zip(&after) {
            let read = read.as_ref().expect("a Version holds");
            assert_eq!(read.0["plan"], "gold", "retract {retract}, {day}");
        }
        timelines.push(after);
    }
    assert_eq!(
        timelines[0], timelines[1],
        "the replay leaves what Erasure leaves"
    );
}

// Writes after Retract Episode (#256). Retract Episode leaves the Versions as
// Erase Episode would, and a later write must see no difference either: a
// bound statement stated before or after it, and a Correction after it, end
// in the same Versions as after Erase Episode.

#[derive(Clone, Copy)]
enum Subject {
    Node(NodeId),
    Edge(EdgeId),
}

/// The write each comparison makes besides Retract Episode or Erase Episode.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum OtherWrite {
    /// A bound statement from an Episode of Authority 1 that moves the July
    /// bound to May, stated before the Episode is retracted or erased.
    BoundBefore,
    /// The same bound statement, stated after.
    BoundAfter,
    /// A bound statement from an Episode of the retracted Episode's
    /// Authority, 3, stated after, that moves the July bound to September.
    /// It names the retracted Episode's Contributions too, which must stay
    /// withdrawn, or the retracted value would come back over [Jul, Sep).
    OutrankingBoundAfter,
    /// A Correction from an Episode of Authority 1 over [Apr, Jul), where the
    /// retracted Episode's value was, stated after.
    CorrectionAfter,
}

/// The days each comparison reads.
const DAYS: [(i8, i8); 6] = [(2, 15), (4, 15), (5, 15), (6, 15), (8, 15), (11, 15)];

/// [`DAYS`], in 2024.
fn days() -> Vec<Timestamp> {
    DAYS.iter().map(|&(m, d)| at(2024, m, d)).collect()
}

/// What a current read gave on one of [`DAYS`].
fn on(t: &Timeline, m: i8, d: i8) -> Option<&(Map<String, Value>, ValidTime)> {
    let i = DAYS
        .iter()
        .position(|&day| day == (m, d))
        .expect("one of DAYS");
    t[i].as_ref()
}

/// The values of a comparison: the lower Authority's over [Jan, Jul) and
/// from July, the retracted Episode's over [Apr, Jul), and the
/// Correction's.
struct Values {
    early: Value,
    late: Value,
    retracted: Value,
    corrected: Value,
}

impl Values {
    fn of(on_edge: bool) -> Values {
        if on_edge {
            // `World::edge` states a share of 40.
            Values {
                early: json!({ "share": 40 }),
                late: json!({ "share": 50 }),
                retracted: json!({ "share": 60 }),
                corrected: json!({ "share": 70 }),
            }
        } else {
            Values {
                early: json!({ "plan": "silver" }),
                late: json!({ "plan": "basic" }),
                retracted: json!({ "plan": "gold" }),
                corrected: json!({ "plan": "bronze" }),
            }
        }
    }
}

impl World {
    async fn write_to(&self, s: Subject, episode: EpisodeId, vt: ValidTime, v: Value) {
        match s {
            Subject::Node(n) => self.write(n, episode, vt, v).await,
            Subject::Edge(e) => {
                self.caller()
                    .write_edge(self.tenant, e, &Patch::new(episode, vt, values(v)))
                    .await
                    .unwrap();
            }
        }
    }

    async fn version_at(&self, s: Subject, day: Timestamp) -> gnomon::VersionId {
        match s {
            Subject::Node(n) => self.read(n, day).await.expect("a Node Version").id,
            Subject::Edge(e) => {
                self.caller()
                    .read_edge(self.tenant, e, AsOf::current(day))
                    .await
                    .unwrap()
                    .expect("an Edge Version")
                    .id
            }
        }
    }

    async fn timeline(&self, s: Subject, days: &[Timestamp]) -> Timeline {
        match s {
            Subject::Node(n) => self.node_timeline(n, days).await,
            Subject::Edge(e) => self.edge_timeline(e, days).await,
        }
    }

    /// States the start of the Version current in November, which starts in
    /// July, as `when`, citing `episode`.
    async fn move_july_to(
        &self,
        s: Subject,
        episode: EpisodeId,
        when: Timestamp,
    ) -> gnomon::BoundOutcome {
        let statement = gnomon::BoundStatement {
            episode,
            version: self.version_at(s, at(2024, 11, 15)).await,
            side: gnomon::BoundSide::Start,
            bound: Bound::At(when),
        };
        match s {
            Subject::Node(n) => self.caller().state_bound(self.tenant, n, &statement).await,
            Subject::Edge(e) => {
                self.caller()
                    .state_edge_bound(self.tenant, e, &statement)
                    .await
            }
        }
        .unwrap()
    }

    async fn correct_over(&self, s: Subject, episode: EpisodeId, vt: ValidTime, v: Value) {
        let patch = Patch::new(episode, vt, values(v));
        match s {
            Subject::Node(n) => self.caller().correct_node(self.tenant, n, &patch).await,
            Subject::Edge(e) => self.caller().correct_edge(self.tenant, e, &patch).await,
        }
        .unwrap();
    }
}

/// A ranked Node or Edge whose values an Episode of Authority 1 states over
/// [Jan, Jul) and from July, and an Episode of Authority 3 over [Apr, Jul).
/// That Episode is retracted or erased, and another Episode makes `other`.
/// This returns what a current read gives on each of [`DAYS`] afterwards.
async fn after_retract_or_erase(on_edge: bool, other: OtherWrite, retract: bool) -> Timeline {
    let w = World::erasing().await;
    let v = Values::of(on_edge);
    let low = w.episode(at(2024, 1, 1), Some(1)).await;
    let first_half = ValidTime::between(at(2024, 1, 1), at(2024, 7, 1));
    let s = if on_edge {
        w.set_rule("owns", MergeRule::Ranked).await;
        Subject::Edge(w.edge(low, first_half).await)
    } else {
        w.set_rule("account", MergeRule::Ranked).await;
        Subject::Node(
            w.account(low, first_half, v.early["plan"].as_str().unwrap())
                .await,
        )
    };
    w.write_to(s, low, ValidTime::since(at(2024, 7, 1)), v.late)
        .await;
    let high = w.episode(at(2024, 2, 1), Some(3)).await;
    let middle = ValidTime::between(at(2024, 4, 1), at(2024, 7, 1));
    w.write_to(s, high, middle, v.retracted).await;
    let writer_authority = if other == OtherWrite::OutrankingBoundAfter {
        3
    } else {
        1
    };
    let writer = w.episode(at(2024, 9, 1), Some(writer_authority)).await;

    if other == OtherWrite::BoundBefore {
        let held = w.move_july_to(s, writer, at(2024, 5, 1)).await;
        assert!(
            held.opened.is_empty(),
            "the higher Authority's value over [Apr, Jul) holds the group"
        );
    }
    w.retract_or_erase(high, retract).await;
    match other {
        OtherWrite::BoundBefore => {}
        OtherWrite::BoundAfter => {
            w.move_july_to(s, writer, at(2024, 5, 1)).await;
        }
        OtherWrite::OutrankingBoundAfter => {
            w.move_july_to(s, writer, at(2024, 9, 1)).await;
        }
        OtherWrite::CorrectionAfter => w.correct_over(s, writer, middle, v.corrected).await,
    }
    w.timeline(s, &days()).await
}

/// Runs the same setup and other write once with Erase Episode and once with
/// Retract Episode, and asserts that both leave the same Versions. It
/// returns them.
async fn retract_matches_erase(on_edge: bool, other: OtherWrite) -> Timeline {
    let erased = after_retract_or_erase(on_edge, other, false).await;
    let retracted = after_retract_or_erase(on_edge, other, true).await;
    assert_eq!(
        retracted,
        erased,
        "{other:?} on {}: Retract Episode leaves what Erase Episode leaves",
        if on_edge { "an Edge" } else { "a Node" }
    );
    erased
}

/// Asserts the Version a current read gave on a day: its values and Valid
/// time.
fn holds(t: &Timeline, (m, d): (i8, i8), values: &Value, vt: ValidTime) {
    let (v, got) = on(t, m, d).unwrap_or_else(|| panic!("a Version holds on {m}-{d}"));
    assert_eq!(&Value::Object(v.clone()), values, "on {m}-{d}");
    assert_eq!(*got, vt, "on {m}-{d}");
}

/// The July bound moved to May: the lower Authority's earlier value over
/// [Jan, May), and its later value from May.
fn moved_to_may(t: &Timeline, on_edge: bool) {
    let v = Values::of(on_edge);
    let until_may = ValidTime::between(at(2024, 1, 1), at(2024, 5, 1));
    holds(t, (4, 15), &v.early, until_may);
    holds(t, (5, 15), &v.late, ValidTime::since(at(2024, 5, 1)));
}

/// The July bound moved to September: the lower Authority's earlier value
/// over [Jan, Sep), and its later value from September.
fn moved_to_september(t: &Timeline, on_edge: bool) {
    let v = Values::of(on_edge);
    let until_september = ValidTime::between(at(2024, 1, 1), at(2024, 9, 1));
    holds(t, (8, 15), &v.early, until_september);
    holds(t, (11, 15), &v.late, ValidTime::since(at(2024, 9, 1)));
}

/// The Correction over [Apr, Jul), between the lower Authority's values.
fn corrected(t: &Timeline, on_edge: bool) {
    let v = Values::of(on_edge);
    let until_april = ValidTime::between(at(2024, 1, 1), at(2024, 4, 1));
    holds(t, (2, 15), &v.early, until_april);
    let middle = ValidTime::between(at(2024, 4, 1), at(2024, 7, 1));
    holds(t, (5, 15), &v.corrected, middle);
    holds(t, (8, 15), &v.late, ValidTime::since(at(2024, 7, 1)));
}

#[tokio::test]
async fn a_bound_stated_after_retract_episode_takes_effect_on_a_node_as_after_erasure() {
    let t = retract_matches_erase(false, OtherWrite::BoundAfter).await;
    moved_to_may(&t, false);
}

#[tokio::test]
async fn a_bound_stated_after_retract_episode_takes_effect_on_an_edge_as_after_erasure() {
    let t = retract_matches_erase(true, OtherWrite::BoundAfter).await;
    moved_to_may(&t, true);
}

#[tokio::test]
async fn an_outranking_bound_stated_after_retract_episode_takes_effect_on_a_node_as_after_erasure()
{
    let t = retract_matches_erase(false, OtherWrite::OutrankingBoundAfter).await;
    moved_to_september(&t, false);
}

#[tokio::test]
async fn an_outranking_bound_stated_after_retract_episode_takes_effect_on_an_edge_as_after_erasure()
{
    let t = retract_matches_erase(true, OtherWrite::OutrankingBoundAfter).await;
    moved_to_september(&t, true);
}

#[tokio::test]
async fn a_bound_stated_before_retract_episode_takes_effect_on_a_node_as_after_erasure() {
    let t = retract_matches_erase(false, OtherWrite::BoundBefore).await;
    moved_to_may(&t, false);
}

#[tokio::test]
async fn a_bound_stated_before_retract_episode_takes_effect_on_an_edge_as_after_erasure() {
    let t = retract_matches_erase(true, OtherWrite::BoundBefore).await;
    moved_to_may(&t, true);
}

#[tokio::test]
async fn a_correction_after_retract_episode_leaves_a_node_as_after_erasure() {
    let t = retract_matches_erase(false, OtherWrite::CorrectionAfter).await;
    corrected(&t, false);
}

#[tokio::test]
async fn a_correction_after_retract_episode_leaves_an_edge_as_after_erasure() {
    let t = retract_matches_erase(true, OtherWrite::CorrectionAfter).await;
    corrected(&t, true);
}

// An Episode Retraction withdraws every Contribution of its Episode, not
// only those the Versions current when it is recorded cite (#258). So an
// Episode retracted while another outranked it stays withdrawn once that
// other Episode goes, as after Erase Episode of both.

#[tokio::test]
async fn retracting_the_episode_that_outranked_a_retracted_one_leaves_a_node_as_after_erasure() {
    let t = outranked_retract_matches_erase(Then::RetractOutranking).await;
    holds_all_year(&t, &json!({ "name": "Acme" }));
}

#[tokio::test]
async fn retracting_the_episode_that_outranked_a_retracted_one_is_not_refused() {
    // #258's reproduction: with no other Episode on the Node, the outranked
    // value came back cited only by its retracted Episode, and the commit
    // check refused the call.
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await;
    let since_january = ValidTime::since(at(2024, 1, 1));
    let low = w.episode(at(2024, 1, 1), Some(1)).await;
    let node = w.account(low, since_january, "gold").await;
    let high = w.episode(at(2024, 2, 1), Some(3)).await;
    w.write(node, high, since_january, json!({ "plan": "basic" }))
        .await;
    let basic = w.read(node, at(2024, 5, 15)).await.unwrap();
    assert!(w.retract_episode(low).await.retracted.is_empty());

    let done = w
        .caller()
        .retract_episode(w.tenant, high)
        .await
        .expect("the outranking Episode can be retracted");

    assert_eq!(done.retracted, vec![basic.id]);
    assert_eq!(w.node_timeline(node, &days()).await, vec![None; DAYS.len()]);
    let then = w
        .read_as_of(node, at(2024, 5, 15), basic.recorded_from)
        .await
        .expect("an As-of read before the Episode Retractions still finds the Version");
    assert_eq!(then.id, basic.id);
    assert_eq!(then.values["plan"], "basic");
}

/// What follows the outranked Episode's Episode Retraction or Erasure in
/// [`outranked_then`].
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Then {
    /// The Episode that outranked it is retracted, or erased.
    RetractOutranking,
    /// The Episode that outranked it is erased.
    EraseOutranking,
    /// The Episode that gave the name, which touched the same Node, is
    /// erased. Its Erasure replays the step of the Episode Retraction.
    EraseNamed,
}

/// A ranked account whose plan an Episode of Authority 1 states as gold
/// since January, and an Episode of Authority 3 as basic over the same Valid
/// time. An Episode of Authority 0 gives it a name, so the Node keeps a
/// Version. The outranked Episode is retracted or erased, and then `then`.
/// This returns what a current read gives on each of [`DAYS`] afterwards.
async fn outranked_then(retract: bool, then: Then) -> Timeline {
    let w = World::erasing().await;
    w.set_rule("account", MergeRule::Ranked).await;
    let since_january = ValidTime::since(at(2024, 1, 1));
    let low = w.episode(at(2024, 1, 1), Some(1)).await;
    let node = w.account(low, since_january, "gold").await;
    let high = w.episode(at(2024, 2, 1), Some(3)).await;
    w.write(node, high, since_january, json!({ "plan": "basic" }))
        .await;
    let named = w.episode(at(2024, 3, 1), Some(0)).await;
    w.write(node, named, since_january, json!({ "name": "Acme" }))
        .await;
    assert_eq!(
        w.plan(node, at(2024, 5, 15)).await.as_deref(),
        Some("basic")
    );

    if retract {
        let done = w.retract_episode(low).await;
        assert!(
            done.retracted.is_empty(),
            "no current Version cites the outranked Episode: {:?}",
            done.retracted
        );
    } else {
        w.retract_or_erase(low, false).await;
    }
    match then {
        Then::RetractOutranking => w.retract_or_erase(high, retract).await,
        Then::EraseOutranking => w.retract_or_erase(high, false).await,
        Then::EraseNamed => w.retract_or_erase(named, false).await,
    }
    w.node_timeline(node, &days()).await
}

/// Runs [`outranked_then`] once with Erase Episode of the outranked Episode
/// and once with Retract Episode of it, and asserts that both leave the same
/// Versions. It returns them.
async fn outranked_retract_matches_erase(then: Then) -> Timeline {
    let erased = outranked_then(false, then).await;
    let retracted = outranked_then(true, then).await;
    assert_eq!(
        retracted, erased,
        "{then:?}: Retract Episode leaves what Erase Episode leaves"
    );
    erased
}

/// Asserts that a current read gives `values` since January on every one of
/// [`DAYS`].
fn holds_all_year(t: &Timeline, values: &Value) {
    for &day in &DAYS {
        holds(t, day, values, ValidTime::since(at(2024, 1, 1)));
    }
}

#[tokio::test]
async fn an_outranked_episode_retracted_and_then_the_one_that_outranked_it_erased_stays_withdrawn()
{
    let t = outranked_retract_matches_erase(Then::EraseOutranking).await;
    holds_all_year(&t, &json!({ "name": "Acme" }));
}

#[tokio::test]
async fn erasing_a_third_episode_after_an_outranked_one_is_retracted_replays_the_episode_retraction()
 {
    let t = outranked_retract_matches_erase(Then::EraseNamed).await;
    holds_all_year(&t, &json!({ "plan": "basic" }));
}

/// A ranked `owns` Edge from an Episode of Authority 1, with a share of 40
/// since January, which an Episode of Authority 3 corrects to say it never
/// held over [Apr, Jul). There the outranked Episode alone states `holds`.
/// The outranked Episode, then the other, is retracted or erased. This
/// returns what a current read gives on each of [`DAYS`] afterwards.
async fn edge_outranked_then_outranking(retract: bool) -> Timeline {
    let w = World::erasing().await;
    w.set_rule("owns", MergeRule::Ranked).await;
    let low = w.episode(at(2024, 1, 1), Some(1)).await;
    let edge = w.edge(low, ValidTime::since(at(2024, 1, 1))).await;
    let high = w.episode(at(2024, 2, 1), Some(3)).await;
    w.correct_over(
        Subject::Edge(edge),
        high,
        ValidTime::between(at(2024, 4, 1), at(2024, 7, 1)),
        json!({ "holds": null }),
    )
    .await;
    assert!(w.edge_holds(edge, at(2024, 2, 15)).await);
    assert!(!w.edge_holds(edge, at(2024, 5, 15)).await);

    if retract {
        let done = w.retract_episode(low).await;
        assert_eq!(
            done.retracted.len(),
            3,
            "the Edge's Versions either side of the gap, and its account's"
        );
        w.retract_episode(high).await;
    } else {
        w.retract_or_erase(low, false).await;
        w.retract_or_erase(high, false).await;
    }
    w.edge_timeline(edge, &days()).await
}

#[tokio::test]
async fn retracting_the_episode_that_outranked_a_retracted_one_leaves_an_edge_as_after_erasure() {
    let erased = edge_outranked_then_outranking(false).await;
    let retracted = edge_outranked_then_outranking(true).await;
    assert_eq!(
        retracted, erased,
        "Retract Episode leaves what Erase Episode leaves"
    );
    assert_eq!(retracted, vec![None; DAYS.len()], "the Edge holds nowhere");
}

// A retracted Episode takes no new rows, even from the transaction that
// retracts it, in either order (#258, ADR-0028).

/// Retracts an Episode and writes a value citing it, in one transaction, in
/// the order given, and asserts that the commit is refused and changed
/// nothing.
async fn retract_and_write_in_one_transaction(retract_first: bool) {
    let w = World::new().await;
    let standing = w.episode(at(2024, 1, 1), None).await;
    let node = w
        .account(standing, ValidTime::since(at(2024, 1, 1)), "gold")
        .await;
    let version = w.read(node, at(2024, 3, 1)).await.unwrap();
    let e = w.episode(at(2024, 2, 1), None).await;
    let patch = Patch::new(
        e,
        ValidTime::since(at(2024, 6, 1)),
        values(json!({ "plan": "silver" })),
    );

    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    if retract_first {
        tx.retract_episode(e).await.unwrap();
        tx.write_node(node, &patch).await.unwrap();
    } else {
        tx.write_node(node, &patch).await.unwrap();
        tx.retract_episode(e).await.unwrap();
    }
    match tx.commit().await {
        Err(Error::InvalidWrite(m)) => assert!(m.contains("is retracted"), "{m}"),
        other => panic!("retract first {retract_first}: the transaction committed: {other:?}"),
    }

    assert_eq!(w.rows_of(e).await, (0, 0, 0, 1), "no row of the Episode's");
    assert!(
        w.caller()
            .read_episode(w.tenant, e)
            .await
            .unwrap()
            .unwrap()
            .retracted
            .is_none(),
        "the Episode Retraction was rolled back too"
    );
    let now = w.read(node, at(2024, 8, 1)).await.unwrap();
    assert_eq!(now.id, version.id, "the Node is as it was");
}

#[tokio::test]
async fn a_transaction_that_retracts_an_episode_and_then_writes_citing_it_is_refused() {
    retract_and_write_in_one_transaction(true).await;
}

#[tokio::test]
async fn a_transaction_that_writes_citing_an_episode_and_then_retracts_it_is_refused() {
    retract_and_write_in_one_transaction(false).await;
}

// A write whose transaction started before a Retract Episode that then
// committed. Retract Episode writes no Contribution, so the check for a
// later transaction reads its Versions and its Episode Retraction, and the
// write fails as a conflict, which the caller retries (#258).

#[tokio::test]
async fn a_write_that_started_before_a_retract_episode_that_closed_a_version_is_a_conflict() {
    // The retracted Episode has only a bound statement on the Node, so the
    // Versions its Retract Episode opened and closed tell the write, as the
    // statement's Episode Retraction does.
    let w = World::new().await;
    let standing = w.episode(at(2024, 1, 1), None).await;
    let node = w
        .account(
            standing,
            ValidTime::between(at(2024, 1, 1), at(2024, 7, 1)),
            "gold",
        )
        .await;
    w.write(
        node,
        standing,
        ValidTime::since(at(2024, 7, 1)),
        json!({ "plan": "silver" }),
    )
    .await;
    let e = w.episode(at(2024, 2, 1), None).await;
    let moved = w.move_july_to(Subject::Node(node), e, at(2024, 5, 1)).await;
    assert!(!moved.opened.is_empty(), "the bound moves to May");
    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();

    w.retract_episode(e).await;
    assert_eq!(
        w.plan(node, at(2024, 6, 1)).await.as_deref(),
        Some("gold"),
        "the bound is back in July"
    );

    let late = tx
        .write_node(
            node,
            &Patch::new(
                standing,
                ValidTime::since(at(2024, 1, 1)),
                values(json!({ "name": "Acme" })),
            ),
        )
        .await;
    assert_overtaken(late);
    drop(tx);

    // Run again, the write sees what Retract Episode recorded.
    w.write(
        node,
        standing,
        ValidTime::since(at(2024, 1, 1)),
        json!({ "name": "Acme" }),
    )
    .await;
    assert_eq!(w.plan(node, at(2024, 6, 1)).await.as_deref(), Some("gold"));
}

#[tokio::test]
async fn a_write_that_started_before_an_episode_retraction_that_closed_no_version_is_a_conflict() {
    // The outranked Episode is retracted and no Version changes. Ending the
    // value that outranked it would let its value back, from a transaction
    // that started before the Episode Retraction.
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await;
    let since_january = ValidTime::since(at(2024, 1, 1));
    let low = w.episode(at(2024, 1, 1), Some(1)).await;
    let node = w.account(low, since_january, "gold").await;
    let high = w.episode(at(2024, 2, 1), Some(3)).await;
    w.write(node, high, since_january, json!({ "plan": "basic" }))
        .await;
    let ender = w.episode(at(2024, 3, 1), Some(3)).await;
    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();

    assert!(w.retract_episode(low).await.retracted.is_empty());

    let late = tx
        .end_node_validity(
            node,
            &EndOfValidity {
                episode: ender,
                at: Bound::At(at(2024, 7, 1)),
            },
        )
        .await;
    assert_overtaken(late);
    drop(tx);

    w.end(node, ender, at(2024, 7, 1)).await;
    assert_eq!(
        w.plan(node, at(2024, 5, 15)).await.as_deref(),
        Some("basic")
    );
    assert_eq!(
        w.plan(node, at(2024, 8, 1)).await,
        None,
        "the retracted gold stays withdrawn"
    );
}

#[tokio::test]
async fn a_retraction_by_a_caller_of_two_scopes_takes_the_scope_of_its_own_episode() {
    // The caller sees an earlier Episode of another Scope too, which sorts
    // first by Scope, ID and insertion, so Retract Episode and its row must
    // take their Scope from the Episode it names: the Version only it cites
    // is retracted, and a caller of that Scope alone reads the Episode as
    // retracted.
    let w = World::new().await;
    let both = w
        .store
        .as_user(support::user(w.tenant, &["billing", SCOPE]));
    both.record_episode(&NewEpisode {
        tenant: Some(w.tenant),
        scope: Scope::new("billing"),
        content: "an Episode of billing".into(),
        reference_time: at(2024, 1, 1),
        authority: None,
    })
    .await
    .unwrap();
    let e = w.episode(at(2024, 1, 2), None).await;
    let node = w.account(e, ValidTime::since(at(2024, 1, 2)), "gold").await;
    let retraction = both.retract_episode(w.tenant, e).await.unwrap();
    assert_eq!(retraction.retracted.len(), 1);
    assert_eq!(w.read(node, at(2024, 3, 1)).await, None);

    let read = w
        .caller()
        .read_episode(w.tenant, e)
        .await
        .unwrap()
        .expect("a caller of the Scope reads its Episode");
    assert_eq!(
        read.retracted.map(|r| r.recorded_at),
        Some(retraction.recorded_at)
    );
}

#[tokio::test]
async fn retract_episode_holds_the_lock_of_every_node_its_episode_touched_and_of_no_other() {
    // Retract Episode takes the locks of what its Episode touched up front.
    // A transaction holding the Episode's row stops it at its first
    // statement, after those locks and before any recompute takes one.
    let w = World::new().await;
    let retracted = w.episode(at(2024, 1, 1), None).await;
    let standing = w.episode(at(2024, 1, 2), None).await;
    let bound = |episode, version| BoundStatement {
        episode,
        version,
        side: BoundSide::Start,
        bound: Bound::At(at(2024, 1, 1)),
    };
    // A Node it wrote beside the standing Episode, whose Version stays.
    let written = w
        .account(standing, ValidTime::since(at(2024, 1, 1)), "gold")
        .await;
    w.write(
        written,
        retracted,
        ValidTime::since(at(2024, 1, 1)),
        json!({ "plan": "gold" }),
    )
    .await;
    // A Node whose start it stated.
    let bounded = w.account(standing, ValidTime::UNKNOWN, "gold").await;
    let version = w.read(bounded, at(2024, 6, 1)).await.unwrap().id;
    w.caller()
        .state_bound(w.tenant, bounded, &bound(retracted, version))
        .await
        .unwrap();
    // A Node only it cites.
    let alone = w
        .account(retracted, ValidTime::since(at(2024, 1, 1)), "gold")
        .await;
    // A Node the standing Episode wrote, bounded and ended.
    let other = w.account(standing, ValidTime::UNKNOWN, "gold").await;
    let version = w.read(other, at(2024, 6, 1)).await.unwrap().id;
    w.caller()
        .state_bound(w.tenant, other, &bound(standing, version))
        .await
        .unwrap();
    w.end(other, standing, at(2024, 6, 1)).await;

    let mut client = w.db.admin().await;
    let holder = client.transaction().await.unwrap();
    holder
        .query_typed(
            "select from gnomon.episode where id = $1 for update",
            &[(&retracted.0, Type::UUID)],
        )
        .await
        .unwrap();
    let tenant = w.tenant;
    let retraction = tokio::spawn({
        let store = w.db.store().await;
        async move {
            store
                .as_worker(tenant, Scope::new(SCOPE), None)
                .retract_episode(tenant, retracted)
                .await
        }
    });
    let admin = w.db.admin().await;
    let mut waiting = 0;
    for _ in 0..200 {
        waiting = admin
            .query_typed(
                "select count(*) from pg_stat_activity
                 where wait_event_type = 'Lock' and datname = current_database()",
                &[],
            )
            .await
            .unwrap()[0]
            .get::<_, i64>(0);
        if waiting >= 1 {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    assert_eq!(waiting, 1, "Retract Episode waits on the Episode's row");
    let mut free = Vec::new();
    for (name, node) in [
        ("written", written),
        ("bounded", bounded),
        ("alone", alone),
        ("other", other),
    ] {
        let taken: bool = admin
            .query_typed(
                "select pg_try_advisory_xact_lock(gnomon.node_lock_key($1, $2))",
                &[(&tenant.0, Type::UUID), (&node.0, Type::UUID)],
            )
            .await
            .unwrap()[0]
            .get(0);
        if taken {
            free.push(name);
        }
    }
    holder.commit().await.unwrap();
    let done = tokio::time::timeout(std::time::Duration::from_secs(30), retraction)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    assert_eq!(
        free,
        vec!["other"],
        "the locks Retract Episode did not hold"
    );
    assert_eq!(done.retracted.len(), 1);
}

#[tokio::test]
async fn retract_episode_recomputes_only_what_its_episode_shaped() {
    // A change of merge rule touches no Version until a write recomputes
    // it, so a Node that Retract Episode recomputes without cause changes.
    // The Node the retracted Episode shaped is recomputed under the new
    // rule; the one it never touched keeps its Version.
    let w = World::new().await;
    let higher = w.episode(at(2024, 1, 1), Some(5)).await;
    let later = w.episode(at(2024, 3, 1), Some(0)).await;
    let retracted = w.episode(at(2024, 2, 1), Some(0)).await;
    // Under recency the later Episode's gold wins over silver on each.
    let stale = async || {
        let node = w.account(higher, ValidTime::UNKNOWN, "silver").await;
        w.write(node, later, ValidTime::UNKNOWN, json!({ "plan": "gold" }))
            .await;
        node
    };
    // A Node the retracted Episode states the same value of, beside the
    // later one, so its Version stays.
    let shaped = stale().await;
    w.write(
        shaped,
        retracted,
        ValidTime::UNKNOWN,
        json!({ "plan": "gold" }),
    )
    .await;
    // A Node it never touched, with a bound statement and an End of
    // validity of the later Episode.
    let untouched = stale().await;
    let bounded = w.read(untouched, at(2024, 6, 1)).await.unwrap().id;
    w.caller()
        .state_bound(
            w.tenant,
            untouched,
            &BoundStatement {
                episode: later,
                version: bounded,
                side: BoundSide::Start,
                bound: Bound::At(at(2024, 1, 1)),
            },
        )
        .await
        .unwrap();
    w.end(untouched, later, at(2030, 1, 1)).await;
    for node in [shaped, untouched] {
        assert_eq!(w.plan(node, at(2024, 6, 1)).await.as_deref(), Some("gold"));
    }

    let kept = w.read(untouched, at(2024, 6, 1)).await.unwrap().id;

    w.set_rule("account", MergeRule::Ranked).await;
    let report = w.retract_episode(retracted).await.retracted;
    assert!(!report.contains(&kept), "{report:?}");
    assert_eq!(w.read(untouched, at(2024, 6, 1)).await.unwrap().id, kept);
    assert_eq!(
        w.plan(untouched, at(2024, 6, 1)).await.as_deref(),
        Some("gold"),
        "Retract Episode recomputed the Node its Episode never touched"
    );
}

// A bound statement is a new row that names its Episode, as a Contribution
// is, so a retracted Episode takes none (ADR-0028, #550).

/// The end of `version` at `when`, as `episode` states it.
fn end_at(episode: EpisodeId, version: VersionId, when: Timestamp) -> BoundStatement {
    BoundStatement {
        episode,
        version,
        side: BoundSide::End,
        bound: Bound::At(when),
    }
}

/// The write was refused at commit for naming a retracted Episode.
fn assert_retracted<T: std::fmt::Debug>(written: Result<T, Error>) {
    match written {
        Err(Error::InvalidWrite(m)) => assert!(m.contains("is retracted"), "{m}"),
        other => panic!("the write committed: {other:?}"),
    }
}

#[tokio::test]
async fn a_bound_statement_that_cites_an_already_retracted_episode_is_refused_at_commit() {
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let since = ValidTime::since(at(2024, 1, 1));
    let node = w.account(first, since, "gold").await;
    let edge = w.edge(first, since).await;
    let node_version = w.read(node, at(2024, 3, 1)).await.unwrap().id;
    let edge_version = w
        .caller()
        .read_edge(w.tenant, edge, AsOf::current(at(2024, 3, 1)))
        .await
        .unwrap()
        .unwrap()
        .id;
    let retracted = w.episode(at(2024, 2, 1), None).await;
    w.retract_episode(retracted).await;

    assert_retracted(
        w.caller()
            .state_bound(
                w.tenant,
                node,
                &end_at(retracted, node_version, at(2024, 6, 1)),
            )
            .await,
    );
    assert_retracted(
        w.caller()
            .state_edge_bound(
                w.tenant,
                edge,
                &end_at(retracted, edge_version, at(2024, 6, 1)),
            )
            .await,
    );
    assert_eq!(
        w.read(node, at(2024, 7, 1)).await.unwrap().id,
        node_version,
        "the Node is as it was"
    );
}

#[tokio::test]
async fn a_bound_statement_call_that_changes_nothing_may_cite_a_retracted_episode() {
    // It stores no row, so nothing draws on the Episode.
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let vt = ValidTime::between(at(2024, 1, 1), at(2024, 6, 1));
    let node = w.account(first, vt, "gold").await;
    let version = w.read(node, at(2024, 3, 1)).await.unwrap().id;
    let retracted = w.episode(at(2024, 2, 1), None).await;
    w.retract_episode(retracted).await;

    let stated = w
        .caller()
        .state_bound(w.tenant, node, &end_at(retracted, version, at(2024, 6, 1)))
        .await
        .unwrap();

    assert_eq!(stated.change, BoundChange::Unchanged);
}

#[tokio::test]
async fn a_transaction_that_states_a_bound_citing_an_episode_and_then_retracts_it_is_refused() {
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let node = w
        .account(first, ValidTime::since(at(2024, 1, 1)), "gold")
        .await;
    let version = w.read(node, at(2024, 3, 1)).await.unwrap().id;
    let bounding = w.episode(at(2024, 2, 1), None).await;

    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    tx.state_bound(node, &end_at(bounding, version, at(2024, 6, 1)))
        .await
        .unwrap();
    tx.retract_episode(bounding).await.unwrap();

    assert_retracted(tx.commit().await);
    assert_eq!(
        w.read(node, at(2024, 7, 1)).await.unwrap().id,
        version,
        "the Node is as it was"
    );
}

#[tokio::test]
async fn retract_episode_leaves_out_a_bound_its_own_transaction_stated_before_the_commit_refuses_it()
 {
    // The bound statement and the Episode Retraction are both recorded at
    // the start of the transaction, so the recompute of Retract Episode
    // leaves out a bound recorded at its own Recorded time, and gives the
    // Version back its open end before the commit refuses the transaction.
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let node = w
        .account(first, ValidTime::since(at(2024, 1, 1)), "gold")
        .await;
    let version = w.read(node, at(2024, 3, 1)).await.unwrap().id;
    let bounding = w.episode(at(2024, 2, 1), None).await;

    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    tx.state_bound(node, &end_at(bounding, version, at(2024, 6, 1)))
        .await
        .unwrap();
    let bounded = tx
        .read_node(node, AsOf::current(at(2024, 3, 1)))
        .await
        .unwrap()
        .unwrap()
        .id;
    assert_ne!(bounded, version, "the bound statement ends the Version");
    assert_eq!(
        tx.read_node(node, AsOf::current(at(2024, 7, 1)))
            .await
            .unwrap(),
        None
    );

    tx.retract_episode(bounding).await.unwrap();
    assert_eq!(
        tx.read_node(node, AsOf::current(at(2024, 7, 1)))
            .await
            .unwrap()
            .map(|v| v.id),
        Some(version),
        "the Version the bound statement closed is open again"
    );

    assert_retracted(tx.commit().await);
}

/// Every table that names an Episode, and whether a row of it is refused at
/// commit when that Episode is retracted (ADR-0028). A table this list leaves
/// out fails the test: decide whether its rows draw on the Episode, and, if
/// they do, whether `gnomon.refuse_overtaken_write` reads it too.
const EPISODE_TABLES: &[(&str, bool)] = &[
    ("bound_statement", true),
    ("citation", true),
    ("community_citation", true),
    ("contribution", true),
    // The marker itself.
    ("episode_retraction", false),
    // Written by a Retraction from the retracted Version's Citations, which
    // may name a retracted Episode that the Version kept.
    ("retracted_version_episode", false),
    // The Pipeline's progress and cost, which a retracted Episode still has.
    ("stage_record", false),
    ("stage_usage", false),
    ("statement", true),
    ("summary_citation", true),
];

#[tokio::test]
async fn every_table_that_names_an_episode_says_whether_a_retracted_one_is_refused() {
    let w = World::new().await;
    let admin = w.db.admin().await;

    let tables: Vec<(String, bool)> = admin
        .query_typed(
            "select c.relname::text,
                    exists (select from pg_trigger t
                            join pg_proc p on p.oid = t.tgfoid
                            where t.tgrelid = c.oid and t.tginitdeferred
                              and p.proname = 'write_of_retracted_episode_check')
             from pg_class c
             where c.relnamespace = 'gnomon'::regnamespace and c.relkind in ('r', 'p')
               and exists (select from pg_attribute a
                           where a.attrelid = c.oid and a.attname = 'episode_id'
                             and not a.attisdropped)
             order by c.relname collate \"C\"",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect();

    let expected: Vec<(String, bool)> = EPISODE_TABLES
        .iter()
        .map(|&(t, checked)| (t.to_owned(), checked))
        .collect();
    assert_eq!(tables, expected);
}

// A transaction that a committed bound statement, or the Episode Retraction
// of a bound statement's Episode, overtook. A held or hidden bound statement
// moves no Version, so only the bound statements themselves tell the older
// transaction (#551).

#[tokio::test]
async fn retract_episode_that_a_held_bound_statement_overtook_is_a_conflict() {
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await;
    let quarter = ValidTime::between(at(2024, 1, 1), at(2024, 3, 1));
    let low = w.episode(at(2024, 1, 1), Some(0)).await;
    let node = w.account(low, quarter, "gold").await;
    let high = w.episode(at(2024, 2, 1), Some(5)).await;
    w.write(node, high, quarter, json!({ "name": "Acme" }))
        .await;
    let version = w.read(node, at(2024, 1, 15)).await.unwrap().id;
    let middle = w.episode(at(2024, 6, 1), Some(1)).await;

    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    let held = w
        .caller()
        .state_bound(w.tenant, node, &end_at(middle, version, at(2024, 2, 1)))
        .await
        .unwrap();
    assert!(held.opened.is_empty(), "{held:?}");
    let late = tx.retract_episode(high).await;
    assert_overtaken(late);
    drop(tx);

    // Run again, the Episode Retraction releases the held statement.
    w.retract_episode(high).await;
    let after = w.read(node, at(2024, 1, 15)).await.unwrap();
    assert_eq!(after.valid_time.to, Bound::At(at(2024, 2, 1)), "{after:?}");
}

#[tokio::test]
async fn a_bound_statement_that_a_retract_episode_of_a_hidden_one_overtook_is_a_conflict() {
    // The retracted Episode's statement moved the end of a plan that a later
    // plan hides, so its Retract Episode changes no Version.
    let w = World::new().await;
    let half = ValidTime::between(at(2024, 1, 1), at(2024, 6, 1));
    let first = w.episode(at(2024, 1, 1), None).await;
    let node = w.account(first, half, "silver").await;
    let version = w.read(node, at(2024, 3, 1)).await.unwrap().id;
    let moving = w.episode(at(2024, 2, 1), None).await;
    w.caller()
        .state_bound(w.tenant, node, &end_at(moving, version, at(2024, 5, 1)))
        .await
        .unwrap();
    let second = w.episode(at(2024, 3, 1), None).await;
    w.write(node, second, half, json!({ "plan": "gold" })).await;
    let version = w.read(node, at(2024, 3, 1)).await.unwrap().id;
    let ending = w.episode(at(2024, 7, 1), None).await;

    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    w.retract_episode(moving).await;
    assert_eq!(
        w.read(node, at(2024, 3, 1)).await.unwrap().id,
        version,
        "the Retract Episode changed no Version"
    );
    let late = tx
        .state_bound(node, &end_at(ending, version, at(2024, 4, 1)))
        .await;
    assert_overtaken(late);
    drop(tx);

    // Run again, the statement ends both plans, so the hidden one does not
    // come back after April.
    w.caller()
        .state_bound(w.tenant, node, &end_at(ending, version, at(2024, 4, 1)))
        .await
        .unwrap();
    assert_eq!(w.plan(node, at(2024, 3, 1)).await.as_deref(), Some("gold"));
    assert_eq!(w.plan(node, at(2024, 4, 15)).await, None);
}

#[tokio::test]
async fn a_bound_statement_and_an_episode_retraction_elsewhere_do_not_overtake_a_write() {
    // The check reads only this Node's bound statements, and a Retraction of
    // an Episode that stated one of them. A newer bound statement on another
    // Node, the Retraction of that statement's Episode, and the Retraction of
    // an Episode that wrote only elsewhere leave this write alone (#551).
    let w = World::new().await;
    let half = ValidTime::between(at(2024, 1, 1), at(2024, 6, 1));
    let first = w.episode(at(2024, 1, 1), None).await;
    let node = w.account(first, half, "gold").await;
    let other = w.account(first, half, "silver").await;
    let stating = w.episode(at(2024, 2, 1), None).await;
    let version = w.read(node, at(2024, 3, 1)).await.unwrap().id;
    w.caller()
        .state_bound(w.tenant, node, &end_at(stating, version, at(2024, 5, 1)))
        .await
        .unwrap();
    let version = w.read(node, at(2024, 3, 1)).await.unwrap().id;
    let elsewhere = w.episode(at(2024, 3, 1), None).await;
    let writes_elsewhere = w.account(elsewhere, half, "bronze").await;
    let other_version = w.read(other, at(2024, 3, 1)).await.unwrap().id;
    let other_stating = w.episode(at(2024, 4, 1), None).await;
    let ending = w.episode(at(2024, 7, 1), None).await;

    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    // Another Node's bound statement, recorded after this transaction started.
    w.caller()
        .state_bound(
            w.tenant,
            other,
            &end_at(other_stating, other_version, at(2024, 5, 1)),
        )
        .await
        .unwrap();
    // The Retraction of that statement's Episode, and of an Episode that
    // wrote only on a third Node.
    w.retract_episode(other_stating).await;
    w.retract_episode(elsewhere).await;
    assert!(w.read(writes_elsewhere, at(2024, 3, 1)).await.is_none());

    let stated = tx
        .state_bound(node, &end_at(ending, version, at(2024, 4, 1)))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(stated.change, BoundChange::Correction);
    assert_eq!(w.plan(node, at(2024, 4, 15)).await, None);
}

// A required property that is gone (#549). Retract Episode leaves a Node or
// Edge without a property its Kind requires, as Erase Episode does, and is
// never refused for it. Any other write is refused only when it takes a
// required property away, or creates a Version without it where there was no
// Version before.

fn invalid<T: std::fmt::Debug>(written: Result<T, Error>) -> String {
    match written {
        Err(Error::InvalidWrite(m)) => m,
        other => panic!("expected an invalid write, got {other:?}"),
    }
}

impl World {
    /// A World with the Node Kind `member`, which requires `plan` and may
    /// hold `tier`, and the Edge Kind `leads`, which requires `share` and may
    /// hold `role`.
    async fn requiring() -> World {
        let w = World::erasing().await;
        for (name, of, properties, required) in [
            (
                "member",
                KindOf::Node,
                json!({ "plan": { "type": "string" }, "tier": { "type": "string" } }),
                "plan",
            ),
            (
                "leads",
                KindOf::Edge {
                    source: vec!["member".into()],
                    target: vec!["company".into()],
                },
                json!({ "share": { "type": "integer" }, "role": { "type": "string" } }),
                "share",
            ),
        ] {
            w.caller()
                .register_kind(&NewKind {
                    tenant: Some(w.tenant),
                    name: name.into(),
                    of,
                    parent: None,
                    properties: json!({
                        "type": "object", "properties": properties, "required": [required]
                    }),
                    search: vec![],
                })
                .await
                .unwrap();
        }
        w
    }

    /// A `member` Node or a `leads` Edge that `episode` creates over `vt`
    /// with the required property: a plan of gold or a share of 40.
    async fn required_subject(&self, on_edge: bool, episode: EpisodeId, vt: ValidTime) -> Subject {
        let node = |kind: &str| NewNode {
            tenant: Some(self.tenant),
            scope: Scope::new(SCOPE),
            kind: kind.into(),
        };
        if on_edge {
            let setup = self.episode(at(2023, 1, 1), None).await;
            let source = self
                .caller()
                .create_node(
                    &node("member"),
                    &Patch::new(
                        setup,
                        ValidTime::UNKNOWN,
                        values(json!({ "plan": "basic" })),
                    ),
                )
                .await
                .unwrap()
                .0;
            let target = self.company().await;
            Subject::Edge(
                self.caller()
                    .create_edge(
                        &NewEdge {
                            tenant: Some(self.tenant),
                            scope: Scope::new(SCOPE),
                            kind: "leads".into(),
                            source,
                            target,
                        },
                        &Patch::new(episode, vt, values(json!({ "share": 40 }))),
                    )
                    .await
                    .unwrap()
                    .0,
            )
        } else {
            Subject::Node(
                self.caller()
                    .create_node(
                        &node("member"),
                        &Patch::new(episode, vt, values(json!({ "plan": "gold" }))),
                    )
                    .await
                    .unwrap()
                    .0,
            )
        }
    }

    /// A write of the optional property: a tier or a role.
    fn optional(on_edge: bool, value: &str) -> Value {
        if on_edge {
            json!({ "role": value })
        } else {
            json!({ "tier": value })
        }
    }

    async fn try_write_to(
        &self,
        s: Subject,
        episode: EpisodeId,
        vt: ValidTime,
        v: Value,
    ) -> Result<WriteOutcome, Error> {
        let patch = Patch::new(episode, vt, values(v));
        match s {
            Subject::Node(n) => self.caller().write_node(self.tenant, n, &patch).await,
            Subject::Edge(e) => self.caller().write_edge(self.tenant, e, &patch).await,
        }
    }
}

/// Asserts the Version a current read gave at index `i` of a timeline: its
/// values and Valid time.
fn held(t: &Timeline, i: usize, values: &Value, vt: ValidTime) {
    let (v, got) = t[i].as_ref().expect("a Version holds");
    assert_eq!(&Value::Object(v.clone()), values);
    assert_eq!(*got, vt);
}

/// The Valid time every comparison of #549 writes over.
fn first_half() -> ValidTime {
    ValidTime::between(at(2024, 1, 1), at(2024, 6, 1))
}

/// Episode I states the required property, and Episode J the optional one,
/// over the same Valid time. I is then retracted or erased. It returns the
/// World, the Node or Edge, and an Episode that is later than J.
async fn required_property_gone(on_edge: bool, retract: bool) -> (World, Subject, EpisodeId) {
    let w = World::requiring().await;
    let i = w.episode(at(2024, 1, 1), None).await;
    let j = w.episode(at(2024, 3, 1), None).await;
    let s = w.required_subject(on_edge, i, first_half()).await;
    w.write_to(s, j, first_half(), World::optional(on_edge, "vip"))
        .await;
    w.retract_or_erase(i, retract).await;
    let later = w.episode(at(2024, 9, 1), None).await;
    (w, s, later)
}

async fn retract_episode_leaves_a_required_property_gone_as_erasure_does(on_edge: bool) {
    let mut timelines = Vec::new();
    for retract in [false, true] {
        let (w, s, _) = required_property_gone(on_edge, retract).await;
        timelines.push(w.timeline(s, &[at(2024, 3, 1)]).await);
    }
    held(
        &timelines[1],
        0,
        &World::optional(on_edge, "vip"),
        first_half(),
    );
    assert_eq!(timelines[0], timelines[1]);
}

#[tokio::test]
async fn retract_episode_is_not_refused_for_a_required_property_of_a_node() {
    retract_episode_leaves_a_required_property_gone_as_erasure_does(false).await;
}

#[tokio::test]
async fn retract_episode_is_not_refused_for_a_required_property_of_an_edge() {
    retract_episode_leaves_a_required_property_gone_as_erasure_does(true).await;
}

async fn a_write_that_takes_no_required_property_away_is_accepted(on_edge: bool) {
    for retract in [false, true] {
        let (w, s, later) = required_property_gone(on_edge, retract).await;
        w.write_to(s, later, first_half(), World::optional(on_edge, "silver"))
            .await;
        let t = w.timeline(s, &[at(2024, 3, 1)]).await;
        held(&t, 0, &World::optional(on_edge, "silver"), first_half());
    }
}

#[tokio::test]
async fn a_write_to_a_node_that_lacks_a_required_property_is_accepted_when_it_takes_none_away() {
    a_write_that_takes_no_required_property_away_is_accepted(false).await;
}

#[tokio::test]
async fn a_write_to_an_edge_that_lacks_a_required_property_is_accepted_when_it_takes_none_away() {
    a_write_that_takes_no_required_property_away_is_accepted(true).await;
}

async fn a_version_created_without_the_required_property_where_none_was_is_refused(on_edge: bool) {
    let (w, s, later) = required_property_gone(on_edge, false).await;
    let missing = if on_edge { "share" } else { "plan" };
    // Over [Jul, Sep), where the Node or Edge held nothing, and over a range
    // that is partly there and partly not.
    for vt in [
        ValidTime::between(at(2024, 7, 1), at(2024, 9, 1)),
        ValidTime::between(at(2024, 3, 1), at(2024, 9, 1)),
    ] {
        let m = invalid(
            w.try_write_to(s, later, vt, World::optional(on_edge, "silver"))
                .await,
        );
        refuses_the_required(&m, missing);
    }
    let t = w.timeline(s, &[at(2024, 3, 1), at(2024, 7, 15)]).await;
    held(&t, 0, &World::optional(on_edge, "vip"), first_half());
    assert_eq!(t[1], None);
}

#[tokio::test]
async fn a_node_version_created_without_a_required_property_where_there_was_none_is_refused() {
    a_version_created_without_the_required_property_where_none_was_is_refused(false).await;
}

#[tokio::test]
async fn an_edge_version_created_without_a_required_property_where_there_was_none_is_refused() {
    a_version_created_without_the_required_property_where_none_was_is_refused(true).await;
}

async fn taking_a_required_property_away_is_refused(on_edge: bool) {
    let w = World::requiring().await;
    let i = w.episode(at(2024, 1, 1), None).await;
    let j = w.episode(at(2024, 3, 1), None).await;
    let s = w.required_subject(on_edge, i, first_half()).await;
    w.write_to(s, j, first_half(), World::optional(on_edge, "vip"))
        .await;
    let later = w.episode(at(2024, 9, 1), None).await;
    let (required, ended) = if on_edge {
        ("share", json!({ "share": null }))
    } else {
        ("plan", json!({ "plan": null }))
    };
    let m = invalid(w.try_write_to(s, later, first_half(), ended).await);
    refuses_the_required(&m, required);
}

/// The refusal judges the Versions the merge opens, and the merge chooses
/// under the rule each Contribution recorded (ADR-0055). Under ranked merge
/// a lower-Authority null loses to the required value, so the write takes
/// nothing away. After the Kind turns back to latest-wins, the same null
/// from a later write wins and is refused.
async fn the_required_property_refusal_follows_the_rule_the_write_records(on_edge: bool) {
    let w = World::requiring().await;
    let kind = if on_edge { "leads" } else { "member" };
    let required = if on_edge { "share" } else { "plan" };
    let high = w.episode(at(2024, 1, 1), Some(10)).await;
    let s = w.required_subject(on_edge, high, first_half()).await;
    // An optional value keeps a Version there once the required one ends.
    let other = w.episode(at(2024, 3, 1), Some(10)).await;
    w.write_to(s, other, first_half(), World::optional(on_edge, "vip"))
        .await;
    let ended = json!({ required: null });

    w.set_rule(kind, MergeRule::Ranked).await;
    let low = w.episode(at(2024, 9, 1), Some(0)).await;
    w.try_write_to(s, low, first_half(), ended.clone())
        .await
        .unwrap();

    w.set_rule(kind, MergeRule::Recency).await;
    let later = w.episode(at(2024, 10, 1), Some(0)).await;
    let m = invalid(w.try_write_to(s, later, first_half(), ended).await);
    refuses_the_required(&m, required);
}

#[tokio::test]
async fn the_required_property_refusal_of_a_node_follows_the_rule_the_write_records() {
    the_required_property_refusal_follows_the_rule_the_write_records(false).await;
}

#[tokio::test]
async fn the_required_property_refusal_of_an_edge_follows_the_rule_the_write_records() {
    the_required_property_refusal_follows_the_rule_the_write_records(true).await;
}

#[tokio::test]
async fn ending_a_required_property_of_a_node_stays_refused() {
    taking_a_required_property_away_is_refused(false).await;
}

#[tokio::test]
async fn ending_a_required_property_of_an_edge_stays_refused() {
    taking_a_required_property_away_is_refused(true).await;
}

/// A Node or Edge whose required property Episode I states, and whose
/// optional one Episode J states, since January. Episode R, between them,
/// ends the Node's validity in June or retracts the Version. Its nulls beat
/// I's required property and lose to J's optional one, so the end would leave
/// a Version without the required property that the Version before it held.
async fn ending_between(on_edge: bool) -> (World, Subject, EpisodeId) {
    let w = World::requiring().await;
    let i = w.episode(at(2024, 1, 1), None).await;
    let r = w.episode(at(2024, 2, 1), None).await;
    let j = w.episode(at(2024, 3, 1), None).await;
    let s = w
        .required_subject(on_edge, i, ValidTime::since(at(2024, 1, 1)))
        .await;
    w.write_to(
        s,
        j,
        ValidTime::since(at(2024, 1, 1)),
        World::optional(on_edge, "vip"),
    )
    .await;
    (w, s, r)
}

fn refuses_the_required(m: &str, required: &str) {
    assert!(
        m.starts_with(&format!(
            "the write leaves required property \"{required}\" of Kind"
        )),
        "{m}"
    );
}

#[tokio::test]
async fn an_end_of_validity_that_removes_a_required_property_of_a_node_stays_refused() {
    let (w, s, r) = ending_between(false).await;
    let Subject::Node(node) = s else {
        unreachable!()
    };
    let m = invalid(
        w.caller()
            .end_node_validity(
                w.tenant,
                node,
                &EndOfValidity {
                    episode: r,
                    at: Bound::At(at(2024, 6, 1)),
                },
            )
            .await,
    );
    refuses_the_required(&m, "plan");
    let t = w.timeline(s, &[at(2024, 7, 1)]).await;
    held(
        &t,
        0,
        &json!({ "plan": "gold", "tier": "vip" }),
        ValidTime::since(at(2024, 1, 1)),
    );
}

#[tokio::test]
async fn a_retract_version_that_removes_a_required_property_stays_refused() {
    for on_edge in [false, true] {
        let (w, s, r) = ending_between(on_edge).await;
        let version = w.version_at(s, at(2024, 7, 1)).await;
        let retraction = gnomon::Retraction {
            episode: r,
            version,
        };
        let written = match s {
            Subject::Node(n) => {
                w.caller()
                    .retract_node_version(w.tenant, n, &retraction)
                    .await
            }
            Subject::Edge(e) => {
                w.caller()
                    .retract_edge_version(w.tenant, e, &retraction)
                    .await
            }
        };
        refuses_the_required(&invalid(written), if on_edge { "share" } else { "plan" });
        assert_eq!(w.version_at(s, at(2024, 7, 1)).await, version);
    }
}

async fn two_writes_in_one_transaction_to_a_node_that_lacks_a_required_property(on_edge: bool) {
    let (w, s, later) = required_property_gone(on_edge, true).await;
    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    // The second write replaces the first's Version in place, so what the
    // Node or Edge held before is the Version the first write closed.
    for value in ["silver", "bronze"] {
        let patch = Patch::new(later, first_half(), values(World::optional(on_edge, value)));
        match s {
            Subject::Node(n) => tx.write_node(n, &patch).await,
            Subject::Edge(e) => tx.write_edge(e, &patch).await,
        }
        .unwrap();
    }
    tx.commit().await.unwrap();
    let t = w.timeline(s, &[at(2024, 3, 1)]).await;
    held(&t, 0, &World::optional(on_edge, "bronze"), first_half());
}

#[tokio::test]
async fn two_writes_in_one_transaction_to_a_node_that_lacks_a_required_property_are_accepted() {
    two_writes_in_one_transaction_to_a_node_that_lacks_a_required_property(false).await;
}

#[tokio::test]
async fn two_writes_in_one_transaction_to_an_edge_that_lacks_a_required_property_are_accepted() {
    two_writes_in_one_transaction_to_a_node_that_lacks_a_required_property(true).await;
}

/// A write that puts back the Version an earlier write of the transaction
/// closed reopens it, which is no new Version, and replaces the first write's
/// Version in place, so nothing is left closed to compare it with.
async fn a_version_the_transaction_reopens_is_not_a_new_one(on_edge: bool) {
    let (w, s, later) = required_property_gone(on_edge, true).await;
    let latest = w.episode(at(2024, 10, 1), None).await;
    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    for (episode, value) in [(later, "silver"), (latest, "vip")] {
        let patch = Patch::new(
            episode,
            first_half(),
            values(World::optional(on_edge, value)),
        );
        match s {
            Subject::Node(n) => tx.write_node(n, &patch).await,
            Subject::Edge(e) => tx.write_edge(e, &patch).await,
        }
        .unwrap();
    }
    tx.commit().await.unwrap();
    let t = w.timeline(s, &[at(2024, 3, 1)]).await;
    held(&t, 0, &World::optional(on_edge, "vip"), first_half());
}

#[tokio::test]
async fn a_node_version_the_transaction_reopens_is_not_refused_for_a_required_property() {
    a_version_the_transaction_reopens_is_not_a_new_one(false).await;
}

#[tokio::test]
async fn an_edge_version_the_transaction_reopens_is_not_refused_for_a_required_property() {
    a_version_the_transaction_reopens_is_not_a_new_one(true).await;
}

/// What another Node or Edge held before the write does not excuse a Version
/// of this one: the first write closes a Version of one over the range the
/// second creates, without the required property, on another that held
/// nothing there.
async fn what_another_node_held_does_not_excuse_a_version(on_edge: bool) {
    let (w, s, later) = required_property_gone(on_edge, false).await;
    let other_episode = w.episode(at(2024, 1, 1), None).await;
    let other = w
        .required_subject(
            on_edge,
            other_episode,
            ValidTime::between(at(2024, 7, 1), at(2024, 9, 1)),
        )
        .await;
    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    let patch = Patch::new(
        later,
        first_half(),
        values(World::optional(on_edge, "silver")),
    );
    for (subject, accepted) in [(s, true), (other, false)] {
        let written = match subject {
            Subject::Node(n) => tx.write_node(n, &patch).await,
            Subject::Edge(e) => tx.write_edge(e, &patch).await,
        };
        if accepted {
            written.unwrap();
        } else {
            refuses_the_required(&invalid(written), if on_edge { "share" } else { "plan" });
        }
    }
}

#[tokio::test]
async fn what_another_node_held_does_not_excuse_a_node_version() {
    what_another_node_held_does_not_excuse_a_version(false).await;
}

#[tokio::test]
async fn what_another_edge_held_does_not_excuse_an_edge_version() {
    what_another_node_held_does_not_excuse_a_version(true).await;
}

/// Closed history does not count as what the Node or Edge held before: a
/// Version an earlier write closed lacked the property, but nothing holds
/// there now, so a Version created there is a new one.
async fn closed_history_does_not_excuse_a_version(on_edge: bool) {
    let (w, s, _) = required_property_gone(on_edge, false).await;
    let ending = w.episode(at(2024, 9, 15), None).await;
    let writer = w.episode(at(2024, 12, 1), None).await;
    let ended = at(2024, 3, 1);
    let end = EndOfValidity {
        episode: ending,
        at: Bound::At(ended),
    };
    match s {
        Subject::Node(n) => w.caller().end_node_validity(w.tenant, n, &end).await,
        Subject::Edge(e) => w.caller().end_edge_validity(w.tenant, e, &end).await,
    }
    .unwrap();
    let t = w.timeline(s, &[at(2024, 4, 1)]).await;
    assert_eq!(t[0], None, "the Version after the end is closed history");
    let refused = w
        .try_write_to(
            s,
            writer,
            ValidTime::between(ended, at(2024, 6, 1)),
            World::optional(on_edge, "silver"),
        )
        .await;
    refuses_the_required(&invalid(refused), if on_edge { "share" } else { "plan" });
}

#[tokio::test]
async fn closed_history_does_not_excuse_a_node_version() {
    closed_history_does_not_excuse_a_version(false).await;
}

#[tokio::test]
async fn closed_history_does_not_excuse_an_edge_version() {
    closed_history_does_not_excuse_a_version(true).await;
}

/// What a Node or Edge held before a write is what it held just before that
/// write, also when an earlier call of the same transaction changed it.
/// Episode I is retracted in the transaction, which leaves the Node or Edge
/// without the required property, and a write after it in the same
/// transaction takes nothing away.
async fn a_write_after_retract_episode_in_one_transaction_is_accepted(on_edge: bool) {
    let w = World::requiring().await;
    let i = w.episode(at(2024, 1, 1), None).await;
    let j = w.episode(at(2024, 3, 1), None).await;
    let s = w.required_subject(on_edge, i, first_half()).await;
    w.write_to(s, j, first_half(), World::optional(on_edge, "vip"))
        .await;
    let later = w.episode(at(2024, 9, 1), None).await;
    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    tx.retract_episode(i).await.unwrap();
    let patch = Patch::new(
        later,
        first_half(),
        values(World::optional(on_edge, "silver")),
    );
    match s {
        Subject::Node(n) => tx.write_node(n, &patch).await,
        Subject::Edge(e) => tx.write_edge(e, &patch).await,
    }
    .unwrap();
    tx.commit().await.unwrap();
    let t = w.timeline(s, &[at(2024, 3, 1)]).await;
    held(&t, 0, &World::optional(on_edge, "silver"), first_half());
}

#[tokio::test]
async fn a_write_to_a_node_after_retract_episode_in_one_transaction_is_accepted() {
    a_write_after_retract_episode_in_one_transaction_is_accepted(false).await;
}

#[tokio::test]
async fn a_write_to_an_edge_after_retract_episode_in_one_transaction_is_accepted() {
    a_write_after_retract_episode_in_one_transaction_is_accepted(true).await;
}

/// A write that takes away a required property an earlier write of the same
/// transaction put back is refused, as it is in a transaction of its own. The
/// second write also changes the optional property, so it opens a new
/// Version and does not reopen the one the first write closed.
async fn taking_away_what_the_transaction_put_back_is_refused(on_edge: bool) {
    let (w, s, later) = required_property_gone(on_edge, false).await;
    let latest = w.episode(at(2024, 10, 1), None).await;
    let (required, put, ended) = if on_edge {
        (
            "share",
            json!({ "share": 50 }),
            json!({ "share": null, "role": "bronze" }),
        )
    } else {
        (
            "plan",
            json!({ "plan": "silver" }),
            json!({ "plan": null, "tier": "bronze" }),
        )
    };
    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    let mut written = Vec::new();
    for (episode, value) in [(later, put), (latest, ended)] {
        let patch = Patch::new(episode, first_half(), values(value));
        written.push(match s {
            Subject::Node(n) => tx.write_node(n, &patch).await,
            Subject::Edge(e) => tx.write_edge(e, &patch).await,
        });
    }
    let refused = written.pop().unwrap();
    written.pop().unwrap().unwrap();
    refuses_the_required(&invalid(refused), required);
}

#[tokio::test]
async fn taking_away_a_required_property_of_a_node_the_transaction_put_back_is_refused() {
    taking_away_what_the_transaction_put_back_is_refused(false).await;
}

#[tokio::test]
async fn taking_away_a_required_property_of_an_edge_the_transaction_put_back_is_refused() {
    taking_away_what_the_transaction_put_back_is_refused(true).await;
}

/// A write judges only the Versions it opens. The first write of the
/// transaction leaves the required property missing where it was missing,
/// and the second states it over a later Valid time, which the first write's
/// Version does not touch.
async fn a_write_judges_only_the_versions_it_opens(on_edge: bool) {
    let (w, s, later) = required_property_gone(on_edge, false).await;
    let put = if on_edge {
        json!({ "share": 50 })
    } else {
        json!({ "plan": "silver" })
    };
    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    for (vt, value) in [
        (first_half(), World::optional(on_edge, "silver")),
        (
            ValidTime::between(at(2024, 7, 1), at(2024, 9, 1)),
            put.clone(),
        ),
    ] {
        let patch = Patch::new(later, vt, values(value));
        match s {
            Subject::Node(n) => tx.write_node(n, &patch).await,
            Subject::Edge(e) => tx.write_edge(e, &patch).await,
        }
        .unwrap();
    }
    tx.commit().await.unwrap();
    let t = w.timeline(s, &[at(2024, 3, 1), at(2024, 8, 1)]).await;
    held(&t, 0, &World::optional(on_edge, "silver"), first_half());
    held(
        &t,
        1,
        &put,
        ValidTime::between(at(2024, 7, 1), at(2024, 9, 1)),
    );
}

#[tokio::test]
async fn a_write_to_a_node_judges_only_the_versions_it_opens() {
    a_write_judges_only_the_versions_it_opens(false).await;
}

#[tokio::test]
async fn a_write_to_an_edge_judges_only_the_versions_it_opens() {
    a_write_judges_only_the_versions_it_opens(true).await;
}

/// What a Node or Edge held before a write includes a Version that only
/// touches the written Valid time, because the merge joins it to the new
/// Version when their values match. The required property is gone over
/// January to June. One write splits that at March, and a later one writes
/// back over one half the value the other half holds, so the merge opens one
/// Version over both halves, neither of which held the property.
async fn a_version_that_touches_the_write_counts_as_held_before(on_edge: bool) {
    let march = at(2024, 3, 1);
    for early in [true, false] {
        let (w, s, later) = required_property_gone(on_edge, false).await;
        let latest = w.episode(at(2024, 10, 1), None).await;
        let half = if early {
            ValidTime::between(at(2024, 1, 1), march)
        } else {
            ValidTime::between(march, at(2024, 6, 1))
        };
        w.write_to(s, later, half, World::optional(on_edge, "silver"))
            .await;
        w.write_to(s, latest, half, World::optional(on_edge, "vip"))
            .await;
        let t = w.timeline(s, &[at(2024, 2, 1), at(2024, 4, 1)]).await;
        held(&t, 0, &World::optional(on_edge, "vip"), first_half());
        held(&t, 1, &World::optional(on_edge, "vip"), first_half());
    }
}

#[tokio::test]
async fn a_node_version_that_touches_the_write_counts_as_held_before() {
    a_version_that_touches_the_write_counts_as_held_before(false).await;
}

#[tokio::test]
async fn an_edge_version_that_touches_the_write_counts_as_held_before() {
    a_version_that_touches_the_write_counts_as_held_before(true).await;
}
