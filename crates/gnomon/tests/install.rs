//! Installing gnomon's migration files into a second database on one
//! cluster, where another role created the gnomon roles (ticket #80).
//!
//! The roles are cluster-wide, so the files find `authenticated`,
//! `gnomon_worker`, `gnomon_definer`, `gnomon_writer` and `gnomon_eraser`
//! already there and create none. The last file hands the definer functions
//! to `gnomon_definer`, `gnomon_writer` and `gnomon_eraser`, which needs the
//! migrating role to SET ROLE to each for that step. A role that created them
//! holds ADMIN on each and grants itself SET for the step. A second migrating
//! role holds nothing, so the last file fails until a role with ADMIN on all
//! three grants it ADMIN on all three too, with neither SET nor INHERIT. The
//! README states the requirement. The same grant lets it apply a later
//! file: the test-only seventh file of the upgrade test (#274).
//!
//! The harness reads the files from a directory instead of the crate when
//! `GNOMON_TEST_MIGRATIONS_DIR` names one, as the SQL mutation script's lanes
//! do (#226).

mod support;

use support::{Server, TestDb, quote_ident};
use tokio_postgres::{Client, NoTls};

const PASSWORD: &str = "gnomon-second-migrator";

async fn connect_as(db: &TestDb, role: &str) -> Client {
    let addr = db.direct_server_addr().await;
    let mut config = tokio_postgres::Config::new();
    config
        .host(addr.ip().to_string())
        .port(addr.port())
        .dbname(&db.name)
        .user(role)
        .password(PASSWORD);
    let (client, conn) = config.connect(NoTls).await.expect("connect");
    tokio::spawn(conn);
    client
}

/// Applies one file in one transaction.
async fn apply(client: &mut Client, sql: &str) -> Result<(), tokio_postgres::Error> {
    let tx = client.transaction().await?;
    tx.batch_execute(sql).await?;
    tx.commit().await
}

#[tokio::test]
async fn a_second_migrating_role_needs_admin_on_the_definer_roles_and_nothing_more() {
    // `roles` runs the cluster-wide statements. `second` is the database a
    // second team applies the files to, as the role `migrator`, which owns it
    // and may not create roles.
    let roles = TestDb::empty_with_login().await;
    let second = TestDb::empty_with_login().await;
    let migrator = format!("gnomon_test_migrator_{}", uuid::Uuid::new_v4().simple());
    let q = quote_ident(&migrator);
    let admin = roles.admin().await;
    admin
        .batch_execute(&format!(
            "create role {q} login password '{PASSWORD}';
             alter database {} owner to {q};",
            quote_ident(&second.name)
        ))
        .await
        .unwrap();
    // The host's administrator installs the extensions, as a managed host
    // lets a project's own role do.
    second
        .admin()
        .await
        .batch_execute(
            "create extension if not exists vector; create extension if not exists btree_gist",
        )
        .await
        .unwrap();

    let files = support::migration_files(support::DEFAULT_DIMENSION);
    let (last, earlier) = files.split_last().unwrap();
    let mut client = connect_as(&second, &migrator).await;
    for (file, sql) in earlier {
        apply(&mut client, sql)
            .await
            .unwrap_or_else(|e| panic!("{file}: {}", support::chain(&e)));
    }
    let err = apply(&mut client, &last.1)
        .await
        .expect_err("the last file handed the definer functions over without the grant");
    assert_eq!(
        err.code(),
        Some(&tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE),
        "{}",
        support::chain(&err)
    );
    assert!(
        support::chain(&err).contains("gnomon_definer"),
        "{}",
        support::chain(&err)
    );

    // ADMIN on one of the three roles is not enough, nor on two.
    admin
        .batch_execute(&format!(
            "grant gnomon_definer to {q} with admin option, inherit false, set false"
        ))
        .await
        .unwrap();
    let err = {
        let _lock = Server::get().await.lock();
        apply(&mut client, &last.1)
            .await
            .expect_err("the last file handed the write functions over without the grant")
    };
    assert!(
        support::chain(&err).contains("gnomon_writer"),
        "{}",
        support::chain(&err)
    );
    admin
        .batch_execute(&format!(
            "grant gnomon_writer to {q} with admin option, inherit false, set false"
        ))
        .await
        .unwrap();
    let err = {
        let _lock = Server::get().await.lock();
        apply(&mut client, &last.1)
            .await
            .expect_err("the last file handed Erasure over without the grant")
    };
    assert!(
        support::chain(&err).contains("gnomon_eraser"),
        "{}",
        support::chain(&err)
    );
    admin
        .batch_execute(&format!(
            "grant gnomon_eraser to {q} with admin option, inherit false, set false"
        ))
        .await
        .unwrap();
    {
        // The last file lets the migrator act as `gnomon_definer`,
        // `gnomon_writer` and `gnomon_eraser` for one step, which the test of
        // the definer roles' members must not see.
        let _lock = Server::get().await.lock();
        apply(&mut client, &last.1)
            .await
            .unwrap_or_else(|e| panic!("{}: {}", last.0, support::chain(&e)));
    }
    let owner: String = client
        .query_one(
            &format!(
                "select proowner::regrole::text from pg_proc where oid = '{}'::regprocedure",
                support::REGISTER_KIND
            ),
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert_eq!(owner, "gnomon_definer");
    let acting: bool = client
        .query_one(
            "select pg_has_role(current_user, 'gnomon_definer', 'SET')",
            &[],
        )
        .await
        .unwrap()
        .get(0);
    assert!(!acting, "the migrator kept SET on gnomon_definer");
    let (owner, acting): (String, bool) = {
        let row = client
            .query_one(
                "select proowner::regrole::text, pg_has_role(current_user, 'gnomon_writer', 'SET')
                 from pg_proc where oid = 'gnomon.record_episode(uuid, text, text, timestamptz, integer)'::regprocedure",
                &[],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    };
    assert_eq!(owner, "gnomon_writer");
    assert!(!acting, "the migrator kept SET on gnomon_writer");
    let (owner, acting): (String, bool) = {
        let row = client
            .query_one(
                "select proowner::regrole::text, pg_has_role(current_user, 'gnomon_eraser', 'SET')
                 from pg_proc where oid = 'gnomon.erase_episode(uuid, uuid)'::regprocedure",
                &[],
            )
            .await
            .unwrap();
        (row.get(0), row.get(1))
    };
    assert_eq!(owner, "gnomon_eraser");
    assert!(!acting, "the migrator kept SET on gnomon_eraser");

    // A later file (#274). `open_change()` grants the migrator SET on each
    // owner role for the file, from its ADMIN, and `close_change()` takes
    // those grants back. Unlike the ADMIN grants above, made with
    // `inherit false`, each of these takes the migrator's INHERIT attribute,
    // which a role has unless created NOINHERIT. That lets the file's own
    // grants on an owner role's function go through. The migrator held SET
    // on no owner role before the file, as checked above, so it must hold
    // none after it.
    support::upgrade::apply(&mut client, support::upgrade::SEVENTH_FILE)
        .await
        .unwrap_or_else(|e| panic!("the seventh file: {}", support::chain(&e)));
    support::upgrade::check_what_the_seventh_file_left(&client, &[]).await;
    support::upgrade::accept_in_this_build(&second).await;
    support::connect_and_check(&second.login_url(), &support::connect_options())
        .await
        .expect("the Store accepts the second database");

    drop(client);
    drop(second);
    admin
        .batch_execute(&format!("drop role {q}"))
        .await
        .unwrap();
}

/// A directory holding the compiled migration files, all but `except`.
fn copy_of_the_files(except: Option<&str>) -> tempfile::TempDir {
    let dir = tempfile::tempdir().unwrap();
    for (file, sql) in support::migration_files_in(None, support::DEFAULT_DIMENSION) {
        if Some(file.as_str()) != except {
            std::fs::write(dir.path().join(file), sql).unwrap();
        }
    }
    dir
}

#[test]
fn the_files_are_read_from_the_directory_the_mutation_script_names() {
    let dir = copy_of_the_files(None);
    let search = dir.path().join("0004_search.sql");
    let original = std::fs::read_to_string(&search).unwrap();
    let mutated = original.replacen("p_limit < 1", "p_limit <= 1", 1);
    assert_ne!(mutated, original);
    std::fs::write(&search, &mutated).unwrap();

    let files = support::migration_files_in(Some(dir.path()), support::DEFAULT_DIMENSION);

    let compiled = support::migration_files_in(None, support::DEFAULT_DIMENSION);
    let names =
        |files: &[(String, String)]| files.iter().map(|(f, _)| f.clone()).collect::<Vec<_>>();
    assert_eq!(names(&files), names(&compiled));
    for ((file, sql), (_, compiled)) in files.iter().zip(&compiled) {
        if file == "0004_search.sql" {
            assert_eq!(sql, &mutated);
        } else {
            assert_eq!(sql, compiled, "{file}");
        }
    }
}

#[test]
fn the_dimension_line_is_changed_in_files_read_from_a_directory() {
    let dir = copy_of_the_files(None);

    let files = support::migration_files_in(Some(dir.path()), 8);

    assert_eq!(files, support::migration_files_in(None, 8));
}

#[test]
#[should_panic(expected = "0006_grants.sql")]
fn a_directory_missing_a_file_fails_and_names_it() {
    let dir = copy_of_the_files(Some("0006_grants.sql"));

    support::migration_files_in(Some(dir.path()), support::DEFAULT_DIMENSION);
}
