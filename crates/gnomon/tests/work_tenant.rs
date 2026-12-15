//! The Tenant the Pipeline says its model calls are for (#300): each stage,
//! inline and from the queue, `maintain`, and the embedding and reranking of
//! a context. A single-tenant deployment names none. The models are
//! scripted, so the suite needs no network and no key.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{Arc, Mutex};

use gnomon::embed::{EmbedFuture, Embedded, Embedder, InputKind};
use gnomon::model::{ModelClient, ModelFuture, ModelReply, ModelRequest, Models, work_tenant};
use gnomon::pipeline::{AddEpisode, ContextRequest, Ontology, Pipeline, PipelineError};
use gnomon::rerank::{Ranked, RerankFuture, Reranker};
use gnomon::{Error, Scope, Store, TenantId};
use gnomon_conformance::script::scripted_reply;
use support::{TestDb, utc};

const SCOPE: &str = "support";

/// Every model, embedder and reranker, which notes the Tenant each call says
/// it is for.
#[derive(Default)]
struct Noting {
    seen: Mutex<Vec<(&'static str, Option<TenantId>)>>,
}

impl Noting {
    fn note(&self, call: &'static str) {
        self.seen.lock().unwrap().push((call, work_tenant()));
    }

    /// The calls since the last take, each kind once with its Tenant.
    fn take(&self) -> Vec<(&'static str, Option<TenantId>)> {
        let mut seen = std::mem::take(&mut *self.seen.lock().unwrap());
        seen.sort_by_key(|(call, tenant)| (*call, tenant.map(|t| t.0)));
        seen.dedup();
        seen
    }
}

impl ModelClient for Noting {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        self.note("chat");
        let reply = scripted_reply(&request.schema, &request.messages[0].text);
        Box::pin(async move { Ok(ModelReply::new(reply.to_string())) })
    }
}

impl Embedder for Noting {
    fn max_batch(&self) -> usize {
        64
    }

    fn embed<'a>(&'a self, texts: &'a [String], _: InputKind) -> EmbedFuture<'a> {
        self.note("embed");
        let mut vector = vec![0.0; 1536];
        vector[0] = 1.0;
        Box::pin(async move {
            Ok(Embedded {
                vectors: vec![vector; texts.len()],
                usage: None,
            })
        })
    }
}

impl Reranker for Noting {
    fn rerank<'a>(&'a self, _: &'a str, documents: &'a [String]) -> RerankFuture<'a> {
        self.note("rerank");
        let ranked = (0..documents.len())
            .map(|index| Ranked { index, score: 1.0 })
            .collect();
        Box::pin(async move { Ok(ranked) })
    }
}

fn pipeline(noting: &Arc<Noting>) -> Pipeline {
    Pipeline::new(
        Models::new(noting.clone(), noting.clone()),
        Ontology::default(),
    )
    .with_embedder(noting.clone())
    .with_reranker(noting.clone())
}

fn episode(tenant: TenantId, content: &str, wait: bool) -> AddEpisode {
    let mut request = AddEpisode::new(Scope::new(SCOPE), content, utc(2026, 3, 1));
    request.tenant = Some(tenant);
    request.wait = wait;
    request
}

/// What the calls of each path said, one path after the other: an inline
/// `add_episode`, a queued stage, `maintain` and a context.
async fn each_path(store: &Store, tenant: TenantId) -> [Vec<(&'static str, Option<TenantId>)>; 4] {
    let noting = Arc::new(Noting::default());
    let pipeline = pipeline(&noting);
    let caller = store.as_worker(tenant, Scope::new(SCOPE), None);

    let inline = episode(tenant, "[Ada] met [Babbage].", true);
    pipeline.add_episode(&caller, inline).await.unwrap();
    let inline = noting.take();

    let queued = episode(tenant, "[Grace] met [Hopper].", false);
    pipeline.add_episode(&caller, queued).await.unwrap();
    assert_eq!(noting.take(), []);
    pipeline
        .run_queue(
            &caller,
            Some(tenant),
            std::time::Duration::from_secs(60),
            100,
        )
        .await
        .unwrap();
    let queued = noting.take();

    pipeline
        .maintain(&caller, tenant, &Scope::new(SCOPE), utc(2026, 4, 1))
        .await
        .unwrap();
    let maintained = noting.take();

    let mut request = ContextRequest::new("Ada", 1000);
    request.tenant = Some(tenant);
    pipeline.context(&caller, request).await.unwrap();
    let context = noting.take();

    [inline, queued, maintained, context]
}

fn all_say(tenant: Option<TenantId>) -> [Vec<(&'static str, Option<TenantId>)>; 4] {
    [
        vec![("chat", tenant), ("embed", tenant)],
        vec![("chat", tenant), ("embed", tenant)],
        vec![("chat", tenant), ("embed", tenant)],
        vec![("embed", tenant), ("rerank", tenant)],
    ]
}

#[tokio::test]
async fn in_multi_tenant_mode_every_path_names_the_tenant_the_work_is_for() {
    let db = TestDb::migrated().await;
    db.switch_to_multi_tenant().await;
    let tenant = support::tenant();
    let store = db.store().await;

    assert_eq!(each_path(&store, tenant).await, all_say(Some(tenant)));
}

#[tokio::test]
async fn a_single_tenant_deployment_names_no_tenant() {
    let db = TestDb::migrated().await;
    let tenant = db.default_tenant().await;
    let store = db.store().await;

    assert_eq!(each_path(&store, tenant).await, all_say(None));
}

/// A context's embedding is charged to the Tenant the caller is in, never to
/// one it only names, so no caller can use up another Tenant's share.
#[tokio::test]
async fn a_context_that_names_another_tenant_is_refused_before_any_model_call() {
    let db = TestDb::migrated().await;
    db.switch_to_multi_tenant().await;
    let (mine, theirs) = (support::tenant(), support::tenant());
    let store = db.store().await;
    let caller = store.as_worker(mine, Scope::new(SCOPE), None);
    let noting = Arc::new(Noting::default());

    let mut request = ContextRequest::new("Ada", 1000);
    request.tenant = Some(theirs);
    let refused = pipeline(&noting).context(&caller, request).await;

    assert!(
        matches!(refused, Err(PipelineError::Store(Error::TenantMismatch(_)))),
        "{refused:?}"
    );
    assert_eq!(noting.take(), []);
}
