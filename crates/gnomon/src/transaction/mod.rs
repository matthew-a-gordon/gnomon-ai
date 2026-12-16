//! A transaction on one pooled connection, and every Store call inside it.
//!
//! [`Caller::transaction`](crate::Caller::transaction) starts one, and each
//! single call on a [`Caller`](crate::Caller) runs in one of its own. The
//! transaction is
//!
//! ```sql
//! begin isolation level read committed;                    -- one round trip
//!   set local role <authenticated | gnomon_worker>;
//!   set local statement_timeout = <ms>;                    -- each limit of
//!   set local idle_in_transaction_session_timeout = <ms>;  -- ConnectOptions
//!   set local client_connection_check_interval = <ms>;     -- that is not 0
//! <set request.jwt.claims locally, then gnomon.call_tenant(<the Tenant or null>)>;
//! <the calls>;
//! commit;
//! ```
//!
//! so a pooled server connection never carries one caller's role or claims
//! into another caller's call. The limits are local too, so they hold behind
//! a transaction-mode pooler, which drops a session's settings. The level is
//! named whatever the server's, database's, role's or connection's default,
//! because the Store's locks and the second look at a full vector need each
//! statement to see what transactions committed before it started, and the
//! write functions refuse a higher level (ADR-0026). Every statement is sent
//! unnamed through `query_typed`, which works on every transaction-mode
//! pooler at its default settings (ADR-0001).

mod columns;
mod edge;
mod episode;
mod gap;
mod graph;
mod kind;
mod node;
mod search;
mod stage;
mod summary;

use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use tokio_postgres::Row;
use tokio_postgres::error::SqlState;
use tokio_postgres::types::{ToSql, Type};

use columns::{ColumnSource, Columns, scalar};

use crate::connect::Limits;
use crate::{DatabaseError, Error, Scope, TenantId, TimeLimit, UnavailableReason};

/// The statement that sets a call's claims and checks its Tenant. The
/// materialized CTE sets the claims before the outer select reads them, so
/// the check adds no round trip.
pub(crate) const CLAIMS: &str = "with claims as materialized (select set_config('request.jwt.claims', $1, true)) \
     select gnomon.call_tenant($2) from claims";

/// The Tenant `gnomon.call_tenant` checked, from the rows of [`CLAIMS`].
pub(crate) fn call_tenant<R: ColumnSource>(rows: &[R]) -> Result<TenantId, Error> {
    scalar(rows, "gnomon.call_tenant").map(TenantId)
}

/// The statement of the schema check: the highest version in the ledger,
/// null when the ledger is empty, and the embedding dimension.
pub(crate) const SCHEMA_CHECK: &str =
    "select (select max(version) from gnomon.schema_version), gnomon.embedding_dimension()";

/// The columns of [`SCHEMA_CHECK`], in the order [`ledger_and_dimension`]
/// reads them.
const SCHEMA_CHECK_COLUMNS: [&str; 2] = ["max(version)", "gnomon.embedding_dimension()"];

/// The ledger's highest version and the embedding dimension, from the row
/// of [`SCHEMA_CHECK`].
pub(crate) fn ledger_and_dimension<R: ColumnSource>(row: &R) -> Result<(Option<i32>, i32), Error> {
    let columns = Columns::new(row, 0, &SCHEMA_CHECK_COLUMNS, "the schema check");
    Ok((columns.get(0)?, columns.get(1)?))
}

/// One connection taken from the Store's pool.
///
/// While a transaction may be open on it, from the moment `begin` is sent
/// until COMMIT or ROLLBACK is answered, dropping it closes the connection
/// instead of returning it to the pool. The server then rolls the
/// transaction back. So a call cancelled at any point, or a transaction
/// dropped without a commit, leaves no role, claims or open transaction on a
/// connection that a later call takes.
pub(crate) struct Conn {
    object: Option<deadpool_postgres::Object>,
    open: bool,
    limits: Limits,
    /// The statement timeout in force, which `answer` compares the time a
    /// statement took with, and the setting to put back before the next
    /// statement after a call that ran under a limit of its own. Shared with
    /// that call's [`OwnLimit`].
    statement: Arc<Mutex<StatementTimeout>>,
    /// When the server last answered a statement on this Conn, which is how
    /// long an open transaction has been idle.
    answered: Mutex<Instant>,
}

impl Conn {
    pub(crate) fn new(object: deadpool_postgres::Object, limits: Limits) -> Conn {
        Conn {
            object: Some(object),
            open: false,
            limits,
            statement: Arc::new(Mutex::new(StatementTimeout {
                in_force: InForce::ordinary(limits.statement),
                put_back: None,
                own_limit: false,
            })),
            answered: Mutex::new(Instant::now()),
        }
    }

    fn client(&self) -> &tokio_postgres::Client {
        self.object.as_ref().expect("held until the Conn drops")
    }

    /// Whether a transaction may be open on the connection.
    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    /// Opens a transaction at READ COMMITTED as `role`, sending `begin` with
    /// the level, `set local role` and the time limits in one round trip
    /// (ADR-0026).
    pub(crate) async fn begin(&mut self, role: &str) -> Result<(), Error> {
        self.open = true;
        let batch = format!(
            "begin isolation level read committed; set local role {role}{}",
            self.limits.set_local()
        );
        // No transaction is open yet, so none was idle.
        self.answer(
            UnavailableReason::Lost,
            false,
            self.client().batch_execute(&batch),
        )
        .await
    }

    /// Runs one unnamed statement, after putting back the statement timeout
    /// a call left switched.
    pub(crate) async fn query(
        &self,
        sql: &str,
        params: &[(&(dyn ToSql + Sync), Type)],
    ) -> Result<Vec<Row>, Error> {
        let put_back = {
            let timeout = self.statement_timeout();
            timeout.put_back.clone().filter(|_| !timeout.own_limit)
        };
        if let Some(setting) = put_back {
            self.send(
                "select pg_catalog.set_config('statement_timeout', $1, true)",
                &[(&setting, Type::TEXT)],
            )
            .await?;
            let mut timeout = self.statement_timeout();
            timeout.in_force = InForce::ordinary(self.limits.statement);
            timeout.put_back = None;
        }
        self.send(sql, params).await
    }

    /// Sends one unnamed statement.
    async fn send(
        &self,
        sql: &str,
        params: &[(&(dyn ToSql + Sync), Type)],
    ) -> Result<Vec<Row>, Error> {
        self.answer(
            UnavailableReason::Lost,
            true,
            self.client().query_typed(sql, params),
        )
        .await
    }

    /// Commits. A connection lost during COMMIT leaves the outcome unknown,
    /// and the error says so. After any failed COMMIT the connection is
    /// closed when this drops.
    pub(crate) async fn commit(&mut self) -> Result<(), Error> {
        // A connection the client already saw close cannot send COMMIT, so
        // that transaction is known not to have committed.
        let sent = !self.client().is_closed();
        let lost = if sent {
            UnavailableReason::LostDuringCommit
        } else {
            UnavailableReason::Lost
        };
        self.answer(lost, true, self.client().batch_execute("commit"))
            .await?;
        self.open = false;
        Ok(())
    }

    /// Rolls back, so the connection can go back to the pool. If this
    /// fails, the connection is closed when this drops.
    pub(crate) async fn rollback(&mut self) -> Result<(), Error> {
        self.answer(
            UnavailableReason::Lost,
            true,
            self.client().batch_execute("rollback"),
        )
        .await?;
        self.open = false;
        Ok(())
    }

    /// The setting of the statement timeout in force, as PostgreSQL gives
    /// it, to put back after a call that switched it.
    async fn statement_timeout_setting(&self) -> Result<String, Error> {
        let rows = self
            .query(
                "select pg_catalog.current_setting('statement_timeout')",
                &[],
            )
            .await?;
        scalar(&rows, "pg_catalog.current_setting")
    }

    /// Starts a call under a statement timeout of its own: until the
    /// [`OwnLimit`] drops, statements run under whatever the call sets, and
    /// after it the next statement first puts `previous` back.
    fn own_limit(&self, previous: String) -> OwnLimit {
        let mut timeout = self.statement_timeout();
        timeout.put_back = Some(previous);
        timeout.own_limit = true;
        OwnLimit(Arc::clone(&self.statement))
    }

    /// Makes `limit` the statement timeout of the statements that follow, in
    /// a call that holds an [`OwnLimit`]. The setting is local to the
    /// transaction, as the ones it began with are. Zero sets no limit, which
    /// also overrides a limit on the login role.
    async fn switch_statement_timeout(&self, limit: Duration) -> Result<(), Error> {
        // From the moment it is sent: a call cancelled before the answer
        // leaves the server to run it.
        self.statement_timeout().in_force = InForce::switched(limit);
        self.send(
            "select pg_catalog.set_config('statement_timeout', $1, true)",
            &[(&Limits::millis(limit).to_string(), Type::TEXT)],
        )
        .await?;
        Ok(())
    }

    fn statement_timeout(&self) -> std::sync::MutexGuard<'_, StatementTimeout> {
        self.statement
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// Waits for a statement's answer and converts its error. `lost` is the
    /// reason of a connection lost under it, and `in_transaction` says that
    /// a transaction was open when it was sent.
    ///
    /// A session PostgreSQL ends for being idle usually closes before the
    /// next statement is sent, so that statement sees only a closed
    /// connection. The Store names the limit when the transaction had been
    /// idle for that long. A COMMIT that was sent stays of unknown outcome.
    async fn answer<T>(
        &self,
        lost: UnavailableReason,
        in_transaction: bool,
        statement: impl Future<Output = Result<T, tokio_postgres::Error>>,
    ) -> Result<T, Error> {
        let sent = Instant::now();
        let idle = sent.duration_since(*self.answered());
        let answer = statement.await;
        let idled_out = in_transaction
            && lost == UnavailableReason::Lost
            && !self.limits.idle_in_transaction.is_zero()
            && idle >= self.limits.idle_in_transaction;
        let error = match answer {
            Ok(value) => {
                *self.answered() = Instant::now();
                return Ok(value);
            }
            Err(e) => e,
        };
        if error.as_db_error().is_some() {
            *self.answered() = Instant::now();
        }
        // No SQLSTATE: the driver saw the connection fail, and the server
        // did not say why.
        let silent = error.code().is_none();
        // A cancel request has the statement timeout's SQLSTATE.
        let in_force = self.statement_timeout().in_force;
        let too_soon = error.code() == Some(&SqlState::QUERY_CANCELED)
            && match in_force {
                InForce::Unknown => false,
                InForce::NoLimit => true,
                InForce::Limit(limit) => sent.elapsed() < limit,
            };
        if too_soon {
            return Err(Error::Database(DatabaseError(error)));
        }
        Err(match Error::from_statement(error, lost) {
            Error::Unavailable { source, .. } if silent && idled_out => Error::Timeout {
                limit: TimeLimit::IdleInTransaction,
                source,
            },
            converted => converted,
        })
    }

    fn answered(&self) -> std::sync::MutexGuard<'_, Instant> {
        self.answered.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// The statement timeout of the statements on a [`Conn`].
struct StatementTimeout {
    in_force: InForce,
    /// The setting to put back before the next statement: that of the
    /// transaction before a call switched it.
    put_back: Option<String>,
    /// Whether the call that switched it is still running, so that its own
    /// statements run under its limit.
    own_limit: bool,
}

/// A call running under a statement timeout of its own, from
/// [`Conn::own_limit`]. When it drops, whether the call returned, failed or
/// was cancelled, the next statement on the connection puts the ordinary
/// limit back.
struct OwnLimit(Arc<Mutex<StatementTimeout>>);

impl Drop for OwnLimit {
    fn drop(&mut self) {
        self.0
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .own_limit = false;
    }
}

/// The statement timeout in force, as far as the Store knows it.
#[derive(Clone, Copy)]
enum InForce {
    /// The login role's or the server's, which the Store did not set.
    Unknown,
    /// None: `statement_timeout` is 0, so only a cancel request ends a
    /// statement with its SQLSTATE.
    NoLimit,
    Limit(Duration),
}

impl InForce {
    /// The ordinary limit, which a transaction begins with: a limit of 0
    /// sets nothing, and leaves the login role's.
    fn ordinary(limit: Duration) -> InForce {
        if limit.is_zero() {
            InForce::Unknown
        } else {
            InForce::Limit(limit)
        }
    }

    /// A limit a call switched to: 0 is set as no limit.
    fn switched(limit: Duration) -> InForce {
        if limit.is_zero() {
            InForce::NoLimit
        } else {
            InForce::Limit(limit)
        }
    }
}

impl Drop for Conn {
    fn drop(&mut self) {
        if self.open
            && let Some(object) = self.object.take()
        {
            // Out of the pool for good: dropping the client closes the
            // connection.
            drop(deadpool_postgres::Object::take(object));
        }
    }
}

/// One transaction of one caller in one Tenant, on a connection of its own
/// from the Store's pool.
///
/// [`Caller::transaction`](crate::Caller::transaction) starts it. Every Store
/// call is a method on it, as on the [`Caller`](crate::Caller), without the
/// Tenant argument, and nothing it writes is saved until
/// [`commit`](Self::commit) succeeds. A stage writes its output and its
/// stage records (ADR-0011) in one transaction:
///
/// ```no_run
/// # async fn stage(store: &gnomon::Store, tenant: gnomon::TenantId,
/// #     hash: &str, embedding: &[f32],
/// #     finish: gnomon::StageWrite) -> Result<(), gnomon::Error> {
/// let scope = gnomon::Scope::new("ingest");
/// let worker = store.as_worker(tenant, scope.clone(), None);
/// let mut tx = worker.transaction(tenant).await?;
/// tx.store_embedding(&scope, hash, embedding).await?;
/// tx.write_stages(&[finish]).await?;
/// tx.commit().await?;
/// # Ok(()) }
/// ```
///
/// - The transaction holds its pooled connection until it commits, rolls
///   back or drops. A single call made on the Store meanwhile takes another
///   connection, so with [`max_connections`](crate::ConnectOptions::max_connections)
///   of them open no other call can start until one is free.
/// - No model call runs while a transaction is open. A stage calls its
///   model first, then opens the transaction that writes the output, so a
///   connection is held only for the short transaction (ADR-0016).
/// - It runs under the time limits of
///   [`ConnectOptions`](crate::ConnectOptions): each statement under the
///   statement timeout, and the time between two statements under the
///   idle-in-transaction timeout. An Erasure runs under the long statement
///   timeout instead, and the calls after it under the statement timeout
///   again. The call that finds a limit reached fails
///   with [`Error::Timeout`], and nothing in the transaction is saved.
/// - Dropping it without a commit saves nothing. The Store closes its
///   connection rather than return it to the pool with a transaction open.
/// - Once a call in it fails, or is cancelled before it returns, Postgres
///   has rolled the transaction back or may have done only part of the
///   call, so [`commit`](Self::commit) rolls back and fails with
///   [`Error::RolledBack`].
/// - Calls in a transaction never run again by themselves. After an
///   [`Error::Conflict`], the whole transaction rolled back and can be run
///   again from the start, by whoever holds it; [`Error::can_run_again`]
///   says when that is possible.
pub struct Transaction {
    conn: Conn,
    tenant: TenantId,
    failed: bool,
}

impl std::fmt::Debug for Transaction {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Transaction")
            .field("tenant", &self.tenant)
            .field("failed", &self.failed)
            .finish_non_exhaustive()
    }
}

impl Transaction {
    pub(crate) fn new(conn: Conn, tenant: TenantId) -> Transaction {
        Transaction {
            conn,
            tenant,
            failed: false,
        }
    }

    /// The transaction's Tenant, as `gnomon.call_tenant` checked it when the
    /// transaction started: the Tenant it was started for, or the default
    /// Tenant in a single-tenant deployment.
    pub fn tenant(&self) -> TenantId {
        self.tenant
    }

    /// Commits everything the transaction's calls wrote.
    ///
    /// It fails with [`Error::RolledBack`], and saves nothing, when a call in
    /// the transaction failed or was cancelled. The Store then closes the
    /// connection instead of sending ROLLBACK, which would wait behind a
    /// cancelled statement the server is still running; the server rolls the
    /// transaction back. It fails with
    /// [`Error::Unavailable`] and
    /// [`UnavailableReason::LostDuringCommit`](crate::UnavailableReason::LostDuringCommit)
    /// when the connection is lost before COMMIT is answered: the
    /// transaction may or may not have committed.
    pub async fn commit(mut self) -> Result<(), Error> {
        if self.failed {
            // Dropping the connection with its transaction open closes it.
            return Err(Error::RolledBack);
        }
        self.conn.commit().await
    }

    /// Rolls the transaction back, saving nothing, and returns its
    /// connection to the pool. After a call in it failed or was cancelled,
    /// the Store closes the connection instead, as [`commit`](Self::commit)
    /// does.
    pub async fn rollback(mut self) -> Result<(), Error> {
        if self.failed {
            return Ok(());
        }
        self.conn.rollback().await
    }

    /// Commits after a call that succeeded, or rolls back after one that
    /// failed and returns its error.
    pub(crate) async fn finish<T>(mut self, done: Result<T, Error>) -> Result<T, Error> {
        match done {
            Ok(value) => self.commit().await.map(|()| value),
            Err(e) => {
                let _ = self.conn.rollback().await;
                Err(e)
            }
        }
    }

    /// Marks the start of a call. Until [`done`](Self::done) the transaction
    /// counts as failed, so a call that returns an error or is cancelled
    /// leaves it failed. Returns what to restore.
    fn call(&mut self) -> bool {
        std::mem::replace(&mut self.failed, true)
    }

    /// Marks the end of a call that succeeded.
    fn done<T>(&mut self, before: bool, value: T) -> Result<T, Error> {
        self.failed = before;
        Ok(value)
    }

    /// Runs one statement, converting its error.
    async fn query(
        &self,
        sql: &str,
        params: &[(&(dyn ToSql + Sync), Type)],
    ) -> Result<Vec<Row>, Error> {
        self.conn.query(sql, params).await
    }

    /// Refuses a call that names another Tenant than the transaction's.
    fn in_tenant(&self, named: Option<TenantId>) -> Result<(), Error> {
        match named {
            Some(t) if t != self.tenant => Err(Error::TenantMismatch(format!(
                "the call names Tenant {t}, but the transaction is in Tenant {}",
                self.tenant
            ))),
            _ => Ok(()),
        }
    }
}

/// Checks on a Scope.
impl Transaction {
    /// Fails unless the caller may write `scope`: [`Error::Forbidden`] for a
    /// Scope it may only read, and [`Error::InvalidWrite`] for one it cannot
    /// see. It runs, as the caller, the Scope check every write function
    /// runs first (`gnomon.check_write_scope`, ADR-0005), which changes
    /// nothing. A call that makes model calls before its first write runs
    /// this first, so a caller that cannot write spends none.
    pub(crate) async fn check_writable(&mut self, scope: &Scope) -> Result<(), Error> {
        let call = self.call();
        self.query(
            "select gnomon.check_write_scope($1, $2)",
            &[(&self.tenant.0, Type::UUID), (&scope.as_str(), Type::TEXT)],
        )
        .await?;
        self.done(call, ())
    }
}

/// Which Tenant's model slots work takes.
impl Transaction {
    /// The Tenant to run this transaction's model calls
    /// [`for_tenant`](crate::model::for_tenant): its own, or none when it is
    /// the default Tenant of a single-tenant deployment, whose calls take no
    /// Tenant's share (#300).
    pub(crate) async fn share_tenant(&mut self) -> Result<Option<TenantId>, Error> {
        let call = self.call();
        let rows = self.query("select gnomon.default_tenant()", &[]).await?;
        let default: Option<uuid::Uuid> = columns::scalar(&rows, "gnomon.default_tenant")?;
        let share = (default != Some(self.tenant.0)).then_some(self.tenant);
        self.done(call, share)
    }
}

/// The statement timeout of a call.
impl Transaction {
    /// Runs `call` with `limit` as the statement timeout. Zero is no limit.
    /// The next statement after it, in the same transaction, first puts
    /// back the one the transaction ran under before, as
    /// [`lock_scope`](Self::lock_scope) does for the lock timeout. It does
    /// so after a call that failed or was cancelled too, because PostgreSQL
    /// may have run the switch and left the transaction open: a call can
    /// fail on a row the Store cannot read, and a cancelled one leaves its
    /// statement running. COMMIT and ROLLBACK put nothing back, so a single
    /// call sends no statement for it: PostgreSQL stops the statement clock
    /// when COMMIT arrives, and ROLLBACK runs none of the call's work. Calls
    /// under a limit of their own do not nest.
    pub(crate) async fn under_statement_timeout<T>(
        &mut self,
        limit: Duration,
        call: impl AsyncFnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        let started = self.call();
        let previous = self.conn.statement_timeout_setting().await?;
        // Before the switch is sent, so that it holds whatever happens next.
        let _own = self.conn.own_limit(previous);
        self.conn.switch_statement_timeout(limit).await?;
        let value = call(self).await?;
        self.done(started, value)
    }

    /// [`under_statement_timeout`](Self::under_statement_timeout) with the
    /// long statement timeout of
    /// [`ConnectOptions`](crate::ConnectOptions::long_statement_timeout), for
    /// a call that may run long: an Erasure.
    pub(crate) async fn under_long_statement_timeout<T>(
        &mut self,
        call: impl AsyncFnOnce(&mut Self) -> Result<T, Error>,
    ) -> Result<T, Error> {
        self.under_statement_timeout(self.conn.limits.long_statement, call)
            .await
    }
}

/// Locks that serialise a read-decide-write section.
impl Transaction {
    /// Takes the Scope's advisory lock for the rest of the transaction, and
    /// waits at most `wait` for it (#32, #23).
    ///
    /// The Pipeline takes it before the lookup that decides whether a
    /// mention names a new Node, so two Episodes in one Scope that mention
    /// the same new name cannot both decide it is new. A write that takes it
    /// takes it first, before any Node lock, so it adds no order to the Node
    /// locks of ADR-0007. Erasure does not take it, and a write inside the
    /// lock queues behind an Erasure like any write: on the Scope's write
    /// lock behind an Erase Scope (ADR-0052), and on the Node locks behind
    /// another Erasure.
    ///
    /// Returns how long the wait took.
    ///
    /// A wait that ends without the lock fails with [`Error::Conflict`]
    /// (SQLSTATE 55P03). The transaction is rolled back, and its holder runs
    /// it again from the start. A `wait` longer than the statement timeout
    /// ([`ConnectOptions::statement_timeout`](crate::ConnectOptions)) ends at
    /// that limit instead, with [`Error::Timeout`].
    pub async fn lock_scope(&mut self, scope: &Scope, wait: Duration) -> Result<Duration, Error> {
        let call = self.call();
        let rows = self
            .query("select pg_catalog.current_setting('lock_timeout')", &[])
            .await?;
        let previous: String = scalar(&rows, "pg_catalog.current_setting")?;
        let millis = i64::try_from(wait.as_millis().max(1)).unwrap_or(i64::MAX);
        let limit = format!("{millis}ms");
        self.query(
            "select pg_catalog.set_config('lock_timeout', $1, true)",
            &[(&limit, Type::TEXT)],
        )
        .await?;
        let key = format!("{}/scope/{}", self.tenant.0, scope.as_str());
        let started = std::time::Instant::now();
        let locked = self
            .conn
            .query(
                "select pg_catalog.pg_advisory_xact_lock(pg_catalog.hashtextextended($1, 0))",
                &[(&key, Type::TEXT)],
            )
            .await;
        let waited = started.elapsed();
        match locked {
            Err(Error::Database(e)) if e.code() == Some(SqlState::LOCK_NOT_AVAILABLE.code()) => {
                return Err(Error::Conflict(e));
            }
            locked => locked?,
        };
        self.query(
            "select pg_catalog.set_config('lock_timeout', $1, true)",
            &[(&previous, Type::TEXT)],
        )
        .await?;
        self.done(call, waited)
    }
}

#[cfg(test)]
mod tests {
    use tokio_postgres::types::Type;

    use super::*;
    use crate::transaction::columns::{FakeRow, assert_refuses, id, unexpected};

    #[test]
    fn the_schema_check_reads_the_version_and_the_dimension() {
        let row = FakeRow::default()
            .with(&Some(5_i32), Type::INT4)
            .with(&1536_i32, Type::INT4);

        assert_eq!(ledger_and_dimension(&row).unwrap(), (Some(5), 1536));
        assert_refuses(
            &row,
            "the schema check",
            &SCHEMA_CHECK_COLUMNS,
            &[0],
            &[],
            ledger_and_dimension,
        );
    }

    #[test]
    fn the_schema_check_reads_an_empty_ledger_as_no_version() {
        let row = FakeRow::default()
            .with(&None::<i32>, Type::INT4)
            .with(&1536_i32, Type::INT4);

        assert_eq!(ledger_and_dimension(&row).unwrap(), (None, 1536));
    }

    #[test]
    fn the_call_tenant_is_the_tenant_the_function_returned() {
        let rows = [FakeRow::default().with(&id(7), Type::UUID)];

        assert_eq!(call_tenant(&rows).unwrap(), TenantId(id(7)));
        assert_eq!(
            unexpected(call_tenant(&[rows[0].clone().nulled(0)])),
            "gnomon.call_tenant, column result: null, which the column cannot hold"
        );
        assert_eq!(
            unexpected(call_tenant::<FakeRow>(&[])),
            "gnomon.call_tenant: it returned no row"
        );
    }
}
