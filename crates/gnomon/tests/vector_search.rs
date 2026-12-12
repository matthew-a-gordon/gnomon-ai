//! Seam 1, embeddings and the vector branch of Search (ADR-0010): the one
//! call that stores an embedding for every row of a Scope with its text, and
//! a query embedding at a valid-at and a known-at instant finding the nearest
//! Versions, Summaries and Communities at full precision, exactly over the
//! rows the caller can see. Everything goes through the Rust core's Store API
//! against real Postgres, and a search is the one Search call with every
//! other branch weighted 0. The adversarial cases live in sql_boundary.rs.

#![allow(clippy::unwrap_used)]

mod support;

use gnomon::{
    AsOf, Bound, BoundSide, BoundStatement, DerivedCitation, EpisodeId, Gap, KindOf, Mention,
    NewCommunity, NewKind, NewNode, NewSummary, NodeId, Patch, Precision, Scope, SearchHit,
    SearchRequest, ValidTime, VersionId, Versioned,
};
use jiff::SignedDuration;
use serde_json::{Value, json};
use support::branches::{self, VECTOR};
use support::erasure::{SCOPE, World, assert_no_unused_full_vector, at, values};
use support::vectors::{ResultType, Rng, cosine_distance, embed_every_gap, embed_text, text_hash};
use tokio_postgres::types::Type;

fn now() -> AsOf {
    AsOf::current(at(2024, 6, 1))
}

/// An `account` whose only value is its name, which is then its text.
async fn named(w: &World, episode: EpisodeId, name: &str) -> NodeId {
    w.node(
        "account",
        episode,
        ValidTime::UNKNOWN,
        json!({ "name": name }),
    )
    .await
}

/// What a caller finds by vector, nearest first.
async fn nearest(
    caller: &gnomon::Caller<'_>,
    w: &World,
    query: &[f32],
    as_of: AsOf,
) -> Vec<branches::Found> {
    branches::vector(caller, w.tenant, query, as_of, 10)
        .await
        .unwrap()
}

/// The texts of `scope` with no embedding, as its worker lists them, and
/// their hashes.
async fn missing(w: &World, scope: &str) -> Vec<(String, String)> {
    w.worker_in(scope)
        .list_gaps(w.tenant, &Scope::new(scope), None, 1000)
        .await
        .unwrap()
        .gaps
        .into_iter()
        .filter_map(|g| match g {
            Gap::Embedding { text_hash, text } => Some((text, text_hash)),
            _ => None,
        })
        .collect()
}

async fn missing_texts(w: &World, scope: &str) -> Vec<String> {
    let mut texts: Vec<String> = missing(w, scope).await.into_iter().map(|m| m.0).collect();
    texts.sort();
    texts
}

/// How many rows `sql` counts, past RLS.
async fn count(w: &World, sql: &str) -> i64 {
    w.db.admin().await.query_typed(sql, &[]).await.unwrap()[0].get(0)
}

async fn summary(w: &World, node: NodeId, content: &str, episode: EpisodeId) -> gnomon::SummaryId {
    w.caller()
        .write_summary(
            w.tenant,
            &NewSummary {
                scope: Scope::new(SCOPE),
                node,
                content: content.into(),
                as_of_valid: at(2024, 3, 1),
                citations: vec![DerivedCitation::of(episode)],
            },
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn a_node_version_is_a_gap_with_its_text_and_found_by_vector_once_the_one_call_stores_it() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let ada = named(&w, e, "Ada").await;
    let version = w.read(ada, at(2024, 6, 1)).await.unwrap();
    let mut rng = Rng::new(1);
    let embedding = rng.unit();

    // The Version's text and its name are one text, listed once.
    let listed = missing(&w, SCOPE).await;
    assert_eq!(listed, vec![("Ada".to_owned(), text_hash(&w, "Ada").await)]);
    assert!(
        nearest(&w.caller(), &w, &embedding, now()).await.is_empty(),
        "nothing is found before an embedding is stored"
    );
    w.caller()
        .store_embedding(w.tenant, &Scope::new(SCOPE), &listed[0].1, &embedding)
        .await
        .unwrap();
    assert_eq!(missing(&w, SCOPE).await, vec![]);

    let query = rng.near(&embedding, 0.3);
    let found = nearest(&w.caller(), &w, &query, now()).await;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].version, version.id);
    assert_eq!(found[0].of, Versioned::Node(ada));
    assert_eq!(found[0].rank, 1);
    let exact = cosine_distance(&query, &embedding);
    assert!(
        (found[0].value - exact).abs() < 1e-5,
        "the distance is at full precision: {} against {exact}",
        found[0].value
    );
}

#[tokio::test]
async fn a_node_versions_text_is_its_marked_strings_and_numbers_in_mark_order_one_on_each_line() {
    // `note` marks `tags`, then `detail`, after the name and Aliases every
    // Node Kind marks. `code` is not marked.
    let w = World::new().await;
    w.caller()
        .register_kind(&NewKind {
            tenant: Some(w.tenant),
            name: "note".into(),
            of: KindOf::Node,
            parent: None,
            properties: json!({ "type": "object", "properties": {
                "code": { "type": "string" },
                "detail": { "type": "object" },
                "tags": { "type": "array" },
            } }),
            search: vec!["tags".into(), "detail".into()],
        })
        .await
        .unwrap();
    let e = w.episode(at(2024, 1, 1), None).await;
    let write = async |v: Value| {
        w.node("note", e, ValidTime::UNKNOWN, v).await;
    };
    // Values inside lists and objects count, in order. Booleans do not.
    write(json!({
        "code": "unmarked",
        "detail": { "a": 1.5, "b": { "c": ["deep", true, 7] } },
        "tags": ["first", ["nested", 2]],
        "aliases": ["N"],
        "name": "Näme",
    }))
    .await;
    // A text that is empty or only white space is no gap, whether it is a
    // Version's or a name's.
    write(json!({ "code": "only this" })).await;
    write(json!({ "name": " \t", "tags": ["\n", ""] })).await;

    let expected = "Näme\nN\nfirst\nnested\n2\n1.5\ndeep\n7";
    let mut listed = missing(&w, SCOPE).await;
    listed.sort();
    let mut want = vec![];
    for text in ["N", "Näme", expected] {
        want.push((text.to_owned(), text_hash(&w, text).await));
    }
    assert_eq!(listed, want);
}

#[tokio::test]
async fn a_repeated_text_of_a_scope_has_one_full_vector_and_is_not_a_gap() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    // A Version, and a second account with the same text, both before the
    // embedding is stored.
    let a = named(&w, e, "Acme").await;
    let first = w.read(a, at(2024, 6, 1)).await.unwrap();
    let b = named(&w, e, "Acme").await;
    let twin = w.read(b, at(2024, 6, 1)).await.unwrap();
    assert_eq!(missing_texts(&w, SCOPE).await, ["Acme"], "listed once");
    let mut rng = Rng::new(2);
    let stored = rng.unit();
    embed_text(&w, SCOPE, "Acme", &stored).await.unwrap();
    assert_eq!(missing_texts(&w, SCOPE).await, [""; 0]);

    // After it, a Refinement of the first, which states the start it left
    // unknown and so has the same text (ADR-0008), a third account, and a
    // Summary and a Community with the same text. None is a gap.
    let refined_at = w
        .caller()
        .state_bound(
            w.tenant,
            a,
            &BoundStatement {
                episode: e,
                version: first.id,
                side: BoundSide::Start,
                bound: Bound::Period {
                    at: at(2023, 1, 1),
                    precision: Precision::Year,
                },
            },
        )
        .await
        .unwrap()
        .recorded_at;
    let refinement = w.read(a, at(2024, 6, 1)).await.unwrap();
    assert_ne!(refinement.id, first.id);
    let c = named(&w, e, "Acme").await;
    let third = w.read(c, at(2024, 6, 1)).await.unwrap();
    assert_eq!(missing_texts(&w, SCOPE).await, [""; 0]);

    // Another vector for the text is not used: the one stored first stays.
    embed_text(&w, SCOPE, "Acme", &rng.unit()).await.unwrap();

    let query = rng.near(&stored, 0.5);
    let exact = cosine_distance(&query, &stored);
    let current = nearest(&w.caller(), &w, &query, now()).await;
    let mut expected = vec![refinement.id, twin.id, third.id];
    expected.sort_by_key(|v| v.0);
    assert_eq!(
        current.iter().map(|c| c.version).collect::<Vec<_>>(),
        expected,
        "each current Version is found once, ties going to the lower Version ID"
    );
    for c in &current {
        assert!((c.value - exact).abs() < 1e-5, "{c:?} against {exact}");
    }
    // The first Version, closed by the Refinement, is found As-of before it.
    let before = nearest(
        &w.caller(),
        &w,
        &query,
        AsOf::at(at(2024, 6, 1), refined_at - SignedDuration::from_micros(1)),
    )
    .await;
    let mut expected = vec![first.id, twin.id];
    expected.sort_by_key(|v| v.0);
    assert_eq!(
        before.iter().map(|c| c.version).collect::<Vec<_>>(),
        expected
    );

    assert_eq!(count(&w, "select count(*) from gnomon.embedding").await, 1);
    assert_eq!(
        count(
            &w,
            "select count(*) from gnomon.search_text where q is not null"
        )
        .await,
        4,
        "each Version has its own bits"
    );
}

#[tokio::test]
async fn the_one_call_attaches_a_vector_to_every_source_and_name_with_the_text() {
    // One text in five places: a Node Version's text and its name, an Edge
    // Version's Sentence, a Summary and a Community.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let text = "Ada owns Acme";
    let node = named(&w, e, text).await;
    let acme = w
        .node("company", e, ValidTime::UNKNOWN, json!({ "name": "Acme" }))
        .await;
    let owns = w
        .edge(node, acme, e, ValidTime::UNKNOWN, json!({ "share": 7 }))
        .await;
    let edge_version = w.current_edge_version(owns, at(2024, 6, 1)).await;
    w.store_sentence(edge_version, text).await;
    let s = summary(&w, node, text, e).await;
    let c = w
        .caller()
        .write_community(
            w.tenant,
            &NewCommunity {
                scope: Scope::new(SCOPE),
                replaces: vec![],
                inherits: None,
                members: vec![node],
                content: text.into(),
                as_of_valid: at(2024, 3, 1),
                citations: vec![DerivedCitation::of(e)],
            },
        )
        .await
        .unwrap();
    assert_eq!(missing_texts(&w, SCOPE).await, ["Acme", text]);

    let v = Rng::new(9).unit();
    embed_text(&w, SCOPE, text, &v).await.unwrap();

    assert_eq!(missing_texts(&w, SCOPE).await, ["Acme"]);
    let node_version = w.read(node, at(2024, 6, 1)).await.unwrap().id;
    let request = SearchRequest::text("", now())
        .with_embedding(&v)
        .weights(VECTOR);
    let results = w.caller().search(w.tenant, &request, 10).await.unwrap();
    for hit in [
        SearchHit::Version {
            version: node_version,
            of: Versioned::Node(node),
        },
        SearchHit::Version {
            version: edge_version,
            of: Versioned::Edge(owns),
        },
        SearchHit::Summary { summary: s, node },
        SearchHit::Community(c),
    ] {
        let r = results.iter().find(|r| r.hit == hit);
        let r = r.unwrap_or_else(|| panic!("{hit:?} is not in {results:#?}"));
        assert!(r.vector.unwrap().value.abs() < 1e-5);
    }
    assert_eq!(results.len(), 4);
    let matched = w
        .caller()
        .resolve(w.tenant, &Mention::text("").with_embedding(&v), 10)
        .await
        .unwrap();
    assert_eq!(matched.len(), 1);
    assert_eq!((matched[0].node, matched[0].name.as_str()), (node, text));
    assert_eq!(count(&w, "select count(*) from gnomon.embedding").await, 1);
}

#[tokio::test]
async fn a_vector_never_attaches_to_the_same_text_of_another_scope() {
    let w = World::new().await;
    let support = w.episode(at(2024, 1, 1), None).await;
    let billing = w.episode_in("billing", at(2024, 1, 1), "an Episode").await;
    let a = named(&w, support, "Acme").await;
    let b = w
        .node_in("billing", "account", billing, json!({ "name": "Acme" }))
        .await;
    let a_version = w.read(a, at(2024, 6, 1)).await.unwrap().id;
    // This caller reads and writes both Scopes, so only the call's own Scope
    // keeps the vector out of the other.
    let both = w.seeing(&[SCOPE, "billing"]);
    let b_version = both
        .read_node(w.tenant, b, now())
        .await
        .unwrap()
        .unwrap()
        .id;
    let hash = text_hash(&w, "Acme").await;
    let mut rng = Rng::new(3);
    let (va, vb) = (rng.unit(), rng.unit());

    both.store_embedding(w.tenant, &Scope::new(SCOPE), &hash, &va)
        .await
        .unwrap();
    let found = |hits: Vec<branches::Found>| hits.iter().map(|c| c.version).collect::<Vec<_>>();
    assert_eq!(
        found(nearest(&both, &w, &va, now()).await),
        vec![a_version],
        "billing's row got no bits"
    );
    assert_eq!(missing_texts(&w, SCOPE).await, [""; 0]);
    assert_eq!(missing_texts(&w, "billing").await, ["Acme"]);
    // Search and the gap listing would not show bits a search text of
    // billing got by mistake. Search finds no full vector in its Scope, and
    // the name is a gap still. So the rows are counted too.
    let billing_bits = "select (select count(*) from gnomon.search_text
                                where scope = 'billing' and q is not null)
                             + (select count(*) from gnomon.node_name
                                where scope = 'billing' and q is not null)";
    assert_eq!(count(&w, billing_bits).await, 0);
    // Nor does a row written later in the other Scope take it.
    w.node_in("billing", "account", billing, json!({ "name": "Acme" }))
        .await;
    assert_eq!(missing_texts(&w, "billing").await, ["Acme"]);
    assert_eq!(count(&w, billing_bits).await, 0);

    // Each Scope keeps the vector it stored.
    both.store_embedding(w.tenant, &Scope::new("billing"), &hash, &vb)
        .await
        .unwrap();
    let hits = nearest(&both, &w, &vb, now()).await;
    assert_eq!(hits.len(), 3);
    assert!(hits[..2].iter().any(|h| h.version == b_version));
    assert!(hits[0].value.abs() < 1e-5 && hits[1].value.abs() < 1e-5);
    assert_eq!(hits[2].version, a_version);
    assert!((hits[2].value - cosine_distance(&vb, &va)).abs() < 1e-5);
    // A caller of one Scope finds only its own.
    assert_eq!(
        found(nearest(&w.caller(), &w, &vb, now()).await),
        vec![a_version]
    );
    // Resolution measures each name by its own Scope's vector too.
    let resolved = both
        .resolve(w.tenant, &Mention::embedding(&vb), 10)
        .await
        .unwrap();
    let distance = |n: NodeId| {
        let c = resolved.iter().find(|c| c.node == n);
        c.unwrap_or_else(|| panic!("{n:?} is not in {resolved:?}"))
            .vector
            .as_ref()
            .unwrap()
            .distance
    };
    assert!(distance(b).abs() < 1e-5, "{resolved:?}");
    assert!(
        (distance(a) - cosine_distance(&vb, &va)).abs() < 1e-5,
        "{resolved:?}"
    );
}

#[tokio::test]
async fn a_text_only_another_scope_has_is_no_text_of_the_scope_for_a_caller_of_both() {
    let w = World::new().await;
    let billing = w.episode_in("billing", at(2024, 1, 1), "an Episode").await;
    w.node_in("billing", "account", billing, json!({ "name": "Acme" }))
        .await;
    // This caller writes both Scopes, so only the call's Scope can refuse.
    let both = w.seeing(&[SCOPE, "billing"]);
    let hash = text_hash(&w, "Acme").await;
    let v = Rng::new(9).unit();
    let refused = async || {
        let refused = both
            .store_embedding(w.tenant, &Scope::new(SCOPE), &hash, &v)
            .await
            .unwrap_err();
        assert!(
            matches!(refused, gnomon::Error::InvalidWrite(_)),
            "{refused:?}"
        );
    };

    // Before billing's text has its vector, and after.
    refused().await;
    both.store_embedding(w.tenant, &Scope::new("billing"), &hash, &v)
        .await
        .unwrap();
    refused().await;
    assert_eq!(
        count(
            &w,
            "select count(*) from gnomon.embedding where scope <> 'billing'"
        )
        .await,
        0
    );
}

#[tokio::test]
async fn storing_again_the_embedding_of_a_text_only_a_summary_or_an_alias_has_keeps_the_first() {
    // A Summary's text has no name row, and an Alias's text is no Version's
    // or Summary's text, so only one kind of row says each is the Scope's.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let a = w
        .node(
            "account",
            e,
            ValidTime::UNKNOWN,
            json!({ "name": "Ada", "aliases": ["Countess"] }),
        )
        .await;
    let content = "Ada writes programs for the engine.";
    let s = summary(&w, a, content, e).await;
    let mut rng = Rng::new(10);
    let (first, second, alias, other) = (rng.unit(), rng.unit(), rng.unit(), rng.unit());

    embed_text(&w, SCOPE, content, &first).await.unwrap();
    embed_text(&w, SCOPE, content, &second).await.unwrap();
    embed_text(&w, SCOPE, "Countess", &alias).await.unwrap();
    embed_text(&w, SCOPE, "Countess", &other).await.unwrap();

    let request = SearchRequest::text("", now())
        .with_embedding(&first)
        .weights(VECTOR);
    let results = w.caller().search(w.tenant, &request, 10).await.unwrap();
    let hit = SearchHit::Summary {
        summary: s,
        node: a,
    };
    let r = results.iter().find(|r| r.hit == hit);
    let r = r.unwrap_or_else(|| panic!("{hit:?} is not in {results:#?}"));
    assert!(r.vector.unwrap().value.abs() < 1e-5, "{r:?}");
    let matched = w
        .caller()
        .resolve(w.tenant, &Mention::text("").with_embedding(&alias), 10)
        .await
        .unwrap();
    assert_eq!(matched.len(), 1, "{matched:?}");
    assert_eq!((matched[0].node, matched[0].name.as_str()), (a, "Countess"));
    let vector = matched[0].vector.as_ref().unwrap();
    assert!(vector.alias && vector.distance.abs() < 1e-5, "{matched:?}");
}

#[tokio::test]
async fn a_vector_never_attaches_to_the_same_text_of_another_tenant() {
    // Both Tenants have the Scope and the text. A vector stored in one must
    // give no row of the other its bits, whether the row was written before
    // the call or after it.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    named(&w, e, "Acme").await;
    let other = support::tenant();
    let there = w.store.as_worker(other, Scope::new(SCOPE), None);
    let episode = there
        .record_episode(&gnomon::NewEpisode {
            tenant: Some(other),
            scope: Scope::new(SCOPE),
            content: "an Episode".into(),
            reference_time: at(2024, 1, 1),
            authority: None,
        })
        .await
        .unwrap();
    let write = async || {
        there
            .create_node(
                &NewNode {
                    tenant: Some(other),
                    scope: Scope::new(SCOPE),
                    kind: gnomon::ROOT_NODE_KIND.into(),
                },
                &Patch::new(
                    episode,
                    ValidTime::UNKNOWN,
                    values(json!({ "name": "Acme" })),
                ),
            )
            .await
            .unwrap()
    };
    write().await;
    let vector = Rng::new(95).unit();
    embed_text(&w, SCOPE, "Acme", &vector).await.unwrap();
    assert_eq!(missing_texts(&w, SCOPE).await, [""; 0]);
    write().await;

    let bits =
        w.db.admin()
            .await
            .query_typed(
                "select (select count(*) from gnomon.search_text
                     where tenant_id = $1 and q is null and embedded_hash is null),
                    (select count(*) from gnomon.search_text where tenant_id = $1),
                    (select count(*) from gnomon.node_name where tenant_id = $1 and q is null),
                    (select count(*) from gnomon.node_name where tenant_id = $1),
                    (select count(*) from gnomon.embedding where tenant_id = $1)",
                &[(&other.0, Type::UUID)],
            )
            .await
            .unwrap();
    let counts: Vec<i64> = (0..5).map(|i| bits[0].get(i)).collect();
    assert_eq!(
        counts,
        [2, 2, 2, 2, 0],
        "no row of the other Tenant has bits"
    );
    let gaps = there
        .list_gaps(other, &Scope::new(SCOPE), None, 10)
        .await
        .unwrap()
        .gaps;
    assert!(
        gaps.iter()
            .any(|g| matches!(g, Gap::Embedding { text, .. } if text == "Acme")),
        "{gaps:?}"
    );
}

#[tokio::test]
async fn a_row_a_race_leaves_without_bits_is_a_gap_and_the_next_call_attaches_the_stored_vector() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let first = named(&w, e, "Acme").await;
    let hash = text_hash(&w, "Acme").await;
    let mut rng = Rng::new(11);
    let (stored, other) = (rng.unit(), rng.unit());

    // A write of the same text and the store of its vector, in two open
    // transactions. Neither sees the other's rows, and neither waits.
    let caller = w.caller();
    let mut writing = caller.transaction(w.tenant).await.unwrap();
    let (second, _) = writing
        .create_node(
            &NewNode {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: "account".into(),
            },
            &Patch::new(e, ValidTime::UNKNOWN, values(json!({ "name": "Acme" }))),
        )
        .await
        .unwrap();
    let mut storing = caller.transaction(w.tenant).await.unwrap();
    storing
        .store_embedding(&Scope::new(SCOPE), &hash, &stored)
        .await
        .unwrap();
    storing.commit().await.unwrap();
    writing.commit().await.unwrap();

    let nodes = |hits: Vec<branches::Found>| {
        let mut of: Vec<Versioned> = hits.iter().map(|h| h.of).collect();
        of.sort_by_key(|of| match of {
            Versioned::Node(n) => n.0,
            Versioned::Edge(e) => e.0,
        });
        of
    };
    assert_eq!(missing_texts(&w, SCOPE).await, ["Acme"]);
    assert_eq!(
        nodes(nearest(&w.caller(), &w, &stored, now()).await),
        vec![Versioned::Node(first)]
    );
    // Nor does Resolution match the name that has no bits yet.
    let resolved = async || {
        let mut found: Vec<NodeId> = w
            .caller()
            .resolve(w.tenant, &Mention::embedding(&stored), 10)
            .await
            .unwrap()
            .iter()
            .map(|c| c.node)
            .collect();
        found.sort_by_key(|n| n.0);
        found
    };
    assert_eq!(resolved().await, vec![first]);

    embed_text(&w, SCOPE, "Acme", &other).await.unwrap();
    assert_eq!(missing_texts(&w, SCOPE).await, [""; 0]);
    let hits = nearest(&w.caller(), &w, &stored, now()).await;
    assert!(
        hits.iter().all(|h| h.value.abs() < 1e-5),
        "the vector stored first stays: {hits:?}"
    );
    let mut both = vec![first, second];
    both.sort_by_key(|n| n.0);
    assert_eq!(
        nodes(hits),
        both.iter()
            .copied()
            .map(Versioned::Node)
            .collect::<Vec<_>>()
    );
    assert_eq!(resolved().await, both);
}

#[tokio::test]
async fn no_call_leaves_a_full_vector_that_no_row_uses() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let mut rng = Rng::new(12);
    let scope = Scope::new(SCOPE);
    let vectors = async || count(&w, "select count(*) from gnomon.embedding").await;
    let new_node = NewNode {
        tenant: Some(w.tenant),
        scope: scope.clone(),
        kind: "account".into(),
    };
    let patch = |name: &str| Patch::new(e, ValidTime::UNKNOWN, values(json!({ "name": name })));

    // A hash nothing in the Scope has stores nothing.
    let refused = embed_text(&w, SCOPE, "nothing", &rng.unit())
        .await
        .unwrap_err();
    assert!(
        matches!(refused, gnomon::Error::InvalidWrite(_)),
        "{refused:?}"
    );
    assert_eq!(vectors().await, 0);

    // One transaction writes a text, stores its vector and replaces the
    // text: the Version, its name and its vector are gone at the commit. The
    // write of the same text again keeps it.
    let (gone, kept) = (text_hash(&w, "Gone").await, text_hash(&w, "Kept").await);
    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    let (node, _) = tx.create_node(&new_node, &patch("Gone")).await.unwrap();
    tx.store_embedding(&scope, &gone, &rng.unit())
        .await
        .unwrap();
    tx.write_node(node, &patch("Kept")).await.unwrap();
    tx.store_embedding(&scope, &kept, &rng.unit())
        .await
        .unwrap();
    let plan = Patch::new(e, ValidTime::UNKNOWN, values(json!({ "plan": "pro" })));
    tx.write_node(node, &plan).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(vectors().await, 1);
    assert_no_unused_full_vector(&w.db.admin().await).await;
    assert_eq!(missing_texts(&w, SCOPE).await, [""; 0]);

    // So do a Summary and a Community written twice in one transaction.
    let new_summary = |content: &str| NewSummary {
        scope: scope.clone(),
        node,
        content: content.into(),
        as_of_valid: at(2024, 3, 1),
        citations: vec![DerivedCitation::of(e)],
    };
    let draft = text_hash(&w, "A draft").await;
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    tx.write_summary(&new_summary("A draft")).await.unwrap();
    tx.store_embedding(&scope, &draft, &rng.unit())
        .await
        .unwrap();
    tx.write_summary(&new_summary("A Summary")).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(vectors().await, 1);
    let new_community = |replaces, content: &str| NewCommunity {
        scope: scope.clone(),
        replaces,
        inherits: None,
        members: vec![node],
        content: content.into(),
        as_of_valid: at(2024, 3, 1),
        citations: vec![DerivedCitation::of(e)],
    };
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    let first = tx
        .write_community(&new_community(vec![], "A draft"))
        .await
        .unwrap();
    tx.store_embedding(&scope, &draft, &rng.unit())
        .await
        .unwrap();
    tx.write_community(&new_community(vec![first], "A Community"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(vectors().await, 1);

    // A Sentence replaced by another, in another transaction and in one.
    let acme = w
        .node("company", e, ValidTime::UNKNOWN, json!({ "name": "Acme" }))
        .await;
    let owns = w.edge(node, acme, e, ValidTime::UNKNOWN, json!({})).await;
    let version = w.current_edge_version(owns, at(2024, 6, 1)).await;
    w.store_sentence(version, "One Sentence").await;
    embed_text(&w, SCOPE, "One Sentence", &rng.unit())
        .await
        .unwrap();
    assert_eq!(vectors().await, 2);
    w.store_sentence(version, "Another Sentence").await;
    assert_eq!(vectors().await, 1);
    let third = text_hash(&w, "A third Sentence").await;
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    tx.store_sentence(version, "A third Sentence")
        .await
        .unwrap();
    tx.store_embedding(&scope, &third, &rng.unit())
        .await
        .unwrap();
    tx.store_sentence(version, "A fourth Sentence")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(vectors().await, 1);

    // Every text embedded, then a rename, a Retraction and each Erasure. A
    // closed row uses its vector until an Erasure takes it.
    embed_every_gap(&w, SCOPE, &mut rng).await;
    w.write(
        acme,
        e,
        ValidTime::UNKNOWN,
        json!({ "name": "Acme Holdings" }),
    )
    .await;
    embed_every_gap(&w, SCOPE, &mut rng).await;
    assert_no_unused_full_vector(&w.db.admin().await).await;
    w.caller().retract_episode(w.tenant, e).await.unwrap();
    assert_no_unused_full_vector(&w.db.admin().await).await;
    w.erase_edge(owns).await;
    assert_no_unused_full_vector(&w.db.admin().await).await;
    w.erase_node(acme).await;
    assert_no_unused_full_vector(&w.db.admin().await).await;
    w.erase(e).await;
    assert_eq!(vectors().await, 0, "E gave every text there was");
}

/// Erase Episode keeps the full vector of a name that a kept Episode still
/// holds, in a Version it reopens and in one it replays (#191).
#[tokio::test]
async fn erase_episode_keeps_the_vector_of_a_name_a_kept_episode_holds() {
    let w = World::new().await;
    let mut rng = Rng::new(1);
    let unbitted = "select count(*) from gnomon.node_name where q is null";

    // Reopened: the erased Episode only repeated the name.
    let keeper = w.episode(at(2024, 1, 1), None).await;
    let corp = w
        .node(
            "company",
            keeper,
            ValidTime::UNKNOWN,
            json!({ "name": "corp-x" }),
        )
        .await;
    let e = w.episode(at(2024, 1, 2), None).await;
    w.write(corp, e, ValidTime::UNKNOWN, json!({ "name": "corp-x" }))
        .await;
    embed_every_gap(&w, SCOPE, &mut rng).await;
    w.erase(e).await;
    assert_no_unused_full_vector(&w.db.admin().await).await;
    assert_eq!(count(&w, unbitted).await, 0, "a kept name lost its bits");
    assert!(
        !missing_texts(&w, SCOPE)
            .await
            .contains(&"corp-x".to_owned())
    );

    // Replayed: a kept Episode wrote after the erased one.
    let acme = named(&w, keeper, "acme").await;
    let e = w.episode(at(2024, 1, 3), None).await;
    w.write(acme, e, ValidTime::UNKNOWN, json!({ "plan": "pro" }))
        .await;
    let later = w.episode(at(2024, 1, 4), None).await;
    w.write(acme, later, ValidTime::UNKNOWN, json!({ "plan": "free" }))
        .await;
    embed_every_gap(&w, SCOPE, &mut rng).await;
    w.erase(e).await;
    assert_no_unused_full_vector(&w.db.admin().await).await;
    assert_eq!(count(&w, unbitted).await, 0, "a kept name lost its bits");
    assert!(!missing_texts(&w, SCOPE).await.contains(&"acme".to_owned()));
}

#[tokio::test]
async fn an_erasure_deletes_its_scopes_full_vector_of_a_text_another_scope_has_too() {
    // Each Scope stores its own full vector of a text. The Erasure runs past
    // the Scopes of the caller's claims, so it sees the other Scope's rows
    // with the same text, and those must not keep this Scope's full vector.
    let w = World::new().await;
    let mut rng = Rng::new(31);
    let mut acme = Vec::new();
    for scope in [SCOPE, "billing"] {
        let e = w.episode_in(scope, at(2024, 1, 1), "an Episode").await;
        acme.push(
            w.node_in(scope, "company", e, json!({ "name": "Acme" }))
                .await,
        );
        embed_text(&w, scope, "Acme", &rng.unit()).await.unwrap();
        assert_eq!(missing_texts(&w, scope).await, [""; 0]);
    }

    w.erase_node(acme[0]).await;

    // A new Node of the same text in the erased Scope finds no full vector
    // to take, so its text is a gap again. The other Scope keeps its own.
    let e = w.episode_in(SCOPE, at(2024, 2, 1), "another Episode").await;
    w.node_in(SCOPE, "company", e, json!({ "name": "Acme" }))
        .await;
    assert_eq!(missing_texts(&w, SCOPE).await, ["Acme"]);
    assert_eq!(missing_texts(&w, "billing").await, [""; 0]);
}

#[tokio::test]
async fn a_commit_deletes_its_scopes_unused_full_vector_and_keeps_another_scopes_of_the_text() {
    // A caller who sees two Scopes writes a text in one, stores its vector
    // and replaces the text in the same transaction. At the commit that
    // Scope's full vector has no use and goes, and the other Scope's full
    // vector of the same text stays with the row that uses it.
    let w = World::new().await;
    let mut rng = Rng::new(32);
    let e = w.episode_in("billing", at(2024, 1, 1), "an Episode").await;
    w.node_in("billing", "company", e, json!({ "name": "Gone" }))
        .await;
    embed_text(&w, "billing", "Gone", &rng.unit())
        .await
        .unwrap();

    let caller = w.seeing(&[SCOPE, "billing"]);
    let scope = Scope::new(SCOPE);
    let e = w.episode_in(SCOPE, at(2024, 1, 1), "another Episode").await;
    let patch = |name: &str| Patch::new(e, ValidTime::UNKNOWN, values(json!({ "name": name })));
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    let (node, _) = tx
        .create_node(
            &NewNode {
                tenant: Some(w.tenant),
                scope: scope.clone(),
                kind: "company".into(),
            },
            &patch("Gone"),
        )
        .await
        .unwrap();
    tx.store_embedding(&scope, &text_hash(&w, "Gone").await, &rng.unit())
        .await
        .unwrap();
    tx.write_node(node, &patch("Kept")).await.unwrap();
    tx.commit().await.unwrap();

    assert_eq!(missing_texts(&w, SCOPE).await, ["Kept"]);
    assert_eq!(missing_texts(&w, "billing").await, [""; 0]);
    assert_no_unused_full_vector(&w.db.admin().await).await;
}

#[tokio::test]
async fn vector_search_returns_the_top_k_at_full_precision_nearest_first() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let mut rng = Rng::new(4);
    let centre = rng.unit();
    let mut stored = Vec::new();
    for i in 0..30 {
        let name = format!("company {i}");
        let node = named(&w, e, &name).await;
        let version = w.read(node, at(2024, 6, 1)).await.unwrap();
        let embedding = rng.near(&centre, 0.4 + 0.05 * i as f64);
        embed_text(&w, SCOPE, &name, &embedding).await.unwrap();
        stored.push((version.id, embedding));
    }

    let query = rng.near(&centre, 0.2);
    let mut truth: Vec<(f64, VersionId)> = stored
        .iter()
        .map(|(id, v)| (cosine_distance(&query, v), *id))
        .collect();
    truth.sort_by(|a, b| a.partial_cmp(b).unwrap());

    let found = branches::vector(&w.caller(), w.tenant, &query, now(), 7)
        .await
        .unwrap();
    assert_eq!(found.len(), 7, "at most the limit");
    for (i, (c, (d, id))) in found.iter().zip(&truth).enumerate() {
        assert_eq!(c.version, *id, "rank {}", i + 1);
        assert_eq!(c.rank, i as i64 + 1);
        assert!((c.value - d).abs() < 1e-5, "{c:?} against {d}");
    }
}

#[tokio::test]
async fn vector_search_honours_the_valid_at_and_known_at_instants() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let mut rng = Rng::new(5);
    // An account named Basic through 2024, whose embedding is stored, then a
    // write that names it Pro from 2025, which closes that Version after its
    // embedding was stored.
    let a = w
        .node(
            "account",
            e,
            ValidTime::between(at(2024, 1, 1), at(2026, 1, 1)),
            json!({ "name": "Basic" }),
        )
        .await;
    let basic = w.read(a, at(2024, 6, 1)).await.unwrap();
    let v_basic = rng.unit();
    embed_text(&w, SCOPE, "Basic", &v_basic).await.unwrap();
    let changed_at = w
        .write(
            a,
            e,
            ValidTime::between(at(2025, 1, 1), at(2026, 1, 1)),
            json!({ "name": "Pro" }),
        )
        .await;
    let early = w.read(a, at(2024, 6, 1)).await.unwrap();
    let pro = w.read(a, at(2025, 6, 1)).await.unwrap();
    assert_ne!(
        early.id, basic.id,
        "the write replaced the Version over 2025"
    );
    embed_text(&w, SCOPE, "Pro", &rng.unit()).await.unwrap();

    let found = |as_of: AsOf| {
        let w = &w;
        let q = v_basic.clone();
        async move {
            nearest(&w.caller(), w, &q, as_of)
                .await
                .into_iter()
                .map(|c| c.version)
                .collect::<Vec<_>>()
        }
    };
    let before = changed_at - SignedDuration::from_micros(1);
    // Before the write, the basic Version held at both valid-at instants.
    assert_eq!(
        found(AsOf::at(at(2024, 6, 1), before)).await,
        vec![basic.id]
    );
    assert_eq!(
        found(AsOf::at(at(2025, 6, 1), before)).await,
        vec![basic.id]
    );
    // Now each instant has its own Version, and the closed one is not found.
    assert_eq!(found(AsOf::current(at(2024, 6, 1))).await, vec![early.id]);
    assert_eq!(found(AsOf::current(at(2025, 6, 1))).await, vec![pro.id]);
    assert_eq!(
        found(AsOf::at(at(2025, 6, 1), changed_at)).await,
        vec![pro.id]
    );
    // Outside the Valid time, and before anything was recorded, nothing.
    assert!(found(AsOf::current(at(2027, 1, 1))).await.is_empty());
    assert!(
        found(AsOf::at(
            at(2024, 6, 1),
            basic.recorded_from - SignedDuration::from_secs(1)
        ))
        .await
        .is_empty()
    );
}

#[tokio::test]
async fn vector_search_includes_a_versions_valid_from_and_excludes_its_valid_to() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let mut rng = Rng::new(5);
    // An account named Basic through 2024, and Pro through 2025.
    let a = w
        .node(
            "account",
            e,
            ValidTime::between(at(2024, 1, 1), at(2026, 1, 1)),
            json!({ "name": "Basic" }),
        )
        .await;
    w.write(
        a,
        e,
        ValidTime::between(at(2025, 1, 1), at(2026, 1, 1)),
        json!({ "name": "Pro" }),
    )
    .await;
    let basic = w.read(a, at(2024, 6, 1)).await.unwrap();
    let pro = w.read(a, at(2025, 6, 1)).await.unwrap();
    let query = rng.unit();
    embed_text(&w, SCOPE, "Basic", &query).await.unwrap();
    embed_text(&w, SCOPE, "Pro", &rng.unit()).await.unwrap();

    let found = async |valid_at| {
        nearest(&w.caller(), &w, &query, AsOf::current(valid_at))
            .await
            .into_iter()
            .map(|c| c.version)
            .collect::<Vec<_>>()
    };
    assert_eq!(found(at(2024, 1, 1)).await, vec![basic.id]);
    assert_eq!(found(at(2025, 1, 1)).await, vec![pro.id]);
    assert!(found(at(2026, 1, 1)).await.is_empty());
}

#[tokio::test]
async fn an_edge_version_is_embedded_by_its_sentence_and_is_no_gap_until_it_has_one() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let a = named(&w, e, "Ada").await;
    let c = w
        .node("company", e, ValidTime::UNKNOWN, json!({ "name": "Acme" }))
        .await;
    let owns = w
        .edge(a, c, e, ValidTime::UNKNOWN, json!({ "share": 40 }))
        .await;
    let version = w.current_edge_version(owns, at(2024, 6, 1)).await;
    let by_sentence = Rng::new(6).unit();

    // Without a Sentence the Edge Version has no text to embed.
    assert_eq!(missing_texts(&w, SCOPE).await, ["Acme", "Ada"]);
    let sentence = "Ada owns forty percent of Acme";
    let refused = embed_text(&w, SCOPE, sentence, &by_sentence)
        .await
        .unwrap_err();
    assert!(
        matches!(refused, gnomon::Error::InvalidWrite(_)),
        "a Sentence not stored yet is no text of the Scope: {refused:?}"
    );

    w.store_sentence(version, sentence).await;
    assert_eq!(missing_texts(&w, SCOPE).await, ["Acme", "Ada", sentence]);
    embed_text(&w, SCOPE, sentence, &by_sentence).await.unwrap();
    let hits = nearest(&w.caller(), &w, &by_sentence, now()).await;
    assert_eq!(hits.len(), 1, "{hits:?}");
    assert_eq!(hits[0].of, Versioned::Edge(owns));
    assert!(hits[0].value.abs() < 1e-5);
}

#[tokio::test]
async fn an_embedding_or_a_query_of_the_wrong_length_zero_length_or_not_finite_is_refused() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    named(&w, e, "Ada").await;
    let mut rng = Rng::new(7);
    let good = rng.unit();
    let mut short = good.clone();
    short.pop();
    let zero = vec![0.0f32; good.len()];
    let mut nan = good.clone();
    nan[3] = f32::NAN;
    let mut infinite = good.clone();
    infinite[5] = f32::INFINITY;
    for bad in [&short, &zero, &nan, &infinite, &vec![]] {
        let stored = embed_text(&w, SCOPE, "Ada", bad).await.unwrap_err();
        assert_eq!(
            stored.sqlstate().map(|s| s.code()),
            Some("22023"),
            "{stored:?}"
        );
        let searched = branches::vector(&w.caller(), w.tenant, bad, now(), 10)
            .await
            .unwrap_err();
        assert_eq!(
            searched.sqlstate().map(|s| s.code()),
            Some("22023"),
            "{searched:?}"
        );
    }
    for limit in [0, -1] {
        let refused = branches::vector(&w.caller(), w.tenant, &good, now(), limit)
            .await
            .unwrap_err();
        assert_eq!(refused.sqlstate().map(|s| s.code()), Some("22023"));
    }
    // A text of a Scope the caller cannot see, though its own has the same.
    let refused = w
        .caller()
        .store_embedding(
            w.tenant,
            &Scope::new("billing"),
            &text_hash(&w, "Ada").await,
            &good,
        )
        .await
        .unwrap_err();
    assert!(
        matches!(refused, gnomon::Error::InvalidWrite(_)),
        "{refused:?}"
    );
    // None of them stored anything.
    assert!(nearest(&w.caller(), &w, &good, now()).await.is_empty());
    assert_eq!(count(&w, "select count(*) from gnomon.embedding").await, 0);
}

#[tokio::test]
async fn a_direct_call_of_the_vector_branch_with_no_limit_or_one_below_1_is_refused() {
    // Search refuses such a limit before it calls the branch, but a caller
    // may call the branch itself, and only the branch's own check refuses it
    // then. Without it, no limit would return every candidate.
    let w = World::new().await;
    let query = Rng::new(7).unit();
    let mut client = w.db.login().await;
    for limit in [None, Some(0), Some(-1)] {
        let tx = w.raw(&mut client).await;
        let refused = tx
            .query_typed(
                "select id from gnomon.search_vector($1, $2, $3, null, $4)",
                &[
                    (&w.tenant.0, Type::UUID),
                    (&query, Type::FLOAT4_ARRAY),
                    (&at(2024, 6, 1), Type::TIMESTAMPTZ),
                    (&limit, Type::INT4),
                ],
            )
            .await
            .unwrap_err();
        assert_eq!(
            refused.code().map(|c| c.code()),
            Some("22023"),
            "limit {limit:?}: {refused:?}"
        );
        tx.rollback().await.unwrap();
    }
}

#[tokio::test]
async fn a_direct_call_with_an_embedding_of_two_dimensions_or_with_a_null_is_refused() {
    // The Store sends a list of finite numbers, but a caller may call the
    // branch itself with any array, and only the check of the embedding
    // refuses these then, as an invalid parameter.
    let w = World::new().await;
    let mut client = w.db.login().await;
    for embedding in [
        "pg_catalog.array_fill(0.5::real, array[2, gnomon.embedding_dimension() / 2])",
        "pg_catalog.array_fill(0.5::real, array[gnomon.embedding_dimension() - 1]) \
         || array[null::real]",
    ] {
        let tx = w.raw(&mut client).await;
        let refused = tx
            .query_typed(
                &format!("select id from gnomon.search_vector($1, {embedding}, $2, null, 10)"),
                &[
                    (&w.tenant.0, Type::UUID),
                    (&at(2024, 6, 1), Type::TIMESTAMPTZ),
                ],
            )
            .await
            .unwrap_err();
        assert_eq!(
            refused.code().map(|c| c.code()),
            Some("22023"),
            "{embedding}: {refused:?}"
        );
        tx.rollback().await.unwrap();
    }
}

/// The As-of instants of prototype 5: "now", and its past read.
fn prototype_now() -> AsOf {
    AsOf::current(at(2026, 11, 21))
}
fn prototype_past() -> AsOf {
    AsOf::at(at(2025, 1, 1), at(2025, 6, 1))
}

/// The recall@10 prototype 5 measured, and how far below it a recall test
/// may fall. The recall tests say why.
const PROTOTYPE_5: f64 = 1.00;
const TOLERANCE: f64 = 0.05;

/// Mean recall@10 of the Store's vector Search against exact full-precision
/// search, for `queries`, by a caller who sees `scopes`.
async fn recall_at_10(
    w: &World,
    corpus: &support::vectors::Corpus,
    scopes: &[&str],
    queries: &[Vec<f32>],
    as_of: AsOf,
) -> f64 {
    let caller = w.seeing(scopes);
    let mut total = 0.0;
    for q in queries {
        let truth = corpus.exact(q, scopes, as_of.valid_at, as_of.known_at, 10);
        assert_eq!(
            truth.len(),
            10,
            "the visible set holds at least 10 Versions"
        );
        let got = branches::vector(&caller, w.tenant, q, as_of, 10)
            .await
            .unwrap();
        for c in &got {
            assert!(
                scopes.contains(&c.scope.as_str()),
                "a Version of Scope {} was found by a caller of {scopes:?}",
                c.scope
            );
        }
        let hit = got.iter().filter(|c| truth.contains(&c.version.0)).count();
        total += hit as f64 / 10.0;
    }
    total / queries.len() as f64
}

#[tokio::test]
async fn recall_at_10_matches_prototype_5_for_a_small_scope_inside_a_large_tenant_and_a_past_known_at()
 {
    // Prototype 5's layout, scaled down: a Scope of 1,000 texts inside a
    // Tenant whose other Scope holds 9,000, on clustered synthetic
    // 1,536-dimension vectors. The small Scope draws on four subtopics and
    // the large one on 22, the small Scope's four among them, so the large
    // Scope's rows crowd every query of the small one.
    let w = World::new().await;
    let versions =
        w.db.admin()
            .await
            .query_typed(
                "select current_setting('server_version'),
                    (select extversion from pg_extension where extname = 'vector')",
                &[],
            )
            .await
            .unwrap();
    println!(
        "PostgreSQL {}, pgvector {}",
        versions[0].get::<_, String>(0),
        versions[0].get::<_, String>(1)
    );
    let mut rng = Rng::new(18);
    let centres = support::vectors::subtopics(&mut rng, 8, 10);
    let small: Vec<Vec<f32>> = centres[..4].to_vec();
    let large: Vec<Vec<f32>> = centres[..22].to_vec();
    let mut corpus = support::vectors::Corpus::default();
    support::vectors::load(
        &w.db,
        &mut corpus,
        w.tenant,
        "small",
        1_000,
        &small,
        &mut rng,
    )
    .await;
    support::vectors::load(
        &w.db,
        &mut corpus,
        w.tenant,
        "large",
        9_000,
        &large,
        &mut rng,
    )
    .await;
    let queries: Vec<Vec<f32>> = (0..12)
        .map(|_| {
            let c = &small[rng.below(small.len())];
            rng.near(c, 0.6)
        })
        .collect();

    // Prototype 5 measured recall@10 of 1.00 for a 1,000-row Scope inside a
    // 200,000-row Tenant, at "now" and at its past known-at, with per-Version
    // quantized rows (FINDINGS.md, measurement 4), and 1.00 for 10,000
    // visible rows. Its vectors and ours are drawn the same way. Ours are
    // fewer: the policy is an index condition, so the rest of the Tenant
    // changes which rows are scanned only through the large Scope's rows near
    // the same subtopics, which this Tenant has. Our re-rank keeps 400 where
    // that measurement kept 200. The tolerance is
    // 0.05: synthetic clusters hold many near-equidistant neighbours, and
    // pgvector sums in single precision where the oracle sums in double.
    let mut measured = Vec::new();
    for (label, scopes, as_of) in [
        ("small Scope, now", &["small"][..], prototype_now()),
        (
            "small Scope, past known-at",
            &["small"][..],
            prototype_past(),
        ),
        ("both Scopes, now", &["small", "large"][..], prototype_now()),
        (
            "both Scopes, past known-at",
            &["small", "large"][..],
            prototype_past(),
        ),
    ] {
        let visible = corpus.visible(scopes, as_of.valid_at, as_of.known_at);
        let recall = recall_at_10(&w, &corpus, scopes, &queries, as_of).await;
        println!("recall@10 {label}: {recall:.3} over {visible} visible Versions");
        measured.push((label, recall));
    }
    for (label, recall) in measured {
        assert!(
            recall >= PROTOTYPE_5 - TOLERANCE,
            "recall@10 {label} is {recall:.3}, below prototype 5's {PROTOTYPE_5} less {TOLERANCE}"
        );
    }
}

#[tokio::test]
async fn recall_at_10_holds_for_versions_summaries_and_communities_searched_together() {
    // Versions, Summaries and Communities of one Scope, about as many of
    // each, near the same subtopics, so each result type has many rows near
    // every query and competes with the other two. The one Search call, by
    // vector alone, is compared with the exact top 10 of all three together,
    // and then for each type alone: how many of its rows in those top 10s
    // were found. The threshold is the recall test's above.
    let w = World::new().await;
    let mut rng = Rng::new(86);
    let centres = support::vectors::subtopics(&mut rng, 2, 4);
    let mut corpus = support::vectors::Corpus::default();
    support::vectors::load(
        &w.db,
        &mut corpus,
        w.tenant,
        SCOPE,
        1_500,
        &centres,
        &mut rng,
    )
    .await;
    support::vectors::load_derived(
        &w.db,
        &mut corpus,
        w.tenant,
        SCOPE,
        1_000,
        &centres,
        &mut rng,
    )
    .await;
    let queries: Vec<Vec<f32>> = (0..24)
        .map(|_| {
            let c = &centres[rng.below(centres.len())];
            rng.near(c, 0.6)
        })
        .collect();
    let mut measured = Vec::new();
    for (label, as_of) in [
        ("now", prototype_now()),
        ("past known-at", prototype_past()),
    ] {
        let visible = corpus.visible_results(SCOPE, as_of.valid_at, as_of.known_at);
        // How many of the exact results of each type there are, and how many
        // of them Search found.
        let mut counts = ResultType::ALL.map(|of| (of, 0, 0));
        for q in &queries {
            let truth = corpus.exact_results(q, SCOPE, as_of.valid_at, as_of.known_at, 10);
            assert_eq!(truth.len(), 10, "at least 10 rows are visible");
            let request = SearchRequest::text("", as_of)
                .with_embedding(q)
                .weights(VECTOR);
            let found: Vec<(ResultType, uuid::Uuid)> = w
                .caller()
                .search(w.tenant, &request, 10)
                .await
                .unwrap()
                .iter()
                .map(|r| match r.hit {
                    SearchHit::Version { version, .. } => (ResultType::Version, version.0),
                    SearchHit::Summary { summary, .. } => (ResultType::Summary, summary.0),
                    SearchHit::Community(community) => (ResultType::Community, community.0),
                })
                .collect();
            assert_eq!(found.len(), 10);
            for (of, exact, hits) in &mut counts {
                for t in truth.iter().filter(|t| t.0 == *of) {
                    *exact += 1;
                    *hits += usize::from(found.contains(t));
                }
            }
        }
        let (exact, hits) = counts
            .iter()
            .fold((0, 0), |(e, h), (_, exact, hits)| (e + exact, h + hits));
        let rows = |of| visible.iter().filter(|v| v.0 == of).count();
        println!(
            "recall@10 {label}: {:.3} over {} visible rows",
            hits as f64 / exact as f64,
            visible.len()
        );
        measured.push((format!("{label}, all three"), hits as f64 / exact as f64));
        for (of, exact, hits) in counts {
            assert!(
                exact >= 20,
                "{label}: only {exact} exact results are a {of:?}, too few to measure"
            );
            let recall = hits as f64 / exact as f64;
            println!(
                "recall@10 {label}, {of:?}: {recall:.3}, {hits} of {exact} exact results, over {} \
                 visible rows",
                rows(of)
            );
            measured.push((format!("{label}, {of:?}"), recall));
        }
    }
    for (label, recall) in measured {
        assert!(
            recall >= PROTOTYPE_5 - TOLERANCE,
            "recall@10 {label} is {recall:.3}, below prototype 5's {PROTOTYPE_5} less {TOLERANCE}"
        );
    }
}

/// The sequential scans, index scans and rows fetched by index scans of the
/// full-vector table, in this backend's pending statistics. The view also
/// counts the backend's earlier transactions until their statistics are
/// flushed, so a test reads it before and after and takes the difference.
async fn full_vector_reads(tx: &tokio_postgres::Transaction<'_>) -> (i64, i64, i64) {
    let r = tx
        .query_typed(
            "select coalesce(seq_scan, 0), coalesce(idx_scan, 0), coalesce(idx_tup_fetch, 0)
             from pg_stat_xact_user_tables where relid = 'gnomon.embedding'::regclass",
            &[],
        )
        .await
        .unwrap();
    (r[0].get(0), r[0].get(1), r[0].get(2))
}

#[tokio::test]
async fn the_re_rank_reads_each_candidates_full_vector_by_one_primary_key_probe() {
    // Under RLS the planner estimates one row for every scan, so an unpinned
    // re-rank can turn into a join that scans every visible full vector
    // (prototype 5: 660 ms against 96 ms). The plan must probe the full
    // vector of each of the 400 candidates by its key, and read no other,
    // even when the planner is pushed off nested loops, as a misestimate
    // pushes it. No timing is asserted.
    let w = World::new().await;
    let mut rng = Rng::new(19);
    let centres = support::vectors::subtopics(&mut rng, 1, 4);
    let mut corpus = support::vectors::Corpus::default();
    support::vectors::load(
        &w.db,
        &mut corpus,
        w.tenant,
        SCOPE,
        1_000,
        &centres,
        &mut rng,
    )
    .await;
    let as_of = prototype_now();
    let visible = corpus.visible(&[SCOPE], as_of.valid_at, as_of.known_at);
    assert!(
        visible > 400,
        "more Versions are visible than the re-rank keeps: {visible}"
    );
    let query = rng.near(&centres[0], 0.6);

    let mut client = w.db.login().await;
    for setting in ["", "set local enable_nestloop = off"] {
        let tx = w.raw(&mut client).await;
        if !setting.is_empty() {
            tx.batch_execute(setting).await.unwrap();
        }
        // The view also counts this backend's earlier transactions until
        // their statistics are flushed, so the search's reads are the
        // difference.
        let before = full_vector_reads(&tx).await;
        let found = tx
            .query_typed(
                "select count(*) from gnomon.search_vector($1, $2, $3, $4, 10)",
                &[
                    (&w.tenant.0, tokio_postgres::types::Type::UUID),
                    (&query, tokio_postgres::types::Type::FLOAT4_ARRAY),
                    (&as_of.valid_at, tokio_postgres::types::Type::TIMESTAMPTZ),
                    (&as_of.known_at, tokio_postgres::types::Type::TIMESTAMPTZ),
                ],
            )
            .await
            .unwrap()[0]
            .get::<_, i64>(0);
        assert_eq!(found, 10);
        let after = full_vector_reads(&tx).await;
        let (seq, probes, fetched) = (after.0 - before.0, after.1 - before.1, after.2 - before.2);
        assert_eq!(
            (seq, probes, fetched),
            (0, 400, 400),
            "with {setting:?}, the re-rank read the full vectors by {seq} sequential scans and \
             {probes} index scans fetching {fetched} rows, where 400 probes of one row each \
             are the plan; {} full vectors are visible",
            corpus.texts.len()
        );
        tx.rollback().await.unwrap();
    }
}

#[tokio::test]
async fn one_pool_of_candidates_covers_every_source_and_grows_with_the_limit() {
    // 4,000 Versions and 4,000 Summaries have bits. The re-rank probes one
    // full vector for each candidate, so its probes count the pool: 400 over
    // both sources, not 400 of each, or the limit when that is larger.
    let w = World::new().await;
    support::texts::load_plan_texts(&w).await;
    support::texts::embed_every_text(&w).await;
    let query = Rng::new(96).unit();
    for (limit, pool) in [(10, 400), (400, 400), (500, 500)] {
        for (setting, r, found) in support::texts::reads_of_call(
            &w,
            "gnomon.embedding",
            "select count(*) from gnomon.search_vector($1, $2, $3, null, $4)",
            &[
                (&w.tenant.0, Type::UUID),
                (&query, Type::FLOAT4_ARRAY),
                (&at(2024, 6, 1), Type::TIMESTAMPTZ),
                (&limit, Type::INT4),
            ],
        )
        .await
        {
            assert_eq!(found, i64::from(limit), "with {setting:?}");
            assert_eq!(
                (r.sequential_scans, r.index_scans),
                (0, pool),
                "with {setting:?}, a Search for {limit} results probed the full vectors by {r:?}"
            );
        }
    }
}

#[tokio::test]
async fn the_vector_branch_reads_the_search_text_and_source_of_each_result_by_key() {
    // Ten Versions and ten Summaries have a vector, among 4,000 of each, and
    // each query is near one of the two groups. The scan reads the 20 entries
    // of the covering index. Then the search text of each of the 10 results,
    // and its Version or Summary, must be looked up by key, with no other row
    // of those tables read. No timing is asserted.
    let w = World::new().await;
    support::texts::load_plan_texts(&w).await;
    let mut rng = Rng::new(86);
    let (versions, summaries) = (rng.unit(), rng.unit());
    let scope = Scope::new(SCOPE);
    for i in 0..10 {
        for (centre, text) in [
            (&versions, format!("alpha{i} beta{i} n{i}")),
            (&summaries, format!("alpha{i} gamma{i} s{i}")),
        ] {
            let hash = text_hash(&w, &text).await;
            let vector = rng.near(centre, 0.1);
            w.caller()
                .store_embedding(w.tenant, &scope, &hash, &vector)
                .await
                .unwrap();
        }
    }
    // Takes the index entries of the rows as they stood without bits away.
    support::texts::vacuum_until_clean(&w.db, "gnomon.search_text").await;

    for (query, table) in [
        (&versions, "gnomon.version"),
        (&summaries, "gnomon.summary"),
    ] {
        for (read, scans, entries) in [("gnomon.search_text", 11, 30), (table, 10, 10)] {
            let reads = support::texts::reads_of_call(
                &w,
                read,
                "select count(*) from gnomon.search_vector($1, $2, $3, null, 10)",
                &[
                    (&w.tenant.0, Type::UUID),
                    (query, Type::FLOAT4_ARRAY),
                    (&at(2024, 6, 1), Type::TIMESTAMPTZ),
                ],
            )
            .await;
            for (setting, r, found) in reads {
                assert_eq!(found, 10, "with {setting:?}");
                assert_eq!(
                    (r.sequential_scans, r.index_scans, r.index_entries),
                    (0, scans, entries),
                    "with {setting:?}, the branch read {read} for results of {table} by {r:?}, \
                     where one lookup by key of each of the 10 results is the plan, after the \
                     scan of the 20 rows with bits"
                );
            }
        }
    }
}

/// An Edge between two new Nodes whose current Version has `sentence`, and
/// that Version.
async fn edge_saying(w: &World, episode: EpisodeId, sentence: &str) -> (gnomon::EdgeId, VersionId) {
    let source = named(w, episode, "Source").await;
    let target = w
        .node(
            "company",
            episode,
            ValidTime::UNKNOWN,
            json!({ "name": "Target" }),
        )
        .await;
    let owns = w
        .edge(source, target, episode, ValidTime::UNKNOWN, json!({}))
        .await;
    let version = w.current_edge_version(owns, at(2024, 6, 1)).await;
    w.store_sentence(version, sentence).await;
    (owns, version)
}

#[tokio::test]
async fn a_vector_goes_at_commit_when_the_transaction_replaces_its_last_text_after_the_others() {
    // A vector is stored for a Sentence, and a transaction gives a new
    // Summary the same text, so the Summary takes the vector's bits. The
    // transaction then drops the Sentence, which leaves the vector in use by
    // the Summary, and replaces the Summary, which its own transaction may
    // do in place. Nothing uses the vector then.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let mut rng = Rng::new(89);
    let scope = Scope::new(SCOPE);
    let node = named(&w, e, "Acme").await;
    let summary_of = |content: &str| NewSummary {
        scope: scope.clone(),
        node,
        content: content.into(),
        as_of_valid: at(2024, 3, 1),
        citations: vec![DerivedCitation::of(e)],
    };
    let caller = w.caller();
    let mut left = vec![];

    // The Sentence is replaced.
    let (_, version) = edge_saying(&w, e, "Replaced").await;
    embed_text(&w, SCOPE, "Replaced", &rng.unit())
        .await
        .unwrap();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    tx.write_summary(&summary_of("Replaced")).await.unwrap();
    tx.store_sentence(version, "Another").await.unwrap();
    tx.write_summary(&summary_of("A Summary")).await.unwrap();
    tx.commit().await.unwrap();
    left.push(("Replaced", full_vectors_of(&w, "Replaced").await));

    // The Edge is erased, so the vector comes from an erased value.
    let (edge, _) = edge_saying(&w, e, "Erased").await;
    embed_text(&w, SCOPE, "Erased", &rng.unit()).await.unwrap();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    tx.write_summary(&summary_of("Erased")).await.unwrap();
    tx.erase_edge(edge).await.unwrap();
    tx.write_summary(&summary_of("Another Summary"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    left.push(("Erased", full_vectors_of(&w, "Erased").await));

    // An Alias uses it last, which no search text has, and the Node's new
    // Version is replaced.
    let (edge, _) = edge_saying(&w, e, "A name").await;
    embed_text(&w, SCOPE, "A name", &rng.unit()).await.unwrap();
    let patch = |alias: &str| {
        let props = json!({ "name": "Renamed", "aliases": [alias] });
        Patch::new(e, ValidTime::UNKNOWN, values(props))
    };
    let new_node = NewNode {
        tenant: Some(w.tenant),
        scope: scope.clone(),
        kind: "account".into(),
    };
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    let (renamed, _) = tx.create_node(&new_node, &patch("A name")).await.unwrap();
    tx.erase_edge(edge).await.unwrap();
    tx.write_node(renamed, &patch("Another name"))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    left.push(("A name", full_vectors_of(&w, "A name").await));

    assert_eq!(left, [("Replaced", 0), ("Erased", 0), ("A name", 0)]);

    // A replacement with the same text keeps the vector and its bits.
    let (edge, _) = edge_saying(&w, e, "Kept").await;
    let kept = rng.unit();
    embed_text(&w, SCOPE, "Kept", &kept).await.unwrap();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    tx.write_summary(&summary_of("Kept")).await.unwrap();
    tx.erase_edge(edge).await.unwrap();
    tx.write_summary(&summary_of("A draft")).await.unwrap();
    tx.write_summary(&summary_of("Kept")).await.unwrap();
    tx.commit().await.unwrap();
    assert_eq!(full_vectors_of(&w, "Kept").await, 1);
    assert!(
        !missing_texts(&w, SCOPE).await.contains(&"Kept".to_owned()),
        "the Summary has the bits of the vector kept"
    );
    assert_no_unused_full_vector(&w.db.admin().await).await;
}

/// Drives `call` until it finishes or a backend of the test's database waits
/// on a lock, and returns its output if it finished.
async fn until_done_or_waiting<F: Future + Unpin>(w: &World, call: &mut F) -> Option<F::Output> {
    until_done_or(w, 1, call).await
}

/// Drives `call` until it finishes or `waiting` backends of the test's
/// database wait on locks, and returns its output if it finished.
async fn until_done_or<F: Future + Unpin>(
    w: &World,
    waiting: i64,
    call: &mut F,
) -> Option<F::Output> {
    let admin = w.db.admin().await;
    loop {
        tokio::select! {
            done = &mut *call => return Some(done),
            _ = tokio::time::sleep(std::time::Duration::from_millis(20)) => {}
        }
        let found: i64 = admin
            .query_typed(
                "select count(*) from pg_stat_activity
                 where datname = current_database() and wait_event_type = 'Lock'",
                &[],
            )
            .await
            .unwrap()[0]
            .get(0);
        if found >= waiting {
            return None;
        }
    }
}

/// How a transaction removes the Sentence of an Edge Version.
#[derive(Debug, Clone, Copy)]
enum Removal {
    ReplaceSentence,
    EraseEdge,
    EraseEpisode,
}

#[tokio::test]
async fn overlapping_transactions_that_drop_the_last_two_uses_of_a_vector_delete_it() {
    drop_the_last_two_uses_of_a_vector_in_overlapping_transactions(None).await;
}

#[tokio::test]
async fn under_a_higher_default_isolation_overlapping_transactions_still_delete_the_vector() {
    // The second look at a full vector needs READ COMMITTED, and the Store
    // opens every transaction there whatever the default (ADR-0026, #132).
    for level in ["repeatable read", "serializable"] {
        drop_the_last_two_uses_of_a_vector_in_overlapping_transactions(Some(level)).await;
    }
}

/// Under the database's default isolation level, or `default_isolation`
/// when given.
async fn drop_the_last_two_uses_of_a_vector_in_overlapping_transactions(
    default_isolation: Option<&str>,
) {
    // Two Edge Versions, each of an Episode of its own, have one Sentence, so
    // they share its full vector. Two transactions overlap, and each drops
    // one of the two uses, by a Sentence that replaces it or by an Erasure.
    // Neither sees what the other dropped until it commits, so one must wait
    // for the other and then delete the vector. It comes from an erased value
    // in every case but the first.
    let w = World::with_default_isolation(default_isolation).await;
    let mut rng = Rng::new(90);
    let mut left = vec![];
    let removals = [
        Removal::ReplaceSentence,
        Removal::EraseEdge,
        Removal::EraseEpisode,
    ];
    for (first, second) in removals
        .into_iter()
        .flat_map(|first| removals.map(|second| (first, second)))
    {
        let text = format!("Shared by {first:?} and {second:?}");
        let mut uses = vec![];
        for _ in 0..2 {
            let episode = w.episode(at(2024, 1, 1), None).await;
            let (edge, version) = edge_saying(&w, episode, &text).await;
            uses.push((episode, edge, version));
        }
        embed_text(&w, SCOPE, &text, &rng.unit()).await.unwrap();
        let remove = async |tx: &mut gnomon::Transaction, how, (episode, edge, version)| match how {
            Removal::ReplaceSentence => tx.store_sentence(version, "Another").await,
            Removal::EraseEdge => tx.erase_edge(edge).await.map(|_| ()),
            Removal::EraseEpisode => tx.erase_episode(episode).await.map(|_| ()),
        };

        let caller = w.caller();
        let mut t1 = caller.transaction(w.tenant).await.unwrap();
        let mut t2 = caller.transaction(w.tenant).await.unwrap();
        remove(&mut t1, first, uses[0]).await.unwrap();
        let mut removing = Box::pin(remove(&mut t2, second, uses[1]));
        let done = until_done_or_waiting(&w, &mut removing).await;
        t1.commit().await.unwrap();
        match done {
            Some(done) => done.unwrap(),
            None => removing.as_mut().await.unwrap(),
        }
        drop(removing);
        t2.commit().await.unwrap();
        left.push((first, second, full_vectors_of(&w, &text).await));
    }
    assert!(
        left.iter().all(|(_, _, vectors)| *vectors == 0),
        "full vectors left after two overlapping transactions under {default_isolation:?}: {left:?}"
    );
    assert_no_unused_full_vector(&w.db.admin().await).await;
}

#[tokio::test]
async fn overlapping_erasures_delete_a_vector_of_a_scope_the_caller_cannot_see() {
    // Two Nodes of the support Scope are each joined by an Edge of billing,
    // which the support worker cannot see. The two Edges have one Sentence,
    // and no endpoint in common, so no Node's lock makes one Erasure wait for
    // the other. Two Erasures by that worker overlap, and each erases one
    // Node and so its Edge. Together they drop the last two uses of billing's
    // vector.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let billing = w
        .episode_in("billing", at(2024, 1, 2), "billing's Episode")
        .await;
    let mut nodes = vec![];
    for (i, name) in ["One", "Two"].into_iter().enumerate() {
        let node = named(&w, e, name).await;
        let target = w
            .node_in("billing", "company", billing, json!({ "name": "Target" }))
            .await;
        let edge = w
            .edge_in("billing", node, target, billing, json!({ "share": i }))
            .await;
        let version = w
            .seeing(support::erasure::ALL_SCOPES)
            .read_edge(w.tenant, edge, now())
            .await
            .unwrap()
            .unwrap()
            .id;
        w.store_sentence_in("billing", version.0, "Hidden").await;
        nodes.push(node);
    }
    embed_every_gap(&w, "billing", &mut Rng::new(100)).await;
    assert_eq!(full_vectors_of(&w, "Hidden").await, 1);

    let caller = w.caller();
    let mut t1 = caller.transaction(w.tenant).await.unwrap();
    let mut t2 = caller.transaction(w.tenant).await.unwrap();
    t1.erase_node(nodes[0]).await.unwrap();
    let mut erasing = Box::pin(t2.erase_node(nodes[1]));
    let done = until_done_or_waiting(&w, &mut erasing).await;
    t1.commit().await.unwrap();
    match done {
        Some(done) => done.unwrap(),
        None => erasing.as_mut().await.unwrap(),
    };
    drop(erasing);
    t2.commit().await.unwrap();
    assert_eq!(full_vectors_of(&w, "Hidden").await, 0);
    assert_no_unused_full_vector(&w.db.admin().await).await;
}

#[tokio::test]
async fn a_write_that_takes_a_vector_another_transaction_deletes_succeeds_without_it() {
    // A Sentence alone uses a vector. A transaction replaces it and so
    // deletes the vector. Before it commits, a single call writes a Summary
    // with the same text. It takes the vector's bits, and the foreign key
    // waits for the transaction. When that commits, the vector is gone. The
    // call must run again, and write the Summary with no bits.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let node = named(&w, e, "Acme").await;
    let (_, version) = edge_saying(&w, e, "Shared").await;
    embed_text(&w, SCOPE, "Shared", &Rng::new(91).unit())
        .await
        .unwrap();

    let caller = w.caller();
    let mut dropping = caller.transaction(w.tenant).await.unwrap();
    dropping.store_sentence(version, "Another").await.unwrap();
    let new_summary = NewSummary {
        scope: Scope::new(SCOPE),
        node,
        content: "Shared".into(),
        as_of_valid: at(2024, 3, 1),
        citations: vec![DerivedCitation::of(e)],
    };
    let mut writing = Box::pin(caller.write_summary(w.tenant, &new_summary));
    let done = until_done_or_waiting(&w, &mut writing).await;
    assert!(done.is_none(), "the write waits for the delete: {done:?}");
    dropping.commit().await.unwrap();
    writing.await.unwrap();
    assert_eq!(full_vectors_of(&w, "Shared").await, 0);
    assert!(
        missing_texts(&w, SCOPE)
            .await
            .contains(&"Shared".to_owned())
    );
}

#[tokio::test]
async fn a_call_that_deletes_a_vector_another_transaction_took_succeeds_and_keeps_it() {
    // The other order. A transaction writes a Summary that takes the vector
    // of the one Sentence. Then a single call, a new Sentence or an Erasure,
    // drops the Sentence. It sees no other use, and its delete of the vector
    // waits for the transaction. When that commits, the Summary uses the
    // vector. The call must run again, and keep the vector.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let mut rng = Rng::new(92);
    for how in [
        Removal::ReplaceSentence,
        Removal::EraseEdge,
        Removal::EraseEpisode,
    ] {
        let text = format!("Taken {how:?}");
        let node = named(&w, e, &format!("Node {how:?}")).await;
        let said = w.episode(at(2024, 1, 1), None).await;
        let (edge, version) = edge_saying(&w, said, &text).await;
        embed_text(&w, SCOPE, &text, &rng.unit()).await.unwrap();

        let caller = w.caller();
        let mut writing = caller.transaction(w.tenant).await.unwrap();
        writing
            .write_summary(&NewSummary {
                scope: Scope::new(SCOPE),
                node,
                content: text.clone(),
                as_of_valid: at(2024, 3, 1),
                citations: vec![DerivedCitation::of(e)],
            })
            .await
            .unwrap();
        let mut dropping = Box::pin(async {
            match how {
                Removal::ReplaceSentence => {
                    caller.store_sentence(w.tenant, version, "Another").await
                }
                Removal::EraseEdge => caller.erase_edge(w.tenant, edge).await.map(|_| ()),
                Removal::EraseEpisode => caller.erase_episode(w.tenant, said).await.map(|_| ()),
            }
        });
        let done = until_done_or_waiting(&w, &mut dropping).await;
        assert!(done.is_none(), "{how:?} waits for the write: {done:?}");
        writing.commit().await.unwrap();
        dropping.await.unwrap_or_else(|e| panic!("{how:?}: {e:?}"));
        assert_eq!(full_vectors_of(&w, &text).await, 1, "{how:?}");
        assert!(!missing_texts(&w, SCOPE).await.contains(&text), "{how:?}");
    }
    assert_no_unused_full_vector(&w.db.admin().await).await;
}

#[tokio::test]
async fn an_embedding_stored_while_its_stored_vector_is_deleted_is_stored_again() {
    // A Sentence uses a vector, and a race left a Summary of the same text
    // without bits. A call stores the text's embedding again: it finds the
    // vector, and then waits to give the Summary its bits, because a
    // transaction holds the Summary's row. Meanwhile the Sentence is
    // replaced, which deletes the vector. The call must run again and store
    // its own.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let mut rng = Rng::new(94);
    let node = named(&w, e, "Acme").await;
    let summary_of = |content: &str| NewSummary {
        scope: Scope::new(SCOPE),
        node,
        content: content.into(),
        as_of_valid: at(2024, 3, 1),
        citations: vec![DerivedCitation::of(e)],
    };
    let (_, version) = edge_saying(&w, e, "Shared").await;
    let caller = w.caller();
    let mut writing = caller.transaction(w.tenant).await.unwrap();
    writing.write_summary(&summary_of("Shared")).await.unwrap();
    embed_text(&w, SCOPE, "Shared", &rng.unit()).await.unwrap();
    writing.commit().await.unwrap();
    assert!(
        missing_texts(&w, SCOPE)
            .await
            .contains(&"Shared".to_owned())
    );

    let mut holding = caller.transaction(w.tenant).await.unwrap();
    holding.write_summary(&summary_of("Another")).await.unwrap();
    let again = rng.unit();
    let mut storing = Box::pin(embed_text(&w, SCOPE, "Shared", &again));
    let done = until_done_or_waiting(&w, &mut storing).await;
    assert!(
        done.is_none(),
        "the call waits for the Summary's row: {done:?}"
    );
    w.store_sentence(version, "Another Sentence").await;
    assert_eq!(full_vectors_of(&w, "Shared").await, 0);
    drop(holding);

    storing.await.unwrap();
    assert_eq!(full_vectors_of(&w, "Shared").await, 1);
    assert!(
        !missing_texts(&w, SCOPE)
            .await
            .contains(&"Shared".to_owned())
    );
}

/// Renames both foreign keys to a full vector in this test's database, so
/// a test of a conflict on them shows that no code reads their names
/// (ADR-0032).
async fn rename_the_full_vector_keys(w: &World) {
    w.db.admin()
        .await
        .batch_execute(
            "alter table gnomon.search_text
               rename constraint search_text_embedding to search_text_vector_renamed;
             alter table gnomon.node_name
               rename constraint node_name_embedding to node_name_vector_renamed;",
        )
        .await
        .unwrap();
}

/// Writes an `account` with `values` in the Scope `billing`, and stores a
/// vector of `text`, its Version's text, in that Scope. The message of a
/// conflict in another Scope names the text all the same: a vector is
/// stored per Scope.
async fn elsewhere(w: &World, values: Value, text: &str, rng: &mut Rng) {
    let e = w.episode_in("billing", at(2024, 1, 1), "an Episode").await;
    w.node_in("billing", "account", e, values).await;
    embed_text(w, "billing", text, &rng.unit()).await.unwrap();
}

/// Drives `call` until a backend whose statement holds `waiting` waits for a
/// lock that a backend whose last statement holds `holding` has, and returns
/// the call's output if it finished first.
async fn until_blocked_by<F: Future + Unpin>(
    w: &World,
    waiting: &str,
    holding: &str,
    call: &mut F,
) -> Option<F::Output> {
    let admin = w.db.admin().await;
    loop {
        tokio::select! {
            done = &mut *call => return Some(done),
            _ = tokio::time::sleep(std::time::Duration::from_millis(20)) => {}
        }
        let found: i64 = admin
            .query_typed(
                "select count(*) from pg_stat_activity a
                 where a.datname = current_database() and a.query like '%' || $1 || '%'
                   and exists (select from unnest(pg_blocking_pids(a.pid)) b(pid)
                               join pg_stat_activity h on h.pid = b.pid
                               where h.query like '%' || $2 || '%')",
                &[(&waiting, Type::TEXT), (&holding, Type::TEXT)],
            )
            .await
            .unwrap()[0]
            .get(0);
        if found > 0 {
            return None;
        }
    }
}

/// Asserts that a call that ran into a full vector's foreign key failed as a
/// conflict that can run again, and returns Postgres's message.
fn assert_full_vector_conflict(
    result: Result<impl std::fmt::Debug, gnomon::Error>,
    what: &str,
) -> String {
    match result {
        Err(gnomon::Error::Conflict(e)) => {
            assert_eq!(
                e.code(),
                Some(&tokio_postgres::error::SqlState::T_R_SERIALIZATION_FAILURE),
                "{what}"
            );
            e.as_db_error().unwrap().message().to_owned()
        }
        other => panic!("{what}: expected a conflict, got {other:?}"),
    }
}

/// The end of the message of a write whose search texts or name rows took
/// a full vector another transaction deleted: each text of the call that
/// has none stored now, by hash.
fn none_stored_now(hashes: &[&str]) -> String {
    let listed: Vec<String> = hashes
        .iter()
        .map(|h| format!("{h} in Scope {SCOPE}"))
        .collect();
    format!("which have none stored now: {}", listed.join(", "))
}

#[tokio::test]
async fn a_raw_sql_write_that_takes_a_vector_another_transaction_deletes_fails_with_40001() {
    // A Sentence alone uses a vector, and a transaction replaces it, which
    // deletes the vector. Raw SQL stores the same text as another Edge's
    // Sentence, so its search text takes the vector's bits, and the foreign
    // key waits for the transaction. When that commits, the vector is gone.
    // The call fails with the standard serialization failure, which a raw
    // caller's retry loop knows, and the message names the vector.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let (_, dropped) = edge_saying(&w, e, "Shared").await;
    let (_, taking) = edge_saying(&w, e, "Other").await;
    embed_text(&w, SCOPE, "Shared", &Rng::new(95).unit())
        .await
        .unwrap();

    let caller = w.caller();
    let mut dropping = caller.transaction(w.tenant).await.unwrap();
    dropping.store_sentence(dropped, "Another").await.unwrap();
    let mut client = w.db.login().await;
    let raw = w.raw(&mut client).await;
    let arguments: [(&(dyn tokio_postgres::types::ToSql + Sync), Type); 2] =
        [(&w.tenant.0, Type::UUID), (&taking.0, Type::UUID)];
    let mut writing =
        Box::pin(raw.query_typed("select gnomon.store_sentence($1, $2, 'Shared')", &arguments));
    let done = until_done_or_waiting(&w, &mut writing).await;
    assert!(done.is_none(), "the write waits for the delete: {done:?}");
    dropping.commit().await.unwrap();
    let err = writing.await.unwrap_err();
    assert_eq!(
        err.code(),
        Some(&tokio_postgres::error::SqlState::T_R_SERIALIZATION_FAILURE),
        "{err:?}"
    );
    let message = err.as_db_error().unwrap().message();
    let hash = text_hash(&w, "Shared").await;
    assert!(message.ends_with(&none_stored_now(&[&hash])), "{message}");
}

#[tokio::test]
async fn a_search_text_that_takes_a_vector_another_transaction_deletes_is_a_conflict_whatever_the_key_is_named()
 {
    // As above, through the Store, in a transaction the caller holds, so
    // nothing runs it again and the conflict comes back.
    let w = World::new().await;
    rename_the_full_vector_keys(&w).await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let node = named(&w, e, "Acme").await;
    let (_, version) = edge_saying(&w, e, "Shared").await;
    embed_text(&w, SCOPE, "Shared", &Rng::new(96).unit())
        .await
        .unwrap();

    let caller = w.caller();
    let mut dropping = caller.transaction(w.tenant).await.unwrap();
    dropping.store_sentence(version, "Another").await.unwrap();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    let summary = NewSummary {
        scope: Scope::new(SCOPE),
        node,
        content: "Shared".into(),
        as_of_valid: at(2024, 3, 1),
        citations: vec![DerivedCitation::of(e)],
    };
    let mut writing = Box::pin(tx.write_summary(&summary));
    let done = until_done_or_waiting(&w, &mut writing).await;
    assert!(done.is_none(), "the write waits for the delete: {done:?}");
    dropping.commit().await.unwrap();
    let message = assert_full_vector_conflict(writing.await, "the Summary's search text");
    let hash = text_hash(&w, "Shared").await;
    assert!(message.ends_with(&none_stored_now(&[&hash])), "{message}");
}

#[tokio::test]
async fn a_name_that_takes_a_vector_another_transaction_deletes_is_a_conflict_whatever_the_key_is_named()
 {
    // The Alias alone has the text, so only its name row takes the vector:
    // the Version's text is its name and Alias on two lines.
    let w = World::new().await;
    rename_the_full_vector_keys(&w).await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let node = named(&w, e, "Holder").await;
    let (_, version) = edge_saying(&w, e, "Shared").await;
    let mut rng = Rng::new(97);
    for text in ["Shared", "Holder"] {
        embed_text(&w, SCOPE, text, &rng.unit()).await.unwrap();
    }
    // Another Scope the writer sees keeps a vector of the Alias's text.
    elsewhere(&w, json!({ "name": "Shared" }), "Shared", &mut rng).await;

    let caller = w.caller();
    let mut dropping = caller.transaction(w.tenant).await.unwrap();
    dropping.store_sentence(version, "Another").await.unwrap();
    let mut tx = w
        .seeing(&[SCOPE, "billing"])
        .transaction(w.tenant)
        .await
        .unwrap();
    let patch = Patch::new(
        e,
        ValidTime::UNKNOWN,
        values(json!({ "aliases": ["Shared"] })),
    );
    let mut writing = Box::pin(tx.write_node(node, &patch));
    let done = until_done_or_waiting(&w, &mut writing).await;
    assert!(done.is_none(), "the write waits for the delete: {done:?}");
    dropping.commit().await.unwrap();
    let message = assert_full_vector_conflict(writing.await, "the Alias's name row");
    // The name keeps its vector, so the message names the Alias alone.
    let shared = text_hash(&w, "Shared").await;
    assert!(message.ends_with(&none_stored_now(&[&shared])), "{message}");
}

#[tokio::test]
async fn a_write_of_several_search_texts_names_only_the_text_whose_vector_was_deleted() {
    // A patch over part of a Node's Valid time writes three Versions in one
    // statement: two with the name alone, whose text has a vector, and one
    // with an Alias too, whose text another transaction's Sentence alone
    // used, and which that transaction deletes. A name without a vector
    // takes none, so the name rows go in. The search texts fail on the key,
    // and the message names the one text with no vector stored.
    let w = World::new().await;
    rename_the_full_vector_keys(&w).await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let node = named(&w, e, "Holder").await;
    let (_, version) = edge_saying(&w, e, "Holder\nShared").await;
    let mut rng = Rng::new(100);
    for text in ["Holder\nShared", "Holder"] {
        embed_text(&w, SCOPE, text, &rng.unit()).await.unwrap();
    }
    // Another Scope the writer sees keeps a vector of the deleted text.
    elsewhere(
        &w,
        json!({ "name": "Holder", "aliases": ["Shared"] }),
        "Holder\nShared",
        &mut rng,
    )
    .await;

    let caller = w.caller();
    let mut dropping = caller.transaction(w.tenant).await.unwrap();
    dropping.store_sentence(version, "Another").await.unwrap();
    let mut tx = w
        .seeing(&[SCOPE, "billing"])
        .transaction(w.tenant)
        .await
        .unwrap();
    let patch = Patch::new(
        e,
        ValidTime::between(at(2024, 3, 1), at(2024, 4, 1)),
        values(json!({ "aliases": ["Shared"] })),
    );
    let mut writing = Box::pin(tx.write_node(node, &patch));
    let done = until_done_or_waiting(&w, &mut writing).await;
    assert!(done.is_none(), "the write waits for the delete: {done:?}");
    dropping.commit().await.unwrap();
    let message = assert_full_vector_conflict(writing.await, "the Versions' search texts");
    let deleted = text_hash(&w, "Holder\nShared").await;
    assert!(
        message.ends_with(&none_stored_now(&[&deleted])),
        "{message}"
    );
}

#[tokio::test]
async fn a_delete_of_a_vector_another_transaction_took_is_a_conflict_whatever_the_key_is_named() {
    // A transaction writes a Summary that takes the vector of the one
    // Sentence. Then a transaction the caller holds replaces the Sentence,
    // sees no other use, and its delete of the vector waits. When the first
    // commits, the Summary uses the vector.
    let w = World::new().await;
    rename_the_full_vector_keys(&w).await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let node = named(&w, e, "Acme").await;
    let (_, version) = edge_saying(&w, e, "Shared").await;
    embed_text(&w, SCOPE, "Shared", &Rng::new(98).unit())
        .await
        .unwrap();

    let caller = w.caller();
    let mut writing = caller.transaction(w.tenant).await.unwrap();
    writing
        .write_summary(&NewSummary {
            scope: Scope::new(SCOPE),
            node,
            content: "Shared".into(),
            as_of_valid: at(2024, 3, 1),
            citations: vec![DerivedCitation::of(e)],
        })
        .await
        .unwrap();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    let mut dropping = Box::pin(tx.store_sentence(version, "Another"));
    let done = until_done_or_waiting(&w, &mut dropping).await;
    assert!(done.is_none(), "the delete waits for the write: {done:?}");
    writing.commit().await.unwrap();
    let message = assert_full_vector_conflict(dropping.await, "the delete of the vector");
    let hash = text_hash(&w, "Shared").await;
    assert!(
        message.contains(&format!(
            "the full vector of the text {hash} in Scope {SCOPE}"
        )),
        "{message}"
    );
}

#[tokio::test]
async fn bits_given_from_a_vector_another_transaction_deletes_are_a_conflict_whatever_the_key_is_named()
 {
    // A race left a Summary of the Sentence's text without bits. A
    // transaction the caller holds stores the text's embedding: it finds the
    // vector stored and waits to give the Summary its bits, because the
    // operator holds the Summary's search text. Meanwhile a transaction
    // replaces the Sentence and deletes the vector, which nothing else uses.
    // When the operator lets go, the bits come from the vector, and their
    // foreign key waits for the delete, which then commits.
    let w = World::new().await;
    rename_the_full_vector_keys(&w).await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let node = named(&w, e, "Acme").await;
    let (_, version) = edge_saying(&w, e, "Shared").await;
    let caller = w.caller();
    let mut writing = caller.transaction(w.tenant).await.unwrap();
    let summary = writing
        .write_summary(&NewSummary {
            scope: Scope::new(SCOPE),
            node,
            content: "Shared".into(),
            as_of_valid: at(2024, 3, 1),
            citations: vec![DerivedCitation::of(e)],
        })
        .await
        .unwrap();
    let mut rng = Rng::new(99);
    embed_text(&w, SCOPE, "Shared", &rng.unit()).await.unwrap();
    writing.commit().await.unwrap();
    assert!(
        missing_texts(&w, SCOPE)
            .await
            .contains(&"Shared".to_owned())
    );

    let mut operator = w.db.admin().await;
    let holding = operator.transaction().await.unwrap();
    holding
        .query_typed(
            "select from gnomon.search_text t where t.summary_id = $1 for update",
            &[(&summary.0, Type::UUID)],
        )
        .await
        .unwrap();
    let hash = text_hash(&w, "Shared").await;
    let again = rng.unit();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    let scope = Scope::new(SCOPE);
    let mut storing = Box::pin(tx.store_embedding(&scope, &hash, &again));
    let done = until_done_or_waiting(&w, &mut storing).await;
    assert!(
        done.is_none(),
        "the call waits for the Summary's row: {done:?}"
    );
    let mut dropping = caller.transaction(w.tenant).await.unwrap();
    dropping.store_sentence(version, "Another").await.unwrap();
    holding.commit().await.unwrap();
    let done = until_blocked_by(&w, "store_embedding", "store_sentence", &mut storing).await;
    assert!(done.is_none(), "the bits wait for the delete: {done:?}");
    dropping.commit().await.unwrap();
    let message = assert_full_vector_conflict(storing.await, "the Summary's bits");
    assert!(
        message.contains(&format!(
            "the full vector of the text {hash} in Scope {SCOPE}"
        )),
        "{message}"
    );
}

/// The first of `stem 0`, `stem 1` and so on whose hash is after that of
/// `text`, so an Erasure checks its full vector after that of `text`.
async fn checked_after(w: &World, stem: &str, text: &str) -> String {
    let bound = text_hash(w, text).await;
    let mut i = 0;
    loop {
        let name = format!("{stem} {i}");
        if text_hash(w, &name).await > bound {
            return name;
        }
        i += 1;
    }
}

/// A transaction that takes the full vectors of `texts`, each for a Summary
/// of a Node of its own, so a delete of one of them waits for it.
async fn holding(w: &World, episode: EpisodeId, texts: &[&str]) -> gnomon::Transaction {
    let caller = w.caller();
    let mut nodes = vec![];
    for text in texts {
        nodes.push(named(w, episode, &format!("holds {text}")).await);
    }
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    for (text, node) in texts.iter().zip(nodes) {
        tx.write_summary(&NewSummary {
            scope: Scope::new(SCOPE),
            node,
            content: (*text).into(),
            as_of_valid: at(2024, 3, 1),
            citations: vec![DerivedCitation::of(episode)],
        })
        .await
        .unwrap();
    }
    tx
}

/// A Node that shows `shown` and the Alias `alias`, and the Episode that
/// says so. Another Episode, recorded later with an earlier Reference time,
/// names it `hidden`, so erasing the first gives it that name.
async fn renamed_by_erasure(
    w: &World,
    shown: &str,
    alias: &str,
    hidden: &str,
) -> (NodeId, EpisodeId) {
    let winner = w.episode(at(2024, 2, 1), None).await;
    let loser = w.episode(at(2024, 1, 1), None).await;
    let node = w
        .node(
            "account",
            winner,
            ValidTime::UNKNOWN,
            json!({ "name": shown, "aliases": [alias] }),
        )
        .await;
    w.write(node, loser, ValidTime::UNKNOWN, json!({ "name": hidden }))
        .await;
    (node, winner)
}

#[tokio::test]
async fn an_erasure_that_waits_for_a_vector_has_deleted_none_that_a_replay_takes() {
    // Erasing the Episode that names P "Zed" replays the name "Amy", which
    // only Q has a vector for. Q has the Alias "Zed" too. The first Erasure
    // locks the vector of "Zed", and a third transaction holds it there. The
    // second erases Q. It must not delete the vector of "Amy" and then wait
    // for that of "Zed", because the replay would wait for "Amy". The replay
    // takes the vector of "Amy" first, so the second fails with a
    // serialization failure, which a single call runs again, and not with a
    // deadlock.
    let w = World::new().await;
    let e = w.episode(at(2023, 1, 1), None).await;
    let mut rng = Rng::new(97);
    let amy = "Amy";
    let zed = checked_after(&w, "Zed", amy).await;
    let late = checked_after(&w, "Late", &zed).await;
    let (_, a1) = renamed_by_erasure(&w, &zed, &late, amy).await;
    let q = w
        .node(
            "account",
            e,
            ValidTime::UNKNOWN,
            json!({ "name": amy, "aliases": [zed] }),
        )
        .await;
    for text in [amy, &zed, &late] {
        embed_text(&w, SCOPE, text, &rng.unit()).await.unwrap();
    }
    let held = holding(&w, e, &[&late]).await;
    let caller = w.caller();
    let mut ta = caller.transaction(w.tenant).await.unwrap();
    let mut a = Box::pin(async {
        ta.erase_episode(a1).await?;
        ta.commit().await
    });
    assert!(until_done_or(&w, 1, &mut a).await.is_none());
    let mut tb = caller.transaction(w.tenant).await.unwrap();
    let mut b = Box::pin(async {
        tb.erase_node(q).await?;
        tb.commit().await
    });
    assert!(until_done_or(&w, 2, &mut b).await.is_none());
    drop(held);
    let (a, b) = tokio::join!(a, b);
    a.unwrap();
    let refused = b.unwrap_err();
    assert_eq!(
        refused.sqlstate().map(|c| c.code()),
        Some("40001"),
        "{refused:?}"
    );
    caller.erase_node(w.tenant, q).await.unwrap();
    assert_eq!(full_vectors_of(&w, amy).await, 1);
    assert_eq!(full_vectors_of(&w, &zed).await, 0);
    assert_no_unused_full_vector(&w.db.admin().await).await;
}

#[tokio::test]
async fn a_sentence_replaced_while_its_version_is_closed_does_not_deadlock() {
    // Replacing a Sentence deletes its search text and writes it again,
    // which needs the Version's key. Closing the Version changes that key,
    // which updates the search text. A third transaction takes the
    // Sentence's vector, so the replacement waits between its delete and its
    // write, while the Version is closed. The replacement and the close must
    // not wait for each other.
    // Another Edge, written first, has its own lock.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let node = named(&w, e, "Acme").await;
    edge_saying(&w, e, "Other").await;
    let (edge, version) = edge_saying(&w, e, "Shared").await;
    embed_text(&w, SCOPE, "Shared", &Rng::new(93).unit())
        .await
        .unwrap();

    let caller = w.caller();
    let mut taking = caller.transaction(w.tenant).await.unwrap();
    taking
        .write_summary(&NewSummary {
            scope: Scope::new(SCOPE),
            node,
            content: "Shared".into(),
            as_of_valid: at(2024, 3, 1),
            citations: vec![DerivedCitation::of(e)],
        })
        .await
        .unwrap();
    let mut t1 = caller.transaction(w.tenant).await.unwrap();
    let mut t2 = caller.transaction(w.tenant).await.unwrap();
    let mut replacing = Box::pin(async {
        t1.store_sentence(version, "Another").await?;
        t1.commit().await
    });
    let done = until_done_or(&w, 1, &mut replacing).await;
    assert!(done.is_none(), "the replacement waits: {done:?}");
    let patch = Patch::new(e, ValidTime::UNKNOWN, values(json!({ "share": 5 })));
    let mut closing = Box::pin(async {
        t2.write_edge(edge, &patch).await?;
        t2.commit().await
    });
    let done = until_done_or(&w, 2, &mut closing).await;
    assert!(done.is_none(), "the close waits: {done:?}");
    drop(taking);

    let (replaced, closed) = tokio::join!(replacing, closing);
    replaced.unwrap();
    closed.unwrap();
    assert_no_unused_full_vector(&w.db.admin().await).await;
}

#[tokio::test]
async fn a_sentence_stored_while_its_edge_is_erased_waits_and_is_refused() {
    // The Erasure has deleted the Edge's rows and not committed. A Sentence
    // stored for its Version must wait for it, and then be refused as one
    // for a Version that does not exist.
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let (edge, version) = edge_saying(&w, e, "Erased").await;
    let caller = w.caller();
    let mut erasing = caller.transaction(w.tenant).await.unwrap();
    erasing.erase_edge(edge).await.unwrap();
    let mut storing = Box::pin(caller.store_sentence(w.tenant, version, "Too late"));
    let done = until_done_or_waiting(&w, &mut storing).await;
    assert!(done.is_none(), "the Sentence waits: {done:?}");
    erasing.commit().await.unwrap();
    let refused = storing.await.unwrap_err();
    assert!(
        matches!(refused, gnomon::Error::InvalidWrite(_)),
        "{refused:?}"
    );
    assert_eq!(count(&w, "select count(*) from gnomon.sentence").await, 0);
}

#[tokio::test]
async fn the_vector_branch_scans_the_covering_index_when_every_row_has_bits() {
    // Every search text has bits, so the scan returns a large part of the
    // table's rows and the planner prefers to scan the whole table, which is
    // wider than the index. The scan must read the covering index and no row
    // of the table. No timing is asserted.
    let w = World::new().await;
    let mut rng = Rng::new(87);
    let centres = support::vectors::subtopics(&mut rng, 1, 4);
    let mut corpus = support::vectors::Corpus::default();
    support::vectors::load(
        &w.db,
        &mut corpus,
        w.tenant,
        SCOPE,
        1_000,
        &centres,
        &mut rng,
    )
    .await;
    // The scan fetches no row from a page marked all-visible.
    support::texts::vacuum_until_clean(&w.db, "gnomon.search_text").await;
    let with_bits = count(
        &w,
        "select count(*) from gnomon.search_text where q is not null",
    )
    .await;
    let as_of = prototype_now();
    for (setting, r, found) in support::texts::reads_of_call(
        &w,
        "gnomon.search_text",
        "select count(*) from gnomon.search_vector($1, $2, $3, $4, 10)",
        &[
            (&w.tenant.0, Type::UUID),
            (&rng.near(&centres[0], 0.6), Type::FLOAT4_ARRAY),
            (&as_of.valid_at, Type::TIMESTAMPTZ),
            (&as_of.known_at, Type::TIMESTAMPTZ),
        ],
    )
    .await
    {
        assert_eq!(found, 10, "with {setting:?}");
        assert_eq!(
            (r.sequential_scans, r.rows_fetched, r.index_entries),
            (0, 10, with_bits + 10),
            "with {setting:?}, the branch read the search texts by {r:?}, where one scan of \
             the {with_bits} entries of the covering index, and one lookup by key of each of \
             the 10 results, is the plan"
        );
    }
}

#[tokio::test]
async fn the_cleanup_of_a_replaced_text_reads_its_full_vector_and_what_uses_it_by_key() {
    // A Sentence replaced by another deletes the first one's full vector. The
    // Scope has 8,000 other search texts and 4,000 names, each with a full
    // vector, and the tables have no statistics, as in a new Store. That is
    // the state in which the planner chose an index that does not hold the
    // hash. The cleanup must read only the entries of the replaced text, in
    // the full vectors, the search texts and the names. No timing is asserted.
    let w = World::new().await;
    support::texts::load_plan_texts(&w).await;
    support::texts::embed_every_text(&w).await;
    assert_eq!(
        count(
            &w,
            "select count(*) from gnomon.node_name where embedded_hash is not null"
        )
        .await,
        4_000
    );
    let e = w.episode(at(2024, 1, 1), None).await;
    let mut rng = Rng::new(88);
    let a = named(&w, e, "Source").await;
    let b = w
        .node(
            "company",
            e,
            ValidTime::UNKNOWN,
            json!({ "name": "Target" }),
        )
        .await;
    let owns = w.edge(a, b, e, ValidTime::UNKNOWN, json!({})).await;
    let version = w.current_edge_version(owns, at(2024, 6, 1)).await;
    w.store_sentence(version, "One Sentence").await;
    embed_text(&w, SCOPE, "One Sentence", &rng.unit())
        .await
        .unwrap();
    forget_statistics(&w).await;
    assert_write_reads_by_key(
        &w,
        "replacing one Sentence",
        "select gnomon.store_sentence($1, $2, 'Another Sentence')",
        &[(&w.tenant.0, Type::UUID), (&version.0, Type::UUID)],
    )
    .await;
}

#[tokio::test]
async fn a_write_finds_the_search_text_it_wrote_by_key() {
    // A write checks that its source has no search text before it writes
    // one, and that it has one after. The Scope has 8,000 other search texts
    // and 4,000 names, each with a full vector, and the tables have no
    // statistics. The write must read only the entries of its own source and
    // text. No timing is asserted.
    let w = World::new().await;
    support::texts::load_plan_texts(&w).await;
    support::texts::embed_every_text(&w).await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let node = named(&w, e, "Summarised").await;
    forget_statistics(&w).await;
    assert_write_reads_by_key(
        &w,
        "writing one Summary",
        "select gnomon.write_summary($1, $2, $3, 'A new Summary', '2024-03-01', array[$4::uuid],
                                     null, null)",
        &[
            (&w.tenant.0, Type::UUID),
            (&SCOPE, Type::TEXT),
            (&node.0, Type::UUID),
            (&e.0, Type::UUID),
        ],
    )
    .await;
}

/// Leaves the full vectors, the search texts and the names with no statistics,
/// as in a new Store.
async fn forget_statistics(w: &World) {
    w.db.admin()
        .await
        .batch_execute(
            "delete from pg_statistic where starelid in ('gnomon.embedding'::regclass,
                 'gnomon.search_text'::regclass, 'gnomon.node_name'::regclass);
             update pg_class set reltuples = -1, relpages = 0
             where oid in ('gnomon.embedding'::regclass, 'gnomon.search_text'::regclass,
                           'gnomon.node_name'::regclass)",
        )
        .await
        .unwrap();
}

/// Runs `call` under each of the plan settings, rolls it back, and checks
/// that it read the full vectors, the search texts and the names only by key.
async fn assert_write_reads_by_key(
    w: &World,
    what: &str,
    call: &str,
    params: &[(&(dyn tokio_postgres::types::ToSql + Sync), Type)],
) {
    for (table, most) in [
        ("gnomon.embedding", 10),
        ("gnomon.search_text", 30),
        ("gnomon.node_name", 10),
    ] {
        let mut client = w.db.login().await;
        for setting in support::texts::PLAN_SETTINGS {
            let tx = w.raw(&mut client).await;
            if !setting.is_empty() {
                tx.batch_execute(setting).await.unwrap();
            }
            let before = support::texts::reads(&tx, table).await;
            tx.execute_typed(call, params).await.unwrap();
            let r = support::texts::reads(&tx, table).await - before;
            tx.rollback().await.unwrap();
            assert!(
                r.sequential_scans == 0 && r.index_entries <= most,
                "with {setting:?}, {what} read {table} by {r:?}, where at most {most} entries, \
                 found by key, is the plan"
            );
        }
    }
}

/// How many full vectors of `text` are stored, past RLS.
async fn full_vectors_of(w: &World, text: &str) -> i64 {
    let hash = text_hash(w, text).await;
    w.db.admin()
        .await
        .query_typed(
            "select count(*) from gnomon.embedding where text_hash = $1",
            &[(&hash, Type::TEXT)],
        )
        .await
        .unwrap()[0]
        .get(0)
}

#[tokio::test]
async fn erasure_deletes_the_embeddings_of_erased_and_recomputed_text_and_keeps_a_shared_full_vector()
 {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let e = w.episode(at(2024, 2, 1), None).await;
    // x, which only E describes, has the same text as y, which only F
    // describes, so they share a full vector. z, which only E describes, has
    // a text of its own. E also names v, which F describes, differently for a
    // while, so the Erasure recomputes v. A Summary and a Community that cite
    // E have texts of their own, and another Summary that does has y's.
    let x = named(&w, e, "shared").await;
    let y = named(&w, f, "shared").await;
    let z = named(&w, e, "erased only").await;
    let v = named(&w, f, "basic").await;
    w.write(
        v,
        e,
        ValidTime::between(at(2024, 3, 1), at(2024, 6, 1)),
        json!({ "name": "erased name" }),
    )
    .await;
    summary(&w, y, "erased Summary", e).await;
    summary(&w, v, "shared", e).await;
    w.caller()
        .write_community(
            w.tenant,
            &NewCommunity {
                scope: Scope::new(SCOPE),
                replaces: vec![],
                inherits: None,
                members: vec![y],
                content: "erased Community".into(),
                as_of_valid: at(2024, 3, 1),
                citations: vec![DerivedCitation::of(e)],
            },
        )
        .await
        .unwrap();
    let vectors = embed_every_gap(&w, SCOPE, &mut Rng::new(8)).await;
    assert_eq!(
        full_vectors_of(&w, "shared").await,
        1,
        "x, y and a Summary share one full vector"
    );

    w.erase(e).await;

    // y keeps its bits and the full vector it shared; x's row went with x.
    let found = nearest(
        &w.caller(),
        &w,
        &vectors["shared"],
        AsOf::current(at(2024, 4, 1)),
    )
    .await;
    assert_eq!(
        found.iter().map(|c| c.of).collect::<Vec<_>>(),
        vec![Versioned::Node(y), Versioned::Node(v)],
        "y by the shared full vector, then v by its own"
    );
    assert!(found[0].value.abs() < 1e-5);
    assert!(found[1].value > 1e-3);
    assert_eq!(full_vectors_of(&w, "shared").await, 1);
    // The full vectors only E's texts used are gone. v's recomputed
    // Versions have F's text again, so they keep its full vector and are no
    // gap (#191).
    for text in [
        "erased only",
        "erased name",
        "erased Summary",
        "erased Community",
    ] {
        assert_eq!(
            full_vectors_of(&w, text).await,
            0,
            "the full vector of {text:?} is left"
        );
    }
    assert_eq!(full_vectors_of(&w, "basic").await, 1);
    assert_eq!(missing_texts(&w, SCOPE).await, [""; 0]);
    let survivors = w.versions_of(&[v.0]).await;
    assert!(!survivors.is_empty());
    support::erasure::assert_no_residue(
        &w.db.admin().await,
        &support::erasure::Residue {
            episodes: &[e.0],
            nodes: &[x.0, z.0],
            recomputed: &survivors,
            markers: &["erased only", "erased name"],
            ..Default::default()
        },
    )
    .await;
}

#[tokio::test]
async fn erasing_a_node_deletes_the_embeddings_of_its_edge_in_a_scope_the_caller_cannot_see() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let billing = w
        .episode_in("billing", at(2024, 1, 2), "billing's Episode")
        .await;
    // x, of the support Scope, is joined by two Edges of billing, which the
    // support worker cannot see. One has the same Sentence as a third Edge,
    // which the Erasure leaves, and the other its own. A Summary of x in
    // billing has a text of its own too.
    let x = named(&w, e, "x").await;
    let other = w
        .node_in("billing", "account", billing, json!({ "name": "other" }))
        .await;
    let acme = w
        .node_in("billing", "company", billing, json!({ "name": "Acme" }))
        .await;
    let mut edges = vec![];
    for (from, sentence) in [(x, "shared"), (other, "shared"), (x, "alone")] {
        let kind_share = json!({ "share": edges.len() });
        let edge = w.edge_in("billing", from, acme, billing, kind_share).await;
        let version = w
            .seeing(support::erasure::ALL_SCOPES)
            .read_edge(w.tenant, edge, now())
            .await
            .unwrap()
            .unwrap()
            .id;
        w.store_sentence_in("billing", version.0, sentence).await;
        edges.push(edge);
    }
    let [erased, kept, alone] = edges[..] else {
        unreachable!()
    };
    let hidden = w
        .seeing(support::erasure::ALL_SCOPES)
        .write_summary(
            w.tenant,
            &NewSummary {
                scope: Scope::new("billing"),
                node: x,
                content: "hidden Summary".into(),
                as_of_valid: at(2024, 3, 1),
                citations: vec![DerivedCitation::of(billing)],
            },
        )
        .await
        .unwrap();
    let mut rng = Rng::new(9);
    embed_every_gap(&w, SCOPE, &mut rng).await;
    let vectors = embed_every_gap(&w, "billing", &mut rng).await;
    let mut erased_ids: Vec<uuid::Uuid> = vec![x.0, erased.0, alone.0, hidden.0];
    erased_ids.extend(w.versions_of(&erased_ids).await);
    let before = support::erasure::every_row(&w.db.admin().await).await;

    let erasure = w.erase_node(x).await;
    assert!(erasure.erased_nodes.contains(&x));

    let found = nearest(&w.worker_in("billing"), &w, &vectors["shared"], now()).await;
    let of: Vec<Versioned> = found.iter().map(|c| c.of).collect();
    assert!(of.contains(&Versioned::Edge(kept)), "{of:?}");
    assert!(!of.contains(&Versioned::Edge(erased)), "{of:?}");
    assert!(!of.contains(&Versioned::Edge(alone)), "{of:?}");
    assert_eq!(
        full_vectors_of(&w, "shared").await,
        1,
        "the full vector the kept Edge uses stays"
    );
    for text in ["x", "alone", "hidden Summary"] {
        assert_eq!(
            full_vectors_of(&w, text).await,
            0,
            "the full vector of {text:?}, which only erased rows used, is gone"
        );
    }
    support::erasure::assert_only_removed(&w.db.admin().await, &before, &erased_ids).await;
}
