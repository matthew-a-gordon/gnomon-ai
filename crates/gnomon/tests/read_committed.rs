//! Every Store write runs at READ COMMITTED (ADR-0026, #132).
//!
//! The Store opens each transaction, single call or caller-held, at READ
//! COMMITTED whatever the server's, database's, role's or connection's
//! default. Every function a caller can execute that writes or erases
//! refuses a transaction at REPEATABLE READ or SERIALIZABLE before it changes
//! anything, so a caller of raw SQL cannot run one there either. Reads run at
//! any level.

#![allow(clippy::unwrap_used)]

mod support;

use gnomon::{NewEpisode, NewNode, Patch, Scope, Store, ValidTime};
use serde_json::{Map, json};
use support::TestDb;
use support::wire::{self, Sent};

/// The levels above READ COMMITTED, as `default_transaction_isolation` and
/// `begin isolation level` spell them.
const HIGHER_LEVELS: [&str; 2] = ["repeatable read", "serializable"];

/// The statement that opens every Store transaction as `role`.
fn begin_as(role: &str) -> String {
    format!("begin isolation level read committed; set local role {role}")
}

/// The statement that opened each transaction the client sent, in order.
fn begins(sent: &[Sent]) -> Vec<String> {
    sent.iter()
        .filter_map(|m| match m {
            Sent::Query(q) if q.trim().to_ascii_lowercase().starts_with("begin") => {
                Some(q.trim().to_owned())
            }
            Sent::Parse { sql, .. } if sql.trim().to_ascii_lowercase().starts_with("begin") => {
                Some(sql.trim().to_owned())
            }
            _ => None,
        })
        .collect()
}

#[tokio::test]
async fn under_a_higher_default_single_calls_and_a_transaction_write_at_read_committed() {
    for level in HIGHER_LEVELS {
        let db = TestDb::migrated().await;
        db.set_default_isolation(level).await;
        let (proxy, log) = wire::record(db.server_addr().await).await;
        let store = Store::connect(&db.login_url_through(proxy), &support::connect_options())
            .await
            .unwrap();
        let t = support::tenant();
        let scope = Scope::new("support");
        let worker = store.as_worker(t, scope.clone(), None);
        let episode = |content: &str| NewEpisode {
            tenant: Some(t),
            scope: scope.clone(),
            content: content.to_owned(),
            reference_time: support::utc(2024, 1, 1),
            authority: None,
        };
        let new_node = NewNode {
            tenant: Some(t),
            scope: scope.clone(),
            kind: gnomon::ROOT_NODE_KIND.into(),
        };
        let named = |name: &str| -> Map<String, serde_json::Value> {
            serde_json::from_value(json!({ "name": name })).unwrap()
        };

        // Single calls.
        let ep = worker.record_episode(&episode("A single call.")).await;
        let ep = ep.unwrap_or_else(|e| panic!("{level}: record_episode: {e:?}"));
        let (node, _) = worker
            .create_node(&new_node, &Patch::new(ep, ValidTime::UNKNOWN, named("one")))
            .await
            .unwrap_or_else(|e| panic!("{level}: create_node: {e:?}"));
        worker
            .write_node(t, node, &Patch::new(ep, ValidTime::UNKNOWN, named("two")))
            .await
            .unwrap_or_else(|e| panic!("{level}: write_node: {e:?}"));

        // A caller-held transaction of several calls.
        let mut tx = worker.transaction(t).await.unwrap();
        let ep2 = tx
            .record_episode(&episode("In a transaction."))
            .await
            .unwrap_or_else(|e| panic!("{level}: record_episode in a transaction: {e:?}"));
        tx.create_node(
            &new_node,
            &Patch::new(ep2, ValidTime::UNKNOWN, named("three")),
        )
        .await
        .unwrap_or_else(|e| panic!("{level}: create_node in a transaction: {e:?}"));
        tx.commit()
            .await
            .unwrap_or_else(|e| panic!("{level}: commit: {e:?}"));

        assert!(worker.read_episode(t, ep2).await.unwrap().is_some());

        // The schema check, the three single calls, the transaction and the
        // read, each opened with the level in the same one simple query.
        let begins = begins(&log.sent());
        assert_eq!(begins.len(), 6, "{level}: {begins:#?}");
        assert_eq!(begins[0], begin_as("authenticated"), "{level}");
        for b in &begins[1..] {
            assert_eq!(*b, begin_as("gnomon_worker"), "{level}: {begins:#?}");
        }
    }
}

// Raw SQL at each level, as any SQL client could send it.

use support::erasure::{SCOPE, World, gnomon_tables, rows_of};
use tokio_postgres::types::Type;
use tokio_postgres::{Client, IsolationLevel};

/// The gnomon functions that `filter`, a condition on `pg_proc p`, selects,
/// each with its arguments as name and type, in order.
async fn functions_where(admin: &Client, filter: &str) -> Vec<(String, Vec<String>)> {
    admin
        .query_typed(
            &format!(
                "select p.oid::regprocedure::text,
                        array(select format('%s %s', coalesce(p.proargnames[i], ''),
                                            pg_catalog.format_type(t, null))
                              from unnest(p.proargtypes) with ordinality a(t, i) order by i)
                 from pg_proc p
                 where p.pronamespace = 'gnomon'::regnamespace and ({filter})
                 order by 1"
            ),
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

/// The functions a caller can execute that write or erase, from the
/// catalog: every gnomon definer function but the search index trigger,
/// which no role executes. A new write function must be a definer
/// (`sql_boundary.rs`), so it joins this list as it is created, and the
/// refusal test fails until it refuses the higher levels too.
async fn writing_functions(admin: &Client) -> Vec<(String, Vec<String>)> {
    functions_where(
        admin,
        "p.prosecdef and p.prorettype <> 'pg_catalog.trigger'::regtype",
    )
    .await
}

/// The functions a caller role executes that run as the invoker: the reads
/// and the helpers they call, from the catalog.
async fn caller_read_functions(admin: &Client) -> Vec<(String, Vec<String>)> {
    functions_where(
        admin,
        "not p.prosecdef
         and (has_function_privilege('authenticated', p.oid, 'EXECUTE')
              or has_function_privilege('gnomon_worker', p.oid, 'EXECUTE'))",
    )
    .await
}

/// A call of `function` with a value for each argument, given as its name
/// and type, that names the World's Tenant and Scope where it can. The
/// values need not make a meaningful write. A function that refuses the
/// level refuses before it reads them. One that does not either writes or
/// fails on them, and either way the refusal test fails. A new argument type
/// fails the test until it has a value here.
fn call_of(w: &World, function: &str, args: &[String]) -> String {
    let name = &function[..function.find('(').unwrap()];
    let args: Vec<String> = args
        .iter()
        .map(|a| match a.split_once(' ').unwrap() {
            ("p_direction", "text") => "'both'::text".into(),
            // The gap listing's page token, null for the first page.
            (n, t) if n.starts_with("p_after_") => format!("null::{t}"),
            (_, "uuid") => format!("'{}'::uuid", w.tenant.0),
            (_, "text") => format!("'{SCOPE}'::text"),
            (_, "timestamp with time zone") => "'2024-01-01T00:00:00Z'::timestamptz".into(),
            (_, t @ ("integer" | "bigint" | "numeric" | "double precision")) => format!("1::{t}"),
            (_, "boolean") => "false".into(),
            (_, "jsonb") => "'{}'::jsonb".into(),
            (_, "interval") => "'1 minute'::interval".into(),
            (_, t @ ("uuid[]" | "text[]")) => format!("'{{}}'::{t}"),
            (_, "real[]") => {
                "pg_catalog.array_fill(0.5::real, array[gnomon.embedding_dimension()])".into()
            }
            (_, "gnomon.time_precision") => "'instant'::gnomon.time_precision".into(),
            (_, "gnomon.stage_status") => "'succeeded'::gnomon.stage_status".into(),
            (_, other) => panic!("{function}: no value for an argument of type {other}"),
        })
        .collect();
    format!("select {name}({})", args.join(", "))
}

/// Runs `sql` in its own transaction at `level` as the World's worker, rolls
/// the transaction back, and returns what `sql` returned.
async fn run_at(
    w: &World,
    client: &mut Client,
    level: IsolationLevel,
    sql: &str,
) -> Result<(), tokio_postgres::Error> {
    let tx = client
        .build_transaction()
        .isolation_level(level)
        .start()
        .await
        .unwrap();
    tx.batch_execute("set local role gnomon_worker")
        .await
        .unwrap();
    tx.query_typed(
        "select set_config('request.jwt.claims', $1, true)",
        &[(&w.claims(), Type::TEXT)],
    )
    .await
    .unwrap();
    let done = tx.batch_execute(sql).await;
    tx.rollback().await.unwrap();
    done
}

/// Every row of every gnomon table, and every gnomon sequence's last value,
/// which a rollback does not undo.
async fn everything(admin: &Client) -> Vec<String> {
    let mut rows = rows_of(admin, &gnomon_tables(admin).await).await;
    for r in admin
        .query_typed(
            "select format('%s %s', sequencename, last_value) from pg_sequences
             where schemaname = 'gnomon'",
            &[],
        )
        .await
        .unwrap()
    {
        rows.push(r.get(0));
    }
    rows.sort();
    rows
}

/// A World with an Episode, a Node and an Edge in its Scope, so the tables
/// hold rows a write could change.
async fn populated() -> World {
    let w = World::new().await;
    let ep = w.episode(support::erasure::at(2024, 1, 1), None).await;
    let account = w
        .node(
            "account",
            ep,
            ValidTime::UNKNOWN,
            json!({ "name": "Acme", "plan": "pro" }),
        )
        .await;
    let company = w
        .node(
            "company",
            ep,
            ValidTime::UNKNOWN,
            json!({ "name": "Initech" }),
        )
        .await;
    w.edge(
        account,
        company,
        ep,
        ValidTime::UNKNOWN,
        json!({ "share": 10 }),
    )
    .await;
    w
}

#[tokio::test]
async fn every_writing_function_and_erasure_refuses_a_higher_level_before_it_changes_anything() {
    let w = populated().await;
    let admin = w.db.admin().await;
    let functions = writing_functions(&admin).await;
    let names: Vec<&str> = functions.iter().map(|(f, _)| f.as_str()).collect();
    // A floor, so an empty or broken catalog query cannot pass.
    for known in [
        "gnomon.record_episode(",
        "gnomon.write_node(",
        "gnomon.store_embedding(",
        "gnomon.store_sentence(",
        "gnomon.write_community(",
        "gnomon.register_kind(",
        "gnomon.set_merge_rule(",
        "gnomon.erase_episode(",
        "gnomon.erase_node(",
        "gnomon.erase_edge(",
        "gnomon.erase_scope(",
    ] {
        assert!(
            names.iter().any(|n| n.starts_with(known)),
            "{known} is not among {names:#?}"
        );
    }

    let before = everything(&admin).await;
    let mut client = w.db.login().await;
    let mut wrong = vec![];
    for level in [IsolationLevel::RepeatableRead, IsolationLevel::Serializable] {
        for (function, types) in &functions {
            let sql = call_of(&w, function, types);
            match run_at(&w, &mut client, level, &sql).await {
                Err(e) if e.code().map(|c| c.code()) == Some(gnomon::READ_COMMITTED_REQUIRED) => {}
                other => wrong.push(format!("{level:?} {function}: {other:?}")),
            }
        }
    }
    assert!(wrong.is_empty(), "not refused: {wrong:#?}");
    // Each call's transaction was rolled back, so this catches only what a
    // rollback leaves: a sequence a call advanced, or a write outside the
    // transaction. The SQLSTATE above shows that the check came first.
    assert_eq!(
        everything(&admin).await,
        before,
        "a refused call changed something"
    );

    // READ UNCOMMITTED is READ COMMITTED in PostgreSQL, and both are let
    // through. The values may still fail the call, on anything but the level.
    let mut refused = vec![];
    for level in [
        IsolationLevel::ReadUncommitted,
        IsolationLevel::ReadCommitted,
    ] {
        for (function, types) in &functions {
            let sql = call_of(&w, function, types);
            if let Err(e) = run_at(&w, &mut client, level, &sql).await
                && e.code().map(|c| c.code()) == Some(gnomon::READ_COMMITTED_REQUIRED)
            {
                refused.push(format!("{level:?} {function}"));
            }
        }
    }
    assert!(
        refused.is_empty(),
        "refused at a level it should allow: {refused:#?}"
    );
}

#[tokio::test]
async fn every_read_function_succeeds_at_repeatable_read_and_serializable() {
    let w = populated().await;
    let admin = w.db.admin().await;
    let functions = caller_read_functions(&admin).await;
    let names: Vec<&str> = functions.iter().map(|(f, _)| f.as_str()).collect();
    for known in [
        "gnomon.read_episode(",
        "gnomon.read_node(",
        "gnomon.traverse(",
        "gnomon.search(",
        "gnomon.resolve(",
        "gnomon.list_gaps(",
    ] {
        assert!(
            names.iter().any(|n| n.starts_with(known)),
            "{known} is not among {names:#?}"
        );
    }
    let mut client = w.db.login().await;
    let mut failed = vec![];
    for level in [IsolationLevel::RepeatableRead, IsolationLevel::Serializable] {
        for (function, types) in &functions {
            let sql = call_of(&w, function, types);
            if let Err(e) = run_at(&w, &mut client, level, &sql).await {
                failed.push(format!("{level:?} {function}: {e:?}"));
            }
        }
    }
    assert!(failed.is_empty(), "reads that failed: {failed:#?}");
}
