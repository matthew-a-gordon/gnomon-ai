//! Seam 1, Correction, End of validity and Retraction: each is a statement of
//! the Episode that makes it, held like a Contribution, and the earlier
//! Version stays readable As-of an earlier known-at instant, through the Rust
//! core's Store API against real Postgres (ADR-0007, ADR-0008). A write in a
//! transaction that another write to its Node or Edge overtook, a statement
//! or bound statement among them, is refused so the caller runs it again
//! (#259, ADR-0026). The adversarial cases live in sql_boundary.rs.

#![allow(clippy::unwrap_used)]

mod support;

use gnomon::{
    AsOf, Bound, BoundChange, BoundSide, BoundStatement, EdgeId, EndOfValidity, EpisodeId, Error,
    KindOf, MergeRule, NewEdge, NewEpisode, NewKind, NewNode, NodeId, NodeVersion, Patch,
    Precision, Retraction, Scope, StatementKind, Store, TenantId, ValidTime, WriteOutcome,
    WriteStatus,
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

    async fn retract(
        &self,
        node: NodeId,
        episode: EpisodeId,
        version: gnomon::VersionId,
    ) -> WriteOutcome {
        self.caller()
            .retract_node_version(self.tenant, node, &Retraction { episode, version })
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

    async fn count(&self, sql: &str, id: uuid::Uuid) -> i64 {
        self.db
            .admin()
            .await
            .query_typed(sql, &[(&id, Type::UUID)])
            .await
            .unwrap()[0]
            .get(0)
    }
}

#[tokio::test]
async fn a_correction_replaces_the_earlier_version_for_the_same_valid_time_and_it_stays_readable_before()
 {
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let vt = ValidTime::between(at(2024, 1, 1), at(2024, 6, 1));
    let node = w.account(first, vt, "gold").await;
    let earlier = w.read(node, at(2024, 3, 1)).await.unwrap();
    let before = earlier.recorded_from;

    let second = w.episode(at(2024, 2, 1), None).await;
    let outcome = w.correct(node, second, vt, "silver").await;
    assert_eq!(outcome.status, WriteStatus::Written);
    assert_eq!(outcome.opened.len(), 1);

    let now = w.read(node, at(2024, 3, 1)).await.unwrap();
    assert_eq!(now.values["plan"], "silver");
    assert_eq!(now.valid_time, earlier.valid_time, "the same Valid time");
    assert_ne!(now.id, earlier.id);

    // Read As-of before the Correction: the earlier Version, now closed.
    let then = w
        .read_as_of(node, at(2024, 3, 1), before)
        .await
        .expect("the earlier Version is still readable");
    assert_eq!(then.id, earlier.id);
    assert_eq!(then.values["plan"], "gold");
    assert_eq!(then.recorded_to, Some(outcome.recorded_at));
    assert_eq!(
        then.recorded_from, before,
        "its Recorded time is not rewritten"
    );
}

#[tokio::test]
async fn an_end_of_validity_closes_what_the_version_stated_at_the_stated_valid_time_and_it_stays_current_before()
 {
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let node = w
        .account(first, ValidTime::since(at(2024, 1, 1)), "gold")
        .await;
    let earlier = w.read(node, at(2024, 3, 1)).await.unwrap();

    let ended = w.episode(at(2024, 5, 1), None).await;
    let outcome = w.end(node, ended, at(2024, 4, 1)).await;
    assert_eq!(outcome.status, WriteStatus::Written);

    // Current As-of an earlier valid-at instant, not from the stated one.
    let now = w.read(node, at(2024, 3, 1)).await.unwrap();
    assert_eq!(now.values["plan"], "gold");
    assert_eq!(now.valid_time.to, Bound::At(at(2024, 4, 1)));
    assert_eq!(w.plan(node, at(2024, 4, 1)).await, None);
    assert_eq!(w.plan(node, at(2024, 9, 1)).await, None);

    // As-of before the End of validity the Version had no end.
    let then = w
        .read_as_of(node, at(2024, 9, 1), earlier.recorded_from)
        .await
        .expect("before the statement the Version still held in September");
    assert_eq!(then.id, earlier.id);
    assert_eq!(then.values["plan"], "gold");
}

#[tokio::test]
async fn a_retraction_stops_the_version_being_current_and_it_stays_readable_before() {
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let node = w
        .account(
            first,
            ValidTime::between(at(2024, 1, 1), at(2024, 6, 1)),
            "gold",
        )
        .await;
    let version = w.read(node, at(2024, 3, 1)).await.unwrap();

    let later = w.episode(at(2024, 7, 1), None).await;
    let outcome = w.retract(node, later, version.id).await;
    assert_eq!(outcome.status, WriteStatus::Written);
    assert!(
        outcome.opened.is_empty(),
        "a Retraction opens no Version: nothing is left to hold"
    );

    for day in [at(2024, 1, 1), at(2024, 3, 1), at(2024, 5, 31)] {
        assert_eq!(w.read(node, day).await, None, "never true, at any valid-at");
    }
    let then = w
        .read_as_of(node, at(2024, 3, 1), version.recorded_from)
        .await
        .expect("the retracted Version stays readable before the Retraction");
    assert_eq!(then.id, version.id);
    assert_eq!(then.values["plan"], "gold");
    assert_eq!(then.recorded_to, Some(outcome.recorded_at));
}

#[tokio::test]
async fn each_of_the_three_records_the_episode_that_made_it() {
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let vt = ValidTime::since(at(2024, 1, 1));
    let node = w.account(first, vt, "gold").await;

    let correcting = w.episode(at(2024, 2, 1), None).await;
    let corrected = w.correct(node, correcting, vt, "silver").await;
    let ending = w.episode(at(2024, 3, 1), None).await;
    w.end(node, ending, at(2024, 6, 1)).await;
    let version = w.read(node, at(2024, 4, 1)).await.unwrap();
    let retracting = w.episode(at(2024, 4, 1), None).await;
    w.retract(node, retracting, version.id).await;

    let held = w
        .caller()
        .list_node_statements(w.tenant, node)
        .await
        .unwrap();
    let summary: Vec<_> = held.iter().map(|s| (s.kind, s.episode)).collect();
    assert_eq!(
        summary,
        vec![
            (StatementKind::Correction, correcting),
            (StatementKind::EndOfValidity, ending),
            (StatementKind::Retraction, retracting),
        ]
    );
    assert_eq!(held[0].version, None, "a Correction names no ended Version");
    assert!(held[1].version.is_some());
    assert_eq!(held[2].version, Some(version.id));
    assert_eq!(held[1].valid_time.from, Bound::At(at(2024, 6, 1)));
    assert_eq!(held[2].valid_time.to, Bound::At(at(2024, 6, 1)));

    // The Correction's Version also cites its Episode, as any write's does.
    let cited = w
        .caller()
        .list_citations(w.tenant, corrected.opened[0])
        .await
        .unwrap();
    assert!(
        cited
            .iter()
            .any(|c| c.episode == correcting && c.property == "plan")
    );
}

#[tokio::test]
async fn an_end_of_validity_of_an_edge_leaves_it_holding_no_version_whatever_values_remain() {
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let edge = w.edge(first, ValidTime::since(at(2024, 1, 1))).await;
    let earlier = w
        .caller()
        .read_edge(w.tenant, edge, AsOf::current(at(2024, 2, 1)))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(earlier.values["share"], 40);

    let ending = w.episode(at(2024, 5, 1), None).await;
    let outcome = w
        .caller()
        .end_edge_validity(
            w.tenant,
            edge,
            &EndOfValidity {
                episode: ending,
                at: Bound::At(at(2024, 4, 1)),
            },
        )
        .await
        .unwrap();
    assert_eq!(outcome.status, WriteStatus::Written);

    assert!(w.edge_holds(edge, at(2024, 3, 1)).await);
    assert!(!w.edge_holds(edge, at(2024, 4, 1)).await);
    assert!(!w.edge_holds(edge, at(2025, 1, 1)).await);
    // The Valid time of the earlier Version is closed, not rewritten.
    let still = w
        .caller()
        .read_edge(
            w.tenant,
            edge,
            AsOf::at(at(2024, 9, 1), earlier.recorded_from),
        )
        .await
        .unwrap()
        .expect("as-of before the statement the Edge held in September");
    assert_eq!(still.id, earlier.id);

    let held = w
        .caller()
        .list_edge_statements(w.tenant, edge)
        .await
        .unwrap();
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].kind, StatementKind::EndOfValidity);
    assert_eq!(held[0].episode, ending);
}

#[tokio::test]
async fn with_ranked_merge_on_a_lower_authority_statement_does_not_end_a_higher_authority_version()
{
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await;
    let high = w.episode(at(2024, 1, 1), Some(10)).await;
    let vt = ValidTime::between(at(2024, 1, 1), at(2024, 6, 1));
    let node = w.account(high, vt, "gold").await;
    let version = w.read(node, at(2024, 3, 1)).await.unwrap();

    // A later, lower-Authority Episode corrects, ends and retracts.
    let low = w.episode(at(2024, 8, 1), Some(0)).await;
    let corrected = w.correct(node, low, vt, "basic").await;
    assert_eq!(corrected.status, WriteStatus::Unchanged);
    let ended = w.end(node, low, at(2024, 3, 1)).await;
    assert_eq!(ended.status, WriteStatus::Unchanged);
    let retracted = w.retract(node, low, version.id).await;
    assert_eq!(retracted.status, WriteStatus::Unchanged);

    let now = w.read(node, at(2024, 4, 1)).await.unwrap();
    assert_eq!(
        now.id, version.id,
        "the Version is the one the higher Authority gave"
    );
    assert_eq!(now.values["plan"], "gold");
    assert_eq!(now.valid_time.to, Bound::At(at(2024, 6, 1)));
    assert!(now.recorded_to.is_none());

    // All three stay held, and an equal Authority would have won.
    let held = w
        .caller()
        .list_node_statements(w.tenant, node)
        .await
        .unwrap();
    assert_eq!(held.len(), 3);
    assert!(held.iter().all(|s| s.episode == low));
}

#[tokio::test]
async fn with_ranked_merge_on_a_lower_authority_end_of_validity_of_an_edge_loses_where_a_higher_authority_says_it_holds()
 {
    let w = World::new().await;
    w.set_rule("owns", MergeRule::Ranked).await;
    let high = w.episode(at(2024, 1, 1), Some(10)).await;
    let edge = w.edge(high, ValidTime::since(at(2024, 1, 1))).await;

    let low = w.episode(at(2024, 8, 1), Some(0)).await;
    let outcome = w
        .caller()
        .end_edge_validity(
            w.tenant,
            edge,
            &EndOfValidity {
                episode: low,
                at: Bound::At(at(2024, 4, 1)),
            },
        )
        .await
        .unwrap();
    assert_eq!(outcome.status, WriteStatus::Unchanged);
    assert!(
        w.edge_holds(edge, at(2024, 6, 1)).await,
        "the higher Authority says it holds"
    );

    // Erasing the higher-Authority Episode's rows lets the held statement
    // take effect. A peer of the lower Authority, dated before it, had stated
    // that the Edge holds from January on, so only the End of validity ends
    // it: the Edge then holds until April.
    let peer = w.episode(at(2024, 7, 1), Some(0)).await;
    w.caller()
        .write_edge(
            w.tenant,
            edge,
            &Patch::new(peer, ValidTime::since(at(2024, 1, 1)), Map::new()),
        )
        .await
        .unwrap();
    assert!(
        w.edge_holds(edge, at(2024, 6, 1)).await,
        "the higher Authority still wins"
    );
    w.erase_rows_of(high).await;
    let again = w.episode(at(2024, 9, 1), Some(0)).await;
    w.caller()
        .write_edge(
            w.tenant,
            edge,
            &Patch::new(
                again,
                ValidTime::between(at(2024, 1, 1), at(2024, 1, 2)),
                Map::new(),
            ),
        )
        .await
        .unwrap();
    assert!(w.edge_holds(edge, at(2024, 1, 15)).await);
    assert!(
        !w.edge_holds(edge, at(2024, 6, 1)).await,
        "the held End of validity took effect"
    );
}

#[tokio::test]
async fn a_held_statement_is_found_by_the_episodes_rows_and_takes_effect_when_the_higher_authority_episode_is_erased()
 {
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await;
    let (node, low, _) = held_end(&w).await;

    // What Retract Episode of `low` must delete: a statement row and the
    // Contributions that carry its id, all keyed by the Episode.
    assert_eq!(
        w.count(
            "select count(*) from gnomon.statement where episode_id = $1",
            low.0
        )
        .await,
        1
    );
    assert_eq!(
        w.count(
            "select count(*) from gnomon.contribution
             where episode_id = $1 and statement_id is not null",
            low.0
        )
        .await,
        1,
        "the End of validity of the Node's one property"
    );
    assert_eq!(w.plan(node, at(2024, 6, 1)).await.as_deref(), Some("gold"));
}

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
async fn deleting_the_higher_authority_episodes_rows_lets_a_held_statement_take_effect() {
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await;
    let (node, _, high) = held_end(&w).await;

    w.erase_rows_of(high).await;
    w.recompute(node).await;
    assert_eq!(
        w.plan(node, at(2024, 2, 1)).await.as_deref(),
        Some("silver")
    );
    assert_eq!(
        w.plan(node, at(2024, 6, 1)).await,
        None,
        "the held End of validity now ends the peer's plan in April"
    );
}

#[tokio::test]
async fn deleting_the_lower_authority_episodes_rows_removes_the_held_statement() {
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await;
    let (node, low, high) = held_end(&w).await;

    // Delete what the Episode owns, as Retract Episode will.
    w.erase_rows_of(low).await;
    assert!(
        w.caller()
            .list_node_statements(w.tenant, node)
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(
        w.count(
            "select count(*) from gnomon.contribution where episode_id = $1",
            low.0
        )
        .await,
        0
    );

    // Erasing the higher Episode now leaves no End of validity to take
    // effect: the peer's plan runs on.
    w.erase_rows_of(high).await;
    w.recompute(node).await;
    assert_eq!(
        w.plan(node, at(2024, 6, 1)).await.as_deref(),
        Some("silver")
    );
}

#[tokio::test]
async fn a_statement_with_nothing_to_act_on_is_refused() {
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let node = w
        .account(
            first,
            ValidTime::between(at(2024, 1, 1), at(2024, 6, 1)),
            "gold",
        )
        .await;
    let version = w.read(node, at(2024, 3, 1)).await.unwrap();
    let ep = w.episode(at(2024, 7, 1), None).await;

    // A Correction of a Valid time no current Version of the Node covers:
    // one another Node's Version covers, one that only touches the Version
    // at either end, one before it, and one only a closed Version covers.
    let other = w
        .account(first, ValidTime::since(at(2024, 1, 1)), "silver")
        .await;
    let ended = w
        .account(
            first,
            ValidTime::between(at(2024, 1, 1), at(2024, 12, 1)),
            "bronze",
        )
        .await;
    w.end(ended, ep, at(2024, 6, 1)).await;
    assert_eq!(
        w.plan(other, at(2025, 1, 15)).await.as_deref(),
        Some("silver")
    );
    for (node, from, to) in [
        (node, at(2025, 1, 1), at(2025, 2, 1)),
        (node, at(2024, 6, 1), at(2024, 7, 1)),
        (node, at(2023, 12, 1), at(2024, 1, 1)),
        (node, at(2023, 1, 1), at(2023, 2, 1)),
        (ended, at(2024, 8, 1), at(2024, 9, 1)),
    ] {
        let e = w
            .caller()
            .correct_node(
                w.tenant,
                node,
                &Patch::new(
                    ep,
                    ValidTime::between(from, to),
                    values(json!({ "plan": "x" })),
                ),
            )
            .await
            .unwrap_err();
        assert!(
            matches!(&e, Error::InvalidWrite(m) if m.contains("to correct")),
            "[{from}, {to}): {e}"
        );
    }

    // An End of validity at an instant no current Version spans, at its
    // start or its end, or one only a closed Version spans.
    for (node, when) in [
        (node, at(2024, 7, 1)),
        (node, at(2024, 1, 1)),
        (node, at(2024, 6, 1)),
        (ended, at(2024, 8, 1)),
    ] {
        let e = w
            .caller()
            .end_node_validity(
                w.tenant,
                node,
                &EndOfValidity {
                    episode: ep,
                    at: Bound::At(when),
                },
            )
            .await
            .unwrap_err();
        assert!(
            matches!(&e, Error::InvalidWrite(m) if m.contains("has no current Version that holds across")),
            "{when}: {e}"
        );
    }

    // An End of validity that cites an Episode of another Scope, by a caller
    // who sees both.
    let both = w
        .store
        .as_user(support::user(w.tenant, &["billing", SCOPE]));
    let billing = both
        .record_episode(&NewEpisode {
            tenant: Some(w.tenant),
            scope: Scope::new("billing"),
            content: "an Episode of billing".into(),
            reference_time: at(2024, 7, 1),
            authority: None,
        })
        .await
        .unwrap();
    let e = both
        .end_node_validity(
            w.tenant,
            node,
            &EndOfValidity {
                episode: billing,
                at: Bound::At(at(2024, 3, 1)),
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&e, Error::InvalidWrite(m) if m.contains("is not visible in the Node's Scope")),
        "{e}"
    );

    // A Retraction of another Node's current Version.
    let theirs = w.read(other, at(2024, 3, 1)).await.unwrap();
    let e = w
        .caller()
        .retract_node_version(
            w.tenant,
            node,
            &Retraction {
                episode: ep,
                version: theirs.id,
            },
        )
        .await
        .unwrap_err();
    assert!(
        matches!(&e, Error::InvalidWrite(m) if m.contains("not a current Version")),
        "{e}"
    );

    // A Retraction of a Version that is no longer current.
    w.retract(node, ep, version.id).await;
    let e = w
        .caller()
        .retract_node_version(
            w.tenant,
            node,
            &Retraction {
                episode: ep,
                version: version.id,
            },
        )
        .await
        .unwrap_err();
    assert!(matches!(e, Error::InvalidWrite(m) if m.contains("not a current Version")));
}

// A write in a transaction that started before another transaction wrote the
// same Node or Edge is refused with a serialization failure, whatever kind of
// write committed in between, and the caller runs the transaction again
// (#259, ADR-0026). The merge checks it once for every entry point.

/// The Node or Edge a stale write patches.
#[derive(Clone, Copy)]
enum Target {
    Node(NodeId),
    Edge(EdgeId),
}

impl World {
    /// Opens a transaction, lets `between` commit on other connections, then
    /// writes `patch` to `target` in the transaction and commits it. Returns
    /// what the write returned.
    async fn write_after(
        &self,
        target: Target,
        patch: &Patch,
        between: impl std::future::Future<Output = ()>,
    ) -> Result<WriteOutcome, Error> {
        self.run_after(
            async |_| (),
            between,
            async |tx, ()| match target {
                Target::Node(node) => tx.write_node(node, patch).await,
                Target::Edge(edge) => tx.write_edge(edge, patch).await,
            },
        )
        .await
    }

    /// States the end of the current Version of `node` that covers
    /// 2024-03-01 as some time in 2030, citing `episode`.
    async fn state_end_in_2030(&self, node: NodeId, episode: EpisodeId) {
        let version = self.read(node, at(2024, 3, 1)).await.unwrap().id;
        self.caller()
            .state_bound(self.tenant, node, &end_in_2030(episode, version))
            .await
            .unwrap();
    }
}

/// Some time in 2030.
fn in_2030() -> Bound {
    Bound::Period {
        at: at(2030, 1, 1),
        precision: Precision::Year,
    }
}

fn end_in_2030(episode: EpisodeId, version: gnomon::VersionId) -> BoundStatement {
    BoundStatement {
        episode,
        version,
        side: BoundSide::End,
        bound: in_2030(),
    }
}

/// A patch of the plan over part of 2024.
fn spring_patch(episode: EpisodeId, plan: &str) -> Patch {
    Patch::new(
        episode,
        ValidTime::between(at(2024, 3, 1), at(2024, 6, 1)),
        values(json!({ "plan": plan })),
    )
}

/// The write was refused as the merge refuses a transaction that a later
/// one overtook: a conflict the caller runs again, with SQLSTATE 40001.
fn assert_overtaken<T: std::fmt::Debug>(written: Result<T, Error>) {
    let e = written.unwrap_err();
    let Error::Conflict(pg) = &e else {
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
async fn a_write_in_a_transaction_that_started_before_a_bound_statement_committed_is_refused_and_runs_again()
 {
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let node = w.account(first, ValidTime::UNKNOWN, "basic").await;
    let bounding = w.episode(at(2024, 2, 1), None).await;
    let patching = w.episode(at(2024, 3, 1), None).await;
    let patch = spring_patch(patching, "pro");

    assert_overtaken(
        w.write_after(
            Target::Node(node),
            &patch,
            w.state_end_in_2030(node, bounding),
        )
        .await,
    );

    // Run again from the start, the transaction sees the bound and merges
    // the patch with it.
    w.write_after(Target::Node(node), &patch, async {})
        .await
        .unwrap();
    assert_eq!(w.plan(node, at(2024, 4, 1)).await.as_deref(), Some("pro"));
    assert_eq!(w.plan(node, at(2025, 1, 1)).await.as_deref(), Some("basic"));
    let later = w.read(node, at(2025, 1, 1)).await.unwrap();
    assert_eq!(
        later.valid_time.to,
        in_2030(),
        "the bound statement still ends the Version after the patch"
    );
    assert_eq!(w.plan(node, at(2031, 6, 1)).await, None);
}

#[tokio::test]
async fn a_write_in_a_transaction_that_started_before_retract_episode_of_a_bound_statement_committed_is_refused()
 {
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let node = w.account(first, ValidTime::UNKNOWN, "basic").await;
    let bounding = w.episode(at(2024, 2, 1), None).await;
    w.state_end_in_2030(node, bounding).await;
    let patching = w.episode(at(2024, 3, 1), None).await;
    let patch = spring_patch(patching, "pro");

    assert_overtaken(
        w.write_after(Target::Node(node), &patch, async {
            w.caller()
                .retract_episode(w.tenant, bounding)
                .await
                .unwrap();
        })
        .await,
    );

    // Run again, the write merges with the bound withdrawn: the plan holds
    // past 2030 again.
    w.write_after(Target::Node(node), &patch, async {})
        .await
        .unwrap();
    assert_eq!(w.plan(node, at(2024, 4, 1)).await.as_deref(), Some("pro"));
    assert_eq!(w.plan(node, at(2031, 6, 1)).await.as_deref(), Some("basic"));
}

#[tokio::test]
async fn a_write_in_a_transaction_that_started_before_retract_episode_closed_every_version_is_refused()
 {
    // Retract Episode of the only Episode a Node has closes its Versions and
    // opens none. Its Retractions are Contributions recorded after the
    // transaction started, which refuse the write.
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let node = w.account(first, ValidTime::UNKNOWN, "basic").await;
    let patching = w.episode(at(2024, 3, 1), None).await;
    let patch = spring_patch(patching, "pro");

    assert_overtaken(
        w.write_after(Target::Node(node), &patch, async {
            let retraction = w.caller().retract_episode(w.tenant, first).await.unwrap();
            assert_eq!(retraction.retracted.len(), 1);
        })
        .await,
    );

    w.write_after(Target::Node(node), &patch, async {})
        .await
        .unwrap();
    assert_eq!(w.plan(node, at(2024, 4, 1)).await.as_deref(), Some("pro"));
    assert_eq!(w.plan(node, at(2025, 1, 1)).await, None);
}

#[tokio::test]
async fn a_write_in_a_transaction_that_started_before_retract_episode_opened_a_version_and_closed_none_is_refused()
 {
    // Basic over the first half of 2024, which a bound statement ends in
    // April, and then pro over January to April from a later Episode, which
    // wins wherever basic still holds. Retract Episode of the bound's
    // Episode records no Retraction, since that Episode cites no Version,
    // and gives basic back April to June, where nothing held: it opens a
    // Version there and closes none. Only that Version shows the later
    // write.
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let node = w
        .account(
            first,
            ValidTime::between(at(2024, 1, 1), at(2024, 6, 1)),
            "basic",
        )
        .await;
    let bounding = w.episode(at(2024, 2, 1), None).await;
    let version = w.read(node, at(2024, 3, 1)).await.unwrap().id;
    w.caller()
        .state_bound(
            w.tenant,
            node,
            &BoundStatement {
                episode: bounding,
                version,
                side: BoundSide::End,
                bound: Bound::At(at(2024, 4, 1)),
            },
        )
        .await
        .unwrap();
    let later = w.episode(at(2024, 3, 1), None).await;
    w.write(
        node,
        later,
        ValidTime::between(at(2024, 1, 1), at(2024, 4, 1)),
        json!({ "plan": "pro" }),
    )
    .await;
    assert_eq!(w.plan(node, at(2024, 2, 1)).await.as_deref(), Some("pro"));
    assert_eq!(w.plan(node, at(2024, 5, 1)).await, None);
    let patching = w.episode(at(2024, 4, 1), None).await;
    let patch = Patch::new(
        patching,
        ValidTime::between(at(2024, 5, 1), at(2024, 8, 1)),
        values(json!({ "plan": "gold" })),
    );

    assert_overtaken(
        w.write_after(Target::Node(node), &patch, async {
            w.caller()
                .retract_episode(w.tenant, bounding)
                .await
                .unwrap();
            assert_eq!(w.plan(node, at(2024, 5, 1)).await.as_deref(), Some("basic"));
        })
        .await,
    );

    // Run again, the write merges with the bound withdrawn.
    w.write_after(Target::Node(node), &patch, async {})
        .await
        .unwrap();
    assert_eq!(w.plan(node, at(2024, 2, 1)).await.as_deref(), Some("pro"));
    assert_eq!(
        w.plan(node, at(2024, 4, 15)).await.as_deref(),
        Some("basic")
    );
    assert_eq!(w.plan(node, at(2024, 7, 1)).await.as_deref(), Some("gold"));
    assert_eq!(w.plan(node, at(2024, 9, 1)).await, None);
}

#[tokio::test]
async fn a_write_in_a_transaction_that_started_before_retract_episode_closed_a_version_and_opened_none_is_refused()
 {
    // Basic over the first half of 2024, which a bound statement extends to
    // 2026, and pro over March to December from a later Episode. Retract
    // Episode of the bound's Episode records no Retraction, since that
    // Episode cites no Version, and closes basic's Version from December
    // without opening one. Only that closed Version shows the later write.
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let node = w
        .account(
            first,
            ValidTime::between(at(2024, 1, 1), at(2024, 6, 1)),
            "basic",
        )
        .await;
    let bounding = w.episode(at(2024, 2, 1), None).await;
    let version = w.read(node, at(2024, 3, 1)).await.unwrap().id;
    w.caller()
        .state_bound(
            w.tenant,
            node,
            &BoundStatement {
                episode: bounding,
                version,
                side: BoundSide::End,
                bound: Bound::At(at(2026, 1, 1)),
            },
        )
        .await
        .unwrap();
    let later = w.episode(at(2024, 3, 1), None).await;
    w.write(
        node,
        later,
        ValidTime::between(at(2024, 3, 1), at(2024, 12, 1)),
        json!({ "plan": "pro" }),
    )
    .await;
    assert_eq!(w.plan(node, at(2025, 1, 1)).await.as_deref(), Some("basic"));
    let patching = w.episode(at(2024, 4, 1), None).await;
    let patch = Patch::new(
        patching,
        ValidTime::between(at(2025, 1, 1), at(2025, 6, 1)),
        values(json!({ "plan": "gold" })),
    );

    assert_overtaken(
        w.write_after(Target::Node(node), &patch, async {
            w.caller()
                .retract_episode(w.tenant, bounding)
                .await
                .unwrap();
        })
        .await,
    );

    // Run again, the write merges with the bound withdrawn: basic ends in
    // June 2024 again, under pro.
    w.write_after(Target::Node(node), &patch, async {})
        .await
        .unwrap();
    assert_eq!(w.plan(node, at(2024, 2, 1)).await.as_deref(), Some("basic"));
    assert_eq!(w.plan(node, at(2024, 8, 1)).await.as_deref(), Some("pro"));
    assert_eq!(w.plan(node, at(2024, 12, 15)).await, None);
    assert_eq!(w.plan(node, at(2025, 3, 1)).await.as_deref(), Some("gold"));
}

#[tokio::test]
async fn a_write_to_an_edge_in_a_transaction_that_started_before_a_bound_statement_committed_is_refused()
 {
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let edge = w.edge(first, ValidTime::UNKNOWN).await;
    let bounding = w.episode(at(2024, 2, 1), None).await;
    let patching = w.episode(at(2024, 3, 1), None).await;
    let patch = Patch::new(
        patching,
        ValidTime::between(at(2024, 3, 1), at(2024, 6, 1)),
        values(json!({ "share": 41 })),
    );

    assert_overtaken(
        w.write_after(Target::Edge(edge), &patch, async {
            let version = w
                .caller()
                .read_edge(w.tenant, edge, AsOf::current(at(2024, 3, 1)))
                .await
                .unwrap()
                .unwrap()
                .id;
            w.caller()
                .state_edge_bound(w.tenant, edge, &end_in_2030(bounding, version))
                .await
                .unwrap();
        })
        .await,
    );

    w.write_after(Target::Edge(edge), &patch, async {})
        .await
        .unwrap();
    assert!(w.edge_holds(edge, at(2025, 1, 1)).await);
    assert!(!w.edge_holds(edge, at(2031, 6, 1)).await);
}

#[tokio::test]
async fn a_write_in_a_transaction_that_started_before_an_end_of_validity_or_a_retraction_committed_is_refused()
 {
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let ending = w.episode(at(2024, 2, 1), None).await;
    let patching = w.episode(at(2024, 3, 1), None).await;
    let patch = spring_patch(patching, "pro");

    let ended = w.account(first, ValidTime::UNKNOWN, "basic").await;
    assert_overtaken(
        w.write_after(Target::Node(ended), &patch, async {
            w.end(ended, ending, at(2025, 1, 1)).await;
        })
        .await,
    );

    let retracted = w.account(first, ValidTime::UNKNOWN, "basic").await;
    let version = w.read(retracted, at(2024, 3, 1)).await.unwrap().id;
    assert_overtaken(
        w.write_after(Target::Node(retracted), &patch, async {
            w.retract(retracted, ending, version).await;
        })
        .await,
    );
}

#[tokio::test]
async fn a_write_in_a_transaction_that_started_after_the_other_committed_or_that_wrote_the_node_itself_is_not_refused()
 {
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let node = w.account(first, ValidTime::UNKNOWN, "basic").await;
    let bounding = w.episode(at(2024, 2, 1), None).await;
    w.state_end_in_2030(node, bounding).await;

    // The transaction starts after the bound statement committed.
    let patching = w.episode(at(2024, 3, 1), None).await;
    w.write_after(Target::Node(node), &spring_patch(patching, "pro"), async {})
        .await
        .unwrap();
    assert_eq!(w.plan(node, at(2024, 4, 1)).await.as_deref(), Some("pro"));

    // Several writes to the Node in one transaction: each after the first
    // finds Versions the transaction itself opened and closed.
    let mut tx = w.caller().transaction(w.tenant).await.unwrap();
    tx.write_node(node, &spring_patch(patching, "gold"))
        .await
        .unwrap();
    tx.write_node(
        node,
        &Patch::new(
            patching,
            ValidTime::between(at(2024, 7, 1), at(2024, 9, 1)),
            values(json!({ "plan": "silver" })),
        ),
    )
    .await
    .unwrap();
    tx.end_node_validity(
        node,
        &EndOfValidity {
            episode: patching,
            at: Bound::At(at(2028, 1, 1)),
        },
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(w.plan(node, at(2024, 4, 1)).await.as_deref(), Some("gold"));
    assert_eq!(
        w.plan(node, at(2024, 8, 1)).await.as_deref(),
        Some("silver")
    );
    assert_eq!(w.plan(node, at(2027, 1, 1)).await.as_deref(), Some("basic"));
    assert_eq!(w.plan(node, at(2029, 1, 1)).await, None);
}

#[tokio::test]
async fn a_write_in_a_transaction_that_started_before_a_restatement_committed_is_refused_and_before_another_episode_s_retraction_is_not()
 {
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let node = w.account(first, ValidTime::UNKNOWN, "basic").await;
    let version = w.read(node, at(2024, 4, 1)).await.unwrap().id;

    // A restatement of the current value records a Contribution and
    // changes no Version, and the merge that started before it would not
    // count it.
    let restating = w.episode(at(2024, 2, 1), None).await;
    let patching = w.episode(at(2024, 3, 1), None).await;
    let refused = w
        .write_after(Target::Node(node), &spring_patch(patching, "pro"), async {
            w.write(
                node,
                restating,
                ValidTime::UNKNOWN,
                json!({ "plan": "basic" }),
            )
            .await;
            assert_eq!(w.read(node, at(2024, 4, 1)).await.unwrap().id, version);
        })
        .await;
    assert!(matches!(refused, Err(Error::Conflict(_))), "{refused:?}");

    // The Retraction of an Episode with no Contribution to the Node, though
    // one to another Node of its Scope, leaves the write alone.
    let other = w.episode(at(2024, 4, 1), None).await;
    w.account(other, ValidTime::UNKNOWN, "basic").await;
    w.write_after(Target::Node(node), &spring_patch(patching, "pro"), async {
        w.caller().retract_episode(w.tenant, other).await.unwrap();
    })
    .await
    .unwrap();
    assert_eq!(w.plan(node, at(2024, 4, 1)).await.as_deref(), Some("pro"));
}

#[tokio::test]
async fn a_write_in_a_transaction_that_started_before_an_erasure_committed_merges_what_the_erasure_left()
 {
    // An Erasure replays history at the instants it was recorded, so it
    // leaves no Version recorded after a transaction that was already open
    // started unless another write recorded one, which refuses the write
    // on its own. The write is not refused for the Erasure: it takes the
    // Node's lock after the Erasure commits and merges what remains.
    let w = World::new().await;
    w.db.grant_erasure("gnomon_worker").await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let node = w.account(first, ValidTime::UNKNOWN, "basic").await;
    let erased = w.episode(at(2024, 2, 1), None).await;
    w.write(
        node,
        erased,
        ValidTime::between(at(2024, 3, 1), at(2024, 6, 1)),
        json!({ "plan": "trial" }),
    )
    .await;
    w.state_end_in_2030(node, erased).await;
    let patching = w.episode(at(2024, 3, 1), None).await;
    let patch = Patch::new(
        patching,
        ValidTime::between(at(2025, 3, 1), at(2025, 6, 1)),
        values(json!({ "plan": "pro" })),
    );

    w.write_after(Target::Node(node), &patch, async {
        w.caller().erase_episode(w.tenant, erased).await.unwrap();
    })
    .await
    .unwrap();
    assert_eq!(w.plan(node, at(2024, 4, 1)).await.as_deref(), Some("basic"));
    assert_eq!(w.plan(node, at(2025, 4, 1)).await.as_deref(), Some("pro"));
    assert_eq!(w.plan(node, at(2031, 6, 1)).await.as_deref(), Some("basic"));
}

// A statement that checks the Node's Versions before it reaches the merge,
// in a transaction another write to the Node overtook, is refused as the
// merge refuses it, before that check (#266, ADR-0026). Its check would read
// the Node as it stood when the transaction started, and refuse as invalid
// a statement the caller would drop for good.

impl World {
    /// Opens a transaction and runs `before` in it, lets `between` commit on
    /// other connections, then runs `then` in the transaction with what
    /// `before` returned. Commits the transaction if `then` succeeds and
    /// rolls it back if not, and returns what `then` returned.
    async fn run_after<B, T>(
        &self,
        before: impl AsyncFnOnce(&mut gnomon::Transaction) -> B,
        between: impl std::future::Future<Output = ()>,
        then: impl AsyncFnOnce(&mut gnomon::Transaction, B) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let mut tx = self.caller().transaction(self.tenant).await.unwrap();
        let read = before(&mut tx).await;
        between.await;
        let done = then(&mut tx, read).await;
        match &done {
            Ok(_) => tx.commit().await.unwrap(),
            Err(_) => tx.rollback().await.unwrap(),
        }
        done
    }

    /// A later Episode's patch of the plan of `node` to pro since
    /// 2024-03-01.
    async fn pro_since_march(&self, node: NodeId) {
        let later = self.episode(at(2024, 3, 1), None).await;
        self.write(
            node,
            later,
            ValidTime::since(at(2024, 3, 1)),
            json!({ "plan": "pro" }),
        )
        .await;
    }
}

/// The current Version of `node` at `valid_at`, as `tx` reads it.
async fn version_at(
    tx: &mut gnomon::Transaction,
    node: NodeId,
    valid_at: Timestamp,
) -> gnomon::VersionId {
    tx.read_node(node, AsOf::current(valid_at))
        .await
        .unwrap()
        .expect("a current Version")
        .id
}

fn start_statement(
    episode: EpisodeId,
    version: gnomon::VersionId,
    bound: Timestamp,
) -> BoundStatement {
    BoundStatement {
        episode,
        version,
        side: BoundSide::Start,
        bound: Bound::At(bound),
    }
}

#[tokio::test]
async fn a_bound_statement_in_a_transaction_that_a_later_write_overtook_is_refused_and_runs_again()
{
    // The plan is basic over unknown Valid time, and another transaction
    // patches it to pro since 2024-03-01 while this one is open.
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let stating = w.episode(at(2024, 6, 1), None).await;

    // The statement names the Version the transaction read before the other
    // write, which that write closed.
    let node = w.account(first, ValidTime::UNKNOWN, "basic").await;
    let state_start_in_2020 = async |tx: &mut gnomon::Transaction, version| {
        tx.state_bound(node, &start_statement(stating, version, at(2020, 1, 1)))
            .await
    };
    assert_overtaken(
        w.run_after(
            async |tx| version_at(tx, node, at(2024, 1, 15)).await,
            w.pro_since_march(node),
            state_start_in_2020,
        )
        .await,
    );
    // Run again, the transaction reads the Version the other write left
    // over January and states its start.
    let stated = w
        .run_after(
            async |tx| version_at(tx, node, at(2024, 1, 15)).await,
            async {},
            state_start_in_2020,
        )
        .await
        .unwrap();
    assert_eq!(stated.change, BoundChange::Refinement);
    assert_eq!(w.plan(node, at(2019, 6, 1)).await, None);
    assert_eq!(w.plan(node, at(2020, 6, 1)).await.as_deref(), Some("basic"));
    assert_eq!(w.plan(node, at(2024, 4, 1)).await.as_deref(), Some("pro"));

    // The statement names the Version the other write opened, which the
    // transaction reads once that write committed. Only the later
    // Contribution gave it its start.
    let node = w.account(first, ValidTime::UNKNOWN, "basic").await;
    let state_start_in_february = async |tx: &mut gnomon::Transaction, ()| {
        let version = tx
            .read_node(node, AsOf::current(at(2024, 4, 1)))
            .await
            .unwrap()
            .unwrap();
        assert_eq!(version.valid_time.from, Bound::At(at(2024, 3, 1)));
        tx.state_bound(node, &start_statement(stating, version.id, at(2024, 2, 1)))
            .await
    };
    assert_overtaken(
        w.run_after(
            async |_| (),
            w.pro_since_march(node),
            state_start_in_february,
        )
        .await,
    );
    // Run again, the transaction counts the later Contribution and moves
    // its start.
    let stated = w
        .run_after(async |_| (), async {}, state_start_in_february)
        .await
        .unwrap();
    assert_eq!(stated.change, BoundChange::Correction);
    assert_eq!(
        w.plan(node, at(2024, 1, 15)).await.as_deref(),
        Some("basic")
    );
    assert_eq!(w.plan(node, at(2024, 2, 15)).await.as_deref(), Some("pro"));
}

#[tokio::test]
async fn a_retraction_in_a_transaction_that_a_later_write_overtook_is_refused_and_runs_again() {
    // The Retraction names the Version the transaction read before another
    // transaction's patch closed it.
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let retracting = w.episode(at(2024, 6, 1), None).await;
    let node = w.account(first, ValidTime::UNKNOWN, "basic").await;
    let retract = async |tx: &mut gnomon::Transaction, version| {
        tx.retract_node_version(
            node,
            &Retraction {
                episode: retracting,
                version,
            },
        )
        .await
    };

    assert_overtaken(
        w.run_after(
            async |tx| version_at(tx, node, at(2024, 1, 15)).await,
            w.pro_since_march(node),
            retract,
        )
        .await,
    );

    // Run again, the transaction retracts the Version the other write left
    // over January, and the patch stands.
    w.run_after(
        async |tx| version_at(tx, node, at(2024, 1, 15)).await,
        async {},
        retract,
    )
    .await
    .unwrap();
    assert_eq!(w.plan(node, at(2024, 1, 15)).await, None);
    assert_eq!(w.plan(node, at(2024, 4, 1)).await.as_deref(), Some("pro"));
}

#[tokio::test]
async fn an_end_of_validity_in_a_transaction_that_a_later_end_of_validity_overtook_is_refused_and_runs_again()
 {
    // The plan is basic over the first half of 2024, and another transaction
    // ends it in April while this one is open. This one ends it in May.
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let node = w
        .account(
            first,
            ValidTime::between(at(2024, 1, 1), at(2024, 6, 1)),
            "basic",
        )
        .await;
    let ending = w.episode(at(2024, 6, 1), None).await;
    let end_in_may = async |tx: &mut gnomon::Transaction, ()| {
        tx.end_node_validity(
            node,
            &EndOfValidity {
                episode: ending,
                at: Bound::At(at(2024, 5, 1)),
            },
        )
        .await
    };

    assert_overtaken(
        w.run_after(
            async |_| (),
            async {
                let other = w.episode(at(2024, 5, 1), None).await;
                w.end(node, other, at(2024, 4, 1)).await;
            },
            end_in_may,
        )
        .await,
    );

    // Run again, the transaction sees the end in April, and the end in May
    // is refused on its merits: nothing holds across May any more.
    let refused = w.run_after(async |_| (), async {}, end_in_may).await;
    assert!(
        matches!(&refused, Err(Error::InvalidWrite(m)) if m.contains("has no current Version that holds across")),
        "{refused:?}"
    );
    assert_eq!(w.plan(node, at(2024, 3, 1)).await.as_deref(), Some("basic"));
    assert_eq!(w.plan(node, at(2024, 4, 15)).await, None);
}

#[tokio::test]
async fn a_correction_in_a_transaction_that_a_later_retraction_overtook_is_refused_and_runs_again()
{
    // The plan is basic over the first half of 2024, and another transaction
    // retracts that Version while this one is open. This one corrects the
    // plan over March to May.
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let node = w
        .account(
            first,
            ValidTime::between(at(2024, 1, 1), at(2024, 6, 1)),
            "basic",
        )
        .await;
    let correcting = w.episode(at(2024, 6, 1), None).await;
    let correct = async |tx: &mut gnomon::Transaction, ()| {
        tx.correct_node(
            node,
            &Patch::new(
                correcting,
                ValidTime::between(at(2024, 3, 1), at(2024, 5, 1)),
                values(json!({ "plan": "pro" })),
            ),
        )
        .await
    };

    assert_overtaken(
        w.run_after(
            async |_| (),
            async {
                let other = w.episode(at(2024, 5, 1), None).await;
                let version = w.read(node, at(2024, 3, 1)).await.unwrap().id;
                w.retract(node, other, version).await;
            },
            correct,
        )
        .await,
    );

    // Run again, the transaction sees the Retraction, and the Correction is
    // refused on its merits: no current Version is left to correct.
    let refused = w.run_after(async |_| (), async {}, correct).await;
    assert!(
        matches!(&refused, Err(Error::InvalidWrite(m)) if m.contains("has no current Version over")),
        "{refused:?}"
    );
    assert_eq!(w.plan(node, at(2024, 4, 1)).await, None);
}

#[tokio::test]
async fn a_bound_statement_does_not_count_a_held_statement_committed_after_its_transaction_started()
{
    // A held bound statement opens no Version and records no Contribution,
    // so another transaction's held statement does not refuse this one as
    // overtaken. This one reads the bound statements recorded by its start,
    // as its merge does, so it leaves the held statement out (#259, #266).
    //
    // Under ranked merge one Version of an account holds the plan from
    // Authority 1 and the name from Authority 3 over the first quarter. Another call states its
    // end in March from Authority 2, which the merge holds whole, while this
    // transaction is open. This one then states the end in May from
    // Authority 4. Both values gave the Version its end, so it states both,
    // and the Version holds both to May. Had it counted the held statement,
    // it would have found the plan ending in March and moved the name alone.
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await;
    let low = w.episode(at(2024, 1, 1), Some(1)).await;
    let high = w.episode(at(2024, 2, 1), Some(3)).await;
    let quarter = ValidTime::between(at(2024, 1, 1), at(2024, 4, 1));
    let node = w.account(low, quarter, "gold").await;
    w.write(node, high, quarter, json!({ "name": "Acme" }))
        .await;
    let version = w.read(node, at(2024, 2, 15)).await.unwrap().id;
    let middle = w.episode(at(2024, 6, 1), Some(2)).await;
    let stating = w.episode(at(2024, 7, 1), Some(4)).await;
    let end_at = |episode, bound| BoundStatement {
        episode,
        version,
        side: BoundSide::End,
        bound: Bound::At(bound),
    };

    let stated = w
        .run_after(
            async |_| (),
            async {
                let held = w
                    .caller()
                    .state_bound(w.tenant, node, &end_at(middle, at(2024, 3, 1)))
                    .await
                    .unwrap();
                assert!(held.opened.is_empty(), "{held:?}");
            },
            async |tx, ()| tx.state_bound(node, &end_at(stating, at(2024, 5, 1))).await,
        )
        .await
        .unwrap();
    assert_eq!(stated.change, BoundChange::Correction);

    let after = w.read(node, at(2024, 4, 15)).await.unwrap();
    assert_eq!(after.values.get("plan"), Some(&json!("gold")), "{after:?}");
    assert_eq!(after.values.get("name"), Some(&json!("Acme")), "{after:?}");
    assert_eq!(after.valid_time.to, Bound::At(at(2024, 5, 1)));
    assert_eq!(w.read(node, at(2024, 2, 15)).await.unwrap().id, after.id);
}

#[tokio::test]
async fn a_retraction_of_an_edge_version_states_that_none_of_its_values_held() {
    // A Retraction states each of the Version's values as null over its
    // Valid time, as well as that the Edge did not hold. A later write that
    // says the Edge holds there brings back none of the retracted values.
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let edge = w.edge(first, ValidTime::since(at(2024, 1, 1))).await;
    let version = w
        .caller()
        .read_edge(w.tenant, edge, AsOf::current(at(2024, 2, 1)))
        .await
        .unwrap()
        .unwrap();
    let retracting = w.episode(at(2024, 2, 1), None).await;
    w.caller()
        .retract_edge_version(
            w.tenant,
            edge,
            &Retraction {
                episode: retracting,
                version: version.id,
            },
        )
        .await
        .unwrap();
    assert!(!w.edge_holds(edge, at(2024, 2, 1)).await);

    let later = w.episode(at(2024, 3, 1), None).await;
    w.caller()
        .write_edge(
            w.tenant,
            edge,
            &Patch::new(later, ValidTime::since(at(2024, 1, 1)), Map::new()),
        )
        .await
        .unwrap();
    let now = w
        .caller()
        .read_edge(w.tenant, edge, AsOf::current(at(2024, 2, 1)))
        .await
        .unwrap()
        .expect("the later write says the Edge holds");
    assert_eq!(now.values.get("share"), None, "{:?}", now.values);
}
