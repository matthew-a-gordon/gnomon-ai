//! The verb a root Edge records (#434, ADR-0048): a short free-text phrase
//! that names the relation, and how Extraction tells a repeated relation from
//! a new one. The model is a scripted client, so the suite needs no network
//! and no key.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gnomon::model::{AttemptBudget, ModelClient, ModelFuture, ModelReply, ModelRequest, Models};
use gnomon::pipeline::{
    AddEpisode, AddEpisodeResult, ContextRequest, KindBrief, Ontology, Pipeline, StageReport,
    Timing,
};
use gnomon::{
    AsOf, Caller, EdgeId, EdgeVersion, EpisodeId, Error, NewEdge, Patch, Scope, ValidTime,
};
use jiff::Timestamp;
use serde_json::{Map, Value, json};
use support::erasure::{ALL_SCOPES, SCOPE, World, at, values};

/// One Edge as the model states it, between `Ana` (index 0) and `Acme`
/// (index 1).
#[derive(Clone, Copy)]
struct Stated {
    source: usize,
    target: usize,
    verb: &'static str,
    /// The month the Edge is stated to start in, or empty.
    from: &'static str,
    /// The month it is stated to end in, or empty.
    to: &'static str,
}

/// From Ana to Acme.
fn ana(verb: &'static str) -> Stated {
    Stated {
        source: 0,
        target: 1,
        verb,
        from: "",
        to: "",
    }
}

/// From Acme to Ana.
fn acme(verb: &'static str) -> Stated {
    Stated {
        source: 1,
        target: 0,
        ..ana(verb)
    }
}

/// Answers the model calls from what a test sets.
struct Script {
    requests: Mutex<Vec<ModelRequest>>,
    edges: Vec<Stated>,
    /// The model names the held Edge with this verb as the one a statement
    /// repeats, `""` naming one with no verb. `None` names none.
    repeats: Option<&'static str>,
    /// The label for every pair the model is asked about.
    label: &'static str,
}

/// The JSON that follows `marker` in `input`.
fn listed(input: &str, marker: &str) -> Vec<Value> {
    let (_, json) = input.split_once(marker).unwrap();
    serde_json::from_str(json).unwrap()
}

impl ModelClient for Script {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        self.requests.lock().unwrap().push(request.clone());
        let properties = &request.schema["properties"];
        let has = |key: &str| properties.get(key).is_some();
        let input = &request.messages[0].text;
        let reply = if has("mentions") {
            let kinds = &properties["mentions"]["items"]["properties"]["kind"]["enum"];
            let last = &kinds[kinds.as_array().unwrap().len() - 1];
            json!({ "mentions": [
                { "name": "Ana", "kind": kinds[0] },
                { "name": "Acme", "kind": last }
            ] })
        } else if has("edges") {
            let kind = &properties["edges"]["items"]["properties"]["kind"]["enum"][0];
            let unknown = json!({ "value": "", "precision": "unknown" });
            let edges: Vec<Value> = self
                .edges
                .iter()
                .map(|e| {
                    let month = |value: &str| {
                        if value.is_empty() {
                            unknown.clone()
                        } else {
                            json!({ "value": value, "precision": "month" })
                        }
                    };
                    json!({
                        "source": e.source, "target": e.target, "kind": kind, "verb": e.verb,
                        "valid_from": month(e.from), "valid_to": month(e.to)
                    })
                })
                .collect();
            json!({ "edges": edges })
        } else if has("sentences") {
            let versions = input.matches("\"index\":").count();
            let sentences: Vec<Value> = (0..versions)
                .map(|index| json!({ "index": index, "sentence": "Ana and Acme are joined." }))
                .collect();
            json!({ "sentences": sentences })
        } else if has("repeats") {
            let repeats: Vec<Value> = listed(input, "The statements:\n")
                .iter()
                .filter_map(|s| {
                    let held = s["edges"].as_array().unwrap();
                    let verb = self.repeats?;
                    let named = held
                        .iter()
                        .find(|e| e["verb"].as_str().unwrap_or("") == verb)?;
                    Some(json!({ "statement": s["statement"], "edge": named["edge"] }))
                })
                .collect();
            json!({ "repeats": repeats })
        } else if has("judgements") {
            json!({ "judgements": [] })
        } else if has("labels") {
            let labels: Vec<Value> = listed(input, "The pairs:\n")
                .iter()
                .map(|p| json!({ "pair": p["pair"], "label": self.label }))
                .collect();
            json!({ "labels": labels })
        } else {
            json!({ "nodes": [] })
        }
        .to_string();
        Box::pin(async move { Ok(ModelReply::new(reply)) })
    }
}

fn says(edges: &[Stated]) -> Arc<Script> {
    repeating(edges, None)
}

/// As [`says`], with a model that names the held Edge of `verb` as the one a
/// statement repeats.
fn repeating(edges: &[Stated], verb: Option<&'static str>) -> Arc<Script> {
    Arc::new(Script {
        requests: Mutex::default(),
        edges: edges.to_vec(),
        repeats: verb,
        label: "unrelated",
    })
}

/// A Pipeline with no registered Kinds, whose model is `script`.
fn pipeline(script: &Arc<Script>) -> Pipeline {
    pipeline_of(Ontology::default(), script)
}

fn pipeline_of(ontology: Ontology, script: &Arc<Script>) -> Pipeline {
    let models = Models::new(script.clone(), script.clone()).with_budget(AttemptBudget {
        retries: 0,
        first_wait: Duration::ZERO,
        longest_wait: Duration::ZERO,
    });
    Pipeline::new(models, ontology).with_timing(Timing {
        stage_deadline: Duration::from_secs(20),
        lease_margin: Duration::from_secs(20),
        poll_interval: Duration::from_millis(20),
        max_attempts: 1,
        conflict_reruns: 3,
        conflict_backoff: Duration::from_millis(5),
    })
}

/// Adds one Episode in [`SCOPE`] as the worker.
async fn add(w: &World, script: &Arc<Script>, text: &str) -> AddEpisodeResult {
    add_as(w, w.caller(), script, text).await
}

async fn add_as(
    w: &World,
    caller: Caller<'_>,
    script: &Arc<Script>,
    text: &str,
) -> AddEpisodeResult {
    add_with(w, caller, Ontology::default(), script, text).await
}

async fn add_with(
    w: &World,
    caller: Caller<'_>,
    ontology: Ontology,
    script: &Arc<Script>,
    text: &str,
) -> AddEpisodeResult {
    let mut request = AddEpisode::new(Scope::new(SCOPE), text, at(2024, 3, 15));
    request.tenant = Some(w.tenant);
    let result = pipeline_of(ontology, script)
        .add_episode(&caller, request)
        .await
        .unwrap();
    assert!(result.is_complete(), "{:?}", result.stages);
    result
}

/// The Edges the Episode wrote or cited.
fn edges_of(result: &AddEpisodeResult) -> Vec<EdgeId> {
    let StageReport::Written(write) = &result.stages[0].report else {
        panic!("{:?}", result.stages)
    };
    write.edges.iter().map(|(id, _)| *id).collect()
}

/// The Edge as it stands now.
async fn read(w: &World, edge: EdgeId) -> EdgeVersion {
    w.caller()
        .read_edge(w.tenant, edge, AsOf::current(at(2024, 3, 15)))
        .await
        .unwrap()
        .expect("the Edge holds")
}

#[tokio::test]
async fn two_verbs_between_the_same_nodes_make_two_edges() {
    let w = World::new().await;
    let first = add(&w, &says(&[ana("works at")]), "Ana works at Acme.").await;
    let second = add(&w, &says(&[ana("owns")]), "Ana owns Acme.").await;

    let (works, owns) = (edges_of(&first), edges_of(&second));
    assert_eq!((works.len(), owns.len()), (1, 1));
    assert_ne!(works[0], owns[0]);
    assert_eq!(read(&w, works[0]).await.values["verb"], "works at");
    assert_eq!(read(&w, owns[0]).await.values["verb"], "owns");
}

/// The Episodes the Edge's Version cites.
async fn cited(w: &World, edge: EdgeId) -> Vec<EpisodeId> {
    let version = read(w, edge).await;
    let mut episodes: Vec<EpisodeId> = w
        .caller()
        .list_citations(w.tenant, version.id)
        .await
        .unwrap()
        .into_iter()
        .map(|c| c.episode)
        .collect();
    episodes.sort_by_key(|e| e.0);
    episodes.dedup();
    episodes
}

fn repeat_calls(script: &Script) -> usize {
    let requests = script.requests.lock().unwrap();
    requests
        .iter()
        .filter(|r| r.schema["properties"].get("repeats").is_some())
        .count()
}

#[tokio::test]
async fn an_identical_verb_ignoring_case_and_spacing_is_the_held_edge() {
    let w = World::new().await;
    let first = add(&w, &says(&[ana("works at")]), "Ana works at Acme.").await;
    let edge = edges_of(&first)[0];
    let before = read(&w, edge).await;
    let model = says(&[ana("  Works \t AT ")]);
    let second = add(&w, &model, "Ana WORKS AT Acme.").await;

    assert_eq!(edges_of(&second), [edge]);
    let after = read(&w, edge).await;
    assert_eq!(after.id, before.id, "no new Version");
    assert_eq!(after.values["verb"], "works at");
    assert_eq!(cited(&w, edge).await, [first.episode, second.episode]);
    assert_eq!(repeat_calls(&model), 0, "code matched it");
}

#[tokio::test]
async fn a_paraphrase_the_model_names_counts_as_the_stored_verb() {
    let w = World::new().await;
    let first = add(&w, &says(&[ana("works at")]), "Ana works at Acme.").await;
    let edge = edges_of(&first)[0];
    let model = repeating(&[ana("is employed by")], Some("works at"));
    let second = add(&w, &model, "Ana is employed by Acme.").await;

    assert_eq!(edges_of(&second), [edge]);
    assert_eq!(read(&w, edge).await.values["verb"], "works at");
    assert_eq!(cited(&w, edge).await, [first.episode, second.episode]);
}

#[tokio::test]
async fn a_reversed_statement_is_the_held_edge_only_when_the_model_says_so() {
    let w = World::new().await;
    let first = add(&w, &says(&[ana("manages")]), "Ana manages Acme.").await;
    let edge = edges_of(&first)[0];
    let held = read(&w, edge).await;

    let model = repeating(&[acme("reports to")], Some("manages"));
    let second = add(&w, &model, "Acme reports to Ana.").await;
    assert_eq!(edges_of(&second), [edge]);
    let after = read(&w, edge).await;
    assert_eq!(
        (after.source, after.target, &after.values["verb"]),
        (held.source, held.target, &held.values["verb"]),
        "the Edge keeps its direction and verb"
    );

    // The same verb the other way round is another relation.
    let model = says(&[acme("manages")]);
    let third = add(&w, &model, "Acme manages Ana.").await;
    assert_ne!(edges_of(&third)[0], edge);
    assert_eq!(repeat_calls(&model), 1);
}

#[tokio::test]
async fn a_statement_with_a_blank_verb_is_kept_without_one() {
    let w = World::new().await;
    let first = add(&w, &says(&[ana("works at")]), "Ana works at Acme.").await;
    let edge = edges_of(&first)[0];

    // It is judged as any other statement, and is not the held Edge for
    // having the same ends.
    let model = says(&[ana("  ")]);
    let second = add(&w, &model, "Ana and Acme.").await;
    let unnamed = edges_of(&second)[0];

    assert_ne!(unnamed, edge);
    assert_eq!(repeat_calls(&model), 1);
    assert!(!read(&w, unnamed).await.values.contains_key("verb"));
}

#[tokio::test]
async fn two_verbs_in_one_episode_are_both_kept() {
    let w = World::new().await;
    let both = add(
        &w,
        &says(&[ana("works at"), ana("owns"), ana("Works At")]),
        "Ana works at Acme and owns Acme.",
    )
    .await;

    let edges = edges_of(&both);
    assert_eq!(edges.len(), 2, "one for each verb");
    assert_eq!(read(&w, edges[0]).await.values["verb"], "works at");
    assert_eq!(read(&w, edges[1]).await.values["verb"], "owns");
}

#[tokio::test]
async fn the_verb_stays_while_a_repeat_backs_it_and_goes_with_its_last_episode() {
    let w = World::new().await;
    let first = add(&w, &says(&[ana("works at")]), "Ana works at Acme.").await;
    let edge = edges_of(&first)[0];
    let model = repeating(&[ana("is employed by")], Some("works at"));
    let second = add(&w, &model, "Ana is employed by Acme.").await;

    w.caller()
        .erase_episode(w.tenant, first.episode)
        .await
        .unwrap();
    assert_eq!(read(&w, edge).await.values["verb"], "works at");
    assert_eq!(cited(&w, edge).await, [second.episode]);

    w.caller()
        .erase_episode(w.tenant, second.episode)
        .await
        .unwrap();
    let gone = w
        .caller()
        .read_edge(w.tenant, edge, AsOf::current(at(2024, 3, 15)))
        .await
        .unwrap();
    assert_eq!(gone, None);
}

#[tokio::test]
async fn erasing_a_correction_of_the_verb_recomputes_it() {
    let w = World::new().await;
    let first = add(&w, &says(&[ana("works at")]), "Ana works at Acme.").await;
    let edge = edges_of(&first)[0];
    let correction = w.episode(at(2024, 3, 15), None).await;
    w.caller()
        .correct_edge(
            w.tenant,
            edge,
            &Patch::new(
                correction,
                ValidTime::UNKNOWN,
                values(json!({ "verb": "advises" })),
            ),
        )
        .await
        .unwrap();
    assert_eq!(read(&w, edge).await.values["verb"], "advises");

    w.caller()
        .erase_episode(w.tenant, correction)
        .await
        .unwrap();
    assert_eq!(read(&w, edge).await.values["verb"], "works at");
}

/// The pairs the model was asked to label, as `(new, existing)`.
fn pairs(script: &Script) -> Vec<(String, String)> {
    let requests = script.requests.lock().unwrap();
    requests
        .iter()
        .filter(|r| r.schema["properties"].get("labels").is_some())
        .flat_map(|r| listed(&r.messages[0].text, "The pairs:\n"))
        .map(|p| {
            let text = |key: &str| p[key].as_str().unwrap().to_owned();
            (text("new"), text("existing"))
        })
        .collect()
}

async fn holds(w: &World, edge: EdgeId, valid_at: Timestamp) -> bool {
    w.caller()
        .read_edge(w.tenant, edge, AsOf::current(valid_at))
        .await
        .unwrap()
        .is_some()
}

#[tokio::test]
async fn a_changed_relation_is_a_new_edge_and_the_old_one_ends_when_the_episode_states() {
    let w = World::new().await;
    let engineer = Stated {
        from: "2023-01",
        ..ana("engineer at")
    };
    let first = add(&w, &says(&[engineer]), "Ana is an engineer at Acme.").await;
    let old = edges_of(&first)[0];
    let model = Arc::new(Script {
        requests: Mutex::default(),
        edges: vec![Stated {
            from: "2024-03",
            ..ana("senior engineer at")
        }],
        repeats: None,
        label: "contradicts_and_ended",
    });

    let second = add(
        &w,
        &model,
        "Ana is a senior engineer at Acme since March 2024.",
    )
    .await;

    let new = edges_of(&second)[0];
    assert_ne!(new, old);
    assert!(holds(&w, old, at(2024, 2, 1)).await);
    assert!(!holds(&w, old, at(2024, 3, 2)).await);
    assert!(holds(&w, new, at(2024, 3, 2)).await);
    assert_eq!(read(&w, new).await.values["verb"], "senior engineer at");
    // The model judges each relation by its verb or its Sentence.
    assert_eq!(
        pairs(&model),
        [(
            "Ana senior engineer at Acme".to_owned(),
            "Ana and Acme are joined.".to_owned()
        )]
    );
}

#[tokio::test]
async fn a_changed_relation_with_no_stated_time_ends_nothing() {
    let w = World::new().await;
    let first = add(
        &w,
        &says(&[ana("engineer at")]),
        "Ana is an engineer at Acme.",
    )
    .await;
    let old = edges_of(&first)[0];
    let model = says(&[ana("senior engineer at")]);
    let second = add(&w, &model, "Ana is a senior engineer at Acme.").await;

    assert_ne!(edges_of(&second)[0], old);
    assert!(holds(&w, old, at(2024, 3, 15)).await);
    assert_eq!(pairs(&model), []);
}

#[tokio::test]
async fn only_an_edge_of_the_episodes_scope_can_match() {
    let w = World::new().await;
    // Ana and Acme, and the same relation between them in another Scope.
    let first = add(&w, &says(&[ana("likes")]), "Ana likes Acme.").await;
    let liked = read(&w, edges_of(&first)[0]).await;
    let both = w.seeing(ALL_SCOPES);
    let elsewhere = w
        .episode_in("billing", at(2024, 1, 1), "Ana works at Acme.")
        .await;
    let (other, _) = both
        .create_edge(
            &NewEdge {
                tenant: Some(w.tenant),
                scope: Scope::new("billing"),
                kind: "edge".into(),
                source: liked.source,
                target: liked.target,
            },
            &Patch::new(
                elsewhere,
                ValidTime::UNKNOWN,
                values(json!({ "verb": "works at" })),
            ),
        )
        .await
        .unwrap();

    // A caller who reads both Scopes adds to one of them.
    let model = repeating(&[ana("works at")], Some("works at"));
    let second = add_as(&w, both, &model, "Ana works at Acme.").await;

    let new = edges_of(&second)[0];
    assert_ne!(new, other);
    assert_ne!(new, liked.edge);
}

#[tokio::test]
async fn what_context_returns_says_how_the_two_are_related() {
    let w = World::new().await;
    let model = says(&[ana("works at")]);
    add(&w, &model, "Ana works at Acme.").await;

    // The Sentence writer is given the verb among the values.
    let sentence = model.requests.lock().unwrap().iter().any(|r| {
        r.schema["properties"].get("sentences").is_some()
            && r.messages[0].text.contains(r#""verb":"works at""#)
    });
    assert!(sentence);
    let mut request = ContextRequest::new("Ana", 10_000);
    request.tenant = Some(w.tenant);
    let context = pipeline(&model)
        .context(&w.caller(), request)
        .await
        .unwrap();
    let rows = serde_json::to_value(&context.rows).unwrap();
    let edge = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["type"] == "edge")
        .unwrap_or_else(|| panic!("no Edge row: {rows}"));
    assert_eq!(edge["properties"]["verb"], "works at");
    assert!(context.text.contains("works at"), "{}", context.text);
}

#[tokio::test]
async fn an_ending_is_an_end_date_on_the_held_edge_and_not_a_new_verb() {
    let w = World::new().await;
    let first = add(&w, &says(&[ana("works at")]), "Ana works at Acme.").await;
    let edge = edges_of(&first)[0];
    let left = Stated {
        to: "2024-02",
        ..ana("works at")
    };
    let second = add(&w, &says(&[left]), "Ana left Acme in February 2024.").await;

    assert_eq!(edges_of(&second), [edge]);
    assert!(holds(&w, edge, at(2024, 1, 15)).await);
    assert!(!holds(&w, edge, at(2024, 3, 15)).await);
}

#[tokio::test]
async fn a_registered_edge_kind_takes_no_verb() {
    let w = World::new().await;
    let ontology = Ontology {
        node_kinds: vec![KindBrief::named("account"), KindBrief::named("company")],
        edge_kinds: vec![KindBrief::named("owns"), KindBrief::named("edge")],
    };
    let model = Arc::new(Script {
        requests: Mutex::default(),
        edges: vec![ana("")],
        repeats: None,
        label: "unrelated",
    });
    let result = add_with(&w, w.caller(), ontology, &model, "Ana owns Acme.").await;

    let edge = edges_of(&result)[0];
    assert_eq!(read(&w, edge).await.kind, "owns");
    assert_eq!(read(&w, edge).await.values, Map::new());
}

#[tokio::test]
async fn only_the_root_edge_kind_has_a_verb() {
    let w = World::new().await;
    let episode = w.episode(at(2024, 1, 1), None).await;
    let ana = w
        .node(
            "account",
            episode,
            ValidTime::UNKNOWN,
            json!({ "name": "Ana" }),
        )
        .await;
    let acme = w
        .node(
            "company",
            episode,
            ValidTime::UNKNOWN,
            json!({ "name": "Acme" }),
        )
        .await;
    let verb = || values(json!({ "verb": "works at" }));

    for kind in ["owns", "same_as"] {
        let refused = w
            .caller()
            .create_edge(
                &NewEdge {
                    tenant: Some(w.tenant),
                    scope: Scope::new(SCOPE),
                    kind: kind.into(),
                    source: ana,
                    target: acme,
                },
                &Patch::new(episode, ValidTime::UNKNOWN, verb()),
            )
            .await;
        assert!(
            matches!(refused, Err(Error::InvalidWrite(_))),
            "{kind}: {refused:?}"
        );
        let read = w.caller().read_kind(w.tenant, kind).await.unwrap().unwrap();
        assert_eq!(read.properties["properties"].get("verb"), None, "{kind}");
    }
}

#[tokio::test]
async fn a_root_edge_written_without_a_verb_is_judged_and_gains_none() {
    let w = World::new().await;
    let first = add(&w, &says(&[ana("works at")]), "Ana works at Acme.").await;
    let joined = read(&w, edges_of(&first)[0]).await;
    let episode = w.episode(at(2024, 1, 1), None).await;
    // The other direction, so that the model is offered this Edge alone.
    let (bare, _) = w
        .caller()
        .create_edge(
            &NewEdge {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: "edge".into(),
                source: joined.target,
                target: joined.source,
            },
            &Patch::new(episode, ValidTime::UNKNOWN, Map::new()),
        )
        .await
        .unwrap();

    let model = repeating(&[ana("employs")], Some(""));
    let second = add(&w, &model, "Ana employs Acme.").await;

    assert_eq!(edges_of(&second), [bare]);
    assert_eq!(read(&w, bare).await.values, Map::new());
}

#[tokio::test]
async fn a_restated_relation_keeps_its_citation_when_the_episode_also_ends_it() {
    let w = World::new().await;
    let first = add(
        &w,
        &says(&[ana("engineer at")]),
        "Ana is an engineer at Acme.",
    )
    .await;
    let old = edges_of(&first)[0];
    // The changed relation is listed first, so its labels are applied before
    // the old one is restated unless the write restates first.
    let model = Arc::new(Script {
        requests: Mutex::default(),
        edges: vec![
            Stated {
                from: "2024-03",
                ..ana("senior engineer at")
            },
            Stated {
                from: "2020-01",
                ..ana("engineer at")
            },
        ],
        repeats: None,
        label: "contradicts_and_ended",
    });
    let second = add(
        &w,
        &model,
        "Ana, an engineer at Acme since 2020, is a senior engineer since March 2024.",
    )
    .await;

    assert!(edges_of(&second).contains(&old));
    assert!(!holds(&w, old, at(2024, 3, 2)).await);
    let held = w
        .caller()
        .read_edge(w.tenant, old, AsOf::current(at(2021, 1, 1)))
        .await
        .unwrap()
        .expect("the stated start reaches back to 2020");
    let citations = w.caller().list_citations(w.tenant, held.id).await.unwrap();
    assert!(citations.iter().any(|c| c.episode == second.episode));
}

#[tokio::test]
async fn two_statements_of_one_held_edge_list_it_once() {
    let w = World::new().await;
    let first = add(&w, &says(&[ana("works at")]), "Ana works at Acme.").await;
    let edge = edges_of(&first)[0];
    let model = repeating(&[ana("works at"), ana("is employed by")], Some("works at"));
    let second = add(&w, &model, "Ana works at Acme and is employed by it.").await;

    assert_eq!(edges_of(&second), [edge]);
    assert_eq!(cited(&w, edge).await, [first.episode, second.episode]);
}

#[tokio::test]
async fn a_restatement_older_than_a_contradicting_edge_ends_where_that_edge_starts() {
    let w = World::new().await;
    let senior = Stated {
        from: "2024-01",
        ..ana("senior engineer at")
    };
    add(&w, &says(&[senior]), "Ana is a senior engineer.").await;
    let first = add(&w, &says(&[ana("engineer at")]), "Ana is an engineer.").await;
    let engineer = edges_of(&first)[0];
    let model = Arc::new(Script {
        requests: Mutex::default(),
        edges: vec![Stated {
            from: "2020-01",
            ..ana("engineer at")
        }],
        repeats: None,
        label: "contradicts_and_ended",
    });
    add(&w, &model, "Ana has been an engineer since 2020.").await;

    assert!(holds(&w, engineer, at(2022, 1, 1)).await);
    assert!(!holds(&w, engineer, at(2024, 2, 1)).await);
}
