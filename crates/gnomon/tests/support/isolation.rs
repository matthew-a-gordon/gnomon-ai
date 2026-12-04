//! The isolation run of the conformance suite (#63) on a test database,
//! with bystanders watching the login role's server connections.

use std::future::Future;

use gnomon_conformance::Surface;
use gnomon_conformance::isolation::{CALLERS, ROUNDS, run_isolation};

use super::TestDb;
use super::bystanders::Bystanders;

/// Raw login-role connections beside the callers.
pub const BYSTANDERS: usize = 6;

/// Fresh Tenants for the run, one to two callers.
pub fn tenants() -> Vec<String> {
    (0..CALLERS / 2)
        .map(|_| super::tenant().to_string())
        .collect()
}

/// Runs `work` with bystanders on `db`, and fails when a bystander saw a
/// role or claims left on its connection.
pub async fn watched<T>(db: &TestDb, work: impl Future<Output = T>) -> T {
    let bystanders = Bystanders::start(db, BYSTANDERS).await;
    let result = work.await;
    match bystanders.stop().await {
        Ok(checks) => println!("{BYSTANDERS} bystanders: {checks} clean transactions"),
        Err(failures) => panic!("{failures:#?}"),
    }
    result
}

/// The isolation run on `surfaces`, all on `db`, watched by bystanders.
pub async fn tenants_stay_apart(db: &TestDb, surfaces: &[impl Surface]) {
    let tenants = tenants();
    match watched(db, run_isolation(surfaces, &tenants)).await {
        Ok(checks) => println!(
            "{CALLERS} callers on {} Tenants, {ROUNDS} rounds: {checks} checks",
            CALLERS / 2
        ),
        Err(failures) => panic!("{failures:#?}"),
    }
}
