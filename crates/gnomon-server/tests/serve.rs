//! The `gnomon serve` command itself (#54): the binary reads a configuration
//! file and `GNOMON_DATABASE_URL`, listens, answers the HTTP API as the
//! verified caller, and stops on SIGTERM.

#[path = "../../gnomon/tests/issuer/mod.rs"]
mod issuer;
#[path = "../../gnomon/tests/support/mod.rs"]
mod support;

use std::process::Stdio;
use std::time::Duration;

use issuer::TestIssuer;
use serde_json::{Value, json};
use support::TestDb;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::process::{Child, Command};

const BINARY: &str = env!("CARGO_BIN_EXE_gnomon");

/// A configuration whose models are never called (every Episode here is
/// added with `wait: false`), whose issuer is `issuer`, and whose server
/// listens on a port the system picks.
fn config(issuer: &TestIssuer) -> String {
    let entry = &issuer.entry;
    format!(
        r#"
[models.main]
adapter = "openai"
base_url = "http://127.0.0.1:1/v1"
model = "unused"

[models.small]
adapter = "openai"
base_url = "http://127.0.0.1:1/v1"
model = "unused"

[[issuers]]
iss = {iss}
jwks_url = {jwks}
audiences = ["authenticated"]
mcp_audience = "https://gnomon.test/mcp"
algorithms = ["ES256"]

[server]
listen = "127.0.0.1:0"
database_tls = "plaintext"
"#,
        iss = entry["iss"],
        jwks = entry["jwks_url"],
    )
}

/// The binary, started with `args` after `serve --config <file>`, and the
/// address it listens on, read from its log.
async fn start(file: &std::path::Path, url: &str, args: &[&str]) -> (Child, String) {
    let mut child = Command::new(BINARY)
        .arg("serve")
        .arg("--config")
        .arg(file)
        .args(args)
        .env("GNOMON_DATABASE_URL", url)
        .env("RUST_LOG", "info")
        .env("NO_COLOR", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let address = tokio::time::timeout(Duration::from_secs(30), async {
        while let Some(line) = lines.next_line().await.unwrap() {
            if let Some((_, rest)) = line.split_once("listening on ") {
                return rest.split_whitespace().next().unwrap().to_owned();
            }
        }
        panic!("the server ended before it listened");
    })
    .await
    .expect("the server listens within 30 s");
    // Keep reading its log, so a full pipe never blocks it.
    tokio::spawn(async move { while let Ok(Some(_)) = lines.next_line().await {} });
    (child, address)
}

async fn post(base: &str, operation: &str, token: &str, body: &Value) -> (u16, Value) {
    let response = reqwest::Client::new()
        .post(format!("{base}/v1/{operation}"))
        .bearer_auth(token)
        .json(body)
        .send()
        .await
        .unwrap();
    let status = response.status().as_u16();
    (status, response.json().await.unwrap())
}

#[tokio::test]
async fn gnomon_serve_answers_the_http_api_as_the_verified_caller() {
    let db = TestDb::migrated().await;
    let issuer = TestIssuer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("gnomon.toml");
    std::fs::write(&file, config(&issuer)).unwrap();
    let (mut child, base) = start(&file, &db.login_url(), &[]).await;

    let tenant = db.default_tenant().await.to_string();
    let token = issuer.token("valid", &tenant, &["support".to_owned()]);
    let (status, added) = post(
        &base,
        "add_episode",
        &token,
        &json!({
            "scope": "support",
            "content": "Jo reported a billing problem.",
            "reference_time": "2026-03-01T09:00:00Z",
            "wait": false
        }),
    )
    .await;
    assert_eq!(status, 200, "{added}");
    let (status, read) = post(
        &base,
        "get_as_of",
        &token,
        &json!({"target": {"type": "episode", "id": added["episode_id"]}}),
    )
    .await;
    assert_eq!(status, 200, "{read}");
    assert_eq!(read["episode"]["content"], "Jo reported a billing problem.");
    assert_eq!(read["episode"]["tenant"], tenant.as_str());

    let expired = issuer.token("expired", &tenant, &["support".to_owned()]);
    let (status, problem) = post(&base, "get_as_of", &expired, &json!({})).await;
    assert_eq!(status, 401);
    assert_eq!(problem["code"], "unauthenticated");

    // SIGTERM stops it cleanly.
    let pid = child.id().unwrap().to_string();
    let killed = std::process::Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .unwrap();
    assert!(killed.success());
    let exit = tokio::time::timeout(Duration::from_secs(30), child.wait())
        .await
        .expect("the server stops within 30 s of SIGTERM")
        .unwrap();
    assert!(exit.success(), "{exit}");
}

#[tokio::test]
async fn the_flags_turn_the_http_api_off() {
    let db = TestDb::migrated().await;
    let issuer = TestIssuer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("gnomon.toml");
    std::fs::write(&file, config(&issuer)).unwrap();
    let (_child, base) = start(
        &file,
        &db.login_url(),
        &["--no-api", "--no-mcp", "--no-worker"],
    )
    .await;
    let token = issuer.token("valid", &support::tenant().to_string(), &[]);
    let (status, problem) = post(&base, "get_as_of", &token, &json!({})).await;
    assert_eq!(status, 404, "{problem}");
}

#[test]
fn the_help_lists_the_component_flags() {
    let out = std::process::Command::new(BINARY)
        .args(["serve", "--help"])
        .output()
        .unwrap();
    let help = String::from_utf8(out.stdout).unwrap();
    for flag in ["--config", "--no-api", "--no-mcp", "--no-worker"] {
        assert!(help.contains(flag), "{flag} is missing from:\n{help}");
    }
}

/// Each release embeds the range of `gnomon.schema_version` it accepts
/// (#69), and the binary prints it beside the release's version.
#[test]
fn the_version_names_the_schema_versions_it_accepts() {
    let out = std::process::Command::new(BINARY)
        .arg("--version")
        .output()
        .unwrap();
    assert!(out.status.success());
    let range = &gnomon::migrations::ACCEPTED_SCHEMA_VERSIONS;
    assert_eq!(
        String::from_utf8(out.stdout).unwrap(),
        format!(
            "gnomon {} (gnomon.schema_version {} to {})\n",
            gnomon::VERSION,
            range.start(),
            range.end()
        )
    );
}

#[test]
fn without_a_database_url_it_refuses_to_start_and_says_why() {
    let out = std::process::Command::new(BINARY)
        .arg("serve")
        .env_remove("GNOMON_DATABASE_URL")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let error = String::from_utf8(out.stderr).unwrap();
    assert!(error.contains("GNOMON_DATABASE_URL"), "{error}");
}

/// The server checks the database at startup (`Store::check`, #62), so a
/// database it cannot reach stops it before it listens, with a reason.
#[tokio::test]
async fn it_refuses_to_start_when_the_database_cannot_be_reached() {
    let issuer = TestIssuer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("gnomon.toml");
    std::fs::write(&file, config(&issuer)).unwrap();
    let out = tokio::time::timeout(
        Duration::from_secs(30),
        Command::new(BINARY)
            .arg("serve")
            .arg("--config")
            .arg(&file)
            .env("GNOMON_DATABASE_URL", "postgres://nobody@127.0.0.1:1/none")
            .env("NO_COLOR", "1")
            .output(),
    )
    .await
    .expect("it stops within 30 s")
    .unwrap();
    assert!(!out.status.success());
    let error = String::from_utf8(out.stderr).unwrap();
    assert!(!error.contains("listening on"), "{error}");
    assert!(error.contains("database"), "{error}");
    assert!(error.contains("could not be opened"), "{error}");
}
