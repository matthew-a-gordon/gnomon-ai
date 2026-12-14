//! The Node binding's tests (#52): the conformance cases replayed through
//! the installed npm package, the Tenant isolation run (#63), and the
//! binding's own `node --test` suite.
//!
//! They need the package built and installed, so they are ignored in a
//! plain `cargo nextest run`. `scripts/test-node.sh` builds the addon, packs
//! the main package and the build platform's package, installs both from the
//! tarballs into a directory with no network, and runs them with
//! `GNOMON_TEST_NODE_MODULES` set to its `node_modules`.
//!
//! The model is the conformance suite's scripted model, served over HTTP by
//! `gnomon_conformance::endpoint`, so the Node runner gets the same graph the
//! Rust runner gets. Each case runs on a fresh database with the migration
//! files applied and the case's `grants` given to `authenticated`.

#![allow(clippy::unwrap_used)]

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;

use gnomon_conformance::endpoint::ScriptedEndpoint;
use gnomon_conformance::{
    GRANT_ERASURE, GRANT_KIND_REGISTRATION, Ran, SurfaceName, cases_dir, load_cases,
};
use support::TestDb;

fn node_modules() -> PathBuf {
    std::env::var_os("GNOMON_TEST_NODE_MODULES")
        .map(PathBuf::from)
        .expect("set GNOMON_TEST_NODE_MODULES to the node_modules that holds gnomon-ai, or run scripts/test-node.sh")
}

fn tests_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../gnomon-node/tests")
}

/// `node`, finding the installed package by `NODE_PATH`.
fn node() -> Command {
    let mut command = Command::new("node");
    command.env("NODE_PATH", node_modules());
    command
}

/// Runs `command` to its end, and fails with its output when it fails.
/// Returns its standard output.
async fn succeeds(mut command: Command) -> String {
    let output = tokio::task::spawn_blocking(move || command.output())
        .await
        .unwrap()
        .expect("node starts");
    assert!(
        output.status.success(),
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

async fn grant(db: &TestDb, grants: &[String]) {
    for g in grants {
        match g.as_str() {
            GRANT_ERASURE => db.grant_erasure("authenticated").await,
            GRANT_KIND_REGISTRATION => db.grant_kind_registration("authenticated").await,
            other => panic!("no grant {other}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the npm package: run scripts/test-node.sh"]
async fn every_case_passes_on_the_node_binding() {
    let endpoint = ScriptedEndpoint::start().unwrap();
    let config = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(config.path(), endpoint.config().to_string()).unwrap();
    let cases = load_cases(&cases_dir()).unwrap();
    assert!(cases.len() >= 2, "the suite lost its cases");
    for (file, case) in cases {
        let db = TestDb::migrated().await;
        grant(&db, &case.grants).await;
        let mut command = node();
        command
            .arg(tests_dir().join("conformance.js"))
            .arg(db.login_url())
            .arg(cases_dir().join(&file))
            .arg(config.path());
        let report: Vec<Ran> = serde_json::from_str(&succeeds(command).await).unwrap();
        assert_eq!(
            report,
            vec![Ran::on(SurfaceName::Node); case.steps.len()],
            "{file}"
        );
    }
}

/// Tenant isolation under concurrency (#63) through the package: 24
/// callers in 12 Tenants at once on 12 Clients, as
/// `gnomon_conformance::isolation` describes, with raw login-role
/// connections watching beside them.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the npm package: run scripts/test-node.sh"]
async fn tenants_stay_apart_under_concurrency_on_the_node_binding() {
    let endpoint = ScriptedEndpoint::start().unwrap();
    let config = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(config.path(), endpoint.config().to_string()).unwrap();
    let db = TestDb::migrated().await;
    let mut command = node();
    command
        .arg(tests_dir().join("isolation.js"))
        .arg(db.login_url())
        .arg(config.path());
    support::isolation::watched(&db, succeeds(command)).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the npm package: run scripts/test-node.sh"]
async fn the_node_tests_pass() {
    let db = TestDb::migrated().await;
    // The callback tests' model function asks the scripted model (#59).
    let endpoint = ScriptedEndpoint::start().unwrap();
    let mut command = node();
    command
        .args(["--expose-gc", "--test", "--test-concurrency=1"])
        .arg(tests_dir().join("client.test.js"))
        .arg(tests_dir().join("callbacks.test.js"))
        .env("GNOMON_TEST_NODE_DATABASE_URL", db.login_url())
        .env("GNOMON_TEST_SCRIPTED_MODEL_URL", endpoint.base_url());
    succeeds(command).await;
}
