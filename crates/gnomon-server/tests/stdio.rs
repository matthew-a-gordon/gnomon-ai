//! `gnomon mcp` (#66, ADR-0019): the binary serves the MCP tools over
//! standard input and output, as the caller whose JWT is in
//! `GNOMON_MCP_TOKEN`, and refuses to start with any token MCP over HTTP
//! refuses, a worker token among them. A real MCP client, rmcp's, drives it
//! through the child's pipes.

#![allow(clippy::unwrap_used)]

#[path = "../../gnomon/tests/issuer/mod.rs"]
mod issuer;
#[path = "../../gnomon/tests/support/mod.rs"]
mod support;

use std::path::{Path, PathBuf};
use std::process::Stdio;

use issuer::TestIssuer;
use rmcp::model::{CallToolRequestParams, CallToolResult, ProtocolVersion};
use rmcp::service::{RoleClient, RunningService};
use rmcp::{ClientLifecycleMode, ClientServiceExt};
use serde_json::{Value, json};
use support::TestDb;
use tokio::process::{Child, Command};

const BINARY: &str = env!("CARGO_BIN_EXE_gnomon");
const TOKEN_VARIABLE: &str = "GNOMON_MCP_TOKEN";
const NO_DATABASE: &str = "postgres://nobody@127.0.0.1:1/none";

/// A configuration that trusts `issuer` and its worker issuer, whose models
/// are never called, with `more` appended.
fn write_config(dir: &Path, issuer: &TestIssuer, more: &str) -> PathBuf {
    let tables = issuer::issuers_toml(&[issuer.entry.clone(), issuer.worker.entry()]);
    let file = dir.join("gnomon.toml");
    let models = r#"
[models.main]
adapter = "openai"
base_url = "http://127.0.0.1:1/v1"
model = "unused"

[models.small]
adapter = "openai"
base_url = "http://127.0.0.1:1/v1"
model = "unused"
"#;
    std::fs::write(&file, format!("{models}\n{tables}{more}")).unwrap();
    file
}

/// `gnomon mcp --config <file>` with `token` in the environment, or none.
fn spawn(config: &Path, database: &str, token: Option<&str>) -> Child {
    let mut command = Command::new(BINARY);
    command
        .arg("mcp")
        .arg("--config")
        .arg(config)
        .env("GNOMON_DATABASE_URL", database)
        .env_remove(TOKEN_VARIABLE)
        .env("NO_COLOR", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    if let Some(token) = token {
        command.env(TOKEN_VARIABLE, token);
    }
    command.spawn().unwrap()
}

type Client = RunningService<RoleClient, ()>;

/// An MCP client of the 2026-07-28 revision on the child's pipes.
async fn connect(child: &mut Child) -> Client {
    let transport = (child.stdout.take().unwrap(), child.stdin.take().unwrap());
    ().serve_with_lifecycle(
        transport,
        ClientLifecycleMode::Discover {
            preferred_versions: vec![ProtocolVersion::V_2026_07_28],
        },
    )
    .await
    .unwrap()
}

async fn names(config: &Path, token: &str) -> Vec<String> {
    let mut child = spawn(config, NO_DATABASE, Some(token));
    let client = connect(&mut child).await;
    let tools = client.list_all_tools().await.unwrap();
    tools.iter().map(|t| t.name.to_string()).collect()
}

async fn call(client: &Client, tool: &'static str, arguments: Value) -> CallToolResult {
    let Value::Object(arguments) = arguments else {
        panic!("arguments are an object");
    };
    client
        .call_tool(CallToolRequestParams::new(tool).with_arguments(arguments))
        .await
        .unwrap()
}

/// A real client reads the tool list over stdio with the Erasure switch off
/// and on (#49, stories 73 and 80).
#[tokio::test]
async fn gnomon_mcp_lists_the_tools_with_the_switch_off_and_on() {
    let issuer = TestIssuer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let tenant = support::tenant().to_string();
    let token = issuer.mcp_token("valid", &tenant, &["support".to_owned()]);
    let tools = [
        "context",
        "search",
        "get_as_of",
        "traverse",
        "citations",
        "add_episode",
        "retract_episode",
    ];

    let off = write_config(dir.path(), &issuer, "");
    assert_eq!(names(&off, &token).await, tools);

    let on = write_config(dir.path(), &issuer, "[mcp]\nerasure = true\n");
    let mut with_erasure = tools.to_vec();
    with_erasure.push("erase_episode");
    assert_eq!(names(&on, &token).await, with_erasure);
}

/// The tools run as the caller in the token, under row-level security, and
/// `server.worker.elsewhere` makes `add_episode` return at once, as on an
/// API-only replica, since `gnomon mcp` runs no worker of its own.
#[tokio::test]
async fn gnomon_mcp_runs_the_tools_as_the_caller_in_the_token() {
    let db = TestDb::migrated().await;
    let issuer = TestIssuer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(
        dir.path(),
        &issuer,
        "[server]\ndatabase_tls = \"plaintext\"\n\n[server.worker]\nelsewhere = true\n",
    );
    let tenant = db.default_tenant().await.to_string();
    let token = issuer.mcp_token("valid", &tenant, &["support".to_owned()]);
    let mut child = spawn(&config, &db.login_url(), Some(&token));
    let client = connect(&mut child).await;

    let added = call(
        &client,
        "add_episode",
        json!({
            "scope": "support",
            "content": "[Jo] reported a problem to [Sam].",
            "reference_time": "2026-03-01T09:00:00Z"
        }),
    )
    .await;
    let added = added.structured_content.expect("a result");
    assert_eq!(added["complete"], false, "{added}");
    let read = call(
        &client,
        "get_as_of",
        json!({"target": {"type": "episode", "id": added["episode_id"]}}),
    )
    .await;
    let episode = &read.structured_content.unwrap()["episode"];
    assert_eq!(episode["tenant"], tenant.as_str());
    assert_eq!(episode["scope"], "support");

    // A Scope the token does not carry is not readable.
    let hidden = call(
        &client,
        "add_episode",
        json!({
            "scope": "hr",
            "content": "Payroll.",
            "reference_time": "2026-03-01T09:00:00Z"
        }),
    )
    .await;
    assert_eq!(hidden.is_error, Some(true), "{hidden:?}");
    assert_eq!(hidden.structured_content.unwrap()["code"], "forbidden");
}

/// `gnomon mcp` verifies its token as MCP over HTTP does, before it reads a
/// message: a worker token, a token for the HTTP API and an expired one are
/// refused, and so is a start with no token. The message names the variable
/// and the reason, because its reader is the operator (ADR-0030), and not
/// the token.
#[tokio::test]
async fn gnomon_mcp_refuses_a_worker_token() {
    let issuer = TestIssuer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let config = write_config(dir.path(), &issuer, "");
    let tenant = support::tenant().to_string();
    let scopes = ["support".to_owned()];
    let refused = [
        (
            "a worker token",
            issuer.worker_token("worker", &tenant, "support"),
            "the token is not accepted on this route",
        ),
        (
            "an API token",
            issuer.token("valid", &tenant, &scopes),
            "the token's audience is not accepted",
        ),
        (
            "an expired token",
            issuer.mcp_token("expired", &tenant, &scopes),
            "the token has expired",
        ),
    ];
    for (what, token, reason) in refused {
        let out = spawn(&config, NO_DATABASE, Some(&token))
            .wait_with_output()
            .await
            .unwrap();
        assert!(!out.status.success(), "{what}");
        let stderr = String::from_utf8(out.stderr).unwrap();
        assert!(
            stderr.contains("the token in GNOMON_MCP_TOKEN is refused"),
            "{what}: {stderr}"
        );
        assert!(stderr.contains(reason), "{what}: {stderr}");
        assert!(!stderr.contains(&token), "{what}: {stderr}");
        assert!(out.stdout.is_empty(), "{what}");
    }
    let out = spawn(&config, NO_DATABASE, None)
        .wait_with_output()
        .await
        .unwrap();
    assert!(!out.status.success());
    let stderr = String::from_utf8(out.stderr).unwrap();
    assert!(stderr.contains("set GNOMON_MCP_TOKEN"), "{stderr}");
}
