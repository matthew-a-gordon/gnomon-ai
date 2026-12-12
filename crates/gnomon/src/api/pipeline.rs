//! The Pipeline operations beside `add_episode` and `context` (#56):
//! `maintain`, and the queue-control calls `run_queue` and `count_due`.
//!
//! The queue-control calls run as the caller they are given. In-process,
//! that is `Store::as_worker` (ADR-0016). Over HTTP they are the queue
//! routes, which take a worker token once the worker issuer exists (#64,
//! ADR-0018). MCP does not expose any of the three (ADR-0019).

use std::time::Duration;

use jiff::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};
use uuid::Uuid;

use super::{ApiError, parse_time};
use crate::pipeline::{
    CommunityOutcome, MaintainReport, MaintainStep, Pipeline, QueueReport, QueueStop,
    SummaryOutcome, model_stage_error,
};
use crate::{Caller, DueCount, GapKey, Scope, StageError, StageUsage, TenantId};

/// The operation name of [`MaintainRequest`].
pub const MAINTAIN: &str = "maintain";
/// The operation name of [`RunQueueRequest`].
pub const RUN_QUEUE: &str = "run_queue";
/// The operation name of [`CountDueRequest`].
pub const COUNT_DUE: &str = "count_due";

/// The deadline of a [`RunQueueRequest`] that names none, in milliseconds.
/// It ends the call well inside the 30 to 60 second idle timeouts that load
/// balancers and serverless platforms commonly set.
pub const DEFAULT_RUN_QUEUE_DEADLINE_MS: u64 = 25_000;
/// The longest deadline a [`RunQueueRequest`] may name, in milliseconds. A
/// longer one is cut to it: a caller that wants more calls again, as the
/// server's own worker does.
pub const MAX_RUN_QUEUE_DEADLINE_MS: u64 = 120_000;
/// The stage limit of a [`RunQueueRequest`] that names none: the batch of
/// the server's own worker loop.
pub const DEFAULT_RUN_QUEUE_STAGES: u32 = 100;
/// The highest stage limit a [`RunQueueRequest`] may name. A higher one is
/// cut to it.
pub const MAX_RUN_QUEUE_STAGES: u32 = 1000;
/// The deadline of a [`MaintainRequest`] that names none, in milliseconds:
/// `run_queue`'s, for the same idle timeouts.
pub const DEFAULT_MAINTAIN_DEADLINE_MS: u64 = DEFAULT_RUN_QUEUE_DEADLINE_MS;
/// The longest deadline a [`MaintainRequest`] may name, in milliseconds. A
/// longer one is cut to it.
pub const MAX_MAINTAIN_DEADLINE_MS: u64 = MAX_RUN_QUEUE_DEADLINE_MS;

// ---------------------------------------------------------------------------
// maintain

/// Finds and repairs the gaps of one Scope (ADR-0025): missing Sentences,
/// missing embeddings, and missing or stale Node Summaries and Communities.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a request a consumer builds"
)]
pub struct MaintainRequest {
    /// The Tenant of the Scope. Left out, it is the caller's, or the default
    /// Tenant of a single-tenant deployment when the claims carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<Uuid>,
    /// The Scope to repair. The caller must see and write it.
    pub scope: String,
    /// The valid time Summaries are read and written as of, in RFC 3339.
    /// Left out, it is now.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[schemars(extend("format" = "date-time"))]
    pub valid_at: Option<String>,
    /// How long the run may take, in milliseconds. Left out, it is 25000; at
    /// most 120000. A run still going then ends with `unavailable`. What it
    /// repaired before is kept, and the next run repairs the rest.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
}

/// What a `maintain` run did. It holds no text a model wrote.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct MaintainResponse {
    /// The Edge Versions that gained a Sentence.
    pub sentences: Vec<Uuid>,
    /// The hash of each text that gained a vector.
    pub embeddings: Vec<String>,
    /// What the Node Summary step did for each Node it looked at.
    pub summaries: Vec<SummaryView>,
    /// Each Community of the new partition, and what the run did for it.
    pub communities: Vec<CommunityView>,
    /// The stored Communities the run closed.
    pub ended_communities: Vec<Uuid>,
    /// The gaps that got a failure record in this run. Later runs skip them
    /// until the record is reset.
    pub failed_permanently: Vec<GapFailureView>,
    /// The steps that ended early. Their gaps are left for the next run.
    pub failures: Vec<MaintainFailureView>,
    /// What the model and embedder calls used, by model.
    pub usage: Vec<UsageView>,
}

/// What the run did for one Node's Summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct SummaryView {
    /// The Node's ID.
    pub node: Uuid,
    /// What the run did for it.
    #[serde(flatten)]
    pub outcome: RefreshOutcome,
}

/// What the run did for one Community, by its members.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct CommunityView {
    /// The member Nodes, in order of ID.
    pub members: Vec<Uuid>,
    /// What the run did for it.
    #[serde(flatten)]
    pub outcome: RefreshOutcome,
}

/// What a refresh did for one Summary or Community.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "outcome", rename_all = "snake_case")]
#[non_exhaustive]
pub enum RefreshOutcome {
    /// A new one was written, with this ID.
    Written {
        /// The ID of the new Summary or Community row.
        id: Uuid,
    },
    /// The stored one is up to date.
    Fresh,
    /// The stored one is stale, and fewer changes than the minimum have
    /// come since it was written.
    Deferred {
        /// The changes since it was written.
        changes: usize,
        /// The changes a refresh waits for.
        minimum: usize,
    },
    /// Nothing that still exists cites an Episode of the Scope, so none was
    /// written.
    Missing,
    /// An Edge it needs has no Sentence yet.
    SentencesPending,
    /// The model call failed, with the code and status a stage records.
    Failed {
        /// The error code, such as `model.status`.
        code: String,
        /// The number the error carries, such as the provider's HTTP status.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        status: Option<i32>,
    },
}

/// A gap that got a failure record, and the error code recorded.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct GapFailureView {
    /// The gap.
    pub gap: GapView,
    /// The error code the failure record holds.
    pub code: String,
}

/// A gap: what is missing, and of what.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(tag = "type", rename_all = "snake_case")]
#[non_exhaustive]
pub enum GapView {
    /// The Edge Version with no Sentence.
    Sentence {
        /// The Edge Version's ID.
        version: Uuid,
    },
    /// The hash of the text with no embedding.
    Embedding {
        /// SHA-256 of the text, in hex.
        hash: String,
    },
    /// The Node with no current Summary.
    Summary {
        /// The Node's ID.
        node: Uuid,
    },
    /// The closed Community that lost its replacement.
    Community {
        /// The closed Community's ID.
        community: Uuid,
    },
}

/// A step that ended early.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct MaintainFailureView {
    /// The step that ended early.
    pub step: MaintainStepView,
    /// The code of the error that ended it.
    pub code: String,
    /// The number the error carries, such as the provider's HTTP status.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<i32>,
}

/// A step of `maintain` that can end early.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum MaintainStepView {
    /// Writing the missing Sentences.
    Sentences,
    /// Storing the missing embeddings.
    Embeddings,
}

/// One model's usage.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct UsageView {
    /// The model's name, as the provider gives it.
    pub model: String,
    /// The calls made.
    pub calls: i32,
    /// The input tokens the calls used.
    pub input_tokens: i64,
    /// The output tokens the calls used.
    pub output_tokens: i64,
    /// The cost in US dollars the provider reported, or `null` when it
    /// reported none.
    pub cost_usd: Option<f64>,
}

fn usage_view(u: StageUsage) -> UsageView {
    UsageView {
        model: u.model,
        calls: u.calls,
        input_tokens: u.input_tokens,
        output_tokens: u.output_tokens,
        cost_usd: u.cost_usd,
    }
}

fn failed(error: StageError) -> RefreshOutcome {
    RefreshOutcome::Failed {
        code: error.code,
        status: error.status,
    }
}

fn summary_outcome(o: SummaryOutcome) -> RefreshOutcome {
    match o {
        SummaryOutcome::Written(id) => RefreshOutcome::Written { id: id.0 },
        SummaryOutcome::Fresh => RefreshOutcome::Fresh,
        SummaryOutcome::Deferred { changes, minimum } => {
            RefreshOutcome::Deferred { changes, minimum }
        }
        SummaryOutcome::Missing => RefreshOutcome::Missing,
        SummaryOutcome::SentencesPending => RefreshOutcome::SentencesPending,
        SummaryOutcome::Failed(e) => failed(model_stage_error(&e)),
    }
}

fn community_outcome(o: CommunityOutcome) -> RefreshOutcome {
    match o {
        CommunityOutcome::Written(id) => RefreshOutcome::Written { id: id.0 },
        CommunityOutcome::Fresh => RefreshOutcome::Fresh,
        CommunityOutcome::Deferred { changes, minimum } => {
            RefreshOutcome::Deferred { changes, minimum }
        }
        CommunityOutcome::Missing => RefreshOutcome::Missing,
        CommunityOutcome::SentencesPending => RefreshOutcome::SentencesPending,
        CommunityOutcome::Failed(e) => failed(model_stage_error(&e)),
    }
}

fn gap_view(key: GapKey) -> GapView {
    match key {
        GapKey::Sentence(v) => GapView::Sentence { version: v.0 },
        GapKey::Embedding(hash) => GapView::Embedding { hash },
        GapKey::Summary(n) => GapView::Summary { node: n.0 },
        GapKey::Community(c) => GapView::Community { community: c.0 },
    }
}

fn maintain_view(r: MaintainReport) -> MaintainResponse {
    MaintainResponse {
        sentences: r.sentences.into_iter().map(|v| v.0).collect(),
        embeddings: r.embeddings,
        summaries: r
            .summaries
            .nodes
            .into_iter()
            .map(|(node, o)| SummaryView {
                node: node.0,
                outcome: summary_outcome(o),
            })
            .collect(),
        communities: r
            .communities
            .communities
            .into_iter()
            .map(|c| CommunityView {
                members: c.members.into_iter().map(|n| n.0).collect(),
                outcome: community_outcome(c.outcome),
            })
            .collect(),
        ended_communities: r.communities.ended.into_iter().map(|c| c.0).collect(),
        failed_permanently: r
            .failed_permanently
            .into_iter()
            .map(|(gap, code)| GapFailureView {
                gap: gap_view(gap),
                code,
            })
            .collect(),
        failures: r
            .failures
            .into_iter()
            .map(|f| MaintainFailureView {
                step: match f.step {
                    MaintainStep::Sentences => MaintainStepView::Sentences,
                    MaintainStep::Embeddings => MaintainStepView::Embeddings,
                },
                code: f.error.code,
                status: f.error.status,
            })
            .collect(),
        usage: r.usage.into_iter().map(usage_view).collect(),
    }
}

/// Repairs the gaps of `request.scope` as `caller`.
pub async fn maintain(
    pipeline: &Pipeline,
    caller: &Caller<'_>,
    request: &MaintainRequest,
) -> Result<MaintainResponse, ApiError> {
    let valid_at = match &request.valid_at {
        Some(t) => parse_time("valid_at", t)?,
        None => Timestamp::now(),
    };
    let deadline = maintain_deadline(request)?;
    let scope = Scope::new(request.scope.clone());
    let run = pipeline.maintain(caller, request.tenant.map(TenantId), &scope, valid_at);
    // Each repair commits on its own, so a run cut off here keeps what it
    // wrote. The model call in flight is dropped.
    match tokio::time::timeout(deadline, run).await {
        Ok(report) => Ok(maintain_view(report?)),
        Err(_) => Err(ApiError::DeadlinePassed(deadline)),
    }
}

// ---------------------------------------------------------------------------
// Queue control

/// Claims due stage records, and `maintain` requests when none is due, in
/// the caller's writable Scopes, and runs them until the deadline passes,
/// the stage limit is reached or nothing is due.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a request a consumer builds"
)]
pub struct RunQueueRequest {
    /// The Tenant to work in. Left out, it is the caller's, or the default
    /// Tenant of a single-tenant deployment when the claims carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<Uuid>,
    /// How long the call may claim new stages, in milliseconds. Left out, it
    /// is 25000; at most 120000. A stage running when it passes gets the
    /// `pipeline.queue_grace` setting to finish: unless set, 30 seconds in
    /// the server and 0 in a binding.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u64>,
    /// The most stages and `maintain` runs to make. Left out, it is 100; at
    /// most 1000.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_stages: Option<u32>,
}

/// What a `run_queue` call did.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct RunQueueResponse {
    /// The stages it ran to the end of an attempt.
    pub stages: usize,
    /// Of those, how many committed.
    pub succeeded: usize,
    /// Of those, how many failed and are due again after a backoff.
    pub retried: usize,
    /// Of those, how many failed for the last time.
    pub failed: usize,
    /// The `maintain` runs it made.
    pub maintained: usize,
    /// The stages and `maintain` runs it gave up on at the deadline. Another
    /// worker claims them when their lease ends.
    pub abandoned: usize,
    /// What a claim would take after the call.
    pub left_due: DueView,
    /// Why the call returned.
    pub stopped: QueueStopView,
}

/// Why `run_queue` returned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum QueueStopView {
    /// Nothing was due.
    Empty,
    /// The deadline passed.
    Deadline,
    /// The call ran as many stages as it was allowed.
    StageLimit,
}

/// How much a claim would take now in the caller's writable Scopes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[non_exhaustive]
pub struct DueView {
    /// Stage records that are pending, due for a retry or running with an
    /// expired lease.
    pub stages: u64,
    /// Scopes with a `maintain` request that is due.
    pub maintains: u64,
}

fn due_view(d: DueCount) -> DueView {
    DueView {
        stages: d.stages,
        maintains: d.maintains,
    }
}

fn queue_view(r: QueueReport) -> RunQueueResponse {
    RunQueueResponse {
        stages: r.stages,
        succeeded: r.succeeded,
        retried: r.retried,
        failed: r.failed,
        maintained: r.maintained,
        abandoned: r.abandoned,
        left_due: due_view(r.left_due),
        stopped: match r.stopped {
            QueueStop::Empty => QueueStopView::Empty,
            QueueStop::Deadline => QueueStopView::Deadline,
            QueueStop::StageLimit => QueueStopView::StageLimit,
        },
    }
}

/// The deadline and stage limit a request asks for, with the defaults and
/// the ceilings applied. Zero for either is `invalid_request`.
fn queue_bounds(request: &RunQueueRequest) -> Result<(Duration, usize), ApiError> {
    let deadline = match request.deadline_ms {
        Some(0) => {
            return Err(ApiError::InvalidRequest(
                "deadline_ms must be at least 1".into(),
            ));
        }
        Some(ms) => ms.min(MAX_RUN_QUEUE_DEADLINE_MS),
        None => DEFAULT_RUN_QUEUE_DEADLINE_MS,
    };
    let stages = match request.max_stages {
        Some(0) => {
            return Err(ApiError::InvalidRequest(
                "max_stages must be at least 1".into(),
            ));
        }
        Some(n) => n.min(MAX_RUN_QUEUE_STAGES),
        None => DEFAULT_RUN_QUEUE_STAGES,
    };
    Ok((Duration::from_millis(deadline), stages as usize))
}

/// The deadline a `maintain` request asks for, with the default and the
/// ceiling applied. Zero is `invalid_request`.
fn maintain_deadline(request: &MaintainRequest) -> Result<Duration, ApiError> {
    let ms = match request.deadline_ms {
        Some(0) => {
            return Err(ApiError::InvalidRequest(
                "deadline_ms must be at least 1".into(),
            ));
        }
        Some(ms) => ms.min(MAX_MAINTAIN_DEADLINE_MS),
        None => DEFAULT_MAINTAIN_DEADLINE_MS,
    };
    Ok(Duration::from_millis(ms))
}

/// Runs due stages as `caller`, a worker of one Tenant and Scope.
pub async fn run_queue(
    pipeline: &Pipeline,
    caller: &Caller<'_>,
    request: &RunQueueRequest,
) -> Result<RunQueueResponse, ApiError> {
    let (deadline, max_stages) = queue_bounds(request)?;
    let report = pipeline
        .run_queue(caller, request.tenant.map(TenantId), deadline, max_stages)
        .await?;
    Ok(queue_view(report))
}

/// Asks how much queued work is due in the caller's writable Scopes.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a request a consumer builds"
)]
pub struct CountDueRequest {
    /// The Tenant to count in. Left out, it is the caller's, or the default
    /// Tenant of a single-tenant deployment when the claims carry none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tenant: Option<Uuid>,
}

/// How much a claim would take now, read as `caller`.
pub async fn count_due(
    caller: &Caller<'_>,
    request: &CountDueRequest,
) -> Result<DueView, ApiError> {
    Ok(due_view(
        caller.count_due(request.tenant.map(TenantId)).await?,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bounds(body: serde_json::Value) -> Result<(Duration, usize), ApiError> {
        queue_bounds(&serde_json::from_value(body).unwrap())
    }

    #[test]
    fn a_queue_run_has_defaults_ceilings_and_no_zero() {
        let (d, n) = bounds(serde_json::json!({})).unwrap();
        assert_eq!((d, n), (Duration::from_secs(25), 100));
        let (d, n) =
            bounds(serde_json::json!({"deadline_ms": 10_000_000, "max_stages": 5000})).unwrap();
        assert_eq!((d, n), (Duration::from_secs(120), 1000));
        assert!(matches!(
            bounds(serde_json::json!({"deadline_ms": 0})),
            Err(ApiError::InvalidRequest(_))
        ));
        assert!(matches!(
            bounds(serde_json::json!({"max_stages": 0})),
            Err(ApiError::InvalidRequest(_))
        ));
    }

    #[test]
    fn a_maintain_run_has_a_default_deadline_a_ceiling_and_no_zero() {
        let deadline = |deadline_ms: Option<u64>| {
            let mut request = serde_json::json!({"scope": "support"});
            if let Some(ms) = deadline_ms {
                request["deadline_ms"] = ms.into();
            }
            maintain_deadline(&serde_json::from_value(request).unwrap())
        };
        assert_eq!(deadline(None).unwrap(), Duration::from_secs(25));
        assert_eq!(
            deadline(Some(10_000_000)).unwrap(),
            Duration::from_secs(120)
        );
        assert_eq!(deadline(Some(500)).unwrap(), Duration::from_millis(500));
        assert!(matches!(
            deadline(Some(0)),
            Err(ApiError::InvalidRequest(_))
        ));
    }

    #[test]
    fn an_outcome_is_flat_beside_its_subject() {
        let view = SummaryView {
            node: Uuid::nil(),
            outcome: RefreshOutcome::Deferred {
                changes: 1,
                minimum: 3,
            },
        };
        assert_eq!(
            serde_json::to_value(&view).unwrap(),
            serde_json::json!({"node": Uuid::nil(), "outcome": "deferred", "changes": 1, "minimum": 3})
        );
    }
}
