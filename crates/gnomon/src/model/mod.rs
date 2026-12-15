//! The Pipeline's chat model roles (ADR-0001, #23).
//!
//! The Pipeline makes every chat call through [`Models`], which picks the
//! role a [`Call`] uses and sends a [`ModelRequest`] to that role's
//! [`ModelClient`]. [`RecordedClient`] replays stored replies in tests.

mod anthropic;
mod backoff;
mod call;
pub(crate) mod deadline;
pub(crate) mod http;
mod openai;
mod recorded;
mod schema;
mod tenant;

use std::fmt;
use std::pin::Pin;
use std::time::Duration;

use serde::{Deserialize, Serialize};
use serde_json::Value;

pub(crate) use call::Retries;
pub use call::{AttemptBudget, Call, ChatRequest, Models, UsageMeter};
pub use http::HttpError;
pub use recorded::{RECORD_FLAG, RecordedClient};
pub use tenant::{for_tenant, work_tenant};

/// A chat model role. A deployment configures a model for each.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum ModelRole {
    /// The stronger model, for judgement.
    Main,
    /// The cheaper model, for work that needs less of it.
    Small,
}

impl fmt::Display for ModelRole {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            ModelRole::Main => "main",
            ModelRole::Small => "small",
        })
    }
}

/// Who wrote a [`Message`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Author {
    /// The Pipeline.
    User,
    /// The model.
    Assistant,
}

/// One turn of a [`ModelRequest`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it to call a ModelClient"
)]
pub struct Message {
    /// Who wrote the turn.
    pub author: Author,
    /// The turn's text.
    pub text: String,
}

/// One request to a chat model.
#[derive(Debug, Clone, PartialEq, Serialize)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it to call a ModelClient"
)]
pub struct ModelRequest {
    /// The role whose model answers.
    pub role: ModelRole,
    /// The system prompt. It holds no Episode text.
    pub instructions: String,
    /// The conversation, whose last message is from [`Author::User`].
    pub messages: Vec<Message>,
    /// The JSON Schema the reply must have: the profile of ADR-0002, with
    /// `description` and `additionalProperties` allowed beside it.
    ///
    /// Both vendors take only closed objects. So in the schema they are sent,
    /// an object of `type` object, or with `properties`, can hold no property
    /// that `properties` does not name: it is `{}` for a schema with none,
    /// and cannot satisfy one that requires a property it does not name.
    ///
    /// [`Models`] closes the top level of every reply whose schema has
    /// `properties`. A [`ModelClient`] may leave the rest open, and then an
    /// object inside a property's value may have other properties, unless its
    /// schema closes it. But a value that fits one schema of an `anyOf` only
    /// because that one is open is refused when it was written for another
    /// and breaks a bound there.
    pub schema: Value,
}

/// A chat model's reply.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer's ModelClient returns it"
)]
pub struct ModelReply {
    /// The JSON the model wrote, in the shape of [`ModelRequest::schema`].
    pub text: String,
    /// What the vendor reported the call used, when it reported anything.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub usage: Option<ReplyUsage>,
}

impl ModelReply {
    /// A reply with no usage reported.
    pub fn new(text: impl Into<String>) -> ModelReply {
        ModelReply {
            text: text.into(),
            usage: None,
        }
    }
}

/// What a vendor reported one call used (ADR-0011, #44). It holds counts and
/// names, never text.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer's ModelClient returns it"
)]
pub struct ReplyUsage {
    /// The model's name as the vendor gave it, or `None` when it gave none.
    pub model: Option<String>,
    /// The tokens the request took.
    pub input_tokens: u64,
    /// The tokens the reply took.
    pub output_tokens: u64,
    /// The cost in US dollars the vendor reported, as OpenRouter does.
    pub cost_usd: Option<f64>,
}

/// Why a call to a chat model failed.
///
/// An error leaves out what the model and its vendor wrote, because it can
/// repeat the Episode or the key that was sent. The exceptions are a status's
/// code, which is only ever an identifier, and a refusal's reason, which must
/// not be logged.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[non_exhaustive]
pub enum ModelError {
    /// The request did not reach the model, or its response did not come
    /// back whole: a failed connection, a lost one or a timeout.
    #[error("the model could not be reached: {reason}")]
    Network {
        /// What failed, such as `invalid peer certificate`. It holds no key
        /// and nothing the request or the response carried.
        reason: String,
    },
    /// The vendor answered with an HTTP status that is not a success.
    #[error("the model's vendor answered with status {status}{}", in_brackets(.code))]
    Status {
        /// The HTTP status.
        status: u16,
        /// The vendor's name for the error, such as `rate_limit_error`, when
        /// it gave one that is an identifier.
        code: Option<String>,
        /// How long the vendor asked to be left alone, in its `Retry-After`
        /// header.
        retry_after: Option<Duration>,
    },
    /// The reply was cut off because it reached `max_tokens`.
    #[error("the reply was cut off by max_tokens")]
    CutOff,
    /// The model, or its vendor's filter, refused to answer. The same request
    /// would be refused again.
    #[error("the model refused: {reason}")]
    Refused {
        /// The reason as the vendor gave it: a category, the model's own
        /// words, or both. Those words can repeat the Episode, so neither
        /// they nor this error's `Display`, which holds them, go in a log or
        /// a stage record (ADR-0011).
        reason: String,
    },
    /// The reply failed its check, and so did its repair. The violation says
    /// how the repair failed. It names places and rules from the schema.
    #[error("the reply does not fit its schema: {violation}")]
    InvalidReply {
        /// How the repair failed, naming places and rules from the schema.
        violation: String,
    },
    /// The vendor answered with a success whose body is not its API's
    /// response.
    #[error("the vendor's response cannot be read: {0}")]
    UnexpectedResponse(&'static str),
}

impl ModelError {
    /// Whether the same request can succeed if it is sent again: after a
    /// network error, a 429 that reports no spend or quota cap, a 5xx or a
    /// reply that was cut off.
    pub fn is_transient(&self) -> bool {
        match self {
            ModelError::Network { .. } | ModelError::CutOff => true,
            ModelError::Status { status, code, .. } => {
                http::is_transient_status(*status, code.as_deref())
            }
            ModelError::Refused { .. }
            | ModelError::InvalidReply { .. }
            | ModelError::UnexpectedResponse(_) => false,
        }
    }

    /// How long the vendor asked to be left alone before the next call.
    pub fn retry_after(&self) -> Option<Duration> {
        match self {
            ModelError::Status { retry_after, .. } => *retry_after,
            _ => None,
        }
    }
}

fn in_brackets(code: &Option<String>) -> String {
    code.as_ref()
        .map_or_else(String::new, |code| format!(" ({code})"))
}

/// The future [`ModelClient::complete`] returns.
pub type ModelFuture<'a> =
    Pin<Box<dyn Future<Output = Result<ModelReply, ModelError>> + Send + 'a>>;

/// A chat model, for the main role, the small role or both. A consumer may
/// implement it in place of the built-in adapters.
pub trait ModelClient: Send + Sync {
    /// Sends `request` once. [`Models`] retries, checks the reply and asks
    /// for its repair, so an implementation does none of these.
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a>;
}
