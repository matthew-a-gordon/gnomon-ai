//! Seam 1, the merge rule a Contribution and a bound statement record
//! (ADR-0055). Each row holds the rule its Kind had when the row was written,
//! and every row one write call stores holds the same one, whether or not a
//! rule change commits during the call. Nothing reads the column yet: the
//! merge still takes the rule the Kind has, so no Version changes.
//! The adversarial cases, a caller choosing the rule, live in
//! sql_boundary.rs.

#![allow(clippy::unwrap_used)]

mod support;

use gnomon::{
    AsOf, Bound, BoundSide, BoundStatement, EndOfValidity, EpisodeId, KindOf, MergeRule, NewEdge,
    NewEpisode, NewKind, NewNode, NodeId, Patch, Retraction, Scope, Store, TenantId, ValidTime,
    VersionId,
};
use jiff::Timestamp;
use serde_json::{Map, Value, json};
use support::TestDb;
use tokio_postgres::Client;
use tokio_postgres::types::Type;

const SCOPE: &str = "support";

/// The key of the advisory lock the pause triggers wait on.
const PAUSE_KEY: i64 = 5_569_001;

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
    /// A Tenant with the Node Kinds `account`, which declares `plan` and
    /// `region`, and `company`, and the Edge Kind `owns` between them. None
    /// ranks yet.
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
                json!({ "plan": { "type": "string" }, "region": { "type": "string" } }),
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

    async fn account(&self, episode: EpisodeId, vt: ValidTime, v: Value) -> NodeId {
        self.caller()
            .create_node(
                &NewNode {
                    tenant: Some(self.tenant),
                    scope: Scope::new(SCOPE),
                    kind: "account".into(),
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

    async fn version_of(&self, node: NodeId, valid_at: Timestamp) -> VersionId {
        self.caller()
            .read_node(self.tenant, node, AsOf::current(valid_at))
            .await
            .unwrap()
            .unwrap()
            .id
    }

    async fn state_end(&self, node: NodeId, version: VersionId, episode: EpisodeId, to: Timestamp) {
        self.caller()
            .state_bound(
                self.tenant,
                node,
                &BoundStatement {
                    episode,
                    version,
                    side: BoundSide::End,
                    bound: Bound::At(to),
                },
            )
            .await
            .unwrap();
    }

    /// The rule each row of `table` records for the Node or Edge, in the
    /// order the rows were recorded.
    async fn recorded(&self, table: &str, versioned: uuid::Uuid) -> Vec<String> {
        rules(
            &self.db.admin().await,
            &format!(
                "select merge_rule::text from gnomon.{table} where versioned_id = $1 order by id"
            ),
            versioned,
        )
        .await
    }
}

async fn rules(admin: &Client, sql: &str, versioned: uuid::Uuid) -> Vec<String> {
    admin
        .query_typed(sql, &[(&versioned, Type::UUID)])
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

#[tokio::test]
async fn a_contribution_records_the_rule_its_kind_has_when_a_write_stores_it() {
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1)).await;
    let node = w
        .account(
            first,
            ValidTime::since(at(2024, 1, 1)),
            json!({ "plan": "a" }),
        )
        .await;
    w.write(
        node,
        first,
        ValidTime::since(at(2024, 2, 1)),
        json!({ "plan": "b" }),
    )
    .await;
    assert_eq!(w.recorded("contribution", node.0).await, ["recency"; 2]);

    w.set_rule("account", MergeRule::Ranked).await;
    w.write(
        node,
        first,
        ValidTime::since(at(2024, 3, 1)),
        json!({ "plan": "c" }),
    )
    .await;
    // The rows already stored keep the rule they were written under.
    assert_eq!(
        w.recorded("contribution", node.0).await,
        ["recency", "recency", "ranked"]
    );

    // An End of validity and a Retraction store Contributions too.
    let version = w.version_of(node, at(2024, 3, 15)).await;
    w.caller()
        .end_node_validity(
            w.tenant,
            node,
            &EndOfValidity {
                episode: first,
                at: Bound::At(at(2024, 6, 1)),
            },
        )
        .await
        .unwrap();
    w.set_rule("account", MergeRule::Recency).await;
    let version_after = w.version_of(node, at(2024, 3, 15)).await;
    assert_ne!(version, version_after);
    w.caller()
        .retract_node_version(
            w.tenant,
            node,
            &Retraction {
                episode: first,
                version: version_after,
            },
        )
        .await
        .unwrap();
    assert_eq!(
        w.recorded("contribution", node.0).await,
        ["recency", "recency", "ranked", "ranked", "recency"],
        "three writes, the End of validity and the Retraction"
    );
}

#[tokio::test]
async fn a_rule_that_a_parent_kind_sets_is_the_rule_its_descendants_rows_record() {
    let w = World::new().await;
    w.caller()
        .register_kind(&NewKind {
            tenant: Some(w.tenant),
            name: "team_account".into(),
            of: KindOf::Node,
            parent: Some("account".into()),
            properties: json!({ "type": "object", "properties": {} }),
            search: vec![],
        })
        .await
        .unwrap();
    w.set_rule("account", MergeRule::Ranked).await;
    let ep = w.episode(at(2024, 1, 1)).await;
    let node = w
        .caller()
        .create_node(
            &NewNode {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: "team_account".into(),
            },
            &Patch::new(ep, ValidTime::UNKNOWN, values(json!({ "plan": "a" }))),
        )
        .await
        .unwrap()
        .0;
    assert_eq!(w.recorded("contribution", node.0).await, ["ranked"]);
}

#[tokio::test]
async fn a_bound_statement_records_the_rule_its_kind_has_when_it_is_stated() {
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1)).await;
    let until_april = ValidTime::between(at(2024, 1, 1), at(2024, 4, 1));
    let node = w.account(first, until_april, json!({ "plan": "a" })).await;
    let version = w.version_of(node, at(2024, 2, 1)).await;
    let later = w.episode(at(2024, 5, 1)).await;
    w.state_end(node, version, later, at(2024, 3, 1)).await;
    assert_eq!(w.recorded("bound_statement", node.0).await, ["recency"]);

    w.set_rule("account", MergeRule::Ranked).await;
    let version = w.version_of(node, at(2024, 2, 1)).await;
    w.state_end(node, version, later, at(2024, 2, 15)).await;
    assert_eq!(
        w.recorded("bound_statement", node.0).await,
        ["recency", "ranked"]
    );
    // The Contribution it is about still records its own.
    assert_eq!(w.recorded("contribution", node.0).await, ["recency"]);
}

#[tokio::test]
async fn an_edges_contributions_and_bound_statements_record_the_rule_of_the_edges_kind() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1)).await;
    let source = w
        .account(ep, ValidTime::UNKNOWN, json!({ "plan": "a" }))
        .await;
    let target = w
        .caller()
        .create_node(
            &NewNode {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: "company".into(),
            },
            &Patch::new(ep, ValidTime::UNKNOWN, values(json!({ "name": "Acme" }))),
        )
        .await
        .unwrap()
        .0;
    let (edge, _) = w
        .caller()
        .create_edge(
            &NewEdge {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: "owns".into(),
                source,
                target,
            },
            &Patch::new(
                ep,
                ValidTime::between(at(2024, 1, 1), at(2024, 4, 1)),
                values(json!({ "share": 10 })),
            ),
        )
        .await
        .unwrap();
    // The Edge's own rule, not its endpoints': ranking `account` changes
    // nothing here.
    w.set_rule("account", MergeRule::Ranked).await;
    assert_eq!(
        w.recorded("contribution", edge.0).await,
        ["recency", "recency"],
        "the share and the built-in holds"
    );

    w.set_rule("owns", MergeRule::Ranked).await;
    w.caller()
        .write_edge(
            w.tenant,
            edge,
            &Patch::new(
                ep,
                ValidTime::between(at(2024, 1, 1), at(2024, 4, 1)),
                values(json!({ "share": 20 })),
            ),
        )
        .await
        .unwrap();
    let v = w
        .caller()
        .read_edge(w.tenant, edge, AsOf::current(at(2024, 2, 1)))
        .await
        .unwrap()
        .unwrap();
    w.caller()
        .state_edge_bound(
            w.tenant,
            edge,
            &BoundStatement {
                episode: ep,
                version: v.id,
                side: BoundSide::End,
                bound: Bound::At(at(2024, 3, 1)),
            },
        )
        .await
        .unwrap();
    let recorded = w.recorded("contribution", edge.0).await;
    assert_eq!(recorded[..2], ["recency", "recency"], "{recorded:?}");
    assert!(recorded[2..].iter().all(|r| r == "ranked"), "{recorded:?}");
    assert!(recorded.len() > 2);
    let statements = w.recorded("bound_statement", edge.0).await;
    assert!(!statements.is_empty());
    assert!(statements.iter().all(|r| r == "ranked"), "{statements:?}");
}

/// Whether a backend of the database is waiting on a lock.
async fn waiting_on_a_lock(admin: &Client) -> bool {
    !admin
        .query_typed(
            "select from pg_stat_activity
             where datname = current_database() and wait_event_type = 'Lock'",
            &[],
        )
        .await
        .unwrap()
        .is_empty()
}

/// Makes the first row of a Contribution insert or of a bound statement
/// insert wait on an advisory lock the test holds, so the test can commit
/// `set_merge_rule` after the call has read the rule and before it has
/// stored its other rows. A call that read the rule again for each row would
/// read the new one for the rows after the first.
fn pause_before_the_first_row() -> String {
    format!(
        "
    create function public.pause_contribution() returns trigger language plpgsql as $$
    begin
      if new.property = 'plan' then
        perform pg_advisory_lock({PAUSE_KEY});
        perform pg_advisory_unlock({PAUSE_KEY});
      end if;
      return new;
    end $$;
    create trigger pause_contribution before insert on gnomon.contribution
      for each row execute function public.pause_contribution();

    create function public.pause_bound_statement() returns trigger language plpgsql as $$
    begin
      if new.contribution_id = (
        select min(c.id) from gnomon.contribution c where c.node_id = new.node_id
      ) then
        perform pg_advisory_lock({PAUSE_KEY});
        perform pg_advisory_unlock({PAUSE_KEY});
      end if;
      return new;
    end $$;
    create trigger pause_bound_statement before insert on gnomon.bound_statement
      for each row execute function public.pause_bound_statement();"
    )
}

/// Runs `call` while the first row it stores waits, commits `set_merge_rule`
/// to `rule` meanwhile, then lets the call finish.
async fn with_a_rule_change_before_the_first_row<T>(
    w: &World,
    rule: MergeRule,
    call: impl std::future::Future<Output = T>,
) -> T {
    let admin = w.db.admin().await;
    admin
        .query_typed("select pg_advisory_lock($1)", &[(&PAUSE_KEY, Type::INT8)])
        .await
        .unwrap();
    let change = async {
        let mut waited = false;
        for _ in 0..600 {
            if waiting_on_a_lock(&admin).await {
                waited = true;
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(waited, "the call never reached its first row");
        w.set_rule("account", rule).await;
        admin
            .query_typed("select pg_advisory_unlock($1)", &[(&PAUSE_KEY, Type::INT8)])
            .await
            .unwrap();
    };
    let (out, ()) = tokio::join!(call, change);
    out
}

#[tokio::test]
async fn every_contribution_one_write_stores_records_the_same_rule_when_a_rule_change_commits_during_it()
 {
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1)).await;
    let node = w
        .account(first, ValidTime::UNKNOWN, json!({ "plan": "a" }))
        .await;
    w.db.admin()
        .await
        .batch_execute(&pause_before_the_first_row())
        .await
        .unwrap();

    let second = w.episode(at(2024, 2, 1)).await;
    with_a_rule_change_before_the_first_row(
        &w,
        MergeRule::Ranked,
        w.caller().write_node(
            w.tenant,
            node,
            &Patch::new(
                second,
                ValidTime::UNKNOWN,
                values(json!({ "plan": "b", "region": "eu" })),
            ),
        ),
    )
    .await
    .unwrap();
    // The change did commit, and the write it overlapped was not refused.
    let rule =
        w.db.admin()
            .await
            .query_typed(
                "select gnomon.kind_merge_rule($1, 'account')",
                &[(&w.tenant.0, Type::UUID)],
            )
            .await
            .unwrap()[0]
            .get::<_, String>(0);
    assert_eq!(rule, "ranked");
    // Both rows of the call hold the rule the Kind had when it began.
    assert_eq!(
        w.recorded("contribution", node.0).await,
        ["recency", "recency", "recency"]
    );
}

#[tokio::test]
async fn every_bound_statement_one_call_stores_records_the_same_rule_when_a_rule_change_commits_during_it()
 {
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1)).await;
    let node = w
        .account(
            first,
            ValidTime::between(at(2024, 1, 1), at(2024, 4, 1)),
            json!({ "plan": "a", "region": "eu" }),
        )
        .await;
    let version = w.version_of(node, at(2024, 2, 1)).await;
    w.db.admin()
        .await
        .batch_execute(&pause_before_the_first_row())
        .await
        .unwrap();

    let later = w.episode(at(2024, 5, 1)).await;
    // Two Contributions give the Version its end, so one statement of it
    // stores two rows.
    with_a_rule_change_before_the_first_row(
        &w,
        MergeRule::Ranked,
        w.caller().state_bound(
            w.tenant,
            node,
            &BoundStatement {
                episode: later,
                version,
                side: BoundSide::End,
                bound: Bound::At(at(2024, 3, 1)),
            },
        ),
    )
    .await
    .unwrap();
    assert_eq!(
        w.recorded("bound_statement", node.0).await,
        ["recency", "recency"]
    );
}

#[tokio::test]
async fn every_row_of_a_correction_an_ending_or_a_retraction_records_one_rule_when_a_rule_change_commits_during_it()
 {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1)).await;
    let node = w
        .account(
            ep,
            ValidTime::since(at(2024, 1, 1)),
            json!({ "plan": "a", "region": "eu" }),
        )
        .await;
    w.db.admin()
        .await
        .batch_execute(&pause_before_the_first_row())
        .await
        .unwrap();

    // Each call stores a row for `plan` and one for `region`. The rule
    // changes during each, so each starts under the rule the one before it
    // ended under.
    with_a_rule_change_before_the_first_row(
        &w,
        MergeRule::Ranked,
        w.caller().correct_node(
            w.tenant,
            node,
            &Patch::new(
                ep,
                ValidTime::since(at(2024, 1, 1)),
                values(json!({ "plan": "b", "region": "us" })),
            ),
        ),
    )
    .await
    .unwrap();
    with_a_rule_change_before_the_first_row(
        &w,
        MergeRule::Recency,
        w.caller().end_node_validity(
            w.tenant,
            node,
            &EndOfValidity {
                episode: ep,
                at: Bound::At(at(2024, 6, 1)),
            },
        ),
    )
    .await
    .unwrap();
    let version = w.version_of(node, at(2024, 2, 1)).await;
    with_a_rule_change_before_the_first_row(
        &w,
        MergeRule::Ranked,
        w.caller().retract_node_version(
            w.tenant,
            node,
            &Retraction {
                episode: ep,
                version,
            },
        ),
    )
    .await
    .unwrap();

    let recorded = w.recorded("contribution", node.0).await;
    assert_eq!(recorded.len(), 8, "two rows a call: {recorded:?}");
    assert_eq!(recorded[2..4], ["recency"; 2], "the Correction");
    assert_eq!(recorded[4..6], ["ranked"; 2], "the End of validity");
    assert_eq!(recorded[6..], ["recency"; 2], "the Retraction");
}

#[tokio::test]
async fn the_rows_an_erasure_leaves_keep_the_rule_they_recorded() {
    let w = World::new().await;
    w.db.grant_erasure("gnomon_worker").await;
    let until_april = ValidTime::between(at(2024, 1, 1), at(2024, 4, 1));
    let erased = w.episode(at(2024, 1, 1)).await;
    let node = w.account(erased, until_april, json!({ "plan": "a" })).await;
    let kept = w.episode(at(2024, 1, 2)).await;
    w.write(node, kept, until_april, json!({ "region": "eu" }))
        .await;
    w.set_rule("account", MergeRule::Ranked).await;
    w.write(
        node,
        kept,
        ValidTime::between(at(2024, 1, 1), at(2024, 2, 1)),
        json!({ "region": "us" }),
    )
    .await;
    // One statement about the Contribution of each Episode that ends the
    // Version.
    let version = w.version_of(node, at(2024, 3, 1)).await;
    w.state_end(node, version, kept, at(2024, 3, 15)).await;
    assert_eq!(w.recorded("bound_statement", node.0).await, ["ranked"; 2]);

    // The Kind has another rule again by the time the Erasure replays.
    w.set_rule("account", MergeRule::Recency).await;
    w.caller().erase_episode(w.tenant, erased).await.unwrap();
    assert_eq!(
        w.recorded("contribution", node.0).await,
        ["recency", "ranked"]
    );
    assert_eq!(w.recorded("bound_statement", node.0).await, ["ranked"]);
}
