//! The embedder role (ADR-0010, #23).
//!
//! An [`Embedder`] turns texts into vectors. The Pipeline embeds the texts
//! the Store lists as missing an embedding, as documents, after the write
//! that gave the text, and embeds a query for Search as a query. Some models
//! embed the two differently, so every call says which it is: the adapter
//! sends the configured input type, or puts the configured prefix before the
//! text (`models.embedder`, [`EmbedderConfig`]).
//!
//! [`embedder`] builds the one the configuration describes. It splits a list
//! into calls of at most `max_batch` texts and cuts each text to
//! `max_input_tokens`, because the endpoint's own limits are not known to
//! gnomon (OpenRouter states none). The adapter is `openai`, the shape that
//! OpenRouter and most local servers also have.

mod openai;

use std::pin::Pin;
use std::sync::Arc;

use crate::config::{ConfigError, EmbedAdapter, EmbedderConfig};
use crate::model::{ReplyUsage, http};

/// What a text is embedded for.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    /// A text that Search finds: a name, a Sentence, a Summary.
    Document,
    /// The text of a Search.
    Query,
}

/// Vectors, in the order of the texts they embed, with what the call used.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct Embedded {
    pub vectors: Vec<Vec<f32>>,
    /// What the endpoint reported the call or calls used, when it reported
    /// anything. `output_tokens` is zero.
    pub usage: Option<ReplyUsage>,
}

/// Adds `part` to `into`: its vectors after those of `into`, and its usage to
/// the usage of `into`.
pub(crate) fn merge(into: &mut Embedded, part: Embedded) {
    into.vectors.extend(part.vectors);
    into.usage = match (into.usage.take(), part.usage) {
        (Some(a), Some(b)) => Some(ReplyUsage {
            model: a.model.or(b.model),
            input_tokens: a.input_tokens.saturating_add(b.input_tokens),
            output_tokens: a.output_tokens.saturating_add(b.output_tokens),
            cost_usd: match (a.cost_usd, b.cost_usd) {
                (None, None) => None,
                (a, b) => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)),
            },
        }),
        (a, b) => a.or(b),
    };
}

/// Why an embed call failed. The caller keeps the vectors it stored before
/// and tries again later. An error leaves out what the endpoint wrote,
/// because it can repeat the texts or the key that was sent.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum EmbedError {
    /// The request did not reach the endpoint, or its response did not come
    /// back whole.
    #[error("the embedder could not be reached: {reason}")]
    Network { reason: String },
    /// The endpoint answered with an HTTP status that is not a success.
    #[error("the embedder answered with status {status}{}", code.as_ref().map_or_else(String::new, |c| format!(" ({c})")))]
    Status {
        status: u16,
        /// The vendor's name for the error, when it gave one that is an
        /// identifier.
        code: Option<String>,
    },
    /// The endpoint answered with a success whose body is not its API's
    /// response.
    #[error("the embedder's response cannot be read: {0}")]
    UnexpectedResponse(&'static str),
}

impl EmbedError {
    /// Whether the same call can succeed if it is sent again: after a
    /// network error, a 429 or a 5xx.
    pub fn is_transient(&self) -> bool {
        match self {
            EmbedError::Network { .. } => true,
            EmbedError::Status { status, .. } => *status == 429 || (500..600).contains(status),
            EmbedError::UnexpectedResponse(_) => false,
        }
    }
}

/// The future [`Embedder::embed`] returns.
pub type EmbedFuture<'a> = Pin<Box<dyn Future<Output = Result<Embedded, EmbedError>> + Send + 'a>>;

/// An embedder. A consumer may implement it in place of the built-in
/// adapter.
pub trait Embedder: Send + Sync {
    /// The most texts the Pipeline passes to one call of
    /// [`embed`](Self::embed). It stores the vectors of a batch together, so
    /// a failed call costs only the batch.
    fn max_batch(&self) -> usize;

    /// The model's name, which a stage record's usage count takes when the
    /// endpoint reports none.
    fn model_name(&self) -> String {
        "embedder".to_owned()
    }

    /// Embeds `texts`. The result has one vector for each text, in the order
    /// of the texts, and each has the length of the Store's embedding
    /// dimension.
    fn embed<'a>(&'a self, texts: &'a [String], kind: InputKind) -> EmbedFuture<'a>;
}

impl<E: Embedder + ?Sized> Embedder for Arc<E> {
    fn max_batch(&self) -> usize {
        (**self).max_batch()
    }

    fn model_name(&self) -> String {
        (**self).model_name()
    }

    fn embed<'a>(&'a self, texts: &'a [String], kind: InputKind) -> EmbedFuture<'a> {
        (**self).embed(texts, kind)
    }
}

/// What one call to an endpoint may hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Limits {
    /// The most texts in one call.
    pub max_batch: usize,
    /// The most tokens in one text, with its prefix.
    pub max_input_tokens: usize,
}

/// The embedder `config` describes, within its limits. `key` returns the
/// value of the environment variable it is given, such as
/// `|name| std::env::var(name).ok()`.
///
/// It opens no connection. It fails when the key's variable holds none.
pub fn embedder(
    config: &EmbedderConfig,
    key: impl Fn(&str) -> Option<String>,
) -> Result<Arc<dyn Embedder>, ConfigError> {
    embedder_with_http(config, key, http::client()?)
}

pub(crate) fn embedder_with_http(
    config: &EmbedderConfig,
    key: impl Fn(&str) -> Option<String>,
    http: reqwest::Client,
) -> Result<Arc<dyn Embedder>, ConfigError> {
    let refused = |problem| {
        ConfigError::new(format_args!(
            "the variable that models.embedder.api_key_env names {problem}"
        ))
    };
    let key = match &config.api_key_env {
        None => None,
        Some(variable) => match key(variable.as_str()).as_deref().map(str::trim) {
            None | Some("") => return Err(refused("is not set")),
            Some(key) => Some(key.to_owned()),
        },
    };
    match config.adapter {
        EmbedAdapter::Openai => Ok(Arc::new(
            openai::OpenAiEmbedder::new(config, key.as_deref(), http)
                .map_err(|_| refused("holds a key with a character that a header cannot"))?,
        )),
    }
}
