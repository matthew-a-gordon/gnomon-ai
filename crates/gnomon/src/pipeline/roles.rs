//! The chat models, the embedder and the reranker a Pipeline uses, built
//! from the configuration with any role a binding replaces by a function
//! (#59). The server and both bindings build their Pipeline here.

use std::num::NonZeroUsize;
use std::sync::Arc;
use std::time::Duration;

use crate::callback::{
    Callback, CallbackEmbedder, CallbackModel, CallbackReranker, DEFAULT_DEADLINE,
    DEFAULT_EMBED_BATCH,
};
use crate::config::{ConfigError, ModelsConfig, PipelineConfig};
use crate::embed::Embedder;
use crate::model::Models;
use crate::model::http;
use crate::rerank::Reranker;

use super::{Ontology, Pipeline};

/// The roles a binding replaces with its own functions, and the limits of
/// each call to one. The default replaces none.
#[derive(Clone)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it to pass to a call"
)]
pub struct Callbacks {
    /// Serves both chat roles in place of `models.main` and `models.small`.
    pub model: Option<Arc<dyn Callback>>,
    /// Replaces `models.embedder`.
    pub embedder: Option<Arc<dyn Callback>>,
    /// Replaces `models.reranker`.
    pub reranker: Option<Arc<dyn Callback>>,
    /// How long one call may take before it is cut off.
    pub deadline: Duration,
    /// The most texts one call to the embedder holds.
    pub embed_batch: NonZeroUsize,
}

impl Default for Callbacks {
    fn default() -> Callbacks {
        Callbacks {
            model: None,
            embedder: None,
            reranker: None,
            deadline: DEFAULT_DEADLINE,
            embed_batch: DEFAULT_EMBED_BATCH,
        }
    }
}

impl Callbacks {
    /// Whether any role is a function.
    pub fn any(&self) -> bool {
        self.model.is_some() || self.embedder.is_some() || self.reranker.is_some()
    }
}

/// The model clients, the embedder and the reranker of one Pipeline.
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it to pass to a call"
)]
pub struct Roles {
    /// The chat models of the main and small roles.
    pub models: Models,
    /// `None` when no embedder is configured.
    pub embedder: Option<Arc<dyn Embedder>>,
    /// `None` when no reranker is configured.
    pub reranker: Option<Arc<dyn Reranker>>,
}

impl Roles {
    /// The roles `config` describes, with each role `callbacks` holds in
    /// place of the configured one. `key` returns the value of a model's key
    /// variable. It opens no connection, and fails when a role that no
    /// callback replaces is not configured or names a variable with no key.
    pub fn from_config(
        config: &ModelsConfig,
        callbacks: Callbacks,
        key: impl Fn(&str) -> Option<String> + Copy,
    ) -> Result<Roles, ConfigError> {
        let models = match callbacks.model {
            Some(model) => {
                let client = Arc::new(CallbackModel::new(model, callbacks.deadline));
                Models::new(client.clone(), client).with_call_roles(config.calls.clone())
            }
            None => Models::from_config(config, key)?,
        };
        let embedder: Option<Arc<dyn Embedder>> = match (callbacks.embedder, &config.embedder) {
            (Some(callback), _) => Some(Arc::new(CallbackEmbedder::new(
                callback,
                callbacks.deadline,
                callbacks.embed_batch,
            ))),
            (None, Some(embedder)) => Some(crate::embed::embedder_with_http(
                embedder,
                key,
                http::client(config.request_timeout())?,
            )?),
            (None, None) => None,
        };
        let reranker: Option<Arc<dyn Reranker>> = match (callbacks.reranker, &config.reranker) {
            (Some(callback), _) => Some(Arc::new(CallbackReranker::new(
                callback,
                callbacks.deadline,
            ))),
            (None, Some(reranker)) => Some(crate::rerank::reranker_with_http(
                reranker,
                key,
                http::client(config.request_timeout())?,
            )?),
            (None, None) => None,
        };
        Ok(Roles {
            models,
            embedder,
            reranker,
        })
    }

    /// A Pipeline with these roles, the default Ontology and `config`'s
    /// settings.
    pub fn pipeline(self, config: &PipelineConfig) -> Pipeline {
        let mut pipeline = Pipeline::new(self.models, Ontology::default()).with_config(config);
        if let Some(embedder) = self.embedder {
            pipeline = pipeline.with_embedder(embedder);
        }
        if let Some(reranker) = self.reranker {
            pipeline = pipeline.with_reranker(reranker);
        }
        pipeline
    }
}
