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
//! file: the test-only seventh file of the upgrade test (#274). A second
//! migrating role created NOINHERIT installs the six files with the same
//! grant, and applies the seventh once its grants run as their owners. The
//! last file also leaves no grant behind when a tool commits each of its
//! statements on its own, and a later file applied under `set role` must
//! return from each owner role to the migrating role by name.
//!
//! The harness reads the files from a directory instead of the crate when
//! `GNOMON_TEST_MIGRATIONS_DIR` names one, as the SQL mutation script's lanes
//! do (#226).

#![allow(clippy::unwrap_used)]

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

/// A database a second team applies the files to, as the role `migrator`,
/// which owns it and may not create roles. `roles` runs the cluster-wide
/// statements as `admin`.
struct SecondTeam {
    roles: TestDb,
    admin: Client,
    second: TestDb,
    migrator: String,
}

impl SecondTeam {
    /// Creates the migrator with `attributes` beside LOGIN, and its database.
    async fn new(attributes: &str) -> SecondTeam {
        let roles = TestDb::empty_with_login().await;
        let second = TestDb::empty_with_login().await;
        let migrator = format!("gnomon_test_migrator_{}", uuid::Uuid::new_v4().simple());
        let q = quote_ident(&migrator);
        let admin = roles.admin().await;
        admin
            .batch_execute(&format!(
                "create role {q} login {attributes} password '{PASSWORD}';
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
        SecondTeam {
            roles,
            admin,
            second,
            migrator,
        }
    }

    /// The migrator, logged in to its database.
    async fn client(&self) -> Client {
        connect_as(&self.second, &self.migrator).await
    }

    /// Grants the migrator ADMIN on `role`, with neither SET nor INHERIT, as
    /// the README asks of a second migrating role.
    async fn grant_admin_on(&self, role: &str) {
        self.admin
            .batch_execute(&format!(
                "grant {role} to {} with admin option, inherit false, set false",
                quote_ident(&self.migrator)
            ))
            .await
            .unwrap();
    }

    /// Applies the six files as the migrator, which holds ADMIN on the owner
    /// roles, and returns its connection.
    async fn install_the_six(&self) -> Client {
        let files = support::migration_files(support::DEFAULT_DIMENSION);
        let (last, earlier) = files.split_last().unwrap();
        let mut client = self.client().await;
        for (file, sql) in earlier {
            apply(&mut client, sql)
                .await
                .unwrap_or_else(|e| panic!("{file}: {}", support::chain(&e)));
        }
        apply_last_locked(&mut client, &last.1)
            .await
            .unwrap_or_else(|e| panic!("{}: {}", last.0, support::chain(&e)));
        check_the_hand_over(&client).await;
        client
    }

    /// Drops the database, then the migrator.
    async fn drop_all(self) {
        let SecondTeam {
            roles,
            admin,
            second,
            migrator,
        } = self;
        drop(second);
        admin
            .batch_execute(&format!("drop role {}", quote_ident(&migrator)))
            .await
            .unwrap();
        drop(roles);
    }
}

/// Applies the last of the six files under the server's lock: it lets the
/// migrator act as `gnomon_definer`, `gnomon_writer` and `gnomon_eraser`
/// for one step, which the test of the definer roles' members must not see.
async fn apply_last_locked(client: &mut Client, sql: &str) -> Result<(), tokio_postgres::Error> {
    let _lock = Server::get().await.lock();
    apply(client, sql).await
}

/// Checks the owners of three definer functions, one per owner role, and
/// that the migrator holds SET on none of the owner roles, after the six
/// files.
async fn check_the_hand_over(client: &Client) {
    for (function, owner) in [
        (support::REGISTER_KIND, "gnomon_definer"),
        (
            "gnomon.record_episode(uuid, text, text, timestamptz, integer)",
            "gnomon_writer",
        ),
        ("gnomon.erase_episode(uuid, uuid)", "gnomon_eraser"),
    ] {
        let (found, acting): (String, bool) = {
            let row = client
                .query_one(
                    "select proowner::regrole::text, pg_has_role(current_user, $2, 'SET')
                     from pg_proc where oid = to_regprocedure($1)",
                    &[&function, &owner],
                )
                .await
                .unwrap();
            (row.get(0), row.get(1))
        };
        assert_eq!(found, owner, "{function}");
        assert!(!acting, "the migrator kept SET on {owner}");
    }
    assert_eq!(
        support::upgrade::owner_roles_default_privileges(client).await,
        support::upgrade::OWNER_ROLES_DEFAULT_PRIVILEGES
    );
}

#[tokio::test]
async fn a_second_migrating_role_needs_admin_on_the_definer_roles_and_nothing_more() {
    let team = SecondTeam::new("").await;
    let files = support::migration_files(support::DEFAULT_DIMENSION);
    let (last, earlier) = files.split_last().unwrap();
    let mut client = team.client().await;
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
    team.grant_admin_on("gnomon_definer").await;
    let err = apply_last_locked(&mut client, &last.1)
        .await
        .expect_err("the last file handed the write functions over without the grant");
    assert!(
        support::chain(&err).contains("gnomon_writer"),
        "{}",
        support::chain(&err)
    );
    team.grant_admin_on("gnomon_writer").await;
    let err = apply_last_locked(&mut client, &last.1)
        .await
        .expect_err("the last file handed Erasure over without the grant");
    assert!(
        support::chain(&err).contains("gnomon_eraser"),
        "{}",
        support::chain(&err)
    );
    team.grant_admin_on("gnomon_eraser").await;
    apply_last_locked(&mut client, &last.1)
        .await
        .unwrap_or_else(|e| panic!("{}: {}", last.0, support::chain(&e)));
    check_the_hand_over(&client).await;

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
    support::upgrade::accept_in_this_build(&team.second).await;
    support::connect_and_check(&team.second.login_url(), &support::connect_options())
        .await
        .expect("the Store accepts the second database");

    drop(client);
    team.drop_all().await;
}

#[tokio::test]
async fn a_noinherit_migrating_role_installs_the_files_and_grants_as_the_owner_in_a_later_file() {
    // The SET grants `open_change()` makes take the migrator's NOINHERIT, so
    // it may act as each owner role, under `set role`, and holds none of
    // their privileges otherwise.
    let team = SecondTeam::new("noinherit").await;
    for role in support::upgrade::OWNER_ROLES {
        team.grant_admin_on(role).await;
    }
    let mut client = team.install_the_six().await;

    // The seventh file grants on an owner role's function as the migrator,
    // which needs the owner's privileges, and so INHERIT. The file rolls
    // back.
    let before = support::upgrade::state(&client).await;
    let err = support::upgrade::apply(&mut client, support::upgrade::SEVENTH_FILE)
        .await
        .expect_err("a NOINHERIT migrator granted on an owner role's function");
    assert_eq!(
        err.code(),
        Some(&tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE),
        "{}",
        support::chain(&err)
    );
    assert!(
        support::chain(&err).contains("count_due"),
        "{}",
        support::chain(&err)
    );
    assert_eq!(support::upgrade::state(&client).await, before);

    // Made under `set local role <owner>`, the same grants go through.
    support::upgrade::apply(
        &mut client,
        &support::upgrade::seventh_file_granting_as_the_owners(),
    )
    .await
    .unwrap_or_else(|e| panic!("the seventh file: {}", support::chain(&e)));
    support::upgrade::check_what_the_seventh_file_left(&client, &[]).await;
    support::upgrade::accept_in_this_build(&team.second).await;
    support::connect_and_check(&team.second.login_url(), &support::connect_options())
        .await
        .expect("the Store accepts the second database");

    drop(client);
    team.drop_all().await;
}

#[tokio::test]
async fn a_later_file_applied_under_set_role_returns_to_the_migrating_role_by_name() {
    // A superuser's session acts as the migrator through `set role`, as a
    // tool may apply the files. `reset role` then returns to the superuser,
    // not to the migrator that opened the change.
    let team = SecondTeam::new("").await;
    for role in support::upgrade::OWNER_ROLES {
        team.grant_admin_on(role).await;
    }
    drop(team.install_the_six().await);
    let mut acting = team.second.admin().await;
    acting
        .batch_execute(&format!("set role {}", quote_ident(&team.migrator)))
        .await
        .unwrap();
    let session: String = acting
        .query_one("select session_user::text", &[])
        .await
        .unwrap()
        .get(0);
    let before = support::upgrade::state(&acting).await;

    let err = match support::upgrade::apply(
        &mut acting,
        &support::upgrade::seventh_file_returning_with_reset_role(),
    )
    .await
    {
        Err(e) => e,
        Ok(()) => {
            // The file's `reset role` outlives it: act as the migrator again.
            acting
                .batch_execute(&format!("set role {}", quote_ident(&team.migrator)))
                .await
                .unwrap();
            panic!(
                "close_change() let through a file that returned to {session}, and the \
                 migrator holds SET on {:?}",
                support::upgrade::set_memberships(&acting).await
            )
        }
    };

    support::upgrade::assert_refused_by_close_change(
        &err,
        &[
            "did not return to the role that opened the change",
            &team.migrator,
            &session,
        ],
    );
    assert_eq!(support::upgrade::state(&acting).await, before);

    // Returning by name, as the layout says, the same file goes through.
    support::upgrade::apply(&mut acting, support::upgrade::SEVENTH_FILE)
        .await
        .unwrap_or_else(|e| panic!("the seventh file: {}", support::chain(&e)));
    support::upgrade::check_what_the_seventh_file_left(&acting, &[]).await;

    drop(acting);
    team.drop_all().await;
}

/// Splits a migration file into its statements, each with its `;`. It
/// knows the quoting the files use: `$$` bodies, string literals, quoted
/// names and `--` comments.
fn statements(sql: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut current = String::new();
    let mut chars = sql.chars().peekable();
    let (mut dollar, mut single, mut double) = (false, false, false);
    while let Some(c) = chars.next() {
        if !dollar && !single && !double && c == '-' && chars.peek() == Some(&'-') {
            for c in chars.by_ref() {
                if c == '\n' {
                    break;
                }
            }
            current.push('\n');
            continue;
        }
        current.push(c);
        match c {
            '$' if !single && !double && chars.peek() == Some(&'$') => {
                current.push(chars.next().unwrap());
                dollar = !dollar;
            }
            '\'' if !dollar && !double => single = !single,
            '"' if !dollar && !single => double = !double,
            ';' if !dollar && !single && !double => {
                out.push(std::mem::take(&mut current).trim().to_owned());
            }
            _ => {}
        }
    }
    assert!(
        current.trim().is_empty(),
        "a statement lacks its `;`: {current}"
    );
    out
}

#[test]
fn a_file_splits_into_its_statements() {
    let sql = "-- a comment; with a semicolon
select 'a;''b' as \"c;d\";
do $$ begin perform 1; end $$;
";
    assert_eq!(
        statements(sql),
        [
            "select 'a;''b' as \"c;d\";",
            "do $$ begin perform 1; end $$;"
        ]
    );
}

#[tokio::test]
async fn the_last_file_hands_over_in_one_statement_so_a_tool_committing_each_leaves_no_grant() {
    // A tool that runs a file without one transaction around it commits
    // each statement on its own. `open_change()`'s record of its grants ends
    // with its statement, so the hand-over is one statement.
    let team = SecondTeam::new("").await;
    for role in support::upgrade::OWNER_ROLES {
        team.grant_admin_on(role).await;
    }
    let files = support::migration_files(support::DEFAULT_DIMENSION);
    let (last, earlier) = files.split_last().unwrap();
    let mut client = team.client().await;
    for (file, sql) in earlier {
        apply(&mut client, sql)
            .await
            .unwrap_or_else(|e| panic!("{file}: {}", support::chain(&e)));
    }
    {
        let _lock = Server::get().await.lock();
        for statement in statements(&last.1) {
            client
                .batch_execute(&statement)
                .await
                .unwrap_or_else(|e| panic!("{statement}\n{}", support::chain(&e)));
        }
    }
    check_the_hand_over(&client).await;
    assert_eq!(
        support::upgrade::owner_roles_with_create(&client).await,
        Vec::<String>::new()
    );

    drop(client);
    team.drop_all().await;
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
