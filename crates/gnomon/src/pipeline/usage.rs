//! What a stage's model calls used (ADR-0011, #44).
//!
//! A stage makes its calls through [`Metered`], which has the signature of
//! [`Models::call`] and counts each reply's usage by model. The stage writes
//! the counts with its stage record, on success and on failure, so a failed
//! attempt's cost is kept. A count is a model name and numbers. It holds no
//! text, and neither does the tracing event [`trace`] emits.

use serde::de::DeserializeOwned;

use crate::model::{Call, ChatRequest, ModelError, Models, ReplyUsage, UsageMeter};
use crate::{EpisodeId, StageUsage};

/// The models of one stage run, with the usage of the calls made so far.
pub(super) struct Metered<'a> {
    models: &'a Models,
    meter: UsageMeter,
}

impl<'a> Metered<'a> {
    pub(super) fn new(models: &'a Models) -> Self {
        Metered {
            models,
            meter: UsageMeter::default(),
        }
    }

    /// [`Models::call`], counting the usage of its replies.
    pub(super) async fn call<T: DeserializeOwned>(
        &self,
        call: Call,
        request: ChatRequest,
    ) -> Result<T, ModelError> {
        self.models.call_metered(&self.meter, call, request).await
    }

    /// Counts one call to the embedder. `configured` is the model's name in
    /// the configuration, which the count takes when the endpoint reported
    /// none.
    pub(super) fn embedded(&self, configured: &str, usage: Option<&ReplyUsage>) {
        self.meter.add_usage(configured.to_owned(), usage);
    }

    /// The usage so far, by model.
    pub(super) fn usage(&self) -> Vec<StageUsage> {
        self.meter.usage()
    }
}

/// Emits one event for each model in `usage`, with the fields of the stage
/// record's usage row.
pub(super) fn trace(episode: EpisodeId, stage: &str, usage: &[StageUsage]) {
    for u in usage {
        tracing::info!(
            target: "gnomon::pipeline::usage",
            episode = %episode,
            stage,
            model = %u.model,
            calls = u.calls,
            input_tokens = u.input_tokens,
            output_tokens = u.output_tokens,
            cost_usd = u.cost_usd,
            "stage usage"
        );
    }
}
