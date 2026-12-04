//! Raw connections as the login role that run beside concurrent callers and
//! check that nothing a caller set is left on a server connection.
//!
//! Each bystander runs transactions in a loop until it is stopped, and each
//! transaction must see no claims, no role and no user but the login role.
//! In lane 4 the bystanders share the pooler's server connections with the
//! callers, so a role or claims set at session level by any surface would
//! show here (ADR-0001, ADR-0020).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use tokio::task::JoinHandle;

use super::{LOGIN_ROLE, TestDb};

/// Transactions each bystander runs at least, however soon it is stopped.
const LEAST_CHECKS: usize = 20;

pub struct Bystanders {
    done: Arc<AtomicBool>,
    tasks: Vec<JoinHandle<Result<usize, String>>>,
}

impl Bystanders {
    /// Starts `count` bystanders on `db`'s login role.
    pub async fn start(db: &TestDb, count: usize) -> Bystanders {
        let done = Arc::new(AtomicBool::new(false));
        let mut tasks = Vec::new();
        for _ in 0..count {
            let client = db.login().await;
            tasks.push(tokio::spawn(run(client, done.clone())));
        }
        Bystanders { done, tasks }
    }

    /// Stops them and returns how many transactions they checked, or every
    /// failure.
    pub async fn stop(self) -> Result<usize, Vec<String>> {
        self.done.store(true, Ordering::Relaxed);
        let mut checks = 0;
        let mut failures = Vec::new();
        for task in self.tasks {
            match task.await.expect("a bystander task panicked") {
                Ok(n) => checks += n,
                Err(e) => failures.push(e),
            }
        }
        if failures.is_empty() {
            Ok(checks)
        } else {
            Err(failures)
        }
    }
}

async fn run(mut client: tokio_postgres::Client, done: Arc<AtomicBool>) -> Result<usize, String> {
    let mut checks = 0;
    while !done.load(Ordering::Relaxed) || checks < LEAST_CHECKS {
        let tx = client.transaction().await.map_err(|e| super::chain(&e))?;
        let row = tx
            .query_typed(
                "select current_user::text, \
                        coalesce(current_setting('request.jwt.claims', true), ''), \
                        current_setting('role')",
                &[],
            )
            .await
            .map_err(|e| super::chain(&e))?
            .remove(0);
        tx.commit().await.map_err(|e| super::chain(&e))?;
        let (user, claims, role): (String, String, String) = (row.get(0), row.get(1), row.get(2));
        if user != LOGIN_ROLE || !claims.is_empty() || role != "none" {
            return Err(format!(
                "a bystander's transaction ran as {user} with role {role} and claims {claims:?}"
            ));
        }
        checks += 1;
        // Give the callers' tasks a turn on a single-threaded runtime.
        tokio::task::yield_now().await;
    }
    Ok(checks)
}
