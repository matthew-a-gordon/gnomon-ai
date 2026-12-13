//! Seam 1, Summaries and Communities (ADR-0003, ADR-0014, ADR-0015,
//! `0003_reads_and_writes.sql`), through the Rust core's Store API against real Postgres:
//! writing and reading a Summary of a Node and a Community of Nodes with
//! their Citations, regenerating one by closing the old row, the one-Scope
//! rule, Tenant and Scope isolation, and Erasure of an Episode, a Node and a
//! Scope. The adversarial cases live in sql_boundary.rs, and the no-residue
//! test in erase_episode.rs covers all five tables.

#![allow(clippy::unwrap_used)]

mod support;

use gnomon::{
    AsOf, Community, CommunityId, DerivedCitation, EpisodeId, Error, NewCommunity, NewSummary,
    NodeId, Scope, Summary, SummaryId,
};
use serde_json::json;
use support::erasure::{ALL_SCOPES, SCOPE, World, at, values};
use tokio_postgres::types::Type;
use uuid::Uuid;

const BILLING: &str = "billing";

fn summary(scope: &str, node: NodeId, content: &str, cites: &[EpisodeId]) -> NewSummary {
    NewSummary {
        scope: Scope::new(scope),
        node,
        content: content.into(),
        as_of_valid: at(2024, 6, 1),
        citations: cites.iter().map(|e| DerivedCitation::of(*e)).collect(),
    }
}

fn community(
    scope: &str,
    members: &[NodeId],
    content: &str,
    cites: &[EpisodeId],
    replaces: &[CommunityId],
) -> NewCommunity {
    NewCommunity {
        scope: Scope::new(scope),
        replaces: replaces.to_vec(),
        inherits: None,
        members: members.to_vec(),
        content: content.into(),
        as_of_valid: at(2024, 6, 1),
        citations: cites.iter().map(|e| DerivedCitation::of(*e)).collect(),
    }
}

async fn write_summary(w: &World, s: &NewSummary) -> SummaryId {
    w.seeing(ALL_SCOPES)
        .write_summary(w.tenant, s)
        .await
        .unwrap()
}

async fn write_community(w: &World, c: &NewCommunity) -> CommunityId {
    w.seeing(ALL_SCOPES)
        .write_community(w.tenant, c)
        .await
        .unwrap()
}

/// The current Summaries of a Node that a user of every Scope reads at a
/// valid-at instant after every `as_of_valid` the tests write.
async fn current_summaries(w: &World, node: NodeId) -> Vec<Summary> {
    w.seeing(ALL_SCOPES)
        .read_summaries(w.tenant, node, AsOf::current(at(2025, 1, 1)))
        .await
        .unwrap()
}

async fn current_communities(w: &World, node: NodeId) -> Vec<Community> {
    w.seeing(ALL_SCOPES)
        .read_communities(w.tenant, node, AsOf::current(at(2025, 1, 1)))
        .await
        .unwrap()
}

/// How many rows of a table name `id` in `column`, past RLS.
async fn rows_naming(w: &World, table: &str, column: &str, id: Uuid) -> i64 {
    w.db.admin()
        .await
        .query_typed(
            &format!("select count(*) from gnomon.{table} where {column} = $1"),
            &[(&id, Type::UUID)],
        )
        .await
        .unwrap()[0]
        .get(0)
}

fn assert_invalid_write<T: std::fmt::Debug>(r: Result<T, Error>, says: &str, what: &str) {
    match r {
        Err(Error::InvalidWrite(m)) => assert!(m.contains(says), "{what}: {m}"),
        other => panic!("{what}: expected an invalid write saying {says:?}, got {other:?}"),
    }
}

#[tokio::test]
async fn a_summary_of_a_node_is_read_with_its_citations_from_the_valid_at_instant_it_was_written_for()
 {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let g = w.episode(at(2024, 2, 1), None).await;
    let a = w
        .node(
            "account",
            f,
            gnomon::ValidTime::UNKNOWN,
            json!({ "plan": "pro" }),
        )
        .await;
    let mut new = summary(SCOPE, a, "An account on the pro plan since January.", &[f]);
    new.citations.push(DerivedCitation {
        episode: g,
        property: Some("plan".into()),
        place: Some("line 3".into()),
    });
    let id = write_summary(&w, &new).await;

    let read = current_summaries(&w, a).await;
    assert_eq!(read.len(), 1, "{read:?}");
    let s = &read[0];
    assert_eq!(s.id, id);
    assert_eq!(s.scope, Scope::new(SCOPE));
    assert_eq!(s.node, a);
    assert_eq!(s.content, "An account on the pro plan since January.");
    assert_eq!(s.as_of_valid, at(2024, 6, 1));
    assert_eq!(s.recorded_to, None, "it is current");
    let mut expected = new.citations.clone();
    expected.sort_by_key(|c| c.episode.0);
    assert_eq!(s.citations, expected);

    // At a valid-at instant before the one it was written for, a read finds
    // no Summary, and at that instant it finds this one (ADR-0015).
    for (valid_at, found) in [(at(2024, 5, 31), 0), (at(2024, 6, 1), 1)] {
        let n = w
            .caller()
            .read_summaries(w.tenant, a, AsOf::current(valid_at))
            .await
            .unwrap()
            .len();
        assert_eq!(n, found, "read at {valid_at}");
    }
}

#[tokio::test]
async fn regenerating_a_summary_closes_the_old_row_which_an_earlier_known_at_still_reads_and_deletes_nothing()
 {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let g = w.episode(at(2024, 2, 1), None).await;
    let a = w
        .node(
            "account",
            f,
            gnomon::ValidTime::UNKNOWN,
            json!({ "plan": "pro" }),
        )
        .await;
    let first = write_summary(&w, &summary(SCOPE, a, "first", &[f])).await;
    let first_row = current_summaries(&w, a).await.remove(0);
    let second = write_summary(&w, &summary(SCOPE, a, "second", &[f, g])).await;

    let now = current_summaries(&w, a).await;
    assert_eq!(now.len(), 1, "one current Summary per Node and Scope");
    assert_eq!((now[0].id, now[0].content.as_str()), (second, "second"));

    // The first row is closed when the second was written, and a read at a
    // known-at instant before that still finds it with its Citation.
    let then = w
        .caller()
        .read_summaries(
            w.tenant,
            a,
            AsOf::at(at(2025, 1, 1), first_row.recorded_from),
        )
        .await
        .unwrap();
    assert_eq!(then.len(), 1, "{then:?}");
    assert_eq!((then[0].id, then[0].content.as_str()), (first, "first"));
    assert_eq!(then[0].recorded_to, Some(now[0].recorded_from));
    assert_eq!(then[0].citations, vec![DerivedCitation::of(f)]);

    // Nothing was deleted: both rows and all three Citations stand.
    assert_eq!(rows_naming(&w, "summary", "node_id", a.0).await, 2);
    assert_eq!(
        rows_naming(&w, "summary_citation", "summary_id", first.0).await,
        1
    );
    assert_eq!(
        rows_naming(&w, "summary_citation", "summary_id", second.0).await,
        2
    );
}

#[tokio::test]
async fn regenerating_a_summary_its_own_transaction_wrote_replaces_that_row_alone() {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let pro = json!({ "plan": "pro" });
    let a = w.node("account", f, gnomon::ValidTime::UNKNOWN, pro).await;
    let basic = json!({ "plan": "basic" });
    let b = w
        .node("account", f, gnomon::ValidTime::UNKNOWN, basic)
        .await;
    let caller = w.seeing(ALL_SCOPES);
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    tx.write_summary(&summary(SCOPE, a, "a first draft", &[f]))
        .await
        .unwrap();
    let other = tx
        .write_summary(&summary(SCOPE, b, "the other account", &[f]))
        .await
        .unwrap();
    tx.write_summary(&summary(SCOPE, a, "a second draft", &[f]))
        .await
        .unwrap();
    tx.commit().await.unwrap();

    let contents = |s: Vec<Summary>| s.into_iter().map(|s| s.content).collect::<Vec<_>>();
    assert_eq!(contents(current_summaries(&w, a).await), ["a second draft"]);
    assert_eq!(
        contents(current_summaries(&w, b).await),
        ["the other account"]
    );
    // The first draft left no row, and the other Summary keeps its Citation.
    assert_eq!(rows_naming(&w, "summary", "node_id", a.0).await, 1);
    assert_eq!(
        rows_naming(&w, "summary_citation", "summary_id", other.0).await,
        1
    );
}

#[tokio::test]
async fn a_node_joined_by_an_edge_of_another_scope_has_one_summary_in_each_scope() {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let b = w.episode_in(BILLING, at(2024, 1, 2), "billing's").await;
    let a = w
        .node(
            "account",
            f,
            gnomon::ValidTime::UNKNOWN,
            json!({ "plan": "pro" }),
        )
        .await;
    let acme = w
        .node_in(BILLING, "company", b, json!({ "name": "Acme" }))
        .await;
    w.edge_in(BILLING, a, acme, b, json!({ "share": 5 })).await;
    write_summary(&w, &summary(SCOPE, a, "support's account", &[f])).await;
    write_summary(&w, &summary(BILLING, a, "owns 5% of Acme", &[b])).await;

    let both = current_summaries(&w, a).await;
    let seen: Vec<(&str, &str)> = both
        .iter()
        .map(|s| (s.scope.as_str(), s.content.as_str()))
        .collect();
    assert_eq!(
        seen,
        vec![(BILLING, "owns 5% of Acme"), (SCOPE, "support's account")]
    );
    // Each Scope's caller reads only its own.
    for (scope, content) in [(SCOPE, "support's account"), (BILLING, "owns 5% of Acme")] {
        let own = w
            .seeing(&[scope])
            .read_summaries(w.tenant, a, AsOf::current(at(2025, 1, 1)))
            .await
            .unwrap();
        assert_eq!(own.len(), 1, "{scope}: {own:?}");
        assert_eq!(own[0].content, content);
    }
}

#[tokio::test]
async fn a_summary_cites_only_episodes_of_its_own_scope_and_at_least_one() {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let b = w.episode_in(BILLING, at(2024, 1, 2), "billing's").await;
    let hr = w.episode_in("hr", at(2024, 1, 3), "hr's").await;
    let a = w
        .node(
            "account",
            f,
            gnomon::ValidTime::UNKNOWN,
            json!({ "plan": "pro" }),
        )
        .await;
    let both = w.seeing(&[SCOPE, BILLING]);

    // An Episode of another Scope the caller sees is refused by its Scope
    // (ADR-0014), and one of a Scope it cannot see is not visible.
    assert_invalid_write(
        both.write_summary(w.tenant, &summary(SCOPE, a, "mixed", &[f, b]))
            .await,
        "cites only Episodes of its own Scope",
        "an Episode of billing in a Summary of support",
    );
    assert_invalid_write(
        both.write_summary(w.tenant, &summary(SCOPE, a, "hidden", &[f, hr]))
            .await,
        "is not visible to the caller",
        "an Episode of a Scope the caller cannot see",
    );
    assert_invalid_write(
        both.write_summary(w.tenant, &summary(SCOPE, a, "uncited", &[]))
            .await,
        "at least one Episode",
        "a Summary with no Citation",
    );
    // A Summary in a Scope the caller cannot see, or of a Node it cannot see.
    assert_invalid_write(
        both.write_summary(w.tenant, &summary("hr", a, "elsewhere", &[hr]))
            .await,
        "Scope hr is not visible",
        "a Summary in a Scope the caller cannot see",
    );
    assert_invalid_write(
        w.seeing(&[BILLING])
            .write_summary(w.tenant, &summary(BILLING, a, "of support's Node", &[b]))
            .await,
        "is not visible to the caller",
        "a Summary of a Node the caller cannot see",
    );
    assert_eq!(rows_naming(&w, "summary", "node_id", a.0).await, 0);
}

#[tokio::test]
async fn another_tenant_and_another_scope_read_no_summary_or_community() {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let a = w
        .node(
            "account",
            f,
            gnomon::ValidTime::UNKNOWN,
            json!({ "plan": "pro" }),
        )
        .await;
    write_summary(&w, &summary(SCOPE, a, "support's", &[f])).await;
    let support_community = write_community(
        &w,
        &community(SCOPE, &[a], "support's Community", &[f], &[]),
    )
    .await;
    assert_eq!(current_summaries(&w, a).await.len(), 1);
    assert_eq!(current_communities(&w, a).await.len(), 1);

    let as_of = AsOf::current(at(2025, 1, 1));
    let billing = w.seeing(&[BILLING]);
    assert!(
        billing
            .read_summaries(w.tenant, a, as_of)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        billing
            .read_communities(w.tenant, a, as_of)
            .await
            .unwrap()
            .is_empty()
    );
    // One Community by its ID is read only by a caller who sees its Scope.
    let own = w
        .seeing(&[SCOPE])
        .read_community(w.tenant, support_community, as_of)
        .await
        .unwrap()
        .expect("the Community is readable in its own Scope");
    assert_eq!(own.members, vec![a]);
    assert!(
        billing
            .read_community(w.tenant, support_community, as_of)
            .await
            .unwrap()
            .is_none()
    );
    let other = support::tenant();
    let stranger = w.store.as_worker(other, Scope::new(SCOPE), None);
    assert!(
        stranger
            .read_community(other, support_community, as_of)
            .await
            .unwrap()
            .is_none()
    );
    assert!(
        stranger
            .read_summaries(other, a, as_of)
            .await
            .unwrap()
            .is_empty()
    );
    assert!(
        stranger
            .read_communities(other, a, as_of)
            .await
            .unwrap()
            .is_empty()
    );
    // Naming the first Tenant from the second's claims is refused.
    assert!(matches!(
        stranger.read_summaries(w.tenant, a, as_of).await,
        Err(Error::TenantMismatch(_))
    ));
    assert!(matches!(
        stranger
            .write_summary(w.tenant, &summary(SCOPE, a, "forged", &[f]))
            .await,
        Err(Error::TenantMismatch(_))
    ));
}

#[tokio::test]
async fn a_community_is_read_with_its_nodes_and_citations_and_regenerating_it_closes_the_old_one() {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let g = w.episode(at(2024, 2, 1), None).await;
    let a = w
        .node(
            "account",
            f,
            gnomon::ValidTime::UNKNOWN,
            json!({ "plan": "pro" }),
        )
        .await;
    let acme = w
        .node(
            "company",
            f,
            gnomon::ValidTime::UNKNOWN,
            json!({ "name": "Acme" }),
        )
        .await;
    let globex = w
        .node(
            "company",
            g,
            gnomon::ValidTime::UNKNOWN,
            json!({ "name": "Globex" }),
        )
        .await;
    let first = write_community(&w, &community(SCOPE, &[acme, a], "a and Acme", &[f], &[])).await;
    let first_row = current_communities(&w, a).await.remove(0);
    let mut expected_members = vec![a, acme];
    expected_members.sort_by_key(|n| n.0);
    assert_eq!(first_row.id, first);
    assert_eq!(first_row.members, expected_members);
    assert_eq!(first_row.content, "a and Acme");
    assert_eq!(first_row.citations, vec![DerivedCitation::of(f)]);
    assert_eq!(first_row.recorded_to, None);
    assert!(current_communities(&w, globex).await.is_empty());

    // Globex joins: the regenerated Community replaces the first.
    let second = write_community(
        &w,
        &community(
            SCOPE,
            &[a, acme, globex],
            "a, Acme and Globex",
            &[f, g],
            &[first],
        ),
    )
    .await;
    for node in [a, acme, globex] {
        let now = current_communities(&w, node).await;
        assert_eq!(now.len(), 1, "{now:?}");
        assert_eq!(now[0].id, second);
        assert_eq!(now[0].members.len(), 3);
    }
    let then = w
        .caller()
        .read_communities(
            w.tenant,
            a,
            AsOf::at(at(2025, 1, 1), first_row.recorded_from),
        )
        .await
        .unwrap();
    assert_eq!(then.len(), 1);
    assert_eq!(then[0].id, first);
    assert!(then[0].recorded_to.is_some(), "the first was closed");
    assert_eq!(
        rows_naming(&w, "community_member", "community_id", first.0).await,
        2,
        "nothing was deleted"
    );

    // A Community it already replaced is not current, so it cannot be
    // replaced again. Nor can a Node of no Community start one with none.
    assert_invalid_write(
        w.caller()
            .write_community(w.tenant, &community(SCOPE, &[a], "again", &[f], &[first]))
            .await,
        "is not a current Community",
        "replacing a closed Community",
    );
    assert_invalid_write(
        w.caller()
            .write_community(w.tenant, &community(SCOPE, &[], "empty", &[f], &[]))
            .await,
        "at least one Node",
        "a Community of no Node",
    );
}

#[tokio::test]
async fn a_community_holds_only_nodes_of_its_own_scope_even_one_the_caller_sees() {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let b = w.episode_in(BILLING, at(2024, 1, 2), "billing's").await;
    let a = w
        .node(
            "account",
            f,
            gnomon::ValidTime::UNKNOWN,
            json!({ "plan": "pro" }),
        )
        .await;
    let acme = w
        .node_in(BILLING, "company", b, json!({ "name": "Acme" }))
        .await;
    // Edges of billing join both, but a Community is detected over one
    // Scope's Nodes (ADR-0014), and `a` is support's.
    w.edge_in(BILLING, a, acme, b, json!({ "share": 5 })).await;
    let both = w.seeing(&[SCOPE, BILLING]);
    assert_invalid_write(
        both.write_community(
            w.tenant,
            &community(BILLING, &[acme, a], "across", &[b], &[]),
        )
        .await,
        "holds only Nodes of its own Scope",
        "a Node of support in a Community of billing",
    );
    assert_invalid_write(
        both.write_community(
            w.tenant,
            &community(SCOPE, &[a], "cites billing", &[b], &[]),
        )
        .await,
        "cites only Episodes of its own Scope",
        "a Community citing another Scope's Episode",
    );
    let admin = w.db.admin().await;
    let n: i64 = admin
        .query_typed("select count(*) from gnomon.community", &[])
        .await
        .unwrap()[0]
        .get(0);
    assert_eq!(n, 0);
    // In billing alone it is written.
    write_community(&w, &community(BILLING, &[acme], "Acme", &[b], &[])).await;
    assert_eq!(current_communities(&w, acme).await.len(), 1);
}

#[tokio::test]
async fn a_community_replaces_only_a_current_community_of_its_own_scope() {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let b = w.episode_in(BILLING, at(2024, 1, 2), "billing's").await;
    let pro = json!({ "plan": "pro" });
    let a = w.node("account", f, gnomon::ValidTime::UNKNOWN, pro).await;
    let acme = w
        .node_in(BILLING, "company", b, json!({ "name": "Acme" }))
        .await;
    let billing = write_community(&w, &community(BILLING, &[acme], "Acme alone", &[b], &[])).await;

    let replaced = w
        .seeing(ALL_SCOPES)
        .write_community(
            w.tenant,
            &community(SCOPE, &[a], "the account alone", &[f], &[billing]),
        )
        .await;
    assert_invalid_write(
        replaced,
        &format!(
            "Community {} is not a current Community of Scope {SCOPE} the caller sees",
            billing.0
        ),
        "replacing a Community of another Scope",
    );
    assert_eq!(current_communities(&w, acme).await.len(), 1);
}

#[tokio::test]
async fn ending_or_replacing_a_community_takes_that_community_alone() {
    // Communities an earlier transaction wrote, and in one transaction more
    // that it ends or replaces beside one it keeps.
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let b = w.episode_in(BILLING, at(2024, 1, 2), "billing's").await;
    let mut accounts = Vec::new();
    for plan in ["a", "c", "d", "e", "g"] {
        let values = json!({ "plan": plan });
        accounts.push(
            w.node("account", f, gnomon::ValidTime::UNKNOWN, values)
                .await,
        );
    }
    let [a, c, d, e, g] = <[NodeId; 5]>::try_from(accounts).unwrap();
    let acme = w
        .node_in(BILLING, "company", b, json!({ "name": "Acme" }))
        .await;
    let first = write_community(&w, &community(SCOPE, &[a], "a", &[f], &[])).await;
    let kept = write_community(&w, &community(SCOPE, &[c], "c", &[f], &[])).await;
    let billing = write_community(&w, &community(BILLING, &[acme], "Acme", &[b], &[])).await;

    let caller = w.seeing(ALL_SCOPES);
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    let ended = tx
        .write_community(&community(SCOPE, &[d], "d", &[f], &[]))
        .await
        .unwrap();
    let stays = tx
        .write_community(&community(SCOPE, &[e], "e", &[f], &[]))
        .await
        .unwrap();
    let draft = tx
        .write_community(&community(SCOPE, &[g], "g draft", &[f], &[]))
        .await
        .unwrap();
    let redrafted = tx
        .write_community(&community(SCOPE, &[g], "g", &[f], &[draft]))
        .await
        .unwrap();
    let support = Scope::new(SCOPE);
    tx.end_community(&support, ended).await.unwrap();
    tx.end_community(&support, first).await.unwrap();
    tx.commit().await.unwrap();

    let mut current: Vec<CommunityId> = Vec::new();
    for node in [a, c, d, e, g, acme] {
        current.extend(current_communities(&w, node).await.iter().map(|c| c.id));
    }
    assert_eq!(current, [kept, stays, redrafted, billing]);
    // What the transaction wrote and then ended or replaced left no row, and
    // what it kept has its Node and its Citation.
    for (id, rows) in [(ended, 0), (draft, 0), (stays, 1), (redrafted, 1)] {
        assert_eq!(rows_naming(&w, "community", "id", id.0).await, rows);
        for table in ["community_member", "community_citation"] {
            assert_eq!(
                rows_naming(&w, table, "community_id", id.0).await,
                rows,
                "{table} of {id:?}"
            );
        }
    }

    // A Community of another Scope is not ended through this one.
    let refused = caller.end_community(w.tenant, &support, billing).await;
    assert_invalid_write(
        refused,
        &format!(
            "Community {} is not a current Community of Scope {SCOPE} the caller sees",
            billing.0
        ),
        "ending a Community of another Scope",
    );
    assert_eq!(current_communities(&w, acme).await.len(), 1);
}

#[tokio::test]
async fn ending_a_community_holds_the_lock_of_each_of_its_nodes_and_of_no_other() {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let pro = json!({ "plan": "pro" });
    let held = w.node("account", f, gnomon::ValidTime::UNKNOWN, pro).await;
    let basic = json!({ "plan": "basic" });
    let other = w
        .node("account", f, gnomon::ValidTime::UNKNOWN, basic)
        .await;
    let ended = write_community(&w, &community(SCOPE, &[held], "held", &[f], &[])).await;
    write_community(&w, &community(SCOPE, &[other], "other", &[f], &[])).await;

    let caller = w.seeing(ALL_SCOPES);
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    tx.end_community(&Scope::new(SCOPE), ended).await.unwrap();
    let admin = w.db.admin().await;
    let mut free = Vec::new();
    for (name, node) in [("held", held), ("other", other)] {
        let taken: bool = admin
            .query_typed(
                "select pg_try_advisory_xact_lock(gnomon.node_lock_key($1, $2))",
                &[(&w.tenant.0, Type::UUID), (&node.0, Type::UUID)],
            )
            .await
            .unwrap()[0]
            .get(0);
        if taken {
            free.push(name);
        }
    }
    tx.commit().await.unwrap();
    assert_eq!(free, ["other"], "the locks the end did not hold");
}

#[tokio::test]
async fn a_community_another_transaction_replaced_or_ended_meanwhile_is_refused() {
    // The first transaction closes the Community and holds its row. The
    // second, which read it as current, waits for the row, and then finds
    // it closed: it retries, and is refused.
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let mut accounts = Vec::new();
    for plan in ["a", "b", "c"] {
        let values = json!({ "plan": plan });
        accounts.push(
            w.node("account", f, gnomon::ValidTime::UNKNOWN, values)
                .await,
        );
    }
    let [a, b, c] = <[NodeId; 3]>::try_from(accounts).unwrap();
    for end in [false, true] {
        let old = write_community(&w, &community(SCOPE, &[a], "a", &[f], &[])).await;
        let caller = w.seeing(ALL_SCOPES);
        let mut first = caller.transaction(w.tenant).await.unwrap();
        first
            .write_community(&community(SCOPE, &[b], "b", &[f], &[old]))
            .await
            .unwrap();
        let tenant = w.tenant;
        let second = tokio::spawn({
            let store = w.db.store().await;
            async move {
                let caller = store.as_user(values(json!({
                    "role": "authenticated",
                    "app_metadata": { "tenant_id": tenant.0.to_string(), "scopes": ALL_SCOPES },
                })));
                if end {
                    caller.end_community(tenant, &Scope::new(SCOPE), old).await
                } else {
                    caller
                        .write_community(tenant, &community(SCOPE, &[c], "c", &[f], &[old]))
                        .await
                        .map(|_| ())
                }
            }
        });
        let admin = w.db.admin().await;
        let mut waiting = 0;
        for _ in 0..200 {
            waiting = admin
                .query_typed(
                    "select count(*) from pg_stat_activity
                     where wait_event_type = 'Lock' and datname = current_database()",
                    &[],
                )
                .await
                .unwrap()[0]
                .get::<_, i64>(0);
            if waiting >= 1 {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(waiting, 1, "the second transaction waits on the first");
        first.commit().await.unwrap();
        let second = tokio::time::timeout(std::time::Duration::from_secs(30), second)
            .await
            .unwrap()
            .unwrap();
        assert_invalid_write(
            second,
            &format!("Community {} is not a current Community", old.0),
            if end { "ending" } else { "replacing" },
        );
        // Clear the way for the next round.
        let current = current_communities(&w, b).await;
        caller
            .end_community(w.tenant, &Scope::new(SCOPE), current[0].id)
            .await
            .unwrap();
    }
}

#[tokio::test]
async fn the_reads_of_a_scope_and_a_community_take_their_own_rows_as_of_the_instants_asked() {
    // A Summary and a Community of `a`, each regenerated once, a Community
    // of `c` citing another Episode, and a Summary of billing's Node.
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let g = w.episode(at(2024, 1, 3), None).await;
    let b = w.episode_in(BILLING, at(2024, 1, 2), "billing's").await;
    let pro = json!({ "plan": "pro" });
    let a = w.node("account", f, gnomon::ValidTime::UNKNOWN, pro).await;
    let basic = json!({ "plan": "basic" });
    let c = w
        .node("account", g, gnomon::ValidTime::UNKNOWN, basic)
        .await;
    let acme = w
        .node_in(BILLING, "company", b, json!({ "name": "Acme" }))
        .await;
    write_summary(&w, &summary(SCOPE, a, "a first", &[f])).await;
    let second = write_summary(&w, &summary(SCOPE, a, "a second", &[f])).await;
    write_summary(&w, &summary(BILLING, acme, "Acme", &[b])).await;
    let old = write_community(&w, &community(SCOPE, &[a], "a first", &[f], &[])).await;
    let new = write_community(&w, &community(SCOPE, &[a], "a second", &[f], &[old])).await;
    let other = write_community(&w, &community(SCOPE, &[c], "c", &[g], &[])).await;
    let caller = w.seeing(ALL_SCOPES);
    let support = Scope::new(SCOPE);
    let late = at(2025, 1, 1);
    // `at(2024, 6, 1)` is the valid-at instant every row was written for.
    let written_for = at(2024, 6, 1);
    let too_early = at(2024, 5, 31);
    let summaries = caller
        .read_scope_summaries(w.tenant, &support, AsOf::current(late))
        .await
        .unwrap();
    let replaced_at = summaries[0].recorded_from;
    let episodes = |c: &[DerivedCitation]| c.iter().map(|c| c.episode).collect::<Vec<_>>();

    // The Scope's Summaries: at the instant the second replaced the first,
    // the second alone, with its Citation; none before the valid-at instant
    // they were written for.
    let then = caller
        .read_scope_summaries(w.tenant, &support, AsOf::at(late, replaced_at))
        .await
        .unwrap();
    let seen: Vec<_> = then
        .iter()
        .map(|s| (s.id, episodes(&s.citations)))
        .collect();
    assert_eq!(seen, [(second, vec![f])]);
    let ids = |s: &[Summary]| s.iter().map(|s| s.id).collect::<Vec<_>>();
    assert_eq!(ids(&summaries), [second], "support's alone, not billing's");
    // A Node's Summaries, likewise.
    let of_a = caller
        .read_summaries(w.tenant, a, AsOf::at(late, replaced_at))
        .await
        .unwrap();
    assert_eq!(ids(&of_a), [second]);
    let early = caller
        .read_scope_summaries(w.tenant, &support, AsOf::current(too_early))
        .await
        .unwrap();
    assert!(early.is_empty(), "{early:?}");

    // A Node's Communities: at the instant the new one replaced the old, the
    // new one alone, with its own Nodes and Citation; none too early.
    let new_row = caller
        .read_community(w.tenant, new, AsOf::current(late))
        .await
        .unwrap()
        .unwrap();
    let swapped = AsOf::at(late, new_row.recorded_from);
    let held = caller.read_communities(w.tenant, a, swapped).await.unwrap();
    let seen: Vec<_> = held
        .iter()
        .map(|k| (k.id, k.members.clone(), episodes(&k.citations)))
        .collect();
    assert_eq!(seen, [(new, vec![a], vec![f])]);
    let early = caller
        .read_communities(w.tenant, a, AsOf::current(too_early))
        .await
        .unwrap();
    assert!(early.is_empty(), "{early:?}");

    // One Community by ID, likewise.
    assert_eq!(
        (new_row.members.clone(), episodes(&new_row.citations)),
        (vec![a], vec![f])
    );
    let other_row = caller
        .read_community(w.tenant, other, AsOf::current(late))
        .await
        .unwrap()
        .unwrap();
    assert_eq!(
        (
            other_row.id,
            other_row.members,
            episodes(&other_row.citations)
        ),
        (other, vec![c], vec![g])
    );
    let read = async |id: CommunityId, as_of: AsOf| {
        caller
            .read_community(w.tenant, id, as_of)
            .await
            .unwrap()
            .map(|k| k.id)
    };
    assert_eq!(read(new, swapped).await, Some(new));
    assert_eq!(
        read(old, swapped).await,
        None,
        "the old one was closed then"
    );
    assert_eq!(read(old, AsOf::current(late)).await, None);
    let first_known = AsOf::at(
        late,
        new_row.recorded_from - jiff::SignedDuration::from_micros(1),
    );
    assert_eq!(
        read(new, first_known).await,
        None,
        "the new one was not yet held"
    );
    assert_eq!(read(new, AsOf::current(written_for)).await, Some(new));
    assert_eq!(read(new, AsOf::current(too_early)).await, None);
}

#[tokio::test]
async fn retract_episode_leaves_every_summary_and_community_as_it_was() {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let e = w.episode(at(2024, 2, 1), None).await;
    let a = w
        .node(
            "account",
            f,
            gnomon::ValidTime::UNKNOWN,
            json!({ "plan": "pro" }),
        )
        .await;
    write_summary(&w, &summary(SCOPE, a, "cites e", &[e])).await;
    write_community(&w, &community(SCOPE, &[a], "cites e", &[e], &[])).await;
    let (summaries, communities) = (
        current_summaries(&w, a).await,
        current_communities(&w, a).await,
    );
    w.caller().retract_episode(w.tenant, e).await.unwrap();
    assert_eq!(current_summaries(&w, a).await, summaries);
    assert_eq!(current_communities(&w, a).await, communities);
}

#[tokio::test]
async fn a_summary_or_community_that_cites_a_retracted_episode_is_refused_at_commit() {
    // A retracted Episode takes no new Citation, of a Summary or a Community
    // either (#258, ADR-0028), even beside an Episode that stands.
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let e = w.episode(at(2024, 2, 1), None).await;
    let a = w
        .node(
            "account",
            f,
            gnomon::ValidTime::UNKNOWN,
            json!({ "plan": "pro" }),
        )
        .await;
    w.caller().retract_episode(w.tenant, e).await.unwrap();

    assert_invalid_write(
        w.seeing(ALL_SCOPES)
            .write_summary(w.tenant, &summary(SCOPE, a, "cites e", &[f, e]))
            .await,
        "is retracted",
        "a Summary",
    );
    assert_invalid_write(
        w.seeing(ALL_SCOPES)
            .write_community(w.tenant, &community(SCOPE, &[a], "cites e", &[f, e], &[]))
            .await,
        "is retracted",
        "a Community",
    );

    assert!(current_summaries(&w, a).await.is_empty());
    assert!(current_communities(&w, a).await.is_empty());
    for table in ["summary_citation", "community_citation"] {
        assert_eq!(
            rows_naming(&w, table, "episode_id", e.0).await,
            0,
            "{table}"
        );
    }
    // Without the retracted Episode, both commit.
    write_summary(&w, &summary(SCOPE, a, "cites f", &[f])).await;
    write_community(&w, &community(SCOPE, &[a], "cites f", &[f], &[])).await;
}

#[tokio::test]
async fn erase_episode_removes_every_summary_and_community_closed_or_open_that_cites_it_and_no_other()
 {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let e = w.episode(at(2024, 2, 1), None).await;
    let a = w
        .node(
            "account",
            f,
            gnomon::ValidTime::UNKNOWN,
            json!({ "plan": "pro" }),
        )
        .await;
    let c = w
        .node(
            "company",
            f,
            gnomon::ValidTime::UNKNOWN,
            json!({ "name": "Acme" }),
        )
        .await;
    // a's Summary cited E, and its regeneration cites F alone. E is
    // retracted, which changes nothing: its Citations still count.
    let closed = write_summary(&w, &summary(SCOPE, a, "cites e", &[f, e])).await;
    let open = write_summary(&w, &summary(SCOPE, a, "cites f", &[f])).await;
    let c_summary = write_summary(&w, &summary(SCOPE, c, "c cites e", &[e])).await;
    let closed_community = write_community(&w, &community(SCOPE, &[a, c], "e's", &[e], &[])).await;
    let open_community = write_community(
        &w,
        &community(SCOPE, &[a, c], "f's", &[f], &[closed_community]),
    )
    .await;
    // A Node is in one current Community, so this one holds another Node.
    let d = w
        .node(
            "company",
            f,
            gnomon::ValidTime::UNKNOWN,
            json!({ "name": "Globex" }),
        )
        .await;
    let other_community =
        write_community(&w, &community(SCOPE, &[d], "e and f", &[f, e], &[])).await;
    w.caller().retract_episode(w.tenant, e).await.unwrap();

    w.erase(e).await;

    for (table, id) in [
        ("summary", closed.0),
        ("summary", c_summary.0),
        ("community", closed_community.0),
        ("community", other_community.0),
    ] {
        assert!(
            !w.exists(table, id).await,
            "{table} {id} cites E and stands"
        );
    }
    for (table, column, id) in [
        ("summary_citation", "summary_id", closed.0),
        ("summary_citation", "summary_id", c_summary.0),
        ("community_citation", "community_id", closed_community.0),
        ("community_member", "community_id", closed_community.0),
        ("community_citation", "community_id", other_community.0),
        ("community_member", "community_id", other_community.0),
        ("summary_citation", "episode_id", e.0),
        ("community_citation", "episode_id", e.0),
    ] {
        assert_eq!(
            rows_naming(&w, table, column, id).await,
            0,
            "{table}.{column}"
        );
    }
    // What cites F alone stands, and is current.
    assert!(w.exists("summary", open.0).await);
    assert!(w.exists("community", open_community.0).await);
    assert_eq!(current_summaries(&w, a).await[0].id, open);
    assert!(
        current_summaries(&w, c).await.is_empty(),
        "c's Summary goes"
    );
    let communities: Vec<CommunityId> = current_communities(&w, c)
        .await
        .into_iter()
        .map(|k| k.id)
        .collect();
    assert_eq!(communities, vec![open_community]);
}

#[tokio::test]
async fn erasing_a_node_removes_its_summaries_in_every_scope_even_one_the_caller_cannot_see_and_its_communities()
 {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let b = w.episode_in(BILLING, at(2024, 1, 2), "billing's").await;
    let x = w
        .node(
            "account",
            f,
            gnomon::ValidTime::UNKNOWN,
            json!({ "plan": "pro" }),
        )
        .await;
    let y = w
        .node(
            "account",
            f,
            gnomon::ValidTime::UNKNOWN,
            json!({ "plan": "basic" }),
        )
        .await;
    let acme = w
        .node_in(BILLING, "company", b, json!({ "name": "Acme" }))
        .await;
    w.edge_in(BILLING, x, acme, b, json!({ "share": 5 })).await;
    w.edge_in(BILLING, y, acme, b, json!({ "share": 6 })).await;
    // Summaries of x and of y in both Scopes, and Communities of support.
    let x_support = write_summary(&w, &summary(SCOPE, x, "x in support", &[f])).await;
    let x_billing = write_summary(&w, &summary(BILLING, x, "x in billing", &[b])).await;
    let y_billing = write_summary(&w, &summary(BILLING, y, "y in billing", &[b])).await;
    let y_support = write_summary(&w, &summary(SCOPE, y, "y in support", &[f])).await;
    let xy = write_community(&w, &community(SCOPE, &[x, y], "x and y", &[f], &[])).await;
    // A Node is in one current Community, so this one holds another Node.
    let z = w
        .node(
            "account",
            f,
            gnomon::ValidTime::UNKNOWN,
            json!({ "plan": "basic" }),
        )
        .await;
    let just_y = write_community(&w, &community(SCOPE, &[z], "z", &[f], &[])).await;
    let billing_community =
        write_community(&w, &community(BILLING, &[acme], "Acme", &[b], &[])).await;

    // The worker of support erases x. It cannot see billing.
    let erasure = w.erase_node(x).await;
    assert_eq!(erasure.erased_nodes, vec![x]);

    for (table, id) in [
        ("summary", x_support.0),
        ("summary", x_billing.0),
        ("community", xy.0),
    ] {
        assert!(!w.exists(table, id).await, "{table} {id} of x stands");
    }
    assert_eq!(rows_naming(&w, "summary", "node_id", x.0).await, 0);
    assert_eq!(
        rows_naming(&w, "summary_citation", "summary_id", x_billing.0).await,
        0
    );
    assert_eq!(rows_naming(&w, "community_member", "node_id", x.0).await, 0);
    // The Erasure removes only the Summaries of the Node it erased: y's
    // Summary in billing, which the worker cannot see either, stands, and so
    // does every row that does not draw on x.
    for (table, id) in [
        ("summary", y_billing.0),
        ("summary", y_support.0),
        ("community", just_y.0),
        ("community", billing_community.0),
    ] {
        assert!(w.exists(table, id).await, "{table} {id} went with x");
    }
    assert_eq!(
        rows_naming(&w, "summary_citation", "summary_id", y_billing.0).await,
        1
    );
}

#[tokio::test]
async fn erasing_a_scope_removes_its_summaries_and_communities_and_the_summaries_of_its_nodes_elsewhere()
 {
    let w = World::new().await;
    let h = w.episode_in("hr", at(2024, 1, 1), "hr's").await;
    let b = w.episode_in(BILLING, at(2024, 1, 2), "billing's").await;
    let f = w.episode(at(2024, 1, 3), None).await;
    let person = w
        .node_in("hr", "account", h, json!({ "plan": "staff" }))
        .await;
    let acme = w
        .node_in(BILLING, "company", b, json!({ "name": "Acme" }))
        .await;
    let a = w
        .node(
            "account",
            f,
            gnomon::ValidTime::UNKNOWN,
            json!({ "plan": "pro" }),
        )
        .await;
    w.edge_in(BILLING, person, acme, b, json!({ "share": 1 }))
        .await;
    let dept = w
        .node_in("hr", "company", h, json!({ "name": "People" }))
        .await;
    w.edge_in("hr", a, dept, h, json!({ "share": 2 })).await;
    // hr's own Summaries and Community, among them a Summary in hr of
    // support's Node a; a Summary in billing of hr's Node; and rows that owe
    // nothing to hr.
    let in_hr = write_summary(&w, &summary("hr", person, "in hr", &[h])).await;
    let a_in_hr = write_summary(&w, &summary("hr", a, "a seen from hr", &[h])).await;
    let hr_community = write_community(&w, &community("hr", &[person], "hr", &[h], &[])).await;
    let person_in_billing = write_summary(&w, &summary(BILLING, person, "in billing", &[b])).await;
    let acme_in_billing = write_summary(&w, &summary(BILLING, acme, "Acme", &[b])).await;
    let a_in_support = write_summary(&w, &summary(SCOPE, a, "a", &[f])).await;
    let billing_community =
        write_community(&w, &community(BILLING, &[acme], "Acme", &[b], &[])).await;

    // The worker of hr erases hr. It cannot see billing or support.
    w.erase_scope("hr").await;

    for (table, id) in [
        ("summary", in_hr.0),
        ("summary", a_in_hr.0),
        ("community", hr_community.0),
        ("summary", person_in_billing.0),
    ] {
        assert!(!w.exists(table, id).await, "{table} {id} stands");
    }
    for (table, id) in [
        ("summary", acme_in_billing.0),
        ("summary", a_in_support.0),
        ("community", billing_community.0),
    ] {
        assert!(w.exists(table, id).await, "{table} {id} went with hr");
    }
    let admin = w.db.admin().await;
    for table in [
        "summary",
        "summary_citation",
        "community",
        "community_member",
        "community_citation",
    ] {
        let n: i64 = admin
            .query_typed(
                &format!("select count(*) from gnomon.{table} where scope = 'hr'"),
                &[],
            )
            .await
            .unwrap()[0]
            .get(0);
        assert_eq!(n, 0, "gnomon.{table} keeps rows of hr");
    }
}

#[tokio::test]
async fn a_node_an_erasure_would_leave_bare_stays_while_a_summary_that_cites_another_episode_names_it()
 {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let e = w.episode(at(2024, 2, 1), None).await;
    // Only E describes b, but b's Summary cites F alone.
    let b = w
        .node(
            "account",
            e,
            gnomon::ValidTime::UNKNOWN,
            json!({ "plan": "pro" }),
        )
        .await;
    let s = write_summary(&w, &summary(SCOPE, b, "cites f", &[f])).await;
    let erasure = w.erase(e).await;
    assert!(!erasure.erased_nodes.contains(&b), "{erasure:?}");
    assert!(w.exists("node", b.0).await, "b stays as a bare identity");
    assert!(w.exists("summary", s.0).await);
    // Erasing b itself takes its Summary.
    w.erase_node(b).await;
    assert!(!w.exists("summary", s.0).await);
}

#[tokio::test]
async fn a_summary_commits_with_the_stage_records_of_its_transaction() {
    let w = World::new().await;
    let f = w.episode(at(2024, 1, 1), None).await;
    let a = w
        .node(
            "account",
            f,
            gnomon::ValidTime::UNKNOWN,
            json!({ "plan": "pro" }),
        )
        .await;
    let caller = w.caller();
    let mut tx = caller.transaction(w.tenant).await.unwrap();
    tx.write_summary(&summary(SCOPE, a, "with its stage", &[f]))
        .await
        .unwrap();
    tx.write_stages(&[gnomon::StageWrite::pending(f, "summaries")])
        .await
        .unwrap();
    tx.commit().await.unwrap();
    let stages: Vec<String> = w
        .stage_records_of(SCOPE, f)
        .await
        .into_iter()
        .map(|r| r.stage)
        .collect();
    assert_eq!(stages, vec!["summaries".to_owned()]);
}
