//! Seam 1 under concurrency: no caller's context reaches another caller's
//! call.
//!
//! Many Stores, each running its calls in turn on a connection of its pool,
//! run users and workers on different
//! Tenants and Scopes at once. Raw connections as the login role run beside
//! them and check that nothing the Store set is left on the session. Lane 4
//! runs this through PgBouncer and Supavisor in transaction mode, where the
//! callers and the bystanders share a small pool of server connections, so
//! a role or claims left on a server connection would reach another
//! client's transaction (ADR-0001, ADR-0020).

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{Arc, Mutex};

use gnomon::{Caller, EpisodeId, Error, NewEpisode, Scope, Store, TenantId};
use support::TestDb;
use support::bystanders::Bystanders;
use tokio::sync::Barrier;

/// More clients than the poolers' default pool of 20 server connections,
/// so their transactions share server connections.
const STORES: usize = 24;
const BYSTANDERS: usize = 6;
const ROUNDS: usize = 20;

#[derive(Clone, Copy)]
enum Role {
    User,
    Worker,
}

/// Who one caller is: its Tenant, shared with one sibling in another Scope,
/// its Scope, and whether it is an end user or a worker.
#[derive(Clone)]
struct Identity {
    tenant: TenantId,
    scope: String,
    role: Role,
}

impl Identity {
    fn caller<'s>(&self, store: &'s Store) -> Caller<'s> {
        match self.role {
            Role::Worker => store.as_worker(self.tenant, Scope::new(&self.scope), None),
            Role::User => store.as_user(support::user(self.tenant, &[&self.scope])),
        }
    }
}

/// The latest Episode each caller recorded, for the others to try to read.
type Latest = Arc<Mutex<Vec<Option<EpisodeId>>>>;

async fn run_caller(
    i: usize,
    who: Vec<Identity>,
    store: Store,
    latest: Latest,
    start: Arc<Barrier>,
) -> Result<usize, String> {
    let me = &who[i];
    // The sibling shares this caller's Tenant in another Scope. The
    // stranger is in another Tenant.
    let sibling = i ^ 1;
    let stranger = (i + 2) % who.len();
    let caller = me.caller(&store);
    start.wait().await;
    let mut checks = 0;
    for round in 0..ROUNDS {
        let content = format!("caller {i}, round {round}");
        let id = caller
            .record_episode(&NewEpisode {
                tenant: Some(me.tenant),
                scope: Scope::new(&me.scope),
                content: content.clone(),
                reference_time: "2026-01-01T00:00:00Z".parse().unwrap(),
                authority: None,
            })
            .await
            .map_err(|e| format!("caller {i} round {round}: record: {}", support::chain(&e)))?;
        latest.lock().unwrap()[i] = Some(id);

        let read = caller
            .read_episode(me.tenant, id)
            .await
            .map_err(|e| {
                format!(
                    "caller {i} round {round}: read its own Episode: {}",
                    support::chain(&e)
                )
            })?
            .ok_or_else(|| format!("caller {i} round {round}: its own Episode is not visible"))?;
        if read.tenant != me.tenant || read.scope.as_str() != me.scope || read.content != content {
            return Err(format!(
                "caller {i} round {round}: read {read:?} for its own Episode"
            ));
        }
        checks += 1;

        let theirs = latest.lock().unwrap()[sibling];
        if let Some(theirs) = theirs {
            match caller.read_episode(me.tenant, theirs).await {
                Ok(None) => checks += 1,
                Ok(Some(e)) => {
                    return Err(format!(
                        "caller {i} round {round}: read caller {sibling}'s Episode in Scope {}",
                        e.scope
                    ));
                }
                Err(e) => return Err(format!("caller {i} round {round}: {}", support::chain(&e))),
            }
        }

        let theirs = latest.lock().unwrap()[stranger];
        if let Some(theirs) = theirs {
            match caller.read_episode(who[stranger].tenant, theirs).await {
                Err(Error::TenantMismatch(_)) => checks += 1,
                Ok(found) => {
                    return Err(format!(
                        "caller {i} round {round}: a call in caller {stranger}'s Tenant \
                         ran with this caller's claims and read {found:?}"
                    ));
                }
                Err(e) => return Err(format!("caller {i} round {round}: {}", support::chain(&e))),
            }
        }
    }
    Ok(checks)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_callers_never_see_another_callers_tenant_or_claims() {
    let db = TestDb::migrated().await;
    let tenants: Vec<TenantId> = (0..STORES / 2).map(|_| support::tenant()).collect();
    let who: Vec<Identity> = (0..STORES)
        .map(|i| Identity {
            tenant: tenants[i / 2],
            scope: format!("scope-{i}"),
            role: if i % 3 == 0 { Role::Worker } else { Role::User },
        })
        .collect();

    let mut stores = Vec::new();
    for _ in 0..STORES {
        stores.push(db.store().await);
    }
    let latest: Latest = Arc::new(Mutex::new(vec![None; STORES]));
    let bystanders = Bystanders::start(&db, BYSTANDERS).await;
    let start = Arc::new(Barrier::new(STORES));

    let callers: Vec<_> = stores
        .into_iter()
        .enumerate()
        .map(|(i, store)| {
            tokio::spawn(run_caller(
                i,
                who.clone(),
                store,
                latest.clone(),
                start.clone(),
            ))
        })
        .collect();
    let mut caller_results = Vec::new();
    for c in callers {
        caller_results.push(c.await.expect("a caller task panicked"));
    }
    let bystander_results = bystanders.stop().await;

    let mut failures = Vec::new();
    let mut caller_checks = 0;
    for r in caller_results {
        match r {
            Ok(n) => caller_checks += n,
            Err(e) => failures.push(e),
        }
    }
    let bystander_checks = match bystander_results {
        Ok(n) => n,
        Err(e) => {
            failures.extend(e);
            0
        }
    };
    println!(
        "{STORES} callers on {} Tenants, {ROUNDS} rounds: {caller_checks} caller checks, \
         {bystander_checks} bystander checks",
        STORES / 2
    );
    assert!(failures.is_empty(), "{failures:#?}");
    assert!(
        caller_checks >= STORES * ROUNDS,
        "only {caller_checks} caller checks ran"
    );
}
