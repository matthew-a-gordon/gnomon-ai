//! Seam 1, the Erasure of a Node, an Edge or a Scope (ADR-0003, ADR-0005,
//! ADR-0009, ADR-0013): each deletes what it names, every Edge that joins an
//! erased Node whatever the Edge's Scope, and each endpoint those Edges leave
//! with nothing whatever its Scope, through the Rust core's Store API
//! against real Postgres. The oracle test is erase_oracle.rs, and the
//! adversarial cases live in sql_boundary.rs.

#![allow(clippy::unwrap_used)]

mod support;

use std::time::Duration;

use gnomon::{
    Bound, BoundSide, BoundStatement, EndOfValidity, EpisodeId, NewEdge, NodeId, Patch, Precision,
    Retraction, Scope, ValidTime,
};
use serde_json::json;
use support::erasure::{
    ALL_SCOPES, Residue, SCOPE, World, assert_no_residue, assert_only_removed, at, every_row,
    every_row_tables, rows_of, tables_with_a_scope, values,
};
use tokio_postgres::types::Type;
use uuid::Uuid;

/// Text only the erased rows hold, so a scan of every table can find any
/// copy of it.
const MARKER: &str = "erased-51c9";

#[tokio::test]
async fn erasing_an_edge_removes_its_rows_and_its_bare_endpoint_and_nothing_else() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let f = w.episode(at(2024, 1, 2), None).await;
    let acme = w
        .node("company", f, ValidTime::UNKNOWN, json!({ "name": "Acme" }))
        .await;
    let a = w
        .node("account", f, ValidTime::UNKNOWN, json!({ "plan": "basic" }))
        .await;
    // b is a bare identity: no Episode describes it.
    let mut client = w.db.login().await;
    let tx = w.raw(&mut client).await;
    let b: Uuid = tx
        .query_typed(
            "select gnomon.create_node($1, $2, 'account')",
            &[(&w.tenant.0, Type::UUID), (&SCOPE, Type::TEXT)],
        )
        .await
        .unwrap()[0]
        .get(0);
    tx.commit().await.unwrap();
    let b = gnomon::NodeId(b);
    let erased = w
        .edge(b, acme, e, ValidTime::UNKNOWN, json!({ "share": 7 }))
        .await;
    w.write_edge(
        erased,
        f,
        ValidTime::between(at(2024, 3, 1), at(2024, 6, 1)),
        json!({ "share": 8 }),
    )
    .await;
    let version = w.current_edge_version(erased, at(2024, 4, 1)).await;
    w.store_sentence(version, &format!("{MARKER}: b owns 8% of Acme"))
        .await;
    let kept = w
        .edge(a, acme, f, ValidTime::UNKNOWN, json!({ "share": 40 }))
        .await;
    let kept_version = w.current_edge_version(kept, at(2024, 4, 1)).await;
    w.store_sentence(kept_version, "a owns 40% of Acme").await;
    let versions = w.versions_of(&[erased.0]).await;
    assert!(versions.len() >= 3, "{versions:?}");
    let admin = w.db.admin().await;
    let before = every_row(&admin).await;

    let erasure = w.erase_edge(erased).await;

    assert_eq!(erasure.erased_edges, vec![erased]);
    assert_eq!(erasure.erased_nodes, vec![b], "the bare endpoint goes");
    assert!(erasure.erased_episodes.is_empty());
    assert_no_residue(
        &admin,
        &Residue {
            nodes: &[b.0],
            edges: &[erased.0],
            versions: &versions,
            markers: &[MARKER],
            ..Residue::default()
        },
    )
    .await;
    // Only rows naming the Edge, its Versions or b went. The Episodes, Acme,
    // which still has Versions, and the other Edge and its Sentence stay.
    let mut gone = vec![erased.0, b.0];
    gone.extend(&versions);
    assert_only_removed(&admin, &before, &gone).await;
    assert!(
        w.caller()
            .read_episode(w.tenant, e)
            .await
            .unwrap()
            .is_some()
    );
    assert_eq!(
        w.sentence_of(kept_version).await.as_deref(),
        Some("a owns 40% of Acme")
    );
    assert_eq!(
        w.current_values(acme, at(2024, 4, 1)).await,
        Some(json!({ "name": "Acme" }))
    );
}

#[tokio::test]
async fn erasing_a_node_erases_every_edge_that_joins_it_and_every_bare_endpoint_whatever_their_scope()
 {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let g = w.episode(at(2024, 1, 2), None).await;
    let billing = w
        .episode_in("billing", at(2024, 1, 3), "billing's Episode")
        .await;
    let hr = w.episode_in("hr", at(2024, 1, 4), "hr's Episode").await;

    // The Node to erase, with a value only it holds, a second write and
    // another Episode's statement about it.
    let x = w
        .node(
            "account",
            e,
            ValidTime::UNKNOWN,
            json!({ "plan": format!("{MARKER}-plan") }),
        )
        .await;
    w.write(
        x,
        g,
        ValidTime::between(at(2024, 3, 1), at(2024, 6, 1)),
        json!({ "plan": "gold" }),
    )
    .await;
    w.caller()
        .end_node_validity(
            w.tenant,
            x,
            &EndOfValidity {
                episode: g,
                at: Bound::At(at(2030, 1, 1)),
            },
        )
        .await
        .unwrap();
    // Billing's company, which keeps its Versions, joined to x by an Edge of
    // billing, which the support worker cannot see.
    let acme = w
        .node_in("billing", "company", billing, json!({ "name": "Acme" }))
        .await;
    let hidden = w
        .edge_in("billing", x, acme, billing, json!({ "share": 3 }))
        .await;
    let hidden_version = w.versions_of(&[hidden.0]).await[0];
    w.store_sentence_in(
        "billing",
        hidden_version,
        &format!("{MARKER}: x owns 3% of Acme"),
    )
    .await;
    // A bare company of hr, which the worker cannot see, joined to x by an
    // Edge of hr. It holds nothing else, so it goes with that Edge.
    let hr_bare = w.bare_node_in("hr", "company").await;
    let to_hr = w.edge_in("hr", x, hr_bare, hr, json!({ "share": 4 })).await;
    // A bare company of support, joined to x by an Edge of billing.
    let support_bare = w.bare_node_in(SCOPE, "company").await;
    let to_support = w
        .edge_in("billing", x, support_bare, billing, json!({ "share": 5 }))
        .await;
    // An Edge of billing that does not join x, and a support account.
    let other = w
        .node_in("billing", "account", billing, json!({ "plan": "pro" }))
        .await;
    let untouched = w
        .edge_in("billing", other, acme, billing, json!({ "share": 6 }))
        .await;
    // An Edge of support, which the worker sees, joining x to a support
    // company that keeps its Versions.
    let initech = w
        .node(
            "company",
            e,
            ValidTime::UNKNOWN,
            json!({ "name": "Initech" }),
        )
        .await;
    let seen = w
        .edge(x, initech, g, ValidTime::UNKNOWN, json!({ "share": 7 }))
        .await;

    let mut edges = vec![hidden, to_hr, to_support, seen];
    edges.sort();
    let mut ids: Vec<Uuid> = edges.iter().map(|e| e.0).collect();
    ids.push(x.0);
    let versions = w.versions_of(&ids).await;
    // The stage records of the Episode that wrote x, which stay with the
    // Episode (ADR-0011).
    let e_stages = w.write_stage_records(SCOPE, e, "claude-sonnet-5-5").await;
    let admin = w.db.admin().await;
    let before = every_row(&admin).await;

    let erasure = w.erase_node(x).await;

    // Every Edge that joined x is gone, but the result names only the one the
    // worker sees, so it learns no ID of billing or hr.
    assert_eq!(erasure.erased_edges, vec![seen]);
    for edge in &edges {
        assert!(!w.exists("edge", edge.0).await, "{edge} still joins x");
    }
    let mut nodes = vec![x, support_bare];
    nodes.sort();
    assert_eq!(erasure.erased_nodes, nodes);
    assert!(erasure.erased_episodes.is_empty());
    assert_no_residue(
        &admin,
        &Residue {
            nodes: &[x.0, support_bare.0],
            edges: &ids[..4],
            versions: &versions,
            markers: &[MARKER],
            ..Residue::default()
        },
    )
    .await;
    let mut gone = ids.clone();
    gone.extend([support_bare.0, hr_bare.0]);
    gone.extend(&versions);
    assert_only_removed(&admin, &before, &gone).await;
    // The bare company of hr goes too, though the result does not name it.
    assert!(!w.exists("node", hr_bare.0).await);
    assert!(w.exists("node", acme.0).await);
    assert!(w.exists("node", initech.0).await);
    assert!(w.exists("edge", untouched.0).await);
    for episode in [e, g] {
        assert!(
            w.caller()
                .read_episode(w.tenant, episode)
                .await
                .unwrap()
                .is_some()
        );
    }
    assert_eq!(w.stage_records_of(SCOPE, e).await, e_stages);
}

#[tokio::test]
async fn erasing_a_node_removes_its_bound_statements_and_keeps_other_nodes_statements() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let g = w.episode(at(2024, 1, 2), None).await;
    // G states the end of each account.
    let mut accounts = vec![];
    for plan in ["basic", "pro"] {
        let node = w
            .node("account", e, ValidTime::UNKNOWN, json!({ "plan": plan }))
            .await;
        let version = w.read(node, at(2024, 1, 1)).await.unwrap().id;
        w.caller()
            .state_bound(
                w.tenant,
                node,
                &BoundStatement {
                    episode: g,
                    version,
                    side: BoundSide::End,
                    bound: Bound::Period {
                        at: at(2030, 1, 1),
                        precision: Precision::Year,
                    },
                },
            )
            .await
            .unwrap();
        accounts.push(node);
    }
    let [erased, kept] = accounts[..] else {
        unreachable!()
    };
    // G ends a third account, a statement about a Node the Erasure keeps.
    let ended = w
        .node("account", e, ValidTime::UNKNOWN, json!({ "plan": "gold" }))
        .await;
    w.caller()
        .end_node_validity(
            w.tenant,
            ended,
            &EndOfValidity {
                episode: g,
                at: Bound::At(at(2025, 1, 1)),
            },
        )
        .await
        .unwrap();

    w.erase_node(erased).await;

    assert!(!w.exists("node", erased.0).await);
    let statements = w
        .caller()
        .list_node_statements(w.tenant, ended)
        .await
        .unwrap();
    assert_eq!(statements.len(), 1, "{statements:?}");
    // A later write merges the other account's whole Valid time again, and
    // its plan still ends where G stated.
    w.write(kept, e, ValidTime::UNKNOWN, json!({ "aliases": ["a"] }))
        .await;
    assert_eq!(
        w.current_values(kept, at(2029, 1, 1)).await,
        Some(json!({ "plan": "pro", "aliases": ["a"] }))
    );
    assert_eq!(
        w.current_values(kept, at(2031, 1, 1)).await,
        Some(json!({ "aliases": ["a"] }))
    );
}

/// The rows of `gnomon.retracted_version_episode`, read past RLS.
async fn episodes_behind_retractions(w: &World) -> i64 {
    w.db.admin()
        .await
        .query_typed("select count(*) from gnomon.retracted_version_episode", &[])
        .await
        .unwrap()[0]
        .get(0)
}

#[tokio::test]
async fn erasing_a_node_an_edge_or_a_scope_removes_the_episodes_recorded_behind_their_retractions()
{
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let g = w.episode(at(2024, 2, 1), None).await;
    let year = ValidTime::between(at(2024, 1, 1), at(2025, 1, 1));
    let erased = w.node("account", e, year, json!({ "plan": "basic" })).await;
    let kept = w.node("account", e, year, json!({ "plan": "pro" })).await;
    let acme = w
        .node("company", e, ValidTime::UNKNOWN, json!({ "name": "Acme" }))
        .await;
    let owns = w.edge(kept, acme, e, year, json!({ "share": 10 })).await;
    // G retracts a Version of each account and of the Edge. Each Retraction
    // records E, the one Episode behind its Version.
    for node in [erased, kept] {
        let version = w.read(node, at(2024, 3, 1)).await.unwrap().id;
        w.caller()
            .retract_node_version(
                w.tenant,
                node,
                &Retraction {
                    episode: g,
                    version,
                },
            )
            .await
            .unwrap();
    }
    let version = w.current_edge_version(owns, at(2024, 3, 1)).await;
    w.caller()
        .retract_edge_version(
            w.tenant,
            owns,
            &Retraction {
                episode: g,
                version,
            },
        )
        .await
        .unwrap();
    assert_eq!(episodes_behind_retractions(&w).await, 3);

    // Each Erasure deletes the Retraction's statement, and the rows behind it
    // go with it.
    w.erase_node(erased).await;
    assert_eq!(episodes_behind_retractions(&w).await, 2);
    w.erase_edge(owns).await;
    assert_eq!(episodes_behind_retractions(&w).await, 1);
    let erasure = w.erase_scope(SCOPE).await;
    assert_eq!(episodes_behind_retractions(&w).await, 0);
    let mut episodes = vec![e, g];
    episodes.sort_by_key(|x| x.0);
    assert_eq!(erasure.erased_episodes, episodes);
    assert_no_residue(
        &w.db.admin().await,
        &Residue {
            episodes: &[e.0, g.0],
            nodes: &[erased.0, kept.0, acme.0],
            edges: &[owns.0],
            ..Residue::default()
        },
    )
    .await;
}

#[tokio::test]
async fn erasing_a_scope_removes_every_row_in_it_and_every_edge_that_joins_its_nodes_and_nothing_else()
 {
    let w = World::new().await;
    // A user of billing and support erases billing.
    w.db.grant_erasure("authenticated").await;
    let b1 = w
        .episode_in(
            "billing",
            at(2024, 1, 1),
            &format!("{MARKER} billing's source"),
        )
        .await;
    let b2 = w
        .episode_in("billing", at(2024, 1, 2), "billing's second")
        .await;
    let s1 = w.episode(at(2024, 1, 3), None).await;
    let h1 = w.episode_in("hr", at(2024, 1, 4), "hr's Episode").await;

    let acme = w
        .node_in(
            "billing",
            "company",
            b1,
            json!({ "name": format!("{MARKER} Acme") }),
        )
        .await;
    let acct = w
        .node_in("billing", "account", b1, json!({ "plan": "basic" }))
        .await;
    w.worker_in("billing")
        .end_node_validity(
            w.tenant,
            acct,
            &EndOfValidity {
                episode: b2,
                at: Bound::At(at(2030, 1, 1)),
            },
        )
        .await
        .unwrap();
    let inside = w
        .edge_in("billing", acct, acme, b1, json!({ "share": 10 }))
        .await;
    let inside_version = w.versions_of(&[inside.0]).await[0];
    w.store_sentence_in("billing", inside_version, &format!("{MARKER}: 10% of Acme"))
        .await;
    w.worker_in("billing")
        .retract_episode(w.tenant, b2)
        .await
        .unwrap();

    // Edges into billing from support and hr, and out of billing to a bare
    // company of support and a bare company of hr, which the user cannot
    // see. Both bare companies go with their Edges.
    let sa = w
        .node("account", s1, ValidTime::UNKNOWN, json!({ "plan": "pro" }))
        .await;
    let from_support = w.edge_in(SCOPE, sa, acme, s1, json!({ "share": 20 })).await;
    let ha = w
        .node_in("hr", "account", h1, json!({ "plan": "staff" }))
        .await;
    let from_hr = w.edge_in("hr", ha, acme, h1, json!({ "share": 30 })).await;
    let support_bare = w.bare_node_in(SCOPE, "company").await;
    let to_support = w
        .edge_in("billing", acct, support_bare, b1, json!({ "share": 40 }))
        .await;
    let hr_bare = w.bare_node_in("hr", "company").await;
    let to_hr = w
        .edge_in("billing", acct, hr_bare, b1, json!({ "share": 50 }))
        .await;
    // Support's own graph, which the Erasure leaves alone.
    let sc = w
        .node(
            "company",
            s1,
            ValidTime::UNKNOWN,
            json!({ "name": "Initech" }),
        )
        .await;
    let kept = w
        .edge(sa, sc, s1, ValidTime::UNKNOWN, json!({ "share": 60 }))
        .await;

    let mut episodes = vec![b1, b2];
    episodes.sort_by_key(|e| e.0);
    let mut nodes = vec![acme, acct, support_bare];
    nodes.sort();
    let mut edges = [inside, from_support, from_hr, to_support, to_hr];
    edges.sort();
    let edge_ids: Vec<Uuid> = edges.iter().map(|e| e.0).collect();
    let versions = w
        .versions_of(&[edge_ids.clone(), vec![acme.0, acct.0]].concat())
        .await;
    // Stage records of a billing Episode, which go with the Scope, and of a
    // support Episode, which stay (ADR-0011).
    w.write_stage_records("billing", b1, &format!("{MARKER}-model"))
        .await;
    let s1_stages = w.write_stage_records(SCOPE, s1, "claude-sonnet-5-5").await;
    let admin = w.db.admin().await;
    let before = every_row(&admin).await;

    let erasure = w
        .seeing(&["billing", SCOPE])
        .erase_scope(w.tenant, &Scope::new("billing"))
        .await
        .unwrap();

    assert_eq!(erasure.erased_episodes, episodes);
    assert_eq!(erasure.erased_nodes, nodes);
    // The result names the erased Edges of billing and support, which the
    // user sees, and not hr's.
    let mut seen: Vec<_> = edges.iter().copied().filter(|e| *e != from_hr).collect();
    seen.sort();
    assert_eq!(erasure.erased_edges, seen);
    assert!(!w.exists("edge", from_hr.0).await);
    // No table holds a row of billing.
    let tables = tables_with_a_scope(&admin).await;
    for expected in [
        "episode",
        "node",
        "edge",
        "version",
        "episode_retraction",
        "sentence",
        "stage_record",
        "stage_usage",
    ] {
        assert!(tables.iter().any(|t| t == expected), "{tables:?}");
    }
    for table in &tables {
        let n: i64 = admin
            .query_typed(
                &format!("select count(*) from gnomon.{table} where scope = 'billing'"),
                &[],
            )
            .await
            .unwrap()[0]
            .get(0);
        assert_eq!(n, 0, "gnomon.{table} still holds rows of the erased Scope");
    }
    let episode_ids: Vec<Uuid> = episodes.iter().map(|e| e.0).collect();
    let node_ids: Vec<Uuid> = nodes.iter().map(|n| n.0).collect();
    assert_no_residue(
        &admin,
        &Residue {
            episodes: &episode_ids,
            nodes: &node_ids,
            edges: &edge_ids,
            versions: &versions,
            markers: &[MARKER],
            ..Residue::default()
        },
    )
    .await;
    // Nothing else outside billing changed: the rows that went are those
    // that name what the Erasure erased.
    let gone = [episode_ids, node_ids, edge_ids, versions, vec![hr_bare.0]].concat();
    assert_only_removed(&admin, &before, &gone).await;
    assert!(
        !w.exists("node", hr_bare.0).await,
        "hr's bare company stays, though nothing but billing's Edge joined it"
    );
    assert!(w.exists("node", ha.0).await);
    assert!(w.exists("edge", kept.0).await);
    assert_eq!(
        w.current_values(sa, at(2024, 4, 1)).await,
        Some(json!({ "plan": "pro" }))
    );
    assert!(w.stage_records_of("billing", b1).await.is_empty());
    assert_eq!(w.stage_records_of(SCOPE, s1).await, s1_stages);
}

#[tokio::test]
async fn writes_to_what_an_erasure_erases_wait_for_it_and_writes_elsewhere_do_not() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let billing = w
        .episode_in("billing", at(2024, 1, 2), "billing's Episode")
        .await;
    let x = w
        .node("account", e, ValidTime::UNKNOWN, json!({ "plan": "basic" }))
        .await;
    let acme = w
        .node_in("billing", "company", billing, json!({ "name": "Acme" }))
        .await;
    // An Edge of billing joins x, so the Erasure locks Acme too, as an
    // endpoint of an Edge it erases.
    w.edge_in("billing", x, acme, billing, json!({ "share": 1 }))
        .await;
    let free = w
        .node("account", e, ValidTime::UNKNOWN, json!({ "plan": "pro" }))
        .await;

    let mut client = w.db.login().await;
    let tx = w.raw(&mut client).await;
    tx.query_typed(
        "select from gnomon.erase_node($1, $2)",
        &[(&w.tenant.0, Type::UUID), (&x.0, Type::UUID)],
    )
    .await
    .unwrap();

    let tenant = w.tenant;
    // A billing write to Acme, and a new Edge that would join x.
    let write_acme = tokio::spawn({
        let other = w.db.store().await;
        async move {
            other
                .as_worker(tenant, Scope::new("billing"), None)
                .write_node(
                    tenant,
                    acme,
                    &Patch::new(
                        billing,
                        ValidTime::UNKNOWN,
                        values(json!({ "name": "Acme Ltd" })),
                    ),
                )
                .await
        }
    });
    let join_x = tokio::spawn({
        let other = w.db.store().await;
        async move {
            other
                .as_user(values(json!({
                    "role": "authenticated",
                    "app_metadata": { "tenant_id": tenant.0.to_string(), "scopes": [SCOPE, "billing"] }
                })))
                .create_edge(
                    &NewEdge {
                        tenant: Some(tenant),
                        scope: Scope::new("billing"),
                        kind: "owns".into(),
                        source: x,
                        target: acme,
                    },
                    &Patch::new(billing, ValidTime::UNKNOWN, values(json!({ "share": 2 }))),
                )
                .await
        }
    });
    // A write to a Node the Erasure does not erase goes on.
    tokio::time::timeout(
        Duration::from_secs(10),
        w.caller().write_node(
            w.tenant,
            free,
            &Patch::new(e, ValidTime::UNKNOWN, values(json!({ "plan": "free" }))),
        ),
    )
    .await
    .expect("a write elsewhere does not wait")
    .unwrap();
    let admin = w.db.admin().await;
    let mut waiting = 0;
    for _ in 0..200 {
        waiting = admin
            .query_typed(
                "select count(*) from pg_locks where locktype = 'advisory' and not granted
                 and database = (select oid from pg_database where datname = current_database())",
                &[],
            )
            .await
            .unwrap()[0]
            .get::<_, i64>(0);
        if waiting >= 2 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    assert_eq!(
        waiting, 2,
        "the write to Acme and the new Edge wait on the Erasure"
    );
    assert!(!write_acme.is_finished() && !join_x.is_finished());

    tx.commit().await.unwrap();
    // Acme survives the Erasure, so its write goes on; x is gone, so no Edge
    // can join it.
    tokio::time::timeout(Duration::from_secs(30), write_acme)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let joined = tokio::time::timeout(Duration::from_secs(30), join_x)
        .await
        .unwrap()
        .unwrap();
    assert!(
        matches!(joined, Err(gnomon::Error::InvalidWrite(_))),
        "an Edge joined an erased Node: {joined:?}"
    );
    assert!(!w.exists("node", x.0).await);
}

#[tokio::test]
async fn erasing_a_scope_erases_its_edge_between_nodes_of_other_scopes() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let billing = w
        .episode_in("billing", at(2024, 1, 2), "billing's Episode")
        .await;
    let a = w
        .node("account", e, ValidTime::UNKNOWN, json!({ "plan": "basic" }))
        .await;
    let acme = w
        .node("company", e, ValidTime::UNKNOWN, json!({ "name": "Acme" }))
        .await;
    // An Edge of billing whose endpoints are both of another Scope.
    let edge = w
        .edge_in("billing", a, acme, billing, json!({ "share": 1 }))
        .await;

    let erased = w.erase_scope("billing").await;

    assert_eq!(erased.erased_edges, vec![edge]);
    assert!(!w.exists("edge", edge.0).await);
    assert!(w.exists("node", a.0).await && w.exists("node", acme.0).await);
}

#[tokio::test]
async fn an_erasure_of_a_scope_locks_no_other_scopes_episode() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let billing = w
        .episode_in("billing", at(2024, 1, 2), "billing's Episode")
        .await;
    let acme = w
        .node_in("billing", "company", billing, json!({ "name": "Acme" }))
        .await;

    // The operator holds Acme's lock, as a write would, so the Erasure waits
    // there before it locks billing's Episodes. A Node recorded meanwhile,
    // whose lock the operator holds too, makes it wait again after it has
    // locked them.
    let holds_acme = w.hold_lock(acme.0).await;
    let tenant = w.tenant;
    let erasure = tokio::spawn({
        let other = w.db.store().await;
        async move {
            other
                .as_worker(tenant, Scope::new("billing"), None)
                .erase_scope(tenant, &Scope::new("billing"))
                .await
        }
    });
    w.until_one_waits_for(acme.0).await;
    let later = w
        .node_in("billing", "company", billing, json!({ "name": "Later" }))
        .await;
    let holds_later = w.hold_lock(later.0).await;
    holds_acme.batch_execute("commit").await.unwrap();
    w.until_one_waits_for(later.0).await;

    // A new Node another Scope's Episode describes goes on.
    tokio::time::timeout(
        Duration::from_secs(10),
        w.caller().create_node(
            &gnomon::NewNode {
                tenant: Some(w.tenant),
                scope: Scope::new(SCOPE),
                kind: "account".into(),
            },
            &Patch::new(e, ValidTime::UNKNOWN, values(json!({ "plan": "basic" }))),
        ),
    )
    .await
    .expect("a write citing another Scope's Episode does not wait")
    .unwrap();
    holds_later.batch_execute("commit").await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), erasure)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
}

#[tokio::test]
async fn an_erasure_locks_each_endpoint_of_the_edges_it_erases_and_no_endpoint_of_another_edge() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let company =
        |name: &'static str| w.node("company", e, ValidTime::UNKNOWN, json!({ "name": name }));
    let account =
        |plan: &'static str| w.node("account", e, ValidTime::UNKNOWN, json!({ "plan": plan }));
    // The Erasure erases Acme, so the Edge from Owner to Acme goes, and
    // Owner is locked as its source.
    let acme = company("Acme").await;
    let owner = account("basic").await;
    let edge = w
        .edge(owner, acme, e, ValidTime::UNKNOWN, json!({ "share": 1 }))
        .await;
    // An Edge the Erasure does not erase: neither end is locked.
    let other = company("Other").await;
    let free = account("pro").await;
    w.edge(free, other, e, ValidTime::UNKNOWN, json!({ "share": 2 }))
        .await;

    // The operator holds the locks of the other Edge's ends throughout, and
    // those of Acme, the Edge and Owner, as writes would.
    let mut others = Vec::new();
    for node in [free, other] {
        others.push(w.hold_lock(node.0).await);
    }
    let mut held = Vec::new();
    for id in [acme.0, edge.0, owner.0] {
        held.push((id, w.hold_lock(id).await));
    }
    held.sort_by_key(|(id, _)| *id);
    let tenant = w.tenant;
    let erasure = tokio::spawn({
        let store = w.db.store().await;
        async move {
            store
                .as_worker(tenant, Scope::new(SCOPE), None)
                .erase_node(tenant, acme)
                .await
        }
    });
    // The Erasure waits for each lock in order of ID, and for no other.
    for (id, holder) in held {
        w.until_one_waits_for(id).await;
        holder.batch_execute("commit").await.unwrap();
    }
    let erasure = tokio::time::timeout(Duration::from_secs(30), erasure)
        .await
        .expect("the Erasure waits for no endpoint of another Edge")
        .unwrap()
        .unwrap();
    for holder in others {
        holder.batch_execute("commit").await.unwrap();
    }
    assert_eq!(erasure.erased_edges, vec![edge]);
    assert!(!w.exists("node", acme.0).await);
}

#[tokio::test]
async fn a_write_citing_a_scopes_episode_once_its_erasure_has_locked_the_episodes_waits_and_fails()
{
    let w = World::new().await;
    let b1 = w
        .episode_in("billing", at(2024, 1, 1), "billing's Episode")
        .await;
    let acme = w
        .node_in("billing", "company", b1, json!({ "name": "Acme" }))
        .await;

    // The operator holds Acme's lock, as a write would, so the Erasure waits
    // there before it locks billing's Episodes.
    let holds_acme = w.hold_lock(acme.0).await;
    let tenant = w.tenant;
    let erasure = tokio::spawn({
        let other = w.db.store().await;
        async move {
            other
                .as_worker(tenant, Scope::new("billing"), None)
                .erase_scope(tenant, &Scope::new("billing"))
                .await
        }
    });
    w.until_one_waits_for(acme.0).await;
    // A Node recorded meanwhile, whose lock the operator holds too, so the
    // Erasure's next pass waits there, after it has locked the Episodes.
    let later = w
        .node_in("billing", "company", b1, json!({ "name": "Later" }))
        .await;
    let holds_later = w.hold_lock(later.0).await;
    holds_acme.batch_execute("commit").await.unwrap();
    w.until_one_waits_for(later.0).await;

    // A new Node billing's Episode describes waits for the Erasure, and
    // fails once the Episode is gone.
    let write = tokio::spawn({
        let other = w.db.store().await;
        async move {
            other
                .as_worker(tenant, Scope::new("billing"), None)
                .create_node(
                    &gnomon::NewNode {
                        tenant: Some(tenant),
                        scope: Scope::new("billing"),
                        kind: "company".into(),
                    },
                    &Patch::new(b1, ValidTime::UNKNOWN, values(json!({ "name": "Last" }))),
                )
                .await
        }
    });
    tokio::time::sleep(Duration::from_millis(500)).await;
    holds_later.batch_execute("commit").await.unwrap();
    tokio::time::timeout(Duration::from_secs(30), erasure)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let written = tokio::time::timeout(Duration::from_secs(30), write)
        .await
        .unwrap()
        .unwrap();
    // The write checked the Episode before it waited, so its insert fails
    // on the Episode's foreign key.
    assert!(
        matches!(
            &written,
            Err(gnomon::Error::Database(e))
                if e.code() == Some(tokio_postgres::error::SqlState::FOREIGN_KEY_VIOLATION.code())
        ),
        "{written:?}"
    );
}

#[tokio::test]
async fn an_episode_recorded_in_a_scope_while_its_erasure_waits_is_erased_on_the_retry() {
    let w = World::new().await;
    let b1 = w
        .episode_in("billing", at(2024, 1, 1), "billing's Episode")
        .await;
    let acme = w
        .node_in("billing", "company", b1, json!({ "name": "Acme" }))
        .await;

    // A write to Acme holds Acme's lock, so the Erasure waits there after it
    // has locked billing's Episodes.
    let holds_acme = w.hold_lock(acme.0).await;
    let tenant = w.tenant;
    let erasure = tokio::spawn({
        let other = w.db.store().await;
        async move {
            other
                .as_worker(tenant, Scope::new("billing"), None)
                .erase_scope(tenant, &Scope::new("billing"))
                .await
        }
    });
    w.until_one_waits_for(acme.0).await;
    // Meanwhile billing records another Episode, whose lock would come after
    // the Nodes' locks.
    let b2 = w
        .episode_in("billing", at(2024, 1, 2), "recorded meanwhile")
        .await;
    holds_acme.batch_execute("commit").await.unwrap();

    let erasure = tokio::time::timeout(Duration::from_secs(30), erasure)
        .await
        .unwrap()
        .unwrap()
        .unwrap();
    let mut episodes = vec![b1, b2];
    episodes.sort_by_key(|e| e.0);
    assert_eq!(erasure.erased_episodes, episodes, "the retry erased both");
    assert_eq!(erasure.erased_nodes, vec![acme]);
    let admin = w.db.admin().await;
    for table in tables_with_a_scope(&admin).await {
        let n: i64 = admin
            .query_typed(
                &format!("select count(*) from gnomon.{table} where scope = 'billing'"),
                &[],
            )
            .await
            .unwrap()[0]
            .get(0);
        assert_eq!(n, 0, "gnomon.{table} still holds rows of billing");
    }
}

#[tokio::test]
async fn without_the_grant_no_erasure_runs_and_what_is_erased_cannot_be_erased_again() {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let acme = w
        .node("company", e, ValidTime::UNKNOWN, json!({ "name": "Acme" }))
        .await;
    let a = w
        .node("account", e, ValidTime::UNKNOWN, json!({ "plan": "basic" }))
        .await;
    let edge = w
        .edge(a, acme, e, ValidTime::UNKNOWN, json!({ "share": 1 }))
        .await;
    // Another Edge, which stays, so the refusals below cannot name it.
    let b = w
        .node("account", e, ValidTime::UNKNOWN, json!({ "plan": "pro" }))
        .await;
    let kept = w
        .edge(b, acme, e, ValidTime::UNKNOWN, json!({ "share": 2 }))
        .await;
    // A user, whom the deployment granted no Erasure.
    let user = w.seeing(&[SCOPE]);
    for err in [
        user.erase_node(w.tenant, a).await.unwrap_err(),
        user.erase_edge(w.tenant, edge).await.unwrap_err(),
        user.erase_scope(w.tenant, &Scope::new(SCOPE))
            .await
            .unwrap_err(),
    ] {
        assert_eq!(
            err.sqlstate(),
            Some(tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE.code()),
            "{err:?}"
        );
    }
    assert!(w.exists("edge", edge.0).await);

    w.erase_edge(edge).await;
    w.erase_node(a).await;
    for err in [
        w.caller().erase_edge(w.tenant, edge).await.unwrap_err(),
        w.caller().erase_node(w.tenant, a).await.unwrap_err(),
    ] {
        assert!(matches!(err, gnomon::Error::InvalidWrite(_)), "{err:?}");
    }
    assert!(w.exists("edge", kept.0).await);
    // A Scope with nothing left in it erases nothing, and that is no error.
    w.erase_scope(SCOPE).await;
    let empty = w.erase_scope(SCOPE).await;
    assert!(empty.erased_episodes.is_empty() && empty.erased_nodes.is_empty());
}

#[tokio::test]
async fn erasing_an_edge_erases_a_bare_endpoint_in_a_scope_the_caller_cannot_see_and_names_only_the_one_it_sees()
 {
    let w = World::new().await;
    let e = w.episode(at(2024, 1, 1), None).await;
    // Two bare endpoints: an account of support, and a company of hr, which
    // the support worker cannot see.
    let account = w.bare_node_in(SCOPE, "account").await;
    let hr_bare = w.bare_node_in("hr", "company").await;
    let edge = w
        .edge_in(SCOPE, account, hr_bare, e, json!({ "share": 9 }))
        .await;

    let erasure = w.erase_edge(edge).await;

    assert_eq!(erasure.erased_edges, vec![edge]);
    // Both endpoints held nothing but the Edge, so both go, whatever their
    // Scope (ADR-0007). The result names only the one the worker sees.
    assert_eq!(
        erasure.erased_nodes,
        vec![account],
        "the result names only the Node the caller sees"
    );
    assert!(!w.exists("edge", edge.0).await);
    assert!(!w.exists("node", account.0).await);
    assert!(
        !w.exists("node", hr_bare.0).await,
        "a bare Node of a Scope the caller cannot see is erased too"
    );
}

/// What an Erasure is asked to erase.
enum Request {
    Episode(Uuid),
    Node(Uuid),
    Edge(Uuid),
    Scope(&'static str),
}

/// Runs `request` as a user who reads and writes `scopes`, in a transaction
/// that rolls back, and returns every row left after it, read past RLS in
/// the same transaction, with the Nodes the result names.
async fn rows_after(w: &World, scopes: &[&str], request: &Request) -> (Vec<String>, Vec<Uuid>) {
    let mut admin = w.db.admin().await;
    let tables = every_row_tables(&admin).await;
    let tx = admin.transaction().await.unwrap();
    tx.batch_execute("set local role authenticated")
        .await
        .unwrap();
    let claims = json!({
        "role": "authenticated",
        "app_metadata": { "tenant_id": w.tenant.0.to_string(), "scopes": scopes }
    })
    .to_string();
    tx.query_typed(
        "select set_config('request.jwt.claims', $1, true)",
        &[(&claims, Type::TEXT)],
    )
    .await
    .unwrap();
    let t = &w.tenant.0;
    let (function, id, scope) = match request {
        Request::Episode(id) => ("erase_episode", Some(id), None),
        Request::Node(id) => ("erase_node", Some(id), None),
        Request::Edge(id) => ("erase_edge", Some(id), None),
        Request::Scope(scope) => ("erase_scope", None, Some(scope)),
    };
    let sql = format!("select erased_nodes from gnomon.{function}($1, $2)");
    let rows = match (id, scope) {
        (Some(id), _) => {
            tx.query_typed(&sql, &[(t, Type::UUID), (id, Type::UUID)])
                .await
        }
        (_, scope) => {
            tx.query_typed(&sql, &[(t, Type::UUID), (scope.unwrap(), Type::TEXT)])
                .await
        }
    }
    .unwrap();
    let named: Vec<Uuid> = rows[0].get(0);
    tx.batch_execute("reset role").await.unwrap();
    let left = rows_of(&tx, &tables).await;
    tx.rollback().await.unwrap();
    (left, named)
}

#[tokio::test]
async fn callers_with_different_readable_scopes_remove_the_same_rows_with_the_same_request() {
    let w = World::new().await;
    w.db.grant_erasure("authenticated").await;
    let e = w.episode(at(2024, 1, 1), None).await;
    let billing = w
        .episode_in("billing", at(2024, 1, 2), "billing's Episode")
        .await;
    let hr = w.episode_in("hr", at(2024, 1, 3), "hr's Episode").await;
    // x, an account of support that e wrote, joined to a company of billing
    // by an Edge of billing, and to a bare company of hr by an Edge of hr.
    let x = w
        .node("account", e, ValidTime::UNKNOWN, json!({ "plan": "basic" }))
        .await;
    let acme = w
        .node_in("billing", "company", billing, json!({ "name": "Acme" }))
        .await;
    w.edge_in("billing", x, acme, billing, json!({ "share": 3 }))
        .await;
    let hr_bare = w.bare_node_in("hr", "company").await;
    w.edge_in("hr", x, hr_bare, hr, json!({ "share": 4 })).await;
    // An Edge of support that only e states, to a bare company of billing:
    // erasing e, the Edge or x leaves that company with nothing.
    let billing_bare = w.bare_node_in("billing", "company").await;
    let edge = w
        .edge_in(SCOPE, x, billing_bare, e, json!({ "share": 5 }))
        .await;

    for (request, what) in [
        (Request::Episode(e.0), "Erase Episode"),
        (Request::Node(x.0), "Erase Node"),
        (Request::Edge(edge.0), "Erase Edge"),
        (Request::Scope(SCOPE), "Erase Scope"),
    ] {
        let (narrow, narrow_named) = rows_after(&w, &[SCOPE], &request).await;
        let (wide, wide_named) = rows_after(&w, ALL_SCOPES, &request).await;
        assert!(
            narrow == wide,
            "{what} removed other rows for a caller of support alone than for a caller of \
             every Scope"
        );
        // The bare company of billing goes in each, and only the caller who
        // reads billing is told.
        let gone = |rows: &[String], id: Uuid| !rows.iter().any(|r| r.contains(&id.to_string()));
        assert!(
            gone(&narrow, billing_bare.0),
            "{what} left billing's bare company"
        );
        assert!(
            !narrow_named.contains(&billing_bare.0),
            "{what} named a Node of billing to a caller of support: {narrow_named:?}"
        );
        assert!(
            wide_named.contains(&billing_bare.0),
            "{what} did not name billing's bare company to a caller who reads billing: \
             {wide_named:?}"
        );
    }
}

/// The Episodes the list names, in its order, with their Scopes.
async fn episodes_behind(
    caller: gnomon::Caller<'_>,
    w: &World,
    node: NodeId,
) -> Vec<(EpisodeId, String)> {
    caller
        .list_node_episodes(w.tenant, node)
        .await
        .unwrap()
        .into_iter()
        .map(|e| (e.episode, e.scope.as_str().to_owned()))
        .collect()
}

#[tokio::test]
async fn the_episodes_behind_a_node_are_each_one_its_node_edges_and_summaries_cite_and_none_the_caller_cannot_read()
 {
    let w = World::new().await;
    let support = |day: i8, what: &'static str| w.episode_saying(at(2024, 1, day), None, what);
    // Each Episode reaches x one way.
    let value = support(1, "x's plan").await;
    let replacing = support(2, "x's new plan").await;
    let ending = support(3, "x's plan ends").await;
    let bounding = support(4, "when x's plan began").await;
    let joining = support(5, "x owns part of Initech").await;
    let summarizing = support(6, "a summary of x").await;
    let edge_ending = support(10, "x's share of Initech ends").await;
    let edge_bounding = support(11, "when x's share of Initech began").await;
    let first_summarizing = support(12, "the first summary of x").await;
    // These reach x only through what the list leaves out.
    let grouping = support(7, "a community holding x").await;
    let initech_own = support(8, "Initech's name").await;
    let unrelated = support(9, "nothing about x").await;
    // An Episode whose plan for x loses to `replacing`, so no Version cites
    // it, and only its Contribution reaches x.
    let losing = w
        .episode_saying(at(2023, 12, 1), None, "x's older plan")
        .await;

    let x = w
        .node(
            "account",
            value,
            ValidTime::UNKNOWN,
            json!({ "plan": "basic" }),
        )
        .await;
    // `replacing` closes the Version `value` alone supplied.
    w.write(x, replacing, ValidTime::UNKNOWN, json!({ "plan": "gold" }))
        .await;
    w.write(x, losing, ValidTime::UNKNOWN, json!({ "plan": "silver" }))
        .await;
    w.caller()
        .end_node_validity(
            w.tenant,
            x,
            &EndOfValidity {
                episode: ending,
                at: Bound::At(at(2030, 1, 1)),
            },
        )
        .await
        .unwrap();
    let current = w.read(x, at(2024, 6, 1)).await.unwrap();
    w.caller()
        .state_bound(
            w.tenant,
            x,
            &BoundStatement {
                episode: bounding,
                version: current.id,
                side: BoundSide::Start,
                bound: Bound::At(at(2020, 1, 1)),
            },
        )
        .await
        .unwrap();
    let initech = w
        .node(
            "company",
            initech_own,
            ValidTime::UNKNOWN,
            json!({ "name": "Initech" }),
        )
        .await;
    let to_initech = w
        .edge(
            x,
            initech,
            joining,
            ValidTime::UNKNOWN,
            json!({ "share": 7 }),
        )
        .await;
    // A bound and an End of validity of the Edge, each from an Episode that
    // states nothing else.
    let edge_version = w.current_edge_version(to_initech, at(2024, 6, 1)).await;
    w.caller()
        .state_edge_bound(
            w.tenant,
            to_initech,
            &BoundStatement {
                episode: edge_bounding,
                version: edge_version,
                side: BoundSide::Start,
                bound: Bound::At(at(2020, 1, 1)),
            },
        )
        .await
        .unwrap();
    w.caller()
        .end_edge_validity(
            w.tenant,
            to_initech,
            &EndOfValidity {
                episode: edge_ending,
                at: Bound::At(at(2031, 1, 1)),
            },
        )
        .await
        .unwrap();
    // A Summary of x, then the one that replaces it, which closes the first.
    let cite = |e: EpisodeId| vec![gnomon::DerivedCitation::of(e)];
    for (content, episode) in [
        ("x is an account", first_summarizing),
        ("x is a gold account", summarizing),
    ] {
        w.seeing(ALL_SCOPES)
            .write_summary(
                w.tenant,
                &gnomon::NewSummary {
                    scope: Scope::new(SCOPE),
                    node: x,
                    content: content.into(),
                    as_of_valid: at(2024, 6, 1),
                    citations: cite(episode),
                },
            )
            .await
            .unwrap();
    }
    w.seeing(ALL_SCOPES)
        .write_community(
            w.tenant,
            &gnomon::NewCommunity {
                scope: Scope::new(SCOPE),
                replaces: vec![],
                inherits: None,
                members: vec![x, initech],
                content: "x and Initech".into(),
                as_of_valid: at(2024, 6, 1),
                citations: cite(grouping),
            },
        )
        .await
        .unwrap();
    // Another account with an Edge, an End of validity, a bound and a
    // Summary of its own, all from `unrelated`.
    let y = w
        .node(
            "account",
            unrelated,
            ValidTime::UNKNOWN,
            json!({ "plan": "pro" }),
        )
        .await;
    let globex = w
        .node(
            "company",
            unrelated,
            ValidTime::UNKNOWN,
            json!({ "name": "Globex" }),
        )
        .await;
    w.edge(
        y,
        globex,
        unrelated,
        ValidTime::UNKNOWN,
        json!({ "share": 1 }),
    )
    .await;
    let y_version = w.read(y, at(2024, 6, 1)).await.unwrap().id;
    w.caller()
        .state_bound(
            w.tenant,
            y,
            &BoundStatement {
                episode: unrelated,
                version: y_version,
                side: BoundSide::Start,
                bound: Bound::At(at(2020, 1, 1)),
            },
        )
        .await
        .unwrap();
    w.caller()
        .end_node_validity(
            w.tenant,
            y,
            &EndOfValidity {
                episode: unrelated,
                at: Bound::At(at(2030, 1, 1)),
            },
        )
        .await
        .unwrap();
    w.seeing(ALL_SCOPES)
        .write_summary(
            w.tenant,
            &gnomon::NewSummary {
                scope: Scope::new(SCOPE),
                node: y,
                content: "y is an account".into(),
                as_of_valid: at(2024, 6, 1),
                citations: cite(unrelated),
            },
        )
        .await
        .unwrap();
    // billing, which the support worker cannot read: an Edge from x and a
    // Summary of x, and the Episodes behind billing's own company.
    let billing_joining = w
        .episode_in("billing", at(2024, 2, 1), "x owns part of Acme")
        .await;
    let billing_summarizing = w
        .episode_in("billing", at(2024, 2, 2), "billing's summary of x")
        .await;
    let acme_own = w.episode_in("billing", at(2024, 2, 3), "Acme's name").await;
    let acme = w
        .node_in("billing", "company", acme_own, json!({ "name": "Acme" }))
        .await;
    w.edge_in("billing", x, acme, billing_joining, json!({ "share": 3 }))
        .await;
    w.seeing(ALL_SCOPES)
        .write_summary(
            w.tenant,
            &gnomon::NewSummary {
                scope: Scope::new("billing"),
                node: x,
                content: "billing's x".into(),
                as_of_valid: at(2024, 6, 1),
                citations: cite(billing_summarizing),
            },
        )
        .await
        .unwrap();

    let in_support: Vec<(EpisodeId, String)> = [
        value,
        replacing,
        losing,
        ending,
        bounding,
        joining,
        edge_ending,
        edge_bounding,
        first_summarizing,
        summarizing,
    ]
    .into_iter()
    .map(|e| (e, SCOPE.to_owned()))
    .collect();
    let in_billing: Vec<(EpisodeId, String)> = [billing_joining, billing_summarizing]
        .into_iter()
        .map(|e| (e, "billing".to_owned()))
        .collect();
    let sorted = |mut v: Vec<(EpisodeId, String)>| {
        v.sort_by_key(|(e, _)| e.0);
        v
    };
    // The support worker reads support alone, and is told nothing of billing.
    assert_eq!(
        episodes_behind(w.caller(), &w, x).await,
        sorted(in_support.clone())
    );
    // billing's worker cannot read x, and lists what billing holds of it.
    assert_eq!(
        episodes_behind(w.worker_in("billing"), &w, x).await,
        sorted(in_billing.clone())
    );
    // A user of both reads each Episode once.
    assert_eq!(
        episodes_behind(w.seeing(&[SCOPE, "billing"]), &w, x).await,
        sorted([in_support, in_billing].concat())
    );
    // Initech, which an Edge from x ends at.
    assert_eq!(
        episodes_behind(w.caller(), &w, initech).await,
        sorted(
            [initech_own, joining, edge_ending, edge_bounding]
                .into_iter()
                .map(|e| (e, SCOPE.to_owned()))
                .collect()
        )
    );
}
