//! The four Erasure calls run under the long statement timeout (spec #282,
//! #302): `[pool] long_statement_timeout`, with no limit by default, in place
//! of the ordinary statement timeout, which a large Erasure would outlast.
//!
//! A trigger on the table an Erasure deletes from stands for the time a large
//! Erasure takes: it sleeps, and records the statement timeout it saw.

#![allow(clippy::unwrap_used)]

mod support;

use std::time::Duration;

use gnomon::{EdgeId, EpisodeId, Error, NewEpisode, NodeId, Scope, TimeLimit, ValidTime};
use serde_json::json;
use support::erasure::{SCOPE, World, at};

/// The four Erasure calls of the Store.
#[derive(Clone, Copy, Debug)]
enum Call {
    Episode,
    Node,
    Edge,
    Scope,
}

const CALLS: [Call; 4] = [Call::Episode, Call::Node, Call::Edge, Call::Scope];

/// What a call erases, and the table whose row it deletes.
#[derive(Clone, Copy)]
enum Target {
    Episode(EpisodeId),
    Node(NodeId),
    Edge(EdgeId),
    Scope,
}

impl Call {
    /// The table the call deletes exactly one row from, the row the trigger
    /// sleeps on.
    fn table(self) -> &'static str {
        match self {
            Call::Episode | Call::Scope => "episode",
            Call::Node => "node",
            Call::Edge => "edge",
        }
    }

    /// What the call erases, written so that the call deletes one row of
    /// [`table`](Self::table).
    async fn target(self, w: &World) -> Target {
        let e = w.episode(at(2024, 1, 1), None).await;
        match self {
            Call::Episode => Target::Episode(e),
            Call::Scope => Target::Scope,
            Call::Node => Target::Node(
                w.node("account", e, ValidTime::UNKNOWN, json!({ "plan": "basic" }))
                    .await,
            ),
            Call::Edge => {
                // Each endpoint has a Version of its own, so it stays.
                let a = w
                    .node("account", e, ValidTime::UNKNOWN, json!({ "plan": "basic" }))
                    .await;
                let c = w
                    .node("company", e, ValidTime::UNKNOWN, json!({ "name": "Acme" }))
                    .await;
                Target::Edge(
                    w.edge(a, c, e, ValidTime::UNKNOWN, json!({ "share": 1 }))
                        .await,
                )
            }
        }
    }
}

/// A world whose Store has `options`, and the trigger on each table an
/// Erasure deletes from. A delete sleeps for `sleep`. Every row deleted and
/// every Episode written is recorded in `public.seen` with the statement
/// timeout in force.
async fn world(options: gnomon::ConnectOptions, sleep: Duration) -> World {
    let mut w = World::new().await;
    w.store = gnomon::Store::connect(&w.db.login_url(), &options)
        .await
        .unwrap();
    let mut sql = format!(
        "create table public.seen (event text, statement_timeout text);
         create function public.on_row() returns trigger language plpgsql
             security definer set search_path = pg_catalog, public, pg_temp
             as $$ begin
                 insert into public.seen
                     values (tg_op || ' ' || tg_table_name, current_setting('statement_timeout'));
                 if tg_op = 'DELETE' then perform pg_sleep({}); return old; end if;
                 return new;
             end $$;
         create trigger on_insert before insert on gnomon.episode
             for each row execute function public.on_row();",
        sleep.as_secs_f64()
    );
    for table in ["episode", "node", "edge"] {
        sql.push_str(&format!(
            "create trigger on_delete before delete on gnomon.{table}
                 for each row execute function public.on_row();"
        ));
    }
    w.db.admin().await.batch_execute(&sql).await.unwrap();
    w
}

/// The statement timeouts the triggers saw, by event, in order.
async fn seen(w: &World) -> Vec<(String, String)> {
    w.db.admin()
        .await
        .query("select * from public.seen", &[])
        .await
        .unwrap()
        .iter()
        .map(|r| (r.get(0), r.get(1)))
        .collect()
}

async fn erase(w: &World, target: Target) -> Result<(), Error> {
    let caller = w.caller();
    match target {
        Target::Episode(e) => caller.erase_episode(w.tenant, e).await.map(drop),
        Target::Node(n) => caller.erase_node(w.tenant, n).await.map(drop),
        Target::Edge(e) => caller.erase_edge(w.tenant, e).await.map(drop),
        Target::Scope => caller
            .erase_scope(w.tenant, &Scope::new(SCOPE))
            .await
            .map(drop),
    }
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
}

#[tokio::test]
async fn each_erasure_that_outlasts_the_ordinary_statement_timeout_succeeds_under_the_long_one() {
    for call in CALLS {
        let options = support::connect_options()
            .statement_timeout(Duration::from_secs(1))
            .long_statement_timeout(Duration::from_secs(20));
        let w = world(options, Duration::from_millis(1500)).await;
        let target = call.target(&w).await;
        let before = seen(&w).await.len();

        erase(&w, target)
            .await
            .unwrap_or_else(|e| panic!("{call:?} was cut off: {e:?}"));

        assert_eq!(
            seen(&w).await[before..],
            [(format!("DELETE {}", call.table()), "20s".to_owned())],
            "{call:?}"
        );
    }
}

/// The default: no limit, which also overrides the 60 s of the login role.
#[tokio::test]
async fn an_erasure_has_no_statement_timeout_unless_the_long_one_is_set() {
    let options = support::connect_options().statement_timeout(Duration::from_secs(1));
    let w = world(options, Duration::from_millis(1500)).await;
    let target = Call::Episode.target(&w).await;
    let before = seen(&w).await.len();

    erase(&w, target).await.unwrap();

    assert_eq!(
        seen(&w).await[before..],
        [("DELETE episode".to_owned(), "0".to_owned())]
    );
}

#[tokio::test]
async fn an_erasure_that_reaches_the_long_statement_timeout_fails_naming_the_statement_timeout() {
    // The long limit is below the ordinary one, so the Store must compare
    // the time the Erasure took with the limit in force for it.
    for call in CALLS {
        let options = support::connect_options()
            .statement_timeout(Duration::from_secs(30))
            .long_statement_timeout(Duration::from_millis(500));
        let w = world(options, Duration::from_secs(10)).await;
        let target = call.target(&w).await;

        let error = erase(&w, target)
            .await
            .expect_err("the Erasure outlasts the long limit");

        assert_statement_timeout(&error);
    }
}

#[tokio::test]
async fn an_erasure_ended_by_a_cancel_request_is_no_timeout_though_it_outlasted_the_ordinary_one() {
    let options = support::connect_options()
        .statement_timeout(Duration::from_secs(1))
        .long_statement_timeout(Duration::from_secs(20));
    let w = world(options, Duration::from_secs(10)).await;
    let target = Call::Episode.target(&w).await;
    let erasing = erase(&w, target);
    tokio::pin!(erasing);

    // Past the ordinary limit, well before the long one.
    let admin = w.db.admin().await;
    let pid = loop {
        tokio::select! {
            done = &mut erasing => panic!("the Erasure ended early: {done:?}"),
            _ = tokio::time::sleep(Duration::from_millis(1500)) => {}
        }
        if let Some(row) = admin
            .query_opt(
                "select pid from pg_stat_activity
                 where datname = current_database() and query like '%erase_episode%'
                   and pid <> pg_backend_pid()",
                &[],
            )
            .await
            .unwrap()
        {
            break row.get::<_, i32>(0);
        }
    };
    admin
        .execute("select pg_cancel_backend($1)", &[&pid])
        .await
        .unwrap();
    let error = erasing.await.expect_err("the Erasure was cancelled");

    assert!(matches!(error, Error::Database(_)), "{error:?}");
    assert_eq!(error.sqlstate(), Some("57014"));
}

/// A Transaction goes on after an Erasure, and the limit it ran under before
/// holds again for the calls after it.
#[tokio::test]
async fn the_limit_a_transaction_ran_under_comes_back_after_an_erasure() {
    for (ordinary, back_to) in [
        (Duration::from_secs(1), "1s"),
        // No limit of the Store's: the login role's own.
        (Duration::ZERO, "1min"),
    ] {
        let options = support::connect_options()
            .statement_timeout(ordinary)
            .long_statement_timeout(Duration::from_secs(20));
        let w = world(options, Duration::from_millis(100)).await;
        let target = Call::Episode.target(&w).await;
        let Target::Episode(episode) = target else {
            unreachable!()
        };
        let before = seen(&w).await.len();

        let mut tx = w.caller().transaction(w.tenant).await.unwrap();
        tx.erase_episode(episode).await.unwrap();
        tx.record_episode(&NewEpisode {
            tenant: Some(w.tenant),
            scope: Scope::new(SCOPE),
            content: "After the Erasure.".to_owned(),
            reference_time: at(2024, 2, 1),
            authority: None,
        })
        .await
        .unwrap();
        tx.commit().await.unwrap();

        assert_eq!(
            seen(&w).await[before..],
            [
                ("DELETE episode".to_owned(), "20s".to_owned()),
                ("INSERT episode".to_owned(), back_to.to_owned()),
            ]
        );
    }
}

/// A failed Erasure leaves its transaction failed, and the next ordinary
/// call, a Store call of its own, runs under the ordinary limit again.
#[tokio::test]
async fn a_single_call_after_an_erasure_runs_under_the_ordinary_limit() {
    let options = support::connect_options()
        .statement_timeout(Duration::from_secs(1))
        .long_statement_timeout(Duration::from_secs(20));
    let w = world(options, Duration::from_millis(100)).await;
    let Target::Episode(episode) = Call::Episode.target(&w).await else {
        unreachable!()
    };
    let before = seen(&w).await.len();

    w.caller().erase_episode(w.tenant, episode).await.unwrap();
    w.episode(at(2024, 2, 1), None).await;

    assert_eq!(
        seen(&w).await[before..],
        [
            ("DELETE episode".to_owned(), "20s".to_owned()),
            ("INSERT episode".to_owned(), "1s".to_owned()),
        ]
    );
}
