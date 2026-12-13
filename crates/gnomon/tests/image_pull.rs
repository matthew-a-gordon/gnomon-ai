//! The CI step that gets the test database image (#117, ADR-0020).
//!
//! `scripts/pull-test-image.sh` runs with a stub `docker` first on `PATH`, so
//! these tests need no Docker and no network. The stub logs each call and
//! fails a pull of any reference named in `STUB_FAIL`.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

const PRIMARY: &str = "registry-one.example/db/postgres:17";
const MIRROR: &str = "registry-two.example/db/postgres@sha256:abc123";

const STUB: &str = r#"#!/usr/bin/env bash
echo "$*" >> "$STUB_LOG"
if [ "$1" = pull ]; then
  case " $STUB_FAIL " in
    *" $2 "*) echo "Error response from daemon: toomanyrequests: Data limit exceeded ($2)" >&2; exit 1 ;;
  esac
fi
exit 0
"#;

struct Run {
    output: Output,
    calls: Vec<String>,
}

fn run(case: &str, fail: &[&str], mirror: Option<&str>) -> Run {
    // One directory per process: the same case can run in two at once.
    let dir = PathBuf::from(env!("CARGO_TARGET_TMPDIR"))
        .join(format!("image-pull-{case}-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    let stub = dir.join("docker");
    fs::write(&stub, STUB).unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
    let log = dir.join("calls.log");
    let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../scripts/pull-test-image.sh");
    let path = format!("{}:{}", dir.display(), std::env::var("PATH").unwrap());
    let mut cmd = Command::new("bash");
    cmd.arg(script)
        .env("PATH", path)
        // Set below only when the case has one. CI sets it for the whole job.
        .env_remove("TEST_IMAGE_MIRROR_REF")
        .env("STUB_LOG", &log)
        .env("STUB_FAIL", fail.join(" "))
        .env("TEST_IMAGE_REF", PRIMARY)
        .env("PULL_ATTEMPTS", "3")
        .env("PULL_DELAY_SECONDS", "0");
    if let Some(mirror) = mirror {
        cmd.env("TEST_IMAGE_MIRROR_REF", mirror);
    }
    let output = cmd.output().expect("run the pull script");
    let calls = fs::read_to_string(&log)
        .unwrap_or_default()
        .lines()
        .map(str::to_owned)
        .collect();
    let _ = fs::remove_dir_all(&dir);
    Run { output, calls }
}

fn text(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

#[test]
fn a_working_first_registry_is_pulled_once_and_the_mirror_is_never_asked() {
    let run = run("first-ok", &[], Some(MIRROR));
    assert!(run.output.status.success());
    assert_eq!(run.calls, [format!("pull {PRIMARY}")]);
}

#[test]
fn a_refused_pull_is_retried_a_bounded_number_of_times_then_the_mirror_is_tagged_with_the_requested_name()
 {
    let run = run("mirror", &[PRIMARY], Some(MIRROR));
    assert!(run.output.status.success(), "{}", text(&run.output.stderr));
    let primary_pulls = run
        .calls
        .iter()
        .filter(|c| **c == format!("pull {PRIMARY}"))
        .count();
    assert_eq!(primary_pulls, 3, "calls: {:?}", run.calls);
    let tail = &run.calls[3..];
    assert_eq!(tail[0], format!("pull {MIRROR}"));
    assert_eq!(tail[1], format!("tag {MIRROR} {PRIMARY}"));
}

#[test]
fn when_every_attempt_fails_the_step_fails_and_shows_the_registry_errors() {
    let run = run("all-fail", &[PRIMARY, MIRROR], Some(MIRROR));
    assert!(!run.output.status.success());
    let shown = format!("{}{}", text(&run.output.stdout), text(&run.output.stderr));
    assert!(
        shown.contains(&format!("Data limit exceeded ({PRIMARY})")),
        "{shown}"
    );
    assert!(
        shown.contains(&format!("Data limit exceeded ({MIRROR})")),
        "{shown}"
    );
    assert!(
        !run.calls.iter().any(|c| c.starts_with("tag ")),
        "nothing is tagged when nothing was pulled: {:?}",
        run.calls
    );
}

#[test]
fn without_a_mirror_a_refused_pull_still_fails_after_its_retries() {
    let run = run("no-mirror", &[PRIMARY], None);
    assert!(!run.output.status.success());
    assert_eq!(run.calls.len(), 3, "calls: {:?}", run.calls);
}

/// Both test jobs set a mirror for the whole job, so `cargo nextest` inherits
/// it. This runs the test above again, in a process that has one.
#[test]
fn a_mirror_in_the_callers_environment_does_not_reach_the_script() {
    let child = Command::new(std::env::current_exe().unwrap())
        .args([
            "--exact",
            "without_a_mirror_a_refused_pull_still_fails_after_its_retries",
        ])
        .env("TEST_IMAGE_MIRROR_REF", MIRROR)
        .output()
        .expect("run this test binary");
    let shown = text(&child.stdout);
    assert!(child.status.success(), "{shown}");
    assert!(shown.contains("1 passed"), "no test ran: {shown}");
}

#[test]
fn the_workflow_and_the_harness_name_the_same_images() {
    let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
    let workflow = fs::read_to_string(root.join(".github/workflows/ci.yml")).unwrap();
    let server = fs::read_to_string(root.join("crates/gnomon/tests/support/server.rs")).unwrap();
    for (name, tag) in harness_images(&server) {
        let reference = format!("TEST_IMAGE_REF: {name}:{tag}");
        assert!(
            workflow.contains(&reference),
            "ci.yml has no `{reference}`, but the harness requests it"
        );
    }
}

/// The `name` and `tag` of each entry of the harness's `IMAGES` table.
fn harness_images(server_rs: &str) -> Vec<(String, String)> {
    let field = |line: &str, key: &str| {
        line.trim()
            .strip_prefix(&format!("{key}: \""))
            .and_then(|rest| rest.strip_suffix("\","))
            .map(str::to_owned)
    };
    let mut images = Vec::new();
    let mut name = None;
    for line in server_rs.lines() {
        if let Some(n) = field(line, "name") {
            name = Some(n);
        } else if let (Some(tag), Some(name)) = (field(line, "tag"), name.take()) {
            images.push((name, tag));
        }
    }
    assert_eq!(images.len(), 2, "the table lists pgvector and supabase");
    images
}
