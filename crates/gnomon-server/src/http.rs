//! The routes of the HTTP API: one `POST /v1/<operation>` for each entry of
//! [`OPERATIONS`]. An entry's [`Operation::route`] says whose token it takes:
//! a user's, or a worker's on a queue route (ADR-0018).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::Router;
use axum::body::Bytes;
use axum::extract::rejection::BytesRejection;
use axum::extract::{DefaultBodyLimit, State};
use axum::http::{HeaderMap, HeaderValue, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use gnomon::api::{
    self, AddEpisodeRequest, AddEpisodeResponse, ApiError, ErrorCode, GetAsOfRequest,
    GetAsOfResponse,
};
use gnomon::auth::{AuthError, Route};
use gnomon::{Caller, TenantId};
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tracing::Instrument;

use crate::App;
use crate::problem::Problem;
use crate::serve::Components;

type Answer<'a> = Pin<Box<dyn Future<Output = Result<Value, ApiError>> + Send + 'a>>;

/// One operation of the HTTP API. Its route is `POST /v1/<name>`, its body
/// is the request type and its answer the response type. The OpenAPI
/// document is built from this table and the two schemas (ADR-0017).
pub struct Operation {
    /// The operation's name, from [`gnomon::api`]: the route's last segment.
    pub name: &'static str,
    /// The JSON Schema of the request body.
    pub request: fn(&mut SchemaGenerator) -> Schema,
    /// The JSON Schema of a `200` answer's body.
    pub response: fn(&mut SchemaGenerator) -> Schema,
    /// The tokens the route takes: [`Route::Api`], a user's, which the call
    /// runs as with `Store::as_user`, or [`Route::Queue`], a worker's, which
    /// it runs as with `Store::as_worker_with_claims`. A token of the other
    /// trust set is refused (ADR-0018).
    pub route: Route,
    /// Reads the body and runs the call as the verified caller.
    run: for<'a> fn(&'a App, &'a Caller<'a>, Value) -> Answer<'a>,
}

fn schema<T: JsonSchema>(generator: &mut SchemaGenerator) -> Schema {
    generator.subschema_for::<T>()
}

/// The entry of a Store operation: `api::<NAME>`, its two types from
/// `gnomon::api`, and `api::<function>(caller, &request)`.
macro_rules! store_operation {
    ($name:ident, $request:ident, $response:ident, $function:ident) => {
        store_operation!($name, $request, $response, $function, Route::Api)
    };
    ($name:ident, $request:ident, $response:ident, $function:ident, $route:expr) => {
        Operation {
            name: api::$name,
            request: schema::<api::$request>,
            response: schema::<api::$response>,
            route: $route,
            run: |_, caller, body| {
                Box::pin(async move {
                    let request: api::$request = read(body)?;
                    answer(api::$function(caller, &request).await)
                })
            },
        }
    };
}

/// The entry of a Pipeline operation: as [`store_operation!`], with the
/// server's Pipeline as the function's first argument.
macro_rules! pipeline_operation {
    ($name:ident, $request:ident, $response:ident, $function:ident) => {
        pipeline_operation!($name, $request, $response, $function, Route::Api)
    };
    ($name:ident, $request:ident, $response:ident, $function:ident, $route:expr) => {
        Operation {
            name: api::$name,
            request: schema::<api::$request>,
            response: schema::<api::$response>,
            route: $route,
            run: |app, caller, body| {
                Box::pin(async move {
                    let request: api::$request = read(body)?;
                    answer(api::$function(&app.pipeline, caller, &request).await)
                })
            },
        }
    };
}

/// Every operation the HTTP API serves. Adding an operation adds an entry:
/// its name, its two types and a function that runs it.
pub static OPERATIONS: &[Operation] = &[
    Operation {
        name: api::ADD_EPISODE,
        request: schema::<AddEpisodeRequest>,
        response: schema::<AddEpisodeResponse>,
        route: Route::Api,
        run: |app, caller, body| {
            Box::pin(async move {
                let request: AddEpisodeRequest = read(body)?;
                answer(api::add_episode(&app.pipeline, caller, &request).await)
            })
        },
    },
    Operation {
        name: api::GET_AS_OF,
        request: schema::<GetAsOfRequest>,
        response: schema::<GetAsOfResponse>,
        route: Route::Api,
        run: |_, caller, body| {
            Box::pin(async move {
                let request: GetAsOfRequest = read(body)?;
                answer(api::get_as_of(caller, &request).await)
            })
        },
    },
    pipeline_operation!(CONTEXT, ContextRequest, ContextResponse, context),
    pipeline_operation!(MAINTAIN, MaintainRequest, MaintainResponse, maintain),
    // The queue routes take a worker token, and run as the worker in the
    // Tenant and Scope its claims name (ADR-0018).
    pipeline_operation!(
        RUN_QUEUE,
        RunQueueRequest,
        RunQueueResponse,
        run_queue,
        Route::Queue
    ),
    store_operation!(COUNT_DUE, CountDueRequest, DueView, count_due, Route::Queue),
    store_operation!(TRAVERSE, TraverseRequest, TraverseResponse, traverse),
    store_operation!(SEARCH, SearchRequest, SearchResponse, search),
    store_operation!(CITATIONS, CitationsRequest, CitationsResponse, citations),
    store_operation!(
        LIST_NODE_EPISODES,
        ListNodeEpisodesRequest,
        ListNodeEpisodesResponse,
        list_node_episodes
    ),
    store_operation!(
        RETRACT_EPISODE,
        RetractEpisodeRequest,
        RetractEpisodeResponse,
        retract_episode
    ),
    // The Erasures and Kind registration run for any verified caller: the
    // database refuses them with `forbidden` unless the deployment granted
    // EXECUTE on them to the caller's role (ADR-0009).
    store_operation!(
        ERASE_EPISODE,
        EraseEpisodeRequest,
        EraseEpisodeResponse,
        erase_episode
    ),
    store_operation!(
        ERASE_NODE,
        EraseNodeRequest,
        GraphErasureResponse,
        erase_node
    ),
    store_operation!(
        ERASE_EDGE,
        EraseEdgeRequest,
        GraphErasureResponse,
        erase_edge
    ),
    store_operation!(
        ERASE_SCOPE,
        EraseScopeRequest,
        GraphErasureResponse,
        erase_scope
    ),
    store_operation!(REGISTER_KIND, RegisterKindRequest, KindView, register_kind),
    store_operation!(READ_KIND, ReadKindRequest, ReadKindResponse, read_kind),
    store_operation!(
        KIND_SCHEMAS,
        KindSchemasRequest,
        KindSchemasResponse,
        kind_schemas
    ),
];

/// The body as the operation's request type. A field it does not have, a
/// missing one or a value of the wrong type is `invalid_request`.
pub(crate) fn read<T: DeserializeOwned>(body: Value) -> Result<T, ApiError> {
    serde_json::from_value(body).map_err(|e| ApiError::InvalidRequest(e.to_string()))
}

fn answer<T: Serialize>(result: Result<T, ApiError>) -> Result<Value, ApiError> {
    Ok(serde_json::to_value(result?).expect("a response serializes"))
}

/// The router of the server: the API's routes, the queue routes among them,
/// when `components.api` is on, and a problem details `404` for any other
/// path.
pub fn router(app: Arc<App>, components: Components) -> Router {
    let mut router = Router::new();
    if components.api {
        for operation in OPERATIONS {
            let route = post(
                move |State(app): State<Arc<App>>,
                      headers: HeaderMap,
                      body: Result<Bytes, BytesRejection>| async move {
                    // `DefaultBodyLimit` below sets the size limit.
                    let body = match body {
                        Ok(body) => body,
                        Err(e) if e.status() == StatusCode::PAYLOAD_TOO_LARGE => {
                            return Problem::too_large(app.max_body_bytes).into_response();
                        }
                        Err(_) => {
                            let problem =
                                ApiError::InvalidRequest("the body could not be read".into());
                            return Problem::from(problem).into_response();
                        }
                    };
                    // The span carries the operation's name and nothing from
                    // the request, so a trace holds no token and no text.
                    let span = tracing::info_span!("request", operation = operation.name);
                    match call(&app, operation, &headers, &body)
                        .instrument(span)
                        .await
                    {
                        Ok(body) => json(body),
                        Err(problem) => problem.into_response(),
                    }
                },
            )
            .fallback(|| async { Problem::method_not_allowed() });
            router = router.route(&format!("/v1/{}", operation.name), route);
        }
        // The document is the same for every caller and names no data, so it
        // needs no token.
        router = router.route(
            crate::openapi::PATH,
            get(|| async {
                (
                    [(header::CONTENT_TYPE, "application/json")],
                    crate::openapi::text(),
                )
            }),
        );
    }
    router
        .fallback(|uri: Uri| async move { Problem::no_route(uri.path()) })
        .layer(DefaultBodyLimit::max(app.max_body_bytes))
        .with_state(app)
}

fn json(body: Value) -> Response {
    let mut response = body.to_string().into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

/// Verifies the token for the operation's route, asks the rate limiter,
/// checks a named Tenant against the token or fills a left-out one with the
/// token's, reads the body and runs the call
/// as the verified caller, in that order (ADR-0017, ADR-0018). A queue route
/// runs as the worker its token describes, and every other route as the
/// user.
async fn call(
    app: &App,
    operation: &Operation,
    headers: &HeaderMap,
    body: &[u8],
) -> Result<Value, Problem> {
    let token = bearer(headers).ok_or_else(|| {
        Problem::new(
            ErrorCode::Unauthenticated,
            "the request has no bearer token in Authorization",
        )
    })?;
    let verified = app
        .verifier
        .verify(token, operation.route)
        .await
        .map_err(refused)?;
    app.admit(&verified, operation.name)
        .await
        .map_err(Problem::from)?;
    let mut body: Value = serde_json::from_slice(body).map_err(|e| {
        Problem::from(ApiError::InvalidRequest(format!(
            "the body is not JSON: {e}"
        )))
    })?;
    // A `tenant` that is not a UUID string names no Tenant here, and reading
    // the body refuses it next. A Tenant left out is the token's, as over
    // MCP (ADR-0005).
    let named = body
        .get("tenant")
        .and_then(Value::as_str)
        .and_then(|t| t.parse().ok())
        .map(TenantId);
    let tenant = verified.call_tenant(named).map_err(refused)?;
    api::fill_tenant(&mut body, tenant);
    let caller = match operation.route {
        Route::Queue => app.store.as_worker_with_claims(verified.into_claims()),
        Route::Api | Route::Mcp => app.store.as_user(verified.into_claims()),
    };
    (operation.run)(app, &caller, body)
        .await
        .map_err(Problem::from)
}

fn refused(error: AuthError) -> Problem {
    Problem::from(ApiError::Auth(error))
}

/// The token of an `Authorization: Bearer <token>` header. The scheme is
/// case-insensitive (RFC 9110 section 11.1).
pub(crate) fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}
