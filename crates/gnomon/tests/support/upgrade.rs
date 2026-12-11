//! A later migration file applied on top of the six (#273): the test-only
//! seventh file, its flawed variants, and the checks of what it leaves.
//!
//! `tests/upgrade.rs` applies it as the migrating role that created the
//! gnomon roles. Nothing here assumes that role, so a test of a second
//! migrating role can apply the file and run the same checks.
//!
//! The file ends with its own `gnomon.schema_version` row, 7, as the layout
//! of a later file says. A build of the Store accepts only the version of
//! its own last file (`ACCEPTED_SCHEMA_VERSIONS`), so a test that uses the
//! Store after the file deletes that row first, with [`accept_in_this_build`].
//! Each case applies the file to a database of its own, so no other test
//! sees the row.

use tokio_postgres::Client;

use super::{Server, TestDb};

/// The seventh file, as a release would ship it.
pub const SEVENTH_FILE: &str = include_str!("upgrade/0007_later_file.sql");

/// The seventh file's definer functions, by signature. It replaces
/// `REPLACED` under `gnomon_writer`, drops `DROPPED` and creates `RECREATED`
/// under `gnomon_writer`, and adds `ADDED` under `gnomon_definer`.
pub const REPLACED: &str = "gnomon.record_episode(uuid, text, text, timestamptz, integer)";
pub const RECREATED: &str = "gnomon.count_due(uuid, text)";
pub const DROPPED: &str = "gnomon.count_due(uuid)";
pub const ADDED: &str = "gnomon.count_kinds(uuid)";

/// The statement a later file returns to the migrating role with, from an
/// owner role: the role `open_change()` recorded in `gnomon.change_migrator`.
pub const RETURN_TO_MIGRATOR: &str = "select pg_catalog.set_config('role', pg_catalog.current_setting('gnomon.change_migrator'), true);";

/// The three owner roles of the definer functions (ADR-0009).
pub const OWNER_ROLES: [&str; 3] = ["gnomon_definer", "gnomon_writer", "gnomon_eraser"];

/// A mistake a later file could make, which `gnomon.close_change()` refuses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Flaw {
    /// A definer function left owned by the migrating role.
    WrongOwner,
    /// A function created by the migrating role, with no revoke from PUBLIC.
    PublicExecute,
    /// A table created under an owner role, which row-level security would
    /// then not hold to its policies.
    TableOwnedByOwnerRole,
}

impl Flaw {
    /// The statements the flawed file runs before `close_change()`.
    fn sql(self) -> &'static str {
        match self {
            Flaw::WrongOwner => {
                "create function gnomon.misowned() returns integer
                   language sql stable security definer set search_path = pg_catalog, pg_temp
                   as $$ select 1 $$;
                 revoke all on function gnomon.misowned() from public;"
            }
            Flaw::PublicExecute => {
                "create function gnomon.open_to_all() returns integer
                   language sql stable security invoker set search_path = pg_catalog, pg_temp
                   as $$ select 1 $$;"
            }
            Flaw::TableOwnedByOwnerRole => {
                "set local role gnomon_writer;
                 create table gnomon.owned_by_writer (id integer);
                 select pg_catalog.set_config('role', pg_catalog.current_setting('gnomon.change_migrator'), true);"
            }
        }
    }

    /// The part of `close_change()`'s message that names this refusal.
    pub fn refusal(self) -> &'static str {
        match self {
            Flaw::WrongOwner => {
                "is owned by none of gnomon_writer, gnomon_definer and gnomon_eraser"
            }
            Flaw::PublicExecute => "PUBLIC may execute a gnomon function",
            Flaw::TableOwnedByOwnerRole => "owns something other than a gnomon function",
        }
    }

    /// The object the refusal names.
    pub fn object(self) -> &'static str {
        match self {
            Flaw::WrongOwner => "gnomon.misowned()",
            Flaw::PublicExecute => "gnomon.open_to_all()",
            Flaw::TableOwnedByOwnerRole => "table gnomon.owned_by_writer",
        }
    }
}

/// Checks that `err` is a refusal `close_change()` raised, with SQLSTATE
/// P0001 and a message holding each of `words`.
pub fn assert_refused_by_close_change(err: &tokio_postgres::Error, words: &[&str]) {
    let db_error = err
        .as_db_error()
        .unwrap_or_else(|| panic!("not a database error: {}", super::chain(err)));
    assert_eq!(
        db_error.code(),
        &tokio_postgres::error::SqlState::RAISE_EXCEPTION,
        "{db_error:?}"
    );
    assert!(
        db_error
            .where_()
            .is_some_and(|w| w.contains("gnomon.close_change()")),
        "failed outside close_change(): {db_error:?}"
    );
    for word in words {
        assert!(db_error.message().contains(word), "{}", db_error.message());
    }
}

/// The seventh file with `flaw` added just before `close_change()`.
pub fn flawed_seventh_file(flaw: Flaw) -> String {
    let close = "call gnomon.close_change();";
    assert_eq!(SEVENTH_FILE.matches(close).count(), 1);
    SEVENTH_FILE.replacen(close, &format!("{}\n\n{close}", flaw.sql()), 1)
}

/// The seventh file with each return from an owner role made with `reset
/// role`, which returns to the session's own role. Under `set role` that is
/// not the migrating role, and `close_change()` refuses the file.
pub fn seventh_file_returning_with_reset_role() -> String {
    assert_eq!(SEVENTH_FILE.matches(RETURN_TO_MIGRATOR).count(), 3);
    SEVENTH_FILE.replace(RETURN_TO_MIGRATOR, "reset role;")
}

/// The seventh file without its `call gnomon.open_change();`.
pub fn seventh_file_without_open_change() -> String {
    let open = "call gnomon.open_change();";
    assert_eq!(SEVENTH_FILE.matches(open).count(), 1);
    SEVENTH_FILE.replacen(open, "", 1)
}

/// The seventh file with each of its grants made under `set local role` to
/// the function's owner, as a migrating role must write them when it holds
/// SET on an owner role without INHERIT: a NOINHERIT role, whose SET from
/// `open_change()` takes no INHERIT either. Granting on a function needs the
/// privileges of its owner, which only INHERIT carries.
pub fn seventh_file_granting_as_the_owners() -> String {
    let grants =
        "grant execute on function gnomon.count_due(uuid, text) to authenticated, gnomon_worker;
grant execute on function gnomon.count_kinds(uuid) to authenticated;";
    assert_eq!(SEVENTH_FILE.matches(grants).count(), 1);
    SEVENTH_FILE.replacen(
        grants,
        &format!(
            "set local role gnomon_writer;
grant execute on function gnomon.count_due(uuid, text) to authenticated, gnomon_worker;
{RETURN_TO_MIGRATOR}
set local role gnomon_definer;
grant execute on function gnomon.count_kinds(uuid) to authenticated;
{RETURN_TO_MIGRATOR}"
        ),
        1,
    )
}

/// Applies `sql` as one file, in one transaction, under the server's lock:
/// `open_change()` may let the migrating role act as the owner roles until
/// `close_change()`, which the test of the definer roles' members must not
/// see (`tests/sql_boundary.rs`). The caller must not hold the lock
/// already: a second take in one process waits for ever.
pub async fn apply(client: &mut Client, sql: &str) -> Result<(), tokio_postgres::Error> {
    let _lock = Server::get().await.lock();
    let tx = client.transaction().await?;
    tx.batch_execute(sql).await?;
    tx.commit().await
}

/// Deletes the seventh file's ledger row, so this build's Store, which
/// accepts only version 6, runs on the schema the file left. A release that
/// shipped the file would accept 7.
pub async fn accept_in_this_build(db: &TestDb) {
    db.admin()
        .await
        .batch_execute("delete from gnomon.schema_version where version = 7")
        .await
        .expect("delete the seventh file's ledger row");
}

/// What the catalog says of one function.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Function {
    pub owner: String,
    /// The roles that may execute it, its owner left out, `public` for
    /// PUBLIC, in order.
    pub grantees: Vec<String>,
    /// Whether it runs as its owner (`security definer`).
    pub definer: bool,
}

impl Function {
    /// A definer function owned by `owner` that `grantees` may execute.
    pub fn definer(owner: &str, grantees: &[&str]) -> Self {
        Function {
            owner: owner.to_owned(),
            grantees: grantees.iter().map(|g| (*g).to_owned()).collect(),
            definer: true,
        }
    }
}

/// The function `signature`, or `None` when there is none.
pub async fn function(client: &Client, signature: &str) -> Option<Function> {
    client
        .query_opt(
            "select p.proowner::regrole::text,
                    array(select coalesce(nullif(a.grantee, 0)::regrole::text, 'public')
                          from aclexplode(coalesce(p.proacl, acldefault('f', p.proowner))) a
                          where a.grantee <> p.proowner order by 1),
                    p.prosecdef
             from pg_proc p where p.oid = to_regprocedure($1)",
            &[&signature],
        )
        .await
        .unwrap()
        .map(|r| Function {
            owner: r.get(0),
            grantees: r.get(1),
            definer: r.get(2),
        })
}

/// The message of a database error, or the whole chain of any other error.
pub fn message(e: &tokio_postgres::Error) -> String {
    e.as_db_error()
        .map(|d| d.message().to_owned())
        .unwrap_or_else(|| super::chain(e))
}

/// Every function in `gnomon` that PUBLIC may execute.
pub async fn public_functions(client: &Client) -> Vec<String> {
    client
        .query(
            "select p.oid::regprocedure::text from pg_proc p
             where p.pronamespace = 'gnomon'::regnamespace
               and has_function_privilege('public', p.oid, 'EXECUTE')
             order by 1",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// The owner roles that hold CREATE on the `gnomon` schema.
pub async fn owner_roles_with_create(client: &Client) -> Vec<String> {
    let mut found = Vec::new();
    for role in OWNER_ROLES {
        let create: bool = client
            .query_one(
                "select has_schema_privilege($1, 'gnomon', 'CREATE')",
                &[&role],
            )
            .await
            .unwrap()
            .get(0);
        if create {
            found.push(role.to_owned());
        }
    }
    found
}

/// The default privileges 0006 gives the owner roles: no PUBLIC EXECUTE on
/// a function any of them creates, in any schema.
pub const OWNER_ROLES_DEFAULT_PRIVILEGES: [&str; 3] = [
    "gnomon_definer in 0 on f: {gnomon_definer=X/gnomon_definer}",
    "gnomon_eraser in 0 on f: {gnomon_eraser=X/gnomon_eraser}",
    "gnomon_writer in 0 on f: {gnomon_writer=X/gnomon_writer}",
];

/// The owner roles' rows in `pg_default_acl`, in order, as lines to compare
/// with [`OWNER_ROLES_DEFAULT_PRIVILEGES`].
pub async fn owner_roles_default_privileges(client: &Client) -> Vec<String> {
    client
        .query(
            "select format('%s in %s on %s: %s', d.defaclrole::regrole, d.defaclnamespace,
                           d.defaclobjtype, d.defaclacl)
             from pg_default_acl d
             where d.defaclrole::regrole::text = any($1)
             order by 1",
            &[&OWNER_ROLES.as_slice()],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// The memberships in an owner role that let the connection's own role act
/// as it, granted directly. A superuser may act as any role without one.
pub async fn set_memberships(client: &Client) -> Vec<String> {
    client
        .query(
            "select m.roleid::regrole::text from pg_auth_members m
             where m.member = (select oid from pg_roles where rolname = current_user)
               and m.roleid::regrole::text = any($1) and m.set_option
             order by 1",
            &[&OWNER_ROLES.as_slice()],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect()
}

/// What a file could change in the database, as lines to compare before and
/// after a file that must leave it as it was: every object in `gnomon` with
/// its owner and grants, each function's body, the ledger, the default
/// privileges, and the connection's role's memberships in the owner roles.
pub async fn state(client: &Client) -> Vec<String> {
    let mut lines: Vec<String> = client
        .query(
            "select format('function %s owner %s acl %s body %s', p.oid::regprocedure,
                           p.proowner::regrole, p.proacl, md5(p.prosrc))
             from pg_proc p where p.pronamespace = 'gnomon'::regnamespace
             union all
             select format('relation %s owner %s acl %s', c.oid::regclass, c.relowner::regrole,
                           c.relacl)
             from pg_class c where c.relnamespace = 'gnomon'::regnamespace
             union all
             select format('type %s owner %s', t.oid::regtype, t.typowner::regrole)
             from pg_type t where t.typnamespace = 'gnomon'::regnamespace
             union all
             select format('schema %s owner %s acl %s', n.nspname, n.nspowner::regrole, n.nspacl)
             from pg_namespace n where n.nspname = 'gnomon'
             union all
             select format('ledger %s %s', v.version, v.name) from gnomon.schema_version v
             union all
             select format('default privileges %s %s %s', d.defaclrole::regrole,
                           d.defaclnamespace, d.defaclacl)
             from pg_default_acl d
             union all
             select format('member of %s set %s inherit %s admin %s', m.roleid::regrole,
                           m.set_option, m.inherit_option, m.admin_option)
             from pg_auth_members m
             where m.member = (select oid from pg_roles where rolname = current_user)",
            &[],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    lines.sort();
    lines
}

/// Checks what the seventh file left, as seen by the migrating role that
/// applied it on `client`: each definer function's owner and grants, nothing
/// in `gnomon` that PUBLIC may execute, no CREATE on the schema for an owner
/// role, the migrating role's SET memberships in the owner roles as
/// `memberships` (those it held before the file), and the ledger at 7.
pub async fn check_what_the_seventh_file_left(client: &Client, memberships: &[String]) {
    let callers = ["authenticated", "gnomon_worker"];
    // Replaced: the owner and grants of 0006 stay, and the body is the new
    // one.
    assert_eq!(
        function(client, REPLACED).await,
        Some(Function::definer("gnomon_writer", &callers))
    );
    let body: String = client
        .query_one(
            "select prosrc from pg_proc where oid = to_regprocedure($1)",
            &[&REPLACED],
        )
        .await
        .unwrap()
        .get(0);
    assert!(body.contains("Replaced by 0007_later_file."), "{body}");
    // Dropped and created again: exactly the grants the file states.
    assert_eq!(function(client, DROPPED).await, None);
    assert_eq!(
        function(client, RECREATED).await,
        Some(Function::definer("gnomon_writer", &callers))
    );
    // Added under its owner.
    assert_eq!(
        function(client, ADDED).await,
        Some(Function::definer("gnomon_definer", &["authenticated"]))
    );
    assert_eq!(public_functions(client).await, Vec::<String>::new());
    assert_eq!(owner_roles_with_create(client).await, Vec::<String>::new());
    assert_eq!(set_memberships(client).await, memberships);
    let latest: i32 = client
        .query_one("select max(version) from gnomon.schema_version", &[])
        .await
        .unwrap()
        .get(0);
    assert_eq!(latest, 7);
}
