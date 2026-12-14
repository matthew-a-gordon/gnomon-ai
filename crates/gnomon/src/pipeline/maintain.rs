//! `maintain`: one idempotent call per Scope that finds what is missing and
//! writes it (#39, ADR-0025).
//!
//! It finds gaps by query, as the Store's gap listing names them, and
//! repairs them in this order, each step with the inputs the one before it
//! wrote:
//!
//! 1. Edge Versions without a Sentence.
//! 2. Texts without an embedding, when the Pipeline has an embedder.
//! 3. Node Summaries: every Node without a current one, and every stale one,
//!    whatever the minimum number of changes.
//! 4. Communities and their Summaries: every Community that is stale, as
//!    ADR-0025 defines it, not only those the gap listing names, again
//!    whatever the minimum.
//! 5. Texts without an embedding again, because steps 3 and 4 wrote texts of
//!    their own. A second run finds nothing to do.
//!
//! The per-run limits of `add_episode`'s stages do not bind it: it repeats
//! each pass until a pass writes nothing, so a backlog those stages left
//! behind is cleared in one call.
//!
//! A gap that a model or the embedder rejects on its own, which no retry
//! changes, gets a failure record, and the gap listing skips it until
//! [`Caller::reset_gap_failures`] deletes the record. Any other failure ends
//! its step, is reported, and leaves its gaps for the next run. The steps
//! after it still run, and a Node or Community that waits for a Sentence
//! says so in its outcome.
//!
//! Nothing here keeps a record of what a run did. A run that writes through
//! the Store only repairs, so `maintain` also makes searchable a Version a
//! consumer wrote straight to the Store.

use jiff::Timestamp;

use super::graph::Failure;
use super::summaries::{self, MAX_GAP_NODES};
use super::usage::Metered;
use super::{CommunityRefresh, Pipeline, SummaryOutcome, SummaryRefresh};
use super::{embeddings, sentences};
use crate::model::{ModelError, for_tenant};
use crate::{
    AsOf, Caller, Error, GapKey, NodeId, Scope, StageError, StageUsage, TenantId, VersionId,
};

/// The most passes one step makes. Each pass writes up to its own limit, so
/// this bounds a run that never stops making progress.
const MAX_PASSES: usize = 1000;

/// A step of `maintain`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum MaintainStep {
    /// Writes the missing Sentences.
    Sentences,
    /// Stores the missing embeddings.
    Embeddings,
}

/// A step that ended early with an error that may pass. Its gaps are left
/// for the next run.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct MaintainFailure {
    /// The step.
    pub step: MaintainStep,
    /// The error that ended it.
    pub error: StageError,
}

/// What a `maintain` run did.
#[derive(Debug, Clone, PartialEq, Default)]
#[non_exhaustive]
pub struct MaintainReport {
    /// The Edge Versions that gained a Sentence.
    pub sentences: Vec<VersionId>,
    /// The hash of each text that gained a vector, in both embedding steps.
    pub embeddings: Vec<String>,
    /// What the Node Summary step did for each Node it looked at.
    pub summaries: SummaryRefresh,
    /// What the Community step did.
    pub communities: CommunityRefresh,
    /// The gaps that got a failure record in this run, with its error code.
    pub failed_permanently: Vec<(GapKey, String)>,
    /// The steps that ended early.
    pub failures: Vec<MaintainFailure>,
    /// What the model and embedder calls used, by model.
    pub usage: Vec<StageUsage>,
}

impl MaintainReport {
    /// Whether the run wrote nothing and found nothing to record.
    pub fn is_empty(&self) -> bool {
        self.sentences.is_empty()
            && self.embeddings.is_empty()
            && self.failed_permanently.is_empty()
            && self
                .summaries
                .nodes
                .iter()
                .all(|(_, o)| !matches!(o, SummaryOutcome::Written(_) | SummaryOutcome::Failed(_)))
            && self.communities.ended.is_empty()
            && self.communities.communities.iter().all(|c| {
                !matches!(
                    c.outcome,
                    super::CommunityOutcome::Written(_) | super::CommunityOutcome::Failed(_)
                )
            })
    }
}

fn add_usage(into: &mut Vec<StageUsage>, more: &[StageUsage]) {
    for u in more {
        match into.iter_mut().find(|t| t.model == u.model) {
            Some(t) => {
                t.calls += u.calls;
                t.input_tokens += u.input_tokens;
                t.output_tokens += u.output_tokens;
                t.cost_usd = match (t.cost_usd, u.cost_usd) {
                    (None, None) => None,
                    (a, b) => Some(a.unwrap_or(0.0) + b.unwrap_or(0.0)),
                };
            }
            None => into.push(u.clone()),
        }
    }
}

impl Pipeline {
    /// Finds and repairs the gaps of `scope` as `caller`, as of
    /// `as_of_valid`, which is usually now. See the module documentation for
    /// the order and the rules.
    ///
    /// The caller needs to see and write the Scope, and is refused before
    /// any model call when it cannot: [`Error::Forbidden`] for a Scope it
    /// may only read, [`Error::InvalidWrite`] for one it cannot see. A Node
    /// Summary is read and written as of `as_of_valid`, and the name of an
    /// Edge's endpoint in a Sentence is read at the Version's start, else at
    /// that instant.
    pub async fn maintain(
        &self,
        caller: &Caller<'_>,
        tenant: impl Into<Option<TenantId>>,
        scope: &Scope,
        as_of_valid: Timestamp,
    ) -> Result<MaintainReport, Error> {
        // A caller that cannot write the Scope is refused before any model
        // call, so reading a Scope does not let it spend model calls.
        let mut probe = caller.transaction(tenant).await?;
        let tenant = probe.tenant();
        let share = match probe.check_writable(scope).await {
            Ok(()) => probe.share_tenant().await,
            Err(e) => Err(e),
        };
        probe.rollback().await?;
        let repairs = self.repair(caller, tenant, scope, as_of_valid);
        for_tenant(share?, repairs).await
    }

    /// The repairs of [`maintain`](Pipeline::maintain), once the caller is
    /// known to be able to write the Scope.
    async fn repair(
        &self,
        caller: &Caller<'_>,
        tenant: TenantId,
        scope: &Scope,
        as_of_valid: Timestamp,
    ) -> Result<MaintainReport, Error> {
        let mut report = MaintainReport::default();
        let metered = Metered::new(&self.models);

        self.repair_sentences(&metered, caller, tenant, scope, as_of_valid, &mut report)
            .await?;
        self.repair_embeddings(&metered, caller, tenant, scope, &mut report)
            .await?;
        add_usage(&mut report.usage, &metered.usage());

        self.repair_summaries(caller, tenant, scope, as_of_valid, &mut report)
            .await?;
        // A Node's Summary is read as it stands, so the Communities follow it
        // (ADR-0025). The minimum is 1: every stale Community is regenerated.
        let refresh = self
            .refresh_communities_with(caller, tenant, scope, as_of_valid, 1)
            .await?;
        add_usage(&mut report.usage, &refresh.usage);
        report.communities = refresh;

        // The Summaries and Communities just written have texts of their own.
        let metered = Metered::new(&self.models);
        self.repair_embeddings(&metered, caller, tenant, scope, &mut report)
            .await?;
        add_usage(&mut report.usage, &metered.usage());
        Ok(report)
    }

    async fn repair_sentences(
        &self,
        models: &Metered<'_>,
        caller: &Caller<'_>,
        tenant: TenantId,
        scope: &Scope,
        as_of_valid: Timestamp,
        report: &mut MaintainReport,
    ) -> Result<(), Error> {
        let cx = sentences::Context {
            models,
            ontology: &self.ontology,
            instructions: self.instructions.as_deref(),
            timing: &self.timing,
            batch: self.sentence_batch,
            then: None,
        };
        for _ in 0..MAX_PASSES {
            let pass = sentences::repair(&cx, caller, tenant, scope, as_of_valid)
                .await
                .map_err(store_error)?;
            let progress = pass.written.len() + pass.refused.len();
            report.sentences.extend(pass.written);
            for version in pass.refused {
                record(
                    caller,
                    tenant,
                    scope,
                    GapKey::Sentence(version),
                    "model.refused",
                    report,
                )
                .await?;
            }
            if let Some(failure) = pass.failure {
                report
                    .failures
                    .push(step_failure(MaintainStep::Sentences, &failure));
                break;
            }
            if progress == 0 {
                break;
            }
        }
        Ok(())
    }

    async fn repair_embeddings(
        &self,
        models: &Metered<'_>,
        caller: &Caller<'_>,
        tenant: TenantId,
        scope: &Scope,
        report: &mut MaintainReport,
    ) -> Result<(), Error> {
        let Some(embedder) = self.embedder.as_deref() else {
            return Ok(());
        };
        let cx = embeddings::Context {
            models,
            embedder,
            timing: &self.timing,
            budget: self.embed_budget,
        };
        for _ in 0..MAX_PASSES {
            let pass = embeddings::repair(&cx, caller, tenant, scope)
                .await
                .map_err(store_error)?;
            let progress = pass.written.len() + pass.refused.len();
            report.embeddings.extend(pass.written);
            for hash in pass.refused {
                record(
                    caller,
                    tenant,
                    scope,
                    GapKey::Embedding(hash),
                    "embedder.rejected",
                    report,
                )
                .await?;
            }
            if let Some(failure) = pass.failure {
                report
                    .failures
                    .push(step_failure(MaintainStep::Embeddings, &failure));
                break;
            }
            if progress == 0 {
                break;
            }
        }
        Ok(())
    }

    /// Writes the Summary of every Node of the Scope that has none, and
    /// regenerates every one that is stale, whatever the minimum.
    async fn repair_summaries(
        &self,
        caller: &Caller<'_>,
        tenant: TenantId,
        scope: &Scope,
        as_of_valid: Timestamp,
        report: &mut MaintainReport,
    ) -> Result<(), Error> {
        let current: Vec<NodeId> = caller
            .read_scope_summaries(tenant, scope, AsOf::current(as_of_valid))
            .await?
            .into_iter()
            .map(|s| s.node)
            .collect();
        for _ in 0..MAX_PASSES {
            let gap_nodes = summaries::gap_nodes(caller, tenant, scope).await?;
            let refresh = self
                .refresh_summaries_with(caller, tenant, scope, &current, as_of_valid, 1)
                .await?;
            add_usage(&mut report.usage, &refresh.usage);
            let mut wrote = 0;
            for (node, outcome) in &refresh.nodes {
                match outcome {
                    SummaryOutcome::Written(_) if gap_nodes.contains(node) => wrote += 1,
                    SummaryOutcome::Failed(ModelError::Refused { .. })
                        if gap_nodes.contains(node) =>
                    {
                        record(
                            caller,
                            tenant,
                            scope,
                            GapKey::Summary(*node),
                            "model.refused",
                            report,
                        )
                        .await?;
                        wrote += 1;
                    }
                    _ => {}
                }
            }
            // A node is taken once, so a later pass reports only the Nodes
            // the gap listing then names.
            for entry in refresh.nodes {
                if !report.summaries.nodes.iter().any(|(n, _)| *n == entry.0)
                    || matches!(entry.1, SummaryOutcome::Written(_))
                {
                    report.summaries.nodes.retain(|(n, _)| *n != entry.0);
                    report.summaries.nodes.push(entry);
                }
            }
            if gap_nodes.len() < MAX_GAP_NODES || wrote == 0 {
                break;
            }
        }
        report.summaries.usage = report.usage.clone();
        Ok(())
    }
}

/// A failure that ends a step is not a Store error unless the Store failed.
fn store_error(failure: Failure) -> Error {
    match failure {
        Failure::Store(e) => e,
        other => Error::InvalidWrite(format!("maintain stopped on {}", other.record().0.code)),
    }
}

fn step_failure(step: MaintainStep, failure: &Failure) -> MaintainFailure {
    MaintainFailure {
        step,
        error: failure.record().0,
    }
}

/// Records a permanent failure of a gap. A gap an Erasure removed since the
/// listing needs none.
async fn record(
    caller: &Caller<'_>,
    tenant: TenantId,
    scope: &Scope,
    key: GapKey,
    code: &str,
    report: &mut MaintainReport,
) -> Result<(), Error> {
    match caller.record_gap_failure(tenant, scope, &key, code).await {
        Ok(()) => {
            report.failed_permanently.push((key, code.to_owned()));
            Ok(())
        }
        Err(Error::InvalidWrite(_)) => Ok(()),
        Err(e) => Err(e),
    }
}

#[cfg(test)]
mod tests {
    use super::super::{CommunityOutcome, CommunityReport};
    use super::*;
    use crate::{CommunityId, SummaryId};

    #[test]
    fn a_report_is_empty_only_when_the_run_wrote_or_recorded_nothing() {
        let id = || uuid::Uuid::new_v4();
        let node = NodeId(id());
        let community = |outcome| CommunityReport {
            members: vec![node],
            outcome,
        };
        assert!(MaintainReport::default().is_empty());
        // A Node or Community that was looked at and left as it was is no work.
        let looked_at = MaintainReport {
            summaries: SummaryRefresh {
                nodes: vec![
                    (node, SummaryOutcome::Fresh),
                    (node, SummaryOutcome::SentencesPending),
                ],
                usage: vec![],
            },
            communities: CommunityRefresh {
                communities: vec![community(CommunityOutcome::Fresh)],
                ..CommunityRefresh::default()
            },
            ..MaintainReport::default()
        };
        assert!(looked_at.is_empty(), "{looked_at:?}");

        let refused = || ModelError::Refused {
            reason: "no".into(),
        };
        let each: Vec<(&str, MaintainReport)> = vec![
            (
                "a Sentence",
                MaintainReport {
                    sentences: vec![VersionId(id())],
                    ..MaintainReport::default()
                },
            ),
            (
                "an embedding",
                MaintainReport {
                    embeddings: vec!["a hash".into()],
                    ..MaintainReport::default()
                },
            ),
            (
                "a failure record",
                MaintainReport {
                    failed_permanently: vec![(GapKey::Summary(node), "model.refused".into())],
                    ..MaintainReport::default()
                },
            ),
            (
                "a Node Summary",
                MaintainReport {
                    summaries: SummaryRefresh {
                        nodes: vec![(node, SummaryOutcome::Written(SummaryId(id())))],
                        usage: vec![],
                    },
                    ..MaintainReport::default()
                },
            ),
            (
                "a failed Node Summary",
                MaintainReport {
                    summaries: SummaryRefresh {
                        nodes: vec![(node, SummaryOutcome::Failed(refused()))],
                        usage: vec![],
                    },
                    ..MaintainReport::default()
                },
            ),
            (
                "an ended Community",
                MaintainReport {
                    communities: CommunityRefresh {
                        ended: vec![CommunityId(id())],
                        ..CommunityRefresh::default()
                    },
                    ..MaintainReport::default()
                },
            ),
            (
                "a Community",
                MaintainReport {
                    communities: CommunityRefresh {
                        communities: vec![community(CommunityOutcome::Written(CommunityId(id())))],
                        ..CommunityRefresh::default()
                    },
                    ..MaintainReport::default()
                },
            ),
            (
                "a failed Community",
                MaintainReport {
                    communities: CommunityRefresh {
                        communities: vec![community(CommunityOutcome::Failed(refused()))],
                        ..CommunityRefresh::default()
                    },
                    ..MaintainReport::default()
                },
            ),
        ];
        for (what, report) in each {
            assert!(!report.is_empty(), "a report with {what} is not empty");
        }
    }
}
