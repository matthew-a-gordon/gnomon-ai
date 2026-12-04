//! A server running in the test process, on a port of its own, with a model
//! that extracts nothing and the test issuer's keys.
#![allow(dead_code)] // Each test binary uses a different part.

use std::sync::Arc;

use gnomon::auth::{IssuerConfig, Verifier};
use gnomon::config::{McpConfig, WorkerConfig};
use gnomon::model::{ModelClient, ModelFuture, ModelReply, ModelRequest, Models};
use gnomon::pipeline::{Ontology, Pipeline};
use gnomon::{ConnectOptions, Store, Tls};
use gnomon_server::{App, Components};
use serde_json::{Value, json};

use crate::issuer::TestIssuer;

/// A model that finds nothing in any Episode, as the Rust runner's does.
pub struct Nothing;

impl ModelClient for Nothing {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        let props = &request.schema["properties"];
        let key = ["mentions", "nodes", "sentences", "edges"]
            .into_iter()
            .find(|k| props.get(k).is_some())
            .expect("a known extraction step");
        let reply = ModelReply::new(json!({ key: [] }).to_string());
        Box::pin(async move { Ok(reply) })
    }
}

/// A running server and the issuer whose tokens it accepts.
pub struct Running {
    pub base: String,
    pub issuer: TestIssuer,
    pub http: reqwest::Client,
    server: tokio::task::JoinHandle<()>,
}

impl Drop for Running {
    fn drop(&mut self) {
        self.server.abort();
    }
}

/// What a response said: its status, its `content-type` and its body.
pub struct Reply {
    pub status: u16,
    pub content_type: String,
    pub www_authenticate: Option<String>,
    pub body: Value,
}

impl Running {
    /// A server on the database at `url`, with `components` on and a worker
    /// that claims nothing.
    pub async fn start(url: &str, components: Components) -> Running {
        Running::start_with(url, components, WorkerConfig::default()).await
    }

    /// A server whose worker, when it is on, claims what `worker` says.
    pub async fn start_with(url: &str, components: Components, worker: WorkerConfig) -> Running {
        Running::launch(url, components, worker, McpConfig::default()).await
    }

    /// A server with every component on and these MCP settings.
    pub async fn start_with_mcp(url: &str, mcp: McpConfig) -> Running {
        Running::launch(url, Components::all(), WorkerConfig::default(), mcp).await
    }

    async fn launch(
        url: &str,
        components: Components,
        worker: WorkerConfig,
        mcp: McpConfig,
    ) -> Running {
        let issuer = TestIssuer::start().await;
        let issuers: Vec<IssuerConfig> =
            serde_json::from_value(json!([issuer.entry.clone()])).unwrap();
        let verifier = Verifier::with_env(&issuers, |_| None).unwrap();
        let store = Store::connect(url, &ConnectOptions::default().tls(Tls::plaintext()))
            .await
            .unwrap();
        let models = Models::new(Arc::new(Nothing), Arc::new(Nothing));
        let pipeline = Pipeline::new(models, Ontology::default());
        let app = Arc::new(
            App::new(store, pipeline, verifier)
                .with_worker(worker)
                .with_mcp(mcp),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let base = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            gnomon_server::serve(listener, app, components, std::future::pending())
                .await
                .unwrap();
        });
        Running {
            base,
            issuer,
            http: reqwest::Client::new(),
            server,
        }
    }

    /// A server whose Store points at nothing, for calls that never reach the
    /// database.
    pub async fn without_database() -> Running {
        Running::start("postgres://nobody@127.0.0.1:1/none", Components::all()).await
    }

    /// `POST /v1/<operation>` with `body` and, when given, a bearer token.
    pub async fn post(&self, operation: &str, token: Option<&str>, body: &str) -> Reply {
        let mut request = self
            .http
            .post(format!("{}/v1/{operation}", self.base))
            .header("content-type", "application/json")
            .body(body.to_owned());
        if let Some(token) = token {
            request = request.bearer_auth(token);
        }
        let response = request.send().await.unwrap();
        let status = response.status().as_u16();
        let header = |name: &str| {
            response
                .headers()
                .get(name)
                .map(|v| v.to_str().unwrap().to_owned())
        };
        let content_type = header("content-type").unwrap_or_default();
        let www_authenticate = header("www-authenticate");
        let text = response.text().await.unwrap();
        let body = serde_json::from_str(&text).unwrap_or(Value::String(text));
        Reply {
            status,
            content_type,
            www_authenticate,
            body,
        }
    }

    /// The URL of the MCP endpoint.
    pub fn mcp_url(&self) -> String {
        format!("{}/mcp", self.base)
    }

    /// A user token for `tenant` with `scopes`, issued for the MCP server.
    pub fn mcp_token(&self, tenant: &str, scopes: &[&str]) -> String {
        let scopes: Vec<String> = scopes.iter().map(|s| s.to_string()).collect();
        self.issuer.mcp_token("valid", tenant, &scopes)
    }

    /// A user token for `tenant` with `scopes`.
    pub fn token(&self, tenant: &str, scopes: &[&str]) -> String {
        let scopes: Vec<String> = scopes.iter().map(|s| s.to_string()).collect();
        self.issuer.token("valid", tenant, &scopes)
    }
}
