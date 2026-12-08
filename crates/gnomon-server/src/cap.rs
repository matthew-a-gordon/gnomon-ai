//! The cap on concurrent model calls (#49, story 47, ADR-0017).
//!
//! One [`CallCap`] holds the process's slots. Every chat model, embedder and
//! reranker the server builds from its configuration is wrapped so that each
//! call waits for a slot and gives it back when it ends. The cap wraps one
//! attempt: the wait between retries holds no slot. A call over the cap
//! waits; it is not refused, so a burst of requests is slowed and none
//! fails for it.

use std::sync::Arc;

use gnomon::embed::{EmbedFuture, Embedder, InputKind};
use gnomon::model::{ModelClient, ModelFuture, ModelRequest};
use gnomon::rerank::{RerankFuture, Reranker};
use tokio::sync::Semaphore;

/// The slots every model call of the process shares.
#[derive(Clone)]
pub(crate) struct CallCap {
    slots: Arc<Semaphore>,
}

impl CallCap {
    /// At most `calls` calls at once.
    pub(crate) fn new(calls: usize) -> CallCap {
        CallCap {
            slots: Arc::new(Semaphore::new(calls)),
        }
    }

    /// `inner`, waiting for a slot before each call.
    pub(crate) fn model(&self, inner: Arc<dyn ModelClient>) -> Arc<dyn ModelClient> {
        Arc::new(Capped {
            slots: self.slots.clone(),
            inner,
        })
    }

    pub(crate) fn embedder(&self, inner: Arc<dyn Embedder>) -> Arc<dyn Embedder> {
        Arc::new(Capped {
            slots: self.slots.clone(),
            inner,
        })
    }

    pub(crate) fn reranker(&self, inner: Arc<dyn Reranker>) -> Arc<dyn Reranker> {
        Arc::new(Capped {
            slots: self.slots.clone(),
            inner,
        })
    }
}

struct Capped<T: ?Sized> {
    slots: Arc<Semaphore>,
    inner: Arc<T>,
}

impl ModelClient for Capped<dyn ModelClient> {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        Box::pin(async move {
            let _slot = self.slots.acquire().await.expect("the cap is never closed");
            self.inner.complete(request).await
        })
    }
}

impl Embedder for Capped<dyn Embedder> {
    fn max_batch(&self) -> usize {
        self.inner.max_batch()
    }

    fn model_name(&self) -> String {
        self.inner.model_name()
    }

    fn embed<'a>(&'a self, texts: &'a [String], kind: InputKind) -> EmbedFuture<'a> {
        Box::pin(async move {
            let _slot = self.slots.acquire().await.expect("the cap is never closed");
            self.inner.embed(texts, kind).await
        })
    }
}

impl Reranker for Capped<dyn Reranker> {
    fn rerank<'a>(&'a self, query: &'a str, documents: &'a [String]) -> RerankFuture<'a> {
        Box::pin(async move {
            let _slot = self.slots.acquire().await.expect("the cap is never closed");
            self.inner.rerank(query, documents).await
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use gnomon::embed::Embedded;
    use gnomon::model::ModelReply;

    use super::*;

    /// Counts the calls in flight and the most there ever were.
    #[derive(Default)]
    struct Busy {
        now: AtomicUsize,
        most: AtomicUsize,
    }

    impl Busy {
        async fn call(&self) {
            let now = self.now.fetch_add(1, Ordering::SeqCst) + 1;
            self.most.fetch_max(now, Ordering::SeqCst);
            tokio::time::sleep(Duration::from_millis(20)).await;
            self.now.fetch_sub(1, Ordering::SeqCst);
        }
    }

    impl ModelClient for Busy {
        fn complete<'a>(&'a self, _: &'a ModelRequest) -> ModelFuture<'a> {
            Box::pin(async move {
                self.call().await;
                Ok(ModelReply::new("{}"))
            })
        }
    }

    impl Embedder for Busy {
        fn max_batch(&self) -> usize {
            8
        }

        fn model_name(&self) -> String {
            "busy-embedder".to_owned()
        }

        fn embed<'a>(&'a self, texts: &'a [String], _: InputKind) -> EmbedFuture<'a> {
            Box::pin(async move {
                self.call().await;
                Ok(Embedded {
                    vectors: vec![vec![0.0]; texts.len()],
                    usage: None,
                })
            })
        }
    }

    impl Reranker for Busy {
        fn rerank<'a>(&'a self, _: &'a str, _: &'a [String]) -> RerankFuture<'a> {
            Box::pin(async move {
                self.call().await;
                Ok(Vec::new())
            })
        }
    }

    #[tokio::test]
    async fn chat_embed_and_rerank_calls_share_one_cap() {
        let busy = Arc::new(Busy::default());
        let cap = CallCap::new(3);
        let model = cap.model(busy.clone());
        let embedder = cap.embedder(busy.clone());
        let reranker = cap.reranker(busy.clone());
        // The usage of an embedding call is recorded under the inner
        // embedder's model, so the cap passes its name through.
        assert_eq!(embedder.max_batch(), 8);
        assert_eq!(embedder.model_name(), "busy-embedder");

        let request = ModelRequest {
            role: gnomon::model::ModelRole::Main,
            instructions: String::new(),
            messages: Vec::new(),
            schema: serde_json::json!({}),
        };
        let texts = vec!["a".to_owned()];
        let mut calls = tokio::task::JoinSet::new();
        for i in 0..12 {
            let (model, embedder, reranker) = (model.clone(), embedder.clone(), reranker.clone());
            let (request, texts) = (request.clone(), texts.clone());
            calls.spawn(async move {
                match i % 3 {
                    0 => drop(model.complete(&request).await.unwrap()),
                    1 => drop(embedder.embed(&texts, InputKind::Document).await.unwrap()),
                    _ => drop(reranker.rerank("q", &texts).await.unwrap()),
                }
            });
        }
        while calls.join_next().await.transpose().unwrap().is_some() {}
        assert_eq!(busy.most.load(Ordering::SeqCst), 3);
    }
}
