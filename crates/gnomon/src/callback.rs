//! Callback adapters: the chat model, the embedder and the reranker as
//! functions a binding supplies (#59, ADR-0016).
//!
//! A binding wraps a Python or JS async function in a [`Callback`], which
//! takes the call's arguments as JSON and returns its result as JSON. The
//! adapters here turn a callback into a [`ModelClient`], an [`Embedder`] or a
//! [`Reranker`], so the language-specific half is only the call itself.
//!
//! An adapter does what a built-in adapter does and no more. It sends once:
//! the Pipeline retries a transient failure within its attempt budget, as it
//! does for the HTTP adapters ([`AttemptBudget`](crate::model::AttemptBudget),
//! three retries after 1, 2 and 4 seconds). What the callback raised becomes
//! the role's typed error by these rules, the same in every binding:
//!
//! - an error that carries an HTTP status is [`CallbackError::Status`], which
//!   is transient for 429 and 5xx and permanent otherwise, as a vendor's
//!   status is;
//! - a refusal ([`CallbackError::Refused`]) is a permanent model refusal;
//! - a result that is not JSON, or not the role's shape, is an unexpected
//!   response, which is not retried;
//! - any other error is a network error, which is transient. It names the
//!   error's class and not its message, which could repeat what was sent.
//!
//! Every call runs under a deadline ([`DEFAULT_DEADLINE`] unless the binding
//! sets another). A callback that has not returned by then is cut off with a
//! network error. Neither binding can stop the function itself: the
//! Pipeline drops the call and goes on, and the function runs to its end in
//! its own language with its result unread.

use std::num::NonZeroUsize;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use crate::embed::{EmbedFuture, Embedded, Embedder, InputKind};
use crate::model::{HttpError, ModelClient, ModelError, ModelFuture, ModelReply, ModelRequest};
use crate::rerank::{Ranked, RerankError, RerankFuture, Reranker};

/// How long a callback may take before it is cut off, unless the binding is
/// given another deadline. Two minutes is longer than a chat model takes to
/// write a structured reply, and leaves room for one retry inside a stage's
/// five-minute deadline.
pub const DEFAULT_DEADLINE: Duration = Duration::from_secs(120);

/// The most texts one call to an embedder callback holds, unless the binding
/// is given another number.
pub const DEFAULT_EMBED_BATCH: NonZeroUsize = NonZeroUsize::new(64).expect("64 is not zero");

/// What a callback raised, as its binding reads it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub enum CallbackError {
    /// An error that carries an HTTP status, as a vendor SDK's error does.
    Status(u16),
    /// The model refused, with its reason. The same request would be
    /// refused again.
    Refused(String),
    /// The callback returned a value that cannot be written as JSON.
    NotJson,
    /// Any other error, by the name of its class.
    Raised(String),
}

/// The future [`Callback::call`] returns.
pub type CallbackFuture = Pin<Box<dyn Future<Output = Result<Value, CallbackError>> + Send>>;

/// A function in a binding's language. It gets the call's arguments in
/// order, each as JSON, and returns its result as JSON.
pub trait Callback: Send + Sync {
    /// Calls the function with `arguments`, in order, and returns its result.
    fn call(&self, arguments: Vec<Value>) -> CallbackFuture;
}

/// Why a callback gave no result.
enum Failure {
    Raised(CallbackError),
    Deadline(Duration),
    Shape(&'static str),
}

/// Calls `callback` under `deadline`.
async fn invoke(
    callback: &dyn Callback,
    deadline: Duration,
    arguments: Vec<Value>,
) -> Result<Value, Failure> {
    match tokio::time::timeout(deadline, callback.call(arguments)).await {
        Ok(Ok(value)) => Ok(value),
        Ok(Err(raised)) => Err(Failure::Raised(raised)),
        Err(_) => Err(Failure::Deadline(deadline)),
    }
}

const NOT_JSON: &str = "the callback returned a value that is not JSON";

/// The class name an error is reported by, with anything that is not part
/// of an identifier left out, so that it carries no text that was sent.
fn class_name(name: &str) -> String {
    let name: String = name
        .chars()
        .filter(|c| c.is_alphanumeric() || *c == '_' || *c == '.')
        .take(100)
        .collect();
    if name.is_empty() {
        "an error".to_owned()
    } else {
        name
    }
}

fn network(failure: &Failure) -> String {
    match failure {
        Failure::Raised(CallbackError::Raised(name)) => {
            format!("the callback raised {}", class_name(name))
        }
        Failure::Deadline(deadline) => format!(
            "the callback did not return within its deadline of {} ms",
            deadline.as_millis()
        ),
        _ => unreachable!("only a raised error or a deadline is a network error"),
    }
}

fn model_error(failure: Failure) -> ModelError {
    match failure {
        Failure::Raised(CallbackError::Status(status)) => ModelError::Status {
            status,
            code: None,
            retry_after: None,
        },
        Failure::Raised(CallbackError::Refused(reason)) => ModelError::Refused { reason },
        Failure::Raised(CallbackError::NotJson) => ModelError::UnexpectedResponse(NOT_JSON),
        Failure::Shape(what) => ModelError::UnexpectedResponse(what),
        f @ (Failure::Raised(CallbackError::Raised(_)) | Failure::Deadline(_)) => {
            ModelError::Network {
                reason: network(&f),
            }
        }
    }
}

fn http_error(failure: Failure) -> HttpError {
    match failure {
        Failure::Raised(CallbackError::Status(status)) => HttpError::Status {
            status,
            code: None,
            retry_after: None,
        },
        // Only a chat model refuses. Another role's refusal is not retried.
        Failure::Raised(CallbackError::Refused(_)) => {
            HttpError::UnexpectedResponse("the callback refused")
        }
        Failure::Raised(CallbackError::NotJson) => HttpError::UnexpectedResponse(NOT_JSON),
        Failure::Shape(what) => HttpError::UnexpectedResponse(what),
        f @ (Failure::Raised(CallbackError::Raised(_)) | Failure::Deadline(_)) => {
            HttpError::Network {
                reason: network(&f),
            }
        }
    }
}

/// A chat model that is a callback. The callback gets one argument, the
/// request: `{role, instructions, messages: [{author, text}], schema}`. It
/// returns the reply's JSON text as a string, or `{text, usage?}` with the
/// usage of [`ModelReply`].
pub struct CallbackModel {
    callback: Arc<dyn Callback>,
    deadline: Duration,
}

impl CallbackModel {
    /// A chat model that calls `callback` and gives each call `deadline`.
    pub fn new(callback: Arc<dyn Callback>, deadline: Duration) -> CallbackModel {
        CallbackModel { callback, deadline }
    }
}

const NOT_A_REPLY: &str = "the model callback returned neither a string nor an object with text";

impl ModelClient for CallbackModel {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        Box::pin(async move {
            let request = serde_json::to_value(request).expect("a request serialises");
            let value = invoke(self.callback.as_ref(), self.deadline, vec![request])
                .await
                .map_err(model_error)?;
            match value {
                Value::String(text) => Ok(ModelReply::new(text)),
                value @ Value::Object(_) if value["text"].is_string() => {
                    serde_json::from_value(value)
                        .map_err(|_| model_error(Failure::Shape(NOT_A_REPLY)))
                }
                _ => Err(model_error(Failure::Shape(NOT_A_REPLY))),
            }
        })
    }
}

/// An embedder that is a callback. The callback gets two arguments, the
/// texts and their kind (`"document"` or `"query"`), and returns one vector
/// for each text, or `{vectors, usage?}`.
pub struct CallbackEmbedder {
    callback: Arc<dyn Callback>,
    deadline: Duration,
    max_batch: NonZeroUsize,
}

impl CallbackEmbedder {
    /// `max_batch` is the most texts the Pipeline passes in one call.
    pub fn new(
        callback: Arc<dyn Callback>,
        deadline: Duration,
        max_batch: NonZeroUsize,
    ) -> CallbackEmbedder {
        CallbackEmbedder {
            callback,
            deadline,
            max_batch,
        }
    }
}

const NOT_VECTORS: &str = "the embedder callback returned no list of vectors of numbers";

impl Embedder for CallbackEmbedder {
    fn max_batch(&self) -> usize {
        self.max_batch.get()
    }

    fn embed<'a>(&'a self, texts: &'a [String], kind: InputKind) -> EmbedFuture<'a> {
        Box::pin(async move {
            let kind = match kind {
                InputKind::Document => "document",
                InputKind::Query => "query",
            };
            let value = invoke(
                self.callback.as_ref(),
                self.deadline,
                vec![json!(texts), json!(kind)],
            )
            .await
            .map_err(http_error)?;
            let (vectors, usage) = match value {
                Value::Object(mut object) => (
                    object.remove("vectors").unwrap_or_default(),
                    object.remove("usage"),
                ),
                vectors => (vectors, None),
            };
            let shape = || http_error(Failure::Shape(NOT_VECTORS));
            Ok(Embedded {
                vectors: serde_json::from_value(vectors).map_err(|_| shape())?,
                usage: usage
                    .filter(|u| !u.is_null())
                    .map(serde_json::from_value)
                    .transpose()
                    .map_err(|_| shape())?,
            })
        })
    }
}

/// A reranker that is a callback. The callback gets two arguments, the
/// query and the documents, and returns `[{index, score}]`, where `index` is
/// a document's place in the list it was given. The adapter puts the highest
/// score first.
pub struct CallbackReranker {
    callback: Arc<dyn Callback>,
    deadline: Duration,
}

impl CallbackReranker {
    /// A reranker that calls `callback` and gives each call `deadline`.
    pub fn new(callback: Arc<dyn Callback>, deadline: Duration) -> CallbackReranker {
        CallbackReranker { callback, deadline }
    }
}

const NOT_RANKED: &str =
    "the reranker callback returned no list of {index, score} for the documents";

#[derive(serde::Deserialize)]
struct Place {
    index: usize,
    score: f64,
}

impl Reranker for CallbackReranker {
    fn rerank<'a>(&'a self, query: &'a str, documents: &'a [String]) -> RerankFuture<'a> {
        Box::pin(async move {
            let value = invoke(
                self.callback.as_ref(),
                self.deadline,
                vec![json!(query), json!(documents)],
            )
            .await
            .map_err(|f| RerankError::Http(http_error(f)))?;
            let shape = || RerankError::Http(http_error(Failure::Shape(NOT_RANKED)));
            let places: Vec<Place> = serde_json::from_value(value).map_err(|_| shape())?;
            if places.iter().any(|p| p.index >= documents.len()) {
                return Err(shape());
            }
            let mut ranked: Vec<Ranked> = places
                .into_iter()
                .map(|p| Ranked {
                    index: p.index,
                    score: p.score,
                })
                .collect();
            ranked.sort_by(|a, b| b.score.total_cmp(&a.score));
            Ok(ranked)
        })
    }
}
