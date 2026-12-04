//! Seam 1 for the reranker role (#40): the configuration builds a reranker,
//! and a failed call is an error the caller can answer with the fused order.
//! Nothing here needs a database, a key or a network.

use gnomon::config::{Config, RerankAdapter};
use gnomon::model::HttpError;
use gnomon::rerank::{RerankError, reranker};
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

fn key(name: &str) -> Option<String> {
    (name == "RERANK_KEY").then(|| "the-key\n".to_owned())
}

#[test]
fn every_adapter_name_is_read_and_the_limits_are_required_and_not_zero() {
    for name in ["cohere", "voyage", "jina", "tei", "vllm"] {
        assert!(config(setting(name)).is_ok(), "{name}");
    }
    let cohere = config(setting("cohere")).unwrap();
    assert_eq!(
        cohere.models.reranker.unwrap().adapter,
        RerankAdapter::Cohere
    );

    for key in ["max_documents", "max_input_tokens"] {
        let mut missing = setting("cohere");
        missing.as_object_mut().unwrap().remove(key);
        assert!(config(missing).is_err(), "{key} is required");
        let mut zero = setting("cohere");
        zero[key] = json!(0);
        assert!(config(zero).is_err(), "{key} is not zero");
    }
    assert!(config(setting("openai")).is_err());
}

#[test]
fn a_reranker_is_built_for_each_adapter_without_a_connection() {
    for name in ["cohere", "voyage", "jina", "tei", "vllm"] {
        let config = config(setting(name)).unwrap().models.reranker.unwrap();
        assert!(reranker(&config, key).is_ok(), "{name}");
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
    assert!(reranker(&no_model, key).is_err());
    // A TEI server serves one model.
    let mut tei = no_model.clone();
    tei.adapter = RerankAdapter::Tei;
    assert!(reranker(&tei, key).is_ok());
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
