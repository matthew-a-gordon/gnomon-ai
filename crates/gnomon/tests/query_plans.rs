//! The query plans performance work reads (#124): those the performance suite
//! saves in its records. They run here, in the ordinary suite, because CI does
//! not run the performance suite. The plans of an Erase Episode's reads of a
//! Node's or an Edge's rows (#301, #377) are here too.

#![allow(clippy::unwrap_used)]

mod support;

use std::collections::BTreeSet;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};

use gnomon::{
    AsOf, Mention, NewEpisode, NewNode, Patch, ROOT_NODE_KIND, Retraction, Scope, SearchRequest,
    Store, TenantId, ValidTime,
};
use serde_json::{Value, json};
use support::erasure::World;
use support::perf::Record;
use support::{TestDb, plans};
use tokio_postgres::types::{ToSql, Type};

const SCOPE: &str = "here";

/// A database holding one Node named `alpha` in [`SCOPE`].
async fn one_node() -> (TestDb, TenantId) {
    let db = TestDb::migrated().await;
    let tenant = support::tenant();
    let store = db.store().await;
    let caller = store.as_worker(tenant, Scope::new(SCOPE), None);
    let episode = caller
        .record_episode(&NewEpisode {
            tenant: Some(tenant),
            scope: Scope::new(SCOPE),
            content: "an Episode".into(),
            reference_time: support::utc(2024, 1, 1),
            authority: None,
        })
        .await
        .unwrap();
    let Value::Object(values) = json!({ "name": "alpha" }) else {
        unreachable!()
    };
    caller
        .create_node(
            &NewNode {
                tenant: Some(tenant),
                scope: Scope::new(SCOPE),
                kind: ROOT_NODE_KIND.to_owned(),
            },
            &Patch::new(episode, ValidTime::since(support::utc(2024, 1, 1)), values),
        )
        .await
        .unwrap();
    (db, tenant)
}

/// One Search for `alpha` by a worker of `scope`.
async fn search_alpha(store: &Store, tenant: TenantId, scope: &str) {
    let request = SearchRequest::text("alpha", AsOf::current(support::utc(2025, 1, 1)));
    store
        .as_worker(tenant, Scope::new(scope), None)
        .search(tenant, &request, 10)
        .await
        .unwrap();
}

/// The plans of [`search_alpha`].
async fn search_plans(db: &TestDb, tenant: TenantId, scope: &str) -> Vec<Value> {
    plans::of_call(&db.name, async |store| {
        search_alpha(store, tenant, scope).await
    })
    .await
}

/// Whether any node of any of these plans reads `table`.
fn reads(plans: &[Value], table: &str) -> bool {
    fn in_node(node: &Value, table: &str) -> bool {
        node["Relation Name"] == table
            || node["Plans"]
                .as_array()
                .is_some_and(|children| children.iter().any(|c| in_node(c, table)))
    }
    plans.iter().any(|p| in_node(&p["explain"]["Plan"], table))
}

/// The plan of the statement the Store itself sent, whose text names
/// `function`. auto_explain reports it after the statements nested in it.
fn top_level_plan<'a>(plans: &'a [Value], function: &str) -> &'a Value {
    let last = plans.last().expect("a plan");
    let text = last["explain"]["Query Text"].as_str().unwrap();
    assert!(text.contains(function), "the last plan is of {text}");
    &last["explain"]
}

#[tokio::test]
async fn a_searchs_plans_include_its_nested_statements_as_the_caller() {
    let (db, tenant) = one_node().await;

    let plans = search_plans(&db, tenant, SCOPE).await;
    // The Store's statement scans one function. Only a nested statement shows
    // the token table that function reads.
    assert!(reads(&plans, "search_token"), "{plans:#?}");
    let own = top_level_plan(&plans, "gnomon.search(");
    assert_eq!(own["Plan"]["Actual Rows"].as_f64(), Some(1.0), "{own:#}");

    // Row-level security applies under the caller's role and claims, so a
    // worker of another Scope finds nothing.
    let elsewhere = search_plans(&db, tenant, "elsewhere").await;
    let own = top_level_plan(&elsewhere, "gnomon.search(");
    assert_eq!(own["Plan"]["Actual Rows"].as_f64(), Some(0.0), "{own:#}");
}

#[tokio::test]
async fn a_record_saves_the_plans_of_a_search_and_of_a_resolution_by_class() {
    let (db, tenant) = one_node().await;
    // A name of its own, to find this record among those on disk.
    let case = format!("query_plans_{}", db.name);
    let record = Record::start(&case, &db.name).await;
    let mut written = record.finish(json!({ "numbers": 1 }));

    // The numbers are on disk before a plan is taken.
    let read = |path: &Path| -> Value {
        serde_json::from_str(&std::fs::read_to_string(path).unwrap()).unwrap()
    };
    assert_eq!(read(&written.path)["results"], json!({ "numbers": 1 }));

    written
        .take_plans("a Search class", "alpha", async |store| {
            search_alpha(store, tenant, SCOPE).await
        })
        .await;
    written
        .take_plans("a Resolution class", "alpha", async |store| {
            store
                .as_worker(tenant, Scope::new(SCOPE), None)
                .resolve(tenant, &Mention::text("alpha"), 10)
                .await
                .unwrap();
        })
        .await;

    let saved = read(&written.path);
    std::fs::remove_file(&written.path).unwrap();
    assert_eq!(saved["results"], json!({ "numbers": 1 }));
    let saved = saved["plans"].as_array().expect("the record holds plans");
    let classes: Vec<_> = saved.iter().map(|p| p["class"].as_str().unwrap()).collect();
    assert_eq!(classes, ["a Search class", "a Resolution class"]);
    for (entry, function, table) in [
        (&saved[0], "gnomon.search(", "search_token"),
        (&saved[1], "gnomon.resolve(", "node_name"),
    ] {
        assert_eq!(entry["text"], "alpha");
        let statements = entry["statements"].as_array().unwrap();
        top_level_plan(statements, function);
        assert!(reads(statements, table), "{statements:#?}");
    }
}

/// What `scripts/plans.sh` prints for `sql`, piped to it, on `db` in the
/// harness's container, with `options` of its own and `arguments` for psql:
/// psql's rows, then its notices.
fn plans_script(db: &TestDb, options: &[&str], arguments: &[&str], sql: &str) -> (String, String) {
    let mut run = Command::new(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/../../scripts/plans.sh"
    ))
    .args(options)
    .args([db.name.as_str(), "-At"])
    .args(arguments)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .spawn()
    .expect("run scripts/plans.sh");
    run.stdin.take().unwrap().write_all(sql.as_bytes()).unwrap();
    let out = run.wait_with_output().unwrap();
    let text = |bytes| String::from_utf8_lossy(bytes).into_owned();
    let (rows, notices) = (text(&out.stdout), text(&out.stderr));
    assert!(out.status.success(), "{rows}{notices}");
    (rows, notices)
}

#[tokio::test]
async fn the_plans_script_shows_the_nested_plans_of_a_search_as_a_caller() {
    // The script reaches a container the harness started, not a server that
    // `GNOMON_TEST_DATABASE_URL` names.
    if std::env::var_os("GNOMON_TEST_DATABASE_URL").is_some() {
        return;
    }
    let (db, tenant) = one_node().await;
    let tenant = tenant.0.to_string();
    let search = format!(
        "select 'found', count(*), current_user from gnomon.search(
           '{tenant}', 'alpha', null, '2025-01-01', null, '{{}}', 1, 1, 1, 1, 0.5, 0.5, 10);"
    );

    for role in ["gnomon_worker", "authenticated"] {
        let (rows, notices) =
            plans_script(&db, &["-r", role, "-t", &tenant, "-s", SCOPE], &[], &search);
        assert!(rows.contains(&format!("found|1|{role}")), "{rows}{notices}");
        // A statement nested in the Search reads the token table.
        assert!(notices.contains("Query Text:"), "{notices}");
        assert!(notices.contains("on search_token"), "{notices}");
    }
    // A new connection from inside psql, and a psql told to read no startup
    // file, keep the caller role, which cannot bypass row-level security.
    let reconnect = format!(
        "\\connect {}\n{search}\nselect 'bypass', rolbypassrls, rolsuper from pg_roles
         where rolname = current_user;",
        db.name
    );
    let (rows, notices) = plans_script(&db, &["-t", &tenant, "-s", SCOPE], &["-X"], &reconnect);
    assert!(rows.contains("found|1|gnomon_worker"), "{rows}{notices}");
    assert!(rows.contains("bypass|f|f"), "{rows}{notices}");
    assert!(notices.contains("on search_token"), "{notices}");

    // The caller role is the connection's own, so `reset role` keeps it.
    // `set role none` returns to the superuser.
    let roles = "reset role;
        select 'reset', current_user;
        set role none;
        select 'none', rolsuper from pg_roles where rolname = current_user;";
    let (rows, notices) = plans_script(&db, &[], &[], roles);
    assert!(rows.contains("reset|gnomon_worker"), "{rows}{notices}");
    assert!(rows.contains("none|t"), "{rows}{notices}");

    // A quote or a space in a Scope reaches the claims as it is.
    let claims =
        "select current_setting('request.jwt.claims')::json #>> '{app_metadata,scopes,0}';";
    let odd = r#"a "quoted\" Scope"#;
    let (rows, notices) = plans_script(&db, &["-s", odd], &[], claims);
    assert!(rows.lines().any(|l| l == odd), "{rows}{notices}");

    // Under the claims of another Scope, the same Search finds nothing.
    let (rows, notices) = plans_script(&db, &["-t", &tenant, "-s", "elsewhere"], &[], &search);
    assert!(rows.contains("found|0|gnomon_worker"), "{rows}{notices}");
}

/// Loads `n` Nodes and `n` Edges between them in `w`'s Scope, with one
/// statement, bound statement, Contribution and Version about each and one
/// Community member for each Node, and analyzes every table. They go in as the
/// superuser with triggers and foreign keys off, so they need no Episode or
/// Contribution of their own. Their IDs are time-ordered, as the Store's are,
/// so the Nodes and Edges a test writes afterwards sort after them.
async fn load_other_rows(w: &World, n: i32) {
    let mut admin = w.db.admin().await;
    let tx = admin.transaction().await.unwrap();
    tx.batch_execute(
        "set local session_replication_role = replica;
         create temporary table loaded (i int, node_id uuid, edge_id uuid) on commit drop;",
    )
    .await
    .unwrap();
    tx.execute_typed(
        "insert into loaded select i, gnomon.uuid_v7(), gnomon.uuid_v7()
         from generate_series(1, $1) i",
        &[(&n, Type::INT4)],
    )
    .await
    .unwrap();
    let scope = support::erasure::SCOPE;
    for insert in [
        "insert into gnomon.node (tenant_id, scope, id, kind)
         select $1, $2, node_id, 'account' from loaded",
        "insert into gnomon.edge (tenant_id, scope, id, kind, source_id, target_id)
         select $1, $2, edge_id, 'owns', node_id, node_id from loaded",
        "insert into gnomon.statement (
           tenant_id, scope, node_id, edge_id, episode_id, kind,
           valid_from, valid_from_precision, valid_to, valid_to_precision,
           episode_reference_time, episode_recorded_at)
         select $1, $2, x.node_id, x.edge_id, gen_random_uuid(), 'retraction',
                '-infinity', 'unknown', 'infinity', 'unknown', now(), now()
         from loaded l
         cross join lateral (values (l.node_id, null::uuid), (null, l.edge_id))
           x(node_id, edge_id)",
        "insert into gnomon.bound_statement (
           tenant_id, scope, node_id, edge_id, episode_id, contribution_id, side, kind,
           bound_at, bound_precision, episode_reference_time, episode_recorded_at, merge_rule)
         select $1, $2, x.node_id, x.edge_id, gen_random_uuid(), l.i, 'from', 'refinement',
                now(), 'instant', now(), now(), 'recency'
         from loaded l
         cross join lateral (values (l.node_id, null::uuid), (null, l.edge_id))
           x(node_id, edge_id)",
        "insert into gnomon.contribution (
           tenant_id, scope, node_id, edge_id, episode_id, property, value,
           valid_from, valid_from_precision, valid_to, valid_to_precision,
           episode_reference_time, episode_recorded_at, merge_rule)
         select $1, $2, x.node_id, x.edge_id, gen_random_uuid(), 'plan', '1'::jsonb,
                '-infinity', 'unknown', 'infinity', 'unknown', now(), now(), 'recency'
         from loaded l
         cross join lateral (values (l.node_id, null::uuid), (null, l.edge_id))
           x(node_id, edge_id)",
        "insert into gnomon.version (
           tenant_id, scope, node_id, edge_id, props,
           valid_from, valid_from_precision, valid_to, valid_to_precision, merge_rule)
         select $1, $2, x.node_id, x.edge_id, '{\"plan\": 1}'::jsonb,
                '-infinity', 'unknown', 'infinity', 'unknown', 'recency'
         from loaded l
         cross join lateral (values (l.node_id, null::uuid), (null, l.edge_id))
           x(node_id, edge_id)",
        "insert into gnomon.community_member (tenant_id, scope, community_id, node_id)
         select $1, $2, gen_random_uuid(), node_id from loaded",
    ] {
        tx.execute_typed(insert, &[(&w.tenant.0, Type::UUID), (&scope, Type::TEXT)])
            .await
            .unwrap();
    }
    tx.commit().await.unwrap();
    admin.batch_execute("analyze").await.unwrap();
}

/// A read of one table in a plan.
struct Read {
    table: String,
    /// The index it went through, or the node's type when it went through
    /// none.
    through: String,
    /// The shared blocks it touched each time it ran.
    blocks: f64,
}

/// The index of a scan node: its own, or those of the bitmap scans under it.
fn through(node: &Value) -> String {
    let mut indexes = vec![];
    fn collect(node: &Value, indexes: &mut Vec<String>) {
        if let Some(index) = node["Index Name"].as_str() {
            indexes.push(index.to_owned());
        }
        for child in node["Plans"].as_array().into_iter().flatten() {
            collect(child, indexes);
        }
    }
    collect(node, &mut indexes);
    if indexes.is_empty() {
        node["Node Type"].as_str().unwrap().to_owned()
    } else {
        indexes.join(" and ")
    }
}

/// Each read of one of `tables` under `node`, a node of a plan. The delete or
/// update that holds the reads is not one, and a node that never ran is not
/// either.
fn table_reads(node: &Value, tables: &[&str], out: &mut Vec<Read>) {
    let loops = node["Actual Loops"].as_f64();
    if let Some(table) = node["Relation Name"].as_str()
        && tables.contains(&table)
        && node["Node Type"] != "ModifyTable"
        && loops.is_some_and(|loops| loops > 0.0)
    {
        let number = |key: &str| node[key].as_f64().unwrap();
        let blocks = number("Shared Hit Blocks") + number("Shared Read Blocks");
        out.push(Read {
            table: table.to_owned(),
            through: through(node),
            blocks: blocks / number("Actual Loops"),
        });
    }
    for child in node["Plans"].as_array().into_iter().flatten() {
        table_reads(child, tables, out);
    }
}

/// The tables whose reads an Erase Episode makes by the Node or Edge, or by
/// the Episode.
const NODE_TABLES: [&str; 5] = [
    "statement",
    "bound_statement",
    "contribution",
    "version",
    "community_member",
];

/// The shared blocks a read may touch each time it runs: the pages from an
/// index's root to one leaf, its metapage, and the next leaf when the key ends
/// one. A read of the whole Scope, or of the whole Tenant's part of an index,
/// touches tens or hundreds.
const PROBE_BLOCKS: f64 = 6.0;

/// The same for a history guard, which looks up the three Nodes and Edges the
/// Episode touched in one read: a descent for each, and the pages of their
/// rows.
const GUARD_BLOCKS: f64 = 16.0;

/// Each read the test follows, as the check it belongs to, its table and the
/// index it goes through.
const EXPECTED_READS: [(&str, &str, &str); 21] = [
    ("foreign key check", "statement", "statement_node"),
    ("foreign key check", "statement", "statement_edge"),
    (
        "foreign key check",
        "bound_statement",
        "bound_statement_node",
    ),
    (
        "foreign key check",
        "bound_statement",
        "bound_statement_edge",
    ),
    (
        "probe before a Node is deleted",
        "statement",
        "statement_node",
    ),
    (
        "probe before a Node is deleted",
        "bound_statement",
        "bound_statement_node",
    ),
    (
        "probe before a Node is deleted",
        "contribution",
        "contribution_node",
    ),
    ("probe before a Node is deleted", "version", "version_as_of"),
    (
        "probe before a Node is deleted",
        "community_member",
        "community_member_node",
    ),
    (
        "probe before an Edge is deleted",
        "statement",
        "statement_edge",
    ),
    (
        "probe before an Edge is deleted",
        "bound_statement",
        "bound_statement_edge",
    ),
    (
        "probe before an Edge is deleted",
        "contribution",
        "contribution_edge",
    ),
    (
        "probe before an Edge is deleted",
        "version",
        "version_edge_as_of",
    ),
    ("history guard", "contribution", "contribution_versioned"),
    ("history guard", "version", "version_no_overlap"),
    (
        "history guard",
        "bound_statement",
        "bound_statement_versioned",
    ),
    (
        "delete of the Episode's bound statements",
        "bound_statement",
        "bound_statement_episode",
    ),
    (
        "delete of the Episode's bound statements",
        "bound_statement",
        "bound_statement_contribution",
    ),
    (
        "delete of the Episode's bound statements",
        "contribution",
        "contribution_episode",
    ),
    (
        "delete of a Retraction's statement",
        "statement",
        "statement_pkey",
    ),
    (
        "reset of statements that name a Version",
        "statement",
        "statement_versioned",
    ),
];

/// What an Erase Episode's reads of a Node's or an Edge's rows go through
/// (#301, #377), on analyzed tables that hold 10,000 rows of each kind.
#[tokio::test]
async fn an_erasures_reads_of_a_node_or_an_edge_go_through_an_index() {
    let w = World::new().await;
    // Enough rows of other Nodes and Edges that a read of the whole Scope
    // costs hundreds of blocks, and a read of the Tenant's part of an index
    // tens.
    load_other_rows(&w, 5_000).await;
    let e = w.episode(support::utc(2024, 1, 1), None).await;
    let r = w.episode(support::utc(2024, 2, 1), None).await;
    // Two Nodes and an Edge that only `e` holds, so its Erasure deletes all
    // three.
    let plan = json!({ "plan": "basic" });
    let account = w.node("account", e, ValidTime::UNKNOWN, plan).await;
    let name = json!({ "name": "Acme" });
    let company = w.node("company", e, ValidTime::UNKNOWN, name).await;
    let share = json!({ "share": 100 });
    w.edge(account, company, e, ValidTime::UNKNOWN, share).await;
    // A Retraction by another Episode of a Version only `e` supplied, which
    // the Erasure deletes with the statement that records it.
    let version = w.read(account, support::utc(2024, 1, 1)).await.unwrap().id;
    let retraction = Retraction {
        episode: r,
        version,
    };
    w.caller()
        .retract_node_version(w.tenant, account, &retraction)
        .await
        .unwrap();
    // The planner's statistics cover the Nodes and Edge under test too.
    w.db.admin().await.batch_execute("analyze").await.unwrap();

    let plans = plans::of_rolled_back_write(
        &w.db.name,
        &w.claims(),
        "select from gnomon.erase_episode($1, $2)",
        &[(&w.tenant.0, Type::UUID), (&e.0, Type::UUID)],
    )
    .await;

    let mut checks = BTreeSet::new();
    for plan in &plans {
        let text = plan["explain"]["Query Text"].as_str().unwrap();
        // The foreign keys on a Node or an Edge. An Erasure also checks those
        // on an Episode and a Contribution, which this test leaves out. Nor
        // does it follow the foreign key checks on Contributions, Versions
        // and Community members: each gives the Scope, which their indexes
        // have always led with.
        let of_node_or_edge = text.contains("\"node_id\"") || text.contains("\"edge_id\"");
        let (check, tables, blocks): (_, &[&str], f64) = if text.contains("FOR KEY SHARE")
            && of_node_or_edge
        {
            (
                "foreign key check",
                &["statement", "bound_statement"],
                PROBE_BLOCKS,
            )
        } else if text.contains("delete from gnomon.edge e") {
            (
                "probe before an Edge is deleted",
                &NODE_TABLES,
                PROBE_BLOCKS,
            )
        } else if text.contains("delete from gnomon.node n") {
            ("probe before a Node is deleted", &NODE_TABLES, PROBE_BLOCKS)
        } else if text.contains("versioned_id = any(v_touched)") {
            // One descent for each of the three Nodes and Edges the
            // Episode touched, and the pages of their rows.
            ("history guard", &NODE_TABLES, GUARD_BLOCKS)
        } else if text.contains("delete from gnomon.bound_statement b")
            && text.contains("p_episode_id")
        {
            (
                "delete of the Episode's bound statements",
                &NODE_TABLES,
                PROBE_BLOCKS,
            )
        } else if text.contains("delete from gnomon.statement s") && text.contains("v_retractions")
        {
            (
                "delete of a Retraction's statement",
                &NODE_TABLES,
                PROBE_BLOCKS,
            )
        } else if text.contains("update gnomon.statement s set version_id = null") {
            (
                "reset of statements that name a Version",
                &NODE_TABLES,
                PROBE_BLOCKS,
            )
        } else {
            continue;
        };
        let mut reads = vec![];
        table_reads(&plan["explain"]["Plan"], tables, &mut reads);
        for read in reads {
            assert!(
                read.blocks <= blocks,
                "a {check} through {} touched {} blocks of {}: {plan:#}",
                read.through,
                read.blocks,
                read.table,
            );
            checks.insert((check, read.table, read.through));
        }
    }
    let expected: BTreeSet<_> = EXPECTED_READS
        .map(|(check, table, index)| (check, table.to_owned(), index.to_owned()))
        .into();
    assert_eq!(checks, expected, "{plans:#?}");
}

/// The shared blocks a delete of one table's rows may touch when it deletes
/// those of three Nodes and Edges: a descent for each and the pages of their
/// rows. A scan of the table, which at 10,000 rows is over two hundred blocks,
/// fails it.
const DELETE_BLOCKS: f64 = 24.0;

/// What an Erase Node, an Erase Edge and an Erase Scope read to delete the
/// statements, bound statements and Contributions of the Nodes and Edges they
/// erase (#409), on analyzed tables that hold 10,000 rows of each kind of
/// other Nodes and Edges. The IDs they delete may lie in several Scopes, so
/// the deletes cannot name one.
#[tokio::test]
async fn an_erasures_deletes_of_a_nodes_or_an_edges_rows_go_through_an_index() {
    let w = World::new().await;
    load_other_rows(&w, 5_000).await;
    let e = w.episode(support::utc(2024, 1, 1), None).await;
    let account = w
        .node("account", e, ValidTime::UNKNOWN, json!({ "plan": "basic" }))
        .await;
    let company = w
        .node("company", e, ValidTime::UNKNOWN, json!({ "name": "Acme" }))
        .await;
    let share = w
        .edge(
            account,
            company,
            e,
            ValidTime::UNKNOWN,
            json!({ "share": 100 }),
        )
        .await;
    // A Scope of its own that holds little, to erase whole.
    let other = "billing";
    let other_episode = w
        .episode_in(other, support::utc(2024, 1, 1), "an account")
        .await;
    let a = w
        .node_in(other, "account", other_episode, json!({ "plan": "basic" }))
        .await;
    let b = w
        .node_in(other, "company", other_episode, json!({ "name": "Acme" }))
        .await;
    w.edge_in(other, a, b, other_episode, json!({ "share": 100 }))
        .await;
    // An Edge of that Scope that joins a Node of the first, so that erasing
    // the Node deletes rows in two Scopes.
    w.edge_in(other, account, b, other_episode, json!({ "share": 50 }))
        .await;
    w.db.admin().await.batch_execute("analyze").await.unwrap();
    let other_claims = json!({
        "role": "gnomon_worker",
        "app_metadata": { "tenant_id": w.tenant.0.to_string(), "scopes": [other] }
    })
    .to_string();

    let mut deletes = BTreeSet::new();
    for (erasure, claims, sql, id) in [
        (
            "Erase Node",
            w.claims(),
            "select from gnomon.erase_node($1, $2)",
            (&account.0 as &(dyn ToSql + Sync), Type::UUID),
        ),
        (
            "Erase Edge",
            w.claims(),
            "select from gnomon.erase_edge($1, $2)",
            (&share.0 as &(dyn ToSql + Sync), Type::UUID),
        ),
        (
            "Erase Scope",
            other_claims,
            "select from gnomon.erase_scope($1, $2)",
            (&other as &(dyn ToSql + Sync), Type::TEXT),
        ),
    ] {
        let tenant = (&w.tenant.0 as &(dyn ToSql + Sync), Type::UUID);
        let plans = plans::of_rolled_back_write(&w.db.name, &claims, sql, &[tenant, id]).await;
        for plan in &plans {
            let text = plan["explain"]["Query Text"].as_str().unwrap();
            if !text.contains("p_ids") {
                continue;
            }
            for table in ["statement", "bound_statement", "contribution"] {
                if !text.contains(&format!("delete from gnomon.{table} ")) {
                    continue;
                }
                let mut reads = vec![];
                table_reads(&plan["explain"]["Plan"], &[table], &mut reads);
                for read in reads {
                    assert!(
                        read.blocks <= DELETE_BLOCKS,
                        "{erasure}'s delete of {table} through {} touched {} blocks: {plan:#}",
                        read.through,
                        read.blocks,
                    );
                    // The Scope an Erase Scope erases holds a few rows, so the
                    // planner may use any index that leads with it. The
                    // bound on the blocks is what fails a scan of the table.
                    let through = if erasure == "Erase Scope" {
                        "an index".to_owned()
                    } else {
                        read.through
                    };
                    deletes.insert((erasure, read.table, through));
                }
            }
        }
    }
    let expected: BTreeSet<_> = [
        ("Erase Node", "statement", "statement_versioned"),
        ("Erase Node", "bound_statement", "bound_statement_versioned"),
        ("Erase Node", "contribution", "contribution_versioned"),
        ("Erase Edge", "statement", "statement_versioned"),
        ("Erase Edge", "bound_statement", "bound_statement_versioned"),
        ("Erase Edge", "contribution", "contribution_versioned"),
        ("Erase Scope", "statement", "an index"),
        ("Erase Scope", "bound_statement", "an index"),
        ("Erase Scope", "contribution", "an index"),
    ]
    .map(|(erasure, table, index)| (erasure, table.to_owned(), index.to_owned()))
    .into();
    assert_eq!(deletes, expected);
}
