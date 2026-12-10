//! A later migration file on top of the six (#273, ADR-0006).
//!
//! The last of the six files ships `gnomon.open_change()` and
//! `gnomon.close_change()`, and default privileges that keep PUBLIC from
//! executing a function an owner role creates. A later file opens a change,
//! creates each definer function under its owner's role, grants EXECUTE
//! explicitly, and closes the change, which takes back the temporary grants
//! and refuses, rolling the file back, a definer function none of the owner
//! roles owns, a function PUBLIC may execute, and anything but a function
//! that an owner role owns.
//!
//! The test-only seventh file (`support/upgrade/0007_later_file.sql`) is
//! applied as the migrating role, each case on a database of its own. The
//! tests read the catalog and call the Store; they do not look at how the
//! procedures remember what they granted.

mod support;

use gnomon::{KindOf, NewEpisode, NewKind, Scope};
use support::TestDb;
use support::upgrade::{self, ADDED, DROPPED, Flaw, Function, RECREATED, REPLACED};
use tokio_postgres::error::SqlState;

const SCOPE: &str = "upgrade";

#[tokio::test]
async fn after_the_six_files_the_owner_roles_hold_no_create_and_the_migrating_role_no_set() {
    let db = TestDb::migrated().await;
    let migrator = db.migrator().await;

    assert_eq!(
        upgrade::owner_roles_with_create(&migrator).await,
        Vec::<String>::new()
    );
    assert_eq!(
        upgrade::set_memberships(&migrator).await,
        Vec::<String>::new()
    );
    assert_eq!(
        upgrade::public_functions(&migrator).await,
        Vec::<String>::new()
    );
    for procedure in ["gnomon.open_change()", "gnomon.close_change()"] {
        let found = upgrade::function(&migrator, procedure)
            .await
            .unwrap_or_else(|| panic!("{procedure} is missing"));
        assert_eq!(found.grantees, Vec::<String>::new(), "{procedure}");
        assert!(
            !found.definer,
            "{procedure} runs as its owner, {}",
            found.owner
        );
    }
}

#[tokio::test]
async fn no_caller_role_may_call_either_procedure() {
    let db = TestDb::migrated().await;
    let mut client = db.login().await;
    for role in ["authenticated", "gnomon_worker"] {
        for procedure in ["gnomon.open_change()", "gnomon.close_change()"] {
            let tx = client.transaction().await.unwrap();
            tx.batch_execute(&format!("set local role {role}"))
                .await
                .unwrap();
            let err = tx
                .batch_execute(&format!("call {procedure}"))
                .await
                .expect_err("a caller role called a procedure for later files");
            assert_eq!(
                err.code(),
                Some(&SqlState::INSUFFICIENT_PRIVILEGE),
                "{role} {procedure}: {}",
                support::chain(&err)
            );
        }
    }
}

#[tokio::test]
async fn a_later_file_replaces_recreates_and_adds_definer_functions_under_their_owners() {
    let db = TestDb::migrated().await;
    let mut migrator = db.migrator().await;
    let memberships = upgrade::set_memberships(&migrator).await;

    upgrade::apply(&mut migrator, upgrade::SEVENTH_FILE)
        .await
        .unwrap_or_else(|e| panic!("the seventh file: {}", support::chain(&e)));

    let callers = ["authenticated", "gnomon_worker"];
    // Replaced: the owner and grants of 0006 stay, and the body is the new
    // one.
    assert_eq!(
        upgrade::function(&migrator, REPLACED).await,
        Some(Function::definer("gnomon_writer", &callers))
    );
    let body: String = migrator
        .query_one(
            "select prosrc from pg_proc where oid = to_regprocedure($1)",
            &[&REPLACED],
        )
        .await
        .unwrap()
        .get(0);
    assert!(body.contains("Replaced by 0007_later_file."), "{body}");
    // Dropped and created again: exactly the grants the file states.
    assert_eq!(upgrade::function(&migrator, DROPPED).await, None);
    assert_eq!(
        upgrade::function(&migrator, RECREATED).await,
        Some(Function::definer("gnomon_writer", &callers))
    );
    // Added under its owner.
    assert_eq!(
        upgrade::function(&migrator, ADDED).await,
        Some(Function::definer("gnomon_definer", &["authenticated"]))
    );
    assert_eq!(
        upgrade::public_functions(&migrator).await,
        Vec::<String>::new()
    );
    assert_eq!(
        upgrade::owner_roles_with_create(&migrator).await,
        Vec::<String>::new()
    );
    assert_eq!(upgrade::set_memberships(&migrator).await, memberships);
    let latest: i32 = migrator
        .query_one("select max(version) from gnomon.schema_version", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(latest, 7);
}

#[tokio::test]
async fn the_store_writes_and_reads_back_through_the_replaced_function() {
    let db = TestDb::migrated().await;
    upgrade::apply(&mut db.migrator().await, upgrade::SEVENTH_FILE)
        .await
        .unwrap_or_else(|e| panic!("the seventh file: {}", support::chain(&e)));
    upgrade::accept_in_this_build(&db).await;
    let tenant = db.default_tenant().await;
    let store = db.store().await;
    let user = store.as_user(support::user(tenant, &[SCOPE]));

    let id = user
        .record_episode(&NewEpisode {
            tenant: Some(tenant),
            scope: Scope::new(SCOPE),
            content: "Recorded after the seventh file.".into(),
            reference_time: support::utc(2026, 1, 1),
            authority: None,
        })
        .await
        .unwrap();

    let episode = user
        .read_episode(tenant, id)
        .await
        .unwrap()
        .expect("the Episode reads back");
    assert_eq!(episode.content, "Recorded after the seventh file.");
    assert_eq!(episode.scope, Scope::new(SCOPE));
    // The Store's own call reaches the function created again, with the
    // grant the file gave it.
    let due = user.count_due(tenant).await.unwrap();
    assert_eq!((due.stages, due.maintains), (0, 0));
}

#[tokio::test]
async fn a_caller_runs_the_added_definer_function_as_its_owner() {
    let db = TestDb::migrated().await;
    let tenant = db.default_tenant().await;
    db.grant_kind_registration("authenticated").await;
    db.store()
        .await
        .as_user(support::user(tenant, &[SCOPE]))
        .register_kind(&NewKind {
            tenant: Some(tenant),
            name: "ticket".into(),
            of: KindOf::Node,
            parent: None,
            properties: serde_json::json!({ "type": "object" }),
            search: vec![],
        })
        .await
        .unwrap();
    upgrade::apply(&mut db.migrator().await, upgrade::SEVENTH_FILE)
        .await
        .unwrap_or_else(|e| panic!("the seventh file: {}", support::chain(&e)));
    let claims = serde_json::Value::Object(support::user(tenant, &[SCOPE])).to_string();
    let mut client = db.login().await;
    let tx = client.transaction().await.unwrap();
    tx.batch_execute("set local role authenticated")
        .await
        .unwrap();
    tx.execute(
        "select set_config('request.jwt.claims', $1, true)",
        &[&claims],
    )
    .await
    .unwrap();

    let kinds: i64 = tx
        .query_one("select gnomon.count_kinds($1)", &[&tenant.0])
        .await
        .unwrap()
        .get(0);

    // The Kind registered before the file. The root Kinds are no rows.
    assert_eq!(kinds, 1);
}

/// Checks that `err` is a refusal `close_change()` raised, with SQLSTATE
/// P0001 and a message holding each of `words`.
fn assert_refused_by_close_change(err: &tokio_postgres::Error, words: &[&str]) {
    let db_error = err
        .as_db_error()
        .unwrap_or_else(|| panic!("not a database error: {}", support::chain(err)));
    assert_eq!(db_error.code(), &SqlState::RAISE_EXCEPTION, "{db_error:?}");
    assert!(
        db_error
            .where_()
            .is_some_and(|w| w.contains("gnomon.close_change()")),
        "failed outside close_change(): {db_error:?}"
    );
    for words in words {
        assert!(db_error.message().contains(words), "{}", db_error.message());
    }
}

/// Applies the seventh file with `flaw` and checks that `close_change()`
/// refused it and the database is as it was before.
async fn refused(flaw: Flaw) {
    let db = TestDb::migrated().await;
    let mut migrator = db.migrator().await;
    let before = upgrade::state(&migrator).await;

    let err = upgrade::apply(&mut migrator, &upgrade::flawed_seventh_file(flaw))
        .await
        .expect_err("close_change() let a flawed file through");

    assert_refused_by_close_change(&err, &[flaw.refusal(), flaw.object()]);
    assert_eq!(upgrade::state(&migrator).await, before, "{flaw:?}");
}

#[tokio::test]
async fn a_later_file_that_leaves_a_definer_function_with_the_wrong_owner_is_rolled_back() {
    refused(Flaw::WrongOwner).await;
}

#[tokio::test]
async fn a_later_file_that_leaves_a_function_executable_by_public_is_rolled_back() {
    refused(Flaw::PublicExecute).await;
}

#[tokio::test]
async fn a_later_file_that_leaves_a_table_owned_by_an_owner_role_is_rolled_back() {
    refused(Flaw::TableOwnedByOwnerRole).await;
}

#[tokio::test]
async fn a_change_is_opened_once_and_closed_only_after_it_was_opened() {
    let db = TestDb::migrated().await;
    let mut migrator = db.migrator().await;

    let twice = upgrade::apply(
        &mut migrator,
        "call gnomon.open_change(); call gnomon.open_change();",
    )
    .await
    .expect_err("a change opened twice");
    let unopened = upgrade::apply(&mut migrator, "call gnomon.close_change();")
        .await
        .expect_err("a change closed that was never opened");

    assert_eq!(twice.code(), Some(&SqlState::RAISE_EXCEPTION));
    assert!(
        upgrade::message(&twice).contains("a change is open already"),
        "{}",
        upgrade::message(&twice)
    );
    assert_refused_by_close_change(&unopened, &["no change is open"]);
}

#[tokio::test]
async fn what_lies_outside_gnomon_does_not_stop_a_later_file() {
    let db = TestDb::migrated().await;
    // In this database, a definer function outside `gnomon` owned by none
    // of the owner roles, which PUBLIC may execute, and a table owned by a
    // role that is no owner role. Postgres records no owner of an object
    // the bootstrap superuser owns, as the migrating role on pgvector, so
    // the table gives the owner check another role's object to pass over.
    db.admin()
        .await
        .batch_execute(
            "create schema elsewhere;
             create function elsewhere.anyone() returns integer
               language sql stable security definer set search_path = pg_catalog, pg_temp
               as $$ select 1 $$;
             create table elsewhere.owned_by_a_caller_role (id integer);
             alter table elsewhere.owned_by_a_caller_role owner to gnomon_worker;",
        )
        .await
        .unwrap();
    // In another database on the cluster, a table an owner role owns.
    let other = TestDb::empty_with_login().await;
    other
        .admin()
        .await
        .batch_execute(
            "create table owned_elsewhere (id integer);
             alter table owned_elsewhere owner to gnomon_writer;",
        )
        .await
        .unwrap();

    let applied = upgrade::apply(&mut db.migrator().await, upgrade::SEVENTH_FILE).await;

    other
        .admin()
        .await
        .batch_execute("drop table owned_elsewhere")
        .await
        .unwrap();
    applied.unwrap_or_else(|e| panic!("the seventh file: {}", support::chain(&e)));
}

#[tokio::test]
async fn a_function_an_owner_role_owns_outside_gnomon_stops_a_later_file() {
    let db = TestDb::migrated().await;
    // A definer function owned by `gnomon_writer` would run with the
    // writer's grants wherever it lives.
    db.admin()
        .await
        .batch_execute(
            "create schema elsewhere;
             create function elsewhere.as_the_writer() returns integer
               language sql stable security definer set search_path = pg_catalog, pg_temp
               as $$ select 1 $$;
             revoke all on function elsewhere.as_the_writer() from public;
             alter function elsewhere.as_the_writer() owner to gnomon_writer;",
        )
        .await
        .unwrap();
    let mut migrator = db.migrator().await;
    let before = upgrade::state(&migrator).await;

    let err = upgrade::apply(&mut migrator, upgrade::SEVENTH_FILE)
        .await
        .expect_err("close_change() let an owner role own a function outside gnomon");

    assert_refused_by_close_change(
        &err,
        &[
            "owns something other than a gnomon function",
            "function elsewhere.as_the_writer()",
        ],
    );
    assert_eq!(upgrade::state(&migrator).await, before);
}
