//! Node property extraction (#30): one small-model call for each Kind with
//! properties covers every Node of that Kind in the Episode, and what the
//! Episode states is written with the Node. The model is a scripted client,
//! so the suite needs no network and no key.

#![allow(clippy::unwrap_used)]

mod support;

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use gnomon::model::{AttemptBudget, ModelClient, ModelFuture, ModelReply, ModelRequest, Models};
use gnomon::pipeline::{AddEpisode, KindBrief, Ontology, Pipeline, StageReport, Timing};
use gnomon::{KindOf, NewKind, Scope, WriteStatus};
use serde_json::{Value, json};
use support::erasure::{SCOPE, World, at};

type Handler = Box<dyn Fn(&ModelRequest) -> Value + Send + Sync>;

struct Script {
    requests: Mutex<Vec<ModelRequest>>,
    handler: Handler,
}

impl Script {
    fn property_calls(&self) -> Vec<ModelRequest> {
        self.requests
            .lock()
            .unwrap()
            .iter()
            .filter(|r| r.schema["properties"].get("nodes").is_some())
            .cloned()
            .collect()
    }

    fn models(self: &Arc<Self>) -> Models {
        Models::new(self.clone(), self.clone()).with_budget(AttemptBudget {
            retries: 0,
            first_wait: Duration::ZERO,
            longest_wait: Duration::ZERO,
        })
    }
}

impl ModelClient for Script {
    fn complete<'a>(&'a self, request: &'a ModelRequest) -> ModelFuture<'a> {
        self.requests.lock().unwrap().push(request.clone());
        let text = (self.handler)(request).to_string();
        Box::pin(async move { Ok(ModelReply::new(text)) })
    }
}

const TEXT: &str = "Jo's account is on the pro plan. Acme Trading is a gold tier business \
                    account on the team plan. Beta account has no stated plan. Acme Ltd is a \
                    company.";

/// Mentions 0 and 3 are `account`, 1 is `business_account`, 2 is `company`.
/// `properties` answers a property call.
fn answer(properties: impl Fn(&ModelRequest) -> Value + Send + Sync + 'static) -> Arc<Script> {
    Arc::new(Script {
        requests: Mutex::default(),
        handler: Box::new(move |r| {
            let props = &r.schema["properties"];
            if props.get("mentions").is_some() {
                json!({ "mentions": [
                    { "name": "Jo's account", "kind": "account" },
                    { "name": "Acme Trading", "kind": "business_account" },
                    { "name": "Acme Ltd", "kind": "company" },
                    { "name": "Beta account", "kind": "account" }
                ] })
            } else if props.get("nodes").is_some() {
                properties(r)
            } else {
                json!({ "edges": [] })
            }
        }),
    })
}

fn ontology() -> Ontology {
    Ontology {
        node_kinds: vec![
            KindBrief::new("account", "A customer's account"),
            KindBrief::new("business_account", "An account held by a business"),
            KindBrief::new("company", "A registered company"),
        ],
        edge_kinds: vec![],
    }
}

async fn world() -> World {
    let w = World::new().await;
    w.caller()
        .register_kind(&NewKind {
            tenant: Some(w.tenant),
            name: "business_account".into(),
            of: KindOf::Node,
            parent: Some("account".into()),
            properties: json!({ "type": "object", "properties": {
                "tier": { "type": "string", "enum": ["gold", "silver"] }
            } }),
            search: vec![],
        })
        .await
        .unwrap();
    w
}

fn fast() -> Timing {
    Timing {
        stage_deadline: Duration::from_secs(20),
        lease_margin: Duration::from_secs(20),
        poll_interval: Duration::from_millis(20),
        max_attempts: 1,
        conflict_reruns: 3,
        conflict_backoff: Duration::from_millis(5),
    }
}

fn request(w: &World) -> AddEpisode {
    let mut r = AddEpisode::new(Scope::new(SCOPE), TEXT, at(2024, 3, 1));
    r.tenant = Some(w.tenant);
    r
}

fn kind_of_call(r: &ModelRequest) -> &str {
    r.instructions
        .lines()
        .find_map(|l| l.strip_prefix("Node Kind: "))
        .expect("the instructions name the Kind")
}

async fn values_of(w: &World, name: &str) -> Value {
    let row = w
        .db
        .admin()
        .await
        .query_one(
            "select props from gnomon.version where node_id is not null and props->>'name' = $1",
            &[&name],
        )
        .await
        .unwrap();
    row.get(0)
}

#[tokio::test]
async fn one_call_for_each_kind_with_properties_covers_all_its_nodes() {
    let w = world().await;
    let model = answer(|r| match kind_of_call(r) {
        "account" => json!({ "nodes": [
            { "index": 0, "values": { "plan": "pro" } },
            { "index": 3, "values": {} }
        ] }),
        _ => json!({ "nodes": [{ "index": 1, "values": { "plan": "team", "tier": "gold" } }] }),
    });
    let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast());

    let result = pipeline
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    assert!(result.is_complete(), "{:?}", result.stages);
    // `company` declares no property of its own: it costs no call.
    let calls = model.property_calls();
    assert_eq!(calls.len(), 2);
    let account = calls.iter().find(|r| kind_of_call(r) == "account").unwrap();
    let nodes = account.messages[0].text.split("The Nodes:").nth(1).unwrap();
    assert!(nodes.contains("Jo's account") && nodes.contains("Beta account"));
    assert!(!nodes.contains("Acme Ltd") && !nodes.contains("Acme Trading"));
    // The flattened schema, and no property is required.
    let values = &account.schema["properties"]["nodes"]["items"]["properties"]["values"];
    assert!(values["properties"].get("plan").is_some());
    assert!(values["properties"].get("tier").is_none());
    assert!(values["properties"].get("name").is_none());
    assert!(
        values
            .get("required")
            .is_none_or(|r| r.as_array().is_some_and(Vec::is_empty))
    );
    // Each Node's current values go with it.
    assert!(nodes.contains("\"current\""));

    // What the Episode states is stored, and no more.
    assert_eq!(values_of(&w, "Jo's account").await["plan"], "pro");
    assert!(values_of(&w, "Beta account").await.get("plan").is_none());
    assert!(values_of(&w, "Acme Ltd").await.get("plan").is_none());
}

#[tokio::test]
async fn a_node_of_a_child_kind_is_extracted_with_the_inherited_properties() {
    let w = world().await;
    let model = answer(|r| match kind_of_call(r) {
        "business_account" => json!({ "nodes": [
            { "index": 1, "values": { "plan": "team", "tier": "gold" } }
        ] }),
        _ => json!({ "nodes": [] }),
    });
    let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast());

    pipeline
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    let calls = model.property_calls();
    let child = calls
        .iter()
        .find(|r| kind_of_call(r) == "business_account")
        .unwrap();
    let props = &child.schema["properties"]["nodes"]["items"]["properties"]["values"]["properties"];
    assert!(props.get("plan").is_some() && props.get("tier").is_some());
    let stored = values_of(&w, "Acme Trading").await;
    assert_eq!(stored["plan"], "team");
    assert_eq!(stored["tier"], "gold");
}

#[tokio::test]
async fn a_value_that_breaks_a_kind_rule_gets_one_repair_then_fails_the_stage() {
    let w = world().await;
    let model = answer(|r| match kind_of_call(r) {
        "business_account" => {
            json!({ "nodes": [{ "index": 1, "values": { "tier": "platinum" } }] })
        }
        _ => json!({ "nodes": [] }),
    });
    let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast());

    let result = pipeline
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    let StageReport::Failed(error) = &result.stages[0].report else {
        panic!("{:?}", result.stages)
    };
    assert_eq!(error.code, "model.invalid_reply");
    let child_calls = model
        .property_calls()
        .iter()
        .filter(|r| kind_of_call(r) == "business_account")
        .count();
    assert_eq!(child_calls, 2, "one call and one repair");
    let nodes: i64 =
        w.db.admin()
            .await
            .query_one("select count(*) from gnomon.node", &[])
            .await
            .unwrap()
            .get(0);
    assert_eq!(nodes, 0);
}

#[tokio::test]
async fn a_repaired_reply_is_written() {
    let w = world().await;
    let tries = Arc::new(AtomicUsize::new(0));
    let model = answer(move |r| match kind_of_call(r) {
        "business_account" => {
            let tier = if tries.fetch_add(1, Ordering::SeqCst) == 0 {
                "platinum"
            } else {
                "silver"
            };
            json!({ "nodes": [{ "index": 1, "values": { "tier": tier } }] })
        }
        _ => json!({ "nodes": [] }),
    });
    let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast());

    let result = pipeline
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    assert!(result.is_complete(), "{:?}", result.stages);
    assert_eq!(values_of(&w, "Acme Trading").await["tier"], "silver");
}

#[tokio::test]
async fn a_node_the_reply_gives_twice_keeps_the_values_given_first() {
    let w = world().await;
    let model = answer(|r| match kind_of_call(r) {
        "account" => json!({ "nodes": [
            { "index": 0, "values": { "plan": "pro" } },
            { "index": 0, "values": { "plan": "team" } }
        ] }),
        _ => json!({ "nodes": [] }),
    });
    let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast());

    let result = pipeline
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    assert!(result.is_complete(), "{:?}", result.stages);
    assert_eq!(values_of(&w, "Jo's account").await["plan"], "pro");
}

#[tokio::test]
async fn a_node_resolved_to_an_existing_one_is_sent_with_its_values() {
    let w = world().await;
    // The second Episode states Jo's plan again, and a new one for Beta.
    let account_calls = AtomicUsize::new(0);
    let model = answer(move |r| match kind_of_call(r) {
        "account" => {
            let beta = match account_calls.fetch_add(1, Ordering::SeqCst) {
                0 => "free",
                _ => "team",
            };
            json!({ "nodes": [
                { "index": 0, "values": { "plan": "pro" } },
                { "index": 3, "values": { "plan": beta } }
            ] })
        }
        _ => json!({ "nodes": [] }),
    });
    let pipeline = Pipeline::new(model.models(), ontology()).with_timing(fast());
    pipeline
        .add_episode(&w.caller(), request(&w))
        .await
        .unwrap();

    let mut later = request(&w);
    later.reference_time = at(2024, 4, 1);
    later.content = format!("{TEXT} Later.");
    let result = pipeline.add_episode(&w.caller(), later).await.unwrap();

    let calls = model.property_calls();
    let second = calls
        .iter()
        .filter(|r| kind_of_call(r) == "account")
        .nth(1)
        .unwrap();
    // Each Node is sent with its own values.
    let input = &second.messages[0].text;
    let sent: Vec<Value> =
        serde_json::from_str(input.split_once("The Nodes:\n").unwrap().1).unwrap();
    let current = |index: u64| {
        sent.iter()
            .find(|n| n["index"] == index)
            .map(|n| n["current"].clone())
    };
    assert_eq!(
        current(0),
        Some(json!({ "name": "Jo's account", "plan": "pro" })),
        "{input}"
    );
    assert_eq!(
        current(3),
        Some(json!({ "name": "Beta account", "plan": "free" })),
        "{input}"
    );
    // A value stated again changes nothing, and a new one is written.
    let StageReport::Written(write) = &result.stages[0].report else {
        panic!("{:?}", result.stages)
    };
    assert_eq!(
        write.nodes[0].1,
        WriteStatus::Unchanged,
        "{:?}",
        write.nodes
    );
    assert_eq!(write.nodes[3].1, WriteStatus::Written, "{:?}", write.nodes);
    let nodes: i64 =
        w.db.admin()
            .await
            .query_one(
                "select count(*) from gnomon.node where kind = 'account'",
                &[],
            )
            .await
            .unwrap()
            .get(0);
    assert_eq!(nodes, 2, "the second Episode reused both accounts");
}
