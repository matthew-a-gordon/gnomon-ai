//! The MCP endpoint: `/mcp` over Streamable HTTP, revision 2026-07-28
//! (ADR-0019).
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
use gnomon::api::{self, ApiError, ContextRequest, ErrorCode};
use gnomon::auth::{Route, Verified};
use gnomon::config::AllowedOrigin;
use gnomon::{Caller, TenantId};
use rmcp::model::{
    CallToolRequestParams, CallToolResponse, CallToolResult, ContentBlock, Implementation,
    ListToolsResult, PaginatedRequestParams, ProtocolVersion, ServerCapabilities, ServerConfig,
    Tool, ToolAnnotations,
};
use rmcp::service::{RequestContext, RoleServer};
use rmcp::transport::streamable_http_server::session::never::NeverSessionManager;
use rmcp::transport::streamable_http_server::{StreamableHttpServerConfig, StreamableHttpService};
use rmcp::{ErrorData, ServerHandler};
use serde_json::{Value, json};

use crate::App;
use crate::http::bearer;
use crate::problem::Problem;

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
/// `mcp.resource` is not set.
pub(crate) fn router(app: Arc<App>, listening: SocketAddr) -> Router {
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
    let tools = Tools { app: app.clone() };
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
    match guard.app.verifier.verify(token, Route::Mcp).await {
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

/// The tools, run as the verified caller.
#[derive(Clone)]
struct Tools {
    app: Arc<App>,
}

/// What `context` says to the model reading the tool list. It leads with
/// what the tool returns and uses the glossary's terms.
const CONTEXT_DESCRIPTION: &str = "Returns Context for a query, as text: the Nodes, Edges, \
    Summaries and Communities the signed-in caller may read that best answer it, ranked and cut \
    to a token budget. It reads as of `valid_at` (when in the world) and `known_at` (according \
    to what gnomon believed then), each now when left out. The text holds no Episode text; \
    `include_citations` adds the Episodes each row was derived from.";

fn context_tool() -> Tool {
    Tool::new(api::CONTEXT, CONTEXT_DESCRIPTION, serde_json::Map::new())
        .with_input_schema::<ContextRequest>()
        .with_title("Context")
        .annotate(
            ToolAnnotations::with_title("Context")
                .read_only(true)
                .open_world(false),
        )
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
        Ok(ListToolsResult::with_all_items(vec![context_tool()]))
    }

    async fn call_tool(
        &self,
        request: CallToolRequestParams,
        context: RequestContext<RoleServer>,
    ) -> Result<CallToolResponse, ErrorData> {
        // The guard put the claims on every request it let through.
        let verified = context
            .extensions
            .get::<Parts>()
            .and_then(|parts| parts.extensions.get::<Verified>())
            .ok_or_else(|| ErrorData::internal_error("the request has no verified caller", None))?;
        let arguments = Value::Object(request.arguments.unwrap_or_default());
        let outcome = match request.name.as_ref() {
            api::CONTEXT => self.context(verified, arguments).await,
            _ => {
                return Err(ErrorData::invalid_params(
                    format!("there is no tool {}", request.name),
                    None,
                ));
            }
        };
        Ok(match outcome {
            Ok(text) => CallToolResult::success(vec![ContentBlock::text(text)]),
            Err(error) => tool_error(error),
        }
        .into())
    }
}

impl Tools {
    /// Context's text only: MCP returns no rows (ADR-0016).
    async fn context(&self, verified: &Verified, arguments: Value) -> Result<String, ApiError> {
        self.app.admit(verified, api::CONTEXT).await?;
        let request: ContextRequest = read(arguments)?;
        verified.check_tenant(request.tenant.map(TenantId))?;
        let caller: Caller<'_> = self.app.store.as_user(verified.claims().clone());
        Ok(api::context(&self.app.pipeline, &caller, &request)
            .await?
            .text)
    }
}

fn read<T: serde::de::DeserializeOwned>(arguments: Value) -> Result<T, ApiError> {
    serde_json::from_value(arguments).map_err(|e| ApiError::InvalidRequest(e.to_string()))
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
