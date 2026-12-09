//! Seam 1, Retract Episode: a Retraction for every current Version that cites
//! the Episode, which leaves what Erase Episode of it would leave, and history
//! that stays readable (ADR-0003, ADR-0007, ADR-0009), through the Rust core's
//! Store API against real Postgres. The adversarial cases live in
//! sql_boundary.rs.

mod support;

use gnomon::{
    AsOf, Bound, EdgeId, EndOfValidity, EpisodeId, Error, KindOf, MergeRule, NewEdge, NewEpisode,
    NewKind, NewNode, NodeId, NodeVersion, Patch, Scope, StatementKind, Store, TenantId, ValidTime,
    WriteOutcome, WriteStatus,
};
use jiff::Timestamp;
use serde_json::{Map, Value, json};
use support::TestDb;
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

    // Each Retraction is a statement of the retracted Episode.
    let statements = w
        .caller()
        .list_node_statements(w.tenant, node)
        .await
        .unwrap();
    assert_eq!(statements.len(), 2);
    for s in &statements {
        assert_eq!(s.kind, StatementKind::Retraction);
        assert_eq!(s.episode, e);
        assert_eq!(s.recorded_at, done.recorded_at);
    }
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

    // The Retraction withdraws E's Contribution, and F's gives the Version
    // the same values over the same Valid time, so it stays current.
    assert!(done.retracted.is_empty(), "{:?}", done.retracted);
    let now = w.read(node, at(2024, 3, 1)).await.unwrap();
    assert_eq!(now.id, version.id, "the same Version, untouched");
    assert!(now.recorded_to.is_none());
    let statements = w
        .caller()
        .list_node_statements(w.tenant, node)
        .await
        .unwrap();
    assert_eq!(statements.len(), 1, "the Retraction is recorded");
    assert_eq!(statements[0].kind, StatementKind::Retraction);
    assert_eq!(statements[0].episode, e);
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

    assert_eq!(done.retracted, vec![version.id]);
    assert!(w.read(node, at(2024, 3, 1)).await.is_none());
    assert_eq!(
        w.caller()
            .list_node_statements(w.tenant, node)
            .await
            .unwrap()
            .len(),
        1,
        "one Retraction, not one for each Citation"
    );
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
    // the Episode remain, and the Retraction is added to them.
    let after = w.rows_of(e).await;
    assert_eq!(after.0, rows.0 + 1, "one more Contribution: the null");
    assert_eq!(after.1, rows.1, "no Citation deleted");
    assert_eq!(after.2, rows.2 + 1, "the Retraction is a statement");
    assert_eq!(after.3, 1, "the Episode stays");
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
    let statements = w
        .caller()
        .list_edge_statements(w.tenant, edge)
        .await
        .unwrap();
    assert_eq!(statements.len(), 1);
    assert_eq!(statements[0].kind, StatementKind::Retraction);
    assert_eq!(statements[0].episode, e);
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
    assert_eq!(
        w.caller()
            .list_node_statements(w.tenant, node)
            .await
            .unwrap()
            .len(),
        1
    );

    let missing = w
        .caller()
        .retract_episode(w.tenant, EpisodeId(uuid::Uuid::nil()))
        .await;
    assert!(
        matches!(missing, Err(Error::InvalidWrite(_))),
        "{missing:?}"
    );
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

// The criterion #9 gives: ranked merge applies to a Retraction made by
// Retract Episode.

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

    match refused {
        Err(Error::InvalidWrite(m)) => assert!(m.contains("retracted"), "{m}"),
        other => panic!("the write committed: {other:?}"),
    }
    assert_eq!(
        w.rows_of(e).await,
        (0, 0, 0, 1),
        "the refused write left no Contribution or Citation of the Episode"
    );
}

#[tokio::test]
async fn a_write_that_cites_an_already_retracted_episode_beside_a_standing_one_commits() {
    let w = World::new().await;
    let standing = w.episode(at(2024, 1, 1), None).await;
    let node = w
        .account(standing, ValidTime::since(at(2024, 1, 1)), "gold")
        .await;
    let retracted = w.episode(at(2024, 2, 1), None).await;
    w.retract_episode(retracted).await;

    // The same value again: no new Version, and the Version the standing
    // Episode cites gains the retracted Episode's Citation.
    w.write(
        node,
        retracted,
        ValidTime::since(at(2024, 1, 1)),
        json!({ "plan": "gold" }),
    )
    .await;

    let current = w.read(node, at(2024, 3, 1)).await.unwrap();
    let mut cited: Vec<EpisodeId> = w
        .citing(current.id)
        .await
        .into_iter()
        .map(|c| c.0)
        .collect();
    cited.sort_by_key(|v| v.0);
    cited.dedup();
    let mut expected = vec![standing, retracted];
    expected.sort_by_key(|v| v.0);
    assert_eq!(cited, expected);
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
async fn erasing_another_episode_after_retract_episode_replays_its_retractions_by_the_same_rule() {
    // A ranked account: gold and a name from Authority 1 since January, basic
    // from Authority 3 since April, and silver from Authority 5 over
    // [Apr, Jun). When Retract Episode retracts the basic Episode, the
    // Version over [Apr, Jun) does not cite it. Erasing the silver Episode
    // replays the Retraction step, where that Version cites the basic
    // Episode beside the one that supplies the name.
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
    /// It moves the retracted Episode's Contributions too, and the
    /// Retraction's end with them, or the retracted value would come back
    /// over [Jul, Sep).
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
async fn an_outranking_bound_stated_after_retract_episode_moves_the_retraction_on_a_node_as_after_erasure()
 {
    let t = retract_matches_erase(false, OtherWrite::OutrankingBoundAfter).await;
    moved_to_september(&t, false);
}

#[tokio::test]
async fn an_outranking_bound_stated_after_retract_episode_moves_the_retraction_on_an_edge_as_after_erasure()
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
