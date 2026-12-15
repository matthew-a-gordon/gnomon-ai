//! How the Store connects: TLS and the connection pool.
//!
//! TLS with certificate verification is the default. The Store verifies the
//! server's certificate chain against trusted roots and checks that the
//! certificate names the host it connected to. Turning verification off,
//! or TLS off, takes an explicit [`Tls`] setting. The connection string's
//! `sslmode` never turns either off.
//!
//! The pool opens a connection only when a call needs one and none is free,
//! keeps at most [`ConnectOptions::max_connections`], and runs no keepalive
//! or reaper task (ADR-0016). An idle connection is checked when a call
//! takes it, never in the background.

use std::borrow::Cow;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use rustls::client::danger::{HandshakeSignatureValid, ServerCertVerified, ServerCertVerifier};
use rustls::crypto::{CryptoProvider, verify_tls12_signature, verify_tls13_signature};
use rustls::pki_types::pem::PemObject;
use rustls::pki_types::{CertificateDer, ServerName, UnixTime};
use rustls::{ClientConfig, DigitallySignedStruct, RootCertStore, SignatureScheme};
use tokio_postgres::config::SslMode;
use tokio_postgres::{Config, NoTls};
use tokio_postgres_rustls::MakeRustlsConnect;

use crate::Error;

/// The default of [`ConnectOptions::max_connections`].
pub const DEFAULT_MAX_CONNECTIONS: usize = 10;

/// The default of [`ConnectOptions::wait_timeout`].
pub const DEFAULT_WAIT_TIMEOUT: Duration = Duration::from_secs(30);

/// The default of [`ConnectOptions::connect_timeout`]. Ten seconds covers a
/// pooler or a database waking from a pause, and still fails a call to a
/// host that drops packets well before the wait timeout would.
pub const DEFAULT_CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// The default of [`ConnectOptions::statement_timeout`].
pub const DEFAULT_STATEMENT_TIMEOUT: Duration = Duration::from_secs(30);

/// The default of [`ConnectOptions::idle_in_transaction_timeout`].
pub const DEFAULT_IDLE_IN_TRANSACTION_TIMEOUT: Duration = Duration::from_secs(60);

/// The default of [`ConnectOptions::connection_check_interval`].
pub const DEFAULT_CONNECTION_CHECK_INTERVAL: Duration = Duration::from_secs(5);

/// The default of [`ConnectOptions::long_statement_timeout`]: no limit.
pub const DEFAULT_LONG_STATEMENT_TIMEOUT: Duration = Duration::ZERO;

/// The settings a Store connects with. The default verifies the server's
/// certificate against the platform's trusted roots, keeps at most
/// [`DEFAULT_MAX_CONNECTIONS`] connections, closes none for being idle,
/// waits at most [`DEFAULT_WAIT_TIMEOUT`] for a free one, and gives up
/// opening one after [`DEFAULT_CONNECT_TIMEOUT`]. Every transaction it opens
/// sets [`DEFAULT_STATEMENT_TIMEOUT`],
/// [`DEFAULT_IDLE_IN_TRANSACTION_TIMEOUT`] and
/// [`DEFAULT_CONNECTION_CHECK_INTERVAL`] on itself, and its four Erasure calls
/// run under [`DEFAULT_LONG_STATEMENT_TIMEOUT`] instead of the first.
#[derive(Debug, Clone)]
pub struct ConnectOptions {
    pub(crate) tls: Tls,
    pub(crate) max_connections: usize,
    pub(crate) idle_timeout: Option<Duration>,
    pub(crate) wait_timeout: Duration,
    pub(crate) connect_timeout: Duration,
    pub(crate) limits: Limits,
}

impl Default for ConnectOptions {
    fn default() -> Self {
        ConnectOptions {
            tls: Tls::default(),
            max_connections: DEFAULT_MAX_CONNECTIONS,
            idle_timeout: None,
            wait_timeout: DEFAULT_WAIT_TIMEOUT,
            connect_timeout: DEFAULT_CONNECT_TIMEOUT,
            limits: Limits {
                statement: DEFAULT_STATEMENT_TIMEOUT,
                idle_in_transaction: DEFAULT_IDLE_IN_TRANSACTION_TIMEOUT,
                connection_check: DEFAULT_CONNECTION_CHECK_INTERVAL,
                long_statement: DEFAULT_LONG_STATEMENT_TIMEOUT,
            },
        }
    }
}

/// The longest time limit PostgreSQL counts: `i32::MAX` milliseconds, about
/// 24.8 days.
const LONGEST_LIMIT: Duration = Duration::from_millis(i32::MAX as u64);

/// The time limits every transaction the Store opens sets on itself (spec
/// #282). Zero sets nothing, so the login role's own setting applies.
///
/// Each is at most [`LONGEST_LIMIT`], the setters see to that. A longer one
/// would end a statement at the longest all the same, and `Conn::answer`,
/// which compares the time it took with the limit, would not read that as
/// the timeout.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Limits {
    pub(crate) statement: Duration,
    pub(crate) idle_in_transaction: Duration,
    pub(crate) connection_check: Duration,
    /// The statement timeout of a call that may run long: an Erasure. Zero
    /// is no limit, which `Limits::long_statement_setting` sets as such.
    pub(crate) long_statement: Duration,
}

impl Limits {
    /// A limit in the whole milliseconds Postgres counts it in, in an `int`,
    /// which the longest limit fits. A part of a millisecond rounds up,
    /// because 0 would turn the limit off.
    pub(crate) fn millis(limit: Duration) -> u128 {
        limit.as_nanos().div_ceil(1_000_000)
    }

    /// The `set local` statements of the limits, each after a `;`, for the
    /// batch that opens a transaction.
    pub(crate) fn set_local(&self) -> String {
        [
            ("statement_timeout", self.statement),
            (
                "idle_in_transaction_session_timeout",
                self.idle_in_transaction,
            ),
            ("client_connection_check_interval", self.connection_check),
        ]
        .into_iter()
        .filter(|(_, limit)| !limit.is_zero())
        .map(|(setting, limit)| format!("; set local {setting} = {}", Limits::millis(limit)))
        .collect()
    }
}

impl ConnectOptions {
    /// Sets how the Store uses TLS.
    pub fn tls(mut self, tls: Tls) -> Self {
        self.tls = tls;
        self
    }

    /// Sets the most connections the Store keeps open at once, at least 1.
    /// The default is [`DEFAULT_MAX_CONNECTIONS`]; the bindings set 2. Each
    /// single call and each open [`Transaction`](crate::Transaction) holds
    /// one while it runs.
    pub fn max_connections(mut self, max: usize) -> Self {
        self.max_connections = max;
        self
    }

    /// Closes a connection that has been idle in the pool for longer than
    /// `idle`, when a call would take it next, and opens a new one instead.
    /// Nothing closes it before then, because no background task runs. By
    /// default no connection is closed for being idle; the configuration's
    /// `pool.idle_timeout` defaults to 300 seconds
    /// ([`PoolConfig`](crate::config::PoolConfig)).
    pub fn idle_timeout(mut self, idle: Option<Duration>) -> Self {
        self.idle_timeout = idle;
        self
    }

    /// Sets how long a call waits for a free connection when all
    /// [`max_connections`](Self::max_connections) are in use, before it
    /// fails with [`Error::Unavailable`]. The default is
    /// [`DEFAULT_WAIT_TIMEOUT`].
    pub fn wait_timeout(mut self, wait: Duration) -> Self {
        self.wait_timeout = wait;
        self
    }

    /// Sets how long opening a new connection may take: the DNS lookup, the
    /// TCP connect, the TLS handshake and the login together. When it
    /// expires the call fails with [`Error::Unavailable`] and reason
    /// [`Connect`](crate::UnavailableReason::Connect), however long the
    /// [`wait_timeout`](Self::wait_timeout) is. The default is
    /// [`DEFAULT_CONNECT_TIMEOUT`].
    pub fn connect_timeout(mut self, connect: Duration) -> Self {
        self.connect_timeout = connect;
        self
    }

    /// Sets how long one statement of a Store transaction may run. A
    /// statement that runs longer fails with [`Error::Timeout`] and
    /// [`TimeLimit::Statement`](crate::TimeLimit), and its transaction saves
    /// nothing. The default is [`DEFAULT_STATEMENT_TIMEOUT`]. PostgreSQL
    /// stops its clock when COMMIT arrives, so the work it does to commit,
    /// such as deferred checks, has no limit.
    ///
    /// The Store sets it in each transaction it opens, so it holds behind a
    /// transaction-mode pooler and takes precedence over the login role's
    /// `statement_timeout`. [`Duration::ZERO`] sets nothing, and the login
    /// role's setting applies. PostgreSQL counts each of the three limits in
    /// milliseconds up to about 24.8 days, and a longer one is set as that.
    pub fn statement_timeout(mut self, limit: Duration) -> Self {
        self.limits.statement = limit.min(LONGEST_LIMIT);
        self
    }

    /// Sets how long a Store transaction may sit idle between two
    /// statements, such as a [`Transaction`](crate::Transaction) its holder
    /// does nothing with. PostgreSQL then ends the session, and the next
    /// call on the transaction fails with [`Error::Timeout`] and
    /// [`TimeLimit::IdleInTransaction`](crate::TimeLimit). The default is
    /// [`DEFAULT_IDLE_IN_TRANSACTION_TIMEOUT`].
    ///
    /// It is set as [`statement_timeout`](Self::statement_timeout) is, over
    /// the login role's `idle_in_transaction_session_timeout`.
    /// [`Duration::ZERO`] sets nothing. A session the login role's own
    /// setting then ends may arrive as a lost connection, because the Store
    /// does not know that limit.
    pub fn idle_in_transaction_timeout(mut self, limit: Duration) -> Self {
        self.limits.idle_in_transaction = limit.min(LONGEST_LIMIT);
        self
    }

    /// Sets how often the server checks, while it runs a statement, that the
    /// Store is still there. A statement whose connection has closed, such
    /// as one left behind by a call that was cancelled, then ends within
    /// about this time instead of running on with its locks. The default is
    /// [`DEFAULT_CONNECTION_CHECK_INTERVAL`].
    ///
    /// It sets `client_connection_check_interval` in each transaction.
    /// [`Duration::ZERO`] sets nothing. PostgreSQL can check only on Linux,
    /// macOS, illumos and the BSDs. A server on another system, such as
    /// Windows, refuses any other value, so every call fails there unless
    /// this is zero.
    pub fn connection_check_interval(mut self, interval: Duration) -> Self {
        self.limits.connection_check = interval.min(LONGEST_LIMIT);
        self
    }

    /// Sets how long one statement of an Erasure may run:
    /// [`Caller::erase_episode`](crate::Caller::erase_episode), `erase_node`,
    /// `erase_edge` and `erase_scope`, and the same calls of a
    /// [`Transaction`](crate::Transaction). A large Erasure runs for many
    /// seconds, so these calls run under this limit in place of
    /// [`statement_timeout`](Self::statement_timeout). A call after one of
    /// them in the same transaction runs under the ordinary limit again, even
    /// after one that failed or was cancelled. A statement that outlasts it
    /// fails as [`statement_timeout`](Self::statement_timeout)'s does, with
    /// [`Error::Timeout`] and [`TimeLimit::Statement`](crate::TimeLimit). The
    /// default is [`DEFAULT_LONG_STATEMENT_TIMEOUT`], no limit.
    ///
    /// Unlike the other limits, [`Duration::ZERO`] here sets `statement_timeout`
    /// to 0, which is no limit, and so overrides a limit on the login role. A
    /// longer value than PostgreSQL counts is set as the longest, as for the
    /// other limits.
    pub fn long_statement_timeout(mut self, limit: Duration) -> Self {
        self.limits.long_statement = limit.min(LONGEST_LIMIT);
        self
    }

    /// The connection pool these settings describe, for `connection`. It
    /// opens no connection.
    pub(crate) fn pool(&self, connection: &str) -> Result<deadpool_postgres::Pool, Error> {
        use deadpool_postgres::{
            Manager, ManagerConfig, Pool, QueueMode, RecyclingMethod, Runtime,
        };

        if self.max_connections == 0 {
            return Err(Error::InvalidConnection(
                "the maximum number of connections must be at least 1".into(),
            ));
        }
        let (connection, verify_full) = accept_verify_full(connection);
        let mut config: Config = connection.parse().map_err(|e| {
            Error::InvalidConnection(format!("the connection string does not parse: {e}"))
        })?;
        let ssl_mode = config.get_ssl_mode();
        // Recycling checks only that the client has not seen its connection
        // close, so a healthy call sends no extra query. A connection that
        // died unseen fails when its transaction starts, and the Store then
        // replaces it once (`store.rs`).
        let manager_config = ManagerConfig {
            recycling_method: RecyclingMethod::Fast,
        };
        let manager = match self.tls.connector()? {
            None => {
                if matches!(ssl_mode, SslMode::Require) {
                    return Err(Error::InvalidConnection(format!(
                        "the connection string sets sslmode={}, but the Store's TLS setting is \
                         Tls::plaintext()",
                        if verify_full {
                            "verify-full"
                        } else {
                            "require"
                        }
                    )));
                }
                config.ssl_mode(SslMode::Disable);
                Manager::from_config(config, NoTls, manager_config)
            }
            Some(tls) => {
                if matches!(ssl_mode, SslMode::Disable) {
                    return Err(Error::InvalidConnection(
                        "the connection string sets sslmode=disable, which does not turn TLS \
                         off; connect with Tls::plaintext() to connect without TLS"
                            .into(),
                    ));
                }
                if verify_full && matches!(self.tls.0, Mode::Unverified) {
                    return Err(Error::InvalidConnection(
                        "the connection string sets sslmode=verify-full, but the Store's TLS \
                         setting is Tls::unverified()"
                            .into(),
                    ));
                }
                // Never fall back to plain text, as libpq's default `prefer` does.
                config.ssl_mode(SslMode::Require);
                Manager::from_config(config, tls, manager_config)
            }
        };
        let mut pool = Pool::builder(manager)
            .max_size(self.max_connections)
            .wait_timeout(Some(self.wait_timeout))
            .create_timeout(Some(self.connect_timeout))
            .queue_mode(QueueMode::Lifo)
            .runtime(Runtime::Tokio1);
        if let Some(idle) = self.idle_timeout {
            pool = pool.pre_recycle(deadpool_postgres::Hook::sync_fn(move |_, metrics| {
                if metrics.last_used() > idle {
                    Err(deadpool_postgres::HookError::message(
                        "idle for longer than the idle timeout",
                    ))
                } else {
                    Ok(())
                }
            }));
        }
        pool.build()
            .map_err(|e| Error::InvalidConnection(format!("the connection pool: {e}")))
    }
}

/// The connection string with `sslmode=verify-full` read as
/// `sslmode=require`, and whether it said `verify-full`. tokio-postgres
/// does not parse `verify-full`, and the Store's default TLS setting
/// already verifies the certificate chain and the host name, as
/// `verify-full` asks. A URL names it as a query parameter, and a key=value
/// string as `sslmode=verify-full`, with optional spaces around `=` and
/// optional single quotes around the value. Text inside another key's
/// quoted value is left alone.
fn accept_verify_full(connection: &str) -> (Cow<'_, str>, bool) {
    let is_url = connection.starts_with("postgres://") || connection.starts_with("postgresql://");
    let bytes = connection.as_bytes();
    let quoted = (!is_url).then(|| quoted_bytes(bytes));
    let mut at = 0;
    while let Some(found) = connection[at..].find("sslmode") {
        let start = at + found;
        at = start + "sslmode".len();
        let before = start.checked_sub(1).map(|i| bytes[i]);
        let starts_token = match &quoted {
            None => matches!(before, Some(b'?' | b'&')),
            Some(quoted) => !quoted[start] && before.is_none_or(|b| b.is_ascii_whitespace()),
        };
        if !starts_token {
            continue;
        }
        let rest = &connection[at..];
        let after_key = if is_url { rest } else { rest.trim_start() };
        let Some(value) = after_key.strip_prefix('=') else {
            continue;
        };
        let value = if is_url { value } else { value.trim_start() };
        let (quoted, value) = match value.strip_prefix('\'') {
            Some(v) => (true, v),
            None => (false, value),
        };
        let Some(tail) = value.strip_prefix("verify-full") else {
            continue;
        };
        let tail = if quoted {
            match tail.strip_prefix('\'') {
                Some(t) => t,
                None => continue,
            }
        } else {
            tail
        };
        let ends_token = if is_url {
            tail.is_empty() || tail.starts_with('&') || tail.starts_with('#')
        } else {
            tail.is_empty() || tail.starts_with(|c: char| c.is_ascii_whitespace())
        };
        if !ends_token {
            continue;
        }
        let rewritten = format!("{}sslmode=require{}", &connection[..start], tail);
        return (Cow::Owned(rewritten), true);
    }
    (Cow::Borrowed(connection), false)
}

/// How the Store uses TLS.
#[derive(Clone, Default)]
pub struct Tls(Mode);

#[derive(Clone, Default)]
enum Mode {
    /// TLS, verifying the certificate against the platform's roots.
    #[default]
    PlatformRoots,
    /// TLS, verifying the certificate against these roots only.
    Roots(Arc<RootCertStore>),
    /// TLS without certificate verification.
    Unverified,
    /// No TLS.
    Plaintext,
}

impl std::fmt::Debug for Tls {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self.0 {
            Mode::PlatformRoots => "Tls::platform_roots()",
            Mode::Roots(_) => "Tls::trust_pem(..)",
            Mode::Unverified => "Tls::unverified()",
            Mode::Plaintext => "Tls::plaintext()",
        })
    }
}

impl Tls {
    /// TLS, verifying the server's certificate against the platform's
    /// trusted roots. This is the default.
    pub fn platform_roots() -> Tls {
        Tls(Mode::PlatformRoots)
    }

    /// TLS, verifying the server's certificate against the CA certificates
    /// in `pem` only, such as the CA a managed Postgres provider publishes
    /// for its servers.
    pub fn trust_pem(pem: &[u8]) -> Result<Tls, Error> {
        let mut roots = RootCertStore::empty();
        for cert in CertificateDer::pem_slice_iter(pem) {
            let cert = cert.map_err(|e| {
                Error::InvalidConnection(format!("the trusted CA PEM does not parse: {e}"))
            })?;
            roots.add(cert).map_err(|e| {
                Error::InvalidConnection(format!("a trusted CA certificate is invalid: {e}"))
            })?;
        }
        if roots.is_empty() {
            return Err(Error::InvalidConnection(
                "the trusted CA PEM holds no certificate".into(),
            ));
        }
        Ok(Tls(Mode::Roots(Arc::new(roots))))
    }

    /// TLS without verifying the server's certificate. The traffic is
    /// encrypted, but the Store cannot tell the server from anyone who
    /// intercepts the connection. Prefer [`Tls::trust_pem`] with the
    /// server's CA.
    pub fn unverified() -> Tls {
        Tls(Mode::Unverified)
    }

    /// No TLS: the Store connects in plain text, password and data
    /// included. Only for a server reached over a network the deployment
    /// trusts, such as a loopback test server.
    pub fn plaintext() -> Tls {
        Tls(Mode::Plaintext)
    }

    /// The connector for a TLS mode, or `None` for plain text.
    pub(crate) fn connector(&self) -> Result<Option<MakeRustlsConnect>, Error> {
        if matches!(self.0, Mode::Plaintext) {
            return Ok(None);
        }
        let provider = provider();
        let builder = ClientConfig::builder_with_provider(provider.clone())
            .with_safe_default_protocol_versions()
            .map_err(|e| Error::InvalidConnection(format!("TLS: {e}")))?;
        let config = match &self.0 {
            Mode::Plaintext => unreachable!("returned above"),
            Mode::PlatformRoots => builder
                .with_root_certificates(platform_roots()?)
                .with_no_client_auth(),
            Mode::Roots(roots) => builder
                .with_root_certificates(roots.clone())
                .with_no_client_auth(),
            Mode::Unverified => builder
                .dangerous()
                .with_custom_certificate_verifier(Arc::new(AnyCertificate(provider)))
                .with_no_client_auth(),
        };
        Ok(Some(MakeRustlsConnect::new(config)))
    }
}

/// The crypto provider every TLS config names. The library never installs a
/// process-wide default provider (ADR-0021).
fn provider() -> Arc<CryptoProvider> {
    Arc::new(rustls::crypto::aws_lc_rs::default_provider())
}

/// The TLS config of the HTTP client that calls the models. It trusts the
/// platform's roots. With none, every TLS handshake fails, and a model on
/// plain HTTP can still be reached.
pub(crate) fn http_tls_config() -> Result<ClientConfig, rustls::Error> {
    Ok(ClientConfig::builder_with_provider(provider())
        .with_safe_default_protocol_versions()?
        .with_root_certificates(load_platform_roots())
        .with_no_client_auth())
}

/// The platform's trusted roots, of which there must be one.
fn platform_roots() -> Result<Arc<RootCertStore>, Error> {
    let roots = load_platform_roots();
    if roots.is_empty() {
        return Err(Error::InvalidConnection(
            "the platform has no trusted root certificates; trust the server's CA with \
             Tls::trust_pem"
                .into(),
        ));
    }
    Ok(roots)
}

/// The platform's trusted roots, loaded once per process.
fn load_platform_roots() -> Arc<RootCertStore> {
    static ROOTS: OnceLock<Arc<RootCertStore>> = OnceLock::new();
    ROOTS
        .get_or_init(|| {
            let mut roots = RootCertStore::empty();
            roots.add_parsable_certificates(rustls_native_certs::load_native_certs().certs);
            Arc::new(roots)
        })
        .clone()
}

/// Accepts any certificate, and still checks that the server holds its key.
#[derive(Debug)]
struct AnyCertificate(Arc<CryptoProvider>);

impl ServerCertVerifier for AnyCertificate {
    fn verify_server_cert(
        &self,
        _end_entity: &CertificateDer<'_>,
        _intermediates: &[CertificateDer<'_>],
        _server_name: &ServerName<'_>,
        _ocsp_response: &[u8],
        _now: UnixTime,
    ) -> Result<ServerCertVerified, rustls::Error> {
        Ok(ServerCertVerified::assertion())
    }

    fn verify_tls12_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls12_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn verify_tls13_signature(
        &self,
        message: &[u8],
        cert: &CertificateDer<'_>,
        dss: &DigitallySignedStruct,
    ) -> Result<HandshakeSignatureValid, rustls::Error> {
        verify_tls13_signature(
            message,
            cert,
            dss,
            &self.0.signature_verification_algorithms,
        )
    }

    fn supported_verify_schemes(&self) -> Vec<SignatureScheme> {
        self.0.signature_verification_algorithms.supported_schemes()
    }
}

/// Which bytes of a key=value string are inside a single-quoted value,
/// where a backslash escapes the next byte.
fn quoted_bytes(bytes: &[u8]) -> Vec<bool> {
    let mut inside = false;
    let mut escaped = false;
    bytes
        .iter()
        .map(|&b| {
            let was = inside;
            if escaped {
                escaped = false;
            } else if inside && b == b'\\' {
                escaped = true;
            } else if b == b'\'' {
                inside = !inside;
            }
            was || inside
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::accept_verify_full;

    /// The pool's defaults (ADR-0016, #62): 10 connections in the core and
    /// the server, 2 in a binding, a 30 s wait, a 10 s connect timeout, the
    /// database's limits (spec #282), and a configuration's `[pool]`
    /// reaching the options as it says.
    #[test]
    fn the_pool_defaults_and_the_configuration_reach_the_options() {
        use std::time::Duration;

        use crate::config::{Config, PoolConfig};

        let core = super::ConnectOptions::default();
        assert_eq!(core.max_connections, 10);
        assert_eq!(core.idle_timeout, None);
        assert_eq!(core.wait_timeout, Duration::from_secs(30));
        assert_eq!(core.connect_timeout, Duration::from_secs(10));

        let pool = PoolConfig::default();
        let binding = pool.binding_options();
        let server = pool.server_options();
        assert_eq!(binding.max_connections, 2);
        assert_eq!(server.max_connections, 10);
        for options in [&binding, &server] {
            assert_eq!(options.idle_timeout, Some(Duration::from_secs(300)));
            assert_eq!(options.wait_timeout, Duration::from_secs(30));
            assert_eq!(options.connect_timeout, Duration::from_secs(10));
            assert_eq!(options.limits.statement, Duration::from_secs(30));
            assert_eq!(options.limits.idle_in_transaction, Duration::from_secs(60));
            assert_eq!(options.limits.connection_check, Duration::from_secs(5));
            assert_eq!(options.limits.long_statement, Duration::ZERO);
        }

        let limits = Config::from_toml(
            "[pool]\nstatement_timeout = 90\nidle_in_transaction_timeout = 120\n\
             connection_check_interval = 2\nlong_statement_timeout = 3600\n",
            [],
        )
        .unwrap()
        .pool;
        for options in [limits.binding_options(), limits.server_options()] {
            assert_eq!(options.limits.statement, Duration::from_secs(90));
            assert_eq!(options.limits.idle_in_transaction, Duration::from_secs(120));
            assert_eq!(options.limits.connection_check, Duration::from_secs(2));
            assert_eq!(options.limits.long_statement, Duration::from_secs(3600));
        }

        let set = Config::from_toml(
            "[pool]\nmax = 7\nidle_timeout = 0\nwait_timeout = 0\nconnect_timeout = 2\n\
             statement_timeout = 0\nidle_in_transaction_timeout = 0\n\
             connection_check_interval = 0\n",
            [],
        )
        .unwrap()
        .pool;
        for options in [set.binding_options(), set.server_options()] {
            assert_eq!(options.max_connections, 7);
            assert_eq!(options.idle_timeout, None);
            assert_eq!(options.wait_timeout, Duration::ZERO);
            assert_eq!(options.connect_timeout, Duration::from_secs(2));
            // A limit of zero sets nothing on a transaction. The long one is
            // set by the calls that use it, never when a transaction begins.
            assert_eq!(options.limits.set_local(), "");
            assert_eq!(options.limits.long_statement, Duration::ZERO);
        }
    }

    /// PostgreSQL counts each limit in an `int` of milliseconds, so it ends a
    /// statement or an idle session at about 24.8 days however long the
    /// limit. The Store holds the limit it sets, because `Conn::answer`
    /// compares the time a statement took or a transaction sat idle with
    /// it: a longer one would read a real timeout as `Error::Database`.
    #[test]
    fn a_limit_longer_than_postgres_counts_is_held_as_the_one_it_sets() {
        use std::time::Duration;

        let most = Duration::from_millis(i32::MAX as u64);
        for limit in [most + Duration::from_nanos(1), Duration::MAX] {
            let options = super::ConnectOptions::default()
                .statement_timeout(limit)
                .idle_in_transaction_timeout(limit)
                .connection_check_interval(limit)
                .long_statement_timeout(limit);
            assert_eq!(options.limits.statement, most, "{limit:?}");
            assert_eq!(options.limits.idle_in_transaction, most, "{limit:?}");
            assert_eq!(options.limits.connection_check, most, "{limit:?}");
            assert_eq!(options.limits.long_statement, most, "{limit:?}");
            assert_eq!(
                options.limits.set_local(),
                "; set local statement_timeout = 2147483647\
                 ; set local idle_in_transaction_session_timeout = 2147483647\
                 ; set local client_connection_check_interval = 2147483647"
            );
        }
        // Up to the most, a limit is held as given.
        let options = super::ConnectOptions::default().statement_timeout(most);
        assert_eq!(options.limits.statement, most);
    }

    #[test]
    fn sslmode_verify_full_reads_as_require_in_a_url_or_a_key_value_string() {
        for (given, read) in [
            (
                "host=db sslmode=verify-full user=u",
                "host=db sslmode=require user=u",
            ),
            ("host=db sslmode = 'verify-full'", "host=db sslmode=require"),
            ("sslmode=verify-full", "sslmode=require"),
            // A quoted value before it ends at its closing quote.
            (
                "host=db application_name='a b' sslmode=verify-full",
                "host=db application_name='a b' sslmode=require",
            ),
            (
                "postgres://u@db/x?sslmode=verify-full",
                "postgres://u@db/x?sslmode=require",
            ),
            (
                "postgresql://u@db/x?application_name=a&sslmode=verify-full&connect_timeout=5",
                "postgresql://u@db/x?application_name=a&sslmode=require&connect_timeout=5",
            ),
        ] {
            let (rewritten, verify_full) = accept_verify_full(given);
            assert_eq!((rewritten.as_ref(), verify_full), (read, true), "{given}");
        }
        for untouched in [
            "host=db sslmode=require",
            "host=db application_name=sslmode=verify-full",
            "host=db application_name='x sslmode=verify-full'",
            "host=db application_name='x sslmode=verify-full y'",
            "host=db application_name='it\\'s sslmode=verify-full'",
            "host=db sslmode=verify-fuller",
            "postgres://db/x?xsslmode=verify-full",
            "postgres://db/x?sslmode=verify-ca",
        ] {
            let (rewritten, verify_full) = accept_verify_full(untouched);
            assert_eq!((rewritten.as_ref(), verify_full), (untouched, false));
        }
    }
}
