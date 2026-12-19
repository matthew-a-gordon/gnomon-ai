//! The gnomon Pipeline: the part of the core that turns Episodes into
//! Versions with model calls (ADR-0001, ADR-0011, #23).
//!
//! [`Pipeline::add_episode`] stores an Episode and runs its stages. Each
//! stage is claimed with a lease on its stage record, runs its model calls
//! with no transaction and no connection held, then commits its output with
//! its stage record in one Store transaction. A retry with the same Episode
//! ID resumes at the first unfinished stage and repeats no committed work.
//!
//! The Pipeline writes only through a [`Caller`], as any other caller would,
//! so row-level security applies to it.
//!
//! Valid time: the model states each Edge bound as a string and a precision,
//! and [`valid_time`] checks and converts it (ADR-0008, #29).
//!
//! Contradiction between Edges: the rules are in the module doc of
//! `contradict.rs` (#33).
//!
//! Stages so far: `graph`, which extracts mentions, resolves each to an
//! existing Node or a new one, extracts Edges and writes them. Then
//! `sentences`, which writes the Sentence of each Edge Version that has
//! none, from the Version as the Store holds it (ADR-0013). Then
//! `embeddings`, which stores a vector for each text of the Scope that has
//! none, when the Pipeline has an embedder (ADR-0010, #36).

//! The queue: [`Pipeline::run_queue`] claims due stage records and runs them, and
//! [`Pipeline::work`] loops around it (#43, `queue.rs`).

mod communities;
mod context;
mod contradict;
mod embeddings;
mod format;
mod graph;
mod maintain;
mod properties;
mod queue;
mod repeats;
mod rerun;
mod resolve;
mod roles;
mod sentences;
mod summaries;
mod usage;
pub mod valid_time;

pub use communities::{
    CommunityDetector, CommunityGraph, CommunityOutcome, CommunityRefresh, CommunityReport,
    DEFAULT_COMMUNITY_SIZE_CAP, GraphEdge, LeidenDetector,
};
pub use context::{
    BoundPrecision, BoundRow, BytesCounter, CitationRow, CommunityRow, Context, ContextRequest,
    ContextRow, EdgeRow, NodeRow, SummaryRow, TokenCounter,
};
pub use format::{
    Format, Formatter, JsonFormatter, MarkdownFormatter, ToonFormatter, UnknownFormat,
};
pub(crate) use graph::model_stage_error;
pub use maintain::{MaintainFailure, MaintainReport, MaintainStep};
pub use queue::{QueueReport, QueueSettings, QueueStop, Stop, WorkerReport, WorkerSettings};
pub use resolve::ResolutionSettings;
pub use roles::{Callbacks, Roles};
pub use summaries::{SummaryOutcome, SummaryRefresh};

use std::sync::Arc;
use std::time::Duration;

use jiff::Timestamp;

use crate::config::PipelineConfig;
use crate::embed::Embedder;
use crate::model::{AttemptBudget, Models, deadline, for_tenant};
use crate::rerank::Reranker;
use crate::{
    Caller, EdgeId, Episode, EpisodeId, Error, NewEpisode, NodeId, Scope, StageError, StageOutcome,
    StageRecord, StageStatus, StageWrite, TenantId, VersionId, WriteStatus,
};

/// The name of the stage that extracts and writes the graph.
pub const GRAPH_STAGE: &str = "graph";

/// The name of the stage that writes Sentences.
pub const SENTENCE_STAGE: &str = "sentences";

/// The name of the stage that stores embeddings. The Pipeline has it only
/// when it has an embedder.
pub const EMBEDDING_STAGE: &str = "embeddings";

/// A stage of the Pipeline, in the order an Episode passes through them.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Stage {
    Graph,
    Sentences,
    Embeddings,
}

impl Stage {
    /// The name the stage's record carries.
    pub(super) fn name(self) -> &'static str {
        match self {
            Stage::Graph => GRAPH_STAGE,
            Stage::Sentences => SENTENCE_STAGE,
            Stage::Embeddings => EMBEDDING_STAGE,
        }
    }
}

/// What the Pipeline tells a model about one Kind.
///
/// The Store keeps no description of a Kind, so the Pipeline takes it here
/// (see [`Ontology`]).
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it to pass to a call"
)]
pub struct KindBrief {
    /// The Kind's name.
    pub name: String,
    /// What to tell the model about the Kind, if anything.
    pub description: Option<String>,
}

impl KindBrief {
    /// A Kind with a description.
    pub fn new(name: impl Into<String>, description: impl Into<String>) -> KindBrief {
        KindBrief {
            name: name.into(),
            description: Some(description.into()),
        }
    }

    /// A Kind with no description.
    pub fn named(name: impl Into<String>) -> KindBrief {
        KindBrief {
            name: name.into(),
            description: None,
        }
    }
}

/// The Kinds the Pipeline extracts, and what to tell a model about each.
///
/// Each name must be a Kind the Tenant registered. The Pipeline reads the
/// Kind from the Store for the Node Kinds an Edge Kind may join. An empty
/// list stands for the root Kind, [`ROOT_NODE_KIND`](crate::ROOT_NODE_KIND)
/// or [`ROOT_EDGE_KIND`](crate::ROOT_EDGE_KIND).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it to pass to a call"
)]
pub struct Ontology {
    /// The Node Kinds to extract.
    pub node_kinds: Vec<KindBrief>,
    /// The Edge Kinds to extract.
    pub edge_kinds: Vec<KindBrief>,
}

/// How long a stage may take, and how the Pipeline waits and retries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a setting a consumer builds"
)]
pub struct Timing {
    /// The longest a stage may run. A stage that runs longer fails.
    pub stage_deadline: Duration,
    /// How much longer than the deadline a stage's lease lasts.
    pub lease_margin: Duration,
    /// How often a call that waits for another call's stage looks again.
    pub poll_interval: Duration,
    /// The attempts a stage gets before its record stays failed.
    pub max_attempts: i32,
    /// How often a stage's Store transaction runs again after a conflict.
    pub conflict_reruns: u32,
    /// The wait before the first rerun. Each later wait is twice the one
    /// before.
    pub conflict_backoff: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            stage_deadline: Duration::from_secs(300),
            lease_margin: Duration::from_secs(60),
            poll_interval: Duration::from_millis(500),
            max_attempts: 5,
            conflict_reruns: 3,
            conflict_backoff: Duration::from_millis(100),
        }
    }
}

impl Timing {
    fn lease(&self) -> Duration {
        self.stage_deadline + self.lease_margin
    }
}

/// How long graph writes waited for a Scope's lock since the Pipeline was
/// built (#32). A wait that timed out counts too.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct ScopeLockWaits {
    /// The waits for a Scope's lock, those that timed out among them.
    pub waits: u64,
    /// The time all the waits took.
    pub total: Duration,
    /// The longest wait.
    pub longest: Duration,
}

/// How long one graph write held its Scope's lock (#194): from the moment
/// the lock was granted until the transaction committed or rolled back.
///
/// The parts follow the write's order. `nodes` covers the Nodes, their
/// Aliases, the `different_from` Edges of new Nodes, and the Contributions,
/// statements and Citations the Store writes with each; `edges` covers the
/// contradiction labels, restatements and new Edges with theirs. The Store
/// writes Contributions, statements and Citations inside each Node or Edge
/// call, so they are not split further.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub struct ScopeLockHold {
    /// The repeated Resolution lookup for the mentions that resolved to new
    /// Nodes.
    pub lookup: Duration,
    /// Writing the Nodes and what goes with them.
    pub nodes: Duration,
    /// Writing the Edges and what goes with them.
    pub edges: Duration,
    /// The stage record, and the pending record of the next stage.
    pub stage: Duration,
    /// The commit, or the rollback of a write that did not commit.
    pub end: Duration,
    /// The whole hold.
    pub total: Duration,
    /// The Nodes the write created, 0 if it did not commit.
    pub nodes_created: usize,
    /// How the write ended.
    pub outcome: HoldOutcome,
}

impl ScopeLockHold {
    /// The part of the hold after the lookup.
    pub fn write(&self) -> Duration {
        self.nodes + self.edges + self.stage + self.end
    }
}

/// How a graph write that held its Scope's lock ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[non_exhaustive]
pub enum HoldOutcome {
    /// The write committed.
    Committed,
    /// The lookup found new candidates, and the write rolled back to send
    /// mentions to the judgement again.
    Rejudge,
    /// The lookup changed a resolution on the last pass, and the write
    /// rolled back.
    StalePlan,
    /// A Store call failed under the lock.
    Failed,
}

/// How many holds a Pipeline keeps: the most recent, so that a Pipeline
/// that runs for long keeps a bounded list, about 300 KB at most. A load of
/// a few hundred Episodes keeps all of its holds.
pub(crate) const HOLDS_KEPT: usize = 4096;

#[derive(Default)]
pub(crate) struct LockStats {
    waits: std::sync::atomic::AtomicU64,
    total_micros: std::sync::atomic::AtomicU64,
    longest_micros: std::sync::atomic::AtomicU64,
    holds: std::sync::Mutex<std::collections::VecDeque<ScopeLockHold>>,
}

impl LockStats {
    pub(crate) fn record_hold(&self, hold: ScopeLockHold) {
        let mut holds = self.holds.lock().unwrap_or_else(|e| e.into_inner());
        if holds.len() == HOLDS_KEPT {
            holds.pop_front();
        }
        holds.push_back(hold);
    }

    pub(crate) fn record(&self, wait: Duration) {
        use std::sync::atomic::Ordering::Relaxed;
        let micros = u64::try_from(wait.as_micros()).unwrap_or(u64::MAX);
        self.waits.fetch_add(1, Relaxed);
        self.total_micros.fetch_add(micros, Relaxed);
        self.longest_micros.fetch_max(micros, Relaxed);
    }
}

/// The Pipeline of one deployment.
pub struct Pipeline {
    lock_stats: LockStats,
    models: Models,
    ontology: Ontology,
    instructions: Option<String>,
    max_background: usize,
    timing: Timing,
    queue: QueueSettings,
    sentence_batch: usize,
    embedder: Option<Arc<dyn Embedder>>,
    reranker: Option<Arc<dyn Reranker>>,
    token_counter: Arc<dyn TokenCounter>,
    formatter: Arc<dyn Formatter>,
    embed_budget: AttemptBudget,
    resolution: ResolutionSettings,
    scope_lock_timeout: Duration,
    allow_source_retractions: bool,
    summary_min_changes: usize,
    community_min_changes: usize,
    community_size_cap: usize,
    community_detector: Option<Arc<dyn CommunityDetector>>,
}

/// One Episode to add.
#[derive(Debug, Clone, PartialEq, Eq)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it to pass to a call"
)]
pub struct AddEpisode {
    /// `None` names no Tenant: the default Tenant in single-tenant mode.
    pub tenant: Option<TenantId>,
    /// The Scope of the Episode.
    pub scope: Scope,
    /// The Episode's ID. `None` generates one, which the result returns.
    pub id: Option<EpisodeId>,
    /// The Episode's text.
    pub content: String,
    /// When the source was produced, not when gnomon records it.
    pub reference_time: Timestamp,
    /// The rank the consumer gives this Episode, if any.
    pub authority: Option<i32>,
    /// `false` stores the Episode and returns its ID without running the
    /// stages.
    pub wait: bool,
    /// Earlier Episodes the model reads as background, to understand "she"
    /// and "the project". They are read-only: nothing the call writes cites
    /// them. At most [`PipelineConfig::max_background_episodes`].
    pub background: Vec<EpisodeId>,
}

impl AddEpisode {
    /// A call that waits for its stages, with no ID, Tenant or Authority.
    pub fn new(scope: Scope, content: impl Into<String>, reference_time: Timestamp) -> Self {
        AddEpisode {
            tenant: None,
            scope,
            id: None,
            content: content.into(),
            reference_time,
            authority: None,
            wait: true,
            background: Vec::new(),
        }
    }
}

/// The Edge Versions one Sentence call covers unless the Pipeline says
/// otherwise.
const DEFAULT_SENTENCE_BATCH: usize = 20;

/// What the graph stage wrote.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct GraphWrite {
    /// Each Node written to, and whether its Versions changed.
    pub nodes: Vec<(NodeId, WriteStatus)>,
    /// Each Edge written to, and whether its Versions changed.
    pub edges: Vec<(EdgeId, WriteStatus)>,
    /// The background Episodes the model read, in the order given.
    pub background_read: Vec<EpisodeId>,
}

/// What the Sentence stage wrote.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct SentenceWrite {
    /// The Edge Versions that gained a Sentence in this call.
    pub versions: Vec<VersionId>,
}

/// What the embeddings stage wrote.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
#[non_exhaustive]
pub struct EmbeddingWrite {
    /// The hash of each text that gained a vector in this call, as the
    /// Store's gap listing gives it: SHA-256 of the text, in hex.
    pub texts: Vec<String>,
}

/// How one stage stands after the call.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub enum StageReport {
    /// This call ran the stage and committed what it lists.
    Written(GraphWrite),
    /// This call ran the Sentence stage and committed what it lists.
    Sentences(SentenceWrite),
    /// This call ran the embeddings stage and committed what it lists.
    Embeddings(EmbeddingWrite),
    /// An earlier call committed the stage, so this call wrote nothing.
    Unchanged,
    /// The stage failed, with the error its record holds.
    Failed(StageError),
    /// The stage has not finished: the call did not wait, or another call
    /// holds it.
    Pending,
}

/// One stage's name and report.
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct StageResult {
    /// The stage's name, such as [`GRAPH_STAGE`].
    pub stage: String,
    /// How the stage stands.
    pub report: StageReport,
}

/// The result of [`Pipeline::add_episode`].
#[derive(Debug, Clone, PartialEq)]
#[non_exhaustive]
pub struct AddEpisodeResult {
    /// The Episode's ID.
    pub episode: EpisodeId,
    /// One entry for each stage, in order.
    pub stages: Vec<StageResult>,
}

impl AddEpisodeResult {
    /// Whether every stage is committed.
    pub fn is_complete(&self) -> bool {
        self.stages.iter().all(|s| {
            matches!(
                s.report,
                StageReport::Written(_)
                    | StageReport::Sentences(_)
                    | StageReport::Embeddings(_)
                    | StageReport::Unchanged
            )
        })
    }
}

/// Why `add_episode` failed as a whole. A stage that fails is reported in
/// the result instead.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum PipelineError {
    /// A Store call failed.
    #[error(transparent)]
    Store(#[from] Error),
    /// The Episode ID exists with other content, Scope, Reference time or
    /// Authority. An Episode is immutable.
    #[error("Episode {0} exists with different content, Scope, Reference time or Authority")]
    EpisodeMismatch(EpisodeId),
    /// A background Episode does not exist, or the caller cannot read it.
    #[error("background Episode {0} is not readable by the caller")]
    BackgroundUnreadable(EpisodeId),
    /// A background Episode is in a Scope other than the new Episode's.
    #[error("background Episode {0} is in another Scope than the new Episode")]
    BackgroundOtherScope(EpisodeId),
    /// More background Episodes were given than the deployment allows.
    #[error("{given} background Episodes given, and at most {limit} are allowed")]
    TooMuchBackground {
        /// The most the deployment allows.
        limit: usize,
        /// How many the call gave.
        given: usize,
    },
}

impl Pipeline {
    /// A Pipeline that makes its chat calls through `models` and extracts the
    /// Kinds of `ontology`, with the default settings and no embedder or
    /// reranker.
    pub fn new(models: Models, ontology: Ontology) -> Pipeline {
        Pipeline {
            lock_stats: LockStats::default(),
            models,
            ontology,
            instructions: None,
            max_background: PipelineConfig::default().max_background_episodes,
            timing: Timing::default(),
            queue: QueueSettings::default(),
            sentence_batch: DEFAULT_SENTENCE_BATCH,
            embedder: None,
            reranker: None,
            token_counter: Arc::new(BytesCounter),
            formatter: Format::default().formatter(),
            embed_budget: AttemptBudget::default(),
            resolution: ResolutionSettings::default(),
            scope_lock_timeout: PipelineConfig::default().scope_lock_timeout(),
            allow_source_retractions: true,
            summary_min_changes: PipelineConfig::default().summary_min_changes,
            community_min_changes: PipelineConfig::default().community_min_changes,
            community_size_cap: PipelineConfig::default().community_size_cap,
            community_detector: None,
        }
    }

    /// Applies the deployment's settings: the `instructions` appended to each
    /// stage's prompt, the refresh thresholds, and the stage deadline, lease
    /// margin and queue grace period, and the Scope lock timeout.
    pub fn with_config(mut self, config: &PipelineConfig) -> Pipeline {
        self.instructions = config.instructions.clone();
        self.max_background = config.max_background_episodes;
        self.allow_source_retractions = config.allow_source_retractions;
        self.summary_min_changes = config.summary_min_changes;
        self.community_min_changes = config.community_min_changes;
        self.community_size_cap = config.community_size_cap;
        self.timing.stage_deadline = config.stage_deadline();
        self.timing.lease_margin = config.lease_margin();
        self.queue.deadline_grace = config.queue_grace();
        self.scope_lock_timeout = config.scope_lock_timeout();
        self
    }

    /// Sets how many changes a Community waits for before a refresh
    /// regenerates its Summary (#38). A new Community is written at once.
    pub fn with_community_min_changes(mut self, changes: usize) -> Pipeline {
        self.community_min_changes = changes;
        self
    }

    /// Sets the most Nodes in a Community the default detector builds (#38).
    pub fn with_community_size_cap(mut self, cap: usize) -> Pipeline {
        self.community_size_cap = cap;
        self
    }

    /// Replaces the default detector, which warm-starts Leiden, with
    /// `detector` (ADR-0022). The size cap applies only to the default.
    pub fn with_community_detector(mut self, detector: Arc<dyn CommunityDetector>) -> Pipeline {
        self.community_detector = Some(detector);
        self
    }

    /// Sets how many changes a Node's Summary waits for before a refresh
    /// regenerates it (#37). A Node with no Summary gets one at once.
    pub fn with_summary_min_changes(mut self, changes: usize) -> Pipeline {
        self.summary_min_changes = changes;
        self
    }

    /// Sets how Resolution proposes candidates and records rejections.
    pub fn with_resolution(mut self, settings: ResolutionSettings) -> Pipeline {
        self.resolution = settings;
        self
    }

    /// Sets how long a graph write waits for its Scope's lock before it
    /// rolls back and runs again (#32). The default is 5 seconds.
    pub fn with_scope_lock_timeout(mut self, wait: Duration) -> Pipeline {
        self.scope_lock_timeout = wait;
        self
    }

    /// How long graph writes have waited for a Scope's lock.
    pub fn scope_lock_waits(&self) -> ScopeLockWaits {
        use std::sync::atomic::Ordering::Relaxed;
        ScopeLockWaits {
            waits: self.lock_stats.waits.load(Relaxed),
            total: Duration::from_micros(self.lock_stats.total_micros.load(Relaxed)),
            longest: Duration::from_micros(self.lock_stats.longest_micros.load(Relaxed)),
        }
    }

    /// How long recent graph writes held a Scope's lock, oldest first: the
    /// last 4,096 writes that took the lock. A wait that timed out held
    /// nothing and is not listed.
    pub fn scope_lock_holds(&self) -> Vec<ScopeLockHold> {
        let holds = self
            .lock_stats
            .holds
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        holds.iter().copied().collect()
    }

    /// Sets the stage deadline, lease margin, poll interval, attempts,
    /// conflict reruns and the wait before the first rerun.
    pub fn with_timing(mut self, timing: Timing) -> Pipeline {
        self.timing = timing;
        self
    }

    /// Sets how [`run_queue`](Pipeline::run_queue) backs off a failed stage
    /// and when it runs `maintain` (#43).
    pub fn with_queue(mut self, queue: QueueSettings) -> Pipeline {
        self.queue = queue;
        self
    }

    /// How many Edge Versions one Sentence call covers.
    pub fn with_sentence_batch(mut self, size: usize) -> Pipeline {
        self.sentence_batch = size.max(1);
        self
    }

    /// Gives the Pipeline an embedder, so `add_episode` ends with the
    /// embeddings stage: a vector for each text of the Scope that has none.
    /// Without one, no stage embeds anything, and Search finds only by text
    /// until `maintain` runs with one.
    pub fn with_embedder(mut self, embedder: Arc<dyn Embedder>) -> Pipeline {
        self.embedder = Some(embedder);
        self
    }

    /// Gives `context` a reranker. Without one it returns Search's fused
    /// order.
    pub fn with_reranker(mut self, reranker: Arc<dyn Reranker>) -> Pipeline {
        self.reranker = Some(reranker);
        self
    }

    /// Replaces the bytes-based estimate `context` sizes rows with.
    pub fn with_token_counter(mut self, counter: Arc<dyn TokenCounter>) -> Pipeline {
        self.token_counter = counter;
        self
    }

    /// Replaces the formatter `context` writes its text with, for a request
    /// that names no built-in [`Format`]. The default is [`Format::default`].
    pub fn with_formatter(mut self, formatter: Arc<dyn Formatter>) -> Pipeline {
        self.formatter = formatter;
        self
    }

    /// Sets how often, and after how long, a call to the embedder that fails
    /// in a way that can pass is sent again. The default is the chat
    /// models' budget.
    pub fn with_embed_budget(mut self, budget: AttemptBudget) -> Pipeline {
        self.embed_budget = budget;
        self
    }

    /// The stages this Pipeline runs, in order. Each stage's commit writes
    /// the pending record of the next.
    fn stages(&self) -> Vec<&'static str> {
        let mut stages = vec![GRAPH_STAGE, SENTENCE_STAGE];
        if self.embedder.is_some() {
            stages.push(EMBEDDING_STAGE);
        }
        stages
    }

    /// Stores the Episode and runs its stages as `caller`.
    ///
    /// A call with an ID that exists resumes at the first unfinished stage.
    /// A second call that runs while another holds a stage waits for it, then
    /// continues from the stage records. A stage that fails is recorded on
    /// its claim, so a retry need not wait for the lease, and is reported in
    /// the result.
    pub async fn add_episode(
        &self,
        caller: &Caller<'_>,
        request: AddEpisode,
    ) -> Result<AddEpisodeResult, PipelineError> {
        let mut request = request;
        request.background = self.check_background(caller, &request).await?;
        let (episode, tenant, share) = store_episode(caller, &request).await?;
        let mut wrote = Vec::new();
        if request.wait {
            let stages = self.run_stages(caller, tenant, episode, &request.background);
            wrote = for_tenant(share, stages).await?;
        }
        let records = caller.stage_records(tenant, episode).await?;
        let stages = self
            .stages()
            .into_iter()
            .map(|stage| StageResult {
                stage: stage.to_owned(),
                report: report(
                    records.iter().find(|r| r.stage == stage),
                    wrote
                        .iter()
                        .position(|w| w.stage() == stage)
                        .map(|i| wrote.remove(i)),
                ),
            })
            .collect();
        Ok(AddEpisodeResult { episode, stages })
    }

    /// The background IDs without repeats, once the call is known to be
    /// within the limit and every Episode is readable by the caller.
    async fn check_background(
        &self,
        caller: &Caller<'_>,
        request: &AddEpisode,
    ) -> Result<Vec<EpisodeId>, PipelineError> {
        let mut ids = Vec::new();
        for id in &request.background {
            if !ids.contains(id) {
                ids.push(*id);
            }
        }
        if ids.len() > self.max_background {
            return Err(PipelineError::TooMuchBackground {
                limit: self.max_background,
                given: ids.len(),
            });
        }
        if ids.is_empty() {
            return Ok(ids);
        }
        let mut tx = caller.transaction(request.tenant).await?;
        for id in &ids {
            match tx.read_episode(*id).await? {
                None => {
                    let _ = tx.rollback().await;
                    return Err(PipelineError::BackgroundUnreadable(*id));
                }
                // The model's output is written into the new Episode's
                // Scope, so text from another Scope may not reach it
                // (ADR-0014).
                Some(b) if b.scope != request.scope => {
                    let _ = tx.rollback().await;
                    return Err(PipelineError::BackgroundOtherScope(*id));
                }
                Some(_) => {}
            }
        }
        tx.rollback().await?;
        Ok(ids)
    }

    /// Runs due stages of the Episode until each is committed, failed, or
    /// held by another call that has finished with it.
    async fn run_stages(
        &self,
        caller: &Caller<'_>,
        tenant: TenantId,
        episode: EpisodeId,
        background: &[EpisodeId],
    ) -> Result<Vec<Written>, PipelineError> {
        let mut wrote = Vec::new();
        self.queue_embeddings(caller, tenant, episode).await?;
        loop {
            let claim = caller
                .claim_stage(tenant, Some(episode), self.timing.lease())
                .await?;
            let Some(claim) = claim else {
                let records = caller.stage_records(tenant, episode).await?;
                if records.iter().any(|r| r.status == StageStatus::Running) {
                    // Another call holds a stage. Wait for it to commit, or
                    // for its lease to end.
                    tokio::time::sleep(self.timing.poll_interval).await;
                    continue;
                }
                return Ok(wrote);
            };
            let metered = usage::Metered::new(&self.models);
            let run = deadline::within(
                self.timing.stage_deadline,
                self.run_stage(caller, tenant, episode, &claim, &metered, background),
            )
            .await;
            let failure = match run {
                Some(Ok(write)) => {
                    wrote.push(write);
                    continue;
                }
                Some(Err(graph::Failure::ClaimLost)) => continue,
                Some(Err(failure)) => failure,
                None => graph::Failure::Deadline,
            };
            match self
                .record_failure(caller, tenant, &claim, failure, &metered, Duration::ZERO)
                .await?
            {
                Recorded::Recorded(_) => return Ok(wrote),
                // Another call took the stage after our lease ended.
                Recorded::ClaimLost => continue,
            }
        }
    }

    /// Records a failed attempt on its claim: retry after `retry_after`, or
    /// failed for good when the failure is permanent or the attempts are
    /// used up. The attempt's usage is recorded with it.
    async fn record_failure(
        &self,
        caller: &Caller<'_>,
        tenant: TenantId,
        claim: &StageRecord,
        failure: graph::Failure,
        metered: &usage::Metered<'_>,
        retry_after: Duration,
    ) -> Result<Recorded, PipelineError> {
        let (error, permanent) = failure.record();
        let outcome = if permanent || claim.attempts >= self.timing.max_attempts {
            StageOutcome::Failed { error }
        } else {
            StageOutcome::Retry {
                error,
                after: retry_after,
            }
        };
        let status = match outcome {
            StageOutcome::Failed { .. } => StageStatus::Failed,
            _ => StageStatus::Retry,
        };
        // A failed attempt's calls cost money too.
        let spent = metered.usage();
        let mut written = caller
            .write_stages(
                tenant,
                &[StageWrite::finish(claim, outcome.clone(), spent.clone())],
            )
            .await;
        let mut spent = spent;
        if matches!(&written, Err(e) if e.is_usage_rejection()) && !spent.is_empty() {
            // The Store refused the usage counts. The record matters
            // more, so write it without them.
            spent.clear();
            written = caller
                .write_stages(tenant, &[StageWrite::finish(claim, outcome, vec![])])
                .await;
        }
        match written {
            Ok(()) => {
                usage::trace(claim.episode, &claim.stage, &spent);
                Ok(Recorded::Recorded(status))
            }
            Err(Error::StageClaimLost(_)) => Ok(Recorded::ClaimLost),
            Err(e) => Err(e.into()),
        }
    }

    /// Writes the pending embeddings record of an Episode whose Sentence
    /// stage committed before this Pipeline had an embedder, so such an
    /// Episode gets its embeddings from this call.
    async fn queue_embeddings(
        &self,
        caller: &Caller<'_>,
        tenant: TenantId,
        episode: EpisodeId,
    ) -> Result<(), Error> {
        if self.embedder.is_none() {
            return Ok(());
        }
        let records = caller.stage_records(tenant, episode).await?;
        let sentences_done = records
            .iter()
            .any(|r| r.stage == SENTENCE_STAGE && r.status == StageStatus::Succeeded);
        if sentences_done && records.iter().all(|r| r.stage != EMBEDDING_STAGE) {
            caller
                .write_stages(tenant, &[StageWrite::pending(episode, EMBEDDING_STAGE)])
                .await?;
        }
        Ok(())
    }

    async fn run_stage(
        &self,
        caller: &Caller<'_>,
        tenant: TenantId,
        episode: EpisodeId,
        claim: &StageRecord,
        models: &usage::Metered<'_>,
        background: &[EpisodeId],
    ) -> Result<Written, graph::Failure> {
        match claim.stage.as_str() {
            GRAPH_STAGE => graph::run(
                graph::Context {
                    models,
                    embedder: self.embedder.as_deref(),
                    ontology: &self.ontology,
                    instructions: self.instructions.as_deref(),
                    timing: &self.timing,
                    resolution: &self.resolution,
                    scope_lock_timeout: self.scope_lock_timeout,
                    lock_stats: &self.lock_stats,
                    allow_source_retractions: self.allow_source_retractions,
                },
                caller,
                tenant,
                episode,
                claim,
                background,
            )
            .await
            .map(Written::Graph),
            SENTENCE_STAGE => sentences::run(
                sentences::Context {
                    models,
                    ontology: &self.ontology,
                    instructions: self.instructions.as_deref(),
                    timing: &self.timing,
                    batch: self.sentence_batch,
                    then: self.embedder.is_some().then_some(Stage::Embeddings),
                },
                caller,
                tenant,
                episode,
                claim,
            )
            .await
            .map(Written::Sentences),
            EMBEDDING_STAGE => {
                // A Pipeline with an embedder queued the stage, and one with
                // none may claim it (`graph::Failure::NoEmbedder`).
                let embedder = self.embedder.as_deref().ok_or(graph::Failure::NoEmbedder)?;
                embeddings::run(
                    embeddings::Context {
                        models,
                        embedder,
                        timing: &self.timing,
                        budget: self.embed_budget,
                    },
                    caller,
                    tenant,
                    episode,
                    claim,
                )
                .await
                .map(Written::Embeddings)
            }
            // Any caller may queue a stage of any name of the right shape
            // (`graph::Failure::UnknownStage`).
            _ => Err(graph::Failure::UnknownStage),
        }
    }
}

/// How a failed attempt was recorded.
enum Recorded {
    /// The record is now retry or failed.
    Recorded(StageStatus),
    /// Another claim took the stage first.
    ClaimLost,
}

/// What a stage this call ran committed.
enum Written {
    Graph(GraphWrite),
    Sentences(SentenceWrite),
    Embeddings(EmbeddingWrite),
}

impl Written {
    fn stage(&self) -> &'static str {
        match self {
            Written::Graph(_) => GRAPH_STAGE,
            Written::Sentences(_) => SENTENCE_STAGE,
            Written::Embeddings(_) => EMBEDDING_STAGE,
        }
    }
}

fn report(record: Option<&StageRecord>, wrote: Option<Written>) -> StageReport {
    let Some(record) = record else {
        return StageReport::Pending;
    };
    match record.status {
        StageStatus::Succeeded => match wrote {
            Some(Written::Graph(write)) => StageReport::Written(write),
            Some(Written::Sentences(write)) => StageReport::Sentences(write),
            Some(Written::Embeddings(write)) => StageReport::Embeddings(write),
            None => StageReport::Unchanged,
        },
        StageStatus::Failed | StageStatus::Retry => match &record.last_error {
            Some(error) => StageReport::Failed(error.clone()),
            None => StageReport::Pending,
        },
        StageStatus::Pending | StageStatus::Running => StageReport::Pending,
    }
}

/// Stores the Episode, or finds it again under its ID, and writes the
/// pending record of the first stage, in one transaction.
async fn store_episode(
    caller: &Caller<'_>,
    request: &AddEpisode,
) -> Result<(EpisodeId, TenantId, Option<TenantId>), PipelineError> {
    let new = NewEpisode {
        tenant: request.tenant,
        scope: request.scope.clone(),
        content: request.content.clone(),
        reference_time: request.reference_time,
        authority: request.authority,
    };
    for _ in 0..3 {
        let mut tx = caller.transaction(request.tenant).await?;
        let tenant = tx.tenant();
        let share = tx.share_tenant().await?;
        let id = match request.id {
            None => tx.record_episode(&new).await?,
            Some(id) => match tx.read_episode(id).await? {
                Some(existing) if same(&existing, &new) => id,
                Some(_) => return Err(PipelineError::EpisodeMismatch(id)),
                None => match tx.record_episode_with_id(id, &new).await {
                    Ok(id) => id,
                    // A concurrent call recorded it first. Read it again.
                    Err(e) if is_unique_violation(&e) => {
                        let _ = tx.rollback().await;
                        continue;
                    }
                    Err(e) => return Err(e.into()),
                },
            },
        };
        tx.write_stages(&[StageWrite::pending(id, Stage::Graph.name())])
            .await?;
        tx.commit().await?;
        return Ok((id, tenant, share));
    }
    // The ID is taken, and the caller cannot read the Episode that holds it:
    // it is in another Scope. Say what is said of an Episode the caller can
    // read with other content, so the caller learns nothing of that Scope.
    Err(PipelineError::EpisodeMismatch(
        request.id.expect("only a chosen ID collides"),
    ))
}

fn is_unique_violation(e: &Error) -> bool {
    e.sqlstate() == Some(tokio_postgres::error::SqlState::UNIQUE_VIOLATION.code())
}

/// Whether a stored Episode is the one `new` describes. The Store keeps a
/// time to the microsecond, truncated toward 2000-01-01 UTC.
fn same(existing: &Episode, new: &NewEpisode) -> bool {
    existing.scope == new.scope
        && existing.content == new.content
        && existing.authority == new.authority
        && existing.reference_time == stored(new.reference_time)
}

fn stored(t: Timestamp) -> Timestamp {
    const POSTGRES_EPOCH_MICROS: i128 = 946_684_800_000_000;
    let since = t.as_nanosecond() - POSTGRES_EPOCH_MICROS * 1_000;
    let micros = since / 1_000 + POSTGRES_EPOCH_MICROS;
    Timestamp::from_microsecond(i64::try_from(micros).expect("a Timestamp is in range"))
        .expect("a Timestamp is in range")
}
