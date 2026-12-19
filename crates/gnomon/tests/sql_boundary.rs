//! Seam 2: the SQL boundary, adversarially.
//!
//! These tests bypass the Rust core. They connect as the login role, switch
//! to a caller role with claims set, as any SQL client could, and try to
//! cross a Tenant or Scope. Each attempt must fail: RLS, grants and invoker
//! functions are the barrier, not the Rust core (ADR-0005, ADR-0009).

#![allow(clippy::unwrap_used)]

mod support;

use gnomon::{EpisodeId, NewEpisode, Scope, Store, TenantId};
use serde_json::json;
use support::TestDb;
use support::erasure::BM25_COUNT_TABLES;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::Type;
use tokio_postgres::{Client, Transaction};
use uuid::Uuid;

const USER: &str = "authenticated";
const WORKER: &str = "gnomon_worker";

fn claims(tenant: Uuid, scopes: &[&str]) -> String {
    json!({ "role": "authenticated", "app_metadata": { "tenant_id": tenant.to_string(), "scopes": scopes } })
        .to_string()
}

/// Opens a transaction as `role` with `claims`, the way a caller would.
async fn as_caller<'c>(client: &'c mut Client, role: &str, claims: &str) -> Transaction<'c> {
    let tx = client.transaction().await.unwrap();
    tx.batch_execute(&format!("set local role {role}"))
        .await
        .unwrap();
    tx.query_typed(
        "select set_config('request.jwt.claims', $1, true)",
        &[(&claims, Type::TEXT)],
    )
    .await
    .unwrap();
    tx
}

fn assert_refused(result: Result<impl std::fmt::Debug, tokio_postgres::Error>, what: &str) {
    match result {
        Err(e) => assert_eq!(
            e.code(),
            Some(&SqlState::INSUFFICIENT_PRIVILEGE),
            "{what}: expected a privilege or RLS refusal, got {e:?}"
        ),
        Ok(v) => panic!("{what} was allowed: {v:?}"),
    }
}

/// Two Tenants, each with an Episode in `support` and one in `billing`.
struct World {
    db: TestDb,
    t1: Uuid,
    t2: Uuid,
    t1_support: Uuid,
    t1_billing: Uuid,
    t2_support: Uuid,
}

async fn world() -> World {
    let db = TestDb::migrated().await;
    let store = Store::connect(&db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let (t1, t2) = (Uuid::new_v4(), Uuid::new_v4());
    let record = |t: Uuid, scope: &str| {
        let store = &store;
        let scope = scope.to_owned();
        async move {
            let EpisodeId(id) = store
                .as_worker(TenantId(t), Scope::new(scope.clone()), None)
                .record_episode(&NewEpisode {
                    tenant: Some(TenantId(t)),
                    scope: Scope::new(scope.clone()),
                    content: format!("{t} {scope}"),
                    reference_time: "2024-01-01T00:00:00Z".parse().unwrap(),
                    authority: None,
                })
                .await
                .unwrap();
            id
        }
    };
    let t1_support = record(t1, "support").await;
    let t1_billing = record(t1, "billing").await;
    let t2_support = record(t2, "support").await;
    record(t2, "billing").await;
    World {
        db,
        t1,
        t2,
        t1_support,
        t1_billing,
        t2_support,
    }
}

async fn visible_ids(
    tx: &Transaction<'_>,
    sql: &str,
    params: &[(&(dyn tokio_postgres::types::ToSql + Sync), Type)],
) -> Vec<Uuid> {
    tx.query_typed(sql, params)
        .await
        .unwrap()
        .iter()
        .map(|r| r.get::<_, Uuid>(0))
        .collect()
}

#[tokio::test]
async fn a_caller_selecting_the_table_directly_sees_only_its_own_tenant_and_scopes() {
    let w = world().await;
    for role in [USER, WORKER] {
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
        let ids = visible_ids(&tx, "select id from gnomon.episode", &[]).await;
        assert_eq!(ids, vec![w.t1_support], "{role} saw {ids:?}");

        let by_id = visible_ids(
            &tx,
            "select id from gnomon.episode where id = any($1)",
            &[(&vec![w.t1_billing, w.t2_support], Type::UUID_ARRAY)],
        )
        .await;
        assert!(
            by_id.is_empty(),
            "{role} read another Tenant's or Scope's Episode: {by_id:?}"
        );
    }
}

#[tokio::test]
async fn a_caller_cannot_read_another_tenant_or_scope_through_read_episode() {
    let w = world().await;
    let mut client = w.db.login().await;
    let tx = as_caller(&mut client, USER, &claims(w.t1, &["support"])).await;
    let sql = "select id from gnomon.read_episode($1, $2)";
    for (tenant, id) in [
        (w.t2, w.t2_support),
        (w.t1, w.t2_support),
        (w.t1, w.t1_billing),
    ] {
        let ids = visible_ids(&tx, sql, &[(&tenant, Type::UUID), (&id, Type::UUID)]).await;
        assert!(
            ids.is_empty(),
            "read_episode({tenant}, {id}) returned {ids:?}"
        );
    }
    let own = visible_ids(
        &tx,
        sql,
        &[(&w.t1, Type::UUID), (&w.t1_support, Type::UUID)],
    )
    .await;
    assert_eq!(own, vec![w.t1_support]);
}

#[tokio::test]
async fn a_caller_cannot_record_an_episode_into_another_tenant_or_scope_through_record_episode() {
    let w = world().await;
    let attempts = [
        (w.t2, "support", "another Tenant"),
        (w.t1, "billing", "another Scope"),
    ];
    for (tenant, scope, what) in attempts {
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, USER, &claims(w.t1, &["support"])).await;
        let call = tx
            .query_typed(
                "select gnomon.record_episode($1, $2, 'forged', now(), null)",
                &[(&tenant, Type::UUID), (&scope, Type::TEXT)],
            )
            .await;
        assert_refused(call, &format!("record_episode into {what}"));
    }
}

// A Scope that is not known to be among the caller's.

/// A deployment's `gnomon.allowed_scopes()` that answers NULL.
const NO_SCOPE_LIST: &str = "
create or replace function gnomon.allowed_scopes() returns text[]
  language sql stable parallel safe security invoker set search_path = pg_catalog, pg_temp
  as $$ select null::text[] $$";

/// Deployments' `gnomon.writable_scopes()` that name no Scope as writable:
/// one answers NULL, the other a list holding a NULL.
const NO_WRITABLE_SCOPE: [&str; 2] = [
    "create or replace function gnomon.writable_scopes() returns text[]
       language sql stable parallel safe security invoker set search_path = pg_catalog, pg_temp
       as $$ select null::text[] $$",
    "create or replace function gnomon.writable_scopes() returns text[]
       language sql stable parallel safe security invoker set search_path = pg_catalog, pg_temp
       as $$ select array['support', null] $$",
];

/// A Scope the caller reads and that is not known to be writable is read-only.
#[tokio::test]
async fn a_scope_not_known_to_be_writable_is_refused_as_read_only() {
    let w = world().await;
    w.db.grant_erasure(USER).await;
    let mut client = w.db.login().await;
    let both = claims(w.t1, &["support", "billing"]);
    for replacement in NO_WRITABLE_SCOPE {
        w.db.operator()
            .await
            .batch_execute(replacement)
            .await
            .unwrap();
        for sql in [
            "select * from gnomon.erase_scope($1, 'billing')".to_owned(),
            format!("select * from gnomon.erase_episode($1, '{}')", w.t1_billing),
            "select * from gnomon.check_write_scope($1, 'billing')".to_owned(),
        ] {
            let tx = as_caller(&mut client, USER, &both).await;
            let err = tx
                .query_typed(&sql, &[(&w.t1, Type::UUID)])
                .await
                .expect_err(&format!("{replacement}: {sql} is refused"));
            assert_eq!(
                err.code(),
                Some(&SqlState::INSUFFICIENT_PRIVILEGE),
                "{replacement}: {sql}: {err:?}"
            );
            assert_eq!(
                err.as_db_error().unwrap().message(),
                "Scope billing is read-only for the caller",
                "{replacement}: {sql}"
            );
        }
    }
}

/// `= any` is neither true nor false for a key that matches none of a list
/// holding a `null`, and for any key when there is no list. Both are a no
/// (ADR-0024): every call that names a Scope, or an item in one, refuses it
/// as it refuses an absent one.
#[tokio::test]
async fn a_scope_not_known_to_be_among_the_callers_is_refused_as_an_absent_one_is() {
    let w = world().await;
    w.db.grant_erasure(USER).await;
    let mut client = w.db.login().await;
    let tx = as_caller(&mut client, USER, &claims(w.t1, &["billing"])).await;
    let id = |sql: &'static str| {
        let tx = &tx;
        let t = w.t1;
        async move { tx.query_typed(sql, &[(&t, Type::UUID)]).await.unwrap()[0].get::<_, Uuid>(0) }
    };
    let node = id("select gnomon.create_node($1, 'billing', 'node')").await;
    let edge = id("select gnomon.create_edge($1, 'billing', 'edge', n, n)
                   from gnomon.create_node($1, 'billing', 'node') n")
    .await;
    tx.commit().await.unwrap();

    let hidden_scope = "Scope billing is not visible to the caller".to_owned();
    let calls = [
        (
            "select * from gnomon.erase_scope($1, 'billing')".to_owned(),
            hidden_scope.clone(),
        ),
        (
            format!("select * from gnomon.erase_episode($1, '{}')", w.t1_billing),
            format!("Episode {} is not visible to the caller", w.t1_billing),
        ),
        (
            format!("select * from gnomon.erase_node($1, '{node}')"),
            format!("Node {node} is not visible to the caller"),
        ),
        (
            format!("select * from gnomon.erase_edge($1, '{edge}')"),
            format!("Edge {edge} is not visible to the caller"),
        ),
        (
            "select * from gnomon.check_write_scope($1, 'billing')".to_owned(),
            hidden_scope.clone(),
        ),
        (
            "select * from gnomon.list_gaps($1, 'billing', null, null, null, 10)".to_owned(),
            hidden_scope.clone(),
        ),
        (
            format!(
                "select * from gnomon.list_episode_gaps($1, 'billing', '{}', 10)",
                w.t1_billing
            ),
            hidden_scope.clone(),
        ),
        (
            "select * from gnomon.read_gap_failures($1, 'billing')".to_owned(),
            hidden_scope,
        ),
    ];

    let claims_with_a_null = json!({ "role": "authenticated", "app_metadata": { "tenant_id": w.t1.to_string(), "scopes": ["support", null] } })
        .to_string();
    for (what, replacement) in [
        ("a null in the list", None),
        ("no list", Some(NO_SCOPE_LIST)),
    ] {
        if let Some(sql) = replacement {
            w.db.operator().await.batch_execute(sql).await.unwrap();
        }
        for (sql, refusal) in &calls {
            let tx = as_caller(&mut client, USER, &claims_with_a_null).await;
            let err = tx
                .query_typed(sql, &[(&w.t1, Type::UUID)])
                .await
                .expect_err(&format!("{what}: {sql} is refused"));
            assert_eq!(
                err.code().map(|c| c.code()),
                Some("9GW01"),
                "{what}: {sql}: {err:?}"
            );
            assert_eq!(
                err.as_db_error().unwrap().message(),
                refusal,
                "{what}: {sql}"
            );
        }
    }
}

/// A caller role may run the write check directly (#49): it passes for a
/// Scope the caller may write in its own Tenant, and refuses another Tenant
/// and a Scope the caller cannot see. It is a stable invoker function, so
/// it writes nothing.
#[tokio::test]
async fn a_caller_may_run_the_write_check_and_it_refuses_another_tenant_or_scope() {
    let w = world().await;
    let check = "select gnomon.check_write_scope($1, $2)";
    for role in [USER, WORKER] {
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
        tx.query_typed(check, &[(&w.t1, Type::UUID), (&"support", Type::TEXT)])
            .await
            .unwrap_or_else(|e| panic!("{role}: its own Scope: {e:?}"));
        drop(tx);
        let attempts = [
            (w.t2, "support", Some(SqlState::INSUFFICIENT_PRIVILEGE)),
            (w.t1, "billing", None),
        ];
        for (tenant, scope, code) in attempts {
            let mut client = w.db.login().await;
            let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
            let err = tx
                .query_typed(check, &[(&tenant, Type::UUID), (&scope, Type::TEXT)])
                .await
                .expect_err("the check refuses");
            match code {
                Some(code) => assert_eq!(err.code(), Some(&code), "{role} {scope}"),
                None => assert_eq!(err.code().map(|c| c.code()), Some("9GW01"), "{role}"),
            }
        }
    }
}

#[tokio::test]
async fn a_caller_with_no_claims_or_malformed_claims_sees_nothing() {
    let w = world().await;
    let no_tenant = json!({ "app_metadata": { "scopes": ["support"] } }).to_string();
    let scopes_not_a_list =
        json!({ "app_metadata": { "tenant_id": w.t1.to_string(), "scopes": "support" } })
            .to_string();
    for c in ["", "{}", no_tenant.as_str(), scopes_not_a_list.as_str()] {
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, USER, c).await;
        let ids = visible_ids(&tx, "select id from gnomon.episode", &[]).await;
        assert!(ids.is_empty(), "claims {c:?} saw {ids:?}");
    }
}

#[tokio::test]
async fn the_login_role_itself_cannot_read_or_write_episodes() {
    let w = world().await;
    let client = w.db.login().await;
    assert_refused(
        client
            .query_typed("select id from gnomon.episode", &[])
            .await,
        "the login role reading",
    );
    assert_refused(
        client
            .query_typed(
                "select gnomon.record_episode($1, 'support', 'x', now(), null)",
                &[(&w.t1, Type::UUID)],
            )
            .await,
        "the login role calling record_episode",
    );
}

#[tokio::test]
async fn a_caller_cannot_redirect_the_store_functions_through_its_search_path() {
    let w = world().await;
    let mut client = w.db.login().await;
    let tx = as_caller(&mut client, USER, &claims(w.t1, &["support"])).await;
    // Shadow the table and the helper functions in the caller's own temporary
    // schema, and put that schema first.
    tx.batch_execute(
        "create temporary table episode (tenant_id uuid, scope text, id uuid, content text,
           reference_time timestamptz, authority integer, recorded_at timestamptz);
         set local search_path = pg_temp, public;",
    )
    .await
    .unwrap();
    tx.query_typed(
        "insert into pg_temp.episode values ($1, 'support', $2, 'shadow', now(), null, now())",
        &[(&w.t1, Type::UUID), (&w.t1_billing, Type::UUID)],
    )
    .await
    .unwrap();

    let read = tx
        .query_typed(
            "select content from gnomon.read_episode($1, $2)",
            &[(&w.t1, Type::UUID), (&w.t1_billing, Type::UUID)],
        )
        .await
        .unwrap();
    assert!(
        read.is_empty(),
        "read_episode read the caller's shadow table"
    );

    let id: Uuid = tx
        .query_typed(
            "select gnomon.record_episode($1, 'support', 'real', now(), null)",
            &[(&w.t1, Type::UUID)],
        )
        .await
        .unwrap()[0]
        .get(0);
    let real = visible_ids(
        &tx,
        "select id from gnomon.episode where id = $1",
        &[(&id, Type::UUID)],
    )
    .await;
    assert_eq!(
        real,
        vec![id],
        "record_episode wrote somewhere other than gnomon.episode"
    );
}

// The catalog, read as the caller would see it. These pin the acceptance
// criteria for every table and function a later migration adds.

/// The policies' conditions on the Tenant, the readable Scopes and the
/// writable Scopes, as PostgreSQL prints them: each a sub-select (ADR-0005).
const TENANT_CONDITION: &str = "(tenant_id = ( SELECT gnomon.tenant_id() AS tenant_id))";
const READABLE_CONDITION: &str =
    "(scope = ANY (( SELECT gnomon.allowed_scopes() AS allowed_scopes)::text[]))";
const WRITABLE_CONDITION: &str =
    "(scope = ANY (( SELECT gnomon.writable_scopes() AS writable_scopes)::text[]))";

/// The Ontology's tables. They carry a Tenant and no Scope, because every
/// Scope of a Tenant shares one Ontology, and their policies check the Tenant
/// alone.
const ONTOLOGY_TABLES: &[&str] = &["kind", "kind_rule", "kind_merge"];

/// Every table has RLS and a Tenant, and every policy reads only the
/// caller's Tenant and Scopes, with two exceptions. The eraser role's policies
/// check the Tenant alone, because an Erasure removes what depends on what it
/// erases in every Scope (#83). The search index trigger's policies on the
/// BM25 counts reach every Scope whose counts its own transaction changed.
/// No other role gains reach outside the caller's Scopes.
#[tokio::test]
async fn every_gnomon_table_has_rls_and_every_policy_but_the_erasers_and_the_counts_reads_only_the_callers_scopes()
 {
    let w = world().await;
    let client = w.db.login().await;
    let tables = client
        .query_typed(
            "select c.relname, c.relrowsecurity,
                    exists (select from pg_attribute a where a.attrelid = c.oid and a.attname = 'tenant_id' and not a.attisdropped),
                    exists (select from pg_attribute a where a.attrelid = c.oid and a.attname = 'scope' and not a.attisdropped)
             from pg_class c join pg_namespace n on n.oid = c.relnamespace
             where n.nspname = 'gnomon' and c.relkind in ('r', 'p')
             order by 1",
            &[],
        )
        .await
        .unwrap();
    assert!(tables.len() >= 4);
    for t in &tables {
        let (name, rls, tenant, scope): (String, bool, bool, bool) =
            (t.get(0), t.get(1), t.get(2), t.get(3));
        assert!(rls, "gnomon.{name} has no RLS");
        if name == "schema_version" || name == "tenancy" {
            // The ledger describes the schema, and the tenancy row
            // describes the deployment. Neither holds a graph.
            continue;
        }
        assert!(tenant, "gnomon.{name} lacks a tenant_id column");
        let policies = client
            .query_typed(
                "select qual, with_check, roles::text[] from pg_policies
                 where schemaname = 'gnomon' and tablename = $1",
                &[(&name, Type::TEXT)],
            )
            .await
            .unwrap();
        assert!(!policies.is_empty(), "gnomon.{name} has no policy");
        let ontology = ONTOLOGY_TABLES.contains(&name.as_str());
        assert_eq!(
            scope, !ontology,
            "gnomon.{name}: graph tables have a scope column and Ontology tables none"
        );
        let expected = if ontology {
            TENANT_CONDITION.to_owned()
        } else {
            format!("({TENANT_CONDITION} AND {READABLE_CONDITION})")
        };
        for p in &policies {
            let (using, check, roles): (Option<String>, Option<String>, Vec<String>) =
                (p.get(0), p.get(1), p.get(2));
            assert!(
                using.is_some() || check.is_some(),
                "gnomon.{name} has a policy that checks nothing"
            );
            // The eraser, for Erasure alone: every Scope of the caller's
            // Tenant, and no other Tenant (#83). Its functions check the
            // Scopes of what they erase and of what they return.
            // The Ontology's tables check the Tenant alone for every role.
            if roles == ["gnomon_eraser"] && !ontology {
                let tenant = Some(TENANT_CONDITION.to_owned());
                assert_eq!(using, tenant, "gnomon.{name}: the eraser's USING");
                assert_eq!(check, tenant, "gnomon.{name}: the eraser's CHECK");
                continue;
            }
            // The search index function, a definer, changes the BM25 counts
            // only of a Scope whose changes its own transaction recorded,
            // and records only its own transaction's changes (migration
            // 0016). No caller writes either table.
            if BM25_COUNT_TABLES.contains(&name.as_str()) && roles == ["gnomon_definer"] {
                let pending = format!(
                    "({TENANT_CONDITION} AND (EXISTS ( SELECT\n   \
                     FROM gnomon.search_count_delta d\n  \
                     WHERE ((d.tenant_id = {name}.tenant_id) AND \
                     (d.written_in = pg_current_xact_id_if_assigned()) AND \
                     (d.scope = {name}.scope)))))"
                );
                let (own_using, own_check) = if name == "search_count_delta" {
                    (
                        format!(
                            "({TENANT_CONDITION} AND \
                             (written_in = pg_current_xact_id_if_assigned()))"
                        ),
                        format!("({TENANT_CONDITION} AND (written_in = pg_current_xact_id()))"),
                    )
                } else {
                    (pending.clone(), pending)
                };
                assert_eq!(using, Some(own_using), "gnomon.{name} the definer's USING");
                assert_eq!(check, Some(own_check), "gnomon.{name} the definer's CHECK");
                continue;
            }
            // The writer role writes only a Scope the caller may both read
            // and write, and some of its policies add a condition (#81).
            if roles == ["gnomon_writer"] {
                let writable = format!(
                    "({TENANT_CONDITION} AND {READABLE_CONDITION} AND {WRITABLE_CONDITION}"
                );
                for e in [&using, &check].into_iter().flatten() {
                    assert!(
                        e.starts_with(&writable),
                        "gnomon.{name}: the writer's policy is {e}"
                    );
                }
                continue;
            }
            if let Some(using) = using {
                assert_eq!(using, expected, "gnomon.{name} USING");
            }
            if let Some(check) = check {
                assert_eq!(check, expected, "gnomon.{name} WITH CHECK");
            }
        }
    }
}

/// The functions each deployment supplies to tell a policy who is calling
/// (ADR-0005), and whether each returns a set of Scope keys.
const POLICY_FUNCTIONS: &[(&str, bool)] = &[
    ("tenant_id", false),
    ("allowed_scopes", true),
    ("writable_scopes", true),
    ("user_id", false),
];

/// Every place a gnomon policy calls one of [`POLICY_FUNCTIONS`] other than
/// as a sub-select of its own, as `table.policy USING|CHECK: function`. A
/// call in a sub-select runs once for the statement, and a call outside one
/// runs for every row the policy checks (ADR-0005). A call inside a larger
/// sub-select counts as outside one. The Scope functions' sub-selects are
/// cast to `text[]`, the one form `any` reads as an array.
async fn policy_calls_outside_a_sub_select(
    client: &impl tokio_postgres::GenericClient,
) -> Vec<String> {
    let policies = client
        .query_typed(
            "select tablename::text, policyname::text, qual, with_check from pg_policies
             where schemaname = 'gnomon' order by 1, 2",
            &[],
        )
        .await
        .unwrap();
    assert!(policies.len() > 40, "too few policies: {}", policies.len());
    let mut found = vec![];
    for p in &policies {
        let (table, name): (String, String) = (p.get(0), p.get(1));
        for (clause, expr) in [
            ("USING", p.get::<_, Option<String>>(2)),
            ("CHECK", p.get(3)),
        ] {
            let Some(expr) = expr else { continue };
            for (function, array) in POLICY_FUNCTIONS {
                let call = format!("gnomon.{function}()");
                let sub_select = if *array {
                    format!("( SELECT {call} AS {function})::text[]")
                } else {
                    format!("( SELECT {call} AS {function})")
                };
                let calls = expr.matches(&call).count();
                let in_sub_selects = expr.matches(&sub_select).count();
                if calls != in_sub_selects {
                    found.push(format!("{table}.{name} {clause}: {function}"));
                }
            }
        }
    }
    found
}

/// Every policy calls the policy functions in sub-selects of their own
/// (ADR-0005), and the check names each policy that calls one otherwise.
#[tokio::test]
async fn every_policy_calls_the_policy_functions_in_a_sub_select() {
    let db = TestDb::migrated().await;
    let mut admin = db.admin().await;
    let tx = admin.transaction().await.unwrap();
    assert_eq!(
        policy_calls_outside_a_sub_select(&tx).await,
        Vec::<String>::new()
    );

    tx.batch_execute(
        "create policy probe_bare on gnomon.node for select to authenticated
           using (tenant_id = gnomon.tenant_id() and scope = any(gnomon.allowed_scopes()));
         create policy probe_one_bare on gnomon.node for insert to gnomon_writer
           with check (tenant_id = (select gnomon.tenant_id())
                       and scope = any ((select gnomon.allowed_scopes())::text[])
                       and scope = any (gnomon.writable_scopes()));
         create policy probe_correlated on gnomon.episode for select to authenticated
           using (exists (select from gnomon.node n
                          where n.tenant_id = episode.tenant_id
                            and n.scope = any (gnomon.allowed_scopes())));
         create policy probe_user on gnomon.episode for update to gnomon_writer
           using (true) with check (recorded_by = gnomon.user_id());
         create policy probe_good on gnomon.episode for delete to gnomon_writer
           using (tenant_id = (select gnomon.tenant_id())
                  and recorded_by = (select gnomon.user_id()));",
    )
    .await
    .unwrap();
    assert_eq!(
        policy_calls_outside_a_sub_select(&tx).await,
        vec![
            "episode.probe_correlated USING: allowed_scopes".to_owned(),
            "episode.probe_user CHECK: user_id".to_owned(),
            "node.probe_bare USING: tenant_id".to_owned(),
            "node.probe_bare USING: allowed_scopes".to_owned(),
            "node.probe_one_bare CHECK: writable_scopes".to_owned(),
        ]
    );
    tx.rollback().await.unwrap();
}

/// The SECURITY DEFINER functions `gnomon_definer` owns (ADR-0009): Kind
/// registration, the setting of a Kind's merge rule, and the four trigger
/// functions that write the search tables, one for each job.
const DEFINERS: &[&str] = &[
    "gnomon.apply_search_count_delta(",
    "gnomon.delete_unused_vector(",
    "gnomon.index_changed_search_texts(",
    "gnomon.record_search_count_delta(",
    "gnomon.register_kind(",
    "gnomon.set_merge_rule(",
];

/// The SECURITY DEFINER functions `gnomon_eraser` owns: the four Erasures
/// (ADR-0009, #83).
const ERASERS: &[&str] = &[
    "gnomon.erase_episode(",
    "gnomon.erase_node(",
    "gnomon.erase_edge(",
    "gnomon.erase_scope(",
    "gnomon.forget_gap_failure(",
    "gnomon.request_maintain_after_erasure(",
];

/// The tables of history that only Erasure deletes or rewrites. Neither
/// `gnomon_definer` nor a caller role holds a write privilege on any of them
/// (ADR-0009).
const HISTORY_TABLES: &[&str] = &[
    "gnomon.episode",
    "gnomon.episode_retraction",
    "gnomon.version",
    "gnomon.citation",
    "gnomon.contribution",
    "gnomon.statement",
    "gnomon.bound_statement",
];

/// The functions a caller writes through, each a definer owned by
/// `gnomon_writer` (#81).
const WRITERS: &[&str] = &[
    "gnomon.record_episode(uuid,text,text,timestamp with time zone,integer)",
    "gnomon.record_episode_with_id(uuid,text,uuid,text,timestamp with time zone,integer)",
    "gnomon.create_node(uuid,text,text)",
    "gnomon.create_edge(uuid,text,text,uuid,uuid)",
    "gnomon.write_node(uuid,uuid,uuid,timestamp with time zone,text,timestamp with time zone,text,jsonb,jsonb)",
    "gnomon.write_edge(uuid,uuid,uuid,timestamp with time zone,text,timestamp with time zone,text,jsonb,jsonb)",
    "gnomon.correct_node(uuid,uuid,uuid,timestamp with time zone,text,timestamp with time zone,text,jsonb,jsonb)",
    "gnomon.correct_edge(uuid,uuid,uuid,timestamp with time zone,text,timestamp with time zone,text,jsonb,jsonb)",
    "gnomon.state_bound(uuid,uuid,uuid,uuid,text,timestamp with time zone,text)",
    "gnomon.state_edge_bound(uuid,uuid,uuid,uuid,text,timestamp with time zone,text)",
    "gnomon.end_validity(uuid,uuid,boolean,uuid,timestamp with time zone,text)",
    "gnomon.retract_version(uuid,uuid,boolean,uuid,uuid)",
    "gnomon.retract_episode(uuid,uuid)",
    "gnomon.stage_pending(uuid,uuid,text)",
    "gnomon.claim_stage(uuid,uuid,interval)",
    "gnomon.schedule_maintain(uuid,interval)",
    "gnomon.claim_maintain(uuid,interval)",
    "gnomon.finish_maintain(uuid,text,integer,text,interval,interval)",
    "gnomon.count_due(uuid)",
    "gnomon.finish_stage(uuid,uuid,text,integer,gnomon.stage_status,text,integer,interval)",
    "gnomon.add_stage_usage(uuid,uuid,text,text,integer,bigint,bigint,numeric)",
    "gnomon.write_summary(uuid,text,uuid,text,timestamp with time zone,uuid[],text[],text[])",
    "gnomon.write_community(uuid,text,uuid[],uuid,uuid[],text,timestamp with time zone,uuid[],text[],text[])",
    "gnomon.end_community(uuid,text,uuid)",
    "gnomon.store_embedding(uuid,text,text,real[])",
    "gnomon.store_sentence(uuid,uuid,text)",
    "gnomon.record_gap_failure(uuid,text,text,uuid,text,text)",
    "gnomon.reset_gap_failures(uuid,text,text,uuid,text)",
];

/// The read functions and the helpers they call as the caller, which the
/// caller roles execute besides [`WRITERS`] (#81). Kind registration, the
/// merge-rule setter and Erasure are the deployment's to grant.
const CALLER_READS: &[&str] = &[
    "gnomon.allowed_scopes()",
    "gnomon.call_tenant(uuid)",
    // The write check a call that spends model calls runs first, and the
    // functions it calls as the caller (#49).
    "gnomon.check_write_scope(uuid,text)",
    "gnomon.refuse_read_only_scope(text)",
    "gnomon.require_visible_scope(text,text)",
    "gnomon.require_writable_scope(text,text)",
    "gnomon.writable_scopes()",
    "gnomon.default_tenant()",
    "gnomon.embedding_dimension()",
    "gnomon.embedding_vector(real[])",
    "gnomon.is_symmetric_kind(text)",
    "gnomon.kind_lineage(uuid,text)",
    "gnomon.kind_merge_rule(uuid,text)",
    "gnomon.kind_search(uuid,text)",
    "gnomon.list_citations(uuid,uuid)",
    "gnomon.list_gaps(uuid,text,text,uuid,text,integer)",
    "gnomon.list_episode_gaps(uuid,text,uuid,integer)",
    "gnomon.read_gap_failures(uuid,text)",
    "gnomon.list_node_episodes(uuid,uuid)",
    "gnomon.list_statements(uuid,uuid)",
    "gnomon.neighbourhood_edges(uuid,uuid[],timestamp with time zone,timestamp with time zone)",
    "gnomon.period_end(timestamp with time zone,gnomon.time_precision)",
    "gnomon.read_communities(uuid,uuid,timestamp with time zone,timestamp with time zone)",
    "gnomon.read_scope_communities(uuid,text)",
    "gnomon.read_scope_edges(uuid,text,timestamp with time zone,timestamp with time zone)",
    "gnomon.read_scope_summaries(uuid,text,timestamp with time zone,timestamp with time zone)",
    "gnomon.read_community(uuid,uuid,timestamp with time zone,timestamp with time zone)",
    "gnomon.read_edge(uuid,uuid,timestamp with time zone,timestamp with time zone)",
    "gnomon.read_edge_version(uuid,uuid)",
    "gnomon.read_episode(uuid,uuid)",
    "gnomon.read_kind(uuid,text)",
    "gnomon.read_node(uuid,uuid,timestamp with time zone,timestamp with time zone)",
    "gnomon.read_nodes(uuid,uuid[],timestamp with time zone,timestamp with time zone)",
    "gnomon.read_stage_records(uuid,uuid)",
    "gnomon.read_stage_usage(uuid,uuid)",
    "gnomon.read_summaries(uuid,uuid,timestamp with time zone,timestamp with time zone)",
    "gnomon.reserved_kinds()",
    "gnomon.resolve(uuid,text,real[],timestamp with time zone,integer)",
    "gnomon.resolve_full_text(uuid,text,timestamp with time zone,integer)",
    "gnomon.resolve_vector(uuid,real[],timestamp with time zone,integer)",
    "gnomon.root_kinds()",
    "gnomon.root_properties()",
    "gnomon.search(uuid,text,real[],timestamp with time zone,timestamp with time zone,uuid[],integer,double precision,double precision,double precision,double precision,double precision,integer)",
    "gnomon.search_connectedness(uuid,uuid[],uuid[],uuid[],timestamp with time zone,timestamp with time zone)",
    "gnomon.search_full_text(uuid,text,timestamp with time zone,timestamp with time zone,integer)",
    "gnomon.search_mentions(uuid,uuid[],text[],uuid[],text[],timestamp with time zone,timestamp with time zone)",
    "gnomon.search_neighbourhood(uuid,uuid[],integer,timestamp with time zone,timestamp with time zone,integer)",
    "gnomon.search_vector(uuid,real[],timestamp with time zone,timestamp with time zone,integer)",
    "gnomon.search_texts(uuid,text,uuid[])",
    "gnomon.sees_node(uuid,uuid)",
    "gnomon.tenant_id()",
    "gnomon.traverse(uuid,uuid,timestamp with time zone,timestamp with time zone,text,text[])",
    "gnomon.uncertain_at(timestamp with time zone,timestamp with time zone,gnomon.time_precision)",
];

/// The writes no caller role may make on any gnomon table, or any column.
const WRITE_PRIVILEGES: &[&str] = &["INSERT", "UPDATE", "DELETE", "TRUNCATE"];

/// The table and column write privileges, and the functions, `role` holds
/// in `client`'s database, directly or through a role it belongs to.
async fn caller_rights(client: &Client, role: &str) -> (Vec<String>, Vec<String>) {
    let writes: Vec<String> = client
        .query_typed(
            "select format('%s %s', c.oid::regclass, p)
             from pg_class c, unnest($2::text[]) p
             where c.relnamespace = 'gnomon'::regnamespace and c.relkind in ('r', 'p')
               and (has_table_privilege($1, c.oid, p)
                    or (p in ('INSERT', 'UPDATE') and has_any_column_privilege($1, c.oid, p)))
             order by 1",
            &[(&role, Type::TEXT), (&WRITE_PRIVILEGES, Type::TEXT_ARRAY)],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    let mut functions: Vec<String> = client
        .query_typed(
            "select replace(p.oid::regprocedure::text, ', ', ',')
             from pg_proc p
             where p.pronamespace = 'gnomon'::regnamespace
               and has_function_privilege($1, p.oid, 'EXECUTE')",
            &[(&role, Type::TEXT)],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    functions.sort();
    (writes, functions)
}

#[tokio::test]
async fn no_caller_role_holds_a_write_privilege_and_each_executes_only_the_store_functions() {
    let mut expected: Vec<String> = WRITERS
        .iter()
        .chain(CALLER_READS)
        .map(|f| f.to_string())
        .collect();
    expected.sort();
    // Once as the files leave it, and once after the role that applies them
    // granted callers everything on every object it creates.
    let plain = TestDb::migrated().await;
    let granting = TestDb::empty_with_login().await;
    let operator = granting.operator().await;
    for objects in ["tables", "sequences", "functions", "schemas"] {
        operator
            .batch_execute(&format!(
                "alter default privileges grant all on {objects} to authenticated, gnomon_worker"
            ))
            .await
            .unwrap();
    }
    for (file, sql) in support::migration_files(support::DEFAULT_DIMENSION) {
        operator
            .batch_execute(&sql)
            .await
            .unwrap_or_else(|e| panic!("apply {file}: {e:?}"));
    }
    for db in [&plain, &granting] {
        let admin = db.admin().await;
        // The search index trigger's owner writes the search tables and the
        // Ontology, and no table of history. Only the eraser is let past the
        // triggers that check a write, so this is a privilege, not a
        // convention (ADR-0009, #83).
        let (writes, _) = caller_rights(&admin, "gnomon_definer").await;
        let history: Vec<_> = writes
            .iter()
            .filter(|w| {
                HISTORY_TABLES
                    .iter()
                    .any(|t| w.split(' ').next() == Some(t))
            })
            .collect();
        assert!(history.is_empty(), "gnomon_definer may write {history:#?}");
        for role in [USER, WORKER, support::LOGIN_ROLE] {
            let (writes, functions) = caller_rights(&admin, role).await;
            assert!(writes.is_empty(), "{role} may write: {writes:#?}");
            if role == support::LOGIN_ROLE {
                // NOINHERIT: it reaches the caller roles' rights only by
                // switching to one.
                assert!(functions.is_empty(), "{role} executes {functions:#?}");
                continue;
            }
            let extra: Vec<_> = functions.iter().filter(|f| !expected.contains(f)).collect();
            let missing: Vec<_> = expected.iter().filter(|f| !functions.contains(f)).collect();
            assert!(
                extra.is_empty() && missing.is_empty(),
                "{role} executes functions beyond the Store's: {extra:#?}\n\
                 and lacks: {missing:#?}"
            );
        }
    }
}

#[tokio::test]
async fn every_gnomon_function_runs_as_the_invoker_with_a_search_path_ending_in_pg_temp_but_the_definers_and_writers()
 {
    let w = world().await;
    let client = w.db.login().await;
    let functions = client
        .query_typed(
            "select p.oid::regprocedure::text, p.prosecdef, coalesce(p.proconfig, '{}'),
                    p.proowner::regrole::text
             from pg_proc p join pg_namespace n on n.oid = p.pronamespace
             where n.nspname = 'gnomon'",
            &[],
        )
        .await
        .unwrap();
    let names: Vec<String> = functions.iter().map(|f| f.get(0)).collect();
    for expected in [
        "gnomon.record_episode(",
        "gnomon.read_episode(",
        "gnomon.tenant_id()",
        "gnomon.allowed_scopes()",
        "gnomon.register_kind(",
        "gnomon.read_kind(",
        "gnomon.create_node(",
        "gnomon.write_node(",
        "gnomon.state_bound(",
        "gnomon.set_merge_rule(",
        "gnomon.kind_merge_rule(",
        "gnomon.read_node(",
        "gnomon.read_nodes(",
        "gnomon.create_edge(",
        "gnomon.write_edge(",
        "gnomon.state_edge_bound(",
        "gnomon.read_edge(",
        "gnomon.traverse(",
        "gnomon.list_citations(",
        "gnomon.list_node_episodes(",
        "gnomon.default_tenant()",
        "gnomon.call_tenant(",
        "gnomon.switch_to_multi_tenant()",
        "gnomon.erase_episode(",
        "gnomon.erase_node(",
        "gnomon.erase_edge(",
        "gnomon.erase_scope(",
        "gnomon.store_sentence(",
        "gnomon.list_gaps(",
    ] {
        assert!(
            names.iter().any(|n| n.starts_with(expected)),
            "{expected} is missing from {names:?}"
        );
    }
    for f in &functions {
        let (name, definer, config, owner): (String, bool, Vec<String>, String) =
            (f.get(0), f.get(1), f.get(2), f.get(3));
        let compact = name.replace(", ", ",");
        let owned_by = if DEFINERS.iter().any(|d| name.starts_with(d)) {
            Some("gnomon_definer")
        } else if ERASERS.iter().any(|d| name.starts_with(d)) {
            Some("gnomon_eraser")
        } else if WRITERS.contains(&compact.as_str()) {
            Some("gnomon_writer")
        } else {
            None
        };
        assert_eq!(
            definer,
            owned_by.is_some(),
            "{name}: SECURITY DEFINER is {definer}"
        );
        if let Some(role) = owned_by {
            assert_eq!(owner, role, "{name} is owned by {owner}");
        }
        // With an empty path, Postgres still searches the temporary schema
        // first for tables and types, so every path lists it, last.
        let path = config
            .iter()
            .find_map(|c| c.strip_prefix("search_path="))
            .unwrap_or_else(|| panic!("{name} does not pin search_path: {config:?}"));
        let schemas: Vec<&str> = path
            .split(',')
            .map(|p| p.trim().trim_matches('"'))
            .collect();
        assert_eq!(
            schemas.first(),
            Some(&"pg_catalog"),
            "{name}: search_path {path:?} does not start with pg_catalog"
        );
        assert_eq!(
            schemas.last(),
            Some(&"pg_temp"),
            "{name}: search_path {path:?} does not end with pg_temp"
        );
    }
}

#[tokio::test]
async fn the_search_functions_and_resolutions_full_text_half_run_with_jit_off() {
    // At 200,000 visible rows the plan cost of the full-text branch made JIT
    // inline and optimise it: 218 ms against 3.6 ms with JIT off, and 444 ms
    // against 1.7 ms for Resolution's full-text half (#122). A direct call of
    // the vector branch took 300 ms at 50,000 visible rows against 43 ms with
    // JIT off, because its scan settings made JIT compile small lookups
    // (#86). Each function sets JIT off for its own statements, whatever the
    // caller's session sets.
    let w = world().await;
    let client = w.db.login().await;
    let names = [
        "search",
        "search_full_text",
        "search_vector",
        "resolve_full_text",
    ];
    let functions = client
        .query_typed(
            "select p.proname::text, p.oid::regprocedure::text, coalesce(p.proconfig, '{}')
             from pg_proc p join pg_namespace n on n.oid = p.pronamespace
             where n.nspname = 'gnomon' and p.proname = any($1)
             order by 1",
            &[(&&names[..], Type::TEXT_ARRAY)],
        )
        .await
        .unwrap();
    let found: Vec<String> = functions.iter().map(|f| f.get(0)).collect();
    let mut expected: Vec<String> = names.iter().map(|n| n.to_string()).collect();
    expected.sort();
    assert_eq!(found, expected, "one function of each name");
    for f in &functions {
        let (name, config): (String, Vec<String>) = (f.get(1), f.get(2));
        assert!(
            config.iter().any(|c| c == "jit=off"),
            "{name} does not set jit = off: {config:?}"
        );
    }
}

#[tokio::test]
async fn the_definer_roles_cannot_log_in_or_bypass_rls_and_no_role_belongs_to_one_or_one_to_a_role()
{
    let w = world().await;
    let client = w.db.login().await;
    // A migrating role acts as each definer role for one step, under the
    // server's lock when a test applies the files (tests/install.rs).
    let _lock = support::Server::get().await.lock();
    // `gnomon_writer` owns every function a caller writes through,
    // `gnomon_definer` Kind registration, the merge-rule setter and the
    // search index trigger, and `gnomon_eraser` Erasure (ADR-0009, #81,
    // #83).
    for role in ["gnomon_definer", "gnomon_writer", "gnomon_eraser"] {
        let row = client
            .query_typed(
                "select rolcanlogin, rolinherit, rolsuper or rolbypassrls,
                        exists (select from pg_auth_members m where m.member = r.oid),
                        array(select m.member::regrole::text from pg_auth_members m
                              where m.roleid = r.oid and (m.set_option or m.inherit_option)),
                        array(select m.member::regrole::text from pg_auth_members m
                              where m.roleid = r.oid),
                        array(select c.oid::regclass::text from pg_class c where c.relowner = r.oid)
                 from pg_roles r where rolname = $1",
                &[(&role, Type::TEXT)],
            )
            .await
            .unwrap();
        assert_eq!(row.len(), 1, "the role {role} exists");
        let (login, inherit, bypass, member): (bool, bool, bool, bool) =
            (row[0].get(0), row[0].get(1), row[0].get(2), row[0].get(3));
        assert!(!login, "{role} can log in");
        assert!(!inherit, "{role} inherits");
        assert!(!bypass, "{role} can bypass RLS");
        assert!(!member, "{role} is a member of another role");
        // The migration role may act as the role only while it hands it the
        // functions. A CREATEROLE role keeps ADMIN on a role it created, which
        // lets it grant the role but not act as it.
        let members: Vec<String> = row[0].get(4);
        assert!(members.is_empty(), "{members:?} can act as {role}");
        let all_members: Vec<String> = row[0].get(5);
        for caller in [USER, WORKER, support::LOGIN_ROLE] {
            assert!(
                !all_members.iter().any(|m| m == caller),
                "{caller} is a member of {role}"
            );
        }
        // Row-level security applies to a role that owns no table.
        let owned: Vec<String> = row[0].get(6);
        assert!(owned.is_empty(), "{role} owns {owned:?}");
    }
}

#[tokio::test]
async fn the_migrations_grant_kind_registration_to_no_role_but_its_owner() {
    let w = world().await;
    let client = w.db.admin().await;
    let grantees: Vec<String> = client
        .query_typed(
            &format!(
                "select coalesce(nullif(a.grantee, 0)::regrole::text, 'public')
                 from pg_proc p, aclexplode(p.proacl) a
                 where p.oid = '{}'::regprocedure and a.grantee <> p.proowner",
                support::REGISTER_KIND
            ),
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert!(
        grantees.is_empty(),
        "Kind registration is granted to {grantees:?}"
    );
}

#[tokio::test]
async fn the_caller_roles_cannot_bypass_rls() {
    let w = world().await;
    let client = w.db.login().await;
    let rows = client
        .query_typed(
            "select rolname::text, rolsuper or rolbypassrls from pg_roles where rolname = any($1)",
            &[(&vec![USER, WORKER], Type::TEXT_ARRAY)],
        )
        .await
        .unwrap();
    assert_eq!(rows.len(), 2);
    for r in rows {
        let (name, bypass): (String, bool) = (r.get(0), r.get(1));
        assert!(!bypass, "{name} can bypass RLS");
    }
}

// Kind registration, a definer function (ADR-0009). The migrations grant it
// to no one, so the deployment decides who may register Kinds.

const REGISTER_PERSON: &str = "select gnomon.register_kind($1, 'person', 'node', null, '{\"properties\": {\"role\": {\"type\": \"string\"}}}', '{}', null, null)";

/// The Kinds of `tenant`, counted past RLS.
async fn kind_rows(db: &TestDb, tenant: Uuid) -> i64 {
    db.admin()
        .await
        .query_typed(
            "select (select count(*) from gnomon.kind where tenant_id = $1)
                  + (select count(*) from gnomon.kind_rule where tenant_id = $1)",
            &[(&tenant, Type::UUID)],
        )
        .await
        .unwrap()[0]
        .get(0)
}

#[tokio::test]
async fn a_caller_role_without_the_grant_cannot_register_a_kind() {
    let w = world().await;
    for role in [USER, WORKER] {
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
        let call = tx
            .query_typed(REGISTER_PERSON, &[(&w.t1, Type::UUID)])
            .await;
        assert_refused(
            call,
            &format!("{role} registering a Kind without the grant"),
        );
    }
    let client = w.db.login().await;
    assert_refused(
        client
            .query_typed(REGISTER_PERSON, &[(&w.t1, Type::UUID)])
            .await,
        "the login role registering a Kind",
    );
    assert_eq!(
        kind_rows(&w.db, w.t1).await,
        0,
        "a refused call wrote a Kind"
    );
}

#[tokio::test]
async fn a_caller_with_the_grant_cannot_register_a_kind_in_another_tenant_or_with_no_tenant() {
    let w = world().await;
    w.db.grant_kind_registration(USER).await;
    let no_tenant = json!({ "app_metadata": { "scopes": ["support"] } }).to_string();
    let attempts = [
        (claims(w.t1, &["support"]), Some(w.t2), "another Tenant"),
        (claims(w.t1, &["support"]), None, "a null Tenant"),
        (no_tenant, Some(w.t2), "claims with no Tenant"),
        (String::new(), Some(w.t2), "no claims"),
    ];
    for (c, tenant, what) in attempts {
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, USER, &c).await;
        let call = tx
            .query_typed(REGISTER_PERSON, &[(&tenant, Type::UUID)])
            .await;
        assert_refused(call, &format!("registering a Kind into {what}"));
    }
    assert_eq!(kind_rows(&w.db, w.t2).await, 0);

    // A child of a Kind the other Tenant has is refused the same way, by the
    // Tenant check before the parent is looked up, never as a parent the
    // caller cannot see.
    {
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, USER, &claims(w.t2, &["support"])).await;
        tx.query_typed(REGISTER_PERSON, &[(&w.t2, Type::UUID)])
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    let mut client = w.db.login().await;
    let tx = as_caller(&mut client, USER, &claims(w.t1, &["support"])).await;
    assert_refused(
        tx.query_typed(
            "select gnomon.register_kind($1, 'employee', 'node', 'person', '{}', '{}', null, null)",
            &[(&w.t2, Type::UUID)],
        )
        .await,
        "registering a child of another Tenant's Kind into that Tenant",
    );
    drop(tx);
    assert_eq!(
        kind_rows(&w.db, w.t2).await,
        2,
        "only its own Kind and rule"
    );

    // The grant does let the caller register in its own Tenant.
    let mut client = w.db.login().await;
    let tx = as_caller(&mut client, USER, &claims(w.t1, &["support"])).await;
    tx.query_typed(REGISTER_PERSON, &[(&w.t1, Type::UUID)])
        .await
        .expect("registering in its own Tenant");
    tx.commit().await.unwrap();
    assert_eq!(kind_rows(&w.db, w.t1).await, 2, "one Kind and its one rule");
}

#[tokio::test]
async fn a_caller_cannot_read_another_tenants_kinds() {
    let w = world().await;
    w.db.grant_kind_registration(USER).await;
    {
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, USER, &claims(w.t2, &["support"])).await;
        tx.query_typed(REGISTER_PERSON, &[(&w.t2, Type::UUID)])
            .await
            .unwrap();
        tx.commit().await.unwrap();
    }
    for role in [USER, WORKER] {
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
        for sql in [
            "select count(*) from gnomon.kind",
            "select count(*) from gnomon.kind_rule",
        ] {
            let n: i64 = tx.query_typed(sql, &[]).await.unwrap()[0].get(0);
            assert_eq!(n, 0, "{role}: {sql}");
        }
        let read = tx
            .query_typed(
                "select name from gnomon.read_kind($1, 'person')",
                &[(&w.t2, Type::UUID)],
            )
            .await
            .unwrap();
        assert!(
            read.is_empty(),
            "{role} read Tenant two's Kind through read_kind"
        );
        // Not even the root and reserved Kinds every Ontology has.
        for kind in ["node", "edge", "same_as", "different_from"] {
            let read = tx
                .query_typed(
                    "select name from gnomon.read_kind($1, $2)",
                    &[(&w.t2, Type::UUID), (&kind, Type::TEXT)],
                )
                .await
                .unwrap();
            assert!(
                read.is_empty(),
                "{role} read Tenant two's {kind} through read_kind"
            );
        }
    }
}

#[tokio::test]
async fn a_caller_cannot_redirect_kind_registration_through_its_search_path() {
    let w = world().await;
    w.db.grant_kind_registration(USER).await;
    let mut client = w.db.login().await;
    let tx = as_caller(&mut client, USER, &claims(w.t1, &["support"])).await;
    // Shadow the Kind tables and the root Kinds in the caller's temporary
    // schema, and put that schema first.
    tx.batch_execute(
        "create temporary table kind (like gnomon.kind);
         create temporary table kind_rule (tenant_id uuid, kind text, property text, rule text);
         create function pg_temp.root_kinds() returns table (name text, kind_of text, search text[],
           source_kinds text[], target_kinds text[])
           language sql as $$ values ('person', 'node', '{}'::text[], null::text[], null::text[]) $$;
         set local search_path = pg_temp, public;",
    )
    .await
    .unwrap();
    tx.query_typed(REGISTER_PERSON, &[(&w.t1, Type::UUID)])
        .await
        .expect("registration ignores the caller's search path");
    let shadow: i64 = tx
        .query_typed("select count(*) from pg_temp.kind", &[])
        .await
        .unwrap()[0]
        .get(0);
    assert_eq!(shadow, 0, "registration wrote the caller's shadow table");
    let real = tx
        .query_typed(
            "select name from gnomon.read_kind($1, 'person')",
            &[(&w.t1, Type::UUID)],
        )
        .await
        .unwrap();
    assert_eq!(
        real.len(),
        1,
        "registration wrote somewhere other than gnomon.kind"
    );
}

/// The roles the type-shadowing test's domain check ran as, in order.
async fn recorded_roles(tx: &Transaction<'_>) -> String {
    let r: Option<String> = tx
        .query_typed(
            "select pg_catalog.current_setting('gnomon_test.roles', true)",
            &[],
        )
        .await
        .unwrap()[0]
        .get(0);
    r.unwrap_or_default()
}

/// Built-in types a function body names without a schema. The temporary
/// schema holds a domain of each name in the type-shadowing test.
const SHADOWED_TYPES: &[&str] = &[
    "text",
    "jsonb",
    "uuid",
    "timestamptz",
    "int4",
    "int8",
    "bool",
    "float8",
    "varbit",
    "tsvector",
    "xid8",
    "name",
    "regclass",
    "oid",
];

#[tokio::test]
async fn temporary_types_named_like_built_in_types_run_nothing_of_the_callers_as_a_definer_role() {
    // With `search_path = ''`, Postgres still searches the temporary schema
    // first for tables and types. A caller creates a domain named like each
    // built-in type, whose check records the role it runs as, then calls
    // every group of definer functions: Kind registration, the merge-rule
    // setter, a write that fires the search index trigger, an Erasure, which
    // runs as `gnomon_eraser` (#83), and the write functions, which run as
    // `gnomon_writer` (#81). A function that resolved one of those names to
    // the caller's domain would run the caller's check as one of those roles.
    let w = world().await;
    w.db.grant_kind_registration(USER).await;
    w.db.grant_erasure(USER).await;
    let mut client = w.db.login().await;
    let tx = as_caller(&mut client, USER, &claims(w.t1, &["support", "billing"])).await;
    let mut setup = String::from(
        "create function pg_temp.record_role() returns pg_catalog.bool
           language plpgsql set search_path = pg_catalog
           as $$ begin
             perform set_config('gnomon_test.roles',
               coalesce(current_setting('gnomon_test.roles', true), '') || ' ' || current_user,
               false);
             return true;
           end $$;",
    );
    for t in SHADOWED_TYPES {
        setup.push_str(&format!(
            "create domain pg_temp.{t} as pg_catalog.{t} check (pg_temp.record_role());"
        ));
    }
    tx.batch_execute(&setup).await.unwrap();
    // The caller's own statements resolve the names to its domains, so the
    // check runs, as the caller.
    tx.batch_execute("select 'armed'::text").await.unwrap();
    assert!(
        recorded_roles(&tx).await.contains(USER),
        "the domains did not shadow the built-in types: {:?}",
        recorded_roles(&tx).await
    );

    tx.query_typed(REGISTER_PERSON, &[(&w.t1, Type::UUID)])
        .await
        .expect("Kind registration");
    tx.query_typed(
        "select gnomon.set_merge_rule($1, 'person', 'ranked')",
        &[(&w.t1, Type::UUID)],
    )
    .await
    .expect("the merge-rule setter");
    let node: Uuid = tx
        .query_typed(
            "select gnomon.create_node($1, 'support', 'person')",
            &[(&w.t1, Type::UUID)],
        )
        .await
        .unwrap()[0]
        .get(0);
    write_node(
        &tx,
        w.t1,
        node,
        Some(w.t1_support),
        json!({ "name": "Ada Lovelace", "role": "engineer" }),
    )
    .await
    .expect("a write that fires the search index trigger");
    let indexed: i64 = tx
        .query_typed(
            "select count(*) from gnomon.search_token where tenant_id = $1",
            &[(&w.t1, Type::UUID)],
        )
        .await
        .unwrap()[0]
        .get(0);
    assert!(indexed > 0, "the write wrote no token rows");
    tx.query_typed(
        "select gnomon.record_episode($1, 'support', 'another Episode', now(), 1)",
        &[(&w.t1, Type::UUID)],
    )
    .await
    .expect("recording an Episode");
    tx.query_typed(
        "select gnomon.write_summary($1, 'support', $2, 'Ada, an engineer.', now(), $3,
           null, null)",
        &[
            (&w.t1, Type::UUID),
            (&node, Type::UUID),
            (&vec![w.t1_support], Type::UUID_ARRAY),
        ],
    )
    .await
    .expect("a Summary");
    tx.query_typed(
        ERASE_EPISODE,
        &[(&w.t1, Type::UUID), (&w.t1_billing, Type::UUID)],
    )
    .await
    .expect("an Erasure");

    let ran_as = recorded_roles(&tx).await;
    for definer in ["gnomon_definer", "gnomon_writer", "gnomon_eraser"] {
        let times = ran_as.split_whitespace().filter(|r| *r == definer).count();
        assert_eq!(
            times, 0,
            "the caller's domain check ran {times} times as {definer}"
        );
    }
}

#[tokio::test]
async fn a_caller_calling_register_kind_directly_cannot_give_a_node_kind_endpoints() {
    let w = world().await;
    w.db.grant_kind_registration(USER).await;
    let mut client = w.db.login().await;
    let tx = as_caller(&mut client, USER, &claims(w.t1, &["support"])).await;
    let err = tx
        .query_typed(
            "select gnomon.register_kind($1, 'person', 'node', null, '{}', '{}', array['node'], null)",
            &[(&w.t1, Type::UUID)],
        )
        .await
        .expect_err("a Node Kind with endpoints was registered");
    assert_eq!(err.code().map(|c| c.code()), Some(gnomon::INVALID_KIND));
    assert!(
        err.as_db_error()
            .unwrap()
            .message()
            .contains("only an Edge Kind names the Node Kinds"),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_caller_calling_register_kind_directly_cannot_name_a_kind_of_neither_node_nor_edge() {
    // The Store's `KindOf` names only these two, so only a direct call can
    // name another.
    let w = world().await;
    w.db.grant_kind_registration(USER).await;
    let mut client = w.db.login().await;
    let tx = as_caller(&mut client, USER, &claims(w.t1, &["support"])).await;
    let err = tx
        .query_typed(
            "select gnomon.register_kind($1, 'person', 'vertex', null, '{}', '{}', null, null)",
            &[(&w.t1, Type::UUID)],
        )
        .await
        .expect_err("a Kind of vertex was registered");
    assert_eq!(err.code().map(|c| c.code()), Some(gnomon::INVALID_KIND));
    assert_eq!(
        err.as_db_error().unwrap().message(),
        "a Kind is of node or of edge, not 'vertex'"
    );
}

// Nodes, Contributions, Versions and Citations (ADR-0007, ADR-0008,
// ADR-0009). Callers write them as the invoker, so the grants, the guard
// triggers and RLS are the barrier.

/// Two Tenants with Episodes as in `world`, and in each Tenant's `support`
/// Scope a Node written twice: once to open a Version and once to close it
/// and open another. All of it is committed.
struct Nodes {
    w: World,
    n1: Uuid,
    /// Tenant one's closed Version and its open one.
    closed: Uuid,
    open: Uuid,
    n2: Uuid,
    n2_open: Uuid,
}

async fn nodes() -> Nodes {
    let w = world().await;
    let store = Store::connect(&w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let mut made = Vec::new();
    for (t, ep) in [(w.t1, w.t1_support), (w.t2, w.t2_support)] {
        let caller = store.as_worker(TenantId(t), Scope::new("support"), None);
        let patch = |n: &str| {
            gnomon::Patch::new(
                EpisodeId(ep),
                gnomon::ValidTime::UNKNOWN,
                match json!({ "name": n }) {
                    serde_json::Value::Object(m) => m,
                    _ => unreachable!(),
                },
            )
        };
        let (node, first) = caller
            .create_node(
                &gnomon::NewNode {
                    tenant: Some(TenantId(t)),
                    scope: Scope::new("support"),
                    kind: gnomon::ROOT_NODE_KIND.into(),
                },
                &patch("first"),
            )
            .await
            .unwrap();
        let second = caller
            .write_node(TenantId(t), node, &patch("second"))
            .await
            .unwrap();
        made.push((node.0, first.opened[0].0, second.opened[0].0));
    }
    Nodes {
        w,
        n1: made[0].0,
        closed: made[0].1,
        open: made[0].2,
        n2: made[1].0,
        n2_open: made[1].2,
    }
}

const WRITE_NODE: &str =
    "select status from gnomon.write_node($1, $2, $3, null, null, null, null, $4, null)";

async fn write_node(
    tx: &Transaction<'_>,
    tenant: Uuid,
    node: Uuid,
    episode: Option<Uuid>,
    values: serde_json::Value,
) -> Result<Vec<tokio_postgres::Row>, tokio_postgres::Error> {
    tx.query_typed(
        WRITE_NODE,
        &[
            (&tenant, Type::UUID),
            (&node, Type::UUID),
            (&episode, Type::UUID),
            (&values, Type::JSONB),
        ],
    )
    .await
}

/// The Version rows of a Node and its Citations, counted past RLS.
async fn version_rows(db: &TestDb, node: Uuid) -> (i64, i64) {
    let row = db
        .admin()
        .await
        .query_typed(
            "select (select count(*) from gnomon.version where node_id = $1),
                    (select count(*) from gnomon.citation c join gnomon.version v on v.id = c.version_id
                     where v.node_id = $1)",
            &[(&node, Type::UUID)],
        )
        .await
        .unwrap();
    (row[0].get(0), row[0].get(1))
}

/// Opens a transaction as `gnomon_writer` with `claims`, as a write
/// function runs. No caller may do this: the superuser does it for the test.
async fn as_writer<'c>(client: &'c mut Client, claims: &str) -> Transaction<'c> {
    let tx = client.transaction().await.unwrap();
    tx.batch_execute("set local role gnomon_writer")
        .await
        .unwrap();
    tx.query_typed(
        "select set_config('request.jwt.claims', $1, true)",
        &[(&claims, Type::TEXT)],
    )
    .await
    .unwrap();
    tx
}

/// Every row of the tables a write may delete from or update, past RLS.
async fn history_rows(db: &TestDb) -> Vec<String> {
    let admin = db.admin().await;
    let mut rows = Vec::new();
    for table in [
        "version",
        "citation",
        "summary",
        "summary_citation",
        "community",
        "community_member",
        "community_citation",
    ] {
        rows.extend(
            admin
                .query_typed(
                    &format!("select t::text from gnomon.{table} t order by 1"),
                    &[],
                )
                .await
                .unwrap()
                .iter()
                .map(|r| format!("{table}: {}", r.get::<_, String>(0))),
        );
    }
    rows
}

/// The merge's compute step is granted to the roles the merge is granted to,
/// and to no other. It runs as the invoker, under the caller's row security,
/// so it grants no right of its own, and it is `stable`, so PostgreSQL
/// refuses any write it would make (ADR-0007, ADR-0009).
#[tokio::test]
async fn the_merge_candidates_are_granted_as_the_merge_is_and_run_as_the_invoker_writing_nothing() {
    let w = world().await;
    let admin = w.db.admin().await;
    let rows = admin
        .query_typed(
            "select p.proname::text, p.prosecdef, p.provolatile::text,
                    array(select coalesce(nullif(a.grantee, 0)::regrole::text, 'public')
                          from aclexplode(p.proacl) a
                          where a.grantee <> p.proowner and a.privilege_type = 'EXECUTE'
                          order by 1)
             from pg_proc p
             where p.pronamespace = 'gnomon'::regnamespace
               and p.proname in ('merge_versions', 'merge_candidates')
             order by 1",
            &[],
        )
        .await
        .unwrap();
    let found: Vec<(String, bool, String, Vec<String>)> = rows
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect();
    let grantees = vec!["gnomon_eraser".to_owned(), "gnomon_writer".to_owned()];
    assert_eq!(
        found,
        [
            (
                "merge_candidates".into(),
                false,
                "s".into(),
                grantees.clone()
            ),
            ("merge_versions".into(), false, "v".into(), grantees),
        ]
    );
}

/// The merge and an Erasure's replay take no rule, no function reads a
/// Kind's rule at a past Recorded time, and a Version records no rule: each
/// row records its own rule, and the merge reads only the rows (ADR-0055).
#[tokio::test]
async fn the_merge_and_the_replay_take_no_rule_read_no_rule_history_and_record_none_on_a_version() {
    let n = nodes().await;
    let admin = n.w.db.admin().await;
    let names = |sql: &'static str| {
        let admin = &admin;
        async move {
            admin
                .query_typed(sql, &[])
                .await
                .unwrap()
                .iter()
                .map(|r| r.get::<_, String>(0))
                .collect::<Vec<_>>()
        }
    };
    // No argument of the merge, its compute step, the write path's recompute
    // or the replay is named like a rule or has the rule's type.
    let takes_a_rule = names(
        "select p.proname || ' ' || coalesce(a.name, '') from pg_proc p
         cross join lateral unnest(p.proargtypes::oid[], p.proargnames) a(type, name)
         where p.pronamespace = 'gnomon'::regnamespace
           and p.proname in ('merge_versions', 'merge_candidates', 'recompute_versions',
                             'replay_versions')
           and (a.name ~ 'rule' or a.type = 'gnomon.merge_rule'::regtype)",
    )
    .await;
    assert_eq!(takes_a_rule, Vec::<String>::new());
    let history = names(
        "select p.proname::text from pg_proc p
         where p.pronamespace = 'gnomon'::regnamespace and p.proname ~ 'merge_rule_at'",
    )
    .await;
    assert_eq!(history, Vec::<String>::new());
    // Only the rows a call stores, and the Kind's setting, hold a rule: no
    // Version, and no copy of one, records it.
    let holds_a_rule = names(
        "select c.table_name::text from information_schema.columns c
         where c.table_schema = 'gnomon'
           and (c.column_name ~ 'merge_rule' or c.udt_name = 'merge_rule')
         order by 1",
    )
    .await;
    assert_eq!(
        holds_a_rule,
        ["bound_statement", "contribution", "kind_merge"]
    );
}

#[tokio::test]
async fn as_the_writer_role_inserting_a_row_no_write_function_makes_is_refused() {
    // The write functions check each row before they insert it, and the
    // tables' insert checks hold the writer role itself to the same rules.
    let e = edges().await;
    let (t1, n1, e1) = (e.n.w.t1, e.n.n1, e.e1);
    let ep = e.n.w.t1_support;
    let claims = claims(t1, &["support"]);
    let episode = "(select reference_time from gnomon.episode where id = $2), \
                   (select recorded_at from gnomon.episode where id = $2)";

    // A Citation of a closed Version, beside current ones in its Scope.
    let mut client = e.n.w.db.admin().await;
    let tx = as_writer(&mut client, &claims).await;
    let r = tx
        .execute_typed(
            &format!(
                "insert into gnomon.citation (tenant_id, scope, version_id, episode_id, property,
                   episode_reference_time, episode_recorded_at)
                 values ($1, 'support', $3, $2, 'role', {episode})"
            ),
            &[
                (&t1, Type::UUID),
                (&ep, Type::UUID),
                (&e.n.closed, Type::UUID),
            ],
        )
        .await;
    match r {
        Err(err) => {
            assert_eq!(
                err.code(),
                Some(&SqlState::INSUFFICIENT_PRIVILEGE),
                "{err:?}"
            );
            assert_eq!(
                err.as_db_error().unwrap().message(),
                "a Citation may be added only to a current Version"
            );
        }
        Ok(n) => panic!("a Citation of a closed Version was added: {n}"),
    }
    drop(tx);

    // A Sentence of a Node's Version, beside an Edge Version in its Scope.
    let tx = as_writer(&mut client, &claims).await;
    assert_invalid_write(
        tx.execute_typed(
            "insert into gnomon.sentence (tenant_id, scope, version_id, sentence)
             values ($1, 'support', $2, 'a sentence')",
            &[(&t1, Type::UUID), (&e.n.open, Type::UUID)],
        )
        .await,
        &format!(
            "a Sentence states what an Edge Version says; {} is not one",
            e.n.open
        ),
    );
    drop(tx);

    // A statement's Contribution, in the statement's own transaction, that
    // differs from it in one way.
    let statement = |kind: &'static str, version: Option<Uuid>, stated: &str| {
        format!(
            "insert into gnomon.statement (tenant_id, scope, {stated}, episode_id, kind, version_id,
               valid_from, valid_from_precision, valid_to, valid_to_precision,
               episode_reference_time, episode_recorded_at)
             values ($1, 'support', $3, $2, '{kind}', {}, '2024-01-01', 'day', '2024-02-01', 'day',
               {episode})
             returning id",
            version.map_or("null".to_owned(), |v| format!("'{v}'"))
        )
    };
    for (kind, version, stated, value, valid_to, what) in [
        (
            "correction",
            None,
            e1,
            "\"x\"",
            "2024-02-01",
            "of another Node or Edge",
        ),
        (
            "correction",
            None,
            n1,
            "\"x\"",
            "2024-03-01",
            "over another Valid time",
        ),
        (
            "end_of_validity",
            Some(e.n.open),
            n1,
            "\"x\"",
            "2024-02-01",
            "stating a value for an End of validity",
        ),
    ] {
        let tx = as_writer(&mut client, &claims).await;
        let id: i64 = tx
            .query_typed(
                &statement(
                    kind,
                    version,
                    if stated == n1 { "node_id" } else { "edge_id" },
                ),
                &[(&t1, Type::UUID), (&ep, Type::UUID), (&stated, Type::UUID)],
            )
            .await
            .unwrap()[0]
            .get(0);
        let r = tx
            .execute_typed(
                &format!(
                    "insert into gnomon.contribution (tenant_id, scope, node_id, episode_id,
                       property, value, valid_from, valid_from_precision, valid_to,
                       valid_to_precision, episode_reference_time, episode_recorded_at,
                       statement_id, merge_rule)
                     values ($1, 'support', $3, $2, 'name', '{value}', '2024-01-01', 'day',
                       '{valid_to}', 'day', {episode}, $4, 'recency')"
                ),
                &[
                    (&t1, Type::UUID),
                    (&ep, Type::UUID),
                    (&n1, Type::UUID),
                    (&id, Type::INT8),
                ],
            )
            .await;
        match r {
            Err(err) => assert_eq!(
                err.as_db_error().map(|d| d.message()),
                Some(
                    "a Contribution of a statement is of the statement's Node or Edge, Episode \
                     and Valid time, and an End of validity or a Retraction states only null"
                ),
                "{what}: {err:?}"
            ),
            Ok(n) => panic!("a statement's Contribution {what} was added: {n}"),
        }
    }

    // A bound statement that names another Edge than its Contribution's, or
    // gives an infinite bound.
    let contribution: i64 =
        e.n.w
            .db
            .admin()
            .await
            .query_typed(
                "select id from gnomon.contribution where node_id = $1 order by id limit 1",
                &[(&n1, Type::UUID)],
            )
            .await
            .unwrap()[0]
            .get(0);
    let bound = |versioned: &str, at: &str| {
        format!(
            "insert into gnomon.bound_statement (tenant_id, scope, {versioned}, episode_id,
               contribution_id, side, bound_at, bound_precision, episode_reference_time,
               episode_recorded_at, merge_rule)
             values ($1, 'support', $3, $2, $4, 'to', '{at}', 'day', {episode}, 'recency')"
        )
    };
    let tx = as_writer(&mut client, &claims).await;
    assert_invalid_write(
        tx.execute_typed(
            &bound("edge_id", "2030-01-01"),
            &[
                (&t1, Type::UUID),
                (&ep, Type::UUID),
                (&e1, Type::UUID),
                (&contribution, Type::INT8),
            ],
        )
        .await,
        "a statement names the Edge of the Contribution it is about",
    );
    drop(tx);
    let tx = as_writer(&mut client, &claims).await;
    let err = tx
        .execute_typed(
            &bound("node_id", "infinity"),
            &[
                (&t1, Type::UUID),
                (&ep, Type::UUID),
                (&n1, Type::UUID),
                (&contribution, Type::INT8),
            ],
        )
        .await
        .unwrap_err();
    // The insert check leaves an infinite bound to the table's constraints,
    // so the row fails before a kind is classed for it.
    assert_eq!(err.code(), Some(&SqlState::NOT_NULL_VIOLATION), "{err:?}");
    drop(tx);

    // A statement waits for the Node's lock, which another statement about
    // it holds until its transaction ends.
    let holder = as_writer(&mut client, &claims).await;
    let insert = statement("correction", None, "node_id");
    let params: &[(&(dyn tokio_postgres::types::ToSql + Sync), Type)] =
        &[(&t1, Type::UUID), (&ep, Type::UUID), (&n1, Type::UUID)];
    holder.query_typed(&insert, params).await.unwrap();
    let mut other = e.n.w.db.admin().await;
    let tx = as_writer(&mut other, &claims).await;
    tx.batch_execute("set local lock_timeout = '200ms'")
        .await
        .unwrap();
    let err = tx.query_typed(&insert, params).await.unwrap_err();
    assert_eq!(err.code(), Some(&SqlState::LOCK_NOT_AVAILABLE), "{err:?}");
    drop(tx);
    drop(holder);

    // The checks a write calls, called naming another Tenant than the
    // claims', find none of the caller's own Kinds, Nodes, Edges or
    // Contributions.
    let store = Store::connect(&e.n.w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    e.n.w.db.grant_kind_registration(WORKER).await;
    let worker = store.as_worker(TenantId(t1), Scope::new("support"), None);
    for (name, of) in [
        ("person", gnomon::KindOf::Node),
        (
            "employs",
            gnomon::KindOf::Edge {
                source: vec![],
                target: vec![],
            },
        ),
    ] {
        worker
            .register_kind(&gnomon::NewKind {
                tenant: Some(TenantId(t1)),
                name: name.into(),
                of,
                parent: None,
                properties: json!({ "type": "object", "properties": { "role": { "type": "string" } } }),
                search: vec![],
            })
            .await
            .unwrap();
    }
    let t2 = e.n.w.t2;
    let tx = as_writer(&mut client, &claims).await;
    for check in ["check_node_value", "check_edge_value"] {
        let kind = if check == "check_node_value" {
            "person"
        } else {
            "employs"
        };
        tx.batch_execute("savepoint a_check").await.unwrap();
        assert_invalid_write(
            tx.query_typed(
                &format!("select gnomon.{check}($1, '{kind}', 'role', '\"lead\"')"),
                &[(&t2, Type::UUID)],
            )
            .await,
            &format!("Kind \"{kind}\" has no property \"role\""),
        );
        tx.batch_execute("rollback to savepoint a_check")
            .await
            .unwrap();
    }
    let bounds = tx
        .query_typed(
            "select bound_at from gnomon.contribution_bound($1, $2, 'to') where bound_at is not null",
            &[(&t2, Type::UUID), (&contribution, Type::INT8)],
        )
        .await
        .unwrap();
    assert!(
        bounds.is_empty(),
        "a bound of the caller's own Contribution"
    );
}

#[tokio::test]
async fn as_the_writer_role_deleting_or_rewriting_committed_history_changes_nothing() {
    // The write functions run as `gnomon_writer` (#81). Its policies let it
    // delete only the rows its own transaction wrote, and change a
    // committed row only by closing it at the start of the current
    // transaction. Its grants let it update only the Recorded-time end.
    let n = nodes().await;
    let store = Store::connect(&n.w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let caller = store.as_worker(TenantId(n.w.t1), Scope::new("support"), None);
    let cites = vec![gnomon::DerivedCitation::of(EpisodeId(n.w.t1_support))];
    let gnomon::SummaryId(summary) = caller
        .write_summary(
            TenantId(n.w.t1),
            &gnomon::NewSummary {
                scope: Scope::new("support"),
                node: gnomon::NodeId(n.n1),
                content: "a Summary".into(),
                as_of_valid: "2024-06-01T00:00:00Z".parse().unwrap(),
                citations: cites.clone(),
            },
        )
        .await
        .unwrap();
    let gnomon::CommunityId(community) = caller
        .write_community(
            TenantId(n.w.t1),
            &gnomon::NewCommunity {
                scope: Scope::new("support"),
                replaces: vec![],
                inherits: None,
                members: vec![gnomon::NodeId(n.n1)],
                content: "a Community".into(),
                as_of_valid: "2024-06-01T00:00:00Z".parse().unwrap(),
                citations: cites,
            },
        )
        .await
        .unwrap();
    let before = history_rows(&n.w.db).await;
    let claims = claims(n.w.t1, &["support"]);

    // Statements that reach no row: deletes of committed rows, and updates
    // of a row that is already closed.
    let none = [
        ("delete from gnomon.version where node_id = $1", n.n1),
        ("delete from gnomon.citation where version_id = $1", n.open),
        (
            "delete from gnomon.citation where version_id = $1",
            n.closed,
        ),
        ("delete from gnomon.summary where id = $1", summary),
        (
            "delete from gnomon.summary_citation where summary_id = $1",
            summary,
        ),
        ("delete from gnomon.community where id = $1", community),
        (
            "delete from gnomon.community_member where community_id = $1",
            community,
        ),
        (
            "delete from gnomon.community_citation where community_id = $1",
            community,
        ),
        (
            "update gnomon.version set recorded_to = 'infinity' where id = $1",
            n.closed,
        ),
        (
            "update gnomon.version set recorded_to = transaction_timestamp() where id = $1",
            n.closed,
        ),
    ];
    // Statements the policy's check or the grants refuse.
    let refused = [
        (
            "update gnomon.version set recorded_to = now() - interval '1 second' where id = $1",
            n.open,
        ),
        (
            "update gnomon.version set recorded_to = now() + interval '1 day' where id = $1",
            n.open,
        ),
        (
            "update gnomon.version set props = '{\"name\": \"forged\"}' where id = $1",
            n.open,
        ),
        (
            "update gnomon.version set recorded_from = '2000-01-01' where id = $1",
            n.open,
        ),
        (
            "update gnomon.version set closed_in = null where id = $1",
            n.closed,
        ),
        (
            "update gnomon.summary set recorded_to = now() - interval '1 second' where id = $1",
            summary,
        ),
        (
            "update gnomon.summary set content = 'forged' where id = $1",
            summary,
        ),
        (
            "update gnomon.community set recorded_to = now() + interval '1 day' where id = $1",
            community,
        ),
        (
            "update gnomon.contribution set value = '\"forged\"' where node_id = $1",
            n.n1,
        ),
        ("delete from gnomon.contribution where node_id = $1", n.n1),
        (
            "update gnomon.citation set place = 'forged' where version_id = $1",
            n.open,
        ),
        ("delete from gnomon.node where id = $1", n.n1),
        ("delete from gnomon.episode where tenant_id = $1", n.w.t1),
        ("truncate gnomon.version cascade", n.n1),
    ];
    for (sql, target) in none {
        let mut client = n.w.db.admin().await;
        let tx = as_writer(&mut client, &claims).await;
        let params: &[(&(dyn tokio_postgres::types::ToSql + Sync), Type)] =
            &[(&target, Type::UUID)];
        let changed = tx.execute_typed(sql, params).await.unwrap();
        assert_eq!(changed, 0, "{sql} changed {changed} rows");
        tx.commit().await.unwrap();
    }
    for (sql, target) in refused {
        let mut client = n.w.db.admin().await;
        let tx = as_writer(&mut client, &claims).await;
        let r = if sql.starts_with("truncate") {
            tx.batch_execute(sql).await.map(|()| 0)
        } else {
            tx.execute_typed(sql, &[(&target, Type::UUID)]).await
        };
        match r {
            Err(e) => assert!(
                e.code() == Some(&SqlState::INSUFFICIENT_PRIVILEGE)
                    || e.code() == Some(&SqlState::CHECK_VIOLATION),
                "{sql}: {e:?}"
            ),
            Ok(changed) => panic!("{sql} was allowed and changed {changed} rows"),
        }
    }
    assert_eq!(history_rows(&n.w.db).await, before);

    // In its own transaction the writer closes the open Version, and deletes
    // the Version and Citations its own write made, as the write path does.
    let mut client = n.w.db.admin().await;
    let tx = as_writer(&mut client, &claims).await;
    let closed = tx
        .execute_typed(
            "update gnomon.version set recorded_to = transaction_timestamp() where id = $1",
            &[(&n.open, Type::UUID)],
        )
        .await
        .unwrap();
    assert_eq!(closed, 1);
    let closed_in: bool = tx
        .query_typed(
            "select closed_in = pg_current_xact_id() from gnomon.version where id = $1",
            &[(&n.open, Type::UUID)],
        )
        .await
        .unwrap()[0]
        .get(0);
    assert!(closed_in, "the closing transaction is recorded");
    let reopened = tx
        .execute_typed(
            "update gnomon.version set recorded_to = 'infinity' where id = $1",
            &[(&n.open, Type::UUID)],
        )
        .await
        .unwrap();
    assert_eq!(reopened, 1, "a Version this transaction closed reopens");
    write_node(
        &tx,
        n.w.t1,
        n.n1,
        Some(n.w.t1_support),
        json!({ "name": "third" }),
    )
    .await
    .unwrap();
    let fresh: Uuid = tx
        .query_typed(
            "select id from gnomon.version where node_id = $1 and recorded_to = 'infinity'",
            &[(&n.n1, Type::UUID)],
        )
        .await
        .unwrap()[0]
        .get(0);
    let deleted = tx
        .execute_typed(
            "delete from gnomon.citation where version_id = $1",
            &[(&fresh, Type::UUID)],
        )
        .await
        .unwrap();
    assert_eq!(deleted, 1, "the transaction's own Citation");
    let deleted = tx
        .execute_typed(
            "delete from gnomon.version where id = $1",
            &[(&fresh, Type::UUID)],
        )
        .await
        .unwrap();
    assert_eq!(deleted, 1, "the transaction's own Version");
    let deleted = tx
        .execute_typed(
            "delete from gnomon.version where id = $1",
            &[(&n.open, Type::UUID)],
        )
        .await
        .unwrap();
    assert_eq!(deleted, 0, "a committed Version, after deleting its own");
    drop(tx);
    assert_eq!(history_rows(&n.w.db).await, before);
}

/// The id of the open transaction `tx`, as text. Reading it assigns the id.
async fn own_xid(tx: &Transaction<'_>) -> String {
    tx.query_typed("select pg_current_xact_id()::text", &[])
        .await
        .unwrap()[0]
        .get(0)
}

/// What a restore with pg_dump onto a new cluster leaves: committed rows
/// that carry a transaction mark the new cluster's counter reaches again.
/// The superuser sets it, as only a restore can, and with the triggers off,
/// as `pg_restore --disable-triggers` loads rows.
async fn restore_marks(db: &TestDb, sql: &str) {
    db.admin()
        .await
        .batch_execute(&format!("set session_replication_role = replica; {sql}"))
        .await
        .unwrap();
}

/// Whether a Version is closed, and how many Citations it has, past RLS.
/// `None` when the Version is gone.
async fn version_state(db: &TestDb, version: Uuid) -> (Option<bool>, i64) {
    let row = db
        .admin()
        .await
        .query_typed(
            "select (select recorded_to <> 'infinity' from gnomon.version where id = $1),
                    (select count(*) from gnomon.citation where version_id = $1)",
            &[(&version, Type::UUID)],
        )
        .await
        .unwrap();
    (row[0].get(0), row[0].get(1))
}

#[tokio::test]
async fn a_restored_mark_that_matches_the_writers_transaction_lets_it_delete_no_version_or_citation()
 {
    // After pg_dump and restore, a new cluster counts transaction ids from
    // the start again, so a later transaction can have the id an old row
    // carries. The writer's delete policies pair the mark with the start
    // time, so that row is committed history and stays (#487).
    let n = nodes().await;
    let c = claims(n.w.t1, &["support"]);
    let (_, cited) = version_state(&n.w.db, n.open).await;
    assert!(cited > 0, "the open Version has a Citation");

    let mut client = n.w.db.admin().await;
    let tx = as_writer(&mut client, &c).await;
    let me = own_xid(&tx).await;
    restore_marks(
        &n.w.db,
        &format!(
            "update gnomon.citation set written_in = '{me}'::xid8 where version_id = '{}';
             update gnomon.version set written_in = '{me}'::xid8 where id = '{}'",
            n.open, n.open
        ),
    )
    .await;
    let deleted = tx
        .execute_typed(
            "delete from gnomon.citation where version_id = $1",
            &[(&n.open, Type::UUID)],
        )
        .await
        .unwrap();
    assert_eq!(
        deleted, 0,
        "a restored Citation with this transaction's mark"
    );
    // A Version with Citations: a delete that the policy let through would
    // fail on the foreign key, and a test that needs the policy alone to
    // stop it must not pass for that reason.
    restore_marks(
        &n.w.db,
        &format!(
            "delete from gnomon.citation where version_id = '{}'",
            n.open
        ),
    )
    .await;
    let deleted = tx
        .execute_typed(
            "delete from gnomon.version where id = $1",
            &[(&n.open, Type::UUID)],
        )
        .await
        .unwrap();
    assert_eq!(
        deleted, 0,
        "a restored Version with this transaction's mark"
    );
    drop(tx);
    assert_eq!(version_state(&n.w.db, n.open).await, (Some(false), 0));
}

#[tokio::test]
async fn a_restored_mark_that_matches_the_writers_transaction_closes_and_keeps_the_old_version() {
    let n = nodes().await;
    let c = claims(n.w.t1, &["support"]);
    let (_, cited) = version_state(&n.w.db, n.open).await;
    let mut client = n.w.db.admin().await;
    let tx = as_writer(&mut client, &c).await;
    let me = own_xid(&tx).await;
    restore_marks(
        &n.w.db,
        &format!(
            "update gnomon.citation set written_in = '{me}'::xid8 where version_id = '{}';
             update gnomon.version set written_in = '{me}'::xid8 where id = '{}'",
            n.open, n.open
        ),
    )
    .await;
    write_node(
        &tx,
        n.w.t1,
        n.n1,
        Some(n.w.t1_support),
        json!({ "name": "third" }),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        version_state(&n.w.db, n.open).await,
        (Some(true), cited),
        "the old Version is closed and kept with its Citations"
    );
    let (versions, _) = version_rows(&n.w.db, n.n1).await;
    assert_eq!(versions, 3, "first, second and third");
}

#[tokio::test]
async fn a_restored_mark_that_matches_the_writers_transaction_reopens_no_closed_version() {
    // The test leaves the Node its closed Version alone, so that reopening
    // it would break no table rule: only the update policy stands in the way.
    let n = nodes().await;
    let c = claims(n.w.t1, &["support"]);
    let mut client = n.w.db.admin().await;
    let tx = as_writer(&mut client, &c).await;
    let me = own_xid(&tx).await;
    restore_marks(
        &n.w.db,
        &format!(
            "delete from gnomon.citation where version_id = '{open}';
             delete from gnomon.version where id = '{open}';
             update gnomon.version set closed_in = '{me}'::xid8 where id = '{closed}'",
            open = n.open,
            closed = n.closed
        ),
    )
    .await;
    let reopened = tx
        .execute_typed(
            "update gnomon.version set recorded_to = 'infinity' where id = $1",
            &[(&n.closed, Type::UUID)],
        )
        .await
        .unwrap();
    assert_eq!(reopened, 0, "a restored closed Version with this mark");
    // The merge writes the closed Version's values again. It records them as
    // a new Version and leaves the old one closed.
    write_node(
        &tx,
        n.w.t1,
        n.n1,
        Some(n.w.t1_support),
        json!({ "name": "first" }),
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(version_state(&n.w.db, n.closed).await.0, Some(true));
    let (versions, _) = version_rows(&n.w.db, n.n1).await;
    assert_eq!(versions, 2, "the closed Version and a new one");
}

#[tokio::test]
async fn a_restored_mark_on_a_row_from_a_later_time_still_refuses_the_write() {
    // Another transaction's write shows as a Version recorded at or after
    // this transaction's start. A restored mark equal to this transaction's
    // id does not make that row this transaction's own.
    let n = nodes().await;
    let c = claims(n.w.t1, &["support"]);
    let mut client = n.w.db.admin().await;
    let tx = as_writer(&mut client, &c).await;
    let me = own_xid(&tx).await;
    restore_marks(
        &n.w.db,
        &format!(
            "update gnomon.version
               set written_in = '{me}'::xid8, recorded_from = now() + interval '1 day'
               where id = '{}'",
            n.open
        ),
    )
    .await;
    let err = write_node(
        &tx,
        n.w.t1,
        n.n1,
        Some(n.w.t1_support),
        json!({ "name": "third" }),
    )
    .await
    .expect_err("a Version recorded after this transaction started");
    assert_eq!(
        err.code(),
        Some(&SqlState::T_R_SERIALIZATION_FAILURE),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_restored_close_mark_on_a_row_closed_at_a_later_time_still_refuses_the_write() {
    // The same for a Version closed at or after this transaction's start.
    // The test leaves the Node one closed Version, so the table's no-overlap
    // rule lets its Recorded time end later.
    let n = nodes().await;
    let c = claims(n.w.t1, &["support"]);
    let mut client = n.w.db.admin().await;
    let tx = as_writer(&mut client, &c).await;
    let me = own_xid(&tx).await;
    restore_marks(
        &n.w.db,
        &format!(
            "delete from gnomon.citation where version_id = '{open}';
             delete from gnomon.version where id = '{open}';
             update gnomon.version
               set closed_in = '{me}'::xid8, recorded_to = now() + interval '1 day'
               where id = '{closed}'",
            open = n.open,
            closed = n.closed
        ),
    )
    .await;
    let err = write_node(
        &tx,
        n.w.t1,
        n.n1,
        Some(n.w.t1_support),
        json!({ "name": "third" }),
    )
    .await
    .expect_err("a Version closed after this transaction started");
    assert_eq!(
        err.code(),
        Some(&SqlState::T_R_SERIALIZATION_FAILURE),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_transaction_still_deletes_and_reopens_the_rows_it_wrote_and_closed_itself() {
    // The variant without a restored mark. One transaction writes a third
    // value, which is deleted with its Citation when the transaction writes
    // the second value again, and the second Version, which it closed, is
    // reopened rather than recorded anew.
    let n = nodes().await;
    let c = claims(n.w.t1, &["support"]);
    let mut client = n.w.db.admin().await;
    let tx = as_writer(&mut client, &c).await;
    for name in ["third", "second"] {
        write_node(
            &tx,
            n.w.t1,
            n.n1,
            Some(n.w.t1_support),
            json!({ "name": name }),
        )
        .await
        .unwrap();
    }
    tx.commit().await.unwrap();
    assert_eq!(
        version_rows(&n.w.db, n.n1).await,
        (2, 2),
        "the third Version and its Citation are gone"
    );
    let open: Uuid =
        n.w.db
            .admin()
            .await
            .query_typed(
                "select id from gnomon.version where node_id = $1 and recorded_to = 'infinity'",
                &[(&n.n1, Type::UUID)],
            )
            .await
            .unwrap()[0]
            .get(0);
    assert_eq!(open, n.open, "the closed second Version was reopened");
}

#[tokio::test]
async fn a_write_with_no_episode_fails() {
    let n = nodes().await;
    let mut client = n.w.db.login().await;
    let tx = as_caller(&mut client, USER, &claims(n.w.t1, &["support"])).await;
    let err = write_node(&tx, n.w.t1, n.n1, None, json!({ "name": "anonymous" }))
        .await
        .expect_err("a write with no Episode was accepted");
    assert_eq!(err.code().map(|c| c.code()), Some(gnomon::INVALID_WRITE));
    assert_eq!(
        err.as_db_error().unwrap().message(),
        "every write cites an Episode"
    );
}

#[tokio::test]
async fn the_write_patch_retract_and_erasure_paths_commit_versions_that_episodes_cite() {
    // The check that refuses an uncited Version at commit lets every Store
    // path through: a write, a patch, two writes to one Node in one
    // transaction, Retract Episode and Erase Episode, which deletes
    // Citations as its replay requires.
    let n = nodes().await;
    n.w.db.grant_erasure(WORKER).await;
    let store = Store::connect(&n.w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let t = TenantId(n.w.t1);
    let caller = store.as_worker(t, Scope::new("support"), None);
    let mut episodes = Vec::new();
    for i in 0..4 {
        episodes.push(
            caller
                .record_episode(&NewEpisode {
                    tenant: Some(t),
                    scope: Scope::new("support"),
                    content: format!("Episode {i}"),
                    reference_time: "2024-01-01T00:00:00Z".parse().unwrap(),
                    authority: None,
                })
                .await
                .unwrap(),
        );
    }
    let day = |m: i8| support::utc(2024, m, 1);
    let name = |e: EpisodeId, valid: gnomon::ValidTime, name: &str| {
        gnomon::Patch::new(e, valid, support::erasure::values(json!({ "name": name })))
    };
    let new_node = gnomon::NewNode {
        tenant: Some(t),
        scope: Scope::new("support"),
        kind: gnomon::ROOT_NODE_KIND.into(),
    };
    let (node, _) = caller
        .create_node(
            &new_node,
            &name(episodes[0], gnomon::ValidTime::UNKNOWN, "Ada"),
        )
        .await
        .expect("a write");
    caller
        .write_node(
            t,
            node,
            &name(
                episodes[1],
                gnomon::ValidTime::between(day(1), day(6)),
                "Ada L",
            ),
        )
        .await
        .expect("a patch");
    caller
        .write_nodes(
            t,
            &[
                (
                    node,
                    name(episodes[2], gnomon::ValidTime::between(day(2), day(3)), "B"),
                ),
                (
                    node,
                    name(episodes[2], gnomon::ValidTime::between(day(2), day(4)), "C"),
                ),
            ],
        )
        .await
        .expect("two writes to one Node in one transaction");
    let (alone, _) = caller
        .create_node(
            &new_node,
            &name(episodes[3], gnomon::ValidTime::UNKNOWN, "only one Episode"),
        )
        .await
        .unwrap();
    let retraction = caller
        .retract_episode(t, episodes[3])
        .await
        .expect("Retract Episode");
    assert_eq!(retraction.retracted.len(), 1);
    let erasure = caller
        .erase_episode(t, episodes[1])
        .await
        .expect("Erase Episode");
    assert_eq!(erasure.recomputed_nodes, vec![node]);
    caller
        .erase_node(t, alone)
        .await
        .expect("Erasure of a Node");
    let uncited: i64 = n
        .w
        .db
        .admin()
        .await
        .query_typed(
            "select count(*) from gnomon.version v
             where v.tenant_id = $1 and not exists (
               select from gnomon.citation c where c.tenant_id = v.tenant_id and c.version_id = v.id)",
            &[(&n.w.t1, Type::UUID)],
        )
        .await
        .unwrap()[0]
        .get(0);
    assert_eq!(uncited, 0);
}

#[tokio::test]
async fn a_caller_cannot_read_or_write_another_tenants_or_scopes_nodes() {
    let n = nodes().await;
    for role in [USER, WORKER] {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(n.w.t1, &["support"])).await;
        for table in ["node", "contribution", "version", "citation"] {
            let n_other: i64 = tx
                .query_typed(
                    &format!("select count(*) from gnomon.{table} where tenant_id <> $1"),
                    &[(&n.w.t1, Type::UUID)],
                )
                .await
                .unwrap()[0]
                .get(0);
            assert_eq!(n_other, 0, "{role} saw another Tenant's {table} rows");
        }
        let read = tx
            .query_typed(
                "select id from gnomon.read_node($1, $2, now(), null)",
                &[(&n.w.t2, Type::UUID), (&n.n2, Type::UUID)],
            )
            .await
            .unwrap();
        assert!(read.is_empty(), "{role} read Tenant two's Node");
        let cites = tx
            .query_typed(
                "select episode_id from gnomon.list_citations($1, $2)",
                &[(&n.w.t2, Type::UUID), (&n.n2_open, Type::UUID)],
            )
            .await
            .unwrap();
        assert!(cites.is_empty(), "{role} listed Tenant two's Citations");
    }

    // Writes into another Tenant fail at the Tenant check, and writes that
    // name this Tenant but another's Node or Episode find nothing to write.
    let attempts = [
        (
            n.w.t2,
            n.n2,
            n.w.t2_support,
            "another Tenant's Node",
            Some(SqlState::INSUFFICIENT_PRIVILEGE),
        ),
        (
            n.w.t1,
            n.n2,
            n.w.t1_support,
            "another Tenant's Node named in this Tenant",
            None,
        ),
        (
            n.w.t1,
            n.n1,
            n.w.t2_support,
            "citing another Tenant's Episode",
            None,
        ),
        (
            n.w.t1,
            n.n1,
            n.w.t1_billing,
            "citing another Scope's Episode",
            None,
        ),
    ];
    for (tenant, node, episode, what, code) in attempts {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, WORKER, &claims(n.w.t1, &["support"])).await;
        let err = write_node(
            &tx,
            tenant,
            node,
            Some(episode),
            json!({ "name": "forged" }),
        )
        .await
        .expect_err(what);
        match code {
            Some(c) => assert_eq!(err.code(), Some(&c), "{what}: {err:?}"),
            None => assert_eq!(
                err.code().map(|c| c.code()),
                Some(gnomon::INVALID_WRITE),
                "{what}: {err:?}"
            ),
        }
    }
    let mut client = n.w.db.login().await;
    let tx = as_caller(&mut client, USER, &claims(n.w.t1, &["support"])).await;
    let r = tx
        .query_typed(
            "select gnomon.create_node($1, 'billing', 'node')",
            &[(&n.w.t1, Type::UUID)],
        )
        .await;
    assert_refused(r, "creating a Node in another Scope");
    assert_eq!(
        version_rows(&n.w.db, n.n2).await.0,
        2,
        "Tenant two's Node is untouched"
    );
}

#[tokio::test]
async fn a_write_that_started_before_a_committed_write_to_the_node_fails_and_can_be_retried() {
    let n = nodes().await;
    let mut early = n.w.db.login().await;
    let tx = as_caller(&mut early, USER, &claims(n.w.t1, &["support"])).await;
    // The early transaction's time is fixed when it starts. A write to the
    // Node then commits.
    let store = Store::connect(&n.w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    store
        .as_worker(TenantId(n.w.t1), Scope::new("support"), None)
        .write_node(
            TenantId(n.w.t1),
            gnomon::NodeId(n.n1),
            &gnomon::Patch::new(
                EpisodeId(n.w.t1_support),
                gnomon::ValidTime::UNKNOWN,
                match json!({ "name": "later" }) {
                    serde_json::Value::Object(m) => m,
                    _ => unreachable!(),
                },
            ),
        )
        .await
        .unwrap();
    let err = write_node(
        &tx,
        n.w.t1,
        n.n1,
        Some(n.w.t1_support),
        json!({ "name": "earlier" }),
    )
    .await
    .expect_err("a write recorded before a committed one");
    assert_eq!(
        err.code(),
        Some(&SqlState::T_R_SERIALIZATION_FAILURE),
        "{err:?}"
    );
}

#[tokio::test]
async fn a_caller_cannot_redirect_the_write_through_its_search_path() {
    let n = nodes().await;
    let mut client = n.w.db.login().await;
    let tx = as_caller(&mut client, USER, &claims(n.w.t1, &["support"])).await;
    tx.batch_execute(
        "create temporary table version (like gnomon.version);
         create temporary table contribution (like gnomon.contribution);
         create function pg_temp.jsonb_path_match(jsonb, jsonpath) returns boolean
           language sql as $$ select true $$;
         set local search_path = pg_temp, public;",
    )
    .await
    .unwrap();
    write_node(
        &tx,
        n.w.t1,
        n.n1,
        Some(n.w.t1_support),
        json!({ "name": "real" }),
    )
    .await
    .unwrap();
    let shadow: i64 = tx
        .query_typed("select (select count(*) from pg_temp.version) + (select count(*) from pg_temp.contribution)", &[])
        .await
        .unwrap()[0]
        .get(0);
    assert_eq!(shadow, 0, "the write wrote the caller's shadow tables");
    let err = write_node(
        &tx,
        n.w.t1,
        n.n1,
        Some(n.w.t1_support),
        json!({ "name": 7 }),
    )
    .await
    .expect_err("the write used the caller's shadow rule check");
    assert_eq!(err.code().map(|c| c.code()), Some(gnomon::INVALID_WRITE));
}

#[tokio::test]
async fn a_caller_cannot_recompute_another_tenants_node() {
    let n = nodes().await;
    let before = version_rows(&n.w.db, n.n2).await;
    for (tenant, what) in [
        (n.w.t2, "naming Tenant two"),
        (n.w.t1, "naming its own Tenant"),
    ] {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, USER, &claims(n.w.t1, &["support"])).await;
        let err = tx
            .query_typed(
                "select * from gnomon.recompute_versions($1, $2, false, '-infinity', 'infinity')",
                &[(&tenant, Type::UUID), (&n.n2, Type::UUID)],
            )
            .await
            .expect_err(what);
        let code = err.code().map(|c| c.code().to_owned());
        assert!(
            code.as_deref() == Some("42501") || code.as_deref() == Some(gnomon::INVALID_WRITE),
            "{what}: {err:?}"
        );
    }
    assert_eq!(version_rows(&n.w.db, n.n2).await, before);
}

// Tenancy modes (ADR-0005). The mode is one row that no caller role may
// write, and multi-tenant mode never falls back to the default Tenant, not
// even for a caller that bypasses the Rust core.

#[tokio::test]
async fn a_caller_cannot_switch_the_tenancy_mode_or_write_the_tenancy_row() {
    let w = world().await;
    for multi in [false, true] {
        if multi {
            w.db.switch_to_multi_tenant().await;
        }
        for role in [USER, WORKER] {
            for sql in [
                "select gnomon.switch_to_multi_tenant()",
                "update gnomon.tenancy set mode = 'single'",
                "update gnomon.tenancy set mode = 'multi'",
                "update gnomon.tenancy set default_tenant_id = gen_random_uuid()",
                "insert into gnomon.tenancy (singleton, mode, default_tenant_id) values (false, 'single', gen_random_uuid())",
                "delete from gnomon.tenancy",
                "truncate gnomon.tenancy",
            ] {
                let mut client = w.db.login().await;
                let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
                assert_refused(tx.batch_execute(sql).await, &format!("{role}: {sql}"));
            }
        }
    }
    let mode: String =
        w.db.operator()
            .await
            .query_typed("select mode from gnomon.tenancy", &[])
            .await
            .unwrap()[0]
            .get(0);
    assert_eq!(mode, "multi", "only the operator's switch took effect");
}

/// Every gnomon table with a Tenant, from the catalog.
async fn tenant_tables(client: &Client) -> Vec<String> {
    client
        .query_typed(
            "select c.relname::text
             from pg_class c join pg_namespace n on n.oid = c.relnamespace
             where n.nspname = 'gnomon' and c.relkind in ('r', 'p')
               and exists (select from pg_attribute a
                           where a.attrelid = c.oid and a.attname = 'tenant_id'
                             and not a.attisdropped)
             order by 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

#[tokio::test]
async fn in_multi_tenant_mode_claims_that_bind_no_tenant_reach_no_row_of_the_former_default_tenant()
{
    let db = TestDb::migrated().await;
    db.grant_kind_registration("authenticated").await;
    let first = db.default_tenant().await.0;
    // A single-tenant deployment writes through the Store, naming no Tenant.
    let store = Store::connect(&db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let single = store.as_worker(None, Scope::new("support"), None);
    let episode = single
        .record_episode(&NewEpisode {
            tenant: None,
            scope: Scope::new("support"),
            content: "the default Tenant's".into(),
            reference_time: "2024-01-01T00:00:00Z".parse().unwrap(),
            authority: None,
        })
        .await
        .unwrap();
    single
        .create_node(
            &gnomon::NewNode {
                tenant: None,
                scope: Scope::new("support"),
                kind: gnomon::ROOT_NODE_KIND.into(),
            },
            &gnomon::Patch::new(
                episode,
                gnomon::ValidTime::UNKNOWN,
                serde_json::from_value(json!({ "name": "Ada" })).unwrap(),
            ),
        )
        .await
        .unwrap();
    let no_tenant =
        json!({ "role": "authenticated", "app_metadata": { "scopes": ["support"] } }).to_string();

    // Before the switch, such claims act in the default Tenant.
    let mut client = db.login().await;
    let tables = tenant_tables(&client).await;
    {
        let tx = as_caller(&mut client, USER, &no_tenant).await;
        let tenant: Option<Uuid> = tx
            .query_typed("select gnomon.tenant_id()", &[])
            .await
            .unwrap()[0]
            .get(0);
        assert_eq!(tenant, Some(first));
        // A deployment's own `gnomon.tenant_id()` falls back to
        // `gnomon.default_tenant()`, as 0001 says, so it gives the default
        // Tenant here and null once the deployment is multi-tenant.
        let default: Option<Uuid> = tx
            .query_typed("select gnomon.default_tenant()", &[])
            .await
            .unwrap()[0]
            .get(0);
        assert_eq!(default, Some(first));
        let n: i64 = tx
            .query_typed("select count(*) from gnomon.node", &[])
            .await
            .unwrap()[0]
            .get(0);
        assert_eq!(n, 1);
    }

    db.switch_to_multi_tenant().await;

    let tx = as_caller(&mut client, USER, &no_tenant).await;
    let tenant: Option<Uuid> = tx
        .query_typed("select gnomon.tenant_id()", &[])
        .await
        .unwrap()[0]
        .get(0);
    assert_eq!(
        tenant, None,
        "multi-tenant mode fell back to the default Tenant"
    );
    let default: Option<Uuid> = tx
        .query_typed("select gnomon.default_tenant()", &[])
        .await
        .unwrap()[0]
        .get(0);
    assert_eq!(
        default, None,
        "gnomon.default_tenant() gave the first Tenant in multi-tenant mode"
    );
    for t in &tables {
        let n: i64 = tx
            .query_typed(&format!("select count(*) from gnomon.{t}"), &[])
            .await
            .unwrap()[0]
            .get(0);
        assert_eq!(n, 0, "claims with no Tenant see {n} rows of gnomon.{t}");
    }
    let read = visible_ids(
        &tx,
        "select id from gnomon.read_episode($1, $2)",
        &[(&first, Type::UUID), (&episode.0, Type::UUID)],
    )
    .await;
    assert!(read.is_empty(), "read_episode returned {read:?}");
    tx.rollback().await.unwrap();

    let tx = as_caller(&mut client, USER, &no_tenant).await;
    assert_refused(
        tx.query_typed(
            "select gnomon.record_episode($1, 'support', 'into the first Tenant', now(), null)",
            &[(&first, Type::UUID)],
        )
        .await,
        "recording into the first Tenant with claims that bind no Tenant",
    );
}

#[tokio::test]
async fn in_single_tenant_mode_claims_that_bind_no_tenant_reach_only_the_default_tenant() {
    let w = world().await;
    let no_tenant =
        json!({ "role": "authenticated", "app_metadata": { "scopes": ["support", "billing"] } })
            .to_string();
    let mut client = w.db.login().await;
    let tx = as_caller(&mut client, USER, &no_tenant).await;
    let ids = visible_ids(&tx, "select id from gnomon.episode", &[]).await;
    assert!(ids.is_empty(), "the default Tenant saw {ids:?}");
    let read = visible_ids(
        &tx,
        "select id from gnomon.read_episode($1, $2)",
        &[(&w.t1, Type::UUID), (&w.t1_support, Type::UUID)],
    )
    .await;
    assert!(read.is_empty(), "read_episode returned {read:?}");
    assert_refused(
        tx.query_typed(
            "select gnomon.record_episode($1, 'support', 'into t1', now(), null)",
            &[(&w.t1, Type::UUID)],
        )
        .await,
        "recording into another Tenant with claims that bind no Tenant",
    );
}

#[tokio::test]
async fn after_the_switch_a_caller_of_the_former_default_tenant_sees_every_row_of_every_table() {
    let db = TestDb::migrated().await;
    db.grant_kind_registration("authenticated").await;
    let first = db.default_tenant().await.0;
    // A single-tenant deployment writes a row into every table through the
    // Store, naming no Tenant.
    let store = Store::connect(&db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let single = store.as_user(
        serde_json::from_value(
            json!({ "role": "authenticated", "app_metadata": { "scopes": ["support"] } }),
        )
        .unwrap(),
    );
    single
        .register_kind(&gnomon::NewKind {
            tenant: None,
            name: "person".into(),
            of: gnomon::KindOf::Node,
            parent: None,
            properties: json!({ "properties": { "age": { "type": "integer" } } }),
            search: vec![],
        })
        .await
        .unwrap();
    single
        .set_merge_rule(None, "person", gnomon::MergeRule::Ranked)
        .await
        .unwrap();
    let episode = single
        .record_episode(&NewEpisode {
            tenant: None,
            scope: Scope::new("support"),
            content: "Ada, 36.".into(),
            reference_time: "2024-01-01T00:00:00Z".parse().unwrap(),
            authority: None,
        })
        .await
        .unwrap();
    let (node, written) = single
        .create_node(
            &gnomon::NewNode {
                tenant: None,
                scope: Scope::new("support"),
                kind: "person".into(),
            },
            &gnomon::Patch::new(
                episode,
                gnomon::ValidTime::UNKNOWN,
                serde_json::from_value(json!({ "name": "Ada", "age": 36 })).unwrap(),
            ),
        )
        .await
        .unwrap();
    // A Refinement writes a bound statement.
    single
        .state_bound(
            None,
            node,
            &gnomon::BoundStatement {
                episode,
                version: written.opened[0],
                side: gnomon::BoundSide::Start,
                bound: gnomon::Bound::Period {
                    at: "2024-03-01T00:00:00Z".parse().unwrap(),
                    precision: gnomon::Precision::Month,
                },
            },
        )
        .await
        .unwrap();
    // An End of validity writes a statement.
    single
        .end_node_validity(
            None,
            node,
            &gnomon::EndOfValidity {
                episode,
                at: gnomon::Bound::At("2024-06-01T00:00:00Z".parse().unwrap()),
            },
        )
        .await
        .unwrap();
    // Retract Version writes a statement and records the Episodes behind the
    // Version it retracts (#346).
    let (other, other_written) = single
        .create_node(
            &gnomon::NewNode {
                tenant: None,
                scope: Scope::new("support"),
                kind: "person".into(),
            },
            &gnomon::Patch::new(
                episode,
                gnomon::ValidTime::UNKNOWN,
                serde_json::from_value(json!({ "name": "Bob" })).unwrap(),
            ),
        )
        .await
        .unwrap();
    single
        .retract_node_version(
            None,
            other,
            &gnomon::Retraction {
                episode,
                version: other_written.opened[0],
            },
        )
        .await
        .unwrap();
    // Retract Episode writes a mark. An Episode nothing cites needs no
    // Retraction.
    let spare = single
        .record_episode(&NewEpisode {
            tenant: None,
            scope: Scope::new("support"),
            content: "retracted".into(),
            reference_time: "2024-02-01T00:00:00Z".parse().unwrap(),
            authority: None,
        })
        .await
        .unwrap();
    single.retract_episode(None, spare).await.unwrap();
    // A request to run `maintain` (#43).
    single
        .schedule_maintain(None, std::time::Duration::from_secs(3600))
        .await
        .unwrap();
    // A stage record with usage counts (ADR-0011).
    single
        .write_stages(None, &[gnomon::StageWrite::pending(episode, "graph")])
        .await
        .unwrap();
    let claim = single
        .claim_stage(None, Some(episode), std::time::Duration::from_secs(3600))
        .await
        .unwrap()
        .unwrap();
    single
        .write_stages(
            None,
            &[gnomon::StageWrite::finish(
                &claim,
                gnomon::StageOutcome::Succeeded,
                vec![gnomon::StageUsage {
                    model: "claude-sonnet-5-5".into(),
                    calls: 1,
                    input_tokens: 10,
                    output_tokens: 1,
                    cost_usd: None,
                }],
            )],
        )
        .await
        .unwrap();
    // An Edge from the Node to itself, and its Version's Sentence.
    let (_, edge) = single
        .create_edge(
            &gnomon::NewEdge {
                tenant: None,
                scope: Scope::new("support"),
                kind: gnomon::ROOT_EDGE_KIND.into(),
                source: node,
                target: node,
            },
            &gnomon::Patch::new(episode, gnomon::ValidTime::UNKNOWN, serde_json::Map::new()),
        )
        .await
        .unwrap();

    let operator = db.operator().await;
    support::store_sentence(
        &db,
        TenantId(first),
        "support",
        edge.opened[0].0,
        "Ada knows herself.",
    )
    .await;
    // A Summary of the Node and a Community holding it, each citing the
    // Episode (ADR-0014, `0003_reads_and_writes.sql`).
    single
        .write_summary(
            None,
            &gnomon::NewSummary {
                scope: Scope::new("support"),
                node,
                content: "Ada is 36.".into(),
                as_of_valid: "2024-04-01T00:00:00Z".parse().unwrap(),
                citations: vec![gnomon::DerivedCitation::of(episode)],
            },
        )
        .await
        .unwrap();
    single
        .write_community(
            None,
            &gnomon::NewCommunity {
                scope: Scope::new("support"),
                replaces: vec![],
                inherits: None,
                members: vec![node],
                content: "Ada, on her own.".into(),
                as_of_valid: "2024-04-01T00:00:00Z".parse().unwrap(),
                citations: vec![gnomon::DerivedCitation::of(episode)],
            },
        )
        .await
        .unwrap();
    // Their embeddings and the others', for Search (`0004_search.sql`). The
    // search texts and token rows are written with each source.
    embed_gaps(&single, None, "support", 8).await;
    // A failure record of a gap (#39).
    single
        .record_gap_failure(
            None,
            &Scope::new("support"),
            &gnomon::GapKey::Summary(node),
            "model.refused",
        )
        .await
        .unwrap();
    let tables = tenant_tables(&operator).await;
    for expected in [
        "citation",
        "contribution",
        "episode",
        "kind",
        "kind_rule",
        "kind_merge",
        "node",
        "version",
        "bound_statement",
        "edge",
        "episode_retraction",
        "retracted_version_episode",
        "sentence",
        "stage_record",
        "stage_usage",
        "statement",
        "embedding",
        "summary",
        "summary_citation",
        "community",
        "community_member",
        "community_citation",
        "search_text",
        "search_token",
    ] {
        assert!(
            tables.iter().any(|t| t == expected),
            "{expected} is not in {tables:?}"
        );
    }
    let mut before = Vec::new();
    for t in &tables {
        let n: i64 = operator
            .query_typed(&format!("select count(*) from gnomon.{t}"), &[])
            .await
            .unwrap()[0]
            .get(0);
        // A transaction's changes to the BM25 counts go at its commit.
        if t == "search_count_delta" {
            assert_eq!(n, 0, "committed changes to the counts are left");
            before.push(n);
            continue;
        }
        assert!(
            n > 0,
            "the single-tenant deployment wrote no row into gnomon.{t}"
        );
        before.push(n);
    }

    db.switch_to_multi_tenant().await;

    let mut client = db.login().await;
    let tx = as_caller(&mut client, USER, &claims(first, &["support"])).await;
    for (t, n) in tables.iter().zip(before) {
        let seen: i64 = tx
            .query_typed(
                &format!("select count(*) from gnomon.{t} where tenant_id = $1"),
                &[(&first, Type::UUID)],
            )
            .await
            .unwrap()[0]
            .get(0);
        assert_eq!(
            seen, n,
            "gnomon.{t}: the first Tenant sees {seen} of {n} rows"
        );
    }
}

// Bound precision, Refinement and the Correction a contradiction becomes
// (ADR-0007, ADR-0008). A bound statement is written only through the Store,
// its kind is decided by a trigger, and a statement moves no committed row.

#[tokio::test]
async fn a_caller_cannot_state_a_bound_in_another_tenant_or_scope_or_of_closed_history() {
    let n = nodes().await;
    let call =
        "select change from gnomon.state_bound($1, $2, $3, $4, 'from', '2024-03-01', 'month')";
    // Another Tenant's claims, naming tenant one.
    for role in [USER, WORKER] {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(n.w.t2, &["support"])).await;
        let r = tx
            .query_typed(
                call,
                &[
                    (&n.w.t1, Type::UUID),
                    (&n.n1, Type::UUID),
                    (&n.w.t1_support, Type::UUID),
                    (&n.open, Type::UUID),
                ],
            )
            .await;
        assert_refused(
            r,
            &format!("{role}: state a bound of another Tenant's Node"),
        );
        // The right Tenant, but a Scope the claims do not grant: the Node is
        // not visible.
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(n.w.t1, &["billing"])).await;
        let err = tx
            .query_typed(
                call,
                &[
                    (&n.w.t1, Type::UUID),
                    (&n.n1, Type::UUID),
                    (&n.w.t1_billing, Type::UUID),
                    (&n.open, Type::UUID),
                ],
            )
            .await
            .unwrap_err();
        assert_eq!(
            err.code().map(|c| c.code()),
            Some("9GW01"),
            "{role}: {err:?}"
        );
    }
    // A closed Version is history: a statement about it is refused.
    let mut client = n.w.db.login().await;
    let tx = as_caller(&mut client, USER, &claims(n.w.t1, &["support"])).await;
    let err = tx
        .query_typed(
            call,
            &[
                (&n.w.t1, Type::UUID),
                (&n.n1, Type::UUID),
                (&n.w.t1_support, Type::UUID),
                (&n.closed, Type::UUID),
            ],
        )
        .await
        .unwrap_err();
    assert_eq!(err.code().map(|c| c.code()), Some("9GW01"), "{err:?}");
}

#[tokio::test]
async fn a_direct_bound_statement_needs_a_side_a_finite_instant_and_a_precision() {
    let n = nodes().await;
    let side = "a bound is the from or the to bound";
    let instant = "a statement gives an instant and a precision of year, month, day or instant";
    for (args, message) in [
        ("'sideways', '2024-03-01', 'month'", side),
        ("null, '2024-03-01', 'month'", side),
        ("'from', null, 'month'", instant),
        ("'from', 'infinity', 'month'", instant),
        ("'from', '2024-03-01', null", instant),
        ("'from', '2024-03-01', 'fortnight'", instant),
    ] {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, USER, &claims(n.w.t1, &["support"])).await;
        let err = tx
            .query_typed(
                &format!("select change from gnomon.state_bound($1, $2, $3, $4, {args})"),
                &[
                    (&n.w.t1, Type::UUID),
                    (&n.n1, Type::UUID),
                    (&n.w.t1_support, Type::UUID),
                    (&n.open, Type::UUID),
                ],
            )
            .await
            .unwrap_err();
        assert_eq!(
            err.code().map(|c| c.code()),
            Some("9GW01"),
            "{args}: {err:?}"
        );
        assert_eq!(err.as_db_error().unwrap().message(), message, "{args}");
    }
}

#[tokio::test]
async fn a_refinement_leaves_committed_history_as_it_was_and_gives_callers_no_new_rights() {
    let n = nodes().await;
    let admin = n.w.db.admin().await;
    let snapshot = || async {
        admin
            .query(
                "select id::text, props::text, valid_from::text, valid_from_precision::text,
                        valid_to::text, recorded_from::text, recorded_to::text
                 from gnomon.version where node_id = $1 order by recorded_from, id",
                &[&n.n1],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| {
                (0..7)
                    .map(|i| r.get::<_, Option<String>>(i))
                    .collect::<Vec<_>>()
            })
            .collect::<Vec<_>>()
    };
    let before = snapshot().await;

    let mut client = n.w.db.login().await;
    let tx = as_caller(&mut client, USER, &claims(n.w.t1, &["support"])).await;
    let row = tx
        .query_typed(
            "select change, versions from gnomon.state_bound($1, $2, $3, $4, 'from', '2024-03-17', 'day')",
            &[
                (&n.w.t1, Type::UUID),
                (&n.n1, Type::UUID),
                (&n.w.t1_support, Type::UUID),
                (&n.open, Type::UUID),
            ],
        )
        .await
        .unwrap();
    assert_eq!(row[0].get::<_, String>(0), "refinement");
    tx.commit().await.unwrap();

    let after = snapshot().await;
    // The Versions that were there before are the same rows, apart from the
    // end of the Recorded time of the one the statement closed.
    for old in &before {
        let new = after
            .iter()
            .find(|r| r[0] == old[0])
            .expect("a row survives");
        assert_eq!(new[..6], old[..6], "committed history is not rewritten");
    }
    assert_eq!(after.len(), before.len() + 1);
    // The statement added no right to rewrite history.
    for role in [USER, WORKER] {
        let rights = admin
            .query_typed(
                "select has_table_privilege($1, 'gnomon.bound_statement', 'UPDATE'),
                        has_table_privilege($1, 'gnomon.bound_statement', 'DELETE'),
                        has_table_privilege($1, 'gnomon.bound_statement', 'TRUNCATE'),
                        has_table_privilege($1, 'gnomon.version', 'DELETE'),
                        has_column_privilege($1, 'gnomon.version', 'valid_from', 'UPDATE'),
                        has_column_privilege($1, 'gnomon.version', 'valid_from_precision', 'UPDATE'),
                        has_column_privilege($1, 'gnomon.version', 'props', 'UPDATE'),
                        has_column_privilege($1, 'gnomon.version', 'recorded_to', 'UPDATE'),
                        has_column_privilege($1, 'gnomon.contribution', 'valid_from', 'UPDATE')",
                &[(&role, Type::TEXT)],
            )
            .await
            .unwrap();
        let got: Vec<bool> = (0..9).map(|i| rights[0].get(i)).collect();
        assert_eq!(got, [false; 9], "{role}");
    }
    // Nor can a caller rewrite a Version's bound by hand.
    for (sql, what) in [
        (
            "update gnomon.version set valid_from = '2030-01-01' where id = $1",
            "move a bound",
        ),
        (
            "update gnomon.version set valid_from_precision = 'year' where id = $1",
            "change a bound's precision",
        ),
    ] {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, USER, &claims(n.w.t1, &["support"])).await;
        assert_refused(
            tx.execute_typed(sql, &[(&n.closed, Type::UUID)]).await,
            what,
        );
    }
}

#[tokio::test]
async fn a_stated_bound_is_the_start_of_its_period_in_utc_whatever_the_sessions_time_zone() {
    let n = nodes().await;
    let mut client = n.w.db.login().await;
    let tx = as_caller(&mut client, USER, &claims(n.w.t1, &["support"])).await;
    // 23:00 UTC on March 31 is April 1 in Auckland.
    tx.batch_execute("set local timezone = 'Pacific/Auckland'")
        .await
        .unwrap();
    let node: Uuid = tx
        .query_typed(
            "select gnomon.create_node($1, 'support', 'node')",
            &[(&n.w.t1, Type::UUID)],
        )
        .await
        .unwrap()[0]
        .get(0);
    tx.query_typed(
        "select status from gnomon.write_node($1, $2, $3,
           '2024-03-31 23:00+00', 'month', '2025-12-31 23:00+00', 'year', '{\"name\": \"x\"}', null)",
        &[
            (&n.w.t1, Type::UUID),
            (&node, Type::UUID),
            (&n.w.t1_support, Type::UUID),
        ],
    )
    .await
    .unwrap();
    let row = tx
        .query_typed(
            "select (valid_from at time zone 'UTC')::text, valid_from_precision::text,
                    (valid_to at time zone 'UTC')::text, valid_to_precision::text
             from gnomon.version where node_id = $1",
            &[(&node, Type::UUID)],
        )
        .await
        .unwrap();
    assert_eq!(row[0].get::<_, String>(0), "2024-03-01 00:00:00");
    assert_eq!(row[0].get::<_, String>(1), "month");
    assert_eq!(row[0].get::<_, String>(2), "2025-01-01 00:00:00");
    assert_eq!(row[0].get::<_, String>(3), "year");
}

#[tokio::test]
async fn a_write_whose_bounds_or_places_do_not_fit_is_refused() {
    let n = nodes().await;
    for (bounds, places, what) in [
        (
            "'2024-03-01', 'unknown', null, null",
            "null",
            "a stated bound of unknown precision",
        ),
        (
            "null, 'month', null, null",
            "null",
            "an unknown bound with a precision",
        ),
        (
            "'2024-03-01', 'fortnight', null, null",
            "null",
            "a precision that does not exist",
        ),
        (
            "'2024-03-17', 'month', '2024-03-20', 'month'",
            "null",
            "a period that is empty once truncated",
        ),
        (
            "'-infinity', 'instant', null, null",
            "null",
            "a start at minus infinity",
        ),
        (
            "null, null, 'infinity', 'instant'",
            "null",
            "an end at infinity",
        ),
        (
            "null, null, null, null",
            "'\"line 3\"'",
            "places that are not an object",
        ),
        (
            "null, null, null, null",
            "'{\"name\": 3}'",
            "a place that is not a string",
        ),
        (
            "null, null, null, null",
            "'{\"aliases\": \"line 3\"}'",
            "a place for a property the write does not state",
        ),
    ] {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, USER, &claims(n.w.t1, &["support"])).await;
        let err = tx
            .query_typed(
                &format!(
                    "select status from gnomon.write_node($1, $2, $3, {bounds}, '{{\"name\": \"x\"}}', {places})"
                ),
                &[
                    (&n.w.t1, Type::UUID),
                    (&n.n1, Type::UUID),
                    (&n.w.t1_support, Type::UUID),
                ],
            )
            .await
            .unwrap_err();
        assert_eq!(
            err.code().map(|c| c.code()),
            Some("9GW01"),
            "{what}: {err:?}"
        );
    }
}

// Ranked merge and Authority (ADR-0007). A Kind's merge rule is written only
// by the definer function that sets it, each Contribution and bound statement
// records the rule its Kind had and no caller can set or change it
// (ADR-0055), and a caller gets no right to change an Episode's Authority or
// a Version beyond what Nodes and Versions already granted.

#[tokio::test]
async fn no_caller_may_set_a_merge_rule_until_the_deployment_grants_it_and_then_only_in_its_own_tenant()
 {
    let n = nodes().await;
    let set = "select gnomon.set_merge_rule($1, 'person', 'ranked')";
    n.w.db.grant_kind_registration(USER).await;
    {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, USER, &claims(n.w.t1, &["support"])).await;
        tx.query_typed(
            "select gnomon.register_kind($1, 'person', 'node', null, '{}', '{}', null, null)",
            &[(&n.w.t1, Type::UUID)],
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    // The worker role was never granted the right: it is refused.
    {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, WORKER, &claims(n.w.t1, &["support"])).await;
        assert_refused(
            tx.query_typed(set, &[(&n.w.t1, Type::UUID)]).await,
            "the worker setting a merge rule without the grant",
        );
    }
    // The role that has it cannot name another Tenant, whose Kind it can neither see nor change.
    for tenant in [n.w.t2] {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, USER, &claims(n.w.t1, &["support"])).await;
        assert_refused(
            tx.query_typed(set, &[(&tenant, Type::UUID)]).await,
            "setting a rule in another Tenant",
        );
    }
    // Within its own Tenant it can, and root Kinds have no rule to set.
    let mut client = n.w.db.login().await;
    let tx = as_caller(&mut client, USER, &claims(n.w.t1, &["support"])).await;
    tx.query_typed(set, &[(&n.w.t1, Type::UUID)]).await.unwrap();
    let err = tx
        .query_typed(
            "select gnomon.set_merge_rule($1, 'node', 'ranked')",
            &[(&n.w.t1, Type::UUID)],
        )
        .await
        .expect_err("a root Kind has no rule of its own");
    assert_eq!(err.code().map(|c| c.code()), Some(gnomon::INVALID_KIND));
}

#[tokio::test]
async fn a_caller_calling_set_merge_rule_directly_cannot_name_a_rule_but_recency_or_ranked() {
    // The Store's `MergeRule` names only these two, so only a direct call can
    // name another, and it is refused as an invalid Kind.
    let n = nodes().await;
    n.w.db.grant_kind_registration(USER).await;
    let mut client = n.w.db.login().await;
    let tx = as_caller(&mut client, USER, &claims(n.w.t1, &["support"])).await;
    tx.query_typed(
        "select gnomon.register_kind($1, 'person', 'node', null, '{}', '{}', null, null)",
        &[(&n.w.t1, Type::UUID)],
    )
    .await
    .unwrap();
    let err = tx
        .query_typed(
            "select gnomon.set_merge_rule($1, 'person', 'fastest')",
            &[(&n.w.t1, Type::UUID)],
        )
        .await
        .expect_err("a merge rule named fastest was set");
    assert_eq!(err.code().map(|c| c.code()), Some(gnomon::INVALID_KIND));
    assert_eq!(
        err.as_db_error().unwrap().message(),
        "a merge rule is recency or ranked"
    );
}

#[tokio::test]
async fn a_caller_cannot_write_the_merge_rule_table_directly() {
    let n = nodes().await;
    n.w.db.grant_kind_registration(USER).await;
    {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, USER, &claims(n.w.t1, &["support"])).await;
        tx.query_typed(
            "select gnomon.register_kind($1, 'person', 'node', null, '{}', '{}', null, null)",
            &[(&n.w.t1, Type::UUID)],
        )
        .await
        .unwrap();
        tx.query_typed(
            "select gnomon.set_merge_rule($1, 'person', 'ranked')",
            &[(&n.w.t1, Type::UUID)],
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    for role in [USER, WORKER] {
        for sql in [
            "insert into gnomon.kind_merge (tenant_id, kind, merge_rule) select tenant_id, 'person', 'recency' from gnomon.kind",
            "update gnomon.kind_merge set merge_rule = 'recency'",
            "delete from gnomon.kind_merge",
            "truncate gnomon.kind_merge",
        ] {
            let mut client = n.w.db.login().await;
            let tx = as_caller(&mut client, role, &claims(n.w.t1, &["support"])).await;
            assert_refused(tx.batch_execute(sql).await, &format!("{role}: {sql}"));
        }
    }
    let rows: i64 =
        n.w.db
            .admin()
            .await
            .query_typed("select count(*) from gnomon.kind_merge", &[])
            .await
            .unwrap()[0]
            .get(0);
    assert_eq!(rows, 1, "only the definer function's row exists");
}

/// A Version no longer says how its values were chosen (ADR-0055): a Version
/// can hold properties chosen under different rules. No function of the schema
/// returns a Version's rule, from a read function to a traversal's neighbour.
/// The one function that returns a merge rule is the write's own, which reads
/// the Kind's rule once and records it on the rows the call stores.
#[tokio::test]
async fn no_read_function_returns_a_versions_merge_rule() {
    let n = nodes().await;
    let admin = n.w.db.admin().await;

    // A column is a rule by its type, whatever it is called, or by its name,
    // should it return the rule as text.
    let returning_a_rule = admin
        .query_typed(
            "select p.proname::text, a.name
             from pg_proc p
             join pg_namespace s on s.oid = p.pronamespace
             cross join lateral unnest(p.proargnames, p.proargmodes, p.proallargtypes)
               as a(name, mode, type)
             where s.nspname = 'gnomon' and a.mode in ('o', 'b', 't')
               and (a.type = 'gnomon.merge_rule'::regtype or a.name ~ 'merge_rule$')
             order by 1, 2",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get::<_, String>(0), r.get::<_, String>(1)))
        .collect::<Vec<_>>();
    assert_eq!(
        returning_a_rule,
        [("admit_write".to_owned(), "merge_rule".to_owned())]
    );

    // A function that returns whole Version rows would carry the column too.
    let returning_version_rows = admin
        .query_typed(
            "select p.proname::text
             from pg_proc p
             join pg_namespace s on s.oid = p.pronamespace
             where s.nspname = 'gnomon' and p.prorettype = 'gnomon.version'::regtype
             order by 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get::<_, String>(0))
        .collect::<Vec<_>>();
    assert_eq!(returning_version_rows, Vec::<String>::new());
}

#[tokio::test]
async fn a_caller_cannot_set_or_change_the_merge_rule_a_contribution_or_bound_statement_records() {
    let n = nodes().await;
    let admin = n.w.db.admin().await;
    for table in ["contribution", "bound_statement"] {
        // The column is the Store's to fill: every row has one and none has
        // a default a caller could rely on to choose it.
        let column = admin
            .query_typed(
                "select is_nullable, column_default, udt_name from information_schema.columns
                 where table_schema = 'gnomon' and table_name = $1 and column_name = 'merge_rule'",
                &[(&table, Type::TEXT)],
            )
            .await
            .unwrap();
        assert_eq!(column.len(), 1, "gnomon.{table} has the column");
        assert_eq!(column[0].get::<_, String>(0), "NO", "gnomon.{table}");
        assert_eq!(
            column[0].get::<_, Option<String>>(1),
            None,
            "gnomon.{table}"
        );
        assert_eq!(
            column[0].get::<_, String>(2),
            "merge_rule",
            "gnomon.{table}"
        );

        // No role can change a row's rule. Only `gnomon_writer`, which the
        // write functions run as, and `gnomon_eraser` may hold INSERT, and no
        // caller can become either
        // (`a_caller_cannot_forge_the_erasure_bypass_or_delete_what_an_erasure_rewrote`).
        for role in [
            USER,
            WORKER,
            "gnomon_definer",
            "gnomon_eraser",
            "gnomon_writer",
        ] {
            let held = |privilege: &'static str| {
                let admin = &admin;
                async move {
                    admin
                        .query_typed(
                            &format!(
                                "select has_column_privilege('{role}', 'gnomon.{table}', \
                                 'merge_rule', '{privilege}')"
                            ),
                            &[],
                        )
                        .await
                        .unwrap()[0]
                        .get::<_, bool>(0)
                }
            };
            assert!(
                !held("UPDATE").await,
                "{role} can update gnomon.{table}.merge_rule"
            );
            if role != "gnomon_writer" && role != "gnomon_eraser" {
                assert!(
                    !held("INSERT").await,
                    "{role} can insert gnomon.{table}.merge_rule"
                );
            }
        }
    }

    for role in [USER, WORKER] {
        for sql in [
            "insert into gnomon.contribution (tenant_id, scope, node_id, episode_id, property,
               value, valid_from, valid_from_precision, valid_to, valid_to_precision,
               episode_reference_time, episode_recorded_at, merge_rule)
             select e.tenant_id, e.scope, (select id from gnomon.node limit 1), e.id, 'name',
               '\"x\"', '2024-01-01', 'day', '2024-02-01', 'day', e.reference_time,
               e.recorded_at, 'ranked' from gnomon.episode e limit 1",
            "insert into gnomon.bound_statement (tenant_id, scope, node_id, episode_id,
               contribution_id, side, bound_at, bound_precision, episode_reference_time,
               episode_recorded_at, merge_rule)
             select c.tenant_id, c.scope, c.node_id, c.episode_id, c.id, 'to', '2024-01-01',
               'day', c.episode_reference_time, c.episode_recorded_at, 'ranked'
             from gnomon.contribution c limit 1",
            "update gnomon.contribution set merge_rule = 'ranked'",
            "update gnomon.contribution set merge_rule = 'recency'",
            "update gnomon.bound_statement set merge_rule = 'ranked'",
        ] {
            let mut client = n.w.db.login().await;
            let tx = as_caller(&mut client, role, &claims(n.w.t1, &["support"])).await;
            assert_refused(tx.batch_execute(sql).await, &format!("{role}: {sql}"));
        }
    }

    // No write function a caller runs takes a rule.
    let named: Vec<String> = admin
        .query_typed(
            "select p.oid::regprocedure::text from pg_proc p
             where p.oid::regprocedure::text = any($1)
               and exists (select from unnest(p.proargnames) a where a ilike '%rule%')",
            &[(&WRITERS, Type::TEXT_ARRAY)],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert!(named.is_empty(), "a write function takes a rule: {named:?}");
}

/// Every grant on the gnomon schema and on each relation and function in
/// it, to any role but the object's owner. An object with no ACL holds its
/// built-in default.
async fn gnomon_grants(client: &Client) -> Vec<String> {
    client
        .query_typed(
            "with objects as (
               select 'schema' as kind, n.nspname::text as name,
                      coalesce(n.nspacl, acldefault('n'::\"char\", n.nspowner)) as acl, n.nspowner as owner
               from pg_namespace n where n.nspname = 'gnomon'
               union all
               select 'relation', c.oid::regclass::text,
                      coalesce(c.relacl, acldefault(case when c.relkind = 'S' then 's' else 'r' end::\"char\",
                                                    c.relowner)),
                      c.relowner
               from pg_class c
               where c.relnamespace = 'gnomon'::regnamespace
                 and c.relkind in ('r', 'p', 'v', 'm', 'S', 'f')
               union all
               select 'function', p.oid::regprocedure::text,
                      coalesce(p.proacl, acldefault('f'::\"char\", p.proowner)), p.proowner
               from pg_proc p where p.pronamespace = 'gnomon'::regnamespace
             )
             select format('%s %s: %s %s', o.kind, o.name,
                           case when a.grantee = 0 then 'public' else a.grantee::regrole::text end,
                           a.privilege_type)
             from objects o, aclexplode(o.acl) a
             where a.grantee <> o.owner
             order by 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

#[tokio::test]
async fn global_default_privileges_give_callers_no_right_the_migrations_do_not() {
    // The role that applies the migrations grants callers everything on
    // every table, sequence, function and schema it creates, in any
    // schema, before the first migration runs. The last file revokes what
    // that grants on gnomon's objects, so the chain ends with the grants a
    // chain without default privileges has, and an Episode stays immutable.
    let db = TestDb::empty_with_login().await;
    let operator = db.operator().await;
    for objects in ["tables", "sequences", "functions", "schemas"] {
        operator
            .batch_execute(&format!(
                "alter default privileges grant all on {objects} to authenticated, gnomon_worker"
            ))
            .await
            .unwrap();
    }
    for (file, sql) in support::migration_files(support::DEFAULT_DIMENSION) {
        operator
            .batch_execute(&sql)
            .await
            .unwrap_or_else(|e| panic!("apply {file}: {e:?}"));
    }

    let plain = TestDb::migrated().await;
    let expected = gnomon_grants(&plain.admin().await).await;
    let granted = gnomon_grants(&db.admin().await).await;
    let extra: Vec<_> = granted.iter().filter(|g| !expected.contains(g)).collect();
    let missing: Vec<_> = expected.iter().filter(|g| !granted.contains(g)).collect();
    assert!(
        extra.is_empty() && missing.is_empty(),
        "grants beyond the migrations': {extra:#?}\ngrants the migrations give that are missing: {missing:#?}"
    );

    let store = Store::connect(&db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let t = Uuid::new_v4();
    let EpisodeId(episode) = store
        .as_worker(TenantId(t), Scope::new("support"), None)
        .record_episode(&NewEpisode {
            tenant: Some(TenantId(t)),
            scope: Scope::new("support"),
            content: "an Episode".into(),
            reference_time: "2024-01-01T00:00:00Z".parse().unwrap(),
            authority: Some(1),
        })
        .await
        .unwrap();
    for role in [USER, WORKER] {
        for sql in [
            "update gnomon.episode set authority = 99, content = 'rewritten'",
            "delete from gnomon.episode",
        ] {
            let mut client = db.login().await;
            let tx = as_caller(&mut client, role, &claims(t, &["support"])).await;
            assert_refused(tx.batch_execute(sql).await, &format!("{role}: {sql}"));
        }
    }
    let row = db
        .admin()
        .await
        .query_typed(
            "select content, authority from gnomon.episode where id = $1",
            &[(&episode, Type::UUID)],
        )
        .await
        .unwrap();
    assert_eq!(row.len(), 1);
    assert_eq!(row[0].get::<_, String>(0), "an Episode");
    assert_eq!(row[0].get::<_, Option<i32>>(1), Some(1));
}

// Edges (ADR-0005, ADR-0008, ADR-0009). An Edge's endpoints are Nodes of its
// own Tenant that the caller can see, of Kinds its Edge Kind allows. Edge
// Versions are Versions: the guard triggers, the grants and RLS that keep a
// Node's history keep an Edge's, and no caller gets a new right to change
// them. A caller stores a Sentence of an Edge Version it sees (migration
// 0021), which the Sentences tests below cover.

/// The Nodes of `nodes`, an Edge in each Tenant's `support` Scope from its
/// Node to itself, written once, and a Node of Tenant one in `billing`.
struct Edges {
    n: Nodes,
    e1: Uuid,
    e1_open: Uuid,
    e2: Uuid,
    billing_node: Uuid,
}

async fn edges() -> Edges {
    let n = nodes().await;
    let store = Store::connect(&n.w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let mut made = Vec::new();
    for (t, ep, node) in [
        (n.w.t1, n.w.t1_support, n.n1),
        (n.w.t2, n.w.t2_support, n.n2),
    ] {
        let (edge, written) = store
            .as_worker(TenantId(t), Scope::new("support"), None)
            .create_edge(
                &gnomon::NewEdge {
                    tenant: Some(TenantId(t)),
                    scope: Scope::new("support"),
                    kind: gnomon::ROOT_EDGE_KIND.into(),
                    source: gnomon::NodeId(node),
                    target: gnomon::NodeId(node),
                },
                &gnomon::Patch::new(
                    EpisodeId(ep),
                    gnomon::ValidTime::UNKNOWN,
                    Default::default(),
                ),
            )
            .await
            .unwrap();
        made.push((edge.0, written.opened[0].0));
    }
    let (billing_node, _) = store
        .as_worker(TenantId(n.w.t1), Scope::new("billing"), None)
        .create_node(
            &gnomon::NewNode {
                tenant: Some(TenantId(n.w.t1)),
                scope: Scope::new("billing"),
                kind: gnomon::ROOT_NODE_KIND.into(),
            },
            &gnomon::Patch::new(
                EpisodeId(n.w.t1_billing),
                gnomon::ValidTime::UNKNOWN,
                serde_json::from_value(json!({ "name": "billing" })).unwrap(),
            ),
        )
        .await
        .unwrap();
    Edges {
        e1: made[0].0,
        e1_open: made[0].1,
        e2: made[1].0,
        billing_node: billing_node.0,
        n,
    }
}

fn assert_invalid_write(
    result: Result<impl std::fmt::Debug, tokio_postgres::Error>,
    message: &str,
) {
    match result {
        Err(e) => {
            assert_eq!(
                e.code().map(|c| c.code()),
                Some(gnomon::INVALID_WRITE),
                "{message}: {e:?}"
            );
            assert_eq!(e.as_db_error().unwrap().message(), message);
        }
        Ok(v) => panic!("allowed, expected {message:?}: {v:?}"),
    }
}

#[tokio::test]
async fn a_direct_traversal_needs_a_direction_and_follows_every_edge_for_an_empty_kind_list() {
    let e = edges().await;
    let (t1, n1) = (e.n.w.t1, e.n.n1);
    let traverse = "select edge_id from gnomon.traverse($1, $2, now(), null, $3, $4)";
    for direction in [Some("sideways"), None] {
        let mut client = e.n.w.db.login().await;
        let tx = as_caller(&mut client, USER, &claims(t1, &["support"])).await;
        let err = tx
            .query_typed(
                traverse,
                &[
                    (&t1, Type::UUID),
                    (&n1, Type::UUID),
                    (&direction, Type::TEXT),
                    (&None::<Vec<String>>, Type::TEXT_ARRAY),
                ],
            )
            .await
            .unwrap_err();
        assert_eq!(
            err.code(),
            Some(&SqlState::INVALID_PARAMETER_VALUE),
            "{direction:?}: {err:?}"
        );
    }
    let mut client = e.n.w.db.login().await;
    let tx = as_caller(&mut client, USER, &claims(t1, &["support"])).await;
    for kinds in [None, Some(Vec::<String>::new())] {
        let followed: Vec<Uuid> = tx
            .query_typed(
                traverse,
                &[
                    (&t1, Type::UUID),
                    (&n1, Type::UUID),
                    (&"out", Type::TEXT),
                    (&kinds, Type::TEXT_ARRAY),
                ],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        assert_eq!(followed, vec![e.e1], "kinds {kinds:?}");
    }
}

const CREATE_EDGE: &str = "select gnomon.create_edge($1, 'support', $2, $3, $4)";
const INSERT_EDGE: &str = "insert into gnomon.edge (tenant_id, scope, kind, source_id, target_id)
     values ($1, 'support', $2, $3, $4)";

#[tokio::test]
async fn a_caller_cannot_join_a_node_in_another_tenant_or_a_scope_it_cannot_see_with_an_edge() {
    let e = edges().await;
    let (t1, n1, n2) = (e.n.w.t1, e.n.n1, e.n.n2);
    for role in [USER, WORKER] {
        for sql in [CREATE_EDGE] {
            for (source, target, side, other) in [
                (n1, n2, "target", n2),
                (n2, n1, "source", n2),
                (n1, e.billing_node, "target", e.billing_node),
                (e.billing_node, n1, "source", e.billing_node),
            ] {
                let mut client = e.n.w.db.login().await;
                let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
                let r = tx
                    .execute_typed(
                        sql,
                        &[
                            (&t1, Type::UUID),
                            (&"edge", Type::TEXT),
                            (&source, Type::UUID),
                            (&target, Type::UUID),
                        ],
                    )
                    .await;
                assert_invalid_write(
                    r,
                    &format!("the {side} Node {other} is not visible to the caller"),
                );
            }
        }
        // An Edge filed under the other Tenant, to that Tenant's Node, finds
        // no Node the caller can see, before RLS refuses the row itself.
        let mut client = e.n.w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
        let r = tx
            .execute_typed(
                CREATE_EDGE,
                &[
                    (&e.n.w.t2, Type::UUID),
                    (&"edge", Type::TEXT),
                    (&n2, Type::UUID),
                    (&n2, Type::UUID),
                ],
            )
            .await;
        assert_invalid_write(
            r,
            &format!("the source Node {n2} is not visible to the caller"),
        );
    }

    // Under the trigger, the foreign keys refuse a cross-Tenant endpoint
    // whatever RLS allows: here the owner, who bypasses RLS, inserts one with
    // the trigger turned off for its own transaction.
    let mut operator = e.n.w.db.operator().await;
    let tx = operator.transaction().await.unwrap();
    tx.batch_execute("alter table gnomon.edge disable trigger edge_check_insert")
        .await
        .unwrap();
    let err = tx
        .execute_typed(
            INSERT_EDGE,
            &[
                (&t1, Type::UUID),
                (&"edge", Type::TEXT),
                (&n1, Type::UUID),
                (&n2, Type::UUID),
            ],
        )
        .await
        .unwrap_err();
    assert_eq!(
        err.code(),
        Some(&SqlState::FOREIGN_KEY_VIOLATION),
        "{err:?}"
    );
    drop(tx);

    let rows: i64 =
        e.n.w
            .db
            .admin()
            .await
            .query_typed("select count(*) from gnomon.edge", &[])
            .await
            .unwrap()[0]
            .get(0);
    assert_eq!(rows, 2, "only the fixture's Edges exist");
}

#[tokio::test]
async fn a_caller_cannot_read_or_traverse_another_tenants_or_scopes_edges() {
    let e = edges().await;
    let (t1, t2) = (e.n.w.t1, e.n.w.t2);
    // A caller who sees both of Tenant one's Scopes joins its support Node to
    // its billing Node with an Edge in support.
    let store = Store::connect(&e.n.w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let (crossing, _) = store
        .as_user(support::user(TenantId(t1), &["support", "billing"]))
        .create_edge(
            &gnomon::NewEdge {
                tenant: Some(TenantId(t1)),
                scope: Scope::new("support"),
                kind: gnomon::ROOT_EDGE_KIND.into(),
                source: gnomon::NodeId(e.n.n1),
                target: gnomon::NodeId(e.billing_node),
            },
            &gnomon::Patch::new(
                EpisodeId(e.n.w.t1_support),
                gnomon::ValidTime::UNKNOWN,
                Default::default(),
            ),
        )
        .await
        .unwrap();
    for role in [USER, WORKER] {
        let mut client = e.n.w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
        for table in ["edge", "sentence"] {
            let other: i64 = tx
                .query_typed(
                    &format!("select count(*) from gnomon.{table} where tenant_id <> $1"),
                    &[(&t1, Type::UUID)],
                )
                .await
                .unwrap()[0]
                .get(0);
            assert_eq!(other, 0, "{role} saw another Tenant's {table} rows");
        }
        for (sql, id) in [
            ("select id from gnomon.read_edge($1, $2, now(), null)", e.e2),
            (
                "select id from gnomon.traverse($1, $2, now(), null, 'both', null)",
                e.n.n2,
            ),
            (
                "select id from gnomon.read_nodes($1, array[$2::uuid], now(), null)",
                e.n.n2,
            ),
        ] {
            for tenant in [t1, t2] {
                let rows = tx
                    .query_typed(sql, &[(&tenant, Type::UUID), (&id, Type::UUID)])
                    .await
                    .unwrap();
                assert!(rows.is_empty(), "{role} read Tenant two through {sql}");
            }
        }
        // A caller of support alone reads no Edge that names the billing
        // Node, by ID or by traversal.
        let rows = tx
            .query_typed(
                "select id from gnomon.read_edge($1, $2, now(), null)",
                &[(&t1, Type::UUID), (&crossing.0, Type::UUID)],
            )
            .await
            .unwrap();
        assert!(
            rows.is_empty(),
            "{role} read an Edge to a Node outside its Scopes"
        );
        let rows = tx
            .query_typed(
                "select neighbour_id from gnomon.traverse($1, $2, now(), null, 'both', null)",
                &[(&t1, Type::UUID), (&e.n.n1, Type::UUID)],
            )
            .await
            .unwrap();
        let neighbours: Vec<Uuid> = rows.iter().map(|r| r.get(0)).collect();
        assert_eq!(
            neighbours,
            vec![e.n.n1],
            "{role} traversed out of its Scopes"
        );
        // Tenant one's own Node in billing is out of this caller's Scopes.
        let rows = tx
            .query_typed(
                "select id from gnomon.read_nodes($1, array[$2::uuid, $3::uuid], now(), null)",
                &[
                    (&t1, Type::UUID),
                    (&e.billing_node, Type::UUID),
                    (&e.n.n1, Type::UUID),
                ],
            )
            .await
            .unwrap();
        assert_eq!(rows.len(), 1, "{role} read a Node outside its Scopes");
    }
}

#[tokio::test]
async fn a_caller_cannot_write_another_tenants_edge_or_change_an_edge() {
    let e = edges().await;
    let t1 = e.n.w.t1;
    for role in [USER, WORKER] {
        // Sentences are covered with Sentences, below.
        let attempts: [(&str, Vec<Uuid>, &str); 7] = [
            (
                "select gnomon.write_edge($1, $2, $3, null, null, null, null, null, null)",
                vec![e.n.w.t2, e.e2, e.n.w.t2_support],
                "writing another Tenant's Edge",
            ),
            (
                "update gnomon.edge set target_id = $2 where id = $3 and $1::uuid is not null",
                vec![t1, e.n.n1, e.e1],
                "moving an Edge's endpoint",
            ),
            (
                "delete from gnomon.edge where id = $2 and $1::uuid is not null and $3::uuid is not null",
                vec![t1, e.e1, e.e1],
                "deleting an Edge",
            ),
            (
                "insert into gnomon.edge (tenant_id, scope, kind, source_id, target_id, created_at)
                 values ($1, 'support', 'edge', $2, $3, '2000-01-01')",
                vec![t1, e.n.n1, e.n.n1],
                "choosing an Edge's creation time",
            ),
            (
                "delete from gnomon.version where id = $2 and $1::uuid is not null and $3::uuid is not null",
                vec![t1, e.e1_open, e.e1_open],
                "deleting a committed Edge Version",
            ),
            (
                "update gnomon.version set props = '{\"forged\": true}' where id = $2
                 and $1::uuid is not null and $3::uuid is not null",
                vec![t1, e.e1_open, e.e1_open],
                "rewriting an Edge Version's values",
            ),
            (
                "update gnomon.version set recorded_to = '2000-01-01' where id = $2
                 and $1::uuid is not null and $3::uuid is not null",
                vec![t1, e.e1_open, e.e1_open],
                "rewriting an Edge Version's Recorded time",
            ),
        ];
        for (sql, params, what) in attempts {
            let mut client = e.n.w.db.login().await;
            let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
            let r = tx
                .execute_typed(
                    sql,
                    &[
                        (&params[0], Type::UUID),
                        (&params[1], Type::UUID),
                        (&params[2], Type::UUID),
                    ],
                )
                .await;
            assert_refused(r, &format!("{role} {what}"));
        }
    }
    let rows =
        e.n.w
            .db
            .admin()
            .await
            .query_typed(
                "select (select count(*) from gnomon.version where edge_id = any($1)),
                    (select count(*) from gnomon.sentence),
                    (select count(*) from gnomon.edge)",
                &[(&vec![e.e1, e.e2], Type::UUID_ARRAY)],
            )
            .await
            .unwrap();
    assert_eq!(
        (
            rows[0].get::<_, i64>(0),
            rows[0].get::<_, i64>(1),
            rows[0].get::<_, i64>(2)
        ),
        (2, 0, 2),
        "the Edges and their Versions are untouched"
    );
}

// The reserved Edge Kinds `same_as` and `different_from` (ADR-0012). They
// are ordinary Edges, so the Edge rules hold for them: endpoints of the
// caller's Tenant that it can see, and nothing of another Tenant or Scope
// to read or traverse. Both are symmetric, so the Store keeps one Edge of
// each per pair of Nodes and Scope whatever order a caller gives, and no
// caller can register, rewrite or remove either Kind, with or without the
// grant to register Kinds.

const RESERVED: [&str; 2] = [gnomon::SAME_AS_KIND, gnomon::DIFFERENT_FROM_KIND];

fn assert_code(
    result: Result<impl std::fmt::Debug, tokio_postgres::Error>,
    code: &str,
    what: &str,
) {
    match result {
        Err(e) => assert_eq!(e.code().map(|c| c.code()), Some(code), "{what}: {e:?}"),
        Ok(v) => panic!("{what} was allowed: {v:?}"),
    }
}

/// A second Node of Tenant one in `support`, written as a worker.
async fn second_support_node(e: &Edges) -> Uuid {
    let store = Store::connect(&e.n.w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    store
        .as_worker(TenantId(e.n.w.t1), Scope::new("support"), None)
        .create_node(
            &gnomon::NewNode {
                tenant: Some(TenantId(e.n.w.t1)),
                scope: Scope::new("support"),
                kind: gnomon::ROOT_NODE_KIND.into(),
            },
            &gnomon::Patch::new(
                EpisodeId(e.n.w.t1_support),
                gnomon::ValidTime::UNKNOWN,
                serde_json::from_value(json!({ "name": "second" })).unwrap(),
            ),
        )
        .await
        .unwrap()
        .0
        .0
}

#[tokio::test]
async fn a_caller_cannot_join_a_node_of_another_tenant_or_hidden_scope_or_a_node_to_itself_with_a_reserved_edge()
 {
    let e = edges().await;
    let (t1, n1, n2) = (e.n.w.t1, e.n.n1, e.n.n2);
    for role in [USER, WORKER] {
        for sql in [CREATE_EDGE] {
            for kind in RESERVED {
                for (source, target, message) in [
                    (
                        n1,
                        n2,
                        format!("the target Node {n2} is not visible to the caller"),
                    ),
                    (
                        n2,
                        n1,
                        format!("the source Node {n2} is not visible to the caller"),
                    ),
                    (
                        n1,
                        e.billing_node,
                        format!(
                            "the target Node {} is not visible to the caller",
                            e.billing_node
                        ),
                    ),
                    (
                        e.billing_node,
                        n1,
                        format!(
                            "the source Node {} is not visible to the caller",
                            e.billing_node
                        ),
                    ),
                    (
                        n1,
                        n1,
                        format!(
                            "an Edge of the symmetric Kind \"{kind}\" joins two different Nodes"
                        ),
                    ),
                ] {
                    let mut client = e.n.w.db.login().await;
                    let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
                    let r = tx
                        .execute_typed(
                            sql,
                            &[
                                (&t1, Type::UUID),
                                (&kind, Type::TEXT),
                                (&source, Type::UUID),
                                (&target, Type::UUID),
                            ],
                        )
                        .await;
                    assert_invalid_write(r, &message);
                }
            }
        }
    }
    let rows: i64 =
        e.n.w
            .db
            .admin()
            .await
            .query_typed("select count(*) from gnomon.edge", &[])
            .await
            .unwrap()[0]
            .get(0);
    assert_eq!(rows, 2, "only the fixture's Edges exist");
}

#[tokio::test]
async fn a_reserved_edge_is_one_edge_per_pair_and_scope_and_hidden_from_other_tenants_and_scopes() {
    let e = edges().await;
    let (t1, t2, n1) = (e.n.w.t1, e.n.w.t2, e.n.n1);
    for role in [USER, WORKER] {
        for kind in RESERVED {
            // A pair of Nodes of its own for each round.
            let m1 = second_support_node(&e).await;
            let (low, high) = (n1.min(m1), n1.max(m1));
            let mut client = e.n.w.db.login().await;
            let tx = as_caller(&mut client, role, &claims(t1, &["support", "billing"])).await;
            // An Edge created from the higher ID to the lower is stored the
            // other way round.
            let support_edge: Uuid = tx
                .query_typed(
                    CREATE_EDGE,
                    &[
                        (&t1, Type::UUID),
                        (&kind, Type::TEXT),
                        (&high, Type::UUID),
                        (&low, Type::UUID),
                    ],
                )
                .await
                .unwrap()[0]
                .get(0);
            let row = tx
                .query_typed(
                    "select source_id, target_id from gnomon.edge where id = $1",
                    &[(&support_edge, Type::UUID)],
                )
                .await
                .unwrap();
            let (source, target): (Uuid, Uuid) = (row[0].get(0), row[0].get(1));
            assert_eq!((source, target), (low, high), "{role} {kind}");
            // Creating it again in the Scope, in either order, returns the one
            // there is.
            for (s, t) in [(low, high), (high, low)] {
                let id: Uuid = tx
                    .query_typed(
                        CREATE_EDGE,
                        &[
                            (&t1, Type::UUID),
                            (&kind, Type::TEXT),
                            (&s, Type::UUID),
                            (&t, Type::UUID),
                        ],
                    )
                    .await
                    .unwrap()[0]
                    .get(0);
                assert_eq!(id, support_edge, "{role} {kind}");
            }
            // The same pair in billing is an Edge of its own.
            let billing_edge: Uuid = tx
                .query_typed(
                    "select gnomon.create_edge($1, 'billing', $2, $3, $4)",
                    &[
                        (&t1, Type::UUID),
                        (&kind, Type::TEXT),
                        (&low, Type::UUID),
                        (&high, Type::UUID),
                    ],
                )
                .await
                .unwrap()[0]
                .get(0);
            assert_ne!(billing_edge, support_edge);
            // Both hold, each citing an Episode of its own Scope.
            for (edge, episode) in [
                (support_edge, e.n.w.t1_support),
                (billing_edge, e.n.w.t1_billing),
            ] {
                tx.execute_typed(
                    "select gnomon.write_edge($1, $2, $3, null, null, null, null, null, null)",
                    &[
                        (&t1, Type::UUID),
                        (&edge, Type::UUID),
                        (&episode, Type::UUID),
                    ],
                )
                .await
                .unwrap();
            }
            tx.commit().await.unwrap();

            // A caller of support alone neither sees the billing Edge nor
            // collides with it: its Edges of the pair are support's.
            let mut client = e.n.w.db.login().await;
            let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
            let id: Uuid = tx
                .query_typed(
                    CREATE_EDGE,
                    &[
                        (&t1, Type::UUID),
                        (&kind, Type::TEXT),
                        (&high, Type::UUID),
                        (&low, Type::UUID),
                    ],
                )
                .await
                .unwrap()[0]
                .get(0);
            assert_eq!(id, support_edge, "{role} {kind}");
            let seen = visible_ids(
                &tx,
                "select id from gnomon.edge where kind = $1 and $2 in (source_id, target_id)",
                &[(&kind, Type::TEXT), (&m1, Type::UUID)],
            )
            .await;
            assert_eq!(seen, vec![support_edge], "{role} saw billing's {kind} Edge");
            // Traversed from the round's own Node, which no earlier round's
            // Edge joins.
            let traversed = visible_ids(
                &tx,
                "select edge_id from gnomon.traverse($1, $2, now(), null, 'both', array[$3])",
                &[(&t1, Type::UUID), (&m1, Type::UUID), (&kind, Type::TEXT)],
            )
            .await;
            assert_eq!(
                traversed,
                vec![support_edge],
                "{role} traversed billing's {kind} Edge"
            );
            tx.rollback().await.unwrap();

            // Tenant two reads neither, by ID or by table, and addresses
            // neither by naming Tenant one's Nodes.
            let mut client = e.n.w.db.login().await;
            let tx = as_caller(&mut client, role, &claims(t2, &["support", "billing"])).await;
            let seen = visible_ids(
                &tx,
                "select id from gnomon.edge where id = any($1)",
                &[(&vec![support_edge, billing_edge], Type::UUID_ARRAY)],
            )
            .await;
            assert!(seen.is_empty(), "{role} of Tenant two saw {seen:?}");
            let r = tx
                .execute_typed(
                    CREATE_EDGE,
                    &[
                        (&t2, Type::UUID),
                        (&kind, Type::TEXT),
                        (&low, Type::UUID),
                        (&high, Type::UUID),
                    ],
                )
                .await;
            assert_invalid_write(
                r,
                &format!("the source Node {low} is not visible to the caller"),
            );
            tx.rollback().await.unwrap();
        }
    }
}

#[tokio::test]
async fn no_caller_can_register_rewrite_or_remove_a_reserved_kind_even_with_the_grant() {
    let w = world().await;
    w.db.grant_kind_registration(USER).await;
    let before = kind_rows(&w.db, w.t1).await;
    for kind in RESERVED {
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, USER, &claims(w.t1, &["support"])).await;
        for (sql, what) in [
            (
                "select gnomon.register_kind($1, $2, 'edge', null, '{}', '{}', null, null)",
                "register it",
            ),
            (
                "select gnomon.register_kind($1, $2, 'edge', 'edge', '{\"properties\": {\"weight\": {\"type\": \"number\"}}}', '{}', '{node}', '{node}')",
                "redefine it",
            ),
            (
                "select gnomon.register_kind($1, $2, 'node', null, '{}', '{}', null, null)",
                "reuse its name for a Node Kind",
            ),
            (
                "select gnomon.register_kind($1, 'duplicate_of', 'edge', $2, '{}', '{}', null, null)",
                "specialize it",
            ),
            (
                "select gnomon.set_merge_rule($1, $2, 'ranked')",
                "set its merge rule",
            ),
        ] {
            tx.batch_execute("savepoint attempt").await.unwrap();
            let r = tx
                .execute_typed(sql, &[(&w.t1, Type::UUID), (&kind, Type::TEXT)])
                .await;
            assert_code(r, gnomon::INVALID_KIND, &format!("{what}: {kind}"));
            tx.batch_execute("rollback to savepoint attempt")
                .await
                .unwrap();
        }
        for (sql, what) in [
            (
                "insert into gnomon.kind (tenant_id, name, kind_of, parent, ancestors, properties, search,
                   source_kinds, target_kinds, definition)
                 values ($1, $2, 'edge', 'edge', '{edge}', '{}', '{}', '{node}', '{node}', '{}')",
                "insert it",
            ),
            ("delete from gnomon.kind where tenant_id = $1 and name = $2", "delete it"),
            (
                "update gnomon.kind set name = $2 where tenant_id = $1",
                "rename a Kind to it",
            ),
            (
                "insert into gnomon.kind_merge (tenant_id, kind, merge_rule) values ($1, $2, 'ranked')",
                "give it a merge rule",
            ),
        ] {
            tx.batch_execute("savepoint attempt").await.unwrap();
            let r = tx
                .execute_typed(sql, &[(&w.t1, Type::UUID), (&kind, Type::TEXT)])
                .await;
            assert_refused(r, &format!("{what}: {kind}"));
            tx.batch_execute("rollback to savepoint attempt").await.unwrap();
        }
        // The trigger that refuses the names stays on.
        let r = tx
            .execute_typed(
                "alter table gnomon.kind disable trigger kind_check_reserved_name",
                &[],
            )
            .await;
        assert_refused(r, "turning the reserved-name check off");
        drop(tx);

        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, USER, &claims(w.t1, &["support"])).await;
        let row = tx
            .query_typed(
                "select kind_of, parent, source_kinds, target_kinds, is_symmetric
                 from gnomon.read_kind($1, $2)",
                &[(&w.t1, Type::UUID), (&kind, Type::TEXT)],
            )
            .await
            .unwrap();
        assert_eq!(row.len(), 1, "{kind}");
        let read: (String, String, Vec<String>, Vec<String>, bool) = (
            row[0].get(0),
            row[0].get(1),
            row[0].get(2),
            row[0].get(3),
            row[0].get(4),
        );
        assert_eq!(
            read,
            (
                "edge".into(),
                "edge".into(),
                vec!["node".into()],
                vec!["node".into()],
                true
            ),
            "{kind}"
        );
    }
    assert_eq!(
        kind_rows(&w.db, w.t1).await,
        before,
        "a refused call wrote a Kind"
    );
}

// Correction, End of validity and Retraction (ADR-0007, ADR-0009). A
// statement is held like a Contribution: callers read it and write it only
// through the Store, and nothing changes or deletes it but Erasure. The merge
// reads a statement only through the Contributions that carry its ID.

const END_VALIDITY: &str =
    "select status from gnomon.end_validity($1, $2, false, $3, $4::text::timestamptz, 'instant')";
const RETRACT_VERSION: &str = "select status from gnomon.retract_version($1, $2, false, $3, $4)";

#[tokio::test]
async fn a_caller_ending_validity_gives_a_finite_instant_and_a_precision_of_the_four() {
    // The Rust core cannot pass these: an SQL caller can.
    let n = nodes().await;
    let t1 = n.w.t1;
    for (when, precision) in [
        (Some("infinity"), Some("day")),
        (Some("-infinity"), Some("day")),
        (None, Some("day")),
        (Some("2024-03-01"), None),
        (Some("2024-03-01"), Some("week")),
    ] {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, USER, &claims(t1, &["support"])).await;
        assert_invalid_write(
            tx.query_typed(
                "select status from gnomon.end_validity($1, $2, false, $3, $4::text::timestamptz, $5)",
                &[
                    (&t1, Type::UUID),
                    (&n.n1, Type::UUID),
                    (&n.w.t1_support, Type::UUID),
                    (&when, Type::TEXT),
                    (&precision, Type::TEXT),
                ],
            )
            .await,
            "an End of validity gives an instant and a precision of year, month, day or instant",
        );
    }
}

#[tokio::test]
async fn a_caller_cannot_end_or_retract_in_another_tenant_or_scope_or_a_version_that_is_not_current()
 {
    let n = nodes().await;
    let (t1, t2) = (n.w.t1, n.w.t2);
    for role in [USER, WORKER] {
        // Another Tenant's claims, naming tenant one.
        for (sql, version) in [(END_VALIDITY, None), (RETRACT_VERSION, Some(n.open))] {
            let mut client = n.w.db.login().await;
            let tx = as_caller(&mut client, role, &claims(t2, &["support"])).await;
            let r = match version {
                None => {
                    tx.query_typed(
                        sql,
                        &[
                            (&t1, Type::UUID),
                            (&n.n1, Type::UUID),
                            (&n.w.t1_support, Type::UUID),
                            (&"2024-03-01", Type::TEXT),
                        ],
                    )
                    .await
                }
                Some(v) => {
                    tx.query_typed(
                        sql,
                        &[
                            (&t1, Type::UUID),
                            (&n.n1, Type::UUID),
                            (&n.w.t1_support, Type::UUID),
                            (&v, Type::UUID),
                        ],
                    )
                    .await
                }
            };
            assert_refused(r, &format!("{role}: state about another Tenant's Node"));
        }
        // The right Tenant, but a Scope the claims do not grant.
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(t1, &["billing"])).await;
        let err = tx
            .query_typed(
                RETRACT_VERSION,
                &[
                    (&t1, Type::UUID),
                    (&n.n1, Type::UUID),
                    (&n.w.t1_billing, Type::UUID),
                    (&n.open, Type::UUID),
                ],
            )
            .await
            .unwrap_err();
        assert_eq!(
            err.code().map(|c| c.code()),
            Some("9GW01"),
            "{role}: {err:?}"
        );

        // A closed Version is history, and another Node's Version is not
        // this Node's.
        for version in [n.closed, n.n2_open] {
            let mut client = n.w.db.login().await;
            let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
            let err = tx
                .query_typed(
                    RETRACT_VERSION,
                    &[
                        (&t1, Type::UUID),
                        (&n.n1, Type::UUID),
                        (&n.w.t1_support, Type::UUID),
                        (&version, Type::UUID),
                    ],
                )
                .await
                .unwrap_err();
            assert_eq!(
                err.code().map(|c| c.code()),
                Some("9GW01"),
                "{role}: {err:?}"
            );
        }
    }
    let rows =
        n.w.db
            .admin()
            .await
            .query_typed("select count(*) from gnomon.statement", &[])
            .await
            .unwrap();
    assert_eq!(
        rows[0].get::<_, i64>(0),
        0,
        "no refused call left a statement"
    );
}

#[tokio::test]
async fn a_correction_closes_the_earlier_version_and_no_caller_can_reopen_or_rewrite_it() {
    let n = nodes().await;
    let t1 = n.w.t1;
    let mut client = n.w.db.login().await;
    let tx = as_caller(&mut client, WORKER, &claims(t1, &["support"])).await;
    tx.query_typed(
        "select status from gnomon.correct_node($1, $2, $3, null, null, null, null,
           '{\"name\": \"corrected\"}', null)",
        &[
            (&t1, Type::UUID),
            (&n.n1, Type::UUID),
            (&n.w.t1_support, Type::UUID),
        ],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    // The earlier Version is closed, and its Recorded time is not rewritten.
    let rows =
        n.w.db
            .admin()
            .await
            .query_typed(
                "select recorded_to < 'infinity', recorded_from < recorded_to
             from gnomon.version where id = $1",
                &[(&n.open, Type::UUID)],
            )
            .await
            .unwrap();
    assert!(rows[0].get::<_, bool>(0));
    for sql in [
        "update gnomon.version set recorded_to = 'infinity' where id = $1",
        "update gnomon.version set recorded_to = recorded_from + interval '1 microsecond'
           where id = $1",
        "delete from gnomon.version where id = $1",
    ] {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, WORKER, &claims(t1, &["support"])).await;
        let r = tx.execute_typed(sql, &[(&n.open, Type::UUID)]).await;
        let e = r.expect_err(sql);
        assert_eq!(
            e.code(),
            Some(&SqlState::INSUFFICIENT_PRIVILEGE),
            "{sql}: {e:?}"
        );
    }
    let rows =
        n.w.db
            .admin()
            .await
            .query_typed(
                "select recorded_to < 'infinity' from gnomon.version where id = $1",
                &[(&n.open, Type::UUID)],
            )
            .await
            .unwrap();
    assert!(
        rows[0].get::<_, bool>(0),
        "the earlier Version is still closed"
    );
}

// Retract Episode (ADR-0003, ADR-0007, ADR-0009). It runs as the invoker, so
// a caller gets no UPDATE or DELETE right from it, deletes no committed
// history, and cannot retract an Episode outside its Tenant and Scopes. The
// marker that stops an Episode's Contributions counting is written only by
// it.

const RETRACT_EPISODE: &str = "select versions from gnomon.retract_episode($1, $2)";

#[tokio::test]
async fn retract_episode_deletes_no_committed_row_and_closes_the_version_in_recorded_time_only() {
    let n = nodes().await;
    let t1 = n.w.t1;
    let admin = n.w.db.admin().await;
    let counts = || async {
        admin
            .query_typed(
                "select (select count(*) from gnomon.version),
                        (select count(*) from gnomon.citation),
                        (select count(*) from gnomon.contribution),
                        (select count(*) from gnomon.episode)",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .flat_map(|r| (0..4).map(|i| r.get::<_, i64>(i)).collect::<Vec<_>>())
            .collect::<Vec<_>>()
    };
    let before = counts().await;
    for role in [USER, WORKER] {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
        let rows = tx
            .query_typed(
                RETRACT_EPISODE,
                &[(&t1, Type::UUID), (&n.w.t1_support, Type::UUID)],
            )
            .await
            .unwrap();
        let retracted: Vec<Uuid> = rows[0].get(0);
        // The first role retracts the open Version, the second finds none.
        assert_eq!(retracted.len(), usize::from(role == USER), "{role}");
        tx.commit().await.unwrap();
    }
    let after = counts().await;
    assert_eq!(after[0], before[0], "no Version row deleted or added");
    assert_eq!(after[1], before[1], "no Citation deleted");
    assert_eq!(
        after[2], before[2],
        "no Contribution deleted or added (#258)"
    );
    assert_eq!(after[3], before[3], "the Episode stays");
    let open = admin
        .query_typed(
            "select recorded_to <> 'infinity' from gnomon.version where id = $1",
            &[(&n.open, Type::UUID)],
        )
        .await
        .unwrap();
    assert!(open[0].get::<_, bool>(0), "closed in Recorded time");
    // Tenant two is untouched.
    let other = admin
        .query_typed(
            "select count(*) from gnomon.version where tenant_id = $1 and recorded_to = 'infinity'",
            &[(&n.w.t2, Type::UUID)],
        )
        .await
        .unwrap();
    assert_eq!(other[0].get::<_, i64>(0), 1);
}

#[tokio::test]
async fn a_caller_cannot_retract_an_episode_of_another_tenant_or_a_scope_it_cannot_see() {
    let n = nodes().await;
    let (t1, t2) = (n.w.t1, n.w.t2);
    for role in [USER, WORKER] {
        // Tenant two's Episode, named under Tenant one's claims.
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
        assert_refused(
            tx.query_typed(
                RETRACT_EPISODE,
                &[(&t2, Type::UUID), (&n.w.t2_support, Type::UUID)],
            )
            .await,
            &format!("{role}: another Tenant's Episode by its Tenant"),
        );
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
        assert_invalid_write(
            tx.query_typed(
                RETRACT_EPISODE,
                &[(&t1, Type::UUID), (&n.w.t2_support, Type::UUID)],
            )
            .await,
            &format!("Episode {} is not visible to the caller", n.w.t2_support),
        );
        // Tenant one's Episode in a Scope the claims do not name.
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
        assert_invalid_write(
            tx.query_typed(
                RETRACT_EPISODE,
                &[(&t1, Type::UUID), (&n.w.t1_billing, Type::UUID)],
            )
            .await,
            &format!("Episode {} is not visible to the caller", n.w.t1_billing),
        );
    }
    let rows =
        n.w.db
            .admin()
            .await
            .query_typed("select count(*) from gnomon.episode_retraction", &[])
            .await
            .unwrap();
    assert_eq!(rows[0].get::<_, i64>(0), 0);
}

// Erase Episode (ADR-0003, ADR-0009). The one definer function that deletes
// and rewrites committed history: granted to no caller role by the
// migrations, refused across Tenants and Scopes, and the guard triggers stand
// aside for it alone, because only the NOLOGIN definer role passes them.

const ERASE_EPISODE: &str = "select erased_nodes from gnomon.erase_episode($1, $2)";

/// Every row of every gnomon table, counted past RLS.
async fn row_count(db: &TestDb) -> i64 {
    let admin = db.admin().await;
    let mut total = 0;
    for table in tenant_tables(&admin).await {
        total += admin
            .query_typed(&format!("select count(*) from gnomon.{table}"), &[])
            .await
            .unwrap()[0]
            .get::<_, i64>(0);
    }
    total
}

#[tokio::test]
async fn the_migrations_grant_erasure_to_no_role_but_its_owner() {
    let w = world().await;
    let client = w.db.admin().await;
    for erasure in support::ERASURES {
        let rows = client
            .query_typed(
                &format!(
                    "select coalesce(nullif(a.grantee, 0)::regrole::text, 'public'),
                            p.proowner::regrole::text, p.prosecdef
                     from pg_proc p left join lateral aclexplode(p.proacl) a on true
                     where p.oid = '{erasure}'::regprocedure"
                ),
                &[],
            )
            .await
            .unwrap();
        let owner: String = rows[0].get(1);
        assert_eq!(owner, "gnomon_eraser", "{erasure}");
        assert!(
            rows[0].get::<_, bool>(2),
            "{erasure} is not SECURITY DEFINER"
        );
        let grantees: Vec<String> = rows
            .iter()
            .filter_map(|r| r.get::<_, Option<String>>(0))
            .filter(|g| g != "gnomon_eraser")
            .collect();
        assert!(grantees.is_empty(), "{erasure} is granted to {grantees:?}");
    }
}

#[tokio::test]
async fn a_caller_role_without_the_grant_cannot_erase() {
    let n = nodes().await;
    let before = row_count(&n.w.db).await;
    for role in [USER, WORKER] {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(n.w.t1, &["support"])).await;
        let r = tx
            .query_typed(
                ERASE_EPISODE,
                &[(&n.w.t1, Type::UUID), (&n.w.t1_support, Type::UUID)],
            )
            .await;
        assert_refused(r, &format!("{role} erasing without the grant"));
    }
    assert_eq!(row_count(&n.w.db).await, before, "nothing was erased");
}

#[tokio::test]
async fn a_caller_with_the_grant_cannot_erase_in_another_tenant_or_a_scope_it_cannot_see() {
    let n = nodes().await;
    n.w.db.grant_erasure(WORKER).await;
    let before = row_count(&n.w.db).await;
    let cases = [
        // The call names another Tenant.
        (
            n.w.t2,
            n.w.t2_support,
            &["support"][..],
            "another Tenant",
            true,
        ),
        // The call names the caller's Tenant and another Tenant's Episode.
        (
            n.w.t1,
            n.w.t2_support,
            &["support"][..],
            "another Tenant's Episode",
            false,
        ),
        // The Episode is the caller's Tenant's, in a Scope it cannot see.
        (
            n.w.t1,
            n.w.t1_billing,
            &["support"][..],
            "a Scope the caller cannot see",
            false,
        ),
        // The call names the nil Tenant.
        (
            Uuid::nil(),
            n.w.t1_support,
            &["support"][..],
            "the nil Tenant",
            true,
        ),
    ];
    for (tenant, episode, scopes, what, privilege) in cases {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, WORKER, &claims(n.w.t1, scopes)).await;
        let r = tx
            .query_typed(
                ERASE_EPISODE,
                &[(&tenant, Type::UUID), (&episode, Type::UUID)],
            )
            .await;
        if privilege {
            assert_refused(r, what);
        } else {
            match r {
                Err(e) => assert_eq!(e.code().map(|c| c.code()), Some("9GW01"), "{what}: {e:?}"),
                Ok(v) => panic!("erasing {what} was allowed: {v:?}"),
            }
        }
    }
    // Claims that bind another Tenant cannot erase in the caller's Tenant either.
    let mut client = n.w.db.login().await;
    let tx = as_caller(&mut client, WORKER, &claims(n.w.t2, &["support"])).await;
    let r = tx
        .query_typed(
            ERASE_EPISODE,
            &[(&n.w.t1, Type::UUID), (&n.w.t1_support, Type::UUID)],
        )
        .await;
    assert_refused(r, "claims of another Tenant");
    assert_eq!(row_count(&n.w.db).await, before, "nothing was erased");
}

/// The Nodes fixture with a second Episode of Tenant one that names Node
/// `n1` too, so that erasing the first rewrites `n1`'s history rather than
/// deleting it.
async fn erasable(n: &Nodes) -> Uuid {
    let store = Store::connect(&n.w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let caller = store.as_worker(TenantId(n.w.t1), Scope::new("support"), None);
    let f = caller
        .record_episode(&NewEpisode {
            tenant: Some(TenantId(n.w.t1)),
            scope: Scope::new("support"),
            content: "another source".into(),
            reference_time: "2024-02-01T00:00:00Z".parse().unwrap(),
            authority: None,
        })
        .await
        .unwrap();
    caller
        .write_node(
            TenantId(n.w.t1),
            gnomon::NodeId(n.n1),
            &gnomon::Patch::new(
                f,
                gnomon::ValidTime::UNKNOWN,
                match json!({ "aliases": ["kept"] }) {
                    serde_json::Value::Object(m) => m,
                    _ => unreachable!(),
                },
            ),
        )
        .await
        .unwrap();
    n.w.db.grant_erasure(WORKER).await;
    f.0
}

#[tokio::test]
async fn a_caller_cannot_forge_the_erasure_bypass_or_delete_what_an_erasure_rewrote() {
    let n = nodes().await;
    erasable(&n).await;
    let t1 = n.w.t1;

    // The bypass is the eraser role itself, which no caller can become, nor
    // the other definer roles. No setting a caller can change turns it on,
    // and no caller may even ask whether it is on.
    for role in [USER, WORKER] {
        for definer in ["gnomon_eraser", "gnomon_definer", "gnomon_writer"] {
            let mut client = n.w.db.login().await;
            let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
            let r = tx.batch_execute(&format!("set local role {definer}")).await;
            assert_refused(r.map(|_| ()), &format!("{role} becoming {definer}"));
        }
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
        tx.batch_execute("select set_config('gnomon.running_as_eraser', 'on', true)")
            .await
            .unwrap();
        let r = tx
            .query_typed("select gnomon.running_as_eraser()", &[])
            .await;
        assert_refused(r, &format!("{role} asking whether the bypass is on"));
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
        tx.batch_execute("select set_config('gnomon.running_as_eraser', 'on', true)")
            .await
            .unwrap();
        let r = tx
            .execute_typed(
                "delete from gnomon.version where id = $1",
                &[(&n.closed, Type::UUID)],
            )
            .await;
        assert_refused(r, &format!("{role} deleting a committed Version"));
    }

    // Erasure's parts are not callable on their own.
    for (sql, what) in [
        (
            "select gnomon.replay_versions($1, 'support', $2, false, '-infinity')",
            "the replay",
        ),
        (
            "select gnomon.erase_episode_rows($1, $2)",
            "the Episode's deletes",
        ),
        (
            "select gnomon.erase_version_text($1, array[$2])",
            "the text deletes",
        ),
    ] {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, WORKER, &claims(t1, &["support"])).await;
        let r = tx
            .query_typed(sql, &[(&t1, Type::UUID), (&n.n1, Type::UUID)])
            .await;
        assert_refused(r, &format!("calling {what}"));
    }
    // No caller may run the shared merge, with a replay, another Recorded time
    // or none.
    for (at, replay, what) in [
        ("now()", true, "a replay"),
        (
            "now() - interval '1 day'",
            false,
            "an earlier Recorded time",
        ),
    ] {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, WORKER, &claims(t1, &["support"])).await;
        let r = tx
            .query_typed(
                &format!(
                    "select gnomon.merge_versions($1, 'support', $2, false, '-infinity', \
                     'infinity', {at}, $3)"
                ),
                &[
                    (&t1, Type::UUID),
                    (&n.n1, Type::UUID),
                    (&replay, Type::BOOL),
                ],
            )
            .await;
        assert_refused(r, &format!("merging {what}"));
    }

    // Nor to reach another Tenant's Node.
    let mut client = n.w.db.login().await;
    let tx = as_caller(&mut client, WORKER, &claims(t1, &["support"])).await;
    let r = tx
        .query_typed(
            "select gnomon.merge_versions($1, 'support', $2, false, '-infinity', 'infinity', \
             transaction_timestamp(), false)",
            &[(&n.w.t2, Type::UUID), (&n.n2, Type::UUID)],
        )
        .await;
    assert_refused(r, "merging another Tenant's Node directly");

    // After an Erasure in the same transaction, what it rewrote is still
    // committed history to the caller: the replay marks it written by no
    // transaction.
    let before = version_rows(&n.w.db, n.n1).await;
    for (sql, what) in [
        (
            "delete from gnomon.version where id = $1",
            "delete a rewritten Version",
        ),
        (
            "delete from gnomon.citation where version_id = $1",
            "delete a rewritten Version's Citations",
        ),
        (
            "update gnomon.version set recorded_to = transaction_timestamp() - interval '1 day'
             where id = $1",
            "rewrite a rewritten Version's Recorded time",
        ),
    ] {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, WORKER, &claims(t1, &["support"])).await;
        tx.query_typed(
            ERASE_EPISODE,
            &[(&t1, Type::UUID), (&n.w.t1_support, Type::UUID)],
        )
        .await
        .unwrap();
        let rewritten = tx
            .query_typed(
                "select id from gnomon.version where node_id = $1 and written_in = '0' limit 1",
                &[(&n.n1, Type::UUID)],
            )
            .await
            .unwrap();
        assert_eq!(
            rewritten.len(),
            1,
            "the Erasure replayed the other Episode's write"
        );
        let id: Uuid = rewritten[0].get(0);
        let r = tx.execute_typed(sql, &[(&id, Type::UUID)]).await;
        assert_refused(r, what);
    }
    assert_eq!(
        version_rows(&n.w.db, n.n1).await,
        before,
        "nothing was committed"
    );

    // A caller has no DELETE on what only Erasure deletes.
    for table in [
        "episode",
        "contribution",
        "statement",
        "bound_statement",
        "node",
        "edge",
    ] {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, WORKER, &claims(t1, &["support"])).await;
        let r = tx
            .execute_typed(&format!("delete from gnomon.{table}"), &[])
            .await;
        assert_refused(r, &format!("deleting from gnomon.{table}"));
    }
}

#[tokio::test]
async fn an_erasure_refuses_a_transaction_that_already_wrote_what_the_episode_touched() {
    let n = nodes().await;
    let f = erasable(&n).await;
    let t1 = n.w.t1;
    let mut client = n.w.db.login().await;
    let tx = as_caller(&mut client, WORKER, &claims(t1, &["support"])).await;
    write_node(
        &tx,
        t1,
        n.n1,
        Some(f),
        json!({ "name": "same transaction" }),
    )
    .await
    .unwrap();
    let r = tx
        .query_typed(
            ERASE_EPISODE,
            &[(&t1, Type::UUID), (&n.w.t1_support, Type::UUID)],
        )
        .await;
    match r {
        Err(e) => assert_eq!(e.code().map(|c| c.code()), Some("9GW01"), "{e:?}"),
        Ok(v) => panic!("an Erasure after a write in its own transaction was allowed: {v:?}"),
    }
}

/// The refusal of an update of an Episode, whoever makes it.
fn assert_immutable_episode(result: Result<u64, tokio_postgres::Error>, what: &str) {
    match result {
        Err(e) => {
            assert_eq!(
                e.code(),
                Some(&SqlState::INSUFFICIENT_PRIVILEGE),
                "{what}: {e:?}"
            );
            assert_eq!(
                e.as_db_error().map(|d| d.message()),
                Some("an Episode is immutable: it never changes"),
                "{what}: {e:?}"
            );
        }
        Ok(rows) => panic!("{what} updated {rows} rows"),
    }
}

#[tokio::test]
async fn no_role_updates_an_episode_not_even_the_eraser_that_may_lock_it() {
    // An Episode never changes (ADR-0003). The eraser holds UPDATE of its
    // content only so that an Erasure can lock the row, and the migrating
    // role owns the table, so neither grants nor policies stop them
    // (ADR-0009).
    let w = world().await;
    let rewrite = "update gnomon.episode set content = 'rewritten' where id = $1";

    let mut client = w.db.admin().await;
    let tx = as_caller(&mut client, "gnomon_eraser", &claims(w.t1, &["support"])).await;
    // The eraser's policy allows the row: the role locks it.
    let locked = tx
        .query_typed(
            "select id from gnomon.episode where id = $1 for update",
            &[(&w.t1_support, Type::UUID)],
        )
        .await
        .unwrap();
    assert_eq!(locked.len(), 1);
    assert_immutable_episode(
        tx.execute_typed(rewrite, &[(&w.t1_support, Type::UUID)])
            .await,
        "the eraser",
    );

    // The refusal aborts the eraser's transaction, which releases its lock
    // on the row, so the migrating role's update does not wait for it.
    let owner = w.db.operator().await;
    assert_immutable_episode(
        owner
            .execute_typed(rewrite, &[(&w.t1_support, Type::UUID)])
            .await,
        "the migrating role",
    );
    // Every column, the ones no role holds UPDATE of included.
    assert_immutable_episode(
        owner
            .execute_typed(
                "update gnomon.episode set authority = 99 where id = $1",
                &[(&w.t1_support, Type::UUID)],
            )
            .await,
        "the migrating role, of the authority",
    );
}

// Erase a Node, an Edge or a Scope (ADR-0003, ADR-0005, ADR-0009). Erasure
// as the eraser: granted to no caller role, refused across Tenants and for
// what the caller cannot see, and its reach into other Scopes, which erases
// the Edges joining an erased Node, is open to no caller.

const ERASE_NODE: &str = "select erased_nodes from gnomon.erase_node($1, $2)";
const ERASE_EDGE: &str = "select erased_edges from gnomon.erase_edge($1, $2)";
const ERASE_SCOPE: &str = "select erased_nodes from gnomon.erase_scope($1, $2)";

/// The Nodes fixture with more of Tenant one's graph: a Node of billing, an
/// Edge of billing that joins only it, an Edge of billing that joins `n1`,
/// and an Edge of Tenant two.
struct Graph {
    n: Nodes,
    billing_node: Uuid,
    billing_edge: Uuid,
    crossing_edge: Uuid,
    t2_edge: Uuid,
}

async fn graph() -> Graph {
    let n = nodes().await;
    let store = Store::connect(&n.w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let t1 = TenantId(n.w.t1);
    let both = store.as_user(
        match json!({
            "role": "authenticated",
            "app_metadata": { "tenant_id": n.w.t1.to_string(), "scopes": ["support", "billing"] }
        }) {
            serde_json::Value::Object(m) => m,
            _ => unreachable!(),
        },
    );
    let patch = |episode: Uuid| {
        gnomon::Patch::new(
            EpisodeId(episode),
            gnomon::ValidTime::UNKNOWN,
            serde_json::Map::new(),
        )
    };
    let (billing_node, _) = both
        .create_node(
            &gnomon::NewNode {
                tenant: Some(t1),
                scope: Scope::new("billing"),
                kind: gnomon::ROOT_NODE_KIND.into(),
            },
            &gnomon::Patch::new(
                EpisodeId(n.w.t1_billing),
                gnomon::ValidTime::UNKNOWN,
                match json!({ "name": "billing's" }) {
                    serde_json::Value::Object(m) => m,
                    _ => unreachable!(),
                },
            ),
        )
        .await
        .unwrap();
    let edge = |scope: &'static str, source: Uuid, target: Uuid, episode: Uuid| {
        let both = &both;
        let patch = &patch;
        async move {
            both.create_edge(
                &gnomon::NewEdge {
                    tenant: Some(t1),
                    scope: Scope::new(scope),
                    kind: gnomon::ROOT_EDGE_KIND.into(),
                    source: gnomon::NodeId(source),
                    target: gnomon::NodeId(target),
                },
                &patch(episode),
            )
            .await
            .unwrap()
            .0
            .0
        }
    };
    let billing_edge = edge("billing", billing_node.0, billing_node.0, n.w.t1_billing).await;
    let crossing_edge = edge("billing", billing_node.0, n.n1, n.w.t1_billing).await;
    let t2_edge = store
        .as_worker(TenantId(n.w.t2), Scope::new("support"), None)
        .create_edge(
            &gnomon::NewEdge {
                tenant: Some(TenantId(n.w.t2)),
                scope: Scope::new("support"),
                kind: gnomon::ROOT_EDGE_KIND.into(),
                source: gnomon::NodeId(n.n2),
                target: gnomon::NodeId(n.n2),
            },
            &patch(n.w.t2_support),
        )
        .await
        .unwrap()
        .0
        .0;
    n.w.db.grant_erasure(WORKER).await;
    Graph {
        billing_node: billing_node.0,
        billing_edge,
        crossing_edge,
        t2_edge,
        n,
    }
}

#[tokio::test]
async fn a_caller_role_without_the_grant_cannot_erase_a_node_an_edge_or_a_scope() {
    let n = nodes().await;
    let before = row_count(&n.w.db).await;
    let t1 = n.w.t1;
    let edge: Uuid = {
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, WORKER, &claims(t1, &["support"])).await;
        let id = tx
            .query_typed(
                "select gnomon.create_edge($1, 'support', 'edge', $2, $2)",
                &[(&t1, Type::UUID), (&n.n1, Type::UUID)],
            )
            .await
            .unwrap()[0]
            .get(0);
        tx.commit().await.unwrap();
        id
    };
    let before = before + 1;
    for role in [USER, WORKER] {
        for (sql, id, what) in [
            (ERASE_NODE, Some(n.n1), "a Node"),
            (ERASE_EDGE, Some(edge), "an Edge"),
            (ERASE_SCOPE, None, "a Scope"),
        ] {
            let mut client = n.w.db.login().await;
            let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
            let r = match id {
                Some(id) => {
                    tx.query_typed(sql, &[(&t1, Type::UUID), (&id, Type::UUID)])
                        .await
                }
                None => {
                    tx.query_typed(sql, &[(&t1, Type::UUID), (&"support", Type::TEXT)])
                        .await
                }
            };
            assert_refused(r, &format!("{role} erasing {what} without the grant"));
        }
    }
    assert_eq!(row_count(&n.w.db).await, before, "nothing was erased");
}

#[tokio::test]
async fn a_caller_with_the_grant_cannot_erase_another_tenants_node_edge_or_scope_or_one_it_cannot_see()
 {
    let g = graph().await;
    let (t1, t2) = (g.n.w.t1, g.n.w.t2);
    let before = row_count(&g.n.w.db).await;
    // (claims' Tenant, the call's Tenant, the call, the target, what, refused
    // for privilege rather than as not visible)
    enum Target {
        Id(Uuid),
        Scope(&'static str),
    }
    let cases = [
        (
            t1,
            t2,
            ERASE_NODE,
            Target::Id(g.n.n2),
            "another Tenant's Node",
            true,
        ),
        (
            t1,
            t1,
            ERASE_NODE,
            Target::Id(g.n.n2),
            "another Tenant's Node by ID",
            false,
        ),
        (
            t1,
            t1,
            ERASE_NODE,
            Target::Id(g.billing_node),
            "a Node of a Scope it cannot see",
            false,
        ),
        (
            t1,
            Uuid::nil(),
            ERASE_NODE,
            Target::Id(g.n.n1),
            "a Node of the nil Tenant",
            true,
        ),
        (
            t2,
            t1,
            ERASE_NODE,
            Target::Id(g.n.n1),
            "a Node under another Tenant's claims",
            true,
        ),
        (
            t1,
            t2,
            ERASE_EDGE,
            Target::Id(g.t2_edge),
            "another Tenant's Edge",
            true,
        ),
        (
            t1,
            t1,
            ERASE_EDGE,
            Target::Id(g.t2_edge),
            "another Tenant's Edge by ID",
            false,
        ),
        (
            t1,
            t1,
            ERASE_EDGE,
            Target::Id(g.billing_edge),
            "an Edge of a Scope it cannot see",
            false,
        ),
        (
            t1,
            t1,
            ERASE_EDGE,
            Target::Id(g.crossing_edge),
            "an Edge of a Scope it cannot see that joins its Node",
            false,
        ),
        (
            t1,
            t2,
            ERASE_SCOPE,
            Target::Scope("support"),
            "another Tenant's Scope",
            true,
        ),
        (
            t1,
            t1,
            ERASE_SCOPE,
            Target::Scope("billing"),
            "a Scope it cannot see",
            false,
        ),
        (
            t2,
            t1,
            ERASE_SCOPE,
            Target::Scope("support"),
            "a Scope under another Tenant's claims",
            true,
        ),
    ];
    for (claimed, tenant, sql, target, what, privilege) in cases {
        let mut client = g.n.w.db.login().await;
        let tx = as_caller(&mut client, WORKER, &claims(claimed, &["support"])).await;
        let r = match target {
            Target::Id(id) => {
                tx.query_typed(sql, &[(&tenant, Type::UUID), (&id, Type::UUID)])
                    .await
            }
            Target::Scope(s) => {
                tx.query_typed(sql, &[(&tenant, Type::UUID), (&s, Type::TEXT)])
                    .await
            }
        };
        if privilege {
            assert_refused(r, what);
        } else {
            match r {
                Err(e) => assert_eq!(e.code().map(|c| c.code()), Some("9GW01"), "{what}: {e:?}"),
                Ok(v) => panic!("erasing {what} was allowed: {v:?}"),
            }
        }
    }
    assert_eq!(row_count(&g.n.w.db).await, before, "nothing was erased");
}

#[tokio::test]
async fn no_caller_calls_erasures_parts_and_an_erasure_widens_nothing_after_it() {
    let g = graph().await;
    let t1 = g.n.w.t1;
    for role in [USER, WORKER] {
        for (sql, what) in [
            (
                "select gnomon.erase_versioned_rows($1, array[$2])",
                "the row deletes",
            ),
            (
                "select gnomon.erase_empty_nodes($1, array[$2])",
                "the deletes of the Nodes left with nothing",
            ),
            (
                "select gnomon.erase_graph($1, null, array[$2], '{}')",
                "the shared Erasure",
            ),
        ] {
            let mut client = g.n.w.db.login().await;
            let tx = as_caller(&mut client, role, &claims(t1, &["support", "billing"])).await;
            let r = tx
                .query_typed(sql, &[(&t1, Type::UUID), (&g.n.n1, Type::UUID)])
                .await;
            assert_refused(r, &format!("{role} {what}"));
        }
    }

    // The worker of support erases n1, which an Edge of billing joins, and
    // that Edge goes. In the same transaction the worker still sees nothing
    // of billing and still cannot erase billing's other Edge.
    let mut client = g.n.w.db.login().await;
    let tx = as_caller(&mut client, WORKER, &claims(t1, &["support"])).await;
    let edges: Vec<Uuid> = tx
        .query_typed(
            "select erased_edges from gnomon.erase_node($1, $2)",
            &[(&t1, Type::UUID), (&g.n.n1, Type::UUID)],
        )
        .await
        .unwrap()[0]
        .get(0);
    // The Edge went, and the result does not name it: it is billing's.
    assert!(
        edges.is_empty(),
        "the result names billing's Edge {edges:?}"
    );
    for table in ["edge", "contribution", "version", "citation", "node"] {
        let n: i64 = tx
            .query_typed(
                &format!("select count(*) from gnomon.{table} where scope = 'billing'"),
                &[],
            )
            .await
            .unwrap()[0]
            .get(0);
        assert_eq!(
            n, 0,
            "the worker sees billing's {table} rows after an Erasure"
        );
    }
    let mut tx = tx;
    let attempt = tx.savepoint("attempt").await.unwrap();
    let r = attempt
        .query_typed(
            ERASE_EDGE,
            &[(&t1, Type::UUID), (&g.billing_edge, Type::UUID)],
        )
        .await;
    match r {
        Err(e) => assert_eq!(e.code().map(|c| c.code()), Some("9GW01"), "{e:?}"),
        Ok(v) => panic!("an Erasure widened what the caller may erase: {v:?}"),
    }
    attempt.rollback().await.unwrap();
    // Once the Erasure commits, billing's Edge that joined n1 is gone.
    tx.commit().await.unwrap();
    let crossing: i64 =
        g.n.w
            .db
            .admin()
            .await
            .query_typed(
                "select count(*) from gnomon.edge where id = $1",
                &[(&g.crossing_edge, Type::UUID)],
            )
            .await
            .unwrap()[0]
            .get(0);
    assert_eq!(crossing, 0, "the Edge of billing that joined n1 stands");
    assert!(
        version_rows(&g.n.w.db, g.billing_node).await.0 > 0,
        "billing's Node keeps its Versions"
    );
}

/// The stage tables (ADR-0011), which `0001_schema.sql` creates.
const STAGE_TABLES: &[&str] = &["stage_record", "stage_usage"];

/// `world()` with stage records for its Episodes: each Episode's graph stage
/// failed once and is due again in an hour, with usage counts, and its
/// sentences stage is pending, so it is due now. Written through the Store
/// by the worker of each Episode's own Tenant and Scope.
async fn staged_world() -> World {
    let w = world().await;
    let store = Store::connect(&w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let admin = w.db.admin().await;
    let episodes = admin
        .query_typed("select tenant_id, scope, id from gnomon.episode", &[])
        .await
        .unwrap();
    for row in &episodes {
        let (tenant, scope, episode): (Uuid, String, Uuid) = (row.get(0), row.get(1), row.get(2));
        let (tenant, episode) = (TenantId(tenant), EpisodeId(episode));
        let caller = store.as_worker(tenant, Scope::new(scope), None);
        caller
            .write_stages(tenant, &[gnomon::StageWrite::pending(episode, "graph")])
            .await
            .unwrap();
        let claim = caller
            .claim_stage(tenant, Some(episode), std::time::Duration::from_secs(3600))
            .await
            .unwrap()
            .unwrap();
        caller
            .write_stages(
                tenant,
                &[
                    gnomon::StageWrite::finish(
                        &claim,
                        gnomon::StageOutcome::Retry {
                            error: gnomon::StageError {
                                code: "rate_limited".into(),
                                status: Some(429),
                            },
                            after: std::time::Duration::from_secs(3600),
                        },
                        vec![gnomon::StageUsage {
                            model: "claude-sonnet-5-5".into(),
                            calls: 1,
                            input_tokens: 100,
                            output_tokens: 10,
                            cost_usd: None,
                        }],
                    ),
                    gnomon::StageWrite::pending(episode, "sentences"),
                ],
            )
            .await
            .unwrap();
    }
    w
}

/// Every row of the stage tables, read past RLS.
async fn stage_rows(db: &TestDb) -> Vec<String> {
    let admin = db.admin().await;
    let tables: Vec<String> = STAGE_TABLES.iter().map(|t| t.to_string()).collect();
    support::erasure::rows_of(&admin, &tables).await
}

#[tokio::test]
async fn a_caller_cannot_read_another_tenants_or_scopes_stage_records() {
    let w = staged_world().await;
    for role in [USER, WORKER] {
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
        for table in STAGE_TABLES {
            let ids = visible_ids(
                &tx,
                &format!("select distinct episode_id from gnomon.{table}"),
                &[],
            )
            .await;
            assert_eq!(ids, vec![w.t1_support], "{role} read {table}: {ids:?}");
        }
        for (tenant, episode) in [(w.t1, w.t1_billing), (w.t2, w.t2_support)] {
            for function in ["read_stage_records", "read_stage_usage"] {
                let rows = tx
                    .query_typed(
                        &format!("select * from gnomon.{function}($1, $2)"),
                        &[(&tenant, Type::UUID), (&episode, Type::UUID)],
                    )
                    .await
                    .unwrap();
                assert!(rows.is_empty(), "{role} read {episode} through {function}");
            }
        }
    }
}

#[tokio::test]
async fn a_caller_cannot_write_another_tenants_or_scopes_stage_records() {
    let w = staged_world().await;
    let before = stage_rows(&w.db).await;
    let mut client = w.db.login().await;
    let caller = claims(w.t1, &["support"]);

    // The stage functions, for another Tenant's or Scope's Episode.
    for (tenant, episode) in [(w.t1, w.t1_billing), (w.t2, w.t2_support)] {
        for (sql, code) in [
            ("select gnomon.stage_pending($1, $2, 'forged')", "9GW01"),
            (
                "select gnomon.add_stage_usage($1, $2, 'graph', 'forged', 1, 1, 1, null)",
                "9GW01",
            ),
            (
                "select gnomon.finish_stage($1, $2, 'graph', 1, 'succeeded', null, null, null)",
                "9GS01",
            ),
        ] {
            let tx = as_caller(&mut client, WORKER, &caller).await;
            let refused = tx
                .query_typed(sql, &[(&tenant, Type::UUID), (&episode, Type::UUID)])
                .await;
            match refused {
                Err(e) => assert_eq!(e.code().map(SqlState::code), Some(code), "{sql}: {e:?}"),
                Ok(_) => panic!("{sql} for {episode} was allowed"),
            }
        }
    }

    assert_eq!(stage_rows(&w.db).await, before);
}

#[tokio::test]
async fn a_caller_cannot_claim_another_tenants_or_scopes_stage_records() {
    let w = staged_world().await;
    let mut client = w.db.login().await;
    for (role, tenant, episode) in [
        (USER, w.t1, None),
        (WORKER, w.t1, Some(w.t1_billing)),
        (WORKER, w.t2, None),
        (WORKER, w.t2, Some(w.t2_support)),
    ] {
        let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
        let claimed = visible_ids(
            &tx,
            "select episode_id from gnomon.claim_stage($1, $2, interval '1 hour')",
            &[(&tenant, Type::UUID), (&episode, Type::UUID)],
        )
        .await;
        if tenant == w.t1 && episode.is_none() {
            assert_eq!(claimed, vec![w.t1_support], "{role} claimed {claimed:?}");
        } else {
            assert!(claimed.is_empty(), "{role} claimed {claimed:?} in {tenant}");
        }
        tx.rollback().await.unwrap();
    }
    // Claims that bind no Tenant or Scope claim nothing.
    for no_claims in [
        "{}",
        r#"{"app_metadata": {"tenant_id": null, "scopes": []}}"#,
    ] {
        let tx = as_caller(&mut client, WORKER, no_claims).await;
        let claimed = visible_ids(
            &tx,
            "select episode_id from gnomon.claim_stage($1, null, interval '1 hour')",
            &[(&w.t1, Type::UUID)],
        )
        .await;
        assert!(claimed.is_empty(), "claims {no_claims} claimed {claimed:?}");
    }
    // The other Tenant's and Scope's pending records are still pending.
    let admin = w.db.admin().await;
    let pending: i64 = admin
        .query_typed(
            "select count(*) from gnomon.stage_record where stage = 'sentences' and status = 'pending'",
            &[],
        )
        .await
        .unwrap()[0]
        .get(0);
    assert_eq!(pending, 4);
}

#[tokio::test]
async fn a_claim_gives_a_lease_of_zero_or_longer() {
    let w = staged_world().await;
    let mut client = w.db.login().await;
    for lease in ["null", "interval '-1 second'"] {
        let tx = as_caller(&mut client, WORKER, &claims(w.t1, &["support"])).await;
        let refused = tx
            .query_typed(
                &format!("select episode_id from gnomon.claim_stage($1, null, {lease})"),
                &[(&w.t1, Type::UUID)],
            )
            .await;
        assert_invalid_write(refused, "a lease is zero or longer");
        tx.rollback().await.unwrap();
    }
}

#[tokio::test]
async fn a_finish_gives_one_of_the_three_outcomes_and_an_error_only_for_a_failure() {
    let w = staged_world().await;
    let mut client = w.db.login().await;
    let outcome = "a claimed stage finishes as succeeded, retry or failed";
    let error = "a stage that fails records an error code, and one that succeeds records no error";
    let retry = "a retry, and only a retry, is due after an interval of zero or longer";
    for (status, code, after, message) in [
        ("null", "null", "null", outcome),
        ("'pending'", "null", "null", outcome),
        ("'succeeded'", "'model_error'", "null", error),
        ("'retry'", "'rate_limited'", "null", retry),
        ("'retry'", "'rate_limited'", "interval '-1 second'", retry),
        ("'succeeded'", "null", "interval '1 hour'", retry),
    ] {
        let tx = as_caller(&mut client, WORKER, &claims(w.t1, &["support"])).await;
        let refused = tx
            .query_typed(
                &format!(
                    "select gnomon.finish_stage($1, $2, 'graph', 1, {status}, {code}, null, {after})"
                ),
                &[(&w.t1, Type::UUID), (&w.t1_support, Type::UUID)],
            )
            .await;
        assert_invalid_write(refused, message);
        tx.rollback().await.unwrap();
    }
}

#[tokio::test]
async fn a_maintain_call_names_the_callers_own_tenant_and_intervals_it_can_keep() {
    let w = staged_world().await;
    let mut client = w.db.login().await;
    let failed =
        "a run that failed records an error code and a retry delay, and one that succeeded neither";
    for (sql, tenant, refusal) in [
        (
            "select gnomon.schedule_maintain($1, interval '1 hour')",
            w.t2,
            Some((
                SqlState::INSUFFICIENT_PRIVILEGE,
                "a schedule may be set only in the caller's own Tenant",
            )),
        ),
        (
            "select * from gnomon.claim_maintain($1, interval '1 hour')",
            w.t2,
            Some((
                SqlState::INSUFFICIENT_PRIVILEGE,
                "a claim may claim only in the caller's own Tenant",
            )),
        ),
        (
            "select gnomon.schedule_maintain($1, null)",
            w.t1,
            Some((
                SqlState::from_code(gnomon::INVALID_WRITE),
                "a schedule is longer than zero",
            )),
        ),
        (
            "select gnomon.schedule_maintain($1, interval '0')",
            w.t1,
            Some((
                SqlState::from_code(gnomon::INVALID_WRITE),
                "a schedule is longer than zero",
            )),
        ),
        (
            "select * from gnomon.claim_maintain($1, null)",
            w.t1,
            Some((
                SqlState::from_code(gnomon::INVALID_WRITE),
                "a lease is zero or longer",
            )),
        ),
        (
            "select * from gnomon.claim_maintain($1, interval '0')",
            w.t1,
            None,
        ),
        (
            "select gnomon.finish_maintain($1, 'support', 1, null, interval '1 hour', null)",
            w.t1,
            Some((SqlState::from_code(gnomon::INVALID_WRITE), failed)),
        ),
        (
            "select gnomon.finish_maintain($1, 'support', 1, null, null, interval '0')",
            w.t1,
            Some((SqlState::from_code(gnomon::INVALID_WRITE), failed)),
        ),
    ] {
        let tx = as_caller(&mut client, WORKER, &claims(w.t1, &["support"])).await;
        let result = tx.query_typed(sql, &[(&tenant, Type::UUID)]).await;
        match (result, refusal) {
            (Ok(_), None) => {}
            (Err(e), Some((code, message))) => {
                assert_eq!(e.code(), Some(&code), "{sql}: {e:?}");
                assert_eq!(e.as_db_error().unwrap().message(), message, "{sql}");
            }
            (other, refusal) => panic!("{sql}: expected {refusal:?}, got {other:?}"),
        }
        tx.rollback().await.unwrap();
    }
}

#[tokio::test]
async fn a_count_of_due_work_naming_another_tenant_counts_nothing() {
    let w = staged_world().await;
    let mut client = w.db.login().await;
    let both = claims(w.t1, &["support", "billing"]);
    let tx = as_caller(&mut client, WORKER, &both).await;
    tx.query_typed(
        "select gnomon.schedule_maintain($1, interval '1 hour')",
        &[(&w.t1, Type::UUID)],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();

    let tx = as_caller(&mut client, WORKER, &both).await;
    let mut counts = Vec::new();
    for tenant in [w.t1, w.t2] {
        let row = tx
            .query_typed(
                "select stages, maintains from gnomon.count_due($1)",
                &[(&tenant, Type::UUID)],
            )
            .await
            .unwrap();
        counts.push((row[0].get::<_, i64>(0), row[0].get::<_, i64>(1)));
    }
    tx.rollback().await.unwrap();
    assert!(counts[0].0 > 0 && counts[0].1 > 0, "{counts:?}");
    assert_eq!(counts[1], (0, 0), "{counts:?}");
}

#[tokio::test]
async fn a_maintain_finish_ends_only_the_claim_it_names_at_the_attempt_it_names() {
    let w = staged_world().await;
    let mut client = w.db.login().await;
    let both = claims(w.t1, &["support", "billing"]);
    let tx = as_caller(&mut client, WORKER, &both).await;
    tx.query_typed(
        "select gnomon.schedule_maintain($1, interval '1 hour')",
        &[(&w.t1, Type::UUID)],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    let claim = "select scope, attempts from gnomon.claim_maintain($1, interval '1 hour')";
    let claim_lapsing = "select scope, attempts from gnomon.claim_maintain($1, interval '0')";
    let succeed = "select gnomon.finish_maintain($1, $2, $3, null, null, interval '1 hour')";
    let fail = "select gnomon.finish_maintain($1, $2, $3, 'store_error', interval '0', null)";
    let lost = |result: Result<_, tokio_postgres::Error>| {
        let e = result.expect_err("the claim is no longer held");
        assert_eq!(
            e.code().map(|c| c.code()),
            Some(gnomon::STAGE_CLAIM_LOST),
            "{e:?}"
        );
    };
    let c = &mut client;
    let t = w.t1;

    // Both Scopes are due at the same instant, so the claims go in Scope order.
    let billing_1 = Some(("billing".to_string(), 1));
    assert_eq!(
        maintain_call(c, &both, t, claim, None).await.unwrap(),
        billing_1
    );
    // A held claim is not counted as due.
    let tx = as_caller(c, WORKER, &both).await;
    let due: i64 = tx
        .query_typed(
            "select maintains from gnomon.count_due($1)",
            &[(&t, Type::UUID)],
        )
        .await
        .unwrap()[0]
        .get(0);
    assert_eq!(due, 1);
    tx.rollback().await.unwrap();
    let support_1 = Some(("support".to_string(), 1));
    assert_eq!(
        maintain_call(c, &both, t, claim, None).await.unwrap(),
        support_1
    );
    // A finish of one Scope leaves the other's claim at the same attempt held.
    maintain_call(c, &both, t, fail, Some(("billing", 1)))
        .await
        .unwrap();
    maintain_call(c, &both, t, succeed, Some(("support", 1)))
        .await
        .unwrap();
    // A failed run is no longer claimed, though its attempt count stays.
    lost(maintain_call(c, &both, t, fail, Some(("billing", 1))).await);
    // A claim whose lease ran out is taken again, and its finish is refused.
    let billing_2 = Some(("billing".to_string(), 2));
    assert_eq!(
        maintain_call(c, &both, t, claim_lapsing, None)
            .await
            .unwrap(),
        billing_2
    );
    let billing_3 = Some(("billing".to_string(), 3));
    assert_eq!(
        maintain_call(c, &both, t, claim, None).await.unwrap(),
        billing_3
    );
    lost(maintain_call(c, &both, t, succeed, Some(("billing", 2))).await);
    maintain_call(c, &both, t, succeed, Some(("billing", 3)))
        .await
        .unwrap();
}

/// Runs a `maintain` call as the worker in a transaction of its own, which
/// commits when the call succeeds: a claim with the Tenant alone, a finish
/// with a Scope and an attempt too. It returns the (Scope, attempt) a claim
/// gives.
async fn maintain_call(
    client: &mut Client,
    claims: &str,
    tenant: Uuid,
    sql: &str,
    run: Option<(&str, i32)>,
) -> Result<Option<(String, i32)>, tokio_postgres::Error> {
    let tx = as_caller(client, WORKER, claims).await;
    let result = match run {
        None => tx.query_typed(sql, &[(&tenant, Type::UUID)]).await,
        Some((scope, attempt)) => {
            tx.query_typed(
                sql,
                &[
                    (&tenant, Type::UUID),
                    (&scope, Type::TEXT),
                    (&attempt, Type::INT4),
                ],
            )
            .await
        }
    };
    match result {
        Ok(rows) => {
            tx.commit().await.unwrap();
            Ok(rows
                .first()
                .filter(|r| r.columns().len() == 2)
                .map(|r| (r.get(0), r.get(1))))
        }
        Err(e) => {
            tx.rollback().await.unwrap();
            Err(e)
        }
    }
}

#[tokio::test]
async fn a_caller_cannot_delete_a_stage_record_or_change_what_it_names() {
    let w = staged_world().await;
    let before = stage_rows(&w.db).await;
    let mut client = w.db.login().await;
    for sql in [
        "delete from gnomon.stage_record where episode_id = $1",
        "delete from gnomon.stage_usage where episode_id = $1",
        "update gnomon.stage_record set scope = 'billing' where episode_id = $1",
        "update gnomon.stage_record set episode_id = gnomon.uuid_v7() where episode_id = $1",
        "update gnomon.stage_record set tenant_id = gnomon.uuid_v7() where episode_id = $1",
        "update gnomon.stage_record set stage = 'renamed' where episode_id = $1",
        "update gnomon.stage_record set created_at = now() where episode_id = $1",
        "update gnomon.stage_usage set model = 'renamed' where episode_id = $1",
        "update gnomon.stage_usage set scope = 'billing' where episode_id = $1",
    ] {
        for role in [USER, WORKER] {
            let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
            assert_refused(
                tx.execute_typed(sql, &[(&w.t1_support, Type::UUID)]).await,
                &format!("{role}: {sql}"),
            );
        }
    }
    assert_eq!(stage_rows(&w.db).await, before);
}

/// The search texts, their token table, the BM25 counts of each Scope and
/// each transaction's changes to them (ADR-0010), which `0001_schema.sql`
/// creates.
const SEARCH_TABLES: &[&str] = &[
    "search_text",
    "search_token",
    "search_token_frequency",
    "search_scope_length",
    "search_count_delta",
];

/// The four search index trigger functions, definers (ADR-0009), one for each
/// job: they write those tables and the name rows, and delete the full vectors
/// nothing uses. `gnomon.store_embedding` alone updates the bits of a search
/// text.
const SEARCH_INDEX_FUNCTIONS: [&str; 4] = [
    "gnomon.delete_unused_vector()",
    "gnomon.apply_search_count_delta()",
    "gnomon.record_search_count_delta()",
    "gnomon.index_changed_search_texts()",
];

/// Every trigger that calls a function of `gnomon_definer`, as its table, its
/// name and the function of its job: the vector cleanup, the count apply, the
/// record of count changes and the indexing of texts.
const SEARCH_INDEX_TRIGGERS: &[(&str, &str, &str)] = &[
    (
        "embedding",
        "embedding_unused",
        "gnomon.delete_unused_vector()",
    ),
    (
        "search_text",
        "search_text_unused",
        "gnomon.delete_unused_vector()",
    ),
    (
        "node_name",
        "node_name_unused",
        "gnomon.delete_unused_vector()",
    ),
    (
        "search_count_delta",
        "search_count_delta_apply",
        "gnomon.apply_search_count_delta()",
    ),
    (
        "search_token",
        "search_token_count_inserted",
        "gnomon.record_search_count_delta()",
    ),
    (
        "search_token",
        "search_token_count_deleted",
        "gnomon.record_search_count_delta()",
    ),
    (
        "version",
        "version_index_search_text",
        "gnomon.index_changed_search_texts()",
    ),
    (
        "version",
        "version_reindex_search_text",
        "gnomon.index_changed_search_texts()",
    ),
    (
        "sentence",
        "sentence_index_search_text_insert",
        "gnomon.index_changed_search_texts()",
    ),
    (
        "sentence",
        "sentence_index_search_text_update",
        "gnomon.index_changed_search_texts()",
    ),
    (
        "summary",
        "summary_index_search_text",
        "gnomon.index_changed_search_texts()",
    ),
    (
        "community",
        "community_index_search_text",
        "gnomon.index_changed_search_texts()",
    ),
];

/// Stores an embedding of each text the gap listing of `scope` names.
async fn embed_gaps(caller: &gnomon::Caller<'_>, tenant: Option<TenantId>, scope: &str, seed: u64) {
    let mut rng = support::vectors::Rng::new(seed);
    let scope = Scope::new(scope);
    let page = caller.list_gaps(tenant, &scope, None, 1000).await.unwrap();
    for gap in page.gaps {
        if let gnomon::Gap::Embedding { text_hash, .. } = gap {
            caller
                .store_embedding(tenant, &scope, &text_hash, &rng.unit())
                .await
                .unwrap();
        }
    }
}

/// `world()` with a Node named "zebra" and something of its own in each
/// Tenant's `support` and `billing` Scopes, written through the Store by
/// each Scope's worker.
async fn searchable_world() -> World {
    let w = world().await;
    let store = Store::connect(&w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let admin = w.db.admin().await;
    for row in admin
        .query_typed("select tenant_id, scope, id from gnomon.episode", &[])
        .await
        .unwrap()
    {
        let (tenant, scope, episode): (Uuid, String, Uuid) = (row.get(0), row.get(1), row.get(2));
        let name = format!("zebra {scope}");
        store
            .as_worker(TenantId(tenant), Scope::new(scope.clone()), None)
            .create_node(
                &gnomon::NewNode {
                    tenant: Some(TenantId(tenant)),
                    scope: Scope::new(scope),
                    kind: gnomon::ROOT_NODE_KIND.into(),
                },
                &gnomon::Patch::new(
                    EpisodeId(episode),
                    gnomon::ValidTime::UNKNOWN,
                    support::erasure::values(json!({ "name": name })),
                ),
            )
            .await
            .unwrap();
    }
    w
}

#[tokio::test]
async fn a_caller_reads_only_its_own_tenants_and_scopes_token_rows_and_counts() {
    let w = searchable_world().await;
    for role in [USER, WORKER] {
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
        for table in SEARCH_TABLES {
            // Every transaction's changes to the counts go at its commit.
            if *table == "search_count_delta" {
                continue;
            }
            let seen: Vec<(Uuid, String)> = tx
                .query_typed(
                    &format!("select distinct tenant_id, scope from gnomon.{table}"),
                    &[],
                )
                .await
                .unwrap()
                .iter()
                .map(|r| (r.get(0), r.get(1)))
                .collect();
            assert_eq!(
                seen,
                vec![(w.t1, "support".to_owned())],
                "{role} read gnomon.{table}"
            );
        }
        // Search finds only the caller's own Scope, and nothing when it
        // names the other Tenant.
        let at: jiff::Timestamp = "2024-06-01T00:00:00Z".parse().unwrap();
        for (tenant, expected) in [(w.t1, vec!["support".to_owned()]), (w.t2, vec![])] {
            let scopes: Vec<String> = tx
                .query_typed(
                    "select scope from gnomon.search_full_text($1, 'zebra billing support', $2, null, 10)",
                    &[(&tenant, Type::UUID), (&at, Type::TIMESTAMPTZ)],
                )
                .await
                .unwrap()
                .iter()
                .map(|r| r.get(0))
                .collect();
            assert_eq!(scopes, expected, "{role} searched {tenant}");
        }
        // The counts a caller reads are its own Scope's: one document, which
        // says "zebra" and "support".
        let documents: i64 = tx
            .query_typed(
                "select sum(versions)::bigint from gnomon.search_scope_length where tenant_id = $1",
                &[(&w.t1, Type::UUID)],
            )
            .await
            .unwrap()[0]
            .get(0);
        assert_eq!(documents, 1, "{role} counted documents of another Scope");
    }
}

#[tokio::test]
async fn a_caller_cannot_write_the_search_texts_token_rows_or_counts_directly_even_in_its_own_scope()
 {
    let w = searchable_world().await;
    let admin = w.db.admin().await;
    let tables: Vec<String> = SEARCH_TABLES.iter().map(|t| t.to_string()).collect();
    let before = support::erasure::rows_of(&admin, &tables).await;
    let own_version: Uuid = admin
        .query_typed(
            "select id from gnomon.version where tenant_id = $1 and scope = 'support'",
            &[(&w.t1, Type::UUID)],
        )
        .await
        .unwrap()[0]
        .get(0);
    let t = w.t1;
    let forgeries = |scope: &str| {
        vec![
            // A forged search text of the caller's own Version, and changes to
            // its own.
            format!(
                "insert into gnomon.search_text (tenant_id, scope, version_id, words, valid_from,
                                                 valid_to, recorded_from, recorded_to)
                 values ('{t}', '{scope}', '{own_version}', 1, '-infinity', 'infinity', now(),
                         'infinity')"
            ),
            format!("update gnomon.search_text set words = 99 where scope = '{scope}'"),
            format!("update gnomon.search_text set q = null where scope = '{scope}'"),
            format!(
                "update gnomon.search_text set recorded_to = 'infinity' where scope = '{scope}'"
            ),
            format!("delete from gnomon.search_text where scope = '{scope}'"),
            // A forged word for the caller's own Version.
            format!(
                "insert into gnomon.search_token (tenant_id, scope, token, text_id, tf, dl)
                 values ('{t}', '{scope}', 'forged', '{own_version}', 1, 1)"
            ),
            format!("update gnomon.search_token set tf = 99 where scope = '{scope}'"),
            format!("delete from gnomon.search_token where scope = '{scope}'"),
            format!(
                "insert into gnomon.search_token_frequency (tenant_id, scope, token, versions)
                 values ('{t}', '{scope}', 'forged', 1000)"
            ),
            format!(
                "update gnomon.search_token_frequency set versions = 1000 where scope = '{scope}'"
            ),
            format!("delete from gnomon.search_token_frequency where scope = '{scope}'"),
            format!(
                "insert into gnomon.search_scope_length (tenant_id, scope, versions, words)
                 values ('{t}', 'elsewhere', 1000, 1000)"
            ),
            format!(
                "update gnomon.search_scope_length set versions = 1000 where scope = '{scope}'"
            ),
            format!("delete from gnomon.search_scope_length where scope = '{scope}'"),
            format!(
                "insert into gnomon.search_count_delta (tenant_id, scope, token, versions, words)
                 values ('{t}', '{scope}', null, 1000, 1000)"
            ),
            // The functions that write and delete the rows, called directly.
            format!(
                "select gnomon.index_search_text('{t}', 'version', array['{own_version}'::uuid],
                                                 true)"
            ),
            format!("select gnomon.delete_search_texts('{t}', array['{own_version}'::uuid])"),
            format!("select gnomon.embedding_in_use('{t}', '{scope}', repeat('ab', 32))"),
            format!(
                "select gnomon.delete_unused_embeddings(
                   '{t}', array[('{scope}', repeat('ab', 32))::gnomon.scoped_hash])"
            ),
        ]
    };
    for role in [USER, WORKER] {
        for scope in ["support", "billing"] {
            for sql in forgeries(scope) {
                // As the caller's own statement, and from a trigger of the
                // caller's own on a temporary table, which every role may
                // create.
                let through_a_trigger = format!(
                    "create temp table pulled (i int);
                     create function pg_temp.pull() returns trigger language plpgsql as $f$
                     begin
                       execute $q${sql}$q$;
                       return null;
                     end $f$;
                     create trigger pull after insert on pulled
                       for each statement execute function pg_temp.pull();
                     insert into pulled values (1);"
                );
                for attempt in [sql.clone(), through_a_trigger] {
                    let mut client = w.db.login().await;
                    let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
                    assert_refused(
                        tx.batch_execute(&attempt).await,
                        &format!("{role}: {attempt}"),
                    );
                }
            }
        }
        // No caller can call a trigger function, or attach it to a table of
        // its own.
        for function in SEARCH_INDEX_FUNCTIONS {
            for sql in [
                format!(
                    "create temp table pulled (i int);
                     create trigger pull after insert on pulled referencing new table as changed
                       for each statement execute function {function};"
                ),
                format!(
                    "create trigger pull after insert on gnomon.search_token
                       for each statement execute function {function};"
                ),
                format!(
                    "create trigger pull after insert on gnomon.search_text
                       for each statement execute function {function};"
                ),
            ] {
                let mut client = w.db.login().await;
                let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
                assert_refused(tx.batch_execute(&sql).await, &format!("{role}: {sql}"));
            }
        }
    }
    assert_eq!(support::erasure::rows_of(&admin, &tables).await, before);
}

#[tokio::test]
async fn the_search_index_functions_are_definers_no_role_may_execute_and_callers_hold_only_select()
{
    let w = world().await;
    let admin = w.db.admin().await;
    for function in SEARCH_INDEX_FUNCTIONS {
        let row = admin
            .query_typed(
                &format!(
                    "select p.prosecdef, p.proowner::regrole::text,
                            array(select coalesce(nullif(a.grantee, 0)::regrole::text, 'public')
                                  from aclexplode(coalesce(p.proacl, acldefault('f', p.proowner))) a
                                  where a.grantee <> p.proowner)
                     from pg_proc p where p.oid = '{function}'::regprocedure"
                ),
                &[],
            )
            .await
            .unwrap();
        let (definer, owner, grantees): (bool, String, Vec<String>) =
            (row[0].get(0), row[0].get(1), row[0].get(2));
        assert!(definer, "{function} is a definer");
        assert_eq!(owner, "gnomon_definer", "owner of {function}");
        assert_eq!(grantees, Vec::<String>::new(), "who may execute {function}");
    }
    // The one function that did all four jobs is gone, and each trigger that
    // calls a function of the definer calls the one of its job.
    let old: Option<String> = admin
        .query_typed(
            "select to_regprocedure('gnomon.maintain_search_index()')::text",
            &[],
        )
        .await
        .unwrap()[0]
        .get(0);
    assert_eq!(old, None, "the function of all four jobs");
    let mut triggers: Vec<(String, String, String)> = admin
        .query_typed(
            "select c.relname::text, t.tgname::text,
                    p.pronamespace::regnamespace::text || '.' || p.proname || '()'
             from pg_trigger t join pg_proc p on p.oid = t.tgfoid
             join pg_class c on c.oid = t.tgrelid
             where not t.tgisinternal and p.proowner = 'gnomon_definer'::regrole",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    triggers.sort();
    let mut expected: Vec<(String, String, String)> = SEARCH_INDEX_TRIGGERS
        .iter()
        .map(|(table, trigger, function)| {
            (
                (*table).to_owned(),
                (*trigger).to_owned(),
                (*function).to_owned(),
            )
        })
        .collect();
    expected.sort();
    assert_eq!(triggers, expected);
    for role in [USER, WORKER, support::LOGIN_ROLE] {
        for table in SEARCH_TABLES {
            let privileges: Vec<String> = admin
                .query_typed(
                    "select p from unnest(array['SELECT', 'INSERT', 'UPDATE', 'DELETE',
                                              'TRUNCATE', 'REFERENCES', 'TRIGGER', 'MAINTAIN']) p
                     where has_table_privilege($1, ('gnomon.' || $2)::regclass, p)",
                    &[(&role, Type::TEXT), (table, Type::TEXT)],
                )
                .await
                .unwrap()
                .iter()
                .map(|r| r.get(0))
                .collect();
            let expected: Vec<String> = if role == support::LOGIN_ROLE {
                vec![]
            } else {
                vec!["SELECT".into()]
            };
            assert_eq!(privileges, expected, "{role} on gnomon.{table}");
        }
    }
}

/// The full vectors of vector Search, and the search texts, which hold their
/// bits (ADR-0010).
const EMBEDDING_TABLES: &[&str] = &["embedding", "search_text"];

/// `searchable_world()` with an embedding stored for every text, as each
/// Scope's worker, and a Node named "twin" in Tenant 1's `support` and
/// `billing` Scopes. Only billing's twin is embedded.
struct EmbeddedWorld {
    w: World,
    /// The hash of "twin", and of the names of Tenant 1's Nodes in `support`
    /// and `billing`, "zebra support" and "zebra billing".
    twin_hash: String,
    support_hash: String,
    billing_hash: String,
}

async fn embedded_world() -> EmbeddedWorld {
    let w = searchable_world().await;
    let store = Store::connect(&w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let worker = |tenant: Uuid, scope: &str| {
        store.as_worker(TenantId(tenant), Scope::new(scope.to_owned()), None)
    };
    for (tenant, scope) in [(w.t1, "support"), (w.t1, "billing"), (w.t2, "support")] {
        embed_gaps(&worker(tenant, scope), Some(TenantId(tenant)), scope, 18).await;
    }
    for (scope, episode) in [("support", w.t1_support), ("billing", w.t1_billing)] {
        worker(w.t1, scope)
            .create_node(
                &gnomon::NewNode {
                    tenant: Some(TenantId(w.t1)),
                    scope: Scope::new(scope),
                    kind: gnomon::ROOT_NODE_KIND.into(),
                },
                &gnomon::Patch::new(
                    EpisodeId(episode),
                    gnomon::ValidTime::UNKNOWN,
                    support::erasure::values(json!({ "name": "twin" })),
                ),
            )
            .await
            .unwrap();
    }
    embed_gaps(
        &worker(w.t1, "billing"),
        Some(TenantId(w.t1)),
        "billing",
        19,
    )
    .await;
    EmbeddedWorld {
        twin_hash: sha256(&w.db, "twin").await,
        support_hash: sha256(&w.db, "zebra support").await,
        billing_hash: sha256(&w.db, "zebra billing").await,
        w,
    }
}

/// SHA-256 of the UTF-8 bytes of `text` in hex, without the Store's function.
async fn sha256(db: &TestDb, text: &str) -> String {
    db.admin()
        .await
        .query_typed(
            "select encode(sha256(convert_to($1, 'UTF8')), 'hex')",
            &[(&text, Type::TEXT)],
        )
        .await
        .unwrap()[0]
        .get(0)
}

async fn embedding_rows(db: &TestDb) -> Vec<String> {
    let tables: Vec<String> = EMBEDDING_TABLES.iter().map(|t| t.to_string()).collect();
    support::erasure::rows_of(&db.admin().await, &tables).await
}

/// A unit vector of the embedding dimension, as SQL text.
fn sql_vector() -> String {
    let v = support::vectors::Rng::new(5).unit();
    format!(
        "array[{}]::real[]",
        v.iter()
            .map(|x| x.to_string())
            .collect::<Vec<_>>()
            .join(",")
    )
}

#[tokio::test]
async fn a_caller_reads_only_its_own_tenants_and_scopes_embeddings() {
    let ew = embedded_world().await;
    let w = &ew.w;
    let query = sql_vector();
    for role in [USER, WORKER] {
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
        for table in EMBEDDING_TABLES {
            let seen: Vec<(Uuid, String)> = tx
                .query_typed(
                    &format!("select distinct tenant_id, scope from gnomon.{table}"),
                    &[],
                )
                .await
                .unwrap()
                .iter()
                .map(|r| (r.get(0), r.get(1)))
                .collect();
            assert_eq!(
                seen,
                vec![(w.t1, "support".to_owned())],
                "{role} read gnomon.{table}"
            );
        }
        // Search finds only the caller's own Scope, and nothing when it
        // names the other Tenant.
        let at: jiff::Timestamp = "2024-06-01T00:00:00Z".parse().unwrap();
        for (tenant, expected) in [(w.t1, vec!["support".to_owned()]), (w.t2, vec![])] {
            let scopes: Vec<String> = tx
                .query_typed(
                    &format!(
                        "select distinct scope from gnomon.search_vector($1, {query}, $2, null, 400)"
                    ),
                    &[(&tenant, Type::UUID), (&at, Type::TIMESTAMPTZ)],
                )
                .await
                .unwrap()
                .iter()
                .map(|r| r.get(0))
                .collect();
            assert_eq!(scopes, expected, "{role} searched {tenant}");
        }
    }
}

/// Fails unless `result` is a refusal: a privilege or RLS refusal, the
/// Store's refusal of an invalid write, or a foreign key.
fn assert_refused_write(result: Result<impl std::fmt::Debug, tokio_postgres::Error>, what: &str) {
    match result {
        Err(e) => assert!(
            [
                SqlState::INSUFFICIENT_PRIVILEGE,
                SqlState::from_code(gnomon::INVALID_WRITE),
                SqlState::FOREIGN_KEY_VIOLATION,
            ]
            .iter()
            .any(|c| e.code() == Some(c)),
            "{what}: expected a refusal, got {e:?}"
        ),
        Ok(v) => panic!("{what} was allowed: {v:?}"),
    }
}

#[tokio::test]
async fn a_caller_cannot_write_an_embedding_of_another_tenant_or_scope_or_attach_another_scopes_text()
 {
    let ew = embedded_world().await;
    let w = &ew.w;
    let before = embedding_rows(&w.db).await;
    let (t1, t2) = (w.t1, w.t2);
    let (twin, own, billing) = (&ew.twin_hash, &ew.support_hash, &ew.billing_hash);
    let v = sql_vector();
    // A text of another Scope, which the caller's own Scope has too or not,
    // another Tenant, no Tenant and no Scope, and a text only another Scope
    // has, through the Store's function. Callers write nothing directly
    // (#81).
    let attempts = [
        format!("select gnomon.store_embedding('{t1}', 'billing', '{twin}', {v})"),
        format!("select gnomon.store_embedding('{t1}', 'billing', '{billing}', {v})"),
        format!("select gnomon.store_embedding('{t2}', 'support', '{own}', {v})"),
        format!("select gnomon.store_embedding(null, 'support', '{own}', {v})"),
        format!("select gnomon.store_embedding('{t1}', null, '{own}', {v})"),
        format!("select gnomon.store_embedding('{t1}', 'support', null, {v})"),
        format!("select gnomon.store_embedding('{t1}', 'support', '{billing}', {v})"),
    ];
    for role in [USER, WORKER] {
        for sql in &attempts {
            let mut client = w.db.login().await;
            let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
            assert_refused_write(tx.batch_execute(sql).await, &format!("{role}: {sql}"));
        }
    }
    assert_eq!(embedding_rows(&w.db).await, before);
}

#[tokio::test]
async fn the_writer_updates_only_the_bits_which_come_from_the_stored_vector_of_the_rows_own_scope()
{
    // As the writer role itself, past `gnomon.store_embedding`: the caller
    // sees both Scopes, and "twin" has a vector in billing alone.
    let ew = embedded_world().await;
    let w = &ew.w;
    let mut client = w.db.admin().await;
    let (twin, own) = (&ew.twin_hash, &ew.support_hash);
    let dim = support::vectors::DIM;
    let refused = async |client: &mut Client, sql: &str| {
        let tx = as_writer(client, &claims(w.t1, &["support", "billing"])).await;
        assert_refused_write(tx.batch_execute(sql).await, sql);
    };
    // The vector of the row's own Scope is missing. A call of the Store meets
    // that only when another transaction has just deleted the vector, so the
    // refusal is a serialization failure, which the Store runs again.
    let unchanged = embedding_rows(&w.db).await;
    let tx = as_writer(&mut client, &claims(w.t1, &["support", "billing"])).await;
    let e = tx
        .batch_execute(&format!(
            "update gnomon.search_text set q = repeat('1', {dim})::bit({dim})
             where scope = 'support' and text_hash = '{twin}'"
        ))
        .await
        .expect_err("a vector of another Scope was attached");
    assert_eq!(
        e.code(),
        Some(&SqlState::T_R_SERIALIZATION_FAILURE),
        "{e:?}"
    );
    drop(tx);
    assert_eq!(embedding_rows(&w.db).await, unchanged);
    for column in [
        "text_hash = repeat('ab', 32)",
        "recorded_to = 'infinity'",
        "valid_from = '-infinity'",
        "words = 1",
        "scope = 'billing'",
    ] {
        refused(
            &mut client,
            &format!("update gnomon.search_text set {column}"),
        )
        .await;
    }
    refused(&mut client, "delete from gnomon.search_text").await;
    refused(&mut client, "delete from gnomon.embedding").await;
    refused(&mut client, "update gnomon.embedding set scope = 'support'").await;

    // Whatever bits it supplies, the row keeps those of its stored vector.
    let before = embedding_rows(&w.db).await;
    let tx = as_writer(&mut client, &claims(w.t1, &["support", "billing"])).await;
    let updated = tx
        .execute_typed(
            &format!(
                "update gnomon.search_text set q = repeat('1', {dim})::bit({dim})
                 where scope = 'support' and text_hash = $1"
            ),
            &[(own, Type::TEXT)],
        )
        .await
        .unwrap();
    assert_eq!(updated, 1);
    tx.commit().await.unwrap();
    assert_eq!(embedding_rows(&w.db).await, before);
}

#[tokio::test]
async fn a_transaction_that_changes_its_claims_commits_no_vector_its_commit_cannot_check() {
    // At commit the search index trigger deletes a vector that nothing uses
    // any more, when the transaction stored it or replaced a text of its own
    // that used it. It reads under the claims then, so claims that no longer
    // show the Scope must fail the commit and not skip the check.
    let ew = embedded_world().await;
    let w = &ew.w;
    let before = embedding_rows(&w.db).await;
    let store = format!(
        "select gnomon.store_embedding('{}', 'support', '{}', {})",
        w.t1,
        ew.twin_hash,
        sql_vector()
    );
    let replace = format!(
        "do $$ declare n uuid := gnomon.create_node('{t1}', 'support', '{kind}'); begin
           perform gnomon.write_node('{t1}', n, '{episode}', null, 'unknown', null, 'unknown',
                                     '{{\"name\": \"zebra support\"}}', null);
           perform gnomon.write_node('{t1}', n, '{episode}', null, 'unknown', null, 'unknown',
                                     '{{\"name\": \"replaced\"}}', null);
         end $$",
        t1 = w.t1,
        kind = gnomon::ROOT_NODE_KIND,
        episode = w.t1_support,
    );
    for role in [USER, WORKER] {
        for statement in [&store, &replace] {
            for later in [
                claims(w.t1, &["billing"]),
                claims(w.t1, &[]),
                claims(w.t2, &["support"]),
            ] {
                let mut client = w.db.login().await;
                let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
                tx.batch_execute(statement).await.unwrap();
                tx.query_typed(
                    "select set_config('request.jwt.claims', $1, true)",
                    &[(&later, Type::TEXT)],
                )
                .await
                .unwrap();
                assert_refused(
                    tx.commit().await,
                    &format!("{role} with {later}: {statement}"),
                );
            }
        }
    }
    assert_eq!(embedding_rows(&w.db).await, before);
}

/// One trigger of the three commit-time cleanups that refuse a changed Tenant
/// claim (ADR-0056), with the role that may fire it by a delete or a write, and
/// the SQL that fires it from a row the test made.
/// Each trigger is fired alone: the test turns off the other triggers of the
/// three in its own transaction, so a missing check cannot hide behind
/// another cleanup's refusal.
struct CleanupDriver {
    function: &'static str,
    /// What the refusal's message calls the cleanup.
    cleanup: &'static str,
    table: &'static str,
    trigger: &'static str,
    role: &'static str,
    /// Run as `role` under the Tenant's claims before the claims change.
    fire: String,
}

/// The functions of deferred triggers that follow another rule than the check
/// of a changed Tenant claim (ADR-0056), by function. The vector cleanup keeps
/// its own, stricter rule: it must see the Scope of a full vector to check it,
/// so it refuses a change of either claim
/// (`a_transaction_that_changes_its_claims_commits_no_vector_its_commit_cannot_check`).
/// The other two are invoker checks that guard against a concurrent write and
/// not against a caller. A commit check read under the caller's claims can be
/// passed by changing them, and ADR-0024 says so.
const COMMIT_TRIGGERS_WITH_OTHER_RULES: &[&str] = &[
    "gnomon.delete_unused_vector()",
    "gnomon.write_of_retracted_episode_check()",
    "gnomon.community_member_exclusive()",
];

/// The tables whose rows the three cleanups and the rows that fire them touch.
const CLEANUP_TABLES: &[&str] = &[
    "episode",
    "node",
    "edge",
    "version",
    "search_text",
    "search_token",
    "search_token_frequency",
    "search_scope_length",
    "search_count_delta",
    "node_name",
    "gap_failure",
    "maintain_request",
];

/// What the refusal of a changed Tenant claim says, before it names the
/// cleanup.
const TENANT_CLAIM_REFUSAL: &str = "a transaction whose Tenant claim at commit is not the Tenant \
                                    of the rows it changed cannot commit, because ";

struct CleanupWorld {
    w: World,
    drivers: Vec<CleanupDriver>,
}

/// A searchable world and, in Tenant one's `support`, the rows that fire each
/// cleanup: an Episode, a Node and an Edge that nothing cites, a search text
/// that has a text hash, and the name row of the Node `searchable_world` made.
/// The search text's hash and the name's each have a recorded gap failure.
async fn cleanup_world() -> CleanupWorld {
    let w = searchable_world().await;
    let store = Store::connect(&w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let EpisodeId(episode) = store
        .as_worker(TenantId(w.t1), Scope::new("support"), None)
        .record_episode(&NewEpisode {
            tenant: Some(TenantId(w.t1)),
            scope: Scope::new("support"),
            content: "an Episode that nothing cites".to_owned(),
            reference_time: "2024-01-01T00:00:00Z".parse().unwrap(),
            authority: None,
        })
        .await
        .unwrap();
    let mut client = w.db.login().await;
    let tx = as_caller(&mut client, WORKER, &claims(w.t1, &["support"])).await;
    let t1 = w.t1;
    let mut made = Vec::new();
    for _ in 0..3 {
        made.push(
            tx.query_typed(
                "select gnomon.create_node($1, 'support', 'node')",
                &[(&t1, Type::UUID)],
            )
            .await
            .unwrap()[0]
                .get::<_, Uuid>(0),
        );
    }
    let edge: Uuid = tx
        .query_typed(
            "select gnomon.create_edge($1, 'support', 'edge', $2, $3)",
            &[
                (&t1, Type::UUID),
                (&made[1], Type::UUID),
                (&made[2], Type::UUID),
            ],
        )
        .await
        .unwrap()[0]
        .get(0);
    tx.commit().await.unwrap();
    // A search text that has a hash, as a Sentence's has, so that the trigger
    // that forgets a failure fires on its delete.
    w.db.admin()
        .await
        .batch_execute(&format!(
            "update gnomon.search_text set text_hash = repeat('ab', 32)
             where tenant_id = '{t1}' and scope = 'support';
             insert into gnomon.gap_failure (tenant_id, scope, text_hash, error_code)
             select distinct tenant_id, scope, text_hash, 'refused'
             from (select tenant_id, scope, text_hash from gnomon.search_text
                   union all
                   select tenant_id, scope, text_hash from gnomon.node_name) x
             where tenant_id = '{t1}' and scope = 'support'"
        ))
        .await
        .unwrap();
    let drivers = vec![
        CleanupDriver {
            function: "gnomon.apply_search_count_delta()",
            cleanup: "the count apply",
            table: "search_count_delta",
            trigger: "search_count_delta_apply",
            role: USER,
            fire: format!(
                "do $$ declare n uuid := gnomon.create_node('{t1}', 'support', '{kind}'); begin
                   perform gnomon.write_node('{t1}', n, '{ep}', null, 'unknown', null, 'unknown',
                                             '{{\"name\": \"zebra cleanup\"}}', null);
                 end $$",
                kind = gnomon::ROOT_NODE_KIND,
                ep = w.t1_support,
            ),
        },
        CleanupDriver {
            function: "gnomon.forget_gap_failure()",
            cleanup: "the forgetting of a gap failure",
            table: "search_text",
            trigger: "search_text_forget_failure",
            role: "gnomon_definer",
            fire: format!(
                "delete from gnomon.search_text where tenant_id = '{t1}' and scope = 'support'"
            ),
        },
        CleanupDriver {
            function: "gnomon.forget_gap_failure()",
            cleanup: "the forgetting of a gap failure",
            table: "node_name",
            trigger: "node_name_forget_failure",
            role: "gnomon_definer",
            fire: format!(
                "delete from gnomon.node_name where tenant_id = '{t1}' and scope = 'support'"
            ),
        },
        CleanupDriver {
            function: "gnomon.request_maintain_after_erasure()",
            cleanup: "the request for a run of maintain",
            table: "episode",
            trigger: "episode_request_maintain",
            role: "gnomon_eraser",
            fire: format!(
                "delete from gnomon.episode where tenant_id = '{t1}' and id = '{episode}'"
            ),
        },
        CleanupDriver {
            function: "gnomon.request_maintain_after_erasure()",
            cleanup: "the request for a run of maintain",
            table: "node",
            trigger: "node_request_maintain",
            role: "gnomon_eraser",
            fire: format!(
                "delete from gnomon.node where tenant_id = '{t1}' and id = '{}'",
                made[0]
            ),
        },
        CleanupDriver {
            function: "gnomon.request_maintain_after_erasure()",
            cleanup: "the request for a run of maintain",
            table: "edge",
            trigger: "edge_request_maintain",
            role: "gnomon_eraser",
            fire: format!("delete from gnomon.edge where tenant_id = '{t1}' and id = '{edge}'"),
        },
    ];
    CleanupWorld { w, drivers }
}

/// One transaction as the superuser that turns off every cleanup trigger but
/// the driver's, becomes the driver's role under `before`, fires the trigger,
/// sets `after` and commits. The batch's own `begin` and `commit` keep the
/// refusal at the commit.
async fn fire_cleanup(
    admin: &Client,
    driver: &CleanupDriver,
    all: &[CleanupDriver],
    before: &str,
    after: &str,
) -> Result<(), tokio_postgres::Error> {
    // A commit keeps what it turned off, so the driver's own is turned on.
    let others: String = all
        .iter()
        .map(|d| {
            let state = if d.trigger == driver.trigger {
                "enable"
            } else {
                "disable"
            };
            format!(
                "alter table gnomon.{} {state} trigger {};",
                d.table, d.trigger
            )
        })
        .collect();
    admin
        .batch_execute(&format!(
            "begin;
             {others}
             set local role {role};
             select set_config('request.jwt.claims', '{before}', true);
             {fire};
             select set_config('request.jwt.claims', '{after}', true);
             commit;",
            role = driver.role,
            fire = driver.fire,
        ))
        .await
}

/// Every constraint trigger in the catalog that can run at commit, as its
/// table, its name, the function it calls and that function's definition. A
/// caller can defer one that is initially immediate, with `set constraints`.
async fn deferred_triggers(admin: &Client) -> Vec<(String, String, String, String)> {
    admin
        .query_typed(
            "select c.relname::text, t.tgname::text,
                    p.pronamespace::regnamespace::text || '.' || p.proname || '()',
                    pg_get_functiondef(p.oid)
             from pg_trigger t join pg_proc p on p.oid = t.tgfoid
             join pg_class c on c.oid = t.tgrelid
             where not t.tgisinternal and t.tgdeferrable
             order by 1, 2",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
        .collect()
}

#[tokio::test]
async fn each_deferred_cleanup_trigger_calls_the_tenant_check_or_is_named_as_following_another_rule()
 {
    // ADR-0056. A commit-time cleanup that lacks the check fails here: the
    // test lists the deferred triggers from the catalog, and each function
    // they call either calls the check, or is named with the reason it
    // follows another rule, or fails the test.
    let c = cleanup_world().await;
    let admin = c.w.db.admin().await;
    let listed = deferred_triggers(&admin).await;
    let mut cleanups = Vec::new();
    for (table, trigger, function, definition) in &listed {
        if COMMIT_TRIGGERS_WITH_OTHER_RULES.contains(&function.as_str()) {
            continue;
        }
        // As a statement, so that a comment that names the check is not one.
        assert!(
            definition.lines().any(|l| l
                .trim_start()
                .starts_with("perform gnomon.refuse_changed_tenant(")),
            "{function}, the function of {trigger}, is a commit-time cleanup that does not call \
             the check of a changed Tenant claim. Add the check, or name the function in \
             COMMIT_TRIGGERS_WITH_OTHER_RULES with the reason it follows another rule."
        );
        cleanups.push((table.clone(), trigger.clone()));
    }
    // Every cleanup trigger has a driver in this suite, and every driver is a
    // listed trigger, so a new or a renamed one fails here.
    let mut drivers: Vec<(String, String)> = c
        .drivers
        .iter()
        .map(|d| (d.table.to_owned(), d.trigger.to_owned()))
        .collect();
    drivers.sort();
    cleanups.sort();
    assert_eq!(
        cleanups, drivers,
        "the cleanup triggers, and the triggers this suite fires"
    );
    // The vector cleanup and the two invoker checks are the only others.
    let mut others: Vec<&str> = listed
        .iter()
        .map(|(_, _, f, _)| f.as_str())
        .filter(|f| COMMIT_TRIGGERS_WITH_OTHER_RULES.contains(f))
        .collect();
    others.sort();
    others.dedup();
    let mut expected = COMMIT_TRIGGERS_WITH_OTHER_RULES.to_vec();
    expected.sort();
    assert_eq!(
        others, expected,
        "a function of COMMIT_TRIGGERS_WITH_OTHER_RULES has no deferred trigger"
    );
}

#[tokio::test]
async fn each_deferred_cleanup_trigger_refuses_a_changed_tenant_claim_and_leaves_no_work_half_done()
{
    // ADR-0056. The three cleanups read their rows under the claims at commit.
    // A caller that changes the Tenant claim after its write would make row
    // security hide every row they need, and the commit would succeed with the
    // work undone. Each refuses, and the transaction rolls back. The test
    // fires each trigger the catalog lists, but those of the functions that
    // follow another rule.
    let c = cleanup_world().await;
    let w = &c.w;
    let admin = w.db.admin().await;
    let tables: Vec<String> = CLEANUP_TABLES.iter().map(|t| t.to_string()).collect();
    let before = support::erasure::rows_of(&admin, &tables).await;
    let mut fired = 0;
    for (table, trigger, function, _) in deferred_triggers(&admin).await {
        if COMMIT_TRIGGERS_WITH_OTHER_RULES.contains(&function.as_str()) {
            continue;
        }
        let driver = c
            .drivers
            .iter()
            .find(|d| d.table == table && d.trigger == trigger)
            .unwrap_or_else(|| {
                panic!("{trigger} on {table} calls {function}, and no driver of this test fires it")
            });
        assert_eq!(driver.function, function, "the function of {trigger}");
        for later in [
            // Another Tenant, with this Scope and with none.
            claims(w.t2, &["support"]),
            claims(w.t2, &[]),
            // A claim that binds no Tenant hides every row of a multi-tenant
            // deployment, as another Tenant's claim does.
            json!({ "role": "authenticated", "app_metadata": { "scopes": ["support"] } })
                .to_string(),
        ] {
            let r = fire_cleanup(
                &admin,
                driver,
                &c.drivers,
                &claims(w.t1, &["support"]),
                &later,
            )
            .await;
            // The refusal is the cleanup's own, and names it.
            let e = r.expect_err(&format!("{trigger} on {table} committed with {later}"));
            assert_eq!(
                e.code(),
                Some(&SqlState::INSUFFICIENT_PRIVILEGE),
                "{trigger} on {table} with {later}: {e:?}"
            );
            let message = e.as_db_error().map(|d| d.message()).unwrap_or_default();
            assert!(
                message.starts_with(&format!("{TENANT_CLAIM_REFUSAL}{},", driver.cleanup)),
                "{trigger} on {table} with {later}: {message}"
            );
            assert_eq!(
                support::erasure::rows_of(&admin, &tables).await,
                before,
                "{trigger} on {table} left changed rows after its refusal"
            );
        }
        fired += 1;
    }
    assert_eq!(fired, c.drivers.len(), "triggers fired");
}

#[tokio::test]
async fn a_delete_by_hand_with_no_tenant_claim_is_refused_at_commit() {
    // ADR-0056. In a multi-tenant deployment a superuser that sets no claims
    // deletes past row security, but the cleanups run as `gnomon_eraser` and
    // would see no row, as with another Tenant's claim.
    let c = cleanup_world().await;
    let admin = c.w.db.admin().await;
    let tables: Vec<String> = CLEANUP_TABLES.iter().map(|t| t.to_string()).collect();
    let before = support::erasure::rows_of(&admin, &tables).await;
    for table in ["node_name", "episode", "node", "edge"] {
        let driver = c.drivers.iter().find(|d| d.table == table).unwrap();
        let by_hand = CleanupDriver {
            role: "none",
            fire: driver.fire.clone(),
            ..*driver
        };
        let e = fire_cleanup(&admin, &by_hand, &c.drivers, "", "")
            .await
            .expect_err(&format!("a delete from {table} with no claims committed"));
        assert_eq!(
            e.code(),
            Some(&SqlState::INSUFFICIENT_PRIVILEGE),
            "{table}: {e:?}"
        );
        let message = e.as_db_error().map(|d| d.message()).unwrap_or_default();
        assert!(
            message.starts_with(&format!("{TENANT_CLAIM_REFUSAL}{},", driver.cleanup)),
            "{table}: {message}"
        );
        assert_eq!(
            support::erasure::rows_of(&admin, &tables).await,
            before,
            "the refused delete from {table} left changed rows"
        );
    }
}

#[tokio::test]
async fn a_commit_time_cleanup_still_commits_and_does_its_work_after_a_change_of_the_scope_claim_alone()
 {
    // #75 and ADR-0056: the policies these three run under do not test
    // Scope, so a transaction that changes its Scopes before commit commits
    // on purpose, and the cleanup finishes its work.
    let c = cleanup_world().await;
    let w = &c.w;
    let admin = w.db.admin().await;
    let tables: Vec<String> = CLEANUP_TABLES.iter().map(|t| t.to_string()).collect();
    let scope_only = [claims(w.t1, &["billing"]), claims(w.t1, &[])];
    // The failures recorded for the hash of a text of this kind, and the runs
    // of `maintain` asked for, in the Scope.
    let failures = async |table: &str| -> i64 {
        // The name rows go with their hashes, so the search texts' one hash
        // tells the two apart.
        let of = if table == "search_text" { "=" } else { "<>" };
        admin
            .query_typed(
                &format!(
                    "select count(*) from gnomon.gap_failure
                     where tenant_id = $1 and scope = 'support'
                       and text_hash {of} repeat('ab', 32)"
                ),
                &[(&w.t1, Type::UUID)],
            )
            .await
            .unwrap()[0]
            .get(0)
    };
    let requests = async || -> i64 {
        admin
            .query_typed(
                "select coalesce(max(request_seq), 0) from gnomon.maintain_request
                 where tenant_id = $1 and scope = 'support'",
                &[(&w.t1, Type::UUID)],
            )
            .await
            .unwrap()[0]
            .get(0)
    };
    for (i, driver) in c.drivers.iter().enumerate() {
        let before = support::erasure::rows_of(&admin, &tables).await;
        let asked = requests().await;
        let forgets = driver.function == "gnomon.forget_gap_failure()";
        if forgets {
            assert_eq!(failures(driver.table).await, 1, "{}", driver.trigger);
        }
        let later = &scope_only[i % scope_only.len()];
        fire_cleanup(
            &admin,
            driver,
            &c.drivers,
            &claims(w.t1, &["support"]),
            later,
        )
        .await
        .unwrap_or_else(|e| panic!("{} with {later}: {e:?}", driver.trigger));
        assert_ne!(
            support::erasure::rows_of(&admin, &tables).await,
            before,
            "{} changed nothing with {later}",
            driver.trigger
        );
        if driver.trigger == "search_count_delta_apply" {
            let counted: (i64, i64) = {
                let r = admin
                    .query_typed(
                        "select (select count(*) from gnomon.search_count_delta),
                                (select coalesce(sum(versions), 0)::bigint
                                 from gnomon.search_scope_length
                                 where tenant_id = $1 and scope = 'support')",
                        &[(&w.t1, Type::UUID)],
                    )
                    .await
                    .unwrap();
                (r[0].get(0), r[0].get(1))
            };
            // The change went into the Scope's counts: the Node of
            // `searchable_world` and the one this driver wrote.
            assert_eq!(counted, (0, 2), "the count apply after {later}");
        }
        if driver.function == "gnomon.request_maintain_after_erasure()" {
            // The Scope still holds Nodes, so each commit asked for a run.
            assert_eq!(
                requests().await,
                asked + 1,
                "{} after {later}",
                driver.trigger
            );
        }
        if forgets {
            assert_eq!(
                failures(driver.table).await,
                0,
                "{} after {later}",
                driver.trigger
            );
        }
    }
}

#[tokio::test]
async fn callers_hold_only_select_on_the_search_text_tables_and_each_gnomon_role_only_what_it_needs()
 {
    let w = world().await;
    let admin = w.db.admin().await;
    for role in [
        USER,
        WORKER,
        support::LOGIN_ROLE,
        "gnomon_writer",
        "gnomon_definer",
        "gnomon_eraser",
    ] {
        for table in SEARCH_TEXT_TABLES {
            let privileges: Vec<String> = admin
                .query_typed(
                    "select p from unnest(array['SELECT', 'INSERT', 'UPDATE', 'DELETE',
                                              'TRUNCATE', 'REFERENCES', 'TRIGGER', 'MAINTAIN']) p
                     where has_table_privilege($1, ('gnomon.' || $2)::regclass, p)
                     union all
                     select 'UPDATE (' || a.attname || ')'
                     from pg_attribute a
                     where a.attrelid = ('gnomon.' || $2)::regclass and a.attnum > 0
                       and not a.attisdropped
                       and has_column_privilege($1, a.attrelid, a.attnum, 'UPDATE')",
                    &[(&role, Type::TEXT), (table, Type::TEXT)],
                )
                .await
                .unwrap()
                .iter()
                .map(|r| r.get(0))
                .collect();
            let expected: Vec<&str> = match (role, *table) {
                (r, _) if r == support::LOGIN_ROLE => vec![],
                ("gnomon_eraser", _) | ("gnomon_definer", "embedding") => {
                    vec!["SELECT", "DELETE"]
                }
                ("gnomon_definer", _) => vec!["SELECT", "INSERT", "DELETE"],
                ("gnomon_writer", "embedding") => vec!["SELECT", "INSERT"],
                ("gnomon_writer", "search_text") => vec!["SELECT", "UPDATE (q)"],
                ("gnomon_writer", _) => vec![],
                _ => vec!["SELECT"],
            };
            assert_eq!(privileges, expected, "{role} on gnomon.{table}");
        }
    }
    // Callers reach Search through its functions. No caller runs the trigger
    // functions, or those that write and delete the search rows.
    for function in [
        "gnomon.derive_bits()",
        "gnomon.delete_unused_vector()",
        "gnomon.apply_search_count_delta()",
        "gnomon.record_search_count_delta()",
        "gnomon.index_changed_search_texts()",
        "gnomon.index_search_text(uuid, text, uuid[], boolean)",
        "gnomon.delete_search_texts(uuid, uuid[])",
        "gnomon.embedding_in_use(uuid, text, text)",
        "gnomon.delete_unused_embeddings(uuid, gnomon.scoped_hash[])",
        "gnomon.refuse_changed_tenant(text, uuid)",
    ] {
        for role in [USER, WORKER] {
            let may: bool = admin
                .query_typed(
                    "select has_function_privilege($1, $2, 'EXECUTE')",
                    &[(&role, Type::TEXT), (&function, Type::TEXT)],
                )
                .await
                .unwrap()[0]
                .get(0);
            assert!(!may, "{role} may execute {function}");
        }
    }
    // The callers' only policy on each table is a read of their Tenant and
    // Scopes, which the writer shares where it writes, and only in a Scope it
    // may write. The definer reads and writes in the caller's Scopes, and
    // the eraser in every Scope of the Tenant.
    for table in SEARCH_TEXT_TABLES {
        let policies: Vec<(String, Vec<String>, String)> = admin
            .query_typed(
                "select policyname::text, array(select r::text from unnest(roles) r order by 1),
                        cmd::text
                 from pg_policies
                 where schemaname = 'gnomon' and tablename = $1 order by 1",
                &[(table, Type::TEXT)],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1), r.get(2)))
            .collect();
        let policy = |name: &str, roles: &[&str], command: &str| {
            (
                format!("{table}_{name}"),
                roles.iter().map(|r| r.to_string()).collect::<Vec<_>>(),
                command.to_owned(),
            )
        };
        let mut readers = vec!["authenticated", "gnomon_worker"];
        if *table != "search_token" {
            readers.push("gnomon_writer");
        }
        let mut expected = vec![
            policy("definer", &["gnomon_definer"], "ALL"),
            policy("eraser", &["gnomon_eraser"], "ALL"),
            policy("tenant_scope", &readers, "SELECT"),
        ];
        match *table {
            "embedding" => expected.push(policy("writer_insert", &["gnomon_writer"], "INSERT")),
            "search_text" => expected.push(policy("writer_update", &["gnomon_writer"], "UPDATE")),
            _ => {}
        }
        assert_eq!(policies, expected, "gnomon.{table}");
    }
}

#[tokio::test]
async fn vector_search_works_with_pgvector_in_a_schema_of_its_own_whatever_the_callers_search_path()
{
    // A deployment whose pgvector lives in a schema the caller roles cannot
    // reach, as Supabase keeps it in `extensions`, before the migrations.
    // The schema belongs to the role that applies the migrations, so the
    // migration can grant the caller roles USAGE on it.
    let db = TestDb::empty_with_login().await;
    let operator = db.operator().await;
    let migrator: String = operator
        .query_typed("select current_user::text", &[])
        .await
        .unwrap()[0]
        .get(0);
    db.admin()
        .await
        .batch_execute(&format!(
            "create schema vecs authorization {}; revoke all on schema vecs from public;
             create extension vector with schema vecs",
            support::quote_ident(&migrator)
        ))
        .await
        .unwrap();
    for (file, sql) in support::migration_files(support::DEFAULT_DIMENSION) {
        operator
            .batch_execute(&sql)
            .await
            .unwrap_or_else(|e| panic!("apply {file}: {e:?}"));
    }
    let store = Store::connect(&db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let t = TenantId(Uuid::new_v4());
    let caller = store.as_worker(t, Scope::new("support"), None);
    let episode = caller
        .record_episode(&NewEpisode {
            tenant: Some(t),
            scope: Scope::new("support"),
            content: "an Episode".into(),
            reference_time: "2024-01-01T00:00:00Z".parse().unwrap(),
            authority: None,
        })
        .await
        .unwrap();
    let (node, _) = caller
        .create_node(
            &gnomon::NewNode {
                tenant: Some(t),
                scope: Scope::new("support"),
                kind: gnomon::ROOT_NODE_KIND.into(),
            },
            &gnomon::Patch::new(
                episode,
                gnomon::ValidTime::UNKNOWN,
                support::erasure::values(json!({ "name": "Ada" })),
            ),
        )
        .await
        .unwrap();
    let as_of = gnomon::AsOf::current("2024-06-01T00:00:00Z".parse().unwrap());
    let version = caller.read_node(t, node, as_of).await.unwrap().unwrap();
    let embedding = support::vectors::Rng::new(1).unit();
    let hash = sha256(&db, "Ada").await;
    caller
        .store_embedding(t, &Scope::new("support"), &hash, &embedding)
        .await
        .unwrap();
    let found = support::branches::vector(&caller, t, &embedding, as_of, 5)
        .await
        .unwrap();
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].version, version.id);

    // A caller whose own search path leads to a schema of look-alikes
    // reaches the same functions: every name the functions use is qualified.
    let mut client = db.login().await;
    let tx = as_caller(
        &mut client,
        WORKER,
        &json!({ "role": "gnomon_worker", "app_metadata": { "tenant_id": t.0.to_string(), "scopes": ["support"] } })
            .to_string(),
    )
    .await;
    tx.batch_execute(
        "create function pg_temp.binary_quantize(real[]) returns bit language sql as $$ select B'1' $$;
         set local search_path = pg_temp, public",
    )
    .await
    .unwrap();
    let ids: Vec<Uuid> = tx
        .query_typed(
            "select id from gnomon.search_vector($1, $2, $3, null, 5)",
            &[
                (&t.0, Type::UUID),
                (&embedding, Type::FLOAT4_ARRAY),
                (&as_of.valid_at, Type::TIMESTAMPTZ),
            ],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(ids, vec![version.id.0]);

    // Resolution too. The search index trigger quantizes a name's full vector
    // as the definer role, and the caller's look-alike is not used.
    let names: Vec<String> = tx
        .query_typed(
            "select name from gnomon.resolve($1, 'ada', $2, null, 5)",
            &[(&t.0, Type::UUID), (&embedding, Type::FLOAT4_ARRAY)],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_eq!(names, vec!["Ada".to_owned()]);
    tx.commit().await.unwrap();
    let twin = caller
        .create_node(
            &gnomon::NewNode {
                tenant: Some(t),
                scope: Scope::new("support"),
                kind: gnomon::ROOT_NODE_KIND.into(),
            },
            &gnomon::Patch::new(
                episode,
                gnomon::ValidTime::UNKNOWN,
                support::erasure::values(json!({ "name": "Ada" })),
            ),
        )
        .await
        .unwrap()
        .0;
    let found = caller
        .resolve(t, &gnomon::Mention::embedding(&embedding), 5)
        .await
        .unwrap();
    assert_eq!(
        found.len(),
        2,
        "the twin's name took its bits from the stored full vector"
    );
    assert!(found.iter().any(|c| c.node == twin));
}

// Summaries and Communities (ADR-0009, ADR-0014, ADR-0015, `0003_reads_and_writes.sql`).
// Callers write them through invoker functions or directly, and every check
// is the tables' own: RLS, column grants, foreign keys that carry the Scope,
// and guard triggers. Only Erasure deletes committed rows, and its reach
// into a Scope the caller cannot see covers only the Summaries of a Node it
// listed.

/// The Graph fixture with a committed Summary of `n1` in support and one in
/// billing, a Summary of billing's Node in billing, and a Community of
/// support holding `n1`, each citing its own Scope's Episode.
struct Summarized {
    g: Graph,
    support_summary: Uuid,
    billing_summary: Uuid,
    billing_node_summary: Uuid,
    community: Uuid,
}

async fn summarized() -> Summarized {
    let g = graph().await;
    let store = Store::connect(&g.n.w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let t1 = TenantId(g.n.w.t1);
    let both = store.as_user(
        serde_json::from_value(json!({
            "role": "authenticated",
            "app_metadata": { "tenant_id": g.n.w.t1.to_string(), "scopes": ["support", "billing"] }
        }))
        .unwrap(),
    );
    let at: jiff::Timestamp = "2024-06-01T00:00:00Z".parse().unwrap();
    let summary = |scope: &str, node: Uuid, episode: Uuid, content: &str| gnomon::NewSummary {
        scope: Scope::new(scope),
        node: gnomon::NodeId(node),
        content: content.into(),
        as_of_valid: at,
        citations: vec![gnomon::DerivedCitation::of(EpisodeId(episode))],
    };
    let mut ids = Vec::new();
    for s in [
        summary("support", g.n.n1, g.n.w.t1_support, "n1 in support"),
        summary("billing", g.n.n1, g.n.w.t1_billing, "n1 in billing"),
        summary(
            "billing",
            g.billing_node,
            g.n.w.t1_billing,
            "billing's Node",
        ),
    ] {
        ids.push(both.write_summary(t1, &s).await.unwrap().0);
    }
    let community = both
        .write_community(
            t1,
            &gnomon::NewCommunity {
                scope: Scope::new("support"),
                replaces: vec![],
                inherits: None,
                members: vec![gnomon::NodeId(g.n.n1)],
                content: "n1 alone".into(),
                as_of_valid: at,
                citations: vec![gnomon::DerivedCitation::of(EpisodeId(g.n.w.t1_support))],
            },
        )
        .await
        .unwrap()
        .0;
    Summarized {
        support_summary: ids[0],
        billing_summary: ids[1],
        billing_node_summary: ids[2],
        community,
        g,
    }
}

/// Every row of the five tables, counted past RLS.
async fn summary_and_community_rows(db: &TestDb) -> Vec<i64> {
    let admin = db.admin().await;
    let mut counts = Vec::new();
    for t in [
        "summary",
        "summary_citation",
        "community",
        "community_member",
        "community_citation",
    ] {
        counts.push(
            admin
                .query_typed(&format!("select count(*) from gnomon.{t}"), &[])
                .await
                .unwrap()[0]
                .get(0),
        );
    }
    counts
}

#[tokio::test]
async fn no_function_commits_a_summary_or_community_without_a_citation_or_a_community_without_a_node()
 {
    // #75: a commit check that a Summary or Community is cited skipped a row
    // the claims at commit no longer showed. Callers now write only through
    // the functions, which refuse what has no Citation or no Node as they
    // run, so no check at commit is left to skip.
    let n = nodes().await;
    let t1 = n.w.t1;
    let before = summary_and_community_rows(&n.w.db).await;
    let summary = "select gnomon.write_summary($1, 'support', $2, 'prose', '2024-06-01', $3,
                     null, null)";
    let community = "select gnomon.write_community($1, 'support', '{}', null, $2, 'prose',
                       '2024-06-01', $3, null, null)";
    for role in [USER, WORKER] {
        for (sql, members, episodes, message) in [
            (
                summary,
                None,
                Some(vec![]),
                "a Summary or Community cites at least one Episode",
            ),
            (
                summary,
                None,
                None,
                "a Summary or Community cites at least one Episode",
            ),
            (
                community,
                Some(vec![n.n1]),
                Some(vec![]),
                "a Summary or Community cites at least one Episode",
            ),
            (
                community,
                Some(vec![]),
                Some(vec![n.w.t1_support]),
                "a Community holds at least one Node, and names each",
            ),
            (
                community,
                None,
                Some(vec![n.w.t1_support]),
                "a Community holds at least one Node, and names each",
            ),
        ] {
            let mut client = n.w.db.login().await;
            let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
            let r = if sql == summary {
                tx.query_typed(
                    sql,
                    &[
                        (&t1, Type::UUID),
                        (&n.n1, Type::UUID),
                        (&episodes, Type::UUID_ARRAY),
                    ],
                )
                .await
            } else {
                tx.query_typed(
                    sql,
                    &[
                        (&t1, Type::UUID),
                        (&members, Type::UUID_ARRAY),
                        (&episodes, Type::UUID_ARRAY),
                    ],
                )
                .await
            };
            assert_invalid_write(r, message);
        }
        // Written with its Citations and Nodes, then the claims change before
        // the commit: what commits is cited and holds its Node, and the
        // caller cannot delete either in between.
        let mut client = n.w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
        let s: Uuid = tx
            .query_typed(
                summary,
                &[
                    (&t1, Type::UUID),
                    (&n.n1, Type::UUID),
                    (&vec![n.w.t1_support], Type::UUID_ARRAY),
                ],
            )
            .await
            .unwrap()[0]
            .get(0);
        let k: Uuid = tx
            .query_typed(
                community,
                &[
                    (&t1, Type::UUID),
                    (&vec![n.n1], Type::UUID_ARRAY),
                    (&vec![n.w.t1_support], Type::UUID_ARRAY),
                ],
            )
            .await
            .unwrap()[0]
            .get(0);
        for sql in [
            "delete from gnomon.summary_citation",
            "delete from gnomon.community_citation",
            "delete from gnomon.community_member",
        ] {
            tx.batch_execute("savepoint attempt").await.unwrap();
            assert_refused(tx.batch_execute(sql).await, &format!("{role}: {sql}"));
            tx.batch_execute("rollback to savepoint attempt")
                .await
                .unwrap();
        }
        tx.query_typed(
            "select set_config('request.jwt.claims', $1, true)",
            &[(&claims(t1, &[]), Type::TEXT)],
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
        let held =
            n.w.db
                .admin()
                .await
                .query_typed(
                    "select (select count(*) from gnomon.summary_citation where summary_id = $1),
                        (select count(*) from gnomon.community_citation where community_id = $2),
                        (select count(*) from gnomon.community_member where community_id = $2)",
                    &[(&s, Type::UUID), (&k, Type::UUID)],
                )
                .await
                .unwrap();
        let counts: (i64, i64, i64) = (held[0].get(0), held[0].get(1), held[0].get(2));
        assert_eq!(counts, (1, 1, 1), "{role}");
    }
    // Each caller committed one row of each table and nothing more.
    let after = summary_and_community_rows(&n.w.db).await;
    let added: Vec<i64> = after.iter().zip(&before).map(|(a, b)| a - b).collect();
    assert_eq!(added, [2, 2, 2, 2, 2]);
}

#[tokio::test]
async fn a_caller_sees_and_writes_no_summary_or_community_of_another_tenant_or_scope() {
    let d = summarized().await;
    let w = &d.g.n.w;
    // Each caller sees the Summaries of its own Scopes, and reads only those
    // of n1 through the read function, which takes the Tenant it is given
    // and still reads under the caller's claims.
    let mut billing = vec![d.billing_summary, d.billing_node_summary];
    billing.sort();
    for (tenant, scopes, expected, of_n1) in [
        (w.t1, vec!["support"], vec![d.support_summary], 1),
        (w.t1, vec!["billing"], billing, 1),
        (w.t2, vec!["support", "billing"], vec![], 0),
    ] {
        for role in [USER, WORKER] {
            let mut client = w.db.login().await;
            let tx = as_caller(&mut client, role, &claims(tenant, &scopes)).await;
            let seen = visible_ids(&tx, "select id from gnomon.summary order by id", &[]).await;
            assert_eq!(seen, expected, "{role} of {scopes:?}");
            for t in [
                "summary_citation",
                "community",
                "community_member",
                "community_citation",
            ] {
                let n: i64 = tx
                    .query_typed(
                        &format!(
                            "select count(*) from gnomon.{t} where tenant_id <> $1 \
                             or not (scope = any($2))"
                        ),
                        &[(&tenant, Type::UUID), (&scopes, Type::TEXT_ARRAY)],
                    )
                    .await
                    .unwrap()[0]
                    .get(0);
                assert_eq!(
                    n, 0,
                    "{role} of {scopes:?} sees gnomon.{t} rows outside them"
                );
            }
            let read: i64 = tx
                .query_typed(
                    "select count(*) from gnomon.read_summaries($1, $2, '2025-01-01', null)",
                    &[(&w.t1, Type::UUID), (&d.g.n.n1, Type::UUID)],
                )
                .await
                .unwrap()[0]
                .get(0);
            assert_eq!(read, of_n1, "{role} of {scopes:?} reads n1's Summaries");
        }
    }

    // The write functions refuse another Tenant and a Scope the caller
    // cannot see.
    for (tenant, scope, what) in [
        (w.t2, "support", "another Tenant"),
        (w.t1, "billing", "a Scope it cannot see"),
    ] {
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, WORKER, &claims(w.t1, &["support"])).await;
        let r = tx
            .query_typed(
                "select gnomon.write_summary($1, $2, $3, 'forged', '2024-06-01', array[$4], null, null)",
                &[
                    (&tenant, Type::UUID),
                    (&scope, Type::TEXT),
                    (&d.g.n.n1, Type::UUID),
                    (&w.t1_support, Type::UUID),
                ],
            )
            .await;
        match r {
            Err(e) => assert!(
                e.code() == Some(&SqlState::INSUFFICIENT_PRIVILEGE)
                    || e.code().map(|c| c.code()) == Some(gnomon::INVALID_WRITE),
                "{what}: {e:?}"
            ),
            Ok(v) => panic!("a Summary was written in {what}: {v:?}"),
        }
    }
}

#[tokio::test]
async fn as_the_writer_role_a_summary_row_is_of_a_visible_node_and_its_citations_are_written_with_it()
 {
    // The guard triggers refuse what no write function inserts: each row in
    // a transaction of its own, rolled back.
    let d = summarized().await;
    let w = &d.g.n.w;
    let t1 = w.t1;
    let summary = "insert into gnomon.summary (tenant_id, scope, node_id, content, as_of_valid)
                   values ($1, $2, $3, 'forged', '2024-06-01') returning id";
    let community = "insert into gnomon.community (tenant_id, scope, content, as_of_valid)
                     values ($1, $2, 'forged', '2024-06-01') returning id";
    let cite = |table: &str, column: &str| {
        format!(
            "insert into gnomon.{table}
               (tenant_id, scope, {column}, episode_id, episode_reference_time, episode_recorded_at)
             select $1, $2, $3, e.id, e.reference_time, e.recorded_at
             from gnomon.episode e where e.tenant_id = $1 and e.id = $4"
        )
    };
    let mut client = w.db.admin().await;

    // A Summary of a Node the caller cannot see.
    let tx = as_writer(&mut client, &claims(t1, &["support"])).await;
    assert_invalid_write(
        tx.query_typed(
            summary,
            &[
                (&t1, Type::UUID),
                (&"support", Type::TEXT),
                (&d.g.billing_node, Type::UUID),
            ],
        )
        .await,
        &format!("Node {} is not visible to the caller", d.g.billing_node),
    );
    tx.rollback().await.unwrap();

    // A second current Summary of a Node in one Scope.
    let tx = as_writer(&mut client, &claims(t1, &["support"])).await;
    assert_invalid_write(
        tx.query_typed(
            summary,
            &[
                (&t1, Type::UUID),
                (&"support", Type::TEXT),
                (&d.g.n.n1, Type::UUID),
            ],
        )
        .await,
        &format!(
            "Node {} has a Summary in Scope support whose Recorded time a new one would overlap; \
             close it first",
            d.g.n.n1
        ),
    );
    tx.rollback().await.unwrap();

    // A Citation added to a Summary an earlier transaction wrote.
    let tx = as_writer(&mut client, &claims(t1, &["support"])).await;
    assert_invalid_write(
        tx.query_typed(
            &cite("summary_citation", "summary_id"),
            &[
                (&t1, Type::UUID),
                (&"support", Type::TEXT),
                (&d.support_summary, Type::UUID),
                (&w.t1_support, Type::UUID),
            ],
        )
        .await,
        &format!(
            "a Summary's Citations and Nodes are written with it, and {} was written earlier",
            d.support_summary
        ),
    );
    tx.rollback().await.unwrap();

    // A Citation of another Scope than its Summary's or Community's, though
    // this transaction wrote it: the guard finds no row of the Citation's
    // Scope written here.
    for (parent, table, column) in [
        (summary, "summary_citation", "summary_id"),
        (community, "community_citation", "community_id"),
    ] {
        let tx = as_writer(&mut client, &claims(t1, &["support", "billing"])).await;
        let mut params: Vec<(&(dyn tokio_postgres::types::ToSql + Sync), Type)> =
            vec![(&t1, Type::UUID), (&"support", Type::TEXT)];
        if parent == summary {
            params.push((&d.g.billing_node, Type::UUID));
        }
        let id: Uuid = tx.query_typed(parent, &params).await.unwrap()[0].get(0);
        let refused = tx
            .query_typed(
                &cite(table, column),
                &[
                    (&t1, Type::UUID),
                    (&"billing", Type::TEXT),
                    (&id, Type::UUID),
                    (&w.t1_billing, Type::UUID),
                ],
            )
            .await;
        match refused {
            Err(e) => assert_eq!(
                e.code().map(|c| c.code()),
                Some(gnomon::INVALID_WRITE),
                "{table}: {e:?}"
            ),
            Ok(v) => panic!("{table}: a Citation of another Scope was written: {v:?}"),
        }
        tx.rollback().await.unwrap();
    }

    // The write function refuses Citation arrays of unequal length, though
    // the places are left out.
    let mut client = w.db.login().await;
    let tx = as_caller(&mut client, WORKER, &claims(t1, &["support"])).await;
    assert_invalid_write(
        tx.query_typed(
            "select gnomon.write_summary($1, 'support', $2, 'forged', '2024-06-01',
                                         array[$3], array['plan', 'name'], null)",
            &[
                (&t1, Type::UUID),
                (&d.g.n.n1, Type::UUID),
                (&w.t1_support, Type::UUID),
            ],
        )
        .await,
        "each Citation names its Episode, and its property and place or none",
    );
    tx.rollback().await.unwrap();

    // A null among the Communities a write replaces is passed over.
    let tx = as_caller(&mut client, WORKER, &claims(t1, &["support"])).await;
    tx.query_typed(
        "select gnomon.write_community($1, 'support', array[null]::uuid[], null, array[$2],
                                       'forged', '2024-06-01', array[$3], null, null)",
        &[
            (&t1, Type::UUID),
            (&d.g.n.n1, Type::UUID),
            (&w.t1_support, Type::UUID),
        ],
    )
    .await
    .unwrap();
    tx.rollback().await.unwrap();
}

/// Sets the mark of a Summary or Community, and of the rows written with
/// it, to `me`, as a restore leaves them when the new cluster's counter
/// reaches an old transaction's id again. `children` are the child tables
/// and the column of each that names the parent.
async fn restore_marks_of(
    db: &TestDb,
    me: &str,
    parent: &str,
    id: Uuid,
    children: &[(&str, &str)],
) {
    let mut sql =
        format!("update gnomon.{parent} set written_in = '{me}'::xid8 where id = '{id}';");
    for (table, column) in children {
        sql.push_str(&format!(
            "update gnomon.{table} set written_in = '{me}'::xid8 where {column} = '{id}';"
        ));
    }
    restore_marks(db, &sql).await;
}

const SUMMARY_CHILDREN: &[(&str, &str)] = &[("summary_citation", "summary_id")];
const COMMUNITY_CHILDREN: &[(&str, &str)] = &[
    ("community_citation", "community_id"),
    ("community_member", "community_id"),
];

/// Whether a Summary or Community is closed, past RLS. `None` when it is
/// gone.
async fn is_closed(db: &TestDb, table: &str, id: Uuid) -> Option<bool> {
    db.admin()
        .await
        .query_typed(
            &format!("select recorded_to <> 'infinity' from gnomon.{table} where id = $1"),
            &[(&id, Type::UUID)],
        )
        .await
        .unwrap()
        .first()
        .map(|r| r.get(0))
}

/// The row counts of the five tables, `after` less `before`.
fn grew(before: &[i64], after: &[i64]) -> Vec<i64> {
    before.iter().zip(after).map(|(b, a)| a - b).collect()
}

#[tokio::test]
async fn a_restored_mark_that_matches_the_writers_transaction_lets_it_delete_no_summary_or_community_row()
 {
    // After pg_dump and restore, a new cluster counts transaction ids from
    // the start again, so a later transaction can have the id an old row
    // carries. The writer's delete policies pair the mark with the start
    // time, which a Citation or a member takes from its Summary or Community
    // (#488).
    let d = summarized().await;
    let w = &d.g.n.w;
    let c = claims(w.t1, &["support"]);
    let before = summary_and_community_rows(&w.db).await;
    let mut client = w.db.admin().await;
    let tx = as_writer(&mut client, &c).await;
    let me = own_xid(&tx).await;
    restore_marks_of(&w.db, &me, "summary", d.support_summary, SUMMARY_CHILDREN).await;
    restore_marks_of(&w.db, &me, "community", d.community, COMMUNITY_CHILDREN).await;
    // Each child, with this transaction's own mark and a parent from an
    // earlier time. The parents follow once their children are gone.
    for (table, column, id) in [
        ("summary_citation", "summary_id", d.support_summary),
        ("community_citation", "community_id", d.community),
        ("community_member", "community_id", d.community),
    ] {
        let deleted = tx
            .execute_typed(
                &format!("delete from gnomon.{table} where {column} = $1"),
                &[(&id, Type::UUID)],
            )
            .await
            .unwrap();
        assert_eq!(deleted, 0, "a restored row of {table} with this mark");
    }
    assert_eq!(summary_and_community_rows(&w.db).await, before);
    // A Summary or a Community with children: a delete that the policy let
    // through would fail on the foreign key, and a test that needs the
    // policy alone to stop it must not pass for that reason.
    restore_marks(
        &w.db,
        &format!(
            "delete from gnomon.summary_citation where summary_id = '{s}';
             delete from gnomon.community_citation where community_id = '{c}';
             delete from gnomon.community_member where community_id = '{c}'",
            s = d.support_summary,
            c = d.community
        ),
    )
    .await;
    for (table, id) in [("summary", d.support_summary), ("community", d.community)] {
        let deleted = tx
            .execute_typed(
                &format!("delete from gnomon.{table} where id = $1"),
                &[(&id, Type::UUID)],
            )
            .await
            .unwrap();
        assert_eq!(deleted, 0, "a restored {table} with this mark");
    }
    drop(tx);
    assert_eq!(
        is_closed(&w.db, "summary", d.support_summary).await,
        Some(false)
    );
    assert_eq!(
        is_closed(&w.db, "community", d.community).await,
        Some(false)
    );
}

#[tokio::test]
async fn a_restored_mark_that_matches_the_writers_transaction_closes_and_keeps_the_old_summary_and_community()
 {
    let d = summarized().await;
    let w = &d.g.n.w;
    let c = claims(w.t1, &["support"]);
    let before = summary_and_community_rows(&w.db).await;
    let mut client = w.db.login().await;
    let tx = as_caller(&mut client, WORKER, &c).await;
    let me = own_xid(&tx).await;
    restore_marks_of(&w.db, &me, "summary", d.support_summary, SUMMARY_CHILDREN).await;
    restore_marks_of(&w.db, &me, "community", d.community, COMMUNITY_CHILDREN).await;
    let new_summary: Uuid = tx
        .query_typed(
            "select gnomon.write_summary($1, 'support', $2, 'again', '2024-06-01',
                                         array[$3], null, null)",
            &[
                (&w.t1, Type::UUID),
                (&d.g.n.n1, Type::UUID),
                (&w.t1_support, Type::UUID),
            ],
        )
        .await
        .unwrap()[0]
        .get(0);
    let new_community: Uuid = tx
        .query_typed(
            "select gnomon.write_community($1, 'support', array[$2]::uuid[], $2, array[$3]::uuid[],
                                           'again', '2024-06-01', array[$4], null, null)",
            &[
                (&w.t1, Type::UUID),
                (&d.community, Type::UUID),
                (&d.g.n.n1, Type::UUID),
                (&w.t1_support, Type::UUID),
            ],
        )
        .await
        .unwrap()[0]
        .get(0);
    tx.commit().await.unwrap();
    assert_eq!(
        is_closed(&w.db, "summary", d.support_summary).await,
        Some(true)
    );
    assert_eq!(is_closed(&w.db, "community", d.community).await, Some(true));
    assert_eq!(is_closed(&w.db, "summary", new_summary).await, Some(false));
    assert_eq!(
        is_closed(&w.db, "community", new_community).await,
        Some(false)
    );
    assert_eq!(
        grew(&before, &summary_and_community_rows(&w.db).await),
        vec![1, 1, 1, 1, 1],
        "the old rows stay, with their Citations and members, and the new ones are added"
    );
}

#[tokio::test]
async fn a_restored_mark_that_matches_the_writers_transaction_keeps_a_community_it_ends() {
    let d = summarized().await;
    let w = &d.g.n.w;
    let before = summary_and_community_rows(&w.db).await;
    let mut client = w.db.login().await;
    let tx = as_caller(&mut client, WORKER, &claims(w.t1, &["support"])).await;
    let me = own_xid(&tx).await;
    restore_marks_of(&w.db, &me, "community", d.community, COMMUNITY_CHILDREN).await;
    tx.query_typed(
        "select gnomon.end_community($1, 'support', $2)",
        &[(&w.t1, Type::UUID), (&d.community, Type::UUID)],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(is_closed(&w.db, "community", d.community).await, Some(true));
    assert_eq!(
        summary_and_community_rows(&w.db).await,
        before,
        "the Community stays, with its members and Citations"
    );
}

#[tokio::test]
async fn a_restored_mark_that_matches_the_writers_transaction_lets_no_citation_or_member_join_the_old_row()
 {
    // A Citation or a member is added only to a Summary or Community this
    // transaction wrote, and a restored one with this transaction's mark
    // was written at an earlier time.
    let d = summarized().await;
    let w = &d.g.n.w;
    let cite = |table: &str, column: &str| {
        format!(
            "insert into gnomon.{table}
               (tenant_id, scope, {column}, episode_id, property, episode_reference_time,
                episode_recorded_at)
             select $1, 'support', $2, e.id, 'plan', e.reference_time, e.recorded_at
             from gnomon.episode e where e.tenant_id = $1 and e.id = $3"
        )
    };
    let member = "insert into gnomon.community_member (tenant_id, scope, community_id, node_id)
                  values ($1, 'support', $2, $3)";
    for (sql, parent, what, id, other) in [
        (
            cite("summary_citation", "summary_id"),
            "summary",
            "Summary",
            d.support_summary,
            w.t1_support,
        ),
        (
            cite("community_citation", "community_id"),
            "community",
            "Community",
            d.community,
            w.t1_support,
        ),
        (
            member.to_string(),
            "community",
            "Community",
            d.community,
            d.g.n.n1,
        ),
    ] {
        // Each statement fails, so each goes in a transaction of its own.
        let mut client = w.db.admin().await;
        let tx = as_writer(&mut client, &claims(w.t1, &["support"])).await;
        let me = own_xid(&tx).await;
        restore_marks_of(&w.db, &me, parent, id, &[]).await;
        let result = tx
            .query_typed(
                &sql,
                &[(&w.t1, Type::UUID), (&id, Type::UUID), (&other, Type::UUID)],
            )
            .await;
        assert_invalid_write(
            result,
            &format!(
                "a {what}'s Citations and Nodes are written with it, and {id} was written earlier"
            ),
        );
        tx.rollback().await.unwrap();
    }
}

#[tokio::test]
async fn a_transaction_still_deletes_the_summaries_and_communities_it_wrote_itself() {
    // The variant without a restored mark. One transaction writes a
    // Summary and then another. It writes a Community that replaces the
    // committed one and a second that replaces the first, and then ends the
    // second. Each row it wrote is deleted with its Citations and members,
    // and each earlier row is closed and kept.
    let d = summarized().await;
    let w = &d.g.n.w;
    let before = summary_and_community_rows(&w.db).await;
    let mut client = w.db.login().await;
    let tx = as_caller(&mut client, WORKER, &claims(w.t1, &["support"])).await;
    for content in ["a first draft", "a second draft"] {
        tx.query_typed(
            "select gnomon.write_summary($1, 'support', $2, $3, '2024-06-01', array[$4],
                                         null, null)",
            &[
                (&w.t1, Type::UUID),
                (&d.g.n.n1, Type::UUID),
                (&content, Type::TEXT),
                (&w.t1_support, Type::UUID),
            ],
        )
        .await
        .unwrap();
    }
    let mut replaces = d.community;
    for content in ["a first draft", "a second draft"] {
        replaces = tx
            .query_typed(
                "select gnomon.write_community($1, 'support', array[$2]::uuid[], null,
                                               array[$3]::uuid[], $4, '2024-06-01', array[$5],
                                               null, null)",
                &[
                    (&w.t1, Type::UUID),
                    (&replaces, Type::UUID),
                    (&d.g.n.n1, Type::UUID),
                    (&content, Type::TEXT),
                    (&w.t1_support, Type::UUID),
                ],
            )
            .await
            .unwrap()[0]
            .get(0);
    }
    tx.query_typed(
        "select gnomon.end_community($1, 'support', $2)",
        &[(&w.t1, Type::UUID), (&replaces, Type::UUID)],
    )
    .await
    .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(
        is_closed(&w.db, "summary", d.support_summary).await,
        Some(true)
    );
    assert_eq!(is_closed(&w.db, "community", d.community).await, Some(true));
    assert_eq!(is_closed(&w.db, "community", replaces).await, None);
    assert_eq!(
        grew(&before, &summary_and_community_rows(&w.db).await),
        vec![1, 1, 0, 0, 0],
        "one Summary and its Citation, and no Community or Citation or member"
    );
}

#[tokio::test]
async fn no_caller_runs_the_summary_deletes_and_an_erasure_removes_only_its_nodes_summaries_in_every_scope()
 {
    let d = summarized().await;
    let w = &d.g.n.w;
    let t1 = w.t1;
    for role in [USER, WORKER] {
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(t1, &["support", "billing"])).await;
        let r = tx
            .query_typed(
                "select gnomon.erase_summaries_and_communities($1, array[$2], '{}')",
                &[(&t1, Type::UUID), (&d.billing_summary, Type::UUID)],
            )
            .await;
        assert_refused(r, &format!("{role} the Summary deletes"));
    }

    // The worker of support erases n1. In the same transaction it still sees
    // no Summary of billing, though its Erasure removed one.
    let mut client = w.db.login().await;
    let tx = as_caller(&mut client, WORKER, &claims(t1, &["support"])).await;
    tx.query_typed(ERASE_NODE, &[(&t1, Type::UUID), (&d.g.n.n1, Type::UUID)])
        .await
        .unwrap();
    let seen: i64 = tx
        .query_typed(
            "select count(*) from gnomon.summary where scope = 'billing'",
            &[],
        )
        .await
        .unwrap()[0]
        .get(0);
    assert_eq!(
        seen, 0,
        "the worker sees billing's Summaries after an Erasure"
    );
    tx.commit().await.unwrap();

    // n1's Summaries in both Scopes and its Community are gone. billing's
    // Node, whose Edge to n1 went too, was not erased, so its Summary stands.
    let admin = w.db.admin().await;
    for (table, id, stands) in [
        ("summary", d.support_summary, false),
        ("summary", d.billing_summary, false),
        ("community", d.community, false),
        ("summary", d.billing_node_summary, true),
    ] {
        let n = admin
            .query_typed(
                &format!("select from gnomon.{table} where id = $1"),
                &[(&id, Type::UUID)],
            )
            .await
            .unwrap()
            .len();
        assert_eq!(n == 1, stands, "{table} {id}");
    }
    let cited: i64 = admin
        .query_typed(
            "select count(*) from gnomon.summary_citation where summary_id = $1",
            &[(&d.billing_node_summary, Type::UUID)],
        )
        .await
        .unwrap()[0]
        .get(0);
    assert_eq!(
        cited, 1,
        "the Summary of a Node not erased lost its Citation"
    );
}

// Resolution (ADR-0009, ADR-0010, `0004_search.sql`). The search index trigger
// writes the name rows, and callers update only a name row's bits in their
// own Scopes, which a trigger derives from the stored full vector whatever
// the caller supplies.

/// The name table of Resolution, and the full vectors its rows use.
const NAME_TABLES: &[&str] = &["node_name", "embedding"];

/// `searchable_world()` with the embedding of every Node's name stored, as
/// each Scope's worker, and a Node named "plain" in Tenant 1's `support`
/// whose name has none.
async fn named_world() -> World {
    let w = searchable_world().await;
    let store = Store::connect(&w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let mut rng = support::vectors::Rng::new(19);
    let admin = w.db.admin().await;
    for row in admin
        .query_typed(
            "select tenant_id, scope, text_hash from gnomon.node_name",
            &[],
        )
        .await
        .unwrap()
    {
        let (tenant, scope, hash): (Uuid, String, String) = (row.get(0), row.get(1), row.get(2));
        let scope = Scope::new(scope);
        store
            .as_worker(TenantId(tenant), scope.clone(), None)
            .store_embedding(TenantId(tenant), &scope, &hash, &rng.unit())
            .await
            .unwrap();
    }
    store
        .as_worker(TenantId(w.t1), Scope::new("support"), None)
        .create_node(
            &gnomon::NewNode {
                tenant: Some(TenantId(w.t1)),
                scope: Scope::new("support"),
                kind: gnomon::ROOT_NODE_KIND.into(),
            },
            &gnomon::Patch::new(
                EpisodeId(w.t1_support),
                gnomon::ValidTime::UNKNOWN,
                support::erasure::values(json!({ "name": "plain" })),
            ),
        )
        .await
        .unwrap();
    w
}

async fn name_rows(db: &TestDb) -> Vec<String> {
    let tables: Vec<String> = NAME_TABLES.iter().map(|t| t.to_string()).collect();
    support::erasure::rows_of(&db.admin().await, &tables).await
}

#[tokio::test]
async fn a_caller_reads_only_its_own_tenants_and_scopes_name_rows_and_resolves_only_them() {
    let w = named_world().await;
    let query = sql_vector();
    for role in [USER, WORKER] {
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
        let seen: Vec<(Uuid, String)> = tx
            .query_typed(
                "select distinct tenant_id, scope from gnomon.node_name",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| (r.get(0), r.get(1)))
            .collect();
        assert_eq!(seen, vec![(w.t1, "support".to_owned())], "{role}");
        // Both halves find only the caller's own Scope, and nothing when the
        // call names the other Tenant.
        for (tenant, expected) in [(w.t1, vec!["support".to_owned()]), (w.t2, vec![])] {
            let scopes: Vec<String> = tx
                .query_typed(
                    &format!(
                        "select distinct scope from gnomon.resolve($1, 'zebra billing support',
                                                                   {query}, null, 400)"
                    ),
                    &[(&tenant, Type::UUID)],
                )
                .await
                .unwrap()
                .iter()
                .map(|r| r.get(0))
                .collect();
            assert_eq!(scopes, expected, "{role} resolved in {tenant}");
        }
    }
}

#[tokio::test]
async fn a_caller_cannot_write_the_name_rows_directly_with_another_scopes_data_or_forge_them() {
    let w = named_world().await;
    let before = name_rows(&w.db).await;
    let admin = w.db.admin().await;
    let id_of = |scope: &'static str, tenant: Uuid| {
        let admin = &admin;
        async move {
            let r = admin
                .query_typed(
                    "select version_id, node_id, text_hash from gnomon.node_name
                     where tenant_id = $1 and scope = $2 and name like 'zebra%'",
                    &[(&tenant, Type::UUID), (&scope, Type::TEXT)],
                )
                .await
                .unwrap();
            (
                r[0].get::<_, Uuid>(0),
                r[0].get::<_, Uuid>(1),
                r[0].get::<_, String>(2),
            )
        }
    };
    let (t1, t2) = (w.t1, w.t2);
    let (own_version, own_node, _) = id_of("support", t1).await;
    let (_, billing_node, billing_hash) = id_of("billing", t1).await;
    let (_, _, other_tenant_hash) = id_of("support", t2).await;
    let v = sql_vector();
    let row = |scope: &str, tenant: Uuid| {
        format!(
            "insert into gnomon.node_name (tenant_id, scope, version_id, node_id, text_hash, name,
                                           alias, valid_from, valid_to, recorded_to)
             values ('{tenant}', '{scope}', '{own_version}', '{own_node}', repeat('ab', 32),
                     'forged', true, '-infinity', 'infinity', 'infinity')"
        )
    };
    let attempts = [
        // A forged Alias of the caller's own Version, in its own Scope,
        // another Scope and another Tenant: callers hold no INSERT.
        row("support", t1),
        row("billing", t1),
        row("support", t2),
        // Billing's name in the caller's own Scope.
        format!(
            "insert into gnomon.node_name (tenant_id, scope, version_id, node_id, text_hash, name,
                                           alias, valid_from, valid_to, recorded_to)
             values ('{t1}', 'support', '{own_version}', '{billing_node}', '{billing_hash}',
                     'zebra billing', false, '-infinity', 'infinity', 'infinity')"
        ),
        // What only the Store derives, and what only Erasure deletes.
        "update gnomon.node_name set name = 'forged'".to_owned(),
        "update gnomon.node_name set alias = not alias".to_owned(),
        format!("update gnomon.node_name set text_hash = '{billing_hash}'"),
        "update gnomon.node_name set scope = 'billing'".to_owned(),
        format!("update gnomon.node_name set tenant_id = '{t2}'"),
        format!("update gnomon.node_name set node_id = '{billing_node}'"),
        "update gnomon.node_name set recorded_to = 'infinity'".to_owned(),
        "update gnomon.node_name set valid_from = '2001-01-01'".to_owned(),
        "delete from gnomon.node_name".to_owned(),
        "truncate gnomon.node_name".to_owned(),
        // Bits for a name whose text has no stored full vector.
        "update gnomon.node_name set q = null where name = 'plain'".to_owned(),
        // The Store's function, for a name of another Scope or Tenant, and
        // for one the caller's own Scope does not have.
        format!("select gnomon.store_embedding('{t1}', 'billing', '{billing_hash}', {v})"),
        format!("select gnomon.store_embedding('{t2}', 'support', '{other_tenant_hash}', {v})"),
        format!("select gnomon.store_embedding('{t1}', 'support', '{billing_hash}', {v})"),
        // The functions that derive the name rows, called directly.
        format!("select gnomon.index_node_names('{t1}', array['{own_version}'::uuid])"),
        format!("select * from gnomon.node_names('{t1}', array['{own_version}'::uuid])"),
    ];
    for role in [USER, WORKER] {
        for sql in &attempts {
            // As the caller's own statement, and from a trigger of the
            // caller's own on a temporary table, which every role may create.
            let through_a_trigger = format!(
                "create temp table pulled (i int);
                 create function pg_temp.pull() returns trigger language plpgsql as $f$
                 begin
                   execute $q${sql}$q$;
                   return null;
                 end $f$;
                 create trigger pull after insert on pulled
                   for each statement execute function pg_temp.pull();
                 insert into pulled values (1);"
            );
            for attempt in [sql.clone(), through_a_trigger] {
                let mut client = w.db.login().await;
                let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
                assert_refused_write(
                    tx.batch_execute(&attempt).await,
                    &format!("{role}: {attempt}"),
                );
            }
        }
    }
    assert_eq!(name_rows(&w.db).await, before);
}

#[tokio::test]
async fn callers_hold_only_select_on_the_name_table_and_the_writer_a_bits_update_and_the_definer_no_more_than_it_needs()
 {
    let w = world().await;
    let admin = w.db.admin().await;
    for role in [
        USER,
        WORKER,
        support::LOGIN_ROLE,
        "gnomon_writer",
        "gnomon_definer",
        "gnomon_eraser",
    ] {
        let privileges: Vec<String> = admin
            .query_typed(
                "select p from unnest(array['SELECT', 'INSERT', 'UPDATE', 'DELETE',
                                          'TRUNCATE', 'REFERENCES', 'TRIGGER', 'MAINTAIN']) p
                 where has_table_privilege($1, 'gnomon.node_name'::regclass, p)
                 union all
                 select 'UPDATE (' || a.attname || ')'
                 from pg_attribute a
                 where a.attrelid = 'gnomon.node_name'::regclass and a.attnum > 0
                   and not a.attisdropped
                   and has_column_privilege($1, a.attrelid, a.attnum, 'UPDATE')",
                &[(&role, Type::TEXT)],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        let expected: Vec<&str> = match role {
            r if r == support::LOGIN_ROLE => vec![],
            "gnomon_definer" => vec!["SELECT", "INSERT", "DELETE"],
            "gnomon_eraser" => vec!["SELECT", "DELETE"],
            "gnomon_writer" => vec!["SELECT", "UPDATE (q)"],
            _ => vec!["SELECT"],
        };
        assert_eq!(privileges, expected, "{role} on gnomon.node_name");
    }
    // Callers reach Resolution through its functions, and no caller runs
    // the functions that derive the name rows or their bits.
    for (function, callers_may) in [
        (
            "gnomon.resolve(uuid, text, real[], timestamptz, integer)",
            true,
        ),
        (
            "gnomon.resolve_full_text(uuid, text, timestamptz, integer)",
            true,
        ),
        (
            "gnomon.resolve_vector(uuid, real[], timestamptz, integer)",
            true,
        ),
        ("gnomon.store_embedding(uuid, text, text, real[])", true),
        ("gnomon.node_names(uuid, uuid[])", false),
        ("gnomon.index_node_names(uuid, uuid[])", false),
        ("gnomon.derive_bits()", false),
    ] {
        for role in [USER, WORKER] {
            let may: bool = admin
                .query_typed(
                    "select has_function_privilege($1, $2, 'EXECUTE')",
                    &[(&role, Type::TEXT), (&function, Type::TEXT)],
                )
                .await
                .unwrap()[0]
                .get(0);
            assert_eq!(may, callers_may, "{role} may execute {function}");
        }
    }
    // The caller roles' only policy is a read of their Tenant and Scopes,
    // which the writer shares, and the writer updates only rows of a Scope
    // it may write. The eraser reads and deletes in every Scope of the
    // Tenant.
    let policies: Vec<(String, Vec<String>, String)> = admin
        .query_typed(
            "select policyname::text, array(select r::text from unnest(roles) r order by 1), cmd::text
             from pg_policies
             where schemaname = 'gnomon' and tablename = 'node_name' order by 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1), r.get(2)))
        .collect();
    assert_eq!(
        policies,
        vec![
            (
                "node_name_definer".to_owned(),
                vec!["gnomon_definer".to_owned()],
                "ALL".to_owned()
            ),
            (
                "node_name_eraser".to_owned(),
                vec!["gnomon_eraser".to_owned()],
                "ALL".to_owned()
            ),
            (
                "node_name_tenant_scope".to_owned(),
                vec![
                    "authenticated".to_owned(),
                    "gnomon_worker".to_owned(),
                    "gnomon_writer".to_owned()
                ],
                "SELECT".to_owned()
            ),
            (
                "node_name_writer_update".to_owned(),
                vec!["gnomon_writer".to_owned()],
                "UPDATE".to_owned()
            ),
        ]
    );
}

// Search (ADR-0010, `0004_search.sql`). The fused call, the search texts of
// Versions, Summaries and Communities, and its graph signals run as the
// caller under RLS. No caller writes a search text, a token row or a vector.

/// The tables of the search texts of every source: the rows themselves, with
/// their bits, their token rows and their full vectors.
const SEARCH_TEXT_TABLES: &[&str] = &["search_text", "search_token", "embedding"];

/// `searchable_world()` with a Summary and a Community of each Scope's Node,
/// "zebra summary <scope>" and "zebra community <scope>", each citing the
/// Scope's Episode, and every text embedded by the Scope's worker.
struct DerivedWorld {
    w: World,
    /// Tenant 1's rows: its `support` Summary, its `billing` Summary, and
    /// Tenant 2's `support` Summary.
    support_summary: Uuid,
    billing_summary: Uuid,
    other_tenant_summary: Uuid,
    support_node: Uuid,
}

async fn derived_world() -> DerivedWorld {
    let w = searchable_world().await;
    let store = Store::connect(&w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let admin = w.db.admin().await;
    let mut summaries = std::collections::HashMap::new();
    let mut nodes = std::collections::HashMap::new();
    for row in admin
        .query_typed(
            "select n.tenant_id, n.scope, n.id, e.id from gnomon.node n
             join gnomon.episode e on e.tenant_id = n.tenant_id and e.scope = n.scope",
            &[],
        )
        .await
        .unwrap()
    {
        let (tenant, scope, node, episode): (Uuid, String, Uuid, Uuid) =
            (row.get(0), row.get(1), row.get(2), row.get(3));
        let caller = store.as_worker(TenantId(tenant), Scope::new(scope.clone()), None);
        let at = "2024-01-01T00:00:00Z".parse().unwrap();
        let summary = caller
            .write_summary(
                TenantId(tenant),
                &gnomon::NewSummary {
                    scope: Scope::new(scope.clone()),
                    node: gnomon::NodeId(node),
                    content: format!("zebra summary {scope}"),
                    as_of_valid: at,
                    citations: vec![gnomon::DerivedCitation::of(EpisodeId(episode))],
                },
            )
            .await
            .unwrap();
        caller
            .write_community(
                TenantId(tenant),
                &gnomon::NewCommunity {
                    scope: Scope::new(scope.clone()),
                    replaces: vec![],
                    inherits: None,
                    members: vec![gnomon::NodeId(node)],
                    content: format!("zebra community {scope}"),
                    as_of_valid: at,
                    citations: vec![gnomon::DerivedCitation::of(EpisodeId(episode))],
                },
            )
            .await
            .unwrap();
        embed_gaps(&caller, Some(TenantId(tenant)), &scope, 23).await;
        summaries.insert((tenant, scope.clone()), summary.0);
        nodes.insert((tenant, scope), node);
    }
    let support_node = nodes[&(w.t1, "support".to_owned())];
    DerivedWorld {
        support_summary: summaries[&(w.t1, "support".to_owned())],
        billing_summary: summaries[&(w.t1, "billing".to_owned())],
        other_tenant_summary: summaries[&(w.t2, "support".to_owned())],
        support_node,
        w,
    }
}

async fn search_text_rows(db: &TestDb) -> Vec<String> {
    let tables: Vec<String> = SEARCH_TEXT_TABLES.iter().map(|t| t.to_string()).collect();
    support::erasure::rows_of(&db.admin().await, &tables).await
}

/// `gnomon.search` as SQL, at valid-at 2025-01-01, reading the current
/// belief, with the default seeds, depth and weights.
fn search_sql(query_vector: &str) -> String {
    format!(
        "select kind, id, scope, score, rank, vector_rank, full_text_rank, neighbourhood_rank,
                mentions, mentions_rank, connectedness, connectedness_rank
         from gnomon.search($1, 'zebra', {query_vector}, '2025-01-01', null, null, null,
                            null, null, null, null, null, 50)"
    )
}

#[tokio::test]
async fn a_direct_read_of_a_search_text_table_by_a_caller_of_another_tenant_or_scope_returns_no_row()
 {
    // Every source, its token rows and its vector are there to read, so a
    // row the policies let through is seen. Each read names the rows of one
    // Tenant and Scope past the caller's own, as a caller who knows them
    // would.
    let dw = derived_world().await;
    let w = &dw.w;
    let admin = w.db.admin().await;
    for (table, what) in [
        ("search_text", "version_id is not null"),
        ("search_text", "summary_id is not null"),
        ("search_text", "community_id is not null"),
        ("search_text", "q is not null"),
        ("search_token", "true"),
        ("embedding", "true"),
    ] {
        let sql = format!(
            "select count(*) from gnomon.{table} where tenant_id = $1 and scope = $2 and {what}"
        );
        for (tenant, scope) in [(w.t1, "support"), (w.t1, "billing"), (w.t2, "support")] {
            let params: &[(&(dyn tokio_postgres::types::ToSql + Sync), Type)] =
                &[(&tenant, Type::UUID), (&scope, Type::TEXT)];
            let there: i64 = admin.query_typed(&sql, params).await.unwrap()[0].get(0);
            assert!(there > 0, "{sql}: nothing to read of {tenant} {scope}");
            for role in [USER, WORKER] {
                for (claimed, scopes) in [
                    (w.t1, &["support"][..]),
                    (w.t1, &["billing"][..]),
                    (w.t2, &["support"][..]),
                    (w.t2, &["billing"][..]),
                    (w.t1, &[][..]),
                ] {
                    let mut client = w.db.login().await;
                    let tx = as_caller(&mut client, role, &claims(claimed, scopes)).await;
                    let seen: i64 = tx.query_typed(&sql, params).await.unwrap()[0].get(0);
                    let own = claimed == tenant && scopes.contains(&scope);
                    assert_eq!(
                        seen,
                        if own { there } else { 0 },
                        "{role} of {claimed} {scopes:?}: {sql} of {tenant} {scope}"
                    );
                }
            }
        }
    }
}

#[tokio::test]
async fn a_caller_searches_only_its_own_tenants_and_scopes_versions_summaries_and_communities() {
    let dw = derived_world().await;
    let w = &dw.w;
    let search = search_sql(&sql_vector());
    for role in [USER, WORKER] {
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
        // Search finds Versions, Summaries and Communities of the caller's
        // own Scope only, and nothing when it names the other Tenant.
        for (tenant, expected) in [(w.t1, vec!["support".to_owned()]), (w.t2, vec![])] {
            let rows = tx
                .query_typed(&search, &[(&tenant, Type::UUID)])
                .await
                .unwrap();
            let mut scopes: Vec<String> = rows.iter().map(|r| r.get(2)).collect();
            scopes.dedup();
            assert_eq!(scopes, expected, "{role} searched in {tenant}");
            if tenant == w.t1 {
                let mut kinds: Vec<String> = rows.iter().map(|r| r.get(0)).collect();
                kinds.sort();
                kinds.dedup();
                assert_eq!(kinds, ["community", "summary", "version"], "{role}");
            }
        }
    }
}

#[tokio::test]
async fn search_and_the_summary_and_community_reads_refuse_a_valid_at_of_infinity_or_minus_infinity()
 {
    // Only raw SQL can send these instants: no `Timestamp` holds them (#135,
    // ADR-0010). Each function refuses both with 22023 and says which it
    // got. At the largest finite `timestamptz` each still finds what it finds
    // at any other instant after `as_of_valid`: Search the Summary and the
    // Community of the caller's Scope, and each read its own one.
    let dw = derived_world().await;
    let w = &dw.w;
    let (vector, node) = (sql_vector(), dw.support_node);
    let calls = |t: &str| {
        [
            (
                format!(
                    "select kind from gnomon.search($1, 'zebra', {vector}, {t}, null, null, null,
                                                    null, null, null, null, null, 50)"
                ),
                "a Search",
                &["community", "summary"][..],
            ),
            (
                format!("select kind from gnomon.search_full_text($1, 'zebra', {t}, null, 50)"),
                "a Search",
                &["community", "summary"][..],
            ),
            (
                format!("select kind from gnomon.search_vector($1, {vector}, {t}, null, 50)"),
                "a Search",
                &["community", "summary"][..],
            ),
            (
                format!("select 'summary' from gnomon.read_summaries($1, '{node}', {t}, null)"),
                "a read of Summaries",
                &["summary"][..],
            ),
            (
                format!("select 'community' from gnomon.read_communities($1, '{node}', {t}, null)"),
                "a read of Communities",
                &["community"][..],
            ),
        ]
    };
    for role in [USER, WORKER] {
        let mut client = w.db.login().await;
        for instant in ["infinity", "-infinity"] {
            for (sql, what, _) in calls(&format!("'{instant}'::timestamptz")) {
                let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
                let e = tx
                    .query_typed(&sql, &[(&w.t1, Type::UUID)])
                    .await
                    .expect_err(&format!("{role}: {sql} was allowed"));
                let db = e
                    .as_db_error()
                    .unwrap_or_else(|| panic!("{role}: {sql}: {e:?}"));
                assert_eq!(
                    db.code(),
                    &SqlState::INVALID_PARAMETER_VALUE,
                    "{role}: {sql}"
                );
                assert_eq!(
                    db.message(),
                    format!("{what} needs a finite valid-at instant, not {instant}"),
                    "{role}: {sql}"
                );
            }
        }
        // The largest finite `timestamptz` is after every `as_of_valid`, and
        // before the end of every open Valid time.
        for (sql, _, expected) in calls("'294276-12-31 23:59:59.999999+00'::timestamptz") {
            let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
            let mut kinds: Vec<String> = tx
                .query_typed(&sql, &[(&w.t1, Type::UUID)])
                .await
                .unwrap_or_else(|e| panic!("{role}: {sql}: {e:?}"))
                .iter()
                .map(|r| r.get(0))
                .collect();
            kinds.retain(|k| k != "version");
            kinds.sort();
            assert_eq!(kinds, expected, "{role}: {sql}");
        }
    }
}

#[tokio::test]
async fn a_caller_cannot_write_the_search_rows_of_a_summary_or_forge_an_embedding_of_one() {
    let dw = derived_world().await;
    let w = &dw.w;
    let before = search_text_rows(&w.db).await;
    let (t1, t2) = (w.t1, w.t2);
    let (own, billing, other_tenant) = (
        dw.support_summary,
        dw.billing_summary,
        dw.other_tenant_summary,
    );
    let own_hash = sha256(&w.db, "zebra summary support").await;
    let billing_hash = sha256(&w.db, "zebra summary billing").await;
    let v = sql_vector();
    let text = |tenant: Uuid, scope: &str, summary: Uuid| {
        format!(
            "insert into gnomon.search_text (tenant_id, scope, summary_id, words, text_hash,
                                             valid_from, valid_to, recorded_from, recorded_to)
             values ('{tenant}', '{scope}', '{summary}', 1, repeat('ab', 32), '-infinity',
                     'infinity', '-infinity', 'infinity')"
        )
    };
    let token = |tenant: Uuid, scope: &str, summary: Uuid| {
        format!(
            "insert into gnomon.search_token (tenant_id, scope, token, text_id, tf, dl)
             values ('{tenant}', '{scope}', 'forged', '{summary}', 1, 1)"
        )
    };
    let vector = |tenant: Uuid, scope: &str, hash: &str| {
        format!(
            "insert into gnomon.embedding (tenant_id, scope, text_hash, embedding)
             values ('{tenant}', '{scope}', '{hash}', gnomon.embedding_vector({v}))"
        )
    };
    // Rows in the caller's own Scope, another Scope and another Tenant, and
    // a row of the caller's own Scope about another's Summary: callers hold
    // no INSERT.
    let mut attempts = vec![];
    for (tenant, scope, summary) in [
        (t1, "support", own),
        (t1, "billing", billing),
        (t2, "support", other_tenant),
        (t1, "support", billing),
    ] {
        attempts.push(text(tenant, scope, summary));
        attempts.push(token(tenant, scope, summary));
        attempts.push(vector(tenant, scope, &billing_hash));
    }
    attempts.extend([
        // What only the Store derives, and what only Erasure deletes.
        "update gnomon.search_token set tf = tf + 1".to_owned(),
        "update gnomon.search_text set recorded_to = '2001-01-01'".to_owned(),
        "update gnomon.search_text set q = ~q".to_owned(),
        format!("update gnomon.search_text set text_hash = '{billing_hash}'"),
        format!("update gnomon.search_text set summary_id = '{billing}'"),
        "update gnomon.embedding set embedding = embedding".to_owned(),
        // The Store's function, for another Scope's or Tenant's text.
        format!("select gnomon.store_embedding('{t1}', 'billing', '{billing_hash}', {v})"),
        format!("select gnomon.store_embedding('{t1}', 'support', '{billing_hash}', {v})"),
        format!("select gnomon.store_embedding('{t2}', 'support', '{own_hash}', {v})"),
        // The functions that write and delete the rows, called directly, and
        // the search index trigger attached to a table of the caller's own.
        format!("select gnomon.index_search_text('{t1}', 'summary', array['{own}'::uuid], true)"),
        format!("select gnomon.delete_search_texts('{t1}', array['{own}'::uuid])"),
        "create temp table mine (id uuid, tenant_id uuid);
         create trigger mine after insert on mine referencing new table as changed
           for each statement execute function gnomon.index_changed_search_texts()"
            .to_owned(),
    ]);
    for table in SEARCH_TEXT_TABLES {
        attempts.push(format!("delete from gnomon.{table}"));
        attempts.push(format!("truncate gnomon.{table} cascade"));
    }
    for role in [USER, WORKER] {
        for sql in &attempts {
            let through_a_trigger = format!(
                "create temp table pulled (i int);
                 create function pg_temp.pull() returns trigger language plpgsql as $f$
                 begin
                   execute $q${sql}$q$;
                   return null;
                 end $f$;
                 create trigger pull after insert on pulled
                   for each statement execute function pg_temp.pull();
                 insert into pulled values (1);"
            );
            for attempt in [sql.clone(), through_a_trigger] {
                let mut client = w.db.login().await;
                let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
                assert_refused_write(
                    tx.batch_execute(&attempt).await,
                    &format!("{role}: {attempt}"),
                );
            }
        }
    }
    assert_eq!(search_text_rows(&w.db).await, before);

    // The helper that gives a source's text, which callers run for the gap
    // listing, reads as the caller.
    for role in [USER, WORKER] {
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
        let ids = [own, billing, other_tenant];
        for (tenant, expected) in [(t1, vec!["zebra summary support".to_owned()]), (t2, vec![])] {
            let texts: Vec<String> = tx
                .query_typed(
                    "select embed_text from gnomon.search_texts($1, 'summary', $2)",
                    &[(&tenant, Type::UUID), (&&ids[..], Type::UUID_ARRAY)],
                )
                .await
                .unwrap()
                .iter()
                .map(|r| r.get(0))
                .collect();
            assert_eq!(texts, expected, "{role} read the texts of {tenant}");
        }
    }
}

#[tokio::test]
async fn an_episode_edge_or_summary_of_a_scope_the_caller_cannot_see_changes_no_ranking_of_search()
{
    let dw = derived_world().await;
    let w = &dw.w;
    let search = search_sql(&sql_vector());
    let ranked = |scopes: &'static [&'static str]| {
        let search = &search;
        async move {
            let mut client = w.db.login().await;
            let tx = as_caller(&mut client, USER, &claims(w.t1, scopes)).await;
            let rows = tx
                .query_typed(search, &[(&w.t1, Type::UUID)])
                .await
                .unwrap();
            rows.iter()
                .map(|r| {
                    format!(
                        "{} {} {} {:?} {} {:?} {:?} {:?} {} {:?} {} {:?}",
                        r.get::<_, String>(0),
                        r.get::<_, Uuid>(1),
                        r.get::<_, String>(2),
                        r.get::<_, f64>(3).to_bits(),
                        r.get::<_, i64>(4),
                        r.get::<_, Option<i64>>(5),
                        r.get::<_, Option<i64>>(6),
                        r.get::<_, Option<i64>>(7),
                        r.get::<_, i64>(8),
                        r.get::<_, Option<i64>>(9),
                        r.get::<_, i64>(10),
                        r.get::<_, Option<i64>>(11),
                    )
                })
                .collect::<Vec<String>>()
        }
    };
    let before = ranked(&["support"]).await;
    let both_before = ranked(&["support", "billing"]).await;
    assert!(!before.is_empty());

    // In `billing`, which the caller cannot see: three Episodes, each the
    // source of an Edge from the caller's `support` Node to a `billing` Node,
    // and of another Summary of the `support` Node, written by a user who
    // sees both Scopes.
    let store = Store::connect(&w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let t1 = TenantId(w.t1);
    let both = store.as_user(support::erasure::values(json!({
        "role": "authenticated",
        "app_metadata": { "tenant_id": w.t1.to_string(), "scopes": ["support", "billing"] }
    })));
    let mut episodes = vec![];
    for i in 0..3 {
        let e = both
            .record_episode(&NewEpisode {
                tenant: Some(t1),
                scope: Scope::new("billing"),
                content: format!("hidden {i}"),
                reference_time: "2024-01-01T00:00:00Z".parse().unwrap(),
                authority: None,
            })
            .await
            .unwrap();
        episodes.push(e);
        let (far, _) = both
            .create_node(
                &gnomon::NewNode {
                    tenant: Some(t1),
                    scope: Scope::new("billing"),
                    kind: gnomon::ROOT_NODE_KIND.into(),
                },
                &gnomon::Patch::new(
                    e,
                    gnomon::ValidTime::UNKNOWN,
                    support::erasure::values(json!({ "name": format!("far {i}") })),
                ),
            )
            .await
            .unwrap();
        both.create_edge(
            &gnomon::NewEdge {
                tenant: Some(t1),
                scope: Scope::new("billing"),
                kind: gnomon::ROOT_EDGE_KIND.into(),
                source: gnomon::NodeId(dw.support_node),
                target: far,
            },
            &gnomon::Patch::new(e, gnomon::ValidTime::UNKNOWN, serde_json::Map::new()),
        )
        .await
        .unwrap();
    }
    both.write_summary(
        t1,
        &gnomon::NewSummary {
            scope: Scope::new("billing"),
            node: gnomon::NodeId(dw.support_node),
            content: "zebra zebra, as billing tells it".into(),
            as_of_valid: "2024-01-01T00:00:00Z".parse().unwrap(),
            citations: episodes
                .iter()
                .map(|e| gnomon::DerivedCitation::of(*e))
                .collect(),
        },
    )
    .await
    .unwrap();

    // The caller of `support` alone sees the same ranking, every score,
    // rank and count included, while a caller of both Scopes sees another.
    assert_eq!(ranked(&["support"]).await, before);
    assert_ne!(ranked(&["support", "billing"]).await, both_before);
}

// Sentences and the gap listing (ADR-0009, ADR-0013, `0004_search.sql`).

/// The Edges of `edges()`, each Edge Version's ID, and an Edge of Tenant
/// one's `billing` Scope from its Node to itself. Tenant two's Edge and the
/// billing Edge each have a Sentence, stored by their own Scope's worker.
struct Sentenced {
    e: Edges,
    e2_open: Uuid,
    billing_open: Uuid,
}

const STORE_SENTENCE: &str = "select gnomon.store_sentence($1, $2, $3)";

async fn sentenced() -> Sentenced {
    let e = edges().await;
    let store = Store::connect(&e.n.w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let (_, written) = store
        .as_worker(TenantId(e.n.w.t1), Scope::new("billing"), None)
        .create_edge(
            &gnomon::NewEdge {
                tenant: Some(TenantId(e.n.w.t1)),
                scope: Scope::new("billing"),
                kind: gnomon::ROOT_EDGE_KIND.into(),
                source: gnomon::NodeId(e.billing_node),
                target: gnomon::NodeId(e.billing_node),
            },
            &gnomon::Patch::new(
                EpisodeId(e.n.w.t1_billing),
                gnomon::ValidTime::UNKNOWN,
                Default::default(),
            ),
        )
        .await
        .unwrap();
    let billing_open = written.opened[0];
    let e2_open =
        e.n.w
            .db
            .admin()
            .await
            .query_typed(
                "select id from gnomon.version where edge_id = $1",
                &[(&e.e2, Type::UUID)],
            )
            .await
            .unwrap()[0]
            .get(0);
    for (t, scope, version) in [
        (e.n.w.t2, "support", e2_open),
        (e.n.w.t1, "billing", billing_open.0),
    ] {
        store
            .as_worker(TenantId(t), Scope::new(scope), None)
            .store_sentence(TenantId(t), gnomon::VersionId(version), "Its own Sentence.")
            .await
            .unwrap();
    }
    Sentenced {
        e,
        e2_open,
        billing_open: billing_open.0,
    }
}

/// Every Version and Sentence row, as text, read past RLS.
async fn versions_and_sentences(db: &TestDb) -> Vec<String> {
    db.admin()
        .await
        .query_typed(
            "select format('%s %s %s %s', id, recorded_from, recorded_to, props)
             from gnomon.version
             union all
             select format('%s %s %s %s', tenant_id, scope, version_id, sentence)
             from gnomon.sentence
             order by 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// Fails unless `result` is a refusal: those of [`assert_refused_write`], or
/// a check constraint or a bad parameter.
fn assert_refused_sentence(
    result: Result<impl std::fmt::Debug, tokio_postgres::Error>,
    what: &str,
) {
    match result {
        Err(e)
            if [SqlState::CHECK_VIOLATION, SqlState::INVALID_PARAMETER_VALUE]
                .iter()
                .any(|c| e.code() == Some(c)) => {}
        other => assert_refused_write(other, what),
    }
}

#[tokio::test]
async fn a_caller_stores_a_sentence_only_of_an_edge_version_it_sees() {
    let s = sentenced().await;
    let w = &s.e.n.w;
    let (t1, t2) = (w.t1, w.t2);
    let before = versions_and_sentences(&w.db).await;
    for role in [USER, WORKER] {
        let calls: [(Uuid, Uuid, &str, &str); 6] = [
            (
                t2,
                s.e2_open,
                "A forged Sentence.",
                "another Tenant's Edge Version",
            ),
            (
                t1,
                s.e2_open,
                "A forged Sentence.",
                "another Tenant's Edge Version as its own",
            ),
            (
                t1,
                s.billing_open,
                "A forged Sentence.",
                "an Edge Version of a Scope it cannot see",
            ),
            (t1, s.e.n.open, "A forged Sentence.", "a Node Version"),
            (t1, Uuid::new_v4(), "A forged Sentence.", "no Version"),
            (t1, s.e.e1_open, " \t", "a Sentence with no word"),
        ];
        for (tenant, version, sentence, what) in calls {
            let mut client = w.db.login().await;
            let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
            let r = tx
                .execute_typed(
                    STORE_SENTENCE,
                    &[
                        (&tenant, Type::UUID),
                        (&version, Type::UUID),
                        (&sentence, Type::TEXT),
                    ],
                )
                .await;
            assert_refused_sentence(r, &format!("{role} storing through the function {what}"));
        }
        // Another Tenant is refused as such, before any Version is read.
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
        let r = tx
            .execute_typed(
                STORE_SENTENCE,
                &[
                    (&t2, Type::UUID),
                    (&s.e2_open, Type::UUID),
                    (&"A forged Sentence.", Type::TEXT),
                ],
            )
            .await;
        assert_eq!(
            r.as_ref().err().and_then(|e| e.code()),
            Some(&SqlState::INSUFFICIENT_PRIVILEGE),
            "{role} naming another Tenant: {r:?}"
        );
        // Another Tenant's and another Scope's Sentences are not there to
        // read.
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
        let seen: i64 = tx
            .query_typed("select count(*) from gnomon.sentence", &[])
            .await
            .unwrap()[0]
            .get(0);
        assert_eq!(seen, 0, "{role} saw another Scope's or Tenant's Sentences");
        tx.rollback().await.unwrap();
    }
    assert_eq!(
        versions_and_sentences(&w.db).await,
        before,
        "no Version, Recorded time or Sentence changed"
    );
}

#[tokio::test]
async fn storing_a_sentence_writes_no_version_and_changes_no_recorded_time() {
    let s = sentenced().await;
    let w = &s.e.n.w;
    let versions = || async {
        w.db.admin()
            .await
            .query_typed(
                "select format('%s %s %s %s %s', id, recorded_from, recorded_to, props, written_in)
                 from gnomon.version order by 1",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get::<_, String>(0))
            .collect::<Vec<_>>()
    };
    let before = versions().await;
    for (role, sentence) in [(USER, "First."), (WORKER, "Second."), (USER, "Second.")] {
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
        tx.execute_typed(
            STORE_SENTENCE,
            &[
                (&w.t1, Type::UUID),
                (&s.e.e1_open, Type::UUID),
                (&sentence, Type::TEXT),
            ],
        )
        .await
        .unwrap();
        tx.commit().await.unwrap();
    }
    assert_eq!(versions().await, before);
}

/// The search texts of a Tenant's Scope that have the hash of a full vector
/// and bits, and its full vectors, read past RLS.
async fn scope_embedding_rows(
    db: &TestDb,
    tenant: Uuid,
    scope: &str,
) -> (Vec<String>, Vec<String>) {
    let admin = db.admin().await;
    let read = |sql: &'static str| {
        let admin = &admin;
        let scope = scope.to_owned();
        async move {
            admin
                .query_typed(sql, &[(&tenant, Type::UUID), (&scope, Type::TEXT)])
                .await
                .unwrap()
                .iter()
                .map(|r| r.get::<_, String>(0))
                .collect::<Vec<_>>()
        }
    };
    (
        read(
            "select id || ' ' || text_hash from gnomon.search_text
             where tenant_id = $1 and scope = $2 and q is not null order by 1",
        )
        .await,
        read(
            "select text_hash from gnomon.embedding where tenant_id = $1 and scope = $2
             order by 1",
        )
        .await,
    )
}

#[tokio::test]
async fn a_replaced_sentence_leaves_no_embedding_of_its_old_text_and_touches_no_other_scope() {
    let s = sentenced().await;
    let w = &s.e.n.w;
    let store = Store::connect(&w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let mut rng = support::vectors::Rng::new(260);
    let vector = rng.unit();
    let text = "Its own Sentence.";
    let hash = sha256(&w.db, text).await;
    // The same text, embedded with the same vector, in Tenant one's support
    // and billing and in Tenant two's support.
    for (t, scope, version) in [
        (w.t1, "support", s.e.e1_open),
        (w.t1, "billing", s.billing_open),
        (w.t2, "support", s.e2_open),
    ] {
        let caller = store.as_worker(TenantId(t), Scope::new(scope), None);
        caller
            .store_sentence(TenantId(t), gnomon::VersionId(version), text)
            .await
            .unwrap();
        caller
            .store_embedding(TenantId(t), &Scope::new(scope), &hash, &vector)
            .await
            .unwrap();
    }
    let billing = scope_embedding_rows(&w.db, w.t1, "billing").await;
    let other_tenant = scope_embedding_rows(&w.db, w.t2, "support").await;
    assert_eq!(billing.1, vec![hash.clone()]);

    for role in [USER, WORKER] {
        // A caller deletes no embedding row itself, its own Scope's included.
        for table in ["embedding", "search_text"] {
            let mut client = w.db.login().await;
            let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
            let r = tx
                .execute_typed(&format!("delete from gnomon.{table}"), &[])
                .await;
            assert_refused(r, &format!("{role} deleting from gnomon.{table}"));
        }
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
        let r = tx
            .execute_typed("truncate gnomon.search_text cascade", &[])
            .await;
        assert_refused(r, &format!("{role} truncating gnomon.search_text"));

        // Replacing its Sentence removes the old text's embedding, in the
        // same transaction, and only its own.
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(w.t1, &["support"])).await;
        tx.execute_typed(
            STORE_SENTENCE,
            &[
                (&w.t1, Type::UUID),
                (&s.e.e1_open, Type::UUID),
                (&"A new Sentence.", Type::TEXT),
            ],
        )
        .await
        .unwrap();
        let left: i64 = tx
            .query_typed(
                "select (select count(*) from gnomon.search_text
                         where version_id = $1 and (q is not null or text_hash = $2))
                      + (select count(*) from gnomon.embedding where text_hash = $2)",
                &[(&s.e.e1_open, Type::UUID), (&hash, Type::TEXT)],
            )
            .await
            .unwrap()[0]
            .get(0);
        assert_eq!(left, 0, "{role} still sees the old text's embedding");
        let hits = tx
            .query_typed(
                "select id from gnomon.search_vector($1, $2, now(), null, 10)",
                &[(&w.t1, Type::UUID), (&vector, Type::FLOAT4_ARRAY)],
            )
            .await
            .unwrap();
        assert!(hits.is_empty(), "{role} found the old text by vector");
        tx.rollback().await.unwrap();
    }

    // Committed by the Store, as the Pipeline would.
    store
        .as_worker(TenantId(w.t1), Scope::new("support"), None)
        .store_sentence(
            TenantId(w.t1),
            gnomon::VersionId(s.e.e1_open),
            "A new Sentence.",
        )
        .await
        .unwrap();
    assert_eq!(
        scope_embedding_rows(&w.db, w.t1, "support").await,
        (vec![], vec![])
    );
    assert_eq!(scope_embedding_rows(&w.db, w.t1, "billing").await, billing);
    assert_eq!(
        scope_embedding_rows(&w.db, w.t2, "support").await,
        other_tenant
    );
    // No row of any table names the old text in that Scope.
    let admin = w.db.admin().await;
    let residue: Vec<String> = support::erasure::every_row(&admin)
        .await
        .into_iter()
        .filter(|r| r.contains(&hash) && r.contains(&s.e.e1_open.to_string()))
        .collect();
    assert_eq!(residue, Vec::<String>::new());
    support::erasure::assert_no_unused_full_vector(&admin).await;
}

const LIST_GAPS: &str = "select kind, id, text_hash, embed_text
     from gnomon.list_gaps($1, $2, null, null, null, 1000)";

/// Every ID of a row of a Tenant's Scope that a gap can name: its Versions,
/// Nodes, Summaries and Communities, read past RLS.
async fn ids_in(db: &TestDb, tenant: Uuid, scope: &str) -> std::collections::HashSet<Uuid> {
    db.admin()
        .await
        .query_typed(
            "select id from gnomon.version where tenant_id = $1 and scope = $2
             union all select id from gnomon.node where tenant_id = $1 and scope = $2
             union all select id from gnomon.summary where tenant_id = $1 and scope = $2
             union all select id from gnomon.community where tenant_id = $1 and scope = $2",
            &[(&tenant, Type::UUID), (&scope, Type::TEXT)],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

#[tokio::test]
async fn the_gap_listing_names_only_the_callers_tenant_and_scope() {
    let s = sentenced().await;
    let w = &s.e.n.w;
    let (t1, t2) = (w.t1, w.t2);
    // Each other Scope has gaps of its own: an Edge Version of billing has
    // no Sentence and the other's Sentence no embedding, and Tenant two's
    // Node has no Summary.
    let store = Store::connect(&w.db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let (_, unsentenced) = store
        .as_worker(TenantId(t1), Scope::new("billing"), None)
        .create_edge(
            &gnomon::NewEdge {
                tenant: Some(TenantId(t1)),
                scope: Scope::new("billing"),
                kind: gnomon::ROOT_EDGE_KIND.into(),
                source: gnomon::NodeId(s.e.billing_node),
                target: gnomon::NodeId(s.e.billing_node),
            },
            &gnomon::Patch::new(
                EpisodeId(w.t1_billing),
                gnomon::ValidTime::UNKNOWN,
                Default::default(),
            ),
        )
        .await
        .unwrap();
    let billing_gaps: Vec<String> = store
        .as_worker(TenantId(t1), Scope::new("billing"), None)
        .list_gaps(TenantId(t1), &Scope::new("billing"), None, 1000)
        .await
        .unwrap()
        .gaps
        .iter()
        .map(|g| format!("{g:?}"))
        .collect();
    let unsentenced = unsentenced.opened[0].0.to_string();
    assert!(
        billing_gaps
            .iter()
            .any(|g| g.starts_with("Sentence ") && g.contains(&unsentenced)),
        "{billing_gaps:?}"
    );
    assert!(!ids_in(&w.db, t2, "support").await.is_empty());
    let support_ids = ids_in(&w.db, t1, "support").await;
    // The hashes of the texts to embed and of the names of support alone.
    let support_hashes: std::collections::HashSet<String> =
        w.db.admin()
            .await
            .query_typed(
                "select text_hash from gnomon.search_text
                 where tenant_id = $1 and scope = 'support' and text_hash is not null
                 union select text_hash from gnomon.node_name
                 where tenant_id = $1 and scope = 'support'",
                &[(&t1, Type::UUID)],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();

    for role in [USER, WORKER] {
        let mut listings = Vec::new();
        for scopes in [&["support"][..], &["support", "billing"][..]] {
            let mut client = w.db.login().await;
            let tx = as_caller(&mut client, role, &claims(t1, scopes)).await;
            let rows = tx
                .query_typed(LIST_GAPS, &[(&t1, Type::UUID), (&"support", Type::TEXT)])
                .await
                .unwrap();
            type Listed = (String, Option<Uuid>, Option<String>, Option<String>);
            let listed: Vec<Listed> = rows
                .iter()
                .map(|r| (r.get(0), r.get(1), r.get(2), r.get(3)))
                .collect();
            assert!(!listed.is_empty(), "{role} {scopes:?} listed nothing");
            assert!(listed.iter().any(|g| g.0 == "embedding"), "{listed:?}");
            for (kind, id, hash, text) in &listed {
                // A missing embedding names its text alone, with the hash of
                // that text, and every other gap its ID alone.
                let known = match (kind.as_str(), id, hash, text) {
                    ("embedding", None, Some(hash), Some(text)) => {
                        assert_eq!(hash, &sha256(&w.db, text).await);
                        support_hashes.contains(hash)
                    }
                    (_, Some(id), None, None) if kind != "embedding" => support_ids.contains(id),
                    _ => false,
                };
                assert!(
                    known,
                    "{role} {scopes:?} listed a {kind} gap {id:?} {text:?} outside Tenant one's \
                     support"
                );
            }
            listings.push(listed);
        }
        assert_eq!(
            listings[0], listings[1],
            "{role}: a second Scope changed the listing"
        );

        // A Scope it cannot see, another Tenant, claims of no Tenant, and a
        // page token of no kind are refused.
        for (tenant, scope, claims, what) in [
            (
                t1,
                "billing",
                claims(t1, &["support"]),
                "a Scope it cannot see",
            ),
            (t2, "support", claims(t1, &["support"]), "another Tenant"),
            (
                t2,
                "support",
                claims(t2, &[]),
                "another Tenant's claims with no Scope",
            ),
            (
                t1,
                "support",
                json!({ "role": "authenticated" }).to_string(),
                "claims of no Tenant",
            ),
        ] {
            let mut client = w.db.login().await;
            let tx = as_caller(&mut client, role, &claims).await;
            let r = tx
                .query_typed(LIST_GAPS, &[(&tenant, Type::UUID), (&scope, Type::TEXT)])
                .await;
            assert_refused_write(r, &format!("{role} listing the gaps of {what}"));
            // And so is the listing of one Episode's gaps.
            let mut client = w.db.login().await;
            let tx = as_caller(&mut client, role, &claims).await;
            let r = tx
                .query_typed(
                    "select kind from gnomon.list_episode_gaps($1, $2, $3, 100)",
                    &[
                        (&tenant, Type::UUID),
                        (&scope, Type::TEXT),
                        (&w.t1_support, Type::UUID),
                    ],
                )
                .await;
            assert_refused_write(r, &format!("{role} listing an Episode's gaps of {what}"));
            // And the reading of the failure records.
            let mut client = w.db.login().await;
            let tx = as_caller(&mut client, role, &claims).await;
            let r = tx
                .query_typed(
                    "select kind from gnomon.read_gap_failures($1, $2)",
                    &[(&tenant, Type::UUID), (&scope, Type::TEXT)],
                )
                .await;
            assert_refused_write(r, &format!("{role} reading the failure records of {what}"));
        }
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
        let r = tx
            .query_typed(
                "select id from gnomon.list_gaps($1, 'support', 'version', $2, null, 10)",
                &[(&t1, Type::UUID), (&s.e.e1_open, Type::UUID)],
            )
            .await;
        assert_eq!(
            r.unwrap_err().code(),
            Some(&SqlState::INVALID_PARAMETER_VALUE),
            "{role}: a page token of no kind"
        );
        // A token of a missing embedding names its text's hash and no ID, and
        // one of another kind its ID and no hash. Every token has a kind.
        let id = Some(s.e.e1_open);
        for (kind, id, hash) in [
            (Some("embedding"), None, None),
            (Some("embedding"), id, None),
            (Some("embedding"), id, Some("ab")),
            (Some("sentence"), id, Some("ab")),
            (Some("sentence"), None, Some("ab")),
            (Some("sentence"), None, None),
            (None, id, None),
            (None, None, Some("ab")),
        ] {
            let mut client = w.db.login().await;
            let tx = as_caller(&mut client, role, &claims(t1, &["support"])).await;
            let r = tx
                .query_typed(
                    "select id from gnomon.list_gaps($1, 'support', $2, $3, $4, 10)",
                    &[
                        (&t1, Type::UUID),
                        (&kind, Type::TEXT),
                        (&id, Type::UUID),
                        (&hash, Type::TEXT),
                    ],
                )
                .await;
            assert_eq!(
                r.unwrap_err().code(),
                Some(&SqlState::INVALID_PARAMETER_VALUE),
                "{role}: a {kind:?} token with ID {id:?} and hash {hash:?}"
            );
        }
    }
}

/// A direct call to record or reset a failure names gaps as the Store does:
/// a known kind, and the hash of an embedding's text or the ID of any other
/// gap, never both. Anything else is a bad parameter.
#[tokio::test]
async fn a_direct_call_to_record_or_reset_a_failure_names_gaps_as_the_store_does() {
    let s = sentenced().await;
    let w = &s.e.n.w;
    let t1 = w.t1;
    let id = Some(s.e.e1_open);
    let hash = Some("ab");
    let records: [(Option<&str>, Option<Uuid>, Option<&str>); 4] = [
        (None, id, None),
        (Some("bogus"), id, None),
        (Some("sentence"), id, hash),
        (Some("embedding"), id, hash),
    ];
    let resets: [(Option<&str>, Option<Uuid>, Option<&str>); 5] = [
        (None, id, None),
        (None, None, hash),
        (Some("bogus"), None, None),
        (Some("embedding"), id, None),
        (Some("sentence"), None, hash),
    ];
    let calls = records
        .iter()
        .map(|k| {
            (
                "record",
                "select gnomon.record_gap_failure($1, 'support', $2, $3, $4, 'model.refused')",
                k,
            )
        })
        .chain(resets.iter().map(|k| {
            (
                "reset",
                "select gnomon.reset_gap_failures($1, 'support', $2, $3, $4)",
                k,
            )
        }));
    for (what, sql, (kind, id, hash)) in calls {
        let mut client = w.db.login().await;
        let tx = as_caller(&mut client, WORKER, &claims(t1, &["support"])).await;
        let r = tx
            .query_typed(
                sql,
                &[
                    (&t1, Type::UUID),
                    (kind, Type::TEXT),
                    (id, Type::UUID),
                    (hash, Type::TEXT),
                ],
            )
            .await;
        assert_eq!(
            r.as_ref().err().and_then(|e| e.code()),
            Some(&SqlState::INVALID_PARAMETER_VALUE),
            "{what} {kind:?} {id:?} {hash:?}: {r:?}"
        );
    }
}

#[tokio::test]
async fn the_writer_inserts_a_sentence_and_changes_only_its_text_and_store_sentence_is_its_definer()
{
    let w = world().await;
    let admin = w.db.admin().await;
    for role in ["gnomon_writer"] {
        let table: Vec<String> = admin
            .query_typed(
                "select p from unnest(array['SELECT', 'INSERT', 'UPDATE', 'DELETE',
                                          'TRUNCATE', 'REFERENCES', 'TRIGGER', 'MAINTAIN']) p
                 where has_table_privilege($1, 'gnomon.sentence', p)",
                &[(&role, Type::TEXT)],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        assert_eq!(table, ["SELECT"], "{role} on gnomon.sentence");
        let columns: Vec<String> = admin
            .query_typed(
                "select c || ' ' || p
                 from unnest(array['tenant_id', 'scope', 'version_id', 'sentence']) c,
                      unnest(array['INSERT', 'UPDATE']) p
                 where has_column_privilege($1, 'gnomon.sentence', c, p)
                 order by 1",
                &[(&role, Type::TEXT)],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
        assert_eq!(
            columns,
            [
                "scope INSERT",
                "sentence INSERT",
                "sentence UPDATE",
                "tenant_id INSERT",
                "version_id INSERT"
            ],
            "{role}'s column privileges on gnomon.sentence"
        );
        for table in ["embedding", "search_text"] {
            let deletes: bool = admin
                .query_typed(
                    "select has_table_privilege($1, ('gnomon.' || $2)::regclass, 'DELETE')
                         or has_table_privilege($1, ('gnomon.' || $2)::regclass, 'TRUNCATE')",
                    &[(&role, Type::TEXT), (&table, Type::TEXT)],
                )
                .await
                .unwrap()[0]
                .get(0);
            assert!(!deletes, "{role} may delete from gnomon.{table}");
        }
    }
    let functions = admin
        .query_typed(
            "select p.oid::regprocedure::text, p.prosecdef, p.proconfig,
                    array(select coalesce(nullif(a.grantee, 0)::regrole::text, 'public')
                          from aclexplode(p.proacl) a where a.grantee <> p.proowner
                          order by 1)
             from pg_proc p
             where p.oid in ('gnomon.store_sentence(uuid, uuid, text)'::regprocedure,
                             'gnomon.list_gaps(uuid, text, text, uuid, text, integer)'::regprocedure)
             order by 1",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(functions.len(), 2);
    for f in functions {
        let (name, definer, config, grantees): (String, bool, Vec<String>, Vec<String>) =
            (f.get(0), f.get(1), f.get(2), f.get(3));
        // Storing a Sentence is a write, so it runs as `gnomon_writer`; the
        // gap listing is a read, and runs as the caller.
        assert_eq!(
            definer,
            name.starts_with("gnomon.store_sentence("),
            "{name}"
        );
        assert_eq!(config, ["search_path=pg_catalog, pg_temp"], "{name}");
        assert_eq!(grantees, ["authenticated", "gnomon_worker"], "{name}");
    }
}

// The reads, called directly with another Tenant (#200).

/// A call of each read a caller role may execute that takes a Tenant, by the
/// read's name, naming the Tenant `$1`. The other parameters hold both
/// Tenants' rows, so a call that takes ids names the other Tenant's rows as
/// well as the caller's: the query embedding `$2`, and every Node `$3`, Node
/// Version `$4`, Episode `$5`, Edge `$6`, Edge Version `$7` and Community
/// `$8`. A read that takes one id is called once for each.
fn tenant_read_calls() -> Vec<(&'static str, &'static str)> {
    vec![
        // The Tenant itself, and the check every write runs first. Each read
        // is called in `from`: a stable function in the target list of a
        // subquery whose columns nothing reads is never run.
        ("call_tenant", "select * from gnomon.call_tenant($1)"),
        (
            "check_write_scope",
            "select * from gnomon.check_write_scope($1, 'support')",
        ),
        // The Ontology. A Kind no Tenant ranks has the merge rule `recency`,
        // so only the caller's `ranked` is a row of its own.
        (
            "kind_lineage",
            "select pg_catalog.unnest(gnomon.kind_lineage($1, 'product'))",
        ),
        (
            "kind_merge_rule",
            "select r from gnomon.kind_merge_rule($1, 'product') r where r = 'ranked'",
        ),
        (
            "kind_search",
            "select pg_catalog.unnest(gnomon.kind_search($1, 'product'))",
        ),
        ("read_kind", "select * from gnomon.read_kind($1, 'product')"),
        // Episodes, Nodes, Edges and what cites them.
        (
            "read_episode",
            "select r.* from pg_catalog.unnest($5) e(id), gnomon.read_episode($1, e.id) r",
        ),
        (
            "read_node",
            "select r.* from pg_catalog.unnest($3) n(id),
                             gnomon.read_node($1, n.id, '2024-06-01', null) r",
        ),
        (
            "read_nodes",
            "select * from gnomon.read_nodes($1, $3, '2024-06-01', null)",
        ),
        (
            "sees_node",
            "select n.id from pg_catalog.unnest($3) n(id) where gnomon.sees_node($1, n.id)",
        ),
        (
            "read_edge",
            "select r.* from pg_catalog.unnest($6) x(id),
                             gnomon.read_edge($1, x.id, '2024-06-01', null) r",
        ),
        (
            "read_edge_version",
            "select r.* from pg_catalog.unnest($7) v(id), gnomon.read_edge_version($1, v.id) r",
        ),
        (
            "read_scope_edges",
            "select * from gnomon.read_scope_edges($1, 'support', '2024-06-01', null)",
        ),
        (
            "traverse",
            "select r.* from pg_catalog.unnest($3) n(id),
                             gnomon.traverse($1, n.id, '2024-06-01', null, 'both', null) r",
        ),
        (
            "list_citations",
            "select r.* from pg_catalog.unnest($4) v(id), gnomon.list_citations($1, v.id) r",
        ),
        (
            "list_node_episodes",
            "select r.* from pg_catalog.unnest($3) n(id), gnomon.list_node_episodes($1, n.id) r",
        ),
        (
            "list_statements",
            "select r.* from pg_catalog.unnest($3) n(id), gnomon.list_statements($1, n.id) r",
        ),
        // Summaries and Communities.
        (
            "read_summaries",
            "select r.* from pg_catalog.unnest($3) n(id),
                             gnomon.read_summaries($1, n.id, '2024-06-01', null) r",
        ),
        (
            "read_scope_summaries",
            "select * from gnomon.read_scope_summaries($1, 'support', '2024-06-01', null)",
        ),
        (
            "read_communities",
            "select r.* from pg_catalog.unnest($3) n(id),
                             gnomon.read_communities($1, n.id, '2024-06-01', null) r",
        ),
        (
            "read_community",
            "select r.* from pg_catalog.unnest($8) c(id),
                             gnomon.read_community($1, c.id, '2024-06-01', null) r",
        ),
        (
            "read_scope_communities",
            "select * from gnomon.read_scope_communities($1, 'support')",
        ),
        // The Pipeline's stage records.
        (
            "read_stage_records",
            "select r.* from pg_catalog.unnest($5) e(id), gnomon.read_stage_records($1, e.id) r",
        ),
        (
            "read_stage_usage",
            "select r.* from pg_catalog.unnest($5) e(id), gnomon.read_stage_usage($1, e.id) r",
        ),
        // Search and Resolution.
        // Each source is a branch of its own, with its own Tenant check.
        (
            "search_texts",
            "select * from gnomon.search_texts($1, 'version', $4)
             union all select * from gnomon.search_texts($1, 'community', $8)",
        ),
        (
            "search_full_text",
            "select * from gnomon.search_full_text($1, 'engine', '2024-06-01', null, 10)",
        ),
        (
            "search_vector",
            "select * from gnomon.search_vector($1, $2, '2024-06-01', null, 10)",
        ),
        (
            "search",
            "select * from gnomon.search($1, 'engine', $2, '2024-06-01', null, null, null,
                                         null, null, null, null, null, 10)",
        ),
        (
            "resolve_full_text",
            "select * from gnomon.resolve_full_text($1, 'engine', null, 10)",
        ),
        (
            "resolve_vector",
            "select * from gnomon.resolve_vector($1, $2, null, 10)",
        ),
        (
            "resolve",
            "select * from gnomon.resolve($1, 'engine', $2, null, 10)",
        ),
        (
            "search_mentions",
            "select * from gnomon.search_mentions(
               $1, $3, array_fill('node'::text, array[cardinality($3)]), $3,
               array_fill('support'::text, array[cardinality($3)]), '2024-06-01', null)",
        ),
        (
            "search_connectedness",
            "select * from gnomon.search_connectedness(
               $1, $3, $3, array_fill(null::uuid, array[cardinality($3)]), '2024-06-01', null)",
        ),
        (
            "neighbourhood_edges",
            "select * from gnomon.neighbourhood_edges($1, $3, '2024-06-01', null)",
        ),
        (
            "search_neighbourhood",
            "select * from gnomon.search_neighbourhood($1, $3, 1, '2024-06-01', null, 10)",
        ),
        // The gaps the Pipeline repairs.
        (
            "list_gaps",
            "select * from gnomon.list_gaps($1, 'support', null, null, null, 100)",
        ),
        (
            "list_episode_gaps",
            "select g.* from pg_catalog.unnest($5) e(id),
                             gnomon.list_episode_gaps($1, 'support', e.id, 100) g",
        ),
        (
            "read_gap_failures",
            "select * from gnomon.read_gap_failures($1, 'support')",
        ),
    ]
}

/// One Tenant's rows in `support`, of every kind a read returns: two
/// `product` Nodes, whose Kind marks `tagline` and ranks its merge, each
/// named with the word "engine", a Correction of the first, an Edge each
/// way between them, a Summary of the first and a Community of both, all
/// cited by one Episode, which has stage records. Every text of the Nodes has `embedding`. The Edges'
/// Versions have no Sentence, so they are gaps, and one has a failure
/// recorded.
struct Readable {
    nodes: Vec<Uuid>,
    versions: Vec<Uuid>,
    episode: Uuid,
    edges: Vec<Uuid>,
    edge_versions: Vec<Uuid>,
    community: Uuid,
}

async fn readable(store: &Store, tenant: Uuid, embedding: &[f32]) -> Readable {
    let t = TenantId(tenant);
    let scope = Scope::new("support");
    let caller = store.as_worker(t, scope.clone(), None);
    caller
        .register_kind(&gnomon::NewKind {
            tenant: Some(t),
            name: "product".into(),
            of: gnomon::KindOf::Node,
            parent: None,
            properties: json!({ "type": "object",
                                "properties": { "tagline": { "type": "string" } } }),
            search: vec!["tagline".into()],
        })
        .await
        .unwrap();
    caller
        .set_merge_rule(t, "product", gnomon::MergeRule::Ranked)
        .await
        .unwrap();
    let episode = caller
        .record_episode(&NewEpisode {
            tenant: Some(t),
            scope: scope.clone(),
            content: "two engines".into(),
            reference_time: "2024-01-01T00:00:00Z".parse().unwrap(),
            authority: None,
        })
        .await
        .unwrap();
    let patch = |v: serde_json::Value| {
        gnomon::Patch::new(
            episode,
            gnomon::ValidTime::UNKNOWN,
            match v {
                serde_json::Value::Object(m) => m,
                _ => unreachable!(),
            },
        )
    };
    let mut nodes = Vec::new();
    let mut versions = Vec::new();
    for (name, tagline) in [
        ("Difference Engine", "tabulates polynomials"),
        ("Analytical Engine", "computes Bernoulli numbers"),
    ] {
        let (node, written) = caller
            .create_node(
                &gnomon::NewNode {
                    tenant: Some(t),
                    scope: scope.clone(),
                    kind: "product".into(),
                },
                &patch(json!({ "name": name, "tagline": tagline })),
            )
            .await
            .unwrap();
        nodes.push(node);
        versions.push(written.opened[0].0);
    }
    // A statement for the statement listing: a Correction of the first Node
    // that gives the values it has.
    caller
        .correct_node(
            t,
            nodes[0],
            &patch(json!({ "name": "Difference Engine", "tagline": "tabulates polynomials" })),
        )
        .await
        .unwrap();
    let mut edges = Vec::new();
    let mut edge_versions = Vec::new();
    let mut edge = async |source: gnomon::NodeId, target: gnomon::NodeId| {
        let (id, written) = caller
            .create_edge(
                &gnomon::NewEdge {
                    tenant: Some(t),
                    scope: scope.clone(),
                    kind: gnomon::ROOT_EDGE_KIND.into(),
                    source,
                    target,
                },
                &patch(json!({})),
            )
            .await
            .unwrap();
        edges.push(id.0);
        edge_versions.push(written.opened[0].0);
    };
    edge(nodes[0], nodes[1]).await;
    caller
        .write_summary(
            t,
            &gnomon::NewSummary {
                scope: scope.clone(),
                node: nodes[0],
                content: "the first engine".into(),
                as_of_valid: "2024-03-01T00:00:00Z".parse().unwrap(),
                citations: vec![gnomon::DerivedCitation::of(episode)],
            },
        )
        .await
        .unwrap();
    let gnomon::CommunityId(community) = caller
        .write_community(
            t,
            &gnomon::NewCommunity {
                scope: scope.clone(),
                replaces: vec![],
                inherits: None,
                members: nodes.clone(),
                content: "the engines".into(),
                as_of_valid: "2024-03-01T00:00:00Z".parse().unwrap(),
                citations: vec![gnomon::DerivedCitation::of(episode)],
            },
        )
        .await
        .unwrap();
    caller
        .write_stages(t, &[gnomon::StageWrite::pending(episode, "graph")])
        .await
        .unwrap();
    let claim = caller
        .claim_stage(t, Some(episode), std::time::Duration::from_secs(3600))
        .await
        .unwrap()
        .expect("the graph stage is due");
    caller
        .write_stages(
            t,
            &[gnomon::StageWrite::finish(
                &claim,
                gnomon::StageOutcome::Succeeded,
                vec![gnomon::StageUsage {
                    model: "a-model".into(),
                    calls: 1,
                    input_tokens: 10,
                    output_tokens: 1,
                    cost_usd: None,
                }],
            )],
        )
        .await
        .unwrap();
    let gaps = caller.list_gaps(t, &scope, None, 100).await.unwrap().gaps;
    let mut sentence = None;
    for gap in gaps {
        match &gap {
            gnomon::Gap::Embedding { text_hash, .. } => caller
                .store_embedding(t, &scope, text_hash, embedding)
                .await
                .unwrap(),
            gnomon::Gap::Sentence { .. } => sentence = Some(gap.key()),
            // The second Node has no Summary, which no read here needs.
            gnomon::Gap::Summary { .. } => {}
            other => panic!("an unexpected gap: {other:?}"),
        }
    }
    let sentence = sentence.expect("the Edge's Version is a Sentence gap");
    caller
        .record_gap_failure(t, &scope, &sentence, "model.timeout")
        .await
        .unwrap();
    // The gap listing of an Episode leaves out a gap with a failure, so a
    // second Edge leaves it one to list.
    edge(nodes[1], nodes[0]).await;
    Readable {
        nodes: nodes.iter().map(|n| n.0).collect(),
        versions,
        episode: episode.0,
        edges,
        edge_versions,
        community,
    }
}

#[tokio::test]
async fn every_read_returns_nothing_to_a_direct_call_naming_another_tenant() {
    // Each read names its Tenant explicitly and RLS repeats it, so either
    // keeps a direct call that names another Tenant empty (#200). The Store
    // refuses such a call before it reaches SQL (9GT02); a caller with SQL
    // access is held only by the functions themselves.
    let db = TestDb::migrated().await;
    db.grant_kind_registration(WORKER).await;
    let store = Store::connect(&db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let embedding = support::vectors::Rng::new(200).unit();
    let (a, b) = (Uuid::new_v4(), Uuid::new_v4());
    let rows = [
        readable(&store, a, &embedding).await,
        readable(&store, b, &embedding).await,
    ];
    let both = |of: fn(&Readable) -> Vec<Uuid>| -> Vec<Uuid> { rows.iter().flat_map(of).collect() };
    let nodes = both(|r| r.nodes.clone());
    let versions = both(|r| r.versions.clone());
    let episodes = both(|r| vec![r.episode]);
    let edges = both(|r| r.edges.clone());
    let edge_versions = both(|r| r.edge_versions.clone());
    let communities = both(|r| vec![r.community]);

    // The reads from the catalog: every gnomon function a caller role may
    // execute that runs as the invoker, takes a Tenant first and only reads.
    // A new one fails the test until it has a call.
    let mut client = db.login().await;
    let catalog: Vec<String> = db
        .admin()
        .await
        .query_typed(
            "select p.proname::text
             from pg_proc p
             where p.pronamespace = 'gnomon'::regnamespace and not p.prosecdef
               and p.provolatile <> 'v'
               and p.proargnames[1] = 'p_tenant_id' and p.proargtypes[0] = 'uuid'::regtype
               and (has_function_privilege('authenticated', p.oid, 'EXECUTE')
                    or has_function_privilege('gnomon_worker', p.oid, 'EXECUTE'))
             order by 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    let calls = tenant_read_calls();
    let mut named: Vec<String> = calls.iter().map(|(f, _)| f.to_string()).collect();
    named.sort();
    assert_eq!(
        catalog, named,
        "each caller read that takes a Tenant has a call here"
    );

    // A call naming the caller's own Tenant returns rows. One naming another
    // returns none, or is refused: as a write check or a gap listing refuses
    // it (42501), or as `gnomon.call_tenant` does (9GT02).
    let refusals = [
        SqlState::INSUFFICIENT_PRIVILEGE,
        SqlState::from_code("9GT02"),
    ];
    let mut wrong = Vec::new();
    for role in [USER, WORKER] {
        for (function, sql) in &calls {
            for (tenant, own) in [(a, true), (b, false)] {
                let tx = as_caller(&mut client, role, &claims(a, &["support"])).await;
                let counted = tx
                    .query_typed(
                        &format!("select count(*) from ({sql}) r"),
                        &[
                            (&tenant, Type::UUID),
                            (&embedding, Type::FLOAT4_ARRAY),
                            (&nodes, Type::UUID_ARRAY),
                            (&versions, Type::UUID_ARRAY),
                            (&episodes, Type::UUID_ARRAY),
                            (&edges, Type::UUID_ARRAY),
                            (&edge_versions, Type::UUID_ARRAY),
                            (&communities, Type::UUID_ARRAY),
                        ],
                    )
                    .await
                    .map(|r| r[0].get::<_, i64>(0));
                tx.rollback().await.unwrap();
                let whose = if own { "its own" } else { "another" };
                match counted {
                    Ok(rows) if (rows > 0) != own => wrong.push(format!(
                        "{role} {function} naming {whose} Tenant: {rows} rows"
                    )),
                    Ok(_) => {}
                    Err(e) if !own && e.code().is_some_and(|c| refusals.contains(c)) => {}
                    Err(e) => wrong.push(format!("{role} {function} naming {whose} Tenant: {e:?}")),
                }
            }
        }
    }
    assert!(
        wrong.is_empty(),
        "a direct call naming its own Tenant returns rows and one naming another returns none:\n{}",
        wrong.join("\n")
    );
}
