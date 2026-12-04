//! MCP, revision 2026-07-28 (ADR-0019): the endpoint `/mcp` over
//! Streamable HTTP, and `gnomon mcp` over standard input and output
//! ([`serve_stdio`]).
//!
//! # The tools
//!
//! The reads are `context`, the main one, which returns Context's text, and
//! `search`, `get_as_of`, `traverse` and `citations`, which return rows. The
//! writes are `add_episode` and `retract_episode`. `erase_episode` is a tool
//! only when `mcp.erasure` is on (ADR-0003). Kind registration, `maintain`,
//! queue control, the other Erasures and the migrations are never tools.
//! Each tool takes and returns the HTTP route's types from `gnomon::api`, as
//! structured content with the same JSON as text, except that:
//!
//! - a Tenant left out is the token's ([`tenant`]), since a model has no way
//!   to know a Tenant's ID;
//! - `add_episode` takes no `wait`: it returns at once when a worker will
//!   run its stages, this process's worker or one elsewhere
//!   (`server.worker.elsewhere`), and waits for them otherwise;
//! - `context` returns only the text, because its reader is a model
//!   (ADR-0016).
//!
//! Every read carries `readOnlyHint` and Erasure `destructiveHint`. They are
//! hints: row-level security is what limits a call.
//!
//! # Streamable HTTP
//!
//! The server is an OAuth resource server and nothing more. It runs no
//! authorization server and registers no client. rmcp serves the protocol,
//! and its `auth` feature is client-side only, so this module writes the
//! resource server's part in front of it. A request to `/mcp` goes through
//! these steps, in this order:
//!
//! 1. A request that carries an `Origin` the configuration does not list
//!    (`mcp.allowed_origins`) is refused with 403, before its token is read.
//! 2. The bearer token is verified for the MCP route, so its `aud` must be
//!    an issuer's `mcp_audience`. A token issued for the HTTP API is not
//!    accepted here, and neither is a worker token. A missing or refused token gets 401 with the challenge
//!    `WWW-Authenticate: Bearer resource_metadata="..."`, which names the
//!    protected resource metadata (RFC 9728 section 5.1). Keys that cannot be
//!    fetched get 503 and no challenge.
//! 3. The `Authorization` header is removed and the verified claims go with
//!    the request, so no handler can read the token or pass it on.
//! 4. rmcp checks the `Host`, the protocol headers and the JSON-RPC message,
//!    and calls the tool, which runs as `Store::as_user` with the claims,
//!    under row-level security.
//!
//! `GET /.well-known/oauth-protected-resource/mcp` serves the metadata: the
//! resource, which is `mcp.resource`, and the configured user issuers as its
//! authorization servers. A worker issuer is not listed.
//!
//! The server keeps no session: each request stands alone, as 2026-07-28
//! has it, and a client of an earlier revision, which starts with
//! `initialize`, gets an error.

use std::borrow::Cow;
use std::net::SocketAddr;
use std::sync::Arc;

use axum::Router;
use axum::extract::{Request, State};
use axum::http::{HeaderValue, header, request::Parts};
use axum::middleware::{self, Next};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use gnomon::TenantId;
use gnomon::api::{self, ApiError, ErrorCode};
use gnomon::auth::{AuthError, Route, Verified};
use gnomon::config::AllowedOrigin;
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ProtocolVersion, ServerCapabilities, ServerConfig,
    Tool, ToolAnnotations,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, ServerHandler, ServiceExt};
use schemars::JsonSchema;
use serde::Serialize;
use serde_json::{Value, json};
use uuid::Uuid;

use crate::http::bearer;
use crate::problem::Problem;
use crate::{App, StartError};

/// The path of the endpoint.
pub const PATH: &str = "/mcp";

/// The path of the endpoint's protected resource metadata (RFC 9728
/// section 3.1).
pub const METADATA_PATH: &str = "/.well-known/oauth-protected-resource/mcp";

/// The hosts a server whose `mcp.resource` is not set takes besides its
/// listen address: it is reached on the machine it runs on.
const LOOPBACK_HOSTS: [&str; 3] = ["localhost", "127.0.0.1", "::1"];

/// What the guard in front of rmcp needs.
struct Guard {
    app: Arc<App>,
    origins: Vec<AllowedOrigin>,
    /// The value of `WWW-Authenticate` on a 401 for a request with no token.
    challenge: String,
    /// The value for a request whose token was refused.
    refused: String,
}

/// The routes of MCP: the endpoint and its metadata. `listening` is the
/// address the server is bound to, which names the resource when
/// `mcp.resource` is not set. `worker` says whether this process runs the
/// queue worker.
pub(crate) fn router(app: Arc<App>, listening: SocketAddr, worker: bool) -> Router {
    let config = &app.mcp;
    let (resource, metadata) = match &config.resource {
        Some(url) => (url.as_str().to_owned(), url.metadata_url()),
        None => {
            if listening.ip().is_unspecified() {
                tracing::warn!(
                    "mcp.resource is not set and the server listens on every address, so MCP \
                     takes requests to a loopback address only; set mcp.resource to the URL \
                     clients connect to"
                );
            }
            (
                format!("http://{listening}{PATH}"),
                format!("http://{listening}{METADATA_PATH}"),
            )
        }
    };
    let hosts: Vec<String> = if !config.allowed_hosts.is_empty() {
        config.allowed_hosts.clone()
    } else {
        match &config.resource {
            Some(url) => vec![url.authority()],
            None => std::iter::once(listening.to_string())
                .chain(LOOPBACK_HOSTS.map(str::to_owned))
                .collect(),
        }
    };
    let origins = config.allowed_origins.clone();
    // rmcp checks the Origin again with the same list, each entry with its
    // port written out, and refuses every Origin when the list is empty.
    let transport = StreamableHttpServerConfig::default()
        .with_legacy_session_mode(false)
        .with_stateless_protocol_metadata_required(true)
        .with_json_response(true)
        .with_sse_keep_alive(None)
        .with_max_request_body_bytes(app.max_body_bytes)
        .with_allowed_hosts(hosts)
        .with_allowed_origins(origins.iter().map(AllowedOrigin::as_explicit))
        .enforce_origin_validation();
    let tools = Tools::new(app.clone(), worker, Credentials::Request);
    let service = StreamableHttpService::new(
        move || Ok(tools.clone()),
        Arc::new(NeverSessionManager::default()),
        transport,
    );
    let guard = Arc::new(Guard {
        app: app.clone(),
        origins,
        challenge: format!(r#"Bearer resource_metadata="{metadata}""#),
        refused: format!(r#"Bearer error="invalid_token", resource_metadata="{metadata}""#),
    });
    // A worker issuer is not one: MCP refuses worker tokens (ADR-0018).
    let mut issuers: Vec<String> = app
        .verifier
        .issuers_for(Route::Mcp)
        .map(str::to_owned)
        .collect();
    issuers.sort();
    let document = json!({
        "resource": resource,
        "authorization_servers": issuers,
        "bearer_methods_supported": ["header"],
        "resource_name": "gnomon",
    })
    .to_string();
    Router::new()
        .route_service(PATH, service)
        .layer(middleware::from_fn_with_state(guard, guard_request))
        .route(
            METADATA_PATH,
            get(move || {
                let document = document.clone();
                async move { ([(header::CONTENT_TYPE, "application/json")], document) }
            }),
        )
}

/// Steps 1 to 3 of the module docs: the Origin, the token and the claims.
async fn guard_request(
    State(guard): State<Arc<Guard>>,
    mut request: Request,
    next: Next,
) -> Response {
    if let Some(origin) = request.headers().get(header::ORIGIN) {
        let trusted = origin
            .to_str()
            .ok()
            .and_then(AllowedOrigin::parse)
            .is_some_and(|origin| guard.origins.contains(&origin));
        if !trusted {
            return Problem::new(ErrorCode::Forbidden, "the request's Origin is not allowed")
                .into_response();
        }
    }
    let Some(token) = bearer(request.headers()) else {
        return challenge(
            &guard.challenge,
            "the request has no bearer token in Authorization",
        );
    };
    match verify(&guard.app, token).await {
        Ok(verified) => {
            request.headers_mut().remove(header::AUTHORIZATION);
            request.extensions_mut().insert(verified);
            next.run(request).await
        }
        Err(refusal) if refusal.code() == ErrorCode::Unauthenticated => {
            challenge(&guard.refused, &refusal.to_string())
        }
        Err(refusal) => Problem::from(ApiError::Auth(refusal)).into_response(),
    }
}

/// A 401 whose `WWW-Authenticate` names the metadata.
fn challenge(value: &str, detail: &str) -> Response {
    let mut response = Problem::new(ErrorCode::Unauthenticated, detail).into_response();
    response.headers_mut().insert(
        header::WWW_AUTHENTICATE,
        HeaderValue::from_str(value).expect("a URL is a header value"),
    );
    response
}

/// The one check of an MCP caller's token, for both transports: the guard
/// in front of `/mcp` and `gnomon mcp` over standard input and output both
/// call it, so a rule about who may use MCP goes here and nowhere else. The
/// verifier takes only a token whose `aud` is an issuer's `mcp_audience`,
/// and refuses a worker token on [`Route::Mcp`] (ADR-0018, ADR-0019).
pub(crate) async fn verify(app: &App, token: &str) -> Result<Verified, AuthError> {
    app.verifier.verify(token, Route::Mcp).await
}

/// Who a tool call runs as.
#[derive(Clone)]
enum Credentials {
    /// Streamable HTTP: the guard verified the request's bearer token and
    /// put its claims on the request.
    Request,
    /// Standard input and output: the token from the environment. It is
    /// verified again on each call, so it stops working when it expires.
    Token(Arc<str>),
}

/// The tools, run as the verified caller.
#[derive(Clone)]
pub(crate) struct Tools {
    app: Arc<App>,
    /// Whether this process runs the queue worker.
    worker: bool,
    credentials: Credentials,
    /// The tool list, built once: the Erasure switch is read at start.
    list: Arc<[Tool]>,
}

/// What a tool may do to the graph, which sets its hints (#49, story 81).
#[derive(Clone, Copy, PartialEq, Eq)]
enum Effect {
    Read,
    /// Adds to the graph, and removes nothing a later As-of read could see.
    Write,
    /// Erasure: deletes rows for good (ADR-0003).
    Erase,
}

/// The descriptions say what each tool returns, in the glossary's terms,
/// because a model picks a tool by them (ADR-0019).
const CONTEXT_DESCRIPTION: &str = "Returns Context for a query, as text: the Nodes, Edges, \
    Summaries and Communities the signed-in caller may read that best answer it, ranked and cut \
    to a token budget. It reads as of `valid_at` (when in the world) and `known_at` (according \
    to what gnomon believed then), each now when left out. The text holds no Episode text; \
    `include_citations` adds the Episodes each row was derived from. This is the read to use \
    first.";

const SEARCH_DESCRIPTION: &str = "Returns the Versions of Nodes and Edges, the Summaries and \
    the Communities that match a text, best first, with each one's ID, Scope and score but not \
    its properties: read a Version's properties with `get_as_of`. It searches as of `valid_at` \
    and `known_at`, each now when left out, and only what the signed-in caller may read.";

const GET_AS_OF_DESCRIPTION: &str = "Returns one Episode, Node or Edge as it stood at an As-of \
    read: an Episode with its content and Reference time, or the Version of a Node or an Edge \
    that held at `valid_at`, according to what gnomon believed at `known_at`, with its \
    properties and Valid time. Each instant is now when left out. The target's member is null \
    when it did not exist then, held no Version then, or the caller may not read it.";

const TRAVERSE_DESCRIPTION: &str = "Returns the Edges of a Node, one page at a time in Edge ID \
    order, each with its Version and the Node at its other end with that Node's Version, as \
    of `valid_at` and `known_at`, each now when left out. Pass `next_cursor` back as `cursor` \
    for the next page; it is null on the last page.";

const CITATIONS_DESCRIPTION: &str = "Returns the Citations of a Version of a Node or an Edge, \
    one page at a time: each Episode the Version was derived from, the property that Episode \
    stated, and when it was recorded. Pass `next_cursor` back as `cursor` for the next page; it \
    is null on the last page.";

const ADD_EPISODE_DESCRIPTION: &str = "Returns the ID of an Episode it records in a Scope, from \
    its content and Reference time, and how each Pipeline stage that derives Nodes and Edges \
    from it stands. When a worker runs for the deployment, it returns at once with the stages \
    pending and the worker runs them; otherwise it waits for them. Sending an `episode_id` \
    again with the same values resumes that Episode's stages.";

const RETRACT_EPISODE_DESCRIPTION: &str = "Returns the Versions a Retraction of an Episode \
    retracted, each one that only that Episode stated, and when the Retraction was recorded. A \
    Retraction records that what the Episode stated was never true; the retracted Versions stay \
    readable in As-of reads. Retracting it again retracts nothing more.";

const ERASE_EPISODE_DESCRIPTION: &str = "Returns what an Erasure of an Episode removed and \
    recomputed. Erasure deletes the Episode, every Version derived from it alone and every \
    value it alone supplied, leaving no trace, and recomputes the Versions it shared with \
    other Episodes. It cannot be undone; to record that an Episode was wrong and keep the \
    history, use `retract_episode`.";

/// What a tool's `tenant` argument means over MCP ([`tenant`]).
const TENANT_DESCRIPTION: &str =
    "The Tenant, by ID. Left out, it is the Tenant of the signed-in caller's token.";

/// A tool that takes `Req`, with the hints `effect` gives.
fn tool<Req: JsonSchema + 'static>(
    name: &'static str,
    title: &str,
    description: &'static str,
    effect: Effect,
) -> Tool {
    let mut tool = Tool::new(name, description, serde_json::Map::new())
        .with_input_schema::<Req>()
        .with_title(title);
    let mut schema = (*tool.input_schema).clone();
    if let Some(Value::Object(properties)) = schema.get_mut("properties") {
        // The deployment decides whether `add_episode` waits.
        properties.remove("wait");
        if let Some(Value::Object(tenant)) = properties.get_mut("tenant") {
            tenant.insert("description".into(), TENANT_DESCRIPTION.into());
        }
    }
    tool.input_schema = Arc::new(schema);
    let hints = ToolAnnotations::with_title(title)
        .read_only(effect == Effect::Read)
        .open_world(false);
    let hints = match effect {
        Effect::Read => hints,
        Effect::Write => hints.destructive(false),
        Effect::Erase => hints.destructive(true),
    };
    tool.annotate(hints)
}

/// The tools of a deployment, in the order they are listed. `erase_episode`
/// is one only when `erasure` is on. Kind registration, `maintain`, queue
/// control, the other Erasures and the migrations are never tools
/// (ADR-0019).
fn tool_list(erasure: bool) -> Vec<Tool> {
    use Effect::{Erase, Read, Write};
    let mut list = vec![
        tool::<api::ContextRequest>(api::CONTEXT, "Context", CONTEXT_DESCRIPTION, Read),
        tool::<api::SearchRequest>(api::SEARCH, "Search", SEARCH_DESCRIPTION, Read)
            .with_output_schema::<api::SearchResponse>(),
        tool::<api::GetAsOfRequest>(api::GET_AS_OF, "As-of read", GET_AS_OF_DESCRIPTION, Read)
            .with_output_schema::<api::GetAsOfResponse>(),
        tool::<api::TraverseRequest>(api::TRAVERSE, "Traverse", TRAVERSE_DESCRIPTION, Read)
            .with_output_schema::<api::TraverseResponse>(),
        tool::<api::CitationsRequest>(api::CITATIONS, "Citations", CITATIONS_DESCRIPTION, Read)
            .with_output_schema::<api::CitationsResponse>(),
        tool::<api::AddEpisodeRequest>(
            api::ADD_EPISODE,
            "Add Episode",
            ADD_EPISODE_DESCRIPTION,
            Write,
        )
        .with_output_schema::<api::AddEpisodeResponse>(),
        tool::<api::RetractEpisodeRequest>(
            api::RETRACT_EPISODE,
            "Retract Episode",
            RETRACT_EPISODE_DESCRIPTION,
            Write,
        )
        .with_output_schema::<api::RetractEpisodeResponse>(),
    ];
    if erasure {
        list.push(
            tool::<api::EraseEpisodeRequest>(
                api::ERASE_EPISODE,
                "Erase Episode",
                ERASE_EPISODE_DESCRIPTION,
                Erase,
            )
            .with_output_schema::<api::EraseEpisodeResponse>(),
        );
    }
    list
}

impl Tools {
    /// The tools of `app`, for a process that runs the queue worker when
    /// `worker` is on.
    fn new(app: Arc<App>, worker: bool, credentials: Credentials) -> Tools {
        let list = tool_list(app.mcp.erasure).into();
        Tools {
            app,
            worker,
            credentials,
            list,
        }
    }

    /// Whether a worker will run the stages of an Episode in `scope` and
    /// `tenant`, so `add_episode` need not wait: one runs in another
    /// process (`server.worker.elsewhere`), or this process runs its worker
    /// and the worker claims the Scope. A worker that names no Tenant works
    /// in the default Tenant, which in a single-tenant deployment is every
    /// caller's; one that names a Tenant claims only that Tenant's stages.
    fn worker_claims(&self, tenant: Option<Uuid>, scope: &str) -> bool {
        let worker = &self.app.worker;
        worker.elsewhere
            || (self.worker
                && worker.scopes.iter().any(|s| s == scope)
                && worker.tenant.is_none_or(|t| Some(t) == tenant))
    }

    /// The caller of this call, or why its token is refused.
    async fn caller(
        &self,
        context: &RequestContext<RoleServer>,
    ) -> Result<Result<Verified, AuthError>, ErrorData> {
        match &self.credentials {
            // The guard put the claims on every request it let through.
            Credentials::Request => context
                .extensions
                .get::<Parts>()
                .and_then(|parts| parts.extensions.get::<Verified>())
                .cloned()
                .map(Ok)
                .ok_or_else(|| {
                    ErrorData::internal_error("the request has no verified caller", None)
                }),
            Credentials::Token(token) => Ok(verify(&self.app, token).await),
        }
    }

    /// Runs the tool `name` as `verified`. Each asks the rate limiter first,
    /// then reads its arguments (ADR-0017).
    async fn run(
        &self,
        name: &str,
        verified: &Verified,
        arguments: Value,
    ) -> Result<CallToolResult, ApiError> {
        /// A Store read or write: the operation's request from `gnomon::api`,
        /// in the Tenant [`tenant`] gives, as the caller.
        macro_rules! store_tool {
            ($name:ident, $request:ident, $function:ident) => {{
                self.app.admit(verified, api::$name).await?;
                let mut request: api::$request = read(arguments)?;
                request.tenant = tenant(verified, request.tenant)?;
                let caller = self.app.store.as_user(verified.claims().clone());
                structured(api::$function(&caller, &request).await?)
            }};
        }
        Ok(match name {
            api::CONTEXT => {
                self.app.admit(verified, api::CONTEXT).await?;
                let mut request: api::ContextRequest = read(arguments)?;
                request.tenant = tenant(verified, request.tenant)?;
                let caller = self.app.store.as_user(verified.claims().clone());
                // Context's text only: MCP returns no rows (ADR-0016).
                let context = api::context(&self.app.pipeline, &caller, &request).await?;
                CallToolResult::success(vec![ContentBlock::text(context.text)])
            }
            api::SEARCH => store_tool!(SEARCH, SearchRequest, search),
            api::GET_AS_OF => store_tool!(GET_AS_OF, GetAsOfRequest, get_as_of),
            api::TRAVERSE => store_tool!(TRAVERSE, TraverseRequest, traverse),
            api::CITATIONS => store_tool!(CITATIONS, CitationsRequest, citations),
            api::RETRACT_EPISODE => {
                store_tool!(RETRACT_EPISODE, RetractEpisodeRequest, retract_episode)
            }
            api::ERASE_EPISODE => store_tool!(ERASE_EPISODE, EraseEpisodeRequest, erase_episode),
            api::ADD_EPISODE => {
                self.app.admit(verified, api::ADD_EPISODE).await?;
                if arguments.get("wait").is_some() {
                    return Err(ApiError::InvalidRequest(
                        "`wait` is not an argument of the MCP tool: whether add_episode waits \
                         is the deployment's choice"
                            .into(),
                    ));
                }
                let mut request: api::AddEpisodeRequest = read(arguments)?;
                request.tenant = tenant(verified, request.tenant)?;
                // ADR-0019: a model-driven client does not wait on stages a
                // worker will run, and with no worker the call runs them.
                request.wait = !self.worker_claims(request.tenant, &request.scope);
                let caller = self.app.store.as_user(verified.claims().clone());
                structured(api::add_episode(&self.app.pipeline, &caller, &request).await?)
            }
            _ => unreachable!("call_tool checked that {name} is a tool"),
        })
    }
}

impl ServerHandler for Tools {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(Implementation::new("gnomon", env!("CARGO_PKG_VERSION")))
    }

    fn supported_protocol_versions(&self) -> Cow<'static, [ProtocolVersion]> {
        Cow::Borrowed(&[ProtocolVersion::V_2026_07_28])
    }

    async fn list_tools(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListToolsResult, ErrorData> {
        Ok(ListToolsResult::with_all_items(self.list.to_vec()))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // A tool the list leaves out, `erase_episode` with the switch off
        // among them, is refused as one that does not exist.
        if !self.list.iter().any(|tool| tool.name == request.name) {
            return Err(ErrorData::invalid_params(
                format!("there is no tool {}", request.name),
                None,
            ));
        }
        let verified = match self.caller(&context).await? {
            Ok(verified) => verified,
            // Over stdio a token that has expired since the start, with the
            // code HTTP's 401 carries.
            Err(refusal) => return Ok(tool_error(ApiError::Auth(refusal)).into()),
        };
        let arguments = Value::Object(request.arguments.unwrap_or_default());
        Ok(self
            .run(&request.name, &verified, arguments)
            .await
            .unwrap_or_else(tool_error)
            .into())
    }
}

/// The Tenant a tool call runs in: the one its arguments name, which must
/// be the token's, or else the token's own. A model has no way to know a
/// Tenant's ID, so over MCP a Tenant left out is the token's, where the HTTP
/// API leaves it to the Store, which takes the default Tenant. This never
/// falls back to the default Tenant for a caller of another (ADR-0005): a
/// token with no Tenant leaves it out, and the Store takes the default
/// Tenant of a single-tenant deployment or refuses with `tenant_required`.
fn tenant(verified: &Verified, named: Option<Uuid>) -> Result<Option<Uuid>, ApiError> {
    verified.check_tenant(named.map(TenantId))?;
    Ok(named.or(verified.tenant().map(|t| t.0)))
}

fn read<T: serde::de::DeserializeOwned>(arguments: Value) -> Result<T, ApiError> {
    serde_json::from_value(arguments).map_err(|e| ApiError::InvalidRequest(e.to_string()))
}

/// A result as structured content, and the same JSON as text for a client
/// that reads only text (the MCP tools page, Structured Content).
fn structured<T: Serialize>(response: T) -> CallToolResult {
    CallToolResult::structured(serde_json::to_value(response).expect("a response serializes"))
}

/// A failed call as a result the model can read (the MCP tools page,
/// Error Handling): `isError`, the shared code and detail as structured
/// content, and the same as text. The detail is the one HTTP's problem
/// details carry, so a database error says no more here than there.
fn tool_error(error: ApiError) -> CallToolResult {
    let problem = Problem::from(error);
    let code = problem.code.as_str();
    let mut result = CallToolResult::error(vec![ContentBlock::text(format!(
        "{code}: {}",
        problem.detail
    ))]);
    result.structured_content = Some(json!({"code": code, "detail": problem.detail}));
    result
}

/// Serves MCP over standard input and output as the caller whose JWT is
/// `token`, until the client closes its input (ADR-0019). The token is
/// verified first, as [`verify`] verifies a bearer token, so a refused
/// token, a worker token among them, ends the call before a message is read.
/// No worker runs in this process.
pub async fn serve_stdio(app: Arc<App>, token: String) -> Result<(), StartError> {
    verify(&app, &token).await.map_err(StartError::Token)?;
    let tools = Tools::new(app, false, Credentials::Token(token.into()));
    let running = tools
        .serve(rmcp::transport::stdio())
        .await
        .map_err(|e| StartError::Stdio(e.to_string()))?;
    running
        .waiting()
        .await
        .map_err(|e| StartError::Stdio(e.to_string()))?;
    Ok(())
}
