//! gnomon's Rust core: the Store API, and the model roles and configuration
//! that the Pipeline is built on.
//!
//! A [`Store`] runs every call as a caller under RLS: [`Store::as_user`] for
//! an end user with verified JWT claims, and [`Store::as_worker`] for
//! background work in one Tenant and Scope. Each call on a [`Caller`] is one
//! transaction on a connection of the Store's pool, and
//! [`Caller::transaction`] starts a [`Transaction`] for several calls that
//! commit together. [`migrations`] lists the files of the schema the Store
//! expects, which a consumer copies into its own migration chain.
//!
//! [`config`] is a deployment's configuration. [`model`] holds the
//! Pipeline's chat model roles and their adapters, [`embed`] its embedder
//! and [`rerank`] its reranker. Its
//! [`RecordedClient`](model::RecordedClient) replays stored replies in
//! tests, and its documentation says how to record them.
//!
//! Times are [`jiff::Timestamp`]s, version 1, stored as `timestamptz` to
//! the microsecond. The Store truncates a time with finer digits toward
//! 2000-01-01 UTC, so a time after it moves down to the microsecond and a time
//! before it moves up. A time the Store returns passes back unchanged.
//! `timestamptz` holds times a `Timestamp` cannot, such as `infinity` and
//! any time after [`jiff::Timestamp::MAX`], 9999-12-30T22:00 UTC. A call that
//! reads one fails with [`Error::Database`].

#![forbid(unsafe_code)]
#![deny(missing_docs)]
// Every public enum, and every struct the Store or the Pipeline returns, is
// `#[non_exhaustive]`, so a variant or a field can be added in a minor release
// (ADR-0032). A struct a consumer builds is an input type: it says so in the
// `reason` of an `expect` on it.
#![deny(clippy::exhaustive_enums, clippy::exhaustive_structs)]

pub mod api;
pub mod auth;
pub mod callback;
pub mod config;
mod connect;
mod edge;
pub mod embed;
mod gap;
mod kind;
mod leiden;
pub mod migrations;
pub mod model;
mod node;
pub mod pipeline;
pub mod rerank;
mod resolution;
mod search;
mod stage;
mod store;
mod summary;
mod tokens;
mod transaction;

use std::fmt;

use jiff::Timestamp;
use tokio_postgres::error::{DbError, SqlState};
use uuid::Uuid;

pub use connect::{
    ConnectOptions, DEFAULT_CONNECT_TIMEOUT, DEFAULT_CONNECTION_CHECK_INTERVAL,
    DEFAULT_IDLE_IN_TRANSACTION_TIMEOUT, DEFAULT_LONG_STATEMENT_TIMEOUT, DEFAULT_MAX_CONNECTIONS,
    DEFAULT_STATEMENT_TIMEOUT, DEFAULT_WAIT_TIMEOUT, Tls,
};
pub use edge::{
    Direction, EdgeId, EdgeVersion, EpisodeErasure, GraphErasure, NewEdge, ScopeEdge, Step,
    Traversal,
};
pub use gap::{Gap, GapCursor, GapFailure, GapKey, GapPage};
pub use kind::{
    DIFFERENT_FROM_KIND, Kind, KindOf, MergeRule, NewKind, ROOT_EDGE_KIND, ROOT_NODE_KIND,
    SAME_AS_KIND,
};
pub use node::{
    AsOf, Bound, BoundChange, BoundOutcome, BoundSide, BoundStatement, Citation, EndOfValidity,
    EpisodeRetraction, NewNode, NodeEpisode, NodeId, NodeVersion, Patch, Precision, Retraction,
    Statement, StatementKind, ValidTime, VersionId, WriteOutcome, WriteStatus,
};
pub use resolution::{FullTextNameMatch, Mention, ResolutionCandidate, VectorNameMatch};
pub use search::{
    BranchRank, SearchHit, SearchRequest, SearchResult, SearchWeights, SignalRank, Versioned,
};
pub use stage::{
    DueCount, MaintainClaim, MaintainOutcome, StageError, StageOutcome, StageRecord, StageStatus,
    StageUsage, StageWrite,
};
pub use store::{Caller, Store};
pub use summary::{
    Community, CommunityId, DerivedCitation, LastingCommunityId, NewCommunity, NewSummary, Summary,
    SummaryId,
};
pub use transaction::Transaction;

/// The release this build belongs to. The crate, the wheels, the npm
/// packages and the server binary share it, because the workspace sets one
/// version (#69).
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// The SQLSTATE Kind registration raises for a definition outside the
/// profile or the Ontology's rules.
pub const INVALID_KIND: &str = "9GK01";

/// The SQLSTATE Kind registration raises for a name already registered with
/// another definition.
pub const KIND_CONFLICT: &str = "9GK02";

/// The SQLSTATE a write raises when it breaks a rule of the Store: no
/// Episode, an empty Valid time, a value its Kind refuses, or a Node or
/// Episode the caller cannot see.
pub const INVALID_WRITE: &str = "9GW01";

/// The SQLSTATE a Store call raises when it names no Tenant in a
/// multi-tenant deployment.
pub const TENANT_REQUIRED: &str = "9GT01";

/// The SQLSTATE a Store call raises when the Tenant it names is not the
/// Tenant the caller's claims bind.
pub const TENANT_MISMATCH: &str = "9GT02";

/// The SQLSTATE a stage write raises when it finishes a stage record that is
/// no longer running at the attempt its claim returned, because another
/// claim took the record after its lease expired.
pub const STAGE_CLAIM_LOST: &str = "9GS01";

/// The SQLSTATE every function a caller can execute that writes or erases
/// raises, before it changes anything, in a transaction at REPEATABLE READ
/// or SERIALIZABLE.
/// The Store opens every transaction at READ COMMITTED, so only a caller of
/// raw SQL meets it. It is not a conflict: running the same transaction
/// again at the same level fails again (ADR-0026).
pub const READ_COMMITTED_REQUIRED: &str = "9GI01";

/// The SQLSTATE `gnomon.add_stage_usage` raises, before it inserts
/// anything, for usage counts its table would refuse: a stage or model name
/// that is not an identifier, a count that is absent or below zero, or a
/// cost below zero. The Pipeline then writes the stage record without its
/// counts. A Store call gets it as [`Error::Database`] (ADR-0032).
pub const USAGE_REJECTED: &str = "9GU01";

/// The unit of isolation: one customer's graph.
///
/// Every Store call takes an `Option<TenantId>`, and a `TenantId` converts
/// into one. A call that passes `None` uses the default Tenant in a
/// single-tenant deployment and fails with [`Error::TenantRequired`] in a
/// multi-tenant one (ADR-0005).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: built from a UUID the caller holds"
)]
pub struct TenantId(pub Uuid);

impl fmt::Display for TenantId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// An opaque key below the Tenant that partitions its graph. gnomon gives it
/// no meaning of its own.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct Scope(String);

impl Scope {
    /// The Scope whose key is `key`.
    pub fn new(key: impl Into<String>) -> Self {
        Self(key.into())
    }

    /// The key.
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for Scope {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// The ID of an Episode, a UUID v7.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: built from a UUID the caller holds"
)]
pub struct EpisodeId(pub Uuid);

impl fmt::Display for EpisodeId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

/// An Episode to record: an immutable source, such as a message or a
/// document, that Versions will be derived from.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it to pass to a call"
)]
pub struct NewEpisode {
    /// `None` names no Tenant: the default Tenant in single-tenant mode.
    pub tenant: Option<TenantId>,
    /// The Scope to record the Episode in.
    pub scope: Scope,
    /// The Episode's text.
    pub content: String,
    /// When the source was produced, not when gnomon recorded it.
    pub reference_time: Timestamp,
    /// The rank the consumer gives this Episode, if any.
    pub authority: Option<i32>,
}

/// A recorded Episode.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Episode {
    /// The Episode's ID.
    pub id: EpisodeId,
    /// The Episode's Tenant.
    pub tenant: TenantId,
    /// The Episode's Scope.
    pub scope: Scope,
    /// The Episode's text.
    pub content: String,
    /// When the source was produced, not when gnomon recorded it.
    pub reference_time: Timestamp,
    /// The rank the consumer gave this Episode, if any.
    pub authority: Option<i32>,
    /// When gnomon recorded the Episode.
    pub recorded_at: Timestamp,
    /// Who recorded the Episode, as the deployment's `gnomon.user_id()`
    /// named them, or `None`. By default it is the end user's `sub` claim,
    /// or the user a worker was given. A person's edit is an Episode of its
    /// own, so a Version, Summary or Community leads to who stated it
    /// through its Citations.
    pub recorded_by: Option<String>,
    /// When the Episode was retracted and by whom, or `None` while it is
    /// not.
    pub retracted: Option<EpisodeRetracted>,
}

/// An Episode's Episode Retraction: when Retract Episode recorded it, and who.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct EpisodeRetracted {
    /// When Retract Episode ran: when its transaction started.
    pub recorded_at: Timestamp,
    /// As the Episode's own `recorded_by`.
    pub recorded_by: Option<String>,
}

/// Why a Store call failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum Error {
    /// The database's `gnomon.schema_version` ledger is not at the version
    /// this build expects, or holds no version, or there is no gnomon schema
    /// at all (`found` is `None` for the last two).
    #[error(
        "the gnomon schema is at version {found:?}, but this build of gnomon expects version \
         {expected}; apply the migration files in crates/gnomon/migrations that the database \
         lacks, in order"
    )]
    SchemaVersion {
        /// The version this build expects.
        expected: i32,
        /// The version the database is at, or `None` when it has no gnomon
        /// schema or its ledger is empty.
        found: Option<i32>,
    },
    /// `gnomon.embedding_dimension()` returned a width pgvector cannot
    /// store, so the line that states it was edited wrongly.
    #[error("the gnomon schema reports embedding dimension {0}, which is not 1 to 16000")]
    InvalidEmbeddingDimension(i32),
    /// Kind registration refused the definition: a keyword outside the JSON
    /// Schema profile, an unknown parent or endpoint Kind, or another rule of
    /// the Ontology. The message says which.
    #[error("invalid Kind: {0}")]
    InvalidKind(String),
    /// The Kind's name is already registered in the Tenant with another
    /// definition.
    #[error("Kind conflict: {0}")]
    KindConflict(String),
    /// The Store refused a write: it cites no Episode, its Valid time is
    /// empty, a value does not satisfy the Kind of the Node or Edge, an Edge
    /// Kind does not allow an endpoint's Kind, a Node, Edge or Episode is not
    /// visible to the caller, or a retry is due after
    /// [`jiff::Timestamp::MAX`]. The message says which.
    #[error("invalid write: {0}")]
    InvalidWrite(String),
    /// The call named no Tenant, and the deployment is multi-tenant, so it
    /// does not fall back to the default Tenant.
    #[error("Tenant required: {0}")]
    TenantRequired(String),
    /// The Tenant the call named is not the Tenant the caller's claims
    /// bind, or the claims bind none, or, in a [`Transaction`], not the
    /// transaction's Tenant. The message names both.
    #[error("Tenant mismatch: {0}")]
    TenantMismatch(String),
    /// The connection settings are invalid or contradict each other, such
    /// as a trusted CA PEM that does not parse, a connection string that does
    /// not parse, or one whose `sslmode` contradicts the Store's [`Tls`]
    /// setting.
    #[error("invalid connection settings: {0}")]
    InvalidConnection(String),
    /// A stage write finished a record that another claim has taken since
    /// this caller's lease expired, so the call's transaction rolled back,
    /// the stage's output with it. The message names the record.
    #[error("stage claim lost: {0}")]
    StageClaimLost(String),
    /// The caller lacks a privilege the call needs: Postgres raised
    /// `insufficient_privilege` (SQLSTATE 42501). A write to a Scope the
    /// caller may read and not write, a row RLS refuses, and a function the
    /// deployment has not granted, such as Erasure, arrive here.
    /// [`sqlstate`](Self::sqlstate) returns 42501.
    #[error("forbidden: {}", .0.message_or_text())]
    Forbidden(#[source] DatabaseError),
    /// A concurrent transaction conflicted with this one: Postgres raised a
    /// serialization failure (40001) or a deadlock (40P01), and rolled this
    /// transaction back, so it saved nothing. A gnomon function raises 40001
    /// itself when the other transaction deleted or took a full vector this
    /// one uses, and committed first (ADR-0032). A single call on a
    /// [`Caller`] has already run again before it returns this. Whoever
    /// holds a [`Transaction`] runs the whole transaction again themselves;
    /// [`can_run_again`](Self::can_run_again) is true.
    #[error(
        "a concurrent transaction conflicted with this one, which rolled back and saved \
         nothing; run the transaction again: {}",
        .0.message_or_text()
    )]
    Conflict(#[source] DatabaseError),
    /// The Store could not reach the database: no free connection within
    /// the wait timeout, no connection could be opened, or the connection
    /// was lost. `reason` says which, and `source` is the cause, such as the
    /// pool's timeout, the refused TLS certificate or the I/O error.
    #[error("{}", reason.message())]
    Unavailable {
        /// Why it could not be reached.
        reason: UnavailableReason,
        /// The cause.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// The database ended a statement, or the session, at one of the time
    /// limits of a transaction, and the transaction saved nothing. `limit`
    /// says which. Each limit is the one [`ConnectOptions`] sets, or the
    /// login role's own where the options set none.
    /// [`sqlstate`](Self::sqlstate) returns the limit's SQLSTATE.
    ///
    /// PostgreSQL ends a statement with the same SQLSTATE, `57014`, whether
    /// a cancel request or the statement timeout ended it. A statement that ended
    /// sooner than the Store's statement timeout is [`Error::Database`]
    /// instead. With no statement timeout in the options, a cancel request
    /// arrives here too. For an Erasure the statement timeout is the long
    /// one ([`ConnectOptions::long_statement_timeout`]). Its default, 0,
    /// leaves no limit in force at all, so a cancel request there is
    /// [`Error::Database`].
    #[error("{}", limit.message())]
    Timeout {
        /// The limit it reached.
        limit: TimeLimit,
        /// The cause.
        #[source]
        source: Box<dyn std::error::Error + Send + Sync>,
    },
    /// [`Transaction::commit`] found that a call in the transaction failed
    /// or was cancelled, so it rolled the transaction back. Nothing in it
    /// was saved. Postgres answers a COMMIT of a failed transaction by
    /// rolling it back without an error, so the Store reports it here.
    #[error(
        "the transaction rolled back and saved nothing, because a call in it failed or was \
         cancelled"
    )]
    RolledBack,
    /// The Store got a row it cannot read: a column missing or of the wrong
    /// type, a null where the column holds none, or a name outside an enum's
    /// values, such as an unknown merge rule. A gnomon function replaced by
    /// hand, or one from another version of the migrations, returns such a
    /// row, or none where the function returns one. The message names the
    /// function or table, and the column when there is a row. It is the `database`
    /// [`ErrorCode`](api::ErrorCode), and running the call again gets the
    /// same row.
    #[error("the Store cannot read a row: {0}")]
    UnexpectedRow(String),
    /// Postgres refused or failed the call for any other reason, such as a
    /// check violation, an invalid argument (SQLSTATE 22023), usage counts
    /// the Store refused ([`USAGE_REJECTED`]) or a transaction above READ
    /// COMMITTED ([`READ_COMMITTED_REQUIRED`]). A call that
    /// reads a time outside the range of a [`jiff::Timestamp`] fails with
    /// this too, and [`sqlstate`](Self::sqlstate) then returns `None`.
    #[error(transparent)]
    Database(DatabaseError),
}

/// How Postgres, or the driver, failed a call: what [`Error::Forbidden`],
/// [`Error::Conflict`] and [`Error::Database`] hold. No signature of it names
/// a type of the driver, so a new version of the driver breaks no caller
/// (ADR-0032). It displays as the driver's error does, and its
/// [`source`](std::error::Error::source) is that error.
#[derive(Debug)]
pub struct DatabaseError(tokio_postgres::Error);

impl DatabaseError {
    /// The SQLSTATE, such as `42501`, or `None` when Postgres returned none:
    /// the driver failed the call itself, as on a value it cannot read.
    pub fn code(&self) -> Option<&str> {
        self.0.code().map(SqlState::code)
    }

    /// Postgres's message, without its severity, detail and hint, or `None`
    /// when the failure is the driver's own.
    pub fn message(&self) -> Option<&str> {
        self.0.as_db_error().map(DbError::message)
    }

    /// Postgres's message, or the driver's account of its own failure.
    fn message_or_text(&self) -> String {
        self.message()
            .map_or_else(|| self.to_string(), str::to_owned)
    }

    /// A `DatabaseError` for a test that has no database to fail a call: the
    /// driver's refusal of a connection setting named `setting`, which it
    /// does not know. It carries no SQLSTATE and no message.
    #[cfg(feature = "test-util")]
    pub fn unknown_setting(setting: &str) -> DatabaseError {
        DatabaseError(
            format!("{setting}=1")
                .parse::<tokio_postgres::Config>()
                .expect_err("the driver knows no such setting"),
        )
    }
}

impl fmt::Display for DatabaseError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.0.fmt(f)
    }
}

impl std::error::Error for DatabaseError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        Some(&self.0)
    }
}

/// The time limit a transaction reached, in [`Error::Timeout`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum TimeLimit {
    /// A statement ran past the statement timeout
    /// ([`ConnectOptions::statement_timeout`]), and was cancelled.
    Statement,
    /// The transaction sat idle past the idle-in-transaction timeout
    /// ([`ConnectOptions::idle_in_transaction_timeout`]), and the database
    /// ended its session.
    IdleInTransaction,
}

impl TimeLimit {
    fn message(self) -> &'static str {
        match self {
            TimeLimit::Statement => {
                "the database cancelled a statement, at the statement timeout or on a cancel \
                 request, and the transaction saved nothing"
            }
            TimeLimit::IdleInTransaction => {
                "the database ended the session because its transaction was idle past the \
                 idle-in-transaction timeout, and the transaction saved nothing"
            }
        }
    }

    /// The SQLSTATE PostgreSQL gives the limit.
    fn sqlstate(self) -> &'static str {
        match self {
            TimeLimit::Statement => SqlState::QUERY_CANCELED.code(),
            TimeLimit::IdleInTransaction => SqlState::IDLE_IN_TRANSACTION_SESSION_TIMEOUT.code(),
        }
    }
}

/// Why the Store could not reach the database, in [`Error::Unavailable`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum UnavailableReason {
    /// Every connection of the pool was in use for the whole wait timeout
    /// ([`ConnectOptions::wait_timeout`]). Nothing was sent.
    PoolTimeout,
    /// A new connection could not be opened: the server could not be
    /// reached, refused the login, failed the TLS handshake, or did not
    /// finish all of that within [`ConnectOptions::connect_timeout`].
    /// Nothing was sent.
    Connect,
    /// The connection was lost before COMMIT was sent. The transaction did
    /// not commit, so nothing was saved.
    Lost,
    /// The connection was lost after COMMIT was sent and before it was
    /// answered. Whether the transaction committed is unknown, and nothing
    /// runs again automatically.
    LostDuringCommit,
}

impl UnavailableReason {
    fn message(self) -> &'static str {
        match self {
            UnavailableReason::PoolTimeout => {
                "the database is unavailable: no connection was free within the wait timeout"
            }
            UnavailableReason::Connect => {
                "the database is unavailable: a connection could not be opened"
            }
            UnavailableReason::Lost => {
                "the database is unavailable: the connection was lost, and the transaction saved \
                 nothing"
            }
            UnavailableReason::LostDuringCommit => {
                "the connection was lost during COMMIT, so whether the transaction committed is \
                 unknown; nothing ran again"
            }
        }
    }
}

impl Error {
    /// The SQLSTATE Postgres returned, such as `42501`, if this is a database
    /// error or a refused connection that carries one. A
    /// [`Timeout`](Error::Timeout) has the SQLSTATE of its limit, also when
    /// the session closed before the Store could read it.
    pub fn sqlstate(&self) -> Option<&str> {
        match self {
            Error::Database(e) | Error::Forbidden(e) | Error::Conflict(e) => e.code(),
            Error::Timeout { limit, .. } => Some(limit.sqlstate()),
            Error::Unavailable { source, .. } => match source.downcast_ref::<DatabaseError>() {
                Some(e) => e.code(),
                None => source
                    .downcast_ref::<tokio_postgres::Error>()
                    .and_then(tokio_postgres::Error::code)
                    .map(SqlState::code),
            },
            Error::SchemaVersion { .. }
            | Error::InvalidEmbeddingDimension(_)
            | Error::InvalidConnection(_)
            | Error::InvalidKind(_)
            | Error::KindConflict(_)
            | Error::InvalidWrite(_)
            | Error::TenantRequired(_)
            | Error::TenantMismatch(_)
            | Error::StageClaimLost(_)
            | Error::RolledBack
            | Error::UnexpectedRow(_) => None,
        }
    }

    /// Whether the call or the transaction saved nothing and running it
    /// again as it was can succeed: after a [`Conflict`](Error::Conflict),
    /// after a [`Timeout`](Error::Timeout) of an idle transaction, and after
    /// an [`Unavailable`](Error::Unavailable) because no connection was free
    /// or the connection was lost before COMMIT.
    ///
    /// It is false after the connection was lost during COMMIT, because the
    /// first run may have committed, and after a connection could not be
    /// opened, because a refused login or certificate fails the same way
    /// every time.
    pub fn can_run_again(&self) -> bool {
        match self {
            Error::Conflict(_) => true,
            Error::Timeout { limit, .. } => *limit == TimeLimit::IdleInTransaction,
            Error::Unavailable { reason, .. } => matches!(
                reason,
                UnavailableReason::PoolTimeout | UnavailableReason::Lost
            ),
            _ => false,
        }
    }

    /// Whether a concurrent transaction conflicted with this one.
    pub(crate) fn is_conflict(&self) -> bool {
        matches!(self, Error::Conflict(_))
    }

    /// Whether the Store refused the usage counts of a stage record, by its
    /// SQLSTATE alone ([`USAGE_REJECTED`]). The Pipeline then writes the
    /// record without them. No other error says anything of the counts.
    pub(crate) fn is_usage_rejection(&self) -> bool {
        self.sqlstate() == Some(USAGE_REJECTED)
    }

    /// Whether the connection was lost under the call.
    pub(crate) fn is_lost_connection(&self) -> bool {
        matches!(
            self,
            Error::Unavailable {
                reason: UnavailableReason::Lost | UnavailableReason::LostDuringCommit,
                ..
            }
        )
    }

    /// An error of the driver from anywhere but COMMIT. It is no `From` impl,
    /// which would put the driver's type in the public API.
    pub(crate) fn from_driver(e: tokio_postgres::Error) -> Error {
        Error::from_statement(e, UnavailableReason::Lost)
    }

    /// The one conversion every statement's error goes through, COMMIT's
    /// included: a lost connection becomes `Unavailable` with the reason
    /// `lost` (`LostDuringCommit` for a COMMIT that was sent), and a time
    /// limit, a refused privilege, a conflict and the SQLSTATEs the Store's functions raise
    /// for a refused Kind, write or Tenant each become their variant. It
    /// reads the SQLSTATE alone, and never a constraint, table or schema
    /// name (ADR-0032).
    pub(crate) fn from_statement(e: tokio_postgres::Error, lost: UnavailableReason) -> Error {
        if is_lost(&e) {
            return Error::Unavailable {
                reason: lost,
                source: Box::new(e),
            };
        }
        let message = e.as_db_error().map(|d| d.message().to_owned());
        let code = e.code().cloned();
        match (code.as_ref().and_then(|c| own_sqlstate(c.code())), message) {
            (Some(OwnSqlState::InvalidKind), Some(m)) => Error::InvalidKind(m),
            (Some(OwnSqlState::KindConflict), Some(m)) => Error::KindConflict(m),
            (Some(OwnSqlState::InvalidWrite), Some(m)) => Error::InvalidWrite(m),
            (Some(OwnSqlState::TenantRequired), Some(m)) => Error::TenantRequired(m),
            (Some(OwnSqlState::TenantMismatch), Some(m)) => Error::TenantMismatch(m),
            (Some(OwnSqlState::StageClaimLost), Some(m)) => Error::StageClaimLost(m),
            _ if code == Some(SqlState::INSUFFICIENT_PRIVILEGE) => {
                Error::Forbidden(DatabaseError(e))
            }
            _ if code == Some(SqlState::T_R_SERIALIZATION_FAILURE)
                || code == Some(SqlState::T_R_DEADLOCK_DETECTED) =>
            {
                Error::Conflict(DatabaseError(e))
            }
            _ => match code.as_ref().and_then(time_limit) {
                Some(limit) => Error::Timeout {
                    limit,
                    source: Box::new(DatabaseError(e)),
                },
                None => Error::Database(DatabaseError(e)),
            },
        }
    }
}

/// The time limit a SQLSTATE says a transaction reached, if it says one.
fn time_limit(code: &SqlState) -> Option<TimeLimit> {
    [TimeLimit::Statement, TimeLimit::IdleInTransaction]
        .into_iter()
        .find(|limit| limit.sqlstate() == code.code())
}

/// What [`Error::from_statement`] makes of a SQLSTATE in gnomon's own class.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum OwnSqlState {
    InvalidKind,
    KindConflict,
    InvalidWrite,
    TenantRequired,
    TenantMismatch,
    StageClaimLost,
    /// Passed through as [`Error::Database`], with its SQLSTATE, on purpose.
    PassedThrough,
}

/// The branch [`Error::from_statement`] takes for one of gnomon's own
/// SQLSTATEs, or `None` for any other code.
fn own_sqlstate(code: &str) -> Option<OwnSqlState> {
    match code {
        INVALID_KIND => Some(OwnSqlState::InvalidKind),
        KIND_CONFLICT => Some(OwnSqlState::KindConflict),
        INVALID_WRITE => Some(OwnSqlState::InvalidWrite),
        TENANT_REQUIRED => Some(OwnSqlState::TenantRequired),
        TENANT_MISMATCH => Some(OwnSqlState::TenantMismatch),
        STAGE_CLAIM_LOST => Some(OwnSqlState::StageClaimLost),
        // A caller never meets it through the Store (ADR-0026).
        READ_COMMITTED_REQUIRED => Some(OwnSqlState::PassedThrough),
        // `Error::InvalidWrite` carries no SQLSTATE, so the Pipeline could
        // not tell a refused count from another refused write (ADR-0032).
        USAGE_REJECTED => Some(OwnSqlState::PassedThrough),
        _ => None,
    }
}

/// Whether an error means the connection is gone: the client saw it close,
/// an I/O error broke it, or the server ended the session (a connection
/// exception, class 08, or an operator or crash shutdown, 57P01 to 57P03).
fn is_lost(e: &tokio_postgres::Error) -> bool {
    if e.is_closed() {
        return true;
    }
    if let Some(code) = e.code() {
        // Class 08 has no single SqlState constant to compare with.
        return code.code().starts_with("08")
            || *code == SqlState::ADMIN_SHUTDOWN
            || *code == SqlState::CRASH_SHUTDOWN
            || *code == SqlState::CANNOT_CONNECT_NOW;
    }
    std::error::Error::source(e).is_some_and(|s| s.is::<std::io::Error>())
}

#[cfg(test)]
mod tests {
    use uuid::Uuid;

    use super::*;

    /// Each ID displays as its bare UUID, and a Scope as its key, as an error
    /// message or a log line writes them.
    #[test]
    fn an_id_displays_as_its_uuid_and_a_scope_as_its_key() {
        let id = Uuid::new_v4();
        let bare = id.to_string();
        assert_eq!(TenantId(id).to_string(), bare);
        assert_eq!(EpisodeId(id).to_string(), bare);
        assert_eq!(NodeId(id).to_string(), bare);
        assert_eq!(VersionId(id).to_string(), bare);
        assert_eq!(EdgeId(id).to_string(), bare);
        assert_eq!(Scope::new("support").to_string(), "support");
    }

    /// A failure the driver made itself, such as a value it cannot read, has
    /// no SQLSTATE and no message of Postgres's, and shows the driver's own
    /// text. Its source is still the driver's error. An error that is not
    /// from the database has no SQLSTATE at all.
    #[test]
    fn a_failure_with_no_sqlstate_shows_the_drivers_text_and_has_no_code() {
        let driver = || {
            "not a setting"
                .parse::<tokio_postgres::Config>()
                .unwrap_err()
        };
        let text = driver().to_string();
        let cause = DatabaseError(driver());
        assert_eq!((cause.code(), cause.message()), (None, None));
        assert_eq!(cause.to_string(), text);
        assert!(
            std::error::Error::source(&cause)
                .expect("the driver's error")
                .is::<tokio_postgres::Error>()
        );
        for (error, shown) in [
            (Error::Database(DatabaseError(driver())), text.clone()),
            (
                Error::Forbidden(DatabaseError(driver())),
                format!("forbidden: {text}"),
            ),
            (
                Error::Unavailable {
                    reason: UnavailableReason::Connect,
                    source: Box::new(driver()),
                },
                UnavailableReason::Connect.message().to_owned(),
            ),
            (
                Error::Unavailable {
                    reason: UnavailableReason::PoolTimeout,
                    source: "no connection".into(),
                },
                UnavailableReason::PoolTimeout.message().to_owned(),
            ),
            (
                Error::InvalidWrite("why".into()),
                "invalid write: why".into(),
            ),
            (Error::RolledBack, Error::RolledBack.to_string()),
        ] {
            assert_eq!(error.sqlstate(), None, "{error:?}");
            assert_eq!(error.to_string(), shown, "{error:?}");
        }
    }

    /// The standard SQLSTATEs the migration files may raise by hand, by
    /// condition name and code. Anything else they raise is in gnomon's own
    /// class. Rust treats 40001 as a conflict and 42501 as a refused
    /// privilege. 22023 is an invalid argument, which reaches a caller as
    /// `Error::Database`.
    const STANDARD_SQLSTATES: [(&str, &str); 3] = [
        ("serialization_failure", "40001"),
        ("insufficient_privilege", "42501"),
        ("invalid_parameter_value", "22023"),
    ];

    /// Every `errcode = '...'` literal in the migration files, with the
    /// file that raises it. A file that names a code in another form, which
    /// the scan would miss, fails the test: `errcode` spelt another way, or
    /// PL/pgSQL's `raise sqlstate '...'`.
    fn raised_sqlstates() -> Vec<(&'static str, &'static str)> {
        let mut raised = vec![];
        for m in crate::migrations::MIGRATIONS {
            let lower = m.sql.to_lowercase();
            assert_eq!(
                lower.matches("errcode").count(),
                m.sql.matches("errcode = '").count(),
                "{} names an errcode in a form other than errcode = '...'",
                m.name
            );
            assert!(
                !lower.contains("sqlstate '"),
                "{} raises a sqlstate '...' the scan does not read",
                m.name
            );
            let mut rest = m.sql;
            while let Some(at) = rest.find("errcode = '") {
                rest = &rest[at + "errcode = '".len()..];
                let end = rest.find('\'').expect("an errcode literal is closed");
                raised.push((m.name, &rest[..end]));
                rest = &rest[end..];
            }
        }
        raised
    }

    /// The value of every `pub const` of this file that holds a SQLSTATE: a
    /// string of five upper-case letters and digits.
    fn sqlstate_constants() -> Vec<&'static str> {
        include_str!("lib.rs")
            .lines()
            .filter(|l| l.starts_with("pub const ") && l.contains(": &str = \""))
            .filter_map(|l| l.split('"').nth(1))
            .filter(|v| {
                v.len() == 5
                    && v.bytes()
                        .all(|b| b.is_ascii_uppercase() || b.is_ascii_digit())
            })
            .collect()
    }

    /// The SQL and the Rust agree on gnomon's SQLSTATEs (ADR-0032). Every
    /// code a migration file raises is in class 9G or a standard code on the
    /// list, every 9G code has a `pub const` and a branch of
    /// `Error::from_statement`, and every `pub const` is raised somewhere.
    #[test]
    fn every_sqlstate_the_sql_raises_is_gnomons_own_and_mapped_or_an_allowed_standard_one() {
        let raised = raised_sqlstates();
        let constants = sqlstate_constants();
        assert!(raised.len() > 100, "{raised:?}");
        assert_eq!(constants.len(), 8, "{constants:?}");
        for (file, code) in &raised {
            if code.starts_with("9G") {
                assert!(
                    constants.contains(code),
                    "{file} raises {code}, which no pub const names"
                );
                assert!(
                    own_sqlstate(code).is_some(),
                    "{file} raises {code}, which Error::from_statement does not map"
                );
            } else {
                assert!(
                    STANDARD_SQLSTATES
                        .iter()
                        .any(|(name, value)| code == name || code == value),
                    "{file} raises {code}, which is neither in class 9G nor an allowed \
                     standard code"
                );
            }
        }
        for constant in &constants {
            assert!(
                constant.starts_with("9G"),
                "{constant} is outside gnomon's class"
            );
            assert!(
                raised.iter().any(|(_, code)| code == constant),
                "no migration file raises {constant}"
            );
            assert!(own_sqlstate(constant).is_some(), "{constant} is not mapped");
        }
    }
}
