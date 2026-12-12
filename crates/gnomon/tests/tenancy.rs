//! Seam 1, tenancy modes: single-tenant and multi-tenant deployments through
//! the Rust core's Store API (ADR-0005).
//!
//! The migrations install single-tenant mode with a default Tenant. A
//! deployment switches to multi-tenant mode with
//! `gnomon.switch_to_multi_tenant()`, run by an operator role, and cannot
//! switch back. The adversarial cases live in sql_boundary.rs.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::Arc;

use gnomon::api;
use gnomon::model::{ModelClient, ModelFuture, ModelRequest, Models};
use gnomon::pipeline::{Ontology, Pipeline};
use gnomon::{
    AsOf, EpisodeId, Error, KindOf, NewEpisode, NewKind, NewNode, NodeId, Patch, Scope, Store,
    TenantId, ValidTime, VersionId,
};
use jiff::Timestamp;
use serde_json::{Map, Value, json};
use support::TestDb;

async fn store(db: &TestDb) -> Store {
    Store::connect(&db.login_url(), &support::connect_options())
        .await
        .unwrap()
}

/// An end user's claims that bind no Tenant, as a single-tenant deployment
/// issues them.
fn user_without_tenant(scopes: &[&str]) -> Map<String, Value> {
    match json!({
        "sub": uuid::Uuid::new_v4().to_string(),
        "role": "authenticated",
        "app_metadata": { "scopes": scopes },
    }) {
        Value::Object(m) => m,
        _ => unreachable!(),
    }
}

fn episode(tenant: Option<TenantId>, scope: &str, content: &str) -> NewEpisode {
    NewEpisode {
        tenant,
        scope: Scope::new(scope),
        content: content.to_owned(),
        reference_time: "2024-03-14T09:30:00Z".parse().unwrap(),
        authority: None,
    }
}

#[tokio::test]
async fn in_single_tenant_mode_an_end_user_who_names_no_tenant_uses_the_default_tenant() {
    let db = TestDb::migrated().await;
    let store = store(&db).await;
    let default = db.default_tenant().await;
    let alice = store.as_user(user_without_tenant(&["support"]));

    let id = alice
        .record_episode(&episode(None, "support", "No Tenant named."))
        .await
        .unwrap();
    let read = alice
        .read_episode(None, id)
        .await
        .unwrap()
        .expect("the Episode is visible");
    assert_eq!(read.tenant, default);
    assert_eq!(read.content, "No Tenant named.");

    // A caller need not name the default Tenant, but naming it reaches the
    // same Episode.
    assert_eq!(
        alice.read_episode(default, id).await.unwrap().map(|e| e.id),
        Some(id)
    );
}

#[tokio::test]
async fn in_single_tenant_mode_a_worker_that_names_no_tenant_uses_the_default_tenant() {
    let db = TestDb::migrated().await;
    let store = store(&db).await;
    let default = db.default_tenant().await;
    let worker = store.as_worker(None, Scope::new("ingest"), None);

    let id = worker
        .record_episode(&episode(None, "ingest", "A nightly import."))
        .await
        .unwrap();
    let read = worker
        .read_episode(None, id)
        .await
        .unwrap()
        .expect("the Episode is visible");
    assert_eq!(read.tenant, default);

    // An end user of the same deployment sees it in the same Tenant.
    let alice = store.as_user(user_without_tenant(&["ingest"]));
    assert!(alice.read_episode(None, id).await.unwrap().is_some());
    // So does a worker that names the default Tenant.
    let named = store.as_worker(default, Scope::new("ingest"), None);
    assert!(named.read_episode(default, id).await.unwrap().is_some());
}

/// The message of a `TenantRequired` refusal; panics on anything else.
fn tenant_required<T: std::fmt::Debug>(result: Result<T, Error>) -> String {
    match result {
        Err(Error::TenantRequired(m)) => m,
        other => panic!("expected a TenantRequired refusal, got {other:?}"),
    }
}

/// The message of a `TenantMismatch` refusal; panics on anything else.
fn tenant_mismatch<T: std::fmt::Debug>(result: Result<T, Error>) -> String {
    match result {
        Err(Error::TenantMismatch(m)) => m,
        other => panic!("expected a TenantMismatch refusal, got {other:?}"),
    }
}

const TENANT_REQUIRED_MESSAGE: &str =
    "this deployment is multi-tenant, so every call names its Tenant";

#[tokio::test]
async fn in_multi_tenant_mode_every_call_that_names_no_tenant_fails_and_never_uses_the_default() {
    let db = TestDb::migrated().await;
    db.grant_kind_registration("authenticated").await;
    let store = store(&db).await;
    let first = db.default_tenant().await;
    db.switch_to_multi_tenant().await;

    // A caller whose claims bind the former default Tenant, and one whose
    // claims bind none: neither reaches the default by naming no Tenant.
    let bound = store.as_user(support::user(first, &["support"]));
    let unbound = store.as_user(user_without_tenant(&["support"]));
    let worker = store.as_worker(None, Scope::new("support"), None);
    let (episode_id, node, version) = (
        EpisodeId(uuid::Uuid::new_v4()),
        NodeId(uuid::Uuid::new_v4()),
        VersionId(uuid::Uuid::new_v4()),
    );
    let patch = Patch::new(episode_id, ValidTime::UNKNOWN, Default::default());
    let new_node = NewNode {
        tenant: None,
        scope: Scope::new("support"),
        kind: gnomon::ROOT_NODE_KIND.into(),
    };
    let new_kind = NewKind {
        tenant: None,
        name: "person".into(),
        of: KindOf::Node,
        parent: None,
        properties: json!({}),
        search: vec![],
    };
    let now = AsOf::current(Timestamp::now());
    for caller in [&bound, &unbound, &worker] {
        let new = episode(None, "support", "No Tenant named.");
        assert_eq!(
            tenant_required(caller.record_episode(&new).await),
            TENANT_REQUIRED_MESSAGE
        );
        assert_eq!(
            tenant_required(caller.read_episode(None, episode_id).await),
            TENANT_REQUIRED_MESSAGE
        );
        assert_eq!(
            tenant_required(caller.register_kind(&new_kind).await),
            TENANT_REQUIRED_MESSAGE
        );
        assert_eq!(
            tenant_required(caller.read_kind(None, "node").await),
            TENANT_REQUIRED_MESSAGE
        );
        assert_eq!(
            tenant_required(caller.create_node(&new_node, &patch).await),
            TENANT_REQUIRED_MESSAGE
        );
        assert_eq!(
            tenant_required(caller.write_node(None, node, &patch).await),
            TENANT_REQUIRED_MESSAGE
        );
        assert_eq!(
            tenant_required(caller.write_nodes(None, &[(node, patch.clone())]).await),
            TENANT_REQUIRED_MESSAGE
        );
        assert_eq!(
            tenant_required(caller.read_node(None, node, now).await),
            TENANT_REQUIRED_MESSAGE
        );
        assert_eq!(
            tenant_required(caller.list_citations(None, version).await),
            TENANT_REQUIRED_MESSAGE
        );
    }

    // Claims that bind no Tenant no longer reach the default Tenant either.
    let m = tenant_mismatch(unbound.read_episode(first, episode_id).await);
    assert_eq!(
        m,
        format!("the call names Tenant {first}, but the caller's claims bind no Tenant")
    );
    // Nothing was written into the former default Tenant.
    let rows = db
        .operator()
        .await
        .query_typed(
            "select (select count(*) from gnomon.episode) + (select count(*) from gnomon.kind)
                    + (select count(*) from gnomon.node)",
            &[],
        )
        .await
        .unwrap();
    assert_eq!(rows[0].get::<_, i64>(0), 0);
}

/// A chat model that is never called: an Episode added without waiting
/// runs no stage.
struct NoModel;

impl ModelClient for NoModel {
    fn complete<'a>(&'a self, _: &'a ModelRequest) -> ModelFuture<'a> {
        panic!("an Episode added without waiting calls no model")
    }
}

/// `gnomon::api::call`, which a binding calls with a JSON body and no
/// token, fills a Tenant the body leaves out with the one the caller's
/// claims bind, as the server fills it from the token (ADR-0005). In
/// multi-tenant mode such a body runs in the caller's own Tenant, and a
/// caller whose claims bind none is refused.
#[tokio::test]
async fn in_multi_tenant_mode_the_api_runs_a_body_that_names_no_tenant_in_the_claims_tenant() {
    let db = TestDb::migrated().await;
    let store = store(&db).await;
    db.switch_to_multi_tenant().await;
    let models = Models::new(Arc::new(NoModel), Arc::new(NoModel));
    let pipeline = Pipeline::new(models, Ontology::default());
    let t = support::tenant();
    let bound = store.as_user(support::user(t, &["support"]));
    let unbound = store.as_user(user_without_tenant(&["support"]));
    let body = json!({
        "scope": "support",
        "content": "No Tenant named.",
        "reference_time": "2026-03-01T09:00:00Z",
        "wait": false,
    });

    let added = api::call(&pipeline, &bound, api::ADD_EPISODE, body.clone())
        .await
        .unwrap();
    let id = EpisodeId(added["episode_id"].as_str().unwrap().parse().unwrap());
    let read = bound
        .read_episode(t, id)
        .await
        .unwrap()
        .expect("the Episode is in the Tenant of the caller's claims");
    assert_eq!(read.tenant, t);

    let refused = api::call(&pipeline, &unbound, api::ADD_EPISODE, body).await;
    assert!(
        matches!(&refused, Err(e) if e.code() == api::ErrorCode::TenantRequired),
        "{refused:?}"
    );
}

#[tokio::test]
async fn a_call_whose_tenant_differs_from_the_tenant_in_the_claims_fails_in_either_mode() {
    let db = TestDb::migrated().await;
    let store = store(&db).await;
    let default = db.default_tenant().await;
    let (a, b) = (support::tenant(), support::tenant());
    let theirs = store
        .as_user(support::user(b, &["support"]))
        .record_episode(&episode(Some(b), "support", "Tenant b's."))
        .await
        .unwrap();

    for multi in [false, true] {
        if multi {
            db.switch_to_multi_tenant().await;
        }
        let alice = store.as_user(support::user(a, &["support"]));
        let worker = store.as_worker(a, Scope::new("support"), None);
        let expected =
            format!("the call names Tenant {b}, but the caller's claims bind Tenant {a}");
        for caller in [&alice, &worker] {
            assert_eq!(
                tenant_mismatch(caller.read_episode(b, theirs).await),
                expected
            );
            assert_eq!(
                tenant_mismatch(
                    caller
                        .record_episode(&episode(Some(b), "support", "Into b."))
                        .await
                ),
                expected
            );
            assert_eq!(tenant_mismatch(caller.read_kind(b, "node").await), expected);
        }
    }

    // In single-tenant mode, leaving the Tenant out means the default
    // Tenant, so claims that bind another Tenant do not match it.
    let db = TestDb::migrated().await;
    let store = self::store(&db).await;
    let alice = store.as_user(support::user(a, &["support"]));
    assert_eq!(
        tenant_mismatch(alice.read_episode(None, theirs).await),
        format!("the call names Tenant {default}, but the caller's claims bind Tenant {a}")
    );
}

fn values(v: Value) -> Map<String, Value> {
    match v {
        Value::Object(m) => m,
        other => panic!("{other} is not an object"),
    }
}

fn day(d: i8) -> jiff::Timestamp {
    support::utc(2024, 1, d)
}

#[tokio::test]
async fn switching_to_multi_tenant_mode_keeps_every_row_readable_under_the_former_default_tenant() {
    let db = TestDb::migrated().await;
    db.grant_kind_registration("authenticated").await;
    let store = store(&db).await;
    let first = db.default_tenant().await;

    // A single-tenant deployment writes a row into every table, naming no
    // Tenant: a Kind with a compiled rule, Episodes, a Node, its
    // Contributions, its Version and the Version's Citations.
    let single = store.as_user(user_without_tenant(&["support"]));
    single
        .register_kind(&NewKind {
            tenant: None,
            name: "person".into(),
            of: KindOf::Node,
            parent: None,
            properties: json!({ "properties": { "age": { "type": "integer" } } }),
            search: vec![],
        })
        .await
        .unwrap();
    let record = |at| {
        let single = &single;
        async move {
            let mut new = episode(None, "support", "Ada, 36.");
            new.reference_time = at;
            single.record_episode(&new).await.unwrap()
        }
    };
    let later = record(day(5)).await;
    let (node, written) = single
        .create_node(
            &NewNode {
                tenant: None,
                scope: Scope::new("support"),
                kind: "person".into(),
            },
            &Patch::new(
                later,
                ValidTime::UNKNOWN,
                values(json!({ "name": "Ada", "age": 36 })),
            ),
        )
        .await
        .unwrap();
    let version = written.opened[0];
    let citations = single.list_citations(None, version).await.unwrap();
    assert_eq!(citations.len(), 2);
    // The Node's name, which is its text too, embedded for Search and
    // Resolution (`0004_search.sql`).
    let name_vector = support::vectors::Rng::new(7).unit();
    let scope = Scope::new("support");
    let gaps = single
        .list_gaps(None, &scope, None, 100)
        .await
        .unwrap()
        .gaps;
    let hash = gaps
        .iter()
        .find_map(|g| match g {
            gnomon::Gap::Embedding { text_hash, text } if text == "Ada" => Some(text_hash),
            _ => None,
        })
        .expect("the name is a gap");
    single
        .store_embedding(None, &scope, hash, &name_vector)
        .await
        .unwrap();

    db.switch_to_multi_tenant().await;

    // Every call now names the former default Tenant, with claims that
    // bind it.
    let multi = store.as_user(support::user(first, &["support"]));
    let read = multi
        .read_episode(first, later)
        .await
        .unwrap()
        .expect("the Episode is readable");
    assert_eq!(read.tenant, first);
    let kind = multi
        .read_kind(first, "person")
        .await
        .unwrap()
        .expect("the Kind is readable");
    assert!(kind.rules.contains_key("age"), "{kind:?}");
    let now = multi
        .read_node(first, node, AsOf::current(day(10)))
        .await
        .unwrap()
        .expect("the Version is readable");
    assert_eq!(now.id, version);
    assert_eq!(now.values, values(json!({ "name": "Ada", "age": 36 })));
    assert_eq!(
        multi.list_citations(first, version).await.unwrap(),
        citations
    );
    let resolved = multi
        .resolve(
            first,
            &gnomon::Mention::text("ada").with_embedding(&name_vector),
            10,
        )
        .await
        .unwrap();
    assert_eq!(resolved.len(), 1);
    assert_eq!(resolved[0].node, node);
    assert!(resolved[0].full_text.is_some() && resolved[0].vector.is_some());

    // The Kind's rule still applies to the Tenant's Node.
    let earlier = {
        let mut new = episode(Some(first), "support", "Ada, 35.");
        new.reference_time = day(1);
        multi.record_episode(&new).await.unwrap()
    };
    match multi
        .write_node(
            first,
            node,
            &Patch::new(earlier, ValidTime::UNKNOWN, values(json!({ "age": "old" }))),
        )
        .await
    {
        Err(Error::InvalidWrite(_)) => {}
        other => panic!("the Kind's rule did not apply: {other:?}"),
    }
    // The single-tenant Contributions still take part in the merge: an
    // Episode with an earlier Reference time loses to them.
    let out = multi
        .write_node(
            first,
            node,
            &Patch::new(earlier, ValidTime::UNKNOWN, values(json!({ "age": 35 }))),
        )
        .await
        .unwrap();
    assert_eq!(out.status, gnomon::WriteStatus::Unchanged);
    assert_eq!(
        multi
            .read_node(first, node, AsOf::current(day(10)))
            .await
            .unwrap()
            .unwrap()
            .values,
        values(json!({ "name": "Ada", "age": 36 }))
    );
}

#[tokio::test]
async fn switching_again_changes_nothing_and_the_deployment_stays_multi_tenant() {
    // Only the schema's owner could switch back, by changing the row
    // itself, and gnomon offers no defence against its owner (ADR-0024).
    let db = TestDb::migrated().await;
    let first = db.default_tenant().await;
    db.switch_to_multi_tenant().await;
    let operator = db.operator().await;
    let switched_at = tenancy_switched_at(&db).await;

    // Switching again changes nothing, and the deployment is still
    // multi-tenant with the same first Tenant and the time of the first
    // switch. No Store call returns that time, so the row is read.
    let again: uuid::Uuid = operator
        .query_typed("select gnomon.switch_to_multi_tenant()", &[])
        .await
        .unwrap()[0]
        .get(0);
    assert_eq!(TenantId(again), first);
    assert_eq!(tenancy_switched_at(&db).await, switched_at);
    let store = store(&db).await;
    assert_eq!(
        tenant_required(
            store
                .as_user(user_without_tenant(&["support"]))
                .read_episode(None, EpisodeId(uuid::Uuid::new_v4()))
                .await
        ),
        TENANT_REQUIRED_MESSAGE
    );
}

async fn tenancy_switched_at(db: &TestDb) -> Option<Timestamp> {
    db.operator()
        .await
        .query_typed("select switched_at from gnomon.tenancy", &[])
        .await
        .unwrap()[0]
        .get(0)
}

async fn tenancy_mode(db: &TestDb) -> String {
    db.operator()
        .await
        .query_typed("select mode from gnomon.tenancy", &[])
        .await
        .unwrap()[0]
        .get(0)
}

#[tokio::test]
async fn a_role_the_deployment_grants_the_switch_can_switch_and_one_without_update_cannot() {
    let db = TestDb::migrated().await;
    let first = db.default_tenant().await;
    // Granted in this test's database only, the way a deployment would
    // grant its own operations role.
    db.admin()
        .await
        .batch_execute("grant execute on function gnomon.switch_to_multi_tenant() to gnomon_worker")
        .await
        .unwrap();

    // EXECUTE without UPDATE: a clear refusal, and the mode stays single.
    let mut client = db.login().await;
    let tx = client.transaction().await.unwrap();
    tx.batch_execute("set local role gnomon_worker")
        .await
        .unwrap();
    match tx
        .batch_execute("select gnomon.switch_to_multi_tenant()")
        .await
    {
        Err(e) => assert_eq!(
            e.code(),
            Some(&tokio_postgres::error::SqlState::INSUFFICIENT_PRIVILEGE),
            "{e:?}"
        ),
        Ok(()) => panic!("switched without UPDATE on gnomon.tenancy"),
    }
    drop(tx);
    assert_eq!(tenancy_mode(&db).await, "single");

    db.admin()
        .await
        .batch_execute("grant update (mode, switched_at) on gnomon.tenancy to gnomon_worker")
        .await
        .unwrap();
    let tx = client.transaction().await.unwrap();
    tx.batch_execute("set local role gnomon_worker")
        .await
        .unwrap();
    let switched: uuid::Uuid = tx
        .query_typed("select gnomon.switch_to_multi_tenant()", &[])
        .await
        .unwrap()[0]
        .get(0);
    // The grant reaches the switch and nothing else: the update policy
    // admits no multi-tenant row, so switching back updates nothing.
    tx.batch_execute("update gnomon.tenancy set mode = 'single'")
        .await
        .unwrap();
    tx.commit().await.unwrap();
    assert_eq!(TenantId(switched), first);
    assert_eq!(tenancy_mode(&db).await, "multi");
}
