//! The panic hook of the `gnomon` binary (ADR-0030, SECURITY.md): a panic
//! leaves its file and line on standard error and none of its message, and
//! the process exits non-zero. The example `panicking` installs the hook as
//! `main` does and panics with a marker.

#![allow(clippy::unwrap_used)]

use std::path::PathBuf;
use std::process::{Command, Output};

/// A string that only the panic's message holds.
const MARKER: &str = "zq_marker_7f3a";

/// Builds the example and returns its path. The test builds it itself
/// because `cargo test --test panic_hook`, which the mutation runs use,
/// builds no example, and an example built before a change would not have
/// it.
fn example() -> PathBuf {
    let built = Command::new(env!("CARGO"))
        .args([
            "build",
            "--quiet",
            "--package",
            "gnomon-server",
            "--example",
            "panicking",
            "--message-format=json",
        ])
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .output()
        .unwrap();
    assert!(
        built.status.success(),
        "the example did not build:\n{}",
        String::from_utf8_lossy(&built.stderr)
    );
    String::from_utf8(built.stdout)
        .unwrap()
        .lines()
        .filter_map(|line| serde_json::from_str::<serde_json::Value>(line).ok())
        .find_map(|message| {
            (message["target"]["name"] == "panicking")
                .then(|| message["executable"].as_str().map(PathBuf::from))
                .flatten()
        })
        .expect("cargo named the example's executable")
}

/// Runs the example with `args` after the marker, and the info log.
fn run(args: &[&str]) -> Output {
    Command::new(example())
        .arg(MARKER)
        .args(args)
        .env("RUST_LOG", "info")
        .env("NO_COLOR", "1")
        .output()
        .unwrap()
}

/// The process failed, and its standard error holds none of the panic's
/// message and no line of the default hook, which names the thread.
fn assert_failed_without_the_message(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).into_owned();
    assert!(!output.status.success(), "{}\n{stderr}", output.status);
    assert!(
        !stderr.contains(MARKER),
        "the panic's message reached standard error:\n{stderr}"
    );
    assert!(
        !stderr.contains("thread '"),
        "the default panic hook printed to standard error:\n{stderr}"
    );
    stderr
}

#[test]
fn a_panic_once_the_log_has_started_is_an_error_line_with_its_file_and_line() {
    let output = run(&["--log"]);

    let stderr = assert_failed_without_the_message(&output);
    assert!(
        stderr.lines().any(|line| line.contains("ERROR")
            && line.contains("a thread panicked")
            && line.contains("file=")
            && line.contains("panicking.rs")
            && line.contains("line=")),
        "no error line names the panic's file and line:\n{stderr}"
    );
}

#[test]
fn a_panic_before_the_log_has_started_writes_its_file_and_line_to_standard_error() {
    let output = run(&[]);

    let stderr = assert_failed_without_the_message(&output);
    let line = stderr
        .lines()
        .find_map(|line| line.strip_prefix("gnomon: a thread panicked at "))
        .unwrap_or_else(|| panic!("no line names the panic's file and line:\n{stderr}"));
    let (file, number) = line.rsplit_once(':').unwrap();
    assert!(file.ends_with("panicking.rs"), "{line}");
    assert!(number.parse::<u32>().is_ok(), "{line}");
}
