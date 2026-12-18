//! How the harness claims its container (#117, ADR-0020).
//!
//! Each test names its own container with a prefix of its own, so a run of
//! this file never touches the container a suite run uses. A stub is a
//! container of the harness's name and label that is not a Postgres server.

mod support;

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::PathBuf;
use std::process::Command;
use std::time::{Duration, Instant};

use support::server::{Server, WRAPPER};

const IMAGE: &str = "pgvector/pgvector:pg17";
const WAIT: Duration = Duration::from_secs(120);

/// A prefix for one test's container, removed with everything under it when
/// the test ends.
struct Case {
    prefix: String,
}

impl Case {
    fn new(name: &str) -> Case {
        let base =
            std::env::var("GNOMON_TEST_CONTAINER_PREFIX").unwrap_or_else(|_| "gnomon-test".into());
        let case = Case {
            prefix: format!("{base}-hc-{name}"),
        };
        case.remove_all();
        case
    }

    fn name(&self) -> String {
        format!("{}-pgvector", self.prefix)
    }

    fn label(&self) -> String {
        format!("gnomon.test-db={}", self.prefix)
    }

    fn remove_all(&self) {
        let ids = docker(&["ps", "-aq", "--filter", &format!("name=^{}-", self.prefix)]);
        for id in ids.split_whitespace() {
            let _ = Command::new("docker").args(["rm", "-f", "-v", id]).output();
        }
    }

    /// A stub with the harness's name and label, run with `args` after the
    /// image. It publishes no port.
    fn stub(&self, flags: &[&str], args: &[&str]) {
        let name = self.name();
        let label = self.label();
        let mut cmd = vec!["run", "-d", "--name", &name, "--label", &label];
        cmd.extend_from_slice(flags);
        cmd.extend(["--entrypoint", "sleep", IMAGE]);
        cmd.extend_from_slice(args);
        docker(&cmd);
    }

    fn containers(&self) -> Vec<String> {
        docker(&[
            "ps",
            "-a",
            "--format",
            "{{.Names}}",
            "--filter",
            &format!("name=^{}-", self.prefix),
        ])
        .split_whitespace()
        .map(str::to_owned)
        .collect()
    }

    async fn server(&self) -> Result<Server, String> {
        Server::for_container("pgvector", &self.prefix, None, WAIT).await
    }
}

impl Drop for Case {
    fn drop(&mut self) {
        self.remove_all();
    }
}

fn docker(args: &[&str]) -> String {
    let out = Command::new("docker")
        .args(args)
        .output()
        .expect("run docker");
    assert!(
        out.status.success(),
        "docker {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

/// The anonymous volumes mounted in the container of this name.
fn volumes_of(name: &str) -> Vec<String> {
    docker(&[
        "inspect",
        "-f",
        r#"{{range .Mounts}}{{if eq .Type "volume"}}{{.Name}} {{end}}{{end}}"#,
        name,
    ])
    .split_whitespace()
    .map(str::to_owned)
    .collect()
}

fn volume_exists(volume: &str) -> bool {
    docker(&["volume", "ls", "-q"]).lines().any(|v| v == volume)
}

/// The image declares its data directory a volume, so a stub gets one, and
/// removing the stub alone would leave it behind.
#[test]
fn a_case_removes_its_containers_volumes() {
    let case = Case::new("volumes");
    case.stub(&[], &["60"]);
    let volumes = volumes_of(&case.name());
    assert!(!volumes.is_empty(), "the stub has a volume");
    drop(case);
    for volume in volumes {
        assert!(!volume_exists(&volume), "{volume} is left over");
    }
}

#[tokio::test]
async fn a_stopped_container_of_the_same_name_is_replaced() {
    let case = Case::new("stopped");
    case.stub(&[], &["0"]); // exits at once, and stays, as a container does without auto-remove
    let volumes = volumes_of(&case.name());
    let server = case.server().await.expect("a working server");
    server.ping().await.expect("the server answers");
    for volume in volumes {
        assert!(!volume_exists(&volume), "{volume} is left over");
    }
}

#[tokio::test]
async fn a_container_that_is_going_away_is_waited_for_and_replaced() {
    let case = Case::new("going");
    case.stub(&["--rm"], &["2"]); // running without a port, then removed by Docker
    let server = case.server().await.expect("a working server");
    server.ping().await.expect("the server answers");
}

#[tokio::test]
async fn a_running_container_is_reused_and_parallel_claims_end_with_one_container() {
    let case = Case::new("reuse");
    let ports: Vec<u16> = std::thread::scope(|scope| {
        let claims: Vec<_> = (0..4)
            .map(|_| {
                scope.spawn(|| {
                    tokio::runtime::Builder::new_current_thread()
                        .enable_all()
                        .build()
                        .unwrap()
                        .block_on(case.server())
                        .expect("a working server")
                        .admin_host_port()
                        .1
                })
            })
            .collect();
        claims.into_iter().map(|c| c.join().unwrap()).collect()
    });
    assert!(ports.windows(2).all(|w| w[0] == w[1]), "ports: {ports:?}");
    assert_eq!(case.containers(), [case.name()]);
}

#[tokio::test]
async fn a_container_the_harness_did_not_make_is_left_alone() {
    let case = Case::new("foreign");
    // Same name, no harness label.
    docker(&[
        "run",
        "-d",
        "--name",
        &case.name(),
        "--entrypoint",
        "sleep",
        IMAGE,
        "60",
    ]);
    let err = match case.server().await {
        Ok(_) => panic!("the harness must not take over a container it did not make"),
        Err(e) => e,
    };
    assert!(err.contains(&case.name()), "{err}");
    assert_eq!(
        case.containers(),
        [case.name()],
        "the container is still there"
    );
    let state = docker(&["inspect", "-f", "{{.State.Status}}", &case.name()]);
    assert_eq!(state, "running");
}

#[tokio::test]
async fn the_wait_is_bounded_and_its_message_names_the_container_and_its_state() {
    let case = Case::new("stuck");
    case.stub(&[], &["60"]);
    docker(&["pause", &case.name()]); // neither usable nor on its way out
    let started = Instant::now();
    let err =
        match Server::for_container("pgvector", &case.prefix, None, Duration::from_secs(3)).await {
            Ok(_) => panic!("a paused container is not a server"),
            Err(e) => e,
        };
    assert!(
        started.elapsed() < Duration::from_secs(30),
        "{:?}",
        started.elapsed()
    );
    assert!(err.contains(&case.name()), "{err}");
    assert!(err.contains("paused"), "{err}");
}

#[tokio::test]
async fn a_server_the_harness_accepted_does_not_idle_out_before_the_first_test_connects() {
    let case = Case::new("lease");
    // Four seconds without a client stops the server.
    let first = Server::for_container("pgvector", &case.prefix, Some(4), WAIT)
        .await
        .expect("a working server");
    first.hold(Duration::from_millis(2500)).await.unwrap(); // the watcher has now seen a client
    // The container sits with no client for half of its idle time. Much
    // longer, and a slow claim reaches it after the watcher has stopped it.
    tokio::time::sleep(Duration::from_secs(2)).await;
    let second = case.server().await.expect("the same server, still up");
    // Without the lease the clock would pass four seconds here.
    tokio::time::sleep(Duration::from_secs(3)).await;
    second
        .ping()
        .await
        .expect("the accepted server is still up");
    assert_eq!(first.admin_host_port(), second.admin_host_port());
}

/// Runs the watcher itself, without Docker. Its `sleep` returns at once and is
/// counted, and the third one leaves a lease. `psql` reports a client once and
/// none after that. The stub server outlives the watcher's decision to stop it.
#[test]
fn a_lease_gives_the_server_a_whole_idle_period() {
    let dir =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("watcher-{}", std::process::id()));
    let _ = fs::remove_dir_all(&dir);
    fs::create_dir_all(&dir).unwrap();
    for (name, body) in [
        ("docker-entrypoint.sh", "exec /bin/sleep 2"),
        (
            "sleep",
            r#"echo >> "$DIR/sleeps"; [ "$(wc -l < "$DIR/sleeps")" -ne 3 ] || touch "$GNOMON_LEASE""#,
        ),
        (
            "psql",
            r#"if [ -e "$DIR/seen" ]; then echo 0; else touch "$DIR/seen"; echo 1; fi"#,
        ),
    ] {
        let path = dir.join(name);
        fs::write(&path, format!("#!/bin/bash\n{body}\n")).unwrap();
        fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
    }
    let status = Command::new("bash")
        .args(["-c", WRAPPER])
        .env(
            "PATH",
            format!("{}:{}", dir.display(), std::env::var("PATH").unwrap()),
        )
        .env("DIR", &dir)
        .env("GNOMON_ADMIN", "postgres")
        .env("GNOMON_IDLE_SECONDS", "4")
        .env("GNOMON_LEASE", dir.join("lease"))
        .status()
        .expect("run the watcher");
    assert!(status.success());
    let sleeps = fs::read_to_string(dir.join("sleeps"))
        .unwrap()
        .lines()
        .count();
    let _ = fs::remove_dir_all(&dir);
    assert_eq!(
        sleeps - 3,
        4,
        "one-second sleeps from the lease to the stop"
    );
}
