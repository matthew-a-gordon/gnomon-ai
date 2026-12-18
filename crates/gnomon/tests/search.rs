//! Seam 1, Search (ADR-0010, ADR-0014, ADR-0015, `0004_search.sql`), through
//! the Rust core's Store API against real Postgres: one call fusing the
//! vector, full-text and neighbourhood branches over Versions, Summaries and
//! Communities, each result with its rank in each branch, the two graph
//! signals counted over the rows the caller sees, and the per-query weights.
//! The adversarial cases live in sql_boundary.rs, and the no-residue test in
//! erase_episode.rs covers the new tables.

#![allow(clippy::unwrap_used)]

mod support;

use gnomon::{
    AsOf, CommunityId, DerivedCitation, EdgeId, EpisodeId, NewCommunity, NewSummary, NodeId, Scope,
    SearchHit, SearchRequest, SearchResult, SearchWeights, SummaryId, ValidTime, VersionId,
    Versioned,
};
use jiff::Timestamp;
use serde_json::json;
use support::erasure::{ALL_SCOPES, SCOPE, World, at};
use support::vectors::{Rng, embed_text};
use tokio_postgres::types::{ToSql, Type};

/// A valid-at instant after every `as_of_valid` the tests write.
fn now() -> Timestamp {
    at(2025, 1, 1)
}

fn current() -> AsOf {
    AsOf::current(now())
}

async fn search(w: &World, query: &SearchRequest<'_>, limit: i32) -> Vec<SearchResult> {
    w.caller().search(w.tenant, query, limit).await.unwrap()
}

/// A Node of Kind `account` in the worker's Scope with this name, written by
/// a new Episode.
async fn named(w: &World, name: &str) -> (NodeId, EpisodeId) {
    let e = w.episode(at(2024, 1, 1), None).await;
    let n = w
        .node("account", e, ValidTime::UNKNOWN, json!({ "name": name }))
        .await;
    (n, e)
}

async fn company(w: &World, name: &str) -> NodeId {
    let e = w.episode(at(2024, 1, 1), None).await;
    w.node("company", e, ValidTime::UNKNOWN, json!({ "name": name }))
        .await
}

/// The Version a Node holds now.
async fn version_of(w: &World, node: NodeId) -> gnomon::NodeVersion {
    w.read(node, now()).await.expect("the Node holds a Version")
}

async fn summary(w: &World, node: NodeId, content: &str, cites: &[EpisodeId]) -> SummaryId {
    w.caller()
        .write_summary(
            w.tenant,
            &NewSummary {
                scope: Scope::new(SCOPE),
                node,
                content: content.into(),
                as_of_valid: at(2024, 6, 1),
                citations: cites.iter().map(|e| DerivedCitation::of(*e)).collect(),
            },
        )
        .await
        .unwrap()
}

async fn community(
    w: &World,
    members: &[NodeId],
    content: &str,
    cites: &[EpisodeId],
) -> CommunityId {
    w.caller()
        .write_community(
            w.tenant,
            &NewCommunity {
                scope: Scope::new(SCOPE),
                replaces: vec![],
                inherits: None,
                members: members.to_vec(),
                content: content.into(),
                as_of_valid: at(2024, 6, 1),
                citations: cites.iter().map(|e| DerivedCitation::of(*e)).collect(),
            },
        )
        .await
        .unwrap()
}

fn find<'r>(results: &'r [SearchResult], hit: &SearchHit) -> Option<&'r SearchResult> {
    results.iter().find(|r| &r.hit == hit)
}

fn node_hit(version: VersionId, node: NodeId) -> SearchHit {
    SearchHit::Version {
        version,
        of: Versioned::Node(node),
    }
}

/// A signal's count and rank, to compare with: `SignalRank` is
/// non-exhaustive, so a test cannot build one.
fn counted(signal: gnomon::SignalRank) -> (i64, Option<i64>) {
    (signal.count, signal.rank)
}

#[tokio::test]
async fn one_search_returns_versions_summaries_and_communities_fused_with_each_branchs_rank() {
    let w = World::new().await;
    let mut rng = Rng::new(20);
    let centre = rng.unit();
    let (acme, e) = named(&w, "Acme widgets").await;
    let acme_version = version_of(&w, acme).await;
    let s = summary(&w, acme, "Acme sells widgets to schools.", &[e]).await;
    let c = community(&w, &[acme], "Makers of widgets around Acme.", &[e]).await;
    // A Node that matches neither the text nor the embedding.
    named(&w, "Bolt").await;

    let near = |rng: &mut Rng| rng.near(&centre, 0.05);
    let (va, vs, vc) = (near(&mut rng), near(&mut rng), near(&mut rng));
    for (text, v) in [
        ("Acme widgets", &va),
        ("Acme sells widgets to schools.", &vs),
        ("Makers of widgets around Acme.", &vc),
    ] {
        embed_text(&w, SCOPE, text, v).await.unwrap();
    }

    let query = SearchRequest::text("widgets", current()).with_embedding(&centre);
    let results = search(&w, &query, 10).await;

    let hits = [
        node_hit(acme_version.id, acme),
        SearchHit::Summary {
            summary: s,
            node: acme,
        },
        SearchHit::Community(c),
    ];
    assert_eq!(results.len(), 3, "{results:#?}");
    for hit in &hits {
        let r = find(&results, hit).unwrap_or_else(|| panic!("{hit:?} not in {results:#?}"));
        assert_eq!(r.scope, Scope::new(SCOPE));
        let vector = r.vector.expect("the vector branch ranks it");
        let full_text = r.full_text.expect("the full-text branch ranks it");
        assert!(vector.value >= 0.0 && vector.value < 0.1, "{r:?}");
        assert!(full_text.value > 0.0, "{r:?}");
        assert!((1..=3).contains(&vector.rank) && (1..=3).contains(&full_text.rank));
    }
    // The three ranks of each branch are 1, 2 and 3, and the fused order is
    // by score, from 1.
    let mut vector_ranks: Vec<i64> = results.iter().map(|r| r.vector.unwrap().rank).collect();
    vector_ranks.sort();
    assert_eq!(vector_ranks, [1, 2, 3]);
    let mut text_ranks: Vec<i64> = results.iter().map(|r| r.full_text.unwrap().rank).collect();
    text_ranks.sort();
    assert_eq!(text_ranks, [1, 2, 3]);
    assert_eq!(
        results.iter().map(|r| r.rank).collect::<Vec<_>>(),
        [1, 2, 3]
    );
    assert!(results.windows(2).all(|p| p[0].score >= p[1].score));
    // The Summary's text, "Acme sells widgets to schools.", is five words,
    // and the Version's searchable text, its name, two: BM25 puts the
    // shorter text holding the word first.
    let version = find(&results, &hits[0]).unwrap();
    let summary = find(&results, &hits[1]).unwrap();
    assert!(version.full_text.unwrap().value > summary.full_text.unwrap().value);
}

#[tokio::test]
async fn a_query_of_two_words_finds_a_version_a_summary_and_a_community_each_with_its_source() {
    // A query of more than one word is scored word by word and its results
    // checked at the As-of instants after, and each still names its source.
    let w = World::new().await;
    let (acme, e) = named(&w, "Acme widgets").await;
    let acme_version = version_of(&w, acme).await;
    let s = summary(&w, acme, "Acme sells widgets to schools.", &[e]).await;
    let c = community(&w, &[acme], "Makers of widgets around Acme.", &[e]).await;
    named(&w, "Bolt widgets").await;

    let results = search(&w, &SearchRequest::text("acme widgets", current()), 10).await;

    for hit in [
        node_hit(acme_version.id, acme),
        SearchHit::Summary {
            summary: s,
            node: acme,
        },
        SearchHit::Community(c),
    ] {
        let r = find(&results, &hit).unwrap_or_else(|| panic!("{hit:?} not in {results:#?}"));
        assert!(r.full_text.is_some(), "{r:?}");
    }
}

#[tokio::test]
async fn a_summary_or_community_is_found_only_when_its_recorded_time_holds_known_at_and_valid_at_is_on_or_after_as_of_valid()
 {
    let w = World::new().await;
    let (acme, e) = named(&w, "Acme").await;
    let old = summary(&w, acme, "Acme sells gadgets.", &[e]).await;
    let c = community(&w, &[acme], "The gadgets circle.", &[e]).await;
    let between = w
        .write(acme, e, ValidTime::UNKNOWN, json!({ "plan": "basic" }))
        .await;
    // Regenerating the Summary closes the old row (ADR-0015).
    let new = summary(&w, acme, "Acme sells gadgets and gizmos.", &[e]).await;

    let derived = |results: &[SearchResult]| -> Vec<SearchHit> {
        let mut hits: Vec<SearchHit> = results
            .iter()
            .map(|r| r.hit)
            .filter(|h| !matches!(h, SearchHit::Version { .. }))
            .collect();
        hits.sort_by_key(|h| format!("{h:?}"));
        hits
    };
    let at_instants = |as_of: AsOf| {
        let w = &w;
        async move { derived(&search(w, &SearchRequest::text("gadgets", as_of), 10).await) }
    };
    let s = |summary| SearchHit::Summary {
        summary,
        node: acme,
    };
    let mut expected_now = vec![s(new), SearchHit::Community(c)];
    expected_now.sort_by_key(|h| format!("{h:?}"));
    assert_eq!(
        at_instants(current()).await,
        expected_now,
        "the latest, now"
    );
    let mut expected_between = vec![s(old), SearchHit::Community(c)];
    expected_between.sort_by_key(|h| format!("{h:?}"));
    // `between` is the Recorded time of a write after the old Summary and
    // before the new one.
    assert_eq!(
        at_instants(AsOf::at(now(), between)).await,
        expected_between,
        "the old Summary at a known-at instant it held"
    );
    // At valid-at instants before the one they were written for, Search finds
    // neither, and at that instant both.
    assert_eq!(at_instants(AsOf::current(at(2024, 5, 31))).await, vec![]);
    assert_eq!(
        at_instants(AsOf::current(at(2024, 6, 1))).await,
        expected_now
    );
    // Before either was recorded, neither.
    assert_eq!(at_instants(AsOf::at(now(), at(2020, 1, 1))).await, vec![]);

    // The vector branch keeps the same rules. The old Summary's embedding,
    // stored after a regeneration closed it, carries its Recorded time.
    let mut rng = Rng::new(5);
    let v = rng.unit();
    for text in ["Acme sells gadgets.", "Acme sells gadgets and gizmos."] {
        embed_text(&w, SCOPE, text, &v).await.unwrap();
    }
    let by_vector = |as_of: AsOf| {
        let w = &w;
        let v = &v;
        async move {
            let results = search(w, &SearchRequest::text("", as_of).with_embedding(v), 10).await;
            results
                .iter()
                .filter(|r| r.vector.is_some())
                .map(|r| r.hit)
                .filter(|h| matches!(h, SearchHit::Summary { .. }))
                .collect::<Vec<_>>()
        }
    };
    assert_eq!(by_vector(current()).await, vec![s(new)]);
    assert_eq!(by_vector(AsOf::at(now(), between)).await, vec![s(old)]);
    assert_eq!(by_vector(AsOf::current(at(2024, 5, 31))).await, vec![]);
}

/// An Edge `owns` from `source` to `target`, written by a new Episode.
async fn owns(w: &World, source: NodeId, target: NodeId) -> EdgeId {
    let e = w.episode(at(2024, 1, 1), None).await;
    w.edge(source, target, e, ValidTime::UNKNOWN, json!({ "share": 1 }))
        .await
}

/// One more Episode citing Edge `edge`, a mention.
async fn mention_edge(w: &World, edge: EdgeId, share: i64) {
    let e = w.episode(at(2024, 2, 1), None).await;
    w.write_edge(edge, e, ValidTime::UNKNOWN, json!({ "share": share }))
        .await;
}

fn edges_of(results: &[SearchResult]) -> Vec<EdgeId> {
    let mut edges: Vec<EdgeId> = results
        .iter()
        .filter_map(|r| match r.hit {
            SearchHit::Version {
                of: Versioned::Edge(e),
                ..
            } => Some(e),
            _ => None,
        })
        .collect();
    edges.sort_by_key(|e| e.0);
    edges
}

fn sqlstate<T: std::fmt::Debug>(r: Result<T, gnomon::Error>) -> String {
    match r {
        Err(gnomon::Error::Database(e)) => e.code().map(str::to_owned).unwrap_or_default(),
        other => panic!("expected a database error, got {other:?}"),
    }
}

#[tokio::test]
async fn the_neighbourhood_keeps_the_fifty_most_mentioned_edges_per_node_to_its_depth_and_the_same_ones_each_time()
 {
    let w = World::new().await;
    let (hub, _) = named(&w, "Hub").await;
    let mut edges = vec![];
    let mut companies = vec![];
    for i in 0..60 {
        let c = company(&w, &format!("Company {i}")).await;
        companies.push(c);
        edges.push(owns(&w, hub, c).await);
    }
    // Five of the later Edges have more mentions than the rest, so they are
    // kept although 50 Edges have lower IDs.
    let boosted: Vec<EdgeId> = edges[55..].to_vec();
    for (i, e) in boosted.iter().enumerate() {
        mention_edge(&w, *e, 2 + i as i64).await;
    }
    // Beyond the first Company the hub owns, another account owns it too.
    let (far, _) = named(&w, "Far").await;
    let far_edge = owns(&w, far, companies[59]).await;

    let seeds = [hub];
    let query = SearchRequest::text("", current()).seeds(&seeds);
    let first = search(&w, &query, 300).await;
    let mut expected: Vec<EdgeId> = boosted.clone();
    expected.extend(edges[..45].iter().copied());
    expected.sort_by_key(|e| e.0);
    assert_eq!(
        edges_of(&first),
        expected,
        "the five most mentioned and the 45 lowest IDs"
    );
    // Every result came from the neighbourhood, at depth 1: the 50 Edges and
    // the 50 Companies at their other ends.
    assert_eq!(first.len(), 100);
    for r in &first {
        let n = r.neighbourhood.expect("the neighbourhood found it");
        assert_eq!(n.value, 1, "{r:?}");
        assert!(r.vector.is_none() && r.full_text.is_none());
    }
    assert!(!edges_of(&first).contains(&far_edge));
    // The same call follows the same Edges, in the same order.
    assert_eq!(search(&w, &query, 300).await, first);
    // Depth 1 is the default.
    assert_eq!(search(&w, &query.clone().depth(1), 300).await, first);

    // At depth 2 the neighbourhood goes on from each Company it reached, so
    // it reaches the other owner of the last Company, through an Edge at
    // depth 2.
    let deeper = search(&w, &query.clone().depth(2), 300).await;
    assert!(edges_of(&deeper).contains(&far_edge));
    let far_hit = deeper
        .iter()
        .find(
            |r| matches!(r.hit, SearchHit::Version { of: Versioned::Edge(e), .. } if e == far_edge),
        )
        .unwrap();
    assert_eq!(far_hit.neighbourhood.unwrap().value, 2);
    let far_node = deeper
        .iter()
        .find(|r| matches!(r.hit, SearchHit::Version { of: Versioned::Node(n), .. } if n == far))
        .expect("the other owner is reached");
    assert_eq!(far_node.neighbourhood.unwrap().value, 2);
    // The Edges the hub kept are still the same 50, at depth 1.
    for e in &expected {
        let r = deeper
            .iter()
            .find(|r| matches!(r.hit, SearchHit::Version { of: Versioned::Edge(x), .. } if x == *e))
            .unwrap();
        assert_eq!(r.neighbourhood.unwrap().value, 1);
    }

    // Seeded from the last Company, depth 1 reaches its two owners, and
    // depth 2 keeps the hub's 50 Edges again: the Edge back to the seed,
    // which depth 1 followed, and 49 more. The seed is not a result.
    let company_seed = [companies[59]];
    let from_company = search(
        &w,
        &SearchRequest::text("", current())
            .seeds(&company_seed)
            .depth(2),
        300,
    )
    .await;
    let mut expected_from_company = expected.clone();
    expected_from_company.push(far_edge);
    expected_from_company.sort_by_key(|e| e.0);
    assert_eq!(edges_of(&from_company), expected_from_company);
    assert!(!from_company.iter().any(
        |r| matches!(r.hit, SearchHit::Version { of: Versioned::Node(n), .. } if n == companies[59])
    ));
    let back = from_company
        .iter()
        .find(|r| matches!(r.hit, SearchHit::Version { of: Versioned::Edge(e), .. } if e == edges[59]))
        .unwrap();
    assert_eq!(back.neighbourhood.unwrap().value, 1);
    // At depth 2 from the hub, the hub is not a result either.
    assert!(
        !deeper.iter().any(
            |r| matches!(r.hit, SearchHit::Version { of: Versioned::Node(n), .. } if n == hub)
        )
    );

    // No other depth.
    for depth in [0, 3] {
        let r = w
            .caller()
            .search(w.tenant, &query.clone().depth(depth), 10)
            .await;
        assert_eq!(sqlstate(r), "22023", "depth {depth}");
    }
}

fn hits(results: &[SearchResult]) -> Vec<SearchHit> {
    results.iter().map(|r| r.hit).collect()
}

#[tokio::test]
async fn the_neighbourhood_follows_the_edges_that_hold_then_to_another_node_the_caller_sees() {
    // Bolt owns Acme, and owned Cog over 2020 alone, written later. Two
    // more Edges of the caller's Scope go nowhere it may follow: one to a
    // company of billing, and one from Bolt to itself.
    let w = World::new().await;
    let (bolt, e) = named(&w, "Bolt").await;
    let acme = company(&w, "Acme").await;
    let cog = company(&w, "Cog").await;
    let to_acme = owns(&w, bolt, acme).await;
    let before_cog = w
        .write(bolt, e, ValidTime::UNKNOWN, json!({ "plan": "basic" }))
        .await;
    let cog_episode = w.episode(at(2024, 2, 1), None).await;
    let to_cog = w
        .edge(
            bolt,
            cog,
            cog_episode,
            ValidTime::between(at(2020, 1, 1), at(2021, 1, 1)),
            json!({ "share": 1 }),
        )
        .await;
    let billing = w.episode_in("billing", at(2024, 1, 1), "an Episode").await;
    let hidden = w
        .node_in("billing", "company", billing, json!({ "name": "Hidden" }))
        .await;
    w.edge_in(SCOPE, bolt, hidden, e, json!({ "share": 2 }))
        .await;
    w.caller()
        .create_edge(
            &gnomon::NewEdge {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: gnomon::ROOT_EDGE_KIND.into(),
                source: bolt,
                target: bolt,
            },
            &gnomon::Patch::new(e, ValidTime::UNKNOWN, support::erasure::values(json!({}))),
        )
        .await
        .unwrap();
    let seeds = [bolt];
    let followed = async |as_of| {
        edges_of(&search(&w, &SearchRequest::text("", as_of).seeds(&seeds), 50).await)
    };
    let mut both = vec![to_acme, to_cog];
    both.sort_by_key(|e| e.0);

    // From the Edge's valid-from, and not at its valid-to or before.
    assert_eq!(followed(AsOf::current(at(2020, 6, 1))).await, both);
    assert_eq!(followed(AsOf::current(at(2020, 1, 1))).await, both);
    assert_eq!(followed(AsOf::current(at(2021, 1, 1))).await, vec![to_acme]);
    assert_eq!(followed(AsOf::current(at(2019, 6, 1))).await, vec![to_acme]);
    // From the instant it was recorded, and not from the instant its only
    // Episode's Retraction closed it.
    assert_eq!(
        followed(AsOf::at(at(2020, 6, 1), before_cog)).await,
        vec![to_acme]
    );
    let cog_recorded = w
        .caller()
        .read_edge(w.tenant, to_cog, AsOf::current(at(2020, 6, 1)))
        .await
        .unwrap()
        .expect("the Edge holds in 2020")
        .recorded_from;
    assert_eq!(followed(AsOf::at(at(2020, 6, 1), cog_recorded)).await, both);
    let retracted = w
        .caller()
        .retract_episode(w.tenant, cog_episode)
        .await
        .unwrap();
    assert_eq!(
        followed(AsOf::at(at(2020, 6, 1), retracted.recorded_at)).await,
        vec![to_acme]
    );
}

#[tokio::test]
async fn the_neighbourhood_ranks_by_depth_then_by_edges_reaching_and_counts_an_edge_once() {
    // The hub owns A and B, and Far owns A too, so from the hub at depth 2
    // A is reached by two Edges and every other result by one. Depth 2
    // goes on from A and B, and does not follow again the Edges depth 1
    // followed to them. Ties go to the lower ID, so to the one written
    // first.
    let w = World::new().await;
    let a = company(&w, "A").await;
    let b = company(&w, "B").await;
    let (hub, _) = named(&w, "Hub").await;
    let to_a = owns(&w, hub, a).await;
    let to_b = owns(&w, hub, b).await;
    let (far, _) = named(&w, "Far").await;
    let far_a = owns(&w, far, a).await;
    let edge_hit = async |edge| SearchHit::Version {
        version: w.current_edge_version(edge, now()).await,
        of: Versioned::Edge(edge),
    };
    let expected = vec![
        node_hit(version_of(&w, a).await.id, a),
        node_hit(version_of(&w, b).await.id, b),
        edge_hit(to_a).await,
        edge_hit(to_b).await,
        node_hit(version_of(&w, far).await.id, far),
        edge_hit(far_a).await,
    ];

    let seeds = [hub];
    let mut results = search(
        &w,
        &SearchRequest::text("", current()).seeds(&seeds).depth(2),
        20,
    )
    .await;

    results.sort_by_key(|r| r.neighbourhood.expect("the neighbourhood found it").rank);
    assert_eq!(hits(&results), expected);
}

#[tokio::test]
async fn the_neighbourhood_returns_a_node_it_reaches_only_while_the_node_holds() {
    // Bolt owns Dyn, which holds over 2020 alone, so the Edge is followed
    // at any instant and Dyn is a result only while it holds.
    let w = World::new().await;
    let (bolt, _) = named(&w, "Bolt").await;
    let dyn_episode = w.episode(at(2024, 1, 1), None).await;
    let dyn_node = w
        .node(
            "company",
            dyn_episode,
            ValidTime::between(at(2020, 1, 1), at(2021, 1, 1)),
            json!({ "name": "Dyn" }),
        )
        .await;
    let to_dyn = owns(&w, bolt, dyn_node).await;
    let seeds = [bolt];
    let reached = async |as_of| {
        let results = search(&w, &SearchRequest::text("", as_of).seeds(&seeds), 20).await;
        assert_eq!(edges_of(&results), vec![to_dyn], "{results:#?}");
        results.iter().any(
            |r| matches!(r.hit, SearchHit::Version { of: Versioned::Node(n), .. } if n == dyn_node),
        )
    };

    assert!(reached(AsOf::current(at(2020, 6, 1))).await);
    assert!(reached(AsOf::current(at(2020, 1, 1))).await);
    assert!(!reached(AsOf::current(at(2021, 1, 1))).await);
    assert!(!reached(AsOf::current(at(2019, 6, 1))).await);
    // A rename closes its Version and opens one, which it reaches from the
    // instant it was recorded.
    let renamed_at = w
        .write(
            dyn_node,
            dyn_episode,
            ValidTime::between(at(2020, 1, 1), at(2021, 1, 1)),
            json!({ "name": "Dyn Two" }),
        )
        .await;
    assert!(reached(AsOf::at(at(2020, 6, 1), renamed_at)).await);
    // Nor from the instant the Retraction of its only Episode closed it.
    let retracted = w
        .caller()
        .retract_episode(w.tenant, dyn_episode)
        .await
        .unwrap();
    assert!(
        reached(AsOf::at(
            at(2020, 6, 1),
            retracted.recorded_at - jiff::SignedDuration::from_micros(1)
        ))
        .await
    );
    assert!(!reached(AsOf::at(at(2020, 6, 1), retracted.recorded_at)).await);
}

#[tokio::test]
async fn a_result_the_neighbourhood_reaches_has_no_neighbourhood_rank_when_it_is_weighted_0() {
    // Acme is found by full text and reached from Ada, which owns it.
    let w = World::new().await;
    let (ada, _) = named(&w, "Ada").await;
    let acme = company(&w, "Acme").await;
    owns(&w, ada, acme).await;
    let hit = node_hit(version_of(&w, acme).await.id, acme);
    let seeds = [ada];
    let acme_with = async |weights| {
        let results = search(
            &w,
            &SearchRequest::text("acme", current())
                .seeds(&seeds)
                .weights(weights),
            10,
        )
        .await;
        find(&results, &hit)
            .cloned()
            .unwrap_or_else(|| panic!("Acme is not in {results:#?}"))
    };

    let reached = acme_with(SearchWeights::default()).await;
    assert!(reached.neighbourhood.is_some(), "{reached:?}");
    let unweighted = acme_with(SearchWeights {
        neighbourhood: 0.0,
        ..SearchWeights::default()
    })
    .await;
    assert!(unweighted.neighbourhood.is_none(), "{unweighted:?}");
}

#[tokio::test]
async fn with_no_seeds_named_only_a_node_version_hit_is_a_seed() {
    // Xeno owns Acme, and Xeno's Summary is all either branch finds, so no
    // Node Version is a hit and the neighbourhood has no seed.
    let w = World::new().await;
    let (xeno, e) = named(&w, "Xeno").await;
    let acme = company(&w, "Acme").await;
    owns(&w, xeno, acme).await;
    let content = "Sells widgets to schools.";
    let s = summary(&w, xeno, content, &[e]).await;
    let v = Rng::new(9).unit();
    embed_text(&w, SCOPE, content, &v).await.unwrap();

    for (branch, request) in [
        ("full text", SearchRequest::text("widgets", current())),
        (
            "vector",
            SearchRequest::text("", current()).with_embedding(&v),
        ),
    ] {
        let results = search(&w, &request, 20).await;
        assert_eq!(
            hits(&results),
            vec![SearchHit::Summary {
                summary: s,
                node: xeno
            }],
            "by {branch}"
        );
    }
}

#[tokio::test]
async fn with_no_seeds_named_an_edge_hit_takes_none_of_the_ten_places() {
    // Ten accounts named Widget each own a company. An Edge whose Sentence
    // says "widget" twice ranks above them all in each branch. It is no
    // seed, so the neighbourhood expands from all ten accounts.
    let w = World::new().await;
    let mut rng = Rng::new(10);
    let q = rng.unit();
    let mut owned = vec![];
    for i in 0..10 {
        let name = format!("Widget {i}");
        let (n, _) = named(&w, &name).await;
        embed_text(&w, SCOPE, &name, &rng.near(&q, 0.5))
            .await
            .unwrap();
        let c = company(&w, &format!("Company {i}")).await;
        owned.push(owns(&w, n, c).await);
    }
    let (other, _) = named(&w, "Other").await;
    let far = company(&w, "Far").await;
    let said = owns(&w, other, far).await;
    let sentence = "widget widget";
    w.store_sentence(w.current_edge_version(said, now()).await, sentence)
        .await;
    embed_text(&w, SCOPE, sentence, &q).await.unwrap();

    for (branch, request) in [
        ("full text", SearchRequest::text("widget", current())),
        (
            "vector",
            SearchRequest::text("", current()).with_embedding(&q),
        ),
    ] {
        let results = search(&w, &request, 100).await;
        let edges = edges_of(&results);
        for e in &owned {
            assert!(
                edges.contains(e),
                "by {branch}, {e:?} is not in {results:#?}"
            );
        }
    }
}

#[tokio::test]
async fn with_no_seeds_the_neighbourhood_expands_from_the_top_node_hits_of_the_other_branches() {
    let w = World::new().await;
    let (hub, _) = named(&w, "Hub").await;
    let c = company(&w, "Plain").await;
    let edge = owns(&w, hub, c).await;
    // A Node no branch finds, joined to a Node no branch finds.
    let (lone, _) = named(&w, "Lone").await;
    let d = company(&w, "Quiet").await;
    owns(&w, lone, d).await;

    let results = search(&w, &SearchRequest::text("hub", current()), 10).await;
    let hub_version = version_of(&w, hub).await.id;
    let plain_version = version_of(&w, c).await.id;
    let edge_version = w.current_edge_version(edge, now()).await;
    let mut found = hits(&results);
    found.sort_by_key(|h| format!("{h:?}"));
    let mut expected = vec![
        node_hit(hub_version, hub),
        node_hit(plain_version, c),
        SearchHit::Version {
            version: edge_version,
            of: Versioned::Edge(edge),
        },
    ];
    expected.sort_by_key(|h| format!("{h:?}"));
    assert_eq!(found, expected);
    let plain = find(&results, &node_hit(plain_version, c)).unwrap();
    assert!(plain.full_text.is_none() && plain.vector.is_none());
    assert_eq!(plain.neighbourhood.unwrap().value, 1);
    // The hub itself is a seed, not a neighbour.
    assert!(
        find(&results, &node_hit(hub_version, hub))
            .unwrap()
            .neighbourhood
            .is_none()
    );
}

#[tokio::test]
async fn graph_signals_never_add_a_candidate_the_branches_did_not_find() {
    let w = World::new().await;
    // A hub, much mentioned and much connected, that no branch finds.
    let (popular, e) = named(&w, "Popular").await;
    for i in 0..5 {
        let c = company(&w, &format!("Holding {i}")).await;
        let edge = owns(&w, popular, c).await;
        mention_edge(&w, edge, 9).await;
        let more = w.episode(at(2024, 3, 1), None).await;
        w.write(
            popular,
            more,
            ValidTime::UNKNOWN,
            json!({ "plan": format!("p{i}") }),
        )
        .await;
    }
    let _ = e;
    let (gizmo, _) = named(&w, "Gizmo").await;
    let gizmo_version = version_of(&w, gizmo).await.id;

    for (mentions, connectedness) in [(0.0, 0.0), (0.5, 0.5), (100.0, 100.0)] {
        let weights = SearchWeights {
            mentions,
            connectedness,
            ..SearchWeights::default()
        };
        let results = search(
            &w,
            &SearchRequest::text("gizmo", current()).weights(weights),
            10,
        )
        .await;
        assert_eq!(
            hits(&results),
            vec![node_hit(gizmo_version, gizmo)],
            "signal weights {mentions} and {connectedness}"
        );
    }
    // The hub is ranked by the signals once a branch finds it.
    let results = search(&w, &SearchRequest::text("popular gizmo", current()), 10).await;
    let popular_version = version_of(&w, popular).await.id;
    let p = find(&results, &node_hit(popular_version, popular)).unwrap();
    assert_eq!(p.mentions.count, 6, "its Episode and five more");
    assert_eq!(p.mentions.rank, Some(1));
    assert_eq!(p.connectedness.count, 5);
    assert_eq!(p.connectedness.rank, Some(1));
}

#[tokio::test]
async fn a_branch_weighted_0_adds_no_result_and_ranks_none() {
    // A is found by full text alone, B by vector alone, and C by both.
    let w = World::new().await;
    let mut rng = Rng::new(8);
    let v = rng.unit();
    let (a, _) = named(&w, "Sprocket").await;
    let (b, _) = named(&w, "Other").await;
    let (c, _) = named(&w, "Sprocket gear").await;
    embed_text(&w, SCOPE, "Other", &v).await.unwrap();
    embed_text(&w, SCOPE, "Sprocket gear", &rng.near(&v, 0.1))
        .await
        .unwrap();
    let hit = async |n| node_hit(version_of(&w, n).await.id, n);
    let (ha, hb, hc) = (hit(a).await, hit(b).await, hit(c).await);
    let sorted = |mut hits: Vec<SearchHit>| {
        hits.sort_by_key(|h| match h {
            SearchHit::Version { version, .. } => version.0,
            _ => unreachable!("only Node Versions are found"),
        });
        hits
    };
    let found = async |weights| {
        let results = search(
            &w,
            &SearchRequest::text("sprocket", current())
                .with_embedding(&v)
                .weights(weights),
            10,
        )
        .await;
        let c = find(&results, &hc).cloned().expect("C is found");
        (sorted(hits(&results)), c)
    };

    let (got, c) = found(SearchWeights {
        vector: 0.0,
        ..SearchWeights::default()
    })
    .await;
    assert_eq!(got, sorted(vec![ha, hc]));
    assert!(c.vector.is_none() && c.full_text.is_some(), "{c:?}");
    let (got, c) = found(SearchWeights {
        full_text: 0.0,
        ..SearchWeights::default()
    })
    .await;
    assert_eq!(got, sorted(vec![hb, hc]));
    assert!(c.full_text.is_none() && c.vector.is_some(), "{c:?}");
}

#[tokio::test]
async fn per_query_weights_move_the_fused_order_by_their_share_of_each_reciprocal_rank() {
    let w = World::new().await;
    let mut rng = Rng::new(7);
    let query_vector = rng.unit();
    // A is found by full text alone, and B by vector alone, each at rank 1.
    let (a, _) = named(&w, "Sprocket").await;
    let (b, _) = named(&w, "Other").await;
    let b_version = version_of(&w, b).await;
    embed_text(&w, SCOPE, "Other", &query_vector).await.unwrap();
    let a_version = version_of(&w, a).await.id;
    let order = |weights: SearchWeights| {
        let w = &w;
        let query_vector = &query_vector;
        async move {
            hits(
                &search(
                    w,
                    &SearchRequest::text("sprocket", current())
                        .with_embedding(query_vector)
                        .weights(weights),
                    10,
                )
                .await,
            )
        }
    };
    let (ha, hb) = (node_hit(a_version, a), node_hit(b_version.id, b));
    let by_id = if a_version.0 < b_version.id.0 {
        vec![ha, hb]
    } else {
        vec![hb, ha]
    };
    assert_eq!(
        order(SearchWeights::default()).await,
        by_id,
        "a tie goes to the lower ID"
    );
    let full_text = SearchWeights {
        full_text: 2.0,
        ..SearchWeights::default()
    };
    assert_eq!(order(full_text).await, vec![ha, hb]);
    let vector = SearchWeights {
        vector: 2.0,
        ..SearchWeights::default()
    };
    assert_eq!(order(vector).await, vec![hb, ha]);
    // A branch weighted 0 adds no result: B, which only the vector branch
    // finds, is gone.
    let no_vector = SearchWeights {
        vector: 0.0,
        ..SearchWeights::default()
    };
    assert_eq!(order(no_vector).await, vec![ha]);
    let results = search(
        &w,
        &SearchRequest::text("sprocket", current())
            .with_embedding(&query_vector)
            .weights(full_text),
        10,
    )
    .await;
    // The fused score is the weighted sum of 1 / (60 + rank) over the lists
    // that ranked it: A is first in full text at weight 2 and has one
    // mention, as B has, and no Edge.
    let first = &results[0];
    assert_eq!(first.mentions.rank, Some(1));
    assert!(
        (first.score - (2.0 / 61.0 + 0.5 / 61.0)).abs() < 1e-12,
        "{first:?}"
    );

    // Two Nodes the full-text branch ties, one more mentioned and one more
    // connected than the other.
    let (c, _) = named(&w, "Gear one").await;
    let (d, _) = named(&w, "Gear two").await;
    for share in ["x", "y"] {
        let e = w.episode(at(2024, 3, 1), None).await;
        w.write(d, e, ValidTime::UNKNOWN, json!({ "plan": share }))
            .await;
    }
    let (c_version, d_version) = (version_of(&w, c).await.id, version_of(&w, d).await.id);
    let gear = |weights: SearchWeights| {
        let w = &w;
        async move {
            hits(
                &search(
                    w,
                    &SearchRequest::text("gear", current()).weights(weights),
                    10,
                )
                .await,
            )
        }
    };
    let no_signals = SearchWeights {
        mentions: 0.0,
        connectedness: 0.0,
        ..SearchWeights::default()
    };
    let (hc, hd) = (node_hit(c_version, c), node_hit(d_version, d));
    assert!(c_version.0 < d_version.0, "C's Version is older");
    assert_eq!(gear(no_signals).await, vec![hc, hd]);
    // The full-text branch ranks the tie by Version ID, C first, and at the
    // signals' default weight that rank still decides.
    assert_eq!(gear(SearchWeights::default()).await, vec![hc, hd]);
    let mentions = SearchWeights {
        mentions: 2.0,
        connectedness: 0.0,
        ..SearchWeights::default()
    };
    assert_eq!(gear(mentions).await, vec![hd, hc], "D is more mentioned");
    // Now E, which ties with F as C with D, owns a Company, so it is the more
    // connected, and F the more mentioned.
    let (f, _) = named(&w, "Cog one").await;
    let (e, _) = named(&w, "Cog two").await;
    let co = company(&w, "Cogs Ltd").await;
    owns(&w, e, co).await;
    let (f_version, e_version) = (version_of(&w, f).await.id, version_of(&w, e).await.id);
    let cog = |weights: SearchWeights| {
        let w = &w;
        async move {
            hits(&search(w, &SearchRequest::text("cog", current()).weights(weights), 10).await)
                .into_iter()
                .filter(|h| matches!(h, SearchHit::Version { of: Versioned::Node(n), .. } if *n == e || *n == f))
                .collect::<Vec<_>>()
        }
    };
    let (he, hf) = (node_hit(e_version, e), node_hit(f_version, f));
    assert_eq!(cog(no_signals).await, vec![hf, he]);
    let connected = SearchWeights {
        mentions: 0.0,
        connectedness: 2.0,
        ..SearchWeights::default()
    };
    assert_eq!(cog(connected).await, vec![he, hf], "E is more connected");

    // A weight below 0 or not finite is refused.
    for bad in [-1.0, f64::NAN, f64::INFINITY] {
        let weights = SearchWeights {
            vector: bad,
            ..SearchWeights::default()
        };
        let r = w
            .caller()
            .search(
                w.tenant,
                &SearchRequest::text("gear", current()).weights(weights),
                10,
            )
            .await;
        assert_eq!(sqlstate(r), "22023", "weight {bad}");
    }
    let r = w
        .caller()
        .search(w.tenant, &SearchRequest::text("gear", current()), 0)
        .await;
    assert_eq!(sqlstate(r), "22023", "limit 0");
}

#[tokio::test]
async fn an_episode_edge_or_summary_in_a_scope_the_caller_cannot_see_changes_no_ranking() {
    let w = World::new().await;
    let hidden = "billing";
    let (x, ex) = named(&w, "Sprocket x").await;
    let (y, _) = named(&w, "Sprocket y").await;
    let co = company(&w, "Sprocket works").await;
    owns(&w, y, co).await;
    async fn only_support(w: &World) -> Vec<SearchResult> {
        w.seeing(&[SCOPE])
            .search(w.tenant, &SearchRequest::text("sprocket", current()), 20)
            .await
            .unwrap()
    }
    let before = only_support(&w).await;
    assert!(!before.is_empty());
    let _ = ex;

    // In the hidden Scope: Edges from X to Companies there, each cited by
    // more Episodes there, and a Summary of X there that says the query's
    // word.
    let mut hidden_episodes = vec![];
    for i in 0..3 {
        let e = w
            .episode_in(hidden, at(2024, 1, 1), "a hidden Episode")
            .await;
        hidden_episodes.push(e);
        let c = w
            .node_in(
                hidden,
                "company",
                e,
                json!({ "name": format!("Sprocket {i}") }),
            )
            .await;
        let edge = w.edge_in(hidden, x, c, e, json!({ "share": i })).await;
        for _ in 0..2 {
            let more = w.episode_in(hidden, at(2024, 2, 1), "another").await;
            w.seeing(ALL_SCOPES)
                .write_edge(
                    w.tenant,
                    edge,
                    &gnomon::Patch::new(
                        more,
                        ValidTime::UNKNOWN,
                        support::erasure::values(json!({ "share": 10 + i })),
                    ),
                )
                .await
                .unwrap();
        }
    }
    w.seeing(ALL_SCOPES)
        .write_summary(
            w.tenant,
            &NewSummary {
                scope: Scope::new(hidden),
                node: x,
                content: "Sprocket x, much discussed in billing.".into(),
                as_of_valid: at(2024, 6, 1),
                citations: hidden_episodes
                    .iter()
                    .map(|e| DerivedCitation::of(*e))
                    .collect(),
            },
        )
        .await
        .unwrap();

    // The caller of the visible Scope gets the same results, every score,
    // rank and count included.
    assert_eq!(only_support(&w).await, before);

    // A caller who sees both Scopes counts the hidden rows.
    let both = w
        .seeing(&[SCOPE, hidden])
        .search(w.tenant, &SearchRequest::text("sprocket", current()), 20)
        .await
        .unwrap();
    let x_version = version_of(&w, x).await.id;
    let seen = find(&both, &node_hit(x_version, x)).unwrap();
    assert_eq!(seen.connectedness.count, 3);
    let unseen = find(&before, &node_hit(x_version, x)).unwrap();
    assert_eq!(unseen.connectedness.count, 0);
    assert_ne!(both, before);
    assert!(
        both.iter()
            .any(|r| matches!(r.hit, SearchHit::Summary { node, .. } if node == x))
    );
}

#[tokio::test]
async fn a_retracted_episode_is_a_mention_only_at_a_known_at_before_its_retraction() {
    let w = World::new().await;
    let (a, e1) = named(&w, "Cog a").await;
    let e2 = w.episode(at(2024, 2, 1), None).await;
    w.write(a, e2, ValidTime::UNKNOWN, json!({ "plan": "basic" }))
        .await;
    // e3 states the name too, so A is still named "Cog a" once e1, which
    // named it first, is retracted.
    let e3 = w.episode(at(2024, 3, 1), None).await;
    let before_retraction = w
        .write(
            a,
            e3,
            ValidTime::UNKNOWN,
            json!({ "name": "Cog a", "plan": "pro" }),
        )
        .await;
    let mut retracted_at = before_retraction;
    for e in [e1, e2] {
        retracted_at = w
            .caller()
            .retract_episode(w.tenant, e)
            .await
            .unwrap()
            .recorded_at;
    }

    let mentions = |as_of: AsOf| {
        let w = &w;
        async move {
            let results = search(w, &SearchRequest::text("cog", as_of), 10).await;
            assert_eq!(results.len(), 1, "{results:#?}");
            results[0].mentions
        }
    };
    // Before the Retractions were recorded, all three Episodes mention A.
    assert_eq!(
        counted(mentions(AsOf::at(now(), before_retraction)).await),
        (3, Some(1))
    );
    // Now e1 and e2 are retracted, and only e3 mentions it, from the
    // instant the last Retraction was recorded.
    for as_of in [current(), AsOf::at(now(), retracted_at)] {
        assert_eq!(counted(mentions(as_of).await), (1, Some(1)));
    }
}

#[tokio::test]
async fn erasure_removes_the_search_rows_of_every_summary_and_community_it_removes_in_any_scope() {
    let w = World::new().await;
    let hidden = "billing";
    let (acme, e) = named(&w, "Acme").await;
    community(&w, &[acme], "The anvils circle.", &[e]).await;
    // A Summary of Acme in a Scope the worker cannot see.
    let he = w.episode_in(hidden, at(2024, 1, 1), "billing's").await;
    w.seeing(ALL_SCOPES)
        .write_summary(
            w.tenant,
            &NewSummary {
                scope: Scope::new(hidden),
                node: acme,
                content: "Acme buys anvils.".into(),
                as_of_valid: at(2024, 6, 1),
                citations: vec![DerivedCitation::of(he)],
            },
        )
        .await
        .unwrap();
    let mut rng = Rng::new(3);
    embed_text(&w, hidden, "Acme buys anvils.", &rng.unit())
        .await
        .unwrap();
    embed_text(&w, SCOPE, "The anvils circle.", &rng.unit())
        .await
        .unwrap();
    fn everyone(w: &World) -> gnomon::Caller<'_> {
        w.seeing(ALL_SCOPES)
    }
    let found = everyone(&w)
        .search(w.tenant, &SearchRequest::text("anvils", current()), 10)
        .await
        .unwrap();
    assert_eq!(found.len(), 2, "{found:#?}");

    // The worker of Acme's Scope erases Acme. Its Community and its Summary
    // in the hidden Scope go, with their token rows and embeddings.
    w.erase_node(acme).await;
    let admin = w.db.admin().await;
    for table in ["search_text", "search_token", "embedding"] {
        let n: i64 = admin
            .query_typed(&format!("select count(*) from gnomon.{table}"), &[])
            .await
            .unwrap()[0]
            .get(0);
        assert_eq!(
            n, 0,
            "gnomon.{table} keeps rows of what the Erasure removed"
        );
    }
    support::erasure::assert_search_counts_match_the_token_rows(&admin).await;
    assert!(
        everyone(&w)
            .search(w.tenant, &SearchRequest::text("anvils", current()), 10)
            .await
            .unwrap()
            .is_empty()
    );
}

#[tokio::test]
async fn the_neighbourhood_follows_a_same_as_edge_as_any_other_and_keeps_both_nodes() {
    let w = World::new().await;
    let (x, e) = named(&w, "Quill").await;
    let (y, _) = named(&w, "Feather").await;
    let edge = w
        .caller()
        .create_edge(
            &gnomon::NewEdge {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: "same_as".into(),
                source: x,
                target: y,
            },
            &gnomon::Patch::new(e, ValidTime::UNKNOWN, serde_json::Map::new()),
        )
        .await
        .unwrap()
        .0;
    let results = search(&w, &SearchRequest::text("quill", current()), 10).await;
    let (xv, yv) = (version_of(&w, x).await.id, version_of(&w, y).await.id);
    let mut found = hits(&results);
    found.sort_by_key(|h| format!("{h:?}"));
    let mut expected = vec![
        node_hit(xv, x),
        node_hit(yv, y),
        SearchHit::Version {
            version: w.current_edge_version(edge, now()).await,
            of: Versioned::Edge(edge),
        },
    ];
    expected.sort_by_key(|h| format!("{h:?}"));
    assert_eq!(found, expected, "the two Nodes stay two results (ADR-0012)");
    let feather = find(&results, &node_hit(yv, y)).unwrap();
    assert_eq!(feather.neighbourhood.unwrap().value, 1);
    assert!(feather.full_text.is_none());
}

#[tokio::test]
async fn mentions_count_the_citations_of_the_versions_valid_at_the_valid_at_instant() {
    let w = World::new().await;
    let (a, _) = named(&w, "Bolt").await;
    // A second Episode states a plan for 2020 alone, so only the Version of
    // 2020 cites it.
    let e2 = w.episode(at(2024, 2, 1), None).await;
    w.write(
        a,
        e2,
        ValidTime::between(at(2020, 1, 1), at(2021, 1, 1)),
        json!({ "plan": "trial" }),
    )
    .await;
    let mentions = |valid_at: Timestamp| {
        let w = &w;
        async move {
            let results =
                search(w, &SearchRequest::text("bolt", AsOf::current(valid_at)), 10).await;
            assert_eq!(results.len(), 1, "{results:#?}");
            results[0].mentions.count
        }
    };
    assert_eq!(mentions(at(2020, 6, 1)).await, 2);
    assert_eq!(mentions(now()).await, 1);
    // A Version holds from its valid-from, not at its valid-to, and not
    // before its valid-from.
    assert_eq!(mentions(at(2020, 1, 1)).await, 2);
    assert_eq!(mentions(at(2021, 1, 1)).await, 1);
    assert_eq!(mentions(at(2019, 6, 1)).await, 1);
}

#[tokio::test]
async fn an_edges_connectedness_counts_the_other_edges_of_its_nodes() {
    // Ada owns Acme and Bolt, so the Edge to Acme is joined to one other.
    let w = World::new().await;
    let (ada, _) = named(&w, "Ada").await;
    let acme = company(&w, "Acme").await;
    let bolt = company(&w, "Bolt").await;
    let to_acme = owns(&w, ada, acme).await;
    owns(&w, ada, bolt).await;
    // And an Edge that touches neither of its Nodes.
    let (dan, _) = named(&w, "Dan").await;
    let cog = company(&w, "Cog").await;
    owns(&w, dan, cog).await;
    w.store_sentence(
        w.current_edge_version(to_acme, now()).await,
        "Ada owns part of Acme",
    )
    .await;

    let results = search(&w, &SearchRequest::text("part", current()), 10).await;

    let edge = results
        .iter()
        .find(
            |r| matches!(r.hit, SearchHit::Version { of: Versioned::Edge(e), .. } if e == to_acme),
        )
        .unwrap_or_else(|| panic!("the Edge is not in {results:#?}"));
    assert_eq!(edge.connectedness.count, 1, "{edge:?}");
}

#[tokio::test]
async fn connectedness_counts_the_edges_that_hold_at_the_as_of_instants() {
    // Bolt owns Acme, and owned Cog over 2020 alone, written later.
    let w = World::new().await;
    let (bolt, _) = named(&w, "Bolt").await;
    let acme = company(&w, "Acme").await;
    let cog = company(&w, "Cog").await;
    owns(&w, bolt, acme).await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let before_cog = w
        .write(bolt, e, ValidTime::UNKNOWN, json!({ "plan": "basic" }))
        .await;
    let cog_episode = w.episode(at(2024, 2, 1), None).await;
    let to_cog = w
        .edge(
            bolt,
            cog,
            cog_episode,
            ValidTime::between(at(2020, 1, 1), at(2021, 1, 1)),
            json!({ "share": 1 }),
        )
        .await;
    let connectedness = async |as_of| {
        let results = search(&w, &SearchRequest::text("bolt", as_of), 10).await;
        let found: Vec<_> = results
            .iter()
            .filter(
                |r| matches!(r.hit, SearchHit::Version { of: Versioned::Node(n), .. } if n == bolt),
            )
            .collect();
        assert_eq!(found.len(), 1, "{results:#?}");
        found[0].connectedness.count
    };

    assert_eq!(connectedness(AsOf::current(at(2020, 6, 1))).await, 2);
    assert_eq!(connectedness(AsOf::current(at(2020, 1, 1))).await, 2);
    assert_eq!(connectedness(AsOf::current(at(2021, 1, 1))).await, 1);
    assert_eq!(connectedness(AsOf::current(at(2019, 6, 1))).await, 1);
    assert_eq!(connectedness(current()).await, 1);
    assert_eq!(connectedness(AsOf::at(at(2020, 6, 1), before_cog)).await, 1);
    // From the instant the Edge to Cog was recorded, and not from the
    // instant its only Episode's Retraction closed it.
    let cog_recorded = w
        .caller()
        .read_edge(w.tenant, to_cog, AsOf::current(at(2020, 6, 1)))
        .await
        .unwrap()
        .expect("the Edge holds in 2020")
        .recorded_from;
    assert_eq!(
        connectedness(AsOf::at(at(2020, 6, 1), cog_recorded)).await,
        2
    );
    let retracted = w
        .caller()
        .retract_episode(w.tenant, cog_episode)
        .await
        .unwrap();
    assert_eq!(retracted.retracted.len(), 1, "{retracted:?}");
    assert_eq!(
        connectedness(AsOf::at(at(2020, 6, 1), retracted.recorded_at)).await,
        1
    );
}

#[tokio::test]
async fn connectedness_counts_only_the_edges_whose_nodes_the_caller_sees() {
    // Bolt owns Acme. Edges of the caller's Scope also join Bolt to a
    // company of billing and an account of billing to Acme, so each has one
    // Edge whose other end the caller cannot see.
    let w = World::new().await;
    let (bolt, e) = named(&w, "Bolt").await;
    let acme = company(&w, "Acme").await;
    owns(&w, bolt, acme).await;
    let billing = w.episode_in("billing", at(2024, 1, 1), "an Episode").await;
    let hidden_company = w
        .node_in("billing", "company", billing, json!({ "name": "Hidden" }))
        .await;
    let hidden_account = w
        .node_in("billing", "account", billing, json!({ "name": "Hidden" }))
        .await;
    w.edge_in(SCOPE, bolt, hidden_company, e, json!({ "share": 1 }))
        .await;
    w.edge_in(SCOPE, hidden_account, acme, e, json!({ "share": 2 }))
        .await;

    let results = search(&w, &SearchRequest::text("bolt acme", current()), 10).await;

    for node in [bolt, acme] {
        let found = find(&results, &node_hit(version_of(&w, node).await.id, node))
            .unwrap_or_else(|| panic!("{node:?} is not in {results:#?}"));
        assert_eq!(found.connectedness.count, 1, "{found:?}");
    }
}

#[tokio::test]
async fn a_communitys_connectedness_counts_the_edges_of_the_nodes_it_holds() {
    // The Community found holds Acme, which one Edge joins. Another
    // Community holds Cog and Eve, which two more Edges join.
    let w = World::new().await;
    let (ada, e) = named(&w, "Ada").await;
    let (bob, _) = named(&w, "Bob").await;
    let (dan, _) = named(&w, "Dan").await;
    let acme = company(&w, "Acme").await;
    let cog = company(&w, "Cog").await;
    let eve = company(&w, "Eve").await;
    for (from, to) in [(ada, acme), (bob, cog), (dan, eve)] {
        owns(&w, from, to).await;
    }
    let found = community(&w, &[acme], "Makers of widgets near Acme.", &[e]).await;
    community(&w, &[cog, eve], "Traders of gizmos.", &[e]).await;

    let results = search(&w, &SearchRequest::text("widgets", current()), 10).await;

    assert_eq!(hits(&results), vec![SearchHit::Community(found)]);
    assert_eq!(results[0].connectedness.count, 1);
}

#[tokio::test]
async fn a_result_no_episode_mentions_has_no_mentions_rank() {
    // Two Summaries, each citing an Episode, and the second's Episode
    // retracted, so no Episode mentions it.
    let w = World::new().await;
    let (acme, e) = named(&w, "Acme").await;
    let (bolt, _) = named(&w, "Bolt").await;
    let retracted = w.episode(at(2024, 2, 1), None).await;
    let cited = summary(&w, acme, "Acme sells widgets.", &[e]).await;
    let uncited = summary(&w, bolt, "Bolt sells widgets.", &[retracted]).await;
    w.caller()
        .retract_episode(w.tenant, retracted)
        .await
        .unwrap();

    let results = search(&w, &SearchRequest::text("widgets", current()), 10).await;

    let mentions = |summary, node| {
        find(&results, &SearchHit::Summary { summary, node })
            .unwrap_or_else(|| panic!("{summary:?} is not in {results:#?}"))
            .mentions
    };
    assert_eq!(counted(mentions(cited, acme)), (1, Some(1)));
    assert_eq!(counted(mentions(uncited, bolt)), (0, None));
}

#[tokio::test]
async fn a_citation_is_a_mention_from_the_instant_it_was_recorded() {
    // A second Episode, recorded first, then restates the name, which adds
    // its Citation to the Version the first wrote.
    let w = World::new().await;
    let (a, _) = named(&w, "Bolt").await;
    let e2 = w.episode(at(2024, 2, 1), None).await;
    let restated_at = w
        .write(a, e2, ValidTime::UNKNOWN, json!({ "name": "Bolt" }))
        .await;
    let mentions = async |as_of| {
        let results = search(&w, &SearchRequest::text("bolt", as_of), 10).await;
        assert_eq!(results.len(), 1, "{results:#?}");
        results[0].mentions.count
    };

    let before = restated_at - jiff::SignedDuration::from_micros(1);
    assert_eq!(mentions(AsOf::at(now(), before)).await, 1);
    assert_eq!(mentions(AsOf::at(now(), restated_at)).await, 2);
}

#[tokio::test]
async fn an_episode_is_a_mention_at_the_instant_it_was_recorded() {
    // The Episode and the Node it states are recorded in one transaction,
    // so at one instant.
    let w = World::new().await;
    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    let e = tx
        .record_episode(&gnomon::NewEpisode {
            tenant: Some(w.tenant),
            scope: Scope::new(SCOPE),
            content: "an Episode".into(),
            reference_time: at(2024, 1, 1),
            authority: None,
        })
        .await
        .unwrap();
    let (a, _) = tx
        .create_node(
            &gnomon::NewNode {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: "account".into(),
            },
            &gnomon::Patch::new(
                e,
                ValidTime::UNKNOWN,
                support::erasure::values(json!({ "name": "Bolt" })),
            ),
        )
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let recorded = version_of(&w, a).await.recorded_from;

    let results = search(
        &w,
        &SearchRequest::text("bolt", AsOf::at(now(), recorded)),
        10,
    )
    .await;

    assert_eq!(results.len(), 1, "{results:#?}");
    assert_eq!(results[0].mentions.count, 1);
}

#[tokio::test]
async fn a_summarys_or_communitys_mentions_count_its_own_citations() {
    // Two Summaries and two Communities, each pair citing different
    // Episodes: two for the first of each, one for the second.
    let w = World::new().await;
    let (acme, e1) = named(&w, "Acme").await;
    let (bolt, e3) = named(&w, "Bolt").await;
    let e2 = w.episode(at(2024, 2, 1), None).await;
    let s1 = summary(&w, acme, "Acme sells widgets.", &[e1, e2]).await;
    let s2 = summary(&w, bolt, "Bolt sells widgets.", &[e3]).await;
    let c1 = community(&w, &[acme], "Makers of widgets near Acme.", &[e1, e2]).await;
    let c2 = community(&w, &[bolt], "Makers of widgets near Bolt.", &[e3]).await;

    let results = search(&w, &SearchRequest::text("widgets", current()), 10).await;

    let mentions = |hit: SearchHit| {
        find(&results, &hit)
            .unwrap_or_else(|| panic!("{hit:?} not in {results:#?}"))
            .mentions
            .count
    };
    let s = |summary, node| SearchHit::Summary { summary, node };
    assert_eq!(mentions(s(s1, acme)), 2);
    assert_eq!(mentions(s(s2, bolt)), 1);
    assert_eq!(mentions(SearchHit::Community(c1)), 2);
    assert_eq!(mentions(SearchHit::Community(c2)), 1);
}

#[tokio::test]
async fn an_edges_mentions_count_the_citations_of_its_versions_valid_and_recorded_then() {
    let w = World::new().await;
    let (ada, _) = named(&w, "Ada").await;
    let acme = company(&w, "Acme").await;
    let e1 = w.episode(at(2024, 1, 1), None).await;
    let owns = w
        .edge(ada, acme, e1, ValidTime::UNKNOWN, json!({ "share": 1 }))
        .await;
    let read = async |valid_at| {
        w.caller()
            .read_edge(w.tenant, owns, AsOf::current(valid_at))
            .await
            .unwrap()
            .expect("the Edge holds")
    };
    let sentence = "Ada owns part of Acme";
    let first = read(now()).await;
    w.store_sentence(first.id, sentence).await;
    // A second Episode states a share for 2020 alone, so only the Version of
    // 2020 cites it.
    let e2 = w.episode(at(2024, 2, 1), None).await;
    w.write_edge(
        owns,
        e2,
        ValidTime::between(at(2020, 1, 1), at(2021, 1, 1)),
        json!({ "share": 2 }),
    )
    .await;
    for valid_at in [at(2019, 6, 1), at(2020, 6, 1), now()] {
        w.store_sentence(read(valid_at).await.id, sentence).await;
    }
    let mentions = async |as_of| {
        let results = search(&w, &SearchRequest::text("owns", as_of), 10).await;
        let found: Vec<_> = results
            .iter()
            .filter(
                |r| matches!(r.hit, SearchHit::Version { of: Versioned::Edge(e), .. } if e == owns),
            )
            .collect();
        assert_eq!(found.len(), 1, "{results:#?}");
        found[0].mentions.count
    };

    // The Version of 2020 carries the first Episode's Citations too.
    assert_eq!(mentions(AsOf::current(at(2020, 6, 1))).await, 2);
    // A Version holds from its valid-from, not at its valid-to, and not
    // before its valid-from.
    assert_eq!(mentions(AsOf::current(at(2020, 1, 1))).await, 2);
    assert_eq!(mentions(AsOf::current(at(2021, 1, 1))).await, 1);
    assert_eq!(mentions(AsOf::current(at(2019, 6, 1))).await, 1);
    // A Version counts at a known-at from its recorded-from on.
    assert_eq!(mentions(AsOf::at(now(), first.recorded_from)).await, 1);
}

#[tokio::test]
async fn a_search_at_the_largest_timestamp_finds_the_open_version_summary_and_community() {
    // Raw SQL can send a valid-at of `infinity`, which Search refuses (#135,
    // sql_boundary.rs). No `Timestamp` holds it: the largest one is a finite
    // instant, so Search behaves there as at any other.
    let w = World::new().await;
    let (acme, e) = named(&w, "Acme gadgets").await;
    let acme_version = version_of(&w, acme).await;
    let s = summary(&w, acme, "Acme sells gadgets.", &[e]).await;
    let c = community(&w, &[acme], "The gadgets circle.", &[e]).await;
    let at_valid = |t: Timestamp| {
        let w = &w;
        async move {
            w.caller()
                .search(
                    w.tenant,
                    &SearchRequest::text("gadgets", AsOf::current(t)),
                    10,
                )
                .await
        }
    };

    let mut hits: Vec<SearchHit> = at_valid(Timestamp::MAX)
        .await
        .unwrap()
        .iter()
        .map(|r| r.hit)
        .collect();
    hits.sort_by_key(|h| format!("{h:?}"));
    let mut expected = vec![
        node_hit(acme_version.id, acme),
        SearchHit::Summary {
            summary: s,
            node: acme,
        },
        SearchHit::Community(c),
    ];
    expected.sort_by_key(|h| format!("{h:?}"));
    assert_eq!(hits, expected, "at {}", Timestamp::MAX);
}

#[tokio::test]
async fn a_search_at_the_smallest_timestamp_is_refused_by_postgres_before_search_runs() {
    // The smallest `Timestamp`, in 10000 BC, is before the first instant a
    // `timestamptz` holds, so Postgres refuses the parameter with 22008.
    let w = World::new().await;
    let r = w
        .caller()
        .search(
            w.tenant,
            &SearchRequest::text("gadgets", AsOf::current(Timestamp::MIN)),
            10,
        )
        .await;
    assert_eq!(sqlstate(r), "22008");
}

#[tokio::test]
async fn search_texts_read_each_version_s_node_or_edge_by_key() {
    // The search texts of 3 Node Versions and an Edge Version, among the
    // Versions of 60 Nodes and 120 Edges, read each Version's Node or Edge by
    // one probe of its key: no other Node or Edge, at the default settings
    // and with nested loops off. With plain joins they read 65 Nodes and 360
    // Edges (#224).
    search_texts_read_by_key(support::graph_plans::RunAs::Worker).await;
}

#[tokio::test]
async fn search_texts_read_each_version_s_node_or_edge_by_key_outside_row_level_security() {
    // The operator's own writes run the search index trigger outside
    // row-level security, as the texts fixture's load of 61,000 texts does.
    // There no policy repeats the Tenant, and only the function's own Tenant
    // terms let it probe each key; without one it reads every Node or Edge
    // for each Version.
    search_texts_read_by_key(support::graph_plans::RunAs::Operator).await;
}

#[tokio::test]
async fn search_texts_read_each_edge_version_s_sentence_by_key() {
    // Beside the 60 Nodes and 120 Edges, 1,000 Edges with a Sentence each,
    // and Edge 37 has one too. The search texts of 3 Node Versions and Edge
    // 37's Version probe `sentence` once for each Version and find Edge 37's
    // alone, for a caller and for the operator, whose writes run the search
    // index trigger outside row-level security. With no policy and no Tenant
    // term the lookup reads every Sentence.
    use support::graph_plans::{PlanScope, RunAs, assert_reads_as};
    use tokio_postgres::types::Type;
    let (w, scope) = PlanScope::load().await;
    support::texts::load_edges_with_sentences(&w.db, w.tenant, support::erasure::SCOPE, 1_000)
        .await;
    let edge = w.versions_of(&[scope.edges[37].0]).await[0];
    w.store_sentence_in(support::erasure::SCOPE, edge, "edge 37")
        .await;
    let mut versions = w
        .versions_of(&[
            scope.accounts[3].0,
            scope.companies[7].0,
            scope.companies[20].0,
        ])
        .await;
    versions.push(edge);
    for who in [RunAs::Worker, RunAs::Operator] {
        assert_reads_as(
            &w,
            who,
            "gnomon.sentence",
            "select count(*) from gnomon.search_texts($1, 'version', $2)",
            &[(&w.tenant.0, Type::UUID), (&versions, Type::UUID_ARRAY)],
            4,
            (0, 4, 1, 1),
            &format!("the search texts of 3 Node Versions and an Edge Version, as {who:?}"),
        )
        .await;
    }
}

async fn search_texts_read_by_key(who: support::graph_plans::RunAs) {
    use support::graph_plans::{PlanScope, assert_reads_as};
    use tokio_postgres::types::Type;
    let (w, scope) = PlanScope::load().await;
    let mut versions = w
        .versions_of(&[
            scope.accounts[3].0,
            scope.companies[7].0,
            scope.companies[20].0,
        ])
        .await;
    versions.push(w.versions_of(&[scope.edges[37].0]).await[0]);
    // A probe of `sentence` for each Version; only the Edge Version could
    // have one, and it has none.
    for (table, expected) in [
        ("gnomon.node", (0, 3, 3, 3)),
        ("gnomon.edge", (0, 1, 1, 1)),
        ("gnomon.sentence", (0, 4, 0, 0)),
    ] {
        assert_reads_as(
            &w,
            who,
            table,
            "select count(*) from gnomon.search_texts($1, 'version', $2)",
            &[(&w.tenant.0, Type::UUID), (&versions, Type::UUID_ARRAY)],
            4,
            expected,
            &format!("the search texts of 3 Node Versions and an Edge Version, as {who:?}"),
        )
        .await;
    }
}

#[tokio::test]
async fn the_plan_scope_keeps_autovacuum_off_the_citations_it_loads() {
    // A plan test asserts the reads of Citations, and with statistics on them
    // a sequential scan of their few pages costs less than the keyed reads
    // (#332, #358). Autovacuum analyzes them only in some runs, so the setting
    // is what is checked.
    use support::graph_plans::PlanScope;
    let (w, _) = PlanScope::load().await;
    let off: bool =
        w.db.admin()
            .await
            .query_one(
                "select coalesce(reloptions @> '{autovacuum_enabled=off}', false) \
             from pg_class where oid = 'gnomon.citation'::regclass",
                &[],
            )
            .await
            .unwrap()
            .get(0);
    assert!(
        off,
        "PlanScope::load left autovacuum on for gnomon.citation"
    );
}

#[tokio::test]
async fn the_neighbourhood_branch_reads_each_node_edge_and_version_it_reaches_by_key() {
    // From account 3 to depth 2 the branch follows its 4 Edges to companies 3
    // to 6, then the 12 other Edges to those companies, from accounts 0 to 6.
    // It returns the 16 Edge Versions and the 10 Node Versions, and reads by
    // key at the default settings and with nested loops off:
    //
    // - `node`: once for the seed, once for each Edge's neighbour at each
    //   depth, 4 and 16, and once for each of the 10 Nodes it reaches, to
    //   read its Version: 31 probes of one index entry each. With plain joins
    //   and checks it read 190 (#224).
    // - `edge`: a probe of `edge_source` and one of `edge_target` for each
    //   Node it expands from, the seed and then the 4 companies: 10 probes,
    //   finding the 4 Edges of account 3 and then the 16 Edges of the
    //   companies, 20 index entries. With plain joins it read every Edge of
    //   the Scope at each depth, 480 index entries at the default settings
    //   and 88 with nested loops off (#262).
    // - `version`: one probe for each Edge's Version at each depth, 4 and 16,
    //   and one for each of the 10 Nodes' Versions, 30 in all. The branch
    //   also calls `search_mentions` at each depth to rank the Edges, which
    //   probes the Version of each Edge it is passed, 4 and then 16: 50
    //   probes of one index entry each. While `search_mentions` read the
    //   Version of each of the Tenant's 180 Citations at each call, the
    //   branch made 750 probes at the default settings, and 32 scans of 390
    //   index entries with nested loops off (#332). Reading each Edge's
    //   Version by the Tenant alone took 3,600 index entries for the 20
    //   probes of the Edges followed (#262).
    //
    // The plans hold only while the tables have no statistics, as
    // `PlanScope` says. The test reads all three tables in one call at each
    // setting.
    use support::graph_plans::{PlanScope, reltuples};
    use support::texts::{PLAN_SETTINGS, reads};
    use tokio_postgres::types::Type;
    let (w, scope) = PlanScope::load().await;
    let tables = ["gnomon.node", "gnomon.edge", "gnomon.version"];
    let seeds = vec![scope.accounts[3].0];
    // For each table, as (sequential scans, index scans, index entries, rows
    // fetched): at the default settings, then with nested loops off.
    let expected = [
        [(0, 31, 31, 31), (0, 10, 20, 20), (0, 50, 50, 50)],
        [(0, 31, 31, 31), (0, 10, 20, 20), (0, 50, 50, 50)],
    ];
    let mut client = w.db.login().await;
    for (setting, expected) in PLAN_SETTINGS.into_iter().zip(expected) {
        let tx = w.raw(&mut client).await;
        if !setting.is_empty() {
            tx.batch_execute(setting).await.unwrap();
        }
        let mut before = vec![];
        for table in tables {
            before.push(reads(&tx, table).await);
        }
        let count: i64 = tx
            .query_typed(
                "select count(*) from gnomon.search_neighbourhood($1, $2, 2, now(), null, 50)",
                &[(&w.tenant.0, Type::UUID), (&seeds, Type::UUID_ARRAY)],
            )
            .await
            .unwrap()[0]
            .get(0);
        assert_eq!(
            count, 26,
            "with {setting:?}, the neighbourhood of account 3 to depth 2"
        );
        for ((table, before), expected) in tables.into_iter().zip(before).zip(expected) {
            let r = reads(&tx, table).await - before;
            let read = (
                r.sequential_scans,
                r.index_scans,
                r.index_entries,
                r.rows_fetched,
            );
            if read != expected {
                let reltuples = reltuples(&w).await;
                assert_eq!(
                    read, expected,
                    "with {setting:?}, the neighbourhood of account 3 to depth 2 read {table} by \
                     {r:?}; the Scope holds 60 Nodes, 120 Edges and 180 Versions, and the tables \
                     have reltuples {reltuples:?}, where -1 means no statistics"
                );
            }
        }
        tx.rollback().await.unwrap();
    }
}

#[tokio::test]
async fn mentions_read_each_thing_s_version_and_citation_by_key() {
    // The mentions of 3 Nodes and 2 Edges probe `version` once by each
    // thing's key, then `citation` once by that Version's key: 5 index scans
    // of one entry each, at the default settings and with nested loops off,
    // and no Version or Citation of another thing. Each Node and Edge of the
    // Scope has one Version with one Citation. With plain joins it read all
    // 180 Citations of the Tenant in each of its Node and Edge parts, and
    // probed the Version of each (#332).
    use support::graph_plans::{PlanScope, assert_reads};
    use tokio_postgres::types::Type;
    let (w, scope) = PlanScope::load().await;
    let ids = vec![
        scope.accounts[3].0,
        scope.companies[7].0,
        scope.companies[20].0,
        scope.edges[0].0,
        scope.edges[37].0,
    ];
    let kinds = vec!["node", "node", "node", "edge", "edge"];
    let scopes = vec![support::erasure::SCOPE; 5];
    for table in ["gnomon.version", "gnomon.citation"] {
        assert_reads(
            &w,
            table,
            "select count(*) from gnomon.search_mentions($1, $2, $3, $2, $4, now(), null)",
            &[
                (&w.tenant.0, Type::UUID),
                (&ids, Type::UUID_ARRAY),
                (&kinds, Type::TEXT_ARRAY),
                (&scopes, Type::TEXT_ARRAY),
            ],
            5,
            (0, 5, 5, 5),
            "the mentions of 3 Nodes and 2 Edges",
        )
        .await;
    }
}

#[tokio::test]
async fn a_thing_named_as_the_other_kind_has_no_mentions() {
    // `search_mentions` reads a Node's Versions by `node_id` and an Edge's by
    // `edge_id`, beside the `versioned_id` it probes them by. So a Node's ID
    // named as an Edge's, or an Edge's as a Node's, finds no Citation.
    use support::graph_plans::PlanScope;
    use tokio_postgres::types::Type;
    let (w, scope) = PlanScope::load().await;
    let ids = vec![scope.accounts[3].0, scope.edges[0].0];
    let scopes = vec![support::erasure::SCOPE; 2];
    let mut client = w.db.login().await;
    let tx = w.raw(&mut client).await;
    for (kinds, found) in [(vec!["node", "edge"], 2), (vec!["edge", "node"], 0)] {
        let count: i64 = tx
            .query_typed(
                "select count(*) from gnomon.search_mentions($1, $2, $3, $2, $4, now(), null)",
                &[
                    (&w.tenant.0, Type::UUID),
                    (&ids, Type::UUID_ARRAY),
                    (&kinds, Type::TEXT_ARRAY),
                    (&scopes, Type::TEXT_ARRAY),
                ],
            )
            .await
            .unwrap()[0]
            .get(0);
        assert_eq!(count, found, "a Node and an Edge named as {kinds:?}");
    }
}

#[tokio::test]
async fn connectedness_reads_each_edge_s_endpoints_by_key() {
    // The connectedness of account 3 and companies 7 and 20 counts the 4
    // Edges of each, 12 in all, at the default settings and with nested loops
    // off:
    // - `edge`: one probe of `edge_source` and one of `edge_target` for each
    //   of the 3 Nodes, 6 index scans, reading one index entry for each Edge
    //   from the end it is reached from: account 3 is the source of 4 and
    //   each company the target of 4, so 12. With plain joins it read all 120
    //   Edges of the Scope once from each end, 240 (#263).
    // - `version`: one probe by the Edge's key for each of the 12 Edges,
    //   reading its one Version: 12. With the check as a semi-join it read
    //   all 180 Versions of the Scope, once for each Edge at the default
    //   settings (2,160) and once with nested loops off (180) (#263).
    // - `node`: one probe by key for each endpoint of each Edge, 24, and no
    //   other Node. With plain checks it read 317 (#224).
    use support::graph_plans::{PlanScope, assert_reads};
    use tokio_postgres::types::Type;
    let (w, scope) = PlanScope::load().await;
    let nodes = vec![
        scope.accounts[3].0,
        scope.companies[7].0,
        scope.companies[20].0,
    ];
    let skips: Vec<Option<uuid::Uuid>> = vec![None; 3];
    for (table, expected) in [
        ("gnomon.edge", (0, 6, 12, 12)),
        ("gnomon.version", (0, 12, 12, 12)),
        ("gnomon.node", (0, 24, 24, 24)),
    ] {
        assert_reads(
            &w,
            table,
            "select count(*) from gnomon.search_connectedness($1, $2, $2, $3, now(), null)",
            &[
                (&w.tenant.0, Type::UUID),
                (&nodes, Type::UUID_ARRAY),
                (&skips, Type::UUID_ARRAY),
            ],
            3,
            expected,
            "the connectedness of 3 Nodes",
        )
        .await;
    }
}

// ---- an Edge with a Node the caller cannot see (#540, ADR-0057) ----

/// Three Edges of the caller's Scope with a Sentence each. Two of them join
/// a Node of billing, which the caller cannot see, one as source and one as
/// target. Their Sentence is the shorter one, so each of the two ranks above
/// the Edge the caller sees both Nodes of. Returns that Edge's Version.
async fn edges_with_a_hidden_node(w: &World) -> VersionId {
    let (bolt, _) = named(w, "Bolt").await;
    let acme = company(w, "Acme").await;
    let billing = w.episode_in("billing", at(2024, 1, 1), "an Episode").await;
    let hidden_account = w
        .node_in("billing", "account", billing, json!({ "name": "Hidden" }))
        .await;
    let hidden_company = w
        .node_in("billing", "company", billing, json!({ "name": "Unseen" }))
        .await;
    let short = "kiwi mango papaya quince common";
    sentence_edge(w, bolt, hidden_company, short).await;
    sentence_edge(w, hidden_account, acme, short).await;
    sentence_edge(w, bolt, acme, &format!("{short} and several more words")).await
}

/// An Edge of the caller's Scope with this Sentence, and its Version.
async fn sentence_edge(w: &World, source: NodeId, target: NodeId, sentence: &str) -> VersionId {
    let e = w.episode(at(2024, 1, 1), None).await;
    let edge = w.edge_in(SCOPE, source, target, e, json!({})).await;
    let version = w
        .seeing(support::erasure::ALL_SCOPES)
        .read_edge(w.tenant, edge, current())
        .await
        .unwrap()
        .expect("the Edge holds")
        .id;
    w.store_sentence(version, sentence).await;
    version
}

/// The Versions one branch function returns to the worker, best first.
async fn branch(w: &World, call: &str, params: &[(&(dyn ToSql + Sync), Type)]) -> Vec<VersionId> {
    let mut client = w.db.login().await;
    let tx = w.raw(&mut client).await;
    let found = tx
        .query_typed(&format!("select id from gnomon.{call}"), params)
        .await
        .unwrap()
        .iter()
        .map(|r| VersionId(r.get(0)))
        .collect();
    tx.rollback().await.unwrap();
    found
}

/// The best Version the full-text branch finds, at a limit of 1.
async fn best_by_words(w: &World, query: &str) -> Vec<VersionId> {
    branch(
        w,
        "search_full_text($1, $2, $3, null, 1)",
        &[
            (&w.tenant.0, Type::UUID),
            (&query, Type::TEXT),
            (&now(), Type::TIMESTAMPTZ),
        ],
    )
    .await
}

#[tokio::test]
async fn a_one_word_search_passes_over_the_edges_with_a_node_the_caller_cannot_see() {
    let w = World::new().await;
    let seen = edges_with_a_hidden_node(&w).await;
    assert_eq!(best_by_words(&w, "kiwi").await, vec![seen]);
}

#[tokio::test]
async fn a_search_that_scores_every_word_passes_over_the_edges_with_a_node_the_caller_cannot_see() {
    // Both words are in the same texts, so no text can be ruled out by one of
    // them, and every text is scored by both.
    let w = World::new().await;
    let seen = edges_with_a_hidden_node(&w).await;
    assert_eq!(best_by_words(&w, "mango papaya").await, vec![seen]);
}

#[tokio::test]
async fn a_search_that_prunes_by_a_rare_word_passes_over_the_edges_with_a_node_the_caller_cannot_see()
 {
    // `quince` is in the three Sentences only and `common` in many more texts,
    // so the best texts by `quince` set a threshold that `common` alone cannot
    // reach.
    let w = World::new().await;
    let seen = edges_with_a_hidden_node(&w).await;
    for i in 0..30 {
        company(&w, &format!("common {i}")).await;
    }
    assert_eq!(best_by_words(&w, "quince common").await, vec![seen]);
}

/// The embedding of the two hidden-Node Edges' Sentence, and of the query.
/// The other Sentence's is a little farther from it.
async fn embed_the_sentences(w: &World) -> Vec<f32> {
    let mut rng = Rng::new(540);
    let query = rng.unit();
    let short = "kiwi mango papaya quince common";
    let farther = rng.near(&query, 0.05);
    embed_text(w, SCOPE, short, &query).await.unwrap();
    embed_text(
        w,
        SCOPE,
        &format!("{short} and several more words"),
        &farther,
    )
    .await
    .unwrap();
    query
}

#[tokio::test]
async fn a_vector_search_passes_over_the_edges_with_a_node_the_caller_cannot_see() {
    let w = World::new().await;
    let seen = edges_with_a_hidden_node(&w).await;
    let query = embed_the_sentences(&w).await;
    let found = branch(
        &w,
        "search_vector($1, $2, $3, null, 1)",
        &[
            (&w.tenant.0, Type::UUID),
            (&query, Type::FLOAT4_ARRAY),
            (&now(), Type::TIMESTAMPTZ),
        ],
    )
    .await;
    assert_eq!(found, vec![seen]);
}

#[tokio::test]
async fn a_fused_search_passes_over_the_edges_with_a_node_the_caller_cannot_see() {
    let w = World::new().await;
    let seen = edges_with_a_hidden_node(&w).await;
    let embedding = embed_the_sentences(&w).await;
    let query = SearchRequest::text("kiwi", current()).with_embedding(&embedding);
    let edges: Vec<VersionId> = search(&w, &query, 10)
        .await
        .into_iter()
        .filter_map(|r| match r.hit {
            SearchHit::Version {
                version,
                of: Versioned::Edge(_),
            } => Some(version),
            _ => None,
        })
        .collect();
    assert_eq!(edges, vec![seen]);
}

#[tokio::test]
async fn a_caller_who_sees_every_node_of_an_edge_finds_it_in_every_branch() {
    // The same three Edges, two of which join a Node of billing, are all
    // found by a caller of both Scopes.
    let w = World::new().await;
    edges_with_a_hidden_node(&w).await;
    let embedding = embed_the_sentences(&w).await;
    let both = w.seeing(&[SCOPE, "billing"]);
    let query = SearchRequest::text("kiwi", current()).with_embedding(&embedding);
    let found = both.search(w.tenant, &query, 10).await.unwrap();
    let edges = found
        .iter()
        .filter(|r| {
            matches!(
                r.hit,
                SearchHit::Version {
                    of: Versioned::Edge(_),
                    ..
                }
            )
        })
        .count();
    assert_eq!(edges, 3);
}
