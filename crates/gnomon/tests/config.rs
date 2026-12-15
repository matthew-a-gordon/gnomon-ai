//! Seam 1 for the deployment configuration (#27): a TOML file or a dict, with
//! `GNOMON_` environment variables laid over it. Nothing here needs a
//! database or a network. Each test passes its own variables, except the one
//! that reads a process's, which starts a process to set them in.

#![allow(clippy::unwrap_used)]

use std::collections::BTreeMap;
use std::process::Command;

use gnomon::config::{ChatAdapter, Config};
use gnomon::model::{Call, ModelRole, Models};
use serde_json::{Value, json};

const TOML: &str = r#"
    [models.main]
    adapter = "anthropic"
    base_url = "https://api.anthropic.com"
    model = "claude-opus-5-5"
    api_key_env = "MAIN_KEY"

    [models.small]
    adapter = "openai"
    base_url = "http://localhost:8000/v1/"
    model = "local"

    [models.calls]
    sentence = "main"
"#;

/// [`TOML`] as a binding passes it.
fn dict() -> Value {
    json!({
        "models": {
            "main": {
                "adapter": "anthropic",
                "base_url": "https://api.anthropic.com",
                "model": "claude-opus-5-5",
                "api_key_env": "MAIN_KEY"
            },
            "small": {
                "adapter": "openai",
                "base_url": "http://localhost:8000/v1/",
                "model": "local"
            },
            "calls": {"sentence": "main"}
        }
    })
}

fn env<const N: usize>(variables: [(&str, &str); N]) -> Vec<(String, String)> {
    variables
        .map(|(name, value)| (name.to_owned(), value.to_owned()))
        .to_vec()
}

fn error_of(dict: Value, variables: Vec<(String, String)>) -> String {
    let error = Config::from_value(dict, variables).unwrap_err();
    format!("{error}\n{error:?}")
}

#[test]
fn a_toml_file_and_a_dict_give_the_same_configuration() {
    let config = Config::from_toml(TOML, []).unwrap();

    assert_eq!(config, Config::from_value(dict(), []).unwrap());
    let main = config.models.main.unwrap();
    assert_eq!(main.adapter, ChatAdapter::Anthropic);
    assert_eq!(main.base_url.as_str(), "https://api.anthropic.com");
    assert_eq!(main.model, "claude-opus-5-5");
    assert_eq!(main.api_key_env.unwrap().as_str(), "MAIN_KEY");
    let small = config.models.small.unwrap();
    assert_eq!(small.adapter, ChatAdapter::Openai);
    assert_eq!(small.api_key_env, None);
    let calls = BTreeMap::from([(Call::Sentence, ModelRole::Main)]);
    assert_eq!(config.models.calls, calls);

    // A deployment that calls no model configures none.
    assert_eq!(Config::from_toml("", []).unwrap(), Config::default());
    let missing = Config::from_file("/no/such/gnomon.toml").unwrap_err();
    assert!(missing.to_string().contains("/no/such/gnomon.toml"));
}

/// Run by the next test in a process of its own, with the environment it
/// reads. On its own it does nothing.
#[test]
fn child_reads_a_file() {
    if let Some(file) = std::env::var_os("CHILD_CONFIG") {
        let config = Config::from_file(file).unwrap();
        println!("model: {}", config.models.main.unwrap().model);
    }
}

#[test]
fn a_file_is_read_with_the_processs_environment_over_it() {
    let file = tempfile::NamedTempFile::new().unwrap();
    std::fs::write(file.path(), TOML).unwrap();
    let model_with = |variables: &[(&str, &str)]| {
        let mut child = Command::new(std::env::current_exe().unwrap());
        for (name, _) in std::env::vars_os() {
            if name.to_string_lossy().starts_with("GNOMON_") {
                child.env_remove(name);
            }
        }
        let output = child
            .args(["--exact", "child_reads_a_file", "--nocapture"])
            .env("CHILD_CONFIG", file.path())
            .envs(variables.iter().copied())
            .output()
            .unwrap();
        let text = String::from_utf8_lossy(&output.stdout).into_owned();
        assert!(output.status.success(), "{text}");
        let (_, model) = text.split_once("model: ").expect("the child read it");
        model.lines().next().unwrap().to_owned()
    };

    assert_eq!(model_with(&[]), "claude-opus-5-5");
    assert_eq!(
        model_with(&[
            ("GNOMON_MODELS__MAIN__MODEL", "other"),
            ("GNOMON_TEST_IMAGE", "supabase"),
        ]),
        "other"
    );
}

#[test]
fn an_unknown_key_fails_at_every_level_and_the_error_says_where() {
    for (pointer, key, at) in [
        ("", "modles", "modles"),
        ("/models", "medium", "models.medium"),
        ("/models/main", "api_key", "models.main.api_key"),
        ("/models/calls", "sentences", "models.calls"),
    ] {
        let mut dict = dict();
        let table = dict.pointer_mut(pointer).unwrap();
        table[key] = json!("main");

        let error = error_of(dict, env([]));

        assert!(error.contains(at), "{at} is not in: {error}");
    }
    let toml = format!("{TOML}\n[models.medium]\n");
    let error = Config::from_toml(&toml, []).unwrap_err().to_string();
    assert!(error.contains("medium"), "{error}");
}

#[test]
fn a_gnomon_variable_replaces_the_value_at_its_path() {
    let config = Config::from_toml(
        TOML,
        env([
            ("GNOMON_MODELS__MAIN__MODEL", "claude-fable-5-2"),
            ("GNOMON_MODELS__MAIN__BASE_URL", "https://proxy.example/a"),
            ("GNOMON_MODELS__CALLS__EDGE_EXTRACTION", "small"),
            // JSON is read as JSON, and the quotes keep this a string.
            ("GNOMON_MODELS__SMALL__MODEL", "\"70\""),
        ]),
    )
    .unwrap();

    let main = config.models.main.unwrap();
    assert_eq!(main.model, "claude-fable-5-2");
    assert_eq!(main.base_url.as_str(), "https://proxy.example/a");
    assert_eq!(main.adapter, ChatAdapter::Anthropic);
    assert_eq!(config.models.small.unwrap().model, "70");
    let calls = BTreeMap::from([
        (Call::EdgeExtraction, ModelRole::Small),
        (Call::Sentence, ModelRole::Main),
    ]);
    assert_eq!(config.models.calls, calls);

    // A variable can set a whole table, and a longer name a key inside it,
    // in whatever order the environment lists them.
    let small = r#"{"adapter": "openai", "base_url": "http://localhost", "model": "a"}"#;
    let config = Config::from_value(
        json!({}),
        env([
            ("GNOMON_MODELS__SMALL__MODEL", "b"),
            ("GNOMON_MODELS__SMALL", small),
        ]),
    )
    .unwrap();
    assert_eq!(config.models.small.unwrap().model, "b");
}

#[test]
fn a_gnomon_variable_that_names_no_key_fails_and_other_variables_are_left_alone() {
    let error = error_of(dict(), env([("GNOMON_POOL__KEEPALIVE", "5")]));
    assert!(error.contains("unknown field `keepalive`"), "{error}");

    for name in [
        "GNOMON_",
        "GNOMON_MODELS__",
        "GNOMON_MODELS____MAIN",
        "GNOMON_MODELS__MAIN__MODEL__NAME",
    ] {
        let error = error_of(dict(), env([(name, "a")]));
        assert!(error.contains(name), "{name} is not in: {error}");
    }

    let ignored = env([
        ("PATH", "/bin"),
        ("gnomon_pool__max", "5"),
        // The test suite's own settings.
        ("GNOMON_TEST_IMAGE", "supabase"),
        ("GNOMON_TEST_RECORD", "1"),
    ]);
    let config = Config::from_value(dict(), ignored).unwrap();
    assert_eq!(config, Config::from_value(dict(), []).unwrap());
}

/// An operator can put the key itself where a setting belongs. The error is
/// logged at start, so it must not repeat the key.
#[test]
fn no_configuration_error_repeats_a_value() {
    const KEY: &str = "sk-Secret-0123";
    for (pointer, value) in [
        ("/models/main/api_key_env", json!(KEY)),
        ("/models/main/api_key_env", json!("sk_Secret_0123")),
        (
            "/models/main/base_url",
            json!(format!("https://me:{KEY}@example.com")),
        ),
        (
            "/models/main/base_url",
            json!(format!("https://{KEY}@example.com")),
        ),
        (
            "/models/main/base_url",
            json!(format!("https://example.com/v1?key={KEY}")),
        ),
        (
            "/models/main/base_url",
            json!(format!("https://example.com/v1#{KEY}")),
        ),
        ("/models/main/base_url", json!(KEY)),
        ("/models/main/base_url", json!(format!("ftp://{KEY}"))),
        ("/models/main/adapter", json!(KEY)),
        ("/models/main", json!(KEY)),
        ("/models/main", json!(format!("{KEY}, expected nothing"))),
        ("/models/calls", json!(KEY)),
        ("/models/calls/sentence", json!(KEY)),
    ] {
        let mut dict = dict();
        *dict.pointer_mut(pointer).unwrap() = value;
        let error = error_of(dict, env([]));
        assert!(!error.contains("ecret"), "{error}");
        let path = match pointer {
            // serde reports no path below a map whose keys are an enum.
            "/models/calls/sentence" => "models.calls".to_owned(),
            _ => pointer[1..].replace('/', "."),
        };
        assert!(error.contains(&path), "{path} is not in: {error}");
    }
    for variable in [
        "GNOMON_MODELS__MAIN",
        "GNOMON_MODELS__MAIN__API_KEY",
        "GNOMON_MODELS__MAIN__API_KEY_ENV",
        "GNOMON_MODELS__MAIN__MODEL__KEY",
        "GNOMON_API_KEY",
    ] {
        let error = error_of(dict(), env([(variable, KEY)]));
        assert!(!error.contains("ecret"), "{error}");
    }
    for line in [
        format!("api_key = \"{KEY}\""),
        format!("api_key = {KEY}"),
        format!("api_key = \"{KEY}"),
        format!("api_key {KEY}"),
        format!("model = \"{KEY}\"\nmodel = \"{KEY}\""),
        format!("model = \"\\{KEY}\""),
        format!("model = '{KEY}' '{KEY}'"),
    ] {
        let error = Config::from_toml(&format!("[models.main]\n{line}\n"), []).unwrap_err();
        let error = format!("{error}\n{error:?}");
        assert!(!error.contains("ecret"), "{line} gives: {error}");
    }
}

#[test]
fn each_role_reads_its_key_from_the_variable_it_names() {
    let config = Config::from_toml(TOML, []).unwrap().models;
    let failure = |config, key: Option<&str>| {
        let key = key.map(str::to_owned);
        Models::from_config(config, |_| key.clone())
            .err()
            .map(|e| e.to_string())
    };

    // The small role names no variable, so only the main role's is read.
    let asked = std::cell::RefCell::new(Vec::new());
    let models = Models::from_config(&config, |name| {
        asked.borrow_mut().push(name.to_owned());
        Some("sk-Secret\n".to_owned())
    });
    models.map(drop).unwrap();
    assert_eq!(asked.into_inner(), ["MAIN_KEY"]);

    for key in [None, Some(""), Some(" \n")] {
        let error = failure(&config, key).unwrap();
        assert!(error.contains("models.main.api_key_env"), "{error}");
        assert!(error.contains("not set"), "{error}");
        assert!(!error.contains("MAIN_KEY"), "{error}");
    }
    let error = failure(&config, Some("sk-Secret\nline")).unwrap();
    assert!(error.contains("models.main.api_key_env"), "{error}");
    assert!(!error.contains("Secret"), "{error}");

    let mut no_small = config.clone();
    no_small.small = None;
    let error = failure(&no_small, Some("sk-Secret")).unwrap();
    assert!(error.contains("models.small"), "{error}");
}

/// The server's own settings (#54): where it listens, how it reaches the
/// database and which Scopes its worker claims, each with a default.
#[test]
fn the_server_section_has_defaults_and_takes_the_overlay() {
    use gnomon::config::DatabaseTls;
    let config = Config::from_value(dict(), env([])).unwrap();
    assert_eq!(config.server.listen.to_string(), "127.0.0.1:8080");
    assert_eq!(config.server.database_tls, DatabaseTls::Verify);
    assert!(config.server.worker.scopes.is_empty());
    assert_eq!(config.server.worker.tenant, None);

    let config = Config::from_toml(
        &format!(
            "{TOML}\n[server]\ndatabase_tls = \"plaintext\"\n[server.worker]\nscopes = [\"support\"]\n"
        ),
        env([("GNOMON_SERVER__LISTEN", "0.0.0.0:9000")]),
    )
    .unwrap();
    assert_eq!(config.server.listen.to_string(), "0.0.0.0:9000");
    assert_eq!(config.server.database_tls, DatabaseTls::Plaintext);
    assert_eq!(config.server.worker.scopes, ["support"]);
}

/// The connection string holds a password, and the worker's signing key and
/// the caller's token are credentials, so none is a setting: the overlay
/// leaves their variables alone for the server and the bindings to read.
#[test]
fn the_overlay_leaves_the_credential_variables_alone() {
    use gnomon::config::{DATABASE_URL_VARIABLE, MCP_TOKEN_VARIABLE, WORKER_SIGNING_KEY_VARIABLE};

    for (variable, name, value) in [
        (
            DATABASE_URL_VARIABLE,
            "GNOMON_DATABASE_URL",
            "postgres://user:secret@db/gnomon",
        ),
        (
            WORKER_SIGNING_KEY_VARIABLE,
            "GNOMON_WORKER_SIGNING_KEY",
            "-----BEGIN PRIVATE KEY-----",
        ),
        (
            MCP_TOKEN_VARIABLE,
            "GNOMON_MCP_TOKEN",
            "header.claims.signature",
        ),
    ] {
        assert_eq!(variable, name);
        let config = Config::from_value(dict(), env([(name, value)])).unwrap();
        assert_eq!(config, Config::from_value(dict(), env([])).unwrap());
    }
}

/// The operator's settings of #67: the drain after SIGTERM, the body size
/// limit, the cap on concurrent model calls and OTLP export.
#[test]
fn the_server_has_a_grace_period_a_body_limit_a_model_call_cap_a_request_deadline_and_no_export_by_default()
 {
    let config = Config::from_value(dict(), env([])).unwrap();
    assert_eq!(config.server.shutdown_grace_seconds, 20);
    assert_eq!(config.server.max_body_bytes.get(), 2 * 1024 * 1024);
    assert_eq!(config.server.max_model_calls.get(), 16);
    assert_eq!(config.server.max_requests_in_flight.get(), 256);
    assert_eq!(config.server.request_deadline_seconds.get(), 60);
    assert_eq!(config.server.otlp, None);

    let config = Config::from_toml(
        &format!(
            "{TOML}\n[server]\nshutdown_grace_seconds = 5\nmax_model_calls = 4\n\
             max_requests_in_flight = 7\n\
             request_deadline_seconds = 7\n\
             [server.otlp]\nendpoint = \"http://collector:4318\"\n"
        ),
        env([("GNOMON_SERVER__MAX_BODY_BYTES", "1024")]),
    )
    .unwrap();
    assert_eq!(config.server.shutdown_grace_seconds, 5);
    assert_eq!(config.server.max_model_calls.get(), 4);
    assert_eq!(config.server.max_requests_in_flight.get(), 7);
    assert_eq!(config.server.request_deadline_seconds.get(), 7);
    assert_eq!(config.server.max_body_bytes.get(), 1024);
    assert_eq!(
        config.server.otlp.unwrap().traces_url(),
        "http://collector:4318/v1/traces"
    );

    for zero in [
        "max_body_bytes",
        "max_model_calls",
        "max_requests_in_flight",
        "request_deadline_seconds",
    ] {
        let mut d = dict();
        d["server"] = json!({ zero: 0 });
        let error = error_of(d, env([]));
        assert!(error.contains(&format!("server.{zero}")), "{error}");
    }
    let mut d = dict();
    d["server"] = json!({"otlp": {"endpoint": "http://user:secret@collector:4318"}});
    let error = error_of(d, env([]));
    assert!(error.contains("server.otlp.endpoint"), "{error}");
    assert!(!error.contains("secret"), "{error}");
}

#[test]
fn a_listen_address_that_is_not_one_is_refused_without_its_value() {
    let mut d = dict();
    d["server"] = json!({"listen": "secret-host-name"});
    let error = error_of(d, env([]));
    assert!(error.contains("server.listen"), "{error}");
    assert!(!error.contains("secret-host-name"), "{error}");
}

/// The pool's settings (#62, ADR-0016): `pool.max`, `pool.idle_timeout`,
/// `pool.wait_timeout` and `pool.connect_timeout`, in seconds, each with a
/// default, from a file, a dict or the overlay.
#[test]
fn the_pool_section_has_defaults_and_takes_a_file_a_dict_and_the_overlay() {
    use std::num::NonZeroUsize;
    use std::time::Duration;

    let pool = Config::from_value(dict(), env([])).unwrap().pool;
    // No maximum: the binding's 2 or the server's 10 applies.
    assert_eq!(pool.max, None);
    assert_eq!(pool.idle_timeout(), Some(Duration::from_secs(300)));
    assert_eq!(pool.wait_timeout(), Duration::from_secs(30));
    assert_eq!(pool.connect_timeout(), Duration::from_secs(10));

    let from_file = Config::from_toml(
        &format!(
            "{TOML}\n[pool]\nmax = 4\nidle_timeout = 60\nwait_timeout = 5\nconnect_timeout = 3\n"
        ),
        env([]),
    )
    .unwrap()
    .pool;
    let mut d = dict();
    d["pool"] = json!({"max": 4, "idle_timeout": 60, "wait_timeout": 5, "connect_timeout": 3});
    assert_eq!(Config::from_value(d, env([])).unwrap().pool, from_file);
    assert_eq!(from_file.max, NonZeroUsize::new(4));
    assert_eq!(from_file.idle_timeout(), Some(Duration::from_secs(60)));
    assert_eq!(from_file.wait_timeout(), Duration::from_secs(5));
    assert_eq!(from_file.connect_timeout(), Duration::from_secs(3));

    // 0 closes no connection for being idle.
    let pool = Config::from_value(
        dict(),
        env([
            ("GNOMON_POOL__MAX", "1"),
            ("GNOMON_POOL__IDLE_TIMEOUT", "0"),
        ]),
    )
    .unwrap()
    .pool;
    assert_eq!(pool.max, NonZeroUsize::new(1));
    assert_eq!(pool.idle_timeout(), None);
}

/// The database's limits (spec #282): `pool.statement_timeout`,
/// `pool.idle_in_transaction_timeout`, `pool.connection_check_interval` and
/// `pool.long_statement_timeout`, in seconds, from a file, a dict or the
/// overlay.
#[test]
fn the_pool_section_takes_the_database_limits() {
    let pool = Config::from_value(dict(), env([])).unwrap().pool;
    assert_eq!(pool.statement_timeout, 30);
    assert_eq!(pool.idle_in_transaction_timeout, 60);
    assert_eq!(pool.connection_check_interval, 5);
    // No limit on an Erasure by default.
    assert_eq!(pool.long_statement_timeout, 0);

    let from_file = Config::from_toml(
        &format!(
            "{TOML}\n[pool]\nstatement_timeout = 90\nidle_in_transaction_timeout = 120\n\
             connection_check_interval = 2\nlong_statement_timeout = 3600\n"
        ),
        env([]),
    )
    .unwrap()
    .pool;
    let mut d = dict();
    d["pool"] = json!({
        "statement_timeout": 90,
        "idle_in_transaction_timeout": 120,
        "connection_check_interval": 2,
        "long_statement_timeout": 3600,
    });
    assert_eq!(Config::from_value(d, env([])).unwrap().pool, from_file);
    assert_eq!(from_file.statement_timeout, 90);
    assert_eq!(from_file.idle_in_transaction_timeout, 120);
    assert_eq!(from_file.connection_check_interval, 2);
    assert_eq!(from_file.long_statement_timeout, 3600);

    // 0 is a value each takes: it turns the limit off.
    let pool = Config::from_value(
        dict(),
        env([
            ("GNOMON_POOL__STATEMENT_TIMEOUT", "0"),
            ("GNOMON_POOL__IDLE_IN_TRANSACTION_TIMEOUT", "0"),
            ("GNOMON_POOL__CONNECTION_CHECK_INTERVAL", "0"),
            ("GNOMON_POOL__LONG_STATEMENT_TIMEOUT", "0"),
        ]),
    )
    .unwrap()
    .pool;
    assert_eq!(pool.statement_timeout, 0);
    assert_eq!(pool.idle_in_transaction_timeout, 0);
    assert_eq!(pool.connection_check_interval, 0);
    assert_eq!(pool.long_statement_timeout, 0);
}

#[test]
fn a_pool_setting_out_of_range_is_refused_and_the_error_says_where() {
    for (key, value) in [
        ("max", json!(0)),
        ("connect_timeout", json!(0)),
        ("wait_timeout", json!(-1)),
        ("idle_timeout", json!("soon")),
        ("keepalive", json!(30)),
    ] {
        let mut d = dict();
        d["pool"] = json!({ key: value });
        let error = error_of(d, env([]));
        assert!(error.contains("pool"), "{key}: {error}");
    }
}

/// The queue's timing (#61): `pipeline.stage_deadline`,
/// `pipeline.lease_margin` and `pipeline.queue_grace`, in seconds. A
/// serverless consumer sets them so that `run_queue` returns before its
/// function's time limit.
#[test]
fn the_queue_timing_has_defaults_and_takes_a_file_a_dict_and_the_overlay() {
    use std::time::Duration;

    let pipeline = Config::from_value(dict(), env([])).unwrap().pipeline;
    assert_eq!(pipeline.stage_deadline(), Duration::from_secs(300));
    assert_eq!(pipeline.lease_margin(), Duration::from_secs(60));
    assert_eq!(pipeline.queue_grace(), Duration::from_secs(30));

    let from_file = Config::from_toml(
        &format!("{TOML}\n[pipeline]\nstage_deadline = 20\nlease_margin = 5\nqueue_grace = 0\n[models]\nrequest_timeout_seconds = 10\n"),
        env([]),
    )
    .unwrap()
    .pipeline;
    let mut d = dict();
    d["pipeline"] = json!({"stage_deadline": 20, "lease_margin": 5, "queue_grace": 0});
    d["models"]["request_timeout_seconds"] = json!(10);
    assert_eq!(Config::from_value(d, env([])).unwrap().pipeline, from_file);
    assert_eq!(from_file.stage_deadline(), Duration::from_secs(20));
    assert_eq!(from_file.lease_margin(), Duration::from_secs(5));
    // 0 abandons a running stage at the deadline itself.
    assert_eq!(from_file.queue_grace(), Duration::ZERO);

    let pipeline = Config::from_value(dict(), env([("GNOMON_PIPELINE__QUEUE_GRACE", "2")]))
        .unwrap()
        .pipeline;
    assert_eq!(pipeline.queue_grace(), Duration::from_secs(2));
    // A binding keeps a grace the configuration sets, and has 0 of its own
    // when it sets none, so `run_queue` returns by its deadline.
    assert_eq!(pipeline.binding().queue_grace(), Duration::from_secs(2));
    let unset = Config::from_value(dict(), env([])).unwrap().pipeline;
    assert_eq!(unset.binding().queue_grace(), Duration::ZERO);
    assert_eq!(from_file.binding(), from_file);

    // A stage with no time to run could never finish.
    let mut d = dict();
    d["pipeline"] = json!({"stage_deadline": 0});
    assert!(error_of(d, env([])).contains("pipeline"));
}

/// `models.request_timeout_seconds` (#299): how long one attempt on a
/// model, an embedder or a reranker may take. It must end before its stage
/// does.
#[test]
fn the_request_timeout_is_read_and_must_be_below_the_stage_deadline() {
    use std::time::Duration;

    let models = Config::from_value(dict(), env([])).unwrap().models;
    assert_eq!(models.request_timeout(), Duration::from_secs(120));

    let from_file = Config::from_toml("[models]\nrequest_timeout_seconds = 7\n", env([]))
        .unwrap()
        .models;
    assert_eq!(from_file.request_timeout(), Duration::from_secs(7));
    let mut d = dict();
    d["models"]["request_timeout_seconds"] = json!(7);
    let from_dict = Config::from_value(d, env([])).unwrap();
    assert_eq!(from_dict.models.request_timeout(), Duration::from_secs(7));

    let overlaid = Config::from_value(
        dict(),
        env([("GNOMON_MODELS__REQUEST_TIMEOUT_SECONDS", "8")]),
    )
    .unwrap();
    assert_eq!(overlaid.models.request_timeout(), Duration::from_secs(8));

    for (request_timeout, stage_deadline) in [(Some(20), 20), (Some(21), 20), (None, 120)] {
        let mut d = dict();
        if let Some(seconds) = request_timeout {
            d["models"]["request_timeout_seconds"] = json!(seconds);
        }
        d["pipeline"] = json!({"stage_deadline": stage_deadline});
        let error = error_of(d, env([]));
        assert!(error.contains("models.request_timeout_seconds"), "{error}");
        assert!(error.contains("pipeline.stage_deadline"), "{error}");
    }
    // One second below the deadline is inside it.
    let mut d = dict();
    d["models"]["request_timeout_seconds"] = json!(19);
    d["pipeline"] = json!({"stage_deadline": 20});
    Config::from_value(d, env([])).unwrap();

    // An attempt with no time to run could never succeed.
    let mut d = dict();
    d["models"]["request_timeout_seconds"] = json!(0);
    assert!(error_of(d, env([])).contains("request_timeout_seconds"));
}

/// `pipeline.scope_lock_timeout_seconds` (#303): how long a graph write waits
/// for its Scope's lock. It must end before the statement limit does, so the
/// lock's own limit always fires first.
#[test]
fn the_scope_lock_timeout_is_read_and_must_be_below_the_statement_timeout() {
    use std::time::Duration;

    let pipeline = Config::from_value(dict(), env([])).unwrap().pipeline;
    assert_eq!(pipeline.scope_lock_timeout(), Duration::from_secs(5));

    let from_file = Config::from_toml("[pipeline]\nscope_lock_timeout_seconds = 7\n", env([]))
        .unwrap()
        .pipeline;
    assert_eq!(from_file.scope_lock_timeout(), Duration::from_secs(7));
    let mut d = dict();
    d["pipeline"] = json!({"scope_lock_timeout_seconds": 7});
    let from_dict = Config::from_value(d, env([])).unwrap();
    assert_eq!(from_dict.pipeline, from_file);
    let overlaid = Config::from_value(
        dict(),
        env([("GNOMON_PIPELINE__SCOPE_LOCK_TIMEOUT_SECONDS", "8")]),
    )
    .unwrap();
    assert_eq!(
        overlaid.pipeline.scope_lock_timeout(),
        Duration::from_secs(8)
    );

    // At or above a non-zero statement timeout (30 by default) is refused,
    // and the error names both keys.
    for (lock, statement) in [(30, None), (31, None), (10, Some(10)), (11, Some(10))] {
        let mut d = dict();
        d["pipeline"] = json!({"scope_lock_timeout_seconds": lock});
        if let Some(seconds) = statement {
            d["pool"] = json!({"statement_timeout": seconds});
        }
        let error = error_of(d, env([]));
        assert!(
            error.contains("pipeline.scope_lock_timeout_seconds"),
            "{error}"
        );
        assert!(error.contains("pool.statement_timeout"), "{error}");
    }
    // One second below the limit is inside it.
    let mut d = dict();
    d["pipeline"] = json!({"scope_lock_timeout_seconds": 29});
    Config::from_value(d, env([])).unwrap();
    // With no statement timeout, any value is accepted.
    let mut d = dict();
    d["pipeline"] = json!({"scope_lock_timeout_seconds": 100_000});
    d["pool"] = json!({"statement_timeout": 0});
    Config::from_value(d, env([])).unwrap();

    // PostgreSQL's `lock_timeout = 0` waits forever, and a lock wait with no
    // limit is not one this key can turn on.
    let mut d = dict();
    d["pipeline"] = json!({"scope_lock_timeout_seconds": 0});
    assert!(error_of(d, env([])).contains("scope_lock_timeout_seconds"));
}

/// An operator finds a TOML mistake by the line the error names.
#[test]
fn a_toml_error_names_the_line_it_is_on() {
    for (toml, line) in [
        ("= 1\n", 1),
        ("[pool]\nmax = 4\nidle_timeout = \n", 3),
        ("\n\n\n\n[pool\n", 5),
    ] {
        let error = Config::from_toml(toml, []).unwrap_err().to_string();
        assert_eq!(
            error,
            format!("configuration error: line {line} is not valid TOML")
        );
    }
}

/// `api_key_env` names a variable: capitals, digits and underscores, not
/// starting with a digit. That refuses most keys put there by mistake.
#[test]
fn a_key_variable_that_starts_with_a_digit_is_refused() {
    let mut d = dict();
    d["models"]["main"]["api_key_env"] = json!("0123_KEY");
    let error = error_of(d, env([]));
    assert!(error.contains("models.main.api_key_env"), "{error}");
    assert!(
        error.contains("it must be the name of an environment variable"),
        "{error}"
    );
}

#[test]
fn each_database_tls_name_gives_its_tls_setting() {
    for (name, tls) in [
        ("verify", "Tls::platform_roots()"),
        ("unverified", "Tls::unverified()"),
        ("plaintext", "Tls::plaintext()"),
    ] {
        let mut d = dict();
        d["server"] = json!({ "database_tls": name });
        let config = Config::from_value(d, env([])).unwrap();
        assert_eq!(format!("{:?}", config.server.database_tls.tls()), tls);
    }
}

fn mcp_resource(url: &str) -> Result<Config, gnomon::config::ConfigError> {
    let mut d = dict();
    d["mcp"] = json!({ "resource": url });
    Config::from_value(d, env([]))
}

/// The MCP resource URL gives the address of its protected resource metadata
/// (RFC 9728 section 3.1) and the `Host` a request to it carries.
#[test]
fn the_mcp_resource_gives_its_metadata_url_and_its_host() {
    for (url, metadata, authority) in [
        (
            "https://gnomon.example/mcp",
            "https://gnomon.example/.well-known/oauth-protected-resource/mcp",
            "gnomon.example",
        ),
        (
            "http://gnomon.example:8443/a/mcp",
            "http://gnomon.example:8443/.well-known/oauth-protected-resource/a/mcp",
            "gnomon.example:8443",
        ),
        (
            "https://gnomon.example",
            "https://gnomon.example/.well-known/oauth-protected-resource",
            "gnomon.example",
        ),
    ] {
        let resource = mcp_resource(url).unwrap().mcp.resource.unwrap();
        assert_eq!(resource.as_str(), url);
        assert_eq!(resource.metadata_url(), metadata, "{url}");
        assert_eq!(resource.authority(), authority, "{url}");
    }
}

#[test]
fn an_mcp_resource_that_is_not_a_plain_http_url_is_refused() {
    const SCHEME: &str = "it must be an http or https URL with a host";
    const PARTS: &str = "it must have no user name, password, query or fragment";
    for (url, reason) in [
        ("gnomon.example/mcp", "it must be a URL"),
        ("ftp://gnomon.example/mcp", SCHEME),
        ("https://me@gnomon.example/mcp", PARTS),
        ("https://:secret@gnomon.example/mcp", PARTS),
        ("https://gnomon.example/mcp?key=secret", PARTS),
        ("https://gnomon.example/mcp#secret", PARTS),
    ] {
        let error = mcp_resource(url).unwrap_err().to_string();
        assert_eq!(
            error,
            format!("configuration error: mcp.resource: {reason}"),
            "{url}"
        );
    }
}

/// The allowed origins stand between a web page and the MCP endpoint (DNS
/// rebinding), so only an origin in full is one, with its scheme's port when
/// it names none.
#[test]
fn an_allowed_origin_is_a_scheme_a_host_and_a_port() {
    use gnomon::config::AllowedOrigin;

    for (origin, explicit) in [
        ("https://app.example", "https://app.example:443"),
        ("http://app.example", "http://app.example:80"),
        ("http://localhost:3000", "http://localhost:3000"),
        ("https://app.example/", "https://app.example:443"),
    ] {
        let parsed = AllowedOrigin::parse(origin).expect(origin);
        assert_eq!(parsed.as_explicit(), explicit);
    }
    for origin in [
        "null",
        "ftp://app.example",
        "https://me@app.example",
        "https://:secret@app.example",
        "https://app.example/path",
        "https://app.example?query",
        "https://app.example#fragment",
    ] {
        assert_eq!(AllowedOrigin::parse(origin), None, "{origin}");
        let mut d = dict();
        d["mcp"] = json!({ "allowed_origins": [origin] });
        let error = error_of(d, env([]));
        assert!(
            error.contains("mcp.allowed_origins[0]: it must be an origin"),
            "{error}"
        );
    }
}

/// A Tenant holds half the model slots unless `[limits]` says otherwise, and
/// at least one (#300).
#[test]
fn a_tenant_holds_half_the_model_calls_and_at_least_one_by_default() {
    let share = |max: usize, limits: &str| {
        let config = Config::from_toml(&format!("{TOML}\n[limits]\n{limits}\n"), env([])).unwrap();
        let max = std::num::NonZeroUsize::new(max).unwrap();
        config.limits.tenant_model_calls(max).get()
    };
    assert_eq!(share(16, ""), 8);
    assert_eq!(share(5, ""), 2);
    assert_eq!(share(2, ""), 1);
    assert_eq!(share(1, ""), 1);
    assert_eq!(share(16, "tenant_model_calls = 3"), 3);
    assert_eq!(share(16, "tenant_model_calls = 40"), 40);

    for (limits, key) in [
        (
            json!({"tenant_model_calls": 0}),
            "limits.tenant_model_calls",
        ),
        (json!({"requests_per_second": 5}), "requests_per_second"),
    ] {
        let mut d = dict();
        d["limits"] = limits;
        let error = error_of(d, env([]));
        assert!(error.contains(key), "{error}");
    }
}

/// No Tenant's calls in flight are capped unless `[limits]` says so (#305).
#[test]
fn tenant_calls_is_unset_by_default() {
    let tenant_calls = |limits: &str| {
        let config = Config::from_toml(&format!("{TOML}\n[limits]\n{limits}\n"), env([])).unwrap();
        config.limits.tenant_calls.map(std::num::NonZeroUsize::get)
    };
    assert_eq!(tenant_calls(""), None);
    assert_eq!(tenant_calls("tenant_calls = 3"), Some(3));

    let mut d = dict();
    d["limits"] = json!({"tenant_calls": 0});
    let error = error_of(d, env([]));
    assert!(error.contains("limits.tenant_calls"), "{error}");
}
