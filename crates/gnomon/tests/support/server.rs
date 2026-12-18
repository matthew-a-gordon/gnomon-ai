//! The Postgres server a test run uses, shared by every test process.
//!
//! `cargo nextest` runs each test in its own process, so the server cannot
//! belong to one process. The first process to need it starts a container
//! with testcontainers. Later processes find it by name and reuse it. A file
//! lock in Cargo's target directory makes sure only one process starts it, or
//! builds a template database, at a time.
//!
//! The container is named `$GNOMON_TEST_CONTAINER_PREFIX-<image>` (default
//! prefix `gnomon-test`), publishes 5432 on loopback with an ephemeral host
//! port, keeps its data on a tmpfs, and is auto-removed when it stops. It
//! stops itself: a watcher inside it shuts Postgres down once no client has
//! been connected for `IDLE_SECONDS`, which happens soon after the last test
//! process exits, whether the run passed, failed or was killed.
//! `GNOMON_TEST_IDLE_SECONDS` overrides that time for a container the harness
//! creates, to keep its databases for a look afterwards.
//!
//! The container's name is fixed, and container names are host-wide while the
//! lock is per target directory, so a process can find the previous run's
//! container at any point of its idle shutdown. [`Server::for_container`]
//! therefore looks at the state of a container of that name, under the lock,
//! before it uses it:
//!
//! - missing: it creates one;
//! - running with the port published: it takes a *lease* (see [`LEASE`]) and
//!   reuses it, and if the lease cannot be taken the container is on its way
//!   out and is treated as stopping;
//! - exited, created or dead, or running with no port: a leftover of the
//!   harness's own, which it removes;
//! - removing, paused or restarting: it waits, and starts a fresh one once the
//!   name is free;
//! - any container of that name without this run's label: not the harness's, so
//!   an error, and it is left alone.
//!
//! A container that dies after it was accepted, while the harness waits for it
//! to answer, sends the claim round again. The whole claim is bounded, and the
//! error at the end names the container and the state it stayed in.

use std::collections::HashMap;
use std::fs::File;
use std::path::PathBuf;
use std::time::{Duration, Instant};

use testcontainers::bollard::models::{HostConfig, PortBinding};
use testcontainers::core::IntoContainerPort;
use testcontainers::runners::AsyncRunner;
use testcontainers::{GenericImage, ImageExt, ReuseDirective};
use tokio::sync::OnceCell;
use tokio_postgres::config::Host;
use tokio_postgres::{Config, NoTls};

/// Seconds with no client connected after which the container stops, unless
/// `GNOMON_TEST_IDLE_SECONDS` says otherwise.
const IDLE_SECONDS: u32 = 30;
const PASSWORD: &str = "gnomon-test";

/// The file a process creates in the container with `docker exec` to say it is
/// about to use the server. The watcher deletes it and starts its idle count
/// again from its next one-second sleep, so a server the harness has accepted
/// gets a whole idle period. The watcher misses a lease made while it runs the
/// query that ends the old period.
const LEASE: &str = "/tmp/gnomon-lease";

/// How long a run waits for the container, from a lookup to a server that
/// answers: a new container's init scripts, or a stopping one's removal.
const CLAIM_SECONDS: u64 = 240;

/// Starts Postgres through the image's own entrypoint, then watches for
/// clients and stops Postgres when none has been connected for a while.
/// Before the first client it waits ten minutes, or the idle time if that is
/// longer. A lease (see [`LEASE`]) restarts the count.
pub const WRAPPER: &str = r#"
set -u
docker-entrypoint.sh "$@" &
pg=$!
trap 'kill -INT "$pg" 2>/dev/null' INT TERM
idle=0
seen=0
while kill -0 "$pg" 2>/dev/null; do
  sleep 1
  if [ -e "$GNOMON_LEASE" ]; then rm -f "$GNOMON_LEASE"; idle=0; continue; fi
  n=$(psql -X -h /var/run/postgresql -U "$GNOMON_ADMIN" -d postgres -tAc \
    "select count(*) from pg_stat_activity where backend_type = 'client backend' and pid <> pg_backend_pid()" \
    2>/dev/null) || continue
  if [ "$n" -gt 0 ]; then seen=1; idle=0; else idle=$((idle + 1)); fi
  limit=$GNOMON_IDLE_SECONDS
  if [ "$seen" = 0 ] && [ "$limit" -lt 600 ]; then limit=600; fi
  if [ "$idle" -ge "$limit" ]; then kill -INT "$pg"; break; fi
done
wait "$pg"
"#;

/// An image the suite runs against.
struct TestImage {
    key: &'static str,
    name: &'static str,
    tag: &'static str,
    /// The image's superuser.
    admin: &'static str,
    /// The role a hosted chain's migrations run as, when it is not the
    /// superuser. supabase/postgres keeps `postgres` as an ordinary role
    /// with CREATEROLE, as a hosted project does.
    migration_role: Option<&'static str>,
    /// The image's own command, passed on to its entrypoint.
    cmd: &'static [&'static str],
}

/// `.github/workflows/ci.yml` pulls these images before the tests, so a new
/// tag goes there too, with the digest of its mirror.
const IMAGES: &[TestImage] = &[
    TestImage {
        key: "pgvector",
        name: "pgvector/pgvector",
        tag: "pg17",
        admin: "postgres",
        migration_role: None,
        cmd: &["postgres"],
    },
    TestImage {
        key: "supabase",
        name: "public.ecr.aws/supabase/postgres",
        tag: "17.12.0.000",
        admin: "supabase_admin",
        migration_role: Some("postgres"),
        cmd: &["postgres", "-D", "/etc/postgresql"],
    },
];

pub struct Server {
    /// A superuser on the server, with no database chosen. Setup steps
    /// connect here, straight to the server even in a pooler lane.
    pub(super) admin: Config,
    /// Where callers connect: the Store and raw login-role connections. The
    /// pooler in a pooler lane, otherwise the server itself.
    callers: (String, u16),
    /// The user name the login role connects with: the role itself, or
    /// `<role>.<Supavisor tenant>` behind Supavisor.
    pub(super) login_user: String,
    pub(super) migration_role: Option<String>,
    lock_path: PathBuf,
    /// What the performance suite records about the server: the image, and
    /// the container's memory cap when the harness set one.
    pub image: String,
    pub memory_cap: Option<String>,
}

/// Holds the server's cross-process lock until dropped.
pub struct Lock(File);

impl Drop for Lock {
    fn drop(&mut self) {
        let _ = self.0.unlock();
    }
}

static SERVER: OnceCell<Server> = OnceCell::const_new();

impl Server {
    /// The server for this run, started or found on first use.
    pub async fn get() -> &'static Server {
        SERVER.get_or_init(Self::start).await
    }

    async fn start() -> Server {
        if let Ok(url) = std::env::var("GNOMON_TEST_DATABASE_URL") {
            let tests: Config = url
                .parse()
                .expect("GNOMON_TEST_DATABASE_URL is a Postgres connection string");
            // In a pooler lane, setup goes straight to the server behind
            // the pooler, and only callers go through it.
            let admin: Config = match env("GNOMON_TEST_DIRECT_DATABASE_URL") {
                Some(direct) => direct
                    .parse()
                    .expect("GNOMON_TEST_DIRECT_DATABASE_URL is a Postgres connection string"),
                None => tests.clone(),
            };
            let migration_role = env("GNOMON_TEST_MIGRATION_ROLE");
            let (host, port) = host_port(&admin);
            let server = Server {
                callers: host_port(&tests),
                admin,
                migration_role,
                login_user: login_user(),
                lock_path: lock_path(&format!("url-{host}-{port}")),
                image: "external server (GNOMON_TEST_DATABASE_URL)".into(),
                memory_cap: None,
            };
            match server
                .wait_ready(None, Instant::now() + Duration::from_secs(180))
                .await
            {
                Ok(()) => return server,
                Err(Unready::Timeout(message)) => panic!("{message}"),
                Err(Unready::Lost) => unreachable!("no container is watched"),
            }
        }

        let key = std::env::var("GNOMON_TEST_IMAGE").unwrap_or_else(|_| "pgvector".into());
        let prefix =
            std::env::var("GNOMON_TEST_CONTAINER_PREFIX").unwrap_or_else(|_| "gnomon-test".into());
        Self::for_container(&key, &prefix, None, Duration::from_secs(CLAIM_SECONDS))
            .await
            .unwrap_or_else(|e| panic!("{e}"))
    }

    /// A server in the container `<prefix>-<key>`, started or found, that has
    /// answered a query. `idle` replaces the idle time of a container this
    /// call creates. Everything waits at most `wait`; the error names the
    /// container and its state.
    pub async fn for_container(
        key: &str,
        prefix: &str,
        idle: Option<u32>,
        wait: Duration,
    ) -> Result<Server, String> {
        let image = IMAGES.iter().find(|i| i.key == key).unwrap_or_else(|| {
            panic!("GNOMON_TEST_IMAGE={key:?} is not an image the suite knows: use pgvector or supabase")
        });
        let container_name = format!("{prefix}-{}", image.key);
        let lock_path = lock_path(&container_name);
        let deadline = Instant::now() + wait;

        loop {
            let port = {
                let _lock = Lock::take(&lock_path);
                claim_container(image, prefix, &container_name, idle, wait, deadline).await?
            };
            let mut admin = Config::new();
            admin
                .host("127.0.0.1")
                .port(port)
                .user(image.admin)
                .password(PASSWORD)
                .dbname("postgres");
            let server = Server {
                callers: host_port(&admin),
                admin,
                migration_role: image.migration_role.map(str::to_owned),
                login_user: login_user(),
                lock_path: lock_path.clone(),
                image: format!("{}:{}", image.name, image.tag),
                memory_cap: env("GNOMON_TEST_MEMORY"),
            };
            match server.wait_ready(Some(&container_name), deadline).await {
                Ok(()) => return Ok(server),
                // The container went away after it was accepted. Claim again.
                Err(Unready::Lost) if Instant::now() < deadline => continue,
                Err(Unready::Lost) => {
                    return Err(format!(
                        "container {container_name} kept stopping while the harness waited for it to answer"
                    ));
                }
                Err(Unready::Timeout(message)) => return Err(message),
            }
        }
    }

    /// Takes the server's cross-process lock.
    pub fn lock(&self) -> Lock {
        Lock::take(&self.lock_path)
    }

    /// The server's own address, where setup steps connect.
    pub fn admin_host_port(&self) -> (String, u16) {
        host_port(&self.admin)
    }

    /// Where callers connect: the pooler in a pooler lane, otherwise the
    /// server's own address.
    pub fn callers_host_port(&self) -> (String, u16) {
        self.callers.clone()
    }

    /// One query as the superuser.
    pub async fn ping(&self) -> Result<(), tokio_postgres::Error> {
        let (client, conn) = self.admin.connect(NoTls).await?;
        tokio::spawn(conn);
        client.simple_query("select 1").await.map(|_| ())
    }

    /// Holds one connection open for `how_long`, long enough for the
    /// container's watcher, which polls once a second, to see a client.
    pub async fn hold(&self, how_long: Duration) -> Result<(), tokio_postgres::Error> {
        let (client, conn) = self.admin.connect(NoTls).await?;
        tokio::spawn(conn);
        client.simple_query("select 1").await?;
        tokio::time::sleep(how_long).await;
        Ok(())
    }

    /// Waits until the superuser can run a query. A new container accepts
    /// TCP connections only once its init scripts have finished. With
    /// `container` named, a container that is no longer running ends the wait
    /// at once, because nothing will answer.
    async fn wait_ready(&self, container: Option<&str>, deadline: Instant) -> Result<(), Unready> {
        loop {
            let Err(e) = self.ping().await else {
                return Ok(());
            };
            let state = container.map(container_state);
            if let Some(ContainerState::Found { status, .. }) = &state {
                if status != "running" {
                    return Err(Unready::Lost);
                }
            } else if let Some(ContainerState::Missing) = &state {
                return Err(Unready::Lost);
            }
            if Instant::now() > deadline {
                let which = match (container, &state) {
                    (Some(name), Some(state)) => format!("container {name} is {state}"),
                    _ => "the external server".to_owned(),
                };
                return Err(Unready::Timeout(format!(
                    "the test server never became ready ({which}): {e}"
                )));
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    }
}

/// Why [`Server::wait_ready`] gave up.
enum Unready {
    /// The container is gone or stopping, so claim again.
    Lost,
    Timeout(String),
}

impl Lock {
    fn take(path: &PathBuf) -> Lock {
        let file = File::options()
            .create(true)
            .truncate(false)
            .write(true)
            .open(path)
            .expect("open the test server's lock file");
        file.lock().expect("take the test server's lock");
        Lock(file)
    }
}

/// An environment variable, if it is set and not empty.
pub(super) fn env(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|v| !v.is_empty())
}

/// The login role's user name. `GNOMON_TEST_SUPAVISOR_TENANT`, when set,
/// names a Supavisor tenant, which Supavisor reads from the suffix of the
/// user name. That tenant is Supavisor's, not a gnomon Tenant.
fn login_user() -> String {
    pooled_user(super::LOGIN_ROLE)
}

/// The user name `role` connects with through the callers' path: the role
/// itself, or `<role>.<Supavisor tenant>` behind Supavisor.
pub(super) fn pooled_user(role: &str) -> String {
    match env("GNOMON_TEST_SUPAVISOR_TENANT") {
        Some(tenant) => format!("{role}.{tenant}"),
        None => role.to_owned(),
    }
}

fn lock_path(key: &str) -> PathBuf {
    let safe: String = key
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || c == '-' {
                c
            } else {
                '_'
            }
        })
        .collect();
    PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{safe}.lock"))
}

fn host_port(config: &Config) -> (String, u16) {
    let host = match &config.get_hosts()[0] {
        Host::Tcp(h) => h.clone(),
        #[cfg(unix)]
        Host::Unix(_) => panic!("the suite connects over TCP"),
    };
    (host, config.get_ports().first().copied().unwrap_or(5432))
}

/// What Docker says about the container of one name.
enum ContainerState {
    Missing,
    Found {
        /// `running`, `exited`, `removing`, `paused` and so on.
        status: String,
        /// The `gnomon.test-db` label: the prefix of the run that made it.
        label: String,
    },
    /// Docker would not say.
    Unknown(String),
}

impl std::fmt::Display for ContainerState {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            ContainerState::Missing => write!(f, "missing"),
            ContainerState::Found { status, .. } => write!(f, "{status}"),
            ContainerState::Unknown(why) => write!(f, "unknown ({why})"),
        }
    }
}

/// Runs `docker`, and returns its output, or its error text.
fn docker(args: &[&str]) -> Result<String, String> {
    let out = std::process::Command::new("docker")
        .args(args)
        .output()
        .map_err(|e| format!("could not run docker: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_owned())
    }
}

fn container_state(name: &str) -> ContainerState {
    let format = r#"{{.State.Status}}|{{index .Config.Labels "gnomon.test-db"}}"#;
    match docker(&["inspect", "--format", format, name]) {
        Ok(out) => {
            let (status, label) = out.split_once('|').unwrap_or((&out, ""));
            ContainerState::Found {
                status: status.to_owned(),
                label: label.to_owned(),
            }
        }
        Err(e) if e.to_ascii_lowercase().contains("no such") => ContainerState::Missing,
        Err(e) => ContainerState::Unknown(e),
    }
}

/// The host port a container publishes 5432 on.
fn published_port(name: &str) -> Option<u16> {
    let out = docker(&["port", name, "5432/tcp"]).ok()?;
    out.lines().next()?.rsplit(':').next()?.parse().ok()
}

/// Looks at the container of this name and returns the host port of a running
/// one, creating or replacing it as the module doc says. The caller holds the
/// file lock. Nothing but a container with this run's label is touched.
async fn claim_container(
    image: &TestImage,
    prefix: &str,
    name: &str,
    idle: Option<u32>,
    wait: Duration,
    deadline: Instant,
) -> Result<u16, String> {
    let mut last_error = String::new();
    loop {
        let state = container_state(name);
        match &state {
            ContainerState::Missing => {
                match create_container(image, prefix, name, idle).await {
                    // Look again: the port is read from the running container.
                    Ok(()) => continue,
                    Err(e) => last_error = e,
                }
            }
            ContainerState::Found { label, .. } if label != prefix => {
                return Err(format!(
                    "a container named {name} exists that this run did not make (label \
                     gnomon.test-db={label:?}, not {prefix:?}); the harness leaves it alone. \
                     Remove it or set GNOMON_TEST_CONTAINER_PREFIX"
                ));
            }
            ContainerState::Found { status, .. } => match status.as_str() {
                "running" => match published_port(name) {
                    Some(port) if take_lease(name) => return Ok(port),
                    // No lease: it is stopping. No port: not a server of ours.
                    Some(_) => {}
                    None => {
                        let _ = docker(&["rm", "--force", "--volumes", name]);
                    }
                },
                // Left behind, with no auto-removal to come.
                "exited" | "created" | "dead" => {
                    let _ = docker(&["rm", "--force", "--volumes", name]);
                }
                // Being removed, or neither usable nor leaving: wait.
                _ => {}
            },
            ContainerState::Unknown(_) => {}
        }
        if Instant::now() > deadline {
            let error = if last_error.is_empty() {
                String::new()
            } else {
                format!("; the last attempt to start one said: {last_error}")
            };
            return Err(format!(
                "no usable test container after {}s: container {name} is {state}{error}",
                wait.as_secs()
            ));
        }
        tokio::time::sleep(Duration::from_millis(250)).await;
    }
}

/// Tells the container's watcher a process is about to use it. Fails when the
/// container is not running any more.
fn take_lease(name: &str) -> bool {
    docker(&["exec", name, "touch", LEASE]).is_ok()
}

/// Creates the container. The caller found no container of this name.
async fn create_container(
    image: &TestImage,
    prefix: &str,
    container_name: &str,
    idle: Option<u32>,
) -> Result<(), String> {
    let mut cmd = vec![
        "-c".to_owned(),
        WRAPPER.to_owned(),
        "gnomon-test-db".to_owned(),
    ];
    cmd.extend(image.cmd.iter().map(|s| (*s).to_owned()));
    // The performance suite (ticket #21) passes server settings here, such as
    // `-c shared_buffers=1GB`, split on whitespace.
    if let Some(args) = env("GNOMON_TEST_POSTGRES_ARGS") {
        cmd.extend(args.split_whitespace().map(str::to_owned));
    }
    let memory = env("GNOMON_TEST_MEMORY").map(|m| parse_bytes(&m));
    let on_disk = env("GNOMON_TEST_DATA_DIR").as_deref() == Some("disk");
    GenericImage::new(image.name, image.tag)
        .with_exposed_port(5432.tcp())
        .with_entrypoint("bash")
        .with_cmd(cmd)
        .with_env_var("POSTGRES_PASSWORD", PASSWORD)
        .with_env_var("GNOMON_ADMIN", image.admin)
        .with_env_var("GNOMON_IDLE_SECONDS", idle_seconds(idle).to_string())
        .with_env_var("GNOMON_LEASE", LEASE)
        .with_container_name(container_name)
        .with_label("gnomon.test-db", prefix)
        .with_startup_timeout(Duration::from_secs(180))
        // Shared by every test process; the watcher removes it, not Drop.
        .with_reuse(ReuseDirective::Always)
        .with_host_config_modifier(move |host: &mut HostConfig| {
            host.auto_remove = Some(true);
            // Loopback only, with a port Docker picks.
            host.publish_all_ports = Some(false);
            host.port_bindings = Some(HashMap::from([(
                "5432/tcp".to_owned(),
                Some(vec![PortBinding {
                    host_ip: Some("127.0.0.1".to_owned()),
                    host_port: Some(String::new()),
                }]),
            )]));
            // A tmpfs counts against the container's memory cap, so a
            // capped run keeps its data on disk, in the image's anonymous
            // volume, which Docker removes with the container.
            if !on_disk {
                host.tmpfs = Some(HashMap::from([(
                    "/var/lib/postgresql/data".to_owned(),
                    "rw".to_owned(),
                )]));
            }
            if let Some(bytes) = memory {
                host.memory = Some(bytes);
                // No swap beyond the cap, so the cap is real.
                host.memory_swap = Some(bytes);
            }
        })
        .start()
        .await
        .map(|_| ())
        .map_err(|e| e.to_string())
}

/// The seconds a new container waits with no client before it stops: `idle`,
/// else `GNOMON_TEST_IDLE_SECONDS`, else [`IDLE_SECONDS`].
fn idle_seconds(idle: Option<u32>) -> u32 {
    if let Some(seconds) = idle {
        return seconds;
    }
    let Some(set) = env("GNOMON_TEST_IDLE_SECONDS") else {
        return IDLE_SECONDS;
    };
    match set.parse() {
        // At 0 the watcher would stop a server that has a client.
        Ok(seconds) if seconds > 0 => seconds,
        _ => panic!("GNOMON_TEST_IDLE_SECONDS={set:?} is not a whole number of seconds above 0"),
    }
}

/// A size such as `4g`, `512m` or a plain number of bytes.
fn parse_bytes(s: &str) -> i64 {
    let s = s.trim().to_ascii_lowercase();
    let (digits, unit) = s.split_at(s.find(|c: char| !c.is_ascii_digit()).unwrap_or(s.len()));
    let n: i64 = digits
        .parse()
        .unwrap_or_else(|_| panic!("GNOMON_TEST_MEMORY={s:?} is not a size such as 4g"));
    n * match unit {
        "" | "b" => 1,
        "k" | "kb" => 1 << 10,
        "m" | "mb" => 1 << 20,
        "g" | "gb" => 1 << 30,
        _ => panic!("GNOMON_TEST_MEMORY={s:?} is not a size such as 4g"),
    }
}
