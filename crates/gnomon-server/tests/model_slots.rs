//! One Tenant's share of the model slots (#300), on a server built from its
//! configuration as `gnomon serve` builds it, so `[limits]
//! tenant_model_calls` reaches the cap and each request's Tenant reaches it
//! too. The embeddings endpoint is a local one that holds every request until
//! the test releases it.

#![allow(clippy::unwrap_used)]

#[path = "../../gnomon/tests/issuer/mod.rs"]
mod issuer;
#[path = "../../gnomon/tests/support/mod.rs"]
mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use axum::http::StatusCode;
use axum::routing::post;
use gnomon::config::Config;
use gnomon_server::{App, Components};
use issuer::TestIssuer;
use serde_json::json;
use support::TestDb;
use tokio::net::TcpListener;
use tokio::sync::oneshot;

/// A request's body, and what answers it.
type Request = (String, oneshot::Sender<()>);

/// The embedding requests the endpoint holds, each with the text it came to
/// embed.
#[derive(Clone, Default)]
struct Endpoint {
    open: Arc<Mutex<Vec<Request>>>,
}

impl Endpoint {
    /// The requests open for the query `tag`.
    fn open(&self, tag: &str) -> usize {
        let open = self.open.lock().unwrap();
        open.iter().filter(|(body, _)| body.contains(tag)).count()
    }

    /// Ends the oldest open request for `tag` with a refusal, which the
    /// context goes on without.
    fn release(&self, tag: &str) {
        let mut open = self.open.lock().unwrap();
        let oldest = open.iter().position(|(body, _)| body.contains(tag));
        open.remove(oldest.unwrap()).1.send(()).unwrap();
    }

    /// Waits until this many requests are open for each tag, and then long
    /// enough for one more to arrive, were it let through.
    async fn settles_at(&self, a: usize, b: usize) {
        let counts = || (self.open("tenant-a"), self.open("tenant-b"));
        let reached = async {
            while counts() != (a, b) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        };
        let _ = tokio::time::timeout(Duration::from_secs(30), reached).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert_eq!(counts(), (a, b));
    }

    /// Serves the endpoint and gives its base URL.
    async fn start(&self) -> String {
        let endpoint = self.clone();
        let router = axum::Router::new().route(
            "/embeddings",
            post(move |body: String| async move {
                let (release, released) = oneshot::channel();
                endpoint.open.lock().unwrap().push((body, release));
                let _ = released.await;
                StatusCode::BAD_REQUEST
            }),
        );
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        tokio::spawn(async move { axum::serve(listener, router).await });
        url
    }
}

#[tokio::test]
async fn a_tenant_holds_no_more_model_calls_than_its_configured_share() {
    let db = TestDb::migrated().await;
    db.switch_to_multi_tenant().await;
    let issuer = TestIssuer::start().await;
    let endpoint = Endpoint::default();
    let base_url = endpoint.start().await;
    let chat = json!({"adapter": "openai", "base_url": base_url, "model": "local"});
    // Unset, a Tenant's share of 4 slots would be 2.
    let config = Config::from_value(
        json!({
            "models": {
                "main": chat,
                "small": chat,
                "embedder": {
                    "adapter": "openai",
                    "base_url": base_url,
                    "model": "local",
                    "max_batch": 8,
                    "max_input_tokens": 1000
                }
            },
            "server": {"database_tls": "plaintext", "max_model_calls": 4},
            "limits": {"tenant_model_calls": 1},
            "issuers": issuer.entries()
        }),
        [],
    )
    .unwrap();
    let app = App::from_config(&config, &db.login_url(), |_| None)
        .await
        .unwrap();
    let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}/v1/context", listener.local_addr().unwrap());
    let components = Components {
        api: true,
        mcp: false,
        worker: false,
    };
    let shutdown = std::future::pending();
    tokio::spawn(gnomon_server::serve(
        listener,
        Arc::new(app),
        components,
        shutdown,
    ));

    let client = reqwest::Client::new();
    let (a, b) = (support::tenant(), support::tenant());
    let context = |tenant: gnomon::TenantId, tag: &str| {
        let token = issuer.token("valid", &tenant.0.to_string(), &["support".to_owned()]);
        let body = json!({"tenant": tenant.0, "query": tag, "max_tokens": 100});
        let request = client.post(&url).bearer_auth(token).json(&body);
        tokio::spawn(async move { request.send().await.unwrap().status() })
    };

    let mut calls = vec![context(a, "tenant-a"), context(a, "tenant-a")];
    endpoint.settles_at(1, 0).await;
    calls.push(context(b, "tenant-b"));
    endpoint.settles_at(1, 1).await;

    endpoint.release("tenant-a");
    endpoint.settles_at(1, 1).await;
    endpoint.release("tenant-a");
    endpoint.release("tenant-b");
    for call in calls {
        assert_eq!(call.await.unwrap(), StatusCode::OK.as_u16());
    }
}
