//! The routes of the HTTP API: one `POST /v1/<operation>` for each entry of
//! [`OPERATIONS`]. An entry's [`Operation::route`] says whose token it takes:
//! a user's, or a worker's on a queue route (ADR-0018).

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use axum::Router;
use axum::body::Body as AxumBody;
use axum::extract::{DefaultBodyLimit, Request, State};
use axum::http::{HeaderMap, HeaderValue, Uri, header};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use gnomon::Caller;
use gnomon::api::{
    self, AddEpisodeRequest, AddEpisodeResponse, ApiError, GetAsOfRequest, GetAsOfResponse,
};
use gnomon::auth::Route;
use schemars::{JsonSchema, Schema, SchemaGenerator};
use serde::Serialize;
use serde::de::DeserializeOwned;
use serde_json::Value;
use tokio::sync::Semaphore;
use tower_http::catch_panic::CatchPanicLayer;
use tracing::Instrument;

use crate::App;
use crate::app::{Body, DeadlineClass, Handler, Token};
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
    /// How the server bounds the call in time. Every entry names a class,
    /// and the type has no default, so an Operation cannot be added without
    /// one (ADR-0030).
    pub deadline: DeadlineClass,
    /// Reads the body and runs the call as the verified caller.
    run: for<'a> fn(&'a App, &'a Caller<'a>, Value) -> Answer<'a>,
}

impl Handler for Operation {
    type Output = Value;

    fn name(&self) -> &'static str {
        self.name
    }

    fn deadline(&self) -> DeadlineClass {
        self.deadline
    }

    fn run<'a>(
        &'a self,
        app: &'a App,
        caller: &'a Caller<'a>,
        body: Value,
    ) -> impl Future<Output = Result<Value, ApiError>> + Send + 'a {
        (self.run)(app, caller, body)
    }
}

fn schema<T: JsonSchema>(generator: &mut SchemaGenerator) -> Schema {
    generator.subschema_for::<T>()
}

/// The entry of a Store operation: `api::<NAME>`, its two types from
/// `gnomon::api`, `api::<function>(caller, &request)` and its deadline class.
macro_rules! store_operation {
    ($name:ident, $request:ident, $response:ident, $function:ident, $deadline:expr) => {
        store_operation!($name, $request, $response, $function, $deadline, Route::Api)
    };
    ($name:ident, $request:ident, $response:ident, $function:ident, $deadline:expr, $route:expr) => {
        Operation {
            name: api::$name,
            request: schema::<api::$request>,
            response: schema::<api::$response>,
            route: $route,
            deadline: $deadline,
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
    ($name:ident, $request:ident, $response:ident, $function:ident, $deadline:expr) => {
        pipeline_operation!($name, $request, $response, $function, $deadline, Route::Api)
    };
    ($name:ident, $request:ident, $response:ident, $function:ident, $deadline:expr, $route:expr) => {
        Operation {
            name: api::$name,
            request: schema::<api::$request>,
            response: schema::<api::$response>,
            route: $route,
            deadline: $deadline,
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
/// its name, its two types, a deadline class and a function that runs it.
///
/// The deadline classes (ADR-0030):
///
/// - [`DeadlineClass::Bounded`], every operation with no bound of its own.
/// - [`DeadlineClass::ExemptOwnDeadline`], `maintain` and `run_queue`.
/// - [`DeadlineClass::ExemptForNow`], `add_episode` and the four Erasures,
///   which the later spec on timeouts and resource bounds bounds.
pub static OPERATIONS: &[Operation] = &[
    Operation {
        name: api::ADD_EPISODE,
        request: schema::<AddEpisodeRequest>,
        response: schema::<AddEpisodeResponse>,
        route: Route::Api,
        // `wait` runs every stage inline, so no deadline fits it yet.
        deadline: DeadlineClass::ExemptForNow,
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
        deadline: DeadlineClass::Bounded,
        run: |_, caller, body| {
            Box::pin(async move {
                let request: GetAsOfRequest = read(body)?;
                answer(api::get_as_of(caller, &request).await)
            })
        },
    },
    pipeline_operation!(
        CONTEXT,
        ContextRequest,
        ContextResponse,
        context,
        DeadlineClass::Bounded
    ),
    pipeline_operation!(
        MAINTAIN,
        MaintainRequest,
        MaintainResponse,
        maintain,
        DeadlineClass::ExemptOwnDeadline
    ),
    // The queue routes take a worker token, and run as the worker in the
    // Tenant and Scope its claims name (ADR-0018).
    pipeline_operation!(
        RUN_QUEUE,
        RunQueueRequest,
        RunQueueResponse,
        run_queue,
        DeadlineClass::ExemptOwnDeadline,
        Route::Queue
    ),
    store_operation!(
        COUNT_DUE,
        CountDueRequest,
        DueView,
        count_due,
        DeadlineClass::Bounded,
        Route::Queue
    ),
    store_operation!(
        TRAVERSE,
        TraverseRequest,
        TraverseResponse,
        traverse,
        DeadlineClass::Bounded
    ),
    store_operation!(
        SEARCH,
        SearchRequest,
        SearchResponse,
        search,
        DeadlineClass::Bounded
    ),
    store_operation!(
        CITATIONS,
        CitationsRequest,
        CitationsResponse,
        citations,
        DeadlineClass::Bounded
    ),
    store_operation!(
        LIST_NODE_EPISODES,
        ListNodeEpisodesRequest,
        ListNodeEpisodesResponse,
        list_node_episodes,
        DeadlineClass::Bounded
    ),
    store_operation!(
        RETRACT_EPISODE,
        RetractEpisodeRequest,
        RetractEpisodeResponse,
        retract_episode,
        DeadlineClass::Bounded
    ),
    // The Erasures and Kind registration run for any verified caller: the
    // database refuses them with `forbidden` unless the deployment granted
    // EXECUTE on them to the caller's role (ADR-0009).
    store_operation!(
        ERASE_EPISODE,
        EraseEpisodeRequest,
        EraseEpisodeResponse,
        erase_episode,
        DeadlineClass::ExemptForNow
    ),
    store_operation!(
        ERASE_NODE,
        EraseNodeRequest,
        GraphErasureResponse,
        erase_node,
        DeadlineClass::ExemptForNow
    ),
    store_operation!(
        ERASE_EDGE,
        EraseEdgeRequest,
        GraphErasureResponse,
        erase_edge,
        DeadlineClass::ExemptForNow
    ),
    store_operation!(
        ERASE_SCOPE,
        EraseScopeRequest,
        GraphErasureResponse,
        erase_scope,
        DeadlineClass::ExemptForNow
    ),
    store_operation!(
        REGISTER_KIND,
        RegisterKindRequest,
        KindView,
        register_kind,
        DeadlineClass::Bounded
    ),
    store_operation!(
        READ_KIND,
        ReadKindRequest,
        ReadKindResponse,
        read_kind,
        DeadlineClass::Bounded
    ),
    store_operation!(
        KIND_SCHEMAS,
        KindSchemasRequest,
        KindSchemasResponse,
        kind_schemas,
        DeadlineClass::Bounded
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
                move |State(app): State<Arc<App>>, request: Request| async move {
                    let token = bearer(request.headers()).map(str::to_owned);
                    let token = Token::Bearer(token.as_deref());
                    // The span carries the operation's name and nothing from
                    // the request, so a trace holds no token and no text.
                    let span = tracing::info_span!("request", operation = operation.name);
                    // The gate reads the body only once it has verified the
                    // token and the rate limiter has admitted the call.
                    match app
                        .invoke(
                            operation.route,
                            token,
                            operation,
                            Body::Unread(Box::new(request)),
                        )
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
        // The size limit of the body the gate reads (`App::invoke`).
        .layer(DefaultBodyLimit::max(app.max_body_bytes))
        .with_state(app)
}

/// Caps the requests `routes` runs at once at `server.max_requests_in_flight`
/// (ADR-0030). A request over the cap is refused at once with 503 and is not
/// queued, because a queued request would only wait on the database pool.
/// Routes merged in after this call are not counted: the probes are merged in
/// afterwards, so a busy replica still answers its liveness probe.
pub(crate) fn limit_in_flight(routes: Router, app: &App) -> Router {
    routes.layer(middleware::from_fn_with_state(
        app.in_flight.clone(),
        |State(permits): State<Arc<Semaphore>>, request: Request, next: Next| async move {
            // The permit comes back when the answer is ready, or when the
            // client goes and the request is dropped.
            let Ok(_permit) = permits.try_acquire_owned() else {
                return Problem::at_capacity().into_response();
            };
            next.run(request).await
        },
    ))
}

/// Answers a panic that reaches the router with a 500 problem details
/// response and logs it, so the connection, the other requests and the
/// process go on (ADR-0030). It is the outer net: a call that passes the gate
/// has its panic caught there, which MCP needs because rmcp runs a tool in a
/// task of its own. The permit of a request that panics is dropped as it
/// unwinds.
pub(crate) fn catch_panics(routes: Router) -> Router {
    routes.layer(CatchPanicLayer::custom(
        |panic: Box<dyn std::any::Any + Send>| -> Response<AxumBody> {
            Problem::from_panic(panic.as_ref()).into_response()
        },
    ))
}

fn json(body: Value) -> Response {
    let mut response = body.to_string().into_response();
    response.headers_mut().insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static("application/json"),
    );
    response
}

/// The token of an `Authorization: Bearer <token>` header. The scheme is
/// case-insensitive (RFC 9110 section 11.1).
pub(crate) fn bearer(headers: &HeaderMap) -> Option<&str> {
    let value = headers.get(header::AUTHORIZATION)?.to_str().ok()?;
    let (scheme, token) = value.split_once(' ')?;
    let token = token.trim();
    (scheme.eq_ignore_ascii_case("bearer") && !token.is_empty()).then_some(token)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The names of the table's entries in `class`, sorted.
    fn in_class(class: DeadlineClass) -> Vec<&'static str> {
        let mut names: Vec<_> = OPERATIONS
            .iter()
            .filter(|operation| operation.deadline == class)
            .map(|operation| operation.name)
            .collect();
        names.sort_unstable();
        names
    }

    /// The classes the spec names (#281, ADR-0030). An entry has to name
    /// one to compile, and this says which.
    #[test]
    fn each_operation_has_the_deadline_class_the_spec_gives_it() {
        assert_eq!(
            in_class(DeadlineClass::ExemptOwnDeadline),
            [api::MAINTAIN, api::RUN_QUEUE]
        );
        assert_eq!(
            in_class(DeadlineClass::ExemptForNow),
            [
                api::ADD_EPISODE,
                api::ERASE_EDGE,
                api::ERASE_EPISODE,
                api::ERASE_NODE,
                api::ERASE_SCOPE
            ]
        );
        assert_eq!(
            in_class(DeadlineClass::Bounded),
            [
                api::CITATIONS,
                api::CONTEXT,
                api::COUNT_DUE,
                api::GET_AS_OF,
                api::KIND_SCHEMAS,
                api::LIST_NODE_EPISODES,
                api::READ_KIND,
                api::REGISTER_KIND,
                api::RETRACT_EPISODE,
                api::SEARCH,
                api::TRAVERSE
            ]
        );
    }
}
