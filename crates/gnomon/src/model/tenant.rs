//! The Tenant the running work is for, for whoever shares the model calls
//! between Tenants (#300).
//!
//! The Pipeline runs each stage, `maintain` and a Search's embedding
//! [`for_tenant`], and a wrapper around a model, an embedder or a reranker
//! reads it with [`work_tenant`]. A task-local starts no task (ADR-0016), so
//! a call handed to a task of its own would not see it.

use std::future::Future;

use crate::TenantId;

tokio::task_local! {
    static WORK_TENANT: Option<TenantId>;
}

/// `work`, whose model calls read that they are for `tenant`. `None` is work
/// that takes no Tenant's share.
pub fn for_tenant<F: Future>(tenant: Option<TenantId>, work: F) -> impl Future<Output = F::Output> {
    WORK_TENANT.scope(tenant, work)
}

/// The Tenant the running work is for, or `None` when none was named.
pub fn work_tenant() -> Option<TenantId> {
    WORK_TENANT.try_with(|tenant| *tenant).ok().flatten()
}
