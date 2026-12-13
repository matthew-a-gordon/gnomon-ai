//! The port blocks of test lanes 3 and 4 (ADR-0020, #138).
//!
//! Each lane's Supabase CLI stack publishes a fixed block of ten ports on the
//! host. A port inside the host's range for outgoing connections can be taken
//! by an outgoing connection, so Docker then fails to bind it. These tests
//! hold the blocks below that range, and hold each lane script's check that
//! its block is free to what that check must catch. They run no database and
//! start no container: the script runs with stand-ins for `ss` and `docker`.

#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// One lane under test: the script, the CLI project's `config.toml` and the
/// stack's name.
struct Lane {
    script: &'static str,
    config: &'static str,
    stack: &'static str,
}

const LANE_3: Lane = Lane {
    script: "tests/support/supabase/run-lane-3.sh",
    config: "tests/support/supabase/supabase/config.toml",
    stack: "gnomon-t3",
};

const LANE_4: Lane = Lane {
    script: "tests/support/pooler/run-lane-4.sh",
    config: "tests/support/pooler/supabase/config.toml",
    stack: "gnomon-t5",
};

fn crate_path(relative: &str) -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join(relative)
}

/// The first port the host gives to an outgoing connection, read as the
/// kernel reports it, or `None` where the host has no such file.
fn outgoing_range_start() -> Option<u16> {
    let range = fs::read_to_string("/proc/sys/net/ipv4/ip_local_port_range").ok()?;
    range.split_whitespace().next()?.parse().ok()
}

/// Every port a lane's CLI project publishes: each integer value under a key
/// that ends in `port`.
fn config_ports(lane: &Lane) -> Vec<u16> {
    fn collect(value: &toml::Value, out: &mut Vec<u16>) {
        let Some(table) = value.as_table() else {
            return;
        };
        for (key, value) in table {
            match value {
                toml::Value::Integer(port) if key.ends_with("port") => {
                    out.push(u16::try_from(*port).expect("a port"));
                }
                toml::Value::Table(_) => collect(value, out),
                _ => {}
            }
        }
    }
    let text = fs::read_to_string(crate_path(lane.config)).expect("the lane's config.toml");
    let mut ports = Vec::new();
    let document: toml::Table = toml::from_str(&text).expect("config.toml parses");
    collect(&toml::Value::Table(document), &mut ports);
    ports.sort_unstable();
    ports
}

fn assert_block_below_outgoing_range(lane: &Lane) {
    let Some(start) = outgoing_range_start() else {
        eprintln!("no /proc/sys/net/ipv4/ip_local_port_range; nothing to compare");
        return;
    };
    let ports = config_ports(lane);
    let (first, last) = (*ports.first().unwrap(), *ports.last().unwrap());
    assert!(
        last - first < 10,
        "{} uses more than a block of ten: {ports:?}",
        lane.stack
    );
    assert!(
        last < start,
        "{} publishes port {last}, which the host may give to an outgoing connection \
         (its range starts at {start})",
        lane.stack
    );
}

#[test]
fn lane_3_publishes_only_ports_below_the_outgoing_range() {
    assert_block_below_outgoing_range(&LANE_3);
}

#[test]
fn lane_4_publishes_only_ports_below_the_outgoing_range() {
    assert_block_below_outgoing_range(&LANE_4);
}

// The scripts' own check that the block is free.
//
// Each test runs a real lane script with stand-ins for `ss`, `docker`, `npx`
// and `cargo` first on PATH, in a directory of its own. The stand-ins model
// the host: `ss` shows a socket on the lane's block, in the state a test
// names, only when the script asks for that state and filters on the whole
// block; `docker ps -a` shows a container of the stack only when the script
// asks for stopped containers too and filters on the stack's name. `npx` and
// `cargo` only record that the script went on to start something.

/// What a stand-in `ss` finds on the lane's block.
#[derive(Clone, Copy)]
enum Socket {
    None,
    /// A socket that is listening.
    Listening,
    /// A connection that is not listening, such as one that took the port as
    /// its local port.
    Connected,
}

/// What the stand-in host holds.
struct Host {
    socket: Socket,
    container: bool,
}

const FREE: Host = Host {
    socket: Socket::None,
    container: false,
};

const SS_STUB: &str = r#"#!/usr/bin/env bash
# The flags are one word such as -Htan: a is every state, l is listening only.
flags=""; filter=""
for arg in "$@"; do
  case $arg in -*) flags="$flags$arg" ;; *) filter="$filter$arg" ;; esac
done
all=no; listening=no
case $flags in *a*) all=yes ;; esac
case $flags in *l*) listening=yes ;; esac
case $filter in *":$LANE_FIRST_PORT"*) ;; *) exit 0 ;; esac
case $filter in *":$LANE_LAST_PORT"*) ;; *) exit 0 ;; esac
case $STUB_SOCKET in
  listening) [ $all = yes ] || [ $listening = yes ] || exit 0 ;;
  connected) [ $all = yes ] || exit 0 ;;
  *) exit 0 ;;
esac
echo "ESTAB 0 0 127.0.0.1:$LANE_FIRST_PORT 127.0.0.1:40000"
"#;

const DOCKER_STUB: &str = r#"#!/usr/bin/env bash
case " $* " in *" ps "*) ;; *) exit 0 ;; esac
case " $* " in *" -a "*) ;; *) exit 0 ;; esac
case " $* " in *"name=$LANE_STACK"*) ;; *) exit 0 ;; esac
[ "$STUB_CONTAINER" = yes ] && echo "$LANE_STACK-left-over"
exit 0
"#;

const RECORDS_START_STUB: &str =
    "#!/usr/bin/env bash\necho \"$0 $*\" >> \"$STUB_STARTED\"\nexit 1\n";

struct Run {
    output: Output,
    started: String,
}

impl Run {
    fn stderr(&self) -> String {
        String::from_utf8_lossy(&self.output.stderr).into_owned()
    }
}

/// Runs the lane's script up to its check, on a host that holds `host`.
fn run_preflight(lane: &Lane, host: &Host) -> Run {
    let dir = tempfile::tempdir().expect("a temp dir");
    for (name, body) in [
        ("ss", SS_STUB),
        ("docker", DOCKER_STUB),
        ("npx", RECORDS_START_STUB),
        ("cargo", RECORDS_START_STUB),
    ] {
        let path = dir.path().join(name);
        fs::write(&path, body).unwrap();
        fs::set_permissions(&path, std::os::unix::fs::PermissionsExt::from_mode(0o755)).unwrap();
    }
    let ports = config_ports(lane);
    let first = *ports.first().unwrap();
    let started = dir.path().join("started");
    let path = format!(
        "{}:{}",
        dir.path().display(),
        std::env::var("PATH").unwrap()
    );
    let output = Command::new("bash")
        .arg(crate_path(lane.script))
        .current_dir(env!("CARGO_MANIFEST_DIR"))
        .env("PATH", path)
        .env("LANE_PREFLIGHT_ONLY", "1")
        .env("LANE4_POOLERS", "supavisor")
        .env("LANE_BLOCK_WAIT", "0")
        .env_remove("GNOMON_TEST_CONTAINER_PREFIX")
        .env("LANE_FIRST_PORT", first.to_string())
        .env("LANE_LAST_PORT", (first + 9).to_string())
        .env("LANE_STACK", lane.stack)
        .env(
            "STUB_SOCKET",
            match host.socket {
                Socket::None => "none",
                Socket::Listening => "listening",
                Socket::Connected => "connected",
            },
        )
        .env("STUB_CONTAINER", if host.container { "yes" } else { "no" })
        .env("STUB_STARTED", &started)
        .output()
        .expect("bash runs");
    Run {
        output,
        started: fs::read_to_string(started).unwrap_or_default(),
    }
}

fn assert_stops_before_starting(run: &Run, says: &str) {
    assert!(
        !run.output.status.success(),
        "the script went on; stderr: {}",
        run.stderr()
    );
    assert!(
        run.stderr().contains(says),
        "expected stderr to say {says:?}, got: {}",
        run.stderr()
    );
    assert_eq!(
        run.started, "",
        "the script started something before it stopped"
    );
}

fn passes_on_a_free_host(lane: &Lane) {
    let run = run_preflight(lane, &FREE);
    assert!(
        run.output.status.success() && run.started.is_empty(),
        "stderr: {}, started: {}",
        run.stderr(),
        run.started
    );
}

fn stops_for_a_listening_socket(lane: &Lane) {
    let run = run_preflight(
        lane,
        &Host {
            socket: Socket::Listening,
            container: false,
        },
    );
    assert_stops_before_starting(&run, "in use");
}

fn stops_for_a_connection_on_the_block(lane: &Lane) {
    let run = run_preflight(
        lane,
        &Host {
            socket: Socket::Connected,
            container: false,
        },
    );
    assert_stops_before_starting(&run, "in use");
}

fn stops_for_a_container_of_the_stack(lane: &Lane) {
    let run = run_preflight(
        lane,
        &Host {
            socket: Socket::None,
            container: true,
        },
    );
    assert_stops_before_starting(&run, "already exist");
}

#[test]
fn lane_3_goes_on_when_its_block_and_stack_are_free() {
    passes_on_a_free_host(&LANE_3);
}

#[test]
fn lane_3_stops_when_a_socket_listens_on_its_block() {
    stops_for_a_listening_socket(&LANE_3);
}

#[test]
fn lane_3_stops_when_a_connection_holds_a_port_of_its_block() {
    stops_for_a_connection_on_the_block(&LANE_3);
}

#[test]
fn lane_3_stops_when_a_container_of_its_stack_exists() {
    stops_for_a_container_of_the_stack(&LANE_3);
}

#[test]
fn lane_4_goes_on_when_its_block_and_stack_are_free() {
    passes_on_a_free_host(&LANE_4);
}

#[test]
fn lane_4_stops_when_a_socket_listens_on_its_block() {
    stops_for_a_listening_socket(&LANE_4);
}

#[test]
fn lane_4_stops_when_a_connection_holds_a_port_of_its_block() {
    stops_for_a_connection_on_the_block(&LANE_4);
}

#[test]
fn lane_4_stops_when_a_container_of_its_stack_exists() {
    stops_for_a_container_of_the_stack(&LANE_4);
}
