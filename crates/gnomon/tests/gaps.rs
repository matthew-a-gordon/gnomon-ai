//! Seam 1 for the gap listing (`0004_search.sql`): for one Scope, what
//! `maintain` repairs. That is the Edge Versions without a Sentence, the
//! texts without an embedding, each listed once with its hash and itself, and
//! the Nodes and Communities without a current Summary, through the Rust
//! core's Store API against real Postgres. The listing is paged by key, in
//! one order on every call. The adversarial cases live in sql_boundary.rs.

#![allow(clippy::unwrap_used)]

mod support;

use std::collections::HashSet;

use gnomon::{
    AsOf, Bound, BoundSide, BoundStatement, Caller, CommunityId, DerivedCitation, EpisodeId, Gap,
    GapPage, NewCommunity, NewSummary, NodeId, Precision, Scope, ValidTime, VersionId,
};
use serde_json::json;
use support::erasure::{SCOPE, World, at};
use support::vectors::{Rng, embed_text, text_hash};
use tokio_postgres::types::Type;
use uuid::Uuid;

/// Every gap of `scope` the caller sees, one page after another.
async fn all_gaps(caller: &Caller<'_>, w: &World, scope: &str) -> Vec<Gap> {
    let mut out = Vec::new();
    let mut after = None;
    loop {
        let page: GapPage = caller
            .list_gaps(w.tenant, &Scope::new(scope), after.as_ref(), 1000)
            .await
            .unwrap();
        out.extend(page.gaps);
        match page.next {
            Some(next) => after = Some(next),
            None => return out,
        }
    }
}

async fn gaps(w: &World) -> Vec<Gap> {
    let gaps = all_gaps(&w.caller(), w, SCOPE).await;
    assert_ordered(&gaps);
    gaps
}

/// The order the listing promises: by kind, in the order of [`kind_rank`],
/// then by ID, or by hash for the missing embeddings, which have no ID.
fn assert_ordered(gaps: &[Gap]) {
    let keys: Vec<(usize, Uuid, String)> = gaps.iter().map(key).collect();
    for pair in keys.windows(2) {
        assert!(pair[0] < pair[1], "out of order: {pair:?} in {gaps:?}");
    }
}

fn kind_rank(g: &Gap) -> usize {
    match g {
        Gap::Sentence { .. } => 0,
        Gap::Embedding { .. } => 1,
        Gap::Summary { .. } => 2,
        Gap::Community { .. } => 3,
        _ => panic!("a gap variant this test does not know: {g:?}"),
    }
}

fn key(g: &Gap) -> (usize, Uuid, String) {
    let (id, hash) = match g {
        Gap::Sentence { version, .. } => (version.0, String::new()),
        Gap::Embedding { text_hash, .. } => (Uuid::nil(), text_hash.clone()),
        Gap::Summary { node } => (node.0, String::new()),
        Gap::Community { community } => (community.0, String::new()),
        _ => panic!("a gap variant this test does not know: {g:?}"),
    };
    (kind_rank(g), id, hash)
}

/// The gap of `text`'s missing embedding.
async fn embedding(w: &World, text: &str) -> Gap {
    Gap::Embedding {
        text_hash: text_hash(w, text).await,
        text: text.into(),
    }
}

/// The gaps of the missing embeddings of `texts`.
async fn embeddings(w: &World, texts: &[&str]) -> Vec<Gap> {
    let mut out = vec![];
    for text in texts {
        out.push(embedding(w, text).await);
    }
    out
}

fn set(gaps: Vec<Gap>) -> HashSet<Gap> {
    gaps.into_iter().collect()
}

async fn summary(w: &World, node: NodeId, content: &str, episode: EpisodeId) -> gnomon::SummaryId {
    w.caller()
        .write_summary(
            w.tenant,
            &NewSummary {
                scope: Scope::new(SCOPE),
                node,
                content: content.into(),
                as_of_valid: at(2024, 6, 1),
                citations: vec![DerivedCitation::of(episode)],
            },
        )
        .await
        .unwrap()
}

async fn community(
    w: &World,
    replaces: Vec<CommunityId>,
    members: Vec<NodeId>,
    episode: EpisodeId,
) -> CommunityId {
    community_in(&w.caller(), w, SCOPE, replaces, members, episode).await
}

/// As [`community`], in `scope`, written by `caller`.
async fn community_in(
    caller: &Caller<'_>,
    w: &World,
    scope: &str,
    replaces: Vec<CommunityId>,
    members: Vec<NodeId>,
    episode: EpisodeId,
) -> CommunityId {
    caller
        .write_community(
            w.tenant,
            &NewCommunity {
                scope: Scope::new(scope),
                replaces,
                inherits: None,
                members,
                content: "A group.".into(),
                as_of_valid: at(2024, 6, 1),
                citations: vec![DerivedCitation::of(episode)],
            },
        )
        .await
        .unwrap()
}

#[tokio::test]
async fn each_kind_of_gap_is_listed_until_it_is_repaired() {
    let w = World::new().await;
    let mut rng = Rng::new(126);
    let f = w.episode(at(2024, 1, 1), None).await;
    let ada = w
        .node("account", f, ValidTime::UNKNOWN, json!({ "name": "Ada" }))
        .await;
    let acme = w
        .node(
            "company",
            f,
            ValidTime::UNKNOWN,
            json!({ "name": "Acme", "aliases": ["ACME Corp"] }),
        )
        .await;
    let owns = w
        .edge(ada, acme, f, ValidTime::UNKNOWN, json!({ "share": 7 }))
        .await;
    let edge_version = w.current_edge_version(owns, at(2024, 6, 1)).await;
    let summaries = [Gap::Summary { node: ada }, Gap::Summary { node: acme }];

    // Ada's text is her name, one text, and Acme's is its name and Alias.
    // The Edge Version has no text to embed yet.
    let mut expected = embeddings(&w, &["Ada", "Acme", "ACME Corp", "Acme\nACME Corp"]).await;
    expected.push(Gap::Sentence {
        version: edge_version,
        edge: owns,
    });
    expected.extend(summaries.clone());
    assert_eq!(set(gaps(&w).await), set(expected));

    // The Sentence is stored, and its embedding is missing next.
    let sentence = "Ada holds seven percent of Acme";
    w.caller()
        .store_sentence(w.tenant, edge_version, sentence)
        .await
        .unwrap();
    let mut expected = embeddings(
        &w,
        &["Ada", "Acme", "ACME Corp", "Acme\nACME Corp", sentence],
    )
    .await;
    expected.extend(summaries.clone());
    assert_eq!(set(gaps(&w).await), set(expected));

    // Each embedding fills its own gap.
    let texts = [sentence, "Acme\nACME Corp", "Ada", "ACME Corp", "Acme"];
    for (i, text) in texts.iter().enumerate() {
        embed_text(&w, SCOPE, text, &rng.unit()).await.unwrap();
        let mut expected = embeddings(&w, &texts[i + 1..]).await;
        expected.extend(summaries.clone());
        assert_eq!(set(gaps(&w).await), set(expected), "after {text:?}");
    }

    // A rename: the new Version and the new name are one text. The name the
    // Version replaced is no longer current.
    let g = w.episode(at(2024, 2, 1), None).await;
    w.write(
        ada,
        g,
        ValidTime::UNKNOWN,
        json!({ "name": "Ada Lovelace" }),
    )
    .await;
    let mut expected = embeddings(&w, &["Ada Lovelace"]).await;
    expected.extend(summaries.clone());
    assert_eq!(set(gaps(&w).await), set(expected));
    embed_text(&w, SCOPE, "Ada Lovelace", &rng.unit())
        .await
        .unwrap();

    // A Summary, then its embedding.
    summary(&w, ada, "Ada's Summary.", f).await;
    assert_eq!(
        set(gaps(&w).await),
        set(vec![
            embedding(&w, "Ada's Summary.").await,
            Gap::Summary { node: acme },
        ])
    );
    embed_text(&w, SCOPE, "Ada's Summary.", &rng.unit())
        .await
        .unwrap();
    summary(&w, acme, "Acme's Summary.", f).await;
    embed_text(&w, SCOPE, "Acme's Summary.", &rng.unit())
        .await
        .unwrap();

    // A Community, then its embedding.
    community(&w, vec![], vec![ada, acme], f).await;
    assert_eq!(gaps(&w).await, vec![embedding(&w, "A group.").await]);
    embed_text(&w, SCOPE, "A group.", &rng.unit())
        .await
        .unwrap();
    assert_eq!(gaps(&w).await, vec![]);

    // A regenerated Summary closes the old one, which keeps its embedding.
    // Only the new text is missing, and none is when the text is the same.
    summary(&w, ada, "Ada's new Summary.", g).await;
    assert_eq!(
        gaps(&w).await,
        vec![embedding(&w, "Ada's new Summary.").await]
    );
    summary(&w, ada, "Ada's Summary.", g).await;
    assert_eq!(
        gaps(&w).await,
        vec![embedding(&w, "Ada's new Summary.").await],
        "a closed Summary without its embedding stays a gap"
    );
}

#[tokio::test]
async fn a_replaced_name_is_no_gap_though_its_text_may_still_be_stored() {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let ada = w
        .node(
            "account",
            f,
            ValidTime::UNKNOWN,
            json!({ "name": "Ada", "aliases": ["Countess"] }),
        )
        .await;
    w.write(ada, f, ValidTime::UNKNOWN, json!({ "aliases": [] }))
        .await;
    // The Alias is in no current name. The closed Version's text, its name
    // and Alias, stays a gap.
    let texts = |gaps: Vec<Gap>| -> HashSet<String> {
        gaps.into_iter()
            .filter_map(|g| match g {
                Gap::Embedding { text, .. } => Some(text),
                _ => None,
            })
            .collect()
    };
    assert_eq!(
        texts(gaps(&w).await),
        HashSet::from(["Ada".to_owned(), "Ada\nCountess".to_owned()])
    );
    // A page read before the write may still name it, and storing it is no
    // error: a row of the Scope has the text.
    embed_text(&w, SCOPE, "Countess", &Rng::new(4).unit())
        .await
        .unwrap();
}

#[tokio::test]
async fn two_nodes_with_one_name_are_one_gap_and_one_embedding_fills_both() {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    for _ in 0..2 {
        w.node("company", f, ValidTime::UNKNOWN, json!({ "name": "Acme" }))
            .await;
    }
    let missing = |gaps: Vec<Gap>| -> Vec<Gap> {
        gaps.into_iter()
            .filter(|g| matches!(g, Gap::Embedding { .. }))
            .collect()
    };
    assert_eq!(missing(gaps(&w).await), vec![embedding(&w, "Acme").await]);
    embed_text(&w, SCOPE, "Acme", &Rng::new(3).unit())
        .await
        .unwrap();
    assert_eq!(missing(gaps(&w).await), vec![]);
}

#[tokio::test]
async fn a_node_with_no_current_version_needs_no_summary() {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let ada = w
        .node("account", f, ValidTime::UNKNOWN, json!({ "name": "Ada" }))
        .await;
    // A bare Node, which no Episode describes, has nothing to summarise.
    w.bare_node_in(SCOPE, "company").await;
    let summaries = |gaps: Vec<Gap>| -> Vec<Gap> {
        gaps.into_iter()
            .filter(|g| matches!(g, Gap::Summary { .. }))
            .collect()
    };
    assert_eq!(summaries(gaps(&w).await), vec![Gap::Summary { node: ada }]);
    // Retracted, the Node holds no current Version, and nothing is
    // summarised.
    let version = w.read(ada, at(2024, 6, 1)).await.unwrap().id;
    w.caller()
        .retract_node_version(
            w.tenant,
            ada,
            &gnomon::Retraction {
                episode: f,
                version,
            },
        )
        .await
        .unwrap();
    assert_eq!(summaries(gaps(&w).await), vec![]);
}

fn communities(gaps: Vec<Gap>) -> Vec<Gap> {
    gaps.into_iter()
        .filter(|g| matches!(g, Gap::Community { .. }))
        .collect()
}

#[tokio::test]
async fn a_community_whose_replacement_an_erasure_removed_is_listed_until_its_nodes_have_one_again()
{
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let e = w.episode(at(2024, 2, 1), None).await;
    let ada = w
        .node("account", f, ValidTime::UNKNOWN, json!({ "name": "Ada" }))
        .await;
    let acme = w
        .node("company", f, ValidTime::UNKNOWN, json!({ "name": "Acme" }))
        .await;
    let bob = w
        .node("account", f, ValidTime::UNKNOWN, json!({ "name": "Bob" }))
        .await;
    // Three generations, the last drawn on E. Each closes the one before,
    // and the members drift, so the first shares no Node with the last.
    let c1 = community(&w, vec![], vec![ada, acme], f).await;
    let c2 = community(&w, vec![c1], vec![acme, bob], f).await;
    let c3 = community(&w, vec![c2], vec![bob], e).await;
    // And a current Community of another Node, which replaces none of them.
    let dan = w
        .node("account", f, ValidTime::UNKNOWN, json!({ "name": "Dan" }))
        .await;
    community(&w, vec![], vec![dan], f).await;
    assert_eq!(communities(gaps(&w).await), vec![]);

    w.erase(e).await;

    // The current Community is gone. The one it replaced is closed and has
    // no successor, so its group has no current Summary. The first still has
    // its successor, which is closed but stands.
    assert!(!w.exists("community", c3.0).await);
    assert_eq!(
        communities(gaps(&w).await),
        vec![Gap::Community { community: c2 }]
    );

    // Written again, its Nodes have a current Community.
    community(&w, vec![], vec![acme, bob], f).await;
    assert_eq!(communities(gaps(&w).await), vec![]);

    // A write that regroups Nodes leaves no gap, though the Nodes it drops
    // are in no current Community: the Community it closed has a
    // replacement.
    let regrouped = community(&w, vec![], vec![ada], f).await;
    let current = w
        .caller()
        .read_communities(w.tenant, acme, AsOf::current(at(2024, 6, 1)))
        .await
        .unwrap();
    let mut replaces: Vec<CommunityId> = current.iter().map(|c| c.id).collect();
    replaces.push(regrouped);
    community(&w, replaces, vec![bob], f).await;
    assert!(
        w.caller()
            .read_communities(w.tenant, ada, AsOf::current(at(2024, 6, 1)))
            .await
            .unwrap()
            .is_empty()
    );
    assert_eq!(communities(gaps(&w).await), vec![]);
}

#[tokio::test]
async fn a_node_whose_current_summary_an_erasure_removed_is_listed_though_the_one_it_replaced_stays()
 {
    // Ada's first Summary cites F. A later one, which closes it, cites E.
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let e = w.episode(at(2024, 2, 1), None).await;
    let ada = w
        .node("account", f, ValidTime::UNKNOWN, json!({ "name": "Ada" }))
        .await;
    let first = summary(&w, ada, "Ada.", f).await;
    summary(&w, ada, "Ada again.", e).await;
    let needs_summary = |gaps: Vec<Gap>| gaps.contains(&Gap::Summary { node: ada });
    assert!(!needs_summary(gaps(&w).await));

    w.erase(e).await;

    // The closed first Summary stays, and Ada has no current one.
    assert!(w.exists("summary", first.0).await);
    assert!(needs_summary(gaps(&w).await));
}

#[tokio::test]
async fn erasing_an_episode_puts_the_edge_versions_it_recomputes_back_in_the_listing() {
    let w = World::new().await;
    let mut rng = Rng::new(226);
    let f = w.episode(at(2024, 1, 1), None).await;
    let e = w.episode(at(2024, 2, 1), None).await;
    let g = w.episode(at(2024, 3, 1), None).await;
    let ada = w
        .node("account", f, ValidTime::UNKNOWN, json!({ "name": "Ada" }))
        .await;
    let acme = w
        .node("company", f, ValidTime::UNKNOWN, json!({ "name": "Acme" }))
        .await;
    let owns = w
        .edge(ada, acme, f, ValidTime::UNKNOWN, json!({ "share": 40 }))
        .await;
    // E restates the share for a while, and G writes after it, so the
    // Erasure reopens F's Version and replays G's write.
    w.write_edge(
        owns,
        e,
        ValidTime::between(at(2024, 3, 1), at(2024, 6, 1)),
        json!({ "share": 99 }),
    )
    .await;
    w.write_edge(
        owns,
        g,
        ValidTime::since(at(2024, 8, 1)),
        json!({ "share": 50 }),
    )
    .await;
    let edge_versions = || async {
        w.db.admin()
            .await
            .query_typed(
                "select id from gnomon.version where edge_id = $1 order by id",
                &[(&owns.0, Type::UUID)],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| VersionId(r.get(0)))
            .collect::<Vec<_>>()
    };
    let before = edge_versions().await;
    for (i, v) in before.iter().enumerate() {
        let sentence = format!("Ada holds a share of Acme, take {i}");
        w.caller()
            .store_sentence(w.tenant, *v, &sentence)
            .await
            .unwrap();
        embed_text(&w, SCOPE, &sentence, &rng.unit()).await.unwrap();
    }
    // The Edge's gaps: its Versions without a Sentence, and a Sentence
    // without an embedding. The Nodes' names are gaps of their own.
    let of_edge = |gaps: Vec<Gap>| -> Vec<Gap> {
        gaps.into_iter()
            .filter(|g| match g {
                Gap::Sentence { edge, .. } => *edge == owns,
                Gap::Embedding { text, .. } => text.starts_with("Ada holds"),
                _ => false,
            })
            .collect()
    };
    assert_eq!(of_edge(gaps(&w).await), vec![]);

    w.erase(e).await;

    // Every Edge Version the Erasure left is one it recomputed: F's,
    // reopened, and those it replayed from G's write. None has a Sentence,
    // so each is listed, and none is listed for a missing embedding, which
    // follows its Sentence.
    let after = edge_versions().await;
    let reopened: Vec<&VersionId> = after.iter().filter(|v| before.contains(v)).collect();
    let replayed: Vec<&VersionId> = after.iter().filter(|v| !before.contains(v)).collect();
    assert!(!reopened.is_empty(), "the Erasure reopened a Version");
    assert!(!replayed.is_empty(), "the Erasure replayed a Version");
    let mut expected: Vec<Gap> = after
        .iter()
        .map(|v| Gap::Sentence {
            version: *v,
            edge: owns,
        })
        .collect();
    expected.sort_by_key(key);
    assert_eq!(of_edge(gaps(&w).await), expected);

    // Repaired with one text, they need its one embedding, then nothing.
    let sentence = "Ada holds forty percent of Acme";
    for v in &after {
        w.caller()
            .store_sentence(w.tenant, *v, sentence)
            .await
            .unwrap();
    }
    assert_eq!(of_edge(gaps(&w).await), vec![embedding(&w, sentence).await]);
    embed_text(&w, SCOPE, sentence, &rng.unit()).await.unwrap();
    assert_eq!(of_edge(gaps(&w).await), vec![]);
}

#[tokio::test]
async fn a_refinement_version_has_no_sentence_and_is_listed_until_one_is_stored() {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let ada = w
        .node("account", f, ValidTime::UNKNOWN, json!({ "name": "Ada" }))
        .await;
    let acme = w
        .node("company", f, ValidTime::UNKNOWN, json!({ "name": "Acme" }))
        .await;
    let owns = w
        .edge(ada, acme, f, ValidTime::UNKNOWN, json!({ "share": 7 }))
        .await;
    let first = w.current_edge_version(owns, at(2024, 6, 1)).await;
    let sentence = "Ada holds seven percent of Acme";
    w.caller()
        .store_sentence(w.tenant, first, sentence)
        .await
        .unwrap();
    embed_text(&w, SCOPE, sentence, &Rng::new(5).unit())
        .await
        .unwrap();

    let outcome = w
        .caller()
        .state_edge_bound(
            w.tenant,
            owns,
            &BoundStatement {
                episode: f,
                version: first,
                side: BoundSide::Start,
                bound: Bound::Period {
                    at: at(2023, 5, 1),
                    precision: Precision::Month,
                },
            },
        )
        .await
        .unwrap();
    assert_eq!(outcome.change, gnomon::BoundChange::Refinement);
    let refined = outcome.opened[0];
    let of_edge = |gaps: Vec<Gap>| -> Vec<Gap> {
        gaps.into_iter()
            .filter(|g| match g {
                Gap::Sentence { edge, .. } => *edge == owns,
                Gap::Embedding { text, .. } => text == sentence,
                _ => false,
            })
            .collect()
    };
    // The Refinement Version carries no Sentence. The closed Version keeps
    // its own, and its embedding.
    assert_eq!(
        of_edge(gaps(&w).await),
        vec![Gap::Sentence {
            version: refined,
            edge: owns
        }]
    );
    assert_eq!(w.sentence_of(first).await.as_deref(), Some(sentence));

    // The Pipeline stores it again, and the same text takes the stored full
    // vector when it is written, so it is no gap.
    w.caller()
        .store_sentence(w.tenant, refined, sentence)
        .await
        .unwrap();
    assert_eq!(of_edge(gaps(&w).await), vec![]);
}

/// Nodes named `n0`, `n1`, ... in the World's Scope, each a Summary gap and,
/// with its name as its text, one Embedding gap.
async fn named_nodes(w: &World, episode: EpisodeId, from: usize, count: usize) -> Vec<NodeId> {
    let mut out = Vec::new();
    for i in from..from + count {
        out.push(
            w.node(
                "company",
                episode,
                ValidTime::UNKNOWN,
                json!({ "name": format!("n{i}") }),
            )
            .await,
        );
    }
    out
}

#[tokio::test]
async fn the_listing_pages_by_key_in_one_order_on_every_call() {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let hub = w
        .node("account", f, ValidTime::UNKNOWN, json!({ "name": "hub" }))
        .await;
    for node in named_nodes(&w, f, 0, 5).await.into_iter().skip(1) {
        w.edge(hub, node, f, ValidTime::UNKNOWN, json!({})).await;
    }
    let full = gaps(&w).await;
    assert_eq!(full.len(), 4 + 2 * 6, "{full:?}");
    assert_eq!(gaps(&w).await, full, "the same order on every call");

    for limit in [1, 3, 4, 13, 16, 50] {
        let mut paged = Vec::new();
        let mut after = None;
        let mut pages = 0;
        loop {
            let page = w
                .caller()
                .list_gaps(w.tenant, &Scope::new(SCOPE), after.as_ref(), limit)
                .await
                .unwrap();
            assert!(page.gaps.len() <= limit as usize);
            pages += 1;
            paged.extend(page.gaps.clone());
            match page.next {
                Some(next) => {
                    assert_eq!(
                        page.gaps.len(),
                        limit as usize,
                        "a page before the last is full"
                    );
                    assert_eq!(Some(&next), page.gaps.last().map(Gap::cursor).as_ref());
                    after = Some(next);
                }
                None => break,
            }
        }
        assert_eq!(paged, full, "limit {limit}");
        assert!(
            pages <= full.len() / limit as usize + 1,
            "limit {limit}: {pages} pages"
        );
    }
}

#[tokio::test]
async fn the_listing_pages_through_community_gaps_by_key() {
    // Two Communities, each closed by a replacement an Erasure removes.
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let e = w.episode(at(2024, 2, 1), None).await;
    let mut lost = Vec::new();
    for node in named_nodes(&w, f, 0, 2).await {
        let first = community(&w, vec![], vec![node], f).await;
        community(&w, vec![first], vec![node], e).await;
        lost.push(Gap::Community { community: first });
    }
    w.erase(e).await;
    let full = gaps(&w).await;
    let listed: Vec<Gap> = communities(full.clone());
    assert_eq!(set(listed.clone()), set(lost));
    assert_eq!(listed.len(), 2);

    let mut paged = Vec::new();
    let mut after = None;
    loop {
        let page = w
            .caller()
            .list_gaps(w.tenant, &Scope::new(SCOPE), after.as_ref(), 1)
            .await
            .unwrap();
        paged.extend(page.gaps);
        // A page of one names each gap once, so no more pages than gaps.
        assert!(paged.len() <= full.len(), "{paged:?}");
        match page.next {
            Some(next) => after = Some(next),
            None => break,
        }
    }
    assert_eq!(paged, full);
}

#[tokio::test]
async fn the_listing_reads_the_text_of_each_gap_on_the_page_by_key() {
    // 4,000 names, each also its Version's whole text, and 4,000 Summaries
    // have no embedding. The page itself reads each table at most once. Then
    // each gap's text must be one lookup by key in the name rows, and one
    // more in the search texts when it is no name, with nested loops on and
    // off. A join would read each table once for the whole page. Each lookup
    // must read one entry, so the entries bound the lookups too: the page
    // reads at most every row with no bits, and a lookup that read the whole
    // Scope through an index would read thousands.
    let w = World::new().await;
    support::texts::load_plan_texts(&w).await;
    let (limit, summaries) = (50_i32, "like '%gamma%'");
    for (table, lookups) in [
        ("gnomon.node_name", "count(*)".to_owned()),
        (
            "gnomon.search_text",
            format!("count(*) filter (where embed_text {summaries})"),
        ),
    ] {
        let call = format!(
            "select {lookups} from gnomon.list_gaps($1, $2, null, null, null, $3)
             where kind = 'embedding'"
        );
        let reads = support::texts::reads_of_call(
            &w,
            table,
            &call,
            &[
                (&w.tenant.0, Type::UUID),
                (&SCOPE, Type::TEXT),
                (&limit, Type::INT4),
            ],
        )
        .await;
        let missing: i64 =
            w.db.admin()
                .await
                .query_typed(
                    &format!("select count(*) from {table} where q is null"),
                    &[],
                )
                .await
                .unwrap()[0]
                .get(0);
        for (setting, r, lookups) in reads {
            assert!(
                r.index_entries <= missing + lookups,
                "with {setting:?}, {lookups} lookups and one read of at most {missing} rows \
                 read {table} by {r:?}"
            );
            assert!(
                lookups > 1,
                "with {setting:?}, {lookups} gaps need a lookup"
            );
            let page_reads = r.sequential_scans + r.index_scans - lookups;
            assert!(
                r.sequential_scans <= 1 && page_reads == 1,
                "with {setting:?}, the listing read {table} by {r:?}, where one read for the \
                 page and {lookups} lookups by key are the plan"
            );
        }
    }
}

#[tokio::test]
async fn paging_through_a_changing_set_neither_skips_nor_repeats_a_gap_that_stayed() {
    let w = World::new().await;
    let mut rng = Rng::new(326);
    let f = w.episode(at(2024, 1, 1), None).await;
    let hub = w
        .node("account", f, ValidTime::UNKNOWN, json!({ "name": "hub" }))
        .await;
    for node in named_nodes(&w, f, 0, 6).await.into_iter().skip(1) {
        w.edge(hub, node, f, ValidTime::UNKNOWN, json!({})).await;
    }
    let initial = gaps(&w).await;

    // Between pages, new gaps appear in every kind the Nodes give, and some
    // gaps ahead of the cursor and behind it are repaired.
    let mut collected: Vec<Gap> = Vec::new();
    let mut after = None;
    let mut added = 6;
    let mut repaired: HashSet<Gap> = HashSet::new();
    loop {
        let page = w
            .caller()
            .list_gaps(w.tenant, &Scope::new(SCOPE), after.as_ref(), 4)
            .await
            .unwrap();
        collected.extend(page.gaps.clone());
        let Some(next) = page.next else { break };
        after = Some(next);
        named_nodes(&w, f, added, 1).await;
        added += 1;
        let remaining = gaps(&w).await;
        // One just behind the cursor and one well ahead of it.
        for g in [collected.last().cloned(), remaining.last().cloned()]
            .into_iter()
            .flatten()
        {
            if remaining.contains(&g) && repaired.insert(g.clone()) {
                repair(&w, &g, &mut rng, f).await;
            }
        }
    }
    let last = gaps(&w).await;
    let seen: HashSet<&Gap> = collected.iter().collect();
    assert_eq!(
        seen.len(),
        collected.len(),
        "a gap was listed twice: {collected:?}"
    );
    for g in initial.iter().filter(|g| last.contains(g)) {
        assert!(seen.contains(g), "{g:?} stayed throughout and was skipped");
    }
    assert!(!repaired.is_empty());
}

/// Repairs one gap as `maintain` would.
async fn repair(w: &World, g: &Gap, rng: &mut Rng, episode: EpisodeId) {
    let c = w.caller();
    match g {
        Gap::Sentence { version, .. } => c
            .store_sentence(w.tenant, *version, "A Sentence.")
            .await
            .unwrap(),
        Gap::Embedding { text_hash, .. } => c
            .store_embedding(w.tenant, &Scope::new(SCOPE), text_hash, &rng.unit())
            .await
            .unwrap(),
        Gap::Summary { node } => {
            summary(w, *node, &format!("Summary of {}", node.0), episode).await;
        }
        Gap::Community { .. } => unreachable!("no Community gap here"),
        _ => panic!("a gap variant this test does not know: {g:?}"),
    }
}

#[tokio::test]
async fn a_scope_lists_only_its_own_gaps_even_for_a_caller_who_sees_others() {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    w.node("account", f, ValidTime::UNKNOWN, json!({ "name": "Ada" }))
        .await;
    let billing = w
        .episode_in("billing", at(2024, 1, 1), "a billing Episode")
        .await;
    let cy = w
        .node_in("billing", "account", billing, json!({ "name": "Cy" }))
        .await;
    let globex = w
        .node_in("billing", "company", billing, json!({ "name": "Globex" }))
        .await;
    // An Edge of billing from its Node to support's, so it has every kind of
    // gap there, a Summary and a Community among them.
    w.edge_in("billing", cy, globex, billing, json!({})).await;
    w.worker_in("billing")
        .write_summary(
            w.tenant,
            &NewSummary {
                scope: Scope::new("billing"),
                node: cy,
                content: "Cy.".into(),
                as_of_valid: at(2024, 6, 1),
                citations: vec![DerivedCitation::of(billing)],
            },
        )
        .await
        .unwrap();
    w.worker_in("billing")
        .write_community(
            w.tenant,
            &NewCommunity {
                scope: Scope::new("billing"),
                replaces: vec![],
                inherits: None,
                members: vec![cy, globex],
                content: "Cy and Globex.".into(),
                as_of_valid: at(2024, 6, 1),
                citations: vec![DerivedCitation::of(billing)],
            },
        )
        .await
        .unwrap();

    let both = w.seeing(&[SCOPE, "billing"]);
    let support_gaps = all_gaps(&both, &w, SCOPE).await;
    let billing_gaps = all_gaps(&both, &w, "billing").await;
    assert_eq!(
        support_gaps,
        gaps(&w).await,
        "the support worker sees the same"
    );
    let in_billing: HashSet<Uuid> =
        w.db.admin()
            .await
            .query_typed(
                "select id from gnomon.version where scope = 'billing'
             union all select id from gnomon.node where scope = 'billing'
             union all select id from gnomon.summary where scope = 'billing'
             union all select id from gnomon.community where scope = 'billing'",
                &[],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
    assert_eq!(
        set(support_gaps.clone()),
        HashSet::from([
            embedding(&w, "Ada").await,
            Gap::Summary {
                node: support_gaps
                    .iter()
                    .find_map(|g| match g {
                        Gap::Summary { node } => Some(*node),
                        _ => None,
                    })
                    .unwrap()
            }
        ])
    );
    let ids = |gaps: &[Gap]| -> Vec<Uuid> {
        gaps.iter()
            .filter(|g| !matches!(g, Gap::Embedding { .. }))
            .map(|g| key(g).1)
            .collect()
    };
    for id in ids(&support_gaps) {
        assert!(!in_billing.contains(&id), "support listed billing's {id}");
    }
    for id in ids(&billing_gaps) {
        assert!(in_billing.contains(&id), "billing listed {id}");
    }
    // Cy has a Summary, so only Globex lacks one.
    let mut expected = embeddings(&w, &["Cy", "Globex", "Cy.", "Cy and Globex."]).await;
    expected.push(Gap::Summary { node: globex });
    for expected in &expected {
        assert!(billing_gaps.contains(expected), "{expected:?}");
    }
    let kinds: HashSet<usize> = billing_gaps.iter().map(kind_rank).collect();
    assert_eq!(
        kinds.len(),
        3,
        "billing has every kind but one: {billing_gaps:?}"
    );
    assert_eq!(billing_gaps.len(), expected.len() + 1);
}

#[tokio::test]
async fn a_node_with_a_summary_in_another_scope_alone_still_needs_one_in_its_own() {
    // Ada is support's, and billing, whose Edge joins Ada, has written her a
    // Summary. Support has none, and this caller sees both.
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let ada = w
        .node("account", f, ValidTime::UNKNOWN, json!({ "name": "Ada" }))
        .await;
    let billing = w
        .episode_in("billing", at(2024, 1, 2), "a billing Episode")
        .await;
    let acme = w
        .node_in("billing", "company", billing, json!({ "name": "Acme" }))
        .await;
    w.edge_in("billing", ada, acme, billing, json!({})).await;
    let both = w.seeing(&[SCOPE, "billing"]);
    both.write_summary(
        w.tenant,
        &NewSummary {
            scope: Scope::new("billing"),
            node: ada,
            content: "Owns Acme.".into(),
            as_of_valid: at(2024, 6, 1),
            citations: vec![DerivedCitation::of(billing)],
        },
    )
    .await
    .unwrap();

    assert!(
        all_gaps(&both, &w, SCOPE)
            .await
            .contains(&Gap::Summary { node: ada })
    );
}

#[tokio::test]
async fn a_community_gap_of_another_scope_is_listed_only_in_its_own() {
    // A billing Community lost its replacement to an Erasure. This caller
    // sees both Scopes.
    let w = World::new().await;
    let billing = w
        .episode_in("billing", at(2024, 1, 1), "a billing Episode")
        .await;
    let e = w.episode_in("billing", at(2024, 2, 1), "erased").await;
    let cy = w
        .node_in("billing", "account", billing, json!({ "name": "Cy" }))
        .await;
    let both = w.seeing(&[SCOPE, "billing"]);
    let first = community_in(&both, &w, "billing", vec![], vec![cy], billing).await;
    community_in(&both, &w, "billing", vec![first], vec![cy], e).await;
    w.worker_in("billing")
        .erase_episode(w.tenant, e)
        .await
        .unwrap();
    let gap = Gap::Community { community: first };

    assert!(all_gaps(&both, &w, "billing").await.contains(&gap));
    assert!(!all_gaps(&both, &w, SCOPE).await.contains(&gap));
}

#[tokio::test]
async fn a_community_written_in_another_scope_when_one_closed_is_not_its_replacement() {
    // One transaction replaces a support Community and writes a billing one.
    // An Erasure then removes the replacement, so the support Community is
    // closed with no replacement in its own Scope.
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let e = w.episode(at(2024, 2, 1), None).await;
    let ada = w
        .node("account", f, ValidTime::UNKNOWN, json!({ "name": "Ada" }))
        .await;
    let billing = w
        .episode_in("billing", at(2024, 1, 1), "a billing Episode")
        .await;
    let cy = w
        .node_in("billing", "account", billing, json!({ "name": "Cy" }))
        .await;
    let first = community(&w, vec![], vec![ada], f).await;
    let new = |scope: &str, replaces, member, episode| NewCommunity {
        scope: Scope::new(scope),
        replaces,
        inherits: None,
        members: vec![member],
        content: "A group.".into(),
        as_of_valid: at(2024, 6, 1),
        citations: vec![DerivedCitation::of(episode)],
    };
    let both = w.seeing(&[SCOPE, "billing"]);
    let mut tx = both.transaction(w.tenant).await.unwrap();
    tx.write_community(&new(SCOPE, vec![first], ada, e))
        .await
        .unwrap();
    tx.write_community(&new("billing", vec![], cy, billing))
        .await
        .unwrap();
    tx.commit().await.unwrap();
    w.erase(e).await;

    assert_eq!(
        communities(all_gaps(&both, &w, SCOPE).await),
        vec![Gap::Community { community: first }]
    );
}

#[tokio::test]
async fn a_scope_the_caller_cannot_see_another_tenant_and_a_limit_below_one_are_refused() {
    let w = World::new().await;
    let refused = w
        .caller()
        .list_gaps(w.tenant, &Scope::new("billing"), None, 10)
        .await
        .unwrap_err();
    assert!(
        matches!(refused, gnomon::Error::InvalidWrite(_)),
        "{refused:?}"
    );
    let refused = w
        .caller()
        .list_gaps(support::tenant(), &Scope::new(SCOPE), None, 10)
        .await
        .unwrap_err();
    assert!(
        matches!(refused, gnomon::Error::TenantMismatch(_)),
        "{refused:?}"
    );
    for limit in [0, -1] {
        let refused = w
            .caller()
            .list_gaps(w.tenant, &Scope::new(SCOPE), None, limit)
            .await
            .unwrap_err();
        assert_eq!(
            refused.sqlstate(),
            Some(tokio_postgres::error::SqlState::INVALID_PARAMETER_VALUE.code()),
            "{limit}: {refused:?}"
        );
    }
    // An empty Scope lists nothing and has no next page.
    let page = w
        .caller()
        .list_gaps(w.tenant, &Scope::new(SCOPE), None, 10)
        .await
        .unwrap();
    assert_eq!(page.gaps, vec![]);
    assert_eq!(page.next, None);
}

#[tokio::test]
async fn an_episodes_embedding_gaps_hold_the_current_names_of_its_versions() {
    // An Alias is a name and no part of its Version's text. A later Episode
    // replaces one Node's Alias.
    let w = World::new().await;
    let mine = w.episode(at(2024, 1, 1), None).await;
    let later = w.episode(at(2024, 1, 2), None).await;
    w.node(
        "account",
        mine,
        ValidTime::UNKNOWN,
        json!({ "name": "Kept", "aliases": ["Kept Alias"] }),
    )
    .await;
    let renamed = w
        .node(
            "account",
            mine,
            ValidTime::UNKNOWN,
            json!({ "name": "Old", "aliases": ["Old Alias"] }),
        )
        .await;
    w.write(
        renamed,
        later,
        ValidTime::UNKNOWN,
        json!({ "aliases": ["New Alias"] }),
    )
    .await;

    let texts: Vec<String> = w
        .caller()
        .list_episode_gaps(w.tenant, &Scope::new(SCOPE), mine, 100)
        .await
        .unwrap()
        .into_iter()
        .filter_map(|g| match g {
            Gap::Embedding { text, .. } => Some(text),
            _ => None,
        })
        .collect();
    assert!(texts.iter().any(|t| t == "Kept Alias"), "{texts:?}");
    assert!(!texts.iter().any(|t| t == "Old Alias"), "{texts:?}");
}

#[tokio::test]
async fn an_episodes_gaps_are_those_of_the_versions_it_cites_and_no_others() {
    let w = World::new().await;
    let mine = w.episode(at(2024, 1, 1), None).await;
    let theirs = w.episode(at(2024, 1, 2), None).await;
    let a = w
        .node(
            "account",
            mine,
            ValidTime::UNKNOWN,
            json!({ "name": "Mine A" }),
        )
        .await;
    let c = w
        .node(
            "company",
            mine,
            ValidTime::UNKNOWN,
            json!({ "name": "Mine C" }),
        )
        .await;
    // An Edge stated with no property value cites its Episode under `holds`.
    let edge = w.edge(a, c, mine, ValidTime::UNKNOWN, json!({})).await;
    let other_a = w
        .node(
            "account",
            theirs,
            ValidTime::UNKNOWN,
            json!({ "name": "Other A" }),
        )
        .await;
    let other_c = w
        .node(
            "company",
            theirs,
            ValidTime::UNKNOWN,
            json!({ "name": "Other C" }),
        )
        .await;
    w.edge(other_a, other_c, theirs, ValidTime::UNKNOWN, json!({}))
        .await;

    let listed = w
        .caller()
        .list_episode_gaps(w.tenant, &Scope::new(SCOPE), mine, 100)
        .await
        .unwrap();

    let version = w.current_edge_version(edge, at(2024, 6, 1)).await;
    assert_eq!(listed[0], Gap::Sentence { version, edge });
    let mut texts: Vec<&str> = listed
        .iter()
        .filter_map(|g| match g {
            Gap::Embedding { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    texts.sort();
    assert_eq!(texts, vec!["Mine A", "Mine C"]);
    assert_eq!(listed.len(), 3, "a Sentence and two names: {listed:?}");

    // The limit is for each kind.
    let one = w
        .caller()
        .list_episode_gaps(w.tenant, &Scope::new(SCOPE), mine, 1)
        .await
        .unwrap();
    assert_eq!(one.len(), 2);

    // A Sentence ends the Sentence gap, and a stored vector the text's.
    w.store_sentence(version, "Mine A owns Mine C").await;
    embed_text(
        &w,
        SCOPE,
        "Mine A",
        &vec![0.5; support::DEFAULT_DIMENSION as usize],
    )
    .await
    .unwrap();
    let after = w
        .caller()
        .list_episode_gaps(w.tenant, &Scope::new(SCOPE), mine, 100)
        .await
        .unwrap();
    assert!(
        after.iter().all(|g| !matches!(g, Gap::Sentence { .. })) && after.len() == 2,
        "{after:?}"
    );

    // An Episode that cites nothing has no gaps, and the other rules of the
    // listing hold.
    let none = w
        .caller()
        .list_episode_gaps(w.tenant, &Scope::new(SCOPE), EpisodeId(Uuid::new_v4()), 10)
        .await
        .unwrap();
    assert_eq!(none, vec![]);
    let refused = w
        .caller()
        .list_episode_gaps(w.tenant, &Scope::new("billing"), mine, 10)
        .await
        .unwrap_err();
    assert!(
        matches!(refused, gnomon::Error::InvalidWrite(_)),
        "{refused:?}"
    );
    let refused = w
        .caller()
        .list_episode_gaps(w.tenant, &Scope::new(SCOPE), mine, 0)
        .await
        .unwrap_err();
    assert_eq!(
        refused.sqlstate(),
        Some(tokio_postgres::error::SqlState::INVALID_PARAMETER_VALUE.code())
    );
}
