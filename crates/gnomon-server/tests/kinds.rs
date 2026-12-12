//! `gnomon kinds export` (#58, ADR-0016): the binary reads a deployment's
//! registry and writes one flattened JSON Schema per Kind, to standard
//! output as one object or into a directory as one file each.

#![allow(clippy::unwrap_used)]

#[path = "../../gnomon/tests/support/mod.rs"]
mod support;

use std::path::Path;
use std::process::{Command, Output};

use gnomon::{KindOf, NewKind};
use serde_json::{Value, json};
use support::TestDb;

const BINARY: &str = env!("CARGO_BIN_EXE_gnomon");
const DATABASE_URL: &str = "GNOMON_DATABASE_URL";

/// A configuration that reaches the test database without TLS.
fn config(dir: &Path) -> std::path::PathBuf {
    let file = dir.join("gnomon.toml");
    std::fs::write(&file, "[server]\ndatabase_tls = \"plaintext\"\n").unwrap();
    file
}

fn export(config: &Path, url: Option<&str>, args: &[&str]) -> Output {
    let mut command = Command::new(BINARY);
    command
        .args(["kinds", "export", "--config"])
        .arg(config)
        .args(args)
        .env_remove(DATABASE_URL)
        .env("NO_COLOR", "1");
    if let Some(url) = url {
        command.env(DATABASE_URL, url);
    }
    command.output().unwrap()
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8(bytes.to_vec()).unwrap()
}

/// A database where the default Tenant has a Kind `party` and a Kind
/// `customer` below it, registered by a caller the deployment granted Kind
/// registration.
async fn registered() -> TestDb {
    let db = TestDb::migrated().await;
    db.grant_kind_registration("authenticated").await;
    let tenant = db.default_tenant().await;
    let caller = db.store().await;
    let caller = caller.as_user(support::user(tenant, &["support"]));
    let kind = |name: &str, parent: Option<&str>, properties: Value| NewKind {
        tenant: Some(tenant),
        name: name.to_owned(),
        of: KindOf::Node,
        parent: parent.map(str::to_owned),
        properties,
        search: vec![],
    };
    for new in [
        kind(
            "party",
            None,
            json!({
                "type": "object",
                "properties": { "email": { "type": "string" } },
                "required": ["email"],
            }),
        ),
        kind(
            "customer",
            Some("party"),
            json!({ "type": "object", "properties": { "plan": { "enum": ["free", "paid"] } } }),
        ),
    ] {
        caller.register_kind(&new).await.unwrap();
    }
    db
}

#[tokio::test]
async fn it_prints_one_flattened_schema_for_each_kind() {
    let db = registered().await;
    let dir = tempfile::tempdir().unwrap();
    let out = export(&config(dir.path()), Some(&db.login_url()), &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let schemas: Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    let names: Vec<&String> = schemas.as_object().unwrap().keys().collect();
    assert_eq!(names, ["customer", "party"]);
    let customer = &schemas["customer"];
    assert_eq!(
        customer["$schema"],
        "https://json-schema.org/draft/2020-12/schema"
    );
    assert_eq!(customer["title"], "customer");
    assert_eq!(
        customer["properties"],
        json!({ "email": { "type": "string" }, "plan": { "enum": ["free", "paid"] } })
    );
    assert_eq!(customer["required"], json!(["email"]));
}

#[tokio::test]
async fn it_writes_a_file_for_each_kind_into_a_directory() {
    let db = registered().await;
    let dir = tempfile::tempdir().unwrap();
    let schemas = dir.path().join("schemas");
    let tenant = db.default_tenant().await.to_string();
    let out = export(
        &config(dir.path()),
        Some(&db.login_url()),
        &[
            "--format",
            "json-schema",
            "--tenant",
            &tenant,
            "--out",
            schemas.to_str().unwrap(),
        ],
    );
    assert!(out.status.success(), "{}", text(&out.stderr));
    assert_eq!(text(&out.stdout), "", "the schemas went to the directory");
    let mut files: Vec<String> = std::fs::read_dir(&schemas)
        .unwrap()
        .map(|f| f.unwrap().file_name().into_string().unwrap())
        .collect();
    files.sort();
    assert_eq!(files, ["customer.schema.json", "party.schema.json"]);
    let party: Value =
        serde_json::from_str(&std::fs::read_to_string(schemas.join("party.schema.json")).unwrap())
            .unwrap();
    assert_eq!(party["title"], "party");
    assert_eq!(party["required"], json!(["email"]));
}

#[tokio::test]
async fn a_deployment_with_no_kind_exports_an_empty_object() {
    let db = TestDb::migrated().await;
    let dir = tempfile::tempdir().unwrap();
    let out = export(&config(dir.path()), Some(&db.login_url()), &[]);
    assert!(out.status.success(), "{}", text(&out.stderr));
    let schemas: Value = serde_json::from_str(&text(&out.stdout)).unwrap();
    assert_eq!(schemas, json!({}));
}

#[test]
fn it_needs_a_database_and_an_available_format() {
    let dir = tempfile::tempdir().unwrap();
    let out = export(&config(dir.path()), None, &[]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains(DATABASE_URL),
        "{}",
        text(&out.stderr)
    );
    let out = export(&config(dir.path()), None, &["--format", "typescript"]);
    assert!(!out.status.success());
    assert!(
        text(&out.stderr).contains("json-schema"),
        "{}",
        text(&out.stderr)
    );
}
