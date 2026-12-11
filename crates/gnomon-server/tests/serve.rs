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

/// Without `--no-worker`, `gnomon serve` runs the queue worker: it claims the
/// stage of an Episode added with `wait: false`. (`--no-worker` is
/// `the_flags_turn_the_http_api_off`.) The model it calls is not
/// there, so the stage fails and counts the attempt.
#[tokio::test]
async fn gnomon_serve_runs_the_worker_by_default() {
    let db = TestDb::migrated().await;
    let issuer = TestIssuer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("gnomon.toml");
    let config = format!(
        "{}\n[server.worker]\nscopes = [\"support\"]\n",
        config(&issuer)
    );
    std::fs::write(&file, config).unwrap();
    let (_child, base) = start(&file, &db.login_url(), &[]).await;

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
    let episode = added["episode_id"].as_str().unwrap().to_owned();
    let operator = db.operator().await;
    let deadline = std::time::Instant::now() + Duration::from_secs(30);
    loop {
        let attempts: i32 = operator
            .query_one(
                "select coalesce(max(attempts), 0) from gnomon.stage_record \
                 where episode_id = $1::text::uuid",
                &[&episode],
            )
            .await
            .unwrap()
            .get(0);
        if attempts > 0 {
            break;
        }
        assert!(
            std::time::Instant::now() < deadline,
            "no worker claimed the stage within 30 s"
        );
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// A string that only a panic's message holds, because it names a Postgres
/// type that the tests below create. `Row::get` panics with the name of the
/// type it cannot convert, so the marker reaches the message of the panic and
/// no other text of the process.
const MARKER: &str = "zq_marker_7f3a";

/// The log of `gnomon serve` and how it ended, read to its end.
struct Ended {
    exit: std::process::ExitStatus,
    log: Vec<String>,
}

impl Ended {
    fn text(&self) -> String {
        self.log.join("\n")
    }

    /// The marker is nowhere in the log, and no line is the default panic
    /// hook's, which prints the message and the thread.
    fn assert_no_panic_text(&self) {
        let log = self.text();
        assert!(
            !log.contains(MARKER),
            "the panic's message reached the log:\n{log}"
        );
        assert!(
            !log.contains("thread '"),
            "the default panic hook printed to standard error:\n{log}"
        );
    }

    /// An `ERROR` line holds `message` and every one of `fields`.
    fn assert_error(&self, message: &str, fields: &[&str]) {
        assert!(
            self.log.iter().any(|line| line.contains("ERROR")
                && line.contains(message)
                && fields.iter().all(|field| line.contains(field))),
            "no error line has {message:?} with {fields:?}:\n{}",
            self.text()
        );
    }
}

/// A configuration file for `issuer`, with `extra` after it.
fn write_config(dir: &tempfile::TempDir, issuer: &TestIssuer, extra: &str) -> std::path::PathBuf {
    let file = dir.path().join("gnomon.toml");
    std::fs::write(&file, format!("{}\n{extra}", config(issuer))).unwrap();
    file
}

/// Spawns `gnomon serve` with `args` and the info log on standard error.
fn spawn_serve(file: &std::path::Path, url: &str, args: &[&str]) -> Child {
    Command::new(BINARY)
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
        .unwrap()
}

/// Reads the log of `child` to its end, which comes when the process exits.
async fn read_to_the_end(mut child: Child, within: Duration) -> Ended {
    let mut reader = BufReader::new(child.stderr.take().unwrap()).lines();
    let mut log = Vec::new();
    tokio::time::timeout(within, async {
        while let Some(line) = reader.next_line().await.unwrap() {
            log.push(line);
        }
    })
    .await
    .expect("the server did not stop in time");
    let exit = child.wait().await.unwrap();
    Ended { exit, log }
}

/// Replaces the function `name` of the gnomon schema, which takes
/// `parameters`, with one that returns `columns` and the row `row`. One of
/// the columns has the type named by [`MARKER`], which the Store's `Row::get`
/// cannot convert, so it panics with the type's name.
async fn replace_with_a_panicking_function(
    db: &TestDb,
    name: &str,
    parameters: &str,
    columns: &str,
    row: &str,
) {
    let types: Vec<&str> = parameters
        .split(',')
        .map(|p| p.split_whitespace().last().unwrap())
        .collect();
    db.admin()
        .await
        .batch_execute(&format!(
            "create type gnomon.{MARKER} as enum ('a');
             alter function gnomon.{name}({types}) rename to {name}_real;
             create function gnomon.{name}({parameters})
               returns table ({columns}) language sql as $$ select {row} $$;",
            types = types.join(", "),
        ))
        .await
        .unwrap();
}

/// A worker loop that panics stops `gnomon serve` with a non-zero exit code,
/// and the log names the loop's Scope and holds none of the panic's text
/// (#288, ADR-0030).
///
/// The binary's models are real adapters, which do not panic, so the panic
/// comes from the database: the stage claim answers with a column of a type
/// the worker does not expect, which the driver's `get` refuses by panicking.
/// The panic's message names that type, and the log must not.
#[tokio::test]
async fn gnomon_serve_exits_non_zero_after_a_worker_panic() {
    let db = TestDb::migrated().await;
    replace_with_a_panicking_function(
        &db,
        "claim_stage",
        "p_tenant_id uuid, p_episode_id uuid, p_lease interval",
        &format!(
            "tenant_id uuid, scope text, episode_id gnomon.{MARKER}, stage text,
             status text, attempts integer, last_error_code text,
             last_error_status integer, retry_at timestamptz,
             lease_until timestamptz, created_at timestamptz,
             updated_at timestamptz"
        ),
        &format!(
            "gen_random_uuid(), 'support', 'a'::gnomon.{MARKER}, 'extract', 'pending', 0,
             null::text, null::integer, null::timestamptz, null::timestamptz,
             now(), now()"
        ),
    )
    .await;
    let issuer = TestIssuer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let file = write_config(&dir, &issuer, "[server.worker]\nscopes = [\"support\"]\n");
    let child = spawn_serve(&file, &db.login_url(), &[]);

    let ended = read_to_the_end(child, Duration::from_secs(60)).await;

    assert!(!ended.exit.success(), "{}\n{}", ended.exit, ended.text());
    ended.assert_error("a worker loop panicked", &["scope=support"]);
    ended.assert_error("a thread panicked", &["file=", "line="]);
    assert!(
        ended.log.iter().any(|l| l.contains("shutting down")),
        "the server did not drain:\n{}",
        ended.text()
    );
    ended.assert_no_panic_text();
}

/// A panic in a handler is a 500 with the fixed detail, and the log names the
/// panic's file and line and holds none of its text (ADR-0030, SECURITY.md).
///
/// The read of an Episode answers with a column of a type `Row::get` cannot
/// convert, so the handler panics with a message that names the type.
#[tokio::test]
async fn a_handler_panic_leaves_none_of_its_text_in_the_log() {
    let db = TestDb::migrated().await;
    let issuer = TestIssuer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let file = write_config(&dir, &issuer, "");
    let mut child = spawn_serve(&file, &db.login_url(), &["--no-worker"]);
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let mut log = Vec::new();
    let base = loop {
        let line = tokio::time::timeout(Duration::from_secs(30), lines.next_line())
            .await
            .expect("the server listens within 30 s")
            .unwrap()
            .expect("the server ended before it listened");
        let address = line
            .split_once("listening on ")
            .map(|(_, rest)| rest.split_whitespace().next().unwrap().to_owned());
        log.push(line);
        if let Some(address) = address {
            break address;
        }
    };
    let reader = tokio::spawn(async move {
        while let Ok(Some(line)) = lines.next_line().await {
            log.push(line);
        }
        log
    });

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

    replace_with_a_panicking_function(
        &db,
        "read_episode",
        "p_tenant_id uuid, p_episode_id uuid",
        &format!(
            "tenant_id uuid, scope text, id uuid, content gnomon.{MARKER},
             reference_time timestamptz, authority integer, recorded_at timestamptz,
             recorded_by text, retracted_at timestamptz, retracted_by text"
        ),
        &format!(
            "gen_random_uuid(), 'support', gen_random_uuid(), 'a'::gnomon.{MARKER},
             now(), 0, now(), 'x', null::timestamptz, null::text"
        ),
    )
    .await;
    let (status, problem) = post(
        &base,
        "get_as_of",
        &token,
        &json!({"target": {"type": "episode", "id": added["episode_id"]}}),
    )
    .await;
    assert_eq!(status, 500, "{problem}");
    assert_eq!(problem["code"], "database");
    assert!(!problem.to_string().contains(MARKER), "{problem}");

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
    let ended = Ended {
        exit,
        log: reader.await.unwrap(),
    };
    assert!(ended.exit.success(), "{}\n{}", ended.exit, ended.text());
    ended.assert_error("a handler panicked", &[]);
    ended.assert_error("a thread panicked", &["file=", "line="]);
    ended.assert_no_panic_text();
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

#[tokio::test]
async fn it_refuses_to_start_against_a_schema_version_it_does_not_accept() {
    let db = TestDb::migrated().await;
    let next = gnomon::migrations::SCHEMA_VERSION + 1;
    db.operator()
        .await
        .batch_execute(&format!(
            "insert into gnomon.schema_version (version, name) values ({next}, 'later')"
        ))
        .await
        .unwrap();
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
            .env("GNOMON_DATABASE_URL", db.login_url())
            .env("NO_COLOR", "1")
            .output(),
    )
    .await
    .expect("it exits within 30 s")
    .unwrap();
    assert!(!out.status.success());
    let error = String::from_utf8(out.stderr).unwrap();
    assert!(error.contains("schema"), "{error}");
    assert!(!error.contains("listening on"), "{error}");
}

/// The log holds no key, no token and no Episode text, even with every
/// target at `trace` (#49, story 49). Each refused token is logged once at
/// `info` with its reason, route and operation, and with no claim of the
/// token (#289, ADR-0030).
#[tokio::test]
async fn the_log_holds_no_key_token_or_episode_text_at_trace() {
    let db = TestDb::migrated().await;
    let issuer = TestIssuer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("gnomon.toml");
    let with_key = config(&issuer).replace(
        "model = \"unused\"\n",
        "model = \"unused\"\napi_key_env = \"GNOMON_TEST_MODEL_KEY\"\n",
    );
    std::fs::write(&file, with_key).unwrap();
    let key = "sk-test-key-that-must-not-be-logged";
    let mut child = Command::new(BINARY)
        .arg("serve")
        .arg("--config")
        .arg(&file)
        .env("GNOMON_DATABASE_URL", db.login_url())
        .env("GNOMON_TEST_MODEL_KEY", key)
        .env("RUST_LOG", "trace")
        .env("NO_COLOR", "1")
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .unwrap();
    let mut lines = BufReader::new(child.stderr.take().unwrap()).lines();
    let mut log = Vec::new();
    let base = loop {
        let line = tokio::time::timeout(Duration::from_secs(30), lines.next_line())
            .await
            .expect("the server listens within 30 s")
            .unwrap()
            .expect("the server ended before it listened");
        let address = line
            .split_once("listening on ")
            .map(|(_, rest)| rest.split_whitespace().next().unwrap().to_owned());
        log.push(line);
        if let Some(address) = address {
            break address;
        }
    };
    let reader = tokio::spawn(async move {
        while let Ok(Some(line)) = lines.next_line().await {
            log.push(line);
        }
        log
    });

    let tenant = db.default_tenant().await.to_string();
    let token = issuer.token("valid", &tenant, &["support".to_owned()]);
    let text = "Episode text that must not be logged";
    let (status, added) = post(
        &base,
        "add_episode",
        &token,
        &json!({
            "scope": "support",
            "content": text,
            "reference_time": "2026-03-01T09:00:00Z",
            "wait": false
        }),
    )
    .await;
    assert_eq!(status, 200, "{added}");
    let (status, _) = post(
        &base,
        "get_as_of",
        &token,
        &json!({"target": {"type": "episode", "id": added["episode_id"]}}),
    )
    .await;
    assert_eq!(status, 200);

    // A tool call over MCP, whose library logs each request at `debug`.
    let mcp_token = issuer.mcp_token("valid", &tenant, &["support".to_owned()]);
    let query = "Query text that must not be logged";
    {
        use rmcp::model::{CallToolRequestParams, ProtocolVersion};
        use rmcp::transport::StreamableHttpClientTransport;
        use rmcp::transport::streamable_http_client::StreamableHttpClientTransportConfig;
        use rmcp::{ClientLifecycleMode, ClientServiceExt};
        let transport = StreamableHttpClientTransportConfig::with_uri(format!("{base}/mcp"))
            .auth_header(mcp_token.clone());
        let client = ()
            .serve_with_lifecycle(
                StreamableHttpClientTransport::from_config(transport),
                ClientLifecycleMode::Discover {
                    preferred_versions: vec![ProtocolVersion::V_2026_07_28],
                },
            )
            .await
            .unwrap();
        let arguments = json!({"query": query});
        let Value::Object(arguments) = arguments else {
            unreachable!()
        };
        client
            .call_tool(CallToolRequestParams::new("context").with_arguments(arguments))
            .await
            .unwrap();
    }

    // Four refusals: three on the HTTP API and one at MCP's guard.
    let scopes = ["support".to_owned()];
    let expired = issuer.token("expired", &tenant, &scopes);
    let (status, problem) = post(&base, "get_as_of", &expired, &json!({})).await;
    assert_eq!(status, 401);
    assert_eq!(problem["code"], "unauthenticated");
    let elsewhere = issuer.token("unknown_issuer", &tenant, &scopes);
    let (status, problem) = post(&base, "search", &elsewhere, &json!({"query": query})).await;
    assert_eq!(status, 401);
    assert_eq!(problem["code"], "unauthenticated");
    let missing = reqwest::Client::new()
        .post(format!("{base}/v1/retract_episode"))
        .json(&json!({}))
        .send()
        .await
        .unwrap();
    assert_eq!(missing.status(), 401);
    let problem: Value = missing.json().await.unwrap();
    assert_eq!(problem["code"], "unauthenticated");
    let mcp_expired = issuer.mcp_token("expired", &tenant, &scopes);
    let refused = reqwest::Client::new()
        .post(format!("{base}/mcp"))
        .bearer_auth(&mcp_expired)
        .body("{}")
        .send()
        .await
        .unwrap();
    assert_eq!(refused.status(), 401);
    let problem: Value = refused.json().await.unwrap();
    assert_eq!(problem["code"], "unauthenticated");

    let pid = child.id().unwrap().to_string();
    std::process::Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(30), child.wait())
        .await
        .unwrap()
        .unwrap();
    let log = reader.await.unwrap().join("\n");
    assert!(log.contains("listening on"), "{log}");
    let signature = token.rsplit('.').next().unwrap();
    let secrets = [
        key,
        text,
        query,
        &token,
        signature,
        &mcp_token,
        &expired,
        &elsewhere,
        &mcp_expired,
    ];
    for secret in secrets {
        assert!(!log.contains(secret), "the log holds {secret:?}:\n{log}");
    }

    let refusals: Vec<&str> = log
        .lines()
        .filter(|line| line.contains("a call was refused"))
        .collect();
    let expected = [
        r#"reason=Expired route=Api operation="get_as_of""#,
        r#"reason=UnknownIssuer route=Api operation="search""#,
        r#"reason=NoBearerToken route=Api operation="retract_episode""#,
        "reason=Expired route=Mcp",
    ];
    assert_eq!(refusals.len(), expected.len(), "{refusals:#?}");
    for (line, fields) in refusals.iter().zip(expected) {
        assert!(line.contains(" INFO "), "{line}");
        assert!(line.ends_with(fields), "{line}");
    }
    // No claim of a refused token: its subject, or its issuer, whether
    // configured or not.
    let subject = issuer::claims(&issuer.iss, "", &tenant, &[])["sub"]
        .as_str()
        .unwrap()
        .to_owned();
    for line in &refusals {
        for claim in [subject.as_str(), &issuer.iss, "elsewhere.test"] {
            assert!(!line.contains(claim), "{line}");
        }
    }
}

#[cfg(not(feature = "otlp"))]
#[test]
fn without_the_otlp_feature_it_refuses_an_export_setting() {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("gnomon.toml");
    std::fs::write(
        &file,
        "[server.otlp]\nendpoint = \"http://127.0.0.1:4318\"\n",
    )
    .unwrap();
    let out = std::process::Command::new(BINARY)
        .args(["serve", "--config"])
        .arg(&file)
        .env("GNOMON_DATABASE_URL", "postgres://nobody@127.0.0.1:1/none")
        .output()
        .unwrap();
    assert!(!out.status.success());
    let error = String::from_utf8(out.stderr).unwrap();
    assert!(error.contains("otlp feature"), "{error}");
}

/// With the feature and `server.otlp`, the spans of a request reach the
/// collector by the time the server has stopped.
#[cfg(feature = "otlp")]
#[tokio::test]
async fn with_the_otlp_feature_it_exports_the_spans_of_a_request() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let collector = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let endpoint = format!("http://{}", collector.local_addr().unwrap());
    let received = tokio::spawn(async move {
        let (mut stream, _) = collector.accept().await.unwrap();
        let mut request = Vec::new();
        let mut buffer = [0u8; 4096];
        // The head is enough to see where it posted.
        while !request.windows(4).any(|w| w == b"\r\n\r\n") {
            let n = stream.read(&mut buffer).await.unwrap();
            assert!(n > 0, "the exporter closed the connection");
            request.extend_from_slice(&buffer[..n]);
        }
        let _ = stream
            .write_all(b"HTTP/1.1 200 OK\r\ncontent-length: 0\r\n\r\n")
            .await;
        String::from_utf8_lossy(&request).into_owned()
    });

    let issuer = TestIssuer::start().await;
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("gnomon.toml");
    let with_otlp = format!(
        "{}\n[server.otlp]\nendpoint = \"{endpoint}\"\n",
        config(&issuer)
    );
    std::fs::write(&file, with_otlp).unwrap();
    let db = TestDb::migrated().await;
    let (mut child, base) = start(&file, &db.login_url(), &[]).await;
    let token = issuer.token("expired", &support::tenant().to_string(), &[]);
    let (status, _) = post(&base, "get_as_of", &token, &json!({})).await;
    assert_eq!(status, 401);

    let pid = child.id().unwrap().to_string();
    std::process::Command::new("kill")
        .args(["-TERM", &pid])
        .status()
        .unwrap();
    tokio::time::timeout(Duration::from_secs(30), child.wait())
        .await
        .unwrap()
        .unwrap();
    let head = tokio::time::timeout(Duration::from_secs(10), received)
        .await
        .expect("the collector got the spans")
        .unwrap();
    assert!(head.starts_with("POST /v1/traces "), "{head}");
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
