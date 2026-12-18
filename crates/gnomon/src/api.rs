//! The request and response types the surfaces share, and the one error
//! code list (ADR-0017).
//!
//! The Rust API, both bindings, the HTTP API and the MCP tools take and
//! return these types, and the conformance suite replays each case through
//! every surface and compares what comes back. Every type derives
//! [`schemars::JsonSchema`], the derive rmcp uses for tool schemas
//! (schemars 1), so one derive serves the OpenAPI document and the MCP tools.
//! No type derives `utoipa::ToSchema`.
//!
//! Times travel as RFC 3339 strings, because the JSON on every surface is
//! the same text. A Tenant travels as a UUID string and may be left out, as
//! [`TenantId`] arguments may (ADR-0005).
//!
//! A route or tool is named by its operation: [`ADD_EPISODE`], [`CONTEXT`],
//! [`GET_AS_OF`], the Store operations of [`store`] and the Pipeline
//! operations of [`pipeline`]. A new operation adds a name, a request and a
//! response.

mod pipeline;
mod store;

pub use pipeline::*;
pub use store::*;

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use crate::auth::AuthError;
use crate::pipeline::{AddEpisode, ContextRow, Format, Pipeline, PipelineError, StageReport};
use crate::{Caller, EdgeId, Episode, EpisodeId, Error, NodeId, Scope, TenantId};

/// The operation name, and so the HTTP route (`POST /v1/add_episode`) and
/// the MCP tool name, of [`AddEpisodeRequest`].
pub const ADD_EPISODE: &str = "add_episode";

/// The operation name of [`GetAsOfRequest`].
pub const GET_AS_OF: &str = "get_as_of";

/// The operation name of [`ContextRequest`].
pub const CONTEXT: &str = "context";

/// The token budget of a [`ContextRequest`] that names none. The default
/// counter takes 3 bytes of text to a token, so this is about 6 KB of text:
/// room for a page of rows in a model's context without crowding it.
pub const DEFAULT_CONTEXT_MAX_TOKENS: usize = 2000;

/// The rows of a [`ContextRequest`] that names no `limit`, as
/// [`pipeline::ContextRequest::new`](crate::pipeline::ContextRequest::new)
/// has it.
pub const DEFAULT_CONTEXT_LIMIT: usize = 10;

/// Asks for Context: the rows the caller may read that answer a query,
/// within a token budget, as of a valid time and a known time.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a request a consumer builds"
)]
pub struct ContextRequest {
    /// The Tenant to read in. Left out, it is the caller's, or the default
    /// Tenant of a single-tenant deployment when the claims carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<Uuid>,
    /// What the rows should answer, in words.
    pub query: String,
    /// When in the world, as an RFC 3339 time. Left out, it is now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "date-time"))]
    pub valid_at: Option<String>,
    /// According to what gnomon believed at this RFC 3339 time. Left out, it
    /// is the current belief.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "date-time"))]
    pub known_at: Option<String>,
    /// The most rows to return. Left out, it is 10.
    #[serde(default = "default_context_limit")]
    pub limit: usize,
    /// The budget for the text, in tokens. Left out, it is 2000.
    #[serde(default = "default_context_max_tokens")]
    pub max_tokens: usize,
    /// The Nodes the neighbourhood expands from, by ID. Left out, it expands
    /// from the best Node hits.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub center_nodes: Vec<Uuid>,
    /// Whether each row lists the Episodes it was derived from.
    #[serde(default)]
    pub include_citations: bool,
    /// The format of the text. Left out, it is the server's formatter,
    /// which is Markdown unless the deployment replaced it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub format: Option<ContextFormat>,
}

fn default_context_limit() -> usize {
    DEFAULT_CONTEXT_LIMIT
}

fn default_context_max_tokens() -> usize {
    DEFAULT_CONTEXT_MAX_TOKENS
}

/// A built-in format of Context's text.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ContextFormat {
    /// One flat TOON table per Kind.
    Toon,
    /// The rows as a compact JSON array.
    JsonCompact,
    /// One Markdown table per Kind.
    Markdown,
    /// The rows as an indented JSON array.
    JsonPretty,
}

impl From<ContextFormat> for Format {
    fn from(format: ContextFormat) -> Format {
        match format {
            ContextFormat::Toon => Format::Toon,
            ContextFormat::JsonCompact => Format::JsonCompact,
            ContextFormat::Markdown => Format::Markdown,
            ContextFormat::JsonPretty => Format::JsonPretty,
        }
    }
}

/// Context: the rows in rank order, and the same rows as text. MCP returns
/// only the text (ADR-0016).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct ContextResponse {
    /// The rows that fit the budget, in rank order.
    pub rows: Vec<ContextRow>,
    /// The rows as text in the format asked for, holding no others.
    pub text: String,
    /// Whether the query was embedded. When it was not, Search used the text
    /// alone.
    pub embedded: bool,
    /// Whether a reranker ordered the rows.
    pub reranked: bool,
}

/// Stores an Episode and runs the Pipeline's stages on it (ADR-0011).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a request a consumer builds"
)]
pub struct AddEpisodeRequest {
    /// The Tenant to write in. Left out, it is the caller's, or the default
    /// Tenant of a single-tenant deployment when the claims carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<Uuid>,
    /// The Scope of the Episode.
    pub scope: String,
    /// The Episode's text.
    pub content: String,
    /// When the source was produced, as an RFC 3339 time.
    #[schemars(extend("format" = "date-time"))]
    pub reference_time: String,
    /// The rank the consumer gives this Episode, if any. Ranked merge uses it
    /// to choose between values that Episodes state for one property.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<i32>,
    /// The Episode's ID, a UUID. Left out, the call makes one. An ID that
    /// exists with the same content, Scope, Reference time and Authority
    /// resumes at the first unfinished stage, and with other values it fails
    /// with the code `episode_id_reused`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub episode_id: Option<Uuid>,
    /// `false` stores the Episode and returns its ID without running the
    /// stages. Left out, it is `true`.
    #[serde(default = "wait_by_default")]
    pub wait: bool,
    /// Earlier Episodes the model reads as background.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub background: Vec<Uuid>,
}

fn wait_by_default() -> bool {
    true
}

/// The Episode `add_episode` stored, and how each stage stands.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct AddEpisodeResponse {
    /// The Episode's ID.
    pub episode_id: Uuid,
    /// Whether every stage is committed.
    pub complete: bool,
    /// One entry for each stage, in order.
    pub stages: Vec<StageView>,
}

/// One stage's name and standing.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct StageView {
    /// The stage's name, such as `graph`.
    pub stage: String,
    /// How the stage stands.
    pub status: StageState,
}

/// How a stage stands after the call.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum StageState {
    /// This call ran the stage and committed it.
    Written,
    /// An earlier call committed the stage.
    Unchanged,
    /// The stage failed.
    Failed,
    /// The stage has not finished: the call did not wait, or another call
    /// holds it.
    Pending,
}

/// What an As-of read reads.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
#[non_exhaustive]
pub enum AsOfTarget {
    /// An Episode, by ID. `valid_at` does not apply to it.
    Episode {
        /// The Episode's ID.
        id: Uuid,
    },
    /// A Node, by ID: the Version that held at `valid_at`.
    Node {
        /// The Node's ID.
        id: Uuid,
    },
    /// An Edge, by ID: the Version that held at `valid_at`.
    Edge {
        /// The Edge's ID.
        id: Uuid,
    },
}

/// Reads an Episode, a Node or an Edge As-of a valid-at and a known-at
/// instant.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a request a consumer builds"
)]
pub struct GetAsOfRequest {
    /// The Tenant to read in. Left out, it is the caller's, or the default
    /// Tenant of a single-tenant deployment when the claims carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<Uuid>,
    /// What to read.
    pub target: AsOfTarget,
    /// When in the world, as an RFC 3339 time, for a Node or an Edge. Left
    /// out, it is now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "date-time"))]
    pub valid_at: Option<String>,
    /// According to what gnomon believed at this RFC 3339 time. Left out, it
    /// reads the current belief. An Episode recorded after it is not found,
    /// and one retracted after it is not yet retracted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "date-time"))]
    pub known_at: Option<String>,
}

/// The answer of an As-of read. The member that names the target's type is
/// set, or `null` when it did not exist then, held no Version then, or the
/// caller cannot see it. The other two are always `null`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct GetAsOfResponse {
    /// The Episode, when the target is one.
    pub episode: Option<EpisodeView>,
    /// The Node's Version, when the target is a Node.
    pub node: Option<NodeVersionView>,
    /// The Edge's Version, when the target is an Edge.
    pub edge: Option<EdgeVersionView>,
}

/// An Episode as the surfaces show it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct EpisodeView {
    /// The Episode's ID.
    pub id: Uuid,
    /// The Tenant's ID.
    pub tenant: Uuid,
    /// The Episode's Scope.
    pub scope: String,
    /// The Episode's text.
    pub content: String,
    /// When the source was produced, as an RFC 3339 time.
    #[schemars(extend("format" = "date-time"))]
    pub reference_time: String,
    /// The rank the consumer gave this Episode, if any.
    pub authority: Option<i32>,
    /// When gnomon recorded the Episode, as an RFC 3339 time.
    #[schemars(extend("format" = "date-time"))]
    pub recorded_at: String,
    /// Who recorded the Episode, as the deployment's `gnomon.user_id()` named
    /// them, or `null`.
    pub recorded_by: Option<String>,
    /// Set once the Episode is retracted, as of the read.
    pub retracted: Option<RetractedView>,
}

/// When an Episode was retracted, and by whom.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct RetractedView {
    /// When Retract Episode ran, as an RFC 3339 time.
    #[schemars(extend("format" = "date-time"))]
    pub recorded_at: String,
    /// Who ran it, as the deployment's `gnomon.user_id()` named them, or
    /// `null`.
    pub recorded_by: Option<String>,
}

/// The stable string code of every [`ApiError`]. HTTP puts it in the `code`
/// member of the problem details, and a binding puts it on its exception.
/// A code is never renamed or reused: a new error adds one.
///
/// # What a Surface shows
///
/// [`ApiError::public_detail`] decides the text any Surface may show for an
/// error. Four codes get a fixed text, because the text of the error can
/// name a host, a table, a function, a policy or a value from a request:
/// `database` and `invalid_connection` ("the call could not be completed"),
/// `forbidden` (the caller may not make this call) and `conflict` (a
/// concurrent transaction conflicted, nothing was saved and the call can run
/// again). Every other code keeps the text of its error. A Surface that
/// wants the full text of a redacted error keeps it apart from the public
/// one, as the bindings do on `private_detail`, and logs it on purpose.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ErrorCode {
    /// The database's gnomon schema is not at the version this build expects.
    SchemaVersion,
    /// The schema reports an embedding dimension that pgvector cannot store.
    InvalidEmbeddingDimension,
    /// Kind registration refused the definition.
    InvalidKind,
    /// The Kind's name is already registered with another definition.
    KindConflict,
    /// The Store refused a write.
    InvalidWrite,
    /// The call names no Tenant, and the deployment is multi-tenant.
    TenantRequired,
    /// The Tenant the call names is not the one the caller, its token or its
    /// transaction is bound to.
    TenantMismatch,
    /// The connection settings are invalid or contradict each other.
    InvalidConnection,
    /// Another claim took a stage record, or a `maintain` request, that this
    /// call went to finish.
    StageClaimLost,
    /// Row-level security or a missing grant refused the call, or the MCP
    /// endpoint refused the request's Origin (ADR-0019).
    Forbidden,
    /// A concurrent transaction conflicted and nothing was saved. The call can
    /// run again.
    Conflict,
    /// The database or an issuer's keys could not be reached, or a bounded call
    /// did not end within its deadline.
    Unavailable,
    /// A call in a transaction failed or was cancelled, so the whole
    /// transaction rolled back and saved nothing.
    RolledBack,
    /// The database refused or failed the call for a reason no other code
    /// names.
    Database,
    /// An Episode ID that exists with other content, Scope, Reference time
    /// or Authority.
    EpisodeIdReused,
    /// A background Episode of `add_episode` does not exist, or the caller
    /// cannot read it.
    BackgroundUnreadable,
    /// A background Episode is in another Scope than the new Episode.
    BackgroundOtherScope,
    /// More background Episodes were given than the deployment allows.
    TooMuchBackground,
    /// The API cannot read the request, such as a time that is not RFC 3339 or
    /// a `limit` of 0.
    InvalidRequest,
    /// Reserved for a rate limiter; HTTP maps it to 429 (ADR-0017). Only
    /// the server's Surfaces, HTTP and MCP, raise it: the bindings run in
    /// the caller's process and have no limiter.
    RateLimited,
    /// The token is missing or refused: expired, for another audience, signed
    /// with a key or algorithm the issuer does not allow, or from an issuer
    /// that is not configured. HTTP maps it to 401 (ADR-0018). One code
    /// covers every reason, so the response does not tell a caller which
    /// check to get around. Only the server's Surfaces, HTTP and MCP, raise
    /// it: the bindings verify no token.
    Unauthenticated,
}

impl ErrorCode {
    /// Every code, in declaration order.
    pub const ALL: [ErrorCode; 21] = [
        ErrorCode::SchemaVersion,
        ErrorCode::InvalidEmbeddingDimension,
        ErrorCode::InvalidKind,
        ErrorCode::KindConflict,
        ErrorCode::InvalidWrite,
        ErrorCode::TenantRequired,
        ErrorCode::TenantMismatch,
        ErrorCode::InvalidConnection,
        ErrorCode::StageClaimLost,
        ErrorCode::Forbidden,
        ErrorCode::Conflict,
        ErrorCode::Unavailable,
        ErrorCode::RolledBack,
        ErrorCode::Database,
        ErrorCode::EpisodeIdReused,
        ErrorCode::BackgroundUnreadable,
        ErrorCode::BackgroundOtherScope,
        ErrorCode::TooMuchBackground,
        ErrorCode::InvalidRequest,
        ErrorCode::RateLimited,
        ErrorCode::Unauthenticated,
    ];

    /// The fixed text that stands for every error of this code on every
    /// Surface, or `None` where the error shows its own text. The match has
    /// no wildcard, so a new code cannot ship without a decision about what
    /// it shows.
    pub fn fixed_detail(self) -> Option<&'static str> {
        match self {
            ErrorCode::Database | ErrorCode::InvalidConnection => {
                Some("the call could not be completed")
            }
            ErrorCode::Forbidden => Some("the caller may not make this call"),
            ErrorCode::Conflict => Some(
                "a concurrent transaction conflicted and nothing was saved; \
                 the call can run again",
            ),
            ErrorCode::SchemaVersion
            | ErrorCode::InvalidEmbeddingDimension
            | ErrorCode::InvalidKind
            | ErrorCode::KindConflict
            | ErrorCode::InvalidWrite
            | ErrorCode::TenantRequired
            | ErrorCode::TenantMismatch
            | ErrorCode::StageClaimLost
            | ErrorCode::Unavailable
            | ErrorCode::RolledBack
            | ErrorCode::EpisodeIdReused
            | ErrorCode::BackgroundUnreadable
            | ErrorCode::BackgroundOtherScope
            | ErrorCode::TooMuchBackground
            | ErrorCode::InvalidRequest
            | ErrorCode::RateLimited
            | ErrorCode::Unauthenticated => None,
        }
    }

    /// The code as it travels.
    pub fn as_str(self) -> &'static str {
        match self {
            ErrorCode::SchemaVersion => "schema_version",
            ErrorCode::InvalidEmbeddingDimension => "invalid_embedding_dimension",
            ErrorCode::InvalidKind => "invalid_kind",
            ErrorCode::KindConflict => "kind_conflict",
            ErrorCode::InvalidWrite => "invalid_write",
            ErrorCode::TenantRequired => "tenant_required",
            ErrorCode::TenantMismatch => "tenant_mismatch",
            ErrorCode::InvalidConnection => "invalid_connection",
            ErrorCode::StageClaimLost => "stage_claim_lost",
            ErrorCode::Forbidden => "forbidden",
            ErrorCode::Conflict => "conflict",
            ErrorCode::Unavailable => "unavailable",
            ErrorCode::RolledBack => "rolled_back",
            ErrorCode::Database => "database",
            ErrorCode::EpisodeIdReused => "episode_id_reused",
            ErrorCode::BackgroundUnreadable => "background_unreadable",
            ErrorCode::BackgroundOtherScope => "background_other_scope",
            ErrorCode::TooMuchBackground => "too_much_background",
            ErrorCode::InvalidRequest => "invalid_request",
            ErrorCode::RateLimited => "rate_limited",
            ErrorCode::Unauthenticated => "unauthenticated",
        }
    }
}

/// The one error every surface reports: a Store error, a Pipeline refusal
/// of a request, a request the API cannot read, or a rate limit. Each has a
/// stable [`ErrorCode`].
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum ApiError {
    /// A Store call failed.
    #[error(transparent)]
    Store(#[from] Error),
    /// The Episode ID exists with other content, Scope, Reference time or
    /// Authority.
    #[error("Episode {0} exists with different content, Scope, Reference time or Authority")]
    EpisodeIdReused(EpisodeId),
    /// A background Episode does not exist, or the caller cannot read it.
    #[error("background Episode {0} is not readable by the caller")]
    BackgroundUnreadable(EpisodeId),
    /// A background Episode is in another Scope than the new Episode.
    #[error("background Episode {0} is in another Scope than the new Episode")]
    BackgroundOtherScope(EpisodeId),
    /// More background Episodes were given than the deployment allows.
    #[error("{given} background Episodes given, and at most {limit} are allowed")]
    TooMuchBackground {
        /// The most the deployment allows.
        limit: usize,
        /// How many the call gave.
        given: usize,
    },
    /// A request the API cannot read, such as a time that is not RFC 3339.
    #[error("invalid request: {0}")]
    InvalidRequest(String),
    /// A rate limiter refused the call. The core has no limiter: the
    /// server's middleware raises this (ADR-0017), and HTTP maps it to 429
    /// with `Retry-After`. The code is reserved so that enabling a limit
    /// changes no error.
    #[error("rate limited: retry after {retry_after:?}")]
    RateLimited {
        /// How long to wait before the call can run.
        retry_after: std::time::Duration,
    },
    /// The verifier refused the token, or refused a Tenant the token does
    /// not carry (ADR-0018).
    #[error(transparent)]
    Auth(#[from] AuthError),
    /// A bounded call, `maintain`, did not end within its deadline. What it
    /// wrote before is kept, and calling again goes on from there. Its code
    /// is `unavailable`.
    #[error("the call did not end within its deadline of {0:?}; call again to go on")]
    DeadlinePassed(std::time::Duration),
}

impl From<PipelineError> for ApiError {
    fn from(e: PipelineError) -> ApiError {
        match e {
            PipelineError::Store(e) => ApiError::Store(e),
            PipelineError::EpisodeMismatch(id) => ApiError::EpisodeIdReused(id),
            PipelineError::BackgroundUnreadable(id) => ApiError::BackgroundUnreadable(id),
            PipelineError::BackgroundOtherScope(id) => ApiError::BackgroundOtherScope(id),
            PipelineError::TooMuchBackground { limit, given } => {
                ApiError::TooMuchBackground { limit, given }
            }
        }
    }
}

impl ApiError {
    /// The text any Surface may show for this error: the fixed text of its
    /// code where [`ErrorCode::fixed_detail`] has one, and the error's own
    /// text otherwise. The error's own text, from `to_string`, is the
    /// private detail and may name a host, a table or a value from a
    /// request.
    ///
    /// The text of the `unauthenticated` codes is not the server's to keep:
    /// this method keeps the reason, such as which check refused a token,
    /// and the server's gate replaces it with one of two fixed refusal
    /// details before it answers, so a response never names the check that
    /// failed (ADR-0030).
    pub fn public_detail(&self) -> String {
        match self.code().fixed_detail() {
            Some(fixed) => fixed.to_owned(),
            None => self.to_string(),
        }
    }

    /// The stable code of this error. The matches have no wildcard, so a
    /// new variant cannot ship without one.
    pub fn code(&self) -> ErrorCode {
        match self {
            ApiError::Store(e) => e.code(),
            ApiError::EpisodeIdReused(_) => ErrorCode::EpisodeIdReused,
            ApiError::BackgroundUnreadable(_) => ErrorCode::BackgroundUnreadable,
            ApiError::BackgroundOtherScope(_) => ErrorCode::BackgroundOtherScope,
            ApiError::TooMuchBackground { .. } => ErrorCode::TooMuchBackground,
            ApiError::InvalidRequest(_) => ErrorCode::InvalidRequest,
            ApiError::RateLimited { .. } => ErrorCode::RateLimited,
            ApiError::Auth(e) => e.code(),
            ApiError::DeadlinePassed(_) => ErrorCode::Unavailable,
        }
    }
}

impl AuthError {
    /// The stable code of this refusal. A token that cannot be trusted is
    /// `unauthenticated` whatever the reason. A Tenant the token does not
    /// carry has the code the Store gives the same refusal. Keys that cannot
    /// be fetched are the server's trouble, not the caller's, and are
    /// `unavailable`, which a caller may try again.
    pub fn code(&self) -> ErrorCode {
        match self {
            AuthError::TenantMismatch => ErrorCode::TenantMismatch,
            AuthError::KeysUnavailable => ErrorCode::Unavailable,
            AuthError::Malformed
            | AuthError::Algorithm
            | AuthError::UnknownIssuer
            | AuthError::TokenType
            | AuthError::UnknownKey
            | AuthError::Signature
            | AuthError::Expired
            | AuthError::NotYetValid
            | AuthError::Audience
            | AuthError::MissingClaim
            | AuthError::NotForRoute
            | AuthError::Role
            | AuthError::TooLong => ErrorCode::Unauthenticated,
        }
    }
}

impl Error {
    /// The stable code of this Store error.
    pub fn code(&self) -> ErrorCode {
        match self {
            Error::SchemaVersion { .. } => ErrorCode::SchemaVersion,
            Error::InvalidEmbeddingDimension(_) => ErrorCode::InvalidEmbeddingDimension,
            Error::InvalidKind(_) => ErrorCode::InvalidKind,
            Error::KindConflict(_) => ErrorCode::KindConflict,
            Error::InvalidWrite(_) => ErrorCode::InvalidWrite,
            Error::TenantRequired(_) => ErrorCode::TenantRequired,
            Error::TenantMismatch(_) => ErrorCode::TenantMismatch,
            Error::InvalidConnection(_) => ErrorCode::InvalidConnection,
            Error::StageClaimLost(_) => ErrorCode::StageClaimLost,
            Error::Forbidden(_) => ErrorCode::Forbidden,
            Error::Conflict(_) => ErrorCode::Conflict,
            Error::Unavailable { .. } => ErrorCode::Unavailable,
            Error::RolledBack => ErrorCode::RolledBack,
            Error::UnexpectedRow(_) | Error::Timeout { .. } | Error::Database(_) => {
                ErrorCode::Database
            }
        }
    }
}

fn parse_time(what: &str, text: &str) -> Result<Timestamp, ApiError> {
    text.parse()
        .map_err(|e| ApiError::InvalidRequest(format!("{what} is not an RFC 3339 time: {e}")))
}

fn episode_view(e: Episode, known_at: Option<Timestamp>) -> EpisodeView {
    let retracted = e
        .retracted
        .filter(|r| known_at.is_none_or(|k| r.recorded_at <= k))
        .map(|r| RetractedView {
            recorded_at: r.recorded_at.to_string(),
            recorded_by: r.recorded_by,
        });
    EpisodeView {
        id: e.id.0,
        tenant: e.tenant.0,
        scope: e.scope.to_string(),
        content: e.content,
        reference_time: e.reference_time.to_string(),
        authority: e.authority,
        recorded_at: e.recorded_at.to_string(),
        recorded_by: e.recorded_by,
        retracted,
    }
}

fn stage_state(report: &StageReport) -> StageState {
    match report {
        StageReport::Written(_) | StageReport::Sentences(_) | StageReport::Embeddings(_) => {
            StageState::Written
        }
        StageReport::Unchanged => StageState::Unchanged,
        StageReport::Failed(_) => StageState::Failed,
        StageReport::Pending => StageState::Pending,
    }
}

/// Stores an Episode and runs its stages, as `caller`.
pub async fn add_episode(
    pipeline: &Pipeline,
    caller: &Caller<'_>,
    request: &AddEpisodeRequest,
) -> Result<AddEpisodeResponse, ApiError> {
    let mut call = AddEpisode::new(
        Scope::new(request.scope.clone()),
        request.content.clone(),
        parse_time("reference_time", &request.reference_time)?,
    );
    call.tenant = request.tenant.map(TenantId);
    call.id = request.episode_id.map(EpisodeId);
    call.authority = request.authority;
    call.wait = request.wait;
    call.background = request.background.iter().copied().map(EpisodeId).collect();
    let result = pipeline.add_episode(caller, call).await?;
    Ok(AddEpisodeResponse {
        episode_id: result.episode.0,
        complete: result.is_complete(),
        stages: result
            .stages
            .iter()
            .map(|s| StageView {
                stage: s.stage.clone(),
                status: stage_state(&s.report),
            })
            .collect(),
    })
}

/// Reads as of what gnomon believed at `request.known_at`.
pub async fn get_as_of(
    caller: &Caller<'_>,
    request: &GetAsOfRequest,
) -> Result<GetAsOfResponse, ApiError> {
    let tenant = request.tenant.map(TenantId);
    let as_of = store::as_of(request.valid_at.as_deref(), request.known_at.as_deref())?;
    let mut response = GetAsOfResponse {
        episode: None,
        node: None,
        edge: None,
    };
    match request.target {
        AsOfTarget::Episode { id } => {
            let known_at = as_of.known_at;
            response.episode = caller
                .read_episode(tenant, EpisodeId(id))
                .await?
                .filter(|e| known_at.is_none_or(|k| e.recorded_at <= k))
                .map(|e| episode_view(e, known_at));
        }
        AsOfTarget::Node { id } => {
            response.node = caller
                .read_node(tenant, NodeId(id), as_of)
                .await?
                .map(store::node_version_view);
        }
        AsOfTarget::Edge { id } => {
            response.edge = caller
                .read_edge(tenant, EdgeId(id), as_of)
                .await?
                .map(store::edge_version_view);
        }
    }
    Ok(response)
}

/// Context for `request.query`, read as `caller`.
pub async fn context(
    pipeline: &Pipeline,
    caller: &Caller<'_>,
    request: &ContextRequest,
) -> Result<ContextResponse, ApiError> {
    let as_of = store::as_of(request.valid_at.as_deref(), request.known_at.as_deref())?;
    let mut call = crate::pipeline::ContextRequest::new(request.query.clone(), request.max_tokens);
    call.tenant = request.tenant.map(TenantId);
    call.valid_at = Some(as_of.valid_at);
    call.known_at = as_of.known_at;
    call.limit = request.limit;
    call.center_nodes = request.center_nodes.iter().copied().map(NodeId).collect();
    call.include_citations = request.include_citations;
    call.format = request.format.map(Format::from);
    let context = pipeline.context(caller, call).await?;
    Ok(ContextResponse {
        rows: context.rows,
        text: context.text,
        embedded: context.embedded,
        reranked: context.reranked,
    })
}

/// Every operation, in the order the bindings document them: the Pipeline
/// calls first, then the Store calls beside them (ADR-0016).
pub const OPERATIONS: [&str; 18] = [
    ADD_EPISODE,
    MAINTAIN,
    CONTEXT,
    RUN_QUEUE,
    COUNT_DUE,
    GET_AS_OF,
    TRAVERSE,
    SEARCH,
    CITATIONS,
    LIST_NODE_EPISODES,
    RETRACT_EPISODE,
    ERASE_EPISODE,
    ERASE_NODE,
    ERASE_EDGE,
    ERASE_SCOPE,
    REGISTER_KIND,
    READ_KIND,
    KIND_SCHEMAS,
];

/// Puts `tenant` in a request body that leaves its Tenant out: one with no
/// `tenant` key, or a `null` one. A body that names a Tenant keeps it, and
/// a body that is not an object is left for the request type to refuse.
///
/// Every surface fills a left-out Tenant with the caller's own (ADR-0005):
/// the HTTP API with the token's ([`Verified::call_tenant`]), and [`call`]
/// with the claims'. `None` leaves the body as it is, and the Store then
/// takes the default Tenant of a single-tenant deployment or refuses with
/// `tenant_required`.
///
/// [`Verified::call_tenant`]: crate::auth::Verified::call_tenant
pub fn fill_tenant(request: &mut serde_json::Value, tenant: Option<TenantId>) {
    let (Some(tenant), Some(body)) = (tenant, request.as_object_mut()) else {
        return;
    };
    if body.get("tenant").is_none_or(serde_json::Value::is_null) {
        body.insert("tenant".into(), tenant.0.to_string().into());
    }
}

/// Runs the operation named `operation` as `caller`, with `request` as the
/// JSON body its route takes, and returns the JSON body the route returns.
///
/// A surface that carries requests as JSON, such as a binding, calls this
/// in place of matching on the name itself. A body that leaves the Tenant
/// out runs in the Tenant the caller's claims bind
/// ([`Caller::claimed_tenant`]), as it does over HTTP ([`fill_tenant`]). A
/// body the request type refuses, and a name that is not one of
/// [`OPERATIONS`], are [`ApiError::InvalidRequest`], as the server answers
/// them.
pub async fn call(
    pipeline: &Pipeline,
    caller: &Caller<'_>,
    operation: &str,
    mut request: serde_json::Value,
) -> Result<serde_json::Value, ApiError> {
    fill_tenant(&mut request, caller.claimed_tenant());
    macro_rules! run {
        ($f:path, $($before:expr),*) => {{
            let request = serde_json::from_value(request)
                .map_err(|e| ApiError::InvalidRequest(e.to_string()))?;
            serde_json::to_value($f($($before,)* &request).await?)
        }};
    }
    let (p, c) = (pipeline, caller);
    let body = match operation {
        ADD_EPISODE => run!(add_episode, p, c),
        MAINTAIN => run!(maintain, p, c),
        CONTEXT => run!(context, p, c),
        RUN_QUEUE => run!(run_queue, p, c),
        COUNT_DUE => run!(count_due, c),
        GET_AS_OF => run!(get_as_of, c),
        TRAVERSE => run!(traverse, c),
        SEARCH => run!(search, c),
        CITATIONS => run!(citations, c),
        LIST_NODE_EPISODES => run!(list_node_episodes, c),
        RETRACT_EPISODE => run!(retract_episode, c),
        ERASE_EPISODE => run!(erase_episode, c),
        ERASE_NODE => run!(erase_node, c),
        ERASE_EDGE => run!(erase_edge, c),
        ERASE_SCOPE => run!(erase_scope, c),
        REGISTER_KIND => run!(register_kind, c),
        READ_KIND => run!(read_kind, c),
        KIND_SCHEMAS => run!(kind_schemas, c),
        other => {
            return Err(ApiError::InvalidRequest(format!(
                "there is no operation {other}"
            )));
        }
    };
    Ok(body.expect("a response serializes"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::DatabaseError;

    #[test]
    fn a_context_request_needs_only_a_query() {
        let r: ContextRequest = serde_json::from_value(serde_json::json!({"query": "q"})).unwrap();
        assert_eq!((r.limit, r.max_tokens), (10, 2000));
        assert!(!r.include_citations && r.format.is_none() && r.center_nodes.is_empty());
        let schema = serde_json::to_value(schemars::schema_for!(ContextRequest)).unwrap();
        assert_eq!(schema["required"], serde_json::json!(["query"]));
        let format: ContextRequest =
            serde_json::from_value(serde_json::json!({"query": "q", "format": "json_compact"}))
                .unwrap();
        assert_eq!(format.format.map(Format::from), Some(Format::JsonCompact));
    }

    /// A Pipeline whose models are never reached, on a Store that points at
    /// nothing, for calls refused before they read anything.
    async fn unreachable() -> (crate::Store, Pipeline) {
        use crate::model::{ModelClient, ModelFuture, ModelRequest, Models};
        struct Never;
        impl ModelClient for Never {
            fn complete<'a>(&'a self, _: &'a ModelRequest) -> ModelFuture<'a> {
                unreachable!("no model call")
            }
        }
        let never: std::sync::Arc<dyn ModelClient> = std::sync::Arc::new(Never);
        let models = Models::new(never.clone(), never);
        let options = crate::ConnectOptions::default().tls(crate::Tls::plaintext());
        let store = crate::Store::connect("postgres://nobody@127.0.0.1:1/none", &options)
            .await
            .unwrap();
        (
            store,
            Pipeline::new(models, crate::pipeline::Ontology::default()),
        )
    }

    #[tokio::test]
    async fn call_refuses_an_unknown_operation_and_an_unreadable_body() {
        let (store, pipeline) = unreachable().await;
        let caller = store.as_user(serde_json::Map::new());
        let unknown = call(&pipeline, &caller, "drop_tables", serde_json::json!({})).await;
        assert_eq!(unknown.unwrap_err().code(), ErrorCode::InvalidRequest);
        for operation in OPERATIONS {
            let body = serde_json::json!({ "no_such_field": 1 });
            let refused = call(&pipeline, &caller, operation, body).await;
            assert_eq!(
                refused.unwrap_err().code(),
                ErrorCode::InvalidRequest,
                "{operation}"
            );
        }
    }

    /// A left-out or `null` Tenant is filled, and a named one, even one
    /// that is not a UUID, is kept for the request type to judge.
    #[test]
    fn a_left_out_tenant_is_filled_and_a_named_one_kept() {
        use serde_json::json;
        let mine = TenantId(Uuid::from_u128(1));
        let filled = |mut body: serde_json::Value, tenant| {
            fill_tenant(&mut body, tenant);
            body
        };
        let id = "00000000-0000-0000-0000-000000000001";
        assert_eq!(filled(json!({}), Some(mine)), json!({"tenant": id}));
        assert_eq!(
            filled(json!({"tenant": null}), Some(mine)),
            json!({"tenant": id})
        );
        assert_eq!(filled(json!({}), None), json!({}));
        assert_eq!(
            filled(json!({"tenant": "other"}), Some(mine)),
            json!({"tenant": "other"})
        );
        assert_eq!(filled(json!([1]), Some(mine)), json!([1]));
    }

    /// `ErrorCode` is non-exhaustive, so a Surface outside this crate walks
    /// `ALL` in a test to check that it decides each code. A code left out of
    /// `ALL` would pass every one of those tests. The schema is derived from
    /// the type, so it lists every code there is.
    #[test]
    fn all_holds_every_error_code() {
        fn constants(v: &serde_json::Value, into: &mut Vec<String>) {
            match v {
                serde_json::Value::Object(o) => {
                    let one = o.get("const").into_iter();
                    let many = o.get("enum").and_then(|e| e.as_array());
                    into.extend(
                        one.chain(many.into_iter().flatten())
                            .filter_map(|c| c.as_str())
                            .map(str::to_owned),
                    );
                    o.values().for_each(|v| constants(v, into));
                }
                serde_json::Value::Array(a) => a.iter().for_each(|v| constants(v, into)),
                _ => {}
            }
        }
        let schema = serde_json::to_value(schemars::schema_for!(ErrorCode)).unwrap();
        let mut listed = vec![];
        constants(&schema, &mut listed);
        listed.sort_unstable();
        let mut all: Vec<String> = ErrorCode::ALL
            .iter()
            .map(|c| c.as_str().to_owned())
            .collect();
        all.sort_unstable();
        assert_eq!(listed, all);
    }

    /// The codes are a public contract: this list is the literal, so a
    /// rename fails here and not in a consumer.
    #[test]
    fn the_error_codes_are_the_stable_strings() {
        let codes: Vec<&str> = ErrorCode::ALL.iter().map(|c| c.as_str()).collect();
        assert_eq!(
            codes,
            [
                "schema_version",
                "invalid_embedding_dimension",
                "invalid_kind",
                "kind_conflict",
                "invalid_write",
                "tenant_required",
                "tenant_mismatch",
                "invalid_connection",
                "stage_claim_lost",
                "forbidden",
                "conflict",
                "unavailable",
                "rolled_back",
                "database",
                "episode_id_reused",
                "background_unreadable",
                "background_other_scope",
                "too_much_background",
                "invalid_request",
                "rate_limited",
                "unauthenticated",
            ]
        );
    }

    #[test]
    fn serde_writes_the_same_string_as_as_str() {
        for code in ErrorCode::ALL {
            assert_eq!(
                serde_json::to_value(code).unwrap(),
                serde_json::Value::String(code.as_str().into())
            );
        }
    }

    #[test]
    fn errors_have_their_codes() {
        let limited = ApiError::RateLimited {
            retry_after: std::time::Duration::from_secs(3),
        };
        assert_eq!(limited.code().as_str(), "rate_limited");
        let reused: ApiError = PipelineError::EpisodeMismatch(EpisodeId(Uuid::nil())).into();
        assert_eq!(reused.code().as_str(), "episode_id_reused");
        let store: ApiError = Error::RolledBack.into();
        assert_eq!(store.code().as_str(), "rolled_back");
        let unreadable: ApiError = Error::UnexpectedRow("a row".into()).into();
        assert_eq!(unreadable.code().as_str(), "database");
    }

    /// A database error with no text a test cares about: the configuration
    /// error of a connection string that does not parse. Its text is
    /// Postgres client text, which is what a Surface must not show.
    fn a_postgres_error() -> DatabaseError {
        DatabaseError(
            "not a setting"
                .parse::<tokio_postgres::Config>()
                .unwrap_err(),
        )
    }

    /// The code decides what a Surface may show. The table is the literal:
    /// four codes get a fixed text, and each other code gets none, so its
    /// error shows its own text.
    #[test]
    fn four_codes_have_a_fixed_public_detail() {
        let fixed: Vec<(&str, Option<&str>)> = ErrorCode::ALL
            .iter()
            .map(|c| (c.as_str(), c.fixed_detail()))
            .filter(|(_, detail)| detail.is_some())
            .collect();
        assert_eq!(
            fixed,
            [
                (
                    "invalid_connection",
                    Some("the call could not be completed")
                ),
                ("forbidden", Some("the caller may not make this call")),
                (
                    "conflict",
                    Some(
                        "a concurrent transaction conflicted and nothing was saved; \
                         the call can run again"
                    )
                ),
                ("database", Some("the call could not be completed")),
            ]
        );
    }

    #[test]
    fn a_redacted_error_shows_its_fixed_detail_and_keeps_its_text_private() {
        for error in [
            ApiError::Store(Error::Database(a_postgres_error())),
            ApiError::Store(Error::UnexpectedRow(
                "gnomon.read_node, column valid_to_precision::text: no precision is named \"x\""
                    .into(),
            )),
            ApiError::Store(Error::Forbidden(a_postgres_error())),
            ApiError::Store(Error::Conflict(a_postgres_error())),
            ApiError::Store(Error::InvalidConnection(
                "postgres://gnomon:hunter2@db.internal".into(),
            )),
        ] {
            let detail = error.public_detail();
            assert_eq!(Some(detail.as_str()), error.code().fixed_detail());
            assert_ne!(detail, error.to_string());
            assert!(!detail.contains("hunter2") && !detail.contains("db.internal"));
        }
    }

    /// Every other code keeps the text it has, so a message that names the
    /// caller's own Episode ID, a limit or a field stays useful.
    #[test]
    fn every_other_error_keeps_its_text() {
        let id = EpisodeId(Uuid::from_u128(7));
        for error in [
            ApiError::EpisodeIdReused(id),
            ApiError::InvalidRequest("a time is not RFC 3339".into()),
            ApiError::TooMuchBackground { limit: 2, given: 3 },
            ApiError::Store(Error::InvalidKind("no such Kind".into())),
            ApiError::Auth(AuthError::Expired),
        ] {
            assert_eq!(error.public_detail(), error.to_string());
        }
    }

    /// Every refusal of a token is `unauthenticated`, so a caller learns
    /// nothing about which check it failed. A Tenant the token does not carry
    /// keeps the Store's code, and keys that cannot be fetched are
    /// `unavailable`.
    #[test]
    fn a_refused_token_is_unauthenticated_whatever_the_reason() {
        let code = |e: AuthError| ApiError::from(e).code().as_str();
        for refusal in [
            AuthError::Malformed,
            AuthError::Algorithm,
            AuthError::UnknownIssuer,
            AuthError::TokenType,
            AuthError::UnknownKey,
            AuthError::Signature,
            AuthError::Expired,
            AuthError::NotYetValid,
            AuthError::Audience,
            AuthError::MissingClaim,
        ] {
            assert_eq!(code(refusal), "unauthenticated", "{refusal}");
        }
        assert_eq!(code(AuthError::TenantMismatch), "tenant_mismatch");
        assert_eq!(code(AuthError::KeysUnavailable), "unavailable");
    }

    #[test]
    fn the_request_schema_is_a_json_schema_with_the_required_fields() {
        let schema = serde_json::to_value(schemars::schema_for!(AddEpisodeRequest)).unwrap();
        let required = schema["required"].as_array().unwrap();
        for f in ["scope", "content", "reference_time"] {
            assert!(required.iter().any(|r| r == f), "{f} is required");
        }
        assert_eq!(
            schema["properties"]["reference_time"]["format"],
            "date-time"
        );
    }

    /// ADR-0017: one derive serves the OpenAPI document and the MCP tool
    /// schemas, so `utoipa` stays out of the build, and schemars stays at the
    /// major version rmcp uses (1).
    #[test]
    fn the_build_has_schemars_1_and_no_utoipa() {
        let lock = include_str!("../../../Cargo.lock");
        assert!(
            !lock.contains("name = \"utoipa\""),
            "utoipa is in Cargo.lock"
        );
        assert!(
            lock.contains("name = \"schemars\"\nversion = \"1."),
            "schemars 1 is not in Cargo.lock"
        );
        assert!(
            schemars::schema_for!(AddEpisodeRequest)
                .get("$schema")
                .is_some_and(|s| s.as_str().is_some_and(|s| s.contains("2020-12"))),
            "schemars 1 writes JSON Schema 2020-12"
        );
    }

    #[test]
    fn a_request_without_wait_waits() {
        let r: AddEpisodeRequest = serde_json::from_value(serde_json::json!({
            "scope": "s", "content": "c", "reference_time": "2026-01-01T00:00:00Z"
        }))
        .unwrap();
        assert!(r.wait);
    }
}
