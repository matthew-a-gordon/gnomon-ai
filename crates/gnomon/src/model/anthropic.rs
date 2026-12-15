//! The adapter for Anthropic's Messages API.

use reqwest::header::{HeaderValue, InvalidHeaderValue};
use serde_json::{Value, json};

use super::http::{ChatApi, HttpRequest, messages, secret, status_error};
use super::{ModelError, ModelReply, ModelRequest, ReplyUsage, schema};
use crate::config::ChatModelConfig;

/// The version of the API that the request and response here are.
const VERSION: &str = "2026-10-21";

/// The most tokens a reply may have, which the API requires. It is a limit a
/// response can reach without streaming.
const MAX_TOKENS: u32 = 16_000;

/// Anthropic's Messages API.
pub(super) struct Anthropic {
    url: String,
    model: String,
    key: Option<HeaderValue>,
}

impl Anthropic {
    pub fn new(
        config: &ChatModelConfig,
        key: Option<&str>,
    ) -> Result<Anthropic, InvalidHeaderValue> {
        Ok(Anthropic {
            url: config.base_url.join("v1/messages"),
            model: config.model.clone(),
            key: key.map(secret).transpose()?,
        })
    }
}

impl ChatApi for Anthropic {
    fn request(&self, request: &ModelRequest) -> HttpRequest {
        let mut headers = vec![("anthropic-version", HeaderValue::from_static(VERSION))];
        headers.extend(self.key.clone().map(|key| ("x-api-key", key)));
        HttpRequest {
            url: self.url.clone(),
            headers,
            body: json!({
                "model": self.model,
                "max_tokens": MAX_TOKENS,
                "system": request.instructions,
                "messages": messages(request).collect::<Vec<_>>(),
                "output_config": {"format": {
                    "type": "json_schema",
                    "schema": schema::for_anthropic(&request.schema),
                }},
            }),
        }
    }

    fn parse(
        &self,
        _request: &ModelRequest,
        status: u16,
        body: &Value,
    ) -> Result<ModelReply, ModelError> {
        if !(200..300).contains(&status) {
            return Err(status_error(status, [&body["error"]["type"]]));
        }
        match body["stop_reason"].as_str() {
            Some("end_turn" | "stop_sequence") => {}
            Some("max_tokens") => return Err(ModelError::CutOff),
            Some("refusal") => {
                let details = &body["stop_details"];
                let parts: Vec<&str> = [&details["category"], &details["explanation"]]
                    .into_iter()
                    .filter_map(Value::as_str)
                    .collect();
                let reason = if parts.is_empty() {
                    "the vendor gave no reason".to_owned()
                } else {
                    parts.join(": ")
                };
                return Err(ModelError::Refused { reason });
            }
            Some("model_context_window_exceeded") => {
                return Err(ModelError::UnexpectedResponse(
                    "the reply filled the model's context window",
                ));
            }
            _ => {
                return Err(ModelError::UnexpectedResponse(
                    "its stop_reason is not one a reply ends with",
                ));
            }
        }
        let Some(blocks) = body["content"].as_array() else {
            return Err(ModelError::UnexpectedResponse("it has no content"));
        };
        // A block of thinking can come before the text.
        let text = blocks
            .iter()
            .filter(|block| block["type"] == "text")
            .filter_map(|block| block["text"].as_str())
            .collect();
        Ok(ModelReply {
            text,
            usage: usage(body),
        })
    }
}

/// The usage a response reports. Tokens read from or written to the cache
/// count as input.
fn usage(body: &Value) -> Option<ReplyUsage> {
    let usage = body["usage"].as_object()?;
    let tokens = |name: &str| usage.get(name).and_then(Value::as_u64);
    let cached = tokens("cache_creation_input_tokens").unwrap_or(0)
        + tokens("cache_read_input_tokens").unwrap_or(0);
    Some(ReplyUsage {
        model: body["model"].as_str().map(str::to_owned),
        input_tokens: tokens("input_tokens")?.saturating_add(cached),
        output_tokens: tokens("output_tokens")?,
        cost_usd: None,
    })
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::Anthropic;
    use crate::config::{BaseUrl, ChatAdapter, ChatModelConfig};
    use crate::model::http::ChatApi;
    use crate::model::http::testing::{
        both_sides_of_an_any_of, code_schema, header, kind_schema, request, schema_beside_any_of,
    };
    use crate::model::{Author, Message, ModelError, ReplyUsage, schema};

    fn adapter(base_url: &str) -> Anthropic {
        let config = ChatModelConfig {
            adapter: ChatAdapter::Anthropic,
            base_url: BaseUrl::try_from(base_url.to_owned()).unwrap(),
            model: "claude-opus-5-5".into(),
            api_key_env: None,
        };
        Anthropic::new(&config, Some("sk-secret")).unwrap()
    }

    fn parse(status: u16, body: &str) -> Result<String, ModelError> {
        adapter("https://api.anthropic.com")
            .parse(
                &request(kind_schema()),
                status,
                &serde_json::from_str(body).unwrap_or_default(),
            )
            .map(|reply| reply.text)
    }

    #[test]
    fn the_request_has_the_schema_without_its_bounds_as_structured_output() {
        let mut request = request(kind_schema());
        request.messages.push(Message {
            author: Author::Assistant,
            text: "{}".into(),
        });

        let sent = adapter("https://api.anthropic.com/").request(&request);

        assert_eq!(sent.url, "https://api.anthropic.com/v1/messages");
        assert_eq!(
            sent.headers,
            [
                ("anthropic-version", header("2026-10-21")),
                ("x-api-key", header("sk-secret")),
            ]
        );
        assert!(!format!("{:?}", sent.headers).contains("sk-secret"));
        assert_eq!(
            sent.body,
            json!({
                "model": "claude-opus-5-5",
                "max_tokens": 16000,
                "system": "Describe the Node.",
                "messages": [
                    {"role": "user", "content": "Ada joined Acme."},
                    {"role": "assistant", "content": "{}"}
                ],
                "output_config": {"format": {"type": "json_schema", "schema": {
                    "type": "object",
                    "properties": {
                        "name": {"type": "string"},
                        "age": {"type": "integer"},
                        // A property may have a keyword's name.
                        "minimum": {"type": "number"},
                        "homes": {"type": "array", "items": {
                            "type": "object",
                            "properties": {
                                "city": {"type": "string"},
                                "until": {"type": "string", "format": "date"}
                            },
                            "required": ["city"],
                            "additionalProperties": false
                        }},
                        "ended": {"anyOf": [
                            {"type": "boolean"},
                            {
                                "type": "object",
                                "properties": {"why": {"type": "string", "enum": ["moved"]}},
                                "additionalProperties": false
                            }
                        ]}
                    },
                    "required": ["name"],
                    "additionalProperties": false
                }}}
            })
        );
    }

    #[test]
    fn the_keywords_beside_an_any_of_are_sent_inside_each_of_its_schemas() {
        let sent = adapter("https://api.anthropic.com").request(&request(schema_beside_any_of()));

        assert_eq!(
            sent.body["output_config"]["format"]["schema"],
            json!({
                "description": "A place.",
                "anyOf": [
                    {
                        "type": "object",
                        "properties": {
                            "a": {"type": "string", "enum": ["x"]},
                            "b": {"type": "integer"},
                            "note": {"type": "string"}
                        },
                        "required": ["b", "a"],
                        "additionalProperties": false
                    },
                    {
                        "type": "object",
                        "properties": {"a": {"type": "string"}, "note": {"type": "string"}},
                        "required": ["note", "a"],
                        "additionalProperties": false
                    }
                ]
            })
        );
    }

    #[test]
    fn a_reply_that_satisfies_both_sides_of_an_any_of_is_allowed_by_the_schema_sent() {
        for (schema, reply) in both_sides_of_an_any_of() {
            let sent = adapter("https://api.anthropic.com").request(&request(schema.clone()));

            assert_eq!(schema::check(&schema, &reply), Ok(()));
            let sent = &sent.body["output_config"]["format"]["schema"];
            assert_eq!(schema::check(sent, &reply), Ok(()), "{sent}");
        }
    }

    #[test]
    fn a_property_named_on_both_sides_of_an_any_of_is_sent_with_both_its_schemas() {
        let sent = adapter("https://api.anthropic.com").request(&request(code_schema()));

        let item = &sent.body["output_config"]["format"]["schema"]["properties"]["item"];
        assert_eq!(
            item["anyOf"][0]["properties"]["code"],
            json!({"type": "string"})
        );
    }

    /// Every pair of these would pass the limit on copying.
    #[test]
    fn two_long_any_ofs_that_name_no_property_are_not_multiplied() {
        let kinds = |start: &str| -> Value {
            let kind = |i| json!({"type": "string", "const": format!("{start} kind {i}")});
            (0..100).map(kind).collect::<Vec<_>>().into()
        };
        let schema = json!({"type": "object", "properties": {"home": {
            "type": "object",
            "properties": {"kind": {"anyOf": kinds("beside")}},
            "anyOf": [{"properties": {"kind": {"anyOf": kinds("inside")}}}]
        }}});

        let sent = adapter("https://api.anthropic.com").request(&request(schema));

        let home = &sent.body["output_config"]["format"]["schema"]["properties"]["home"];
        assert_eq!(home.as_object().unwrap().len(), 1, "{home}");
        let kind = &home["anyOf"][0]["properties"]["kind"];
        assert_eq!(*kind, json!({"anyOf": kinds("inside")}));
    }

    #[test]
    fn an_any_of_whose_copies_are_under_the_limit_is_spread() {
        // Most of the 256 KiB that a schema may grow by, in one copy.
        let note = json!({"description": "d".repeat(200_000)});
        let schema = json!({"type": "object", "properties": {"home": {
            "type": "object",
            "properties": {"note": note},
            "anyOf": [{"required": ["note"]}]
        }}});

        let sent = adapter("https://api.anthropic.com").request(&request(schema));

        let home = &sent.body["output_config"]["format"]["schema"]["properties"]["home"];
        let keywords: Vec<_> = home.as_object().unwrap().keys().collect();
        assert_eq!(keywords, ["anyOf"]);
        assert_eq!(home["anyOf"][0]["properties"]["note"], note);
    }

    /// `additionalProperties` is added once for each closed object, after the
    /// limit on copying has been kept to.
    #[test]
    fn the_limit_on_copying_counts_every_byte() {
        let beside: serde_json::Map<_, _> =
            (0..1_000).map(|i| (format!("{i}"), json!({}))).collect();
        for count in (20..40).step_by(4) {
            let schemas = vec![json!({"properties": {}}); count];
            let schema = json!({"type": "object", "properties": beside, "anyOf": schemas});
            let asked = schema.to_string().len();

            let sent = adapter("https://api.anthropic.com").request(&request(schema));

            let sent = sent.body["output_config"]["format"]["schema"].to_string();
            let closed = r#","additionalProperties":false"#.len() * count;
            let copied = (sent.len() - closed).saturating_sub(asked);
            assert!(copied <= 256 * 1024, "{copied} bytes for {count} schemas");
        }
    }

    #[test]
    fn an_endpoint_with_no_key_is_sent_none() {
        let mut adapter = adapter("http://localhost:8000");
        adapter.key = None;
        let sent = adapter.request(&request(kind_schema()));
        assert!(sent.headers.iter().all(|(name, _)| *name != "x-api-key"));
    }

    #[test]
    fn a_message_is_the_text_of_its_text_blocks() {
        let reply = parse(200, include_str!("responses/anthropic/message.json"));
        assert_eq!(reply.unwrap(), r#"{"name": "Ada", "age": 36}"#);
    }

    #[test]
    fn a_message_that_reached_max_tokens_was_cut_off() {
        let reply = parse(200, include_str!("responses/anthropic/cut_off.json"));
        assert_eq!(reply, Err(ModelError::CutOff));
    }

    #[test]
    fn a_refusal_gives_its_category_and_explanation() {
        let reply = parse(200, include_str!("responses/anthropic/refusal.json"));
        let reason = "cyber: The request was declined.".to_owned();
        assert_eq!(reply, Err(ModelError::Refused { reason }));

        let bare = json!({"content": [], "stop_reason": "refusal", "stop_details": null});
        let reason = "the vendor gave no reason".to_owned();
        assert_eq!(
            parse(200, &bare.to_string()),
            Err(ModelError::Refused { reason })
        );
    }

    #[test]
    fn an_error_gives_its_status_and_type_and_not_its_message() {
        let reply = parse(529, include_str!("responses/anthropic/overloaded.json"));
        let code = Some("overloaded_error".to_owned());
        assert_eq!(
            reply,
            Err(ModelError::Status {
                status: 529,
                code,
                retry_after: None
            })
        );
    }

    /// A stage record takes a code of at most 63 characters that starts with
    /// a lowercase letter, so any other is left out.
    #[test]
    fn a_type_that_a_stage_record_would_refuse_is_left_out() {
        let longest = "a".repeat(63);
        for (kind, kept) in [
            (longest.clone(), true),
            (format!("{longest}a"), false),
            ("_overloaded".to_owned(), false),
            ("529".to_owned(), false),
        ] {
            let body = json!({"error": {"type": kind}}).to_string();
            let code = kept.then_some(kind);
            assert_eq!(
                parse(529, &body),
                Err(ModelError::Status {
                    status: 529,
                    code,
                    retry_after: None
                })
            );
        }
    }

    #[test]
    fn a_success_that_is_no_whole_message_is_unexpected() {
        for body in [
            json!("<html>"),
            json!({"content": [], "stop_reason": "model_context_window_exceeded"}),
            json!({"content": [], "stop_reason": "tool_use"}),
            json!({"stop_reason": "end_turn"}),
        ] {
            let reply = parse(200, &body.to_string());
            assert!(
                matches!(reply, Err(ModelError::UnexpectedResponse(_))),
                "{body}: {reply:?}"
            );
        }
    }

    #[test]
    fn the_reply_carries_the_usage_with_cached_tokens_counted_as_input() {
        let reply = adapter("https://api.anthropic.com")
            .parse(
                &request(kind_schema()),
                200,
                &json!({
                    "model": "claude-opus-5-5",
                    "stop_reason": "end_turn",
                    "content": [{"type": "text", "text": "{}"}],
                    "usage": {
                        "input_tokens": 100,
                        "cache_creation_input_tokens": 10,
                        "cache_read_input_tokens": 5,
                        "output_tokens": 40
                    }
                }),
            )
            .unwrap();
        assert_eq!(
            reply.usage,
            Some(ReplyUsage {
                model: Some("claude-opus-5-5".into()),
                input_tokens: 115,
                output_tokens: 40,
                cost_usd: None,
            })
        );
    }
}
