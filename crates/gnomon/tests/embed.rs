//! Seam 1 for the embedder role (#36): the configuration builds an embedder,
//! and a failed call is an error that names no URL or key. The request and
//! response contracts are unit tests in `src/embed/openai.rs`, which read the
//! recorded vendor responses. Nothing here needs a database, a key or a
//! network.

#![allow(clippy::unwrap_used)]

#[path = "support/endpoint.rs"]
mod endpoint;

use std::time::Duration;

use gnomon::config::{Config, EmbedAdapter};
use gnomon::embed::{EmbedError, Embedder, InputKind, embedder};
use gnomon::migrations::EmbeddingDimension;
use serde_json::{Value, json};

fn config(embedder: Value) -> Result<Config, gnomon::config::ConfigError> {
    Config::from_value(json!({"models": {"embedder": embedder}}), [])
}

fn setting() -> Value {
    json!({
        "adapter": "openai",
        "base_url": "https://openrouter.ai/api/v1",
        "model": "openai/text-embedding-3-small",
        "api_key_env": "EMBED_KEY",
        "max_batch": 256,
        "max_input_tokens": 8192
    })
}

/// Why the configuration with this embedder is refused.
fn refusal(embedder: Value) -> String {
    config(embedder).unwrap_err().to_string()
}

fn key(name: &str) -> Option<String> {
    (name == "EMBED_KEY").then(|| "the-key\n".to_owned())
}

#[test]
fn the_adapter_and_the_limits_are_read_and_the_limits_are_required_and_not_zero() {
    let read = config(setting()).unwrap().models.embedder.unwrap();
    assert_eq!(read.adapter, EmbedAdapter::Openai);
    assert_eq!(read.max_batch.get(), 256);
    assert_eq!(read.dimensions, None);
    assert_eq!(read.document_input_type, None);

    for key in ["max_batch", "max_input_tokens"] {
        let mut missing = setting();
        missing.as_object_mut().unwrap().remove(key);
        let why = refusal(missing);
        assert!(why.contains(&format!("missing field `{key}`")), "{why}");
        let mut zero = setting();
        zero[key] = json!(0);
        let why = refusal(zero);
        assert!(why.contains(&format!("models.embedder.{key}:")), "{why}");
    }
    let mut zero = setting();
    zero["dimensions"] = json!(0);
    let why = refusal(zero);
    assert!(why.contains("models.embedder.dimensions:"), "{why}");
    let mut cohere = setting();
    cohere["adapter"] = json!("cohere");
    let why = refusal(cohere);
    assert!(why.contains("models.embedder.adapter:"), "{why}");
}

#[test]
fn the_input_types_prefixes_and_dimensions_are_read() {
    let mut value = setting();
    value["dimensions"] = json!(1536);
    value["document_input_type"] = json!("search_document");
    value["query_input_type"] = json!("search_query");
    value["document_prefix"] = json!("title: none | text: ");
    value["query_prefix"] = json!("task: search result | query: ");

    let read = config(value).unwrap().models.embedder.unwrap();

    assert_eq!(read.dimensions.unwrap().get(), 1536);
    assert_eq!(read.document_input_type.as_deref(), Some("search_document"));
    assert_eq!(read.query_input_type.as_deref(), Some("search_query"));
    assert_eq!(
        read.document_prefix.as_deref(),
        Some("title: none | text: ")
    );
    assert_eq!(
        read.query_prefix.as_deref(),
        Some("task: search result | query: ")
    );
}

#[test]
fn an_embedder_is_built_without_a_connection_and_a_missing_key_is_refused_without_a_value() {
    let read = config(setting()).unwrap().models.embedder.unwrap();
    let built = embedder(&read, key).unwrap();
    assert_eq!(built.max_batch(), 256);
    assert_eq!(built.model_name(), "openai/text-embedding-3-small");

    let no_key = embedder(&read, |_| None).err().unwrap();
    assert!(no_key.to_string().contains("is not set"), "{no_key}");
    assert!(!no_key.to_string().contains("EMBED_KEY"), "{no_key}");
}

#[tokio::test]
async fn an_unreachable_endpoint_is_a_transient_error_that_names_no_url_or_key() {
    let mut value = setting();
    value["base_url"] = json!("http://127.0.0.1:9");
    let read = config(value).unwrap().models.embedder.unwrap();
    let embedder = embedder(&read, key).unwrap();

    let texts = vec!["a".to_owned()];
    let error = embedder
        .embed(&texts, InputKind::Document)
        .await
        .unwrap_err();

    assert!(matches!(error, EmbedError::Network { .. }), "{error}");
    assert!(error.is_transient());
    assert!(!error.to_string().contains("127.0.0.1"), "{error}");
    assert!(!error.to_string().contains("the-key"), "{error}");
}

/// A server that answers each POST with one embedding per input, and keeps
/// the bodies and the `authorization` headers it got.
async fn serve(seen: std::sync::Arc<std::sync::Mutex<Vec<(String, Value)>>>) -> String {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move {
        loop {
            let (mut socket, _) = listener.accept().await.unwrap();
            let seen = seen.clone();
            tokio::spawn(async move {
                let mut buffer = Vec::new();
                let (auth, body) = loop {
                    let mut chunk = [0u8; 4096];
                    let n = socket.read(&mut chunk).await.unwrap();
                    buffer.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buffer).into_owned();
                    let Some((head, body)) = text.split_once("\r\n\r\n") else {
                        continue;
                    };
                    let length = head
                        .lines()
                        .find_map(|l| {
                            l.to_lowercase()
                                .strip_prefix("content-length: ")?
                                .parse()
                                .ok()
                        })
                        .unwrap_or(0usize);
                    if body.len() >= length {
                        let auth = head
                            .lines()
                            .find(|l| l.to_lowercase().starts_with("authorization:"))
                            .unwrap_or("")
                            .to_owned();
                        break (auth, body.to_owned());
                    }
                };
                let sent: Value = serde_json::from_str(&body).unwrap();
                let count = sent["input"].as_array().unwrap().len();
                let data: Vec<Value> = (0..count)
                    .map(|i| json!({"index": i, "embedding": [i as f64, 1.0]}))
                    .collect();
                let reply = json!({
                    "model": "served-model",
                    "data": data,
                    "usage": {"prompt_tokens": 10, "cost": 0.25}
                })
                .to_string();
                seen.lock().unwrap().push((auth, sent));
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{reply}",
                    reply.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
            });
        }
    });
    url
}

#[tokio::test]
async fn a_long_list_goes_in_calls_of_max_batch_and_comes_back_in_order_with_summed_usage() {
    let seen = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
    let mut value = setting();
    value["base_url"] = json!(serve(seen.clone()).await);
    value["max_batch"] = json!(2);
    value["query_input_type"] = json!("search_query");
    let read = config(value).unwrap().models.embedder.unwrap();
    let embedder = embedder(&read, key).unwrap();
    let texts: Vec<String> = ["a", "b", "c", "d", "e"].map(str::to_owned).to_vec();

    let embedded = embedder.embed(&texts, InputKind::Query).await.unwrap();

    let seen = seen.lock().unwrap();
    let sizes: Vec<usize> = seen
        .iter()
        .map(|(_, body)| body["input"].as_array().unwrap().len())
        .collect();
    assert_eq!(sizes, [2, 2, 1]);
    assert!(seen.iter().all(|(auth, _)| auth.contains("Bearer the-key")));
    assert!(
        seen.iter()
            .all(|(_, body)| body["input_type"] == "search_query")
    );
    assert_eq!(embedded.vectors.len(), 5);
    let usage = embedded.usage.unwrap();
    assert_eq!(usage.input_tokens, 30);
    assert_eq!(usage.cost_usd, Some(0.75));
    assert_eq!(usage.model.as_deref(), Some("served-model"));
}

/// What an embedder that takes two texts to a call makes of a response that
/// embeds two at `dimension`, pretty-printed as a verbose endpoint would, with
/// `sent` bytes of the `length` it declares.
async fn embedded_of_size(
    dimensions: Option<usize>,
    dimension: usize,
    sent: usize,
    length: usize,
) -> Result<Vec<Vec<f32>>, EmbedError> {
    // As wide as a vendor writes a number.
    let vector = vec![-0.006_929_283_495_992_422_f64; dimension];
    let body = serde_json::to_string_pretty(&json!({"data": [
        {"object": "embedding", "index": 0, "embedding": vector},
        {"object": "embedding", "index": 1, "embedding": vector}
    ]}))
    .unwrap();
    let mut value = setting();
    value["max_batch"] = json!(2);
    if let Some(dimensions) = dimensions {
        value["dimensions"] = json!(dimensions);
    }
    value["base_url"] =
        json!(endpoint::answering("200 OK", endpoint::padded(&body, sent), length).await);
    let read = config(value).unwrap().models.embedder.unwrap();
    let embedder = embedder(&read, key).unwrap();
    let texts = vec!["a".to_owned(), "b".to_owned()];
    tokio::time::timeout(
        Duration::from_secs(30),
        embedder.embed(&texts, InputKind::Document),
    )
    .await
    .expect("the embedder read past its cap")
    .map(|embedded| embedded.vectors)
}

/// The cap for two texts of `dimension` numbers: 64 KiB for the response, and
/// for each text 1 KiB and 32 bytes a number.
const fn cap(dimension: usize) -> usize {
    64 * 1024 + 2 * (1024 + 32 * dimension)
}

#[tokio::test]
async fn an_embeddings_response_passes_up_to_the_cap_of_its_batch_and_dimension() {
    // With no `dimensions` set, the largest the Store keeps. With it set, that.
    let largest = usize::from(EmbeddingDimension::MAX);
    for (dimensions, dimension) in [(None, largest), (Some(8), 8)] {
        let cap = cap(dimension);

        let vectors = embedded_of_size(dimensions, dimension, cap, cap)
            .await
            .unwrap();

        assert_eq!(vectors.len(), 2);
        assert!(vectors.iter().all(|v| v.len() == dimension));

        let error = embedded_of_size(dimensions, dimension, cap + 1, 1 << 30)
            .await
            .unwrap_err();

        assert_eq!(
            error,
            EmbedError::UnexpectedResponse("it is larger than the size limit")
        );
        assert!(!format!("{error} {error:?}").contains("embedding\""));
    }
}
