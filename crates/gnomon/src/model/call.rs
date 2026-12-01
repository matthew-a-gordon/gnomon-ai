//! The calls the Pipeline makes, and how each reaches a model and is retried
//! and repaired.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::Duration;

use reqwest::header::HeaderValue;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::anthropic::Anthropic;
use super::http::{self, HttpModelClient};
use super::openai::OpenAi;
use super::{
    Author, Message, ModelClient, ModelError, ModelFuture, ModelRequest, ModelRole, schema,
};
use crate::config::{ChatAdapter, ChatModelConfig, ConfigError, ModelsConfig};

/// A call the Pipeline makes to a chat model. The configuration names each
/// in snake case, such as `mention_extraction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Call {
    MentionExtraction,
    ResolutionJudgement,
    NodePropertyExtraction,
    /// Edges, with their Valid time.
    EdgeExtraction,
    ContradictionLabelling,
    Sentence,
    NodeSummary,
    CommunitySummary,
}

impl Call {
    /// The role the call uses unless the configuration names another.
    pub fn default_role(self) -> ModelRole {
        match self {
            Call::MentionExtraction
            | Call::ResolutionJudgement
            | Call::EdgeExtraction
            | Call::ContradictionLabelling
            | Call::CommunitySummary => ModelRole::Main,
            Call::NodePropertyExtraction | Call::Sentence | Call::NodeSummary => ModelRole::Small,
        }
    }
}

/// What a [`Call`] sends to whichever role it uses.
#[derive(Debug, Clone, PartialEq)]
pub struct ChatRequest {
    instructions: String,
    input: String,
    schema: Value,
}

impl ChatRequest {
    /// `instructions` is the system prompt, and `input` the data it applies
    /// to, such as quoted Episode text. `schema` is as
    /// [`ModelRequest::schema`].
    pub fn new(instructions: impl Into<String>, input: impl Into<String>, schema: Value) -> Self {
        ChatRequest {
            instructions: instructions.into(),
            input: input.into(),
            schema,
        }
    }
}

/// How often one call is sent again after a
/// [transient](ModelError::is_transient) failure, and how long it waits
/// first. A call and its repair share one budget. The repair itself is not a
/// retry and uses none of it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AttemptBudget {
    /// The most times the call is sent again.
    pub retries: u32,
    /// The wait before the first retry. Each later wait is twice the one
    /// before it.
    pub first_wait: Duration,
    /// No wait is longer than this.
    pub longest_wait: Duration,
}

impl Default for AttemptBudget {
    /// Three retries, after 1, 2 and 4 seconds, and no wait over 30 seconds.
    fn default() -> Self {
        AttemptBudget {
            retries: 3,
            first_wait: Duration::from_secs(1),
            longest_wait: Duration::from_secs(30),
        }
    }
}

/// The chat models of a deployment, one for each [`ModelRole`].
#[derive(Clone)]
pub struct Models {
    main: Arc<dyn ModelClient>,
    small: Arc<dyn ModelClient>,
    roles: BTreeMap<Call, ModelRole>,
    budget: AttemptBudget,
}

impl Models {
    /// Uses `main` and `small` for the two roles. One client may be both.
    pub fn new(main: Arc<dyn ModelClient>, small: Arc<dyn ModelClient>) -> Models {
        Models {
            main,
            small,
            roles: BTreeMap::new(),
            budget: AttemptBudget::default(),
        }
    }

    /// The models `config` describes. `key` returns the value of the
    /// environment variable it is given, such as
    /// `|name| std::env::var(name).ok()`.
    ///
    /// It opens no connection. It fails when a role is not configured, or
    /// names a variable that holds no key.
    pub fn from_config(
        config: &ModelsConfig,
        key: impl Fn(&str) -> Option<String>,
    ) -> Result<Models, ConfigError> {
        Models::with_http(config, key, http::client()?)
    }

    /// [`from_config`](Self::from_config), with the HTTP client to use.
    pub(super) fn with_http(
        config: &ModelsConfig,
        key: impl Fn(&str) -> Option<String>,
        http: reqwest::Client,
    ) -> Result<Models, ConfigError> {
        let client = |role: ModelRole, config: &Option<ChatModelConfig>| {
            let Some(config) = config else {
                return Err(ConfigError::new(format_args!("models.{role} is missing")));
            };
            let key = config
                .api_key_env
                .as_ref()
                .map(|variable| {
                    let key = key(variable.as_str()).unwrap_or_default();
                    key_header(role, config.adapter, key.trim())
                })
                .transpose()?;
            let http = http.clone();
            Ok(match config.adapter {
                ChatAdapter::Openai => Arc::new(HttpModelClient {
                    api: OpenAi::new(config, key),
                    http,
                }) as Arc<dyn ModelClient>,
                ChatAdapter::Anthropic => Arc::new(HttpModelClient {
                    api: Anthropic::new(config, key),
                    http,
                }),
            })
        };
        let main = client(ModelRole::Main, &config.main)?;
        let small = client(ModelRole::Small, &config.small)?;
        Ok(Models::new(main, small).with_call_roles(config.calls.clone()))
    }

    /// Sends each call in `roles` to the role beside it, in place of its
    /// [`default_role`](Call::default_role).
    pub fn with_call_roles(mut self, roles: BTreeMap<Call, ModelRole>) -> Models {
        self.roles = roles;
        self
    }

    /// Sets the budget each call starts with.
    pub fn with_budget(mut self, budget: AttemptBudget) -> Models {
        self.budget = budget;
        self
    }

    fn client(&self, role: ModelRole) -> &dyn ModelClient {
        match role {
            ModelRole::Main => self.main.as_ref(),
            ModelRole::Small => self.small.as_ref(),
        }
    }

    /// Makes `call` and returns its reply as a `T`, whose shape
    /// `request`'s schema describes.
    ///
    /// The reply is checked against the schema, with the bounds an adapter
    /// did not send. When it breaks the schema, the model is asked once to
    /// repair it, with the reply and the violation added to the messages. A
    /// second such reply fails with [`ModelError::InvalidReply`]. `format` is
    /// not checked here. The Store checks it on every write (ADR-0002).
    ///
    /// A transient failure is retried within the [`AttemptBudget`]. Any
    /// other is returned at once.
    pub async fn call<T: DeserializeOwned>(
        &self,
        call: Call,
        request: ChatRequest,
    ) -> Result<T, ModelError> {
        let role = self
            .roles
            .get(&call)
            .copied()
            .unwrap_or_else(|| call.default_role());
        let client = self.client(role);
        let mut request = ModelRequest {
            role,
            instructions: request.instructions,
            messages: vec![Message {
                author: Author::User,
                text: request.input,
            }],
            schema: request.schema,
        };
        let mut retries = Retries::new(self.budget);

        let reply = retries.complete(client, &request).await?;
        let violation = match read(&reply, &request.schema) {
            Ok(value) => return Ok(value),
            Err(violation) => violation,
        };

        // A vendor refuses a message with no text.
        if !reply.trim().is_empty() {
            request.messages.push(Message {
                author: Author::Assistant,
                text: reply,
            });
        }
        request.messages.push(Message {
            author: Author::User,
            text: format!(
                "Your reply does not fit the schema: {violation}. Reply again with the whole \
                 reply, corrected."
            ),
        });
        let reply = retries.complete(client, &request).await?;
        read(&reply, &request.schema).map_err(|violation| ModelError::InvalidReply { violation })
    }
}

/// Sends a request once, to the client of its role. So a
/// [`RecordedClient`](super::RecordedClient) can record both roles of a
/// deployment through one client.
impl ModelClient for Models {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        self.client(request.role).complete(request)
    }
}

/// The header value that carries `key` to `adapter`'s API. It is marked
/// sensitive, so its `Debug` does not show it. An error names the setting and
/// not the variable, whose name could be a key put there by mistake.
fn key_header(
    role: ModelRole,
    adapter: ChatAdapter,
    key: &str,
) -> Result<HeaderValue, ConfigError> {
    let refused = |problem| {
        ConfigError::new(format_args!(
            "the variable that models.{role}.api_key_env names {problem}"
        ))
    };
    if key.is_empty() {
        return Err(refused("is not set"));
    }
    let value = match adapter {
        ChatAdapter::Openai => HeaderValue::from_str(&format!("Bearer {key}")),
        ChatAdapter::Anthropic => HeaderValue::from_str(key),
    };
    let mut value =
        value.map_err(|_| refused("holds a key with a character that a header cannot"))?;
    value.set_sensitive(true);
    Ok(value)
}

/// What is left of an [`AttemptBudget`].
struct Retries {
    left: u32,
    wait: Duration,
    longest_wait: Duration,
}

impl Retries {
    fn new(budget: AttemptBudget) -> Retries {
        Retries {
            left: budget.retries,
            wait: budget.first_wait,
            longest_wait: budget.longest_wait,
        }
    }

    /// Sends `request` until it succeeds, fails for good or no retry is left,
    /// and returns the reply's text.
    async fn complete(
        &mut self,
        client: &dyn ModelClient,
        request: &ModelRequest,
    ) -> Result<String, ModelError> {
        loop {
            match client.complete(request).await {
                Ok(reply) => return Ok(reply.text),
                Err(error) if error.is_transient() && self.left > 0 => {
                    tokio::time::sleep(self.wait.min(self.longest_wait)).await;
                    self.left -= 1;
                    self.wait = self.wait.saturating_mul(2);
                }
                Err(error) => return Err(error),
            }
        }
    }
}

/// The reply as a `T`, or how it breaks the schema. The violation repeats
/// nothing from the reply, as serde's own message would.
fn read<T: DeserializeOwned>(reply: &str, schema: &Value) -> Result<T, String> {
    let value: Value = serde_json::from_str(reply)
        .map_err(|_| "the reply must be JSON and nothing else".to_owned())?;
    if let Some(violation) = schema::violation(schema, &value) {
        return Err(violation);
    }
    serde_json::from_value(value)
        .map_err(|_| "the reply does not fit the type the call returns".to_owned())
}
