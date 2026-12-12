//! The OpenAPI 3.1 document of the HTTP API, served at
//! [`PATH`] (ADR-0017).
//!
//! It is built from [`OPERATIONS`] and the schemars schemas of each
//! operation's request and response types, so it cannot list a route the
//! server does not serve. Every route has the problem details body as its
//! `4XX` and `5XX` responses. A copy is checked in at
//! `crates/gnomon-server/openapi.json`, and a test fails when the types
//! change without it.

use gnomon::api::ErrorCode;
use gnomon::auth::Route;
use schemars::JsonSchema;
use schemars::generate::SchemaSettings;
use serde::Serialize;
use serde_json::{Map, Value, json};

use crate::http::OPERATIONS;
use crate::problem::CONTENT_TYPE;

/// Where the server serves the document.
pub const PATH: &str = "/v1/openapi.json";

/// The body of every error: RFC 9457 problem details with gnomon's stable
/// code. Only the document uses this type: [`crate::problem::Problem`]
/// writes the same members.
#[derive(Serialize, JsonSchema)]
#[schemars(rename = "Problem")]
#[allow(dead_code)]
struct ProblemSchema {
    /// Always `about:blank`.
    r#type: String,
    /// The HTTP status's reason phrase.
    title: String,
    /// The HTTP status.
    status: u16,
    /// The stable code a client matches on.
    code: ErrorCode,
    /// For a person. It may change between releases.
    detail: String,
}

/// The document, as JSON.
pub fn document() -> Value {
    let mut generator = SchemaSettings::draft2020_12()
        .with(|s| {
            s.definitions_path = "/components/schemas".into();
            s.meta_schema = None;
        })
        .into_generator();
    let problem = generator.subschema_for::<ProblemSchema>();
    let mut paths = Map::new();
    for operation in OPERATIONS {
        let request = (operation.request)(&mut generator);
        let response = (operation.response)(&mut generator);
        // A queue route takes a worker token and no user token (ADR-0018).
        let security = match operation.route {
            Route::Queue => "worker",
            Route::Api | Route::Mcp => "bearer",
            // `Route` is non-exhaustive. The test of the document builds it
            // from every operation, so a new route fails there.
            _ => unreachable!("an operation's route is one the server knows"),
        };
        paths.insert(
            format!("/v1/{}", operation.name),
            json!({
                "post": {
                    "operationId": operation.name,
                    "security": [{security: []}],
                    "requestBody": {
                        "required": true,
                        "content": {"application/json": {"schema": request}},
                    },
                    "responses": {
                        "200": {
                            "description": "The operation's answer.",
                            "content": {"application/json": {"schema": response}},
                        },
                        "4XX": {"$ref": "#/components/responses/Problem"},
                        "5XX": {"$ref": "#/components/responses/Problem"},
                    },
                }
            }),
        );
    }
    let schemas: Map<String, Value> = generator.take_definitions(true);
    json!({
        "openapi": "3.1.0",
        "info": {
            "title": "gnomon",
            "version": env!("CARGO_PKG_VERSION"),
            "description": "Every operation is `POST /v1/<operation>` with a JSON body, \
                            reads included. Every call runs as the caller its bearer \
                            token names, under row-level security.",
            "license": {"name": "Apache-2.0", "identifier": "Apache-2.0"},
        },
        "jsonSchemaDialect": "https://json-schema.org/draft/2020-12/schema",
        "security": [{"bearer": []}],
        "paths": paths,
        "components": {
            "schemas": schemas,
            "responses": {
                "Problem": {
                    "description": "RFC 9457 problem details. `code` is the stable \
                                    error code.",
                    "content": {CONTENT_TYPE: {"schema": Value::from(problem)}},
                }
            },
            "securitySchemes": {
                "bearer": {
                    "type": "http", "scheme": "bearer", "bearerFormat": "JWT",
                    "description": "A user's access token from a configured issuer.",
                },
                "worker": {
                    "type": "http", "scheme": "bearer", "bearerFormat": "JWT",
                    "description": "A worker token from the worker issuer, as \
                                    `gnomon token mint-worker` mints it. Only the queue \
                                    routes take one, and they take no user token.",
                },
            },
        },
    })
}

/// The document as the server serves it and the checked-in copy holds it:
/// pretty JSON with a final newline.
pub fn text() -> String {
    let mut text = serde_json::to_string_pretty(&document()).expect("the document serializes");
    text.push('\n');
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The checked-in copy, relative to the crate.
    const COPY: &str = "openapi.json";

    /// Set to rewrite the checked-in copy instead of comparing it.
    const UPDATE: &str = "GNOMON_TEST_UPDATE_OPENAPI";

    #[test]
    fn the_checked_in_document_matches_the_types() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(COPY);
        let built = text();
        if std::env::var_os(UPDATE).is_some() {
            std::fs::write(&path, &built).unwrap();
            return;
        }
        let copy = std::fs::read_to_string(&path).unwrap_or_default();
        assert!(
            copy == built,
            "crates/gnomon-server/{COPY} is not the document the types build. \
             Run `{UPDATE}=1 cargo nextest run -p gnomon-server openapi` and commit the file."
        );
    }

    #[test]
    fn every_operation_has_a_path_and_the_problem_responses() {
        let document = document();
        assert_eq!(document["openapi"], "3.1.0");
        let paths = document["paths"].as_object().unwrap();
        assert_eq!(paths.len(), OPERATIONS.len());
        for operation in OPERATIONS {
            let post = &paths[&format!("/v1/{}", operation.name)]["post"];
            assert_eq!(post["operationId"], operation.name);
            let worker = operation.route == Route::Queue;
            let scheme = if worker { "worker" } else { "bearer" };
            assert_eq!(
                post["security"],
                json!([{ scheme: [] }]),
                "{}",
                operation.name
            );
            for status in ["4XX", "5XX"] {
                assert_eq!(
                    post["responses"][status]["$ref"],
                    "#/components/responses/Problem"
                );
            }
        }
        let codes: Vec<String> = ErrorCode::ALL
            .iter()
            .map(|c| c.as_str().to_owned())
            .collect();
        let error_code = document["components"]["schemas"]["ErrorCode"].to_string();
        for code in &codes {
            assert!(
                error_code.contains(&format!("\"{code}\"")),
                "{code} is not listed"
            );
        }
        assert_eq!(
            document["components"]["responses"]["Problem"]["content"][CONTENT_TYPE]["schema"]["$ref"],
            "#/components/schemas/Problem"
        );
    }

    /// Every `$ref` names something the document defines.
    #[test]
    fn every_reference_resolves() {
        fn walk(v: &Value, found: &mut Vec<String>) {
            match v {
                Value::Object(m) => {
                    if let Some(Value::String(r)) = m.get("$ref") {
                        found.push(r.clone());
                    }
                    m.values().for_each(|v| walk(v, found));
                }
                Value::Array(a) => a.iter().for_each(|v| walk(v, found)),
                _ => {}
            }
        }
        let document = document();
        let mut refs = Vec::new();
        walk(&document, &mut refs);
        assert!(!refs.is_empty());
        for r in refs {
            let pointer = r.strip_prefix('#').expect("a local reference");
            assert!(document.pointer(pointer).is_some(), "{r} does not resolve");
        }
    }
}
