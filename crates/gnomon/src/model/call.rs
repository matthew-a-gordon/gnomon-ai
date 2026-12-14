//! The calls the Pipeline makes, and how each reaches a model and is retried
//! and repaired.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::anthropic::Anthropic;
use super::http::{self, Http, HttpModelClient};
use super::openai::OpenAi;
use super::{
    Author, Message, ModelClient, ModelError, ModelFuture, ModelReply, ModelRequest, ModelRole,
    ReplyUsage, schema,
};
use crate::StageUsage;
use crate::config::{ChatAdapter, ChatModelConfig, ConfigError, ModelsConfig};

/// A call the Pipeline makes to a chat model. The configuration names each
/// in snake case, such as `mention_extraction`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Deserialize)]
#[serde(rename_all = "snake_case")]
#[non_exhaustive]
pub enum Call {
    /// Finds the mentions in an Episode.
    MentionExtraction,
    /// Judges which candidate Node, if any, each doubtful mention names.
    ResolutionJudgement,
    /// Extracts the property values an Episode states for its Nodes.
    NodePropertyExtraction,
    /// Edges, with their Valid time.
    EdgeExtraction,
    /// Labels how new Edges stand against the current ones.
    ContradictionLabelling,
    /// Writes the Sentences of Edge Versions.
    Sentence,
    /// Writes a Node's Summary.
    NodeSummary,
    /// Writes a Community's Summary.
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
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a setting a consumer builds"
)]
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
    /// The configured model of each role, to name usage whose reply names
    /// none.
    names: BTreeMap<ModelRole, String>,
}

impl Models {
    /// Uses `main` and `small` for the two roles. One client may be both.
    pub fn new(main: Arc<dyn ModelClient>, small: Arc<dyn ModelClient>) -> Models {
        Models {
            main,
            small,
            roles: BTreeMap::new(),
            budget: AttemptBudget::default(),
            names: BTreeMap::new(),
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
        Models::with_http(config, key, http::client(config.request_timeout())?)
    }

    /// [`from_config`](Self::from_config), with the HTTP client to use.
    pub(super) fn with_http(
        config: &ModelsConfig,
        key: impl Fn(&str) -> Option<String>,
        http: Http,
    ) -> Result<Models, ConfigError> {
        let client = |role: ModelRole, config: &Option<ChatModelConfig>| {
            let Some(config) = config else {
                return Err(ConfigError::new(format_args!("models.{role} is missing")));
            };
            // It names the setting and not the variable, whose name could be
            // a key put there by mistake.
            let refused = |problem| {
                ConfigError::new(format_args!(
                    "the variable that models.{role}.api_key_env names {problem}"
                ))
            };
            let key = match &config.api_key_env {
                None => None,
                Some(variable) => match key(variable.as_str()).as_deref().map(str::trim) {
                    None | Some("") => return Err(refused("is not set")),
                    Some(key) => Some(key.to_owned()),
                },
            };
            let http = http.clone();
            let client: Result<Arc<dyn ModelClient>, _> = match config.adapter {
                ChatAdapter::Openai => OpenAi::new(config, key.as_deref())
                    .map(|api| Arc::new(HttpModelClient { api, http }) as _),
                ChatAdapter::Anthropic => Anthropic::new(config, key.as_deref())
                    .map(|api| Arc::new(HttpModelClient { api, http }) as _),
            };
            client.map_err(|_| refused("holds a key with a character that a header cannot"))
        };
        let main = client(ModelRole::Main, &config.main)?;
        let small = client(ModelRole::Small, &config.small)?;
        let mut models = Models::new(main, small).with_call_roles(config.calls.clone());
        for (role, config) in [
            (ModelRole::Main, &config.main),
            (ModelRole::Small, &config.small),
        ] {
            if let Some(config) = config {
                models.names.insert(role, config.model.clone());
            }
        }
        Ok(models)
    }

    /// Sends each call in `roles` to the role beside it, in place of its
    /// [`default_role`](Call::default_role).
    pub fn with_call_roles(mut self, roles: BTreeMap<Call, ModelRole>) -> Models {
        self.roles = roles;
        self
    }

    /// Replaces each role's client with what `wrap` makes of it, such as a
    /// client that waits for a free slot before each call. A client that is
    /// both roles is wrapped once for each.
    pub fn map_clients(
        mut self,
        wrap: impl Fn(Arc<dyn ModelClient>) -> Arc<dyn ModelClient>,
    ) -> Models {
        self.main = wrap(self.main);
        self.small = wrap(self.small);
        self
    }

    /// Sets the budget each call starts with.
    pub fn with_budget(mut self, budget: AttemptBudget) -> Models {
        self.budget = budget;
        self
    }

    fn model_name(&self, role: ModelRole) -> String {
        self.names
            .get(&role)
            .cloned()
            .unwrap_or_else(|| role.to_string())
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
    /// did not send and the two rules of [`ModelRequest::schema`] for objects
    /// left open. When it fails, the model is asked once to repair it, with
    /// the reply and its violations added to the messages. Limits on how many
    /// violations are given, and how long each is, keep the repair short. A
    /// second such reply fails with
    /// [`ModelError::InvalidReply`]. `format` is not checked here. The Store
    /// checks it on every write (ADR-0002).
    ///
    /// A transient failure is retried within the [`AttemptBudget`]. Any
    /// other is returned at once.
    pub async fn call<T: DeserializeOwned>(
        &self,
        call: Call,
        request: ChatRequest,
    ) -> Result<T, ModelError> {
        self.call_metered(&UsageMeter::default(), call, request)
            .await
    }

    /// [`call`](Self::call), adding the usage of each reply it receives,
    /// the repair's too, to `meter`. A call that fails keeps the usage of
    /// the replies it received before.
    pub async fn call_metered<T: DeserializeOwned>(
        &self,
        meter: &UsageMeter,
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
        meter.add(self.model_name(role), &reply);
        let reply = reply.text;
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
        meter.add(self.model_name(role), &reply);
        read(&reply.text, &request.schema)
            .map_err(|violation| ModelError::InvalidReply { violation })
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

    /// Sends `request` until it succeeds, fails for good or no retry is left.
    async fn complete(
        &mut self,
        client: &dyn ModelClient,
        request: &ModelRequest,
    ) -> Result<ModelReply, ModelError> {
        loop {
            match client.complete(request).await {
                Ok(reply) => return Ok(reply),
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
    schema::check(schema, &value)?;
    serde_json::from_value(value)
        .map_err(|_| "the reply does not fit the type the call returns".to_owned())
}

/// The usage of the calls made through one [`Models::call_metered`] meter,
/// by model. It holds names and counts, never text (ADR-0011).
#[derive(Debug, Default)]
pub struct UsageMeter {
    by_model: Mutex<BTreeMap<String, StageUsage>>,
    /// The models whose cost total overflowed.
    dropped: Mutex<BTreeSet<String>>,
}

impl UsageMeter {
    /// Adds one reply. `configured` names the model when the reply names
    /// none the Store would accept.
    fn add(&self, configured: String, reply: &ModelReply) {
        self.add_usage(configured, reply.usage.as_ref());
    }

    /// Adds one call's reported usage, or the call alone when `reported` is
    /// `None`.
    pub(crate) fn add_usage(&self, configured: String, reported: Option<&ReplyUsage>) {
        let model = reported
            .and_then(|u| u.model.clone())
            .filter(|name| is_model_name(name))
            .unwrap_or_else(|| {
                if is_model_name(&configured) {
                    configured
                } else {
                    "unknown".into()
                }
            });
        let mut by_model = self.by_model.lock().unwrap_or_else(|e| e.into_inner());
        let mut dropped = self.dropped.lock().unwrap_or_else(|e| e.into_inner());
        let total = by_model.entry(model.clone()).or_insert_with(|| StageUsage {
            model,
            calls: 0,
            input_tokens: 0,
            output_tokens: 0,
            cost_usd: None,
        });
        total.calls = total.calls.saturating_add(1).min(MAX_CALLS);
        if let Some(u) = reported {
            total.input_tokens = add_tokens(total.input_tokens, u.input_tokens);
            total.output_tokens = add_tokens(total.output_tokens, u.output_tokens);
            // A cost the database could not hold is not a cost. Once a
            // total is dropped, it stays dropped.
            let cost = u.cost_usd.filter(|c| (0.0..MAX_CALL_COST).contains(c));
            if let Some(cost) = cost
                && !dropped.contains(&total.model)
            {
                let sum = total.cost_usd.unwrap_or(0.0) + cost;
                if sum < MAX_TOTAL_COST {
                    total.cost_usd = Some(sum);
                } else {
                    total.cost_usd = None;
                    dropped.insert(total.model.clone());
                }
            }
        }
    }

    /// The usage so far, by model in order of name.
    pub fn usage(&self) -> Vec<StageUsage> {
        let by_model = self.by_model.lock().unwrap_or_else(|e| e.into_inner());
        by_model.values().cloned().collect()
    }
}

/// The most calls, and the most tokens of one kind, a total holds. Far below
/// `i32::MAX` and `i64::MAX`, so the Store's addition of an attempt's total to
/// the stored one cannot overflow.
const MAX_CALLS: i32 = 1_000_000;
const MAX_TOKENS: i64 = 1_000_000_000_000_000;

/// A cost of one call at or above this is dropped. `cost_usd` is
/// `numeric(20, 10)`, which holds less than 1e10.
const MAX_CALL_COST: f64 = 1e10;

/// A total at or above this is dropped, so that adding it to a stored total
/// cannot overflow either.
const MAX_TOTAL_COST: f64 = 1e9;

fn add_tokens(total: i64, reported: u64) -> i64 {
    let reported = i64::try_from(reported)
        .unwrap_or(MAX_TOKENS)
        .min(MAX_TOKENS);
    total.saturating_add(reported).min(MAX_TOKENS)
}

/// Whether the Store accepts `name` (`gnomon.stage_usage`).
fn is_model_name(name: &str) -> bool {
    let mut chars = name.chars();
    name.len() <= 128
        && chars.next().is_some_and(|c| c.is_ascii_alphanumeric())
        && chars.all(|c| c.is_ascii_alphanumeric() || "._:/@-".contains(c))
}
