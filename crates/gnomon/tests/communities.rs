//! The Pipeline's Communities (#38, ADR-0014, ADR-0022, ADR-0025): the graph
//! a detector reads, identity by member overlap, Summaries written from member
//! Summaries and Sentences, staleness, linked groups and the end call. The
//! model is a scripted client, so the suite needs no network and no key.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::{Arc, Mutex};
use std::time::Duration;

use gnomon::model::{
    AttemptBudget, ModelClient, ModelError, ModelFuture, ModelReply, ModelRequest, Models,
};
use gnomon::pipeline::{
    CommunityDetector, CommunityGraph, CommunityOutcome, GraphEdge, LeidenDetector, Pipeline,
};
use gnomon::{
    AsOf, Bound, Community, DerivedCitation, EdgeId, EndOfValidity, EpisodeId, Gap, KindOf,
    NewCommunity, NewEdge, NewKind, NewSummary, NodeId, Patch, Retraction, Scope, SearchHit,
    SearchRequest, ValidTime,
};
use serde_json::{Value, json};
use support::erasure::{ALL_SCOPES, SCOPE, World, at, values};

const BILLING: &str = "billing";

/// A model that writes a Community Summary naming what it was given, fails
/// for input that holds `FAIL`, and keeps every request and its schema.
struct Script {
    requests: Mutex<Vec<String>>,
    schemas: Mutex<Vec<Value>>,
}

impl Script {
    fn new() -> Arc<Self> {
        Arc::new(Script {
            requests: Mutex::default(),
            schemas: Mutex::default(),
        })
    }

    fn models(self: &Arc<Self>) -> Models {
        Models::new(self.clone(), self.clone()).with_budget(AttemptBudget {
            retries: 0,
            first_wait: Duration::ZERO,
            longest_wait: Duration::ZERO,
        })
    }

    fn inputs(&self) -> Vec<Value> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .map(|t| serde_json::from_str(t.split_once('\n').unwrap().1).unwrap())
            .collect()
    }

    fn calls(&self) -> usize {
        self.requests.lock().unwrap().len()
    }
}

impl ModelClient for Script {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        let text = request.messages[0].text.clone();
        self.requests.lock().unwrap().push(text.clone());
        self.schemas.lock().unwrap().push(request.schema.clone());
        Box::pin(async move {
            if text.contains("FAIL") {
                return Err(ModelError::Network {
                    reason: "dropped".into(),
                });
            }
            let data: Value =
                serde_json::from_str(text.split_once('\n').unwrap().1).expect("JSON input");
            let summary = format!("Zyzzyva group {} {}", data["summaries"], data["sentences"]);
            Ok(ModelReply::new(json!({ "summary": summary }).to_string()))
        })
    }
}

fn pipeline(model: &Arc<Script>) -> Pipeline {
    Pipeline::new(model.models(), gnomon::pipeline::Ontology::default())
}

fn now() -> jiff::Timestamp {
    at(2025, 1, 1)
}

async fn refresh(p: &Pipeline, w: &World, scope: &str) -> gnomon::pipeline::CommunityRefresh {
    p.refresh_communities(&w.seeing(ALL_SCOPES), w.tenant, &Scope::new(scope), now())
        .await
        .unwrap()
}

async fn current(w: &World, scope: &str) -> Vec<Community> {
    w.seeing(ALL_SCOPES)
        .read_scope_communities(w.tenant, &Scope::new(scope))
        .await
        .unwrap()
}

async fn count(w: &World, sql: &str) -> i64 {
    w.db.admin().await.query_one(sql, &[]).await.unwrap().get(0)
}

async fn account(w: &World, ep: EpisodeId, tag: &str) -> NodeId {
    w.node("account", ep, ValidTime::UNKNOWN, json!({ "plan": tag }))
        .await
}

async fn summary_for(w: &World, node: NodeId, content: &str, ep: EpisodeId) {
    w.seeing(ALL_SCOPES)
        .write_summary(
            w.tenant,
            &NewSummary {
                scope: Scope::new(SCOPE),
                node,
                content: content.into(),
                as_of_valid: at(2024, 6, 1),
                citations: vec![DerivedCitation::of(ep)],
            },
        )
        .await
        .unwrap();
}

/// A `same_as` Edge of the worker's Scope with a Sentence.
async fn join(w: &World, a: NodeId, b: NodeId, ep: EpisodeId, sentence: &str) -> EdgeId {
    join_kind(w, "same_as", a, b, ep, sentence).await
}

async fn join_kind(
    w: &World,
    kind: &str,
    a: NodeId,
    b: NodeId,
    ep: EpisodeId,
    sentence: &str,
) -> EdgeId {
    let edge = w
        .caller()
        .create_edge(
            &NewEdge {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: kind.into(),
                source: a,
                target: b,
            },
            &Patch::new(ep, ValidTime::UNKNOWN, values(json!({}))),
        )
        .await
        .unwrap()
        .0;
    let version = w.current_edge_version(edge, now()).await;
    w.store_sentence(version, sentence).await;
    edge
}

/// `n` accounts that every pair of `same_as` Edges joins, each with a Summary.
async fn clique(w: &World, ep: EpisodeId, tag: &str, n: usize) -> Vec<NodeId> {
    let mut nodes = Vec::new();
    for i in 0..n {
        let node = account(w, ep, &format!("{tag}{i}")).await;
        summary_for(w, node, &format!("About {tag}{i}"), ep).await;
        nodes.push(node);
    }
    for i in 0..n {
        for j in i + 1..n {
            join(w, nodes[i], nodes[j], ep, &format!("{tag}{i} is {tag}{j}")).await;
        }
    }
    nodes
}

fn sorted(mut nodes: Vec<NodeId>) -> Vec<NodeId> {
    nodes.sort();
    nodes
}

/// A detector that keeps every graph it is given and returns a set partition.
struct Fixed {
    graphs: Mutex<Vec<CommunityGraph>>,
    previous: Mutex<Vec<Option<Vec<Vec<NodeId>>>>>,
    partition: Vec<Vec<NodeId>>,
}

impl Fixed {
    fn new(partition: Vec<Vec<NodeId>>) -> Arc<Fixed> {
        Arc::new(Fixed {
            graphs: Mutex::default(),
            previous: Mutex::default(),
            partition,
        })
    }
}

impl CommunityDetector for Fixed {
    fn detect(
        &self,
        graph: &CommunityGraph,
        previous: Option<&[Vec<NodeId>]>,
        _seed: u64,
    ) -> Vec<Vec<NodeId>> {
        self.graphs.lock().unwrap().push(graph.clone());
        self.previous
            .lock()
            .unwrap()
            .push(previous.map(<[Vec<NodeId>]>::to_vec));
        self.partition.clone()
    }
}

#[tokio::test]
async fn the_graph_holds_current_valid_edges_between_nodes_of_the_scope_and_weights_a_pair_by_its_edges()
 {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let other = w.episode(at(2024, 1, 2), None).await;
    let b = w.episode_in(BILLING, at(2024, 1, 3), "billing's").await;
    w.caller()
        .register_kind(&NewKind {
            tenant: Some(w.tenant),
            name: "advises".into(),
            of: KindOf::Edge {
                source: vec!["account".into()],
                target: vec!["company".into()],
            },
            parent: None,
            properties: json!({ "type": "object", "properties": {} }),
            search: vec![],
        })
        .await
        .unwrap();
    let x = account(&w, ep, "x").await;
    let y = w
        .node("company", ep, ValidTime::UNKNOWN, json!({ "name": "Y" }))
        .await;
    // Two Edges join x and y: one pair, weight 2.
    join_kind(&w, "owns", x, y, ep, "x owns y").await;
    join_kind(&w, "advises", x, y, ep, "x advises y").await;
    let (p, q) = (account(&w, ep, "p").await, account(&w, ep, "q").await);
    let (r, s) = (account(&w, ep, "r").await, account(&w, ep, "s").await);
    let (t, u) = (account(&w, ep, "t").await, account(&w, ep, "u").await);
    let (v, z) = (account(&w, ep, "v").await, account(&w, ep, "z").await);
    // `different_from` is left out and `same_as` is kept.
    join_kind(&w, "different_from", p, q, ep, "p is not q").await;
    join(&w, r, s, ep, "r is s").await;
    // An Edge that ended, and one that was retracted, are left out.
    let ended = join(&w, t, u, ep, "t is u").await;
    w.caller()
        .end_edge_validity(
            w.tenant,
            ended,
            &EndOfValidity {
                episode: other,
                at: Bound::At(at(2024, 6, 1)),
            },
        )
        .await
        .unwrap();
    let retracted = join(&w, v, z, ep, "v is z").await;
    let version = w.current_edge_version(retracted, now()).await;
    w.caller()
        .retract_edge_version(
            w.tenant,
            retracted,
            &Retraction {
                episode: other,
                version,
            },
        )
        .await
        .unwrap();
    // An Edge of billing to a Node of support is in neither Scope's graph.
    let globex = w
        .node_in(BILLING, "company", b, json!({ "name": "Globex" }))
        .await;
    w.edge_in(BILLING, x, globex, b, json!({ "share": 1 }))
        .await;

    let detector = Fixed::new(vec![]);
    let model = Script::new();
    let pipe = pipeline(&model).with_community_detector(Arc::new(detector.clone()));
    let r1 = refresh(&pipe, &w, SCOPE).await;
    let r2 = refresh(&pipe, &w, BILLING).await;

    assert!(r1.communities.is_empty() && r2.communities.is_empty());
    let graphs = detector.graphs.lock().unwrap().clone();
    let (lo, hi) = (x.min(y), x.max(y));
    let (rs_lo, rs_hi) = (r.min(s), r.max(s));
    let mut want = vec![
        GraphEdge {
            a: lo,
            b: hi,
            weight: 2,
        },
        GraphEdge {
            a: rs_lo,
            b: rs_hi,
            weight: 1,
        },
    ];
    want.sort_by_key(|e| (e.a, e.b));
    assert_eq!(graphs[0].edges, want);
    assert_eq!(
        graphs[0].nodes,
        sorted(vec![x, y, r, s]),
        "Nodes no kept Edge joins are not in the graph"
    );
    assert!(graphs[1].edges.is_empty() && graphs[1].nodes.is_empty());
}

#[tokio::test]
async fn communities_are_written_from_member_summaries_and_sentences_and_cite_their_union() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let ep2 = w.episode(at(2024, 1, 2), None).await;
    let a = clique(&w, ep, "a", 4).await;
    let b = clique(&w, ep2, "b", 3).await;
    // Two Nodes alone are no Community.
    let (m, n) = (account(&w, ep, "m").await, account(&w, ep, "n").await);
    join(&w, m, n, ep, "m is n").await;
    let model = Script::new();
    let pipe = pipeline(&model);

    let r = refresh(&pipe, &w, SCOPE).await;

    assert_eq!(r.communities.len(), 2, "{r:?}");
    let held = current(&w, SCOPE).await;
    assert_eq!(held.len(), 2);
    let ca = held.iter().find(|c| c.members.contains(&a[0])).unwrap();
    let cb = held.iter().find(|c| c.members.contains(&b[0])).unwrap();
    assert_eq!(ca.members, sorted(a.clone()));
    assert_eq!(cb.members, sorted(b.clone()));
    // A new Community's lasting ID is its row's.
    assert_eq!(ca.lasting_id.0, ca.id.0);
    assert!(matches!(
        r.outcome_of(a[0]),
        Some(CommunityOutcome::Written(id)) if *id == ca.id
    ));
    // The model saw the member Summaries and the Sentences between members.
    let input = model
        .inputs()
        .into_iter()
        .find(|i| i["summaries"].to_string().contains("About a0"))
        .unwrap();
    assert_eq!(input["summaries"].as_array().unwrap().len(), 4);
    assert_eq!(input["sentences"].as_array().unwrap().len(), 6);
    assert!(ca.content.contains("a0 is a1"));
    assert!(!ca.content.contains("b0"), "no word of another Community");
    // The call asks for a reply of one non-empty `summary`.
    let schema = model.schemas.lock().unwrap()[0].clone();
    assert_eq!(schema["required"], json!(["summary"]));
    assert_eq!(schema["properties"]["summary"]["type"], "string");
    assert_eq!(schema["properties"]["summary"]["minLength"], 1);
    // Citations: the union of the Summaries' and the Edges'. Community b
    // cites ep2 alone.
    let cited = |c: &Community| {
        let mut e: Vec<EpisodeId> = c.citations.iter().map(|c| c.episode).collect();
        e.dedup();
        e
    };
    assert_eq!(cited(ca), vec![ep]);
    assert_eq!(cited(cb), vec![ep2]);
    assert_eq!(r.usage.iter().map(|u| u.calls).sum::<i32>(), 2);
    // A Search finds the Community with its lasting ID.
    let found = w
        .seeing(ALL_SCOPES)
        .search(
            w.tenant,
            &SearchRequest::text("Zyzzyva", AsOf::current(now())),
            10,
        )
        .await
        .unwrap();
    let hit = found
        .iter()
        .find(|h| h.hit == SearchHit::Community(ca.id))
        .expect("Search finds the Community");
    assert_eq!(hit.lasting_community, Some(ca.lasting_id));
    assert!(found.iter().all(|h| h.scope == Scope::new(SCOPE)));
}

#[tokio::test]
async fn two_scopes_never_share_a_community() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let b = w.episode_in(BILLING, at(2024, 1, 2), "billing's").await;
    let a = clique(&w, ep, "a", 3).await;
    // A billing Node joined to support's Nodes by billing Edges.
    let globex = w
        .node_in(BILLING, "company", b, json!({ "name": "Globex" }))
        .await;
    for node in &a {
        w.edge_in(BILLING, *node, globex, b, json!({ "share": 1 }))
            .await;
    }
    let model = Script::new();
    let pipe = pipeline(&model);

    refresh(&pipe, &w, SCOPE).await;
    let billing = refresh(&pipe, &w, BILLING).await;

    assert!(billing.communities.is_empty());
    assert_eq!(current(&w, SCOPE).await.len(), 1);
    assert!(current(&w, BILLING).await.is_empty());
    assert_eq!(
        count(
            &w,
            "select count(*) from gnomon.community_member where scope = 'billing'"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn a_refresh_with_no_new_writes_calls_no_model_and_writes_nothing() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    clique(&w, ep, "a", 4).await;
    clique(&w, ep, "b", 3).await;
    let model = Script::new();
    let pipe = pipeline(&model);
    refresh(&pipe, &w, SCOPE).await;
    let calls = model.calls();
    let rows = count(&w, "select count(*) from gnomon.community").await;

    let again = refresh(&pipe, &w, SCOPE).await;

    assert!(
        again
            .communities
            .iter()
            .all(|c| c.outcome == CommunityOutcome::Fresh),
        "{again:?}"
    );
    assert!(again.ended.is_empty());
    assert_eq!(model.calls(), calls);
    assert_eq!(
        count(&w, "select count(*) from gnomon.community").await,
        rows
    );
}

#[tokio::test]
async fn a_changed_member_summary_regenerates_a_community_which_keeps_its_lasting_id() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let a = clique(&w, ep, "a", 4).await;
    let model = Script::new();
    let pipe = pipeline(&model);
    refresh(&pipe, &w, SCOPE).await;
    let first = current(&w, SCOPE).await.remove(0);

    summary_for(&w, a[2], "About a2, newly", ep).await;
    let r = refresh(&pipe, &w, SCOPE).await;

    let second = current(&w, SCOPE).await.remove(0);
    assert!(matches!(r.communities[0].outcome, CommunityOutcome::Written(id) if id == second.id));
    assert_ne!(second.id, first.id);
    assert_eq!(second.lasting_id, first.lasting_id);
    assert!(second.content.contains("newly"));
    assert!(r.ended.is_empty(), "a replaced Community is not ended");
    // The old row is closed and stays readable at an earlier known-at.
    let before = w
        .seeing(ALL_SCOPES)
        .read_communities(
            w.tenant,
            a[0],
            AsOf::at(now(), second.recorded_from - Duration::from_millis(1)),
        )
        .await
        .unwrap();
    assert_eq!(before.len(), 1);
    assert_eq!(before[0].id, first.id);
    assert_eq!(before[0].lasting_id, first.lasting_id);
}

#[tokio::test]
async fn the_minimum_applies_to_each_community_unless_its_group_is_written() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let a = clique(&w, ep, "a", 4).await;
    let model = Script::new();
    let pipe = pipeline(&model).with_community_min_changes(3);
    refresh(&pipe, &w, SCOPE).await;
    let first = current(&w, SCOPE).await.remove(0);

    // One change, below the minimum of three.
    summary_for(&w, a[0], "About a0, once", ep).await;
    let r = refresh(&pipe, &w, SCOPE).await;
    assert_eq!(
        r.communities[0].outcome,
        CommunityOutcome::Deferred {
            changes: 1,
            minimum: 3
        }
    );
    assert_eq!(current(&w, SCOPE).await[0].id, first.id);

    // Three changes reach it.
    summary_for(&w, a[1], "About a1, twice", ep).await;
    summary_for(&w, a[2], "About a2, twice", ep).await;
    let r = refresh(&pipe, &w, SCOPE).await;
    assert!(matches!(
        r.communities[0].outcome,
        CommunityOutcome::Written(_)
    ));
    let second = current(&w, SCOPE).await.remove(0);
    assert_eq!(second.lasting_id, first.lasting_id);

    // A Node joins: one change, which the minimum of three defers.
    let extra = account(&w, ep, "a4").await;
    summary_for(&w, extra, "About a4", ep).await;
    for n in &a {
        join(&w, extra, *n, ep, "a4 is a").await;
    }
    let r = refresh(&pipe, &w, SCOPE).await;
    assert_eq!(r.communities.len(), 1);
    // The joining member counts one. Its Summary and Edges are not inputs of
    // a member that was there before.
    assert_eq!(
        r.communities[0].outcome,
        CommunityOutcome::Deferred {
            changes: 1,
            minimum: 3
        }
    );
}

#[tokio::test]
async fn a_new_community_in_a_group_writes_the_whole_group_below_the_minimum() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let a = clique(&w, ep, "a", 6).await;
    let model = Script::new();
    let pipe = pipeline(&model).with_community_min_changes(100);
    refresh(&pipe, &w, SCOPE).await;
    let first = current(&w, SCOPE).await.remove(0);
    assert_eq!(first.members.len(), 6);

    // A detector now splits the six into two triangles. The stored Community
    // matches neither at Jaccard 0.5, so both are new and the stored one ends.
    let detector = Fixed::new(vec![a[..3].to_vec(), a[3..].to_vec()]);
    let split = pipeline(&model)
        .with_community_min_changes(100)
        .with_community_detector(Arc::new(detector.clone()));
    let r = refresh(&split, &w, SCOPE).await;

    let held = current(&w, SCOPE).await;
    assert_eq!(held.len(), 2);
    assert!(held.iter().all(|c| c.lasting_id != first.lasting_id));
    assert_eq!(r.ended, vec![first.id]);
    // The warm start was the stored Community with no other Node apart.
    assert_eq!(
        detector.previous.lock().unwrap()[0],
        Some(vec![sorted(a.clone())])
    );
    // No Node is in two current Communities.
    assert_eq!(
        count(
            &w,
            "select count(*) from (select m.node_id from gnomon.community_member m
               join gnomon.community c on c.id = m.community_id and c.recorded_to = 'infinity'
               group by m.node_id having count(*) > 1) x"
        )
        .await,
        0
    );
    // It ended on purpose, so the gap listing does not name it.
    let gaps = w
        .seeing(ALL_SCOPES)
        .list_gaps(w.tenant, &Scope::new(SCOPE), None, 100)
        .await
        .unwrap();
    assert!(
        !gaps.gaps.iter().any(|g| matches!(g, Gap::Community { .. })),
        "{gaps:?}"
    );
}

#[tokio::test]
async fn a_part_no_edge_joins_is_split_before_matching_whatever_the_detector() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let a = clique(&w, ep, "a", 3).await;
    let b = clique(&w, ep, "b", 3).await;
    // A detector that puts two cliques with no Edge between them in one group.
    let both: Vec<NodeId> = a.iter().chain(&b).copied().collect();
    let detector = Fixed::new(vec![both]);
    let model = Script::new();
    let pipe = pipeline(&model).with_community_detector(Arc::new(detector));

    refresh(&pipe, &w, SCOPE).await;

    let held = current(&w, SCOPE).await;
    let mut sets: Vec<Vec<NodeId>> = held.iter().map(|c| c.members.clone()).collect();
    sets.sort();
    let mut want = vec![sorted(a), sorted(b)];
    want.sort();
    assert_eq!(sets, want);
}

#[tokio::test]
async fn a_community_matches_by_overlap_strictly_above_a_half() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let a = clique(&w, ep, "a", 4).await;
    let model = Script::new();
    refresh(&pipeline(&model), &w, SCOPE).await;
    let first = current(&w, SCOPE).await.remove(0);

    // Three of four members: Jaccard 0.75, so the ID stays.
    let three = Fixed::new(vec![a[..3].to_vec()]);
    let pipe = pipeline(&model).with_community_detector(Arc::new(three));
    let r = refresh(&pipe, &w, SCOPE).await;
    let second = current(&w, SCOPE).await.remove(0);
    assert_eq!(second.lasting_id, first.lasting_id);
    assert_eq!(second.members, sorted(a[..3].to_vec()));
    assert!(r.ended.is_empty());

    // Two of three would need only 2/3, but one of three members and two new
    // ones is 1/5: no match, so the stored one ends and the new one is new.
    let extra = clique(&w, ep, "e", 2).await;
    let moved = vec![a[0], extra[0], extra[1]];
    let pipe = pipeline(&model).with_community_detector(Arc::new(Fixed::new(vec![moved.clone()])));
    // Those three are not joined, so the Pipeline would split them: join them.
    join(&w, a[0], extra[0], ep, "a0 is e0").await;
    join(&w, a[0], extra[1], ep, "a0 is e1").await;
    let r = refresh(&pipe, &w, SCOPE).await;
    let third = current(&w, SCOPE).await.remove(0);
    assert_ne!(third.lasting_id, second.lasting_id);
    assert_eq!(third.members, sorted(moved));
    assert_eq!(r.ended, vec![second.id]);
}

#[tokio::test]
async fn three_of_five_members_in_common_is_a_match() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let a = clique(&w, ep, "a", 4).await;
    let model = Script::new();
    refresh(&pipeline(&model), &w, SCOPE).await;
    let first = current(&w, SCOPE).await.remove(0);

    // a3 leaves and e joins: three shared of five, Jaccard 0.6.
    let e = account(&w, ep, "e").await;
    summary_for(&w, e, "About e", ep).await;
    for n in &a[..3] {
        join(&w, e, *n, ep, "e is a").await;
    }
    let moved = vec![a[0], a[1], a[2], e];
    let pipe = pipeline(&model).with_community_detector(Arc::new(Fixed::new(vec![moved.clone()])));
    let r = refresh(&pipe, &w, SCOPE).await;

    let second = current(&w, SCOPE).await.remove(0);
    assert_eq!(second.members, sorted(moved));
    assert_eq!(second.lasting_id, first.lasting_id);
    assert!(r.ended.is_empty(), "{r:?}");
}

#[tokio::test]
async fn a_node_the_detector_names_in_two_groups_is_in_one_community() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let a = clique(&w, ep, "a", 3).await;
    let detector = Fixed::new(vec![a.clone(), a.clone()]);
    let model = Script::new();
    let pipe = pipeline(&model).with_community_detector(Arc::new(detector));

    let r = refresh(&pipe, &w, SCOPE).await;

    assert_eq!(r.communities.len(), 1, "{r:?}");
    let held = current(&w, SCOPE).await;
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].members, sorted(a));
}

#[tokio::test]
async fn a_split_whose_part_fails_commits_nothing_of_the_community_it_split_from() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let a = clique(&w, ep, "a", 6).await;
    let model = Script::new();
    refresh(&pipeline(&model), &w, SCOPE).await;
    let first = current(&w, SCOPE).await.remove(0);

    // Two triangles, each Jaccard 0.5 to the stored six, so neither matches
    // it. They share members with it, so the three are one linked group, and
    // the second triangle's call fails.
    summary_for(&w, a[3], "FAIL about a3", ep).await;
    let detector = Fixed::new(vec![a[..3].to_vec(), a[3..].to_vec()]);
    let pipe = pipeline(&model).with_community_detector(Arc::new(detector));
    let r = refresh(&pipe, &w, SCOPE).await;

    for n in [a[0], a[3]] {
        assert!(
            matches!(
                r.outcome_of(n),
                Some(CommunityOutcome::Failed(ModelError::Network { .. }))
            ),
            "{r:?}"
        );
    }
    assert!(r.ended.is_empty(), "{r:?}");
    let held = current(&w, SCOPE).await;
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].id, first.id);
}

#[tokio::test]
async fn a_written_community_writes_no_other_matched_community_it_shares_no_member_with() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let a = clique(&w, ep, "a", 3).await;
    let b = clique(&w, ep, "b", 3).await;
    let c = clique(&w, ep, "c", 3).await;
    let detector = Arc::new(Fixed::new(vec![a.clone(), b.clone(), c.clone()]));
    let model = Script::new();
    let pipe = pipeline(&model)
        .with_community_min_changes(1)
        .with_community_detector(detector);
    refresh(&pipe, &w, SCOPE).await;
    assert_eq!(current(&w, SCOPE).await.len(), 3);

    // Only the third Community's input changes.
    summary_for(&w, c[0], "About c0, again", ep).await;
    let r = refresh(&pipe, &w, SCOPE).await;

    assert_eq!(r.outcome_of(a[0]), Some(&CommunityOutcome::Fresh), "{r:?}");
    assert_eq!(r.outcome_of(b[0]), Some(&CommunityOutcome::Fresh), "{r:?}");
    assert!(matches!(
        r.outcome_of(c[0]),
        Some(CommunityOutcome::Written(_))
    ));
    assert!(r.ended.is_empty());
}

#[tokio::test]
async fn a_retraction_between_unchanged_members_regenerates_the_summary_without_its_sentence() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let other = w.episode(at(2024, 1, 2), None).await;
    let a = clique(&w, ep, "a", 4).await;
    let model = Script::new();
    let pipe = pipeline(&model);
    refresh(&pipe, &w, SCOPE).await;
    let first = current(&w, SCOPE).await.remove(0);
    assert!(first.content.contains("a0 is a1"));

    // Retract the Edge between a0 and a1. The members stay joined by the rest.
    let edge = w
        .caller()
        .traverse(
            w.tenant,
            a[0],
            AsOf::current(now()),
            &gnomon::Traversal::all(),
        )
        .await
        .unwrap()
        .into_iter()
        .find(|s| s.neighbour == a[1])
        .unwrap()
        .edge;
    w.caller()
        .retract_edge_version(
            w.tenant,
            edge.edge,
            &Retraction {
                episode: other,
                version: edge.id,
            },
        )
        .await
        .unwrap();
    let r = refresh(&pipe, &w, SCOPE).await;

    let second = current(&w, SCOPE).await.remove(0);
    assert!(matches!(
        r.communities[0].outcome,
        CommunityOutcome::Written(_)
    ));
    assert_eq!(second.members, first.members);
    assert!(!second.content.contains("a0 is a1"), "{}", second.content);
    assert!(second.content.contains("a0 is a2"));
    assert_eq!(second.lasting_id, first.lasting_id);
}

#[tokio::test]
async fn a_failed_model_call_commits_nothing_of_its_group_and_holds_back_no_other() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let good = clique(&w, ep, "good", 3).await;
    let bad = clique(&w, ep, "FAIL", 3).await;
    let model = Script::new();
    let pipe = pipeline(&model);

    let r = refresh(&pipe, &w, SCOPE).await;

    assert!(matches!(
        r.outcome_of(good[0]),
        Some(CommunityOutcome::Written(_))
    ));
    assert!(matches!(
        r.outcome_of(bad[0]),
        Some(CommunityOutcome::Failed(_))
    ));
    let held = current(&w, SCOPE).await;
    assert_eq!(held.len(), 1);
    assert!(held[0].members.contains(&good[0]));
}

#[tokio::test]
async fn a_failed_call_leaves_the_stored_community_current() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let a = clique(&w, ep, "a", 3).await;
    let model = Script::new();
    let pipe = pipeline(&model);
    refresh(&pipe, &w, SCOPE).await;
    let first = current(&w, SCOPE).await.remove(0);

    summary_for(&w, a[0], "FAIL about a0", ep).await;
    let r = refresh(&pipe, &w, SCOPE).await;

    assert!(matches!(
        r.communities[0].outcome,
        CommunityOutcome::Failed(_)
    ));
    assert_eq!(current(&w, SCOPE).await[0].id, first.id);
}

#[tokio::test]
async fn a_community_with_nothing_citable_is_not_written_and_its_stored_one_ends() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let a = clique(&w, ep, "a", 3).await;
    let model = Script::new();
    let pipe = pipeline(&model).with_community_min_changes(1000);
    refresh(&pipe, &w, SCOPE).await;
    let first = current(&w, SCOPE).await.remove(0);
    let admin = w.db.admin().await;
    // Drop what carries a Citation: the member Summaries and the Edge
    // Versions' Citations, as a store with no surviving Episode would hold.
    admin
        .batch_execute(
            "update gnomon.summary set recorded_to = now() where recorded_to = 'infinity';
             delete from gnomon.citation",
        )
        .await
        .unwrap();

    let r = refresh(&pipe, &w, SCOPE).await;
    assert_eq!(r.communities.len(), 1);
    assert_eq!(r.communities[0].outcome, CommunityOutcome::Missing);
    assert_eq!(r.ended, vec![first.id], "whatever the minimum");
    assert!(current(&w, SCOPE).await.is_empty());
    let calls = model.calls();

    // A second refresh writes nothing and ends nothing, and the gap listing
    // does not name the Community that ended on purpose.
    let again = refresh(&pipe, &w, SCOPE).await;
    assert_eq!(again.communities[0].outcome, CommunityOutcome::Missing);
    assert!(again.ended.is_empty());
    assert_eq!(model.calls(), calls);
    assert!(current(&w, SCOPE).await.is_empty());
    let gaps = w
        .seeing(ALL_SCOPES)
        .list_gaps(w.tenant, &Scope::new(SCOPE), None, 100)
        .await
        .unwrap();
    assert!(!gaps.gaps.iter().any(|g| matches!(g, Gap::Community { .. })));
    let _ = a;
}

#[tokio::test]
async fn an_edge_between_members_with_no_sentence_puts_its_group_off() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let a = clique(&w, ep, "a", 3).await;
    // A fourth member whose Edge has no Sentence yet.
    let d = account(&w, ep, "d").await;
    w.caller()
        .create_edge(
            &NewEdge {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: "same_as".into(),
                source: a[0],
                target: d,
            },
            &Patch::new(ep, ValidTime::UNKNOWN, values(json!({}))),
        )
        .await
        .unwrap();
    let model = Script::new();
    let members = vec![a[0], a[1], a[2], d];
    let pipe = pipeline(&model).with_community_detector(Arc::new(Fixed::new(vec![members])));

    let r = refresh(&pipe, &w, SCOPE).await;

    assert!(matches!(
        r.outcome_of(a[0]),
        Some(CommunityOutcome::SentencesPending)
    ));
    assert!(current(&w, SCOPE).await.is_empty());
    assert_eq!(model.calls(), 0);
}

#[tokio::test]
async fn erasing_an_episode_removes_a_community_whose_text_drew_on_an_edge_sentence_alone() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    // Members with no Summary: only the Edges' Sentences feed the Community.
    let nodes = [
        account(&w, ep, "p").await,
        account(&w, ep, "q").await,
        account(&w, ep, "r").await,
    ];
    join(&w, nodes[0], nodes[1], ep, "p is q").await;
    join(&w, nodes[1], nodes[2], ep, "q is r").await;
    join(&w, nodes[0], nodes[2], ep, "p is r").await;
    let model = Script::new();
    refresh(&pipeline(&model), &w, SCOPE).await;
    assert_eq!(current(&w, SCOPE).await.len(), 1);
    assert!(
        model.inputs()[0]["summaries"]
            .as_array()
            .unwrap()
            .is_empty()
    );

    w.erase(ep).await;

    assert_eq!(count(&w, "select count(*) from gnomon.community").await, 0);
    assert_eq!(
        count(&w, "select count(*) from gnomon.community_citation").await,
        0
    );
}

#[tokio::test]
async fn a_node_is_never_in_two_current_communities_and_a_lasting_id_cannot_be_chosen() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let a = clique(&w, ep, "a", 3).await;
    let b = clique(&w, ep, "b", 3).await;
    let caller = w.seeing(ALL_SCOPES);
    let new = |members: Vec<NodeId>| NewCommunity {
        scope: Scope::new(SCOPE),
        replaces: vec![],
        inherits: None,
        members,
        content: "A group".into(),
        as_of_valid: at(2024, 6, 1),
        citations: vec![DerivedCitation::of(ep)],
    };
    let first = caller
        .write_community(w.tenant, &new(a.clone()))
        .await
        .unwrap();
    // A Community that holds one of a's Nodes while a's stands is refused when
    // its transaction commits.
    let mut overlapping = b.clone();
    overlapping.push(a[0]);
    let err = caller
        .write_community(w.tenant, &new(overlapping.clone()))
        .await
        .unwrap_err();
    assert!(matches!(err, gnomon::Error::InvalidWrite(_)), "{err:?}");
    // In one transaction, replacing the first and then holding its Node is
    // fine, whatever the order.
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    let mut moved = new(overlapping);
    moved.replaces = vec![first];
    moved.inherits = Some(first);
    let second = tx.write_community(&moved).await.unwrap();
    tx.commit().await.unwrap();
    let held = current(&w, SCOPE).await;
    assert_eq!(held.len(), 1);
    assert_eq!(held[0].id, second);
    assert_eq!(held[0].lasting_id.0, first.0, "the first row's ID lasts");
    // A write that passes on an ID it does not replace is refused.
    let mut bad = new(vec![a[1]]);
    bad.inherits = Some(second);
    let err = caller.write_community(w.tenant, &bad).await.unwrap_err();
    assert!(matches!(err, gnomon::Error::InvalidWrite(_)), "{err:?}");
    // The end call closes a current Community and refuses one that is closed.
    caller
        .end_community(w.tenant, &Scope::new(SCOPE), second)
        .await
        .unwrap();
    assert!(current(&w, SCOPE).await.is_empty());
    let err = caller
        .end_community(w.tenant, &Scope::new(SCOPE), second)
        .await
        .unwrap_err();
    assert!(matches!(err, gnomon::Error::InvalidWrite(_)), "{err:?}");
}

#[test]
fn the_default_detector_is_repeatable_keeps_the_size_cap_and_warm_starts() {
    let node = |i: u128| NodeId(uuid::Uuid::from_u128(i + 1));
    // Two cliques of ten joined by one Edge.
    let mut edges = Vec::new();
    for base in [0u128, 10] {
        for i in 0..10 {
            for j in i + 1..10 {
                edges.push(GraphEdge {
                    a: node(base + i),
                    b: node(base + j),
                    weight: 1,
                });
            }
        }
    }
    edges.push(GraphEdge {
        a: node(0),
        b: node(10),
        weight: 1,
    });
    let graph = CommunityGraph {
        nodes: (0..20).map(node).collect(),
        edges,
    };
    let detector = LeidenDetector::new(100);

    let first = detector.detect(&graph, None, 42);
    assert_eq!(first, detector.detect(&graph, None, 42), "same input");
    let mut sizes: Vec<usize> = first.iter().map(Vec::len).collect();
    sizes.sort();
    assert_eq!(sizes, vec![10, 10]);

    // A cap of four splits each clique into parts of at most four.
    let capped = LeidenDetector::new(4).detect(&graph, None, 42);
    assert!(capped.iter().all(|g| g.len() <= 4), "{capped:?}");
    assert_eq!(capped.iter().map(Vec::len).sum::<usize>(), 20);

    // Warm-started from the cliques, the partition stays.
    let again = detector.detect(&graph, Some(&first), 42);
    let norm = |p: &Vec<Vec<NodeId>>| {
        let mut p: Vec<Vec<NodeId>> = p.iter().map(|g| sorted(g.clone())).collect();
        p.sort();
        p
    };
    assert_eq!(norm(&again), norm(&first));
}

/// Asserts that a second refresh found every Community fresh and called no
/// model.
async fn assert_settled(pipe: &Pipeline, w: &World, model: &Script) {
    let calls = model.calls();
    let rows = count(w, "select count(*) from gnomon.community").await;
    let again = refresh(pipe, w, SCOPE).await;
    assert!(!again.communities.is_empty(), "{again:?}");
    assert!(
        again
            .communities
            .iter()
            .all(|c| c.outcome == CommunityOutcome::Fresh),
        "{again:?}"
    );
    assert!(again.ended.is_empty(), "{again:?}");
    assert_eq!(model.calls(), calls);
    assert_eq!(
        count(w, "select count(*) from gnomon.community").await,
        rows
    );
}

#[tokio::test]
async fn a_second_refresh_keeps_what_the_first_wrote_when_a_dropped_part_held_the_partition() {
    // A path of seven Nodes, in this order of ID: 0-1-4-3-2-6-5. A cold run
    // detects {0,1,4}, {3,2} and {6,5}, and keeps {0,1,4} alone. Warm-started
    // from {0,1,4} with every other Node apart, Leiden moves 4 to 3, because
    // the pair that held 3 was dropped. The refresh settles that before it
    // writes, so the next refresh has nothing to do.
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let mut nodes = Vec::new();
    for i in 0..7 {
        let node = account(&w, ep, &format!("p{i}")).await;
        summary_for(&w, node, &format!("About p{i}"), ep).await;
        nodes.push(node);
    }
    let nodes = sorted(nodes);
    let path = [0, 1, 4, 3, 2, 6, 5];
    for pair in path.windows(2) {
        let (a, b) = (nodes[pair[0]], nodes[pair[1]]);
        join(&w, a, b, ep, &format!("{a:?} is {b:?}")).await;
    }
    let model = Script::new();
    let pipe = pipeline(&model);
    let first = refresh(&pipe, &w, SCOPE).await;
    assert!(!first.communities.is_empty(), "{first:?}");

    assert_settled(&pipe, &w, &model).await;
}

/// A detector whose warm start always moves away from where it started:
/// from no previous partition, or one that holds `b`, it returns `a`, and
/// from one that holds `a` it returns `b`.
struct Flip {
    a: Vec<NodeId>,
    b: Vec<NodeId>,
}

impl CommunityDetector for Flip {
    fn detect(
        &self,
        _graph: &CommunityGraph,
        previous: Option<&[Vec<NodeId>]>,
        _seed: u64,
    ) -> Vec<Vec<NodeId>> {
        let holds_a = previous.is_some_and(|p| p.iter().any(|g| sorted(g.clone()) == self.a));
        vec![if holds_a {
            self.b.clone()
        } else {
            self.a.clone()
        }]
    }
}

#[tokio::test]
async fn a_detector_that_never_settles_still_gives_a_second_refresh_nothing_to_do() {
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let six = sorted(clique(&w, ep, "f", 6).await);
    let model = Script::new();
    let pipe = pipeline(&model).with_community_detector(Arc::new(Flip {
        a: six[..3].to_vec(),
        b: six[3..].to_vec(),
    }));
    refresh(&pipe, &w, SCOPE).await;

    assert_settled(&pipe, &w, &model).await;
}

#[tokio::test]
async fn regenerating_a_community_over_a_retracted_episode_succeeds_and_cites_it_nowhere() {
    // A retracted Episode takes no new Citation (#258). Here it corroborates
    // an Edge between members, whose Version stays current and still cites
    // it after the Episode Retraction, and a member's Summary cites it. The
    // Community written before the Episode Retraction cites it too, so it is
    // written again whatever the minimum, as an Erasure would have deleted
    // it. The new one leaves out that member's Summary, as an Erasure would
    // have deleted that too, and cites only the Episode that stands.
    let w = World::new().await;
    let ep = w.episode(at(2024, 1, 1), None).await;
    let retracted = w.episode(at(2024, 1, 2), None).await;
    let mut a = Vec::new();
    for i in 0..3 {
        let node = account(&w, ep, &format!("a{i}")).await;
        summary_for(&w, node, &format!("About a{i}"), ep).await;
        a.push(node);
    }
    let edge = join(&w, a[0], a[1], ep, "a0 is a1").await;
    join(&w, a[1], a[2], ep, "a1 is a2").await;
    join(&w, a[0], a[2], ep, "a0 is a2").await;
    w.seeing(ALL_SCOPES)
        .write_summary(
            w.tenant,
            &NewSummary {
                scope: Scope::new(SCOPE),
                node: a[0],
                content: "About a0, twice".into(),
                as_of_valid: at(2024, 6, 1),
                citations: vec![DerivedCitation::of(ep), DerivedCitation::of(retracted)],
            },
        )
        .await
        .unwrap();
    w.write_edge(edge, retracted, ValidTime::UNKNOWN, json!({}))
        .await;
    let model = Script::new();
    let pipe = pipeline(&model).with_community_min_changes(1000);
    refresh(&pipe, &w, SCOPE).await;
    let first = current(&w, SCOPE).await.remove(0);
    assert!(first.citations.iter().any(|c| c.episode == retracted));

    w.caller()
        .retract_episode(w.tenant, retracted)
        .await
        .unwrap();
    let version = w.current_edge_version(edge, now()).await;
    assert!(
        w.caller()
            .list_citations(w.tenant, version)
            .await
            .unwrap()
            .iter()
            .any(|c| c.episode == retracted),
        "the Edge's Version, kept current, still cites the retracted Episode"
    );

    let r = refresh(&pipe, &w, SCOPE).await;

    assert!(
        matches!(r.outcome_of(a[0]), Some(CommunityOutcome::Written(_))),
        "written whatever the minimum: {r:?}"
    );
    let held = current(&w, SCOPE).await;
    assert_eq!(held.len(), 1);
    assert_ne!(held[0].id, first.id);
    assert_eq!(held[0].lasting_id, first.lasting_id);
    assert!(
        held[0].citations.iter().all(|c| c.episode == ep),
        "{:?}",
        held[0].citations
    );
    let input = model.inputs().pop().unwrap();
    let summaries = input["summaries"].to_string();
    assert!(!summaries.contains("About a0, twice"), "{summaries}");
    assert!(summaries.contains("About a1"), "{summaries}");
}
