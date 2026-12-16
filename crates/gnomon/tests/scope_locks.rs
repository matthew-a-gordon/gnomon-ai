//! Seam 1, the Scope lock (ADR-0052): every write and every Erasure holds the
//! lock of each Scope it writes to in shared mode, and Erase Scope holds the
//! lock of its own Scope in exclusive mode, so no write lands in a Scope
//! while it is erased (#279, #519). Through the Store and the SQL functions
//! against real Postgres.

#![allow(clippy::unwrap_used)]

mod support;

use std::collections::BTreeSet;
use std::time::Duration;

use gnomon::{Error, GraphErasure, NewEdge, Patch, Scope, ValidTime};
use serde_json::json;
use support::erasure::{ALL_SCOPES, SCOPE, World, at, tables_with_a_scope, values};
use tokio::task::JoinHandle;
use tokio_postgres::Client;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::Type;
use uuid::Uuid;

/// The definer functions that write no Scope's rows: Kinds and merge rules
/// belong to a Tenant.
const WRITES_NO_SCOPE: &[&str] = &["register_kind", "set_merge_rule"];

/// Runs `sql` in a transaction of its own as a worker of every Scope the
/// suites use, and commits it when `commit` says so.
async fn run(
    client: &mut Client,
    claims: &str,
    sql: &str,
    commit: bool,
) -> Result<(), tokio_postgres::Error> {
    let tx = client.transaction().await?;
    tx.batch_execute("set local role gnomon_worker").await?;
    tx.query_typed(
        "select set_config('request.jwt.claims', $1, true)",
        &[(&claims, Type::TEXT)],
    )
    .await?;
    tx.batch_execute(sql).await?;
    if commit {
        tx.commit().await
    } else {
        tx.rollback().await
    }
}

fn claims(w: &World, scopes: &[&str]) -> String {
    json!({
        "role": "gnomon_worker",
        "app_metadata": { "tenant_id": w.tenant.0.to_string(), "scopes": scopes }
    })
    .to_string()
}

async fn id_of(admin: &Client, sql: &str) -> Uuid {
    admin.query_typed(sql, &[]).await.unwrap()[0].get(0)
}

/// Returns once `done` has finished or a transaction waits for the lock of
/// `scope`, and says whether one waits.
async fn waits<T>(w: &World, admin: &Client, scope: &str, done: &JoinHandle<T>) -> bool {
    for _ in 0..400 {
        if w.waiting_for_scope(admin, scope).await > 0 {
            return true;
        }
        if done.is_finished() {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

/// How many advisory locks the transactions that wait for one already hold.
async fn held_while_waiting(admin: &Client) -> i64 {
    admin
        .query_typed(
            "select count(*) from pg_locks h
             where h.locktype = 'advisory' and h.granted and h.pid in (
                 select w.pid from pg_locks w
                 where w.locktype = 'advisory' and not w.granted
                   and w.database = (select oid from pg_database
                                     where datname = current_database()))",
            &[],
        )
        .await
        .unwrap()[0]
        .get(0)
}

#[tokio::test]
async fn every_write_waits_while_its_scope_is_held_as_an_erase_scope_holds_it() {
    let w = World::new().await;
    let t = w.tenant.0;
    let e = w.episode_in("billing", at(2024, 1, 1), "first").await;
    let f = w.episode_in("billing", at(2024, 1, 2), "second").await;
    let a = w
        .node_in("billing", "account", e, json!({ "plan": "basic" }))
        .await;
    let c = w
        .node_in("billing", "company", e, json!({ "name": "Acme" }))
        .await;
    let edge = w.edge_in("billing", a, c, e, json!({ "share": 1 })).await;
    let admin = w.db.admin().await;
    let version = id_of(
        &admin,
        &format!(
            "select id from gnomon.version where node_id = '{}' and recorded_to = 'infinity'",
            a.0
        ),
    )
    .await;
    let edge_version = id_of(
        &admin,
        &format!(
            "select id from gnomon.version where edge_id = '{}' and recorded_to = 'infinity'",
            edge.0
        ),
    )
    .await;
    let (e, f, a, c, edge) = (e.0, f.0, a.0, c.0, edge.0);

    let mine = claims(&w, &["billing"]);
    let mut setup = w.db.login().await;
    let community = format!(
        "select gnomon.write_community('{t}', 'billing', '{{}}', null, array['{a}']::uuid[], \
         'who pays', now(), array['{e}']::uuid[], array['plan'], array[null]::text[])"
    );
    for sql in [
        community.clone(),
        format!("select gnomon.stage_pending('{t}', '{f}', 'claimed')"),
        format!("select gnomon.claim_stage('{t}', '{f}', interval '1 hour')"),
        format!("select gnomon.stage_pending('{t}', '{e}', 'due')"),
        format!("select gnomon.schedule_maintain('{t}', interval '1 hour')"),
    ] {
        run(&mut setup, &mine, &sql, true).await.unwrap();
    }
    let community_id = id_of(&admin, "select id from gnomon.community").await;
    let text_hash: String = admin
        .query_typed(
            "select text_hash from gnomon.search_text
             where scope = 'billing' and q is null and text_hash is not null limit 1",
            &[],
        )
        .await
        .unwrap()[0]
        .get(0);

    let patch = |f: &str, id: Uuid, value: &str| {
        format!(
            "select gnomon.{f}('{t}', '{id}', '{e}', null, null, null, null, '{value}', '{{}}')"
        )
    };
    // Each case is a function, what another transaction commits before it
    // runs, and the call.
    let cases: Vec<(&str, Option<String>, String)> = vec![
        (
            "record_episode",
            None,
            format!("select gnomon.record_episode('{t}', 'billing', 'more', now(), null)"),
        ),
        (
            "record_episode_with_id",
            None,
            format!(
                "select gnomon.record_episode_with_id('{t}', 'billing', \
                 '01920000-0000-7000-8000-000000000001', 'more', now(), null)"
            ),
        ),
        (
            "create_node",
            None,
            format!("select gnomon.create_node('{t}', 'billing', 'company')"),
        ),
        (
            "create_edge",
            None,
            format!("select gnomon.create_edge('{t}', 'billing', 'owns', '{a}', '{c}')"),
        ),
        (
            "write_node",
            None,
            patch("write_node", a, r#"{"plan": "gold"}"#),
        ),
        (
            "write_edge",
            None,
            patch("write_edge", edge, r#"{"share": 2}"#),
        ),
        (
            "correct_node",
            None,
            patch("correct_node", a, r#"{"plan": "free"}"#),
        ),
        (
            "correct_edge",
            None,
            patch("correct_edge", edge, r#"{"share": 3}"#),
        ),
        (
            "retract_version",
            None,
            format!("select gnomon.retract_version('{t}', '{a}', false, '{f}', '{version}')"),
        ),
        (
            "end_validity",
            None,
            format!(
                "select gnomon.end_validity('{t}', '{edge}', true, '{f}', '2024-06-01Z', 'day')"
            ),
        ),
        (
            "state_bound",
            None,
            format!(
                "select gnomon.state_bound('{t}', '{a}', '{f}', '{version}', 'from', \
                 '2023-01-01Z', 'day')"
            ),
        ),
        (
            "state_edge_bound",
            None,
            format!(
                "select gnomon.state_edge_bound('{t}', '{edge}', '{f}', '{edge_version}', 'from', \
                 '2023-01-01Z', 'day')"
            ),
        ),
        (
            "retract_episode",
            None,
            format!("select gnomon.retract_episode('{t}', '{e}')"),
        ),
        (
            "stage_pending",
            None,
            format!("select gnomon.stage_pending('{t}', '{e}', 'another')"),
        ),
        (
            "claim_stage",
            None,
            format!("select gnomon.claim_stage('{t}', null, interval '1 hour')"),
        ),
        (
            "add_stage_usage",
            None,
            format!("select gnomon.add_stage_usage('{t}', '{f}', 'claimed', 'm', 1, 1, 1, null)"),
        ),
        (
            "finish_stage",
            None,
            format!(
                "select gnomon.finish_stage('{t}', '{f}', 'claimed', 1, 'succeeded', null, null, \
                 null)"
            ),
        ),
        (
            "schedule_maintain",
            None,
            format!("select gnomon.schedule_maintain('{t}', interval '1 hour')"),
        ),
        (
            "claim_maintain",
            None,
            format!("select gnomon.claim_maintain('{t}', interval '1 hour')"),
        ),
        (
            "finish_maintain",
            Some(format!(
                "select gnomon.claim_maintain('{t}', interval '1 hour')"
            )),
            format!("select gnomon.finish_maintain('{t}', 'billing', 1, null, null, null)"),
        ),
        (
            "write_summary",
            None,
            format!(
                "select gnomon.write_summary('{t}', 'billing', '{a}', 'pays', now(), \
                 array['{e}']::uuid[], array['plan'], array[null]::text[])"
            ),
        ),
        ("write_community", None, community),
        (
            "end_community",
            None,
            format!("select gnomon.end_community('{t}', 'billing', '{community_id}')"),
        ),
        (
            "store_embedding",
            None,
            format!(
                "select gnomon.store_embedding('{t}', 'billing', '{text_hash}', \
                 array_fill(0.1::real, array[gnomon.embedding_dimension()]))"
            ),
        ),
        (
            "store_sentence",
            None,
            format!("select gnomon.store_sentence('{t}', '{edge_version}', 'Acme is owned')"),
        ),
        (
            "record_gap_failure",
            None,
            format!(
                "select gnomon.record_gap_failure('{t}', 'billing', 'summary', '{a}', null, 'x')"
            ),
        ),
        (
            "reset_gap_failures",
            None,
            format!("select gnomon.reset_gap_failures('{t}', 'billing', null, null, null)"),
        ),
        (
            "erase_episode",
            None,
            format!("select gnomon.erase_episode('{t}', '{f}')"),
        ),
        (
            "erase_node",
            None,
            format!("select gnomon.erase_node('{t}', '{a}')"),
        ),
        (
            "erase_edge",
            None,
            format!("select gnomon.erase_edge('{t}', '{edge}')"),
        ),
        (
            "erase_scope",
            None,
            format!("select gnomon.erase_scope('{t}', 'billing')"),
        ),
    ];

    let functions: BTreeSet<String> = admin
        .query_typed(
            "select p.proname::text from pg_proc p
             where p.pronamespace = 'gnomon'::regnamespace and p.prosecdef
               and p.provolatile = 'v' and p.prorettype <> 'trigger'::regtype",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    let covered: BTreeSet<String> = cases
        .iter()
        .map(|(f, ..)| *f)
        .chain(WRITES_NO_SCOPE.iter().copied())
        .map(String::from)
        .collect();
    assert_eq!(
        functions, covered,
        "a definer function that writes needs a case here"
    );

    for (function, before, sql) in cases {
        if let Some(before) = before {
            run(&mut setup, &mine, &before, true).await.unwrap();
        }
        let holder = w.hold_scope("billing").await;
        let mut client = w.db.login().await;
        let claims = mine.clone();
        let call = tokio::spawn(async move { run(&mut client, &claims, &sql, false).await });
        let waited = waits(&w, &admin, "billing", &call).await;
        // Scope locks come before every other lock.
        let held = held_while_waiting(&admin).await;
        holder.batch_execute("rollback").await.unwrap();
        let outcome = tokio::time::timeout(Duration::from_secs(30), call)
            .await
            .unwrap()
            .unwrap();
        assert!(waited, "{function} did not wait: {outcome:?}");
        assert_eq!(held, 0, "{function} waits holding another lock");
        assert!(outcome.is_ok(), "{function}: {outcome:?}");
    }
}

/// An `erase_scope` of `scope` through the Store, in a task.
async fn erasing(w: &World, scope: &'static str) -> JoinHandle<Result<GraphErasure, Error>> {
    let other = w.db.store().await;
    let tenant = w.tenant;
    tokio::spawn(async move {
        other
            .as_worker(tenant, Scope::new(scope), None)
            .erase_scope(tenant, &Scope::new(scope))
            .await
    })
}

async fn finished<T>(task: JoinHandle<T>) -> T {
    tokio::time::timeout(Duration::from_secs(30), task)
        .await
        .expect("finishes")
        .unwrap()
}

#[tokio::test]
async fn what_is_written_while_a_scope_is_erased_waits_and_lands_after_it() {
    let w = World::new().await;
    let b1 = w
        .episode_in("billing", at(2024, 1, 1), "billing's Episode")
        .await;
    let acme = w
        .node_in("billing", "company", b1, json!({ "name": "Acme" }))
        .await;
    let h1 = w.episode_in("hr", at(2024, 1, 1), "hr's Episode").await;

    let holder = w.hold_row(acme.0).await;
    let erasure = erasing(&w, "billing").await;
    let admin = w.db.admin().await;
    w.until_waiting(1).await;

    // A write to a Scope that no Edge connects to billing goes on.
    tokio::time::timeout(
        Duration::from_secs(10),
        w.node_in("hr", "company", h1, json!({ "name": "Elsewhere" })),
    )
    .await
    .expect("a write to another Scope does not wait");

    // An Episode and a Node that cites it.
    let tenant = w.tenant;
    let write = tokio::spawn({
        let other = w.db.store().await;
        async move {
            let worker = other.as_worker(tenant, Scope::new("billing"), None);
            let late = worker
                .record_episode(&gnomon::NewEpisode {
                    tenant: Some(tenant),
                    scope: Scope::new("billing"),
                    content: "recorded during the Erasure".into(),
                    reference_time: at(2024, 1, 2),
                    authority: None,
                })
                .await?;
            let (node, _) = worker
                .create_node(
                    &gnomon::NewNode {
                        tenant: Some(tenant),
                        scope: Scope::new("billing"),
                        kind: "company".into(),
                    },
                    &Patch::new(late, ValidTime::UNKNOWN, values(json!({ "name": "Late" }))),
                )
                .await?;
            Ok::<_, Error>((late, node))
        }
    });
    assert!(
        waits(&w, &admin, "billing", &write).await,
        "the write did not wait for the Erasure"
    );
    holder.batch_execute("commit").await.unwrap();

    let erased = finished(erasure).await.unwrap();
    let (late, node) = finished(write).await.unwrap();
    assert_eq!(erased.erased_episodes, vec![b1]);
    assert_eq!(erased.erased_nodes, vec![acme]);
    assert!(w.exists("episode", late.0).await);
    assert!(w.exists("node", node.0).await);
}

#[tokio::test]
async fn erase_scope_takes_as_many_advisory_locks_for_a_large_scope_as_for_a_small_one() {
    let w = World::new().await;
    let b = w.episode_in("billing", at(2024, 1, 1), "billing").await;
    w.node_in("billing", "company", b, json!({ "name": "Acme" }))
        .await;
    let admin = w.db.admin().await;
    for day in 1..=4 {
        let h = w
            .episode_in("hr", at(2024, 2, day), &format!("hr {day}"))
            .await;
        let owner = w
            .node_in("hr", "account", h, json!({ "plan": format!("p{day}") }))
            .await;
        let owned = w
            .node_in("hr", "company", h, json!({ "name": format!("c{day}") }))
            .await;
        let edge = w
            .edge_in("hr", owner, owned, h, json!({ "share": day }))
            .await;
        let version = id_of(
            &admin,
            &format!(
                "select id from gnomon.version
                 where edge_id = '{}' and recorded_to = 'infinity'",
                edge.0
            ),
        )
        .await;
        let sentence = format!(
            "select gnomon.store_sentence('{}', '{version}', 'sentence {day}')",
            w.tenant.0
        );
        let mut client = w.db.login().await;
        run(&mut client, &claims(&w, ALL_SCOPES), &sentence, true)
            .await
            .unwrap();
    }

    let mine = claims(&w, ALL_SCOPES);
    let mut held = Vec::new();
    for scope in ["billing", "hr"] {
        let mut client = w.db.login().await;
        let tx = client.transaction().await.unwrap();
        tx.batch_execute("set local role gnomon_worker")
            .await
            .unwrap();
        tx.query_typed(
            "select set_config('request.jwt.claims', $1, true)",
            &[(&mine, Type::TEXT)],
        )
        .await
        .unwrap();
        tx.query_typed(
            "select from gnomon.erase_scope($1, $2)",
            &[(&w.tenant.0, Type::UUID), (&scope, Type::TEXT)],
        )
        .await
        .unwrap();
        let locks: i64 = tx
            .query_typed(
                "select count(*) from pg_locks
                 where pid = pg_backend_pid() and locktype = 'advisory'",
                &[],
            )
            .await
            .unwrap()[0]
            .get(0);
        tx.commit().await.unwrap();
        held.push(locks);
    }
    assert_eq!(held, [1, 1], "only the Scope's own lock");
}

#[tokio::test]
async fn an_edge_that_would_join_a_node_of_an_erased_scope_waits_and_fails() {
    for (erased, kept, erased_is_source) in [
        ("billing", "hr", false),
        ("hr", "billing", false),
        ("billing", "hr", true),
    ] {
        let w = World::new().await;
        let g = w.episode_in(erased, at(2024, 1, 1), "erased").await;
        let k = w.episode_in(kept, at(2024, 1, 1), "kept").await;
        // An `owns` Edge goes from an account to a company.
        let (account_of, account_by, company_of, company_by) = if erased_is_source {
            (erased, g, kept, k)
        } else {
            (kept, k, erased, g)
        };
        let account = w
            .node_in(
                account_of,
                "account",
                account_by,
                json!({ "plan": "basic" }),
            )
            .await;
        let company = w
            .node_in(company_of, "company", company_by, json!({ "name": "Acme" }))
            .await;
        let gone = if erased_is_source { account } else { company };

        let holder = w.hold_row(gone.0).await;
        let erasure = erasing(&w, erased).await;
        let admin = w.db.admin().await;
        w.until_waiting(1).await;

        let tenant = w.tenant;
        let join = tokio::spawn({
            let other = w.db.store().await;
            async move {
                other
                    .as_user(values(json!({
                        "role": "authenticated",
                        "app_metadata": {
                            "tenant_id": tenant.0.to_string(),
                            "scopes": ALL_SCOPES
                        }
                    })))
                    .create_edge(
                        &NewEdge {
                            tenant: Some(tenant),
                            scope: Scope::new(kept),
                            kind: "owns".into(),
                            source: account,
                            target: company,
                        },
                        &Patch::new(k, ValidTime::UNKNOWN, values(json!({ "share": 1 }))),
                    )
                    .await
            }
        });
        assert!(waits(&w, &admin, erased, &join).await, "{erased}");
        holder.batch_execute("commit").await.unwrap();
        finished(erasure).await.unwrap();
        let joined = finished(join).await;
        assert!(matches!(joined, Err(Error::InvalidWrite(_))), "{joined:?}");
        let edges: i64 = admin
            .query_typed("select count(*) from gnomon.edge", &[])
            .await
            .unwrap()[0]
            .get(0);
        assert_eq!(edges, 0);
    }
}

#[tokio::test]
async fn two_erasures_of_scopes_that_edges_join_both_complete() {
    for (first, second) in [("billing", "hr"), ("hr", "billing")] {
        let w = World::new().await;
        let mut nodes = Vec::new();
        for scope in [first, second] {
            let e = w.episode_in(scope, at(2024, 1, 1), scope).await;
            let account = w
                .node_in(scope, "account", e, json!({ "plan": scope }))
                .await;
            let company = w
                .node_in(scope, "company", e, json!({ "name": scope }))
                .await;
            nodes.push((e, account, company));
        }
        let [(e1, a1, c1), (e2, a2, c2)] = nodes[..] else {
            unreachable!()
        };
        w.edge_in(first, a1, c2, e1, json!({ "share": 1 })).await;
        w.edge_in(second, a2, c1, e2, json!({ "share": 2 })).await;

        let holder = w.hold_row(a1.0).await;
        let one = erasing(&w, first).await;
        let admin = w.db.admin().await;
        w.until_waiting(1).await;
        let other = erasing(&w, second).await;
        w.until_waiting(2).await;
        holder.batch_execute("commit").await.unwrap();

        finished(one).await.unwrap();
        finished(other).await.unwrap();
        for table in tables_with_a_scope(&admin).await {
            let n: i64 = admin
                .query_typed(&format!("select count(*) from gnomon.{table}"), &[])
                .await
                .unwrap()[0]
                .get(0);
            assert_eq!(n, 0, "gnomon.{table}");
        }
    }
}

/// The SQLSTATE `sql` fails with, if it fails, run by hand in a task.
fn failing(mut client: Client, claims: String, sql: String) -> JoinHandle<Option<SqlState>> {
    tokio::spawn(async move {
        run(&mut client, &claims, &sql, true)
            .await
            .err()
            .and_then(|e| e.code().cloned())
    })
}

/// A transaction that has run `sql` as a worker of every Scope and has not
/// committed.
async fn open(w: &World, sql: &str) -> Client {
    let client = w.db.login().await;
    client.batch_execute("begin").await.unwrap();
    client
        .batch_execute("set local role gnomon_worker")
        .await
        .unwrap();
    client
        .query_typed(
            "select set_config('request.jwt.claims', $1, true)",
            &[(&claims(w, ALL_SCOPES), Type::TEXT)],
        )
        .await
        .unwrap();
    client.batch_execute(sql).await.unwrap();
    client
}

#[tokio::test]
async fn erase_scope_fails_to_be_run_again_when_a_further_scope_appears_after_its_locks() {
    let w = World::new().await;
    let b = w.episode_in("billing", at(2024, 1, 1), "billing").await;
    let acme = w
        .node_in("billing", "company", b, json!({ "name": "Acme" }))
        .await;
    let s = w.episode(at(2024, 1, 1), None).await;
    let owner = w
        .node("account", s, ValidTime::UNKNOWN, json!({ "plan": "basic" }))
        .await;
    let t = w.tenant.0;

    // A write to billing is running, so the Erasure waits for billing's lock,
    // having seen no other Scope. The same transaction then joins Acme from
    // another Scope.
    let writer = open(
        &w,
        &format!("select gnomon.record_episode('{t}', 'billing', 'more', now(), null)"),
    )
    .await;
    let sql = format!("select gnomon.erase_scope('{t}', 'billing')");
    let erasure = failing(w.db.login().await, claims(&w, ALL_SCOPES), sql.clone());
    w.until_one_waits_for_scope("billing").await;
    writer
        .batch_execute(&format!(
            "select gnomon.create_edge('{t}', 'support', 'owns', '{}', '{}'); commit",
            owner.0, acme.0
        ))
        .await
        .unwrap();

    assert_eq!(
        finished(erasure).await,
        Some(SqlState::T_R_SERIALIZATION_FAILURE)
    );
    let again = failing(w.db.login().await, claims(&w, ALL_SCOPES), sql);
    assert_eq!(finished(again).await, None);
    assert!(!w.exists("node", acme.0).await);
}

#[tokio::test]
async fn erase_node_and_erase_episode_fail_to_be_run_again_when_a_further_scope_appears() {
    let w = World::new().await;
    let b = w.episode_in("billing", at(2024, 1, 1), "billing").await;
    let c = w.episode_in("billing", at(2024, 1, 2), "cited later").await;
    let acme = w
        .node_in("billing", "company", b, json!({ "name": "Acme" }))
        .await;
    let account = w
        .node_in("billing", "account", b, json!({ "plan": "basic" }))
        .await;
    let h = w.episode_in("hr", at(2024, 1, 1), "hr").await;
    let outside = w
        .node_in("hr", "company", h, json!({ "name": "Outside" }))
        .await;
    let other = w
        .node_in("hr", "account", h, json!({ "plan": "pro" }))
        .await;
    let t = w.tenant.0;

    // An Edge of hr that joins Acme, not committed when the Erasure reads
    // what joins it. The Erasure then waits for Acme's lock.
    let writer = open(
        &w,
        &format!(
            "select gnomon.create_edge('{t}', 'hr', 'owns', '{}', '{}')",
            other.0, acme.0
        ),
    )
    .await;
    let sql = format!("select gnomon.erase_node('{t}', '{}')", acme.0);
    let erasure = failing(w.db.login().await, claims(&w, ALL_SCOPES), sql);
    w.until_one_waits_for(acme.0).await;
    writer.batch_execute("commit").await.unwrap();
    assert_eq!(
        finished(erasure).await,
        Some(SqlState::T_R_SERIALIZATION_FAILURE)
    );

    // An Edge of billing to a Node of hr that cites the Episode, not
    // committed when its Erasure reads what it touched. The Erasure then
    // waits for the Episode's row.
    let edge: Uuid = w
        .edge_in("billing", account, outside, b, json!({ "share": 1 }))
        .await
        .0;
    let writer = open(
        &w,
        &format!(
            "select gnomon.write_edge('{t}', '{edge}', '{}', null, null, null, null, \
             '{{\"share\": 2}}', '{{}}')",
            c.0
        ),
    )
    .await;
    let sql = format!("select gnomon.erase_episode('{t}', '{}')", c.0);
    let erasure = failing(w.db.login().await, claims(&w, ALL_SCOPES), sql);
    w.until_waiting(1).await;
    writer.batch_execute("commit").await.unwrap();
    assert_eq!(
        finished(erasure).await,
        Some(SqlState::T_R_SERIALIZATION_FAILURE)
    );
}

#[tokio::test]
async fn a_call_that_waited_for_an_erase_scope_that_erased_what_it_names_is_refused() {
    let w = World::new().await;
    let e = w.episode_in("billing", at(2024, 1, 1), "erased").await;
    let acme = w
        .node_in("billing", "company", e, json!({ "name": "Acme" }))
        .await;
    // Another Episode the callers see, which the Erasure leaves.
    w.episode_in("hr", at(2024, 1, 1), "kept").await;
    let (t, e, acme_id) = (w.tenant.0, e.0, acme.0);

    let holder = w.hold_row(acme_id).await;
    let erasure = erasing(&w, "billing").await;
    let admin = w.db.admin().await;
    w.until_waiting(1).await;

    let mut calls = Vec::new();
    for sql in [
        format!("select gnomon.retract_episode('{t}', '{e}')"),
        format!("select gnomon.erase_episode('{t}', '{e}')"),
        format!("select gnomon.stage_pending('{t}', '{e}', 'late')"),
        format!(
            "select gnomon.write_node('{t}', '{acme_id}', '{e}', null, null, null, null, \
             '{{\"name\": \"late\"}}', '{{}}')"
        ),
    ] {
        let client = w.db.login().await;
        let claims = claims(&w, &["billing", "hr"]);
        calls.push((sql.clone(), failing(client, claims, sql)));
    }
    for _ in 0..200 {
        if w.waiting_for_scope(&admin, "billing").await == 4 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(w.waiting_for_scope(&admin, "billing").await, 4);
    holder.batch_execute("commit").await.unwrap();
    finished(erasure).await.unwrap();

    for (sql, call) in calls {
        assert_eq!(
            finished(call).await,
            Some(SqlState::from_code("9GW01")),
            "{sql}"
        );
    }
}

#[tokio::test]
async fn an_erasure_takes_its_scope_locks_in_the_order_of_their_keys() {
    let w = World::new().await;
    let b = w.episode_in("billing", at(2024, 1, 1), "billing").await;
    let h = w.episode_in("hr", at(2024, 1, 1), "hr").await;
    let acme = w
        .node_in("billing", "company", b, json!({ "name": "Acme" }))
        .await;
    let owner = w
        .node_in("hr", "account", h, json!({ "plan": "basic" }))
        .await;
    // An Edge of hr joins billing's Node, and one of billing joins hr's, so
    // each Erasure takes both Scopes' locks.
    w.edge_in("hr", owner, acme, h, json!({ "share": 1 })).await;
    w.edge_in("billing", owner, acme, b, json!({ "share": 2 }))
        .await;

    let admin = w.db.admin().await;
    let first: String = admin
        .query_typed(
            "select s from unnest(array['billing', 'hr']) s
             order by gnomon.scope_lock_key($1, s) limit 1",
            &[(&w.tenant.0, Type::UUID)],
        )
        .await
        .unwrap()[0]
        .get(0);
    for erased in ["billing", "hr"] {
        let billing = w.hold_scope("billing").await;
        let hr = w.hold_scope("hr").await;
        let erasure = erasing(&w, erased).await;
        assert!(waits(&w, &admin, &first, &erasure).await, "{erased}");
        assert_eq!(held_while_waiting(&admin).await, 0, "{erased}");
        erasure.abort();
        billing.batch_execute("rollback").await.unwrap();
        hr.batch_execute("rollback").await.unwrap();
    }
}

/// The modes in which the lock of `scope` is held.
async fn modes(w: &World, admin: &Client, scope: &str) -> Vec<String> {
    admin
        .query_typed(
            "select l.mode from pg_locks l, gnomon.scope_lock_key($1, $2) k
             where l.locktype = 'advisory' and l.granted
               and l.database = (select oid from pg_database where datname = current_database())
               and l.classid::bigint = (k >> 32) & 4294967295
               and l.objid::bigint = k & 4294967295",
            &[(&w.tenant.0, Type::UUID), (&scope, Type::TEXT)],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect()
}

#[tokio::test]
async fn an_erasure_holds_the_lock_of_each_scope_it_reaches() {
    let w = World::new().await;
    let b = w.episode_in("billing", at(2024, 1, 1), "billing").await;
    let h = w.episode_in("hr", at(2024, 1, 1), "hr").await;
    let s = w.episode(at(2024, 1, 1), None).await;
    let acme = w
        .node_in("billing", "company", b, json!({ "name": "Acme" }))
        .await;
    let owner = w
        .node_in("hr", "account", h, json!({ "plan": "basic" }))
        .await;
    // hr is reached through an Edge, and support through a Summary of Acme
    // alone.
    w.edge_in("hr", owner, acme, h, json!({ "share": 1 })).await;
    let summary = format!(
        "select gnomon.write_summary('{}', '{SCOPE}', '{}', 'pays', now(), \
         array['{}']::uuid[], array['name'], array[null]::text[])",
        w.tenant.0, acme.0, s.0
    );
    let mut client = w.db.login().await;
    run(&mut client, &claims(&w, ALL_SCOPES), &summary, true)
        .await
        .unwrap();

    let admin = w.db.admin().await;
    let t = w.tenant.0;
    for (sql, billing) in [
        (
            format!("select gnomon.erase_node('{t}', '{}')", acme.0),
            "ShareLock",
        ),
        (
            format!("select gnomon.erase_scope('{t}', 'billing')"),
            "ExclusiveLock",
        ),
    ] {
        let holder = w.hold_row(acme.0).await;
        let erasure = failing(w.db.login().await, claims(&w, ALL_SCOPES), sql.clone());
        w.until_waiting(1).await;
        assert_eq!(modes(&w, &admin, "billing").await, [billing], "{sql}");
        assert_eq!(modes(&w, &admin, "hr").await, ["ShareLock"], "{sql}");
        assert_eq!(modes(&w, &admin, SCOPE).await, ["ShareLock"], "{sql}");
        erasure.abort();
        holder.batch_execute("rollback").await.unwrap();
    }
}

#[tokio::test]
async fn a_claim_and_a_schedule_leave_out_a_scope_that_is_erased_and_do_not_wait() {
    let w = World::new().await;
    let t = w.tenant.0;
    let both = claims(&w, &["billing", "hr"]);
    let mut client = w.db.login().await;
    for scope in ["billing", "hr"] {
        let e = w.episode_in(scope, at(2024, 1, 1), scope).await;
        let pending = format!("select gnomon.stage_pending('{t}', '{}', 'due')", e.0);
        run(&mut client, &both, &pending, true).await.unwrap();
    }
    let schedule = format!("select gnomon.schedule_maintain('{t}', interval '1 hour')");
    run(&mut client, &both, &schedule, true).await.unwrap();

    let _erasing = w.hold_scope("billing").await;
    let admin = w.db.admin().await;
    for sql in [
        format!("select gnomon.schedule_maintain('{t}', interval '1 hour')"),
        format!("select gnomon.claim_stage('{t}', null, interval '1 hour')"),
        format!("select gnomon.claim_maintain('{t}', interval '1 hour')"),
    ] {
        tokio::time::timeout(Duration::from_secs(10), run(&mut client, &both, &sql, true))
            .await
            .unwrap_or_else(|_| panic!("waited: {sql}"))
            .unwrap();
    }
    let claimed: Vec<String> = admin
        .query_typed(
            "select 'stage ' || scope from gnomon.stage_record where status = 'running'
             union all
             select 'maintain ' || scope from gnomon.maintain_request
             where lease_until is not null
             order by 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    assert_eq!(claimed, ["maintain hr", "stage hr"]);
}

#[tokio::test]
async fn a_call_of_another_tenant_is_refused_without_waiting_for_the_scope_lock() {
    let w = World::new().await;
    let t = w.tenant.0;
    let stranger = json!({
        "role": "gnomon_worker",
        "app_metadata": { "tenant_id": Uuid::new_v4().to_string(), "scopes": ["billing"] }
    })
    .to_string();
    let _erasing = w.hold_scope("billing").await;
    let mut client = w.db.login().await;
    // Row-level security refuses the Episode, and the Node's Kind check finds
    // no Kind of that Tenant.
    for (sql, refusal) in [
        (
            format!("select gnomon.record_episode('{t}', 'billing', 'x', now(), null)"),
            SqlState::INSUFFICIENT_PRIVILEGE,
        ),
        (
            format!("select gnomon.create_node('{t}', 'billing', 'company')"),
            SqlState::from_code("9GW01"),
        ),
    ] {
        let outcome = tokio::time::timeout(
            Duration::from_secs(10),
            run(&mut client, &stranger, &sql, false),
        )
        .await
        .unwrap_or_else(|_| panic!("waited: {sql}"));
        assert_eq!(outcome.unwrap_err().code(), Some(&refusal), "{sql}");
        client.batch_execute("rollback").await.unwrap();
    }
}

#[tokio::test]
async fn a_community_with_a_node_of_another_scope_locks_no_node_before_that_scope() {
    let w = World::new().await;
    let b = w.episode_in("billing", at(2024, 1, 1), "billing").await;
    let h = w.episode_in("hr", at(2024, 1, 1), "hr").await;
    let ours = w
        .node_in("billing", "company", b, json!({ "name": "Ours" }))
        .await;
    let theirs = w
        .node_in("hr", "company", h, json!({ "name": "Theirs" }))
        .await;
    // The Nodes are locked in order of ID, so billing's comes first.
    assert!(ours.0 < theirs.0);
    let sql = format!(
        "select gnomon.write_community('{}', 'billing', '{{}}', null, \
         array['{}', '{}']::uuid[], 'x', now(), array['{}']::uuid[], array['name'], \
         array[null]::text[])",
        w.tenant.0, ours.0, theirs.0, b.0
    );

    let holder = w.hold_scope("hr").await;
    let admin = w.db.admin().await;
    let call = failing(w.db.login().await, claims(&w, ALL_SCOPES), sql);
    assert!(waits(&w, &admin, "hr", &call).await);
    let node_locks: i64 = admin
        .query_typed(
            "select count(*) from pg_locks l, gnomon.node_lock_key($1, $2) k
             where l.locktype = 'advisory' and l.granted
               and l.classid::bigint = (k >> 32) & 4294967295
               and l.objid::bigint = k & 4294967295",
            &[(&w.tenant.0, Type::UUID), (&ours.0, Type::UUID)],
        )
        .await
        .unwrap()[0]
        .get(0);
    holder.batch_execute("rollback").await.unwrap();
    assert_eq!(node_locks, 0);
    assert_eq!(finished(call).await, Some(SqlState::from_code("9GW01")));
}

/// The Scopes whose locks the transaction that runs `sql` holds. It is rolled
/// back.
async fn scopes_locked(w: &World, admin: &Client, sql: &str) -> BTreeSet<&'static str> {
    let client = open(w, sql).await;
    let mut locked = BTreeSet::new();
    for &scope in ALL_SCOPES {
        if !modes(w, admin, scope).await.is_empty() {
            locked.insert(scope);
        }
    }
    client.batch_execute("rollback").await.unwrap();
    locked
}

#[tokio::test]
async fn a_call_locks_the_scopes_it_reaches_and_no_other() {
    let w = World::new().await;
    let t = w.tenant.0;
    let admin = w.db.admin().await;
    let all = claims(&w, ALL_SCOPES);
    let mut client = w.db.login().await;
    // hr is filled first, so that a lookup that takes any row takes one of
    // hr's.
    let h = w.episode_in("hr", at(2024, 1, 1), "hr").await;
    let theirs = w
        .node_in("hr", "account", h, json!({ "plan": "basic" }))
        .await;
    let their_company = w
        .node_in("hr", "company", h, json!({ "name": "Theirs" }))
        .await;
    let their_edge = w
        .edge_in("hr", theirs, their_company, h, json!({ "share": 1 }))
        .await;
    let summary = format!(
        "select gnomon.write_summary('{t}', 'hr', '{}', 'pays', now(), array['{}']::uuid[], \
         array['name'], array[null]::text[])",
        their_company.0, h.0
    );
    run(&mut client, &all, &summary, true).await.unwrap();

    let e = w.episode_in("billing", at(2024, 1, 2), "first").await;
    let f = w.episode_in("billing", at(2024, 1, 3), "second").await;
    let s = w.episode(at(2024, 1, 4), None).await;
    let a = w
        .node_in("billing", "account", e, json!({ "plan": "basic" }))
        .await;
    let c = w
        .node_in("billing", "company", e, json!({ "name": "Acme" }))
        .await;
    let lone = w
        .node_in("billing", "company", e, json!({ "name": "Lone" }))
        .await;
    let edge = w.edge_in("billing", a, c, e, json!({ "share": 1 })).await;
    // An Edge of support that joins two of billing's Nodes, and one of hr
    // that joins a Node of hr to one of billing.
    let across = w.edge_in(SCOPE, a, c, s, json!({ "share": 2 })).await;
    let reaching = w.edge_in("hr", theirs, c, h, json!({ "share": 3 })).await;
    let (e, f, a, c, lone) = (e.0, f.0, a.0, c.0, lone.0);
    let (edge, across) = (edge.0, across.0);
    for sql in [
        format!("select gnomon.stage_pending('{t}', '{f}', 'claimed')"),
        format!("select gnomon.claim_stage('{t}', '{f}', interval '1 hour')"),
    ] {
        run(&mut client, &all, &sql, true).await.unwrap();
    }

    let write = |f: &str, id: Uuid, value: &str| {
        format!(
            "select gnomon.{f}('{t}', '{id}', '{e}', null, null, null, null, '{value}', '{{}}')"
        )
    };
    // A write in hr, which a lookup that takes the first Scope by name would
    // get wrong.
    let theirs_write = |f: &str, id: Uuid, value: &str| {
        format!(
            "select gnomon.{f}('{t}', '{id}', '{}', null, null, null, null, '{value}', '{{}}')",
            h.0
        )
    };
    let billing: &[&str] = &["billing"];
    let hr: &[&str] = &["hr"];
    let both: &[&str] = &["billing", SCOPE];
    for (sql, reached) in [
        (
            format!("select gnomon.create_edge('{t}', 'billing', 'owns', '{a}', '{c}')"),
            billing,
        ),
        (write("write_node", a, r#"{"plan": "gold"}"#), billing),
        (write("write_edge", edge, r#"{"share": 4}"#), billing),
        (
            theirs_write("write_node", theirs.0, r#"{"plan": "gold"}"#),
            hr,
        ),
        (
            theirs_write("write_edge", their_edge.0, r#"{"share": 5}"#),
            hr,
        ),
        (
            format!("select gnomon.retract_episode('{t}', '{e}')"),
            billing,
        ),
        (
            format!("select gnomon.stage_pending('{t}', '{e}', 'another')"),
            billing,
        ),
        (
            format!("select gnomon.add_stage_usage('{t}', '{f}', 'claimed', 'm', 1, 1, 1, null)"),
            billing,
        ),
        (
            format!(
                "select gnomon.finish_stage('{t}', '{f}', 'claimed', 1, 'succeeded', null, null, \
                 null)"
            ),
            billing,
        ),
        (
            format!(
                "select gnomon.write_summary('{t}', 'billing', '{a}', 'pays', now(), \
                 array['{e}']::uuid[], array['plan'], array[null]::text[])"
            ),
            billing,
        ),
        (
            format!(
                "select gnomon.write_community('{t}', 'billing', '{{}}', null, \
                 array['{a}']::uuid[], 'who pays', now(), array['{e}']::uuid[], array['plan'], \
                 array[null]::text[])"
            ),
            billing,
        ),
        (
            format!("select gnomon.erase_episode('{t}', '{f}')"),
            billing,
        ),
        (
            format!("select gnomon.erase_node('{t}', '{lone}')"),
            billing,
        ),
        (format!("select gnomon.erase_edge('{t}', '{across}')"), both),
        (format!("select gnomon.erase_node('{t}', '{a}')"), both),
    ] {
        let locked = scopes_locked(&w, &admin, &sql).await;
        assert_eq!(locked, reached.iter().copied().collect(), "{sql}");
    }

    // Erase Episode locks the row of the Episode it erases, and of no other.
    let erasing = open(&w, &format!("select gnomon.erase_episode('{t}', '{f}')")).await;
    admin
        .execute_typed(
            "select from gnomon.episode where id = $1 for update nowait",
            &[(&e, Type::UUID)],
        )
        .await
        .unwrap();
    erasing.batch_execute("rollback").await.unwrap();

    // What reaches into billing from hr is locked, the Edge and its far end.
    let erasing = open(&w, &format!("select gnomon.erase_scope('{t}', 'billing')")).await;
    for id in [reaching.0, theirs.0] {
        let held: i64 = admin
            .query_typed(
                "select count(*) from pg_locks l, gnomon.node_lock_key($1, $2) k
                 where l.locktype = 'advisory' and l.granted
                   and l.classid::bigint = (k >> 32) & 4294967295
                   and l.objid::bigint = k & 4294967295",
                &[(&t, Type::UUID), (&id, Type::UUID)],
            )
            .await
            .unwrap()[0]
            .get(0);
        assert_eq!(held, 1, "{id}");
    }
    erasing.batch_execute("rollback").await.unwrap();
}

#[tokio::test]
async fn a_claim_locks_the_scopes_with_due_work_and_no_other() {
    let w = World::new().await;
    let t = w.tenant.0;
    let admin = w.db.admin().await;
    let all = claims(&w, ALL_SCOPES);
    let mut client = w.db.login().await;
    let due = w.episode_in("billing", at(2024, 1, 1), "due").await.0;
    let waiting = w.episode_in("hr", at(2024, 1, 1), "waiting").await.0;
    for (episode, stage) in [
        (due, "due"),
        (waiting, "retried_later"),
        (waiting, "running"),
        (waiting, "done"),
    ] {
        let sql = format!("select gnomon.stage_pending('{t}', '{episode}', '{stage}')");
        run(&mut client, &all, &sql, true).await.unwrap();
    }
    let schedule = format!("select gnomon.schedule_maintain('{t}', interval '1 hour')");
    run(&mut client, &all, &schedule, true).await.unwrap();
    // billing has work due. hr's records wait on a retry, on a lease and on
    // nothing, and its request is not due. support's request is leased.
    admin
        .batch_execute(
            "update gnomon.stage_record
               set status = 'retry', last_error_code = 'x', retry_at = now() + interval '1 day'
               where stage = 'retried_later';
             update gnomon.stage_record
               set status = 'running', lease_until = now() + interval '1 day'
               where stage = 'running';
             update gnomon.stage_record set status = 'succeeded' where stage = 'done';
             update gnomon.maintain_request set due_at = now() + interval '1 day'
               where scope = 'hr';
             update gnomon.maintain_request set lease_until = now() + interval '1 day'
               where scope = 'support';",
        )
        .await
        .unwrap();

    let claim =
        |episode: &str| format!("select gnomon.claim_stage('{t}', {episode}, interval '1 hour')");
    let billing = BTreeSet::from(["billing"]);
    for sql in [
        claim("null"),
        format!("select gnomon.claim_maintain('{t}', interval '1 hour')"),
    ] {
        assert_eq!(scopes_locked(&w, &admin, &sql).await, billing, "{sql}");
    }
    // A claim that names another Tenant takes no lock at all.
    let other = format!(
        "select gnomon.claim_stage('{}', null, interval '1 hour')",
        Uuid::new_v4()
    );
    let claiming = open(&w, &other).await;
    let held: i64 = admin
        .query_typed(
            "select count(*) from pg_locks
             where locktype = 'advisory'
               and database = (select oid from pg_database where datname = current_database())",
            &[],
        )
        .await
        .unwrap()[0]
        .get(0);
    assert_eq!(held, 0);
    claiming.batch_execute("rollback").await.unwrap();
    // A claim for one Episode leaves out another's due record.
    let other = format!("select gnomon.stage_pending('{t}', '{waiting}', 'due_too')");
    run(&mut client, &all, &other, true).await.unwrap();
    let sql = claim(&format!("'{due}'"));
    assert_eq!(scopes_locked(&w, &admin, &sql).await, billing, "{sql}");
}

#[tokio::test]
async fn a_summary_of_another_scopes_node_takes_both_scope_locks_in_order() {
    let w = World::new().await;
    let admin = w.db.admin().await;
    let scopes: Vec<String> = admin
        .query_typed(
            "select s from unnest(array['billing', 'hr']) s
             order by gnomon.scope_lock_key($1, s)",
            &[(&w.tenant.0, Type::UUID)],
        )
        .await
        .unwrap()
        .iter()
        .map(|row| row.get(0))
        .collect();
    // The Node's Scope has the lower key, and the Summary's the higher.
    let (of_node, of_summary) = (&scopes[0], &scopes[1]);
    let n = w.episode_in(of_node, at(2024, 1, 1), "node").await;
    let s = w.episode_in(of_summary, at(2024, 1, 2), "summary").await;
    let acme = w
        .node_in(of_node, "company", n, json!({ "name": "Acme" }))
        .await;
    let sql = format!(
        "select gnomon.write_summary('{}', '{of_summary}', '{}', 'pays', now(), \
         array['{}']::uuid[], array['name'], array[null]::text[])",
        w.tenant.0, acme.0, s.0
    );

    let holder = w.hold_scope(of_node).await;
    let call = failing(w.db.login().await, claims(&w, ALL_SCOPES), sql);
    assert!(waits(&w, &admin, of_node, &call).await);
    assert_eq!(held_while_waiting(&admin).await, 0);
    holder.batch_execute("rollback").await.unwrap();
    assert_eq!(finished(call).await, None);
}

#[tokio::test]
async fn an_erasure_that_waited_for_one_that_erased_what_it_names_is_refused() {
    for first in ["erase_node", "erase_scope"] {
        let w = World::new().await;
        let t = w.tenant.0;
        let e = w.episode_in("billing", at(2024, 1, 1), "erased").await;
        let owner = w
            .node_in("billing", "account", e, json!({ "plan": "basic" }))
            .await;
        let acme = w
            .node_in("billing", "company", e, json!({ "name": "Acme" }))
            .await;
        let edge = w
            .edge_in("billing", owner, acme, e, json!({ "share": 1 }))
            .await;
        // Another Edge and its end, which an Erasure of Acme leaves.
        let other = w
            .node_in("billing", "company", e, json!({ "name": "Other" }))
            .await;
        w.edge_in("billing", owner, other, e, json!({ "share": 2 }))
            .await;
        let erase_node = format!("select gnomon.erase_node('{t}', '{}')", acme.0);
        let erase_edge = format!("select gnomon.erase_edge('{t}', '{}')", edge.0);
        let sql = if first == "erase_node" {
            erase_node.clone()
        } else {
            format!("select gnomon.erase_scope('{t}', 'billing')")
        };

        let holder = w.hold_row(acme.0).await;
        let erasure = failing(w.db.login().await, claims(&w, ALL_SCOPES), sql);
        w.until_waiting(1).await;
        let mut calls = Vec::new();
        for sql in [erase_node, erase_edge] {
            let client = w.db.login().await;
            calls.push((sql.clone(), failing(client, claims(&w, ALL_SCOPES), sql)));
        }
        w.until_waiting(3).await;
        holder.batch_execute("commit").await.unwrap();

        assert_eq!(finished(erasure).await, None, "{first}");
        for (sql, call) in calls {
            assert_eq!(
                finished(call).await,
                Some(SqlState::from_code("9GW01")),
                "{sql} behind {first}"
            );
        }
    }
}
