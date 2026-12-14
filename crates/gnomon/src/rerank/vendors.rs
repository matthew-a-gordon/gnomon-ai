//! The vendors' rerank APIs (`docs/research/pipeline.md`, section 4). Each
//! asks for every document to be ranked, and reads the ranking back.

use reqwest::header::{HeaderValue, InvalidHeaderValue};
use serde_json::{Value, json};

use super::{Ranked, RerankApi};
use crate::model::HttpError;
use crate::model::http::{HttpRequest, secret, status_code};

/// The `authorization` header, when there is a key.
fn bearer(key: Option<&str>) -> Result<Vec<(&'static str, HeaderValue)>, InvalidHeaderValue> {
    key.map(|key| secret(&format!("Bearer {key}")).map(|value| ("authorization", value)))
        .into_iter()
        .collect()
}

/// Cohere's Rerank v2, and OpenRouter's, which has the same shape.
pub(super) struct Cohere {
    url: String,
    model: String,
    headers: Vec<(&'static str, HeaderValue)>,
}

impl Cohere {
    pub fn new(
        url: String,
        model: String,
        key: Option<&str>,
    ) -> Result<Cohere, InvalidHeaderValue> {
        Ok(Cohere {
            url,
            model,
            headers: bearer(key)?,
        })
    }
}

impl RerankApi for Cohere {
    fn request(&self, query: &str, documents: &[String]) -> HttpRequest {
        HttpRequest {
            url: self.url.clone(),
            headers: self.headers.clone(),
            body: json!({
                "model": self.model,
                "query": query,
                "documents": documents,
                "top_n": documents.len(),
            }),
        }
    }

    fn parse(&self, status: u16, body: &Value, count: usize) -> Result<Vec<Ranked>, HttpError> {
        ranked(status, body, &body["results"], "relevance_score", count)
    }
}

/// Voyage's rerank.
pub(super) struct Voyage {
    url: String,
    model: String,
    headers: Vec<(&'static str, HeaderValue)>,
}

impl Voyage {
    pub fn new(
        url: String,
        model: String,
        key: Option<&str>,
    ) -> Result<Voyage, InvalidHeaderValue> {
        Ok(Voyage {
            url,
            model,
            headers: bearer(key)?,
        })
    }
}

impl RerankApi for Voyage {
    fn request(&self, query: &str, documents: &[String]) -> HttpRequest {
        HttpRequest {
            url: self.url.clone(),
            headers: self.headers.clone(),
            body: json!({
                "model": self.model,
                "query": query,
                "documents": documents,
                "top_k": documents.len(),
            }),
        }
    }

    fn parse(&self, status: u16, body: &Value, count: usize) -> Result<Vec<Ranked>, HttpError> {
        // Voyage's reference puts the ranking under `data`. Its guide
        // calls it `results`.
        let list = if body["data"].is_array() {
            &body["data"]
        } else {
            &body["results"]
        };
        ranked(status, body, list, "relevance_score", count)
    }
}

/// Jina's rerank, and vLLM's, which conforms to it.
pub(super) struct Jina {
    url: String,
    model: String,
    headers: Vec<(&'static str, HeaderValue)>,
}

impl Jina {
    pub fn new(url: String, model: String, key: Option<&str>) -> Result<Jina, InvalidHeaderValue> {
        Ok(Jina {
            url,
            model,
            headers: bearer(key)?,
        })
    }
}

impl RerankApi for Jina {
    fn request(&self, query: &str, documents: &[String]) -> HttpRequest {
        HttpRequest {
            url: self.url.clone(),
            headers: self.headers.clone(),
            body: json!({
                "model": self.model,
                "query": query,
                "documents": documents,
                "top_n": documents.len(),
                // Both echo each document unless told not to, and the echo
                // counts against the response cap.
                "return_documents": false,
            }),
        }
    }

    fn parse(&self, status: u16, body: &Value, count: usize) -> Result<Vec<Ranked>, HttpError> {
        ranked(status, body, &body["results"], "relevance_score", count)
    }
}

/// Hugging Face's text-embeddings-inference. It serves one model, so the
/// request names none, and it answers with a bare array.
pub(super) struct Tei {
    url: String,
    headers: Vec<(&'static str, HeaderValue)>,
}

impl Tei {
    pub fn new(url: String, key: Option<&str>) -> Result<Tei, InvalidHeaderValue> {
        Ok(Tei {
            url,
            headers: bearer(key)?,
        })
    }
}

impl RerankApi for Tei {
    fn request(&self, query: &str, documents: &[String]) -> HttpRequest {
        HttpRequest {
            url: self.url.clone(),
            headers: self.headers.clone(),
            // A document over the model's length is cut, not refused.
            body: json!({"query": query, "texts": documents, "truncate": true}),
        }
    }

    fn parse(&self, status: u16, body: &Value, count: usize) -> Result<Vec<Ranked>, HttpError> {
        ranked(status, body, body, "score", count)
    }
}

/// The ranking in `list`, an array of objects with an `index` and a number
/// under `score_key`. It must hold each of `count` documents once.
///
/// A status that is not a success, or an `error` in a success body as
/// OpenRouter sends one, is an error that holds only an identifier.
fn ranked(
    status: u16,
    body: &Value,
    list: &Value,
    score_key: &str,
    count: usize,
) -> Result<Vec<Ranked>, HttpError> {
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
        return Err(HttpError::Status {
            status,
            code: status_code(codes),
            retry_after: None,
        });
    }
    if !error.is_null() {
        return Err(HttpError::UnexpectedResponse(
            "it is a success that holds an error",
        ));
    }

    let Some(list) = list.as_array() else {
        return Err(HttpError::UnexpectedResponse("it has no list of results"));
    };
    if list.len() != count {
        return Err(HttpError::UnexpectedResponse(
            "it does not rank each document once",
        ));
    }
    let mut seen = vec![false; count];
    let mut out = Vec::with_capacity(count);
    for item in list {
        let index = item["index"]
            .as_u64()
            .and_then(|index| usize::try_from(index).ok())
            .filter(|index| *index < count);
        let score = item[score_key].as_f64().filter(|score| score.is_finite());
        let (Some(index), Some(score)) = (index, score) else {
            return Err(HttpError::UnexpectedResponse(
                "a result has no valid index and score",
            ));
        };
        if std::mem::replace(&mut seen[index], true) {
            return Err(HttpError::UnexpectedResponse(
                "it does not rank each document once",
            ));
        }
        out.push(Ranked { index, score });
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::{Cohere, Jina, Tei, Voyage};
    use crate::model::HttpError;
    use crate::rerank::{Ranked, RerankApi};

    fn documents() -> Vec<String> {
        ["a", "b", "c"].map(str::to_owned).to_vec()
    }

    fn body(text: &str) -> Value {
        serde_json::from_str(text).unwrap_or_default()
    }

    fn order(ranked: Vec<Ranked>) -> Vec<(usize, f64)> {
        ranked.into_iter().map(|r| (r.index, r.score)).collect()
    }

    fn cohere() -> Cohere {
        Cohere::new(
            "https://openrouter.ai/api/v1/rerank".into(),
            "cohere/rerank-v3.5".into(),
            Some("sk-secret"),
        )
        .unwrap()
    }

    #[test]
    fn cohere_posts_the_model_query_and_documents_with_a_bearer_key() {
        let request = cohere().request("who?", &documents());

        assert_eq!(request.url, "https://openrouter.ai/api/v1/rerank");
        assert_eq!(
            request.body,
            json!({
                "model": "cohere/rerank-v3.5",
                "query": "who?",
                "documents": ["a", "b", "c"],
                "top_n": 3
            })
        );
        let (name, value) = &request.headers[0];
        assert_eq!(*name, "authorization");
        assert_eq!(value.to_str().unwrap(), "Bearer sk-secret");
        assert!(value.is_sensitive());
    }

    #[test]
    fn cohere_reads_its_own_response_and_openrouters() {
        let own = include_str!("responses/cohere.json");
        let routed = include_str!("responses/openrouter.json");

        let own = cohere().parse(200, &body(own), 3).unwrap();
        let routed = cohere().parse(200, &body(routed), 3).unwrap();

        assert_eq!(order(own), [(2, 0.91), (0, 0.37), (1, 0.02)]);
        assert_eq!(order(routed), [(1, 0.88), (2, 0.51), (0, 0.04)]);
    }

    #[test]
    fn a_response_captured_live_from_openrouter_is_read() {
        // Captured from OpenRouter's /rerank with the Cohere model, for the
        // query "who owns Acme Ltd?" over three documents.
        let live = include_str!("responses/openrouter_live.json");

        let ranked = cohere().parse(200, &body(live), 3).unwrap();

        let order: Vec<usize> = ranked.iter().map(|r| r.index).collect();
        assert_eq!(order, [1, 2, 0], "the document that names the owner leads");
        assert!(ranked.windows(2).all(|w| w[0].score > w[1].score));
    }

    #[test]
    fn an_error_openrouter_sends_in_a_success_is_a_status_with_its_own_code() {
        let reply = include_str!("responses/openrouter_error.json");

        let error = cohere().parse(200, &body(reply), 3).unwrap_err();

        let code = Some("insufficient_credits".to_owned());
        assert_eq!(
            error,
            HttpError::Status {
                status: 402,
                code,
                retry_after: None
            }
        );
    }

    #[test]
    fn a_status_that_is_not_a_success_keeps_only_an_identifier_of_the_vendors_error() {
        let limited = include_str!("responses/rate_limited.json");
        let tei = include_str!("responses/tei_batch_too_large.json");

        let a = cohere().parse(429, &body(limited), 3).unwrap_err();
        let b = tei_api().parse(413, &body(tei), 3).unwrap_err();
        let c = cohere()
            .parse(502, &body("<html>bad gateway</html>"), 3)
            .unwrap_err();

        let code = Some("rate_limit_error".to_owned());
        assert_eq!(
            a,
            HttpError::Status {
                status: 429,
                code,
                retry_after: None
            }
        );
        assert!(a.is_transient());
        // TEI's `Validation` is not an identifier, and its message would
        // quote the request.
        assert_eq!(
            b,
            HttpError::Status {
                status: 413,
                code: None,
                retry_after: None
            }
        );
        assert!(!b.is_transient());
        assert_eq!(
            c,
            HttpError::Status {
                status: 502,
                code: None,
                retry_after: None
            }
        );
        assert!(c.is_transient());
        for error in [a, b, c] {
            assert!(!error.to_string().contains("batch size"));
        }
    }

    fn voyage() -> Voyage {
        Voyage::new(
            "https://api.voyageai.com/v1/rerank".into(),
            "rerank-2.5".into(),
            None,
        )
        .unwrap()
    }

    #[test]
    fn voyage_asks_for_top_k_and_reads_the_ranking_under_data_or_results() {
        let request = voyage().request("q", &documents());
        assert_eq!(request.body["top_k"], 3);
        assert!(request.body.get("top_n").is_none());
        assert!(request.headers.is_empty());

        let data = voyage()
            .parse(200, &body(include_str!("responses/voyage.json")), 3)
            .unwrap();
        // The research note says `results`.
        let results = voyage()
            .parse(
                200,
                &json!({"results": [
                    {"index": 0, "relevance_score": 1.0},
                    {"index": 1, "relevance_score": 2.0},
                    {"index": 2, "relevance_score": 3.0}
                ]}),
                3,
            )
            .unwrap();

        assert_eq!(order(data), [(0, 0.4), (2, 0.9), (1, 0.1)]);
        assert_eq!(results.len(), 3);
    }

    fn jina() -> Jina {
        Jina::new(
            "http://vllm.local:8000/rerank".into(),
            "BAAI/bge-reranker-v2-m3".into(),
            None,
        )
        .unwrap()
    }

    #[test]
    fn jina_reads_its_response() {
        let request = jina().request("q", &documents());
        assert_eq!(request.body["top_n"], 3);

        let ranked = jina()
            .parse(200, &body(include_str!("responses/jina.json")), 3)
            .unwrap();

        assert_eq!(order(ranked), [(0, 0.2), (1, 0.7), (2, 0.45)]);
    }

    /// Jina and vLLM echo every document unless asked not to, and the echo
    /// counts against the response cap.
    #[test]
    fn the_jina_request_asks_for_no_echo_of_the_documents() {
        let request = jina().request("q", &documents());

        assert_eq!(request.body["return_documents"], false);
    }

    #[test]
    fn the_jina_adapter_reads_vllms_recorded_response_so_vllm_is_a_name_for_it() {
        let ranked = jina()
            .parse(200, &body(include_str!("responses/vllm.json")), 3)
            .unwrap();

        assert_eq!(order(ranked), [(1, 0.97), (0, 0.5), (2, 0.0003)]);
    }

    fn tei_api() -> Tei {
        Tei::new("http://tei.local:8080/rerank".into(), None).unwrap()
    }

    #[test]
    fn tei_posts_texts_without_a_model_and_reads_a_bare_array() {
        let request = tei_api().request("q", &documents());
        assert_eq!(
            request.body,
            json!({"query": "q", "texts": ["a", "b", "c"], "truncate": true})
        );

        let ranked = tei_api()
            .parse(200, &body(include_str!("responses/tei.json")), 3)
            .unwrap();

        assert_eq!(order(ranked), [(2, 0.83), (0, 0.12), (1, 0.002)]);
    }

    #[test]
    fn a_success_that_does_not_rank_each_document_once_is_refused() {
        let cases = [
            json!({"results": [{"index": 0, "relevance_score": 1.0}]}),
            json!({"results": [
                {"index": 0, "relevance_score": 1.0},
                {"index": 0, "relevance_score": 1.0},
                {"index": 1, "relevance_score": 1.0}
            ]}),
            json!({"results": [
                {"index": 0, "relevance_score": 1.0},
                {"index": 1, "relevance_score": 1.0},
                {"index": 3, "relevance_score": 1.0}
            ]}),
            json!({"results": [
                {"index": 0, "relevance_score": 1.0},
                {"index": 1, "relevance_score": 1.0},
                {"index": 2, "relevance_score": "high"}
            ]}),
            json!({"unexpected": true}),
            Value::Null,
        ];
        for case in cases {
            let error = cohere().parse(200, &case, 3).unwrap_err();
            assert!(matches!(error, HttpError::UnexpectedResponse(_)), "{case}");
        }
    }
}
