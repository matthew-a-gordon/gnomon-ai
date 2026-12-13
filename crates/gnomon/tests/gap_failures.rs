//! Seam 1 for the failure records of gaps (`0004_search.sql`, #39): a gap
//! whose last attempt failed for a reason a retry cannot change is skipped by
//! the gap listing until its record is reset, repairing the gap ends its
//! record, and no record outlives what it names, an Erasure included.

#![allow(clippy::unwrap_used)]

mod support;

use gnomon::{
    CommunityId, DerivedCitation, Gap, GapKey, NewCommunity, NewSummary, NodeId, Scope, ValidTime,
    VersionId,
};
use serde_json::json;
use support::erasure::{SCOPE, World, at};
use support::vectors::{Rng, text_hash};
use tokio_postgres::error::SqlState;

const REFUSED: &str = "model.refused";

async fn listed(w: &World) -> Vec<Gap> {
    w.caller()
        .list_gaps(w.tenant, &Scope::new(SCOPE), None, 1000)
        .await
        .unwrap()
        .gaps
}

async fn record(w: &World, key: &GapKey) {
    w.caller()
        .record_gap_failure(w.tenant, &Scope::new(SCOPE), key, REFUSED)
        .await
        .unwrap();
}

async fn failures(w: &World) -> Vec<(GapKey, String)> {
    w.caller()
        .read_gap_failures(w.tenant, &Scope::new(SCOPE))
        .await
        .unwrap()
        .into_iter()
        .map(|f| (f.key, f.error_code))
        .collect()
}

struct Fixture {
    node: NodeId,
    version: VersionId,
    edge_episode: gnomon::EpisodeId,
}

/// A Node `Jo`, a company `Acme` and an Edge between them with no Sentence.
async fn fixture(w: &World) -> Fixture {
    let node_episode = w.episode(at(2024, 1, 1), None).await;
    let edge_episode = w.episode(at(2024, 1, 2), None).await;
    let node = w
        .node(
            "account",
            node_episode,
            ValidTime::UNKNOWN,
            json!({ "name": "Jo" }),
        )
        .await;
    let acme = w
        .node(
            "company",
            edge_episode,
            ValidTime::UNKNOWN,
            json!({ "name": "Acme" }),
        )
        .await;
    let edge = w
        .edge(
            node,
            acme,
            edge_episode,
            ValidTime::UNKNOWN,
            json!({ "share": 5 }),
        )
        .await;
    let version = w.current_edge_version(edge, at(2025, 1, 1)).await;
    Fixture {
        node,
        version,
        edge_episode,
    }
}

#[tokio::test]
async fn a_gap_with_a_failure_record_is_not_listed_until_the_record_is_reset() {
    let w = World::new().await;
    let f = fixture(&w).await;
    let jo = text_hash(&w, "Jo").await;
    let before = listed(&w).await;
    assert!(
        before
            .iter()
            .any(|g| matches!(g, Gap::Sentence { version, .. } if *version == f.version))
    );
    assert!(
        before
            .iter()
            .any(|g| matches!(g, Gap::Embedding { text_hash, .. } if *text_hash == jo))
    );
    assert!(
        before
            .iter()
            .any(|g| matches!(g, Gap::Summary { node } if *node == f.node))
    );

    for key in [
        GapKey::Sentence(f.version),
        GapKey::Embedding(jo.clone()),
        GapKey::Summary(f.node),
    ] {
        record(&w, &key).await;
    }

    let after = listed(&w).await;
    assert!(
        !after.iter().any(|g| matches!(g, Gap::Sentence { .. })),
        "{after:?}"
    );
    assert!(
        !after
            .iter()
            .any(|g| matches!(g, Gap::Embedding { text_hash, .. } if *text_hash == jo))
    );
    assert!(
        !after
            .iter()
            .any(|g| matches!(g, Gap::Summary { node } if *node == f.node))
    );
    // The other texts are still gaps.
    assert!(after.iter().any(|g| matches!(g, Gap::Embedding { .. })));
    assert_eq!(failures(&w).await.len(), 3);
    assert!(failures(&w).await.iter().all(|(_, code)| code == REFUSED));

    // Reset one: it is listed again, and the others are not.
    let n = w
        .caller()
        .reset_gap_failures(
            w.tenant,
            &Scope::new(SCOPE),
            Some(&GapKey::Sentence(f.version)),
        )
        .await
        .unwrap();
    assert_eq!(n, 1);
    let again = listed(&w).await;
    assert!(
        again
            .iter()
            .any(|g| matches!(g, Gap::Sentence { version, .. } if *version == f.version))
    );
    assert!(
        !again
            .iter()
            .any(|g| matches!(g, Gap::Summary { node } if *node == f.node))
    );

    // Reset all of the Scope.
    let n = w
        .caller()
        .reset_gap_failures(w.tenant, &Scope::new(SCOPE), None)
        .await
        .unwrap();
    assert_eq!(n, 2);
    assert_eq!(listed(&w).await, before);
    assert!(failures(&w).await.is_empty());
}

#[tokio::test]
async fn recording_again_replaces_the_record() {
    let w = World::new().await;
    let f = fixture(&w).await;
    record(&w, &GapKey::Sentence(f.version)).await;
    w.caller()
        .record_gap_failure(
            w.tenant,
            &Scope::new(SCOPE),
            &GapKey::Sentence(f.version),
            "model.invalid_reply",
        )
        .await
        .unwrap();
    assert_eq!(
        failures(&w).await,
        vec![(
            GapKey::Sentence(f.version),
            "model.invalid_reply".to_owned()
        )]
    );
}

#[tokio::test]
async fn repairing_a_gap_ends_its_record() {
    let w = World::new().await;
    let f = fixture(&w).await;
    let jo = text_hash(&w, "Jo").await;
    record(&w, &GapKey::Sentence(f.version)).await;
    record(&w, &GapKey::Embedding(jo.clone())).await;
    assert_eq!(failures(&w).await.len(), 2);

    w.store_sentence(f.version, "Jo owns 5 percent of Acme")
        .await;
    // Only the repaired gap's record ends.
    let left: Vec<GapKey> = failures(&w).await.into_iter().map(|(k, _)| k).collect();
    assert_eq!(left, vec![GapKey::Embedding(jo.clone())]);
    support::vectors::embed_text(&w, SCOPE, "Jo", &Rng::new(1).unit())
        .await
        .unwrap();

    assert!(failures(&w).await.is_empty());
}

#[tokio::test]
async fn repairing_a_gap_keeps_the_record_of_the_same_text_in_another_scope() {
    // This caller writes both Scopes, so only the call's own Scope keeps
    // the other Scope's record.
    let w = World::new().await;
    let _ = fixture(&w).await;
    let billing = w.episode_in("billing", at(2024, 1, 1), "an Episode").await;
    w.node_in("billing", "account", billing, json!({ "name": "Jo" }))
        .await;
    let both = w.seeing(&[SCOPE, "billing"]);
    let jo = GapKey::Embedding(text_hash(&w, "Jo").await);
    for scope in [SCOPE, "billing"] {
        both.record_gap_failure(w.tenant, &Scope::new(scope), &jo, REFUSED)
            .await
            .unwrap();
    }

    both.store_embedding(
        w.tenant,
        &Scope::new(SCOPE),
        &text_hash(&w, "Jo").await,
        &Rng::new(1).unit(),
    )
    .await
    .unwrap();

    assert!(failures(&w).await.is_empty());
    let kept = both
        .read_gap_failures(w.tenant, &Scope::new("billing"))
        .await
        .unwrap();
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept[0].key, jo);
}

#[tokio::test]
async fn a_summary_in_another_scope_keeps_the_record_of_its_nodes_gap_and_one_in_its_own_ends_it() {
    // The Node is in support, and an Edge of billing joins it, so billing
    // may write a Summary of it too. Its gap and record are support's.
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let b = w.episode_in("billing", at(2024, 1, 2), "billing's").await;
    let a = w
        .node("account", f, ValidTime::UNKNOWN, json!({ "plan": "pro" }))
        .await;
    let acme = w
        .node_in("billing", "company", b, json!({ "name": "Acme" }))
        .await;
    w.edge_in("billing", a, acme, b, json!({ "share": 5 }))
        .await;
    let both = w.seeing(&[SCOPE, "billing"]);
    let key = GapKey::Summary(a);
    both.record_gap_failure(w.tenant, &Scope::new(SCOPE), &key, REFUSED)
        .await
        .unwrap();
    let summary = |scope: &str, cites| NewSummary {
        scope: Scope::new(scope),
        node: a,
        content: format!("{scope}'s account"),
        as_of_valid: at(2024, 6, 1),
        citations: vec![DerivedCitation::of(cites)],
    };
    let records = || async {
        failures(&w)
            .await
            .into_iter()
            .map(|(k, _)| k)
            .collect::<Vec<_>>()
    };

    both.write_summary(w.tenant, &summary("billing", b))
        .await
        .unwrap();
    assert_eq!(records().await, [key]);
    both.write_summary(w.tenant, &summary(SCOPE, f))
        .await
        .unwrap();
    assert_eq!(records().await, []);
}

#[tokio::test]
async fn a_record_of_a_text_in_another_scope_leaves_the_same_text_listed() {
    // Both Scopes need an embedding of "Jo", and billing has a record of a
    // failure to embed it. This caller sees both.
    let w = World::new().await;
    let _ = fixture(&w).await;
    let billing = w.episode_in("billing", at(2024, 1, 1), "an Episode").await;
    w.node_in("billing", "account", billing, json!({ "name": "Jo" }))
        .await;
    let both = w.seeing(&[SCOPE, "billing"]);
    let jo = text_hash(&w, "Jo").await;
    both.record_gap_failure(
        w.tenant,
        &Scope::new("billing"),
        &GapKey::Embedding(jo.clone()),
        REFUSED,
    )
    .await
    .unwrap();

    let listed = both
        .list_gaps(w.tenant, &Scope::new(SCOPE), None, 1000)
        .await
        .unwrap()
        .gaps;
    assert!(
        listed
            .iter()
            .any(|g| matches!(g, Gap::Embedding { text_hash, .. } if *text_hash == jo)),
        "{listed:?}"
    );
}

#[tokio::test]
async fn a_community_gap_is_skipped_for_its_own_record_alone() {
    // Two generations of a Community, the second drawn on an Episode an
    // Erasure removes, so the first, closed, lost its replacement.
    let w = World::new().await;
    let f = fixture(&w).await;
    let e = w.episode(at(2024, 2, 1), None).await;
    let caller = w.caller();
    let first = community_of(&caller, &w, SCOPE, vec![], vec![f.node], f.edge_episode).await;
    community_of(&caller, &w, SCOPE, vec![first], vec![f.node], e).await;
    w.erase(e).await;
    let gap = Gap::Community { community: first };
    assert!(listed(&w).await.contains(&gap));

    // Another gap's record leaves it listed, and its own skips it.
    record(&w, &GapKey::Sentence(f.version)).await;
    assert!(listed(&w).await.contains(&gap));
    record(&w, &GapKey::Community(first)).await;
    assert!(!listed(&w).await.contains(&gap));
}

#[tokio::test]
async fn an_episodes_gaps_skip_a_gap_for_its_own_record_alone() {
    // The Edge Episode's gaps are its Edge's Sentence and Acme's name. Jo
    // owns Bolt too, by the Node Episode, and billing has an Acme.
    let w = World::new().await;
    let f = fixture(&w).await;
    let node_episode = w.episode(at(2024, 1, 3), None).await;
    let jo = f.node;
    let bolt = w
        .node(
            "company",
            node_episode,
            ValidTime::UNKNOWN,
            json!({ "name": "Bolt" }),
        )
        .await;
    let other = w
        .edge(
            jo,
            bolt,
            node_episode,
            ValidTime::UNKNOWN,
            json!({ "share": 1 }),
        )
        .await;
    let other = w.current_edge_version(other, at(2025, 1, 1)).await;
    let billing = w.episode_in("billing", at(2024, 1, 1), "an Episode").await;
    w.node_in("billing", "company", billing, json!({ "name": "Acme" }))
        .await;
    let both = w.seeing(&[SCOPE, "billing"]);
    let acme = text_hash(&w, "Acme").await;
    let sentence = |g: &Gap| matches!(g, Gap::Sentence { version, .. } if *version == f.version);
    let named = |g: &Gap| matches!(g, Gap::Embedding { text_hash, .. } if *text_hash == acme);
    let listed = async || {
        both.list_episode_gaps(w.tenant, &Scope::new(SCOPE), f.edge_episode, 100)
            .await
            .unwrap()
    };
    let before = listed().await;
    assert!(
        before.iter().any(sentence) && before.iter().any(named),
        "{before:?}"
    );

    // Records of other gaps, and of Acme's name in billing, skip neither.
    record(&w, &GapKey::Sentence(other)).await;
    record(&w, &GapKey::Embedding(text_hash(&w, "Jo").await)).await;
    both.record_gap_failure(
        w.tenant,
        &Scope::new("billing"),
        &GapKey::Embedding(acme.clone()),
        REFUSED,
    )
    .await
    .unwrap();
    let after = listed().await;
    assert!(
        after.iter().any(sentence) && after.iter().any(named),
        "{after:?}"
    );

    // Their own records skip both.
    record(&w, &GapKey::Sentence(f.version)).await;
    record(&w, &GapKey::Embedding(acme.clone())).await;
    let skipped = listed().await;
    assert!(
        !skipped.iter().any(sentence) && !skipped.iter().any(named),
        "{skipped:?}"
    );
}

/// A Community of `members` in `scope`, replacing `replaces`, drawn on
/// `episode`.
async fn community_of(
    caller: &gnomon::Caller<'_>,
    w: &World,
    scope: &str,
    replaces: Vec<CommunityId>,
    members: Vec<NodeId>,
    episode: gnomon::EpisodeId,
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
async fn resetting_a_gap_ends_its_own_record_alone() {
    // Two records of each kind but a Community's, and one of billing's.
    let w = World::new().await;
    let f = fixture(&w).await;
    let bolt = w
        .node(
            "company",
            f.edge_episode,
            ValidTime::UNKNOWN,
            json!({ "name": "Bolt" }),
        )
        .await;
    let other = w
        .edge(
            f.node,
            bolt,
            f.edge_episode,
            ValidTime::UNKNOWN,
            json!({ "share": 1 }),
        )
        .await;
    let other = w.current_edge_version(other, at(2025, 1, 1)).await;
    let c = community_of(&w.caller(), &w, SCOPE, vec![], vec![f.node], f.edge_episode).await;
    let keys = vec![
        GapKey::Sentence(f.version),
        GapKey::Sentence(other),
        GapKey::Summary(f.node),
        GapKey::Summary(bolt),
        GapKey::Community(c),
        GapKey::Embedding(text_hash(&w, "Jo").await),
        GapKey::Embedding(text_hash(&w, "Bolt").await),
    ];
    for key in &keys {
        record(&w, key).await;
    }
    let billing = w.episode_in("billing", at(2024, 1, 1), "an Episode").await;
    w.node_in("billing", "account", billing, json!({ "name": "Cy" }))
        .await;
    let both = w.seeing(&[SCOPE, "billing"]);
    both.record_gap_failure(
        w.tenant,
        &Scope::new("billing"),
        &GapKey::Embedding(text_hash(&w, "Cy").await),
        REFUSED,
    )
    .await
    .unwrap();
    let keys_of = |failures: Vec<gnomon::GapFailure>| -> std::collections::HashSet<GapKey> {
        failures.into_iter().map(|f| f.key).collect()
    };
    let read = async |scope: &str| {
        keys_of(
            both.read_gap_failures(w.tenant, &Scope::new(scope))
                .await
                .unwrap(),
        )
    };
    assert_eq!(read(SCOPE).await, keys.iter().cloned().collect());

    let mut left: std::collections::HashSet<GapKey> = keys.iter().cloned().collect();
    for key in &keys {
        let n = w
            .caller()
            .reset_gap_failures(w.tenant, &Scope::new(SCOPE), Some(key))
            .await
            .unwrap();
        left.remove(key);
        assert_eq!(n, 1, "{key:?}");
        assert_eq!(read(SCOPE).await, left, "after {key:?}");
    }

    // A reset of all of support's records leaves billing's.
    record(&w, &keys[0]).await;
    let n = both
        .reset_gap_failures(w.tenant, &Scope::new(SCOPE), None)
        .await
        .unwrap();
    assert_eq!(n, 1);
    assert_eq!(read("billing").await.len(), 1);
}

#[tokio::test]
async fn a_record_names_a_gap_of_its_own_scope_and_kind() {
    // Billing has an Edge, a Community and a text of its own. This caller
    // writes in both Scopes.
    let w = World::new().await;
    let f = fixture(&w).await;
    let billing = w.episode_in("billing", at(2024, 1, 1), "an Episode").await;
    let cy = w
        .node_in("billing", "account", billing, json!({ "name": "Cy" }))
        .await;
    let globex = w
        .node_in("billing", "company", billing, json!({ "name": "Globex" }))
        .await;
    let edge = w
        .edge_in("billing", cy, globex, billing, json!({ "share": 3 }))
        .await;
    let both = w.seeing(&[SCOPE, "billing"]);
    let billing_version = both
        .read_edge(w.tenant, edge, gnomon::AsOf::current(at(2025, 1, 1)))
        .await
        .unwrap()
        .unwrap()
        .id;
    let billing_community = community_of(&both, &w, "billing", vec![], vec![cy], billing).await;
    community_of(&w.caller(), &w, SCOPE, vec![], vec![f.node], f.edge_episode).await;
    let jo_version = w.read(f.node, at(2025, 1, 1)).await.unwrap().id;
    for key in [
        GapKey::Sentence(billing_version),
        GapKey::Sentence(jo_version),
        GapKey::Summary(cy),
        GapKey::Community(billing_community),
        GapKey::Community(CommunityId(uuid::Uuid::new_v4())),
        GapKey::Embedding(text_hash(&w, "Cy").await),
    ] {
        let e = both
            .record_gap_failure(w.tenant, &Scope::new(SCOPE), &key, REFUSED)
            .await
            .unwrap_err();
        assert!(
            matches!(e, gnomon::Error::InvalidWrite(_)),
            "{key:?}: {e:?}"
        );
    }
    assert!(failures(&w).await.is_empty());

    // An Alias is a text of its Scope, though no Version's text holds it.
    w.node(
        "account",
        f.edge_episode,
        ValidTime::UNKNOWN,
        json!({ "name": "Dee", "aliases": ["Dee Alias"] }),
    )
    .await;
    let alias = GapKey::Embedding(text_hash(&w, "Dee Alias").await);
    record(&w, &alias).await;
    assert_eq!(failures(&w).await.len(), 1);
}

#[tokio::test]
async fn a_record_of_a_gap_that_does_not_exist_is_refused() {
    let w = World::new().await;
    let _ = fixture(&w).await;
    let caller = w.caller();
    let scope = Scope::new(SCOPE);
    for key in [
        GapKey::Sentence(VersionId(uuid::Uuid::new_v4())),
        GapKey::Summary(NodeId(uuid::Uuid::new_v4())),
        GapKey::Embedding(text_hash(&w, "nobody says this").await),
    ] {
        let e = caller
            .record_gap_failure(w.tenant, &scope, &key, REFUSED)
            .await
            .unwrap_err();
        assert!(
            matches!(e, gnomon::Error::InvalidWrite(_)),
            "{key:?}: {e:?}"
        );
    }
    // A code with a space or a capital is no name.
    let f = fixture(&w).await;
    let e = caller
        .record_gap_failure(
            w.tenant,
            &scope,
            &GapKey::Sentence(f.version),
            "The model refused",
        )
        .await
        .unwrap_err();
    assert_eq!(
        e.sqlstate(),
        Some(SqlState::CHECK_VIOLATION.code()),
        "{e:?}"
    );
    assert!(failures(&w).await.is_empty());
}

/// Asserts that a call was refused because the caller cannot see the Scope.
#[track_caller]
fn not_visible(e: gnomon::Error) {
    assert!(
        matches!(&e, gnomon::Error::InvalidWrite(why) if why.contains("is not visible")),
        "{e:?}"
    );
}

#[tokio::test]
async fn a_caller_of_another_scope_records_and_reads_nothing() {
    let w = World::new().await;
    let f = fixture(&w).await;
    record(&w, &GapKey::Sentence(f.version)).await;
    let other = w.worker_in("billing");
    // The Scope is not visible to the caller, so each call is refused as such.
    let e = other
        .record_gap_failure(
            w.tenant,
            &Scope::new(SCOPE),
            &GapKey::Sentence(f.version),
            REFUSED,
        )
        .await
        .unwrap_err();
    not_visible(e);
    let e = other
        .read_gap_failures(w.tenant, &Scope::new(SCOPE))
        .await
        .unwrap_err();
    not_visible(e);
    let e = other
        .reset_gap_failures(w.tenant, &Scope::new(SCOPE), None)
        .await
        .unwrap_err();
    not_visible(e);
    assert_eq!(failures(&w).await.len(), 1);
}

#[tokio::test]
async fn erasing_the_episode_removes_the_records_of_what_it_took() {
    let w = World::new().await;
    let f = fixture(&w).await;
    let acme = text_hash(&w, "Acme").await;
    record(&w, &GapKey::Sentence(f.version)).await;
    record(&w, &GapKey::Embedding(acme.clone())).await;
    record(&w, &GapKey::Summary(f.node)).await;

    // The Episode stated the company and the Edge, and erasing it takes the
    // Edge Version and the company with them.
    w.erase(f.edge_episode).await;

    let left = failures(&w).await;
    assert_eq!(
        left,
        vec![(GapKey::Summary(f.node), REFUSED.to_owned())],
        "{left:?}"
    );
    let admin = w.db.admin().await;
    let rows = admin
        .query("select 1 from gnomon.gap_failure where text_hash is not null or version_id is not null", &[])
        .await
        .unwrap();
    assert!(rows.is_empty());
}

#[tokio::test]
async fn a_text_two_rows_share_keeps_its_record_until_the_last_leaves() {
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let second = w.episode(at(2024, 1, 2), None).await;
    let a = w
        .node(
            "company",
            first,
            ValidTime::UNKNOWN,
            json!({ "name": "Shared" }),
        )
        .await;
    let _b = w
        .node(
            "company",
            second,
            ValidTime::UNKNOWN,
            json!({ "name": "Shared" }),
        )
        .await;
    let hash = text_hash(&w, "Shared").await;
    record(&w, &GapKey::Embedding(hash.clone())).await;

    w.erase(first).await;
    assert_eq!(
        failures(&w).await.len(),
        1,
        "another Node still has the name"
    );
    let _ = a;

    w.erase(second).await;
    assert!(failures(&w).await.is_empty());
}

#[tokio::test]
async fn a_text_two_sentences_share_keeps_its_record_until_both_are_replaced() {
    // Two Edges say the same, and no name has their text.
    let w = World::new().await;
    let f = fixture(&w).await;
    let bolt = w
        .node(
            "company",
            f.edge_episode,
            ValidTime::UNKNOWN,
            json!({ "name": "Bolt" }),
        )
        .await;
    let other = w
        .edge(
            f.node,
            bolt,
            f.edge_episode,
            ValidTime::UNKNOWN,
            json!({ "share": 1 }),
        )
        .await;
    let other = w.current_edge_version(other, at(2025, 1, 1)).await;
    let said = "Jo holds a share";
    w.store_sentence(f.version, said).await;
    w.store_sentence(other, said).await;
    record(&w, &GapKey::Embedding(text_hash(&w, said).await)).await;

    w.store_sentence(f.version, "Jo owns 5 percent of Acme")
        .await;
    assert_eq!(failures(&w).await.len(), 1, "the other Edge still says it");

    // Another text with a vector keeps no record of this one.
    support::vectors::embed_text(&w, SCOPE, "Jo", &Rng::new(2).unit())
        .await
        .unwrap();
    w.store_sentence(other, "Jo owns 1 percent of Bolt").await;
    assert!(failures(&w).await.is_empty());
}

#[tokio::test]
async fn a_record_goes_with_the_last_row_of_its_own_scope_that_has_its_text() {
    // Billing names a Node with the Edge's Sentence, and a Node of support
    // has a second Sentence as an Alias.
    let w = World::new().await;
    let f = fixture(&w).await;
    let said = "Jo holds a share";
    let aliased = "Jo has a stake";
    let billing = w.episode_in("billing", at(2024, 1, 1), "an Episode").await;
    w.node_in("billing", "company", billing, json!({ "name": said }))
        .await;
    w.node(
        "company",
        f.edge_episode,
        ValidTime::UNKNOWN,
        json!({ "name": "Dee", "aliases": [aliased] }),
    )
    .await;

    w.store_sentence(f.version, said).await;
    let key = GapKey::Embedding(text_hash(&w, said).await);
    record(&w, &key).await;
    let both = w.seeing(&[SCOPE, "billing"]);
    both.record_gap_failure(w.tenant, &Scope::new("billing"), &key, REFUSED)
        .await
        .unwrap();
    w.store_sentence(f.version, aliased).await;
    assert!(
        failures(&w).await.is_empty(),
        "billing's name keeps no record"
    );
    let billing_records = both
        .read_gap_failures(w.tenant, &Scope::new("billing"))
        .await
        .unwrap();
    assert_eq!(billing_records.len(), 1, "billing's own record stays");

    record(&w, &GapKey::Embedding(text_hash(&w, aliased).await)).await;
    w.store_sentence(f.version, "Jo owns 5 percent of Acme")
        .await;
    assert_eq!(failures(&w).await.len(), 1, "the Alias still has the text");
}

#[tokio::test]
async fn a_record_survives_a_rolled_back_deletion() {
    let w = World::new().await;
    let first = w.episode(at(2024, 1, 1), None).await;
    let _a = w
        .node(
            "company",
            first,
            ValidTime::UNKNOWN,
            json!({ "name": "Solo" }),
        )
        .await;
    let hash = text_hash(&w, "Solo").await;
    record(&w, &GapKey::Embedding(hash.clone())).await;

    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    tx.erase_episode(first).await.unwrap();
    tx.rollback().await.unwrap();

    assert_eq!(failures(&w).await.len(), 1);
}
