//! The cap on concurrent model calls (#49, story 47, ADR-0017), shared
//! between Tenants (#300).
//!
//! One [`CallCap`] holds the process's slots. Every chat model, embedder and
//! reranker the server builds from its configuration is wrapped so that each
//! call waits for a slot and gives it back when it ends. The cap wraps one
//! attempt: the wait between retries holds no slot. A call over the cap
//! waits; it is not refused, so a burst of requests is slowed and none
//! fails for it.
//!
//! A call is for the Tenant [`work_tenant`] names. A free slot goes to the
//! waiting Tenant that holds the fewest, and of those that hold the same to
//! the call that has waited longest, so one Tenant's many calls do not make
//! another wait for all of them. No Tenant holds more than its share, even
//! when no other is waiting. The calls that name no Tenant, which are all
//! those of a single-tenant deployment, share one bucket that has no share
//! of its own and may take every slot.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use gnomon::TenantId;
use gnomon::embed::{EmbedFuture, Embedder, InputKind};
use gnomon::model::{ModelClient, ModelFuture, ModelRequest, work_tenant};
use gnomon::rerank::{RerankFuture, Reranker};
use tokio::sync::oneshot;

/// The slots every model call of the process shares.
#[derive(Clone)]
pub(crate) struct CallCap {
    slots: Arc<Slots>,
}

impl CallCap {
    /// At most `calls` calls at once, and at most `per_tenant` of them for
    /// one Tenant.
    pub(crate) fn new(calls: usize, per_tenant: usize) -> CallCap {
        CallCap {
            slots: Arc::new(Slots {
                per_tenant,
                state: Mutex::new(State {
                    free: calls,
                    held: HashMap::new(),
                    waiting: Vec::new(),
                    next: 0,
                }),
            }),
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

/// The slots, and who holds and waits for them.
struct Slots {
    per_tenant: usize,
    state: Mutex<State>,
}

struct State {
    free: usize,
    /// The slots each bucket holds, for those that hold one.
    held: HashMap<Option<TenantId>, usize>,
    /// The calls with no slot yet, the one that has waited longest first.
    waiting: Vec<Waiter>,
    /// The ID of the next call.
    next: u64,
}

struct Waiter {
    id: u64,
    tenant: Option<TenantId>,
    wake: oneshot::Sender<()>,
}

impl Slots {
    /// Waits for a slot for the Tenant the running work is for.
    async fn acquire(&self) -> Slot<'_> {
        let tenant = work_tenant();
        let (wake, woken) = oneshot::channel();
        let slot = {
            let mut state = self.state();
            let id = state.next;
            state.next += 1;
            state.waiting.push(Waiter { id, tenant, wake });
            self.hand_out(&mut state);
            Slot {
                slots: self,
                id,
                tenant,
            }
        };
        woken.await.expect("a waiter is woken before it is let go");
        slot
    }

    /// Gives each free slot to a waiting call that may hold one.
    fn hand_out(&self, state: &mut State) {
        while state.free > 0 {
            let held = |w: &Waiter| state.held.get(&w.tenant).copied().unwrap_or(0);
            // `min_by_key` gives the first of the fewest, which has waited
            // longest.
            let Some((next, _)) = state
                .waiting
                .iter()
                .enumerate()
                .filter(|(_, w)| w.tenant.is_none() || held(w) < self.per_tenant)
                .min_by_key(|(_, w)| held(w))
            else {
                return;
            };
            let waiter = state.waiting.remove(next);
            state.free -= 1;
            *state.held.entry(waiter.tenant).or_default() += 1;
            // A call that was dropped hears nothing, and its `Slot` gives
            // the slot back.
            let _ = waiter.wake.send(());
        }
    }

    /// The state. No code panics while it holds the lock.
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// One call's place: in the queue until it is handed a slot, then that slot.
/// Dropping it gives up whichever it has.
struct Slot<'a> {
    slots: &'a Slots,
    id: u64,
    tenant: Option<TenantId>,
}

impl Drop for Slot<'_> {
    fn drop(&mut self) {
        let mut state = self.slots.state();
        if let Some(place) = state.waiting.iter().position(|w| w.id == self.id) {
            state.waiting.remove(place);
            return;
        }
        state.free += 1;
        let held = state
            .held
            .get_mut(&self.tenant)
            .expect("a slot is counted until it is dropped");
        *held -= 1;
        if *held == 0 {
            state.held.remove(&self.tenant);
        }
        self.slots.hand_out(&mut state);
    }
}

struct Capped<T: ?Sized> {
    slots: Arc<Slots>,
    inner: Arc<T>,
}

impl ModelClient for Capped<dyn ModelClient> {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        Box::pin(async move {
            let _slot = self.slots.acquire().await;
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
            let _slot = self.slots.acquire().await;
            self.inner.embed(texts, kind).await
        })
    }
}

impl Reranker for Capped<dyn Reranker> {
    fn rerank<'a>(&'a self, query: &'a str, documents: &'a [String]) -> RerankFuture<'a> {
        Box::pin(async move {
            let _slot = self.slots.acquire().await;
            self.inner.rerank(query, documents).await
        })
    }
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::time::Duration;

    use gnomon::embed::Embedded;
    use std::task::{Context, Waker};

    use gnomon::TenantId;
    use gnomon::model::{ModelReply, for_tenant, work_tenant};
    use tokio::sync::oneshot;
    use tokio::task::JoinHandle;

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
        let cap = CallCap::new(3, 3);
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

    /// Holds every call until the test releases it, and counts the calls
    /// each Tenant has open.
    #[derive(Default)]
    struct Held {
        open: std::sync::Mutex<Vec<(Option<TenantId>, oneshot::Sender<()>)>>,
    }

    impl Held {
        /// The calls `tenant` has open.
        fn open(&self, tenant: Option<TenantId>) -> usize {
            let mut open = self.open.lock().unwrap();
            open.retain(|(_, call)| !call.is_closed());
            open.iter().filter(|(t, _)| *t == tenant).count()
        }

        /// Ends the oldest open call of `tenant`.
        fn release(&self, tenant: Option<TenantId>) {
            let mut open = self.open.lock().unwrap();
            let oldest = open.iter().position(|(t, _)| *t == tenant).unwrap();
            open.remove(oldest).1.send(()).unwrap();
        }
    }

    impl ModelClient for Held {
        fn complete<'a>(&'a self, _: &'a ModelRequest) -> ModelFuture<'a> {
            Box::pin(async move {
                let (release, released) = oneshot::channel();
                self.open.lock().unwrap().push((work_tenant(), release));
                let _ = released.await;
                Ok(ModelReply::new("{}"))
            })
        }
    }

    fn tenant(n: u128) -> Option<TenantId> {
        Some(TenantId(uuid::Uuid::from_u128(n)))
    }

    fn request() -> ModelRequest {
        ModelRequest {
            role: gnomon::model::ModelRole::Main,
            instructions: String::new(),
            messages: Vec::new(),
            schema: serde_json::json!({}),
        }
    }

    /// Makes one call for `tenant`, on a task of its own.
    fn call(model: &Arc<dyn ModelClient>, tenant: Option<TenantId>) -> JoinHandle<()> {
        let model = model.clone();
        tokio::spawn(for_tenant(tenant, async move {
            model.complete(&request()).await.unwrap();
        }))
    }

    /// Lets every task run until it can go no further. The clock is paused,
    /// so it moves only once no task has anything left to do.
    async fn settle() {
        tokio::time::sleep(Duration::from_millis(1)).await;
    }

    /// A model that holds its calls, behind a cap.
    fn held(calls: usize, per_tenant: usize) -> (Arc<Held>, Arc<dyn ModelClient>) {
        let held = Arc::new(Held::default());
        let model = CallCap::new(calls, per_tenant).model(held.clone());
        (held, model)
    }

    #[tokio::test(start_paused = true)]
    async fn two_tenants_waiting_on_a_full_cap_get_slots_in_turn() {
        let (held, model) = held(2, 2);
        let (a, b) = (tenant(1), tenant(2));
        for _ in 0..6 {
            call(&model, a);
        }
        settle().await;
        for _ in 0..3 {
            call(&model, b);
        }
        settle().await;
        assert_eq!((held.open(a), held.open(b)), (2, 0));

        // Every call of `a` has waited longer than those of `b`, but `b`
        // holds fewer.
        held.release(a);
        settle().await;
        assert_eq!((held.open(a), held.open(b)), (1, 1));

        for ended in [a, b, a, b] {
            held.release(ended);
            settle().await;
            assert_eq!((held.open(a), held.open(b)), (1, 1));
        }
    }

    #[tokio::test(start_paused = true)]
    async fn of_tenants_that_hold_the_same_the_oldest_waiter_goes_first() {
        let (held, model) = held(1, 1);
        let (a, b, c) = (tenant(1), tenant(2), tenant(3));
        for who in [c, b, a] {
            call(&model, who);
            settle().await;
        }

        held.release(c);
        settle().await;
        assert_eq!((held.open(a), held.open(b)), (0, 1));
        held.release(b);
        settle().await;
        assert_eq!(held.open(a), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn one_tenant_alone_holds_no_more_than_its_share() {
        let (held, model) = held(8, 3);
        let a = tenant(1);
        for _ in 0..10 {
            call(&model, a);
        }
        settle().await;
        assert_eq!(held.open(a), 3);
        held.release(a);
        settle().await;
        assert_eq!(held.open(a), 3);
    }

    /// The share is per Tenant, so a single-tenant deployment, whose calls
    /// name none, has every slot.
    #[tokio::test(start_paused = true)]
    async fn calls_for_no_tenant_share_one_bucket_that_may_take_every_slot() {
        let (held, model) = held(4, 1);
        let a = tenant(1);
        for _ in 0..6 {
            call(&model, None);
        }
        settle().await;
        assert_eq!(held.open(None), 4);

        // The bucket holds more than `a`, so a free slot goes to `a`, and
        // only the one that `a` may hold.
        call(&model, a);
        call(&model, a);
        settle().await;
        held.release(None);
        settle().await;
        assert_eq!((held.open(None), held.open(a)), (3, 1));
        held.release(None);
        settle().await;
        assert_eq!((held.open(None), held.open(a)), (3, 1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_that_is_dropped_gives_up_its_slot_or_its_place() {
        let (held, model) = held(1, 1);
        let (a, b, c) = (tenant(1), tenant(2), tenant(3));
        let holder = call(&model, a);
        settle().await;
        let waiter = call(&model, b);
        settle().await;
        call(&model, c);
        settle().await;

        // A waiter that leaves takes no slot.
        waiter.abort();
        settle().await;
        // A holder that is dropped frees its slot for the next one.
        holder.abort();
        settle().await;
        assert_eq!((held.open(a), held.open(b), held.open(c)), (0, 0, 1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_call_dropped_after_its_slot_came_and_before_it_ran_gives_it_back() {
        let (held, model) = held(1, 1);
        let (a, b) = (tenant(1), tenant(2));
        let holder = call(&model, a);
        settle().await;
        let request = request();
        let mut waiting = model.complete(&request);
        let mut context = Context::from_waker(Waker::noop());
        assert!(waiting.as_mut().poll(&mut context).is_pending());

        // The slot passes to the waiting call, which is dropped before it
        // is polled again.
        holder.abort();
        settle().await;
        drop(waiting);
        call(&model, b);
        settle().await;
        assert_eq!(held.open(b), 1);
    }
}
