//! Seam 1, ranked merge and Authority: a Kind turns ranked merge on, and a
//! Version's values are then chosen by Authority, then Reference time, then
//! Recorded time, through the Rust core's Store API against real Postgres
//! (ADR-0007). The adversarial cases live in sql_boundary.rs.

#![allow(clippy::unwrap_used)]

mod support;

use gnomon::{
    AsOf, Bound, BoundChange, BoundOutcome, BoundSide, BoundStatement, EdgeId, EndOfValidity,
    EpisodeId, Error, KindOf, MergeRule, NewEdge, NewEpisode, NewKind, NewNode, NodeId,
    NodeVersion, Patch, Precision, Scope, Store, TenantId, ValidTime, VersionId,
};
use jiff::Timestamp;
use serde_json::{Map, Value, json};
use support::{TestDb, assert_overtaken};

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
    /// A Tenant with the Node Kind `account`, which declares `plan`, and the
    /// Kind `team_account` below it. Neither ranks yet.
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
        w.register("account", None, json!({ "plan": { "type": "string" } }))
            .await;
        w.register(
            "team_account",
            Some("account"),
            json!({ "seats": { "type": "integer" } }),
        )
        .await;
        w
    }

    async fn register(&self, name: &str, parent: Option<&str>, properties: Value) {
        self.caller()
            .register_kind(&NewKind {
                tenant: Some(self.tenant),
                name: name.to_owned(),
                of: KindOf::Node,
                parent: parent.map(str::to_owned),
                properties: json!({ "type": "object", "properties": properties }),
                search: vec![],
            })
            .await
            .unwrap();
    }

    fn caller(&self) -> gnomon::Caller<'_> {
        self.store.as_worker(self.tenant, Scope::new(SCOPE), None)
    }

    async fn set_rule(&self, kind: &str, rule: MergeRule) -> Result<(), Error> {
        self.caller().set_merge_rule(self.tenant, kind, rule).await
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

    /// Retracts an Episode of the Tenant that no statement of the test is
    /// about.
    async fn retract_an_unrelated_episode(&self) {
        let gone = self.episode(at(2024, 1, 1), Some(0)).await;
        self.create("account", gone, ValidTime::UNKNOWN, json!({ "plan": "z" }))
            .await;
        self.caller()
            .retract_episode(self.tenant, gone)
            .await
            .unwrap();
    }

    async fn create(&self, kind: &str, episode: EpisodeId, vt: ValidTime, v: Value) -> NodeId {
        self.caller()
            .create_node(
                &NewNode {
                    tenant: Some(self.tenant),
                    scope: Scope::new(SCOPE),
                    kind: kind.to_owned(),
                },
                &Patch::new(episode, vt, values(v)),
            )
            .await
            .unwrap()
            .0
    }

    async fn write(&self, node: NodeId, episode: EpisodeId, vt: ValidTime, v: Value) {
        self.caller()
            .write_node(self.tenant, node, &Patch::new(episode, vt, values(v)))
            .await
            .unwrap();
    }

    async fn read(&self, node: NodeId, valid_at: Timestamp) -> Option<NodeVersion> {
        self.caller()
            .read_node(self.tenant, node, AsOf::current(valid_at))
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

    /// How many Contributions the Node holds, which a losing one stays among.
    async fn contributions(&self, node: NodeId) -> i64 {
        self.db
            .admin()
            .await
            .query_typed(
                "select count(*) from gnomon.contribution where node_id = $1",
                &[(&node.0, tokio_postgres::types::Type::UUID)],
            )
            .await
            .unwrap()[0]
            .get(0)
    }

    /// Deletes an Episode's Contributions and bound statements as the
    /// operator, and leaves the Episode. The Node's next write then
    /// recomputes its current Versions from what remains. These tests
    /// predate Erasure (erase_episode.rs), which also rewrites the Node's
    /// closed history.
    async fn erase_rows_of(&self, episode: EpisodeId) {
        let admin = self.db.admin().await;
        for sql in [
            "delete from gnomon.bound_statement where episode_id = $1",
            "delete from gnomon.contribution where episode_id = $1",
        ] {
            admin
                .execute_typed(sql, &[(&episode.0, tokio_postgres::types::Type::UUID)])
                .await
                .unwrap();
        }
    }
}

#[tokio::test]
async fn a_higher_authority_contribution_wins_over_a_later_lower_authority_one_where_valid_times_overlap()
 {
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await.unwrap();
    let high = w.episode(at(2024, 1, 1), Some(10)).await;
    let low = w.episode(at(2024, 6, 1), Some(0)).await;
    let from = ValidTime::since(at(2024, 1, 1));

    let node = w
        .create("account", high, from, json!({ "plan": "gold" }))
        .await;
    w.write(node, low, from, json!({ "plan": "basic" })).await;

    let v = w.read(node, at(2024, 7, 1)).await.unwrap();
    assert_eq!(v.values["plan"], "gold");
}

#[tokio::test]
async fn where_valid_times_do_not_overlap_each_period_keeps_its_own_winner_whatever_its_authority()
{
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await.unwrap();
    let high = w.episode(at(2024, 1, 1), Some(10)).await;
    let low = w.episode(at(2024, 6, 1), Some(0)).await;

    // The higher Authority holds January and February, the lower one March on.
    let node = w
        .create(
            "account",
            high,
            ValidTime::between(at(2024, 1, 1), at(2024, 3, 1)),
            json!({ "plan": "gold" }),
        )
        .await;
    w.write(
        node,
        low,
        ValidTime::since(at(2024, 3, 1)),
        json!({ "plan": "basic" }),
    )
    .await;
    assert_eq!(w.plan(node, at(2024, 2, 15)).await.as_deref(), Some("gold"));
    assert_eq!(w.plan(node, at(2024, 4, 1)).await.as_deref(), Some("basic"));

    // A lower Authority that overlaps only part of the higher one's period
    // wins the rest.
    let node = w
        .create(
            "account",
            high,
            ValidTime::between(at(2024, 1, 1), at(2024, 3, 1)),
            json!({ "plan": "gold" }),
        )
        .await;
    w.write(
        node,
        low,
        ValidTime::since(at(2024, 2, 1)),
        json!({ "plan": "basic" }),
    )
    .await;
    assert_eq!(w.plan(node, at(2024, 2, 15)).await.as_deref(), Some("gold"));
    assert_eq!(w.plan(node, at(2024, 4, 1)).await.as_deref(), Some("basic"));
    assert_eq!(
        w.contributions(node).await,
        2,
        "a Contribution a period loses stays held"
    );
}

#[tokio::test]
async fn without_ranked_merge_the_later_reference_time_wins_whatever_the_authority() {
    let w = World::new().await;
    let high = w.episode(at(2024, 1, 1), Some(10)).await;
    let low = w.episode(at(2024, 6, 1), Some(0)).await;
    let from = ValidTime::since(at(2024, 1, 1));
    let node = w
        .create("account", high, from, json!({ "plan": "gold" }))
        .await;
    w.write(node, low, from, json!({ "plan": "basic" })).await;

    let v = w.read(node, at(2024, 7, 1)).await.unwrap();
    assert_eq!(v.values["plan"], "basic");
}

#[tokio::test]
async fn equal_authority_falls_back_to_reference_time_then_recorded_time_and_none_ranks_as_0() {
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await.unwrap();
    let from = ValidTime::since(at(2024, 1, 1));

    // Equal Authority: the later Reference time wins, though it was recorded first.
    let newer = w.episode(at(2024, 6, 1), Some(5)).await;
    let older = w.episode(at(2024, 2, 1), Some(5)).await;
    let node = w
        .create("account", newer, from, json!({ "plan": "from_june" }))
        .await;
    w.write(node, older, from, json!({ "plan": "from_february" }))
        .await;
    assert_eq!(
        w.plan(node, at(2024, 7, 1)).await.as_deref(),
        Some("from_june")
    );

    // The same Reference time: the Contribution recorded later wins.
    let first = w.episode(at(2024, 3, 1), Some(5)).await;
    let second = w.episode(at(2024, 3, 1), Some(5)).await;
    let node = w
        .create("account", first, from, json!({ "plan": "first" }))
        .await;
    w.write(node, second, from, json!({ "plan": "second" }))
        .await;
    assert_eq!(
        w.plan(node, at(2024, 7, 1)).await.as_deref(),
        Some("second")
    );

    // An Episode with no Authority ranks as 0: above -1, below 1, and level
    // with 0, where the later Reference time decides.
    let none_early = w.episode(at(2024, 1, 1), None).await;
    let minus = w.episode(at(2024, 9, 1), Some(-1)).await;
    let node = w
        .create("account", none_early, from, json!({ "plan": "none" }))
        .await;
    w.write(node, minus, from, json!({ "plan": "minus_one" }))
        .await;
    assert_eq!(w.plan(node, at(2024, 10, 1)).await.as_deref(), Some("none"));
    let one = w.episode(at(2024, 1, 2), Some(1)).await;
    w.write(node, one, from, json!({ "plan": "one" })).await;
    assert_eq!(w.plan(node, at(2024, 10, 1)).await.as_deref(), Some("one"));
    let zero_late = w.episode(at(2024, 12, 1), Some(0)).await;
    let node = w
        .create("account", none_early, from, json!({ "plan": "none" }))
        .await;
    w.write(node, zero_late, from, json!({ "plan": "zero" }))
        .await;
    assert_eq!(w.plan(node, at(2025, 1, 1)).await.as_deref(), Some("zero"));
}

#[tokio::test]
async fn a_child_kind_may_turn_ranked_merge_on_and_is_refused_when_it_tries_to_turn_it_off() {
    let w = World::new().await;
    assert_eq!(
        w.caller()
            .merge_rule(w.tenant, "team_account")
            .await
            .unwrap(),
        MergeRule::Recency
    );

    // A child Kind turns it on while its parent does not rank.
    w.set_rule("team_account", MergeRule::Ranked).await.unwrap();
    assert_eq!(
        w.caller()
            .merge_rule(w.tenant, "team_account")
            .await
            .unwrap(),
        MergeRule::Ranked
    );
    assert_eq!(
        w.caller().merge_rule(w.tenant, "account").await.unwrap(),
        MergeRule::Recency
    );
    // It may turn it off again while no ancestor ranks, and on once more.
    w.set_rule("team_account", MergeRule::Recency)
        .await
        .unwrap();
    w.set_rule("team_account", MergeRule::Ranked).await.unwrap();

    // The parent ranks, so the child inherits it and cannot turn it off.
    w.set_rule("account", MergeRule::Ranked).await.unwrap();
    for own in [MergeRule::Recency] {
        match w.set_rule("team_account", own).await {
            Err(Error::InvalidKind(m)) => {
                assert!(m.contains("cannot turn ranked merge off"), "{m}")
            }
            other => panic!("turning ranked merge off was not refused: {other:?}"),
        }
    }
    assert_eq!(
        w.caller()
            .merge_rule(w.tenant, "team_account")
            .await
            .unwrap(),
        MergeRule::Ranked
    );

    // A child registered below a Kind that ranks inherits the rule, and so does a grandchild.
    w.register(
        "solo_account",
        Some("account"),
        json!({ "owner": { "type": "string" } }),
    )
    .await;
    w.register(
        "trial_account",
        Some("solo_account"),
        json!({ "days": { "type": "integer" } }),
    )
    .await;
    for kind in ["solo_account", "trial_account"] {
        assert_eq!(
            w.caller().merge_rule(w.tenant, kind).await.unwrap(),
            MergeRule::Ranked,
            "{kind}"
        );
    }
    match w.set_rule("trial_account", MergeRule::Recency).await {
        Err(Error::InvalidKind(m)) => assert!(m.contains(r#"its ancestor "account" ranks"#), "{m}"),
        other => panic!("turning ranked merge off was not refused: {other:?}"),
    }
    // The inheriting child ranks a write.
    let high = w.episode(at(2024, 1, 1), Some(10)).await;
    let low = w.episode(at(2024, 6, 1), Some(0)).await;
    let from = ValidTime::since(at(2024, 1, 1));
    let node = w
        .create("trial_account", high, from, json!({ "plan": "gold" }))
        .await;
    w.write(node, low, from, json!({ "plan": "basic" })).await;
    assert_eq!(w.plan(node, at(2024, 7, 1)).await.as_deref(), Some("gold"));

    // A root Kind has no rule of its own, and an unregistered Kind has none to set.
    for kind in ["node", "ghost"] {
        assert!(
            matches!(
                w.set_rule(kind, MergeRule::Ranked).await,
                Err(Error::InvalidKind(_))
            ),
            "{kind}"
        );
    }
}

#[tokio::test]
async fn a_rule_change_leaves_existing_versions_unchanged() {
    let w = World::new().await;
    let higher = w.episode(at(2024, 1, 1), Some(5)).await;
    let later = w.episode(at(2024, 2, 1), Some(0)).await;
    let jan = ValidTime::between(at(2024, 1, 1), at(2024, 2, 1));
    let march = ValidTime::between(at(2024, 3, 1), at(2024, 4, 1));
    let may = ValidTime::between(at(2024, 5, 1), at(2024, 6, 1));
    // Under recency the later Episode's value wins.
    let node = w
        .create("account", higher, jan, json!({ "plan": "gold" }))
        .await;
    w.write(node, later, jan, json!({ "plan": "basic" })).await;
    let in_january = w.read(node, at(2024, 1, 15)).await.unwrap();
    assert_eq!(in_january.values["plan"], "basic");

    // The change itself touches no Version: it is the same row, same
    // Recorded time, same open belief.
    w.set_rule("account", MergeRule::Ranked).await.unwrap();
    assert_eq!(w.read(node, at(2024, 1, 15)).await.unwrap(), in_january);

    // Later writes to another period are chosen under the new rule, where the
    // higher Authority wins, and the earlier Version stays as it was.
    w.write(node, higher, march, json!({ "plan": "gold" }))
        .await;
    w.write(node, later, march, json!({ "plan": "basic" }))
        .await;
    let in_march = w.read(node, at(2024, 3, 15)).await.unwrap();
    assert_eq!(in_march.values["plan"], "gold");
    assert_eq!(w.read(node, at(2024, 1, 15)).await.unwrap(), in_january);

    // Turning the rule off again leaves both as they were, and the next
    // writes are chosen under recency.
    w.set_rule("account", MergeRule::Recency).await.unwrap();
    assert_eq!(w.read(node, at(2024, 1, 15)).await.unwrap(), in_january);
    assert_eq!(w.read(node, at(2024, 3, 15)).await.unwrap(), in_march);
    w.write(node, higher, may, json!({ "plan": "gold" })).await;
    w.write(node, later, may, json!({ "plan": "basic" })).await;
    assert_eq!(
        w.plan(node, at(2024, 5, 15)).await.as_deref(),
        Some("basic")
    );
    assert_eq!(w.read(node, at(2024, 3, 15)).await.unwrap(), in_march);
}

#[tokio::test]
async fn a_write_recomputes_only_the_versions_it_touches_so_the_others_keep_the_values_the_old_rule_chose()
 {
    // Under recency the lower-Authority later value wins in January and in
    // May. After the rule change a write in March recomputes March alone,
    // so neither neighbour turns to the higher-Authority value.
    let w = World::new().await;
    let higher = w.episode(at(2024, 1, 1), Some(5)).await;
    let later = w.episode(at(2024, 1, 2), Some(0)).await;
    let jan = ValidTime::between(at(2024, 1, 1), at(2024, 2, 1));
    let may = ValidTime::between(at(2024, 5, 1), at(2024, 6, 1));
    let node = w
        .create("account", higher, jan, json!({ "plan": "gold" }))
        .await;
    w.write(node, higher, may, json!({ "plan": "gold" })).await;
    for vt in [jan, may] {
        w.write(node, later, vt, json!({ "plan": "silver" })).await;
    }
    // Another account's Version runs over the whole year, and widens no
    // window of this one.
    w.create(
        "account",
        higher,
        ValidTime::between(at(2024, 1, 1), at(2025, 1, 1)),
        json!({ "plan": "gold" }),
    )
    .await;
    w.set_rule("account", MergeRule::Ranked).await.unwrap();

    let march = w.episode(at(2024, 3, 1), Some(0)).await;
    w.write(
        node,
        march,
        ValidTime::between(at(2024, 3, 1), at(2024, 4, 1)),
        json!({ "plan": "basic" }),
    )
    .await;

    assert_eq!(
        w.plan(node, at(2024, 3, 15)).await.as_deref(),
        Some("basic")
    );
    for month in [1, 5] {
        let version = w.read(node, at(2024, month, 15)).await.unwrap();
        assert_eq!(version.values["plan"], "silver", "month {month}");
    }
}

#[tokio::test]
async fn a_lower_authority_end_of_validity_loses_to_the_values_a_higher_authority_supplied_and_stays_held()
 {
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await.unwrap();
    let high = w.episode(at(2024, 1, 1), Some(10)).await;
    let low = w.episode(at(2024, 6, 1), Some(0)).await;
    let node = w
        .create(
            "account",
            high,
            ValidTime::since(at(2024, 1, 1)),
            json!({ "plan": "gold" }),
        )
        .await;

    // The lower Authority says the plan ended in March. Where their Valid
    // times overlap, the higher Authority's value stands.
    w.write(
        node,
        low,
        ValidTime::since(at(2024, 3, 1)),
        json!({ "plan": null }),
    )
    .await;
    assert_eq!(w.plan(node, at(2024, 5, 1)).await.as_deref(), Some("gold"));
    assert_eq!(w.plan(node, at(2024, 2, 1)).await.as_deref(), Some("gold"));
    assert_eq!(
        w.contributions(node).await,
        2,
        "the losing statement is held"
    );

    // The statement takes effect once the higher-Authority Episode is gone.
    w.erase_rows_of(high).await;
    let other = w.episode(at(2024, 7, 1), Some(0)).await;
    w.write(
        node,
        other,
        ValidTime::since(at(2024, 1, 1)),
        json!({ "name": "Acme" }),
    )
    .await;
    assert_eq!(
        w.plan(node, at(2024, 5, 1)).await,
        None,
        "the held End of validity now holds"
    );
}

#[tokio::test]
async fn a_higher_authority_end_of_validity_wins_over_a_later_lower_authority_value() {
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await.unwrap();
    let low = w.episode(at(2024, 1, 1), Some(0)).await;
    let high = w.episode(at(2024, 2, 1), Some(10)).await;
    let later_low = w.episode(at(2024, 9, 1), Some(0)).await;
    let node = w
        .create(
            "account",
            low,
            ValidTime::since(at(2024, 1, 1)),
            json!({ "plan": "gold" }),
        )
        .await;
    w.write(
        node,
        high,
        ValidTime::since(at(2024, 3, 1)),
        json!({ "plan": null }),
    )
    .await;
    assert_eq!(w.plan(node, at(2024, 2, 1)).await.as_deref(), Some("gold"));
    assert_eq!(w.plan(node, at(2024, 5, 1)).await, None);

    // A later, lower-Authority value does not undo the End of validity.
    w.write(
        node,
        later_low,
        ValidTime::since(at(2024, 1, 1)),
        json!({ "plan": "basic" }),
    )
    .await;
    assert_eq!(w.plan(node, at(2024, 5, 1)).await, None);
    assert_eq!(w.plan(node, at(2024, 2, 1)).await.as_deref(), Some("basic"));
}

/// An account whose plan the higher Authority stated over [Jan, Apr), so its
/// one Version ends on 1 April.
async fn account_to_april(w: &World, authority: i32) -> (NodeId, VersionId, EpisodeId) {
    let first = w.episode(at(2024, 1, 1), Some(authority)).await;
    let node = w
        .create(
            "account",
            first,
            ValidTime::between(at(2024, 1, 1), at(2024, 4, 1)),
            json!({ "plan": "gold" }),
        )
        .await;
    let v = w.read(node, at(2024, 2, 1)).await.unwrap();
    (node, v.id, first)
}

async fn state_end(
    w: &World,
    node: NodeId,
    version: VersionId,
    episode: EpisodeId,
    to: Timestamp,
) -> gnomon::BoundOutcome {
    w.caller()
        .state_bound(
            w.tenant,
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
}

#[tokio::test]
async fn a_bound_statement_from_a_lower_authority_episode_loses_and_stays_held() {
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await.unwrap();
    let (node, version, _) = account_to_april(&w, 5).await;

    // The statement is a Correction against the Version's stored bound, and
    // is recorded as one, though the merge ignores it: the call reports what
    // the earlier bound decides, not whether the statement won.
    let weak = w.episode(at(2024, 6, 1), Some(0)).await;
    let outcome = state_end(&w, node, version, weak, at(2024, 2, 15)).await;
    assert_eq!(outcome.change, BoundChange::Correction);
    assert!(
        outcome.opened.is_empty(),
        "the held statement opened no Version"
    );
    let v = w.read(node, at(2024, 3, 1)).await.unwrap();
    assert_eq!(v.id, version, "the Version still runs to April");
    assert_eq!(v.valid_time.to, Bound::At(at(2024, 4, 1)));
    assert!(v.recorded_to.is_none());

    // An equal Authority corrects it, as a later statement did before ranked merge.
    let peer = w.episode(at(2024, 6, 2), Some(5)).await;
    let outcome = state_end(&w, node, version, peer, at(2024, 3, 1)).await;
    assert_eq!(outcome.change, BoundChange::Correction);
    assert_eq!(outcome.opened.len(), 1);
    assert_eq!(
        w.read(node, at(2024, 3, 15)).await,
        None,
        "the Version now ends on 1 March"
    );
}

#[tokio::test]
async fn a_bound_statement_is_held_only_by_the_contributions_it_states_not_by_another_nodes() {
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await.unwrap();
    let (node, version, _) = account_to_april(&w, 1).await;
    // Another account, stated by an Episode that outranks the statement's.
    let high = w.episode(at(2024, 1, 2), Some(9)).await;
    w.create(
        "account",
        high,
        ValidTime::between(at(2024, 1, 1), at(2024, 4, 1)),
        json!({ "plan": "platinum" }),
    )
    .await;

    // The statement outranks the one Contribution it states, so it takes
    // effect, whatever Authority the other account's Contribution has.
    let middle = w.episode(at(2024, 6, 1), Some(5)).await;
    let outcome = state_end(&w, node, version, middle, at(2024, 3, 1)).await;
    assert_eq!(outcome.change, BoundChange::Correction);
    assert_eq!(outcome.opened.len(), 1, "the statement took effect");
    let v = w.read(node, at(2024, 2, 15)).await.unwrap();
    assert_eq!(v.valid_time.to, Bound::At(at(2024, 3, 1)));
    assert_eq!(w.read(node, at(2024, 3, 15)).await, None);
}

#[tokio::test]
async fn the_higher_of_two_counted_bound_statements_gives_the_bound_a_later_statement_moves() {
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await.unwrap();
    let (node, version, _) = account_to_april(&w, 1).await;

    // Both statements outrank the Contribution, so both count, and the
    // higher one wins though the lower one is later.
    let high = w.episode(at(2024, 6, 1), Some(9)).await;
    state_end(&w, node, version, high, at(2024, 5, 1)).await;
    let current = w.read(node, at(2024, 2, 1)).await.unwrap().id;
    let lower = w.episode(at(2024, 6, 5), Some(5)).await;
    state_end(&w, node, current, lower, at(2024, 2, 1)).await;
    let v = w.read(node, at(2024, 2, 15)).await.unwrap();
    assert_eq!(v.valid_time.to, Bound::At(at(2024, 5, 1)));

    // So a statement about the May end finds the Contribution that has it,
    // and the end the lower statement named is a change.
    let again = w.episode(at(2024, 6, 9), Some(9)).await;
    let outcome = state_end(&w, node, v.id, again, at(2024, 2, 1)).await;
    assert_eq!(outcome.change, BoundChange::Correction);
    assert_eq!(w.read(node, at(2024, 2, 15)).await, None);
}

#[tokio::test]
async fn the_higher_of_two_counted_start_statements_gives_the_start() {
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await.unwrap();
    let (node, version, _) = account_to_april(&w, 1).await;

    // Both statements outrank the Contribution, so both count, and the
    // higher one's start wins though the lower one is later.
    let high = w.episode(at(2024, 6, 1), Some(9)).await;
    state_start(&w, node, version, high, at(2023, 11, 1)).await;
    let current = w.read(node, at(2024, 2, 1)).await.unwrap().id;
    let lower = w.episode(at(2024, 6, 5), Some(5)).await;
    state_start(&w, node, current, lower, at(2024, 2, 1)).await;
    let v = w.read(node, at(2024, 2, 15)).await.unwrap();
    assert_eq!(v.valid_time.from, Bound::At(at(2023, 11, 1)));
    assert_eq!(w.plan(node, at(2023, 12, 1)).await.as_deref(), Some("gold"));
}

async fn state_start(
    w: &World,
    node: NodeId,
    version: VersionId,
    episode: EpisodeId,
    from: Timestamp,
) -> gnomon::BoundOutcome {
    w.caller()
        .state_bound(
            w.tenant,
            node,
            &BoundStatement {
                episode,
                version,
                side: BoundSide::Start,
                bound: Bound::At(from),
            },
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn a_statement_reads_each_bound_the_merge_gives_once_a_higher_episode_is_retracted() {
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await.unwrap();
    // The Tenant's first Episode outranks every statement below.
    w.episode(at(2023, 1, 1), Some(9)).await;
    let (jan, mar, apr) = (at(2024, 1, 1), at(2024, 3, 1), at(2024, 4, 1));
    // A higher and a lower Episode state gold over [January, April), and
    // the higher one is retracted. From then on its Contribution does not
    // count (#258), and the lower one gives the Version alone, so the
    // Version stays current.
    let high = w.episode(at(2024, 1, 1), Some(5)).await;
    let low = w.episode(at(2024, 1, 2), Some(0)).await;
    let node = w
        .create(
            "account",
            high,
            ValidTime::between(jan, apr),
            json!({ "plan": "gold" }),
        )
        .await;
    w.write(
        node,
        low,
        ValidTime::between(jan, apr),
        json!({ "plan": "gold" }),
    )
    .await;
    w.caller().retract_episode(w.tenant, high).await.unwrap();
    let v = w.read(node, at(2024, 2, 1)).await.unwrap();
    assert_eq!(v.valid_time.to, Bound::At(apr));

    // So a statement of Authority 0 moves the end, as after an Erasure of
    // the higher Episode.
    let weak = w.episode(at(2024, 6, 1), Some(0)).await;
    state_end(&w, node, v.id, weak, mar).await;
    let v = w.read(node, at(2024, 2, 1)).await.unwrap();
    assert_eq!(v.valid_time.to, Bound::At(mar));
    // The statement counts for the lower Contribution, of equal Authority,
    // so the next one finds it by its March end, and stating April is a
    // change for it.
    let again = w.episode(at(2024, 6, 2), Some(0)).await;
    let outcome = state_end(&w, node, v.id, again, apr).await;
    assert_eq!(outcome.change, BoundChange::Correction);
    let v = w.read(node, at(2024, 3, 15)).await.unwrap();
    assert_eq!(v.valid_time.to, Bound::At(apr));

    // With no Episode retracted, the April end of a lower and a higher
    // Contribution: a statement of Authority 3 names both and is held.
    let lower = w.episode(at(2024, 1, 1), Some(0)).await;
    let higher = w.episode(at(2024, 1, 2), Some(5)).await;
    let node = w
        .create(
            "account",
            lower,
            ValidTime::between(jan, apr),
            json!({ "plan": "gold" }),
        )
        .await;
    w.write(
        node,
        higher,
        ValidTime::between(jan, apr),
        json!({ "plan": "gold" }),
    )
    .await;
    let v = w.read(node, at(2024, 2, 1)).await.unwrap();
    let held = w.episode(at(2024, 6, 1), Some(3)).await;
    let outcome = state_end(&w, node, v.id, held, at(2024, 2, 1)).await;
    assert!(outcome.opened.is_empty());
    // The held statement gives the lower Contribution no bound, so the same
    // end from Authority 8 is a change for it, and moves both.
    let first = w.episode(at(2024, 6, 2), Some(8)).await;
    state_end(&w, node, v.id, first, at(2024, 2, 1)).await;
    let v = w.read(node, at(2024, 1, 15)).await.unwrap();
    assert_eq!(v.valid_time.to, Bound::At(at(2024, 2, 1)));
    // A later statement of Authority 6 counts too, and loses to Authority 8.
    let second = w.episode(at(2024, 6, 5), Some(6)).await;
    state_end(&w, node, v.id, second, at(2024, 1, 20)).await;
    let v = w.read(node, at(2024, 1, 15)).await.unwrap();
    assert_eq!(v.valid_time.to, Bound::At(at(2024, 2, 1)));
    // So the next statement finds both Contributions by the February end,
    // and the end the lower statement named is a change for them.
    let third = w.episode(at(2024, 6, 9), Some(9)).await;
    let outcome = state_end(&w, node, v.id, third, at(2024, 1, 20)).await;
    assert_eq!(outcome.change, BoundChange::Correction);
    let v = w.read(node, at(2024, 1, 15)).await.unwrap();
    assert_eq!(v.valid_time.to, Bound::At(at(2024, 1, 20)));
}

#[tokio::test]
async fn retracting_the_episode_of_a_higher_end_of_validity_lets_a_group_it_held_take_effect() {
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await.unwrap();
    let (jan, apr) = (at(2024, 1, 1), at(2024, 4, 1));
    let base = w.episode(at(2024, 1, 1), Some(0)).await;
    let node = w
        .create(
            "team_account",
            base,
            ValidTime::since(jan),
            json!({ "plan": "basic" }),
        )
        .await;
    let high = w.episode(at(2024, 1, 2), Some(5)).await;
    w.caller()
        .end_node_validity(
            w.tenant,
            node,
            &EndOfValidity {
                episode: high,
                at: Bound::At(apr),
            },
        )
        .await
        .unwrap();
    let seats = w.episode(at(2024, 1, 3), Some(0)).await;
    w.write(node, seats, ValidTime::since(apr), json!({ "seats": 5 }))
        .await;
    let v = w.read(node, at(2024, 2, 1)).await.unwrap();
    assert_eq!(v.valid_time.to, Bound::At(apr));

    // Moving the end to March names the End of validity, which outranks the
    // statement, and the seats, which do not: it is held whole.
    let middle = w.episode(at(2024, 6, 1), Some(1)).await;
    let outcome = state_end(&w, node, v.id, middle, at(2024, 3, 1)).await;
    assert!(outcome.opened.is_empty());
    assert!(
        !w.read(node, at(2024, 3, 15))
            .await
            .unwrap()
            .values
            .contains_key("seats")
    );

    // Once its Episode is retracted the End of validity holds nothing, and
    // the statement moves the seats' start to March.
    w.caller().retract_episode(w.tenant, high).await.unwrap();
    let after = w.read(node, at(2024, 3, 15)).await.unwrap();
    assert_eq!(after.values["seats"], 5);
    assert_eq!(after.values["plan"], "basic");
}

#[tokio::test]
async fn a_held_bound_statement_takes_effect_when_the_higher_authority_statement_is_erased() {
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await.unwrap();
    let (node, version, _) = account_to_april(&w, 0).await;

    // A higher Authority moves the end to May, then a lower one, later, says
    // February. The higher statement holds, and the lower one is held.
    let strong = w.episode(at(2024, 5, 1), Some(9)).await;
    assert_eq!(
        state_end(&w, node, version, strong, at(2024, 5, 1))
            .await
            .change,
        BoundChange::Correction
    );
    let current = w.read(node, at(2024, 4, 15)).await.unwrap();
    let weak = w.episode(at(2024, 9, 1), Some(0)).await;
    state_end(&w, node, current.id, weak, at(2024, 2, 1)).await;
    assert!(
        w.read(node, at(2024, 4, 15)).await.is_some(),
        "the higher statement still holds"
    );
    assert_eq!(
        w.read(node, at(2024, 4, 15)).await.unwrap().valid_time.to,
        Bound::At(at(2024, 5, 1))
    );

    // Erase the higher statement's Episode: the held one takes effect.
    w.erase_rows_of(strong).await;
    let other = w.episode(at(2024, 10, 1), Some(0)).await;
    w.write(
        node,
        other,
        ValidTime::since(at(2024, 1, 1)),
        json!({ "name": "Acme" }),
    )
    .await;
    let after = w.read(node, at(2024, 4, 15)).await.unwrap();
    assert!(
        !after.values.contains_key("plan"),
        "the plan ended on 1 February"
    );
    let before = w.read(node, at(2024, 1, 15)).await.unwrap();
    assert_eq!(before.values["plan"], "gold");
    assert_eq!(before.valid_time.to, Bound::At(at(2024, 2, 1)));
}

#[tokio::test]
async fn a_version_starting_where_an_imprecise_end_falls_takes_its_start_precision_from_contributions_that_start_there()
 {
    // Ticket 8 left this open for ranked merge. A Contribution's imprecise
    // end gives the Version it closes an imprecise end, and gives the next
    // Version nothing: the next Version's start precision comes only from the
    // Contributions that start at it, whatever their Authority.
    let w = World::new().await;
    w.set_rule("account", MergeRule::Ranked).await.unwrap();
    let high = w.episode(at(2024, 1, 1), Some(10)).await;
    let low = w.episode(at(2024, 6, 1), Some(0)).await;
    let march = Bound::Period {
        at: at(2024, 3, 17),
        precision: Precision::Month,
    };
    let node = w
        .create(
            "account",
            high,
            ValidTime {
                from: Bound::At(at(2024, 1, 1)),
                to: march,
            },
            json!({ "plan": "gold" }),
        )
        .await;
    w.write(
        node,
        low,
        ValidTime::since_bound(Bound::Period {
            at: at(2024, 3, 1),
            precision: Precision::Day,
        }),
        json!({ "plan": "basic" }),
    )
    .await;
    let first = w.read(node, at(2024, 2, 1)).await.unwrap();
    let second = w.read(node, at(2024, 3, 1)).await.unwrap();
    assert_eq!(
        first.valid_time.to,
        Bound::Period {
            at: at(2024, 3, 1),
            precision: Precision::Month
        }
    );
    assert_eq!(
        second.valid_time.from,
        Bound::Period {
            at: at(2024, 3, 1),
            precision: Precision::Day
        }
    );
    assert_eq!(first.values["plan"], "gold");
    assert_eq!(second.values["plan"], "basic");
}

// Bound statements stated where Contributions meet (#182). One `state_bound`
// call states the end of every Contribution that ends at the bound and the
// start of every one that begins there (#164). Under ranked merge those
// statements rank as one group: they take effect on all of them, or are held
// for all of them. Each case runs on a Node and on an Edge, whose `holds`
// Contributions the call states too.

/// What a case runs on.
#[derive(Clone, Copy, Debug)]
enum On {
    Node,
    Edge,
}

/// The Node or Edge a case states bounds of.
#[derive(Clone, Copy, Debug)]
enum Subject {
    Node(NodeId),
    Edge(EdgeId),
}

impl Subject {
    fn id(self) -> uuid::Uuid {
        match self {
            Subject::Node(n) => n.0,
            Subject::Edge(e) => e.0,
        }
    }
}

/// The ID, Valid time and values of a Version of the subject, as a read
/// returns them.
#[derive(Debug)]
struct ReadVersion {
    id: VersionId,
    valid_time: ValidTime,
    values: Map<String, Value>,
}

impl World {
    /// A World for the cases where Contributions meet: the ranking Node Kind
    /// `contract` and Edge Kind
    /// `subscribes`, each declaring `plan` and `seats`, where the worker may
    /// erase Episodes.
    async fn meeting() -> World {
        let w = World::new().await;
        w.db.grant_erasure("gnomon_worker").await;
        let properties = json!({
            "type": "object",
            "properties": {
                "plan": { "type": "string" },
                "seats": { "type": "integer" },
            },
        });
        for (name, of) in [
            ("contract", KindOf::Node),
            (
                "subscribes",
                KindOf::Edge {
                    source: vec![],
                    target: vec![],
                },
            ),
        ] {
            w.caller()
                .register_kind(&NewKind {
                    tenant: Some(w.tenant),
                    name: name.to_owned(),
                    of,
                    parent: None,
                    properties: properties.clone(),
                    search: vec![],
                })
                .await
                .unwrap();
            w.set_rule(name, MergeRule::Ranked).await.unwrap();
        }
        w
    }

    /// A new subject whose first patch `episode` writes.
    async fn subject(&self, on: On, episode: EpisodeId, vt: ValidTime, v: Value) -> Subject {
        match on {
            On::Node => Subject::Node(self.create("contract", episode, vt, v).await),
            On::Edge => {
                let endpoints = self.episode(at(2020, 1, 1), Some(0)).await;
                let source = self
                    .create(
                        "account",
                        endpoints,
                        ValidTime::UNKNOWN,
                        json!({ "plan": "a" }),
                    )
                    .await;
                let target = self
                    .create(
                        "account",
                        endpoints,
                        ValidTime::UNKNOWN,
                        json!({ "plan": "b" }),
                    )
                    .await;
                let (edge, _) = self
                    .caller()
                    .create_edge(
                        &NewEdge {
                            tenant: Some(self.tenant),
                            scope: Scope::new(SCOPE),
                            kind: "subscribes".to_owned(),
                            source,
                            target,
                        },
                        &Patch::new(episode, vt, values(v)),
                    )
                    .await
                    .unwrap();
                Subject::Edge(edge)
            }
        }
    }

    async fn write_to(&self, s: Subject, episode: EpisodeId, vt: ValidTime, v: Value) {
        let patch = Patch::new(episode, vt, values(v));
        match s {
            Subject::Node(n) => {
                self.caller()
                    .write_node(self.tenant, n, &patch)
                    .await
                    .unwrap();
            }
            Subject::Edge(e) => {
                self.caller()
                    .write_edge(self.tenant, e, &patch)
                    .await
                    .unwrap();
            }
        }
    }

    async fn read_at(&self, s: Subject, valid_at: Timestamp) -> Option<ReadVersion> {
        let as_of = AsOf::current(valid_at);
        match s {
            Subject::Node(n) => self
                .caller()
                .read_node(self.tenant, n, as_of)
                .await
                .unwrap()
                .map(|v| ReadVersion {
                    id: v.id,
                    valid_time: v.valid_time,
                    values: v.values,
                }),
            Subject::Edge(e) => self
                .caller()
                .read_edge(self.tenant, e, as_of)
                .await
                .unwrap()
                .map(|v| ReadVersion {
                    id: v.id,
                    valid_time: v.valid_time,
                    values: v.values,
                }),
        }
    }

    /// States `side` of `version` at `bound`, citing `episode`.
    async fn state_on(
        &self,
        s: Subject,
        version: VersionId,
        episode: EpisodeId,
        side: BoundSide,
        bound: Timestamp,
    ) -> BoundOutcome {
        let statement = BoundStatement {
            episode,
            version,
            side,
            bound: Bound::At(bound),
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

    /// How many bound statements the subject holds, which a held one stays
    /// among.
    async fn bound_statements(&self, s: Subject) -> i64 {
        self.db
            .admin()
            .await
            .query_typed(
                "select count(*) from gnomon.bound_statement where versioned_id = $1",
                &[(&s.id(), tokio_postgres::types::Type::UUID)],
            )
            .await
            .unwrap()[0]
            .get(0)
    }
}

/// A gold plan from an Episode of Authority 1 over [Jan, Apr), and a basic
/// one from an Episode of Authority 3 from April on, so the two
/// Contributions meet on 1 April. It returns the subject, the first
/// Version's ID and the higher Episode.
async fn gold_then_basic(w: &World, on: On) -> (Subject, VersionId, EpisodeId) {
    let low = w.episode(at(2024, 1, 1), Some(1)).await;
    let high = w.episode(at(2024, 2, 1), Some(3)).await;
    let s = w
        .subject(
            on,
            low,
            ValidTime::between(at(2024, 1, 1), at(2024, 4, 1)),
            json!({ "plan": "gold" }),
        )
        .await;
    w.write_to(
        s,
        high,
        ValidTime::since(at(2024, 4, 1)),
        json!({ "plan": "basic" }),
    )
    .await;
    let first = w.read_at(s, at(2024, 2, 1)).await.unwrap();
    assert_eq!(first.valid_time.to, Bound::At(at(2024, 4, 1)), "{on:?}");
    (s, first.id, high)
}

/// Asserts that gold holds over [Jan, Apr) in `version` and basic from April.
async fn assert_meeting_on_april(w: &World, on: On, s: Subject, version: VersionId) {
    for day in [at(2024, 2, 15), at(2024, 3, 15)] {
        let gold = w.read_at(s, day).await;
        let gold = gold.unwrap_or_else(|| panic!("{on:?}: no Version on {day}: a gap opened"));
        assert_eq!(gold.id, version, "{on:?}: the first Version stays current");
        assert_eq!(gold.values["plan"], "gold", "{on:?}");
        assert_eq!(gold.valid_time.to, Bound::At(at(2024, 4, 1)), "{on:?}");
    }
    let basic = w.read_at(s, at(2024, 4, 15)).await.unwrap();
    assert_eq!(basic.values["plan"], "basic", "{on:?}");
    assert_eq!(basic.valid_time.from, Bound::At(at(2024, 4, 1)), "{on:?}");
}

#[tokio::test]
async fn a_peer_restating_the_bound_of_a_held_statement_makes_a_correction() {
    for on in [On::Node, On::Edge] {
        let w = World::meeting().await;
        w.retract_an_unrelated_episode().await;
        // Other Nodes or Edges of the Tenant, so the statements below must
        // find their own one's Kind.
        let other = w.episode(at(2024, 1, 1), Some(0)).await;
        for _ in 0..2 {
            w.subject(on, other, ValidTime::UNKNOWN, json!({ "plan": "x" }))
                .await;
        }
        let first = w.episode(at(2024, 1, 1), Some(5)).await;
        let s = w
            .subject(
                on,
                first,
                ValidTime::between(at(2024, 1, 1), at(2024, 4, 1)),
                json!({ "plan": "gold" }),
            )
            .await;
        let version = w.read_at(s, at(2024, 2, 1)).await.unwrap().id;
        let weak = w.episode(at(2024, 6, 1), Some(0)).await;
        let held = w
            .state_on(s, version, weak, BoundSide::End, at(2024, 2, 15))
            .await;
        assert!(held.opened.is_empty(), "{on:?}");

        // The held statement gave the end it names to no Version, so stating
        // the same end with an equal Authority corrects the April end.
        let peer = w.episode(at(2024, 6, 2), Some(5)).await;
        let outcome = w
            .state_on(s, version, peer, BoundSide::End, at(2024, 2, 15))
            .await;
        assert_eq!(outcome.change, BoundChange::Correction, "{on:?}");
        assert_eq!(outcome.opened.len(), 1, "{on:?}");
        assert!(w.read_at(s, at(2024, 3, 1)).await.is_none(), "{on:?}");

        // The end an equal Authority gave counts, so another equal
        // Authority can move it again.
        let version = w.read_at(s, at(2024, 2, 1)).await.unwrap().id;
        let again = w.episode(at(2024, 6, 3), Some(5)).await;
        let outcome = w
            .state_on(s, version, again, BoundSide::End, at(2024, 2, 10))
            .await;
        assert_eq!(outcome.opened.len(), 1, "{on:?}");
        assert!(w.read_at(s, at(2024, 2, 12)).await.is_none(), "{on:?}");

        // And the April end the Contribution itself gives is a change too.
        let version = w.read_at(s, at(2024, 2, 1)).await.unwrap().id;
        let back = w.episode(at(2024, 6, 4), Some(5)).await;
        let outcome = w
            .state_on(s, version, back, BoundSide::End, at(2024, 4, 1))
            .await;
        assert_eq!(outcome.change, BoundChange::Correction, "{on:?}");
        assert!(w.read_at(s, at(2024, 3, 15)).await.is_some(), "{on:?}");
    }
}

#[tokio::test]
async fn a_bound_where_contributions_meet_is_held_whole_when_its_authority_falls_between_theirs() {
    for on in [On::Node, On::Edge] {
        let w = World::meeting().await;
        let (s, first, _) = gold_then_basic(&w, on).await;
        let before = w.bound_statements(s).await;

        // Earlier: moving the end to March would leave basic's start, which
        // Authority 3 holds, in April, and open a gap.
        let middle = w.episode(at(2024, 6, 1), Some(2)).await;
        let outcome = w
            .state_on(s, first, middle, BoundSide::End, at(2024, 3, 1))
            .await;
        assert!(
            outcome.opened.is_empty(),
            "{on:?}: the held statement opened no Version"
        );
        assert_meeting_on_april(&w, on, s, first).await;
        // One statement for each Contribution: gold's end and basic's start,
        // and on an Edge the end and start of `holds` too.
        let per_call = match on {
            On::Node => 2,
            On::Edge => 4,
        };
        let stored = w.bound_statements(s).await;
        assert_eq!(
            stored,
            before + per_call,
            "{on:?}: the statements about both Contributions are stored"
        );

        // Later: moving the end to May is held the same way.
        let middle = w.episode(at(2024, 6, 2), Some(2)).await;
        let outcome = w
            .state_on(s, first, middle, BoundSide::End, at(2024, 5, 1))
            .await;
        assert!(
            outcome.opened.is_empty(),
            "{on:?}: the held statement opened no Version"
        );
        assert_meeting_on_april(&w, on, s, first).await;
        assert_eq!(w.bound_statements(s).await, stored + per_call, "{on:?}");
    }
}

#[tokio::test]
async fn a_statement_that_outranks_a_held_group_makes_a_correction_of_its_bound() {
    for on in [On::Node, On::Edge] {
        let w = World::meeting().await;
        let (s, first, _) = gold_then_basic(&w, on).await;
        w.retract_an_unrelated_episode().await;
        let middle = w.episode(at(2024, 6, 1), Some(2)).await;
        w.state_on(s, first, middle, BoundSide::End, at(2024, 3, 1))
            .await;
        assert_meeting_on_april(&w, on, s, first).await;

        // The held statement gave no Contribution its March bound, so
        // Authority 3 can state it.
        let strong = w.episode(at(2024, 6, 2), Some(3)).await;
        let outcome = w
            .state_on(s, first, strong, BoundSide::End, at(2024, 3, 1))
            .await;
        assert_eq!(outcome.change, BoundChange::Correction, "{on:?}");
        assert!(!outcome.opened.is_empty(), "{on:?}");
        let moved = w.read_at(s, at(2024, 3, 15)).await.unwrap();
        assert_eq!(moved.values["plan"], "basic", "{on:?}");
    }
}

#[tokio::test]
async fn an_end_two_properties_share_is_held_whole_when_its_authority_falls_between_theirs() {
    for on in [On::Node, On::Edge] {
        let w = World::meeting().await;
        // The plan from Authority 1 and the seats from Authority 3 both end
        // on 1 April, so one Version holds both.
        let low = w.episode(at(2024, 1, 1), Some(1)).await;
        let high = w.episode(at(2024, 2, 1), Some(3)).await;
        let quarter = ValidTime::between(at(2024, 1, 1), at(2024, 4, 1));
        let s = w.subject(on, low, quarter, json!({ "plan": "gold" })).await;
        w.write_to(s, high, quarter, json!({ "seats": 5 })).await;
        let version = w.read_at(s, at(2024, 2, 1)).await.unwrap();
        assert_eq!(version.values["seats"], 5, "{on:?}");

        // Earlier, then later: neither moves the plan's end without the
        // seats' end.
        for (day, end) in [(1, at(2024, 3, 1)), (2, at(2024, 5, 1))] {
            let middle = w.episode(at(2024, 6, day), Some(2)).await;
            let outcome = w.state_on(s, version.id, middle, BoundSide::End, end).await;
            assert!(
                outcome.opened.is_empty(),
                "{on:?}: the held statement opened no Version"
            );
            for day in [at(2024, 3, 15), at(2024, 3, 31)] {
                let after = w.read_at(s, day).await.unwrap();
                assert_eq!(after.id, version.id, "{on:?}: the Version did not split");
                assert_eq!(after.values["plan"], "gold", "{on:?}");
                assert_eq!(after.values["seats"], 5, "{on:?}");
                assert_eq!(after.valid_time.to, Bound::At(at(2024, 4, 1)), "{on:?}");
            }
            assert!(
                w.read_at(s, at(2024, 4, 15)).await.is_none(),
                "{on:?}: nothing holds after April"
            );
        }
    }
}

/// States the end of gold's Version in March, citing an Episode of
/// Authority 2, which the higher Episode's basic plan holds.
async fn held_march_end(w: &World, s: Subject, first: VersionId) {
    let middle = w.episode(at(2024, 6, 1), Some(2)).await;
    w.state_on(s, first, middle, BoundSide::End, at(2024, 3, 1))
        .await;
}

/// Asserts that gold holds until 1 March and nothing holds after it.
async fn assert_gold_ends_in_march(w: &World, on: On, s: Subject) {
    let gold = w.read_at(s, at(2024, 2, 15)).await.unwrap();
    assert_eq!(gold.values["plan"], "gold", "{on:?}");
    assert_eq!(
        gold.valid_time.to,
        Bound::At(at(2024, 3, 1)),
        "{on:?}: the held statement took effect"
    );
    for day in [at(2024, 3, 15), at(2024, 4, 15)] {
        assert!(w.read_at(s, day).await.is_none(), "{on:?}: {day}");
    }
}

#[tokio::test]
async fn erasing_the_higher_episode_lets_a_held_bound_where_contributions_meet_take_effect() {
    for on in [On::Node, On::Edge] {
        let w = World::meeting().await;
        let (s, first, high) = gold_then_basic(&w, on).await;
        held_march_end(&w, s, first).await;
        w.caller().erase_episode(w.tenant, high).await.unwrap();
        assert_gold_ends_in_march(&w, on, s).await;
    }
}

/// An `account` with gold from an Episode of Authority 9 in January, then
/// silver from an Episode of Authority 0 in February, which recency lets win
/// and which the caller then erases. `account` keeps recency while
/// `contract`, another Kind of the Tenant, ranks. Returns the Node, the
/// February Episode, the silver Version and a March Episode of Authority 0.
async fn gold_then_erased_silver(w: &World) -> (NodeId, EpisodeId, VersionId, EpisodeId) {
    let strong = w.episode(at(2024, 1, 1), Some(9)).await;
    let node = w
        .create(
            "account",
            strong,
            ValidTime::UNKNOWN,
            json!({ "plan": "gold" }),
        )
        .await;
    let erased = w.episode(at(2024, 2, 1), Some(0)).await;
    w.write(
        node,
        erased,
        ValidTime::UNKNOWN,
        json!({ "plan": "silver" }),
    )
    .await;
    let silver = w.read(node, at(2024, 6, 1)).await.unwrap();
    assert_eq!(silver.values, values(json!({ "plan": "silver" })));
    let march = w.episode(at(2024, 3, 1), Some(0)).await;
    (node, erased, silver.id, march)
}

#[tokio::test]
async fn an_erasure_replays_a_write_that_opened_no_version_under_the_rule_its_kind_had_then() {
    // A step whose write opened no Version recorded no rule, so the replay
    // takes the rule `account` had at that step (0005's header): not
    // another Kind's, and not one set after it.
    let w = World::meeting().await;
    let (node, erased, silver, march) = gold_then_erased_silver(&w).await;
    w.write(node, march, ValidTime::UNKNOWN, json!({ "plan": "silver" }))
        .await;
    assert_eq!(
        w.read(node, at(2024, 6, 1)).await.unwrap().id,
        silver,
        "the same value opened no Version"
    );
    w.set_rule("account", MergeRule::Ranked).await.unwrap();

    w.caller().erase_episode(w.tenant, erased).await.unwrap();

    // By recency March's silver beats January's gold. By Authority gold
    // would win.
    assert_eq!(
        w.plan(node, at(2024, 6, 1)).await.as_deref(),
        Some("silver")
    );
}

#[tokio::test]
async fn an_erasure_replays_a_write_that_opened_no_version_under_the_rule_it_recorded_though_its_transaction_changed_the_rule()
 {
    // The March write opens no Version under recency, and the same
    // transaction then turns ranked merge on. The write's Contribution
    // records recency, the rule it read, and the replay merges under that
    // (ADR-0055).
    let w = World::meeting().await;
    let (node, erased, silver, march) = gold_then_erased_silver(&w).await;
    let mut tx = w.caller().transaction(w.tenant).await.unwrap();
    let outcome = tx
        .write_node(
            node,
            &Patch::new(
                march,
                ValidTime::UNKNOWN,
                values(json!({ "plan": "silver" })),
            ),
        )
        .await
        .unwrap();
    assert!(
        outcome.opened.is_empty(),
        "the same value opened no Version"
    );
    tx.set_merge_rule("account", MergeRule::Ranked)
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(w.read(node, at(2024, 6, 1)).await.unwrap().id, silver);

    w.caller().erase_episode(w.tenant, erased).await.unwrap();

    // By recency March's silver beats January's gold. By Authority gold
    // would win.
    assert_eq!(
        w.plan(node, at(2024, 6, 1)).await.as_deref(),
        Some("silver")
    );
}

#[tokio::test]
async fn an_erasure_replays_a_held_bound_as_held_until_the_retraction_that_let_it_take_effect() {
    for on in [On::Node, On::Edge] {
        let w = World::meeting().await;
        let (s, first, high) = gold_then_basic(&w, on).await;
        // An Episode whose Erasure replays the subject's history.
        let erased = w.episode(at(2024, 1, 15), Some(0)).await;
        w.write_to(
            s,
            erased,
            ValidTime::between(at(2024, 6, 1), at(2024, 7, 1)),
            json!({ "seats": 5 }),
        )
        .await;
        let middle = w.episode(at(2024, 6, 1), Some(2)).await;
        let held = w
            .state_on(s, first, middle, BoundSide::End, at(2024, 3, 1))
            .await;
        w.caller().retract_episode(w.tenant, high).await.unwrap();
        w.caller().erase_episode(w.tenant, erased).await.unwrap();

        // Between the statement and the Retraction, gold still ran to April.
        let as_of = AsOf::at(at(2024, 3, 15), held.recorded_at);
        let plan = match s {
            Subject::Node(n) => w
                .caller()
                .read_node(w.tenant, n, as_of)
                .await
                .unwrap()
                .map(|v| v.values),
            Subject::Edge(e) => w
                .caller()
                .read_edge(w.tenant, e, as_of)
                .await
                .unwrap()
                .map(|v| v.values),
        };
        assert_eq!(
            plan.as_ref().map(|v| v["plan"].clone()),
            Some(json!("gold")),
            "{on:?}"
        );
        assert_gold_ends_in_march(&w, on, s).await;
    }
}

#[tokio::test]
async fn retracting_the_higher_episode_lets_a_held_bound_where_contributions_meet_take_effect() {
    for on in [On::Node, On::Edge] {
        let w = World::meeting().await;
        let (s, first, high) = gold_then_basic(&w, on).await;
        held_march_end(&w, s, first).await;
        w.caller().retract_episode(w.tenant, high).await.unwrap();
        assert_gold_ends_in_march(&w, on, s).await;
    }
}

#[tokio::test]
async fn a_bound_where_contributions_meet_moves_both_when_its_authority_is_at_least_theirs() {
    for authority in [3, 5] {
        for on in [On::Node, On::Edge] {
            let w = World::meeting().await;
            let (s, first, _) = gold_then_basic(&w, on).await;
            let strong = w.episode(at(2024, 6, 1), Some(authority)).await;
            let outcome = w
                .state_on(s, first, strong, BoundSide::End, at(2024, 3, 1))
                .await;
            assert!(!outcome.opened.is_empty(), "{on:?}");
            let gold = w.read_at(s, at(2024, 2, 15)).await.unwrap();
            assert_eq!(gold.valid_time.to, Bound::At(at(2024, 3, 1)), "{on:?}");
            let basic = w.read_at(s, at(2024, 3, 15)).await.unwrap();
            assert_eq!(basic.values["plan"], "basic", "{on:?}");
            assert_eq!(basic.valid_time.from, Bound::At(at(2024, 3, 1)), "{on:?}");
        }
    }
}

/// States the end of gold's Version in May, citing an Episode of Authority
/// 2, which the higher Episode's basic plan holds.
async fn held_may_end(w: &World, s: Subject, first: VersionId) {
    let middle = w.episode(at(2024, 6, 1), Some(2)).await;
    w.state_on(s, first, middle, BoundSide::End, at(2024, 5, 1))
        .await;
}

/// Asserts that gold holds until 1 May and nothing holds after it.
async fn assert_gold_ends_in_may(w: &World, on: On, s: Subject) {
    for day in [at(2024, 2, 15), at(2024, 4, 15)] {
        let gold = w
            .read_at(s, day)
            .await
            .unwrap_or_else(|| panic!("{on:?}: no Version on {day}"));
        assert_eq!(gold.values["plan"], "gold", "{on:?}: {day}");
        assert_eq!(
            gold.valid_time.to,
            Bound::At(at(2024, 5, 1)),
            "{on:?}: the held statement took effect"
        );
    }
    assert!(w.read_at(s, at(2024, 5, 15)).await.is_none(), "{on:?}");
}

#[tokio::test]
async fn erasing_the_higher_episode_lets_a_held_later_bound_where_contributions_meet_take_effect() {
    for on in [On::Node, On::Edge] {
        let w = World::meeting().await;
        let (s, first, high) = gold_then_basic(&w, on).await;
        held_may_end(&w, s, first).await;
        w.caller().erase_episode(w.tenant, high).await.unwrap();
        assert_gold_ends_in_may(&w, on, s).await;
    }
}

#[tokio::test]
async fn retracting_the_higher_episode_lets_a_held_later_bound_where_contributions_meet_take_effect()
 {
    for on in [On::Node, On::Edge] {
        let w = World::meeting().await;
        let (s, first, high) = gold_then_basic(&w, on).await;
        held_may_end(&w, s, first).await;
        w.caller().retract_episode(w.tenant, high).await.unwrap();
        assert_gold_ends_in_may(&w, on, s).await;
    }
}

#[tokio::test]
async fn retracting_the_higher_episode_brings_back_a_lower_value_it_outranked_as_erasure_does() {
    // On an Edge, gold's Episode supplies `holds` from January on, so the
    // Version from April cites it too (#251).
    for (on, retract) in [
        (On::Node, false),
        (On::Node, true),
        (On::Edge, false),
        (On::Edge, true),
    ] {
        let w = World::meeting().await;
        // Gold from Authority 1 for all time, and basic from Authority 3
        // from April, which outranks gold there.
        let low = w.episode(at(2024, 1, 1), Some(1)).await;
        let high = w.episode(at(2024, 2, 1), Some(3)).await;
        let s = w
            .subject(
                on,
                low,
                ValidTime::since(at(2024, 1, 1)),
                json!({ "plan": "gold" }),
            )
            .await;
        w.write_to(
            s,
            high,
            ValidTime::since(at(2024, 4, 1)),
            json!({ "plan": "basic" }),
        )
        .await;
        if retract {
            w.caller().retract_episode(w.tenant, high).await.unwrap();
        } else {
            w.caller().erase_episode(w.tenant, high).await.unwrap();
        }
        let after = w
            .read_at(s, at(2024, 5, 15))
            .await
            .unwrap_or_else(|| panic!("{on:?}, retract {retract}: no Version in May"));
        assert_eq!(after.values["plan"], "gold", "{on:?}, retract {retract}");
    }
}

#[tokio::test]
async fn a_bound_statement_that_a_held_one_overtook_is_a_conflict_and_runs_again() {
    for on in [On::Node, On::Edge] {
        let w = World::meeting().await;
        let (s, first, _) = gold_then_basic(&w, on).await;
        let strong = w.episode(at(2024, 6, 2), Some(3)).await;
        let statement = BoundStatement {
            episode: strong,
            version: first,
            side: BoundSide::End,
            bound: Bound::At(at(2024, 3, 1)),
        };

        // A starts, then another call states the same end from Authority 2
        // and commits. Ranked merge holds that group whole, so it opens no
        // Version, and only the bound statement shows that it overtook A.
        let mut a = w.caller().transaction(w.tenant).await.unwrap();
        held_march_end(&w, s, first).await;
        let late = match s {
            Subject::Node(n) => a.state_bound(n, &statement).await,
            Subject::Edge(e) => a.state_edge_bound(e, &statement).await,
        };
        assert_overtaken(late);
        drop(a);

        // Run again, the statement outranks the held one.
        match s {
            Subject::Node(n) => w.caller().state_bound(w.tenant, n, &statement).await,
            Subject::Edge(e) => w.caller().state_edge_bound(w.tenant, e, &statement).await,
        }
        .unwrap();

        let gold = w.read_at(s, at(2024, 2, 15)).await.unwrap();
        assert_eq!(gold.valid_time.to, Bound::At(at(2024, 3, 1)), "{on:?}");
        let basic = w.read_at(s, at(2024, 3, 15)).await.unwrap();
        assert_eq!(basic.values["plan"], "basic", "{on:?}");
        assert_eq!(basic.valid_time.from, Bound::At(at(2024, 3, 1)), "{on:?}");
    }
}

#[tokio::test]
async fn a_patch_that_a_held_bound_statement_overtook_is_a_conflict_and_leaves_the_version_whole() {
    // Each side: the held bound, the patch that touches the Version on that
    // side, an instant the bound would leave the plan out of, and one the
    // patch covers.
    let march = (at(2024, 3, 1), at(2024, 4, 1), at(2024, 5, 1));
    let february = (at(2024, 2, 1), at(2023, 12, 1), at(2024, 1, 1));
    for (side, (bound, from, to), inside, patched) in [
        (BoundSide::End, march, at(2024, 3, 15), at(2024, 4, 15)),
        (
            BoundSide::Start,
            february,
            at(2024, 1, 15),
            at(2023, 12, 15),
        ),
    ] {
        for on in [On::Node, On::Edge] {
            let w = World::meeting().await;
            // The plan from Authority 1 and the seats from Authority 3 both
            // hold over the first quarter, so one Version holds both.
            let low = w.episode(at(2024, 1, 1), Some(1)).await;
            let high = w.episode(at(2024, 2, 1), Some(3)).await;
            let quarter = ValidTime::between(at(2024, 1, 1), at(2024, 4, 1));
            let s = w.subject(on, low, quarter, json!({ "plan": "gold" })).await;
            w.write_to(s, high, quarter, json!({ "seats": 5 })).await;
            let version = w.read_at(s, at(2024, 2, 15)).await.unwrap();
            let patching = w.episode(at(2024, 7, 1), Some(0)).await;
            let patch = Patch::new(
                patching,
                ValidTime::between(from, to),
                values(json!({ "plan": "basic" })),
            );

            // A starts, then another call states the bound of both from
            // Authority 2 and commits. Ranked merge holds that group whole,
            // so it opens no Version. A's patch touches the Version, and A
            // is refused: its merge would recompute the Version without the
            // statement (#551). Run again, the merge holds the group whole,
            // so the patch does not move the plan's bound alone (#259).
            let mut a = w.caller().transaction(w.tenant).await.unwrap();
            let middle = w.episode(at(2024, 6, 1), Some(2)).await;
            let held = w.state_on(s, version.id, middle, side, bound).await;
            assert!(held.opened.is_empty(), "{side:?} {on:?}");
            let late = match s {
                Subject::Node(n) => a.write_node(n, &patch).await,
                Subject::Edge(e) => a.write_edge(e, &patch).await,
            };
            assert_overtaken(late);
            drop(a);
            match s {
                Subject::Node(n) => w.caller().write_node(w.tenant, n, &patch).await,
                Subject::Edge(e) => w.caller().write_edge(w.tenant, e, &patch).await,
            }
            .unwrap();

            let after = w.read_at(s, inside).await.unwrap();
            assert_eq!(
                after.id, version.id,
                "{side:?} {on:?}: the Version did not split"
            );
            assert_eq!(after.values["plan"], "gold", "{side:?} {on:?}");
            assert_eq!(after.values["seats"], 5, "{side:?} {on:?}");
            let beside = w.read_at(s, patched).await.unwrap();
            assert_eq!(beside.values["plan"], "basic", "{side:?} {on:?}");
        }
    }
}
