//! The scripted model every runner's Pipeline uses, so a case that asserts
//! graph content gets the same graph on every surface.
//!
//! The script reads names in square brackets: an Episode whose content is
//! `[Ada] met [Babbage] and [Lovelace].` mentions three Nodes, named `Ada`,
//! `Babbage` and `Lovelace`, of the first Node Kind the request offers. The
//! first Node mentioned gets an Edge to each of the others, of the first
//! Edge Kind offered, with no Valid time. Content with no brackets mentions
//! nothing, so such an Episode writes no Node.
//!
//! Each Edge Version gets the Sentence [`SENTENCE`], which names no Node, so
//! a Search for a Node's name finds the Node alone. Every Node Summary and
//! Community Summary is [`SUMMARY`], which names no Node either. Every other
//! step gets the empty answer: no property value and no Resolution
//! judgement. A contradiction check labels every pair `unrelated`. A runner
//! in another language reaches the same rules through
//! [`crate::endpoint::ScriptedEndpoint`].

use serde_json::{Value, json};

/// The Sentence of every Edge Version.
pub const SENTENCE: &str = "The two are joined.";

/// The text of every Node Summary and Community Summary.
pub const SUMMARY: &str = "Known from the Episodes.";

/// The reply to one model request, from the request's JSON Schema and the
/// text of its user turn.
pub fn scripted_reply(schema: &Value, prompt: &str) -> Value {
    let properties = &schema["properties"];
    let has = |key: &str| properties.get(key).is_some();
    if has("mentions") {
        let kind = first_enum(&properties["mentions"]["items"]["properties"]["kind"]);
        let mentions: Vec<Value> = bracketed(&episode_content(prompt))
            .into_iter()
            .map(|name| json!({ "name": name, "kind": kind }))
            .collect();
        json!({ "mentions": mentions })
    } else if has("edges") {
        let kind = first_enum(&properties["edges"]["items"]["properties"]["kind"]);
        let nodes =
            json_after(prompt, "The Nodes:\n").map_or(0, |n| n.as_array().map_or(0, Vec::len));
        let unknown = json!({ "value": "", "precision": "unknown" });
        let edges: Vec<Value> = (1..nodes)
            .map(|target| {
                json!({
                    "source": 0, "target": target, "kind": kind,
                    "valid_from": unknown, "valid_to": unknown
                })
            })
            .collect();
        json!({ "edges": edges })
    } else if has("sentences") {
        let versions = json_after(prompt, "The Edge Versions, as JSON:\n")
            .and_then(|v| v.as_array().map(Vec::len))
            .unwrap_or(0);
        let sentences: Vec<Value> = (0..versions)
            .map(|index| json!({ "index": index, "sentence": SENTENCE }))
            .collect();
        json!({ "sentences": sentences })
    } else if has("summary") {
        json!({ "summary": SUMMARY })
    } else if has("labels") {
        let pairs = json_after(prompt, "The pairs:\n")
            .and_then(|p| p.as_array().map(Vec::len))
            .unwrap_or(0);
        let labels: Vec<Value> = (0..pairs)
            .map(|pair| json!({ "pair": pair, "label": "unrelated" }))
            .collect();
        json!({ "labels": labels })
    } else {
        let key = ["nodes", "judgements"]
            .into_iter()
            .find(|k| has(k))
            .unwrap_or_else(|| panic!("the scripted model has no answer for {schema}"));
        json!({ key: [] })
    }
}

fn first_enum(schema: &Value) -> Value {
    schema["enum"][0].clone()
}

/// The Episode's content: the JSON string on the line after the header the
/// Pipeline writes before it.
fn episode_content(prompt: &str) -> String {
    prompt
        .split_once("The Episode, as a JSON string:\n")
        .and_then(|(_, rest)| rest.lines().next())
        .and_then(|line| serde_json::from_str(line).ok())
        .unwrap_or_default()
}

fn json_after(prompt: &str, header: &str) -> Option<Value> {
    let (_, rest) = prompt.split_once(header)?;
    let mut values = serde_json::Deserializer::from_str(rest).into_iter::<Value>();
    values.next()?.ok()
}

/// Each `[name]` in `text`, in order, each name once.
fn bracketed(text: &str) -> Vec<String> {
    let mut names: Vec<String> = Vec::new();
    let mut rest = text;
    while let Some(open) = rest.find('[') {
        let after = &rest[open + 1..];
        let Some(close) = after.find(']') else { break };
        let name = after[..close].trim().to_owned();
        if !name.is_empty() && !names.contains(&name) {
            names.push(name);
        }
        rest = &after[close + 1..];
    }
    names
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema(key: &str, kind: Option<&str>) -> Value {
        let mut item = json!({ "properties": {} });
        if let Some(kind) = kind {
            item["properties"]["kind"] = json!({ "enum": [kind, "other"] });
        }
        json!({ "properties": { key: { "items": item } } })
    }

    #[test]
    fn bracketed_names_are_the_mentions_of_the_first_kind() {
        let prompt = "The Episode, as a JSON string:\n\"[Ada] met [Babbage] and [Ada].\"";
        assert_eq!(
            scripted_reply(&schema("mentions", Some("node")), prompt),
            json!({ "mentions": [
                { "name": "Ada", "kind": "node" },
                { "name": "Babbage", "kind": "node" }
            ] })
        );
    }

    #[test]
    fn content_without_brackets_mentions_nothing() {
        let prompt = "The Episode, as a JSON string:\n\"Jo reported a billing problem.\"";
        assert_eq!(
            scripted_reply(&schema("mentions", Some("node")), prompt),
            json!({ "mentions": [] })
        );
    }

    #[test]
    fn the_first_node_is_joined_to_each_other_node() {
        let prompt = "The Episode...\n\nThe Nodes:\n[{\"index\":0},{\"index\":1},{\"index\":2}]";
        let reply = scripted_reply(&schema("edges", Some("edge")), prompt);
        let pairs: Vec<(i64, i64)> = reply["edges"]
            .as_array()
            .unwrap()
            .iter()
            .map(|e| (e["source"].as_i64().unwrap(), e["target"].as_i64().unwrap()))
            .collect();
        assert_eq!(pairs, [(0, 1), (0, 2)]);
        assert_eq!(reply["edges"][0]["kind"], "edge");
        assert_eq!(reply["edges"][0]["valid_from"]["precision"], "unknown");
    }

    #[test]
    fn each_edge_version_gets_the_one_sentence() {
        let prompt = "The Edge Versions, as JSON:\n[{\"index\":0},{\"index\":1}]";
        assert_eq!(
            scripted_reply(&schema("sentences", None), prompt),
            json!({ "sentences": [
                { "index": 0, "sentence": SENTENCE },
                { "index": 1, "sentence": SENTENCE }
            ] })
        );
    }

    #[test]
    fn every_summary_is_the_one_summary() {
        assert_eq!(
            scripted_reply(&schema("summary", None), "x"),
            json!({ "summary": SUMMARY })
        );
    }

    #[test]
    fn every_other_step_is_answered_empty() {
        for key in ["nodes", "judgements"] {
            assert_eq!(scripted_reply(&schema(key, None), "x"), json!({ key: [] }));
        }
        let labels = scripted_reply(&schema("labels", None), "The pairs:\n[{}, {}]");
        assert_eq!(
            labels["labels"][1],
            json!({ "pair": 1, "label": "unrelated" })
        );
    }
}
