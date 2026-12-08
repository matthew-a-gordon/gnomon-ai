//! Seam 1 for the failure records of gaps (`0004_search.sql`, #39): a gap
//! whose last attempt failed for a reason a retry cannot change is skipped by
//! the gap listing until its record is reset, repairing the gap ends its
//! record, and no record outlives what it names, an Erasure included.

mod support;

use gnomon::{Gap, GapKey, NodeId, Scope, ValidTime, VersionId};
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
    support::vectors::embed_text(&w, SCOPE, "Jo", &Rng::new(1).unit())
        .await
        .unwrap();

    assert!(failures(&w).await.is_empty());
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
    assert_eq!(e.sqlstate(), Some(&SqlState::CHECK_VIOLATION), "{e:?}");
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
