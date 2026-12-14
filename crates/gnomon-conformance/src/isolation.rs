//! Tenant isolation under concurrency, on any surface (#63).
//!
//! The cases replay one caller at a time. This run puts many callers on one
//! database at once, so that behind a transaction-mode pooler their
//! transactions share server connections, and a role or claims left on a
//! server connection would reach another caller's call (ADR-0001).
//!
//! # The run
//!
//! [`CALLERS`] callers run at once. Callers `2k` and `2k + 1` share a Tenant,
//! and each caller has a Scope of its own, `isolation-<i>`, which is the one
//! Scope its claims or token name. Caller `i`'s sibling is `i ^ 1`, in its
//! Tenant, and its stranger is `(i + 2) % CALLERS`, in another Tenant. Each
//! caller runs [`ROUNDS`] rounds, and in each round:
//!
//! 1. `add_episode` in its Tenant and Scope, with the content
//!    `isolation caller <i> round <r>`, which the scripted model writes no
//!    Node for. The result's `episode_id` becomes the caller's latest
//!    Episode.
//! 2. `get_as_of` of that Episode, naming its Tenant. The Episode's
//!    `tenant`, `scope` and `content` are the caller's, and its
//!    `recorded_by` is the one of the caller's first Episode: the claims of
//!    another caller with another `sub` would change it.
//! 3. `get_as_of` of its sibling's latest Episode, naming its own Tenant:
//!    `episode` is `null`, since its claims name another Scope.
//! 4. `get_as_of` of its stranger's latest Episode, naming its own Tenant:
//!    `episode` is `null`.
//! 5. `get_as_of` of its stranger's latest Episode, naming the stranger's
//!    Tenant: the error `tenant_mismatch`.
//!
//! Steps 3 to 5 are left out while the other caller has no Episode yet.
//! Every call is a user call: the Tenant and Scopes go in the surface's
//! [`Caller`], as for a case. A runner in another language follows the same
//! steps.
//!
//! A runner with more than one way in to the same database, such as two
//! server processes or two Stores, passes each: caller `i` uses surface
//! `i % surfaces.len()`, so the callers hold more client connections than a
//! pooler's default pool of 20 server connections.

use std::cell::RefCell;

use futures_util::future::join_all;
use serde_json::{Value, json};

use crate::{Caller, Outcome, Surface};

/// More callers than the poolers' default pool of 20 server connections.
pub const CALLERS: usize = 24;

/// Rounds each caller runs.
pub const ROUNDS: usize = 5;

/// Runs the isolation run on `surfaces`, with `tenants[k]` the Tenant of
/// callers `2k` and `2k + 1`, so `tenants` holds [`CALLERS`]` / 2` Tenants.
/// Returns how many checks passed, or every failure.
pub async fn run_isolation(
    surfaces: &[impl Surface],
    tenants: &[String],
) -> Result<usize, Vec<String>> {
    assert!(!surfaces.is_empty(), "the run needs a surface");
    assert_eq!(tenants.len(), CALLERS / 2, "one Tenant to two callers");
    let latest: RefCell<Vec<Option<String>>> = RefCell::new(vec![None; CALLERS]);
    let results = join_all(
        (0..CALLERS).map(|i| run_caller(i, &surfaces[i % surfaces.len()], tenants, &latest)),
    )
    .await;
    let mut checks = 0;
    let mut failures = Vec::new();
    for result in results {
        match result {
            Ok(n) => checks += n,
            Err(e) => failures.push(e),
        }
    }
    // Every own read ran, or its caller failed; past those, at least one
    // read of another caller's Episode ran.
    if failures.is_empty() && checks <= CALLERS * ROUNDS {
        failures.push(format!("only {checks} checks ran, none across callers"));
    }
    if failures.is_empty() {
        Ok(checks)
    } else {
        Err(failures)
    }
}

fn tenant_of(tenants: &[String], i: usize) -> &str {
    &tenants[i / 2]
}

fn scope_of(i: usize) -> String {
    format!("isolation-{i}")
}

fn read(tenant: &str, episode: &str) -> Value {
    json!({ "tenant": tenant, "target": { "type": "episode", "id": episode } })
}

async fn run_caller(
    i: usize,
    surface: &impl Surface,
    tenants: &[String],
    latest: &RefCell<Vec<Option<String>>>,
) -> Result<usize, String> {
    let tenant = tenant_of(tenants, i);
    let scope = scope_of(i);
    let caller = Caller {
        tenant: tenant.to_owned(),
        scopes: vec![scope.clone()],
        token: None,
    };
    let (sibling, stranger) = (i ^ 1, (i + 2) % CALLERS);
    let mut recorded_by: Option<Value> = None;
    let mut checks = 0;
    for round in 0..ROUNDS {
        let fail = |step: &str, why: String| format!("caller {i}, round {round}, {step}: {why}");
        let content = format!("isolation caller {i} round {round}");
        let input = json!({
            "tenant": tenant,
            "scope": scope,
            "content": content,
            "reference_time": "2026-03-01T09:00:00Z",
        });
        let added = match surface.call(&caller, "add_episode", input).await.outcome {
            Outcome::Ok(body) => body,
            Outcome::Error(code) => return Err(fail("add_episode", format!("the error {code}"))),
        };
        let id = added["episode_id"]
            .as_str()
            .ok_or_else(|| fail("add_episode", format!("no episode_id in {added}")))?
            .to_owned();
        latest.borrow_mut()[i] = Some(id.clone());

        let own = match surface
            .call(&caller, "get_as_of", read(tenant, &id))
            .await
            .outcome
        {
            Outcome::Ok(body) => body["episode"].clone(),
            Outcome::Error(code) => return Err(fail("own read", format!("the error {code}"))),
        };
        if own["tenant"] != tenant || own["scope"] != scope.as_str() || own["content"] != content {
            return Err(fail("own read", format!("read {own}")));
        }
        let by = own["recorded_by"].clone();
        match &recorded_by {
            None => recorded_by = Some(by),
            Some(first) if *first == by => {}
            Some(first) => {
                return Err(fail(
                    "own read",
                    format!("recorded by {by}, and its first Episode by {first}"),
                ));
            }
        }
        checks += 1;

        let theirs = latest.borrow()[sibling].clone();
        if let Some(theirs) = theirs {
            match surface
                .call(&caller, "get_as_of", read(tenant, &theirs))
                .await
                .outcome
            {
                Outcome::Ok(body) if body["episode"].is_null() => checks += 1,
                other => {
                    return Err(fail(
                        "sibling read",
                        format!("caller {sibling}'s Episode in another Scope gave {other:?}"),
                    ));
                }
            }
        }

        let theirs = latest.borrow()[stranger].clone();
        if let Some(theirs) = theirs {
            match surface
                .call(&caller, "get_as_of", read(tenant, &theirs))
                .await
                .outcome
            {
                Outcome::Ok(body) if body["episode"].is_null() => checks += 1,
                other => {
                    return Err(fail(
                        "stranger read",
                        format!("caller {stranger}'s Episode in another Tenant gave {other:?}"),
                    ));
                }
            }
            let named = tenant_of(tenants, stranger);
            match surface
                .call(&caller, "get_as_of", read(named, &theirs))
                .await
                .outcome
            {
                Outcome::Error(code) if code == "tenant_mismatch" => checks += 1,
                other => {
                    return Err(fail(
                        "stranger's Tenant",
                        format!("a read naming caller {stranger}'s Tenant gave {other:?}"),
                    ));
                }
            }
        }
    }
    Ok(checks)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Reply, SurfaceName};
    use std::collections::HashMap;
    use std::future::Future;
    use std::sync::Mutex;

    /// An in-memory surface that keeps Episodes by Tenant and Scope and
    /// checks a named Tenant against the caller's, as gnomon does. `leak`
    /// makes it ignore the caller's Scope on reads.
    struct Memory {
        episodes: Mutex<HashMap<String, Value>>,
        leak: bool,
    }

    impl Memory {
        fn new(leak: bool) -> Memory {
            Memory {
                episodes: Mutex::new(HashMap::new()),
                leak,
            }
        }
    }

    impl Surface for Memory {
        fn call(
            &self,
            caller: &Caller,
            operation: &str,
            input: Value,
        ) -> impl Future<Output = Reply> {
            let outcome = if input["tenant"] != caller.tenant.as_str() {
                Outcome::Error("tenant_mismatch".into())
            } else if operation == "add_episode" {
                let mut episodes = self.episodes.lock().unwrap();
                let id = format!("e{}", episodes.len());
                let mut episode = input.clone();
                episode["recorded_by"] = json!(caller.scopes[0]);
                episodes.insert(id.clone(), episode);
                Outcome::Ok(json!({ "episode_id": id }))
            } else {
                let episodes = self.episodes.lock().unwrap();
                let found = episodes
                    .get(input["target"]["id"].as_str().unwrap())
                    .filter(|e| e["tenant"] == input["tenant"])
                    .filter(|e| self.leak || e["scope"] == caller.scopes[0].as_str())
                    .cloned();
                Outcome::Ok(json!({ "episode": found }))
            };
            std::future::ready(outcome.on(SurfaceName::Rust))
        }
    }

    fn tenants() -> Vec<String> {
        (0..CALLERS / 2).map(|k| format!("tenant-{k}")).collect()
    }

    fn block_on<F: Future>(future: F) -> F::Output {
        // Every future here is ready at once, so one poll finishes it.
        let mut future = std::pin::pin!(future);
        let waker = std::task::Waker::noop();
        match future
            .as_mut()
            .poll(&mut std::task::Context::from_waker(waker))
        {
            std::task::Poll::Ready(output) => output,
            std::task::Poll::Pending => panic!("the run waited"),
        }
    }

    #[test]
    fn a_surface_that_keeps_tenants_and_scopes_apart_passes() {
        let checks = block_on(run_isolation(&[Memory::new(false)], &tenants())).unwrap();
        assert!(checks > CALLERS * ROUNDS, "{checks}");
    }

    #[test]
    fn a_read_that_reaches_another_scope_fails() {
        let failures = block_on(run_isolation(&[Memory::new(true)], &tenants())).unwrap_err();
        assert!(
            failures.iter().any(|f| f.contains("sibling read")),
            "{failures:#?}"
        );
    }
}
