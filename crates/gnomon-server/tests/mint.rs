//! `gnomon token mint-worker` (#64, ADR-0018): the binary reads the worker
//! issuer's entry from the configuration and its private key from
//! `GNOMON_WORKER_SIGNING_KEY`, and prints a worker token that the server's
//! verifier accepts on the queue routes and nowhere else. No database is
//! needed.

#![allow(clippy::unwrap_used)]

#[path = "../../gnomon/tests/issuer/mod.rs"]
mod issuer;

use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use gnomon::TenantId;
use gnomon::auth::{AuthError, Route};
use issuer::{TestIssuer, WORKER_ISS, WorkerKey};
use serde_json::{Value, json};

const BINARY: &str = env!("CARGO_BIN_EXE_gnomon");
const KEY_VARIABLE: &str = "GNOMON_WORKER_SIGNING_KEY";
const TENANT: &str = "6f1d3a52-9c1e-4c0b-8f0e-2d5b7c9a1e44";

fn write_config(dir: &Path, entries: &[Value]) -> PathBuf {
    let file = dir.join("gnomon.toml");
    std::fs::write(&file, issuer::issuers_toml(entries)).unwrap();
    file
}

fn mint(config: &Path, key: Option<&str>, args: &[&str]) -> Output {
    let mut command = Command::new(BINARY);
    command
        .args(["token", "mint-worker", "--config"])
        .arg(config)
        .args(args)
        .env_remove(KEY_VARIABLE);
    if let Some(key) = key {
        command.env(KEY_VARIABLE, key);
    }
    command.output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// The line of the private key's body that a leak would show.
fn body(key: &WorkerKey) -> String {
    key.private_pem.lines().nth(1).unwrap().to_owned()
}

#[tokio::test]
async fn it_prints_a_worker_token_the_queue_routes_accept() {
    let issuer = TestIssuer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(dir.path(), &[issuer.entry.clone(), issuer.worker.entry()]);
    let out = mint(
        &config,
        Some(&issuer.worker.private_pem),
        &["--tenant", TENANT, "--scope", "support"],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    let stdout = text(&out.stdout);
    let token = stdout.trim_end_matches('\n');
    assert_eq!(stdout.lines().count(), 1, "only the token is printed");

    let verified = issuer.verifier.verify(token, Route::Queue).await.unwrap();
    assert_eq!(verified.issuer(), WORKER_ISS);
    assert_eq!(verified.claims()["role"], "gnomon_worker");
    assert_eq!(
        verified.claims()["app_metadata"],
        json!({"tenant_id": TENANT, "scopes": ["support"]})
    );
    let claims = verified.claims();
    let lifetime = claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap();
    assert_eq!(lifetime, 900, "15 minutes unless told otherwise");
    verified
        .check_tenant(Some(TenantId(TENANT.parse().unwrap())))
        .unwrap();
    for route in [Route::Api, Route::Mcp] {
        assert_eq!(
            issuer.verifier.verify(token, route).await.unwrap_err(),
            AuthError::NotForRoute
        );
    }

    let short = mint(
        &config,
        Some(&issuer.worker.private_pem),
        &[
            "--tenant",
            TENANT,
            "--scope",
            "support",
            "--expires-in",
            "60",
        ],
    );
    assert!(short.status.success(), "{}", text(&short.stderr));
    let verified = issuer
        .verifier
        .verify(text(&short.stdout).trim(), Route::Queue)
        .await
        .unwrap();
    let claims = verified.claims();
    assert_eq!(
        claims["exp"].as_u64().unwrap() - claims["iat"].as_u64().unwrap(),
        60
    );
}

#[tokio::test]
async fn it_refuses_without_a_usable_key_or_worker_issuer_and_prints_no_token() {
    let issuer = TestIssuer::start().await;
    let worker = &issuer.worker;
    let dir = tempfile::tempdir().unwrap();
    let both = write_config(dir.path(), &[issuer.entry.clone(), worker.entry()]);
    let other_dir = tempfile::tempdir().unwrap();
    let users_only = write_config(other_dir.path(), std::slice::from_ref(&issuer.entry));
    let p256 = WorkerKey::es256();
    let args = ["--tenant", TENANT, "--scope", "support"];

    let refused: Vec<(&str, Output, &str)> = vec![
        (
            "no key",
            mint(&both, None, &args),
            "GNOMON_WORKER_SIGNING_KEY",
        ),
        (
            "the public key",
            mint(&both, Some(&worker.public_pem), &args),
            "PRIVATE KEY",
        ),
        (
            "a key of another algorithm",
            mint(&both, Some(&p256.private_pem), &args),
            "algorithm",
        ),
        (
            "no worker issuer",
            mint(&users_only, Some(&worker.private_pem), &args),
            "worker = true",
        ),
        (
            "a worker issuer that is not configured",
            mint(
                &both,
                Some(&worker.private_pem),
                &[
                    "--tenant",
                    TENANT,
                    "--scope",
                    "support",
                    "--issuer",
                    "https://other.test",
                ],
            ),
            "no worker issuer with that",
        ),
        (
            "a lifetime over an hour",
            mint(
                &both,
                Some(&worker.private_pem),
                &[
                    "--tenant",
                    TENANT,
                    "--scope",
                    "support",
                    "--expires-in",
                    "7200",
                ],
            ),
            "3600",
        ),
        (
            "a Tenant that is not a UUID",
            mint(
                &both,
                Some(&worker.private_pem),
                &["--tenant", "acme", "--scope", "support"],
            ),
            "--tenant",
        ),
    ];
    for (what, out, says) in refused {
        assert!(!out.status.success(), "{what}");
        assert!(out.stdout.is_empty(), "{what}: a token was printed");
        let stderr = text(&out.stderr);
        assert!(stderr.contains(says), "{what}: {stderr}");
        for key in [body(worker), body(&p256)] {
            assert!(!stderr.contains(&key), "{what}: the key is in {stderr}");
        }
    }
}

#[tokio::test]
async fn with_two_worker_issuers_it_needs_the_one_to_use() {
    let issuer = TestIssuer::start().await;
    let first = &issuer.worker;
    let mut second = WorkerKey::eddsa().entry();
    second["iss"] = json!("https://gnomon.test/worker-2");
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(dir.path(), &[first.entry(), second]);
    let args = ["--tenant", TENANT, "--scope", "support"];
    let out = mint(&config, Some(&first.private_pem), &args);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("--issuer"),
        "{}",
        text(&out.stderr)
    );

    let out = mint(
        &config,
        Some(&first.private_pem),
        &[
            "--tenant", TENANT, "--scope", "support", "--issuer", WORKER_ISS,
        ],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    issuer
        .verifier
        .verify(text(&out.stdout).trim(), Route::Queue)
        .await
        .unwrap();
}

/// During a key rotation the issuer lists two keys, so the command is told
/// the `kid` of the key it signs with, and refuses a signing key that is
/// not the one listed under that `kid`.
#[tokio::test]
async fn during_a_rotation_it_signs_under_the_kid_it_is_given() {
    let issuer = TestIssuer::start().await;
    let old = &issuer.worker;
    let new = WorkerKey::eddsa().with_kid("worker-2");
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(dir.path(), &[WorkerKey::entry_for(&[old, &new])]);
    let args = ["--tenant", TENANT, "--scope", "support"];

    let out = mint(&config, Some(&new.private_pem), &args);
    assert!(!out.status.success());
    assert!(text(&out.stderr).contains("kid"), "{}", text(&out.stderr));

    let with_kid = |kid: &'static str| [args.as_slice(), &["--kid", kid]].concat();
    let out = mint(&config, Some(&old.private_pem), &with_kid("worker-2"));
    assert!(!out.status.success(), "the old key under the new kid");
    assert!(out.stdout.is_empty());
    assert!(
        text(&out.stderr).contains("private half"),
        "{}",
        text(&out.stderr)
    );

    let out = mint(&config, Some(&new.private_pem), &with_kid("worker-2"));
    assert!(out.status.success(), "{}", text(&out.stderr));
    let token = text(&out.stdout);
    let header = jsonwebtoken::decode_header(token.trim()).unwrap();
    assert_eq!(header.kid.as_deref(), Some("worker-2"));
}

#[test]
fn the_help_lists_its_flags() {
    let out = Command::new(BINARY)
        .args(["token", "mint-worker", "--help"])
        .output()
        .unwrap();
    let help = text(&out.stdout);
    for flag in [
        "--config",
        "--tenant",
        "--scope",
        "--issuer",
        "--kid",
        "--expires-in",
        "GNOMON_WORKER_SIGNING_KEY",
    ] {
        assert!(help.contains(flag), "{flag} is missing from:\n{help}");
    }
}
