//! `/readyz` keeps its result for one second and runs one check at a time
//! (#286, ADR-0030), driven over real HTTP against an in-process server on a
//! database. The cache's clock is covered by the unit tests in `health.rs`.

#[path = "../../gnomon/tests/issuer/mod.rs"]
mod issuer;
mod running;
#[path = "../../gnomon/tests/support/mod.rs"]
mod support;

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use running::Running;
use support::TestDb;

/// How long a call waits for the Store's one connection. A call that queued
/// behind a flood of probes, each holding the connection for a check, would
/// wait longer than this and fail with `unavailable`.
const WAIT_FOR_THE_CONNECTION: Duration = Duration::from_millis(100);

/// The probes in flight at once.
const PROBERS: usize = 100;

#[tokio::test]
async fn a_flood_of_probes_leaves_the_one_pool_connection_to_an_api_call() {
    let db = TestDb::migrated().await;
    let server = Arc::new(
        Running::start_with_one_connection(&db.login_url(), WAIT_FOR_THE_CONNECTION).await,
    );
    let tenant = db.default_tenant().await.to_string();
    let token = server.token(&tenant, &["support"]);

    let flooding = Arc::new(AtomicBool::new(true));
    let (probes, not_ready) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicUsize::new(0)));
    let probers: Vec<_> = (0..PROBERS)
        .map(|_| {
            let (server, flooding) = (server.clone(), flooding.clone());
            let (probes, not_ready) = (probes.clone(), not_ready.clone());
            tokio::spawn(async move {
                while flooding.load(Ordering::SeqCst) {
                    let reply = server.get("/readyz").await;
                    probes.fetch_add(1, Ordering::SeqCst);
                    if reply.status != 200 {
                        not_ready.fetch_add(1, Ordering::SeqCst);
                    }
                }
            })
        })
        .collect();

    // Let the flood build up, then call the API while it runs.
    tokio::time::sleep(Duration::from_millis(300)).await;
    let reply = server
        .post("maintain", Some(&token), r#"{"scope": "support"}"#)
        .await;
    flooding.store(false, Ordering::SeqCst);
    for prober in probers {
        prober.await.unwrap();
    }

    assert_eq!(reply.status, 200, "{}", reply.body);
    assert!(probes.load(Ordering::SeqCst) >= PROBERS);
    assert_eq!(
        not_ready.load(Ordering::SeqCst),
        0,
        "every probe in the flood found the server ready"
    );
}
