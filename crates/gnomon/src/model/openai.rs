//! The adapter for OpenAI's Chat Completions API and the endpoints that have
//! the same shape, OpenRouter among them.

use reqwest::header::{HeaderValue, InvalidHeaderValue};
use serde_json::{Value, json};

use super::http::{ChatApi, HttpRequest, messages, secret, status_error};
use super::{ModelError, ModelReply, ModelRequest, ReplyUsage, schema};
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
            usage: usage(body),
        })
    }
}

/// The usage a response reports. OpenRouter adds the cost in US dollars.
fn usage(body: &Value) -> Option<ReplyUsage> {
    let usage = body["usage"].as_object()?;
    let tokens = |name: &str| usage.get(name).and_then(Value::as_u64);
    Some(ReplyUsage {
        model: body["model"].as_str().map(str::to_owned),
        input_tokens: tokens("prompt_tokens")?,
        output_tokens: tokens("completion_tokens")?,
        cost_usd: usage
            .get("cost")
            .and_then(Value::as_f64)
            .filter(|cost| cost.is_finite() && *cost >= 0.0),
    })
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
    use crate::model::http::testing::{
        both_sides_of_an_any_of, code_schema, header, kind_schema, request, schema_beside_any_of,
    };
    use crate::model::{Author, Message, ModelError, ReplyUsage, schema};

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

    /// What becomes of a reply: this adapter reads it, and it is checked.
    /// Returns the reply as read and what the check says.
    fn read(schema: &Value, content: &Value) -> (Value, Result<(), String>) {
        let text = parse_as(schema.clone(), 200, &completion(content)).unwrap();
        let reply = serde_json::from_str(&text).unwrap();
        let checked = schema::check(schema, &reply);
        (reply, checked)
    }

    /// `place` is one of two objects. Neither is closed, and the one with
    /// `city` requires nothing. So it takes a reply written for the other.
    #[test]
    fn a_reply_that_breaks_a_bound_is_repaired_though_an_open_schema_takes_it() {
        let city = json!({"type": "object", "properties": {"city": {"type": "string"}}});
        let point = json!({
            "type": "object",
            "properties": {
                "lat": {"type": "number", "maximum": 90},
                "lon": {"type": "number", "maximum": 180},
                "note": {"type": "string"}
            },
            "required": ["lat", "lon"]
        });
        let mut lat = point.clone();
        lat["properties"].as_object_mut().unwrap().remove("lon");
        lat["required"] = json!(["lat"]);
        let one = json!({"lat": 91, "note": null});
        let two = json!({"lat": 91, "lon": 181, "note": null});
        for (schemas, place) in [
            ([&city, &lat], &one),
            ([&lat, &city], &one),
            ([&city, &point], &two),
            ([&point, &city], &two),
        ] {
            let any_of = json!({"anyOf": schemas});
            for place_schema in [any_of.clone(), json!({"type": "array", "items": any_of})] {
                let is_array = place_schema.get("items").is_some();
                let schema = json!({"type": "object", "properties": {"place": place_schema}});
                let content = if is_array {
                    json!([place])
                } else {
                    place.clone()
                };

                let (reply, checked) = read(&schema, &json!({"place": content}));

                assert!(!reply.to_string().contains("note"), "{reply}");
                let violations = checked.expect_err("the reply was taken");
                assert!(
                    violations.contains("/lat must be at most 90"),
                    "{violations}"
                );
                let has_lon = violations.contains("/lon must be at most 180");
                assert_eq!(has_lon, place.get("lon").is_some(), "{violations}");
            }
        }
    }

    #[test]
    fn a_repair_does_not_ask_for_a_property_left_out_as_null() {
        let point = json!({
            "type": "object",
            "properties": {
                "lat": {"type": "number", "maximum": 90},
                "note": {"type": "string"}
            },
            "required": ["lat"]
        });
        for other in ["null", "string"] {
            let schema = json!({"type": "object", "properties": {"place": {
                "anyOf": [{"type": other}, point]
            }}});
            // The second also breaks a type, as at an endpoint that does not
            // hold the model to the schema.
            for lat in [json!(91), json!("north")] {
                let (reply, checked) = read(&schema, &json!({"place": {"lat": lat, "note": null}}));

                assert_eq!(reply, json!({"place": {"lat": lat}}));
                let violations = checked.unwrap_err();
                assert!(violations.contains("/place/lat"), "{violations}");
                assert!(!violations.contains("note"), "{violations}");
            }
        }
    }

    /// An endpoint that does not hold the model to the schema can also leave
    /// out a required property, or mix the schemas of an `anyOf`.
    #[test]
    fn a_null_for_an_optional_property_is_never_accepted() {
        let city = json!({"type": "object", "properties": {"city": {"type": "string"}}});
        let mut point = json!({
            "type": "object",
            "properties": {
                "lat": {"type": "number", "maximum": 90},
                "note": {"type": "string"}
            },
            "required": ["lat"]
        });
        let place = |schemas: [&Value; 2]| json!({"type": "object", "properties": {"place": {"anyOf": schemas}}});
        for schemas in [[&city, &point], [&point, &city]] {
            for content in [
                json!({"note": null}),
                json!({"city": "Oslo", "note": null}),
                json!({"lat": "north", "note": null}),
            ] {
                let (reply, _) = read(&place(schemas), &json!({"place": content}));
                assert!(reply["place"].get("note").is_none(), "{reply}");
            }
        }

        point["required"] = json!(["lat", "lon", "alt"]);
        for schemas in [[&city, &point], [&point, &city]] {
            let content = json!({"place": {"lat": 91, "note": null}});
            let (reply, checked) = read(&place(schemas), &content);
            assert_eq!(reply, json!({"place": {"lat": 91}}));
            let violations = checked.unwrap_err();
            assert!(
                violations.contains("/place/lat must be at most 90"),
                "{violations}"
            );
        }

        for other in [json!({"enum": ["unknown"]}), json!({"const": "unknown"})] {
            let content = json!({"place": {"lat": "north", "note": null}});
            let (_, checked) = read(&place([&other, &point]), &content);
            let violations = checked.unwrap_err();
            assert!(!violations.contains("note"), "{violations}");
        }
    }

    #[test]
    fn a_null_that_its_schema_requires_is_kept_though_another_schema_is_open() {
        let city = json!({"type": "object", "properties": {"city": {"type": "string"}}});
        let ended = json!({
            "type": "object",
            "properties": {"end": {"type": ["string", "null"]}},
            "required": ["end"]
        });
        let nested = json!({"type": "object", "properties": {"of": {"anyOf": [city]}}});
        let of_ended = json!({"type": "object", "properties": {"of": ended}, "required": ["of"]});
        let wrapped = json!({"anyOf": [city]});
        // The reply is written for `ended`. This one differs from it only by a
        // property it requires and the reply lacks.
        let incomplete = json!({
            "type": "object",
            "properties": {"end": {"type": "string"}},
            "required": ["start"]
        });
        // The reply has a list that the first has no place for, which counts
        // for each value in it, and the second one value of another type.
        let text_tags = json!({"type": "object", "properties": {
            "tags": {"type": "string"},
            "count": {"type": "integer"},
            "end": {"type": "string"}
        }});
        let list_tags = json!({
            "type": "object",
            "properties": {
                "tags": {"type": "array"},
                "count": {"type": "string"},
                "end": {"type": ["string", "null"]}
            },
            "required": ["end"]
        });
        // It is not a schema of objects, so a name it does not have does not
        // put a reply further from it.
        let anything = json!({});
        let needs_more = json!({
            "type": "object",
            "properties": {"end": {"type": "string"}, "lat": {"type": "number"}},
            "required": ["start"]
        });
        // With each, what the check of the reply as read gives: nothing, or
        // the violations it names.
        for (schemas, content, checks) in [
            ([&city, &ended], json!({"end": null}), Ok(())),
            ([&nested, &of_ended], json!({"of": {"end": null}}), Ok(())),
            ([&wrapped, &ended], json!({"end": null}), Ok(())),
            ([&incomplete, &ended], json!({"end": null}), Ok(())),
            (
                [&text_tags, &list_tags],
                json!({"tags": [1, 2, 3], "count": 1, "end": null}),
                // The null is kept for the schema that requires it, so the
                // reply fits neither.
                Err("/place fits none of its anyOf schemas: \
                     (/place/end must be of type string; /place/tags must be of type string) \
                     or (/place/count must be of type string)"),
            ),
            (
                [&anything, &needs_more],
                json!({"lat": 1, "end": null}),
                Ok(()),
            ),
        ] {
            let schema = json!({"type": "object", "properties": {"place": {"anyOf": schemas}}});
            let content = json!({"place": content});
            let (reply, checked) = read(&schema, &content);
            assert_eq!(reply, content, "{schema}");
            assert_eq!(checked, checks.map_err(str::to_owned), "{schema}");
        }
    }

    /// Only a schema with an `anyOf` at its root is sent inside an object, so
    /// any other reply keeps a property with that object's name.
    #[test]
    fn a_property_named_reply_is_not_taken_for_the_object_a_root_any_of_is_sent_in() {
        let schema = json!({"type": "object", "properties": {"reply": {"type": "object"}}});
        let content = json!({"reply": {}});
        assert_eq!(read(&schema, &content), (content, Ok(())));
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
        let schema = json!({
            "type": "object",
            "properties": {"place": schema_beside_any_of()},
            "required": ["place"]
        });
        let sent = adapter(None).request(&request(schema.clone()));

        let sent = &sent.body["response_format"]["json_schema"]["schema"];
        let place = &sent["properties"]["place"];
        let mut keywords: Vec<_> = place.as_object().unwrap().keys().collect();
        keywords.sort();
        assert_eq!(keywords, ["anyOf", "description"]);
        assert_eq!(
            place["anyOf"][1],
            json!({
                "type": "object",
                "properties": {"a": {"type": "string"}, "note": {"type": "string"}},
                "required": ["a", "note"],
                "additionalProperties": false
            })
        );
        let body = completion(&json!({"place": {"a": "x", "b": 1, "note": null}}));
        let reply = parse_as(schema, 200, &body).unwrap();
        assert_eq!(reply, json!({"place": {"a": "x", "b": 1}}).to_string());
    }

    /// OpenAI refuses an `anyOf` as the root, so that schema is sent inside an
    /// object, and its reply is taken out of that.
    #[test]
    fn an_any_of_at_the_root_is_sent_as_a_property_of_an_object() {
        let schema = schema_beside_any_of();
        let sent = adapter(None).request(&request(schema.clone()));

        let sent = &sent.body["response_format"]["json_schema"]["schema"];
        assert_eq!(sent["type"], "object");
        assert_eq!(sent.get("anyOf"), None);
        assert_eq!(sent["required"], json!(["reply"]));
        assert_eq!(sent["additionalProperties"], false);
        let schemas = sent["properties"]["reply"]["anyOf"].as_array().unwrap();
        assert_eq!(schemas.len(), 2);

        let asked = json!({"a": "x", "b": 1});
        let written = json!({"a": "x", "b": 1, "note": null});
        assert_eq!(
            read(&schema, &json!({"reply": written})),
            (asked.clone(), Ok(()))
        );
        // An endpoint that does not hold the model to the schema.
        assert_eq!(read(&schema, &written), (asked, Ok(())));
        assert_eq!(read(&schema, &json!(1)).0, json!(1));

        // A schema may have a property with the same name.
        let own = json!({"anyOf": [{
            "type": "object",
            "properties": {"reply": {"type": "string"}},
            "required": ["reply"]
        }]});
        let asked = json!({"reply": "yes"});
        for written in [json!({"reply": asked}), asked.clone()] {
            assert_eq!(read(&own, &written), (asked.clone(), Ok(())));
        }
    }

    #[test]
    fn a_reply_that_satisfies_both_sides_of_an_any_of_is_allowed_by_the_schema_sent() {
        for (schema, reply) in both_sides_of_an_any_of() {
            let sent = adapter(None).request(&request(schema.clone()));

            assert_eq!(schema::check(&schema, &reply), Ok(()));
            let sent = &sent.body["response_format"]["json_schema"]["schema"];
            assert_eq!(schema::check(sent, &reply), Ok(()), "{sent}");
        }
    }

    #[test]
    fn a_property_named_on_both_sides_of_an_any_of_is_sent_with_both_its_schemas() {
        let sent = adapter(None).request(&request(code_schema()));

        let item = &sent.body["response_format"]["json_schema"]["schema"]["properties"]["item"];
        assert_eq!(
            item["anyOf"][0]["properties"]["code"],
            json!({"type": "string", "maxLength": 3})
        );
    }

    /// It is past the limit on copying, so it is sent as it was asked for.
    /// Closed, it would refuse the properties on one side or the other.
    #[test]
    fn an_any_of_too_large_to_spread_is_not_sent_stricter() {
        let named = |start: &str, count| -> Value {
            let one = |i| (format!("{start}{i}"), json!({"type": "string"}));
            (0..count)
                .map(one)
                .collect::<serde_json::Map<_, _>>()
                .into()
        };
        let schemas: Vec<Value> = (0..40)
            .map(|i| json!({"type": "object", "properties": named(&format!("inside{i}_"), 1)}))
            .collect();
        let home = json!({
            "type": "object",
            "properties": named("beside", 300),
            "anyOf": schemas
        });
        let schema = json!({"type": "object", "properties": {"home": home}, "required": ["home"]});
        let reply = json!({"home": {"beside1": "a", "inside1_0": "b"}});

        let sent = adapter(None).request(&request(schema.clone()));

        let sent = &sent.body["response_format"]["json_schema"]["schema"];
        assert_eq!(sent["properties"]["home"], schema["properties"]["home"]);
        assert_eq!(read(&schema, &reply), (reply, Ok(())));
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

    /// Twice the work at each level would take hours.
    #[test]
    fn a_reply_to_many_nested_any_ofs_is_read_and_checked_at_once() {
        let mut schema = json!({"type": "integer", "maximum": 100});
        for _ in 0..30 {
            schema = json!({"anyOf": [{"type": "null"}, schema]});
        }
        let schema = json!({"type": "object", "properties": {"value": schema}});

        for (value, bound_broken) in [(100, None), (101, Some("must be at most 100"))] {
            let started = std::time::Instant::now();
            let reply = json!({"value": value});
            let (read, checked) = read(&schema, &reply);
            assert!(started.elapsed().as_secs() < 10);
            assert_eq!(read, reply);
            match bound_broken {
                None => assert_eq!(checked, Ok(())),
                Some(rule) => {
                    let why = checked.unwrap_err();
                    assert!(why.contains(rule), "{why}");
                }
            }
        }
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
            assert_eq!(
                parse(sent, body),
                Err(ModelError::Status {
                    status,
                    code,
                    retry_after: None
                })
            );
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

    #[test]
    fn the_reply_carries_the_usage_and_the_cost_openrouter_reports() {
        let reply = adapter(None)
            .parse(
                &request(kind_schema()),
                200,
                &json!({
                    "model": "anthropic/claude-sonnet-5-5",
                    "choices": [{"message": {"content": "{}"}, "finish_reason": "stop"}],
                    "usage": {"prompt_tokens": 120, "completion_tokens": 30, "cost": 0.00042}
                }),
            )
            .unwrap();
        assert_eq!(
            reply.usage,
            Some(ReplyUsage {
                model: Some("anthropic/claude-sonnet-5-5".into()),
                input_tokens: 120,
                output_tokens: 30,
                cost_usd: Some(0.00042),
            })
        );
    }

    #[test]
    fn a_response_with_no_cost_or_no_usage_reports_none() {
        let parse = |body: Value| {
            adapter(None)
                .parse(&request(kind_schema()), 200, &body)
                .unwrap()
                .usage
        };
        let choices = json!([{"message": {"content": "{}"}, "finish_reason": "stop"}]);
        let no_cost = parse(json!({
            "choices": choices,
            "usage": {"prompt_tokens": 5, "completion_tokens": 6}
        }));
        assert_eq!(
            no_cost.map(|u| (u.input_tokens, u.cost_usd)),
            Some((5, None))
        );
        let negative = parse(json!({
            "choices": choices,
            "usage": {"prompt_tokens": 5, "completion_tokens": 6, "cost": -0.5}
        }));
        assert_eq!(
            negative.map(|u| (u.input_tokens, u.cost_usd)),
            Some((5, None))
        );
        assert_eq!(parse(json!({"choices": choices})), None);
    }
}
