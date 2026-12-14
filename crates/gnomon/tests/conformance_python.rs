//! The Python binding's tests (#51): the conformance cases replayed through
//! the built wheel, the Tenant isolation run (#63), and the binding's own
//! pytest suite.
//!
//! They need a Python with the wheel and pytest installed, so they are
//! ignored in a plain `cargo nextest run`. `scripts/test-python.sh` builds
//! the wheel into a virtual environment and runs them with
//! `GNOMON_TEST_PYTHON` set to its interpreter.
//!
//! The model is the conformance suite's scripted model, served over HTTP by
//! `gnomon_conformance::endpoint`, so the Python runner gets the same graph
//! the Rust runner gets. Each case replays twice, once through the async
//! calls and once through the sync calls, each on a fresh database with the
//! migration files applied and the case's `grants` given to `authenticated`.

#![allow(clippy::unwrap_used)]

mod support;

use std::path::{Path, PathBuf};
use std::process::Command;

use gnomon_conformance::endpoint::ScriptedEndpoint;
use gnomon_conformance::{
    GRANT_ERASURE, GRANT_KIND_REGISTRATION, Ran, SurfaceName, cases_dir, load_cases,
};
use support::TestDb;

fn python() -> PathBuf {
    std::env::var_os("GNOMON_TEST_PYTHON")
        .map(PathBuf::from)
        .expect("set GNOMON_TEST_PYTHON to a Python with the wheel and pytest, or run scripts/test-python.sh")
}

fn tests_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../gnomon-python/tests")
}

/// Runs `command` to its end, and fails with its output when it fails.
/// Returns its standard output.
async fn succeeds(mut command: Command) -> String {
    let output = tokio::task::spawn_blocking(move || command.output())
        .await
        .unwrap()
        .expect("the Python interpreter starts");
    assert!(
        output.status.success(),
        "{}\n{}\n{}",
        exit(&output.status),
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8(output.stdout).unwrap()
}

/// How a process ended: its exit code, or on unix the signal that killed it.
fn exit(status: &std::process::ExitStatus) -> String {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        if let Some(signal) = status.signal() {
            let core = if status.core_dumped() {
                ", core dumped"
            } else {
                ""
            };
            return format!("the process was killed by signal {signal}{core} ({status})");
        }
    }
    format!("the process exited with {status}")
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
#[ignore = "needs the wheel: run scripts/test-python.sh"]
async fn every_case_passes_on_the_python_binding() {
    let python = python();
    let endpoint = ScriptedEndpoint::start().unwrap();
    let config = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(config.path(), endpoint.config().to_string()).unwrap();
    let cases = load_cases(&cases_dir()).unwrap();
    assert!(cases.len() >= 2, "the suite lost its cases");
    for (file, case) in cases {
        for mode in ["async", "sync"] {
            let db = TestDb::migrated().await;
            grant(&db, &case.grants).await;
            let mut command = Command::new(&python);
            command
                .arg(tests_dir().join("conformance.py"))
                .arg(db.login_url())
                .arg(cases_dir().join(&file))
                .arg(config.path())
                .arg(mode);
            let report: Vec<Ran> = serde_json::from_str(&succeeds(command).await).unwrap();
            assert_eq!(
                report,
                vec![Ran::on(SurfaceName::Python); case.steps.len()],
                "{file} ({mode})"
            );
        }
    }
}

/// Tenant isolation under concurrency (#63) through the wheel: 24 callers
/// in 12 Tenants at once on 12 Clients, in one event loop, as
/// `gnomon_conformance::isolation` describes, with raw login-role
/// connections watching beside them.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the wheel: run scripts/test-python.sh"]
async fn tenants_stay_apart_under_concurrency_on_the_python_binding() {
    let db = TestDb::migrated().await;
    let mut command = Command::new(python());
    command
        .arg(tests_dir().join("isolation.py"))
        .arg(db.login_url());
    support::isolation::watched(&db, succeeds(command)).await;
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the wheel: run scripts/test-python.sh"]
async fn the_python_tests_pass() {
    let db = TestDb::migrated().await;
    // The callback tests' model function asks the scripted model (#59).
    let endpoint = ScriptedEndpoint::start().unwrap();
    let mut command = Command::new(python());
    command
        .args(["-m", "pytest", "-q", "-p", "no:cacheprovider"])
        .arg(tests_dir())
        .env("GNOMON_TEST_PYTHON_DATABASE_URL", db.login_url())
        .env("GNOMON_TEST_SCRIPTED_MODEL_URL", endpoint.base_url());
    succeeds(command).await;
}

/// A script whose last act is an async call exits 0. The call's result
/// reaches the event loop from a thread of the binding's runtime, which used
/// to be still inside Python when the interpreter finalized, and about one
/// run in twenty (one in five on two cores) died with SIGSEGV. The runs go
/// eight at a time, so they compete for the cores as on a CI runner.
#[tokio::test(flavor = "multi_thread")]
#[ignore = "needs the wheel: run scripts/test-python.sh"]
async fn a_script_exits_cleanly_after_an_async_call() {
    const RUNS: usize = 192;
    const AT_ONCE: usize = 8;
    let db = TestDb::migrated().await;
    let python = python();
    for _ in 0..RUNS / AT_ONCE {
        let mut runs = tokio::task::JoinSet::new();
        for _ in 0..AT_ONCE {
            let mut command = Command::new(&python);
            command.arg(tests_dir().join("exit.py")).arg(db.login_url());
            runs.spawn(succeeds(command));
        }
        while let Some(run) = runs.join_next().await {
            if let Err(failed) = run {
                std::panic::resume_unwind(failed.into_panic());
            }
        }
    }
}
