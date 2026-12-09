//! Many concurrent writers sharing one Scope (#193): workers add Episodes
//! through the Pipeline at once, checkers retract some of them, and a last
//! step reads Context and As-of reads. The model is a scripted client, so the
//! suite needs no network and no key.
//!
//! The race case retracts an Episode while its graph stage is still making
//! its model calls. The load case runs ten workers under ranked merge
//! (ADR-0007) and checks, each in its own named check, what Retract Episode
//! leaves current, the value ranked merge chooses, As-of reads from before
//! the Retractions, and Context.
//!
//! Values picked here, where the ticket leaves them open: ten workers, four
//! of them retracted; each Pipeline reruns a conflicted stage transaction up
//! to 12 times and waits up to 30 s for the Scope's lock; Context reads at
//! most 100 rows within 100,000 tokens. Every value the Pipeline writes for a
//! Node has an unknown Valid time (`ValidTime::UNKNOWN`), so all the values
//! the workers state for the shared account overlap over the whole of time.

mod support;

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::Duration;

use gnomon::model::{AttemptBudget, ModelClient, ModelFuture, ModelReply, ModelRequest, Models};
use gnomon::pipeline::{
    AddEpisode, AddEpisodeResult, ContextRequest, ContextRow, GraphWrite, KindBrief, Ontology,
    Pipeline, StageReport, Timing,
};
use gnomon::{
    AsOf, EdgeId, EpisodeId, EpisodeRetraction, MergeRule, NodeId, Scope, StageError, StageStatus,
    StatementKind, VersionId,
};
use jiff::Timestamp;
use serde_json::{Value, json};
use support::erasure::{SCOPE, World, at};
use tokio::sync::{Notify, oneshot, watch};

/// The account every worker writes about. The seed Episode names it first.
const SHARED: &str = "Jo's account";

/// The instant every current read is at. Each Version the Pipeline writes
/// here has an unknown start and an open end, so it holds then.
fn valid_at() -> Timestamp {
    at(2025, 1, 1)
}

/// One worker's output: an Episode that states a plan for the shared
/// account and names a company of its own, which the account owns.
#[derive(Clone, Copy)]
struct Finding {
    company: &'static str,
    authority: i32,
    reference_time: (i16, i8, i8),
    plan: &'static str,
    /// Whether a checker disproves it and retracts its Episode.
    retract: bool,
}

impl Finding {
    fn reference_time(&self) -> Timestamp {
        let (y, m, d) = self.reference_time;
        at(y, m, d)
    }

    /// Where ranked merge puts this Episode's value: by Authority, then
    /// Reference time (ADR-0007).
    fn rank(&self) -> (i32, Timestamp) {
        (self.authority, self.reference_time())
    }

    fn names_a_company(&self) -> bool {
        !self.company.is_empty()
    }
}

/// The seed Episode: it creates the shared account, so every Version of the
/// account cites it for the account's name.
const SEED: Finding = Finding {
    company: "",
    authority: 0,
    reference_time: (2024, 1, 1),
    plan: "trial",
    retract: false,
};

/// The workers. No two share both Authority and Reference time, so Recorded
/// time, which the concurrent run decides, never chooses a value. The
/// highest Authority's Episode is among those retracted. Each company name is
/// one word that no other name holds, so Resolution offers no candidate for
/// it and asks for no judgement.
const FINDINGS: [Finding; 10] = [
    Finding {
        company: "Alder",
        authority: 5,
        reference_time: (2024, 2, 1),
        plan: "gold",
        retract: true,
    },
    Finding {
        company: "Birch",
        authority: 5,
        reference_time: (2024, 1, 15),
        plan: "silver",
        retract: false,
    },
    Finding {
        company: "Cedar",
        authority: 3,
        reference_time: (2024, 6, 1),
        plan: "bronze",
        retract: true,
    },
    Finding {
        company: "Damson",
        authority: 3,
        reference_time: (2024, 3, 1),
        plan: "copper",
        retract: false,
    },
    Finding {
        company: "Elm",
        authority: 0,
        reference_time: (2024, 9, 1),
        plan: "basic",
        retract: true,
    },
    Finding {
        company: "Fir",
        authority: 1,
        reference_time: (2024, 5, 1),
        plan: "pro",
        retract: false,
    },
    Finding {
        company: "Gorse",
        authority: 0,
        reference_time: (2024, 8, 1),
        plan: "team",
        retract: false,
    },
    Finding {
        company: "Hazel",
        authority: 4,
        reference_time: (2024, 11, 1),
        plan: "enterprise",
        retract: false,
    },
    Finding {
        company: "Ivy",
        authority: 2,
        reference_time: (2024, 10, 1),
        plan: "starter",
        retract: true,
    },
    Finding {
        company: "Juniper",
        authority: 1,
        reference_time: (2024, 4, 1),
        plan: "plus",
        retract: false,
    },
];

/// The Finding whose plan ranked merge chooses for the shared account from
/// these Contributions, by Authority, then Reference time (ADR-0007). The
/// Recorded time never decides here, as [`FINDINGS`] says.
fn ranked_choice(contributions: &[Finding]) -> &Finding {
    contributions
        .iter()
        .max_by_key(|f| f.rank())
        .expect("at least the seed")
}

/// Every Episode that states a plan for the shared account: the seed and the
/// workers.
fn every_contribution() -> Vec<Finding> {
    let mut all = vec![SEED];
    all.extend(FINDINGS);
    all
}

/// Answers each call of one Episode's graph and Sentence stages from its
/// Finding. With a gate, the Edge call, which is the graph stage's last model
/// call before its write, waits there until the gate opens.
struct Script {
    finding: Finding,
    gate: Option<Gate>,
}

struct Gate {
    /// Told each time the Edge call reaches the gate.
    arrived: Option<Arc<Notify>>,
    /// The gate is open once this holds `true`. It stays open, so a stage
    /// that runs again after a conflict passes it at once.
    open: watch::Receiver<bool>,
}

impl Script {
    fn models(finding: Finding, gate: Option<Gate>) -> Models {
        let script = Arc::new(Script { finding, gate });
        Models::new(script.clone(), script).with_budget(AttemptBudget {
            retries: 0,
            first_wait: Duration::ZERO,
            longest_wait: Duration::ZERO,
        })
    }
}

impl ModelClient for Script {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        Box::pin(async move {
            let props = &request.schema["properties"];
            let f = self.finding;
            let text = if props.get("mentions").is_some() {
                let mut mentions = vec![json!({ "name": SHARED, "kind": "account" })];
                if f.names_a_company() {
                    mentions.push(json!({ "name": f.company, "kind": "company" }));
                }
                json!({ "mentions": mentions })
            } else if props.get("nodes").is_some() {
                // Only `account` declares a property, and it is mention 0.
                json!({ "nodes": [{ "index": 0, "values": { "plan": f.plan } }] })
            } else if props.get("edges").is_some() {
                if let Some(gate) = &self.gate {
                    if let Some(arrived) = &gate.arrived {
                        arrived.notify_one();
                    }
                    let mut open = gate.open.clone();
                    open.wait_for(|o| *o)
                        .await
                        .expect("the test holds the sender");
                }
                if f.names_a_company() {
                    json!({ "edges": [{
                        "source": 0, "target": 1, "kind": "owns",
                        "valid_from": { "value": "", "precision": "unknown" },
                        "valid_to": { "value": "", "precision": "unknown" }
                    }] })
                } else {
                    json!({ "edges": [] })
                }
            } else if props.get("sentences").is_some() {
                json!({ "sentences": [
                    { "index": 0, "sentence": format!("{SHARED} owns {}", f.company) }
                ] })
            } else {
                panic!("an unscripted call: {}", request.schema);
            };
            Ok(ModelReply::new(text.to_string()))
        })
    }
}

fn ontology() -> Ontology {
    Ontology {
        node_kinds: vec![
            KindBrief::new("account", "A customer's account"),
            KindBrief::new("company", "A registered company"),
        ],
        edge_kinds: vec![KindBrief::new("owns", "An account owns a company")],
    }
}

fn pipeline(finding: Finding, gate: Option<Gate>) -> Pipeline {
    Pipeline::new(Script::models(finding, gate), ontology())
        .with_timing(Timing {
            stage_deadline: Duration::from_secs(60),
            lease_margin: Duration::from_secs(30),
            poll_interval: Duration::from_millis(20),
            max_attempts: 5,
            conflict_reruns: 12,
            conflict_backoff: Duration::from_millis(10),
        })
        .with_scope_lock_timeout(Duration::from_secs(30))
}

fn request(w: &World, finding: Finding) -> AddEpisode {
    let text = if finding.names_a_company() {
        format!(
            "{SHARED} is on the {} plan and owns {}.",
            finding.plan, finding.company
        )
    } else {
        format!("{SHARED} is on the {} plan.", finding.plan)
    };
    let mut r = AddEpisode::new(Scope::new(SCOPE), text, finding.reference_time());
    r.tenant = Some(w.tenant);
    r.authority = Some(finding.authority);
    r
}

fn written(result: &AddEpisodeResult) -> &GraphWrite {
    assert!(result.is_complete(), "{:?}", result.stages);
    match &result.stages[0].report {
        StageReport::Written(write) => write,
        other => panic!("the graph stage wrote nothing: {other:?}"),
    }
}

/// The Episodes that cite the Version.
async fn citing(w: &World, version: VersionId) -> HashSet<EpisodeId> {
    w.caller()
        .list_citations(w.tenant, version)
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.episode)
        .collect()
}

async fn current_node(w: &World, node: NodeId) -> Option<gnomon::NodeVersion> {
    w.caller()
        .read_node(w.tenant, node, AsOf::current(valid_at()))
        .await
        .unwrap()
}

async fn current_edge(w: &World, edge: EdgeId) -> Option<gnomon::EdgeVersion> {
    w.caller()
        .read_edge(w.tenant, edge, AsOf::current(valid_at()))
        .await
        .unwrap()
}

/// The database's clock now, which Recorded time is read from.
async fn database_now(w: &World) -> Timestamp {
    w.db.admin()
        .await
        .query_one("select clock_timestamp()", &[])
        .await
        .unwrap()
        .get(0)
}

/// The Store's guarantee that this case decides: after Retract Episode, the
/// retracted Episode has no current Version that only it cites
/// (`gnomon.episode_retraction_check_complete`). Here the Retraction commits
/// while the Episode's graph stage is blocked in its last model call, before
/// it has written anything. The stage's write cites the Episode, so the check
/// at its commit reads the Retraction and refuses it (#196, ADR-0028). The
/// stage fails for good, with no retry, and leaves no Version that only the
/// retracted Episode cites.
#[tokio::test]
async fn a_retraction_that_lands_while_the_episodes_graph_stage_runs_leaves_no_version_only_it_cites()
 {
    let w = World::new().await;
    let finding = FINDINGS[0];
    let arrived = Arc::new(Notify::new());
    let (release, open) = watch::channel(false);
    let gated = pipeline(
        finding,
        Some(Gate {
            arrived: Some(arrived.clone()),
            open,
        }),
    );
    let episode = EpisodeId(uuid::Uuid::new_v4());
    let mut r = request(&w, finding);
    r.id = Some(episode);
    let (writer, checker) = (w.caller(), w.caller());

    let (added, retraction) = tokio::join!(gated.add_episode(&writer, r), async {
        arrived.notified().await;
        let retraction = checker.retract_episode(w.tenant, episode).await;
        release.send_replace(true);
        retraction
    });

    let retraction = retraction.unwrap();
    assert!(
        retraction.retracted.is_empty(),
        "the stage had written nothing yet"
    );
    let added = added.unwrap();
    assert_eq!(added.episode, episode);
    assert_eq!(
        added.stages[0].report,
        StageReport::Failed(StageError {
            code: "store.invalid_write".into(),
            status: None,
        }),
        "the graph stage's write is refused, and the stage is not run again"
    );
    assert!(!added.is_complete());
    assert_eq!(
        w.caller()
            .stage_records(w.tenant, episode)
            .await
            .unwrap()
            .iter()
            .find(|r| r.stage == added.stages[0].stage)
            .map(|r| r.status),
        Some(StageStatus::Failed)
    );

    // The promise itself, over every current Version of every Tenant the
    // test database holds: none has the retracted Episode as its only
    // Citation.
    let only_it_cites: i64 =
        w.db.admin()
            .await
            .query_one(
                "select count(*) from gnomon.version x
             where x.recorded_to = 'infinity'
               and exists (select from gnomon.citation c
                           where c.version_id = x.id and c.episode_id = $1)
               and not exists (select from gnomon.citation c
                               where c.version_id = x.id and c.episode_id <> $1)",
                &[&episode.0],
            )
            .await
            .unwrap()
            .get(0);
    assert_eq!(
        only_it_cites, 0,
        "the retracted Episode is the only Citation of a current Version"
    );
}

/// What one worker's `add_episode` wrote.
struct Added {
    finding: Finding,
    episode: EpisodeId,
    account: NodeId,
    company: NodeId,
    owns: EdgeId,
}

/// What one checker's Retract Episode did, with an instant just before it.
struct Retracted {
    episode: EpisodeId,
    before: Timestamp,
    retraction: EpisodeRetraction,
}

/// The worker whose graph stage waits until a checker's Retraction has
/// committed, so that at least one Retraction lands while a worker is still
/// writing. It is a standing worker, so no checker waits for it.
const HELD_BACK: &str = "Juniper";

#[tokio::test(flavor = "multi_thread", worker_threads = 8)]
async fn concurrent_writers_and_checkers_in_one_scope_leave_what_ranked_merge_and_retract_episode_promise()
 {
    let w = Arc::new(World::new().await);
    w.caller()
        .set_merge_rule(w.tenant, "account", MergeRule::Ranked)
        .await
        .unwrap();
    let seed = pipeline(SEED, None)
        .add_episode(&w.caller(), request(&w, SEED))
        .await
        .unwrap();
    let seed_episode = seed.episode;
    let account = written(&seed).nodes[0].0;

    // The workers, all at once. Each that a checker disproves hands its
    // Episode to that checker once its `add_episode` has returned.
    let (retracted_once, after_a_retraction) = watch::channel(false);
    let retracted_once = Arc::new(retracted_once);
    let mut workers = tokio::task::JoinSet::new();
    let mut checkers = tokio::task::JoinSet::new();
    for finding in FINDINGS {
        let (to_checker, from_worker) = oneshot::channel::<EpisodeId>();
        let world = w.clone();
        let gate = (finding.company == HELD_BACK).then(|| Gate {
            arrived: None,
            open: after_a_retraction.clone(),
        });
        workers.spawn(async move {
            let result = pipeline(finding, gate)
                .add_episode(&world.caller(), request(&world, finding))
                .await
                .unwrap();
            let write = written(&result);
            let added = Added {
                finding,
                episode: result.episode,
                account: write.nodes[0].0,
                company: write.nodes[1].0,
                owns: write.edges[0].0,
            };
            if finding.retract {
                to_checker.send(added.episode).unwrap();
            }
            added
        });
        if finding.retract {
            let world = w.clone();
            let retracted_once = retracted_once.clone();
            checkers.spawn(async move {
                let episode = from_worker.await.unwrap();
                let before = database_now(&world).await;
                let retraction = world
                    .caller()
                    .retract_episode(world.tenant, episode)
                    .await
                    .unwrap();
                retracted_once.send_replace(true);
                Retracted {
                    episode,
                    before,
                    retraction,
                }
            });
        }
    }
    let added: Vec<Added> = workers.join_all().await;
    let retracted: Vec<Retracted> = checkers.join_all().await;

    let retracted_episodes: HashSet<EpisodeId> = retracted.iter().map(|r| r.episode).collect();
    let by_episode: HashMap<EpisodeId, &Added> = added.iter().map(|a| (a.episode, a)).collect();
    assert_eq!(retracted_episodes.len(), 4);
    assert!(
        added.iter().all(|a| a.account == account),
        "every worker found the seed's account"
    );
    let held_back = added
        .iter()
        .find(|a| a.finding.company == HELD_BACK)
        .unwrap();
    let first_retraction = retracted
        .iter()
        .map(|r| r.retraction.recorded_at)
        .min()
        .unwrap();
    assert!(
        current_node(&w, held_back.company)
            .await
            .unwrap()
            .recorded_from
            > first_retraction,
        "the control: a Retraction committed while {HELD_BACK}'s graph stage was still running"
    );

    retract_episode_ends_every_version_whose_values_a_retracted_episode_supplied(
        &w,
        &retracted,
        &by_episode,
        &retracted_episodes,
        seed_episode,
        account,
    )
    .await;
    the_shared_accounts_plan_is_the_one_ranked_merge_chooses_from_the_standing_episodes(
        &w,
        account,
        seed_episode,
    )
    .await;
    an_as_of_read_from_before_each_retraction_returns_what_was_current_then(
        &w,
        &retracted,
        &by_episode,
        account,
    )
    .await;
    context_returns_no_row_cited_only_by_retracted_episodes(
        &w,
        &added,
        &retracted_episodes,
        seed_episode,
    )
    .await;
}

/// Check 1: every Version a retracted Episode supplied a value of carries a
/// Retraction of it, and the standing Episodes' Versions stay current (as
/// retract_episode.rs defines, #251).
async fn retract_episode_ends_every_version_whose_values_a_retracted_episode_supplied(
    w: &World,
    retracted: &[Retracted],
    by_episode: &HashMap<EpisodeId, &Added>,
    retracted_episodes: &HashSet<EpisodeId>,
    seed: EpisodeId,
    account: NodeId,
) {
    let name = "check 1, Retract Episode";
    // A retracted worker's company and Edge were cited by its Episode alone:
    // each was retracted, by a Retraction of that Episode, and none is
    // current. The shared account's Version was retracted too when it held
    // the worker's plan, which the concurrent run decides, except for the
    // highest-ranked worker, whose plan wins whenever it is written.
    let winner = ranked_choice(&FINDINGS).company;
    for r in retracted {
        let a = by_episode[&r.episode];
        let then = AsOf::at(valid_at(), r.before);
        let read_then = |id: NodeId| async move {
            w.caller()
                .read_node(w.tenant, id, then)
                .await
                .unwrap()
                .unwrap()
        };
        let shared_then = read_then(account).await;
        let mut expected = vec![
            read_then(a.company).await.id,
            w.caller()
                .read_edge(w.tenant, a.owns, then)
                .await
                .unwrap()
                .unwrap()
                .id,
        ];
        if shared_then.values["plan"] == a.finding.plan {
            expected.push(shared_then.id);
        } else {
            assert_ne!(a.finding.company, winner, "{name}");
        }
        expected.sort_by_key(|v| v.0);
        let mut got = r.retraction.retracted.clone();
        got.sort_by_key(|v| v.0);
        assert_eq!(
            got, expected,
            "{name}: {} retracted its company's Version, its Edge's, and the shared \
             account's when it held its plan",
            a.finding.company
        );
        assert!(
            current_node(w, a.company).await.is_none(),
            "{name}: {} is not current",
            a.finding.company
        );
        assert!(
            current_edge(w, a.owns).await.is_none(),
            "{name}: the Edge to {} is not current",
            a.finding.company
        );
        let node_statements = w
            .caller()
            .list_node_statements(w.tenant, a.company)
            .await
            .unwrap();
        let edge_statements = w
            .caller()
            .list_edge_statements(w.tenant, a.owns)
            .await
            .unwrap();
        for s in node_statements.iter().chain(&edge_statements) {
            assert_eq!(s.kind, StatementKind::Retraction, "{name}");
            assert_eq!(s.episode, r.episode, "{name}");
            assert_eq!(s.recorded_at, r.retraction.recorded_at, "{name}");
        }
        assert_eq!(
            (node_statements.len(), edge_statements.len()),
            (1, 1),
            "{name}: one Retraction each for {}",
            a.finding.company
        );
    }
    // A standing worker's company and Edge stay current, cited by it.
    for a in by_episode.values().filter(|a| !a.finding.retract) {
        let company = current_node(w, a.company).await.unwrap_or_else(|| {
            panic!("{name}: {} stays current", a.finding.company);
        });
        assert_eq!(
            citing(w, company.id).await,
            HashSet::from([a.episode]),
            "{name}"
        );
        let owns = current_edge(w, a.owns).await.unwrap_or_else(|| {
            panic!("{name}: the Edge to {} stays current", a.finding.company);
        });
        assert!(citing(w, owns.id).await.contains(&a.episode), "{name}");
    }
    // The shared account's Version cites the seed, which stands, so it stays
    // current whichever Episodes were retracted.
    let shared = current_node(w, account)
        .await
        .unwrap_or_else(|| panic!("{name}: the shared account stays current"));
    assert!(citing(w, shared.id).await.contains(&seed), "{name}");
    // And no Node or Edge any worker wrote has a current Version whose
    // Citations are all of retracted Episodes.
    let mut versions = vec![shared.id];
    for a in by_episode.values() {
        if let Some(v) = current_node(w, a.company).await {
            versions.push(v.id);
        }
        if let Some(v) = current_edge(w, a.owns).await {
            versions.push(v.id);
        }
    }
    for version in versions {
        let episodes = citing(w, version).await;
        assert!(
            !episodes.is_subset(retracted_episodes),
            "{name}: current Version {} is cited only by retracted Episodes",
            version.0
        );
    }
}

/// Check 2: the shared account's plan is the value ranked merge chooses from
/// the standing Episodes' Contributions, computed from the scripted Episodes,
/// as an Erasure of the retracted ones would leave it. Retracting the highest
/// Authority's Episode brings back the value it outranked.
async fn the_shared_accounts_plan_is_the_one_ranked_merge_chooses_from_the_standing_episodes(
    w: &World,
    account: NodeId,
    seed: EpisodeId,
) {
    let name = "check 2, ranked merge";
    let standing: Vec<Finding> = every_contribution()
        .into_iter()
        .filter(|f| !f.retract)
        .collect();
    let expected = ranked_choice(&standing);
    let shared = current_node(w, account).await.unwrap();
    assert_eq!(
        shared.values["plan"],
        Value::from(expected.plan),
        "{name}: the plan of {SHARED}"
    );
    assert!(
        ranked_choice(&every_contribution()).retract,
        "{name}: the control, the Episode that would win over every Episode is one a checker \
         retracts"
    );
    assert!(citing(w, shared.id).await.contains(&seed), "{name}");
}

/// Check 3: an As-of read at a known-at instant taken just before each
/// Retraction returns what was current then: the Versions the retracted
/// Episode wrote, which a current read no longer returns, and a plan for the
/// shared account that ranked merge chose from Contributions that included
/// the retracted Episode's. Which other workers had written by then the
/// concurrent run decides, so the plan then ranks at least as high as the
/// retracted Episode's, and is exactly the overall winner's when that is the
/// Episode retracted.
async fn an_as_of_read_from_before_each_retraction_returns_what_was_current_then(
    w: &World,
    retracted: &[Retracted],
    by_episode: &HashMap<EpisodeId, &Added>,
    account: NodeId,
) {
    let name = "check 3, As-of read";
    let contributions = every_contribution();
    let winner = ranked_choice(&contributions);
    for r in retracted {
        let a = by_episode[&r.episode];
        let then = AsOf::at(valid_at(), r.before);
        let shared = w
            .caller()
            .read_node(w.tenant, account, then)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("{name}: {SHARED} was current then"));
        let plan_then = contributions
            .iter()
            .find(|f| shared.values["plan"] == f.plan)
            .unwrap_or_else(|| panic!("{name}: a scripted plan: {:?}", shared.values));
        assert!(
            plan_then.rank() >= a.finding.rank(),
            "{name}: before {} was retracted, {SHARED}'s plan was {}, which ranks below its {}",
            a.finding.company,
            plan_then.plan,
            a.finding.plan
        );
        if a.finding.company == winner.company {
            assert_eq!(plan_then.plan, winner.plan, "{name}");
        }
        let company = w
            .caller()
            .read_node(w.tenant, a.company, then)
            .await
            .unwrap()
            .unwrap_or_else(|| panic!("{name}: {} was current then", a.finding.company));
        assert_eq!(company.values["name"], a.finding.company, "{name}");
        assert_eq!(
            company.recorded_to,
            Some(r.retraction.recorded_at),
            "{name}"
        );
        let owns = w
            .caller()
            .read_edge(w.tenant, a.owns, then)
            .await
            .unwrap()
            .unwrap_or_else(|| {
                panic!("{name}: the Edge to {} was current then", a.finding.company)
            });
        assert_eq!(owns.recorded_to, Some(r.retraction.recorded_at), "{name}");
        assert!(current_node(w, a.company).await.is_none(), "{name}");
    }
}

/// Check 4: Context for the Scope returns no row whose only Citations are of
/// retracted Episodes, and does return the standing workers' Edges.
async fn context_returns_no_row_cited_only_by_retracted_episodes(
    w: &World,
    added: &[Added],
    retracted_episodes: &HashSet<EpisodeId>,
    seed: EpisodeId,
) {
    let name = "check 4, Context";
    let mut r = ContextRequest::new("account owns", 100_000);
    r.tenant = Some(w.tenant);
    r.valid_at = Some(valid_at());
    r.limit = 100;
    r.include_citations = true;
    let context = pipeline(SEED, None).context(&w.caller(), r).await.unwrap();

    let retracted_ids: HashSet<String> =
        retracted_episodes.iter().map(|e| e.0.to_string()).collect();
    let mut targets = HashSet::new();
    for row in &context.rows {
        let citations = match row {
            ContextRow::Node(n) => &n.citations,
            ContextRow::Edge(e) => {
                if let Some(t) = &e.target_name {
                    targets.insert(t.clone());
                }
                &e.citations
            }
            ContextRow::Summary(s) => &s.citations,
            ContextRow::Community(c) => &c.citations,
        };
        let episodes: HashSet<String> = citations
            .as_ref()
            .unwrap_or_else(|| panic!("{name}: Citations were asked for: {row:?}"))
            .iter()
            .map(|c| c.episode.clone())
            .collect();
        assert!(
            !episodes.is_empty() && !episodes.is_subset(&retracted_ids),
            "{name}: a row cited only by retracted Episodes: {row:?}"
        );
    }
    let mut standing: Vec<&str> = added
        .iter()
        .filter(|a| !a.finding.retract)
        .map(|a| a.finding.company)
        .collect();
    standing.sort_unstable();
    let mut seen: Vec<&str> = standing
        .iter()
        .copied()
        .filter(|c| targets.contains(*c))
        .collect();
    seen.sort_unstable();
    assert_eq!(
        seen, standing,
        "{name}: the control, every standing worker's Edge is a row"
    );
    assert!(
        context.rows.iter().any(|row| matches!(
            row,
            ContextRow::Node(n) if n.citations.as_ref().is_some_and(
                |c| c.iter().any(|c| c.episode == seed.0.to_string()))
        )),
        "{name}: the shared account is a row"
    );
}
