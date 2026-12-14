//! Seam 1 for the reranker role (#40): the configuration builds a reranker,
//! and a failed call is an error the caller can answer with the fused order.
//! Nothing here needs a database, a key or a network.

#![allow(clippy::unwrap_used)]

#[path = "support/endpoint.rs"]
mod endpoint;

use std::time::Duration;

use gnomon::config::{Config, RerankAdapter};
use gnomon::model::HttpError;
use gnomon::rerank::{Ranked, RerankError, reranker};
use serde_json::{Value, json};

fn config(reranker: Value) -> Result<Config, gnomon::config::ConfigError> {
    Config::from_value(json!({"models": {"reranker": reranker}}), [])
}

fn setting(adapter: &str) -> Value {
    json!({
        "adapter": adapter,
        "base_url": "https://openrouter.ai/api/v1",
        "model": "cohere/rerank-v3.5",
        "api_key_env": "RERANK_KEY",
        "max_documents": 100,
        "max_input_tokens": 4096
    })
}

/// Why the configuration with this reranker is refused.
fn refusal(reranker: Value) -> String {
    config(reranker).unwrap_err().to_string()
}

fn key(name: &str) -> Option<String> {
    (name == "RERANK_KEY").then(|| "the-key\n".to_owned())
}

#[test]
fn every_adapter_name_is_read_and_the_limits_are_required_and_not_zero() {
    for name in ["cohere", "voyage", "jina", "tei", "vllm"] {
        config(setting(name)).expect(name);
    }
    let cohere = config(setting("cohere")).unwrap();
    assert_eq!(
        cohere.models.reranker.unwrap().adapter,
        RerankAdapter::Cohere
    );

    for key in ["max_documents", "max_input_tokens"] {
        let mut missing = setting("cohere");
        missing.as_object_mut().unwrap().remove(key);
        let why = refusal(missing);
        assert!(why.contains(&format!("missing field `{key}`")), "{why}");
        let mut zero = setting("cohere");
        zero[key] = json!(0);
        let why = refusal(zero);
        assert!(why.contains(&format!("models.reranker.{key}:")), "{why}");
    }
    let why = refusal(setting("openai"));
    assert!(why.contains("models.reranker.adapter:"), "{why}");
}

#[test]
fn a_reranker_is_built_for_each_adapter_without_a_connection() {
    for name in ["cohere", "voyage", "jina", "tei", "vllm"] {
        let config = config(setting(name)).unwrap().models.reranker.unwrap();
        reranker(&config, key).map(drop).expect(name);
    }
}

#[test]
fn a_missing_key_or_model_is_refused_without_repeating_a_value() {
    let config_of = |edit: &dyn Fn(&mut Value)| {
        let mut value = setting("cohere");
        edit(&mut value);
        config(value).unwrap().models.reranker.unwrap()
    };

    let no_key = reranker(&config_of(&|_| {}), |_| None).err().unwrap();
    assert!(no_key.to_string().contains("is not set"), "{no_key}");
    assert!(!no_key.to_string().contains("RERANK_KEY"), "{no_key}");

    let no_model = config_of(&|v| {
        v.as_object_mut().unwrap().remove("model");
    });
    let refused = reranker(&no_model, key).err().unwrap().to_string();
    assert!(
        refused.contains("models.reranker.model is missing"),
        "{refused}"
    );
    // A TEI server serves one model.
    let mut tei = no_model.clone();
    tei.adapter = RerankAdapter::Tei;
    reranker(&tei, key).map(drop).unwrap();
}

#[tokio::test]
async fn an_unreachable_endpoint_is_a_transient_error_that_names_no_url_or_key() {
    let mut value = setting("cohere");
    value["base_url"] = json!("http://127.0.0.1:9");
    let config = config(value).unwrap().models.reranker.unwrap();
    let reranker = reranker(&config, key).unwrap();

    let documents = vec!["a".to_owned()];
    let error = reranker.rerank("q", &documents).await.unwrap_err();

    assert!(
        matches!(error, RerankError::Http(HttpError::Network { .. })),
        "{error}"
    );
    assert!(error.is_transient());
    assert!(!error.to_string().contains("127.0.0.1"), "{error}");
    assert!(!error.to_string().contains("the-key"), "{error}");
}

/// The most bytes of a rerank response that is read: 4 MiB.
const CAP: usize = 4 * 1024 * 1024;

/// What a reranker makes of a response of `length` bytes with `status`, of
/// which the endpoint sends `sent` and no more.
async fn ranked_of_size(
    status: &str,
    sent: usize,
    length: usize,
) -> Result<Vec<Ranked>, RerankError> {
    let ranking = r#"{"results":[{"index":0,"relevance_score":0.5}]}"#;
    let mut value = setting("cohere");
    value["base_url"] =
        json!(endpoint::answering(status, endpoint::padded(ranking, sent), length).await);
    let read = config(value).unwrap().models.reranker.unwrap();
    let reranker = reranker(&read, key).unwrap();
    let documents = vec!["a".to_owned()];
    tokio::time::timeout(Duration::from_secs(30), reranker.rerank("q", &documents))
        .await
        .expect("the reranker read past its cap")
}

#[tokio::test]
async fn a_rerank_response_of_4_mib_passes_and_one_byte_more_is_unreadable() {
    let whole = ranked_of_size("200 OK", CAP, CAP).await.unwrap();
    assert_eq!(
        whole,
        [Ranked {
            index: 0,
            score: 0.5
        }]
    );

    let error = ranked_of_size("200 OK", CAP + 1, 1 << 30)
        .await
        .unwrap_err();

    assert_eq!(
        error,
        RerankError::Http(HttpError::UnexpectedResponse(
            "it is larger than the size limit"
        ))
    );
    assert!(!format!("{error} {error:?}").contains("relevance_score"));
}

/// The status decides, as it does for a body that is not JSON, so a rate limit
/// keeps its retry.
#[tokio::test]
async fn an_error_status_with_a_body_over_the_cap_is_still_that_status() {
    let error = ranked_of_size("429 Too Many Requests", CAP + 1, 1 << 30)
        .await
        .unwrap_err();

    assert_eq!(
        error,
        RerankError::Http(HttpError::Status {
            status: 429,
            code: None,
            retry_after: None
        })
    );
    assert!(error.is_transient());
}
