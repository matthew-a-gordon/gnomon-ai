//! The reranker role (ADR-0010, #23).
//!
//! A [`Reranker`] reorders candidate texts by their relevance to a query.
//! The Pipeline calls it on Search's fused order, and answers a failed call
//! with that order. Candidate text is the caller's to write: a reranker
//! receives strings.
//!
//! [`reranker`] builds the one the configuration describes. It wraps an
//! adapter in [`Limited`], which splits a list into batches of at most
//! `max_documents` and trims each document to `max_input_tokens`, because
//! the endpoint's own limits are not known to gnomon (OpenRouter states
//! none). The adapters are `cohere`, which OpenRouter also speaks, `voyage`,
//! `jina`, `tei` and `vllm`. vLLM's `/rerank` conforms to Jina's API, so
//! `vllm` is the Jina adapter under another name.

mod vendors;

use std::pin::Pin;
use std::sync::Arc;

use reqwest::header::CONTENT_TYPE;
use serde_json::Value;

use crate::config::{ConfigError, RerankAdapter, RerankerConfig};
use crate::model::http::{self, HttpRequest};

/// One candidate's place in a reranked list.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ranked {
    /// The candidate's place in the list that was sent.
    pub index: usize,
    /// How relevant the endpoint found it. Higher is more relevant. The
    /// scale depends on the model, and only scores from one call, or from
    /// one model, compare.
    pub score: f64,
}

/// Why a rerank call failed. The caller answers any of them with the fused
/// order. An error leaves out what the endpoint wrote, because it can repeat
/// the candidates or the key that was sent.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum RerankError {
    /// The request did not reach the endpoint, or its response did not come
    /// back whole.
    #[error("the reranker could not be reached: {reason}")]
    Network { reason: String },
    /// The endpoint answered with an HTTP status that is not a success.
    #[error("the reranker answered with status {status}{}", code.as_ref().map_or_else(String::new, |c| format!(" ({c})")))]
    Status {
        status: u16,
        /// The vendor's name for the error, when it gave one that is an
        /// identifier.
        code: Option<String>,
    },
    /// The endpoint answered with a success whose body is not its API's
    /// response.
    #[error("the reranker's response cannot be read: {0}")]
    UnexpectedResponse(&'static str),
    /// The query alone takes the whole `max_input_tokens`, so no document
    /// fits beside it.
    #[error("the query leaves no room for a document within max_input_tokens")]
    QueryTooLong,
}

impl RerankError {
    /// Whether the same call can succeed if it is sent again: after a
    /// network error, a 429 or a 5xx.
    pub fn is_transient(&self) -> bool {
        match self {
            RerankError::Network { .. } => true,
            RerankError::Status { status, .. } => *status == 429 || (500..600).contains(status),
            RerankError::UnexpectedResponse(_) | RerankError::QueryTooLong => false,
        }
    }
}

/// The future [`Reranker::rerank`] returns.
pub type RerankFuture<'a> =
    Pin<Box<dyn Future<Output = Result<Vec<Ranked>, RerankError>> + Send + 'a>>;

/// A reranker. A consumer may implement it in place of the built-in
/// adapters.
pub trait Reranker: Send + Sync {
    /// Ranks `documents` against `query`. The result holds each document
    /// once, the most relevant first, and none when `documents` is empty.
    fn rerank<'a>(&'a self, query: &'a str, documents: &'a [String]) -> RerankFuture<'a>;
}

impl<R: Reranker + ?Sized> Reranker for Arc<R> {
    fn rerank<'a>(&'a self, query: &'a str, documents: &'a [String]) -> RerankFuture<'a> {
        (**self).rerank(query, documents)
    }
}

/// What one call to an endpoint may hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Limits {
    /// The most documents in one call.
    pub max_documents: usize,
    /// The most tokens in the query and one document together.
    pub max_input_tokens: usize,
}

/// Bytes of UTF-8 that count as one token. English takes four or more, and
/// Chinese, Japanese and Korean about three, so this keeps a document inside
/// its limit in every script, and trims English text early.
pub(crate) const BYTES_PER_TOKEN: usize = 3;

pub(crate) fn tokens(text: &str) -> usize {
    text.len().div_ceil(BYTES_PER_TOKEN)
}

/// A [`Reranker`] that keeps another within [`Limits`].
///
/// A list longer than `max_documents` goes in several calls, one after the
/// other, and the batches are merged by score. That is right only when an
/// endpoint's scores compare across calls, as Cohere's, Voyage's and Jina's
/// do for one model. Set `max_documents` to the most a call may hold, and
/// keep the list that is sent to it shorter than that where the order must
/// be exact.
pub struct Limited<R> {
    inner: R,
    limits: Limits,
}

impl<R> Limited<R> {
    pub fn new(inner: R, limits: Limits) -> Limited<R> {
        Limited { inner, limits }
    }
}

/// `text` cut to at most `bytes` bytes, at a character's end.
pub(crate) fn trimmed(text: &str, bytes: usize) -> &str {
    let mut end = bytes.min(text.len());
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

impl<R: Reranker> Reranker for Limited<R> {
    fn rerank<'a>(&'a self, query: &'a str, documents: &'a [String]) -> RerankFuture<'a> {
        Box::pin(async move {
            let Limits {
                max_documents,
                max_input_tokens,
            } = self.limits;
            let room = max_input_tokens.saturating_sub(tokens(query));
            if room == 0 {
                return Err(RerankError::QueryTooLong);
            }
            let bytes = room * BYTES_PER_TOKEN;
            let mut ranked = Vec::with_capacity(documents.len());
            for (batch, chunk) in documents.chunks(max_documents.max(1)).enumerate() {
                let offset = batch * max_documents.max(1);
                let chunk: Vec<String> = chunk
                    .iter()
                    .map(|document| trimmed(document, bytes).to_owned())
                    .collect();
                let part = self.inner.rerank(query, &chunk).await?;
                ranked.extend(part.into_iter().map(|r| Ranked {
                    index: r.index + offset,
                    score: r.score,
                }));
            }
            sort(&mut ranked);
            Ok(ranked)
        })
    }
}

/// Most relevant first. Equal scores keep the order they were sent in.
fn sort(ranked: &mut [Ranked]) {
    ranked.sort_by(|a, b| b.score.total_cmp(&a.score).then(a.index.cmp(&b.index)));
}

/// How one vendor's rerank API is written and read.
pub(crate) trait RerankApi: Send + Sync {
    fn request(&self, query: &str, documents: &[String]) -> HttpRequest;

    /// Reads the response to a request for `count` documents. `body` is
    /// null when it is not JSON, as a proxy's error page is not.
    fn parse(&self, status: u16, body: &Value, count: usize) -> Result<Vec<Ranked>, RerankError>;
}

/// A [`Reranker`] that calls a [`RerankApi`] over HTTP.
pub(crate) struct HttpReranker<A> {
    pub api: A,
    pub http: reqwest::Client,
}

impl<A: RerankApi> Reranker for HttpReranker<A> {
    fn rerank<'a>(&'a self, query: &'a str, documents: &'a [String]) -> RerankFuture<'a> {
        Box::pin(async move {
            if documents.is_empty() {
                return Ok(Vec::new());
            }
            let HttpRequest { url, headers, body } = self.api.request(query, documents);
            let mut post = self
                .http
                .post(url)
                .header(CONTENT_TYPE, "application/json")
                .body(body.to_string());
            for (name, value) in headers {
                post = post.header(name, value);
            }
            let network = |e| RerankError::Network {
                reason: http::network_reason(e),
            };
            let response = post.send().await.map_err(network)?;
            let status = response.status().as_u16();
            let body = response.bytes().await.map_err(network)?;
            let body = serde_json::from_slice(&body).unwrap_or_default();
            let mut ranked = self.api.parse(status, &body, documents.len())?;
            sort(&mut ranked);
            Ok(ranked)
        })
    }
}

/// The reranker `config` describes, within its limits. `key` returns the
/// value of the environment variable it is given, such as
/// `|name| std::env::var(name).ok()`.
///
/// It opens no connection. It fails when the key's variable holds none, or a
/// model is missing for an adapter that needs one.
pub fn reranker(
    config: &RerankerConfig,
    key: impl Fn(&str) -> Option<String>,
) -> Result<Arc<dyn Reranker>, ConfigError> {
    reranker_with_http(config, key, http::client()?)
}

pub(crate) fn reranker_with_http(
    config: &RerankerConfig,
    key: impl Fn(&str) -> Option<String>,
    http: reqwest::Client,
) -> Result<Arc<dyn Reranker>, ConfigError> {
    let refused = |problem| {
        ConfigError::new(format_args!(
            "the variable that models.reranker.api_key_env names {problem}"
        ))
    };
    let key = match &config.api_key_env {
        None => None,
        Some(variable) => match key(variable.as_str()).as_deref().map(str::trim) {
            None | Some("") => return Err(refused("is not set")),
            Some(key) => Some(key.to_owned()),
        },
    };
    let key = key.as_deref();
    let bad_key = || refused("holds a key with a character that a header cannot");
    let model = || {
        config
            .model
            .clone()
            .ok_or_else(|| ConfigError::new("models.reranker.model is missing"))
    };
    let url = config.base_url.join("rerank");
    let inner: Arc<dyn Reranker> = match config.adapter {
        RerankAdapter::Cohere => Arc::new(HttpReranker {
            api: vendors::Cohere::new(url, model()?, key).map_err(|_| bad_key())?,
            http,
        }),
        RerankAdapter::Voyage => Arc::new(HttpReranker {
            api: vendors::Voyage::new(url, model()?, key).map_err(|_| bad_key())?,
            http,
        }),
        RerankAdapter::Jina | RerankAdapter::Vllm => Arc::new(HttpReranker {
            api: vendors::Jina::new(url, model()?, key).map_err(|_| bad_key())?,
            http,
        }),
        RerankAdapter::Tei => Arc::new(HttpReranker {
            api: vendors::Tei::new(url, key).map_err(|_| bad_key())?,
            http,
        }),
    };
    let limits = Limits {
        max_documents: config.max_documents.get(),
        max_input_tokens: config.max_input_tokens.get(),
    };
    Ok(Arc::new(Limited::new(inner, limits)))
}

#[cfg(test)]
mod tests {
    use std::sync::Mutex;

    use super::*;

    /// A reranker that scores a document by its length, and keeps each call.
    #[derive(Default)]
    struct ByLength {
        calls: Mutex<Vec<(String, Vec<String>)>>,
    }

    impl Reranker for ByLength {
        fn rerank<'a>(&'a self, query: &'a str, documents: &'a [String]) -> RerankFuture<'a> {
            self.calls
                .lock()
                .unwrap()
                .push((query.to_owned(), documents.to_vec()));
            let mut ranked: Vec<Ranked> = documents
                .iter()
                .enumerate()
                .map(|(index, d)| Ranked {
                    index,
                    score: d.len() as f64,
                })
                .collect();
            sort(&mut ranked);
            Box::pin(async move { Ok(ranked) })
        }
    }

    fn strings(texts: &[&str]) -> Vec<String> {
        texts.iter().map(|t| (*t).to_owned()).collect()
    }

    fn limited(max_documents: usize, max_input_tokens: usize) -> Limited<ByLength> {
        Limited::new(
            ByLength::default(),
            Limits {
                max_documents,
                max_input_tokens,
            },
        )
    }

    #[tokio::test]
    async fn a_long_list_goes_in_batches_of_max_documents_and_comes_back_as_one_order() {
        let reranker = limited(2, 1000);
        let documents = strings(&["aaa", "a", "aaaaa", "aa", "aaaa"]);

        let ranked = reranker.rerank("q", &documents).await.unwrap();

        let calls = reranker.inner.calls.lock().unwrap();
        let sizes: Vec<usize> = calls.iter().map(|(_, d)| d.len()).collect();
        assert_eq!(sizes, [2, 2, 1]);
        let order: Vec<usize> = ranked.iter().map(|r| r.index).collect();
        assert_eq!(order, [2, 4, 0, 3, 1]);
    }

    #[tokio::test]
    async fn a_document_is_trimmed_to_what_max_input_tokens_leaves_beside_the_query() {
        // The query is 3 bytes, one token. 4 tokens leave 3 for a document,
        // which is 9 bytes.
        let reranker = limited(10, 4);
        let documents = strings(&["short", "0123456789abcdef", "ééééééé"]);

        reranker.rerank("abc", &documents).await.unwrap();

        let calls = reranker.inner.calls.lock().unwrap();
        // "é" is two bytes, so 9 bytes cut inside a character and stop at 8.
        assert_eq!(calls[0].1, ["short", "012345678", "éééé"]);
        assert_eq!(calls[0].0, "abc", "the query is sent whole");
    }

    #[tokio::test]
    async fn a_query_that_fills_max_input_tokens_is_an_error_and_no_call_is_made() {
        let reranker = limited(10, 1);

        let error = reranker.rerank("abcd", &strings(&["a"])).await.unwrap_err();

        assert_eq!(error, RerankError::QueryTooLong);
        assert!(reranker.inner.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn no_documents_are_no_call() {
        let reranker = limited(10, 100);

        assert_eq!(reranker.rerank("q", &[]).await.unwrap(), []);
        assert!(reranker.inner.calls.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_failed_batch_fails_the_whole_call() {
        struct Fails;
        impl Reranker for Fails {
            fn rerank<'a>(&'a self, _: &'a str, _: &'a [String]) -> RerankFuture<'a> {
                Box::pin(async {
                    Err(RerankError::Status {
                        status: 503,
                        code: None,
                    })
                })
            }
        }
        let reranker = Limited::new(
            Fails,
            Limits {
                max_documents: 1,
                max_input_tokens: 100,
            },
        );

        let error = reranker
            .rerank("q", &strings(&["a", "b"]))
            .await
            .unwrap_err();

        assert!(error.is_transient());
    }
}
