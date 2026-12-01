//! The adapter for OpenAI's Chat Completions API and the endpoints that have
//! the same shape, OpenRouter among them.

use reqwest::header::{HeaderValue, InvalidHeaderValue};
use serde_json::{Value, json};

use super::http::{ChatApi, HttpRequest, messages, secret, status_error};
use super::{ModelError, ModelReply, ModelRequest, schema};
use crate::config::ChatModelConfig;

/// OpenAI's Chat Completions API.
pub(super) struct OpenAi {
    url: String,
    model: String,
    /// The whole `authorization` header: `Bearer` and the key.
    authorization: Option<HeaderValue>,
}

impl OpenAi {
    pub fn new(config: &ChatModelConfig, key: Option<&str>) -> Result<OpenAi, InvalidHeaderValue> {
        Ok(OpenAi {
            url: config.base_url.join("chat/completions"),
            model: config.model.clone(),
            authorization: key
                .map(|key| secret(&format!("Bearer {key}")))
                .transpose()?,
        })
    }
}

impl ChatApi for OpenAi {
    fn request(&self, request: &ModelRequest) -> HttpRequest {
        let mut turns = vec![json!({"role": "system", "content": request.instructions})];
        turns.extend(messages(request));
        HttpRequest {
            url: self.url.clone(),
            headers: self
                .authorization
                .clone()
                .map(|value| ("authorization", value))
                .into_iter()
                .collect(),
            body: json!({
                "model": self.model,
                "messages": turns,
                "response_format": {"type": "json_schema", "json_schema": {
                    "name": "reply",
                    "strict": true,
                    "schema": schema::for_openai(&request.schema),
                }},
            }),
        }
    }

    fn parse(
        &self,
        request: &ModelRequest,
        status: u16,
        body: &Value,
    ) -> Result<ModelReply, ModelError> {
        let choice = &body["choices"][0];
        let is_success = (200..300).contains(&status);
        // OpenRouter sends status 200 before the model replies, so a later
        // error is in the body, or beside a reply it cut short.
        let error = [&body["error"], &choice["error"]]
            .into_iter()
            .find(|error| !error.is_null());
        if let Some(error) = error {
            return Err(vendor_error((!is_success).then_some(status), error));
        }
        if !is_success {
            return Err(status_error(status, []));
        }

        let Some(message) = choice["message"].as_object() else {
            return Err(ModelError::UnexpectedResponse("it has no message"));
        };
        let refusal = message.get("refusal").and_then(Value::as_str);
        if let Some(reason) = refusal.filter(|reason| !reason.is_empty()) {
            let reason = reason.to_owned();
            return Err(ModelError::Refused { reason });
        }
        match choice["finish_reason"].as_str() {
            Some("length") => return Err(ModelError::CutOff),
            Some(reason @ "content_filter") => {
                let reason = reason.to_owned();
                return Err(ModelError::Refused { reason });
            }
            // Servers differ in the names they give a finished reply.
            _ => {}
        }
        let text = message.get("content").and_then(Value::as_str);
        Ok(ModelReply {
            text: schema::from_openai(&request.schema, text.unwrap_or_default()),
        })
    }
}

/// The error a body holds. `status` is the response's, or `None` when the
/// response is a success and the error gives its own status.
///
/// OpenRouter reports its providers' refusals and its own moderation as
/// errors. Their messages and `flagged_input` quote the prompt, so only the
/// names they give are kept.
fn vendor_error(status: Option<u16>, error: &Value) -> ModelError {
    let error_type = &error["metadata"]["error_type"];
    if let Some(reason @ ("refusal" | "content_policy_violation")) = error_type.as_str() {
        let reason = reason.to_owned();
        return ModelError::Refused { reason };
    }
    if let Some(reasons) = error["metadata"]["reasons"].as_array() {
        let reasons: Vec<&str> = reasons.iter().filter_map(Value::as_str).collect();
        let reason = reasons.join(", ");
        return ModelError::Refused { reason };
    }
    let own_status = || u16::try_from(error["code"].as_u64()?).ok();
    match status.or_else(own_status) {
        Some(status) => status_error(status, [&error["code"], error_type, &error["type"]]),
        None => ModelError::UnexpectedResponse("it is a success that holds an error"),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::OpenAi;
    use crate::config::{BaseUrl, ChatAdapter, ChatModelConfig};
    use crate::model::http::ChatApi;
    use crate::model::http::testing::{header, kind_schema, request, schema_beside_any_of};
    use crate::model::{Author, Message, ModelError};

    fn adapter(key: Option<&str>) -> OpenAi {
        let config = ChatModelConfig {
            adapter: ChatAdapter::Openai,
            base_url: BaseUrl::try_from("https://openrouter.ai/api/v1".to_owned()).unwrap(),
            model: "example/example-model".into(),
            api_key_env: None,
        };
        OpenAi::new(&config, key).unwrap()
    }

    fn parse_as(schema: Value, status: u16, body: &str) -> Result<String, ModelError> {
        adapter(None)
            .parse(
                &request(schema),
                status,
                &serde_json::from_str(body).unwrap_or_default(),
            )
            .map(|reply| reply.text)
    }

    fn parse(status: u16, body: &str) -> Result<String, ModelError> {
        parse_as(kind_schema(), status, body)
    }

    #[test]
    fn the_request_requires_every_property_and_lets_the_optional_ones_be_null() {
        let mut request = request(kind_schema());
        request.messages.push(Message {
            author: Author::Assistant,
            text: "{}".into(),
        });

        let sent = adapter(Some("sk-secret")).request(&request);

        assert_eq!(sent.url, "https://openrouter.ai/api/v1/chat/completions");
        assert_eq!(
            sent.headers,
            [("authorization", header("Bearer sk-secret"))]
        );
        assert!(!format!("{:?}", sent.headers).contains("sk-secret"));
        let or_null = |schema: Value| json!({"anyOf": [schema, {"type": "null"}]});
        assert_eq!(
            sent.body,
            json!({
                "model": "example/example-model",
                "messages": [
                    {"role": "system", "content": "Describe the Node."},
                    {"role": "user", "content": "Ada joined Acme."},
                    {"role": "assistant", "content": "{}"}
                ],
                "response_format": {"type": "json_schema", "json_schema": {
                    "name": "reply",
                    "strict": true,
                    "schema": {
                        "type": "object",
                        "properties": {
                            "name": {"type": "string", "minLength": 1, "maxLength": 80},
                            "age": or_null(
                                json!({"type": "integer", "minimum": 0, "exclusiveMaximum": 150})
                            ),
                            "minimum": or_null(
                                json!({"type": "number", "maximum": 5, "exclusiveMinimum": 0})
                            ),
                            "homes": or_null(json!({
                                "type": "array", "minItems": 2, "maxItems": 9,
                                "items": {
                                    "type": "object",
                                    "properties": {
                                        "city": {"type": "string"},
                                        "until": or_null(
                                            json!({"type": "string", "format": "date"})
                                        )
                                    },
                                    "required": ["city", "until"],
                                    "additionalProperties": false
                                }
                            })),
                            "ended": or_null(json!({"anyOf": [
                                {"type": "boolean"},
                                {
                                    "type": "object",
                                    "properties": {
                                        "why": or_null(
                                            json!({"type": "string", "enum": ["moved"]})
                                        )
                                    },
                                    "required": ["why"],
                                    "additionalProperties": false
                                }
                            ]}))
                        },
                        "required": ["age", "ended", "homes", "minimum", "name"],
                        "additionalProperties": false
                    }
                }}
            })
        );
    }

    #[test]
    fn an_endpoint_with_no_key_is_sent_none() {
        let sent = adapter(None).request(&request(kind_schema()));
        assert!(sent.headers.is_empty());
    }

    #[test]
    fn a_null_for_an_optional_property_is_left_out_of_the_reply() {
        let reply = parse(200, include_str!("responses/openai/completion.json")).unwrap();
        let reply: Value = serde_json::from_str(&reply).unwrap();
        // To the Store a null ends a property, and the Episode did not say so.
        assert_eq!(reply, json!({"name": "Ada", "homes": [{"city": "London"}]}));
    }

    #[test]
    fn a_null_is_left_out_of_the_anyof_schema_it_fits_and_kept_where_it_is_required() {
        let schema = json!({
            "type": "object",
            "properties": {
                "end": {"type": ["string", "null"]},
                "place": {"anyOf": [
                    {
                        "type": "object",
                        "properties": {"city": {"type": "string"}},
                        "required": ["city"]
                    },
                    {
                        "type": "object",
                        "properties": {"lat": {"type": "number"}, "note": {"type": "string"}},
                        "required": ["lat"]
                    }
                ]}
            },
            "required": ["end", "place"]
        });
        let content = json!({"end": null, "place": {"lat": 1.5, "note": null}}).to_string();
        let body = json!({"choices": [{"message": {"content": content}, "finish_reason": "stop"}]});

        let reply = parse_as(schema, 200, &body.to_string()).unwrap();

        let reply: Value = serde_json::from_str(&reply).unwrap();
        assert_eq!(reply, json!({"end": null, "place": {"lat": 1.5}}));
    }

    /// A reply in `content`, as a completion.
    fn completion(content: &Value) -> String {
        let content = content.to_string();
        json!({"choices": [{"message": {"content": content}, "finish_reason": "stop"}]}).to_string()
    }

    #[test]
    fn a_null_is_left_out_of_an_any_of_schema_whose_bound_the_reply_breaks() {
        let schema = json!({"type": "object", "properties": {"place": {"anyOf": [
            {"type": "object", "properties": {"city": {"type": "string"}}, "required": ["city"]},
            {
                "type": "object",
                "properties": {
                    "lat": {"type": "number", "maximum": 90},
                    "note": {"type": "string"}
                },
                "required": ["lat"]
            }
        ]}}});
        let body = completion(&json!({"place": {"lat": 91, "note": null}}));

        let reply = parse_as(schema, 200, &body).unwrap();

        assert_eq!(reply, json!({"place": {"lat": 91}}).to_string());
    }

    #[test]
    fn a_null_is_left_out_though_an_earlier_any_of_schema_takes_any_object() {
        let schema = json!({"anyOf": [
            {"type": "object", "properties": {"city": {"type": "string"}}},
            {"type": "object", "properties": {
                "lat": {"type": "number"},
                "note": {"type": "string"}
            }}
        ]});
        let body = completion(&json!({"lat": 1, "note": null}));
        let reply = parse_as(schema, 200, &body).unwrap();
        assert_eq!(reply, json!({"lat": 1}).to_string());
    }

    #[test]
    fn the_keywords_beside_an_any_of_are_sent_inside_it_and_its_nulls_are_left_out() {
        let sent = adapter(None).request(&request(schema_beside_any_of()));

        let schema = &sent.body["response_format"]["json_schema"]["schema"];
        let mut keywords: Vec<_> = schema.as_object().unwrap().keys().collect();
        keywords.sort();
        assert_eq!(keywords, ["anyOf", "description"]);
        assert_eq!(
            schema["anyOf"][1],
            json!({
                "type": "object",
                "properties": {"a": {"type": "string"}, "note": {"type": "string"}},
                "required": ["a", "note"],
                "additionalProperties": false
            })
        );
        let body = completion(&json!({"a": "x", "b": 1, "note": null}));
        let reply = parse_as(schema_beside_any_of(), 200, &body).unwrap();
        assert_eq!(reply, json!({"a": "x", "b": 1}).to_string());
    }

    /// A Tenant registers Kinds, and the Store takes about 32 levels. Copied
    /// in full, this schema would double at each.
    #[test]
    fn a_small_schema_cannot_become_a_huge_request() {
        let mut schema = json!({"type": "string"});
        for _ in 0..30 {
            schema = json!({
                "type": "object",
                "properties": {"a": schema},
                "anyOf": [{"required": ["a"]}, {"properties": {"b": {"type": "null"}}}]
            });
        }
        let smallest = schema.to_string().len();

        let sent = adapter(None).request(&request(schema.clone()));
        let reply = parse_as(schema, 200, &completion(&json!({"a": null}))).unwrap();

        let size = sent.body.to_string().len();
        assert!(size < 1_000_000, "{smallest} bytes became {size}");
        assert!(reply.len() < 100, "{reply}");
    }

    #[test]
    fn a_reply_that_is_not_json_or_is_empty_is_passed_on_as_it_is() {
        for (content, text) in [(json!("Sure! {"), "Sure! {"), (json!(null), "")] {
            let body =
                json!({"choices": [{"message": {"content": content}, "finish_reason": "stop"}]});
            assert_eq!(parse(200, &body.to_string()).unwrap(), text);
        }
    }

    #[test]
    fn a_completion_that_reached_its_length_was_cut_off() {
        let reply = parse(200, include_str!("responses/openai/cut_off.json"));
        assert_eq!(reply, Err(ModelError::CutOff));
    }

    #[test]
    fn a_refusal_gives_its_reason_however_the_vendor_reports_it() {
        let filtered = json!({
            "choices": [{"message": {"content": ""}, "finish_reason": "content_filter"}]
        })
        .to_string();
        for (status, body, reason) in [
            (
                200,
                include_str!("responses/openai/refusal.json"),
                "I'm sorry, I can't assist with that request.",
            ),
            (200, filtered.as_str(), "content_filter"),
            // Neither repeats the Episode, which both bodies quote.
            (
                403,
                include_str!("responses/openai/openrouter_refusal.json"),
                "refusal",
            ),
            (
                403,
                include_str!("responses/openai/openrouter_moderation.json"),
                "violence, harassment",
            ),
            // After generation starts, the same error comes with a 200.
            (
                200,
                include_str!("responses/openai/openrouter_refusal.json"),
                "refusal",
            ),
        ] {
            let reason = reason.to_owned();
            assert_eq!(parse(status, body), Err(ModelError::Refused { reason }));
        }
    }

    #[test]
    fn an_error_gives_its_status_and_code_even_inside_a_success() {
        let key_repeated = json!({"error": {
            "message": "Incorrect API key provided: sk-secret.",
            "type": "invalid_request_error",
            "code": "Incorrect API key sk-secret"
        }})
        .to_string();
        for (sent, body, status, code) in [
            (
                429,
                include_str!("responses/openai/rate_limited.json"),
                429,
                Some("rate_limit_exceeded"),
            ),
            (
                200,
                include_str!("responses/openai/openrouter_upstream_error.json"),
                502,
                Some("provider_unavailable"),
            ),
            (
                200,
                include_str!("responses/openai/openrouter_error.json"),
                429,
                None,
            ),
            // A code that is not an identifier can repeat what was sent.
            (401, &key_repeated, 401, Some("invalid_request_error")),
            (503, "<html>sk-secret</html>", 503, None),
        ] {
            let code = code.map(str::to_owned);
            assert_eq!(parse(sent, body), Err(ModelError::Status { status, code }));
        }
    }

    #[test]
    fn a_success_that_is_no_completion_is_unexpected() {
        for body in [
            json!("<html>"),
            json!({"choices": []}),
            json!({"choices": [{"finish_reason": "stop"}]}),
            json!({"error": {"code": "none", "message": "a"}}),
        ] {
            let reply = parse(200, &body.to_string());
            assert!(
                matches!(reply, Err(ModelError::UnexpectedResponse(_))),
                "{body}: {reply:?}"
            );
        }
    }
}
