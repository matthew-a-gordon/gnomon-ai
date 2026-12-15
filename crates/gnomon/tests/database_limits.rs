//! The time limits every Store transaction sets on itself (spec #282): a
//! statement timeout, an idle-in-transaction timeout and a connection check
//! interval.
//!
//! The tests make a statement slow, or read the settings inside a Store
//! transaction, with a trigger on `gnomon.episode` that stands for whatever
//! a deployment's database does under a Store call.

#![allow(clippy::unwrap_used)]

mod support;

use std::time::Duration;

use gnomon::{Error, NewEpisode, Scope, TenantId, TimeLimit};
use support::{TestDb, tenant, user};

fn episode(tenant: TenantId, content: &str) -> NewEpisode {
    NewEpisode {
        tenant: Some(tenant),
        scope: Scope::new("support"),
        content: content.to_owned(),
        reference_time: support::utc(2024, 3, 14),
        authority: None,
    }
}

/// Runs `body` as PL/pgSQL for each Episode written, before its row is.
async fn on_each_episode(db: &TestDb, body: &str) {
    db.admin()
        .await
        .batch_execute(&format!(
            "create function public.on_episode() returns trigger language plpgsql
                 security definer set search_path = pg_catalog, public, pg_temp
                 as $$ begin {body}; return new; end $$;
             create trigger on_episode before insert on gnomon.episode
                 for each row execute function public.on_episode();"
        ))
        .await
        .expect("create the test trigger");
}

/// How many Episodes are stored, read past RLS.
async fn episodes(db: &TestDb) -> i64 {
    db.admin()
        .await
        .query_one("select count(*) from gnomon.episode", &[])
        .await
        .unwrap()
        .get(0)
}

fn assert_statement_timeout(error: &Error) {
    assert!(
        matches!(
            error,
            Error::Timeout {
                limit: TimeLimit::Statement,
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(error.sqlstate(), Some("57014"));
    assert!(error.to_string().contains("statement timeout"), "{error}");
    assert!(!error.can_run_again(), "it would hit the limit again");
}

#[tokio::test]
async fn a_statement_that_sleeps_past_the_statement_timeout_fails_naming_it() {
    let db = TestDb::migrated().await;
    on_each_episode(&db, "perform pg_sleep(30)").await;
    let options = support::connect_options().statement_timeout(Duration::from_millis(500));
    let store = gnomon::Store::connect(&db.login_url(), &options)
        .await
        .unwrap();
    let t = tenant();

    let error = store
        .as_user(user(t, &["support"]))
        .record_episode(&episode(t, "Too slow."))
        .await
        .expect_err("the trigger sleeps past the limit");

    assert_statement_timeout(&error);
    assert_eq!(episodes(&db).await, 0);
}

/// The three limits as Postgres reports them inside the Store transaction
/// that writes an Episode through a Store with `options`: the statement
/// timeout, the idle-in-transaction timeout and the connection check
/// interval. The login role has limits of its own: the harness's statement
/// timeout of 60 s, and here an idle timeout of 7 min and a check of 9 s.
async fn limits_under(options: gnomon::ConnectOptions) -> (String, String, String) {
    let db = TestDb::migrated().await;
    let admin = db.admin().await;
    admin
        .batch_execute(&format!(
            "alter role {login} in database {db} set idle_in_transaction_session_timeout = '7min';
             alter role {login} in database {db} set client_connection_check_interval = '9s';
             create table public.seen (statement text, idle text, connection_check text);",
            login = support::LOGIN_ROLE,
            db = db.name,
        ))
        .await
        .unwrap();
    on_each_episode(
        &db,
        "insert into public.seen values (current_setting('statement_timeout'),
             current_setting('idle_in_transaction_session_timeout'),
             current_setting('client_connection_check_interval'))",
    )
    .await;
    let store = gnomon::Store::connect(&db.login_url(), &options)
        .await
        .unwrap();
    let t = tenant();
    store
        .as_user(user(t, &["support"]))
        .record_episode(&episode(t, "What limits hold here?"))
        .await
        .unwrap();
    let seen = admin
        .query_one("select * from public.seen", &[])
        .await
        .unwrap();

    // The Store set its limits in its transaction alone: the login role's
    // own stay, the harness's 60 s among them.
    let own = db
        .login()
        .await
        .query_one(
            "select current_setting('statement_timeout'),
                    current_setting('idle_in_transaction_session_timeout'),
                    current_setting('client_connection_check_interval')",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(
        (own.get(0), own.get(1), own.get(2)),
        seen_as("1min", "7min", "9s"),
        "the login role's own limits"
    );
    (seen.get(0), seen.get(1), seen.get(2))
}

fn seen_as(statement: &str, idle: &str, connection_check: &str) -> (String, String, String) {
    (statement.into(), idle.into(), connection_check.into())
}

#[tokio::test]
async fn every_store_transaction_sets_the_limits_over_the_login_roles_own() {
    // The defaults, over the harness's 60 s.
    assert_eq!(
        limits_under(support::connect_options()).await,
        seen_as("30s", "1min", "5s")
    );
    let own = support::connect_options()
        .statement_timeout(Duration::from_secs(2))
        .idle_in_transaction_timeout(Duration::from_secs(3))
        .connection_check_interval(Duration::from_secs(4));
    assert_eq!(limits_under(own).await, seen_as("2s", "3s", "4s"));
}

#[tokio::test]
async fn a_limit_of_zero_leaves_the_login_roles_setting_in_force() {
    let none = support::connect_options()
        .statement_timeout(Duration::ZERO)
        .idle_in_transaction_timeout(Duration::ZERO)
        .connection_check_interval(Duration::ZERO);
    assert_eq!(limits_under(none).await, seen_as("1min", "7min", "9s"));
    let one = support::connect_options().idle_in_transaction_timeout(Duration::ZERO);
    assert_eq!(limits_under(one).await, seen_as("30s", "7min", "5s"));
}

#[tokio::test]
async fn a_limit_is_whole_milliseconds_rounded_up_and_no_more_than_postgres_counts() {
    // Rounded down, a part of a millisecond would be 0, which is no limit.
    let options = support::connect_options()
        .statement_timeout(Duration::MAX)
        .idle_in_transaction_timeout(Duration::from_secs(3) + Duration::from_nanos(1))
        .connection_check_interval(Duration::from_nanos(1));
    assert_eq!(
        limits_under(options).await,
        seen_as("2147483647ms", "3001ms", "1ms")
    );
}

fn assert_idle_timeout(error: &Error) {
    assert!(
        matches!(
            error,
            Error::Timeout {
                limit: TimeLimit::IdleInTransaction,
                ..
            }
        ),
        "{error:?}"
    );
    assert_eq!(error.sqlstate(), Some("25P03"));
    assert!(
        error.to_string().contains("idle-in-transaction timeout"),
        "{error}"
    );
    assert!(error.can_run_again(), "nothing was saved");
}

#[tokio::test]
async fn a_transaction_left_idle_past_the_idle_timeout_fails_on_its_next_statement_naming_it() {
    let db = TestDb::migrated().await;
    let options = support::connect_options()
        .max_connections(1)
        .idle_in_transaction_timeout(Duration::from_millis(300));
    let url = db.direct_login_url_through(db.direct_server_addr().await);
    let store = gnomon::Store::connect(&url, &options).await.unwrap();
    let t = tenant();
    let alice = store.as_user(user(t, &["support"]));

    // The next statement is a call, then COMMIT, then ROLLBACK.
    for next in 0..3 {
        let mut tx = alice.transaction(t).await.unwrap();
        tx.record_episode(&episode(t, "Held too long."))
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;

        let error = match next {
            0 => tx.record_episode(&episode(t, "Too late.")).await.map(drop),
            1 => tx.commit().await,
            _ => tx.rollback().await,
        }
        .expect_err("the server ended the session");
        assert_idle_timeout(&error);
    }
    assert_eq!(episodes(&db).await, 0);

    // The pool's one connection was ended for being idle in a transaction,
    // and a connection idle in the pool is not: a later call runs.
    alice
        .record_episode(&episode(t, "On a new connection."))
        .await
        .unwrap();
    tokio::time::sleep(Duration::from_secs(1)).await;
    alice
        .record_episode(&episode(t, "After a second in the pool."))
        .await
        .unwrap();
    assert_eq!(episodes(&db).await, 2);
}

/// A connection the server closed for another reason is not taken for one it
/// ended for being idle.
#[tokio::test]
async fn a_connection_lost_in_a_transaction_that_was_not_idle_is_lost() {
    let db = TestDb::migrated().await;
    let url = db.direct_login_url_through(db.direct_server_addr().await);
    for options in [
        support::connect_options(),
        support::connect_options().idle_in_transaction_timeout(Duration::ZERO),
    ] {
        let store = gnomon::Store::connect(&url, &options).await.unwrap();
        let t = tenant();
        let alice = store.as_user(user(t, &["support"]));
        let mut tx = alice.transaction(t).await.unwrap();
        db.admin()
            .await
            .execute(
                "select pg_terminate_backend(pid, 10000) from pg_stat_activity
                 where datname = current_database() and usename = $1",
                &[&support::LOGIN_ROLE],
            )
            .await
            .unwrap();

        let error = tx
            .record_episode(&episode(t, "No one there."))
            .await
            .expect_err("the server ended the session");

        assert!(
            matches!(
                error,
                Error::Unavailable {
                    reason: gnomon::UnavailableReason::Lost,
                    ..
                }
            ),
            "{error:?}"
        );
    }
}

/// The statement itself can get the server's answer, when the connection
/// had not been seen to close before it was sent.
#[tokio::test]
async fn a_statement_answered_with_the_idle_timeouts_sqlstate_names_the_limit() {
    let db = TestDb::migrated().await;
    on_each_episode(&db, "raise sqlstate '25P03'").await;
    let t = tenant();

    let error = db
        .store()
        .await
        .as_user(user(t, &["support"]))
        .record_episode(&episode(t, "Answered."))
        .await
        .expect_err("the trigger raises");

    assert_idle_timeout(&error);
}

/// A cancel request has the statement timeout's SQLSTATE, `57014`, which the
/// trigger raises. It is no timeout when the statement ended sooner than the
/// Store's limit. With no limit of the Store's own, the Store cannot tell.
#[tokio::test]
async fn a_statement_cancelled_sooner_than_the_statement_timeout_is_not_a_timeout() {
    let db = TestDb::migrated().await;
    on_each_episode(&db, "raise sqlstate '57014'").await;
    let t = tenant();
    let record = async |options: gnomon::ConnectOptions| {
        gnomon::Store::connect(&db.login_url(), &options)
            .await
            .unwrap()
            .as_user(user(t, &["support"]))
            .record_episode(&episode(t, "Cancelled."))
            .await
            .expect_err("the trigger raises")
    };

    let cancelled = record(support::connect_options()).await;
    assert!(matches!(cancelled, Error::Database(_)), "{cancelled:?}");
    assert_eq!(cancelled.sqlstate(), Some("57014"));

    let unknown = record(support::connect_options().statement_timeout(Duration::ZERO)).await;
    assert_statement_timeout(&unknown);
}

#[tokio::test]
async fn a_statement_the_login_roles_own_timeout_ends_names_the_statement_timeout() {
    let db = TestDb::migrated().await;
    db.admin()
        .await
        .batch_execute(&format!(
            "alter role {} in database {} set statement_timeout = '500ms'",
            support::LOGIN_ROLE,
            db.name,
        ))
        .await
        .unwrap();
    on_each_episode(&db, "perform pg_sleep(30)").await;
    let options = support::connect_options().statement_timeout(Duration::ZERO);
    let store = gnomon::Store::connect(&db.login_url(), &options)
        .await
        .unwrap();
    let t = tenant();

    let error = store
        .as_user(user(t, &["support"]))
        .record_episode(&episode(t, "Too slow."))
        .await
        .expect_err("the login role's limit ends it");

    assert_statement_timeout(&error);
}

/// The pid of a backend of the login role in this database that waits on a
/// lock, once there is one. It drives `call` until then.
async fn waiting_on_a_lock<F>(db: &TestDb, call: &mut F) -> i32
where
    F: Future<Output: std::fmt::Debug> + Unpin,
{
    let admin = db.admin().await;
    loop {
        tokio::select! {
            done = &mut *call => panic!("the call finished while the lock was held: {done:?}"),
            _ = tokio::time::sleep(Duration::from_millis(20)) => {}
        }
        let waiting = admin
            .query_opt(
                "select pid from pg_stat_activity
                 where datname = current_database() and wait_event_type = 'Lock'",
                &[],
            )
            .await
            .unwrap();
        if let Some(row) = waiting {
            return row.get(0);
        }
    }
}

async fn is_running(db: &TestDb, pid: i32) -> bool {
    db.admin()
        .await
        .query_one(
            "select exists (select from pg_stat_activity where pid = $1)",
            &[&pid],
        )
        .await
        .unwrap()
        .get(0)
}

/// The Pipeline drops a stage's future at its deadline. The statement it
/// left running ends once the server sees that its client has gone, and not
/// when the statement would have ended by itself.
#[tokio::test]
async fn a_call_dropped_mid_statement_leaves_no_backend_after_the_connection_check() {
    let db = TestDb::migrated().await;
    let interval = Duration::from_millis(200);
    let options = support::connect_options().connection_check_interval(interval);
    let url = db.direct_login_url_through(db.direct_server_addr().await);
    let store = gnomon::Store::connect(&url, &options).await.unwrap();
    let t = tenant();
    let scope = Scope::new("support");
    let worker = store.as_worker(t, scope.clone(), None);
    let mut holder = worker.transaction(t).await.unwrap();
    holder
        .lock_scope(&scope, Duration::from_secs(1))
        .await
        .unwrap();

    let mut tx = worker.transaction(t).await.unwrap();
    let pid = {
        let waiting = tx.lock_scope(&scope, Duration::from_secs(600));
        tokio::pin!(waiting);
        waiting_on_a_lock(&db, &mut waiting).await
    };
    // The call is dropped, and its transaction with it, while the server
    // still runs the statement, which waits for as long as the lock is held.
    drop(tx);

    let gone = async {
        while is_running(&db, pid).await {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    };
    tokio::time::timeout(interval + Duration::from_secs(10), gone)
        .await
        .expect("the statement ran on after its client had gone");
    holder.commit().await.unwrap();
}

/// The wait for a Scope's lock is a statement too.
#[tokio::test]
async fn a_scope_lock_wait_that_reaches_the_statement_timeout_names_it() {
    let db = TestDb::migrated().await;
    let options = support::connect_options().statement_timeout(Duration::from_millis(500));
    let store = gnomon::Store::connect(&db.login_url(), &options)
        .await
        .unwrap();
    let t = tenant();
    let scope = Scope::new("support");
    let worker = store.as_worker(t, scope.clone(), None);
    let mut holder = worker.transaction(t).await.unwrap();
    holder
        .lock_scope(&scope, Duration::from_secs(1))
        .await
        .unwrap();

    let mut tx = worker.transaction(t).await.unwrap();
    let error = tx
        .lock_scope(&scope, Duration::from_secs(600))
        .await
        .expect_err("the lock is held");

    assert_statement_timeout(&error);
    holder.commit().await.unwrap();
}

/// A wait for a Scope's lock that ends for another reason than the lock
/// timeout is no conflict, so its holder does not run it again as one.
#[tokio::test]
async fn a_scope_lock_wait_ended_by_a_cancel_request_is_not_a_conflict() {
    let db = TestDb::migrated().await;
    let store = db.store().await;
    let t = tenant();
    let scope = Scope::new("support");
    let worker = store.as_worker(t, scope.clone(), None);
    let mut holder = worker.transaction(t).await.unwrap();
    holder
        .lock_scope(&scope, Duration::from_secs(1))
        .await
        .unwrap();

    let mut tx = worker.transaction(t).await.unwrap();
    let waiting = tx.lock_scope(&scope, Duration::from_secs(20));
    tokio::pin!(waiting);
    let pid = waiting_on_a_lock(&db, &mut waiting).await;
    db.admin()
        .await
        .execute("select pg_cancel_backend($1)", &[&pid])
        .await
        .unwrap();
    let error = waiting.await.expect_err("the wait was cancelled");

    assert!(matches!(error, Error::Database(_)), "{error:?}");
    assert_eq!(error.sqlstate(), Some("57014"));
    holder.commit().await.unwrap();
}
