//! The OpenAI-shaped embeddings API, which OpenRouter and most local servers
//! also have (`docs/research/pipeline.md`, sections 5 and 7).

use reqwest::header::{HeaderValue, InvalidHeaderValue};
use serde_json::{Value, json};

use super::{EmbedError, EmbedFuture, Embedded, Embedder, InputKind, Limits, merge};
use crate::config::EmbedderConfig;
use crate::migrations::EmbeddingDimension;
use crate::model::ReplyUsage;
use crate::model::http::{self, Http, HttpRequest, secret, status_code};
use crate::tokens::{BYTES_PER_TOKEN, trimmed};

// The most bytes read of a response: a base for the response, and for each text
// of a batch a base and room for each number of its embedding. The room fits a
// number as wide as JSON writes an f64, on a line of its own.
const RESPONSE_BYTES: usize = 64 * 1024;
const BYTES_PER_EMBEDDING: usize = 1024;
const BYTES_PER_NUMBER: usize = 32;

/// An [`Embedder`] that calls an OpenAI-shaped endpoint.
pub(crate) struct OpenAiEmbedder {
    url: String,
    model: String,
    headers: Vec<(&'static str, HeaderValue)>,
    dimensions: Option<usize>,
    document_input_type: Option<String>,
    query_input_type: Option<String>,
    document_prefix: Option<String>,
    query_prefix: Option<String>,
    limits: Limits,
    http: Http,
}

impl OpenAiEmbedder {
    pub(crate) fn new(
        config: &EmbedderConfig,
        key: Option<&str>,
        http: Http,
    ) -> Result<OpenAiEmbedder, InvalidHeaderValue> {
        let headers = key
            .map(|key| secret(&format!("Bearer {key}")).map(|value| ("authorization", value)))
            .into_iter()
            .collect::<Result<_, _>>()?;
        Ok(OpenAiEmbedder {
            url: config.base_url.join("embeddings"),
            model: config.model.clone(),
            headers,
            dimensions: config.dimensions.map(std::num::NonZeroUsize::get),
            document_input_type: config.document_input_type.clone(),
            query_input_type: config.query_input_type.clone(),
            document_prefix: config.document_prefix.clone(),
            query_prefix: config.query_prefix.clone(),
            limits: Limits {
                max_batch: config.max_batch.get(),
                max_input_tokens: config.max_input_tokens.get(),
            },
            http,
        })
    }

    fn prefix(&self, kind: InputKind) -> &str {
        match kind {
            InputKind::Document => self.document_prefix.as_deref(),
            InputKind::Query => self.query_prefix.as_deref(),
        }
        .unwrap_or("")
    }

    /// The most bytes read of the response to one call. It is computed for a
    /// full batch at `dimensions`, or at the largest dimension the Store keeps
    /// when none is set.
    fn response_cap(&self) -> usize {
        let dimensions = self
            .dimensions
            .unwrap_or(usize::from(EmbeddingDimension::MAX));
        let embedding = dimensions
            .saturating_mul(BYTES_PER_NUMBER)
            .saturating_add(BYTES_PER_EMBEDDING);
        self.limits
            .max_batch
            .saturating_mul(embedding)
            .saturating_add(RESPONSE_BYTES)
    }

    /// The text sent for `text`: cut so that it and its prefix hold at most
    /// `max_input_tokens`, with the prefix before it.
    fn input(&self, text: &str, kind: InputKind) -> String {
        let prefix = self.prefix(kind);
        let room = (self.limits.max_input_tokens * BYTES_PER_TOKEN).saturating_sub(prefix.len());
        format!("{prefix}{}", trimmed(text, room))
    }

    /// The request for one call, which holds at most `max_batch` texts.
    pub(crate) fn request(&self, texts: &[String], kind: InputKind) -> HttpRequest {
        let inputs: Vec<String> = texts.iter().map(|text| self.input(text, kind)).collect();
        let mut body = json!({
            "model": self.model,
            "input": inputs,
            "encoding_format": "float",
        });
        if let Some(dimensions) = self.dimensions {
            body["dimensions"] = json!(dimensions);
        }
        let input_type = match kind {
            InputKind::Document => &self.document_input_type,
            InputKind::Query => &self.query_input_type,
        };
        if let Some(input_type) = input_type {
            body["input_type"] = json!(input_type);
        }
        HttpRequest {
            url: self.url.clone(),
            headers: self.headers.clone(),
            body,
        }
    }

    /// Reads the response to a request for `count` texts. `body` is null when
    /// it is not JSON, as a proxy's error page is not.
    pub(crate) fn parse(
        &self,
        status: u16,
        body: &Value,
        count: usize,
    ) -> Result<Embedded, EmbedError> {
        let error = &body["error"];
        let own_status = || u16::try_from(error["code"].as_u64()?).ok();
        let status = match (status, error.is_null()) {
            (200..300, true) => None,
            (200..300, false) => own_status(),
            (status, _) => Some(status),
        };
        if let Some(status) = status {
            let codes = [
                &error["metadata"]["error_type"],
                &error["type"],
                &error["code"],
            ];
            return Err(EmbedError::Status {
                status,
                code: status_code(codes),
                retry_after: None,
            });
        }
        if !error.is_null() {
            return Err(EmbedError::UnexpectedResponse(
                "it is a success that holds an error",
            ));
        }
        let Some(list) = body["data"].as_array() else {
            return Err(EmbedError::UnexpectedResponse("it has no list of data"));
        };
        if list.len() != count {
            return Err(EmbedError::UnexpectedResponse(
                "it does not embed each text once",
            ));
        }
        let mut vectors: Vec<Option<Vec<f32>>> = vec![None; count];
        let mut length = None;
        for item in list {
            let index = item["index"]
                .as_u64()
                .and_then(|index| usize::try_from(index).ok())
                .filter(|index| *index < count);
            let vector = item["embedding"].as_array().and_then(|numbers| {
                numbers
                    .iter()
                    .map(|n| n.as_f64().map(|n| n as f32).filter(|n| n.is_finite()))
                    .collect::<Option<Vec<f32>>>()
            });
            let (Some(index), Some(vector)) = (index, vector.filter(|v| !v.is_empty())) else {
                return Err(EmbedError::UnexpectedResponse(
                    "an embedding has no valid index and numbers",
                ));
            };
            if *length.get_or_insert(vector.len()) != vector.len() {
                return Err(EmbedError::UnexpectedResponse(
                    "the embeddings differ in length",
                ));
            }
            if vectors[index].replace(vector).is_some() {
                return Err(EmbedError::UnexpectedResponse(
                    "it does not embed each text once",
                ));
            }
        }
        let usage = &body["usage"];
        let input_tokens = usage["prompt_tokens"]
            .as_u64()
            .or_else(|| usage["total_tokens"].as_u64())
            .unwrap_or(0);
        Ok(Embedded {
            vectors: vectors.into_iter().flatten().collect(),
            usage: Some(ReplyUsage {
                model: body["model"].as_str().map(str::to_owned),
                input_tokens,
                output_tokens: 0,
                cost_usd: usage["cost"].as_f64(),
            }),
        })
    }
}

impl Embedder for OpenAiEmbedder {
    fn max_batch(&self) -> usize {
        self.limits.max_batch
    }

    fn model_name(&self) -> String {
        self.model.clone()
    }

    fn embed<'a>(&'a self, texts: &'a [String], kind: InputKind) -> EmbedFuture<'a> {
        Box::pin(async move {
            let mut out = Embedded::default();
            for chunk in texts.chunks(self.limits.max_batch.max(1)) {
                let post = self.http.post(self.request(chunk, kind));
                let network = |e| EmbedError::Network {
                    reason: http::network_reason(e),
                };
                let response = post.send().await.map_err(network)?;
                let status = response.status().as_u16();
                let asked = http::retry_after(response.headers());
                let body = http::json_body(response, self.response_cap())
                    .await
                    .map_err(network)?
                    .ok_or(EmbedError::UnexpectedResponse(http::TOO_LARGE))?;
                let part = self
                    .parse(status, &body, chunk.len())
                    .map_err(|e| e.asking_to_wait(asked))?;
                merge(&mut out, part);
            }
            Ok(out)
        })
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use serde_json::{Value, json};

    use super::*;
    use crate::config::Config;

    fn config(extra: Value) -> EmbedderConfig {
        let mut embedder = json!({
            "adapter": "openai",
            "base_url": "https://openrouter.ai/api/v1/",
            "model": "openai/text-embedding-3-small",
            "api_key_env": "EMBED_KEY",
            "max_batch": 2,
            "max_input_tokens": 4
        });
        embedder
            .as_object_mut()
            .unwrap()
            .extend(extra.as_object().unwrap().clone());
        Config::from_value(json!({"models": {"embedder": embedder}}), [])
            .unwrap()
            .models
            .embedder
            .unwrap()
    }

    fn embedder(extra: Value) -> OpenAiEmbedder {
        let http = Http::new(reqwest::Client::new(), Duration::from_secs(60));
        OpenAiEmbedder::new(&config(extra), Some("sk-secret"), http).unwrap()
    }

    fn texts() -> Vec<String> {
        ["a", "b"].map(str::to_owned).to_vec()
    }

    fn body(text: &str) -> Value {
        serde_json::from_str(text).unwrap_or_default()
    }

    #[test]
    fn the_request_is_the_openai_shape_and_sends_nothing_the_configuration_does_not_set() {
        let request = embedder(json!({})).request(&texts(), InputKind::Document);

        assert_eq!(request.url, "https://openrouter.ai/api/v1/embeddings");
        assert_eq!(
            request.body,
            json!({
                "model": "openai/text-embedding-3-small",
                "input": ["a", "b"],
                "encoding_format": "float"
            })
        );
        assert_eq!(request.headers.len(), 1);
        assert!(request.headers[0].1.is_sensitive());
    }

    #[test]
    fn dimensions_are_sent_when_set() {
        let request = embedder(json!({"dimensions": 1536})).request(&texts(), InputKind::Query);

        assert_eq!(request.body["dimensions"], 1536);
    }

    #[test]
    fn a_document_and_a_query_each_send_their_own_input_type_and_only_when_it_is_set() {
        let both = embedder(json!({
            "document_input_type": "search_document",
            "query_input_type": "search_query"
        }));
        let only_query = embedder(json!({"query_input_type": "query"}));

        let doc = both.request(&texts(), InputKind::Document).body;
        let query = both.request(&texts(), InputKind::Query).body;
        assert_eq!(doc["input_type"], "search_document");
        assert_eq!(query["input_type"], "search_query");
        let doc = only_query.request(&texts(), InputKind::Document).body;
        assert!(doc.get("input_type").is_none());
        let query = only_query.request(&texts(), InputKind::Query).body;
        assert_eq!(query["input_type"], "query");
    }

    #[test]
    fn a_prefix_goes_before_each_text_of_its_kind_and_counts_towards_the_token_limit() {
        let e = embedder(json!({
            "document_prefix": "doc: ",
            "query_prefix": "q: ",
            "max_input_tokens": 4
        }));
        // 4 tokens are 12 bytes: the document prefix takes 5, so 7 are left
        // for a text, and the query prefix takes 3, so 9 are.
        let long = vec!["0123456789".to_owned()];

        let doc = e.request(&long, InputKind::Document).body;
        let query = e.request(&long, InputKind::Query).body;

        assert_eq!(doc["input"], json!(["doc: 0123456"]));
        assert_eq!(query["input"], json!(["q: 012345678"]));
    }

    #[test]
    fn a_response_is_read_in_the_order_of_its_indexes_with_its_usage() {
        let e = embedder(json!({}));
        for (file, cost) in [
            (include_str!("responses/openai.json"), None),
            (include_str!("responses/openrouter.json"), Some(0.000002)),
        ] {
            let embedded = e.parse(200, &body(file), 2).unwrap();

            assert_eq!(
                embedded.vectors,
                [vec![0.0625, 0.75, -1.0], vec![0.5, -0.25, 0.125]]
            );
            let usage = embedded.usage.unwrap();
            assert_eq!(usage.input_tokens, 9);
            assert_eq!(usage.output_tokens, 0);
            assert_eq!(usage.cost_usd, cost);
            assert!(usage.model.unwrap().ends_with("text-embedding-3-small"));
        }
    }

    #[test]
    fn a_response_captured_live_from_openrouter_is_read() {
        // Captured from OpenRouter's /embeddings with `dimensions` 8, which
        // it honoured. The model name has no vendor prefix, and the usage
        // holds a cost.
        let e = embedder(json!({"dimensions": 8}));

        let embedded = e
            .parse(
                200,
                &body(include_str!("responses/openrouter_live.json")),
                2,
            )
            .unwrap();

        assert_eq!(embedded.vectors.len(), 2);
        assert!(embedded.vectors.iter().all(|v| v.len() == 8));
        assert_eq!(embedded.vectors[0][0], 0.362_060_55);
        let usage = embedded.usage.unwrap();
        assert_eq!(usage.input_tokens, 9);
        assert_eq!(usage.model.as_deref(), Some("text-embedding-3-small"));
        assert!(usage.cost_usd.is_some_and(|c| c > 0.0 && c < 0.001));
    }

    #[test]
    fn an_error_response_is_a_status_error_that_repeats_nothing_the_endpoint_wrote() {
        let e = embedder(json!({}));

        let a = e
            .parse(
                200,
                &body(include_str!("responses/openrouter_error.json")),
                2,
            )
            .unwrap_err();
        let b = e
            .parse(429, &body(include_str!("responses/rate_limited.json")), 2)
            .unwrap_err();
        let c = e
            .parse(
                413,
                &body(include_str!("responses/payload_too_large.json")),
                2,
            )
            .unwrap_err();
        let d = e.parse(502, &Value::Null, 2).unwrap_err();

        assert_eq!(
            a,
            EmbedError::Status {
                status: 402,
                code: Some("insufficient_credits".into()),
                retry_after: None
            }
        );
        assert_eq!(
            b,
            EmbedError::Status {
                status: 429,
                code: Some("rate_limit_error".into()),
                retry_after: None
            }
        );
        assert!(b.is_transient() && d.is_transient() && !a.is_transient() && !c.is_transient());
        for error in [a, b, c, d] {
            assert!(
                !error.to_string().contains("Insufficient")
                    && !error.to_string().contains("Rate limit")
            );
        }
    }

    #[test]
    fn a_success_that_does_not_embed_each_text_once_is_refused() {
        let e = embedder(json!({}));
        let cases = [
            json!({"data": [{"index": 0, "embedding": [1.0]}]}),
            json!({"data": [
                {"index": 0, "embedding": [1.0]},
                {"index": 0, "embedding": [1.0]}
            ]}),
            json!({"data": [
                {"index": 0, "embedding": [1.0]},
                {"index": 2, "embedding": [1.0]}
            ]}),
            json!({"data": [
                {"index": 0, "embedding": [1.0]},
                {"index": 1, "embedding": [1.0, 2.0]}
            ]}),
            json!({"data": [
                {"index": 0, "embedding": []},
                {"index": 1, "embedding": []}
            ]}),
            // base64 is what `encoding_format` would give, and it is not asked for.
            json!({"data": [
                {"index": 0, "embedding": "AAAA"},
                {"index": 1, "embedding": "AAAA"}
            ]}),
            json!({"unexpected": true}),
            Value::Null,
        ];
        for case in cases {
            let error = e.parse(200, &case, 2).unwrap_err();
            assert!(matches!(error, EmbedError::UnexpectedResponse(_)), "{case}");
        }
    }
}
