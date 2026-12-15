//! What ADR-0050 states about the Store's time limits, checked against the
//! code (#306): each default it names is the default the code has, and each
//! `[pool]` and `[pipeline]` key it names is one the configuration reads. No
//! database is needed.

use std::path::{Path, PathBuf};
use std::time::Duration;

use gnomon::config::{PipelineConfig, PoolConfig};
use gnomon::{
    DEFAULT_CONNECTION_CHECK_INTERVAL, DEFAULT_IDLE_IN_TRANSACTION_TIMEOUT,
    DEFAULT_LONG_STATEMENT_TIMEOUT, DEFAULT_STATEMENT_TIMEOUT,
};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

/// The ADR with each run of whitespace made one space, so a phrase may wrap.
fn adr() -> String {
    let dir = repo().join("docs/adr");
    let path = std::fs::read_dir(&dir)
        .unwrap_or_else(|e| panic!("read {}: {e}", dir.display()))
        .map(|entry| entry.expect("a directory entry").path())
        .find(|p| {
            p.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("0050-"))
        })
        .expect("docs/adr has ADR-0050");
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("read: {e}"));
    text.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn assert_states(text: &str, phrase: &str) {
    assert!(
        text.contains(phrase),
        "ADR-0050 should say {phrase:?}: change the text or the code so they agree"
    );
}

fn seconds(limit: Duration) -> u64 {
    assert_eq!(limit.subsec_nanos(), 0, "a default of whole seconds");
    limit.as_secs()
}

#[test]
fn the_defaults_the_adr_states_are_the_defaults_the_code_has() {
    let text = adr();
    for (name, default) in [
        ("statement_timeout", DEFAULT_STATEMENT_TIMEOUT),
        (
            "idle_in_transaction_session_timeout",
            DEFAULT_IDLE_IN_TRANSACTION_TIMEOUT,
        ),
        (
            "client_connection_check_interval",
            DEFAULT_CONNECTION_CHECK_INTERVAL,
        ),
    ] {
        assert_states(&text, &format!("`{name}` is {} seconds", seconds(default)));
    }
    assert_eq!(seconds(DEFAULT_LONG_STATEMENT_TIMEOUT), 0);
    assert_states(&text, "`long_statement_timeout` is 0, which is no limit");
    assert_states(
        &text,
        &format!(
            "`[pipeline] scope_lock_timeout_seconds`, {} seconds by default",
            PipelineConfig::default().scope_lock_timeout_seconds
        ),
    );
}

#[test]
fn the_keys_the_adr_names_are_the_keys_the_configuration_reads() {
    let text = adr();
    let pool = PoolConfig::default();
    // Each key is a field of the section: a rename in the code stops this
    // from compiling, and one in the ADR fails the phrase below.
    let PoolConfig {
        statement_timeout,
        idle_in_transaction_timeout,
        connection_check_interval,
        long_statement_timeout,
        ..
    } = pool;
    let _ = (
        statement_timeout,
        idle_in_transaction_timeout,
        connection_check_interval,
        long_statement_timeout,
    );
    assert_states(
        &text,
        "The `[pool]` keys are `statement_timeout`, `idle_in_transaction_timeout`, \
         `connection_check_interval` and `long_statement_timeout`",
    );
    assert_states(&text, "`[pipeline] scope_lock_timeout_seconds`");
}
