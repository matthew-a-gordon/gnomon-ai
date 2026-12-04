//! The conformance suite's cases, written once as data, and the loop that
//! replays them (#49, ADR-0017).
//!
//! The Rust API, both bindings, the HTTP API and the MCP tools each get a
//! runner. A runner implements [`Surface`], which sends one operation and
//! returns its [`Outcome`], and calls [`run_case`] on every case that
//! [`load_cases`] returns. Nothing here knows a surface, a database or the
//! shared request types: a case holds JSON, so a Python or Node runner can
//! read the same files and apply the same rules.
//!
//! # The case file
//!
//! One JSON file in `cases/` holds one case:
//!
//! ```json
//! {
//!   "name": "an Episode is read back As-of",
//!   "caller": { "scopes": ["support"] },
//!   "steps": [
//!     {
//!       "operation": "add_episode",
//!       "input": { "tenant": "${tenant}", "scope": "support", "content": "..." },
//!       "expect": { "ok": { "complete": true } },
//!       "save": { "episode": "/episode_id" }
//!     },
//!     {
//!       "operation": "get_as_of",
//!       "input": { "target": { "type": "episode", "id": "${episode}" } },
//!       "expect": { "error": "episode_id_reused" }
//!     }
//!   ]
//! }
//! ```
//!
//! - `operation` is the route and tool name (`gnomon::api::ADD_EPISODE`).
//!   `input` is the request body, exactly as a surface sends it.
//! - `expect` is `{"ok": <value>}` or `{"error": "<code>"}`. An `ok` value
//!   matches when it is a subset of the result: every key it names in an
//!   object is equal or itself a match, an array has the same length and
//!   matches element by element, and a scalar is equal. A key the expected
//!   value leaves out is not checked, so a time the server chose needs no
//!   entry.
//! - A string that is exactly `${name}` stands for a bound value, in `input`
//!   and in `expect`. `tenant` is bound by the runner to a Tenant it made
//!   for the case, and `save` binds more: each entry maps a name to a JSON
//!   Pointer into the `ok` result of that step.
//! - `caller.scopes` lists the Scopes of the caller the steps run as, in
//!   the Tenant bound to `${tenant}`. Each surface turns it into what it
//!   authenticates with: claims, or a token.
//!
//! A new optional field on a case or a step is not a change of format: a
//! runner that does not know it fails the case it appears in, and the files
//! of other cases still run.

use std::future::Future;
use std::path::Path;

use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};

/// One conformance case.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Case {
    pub name: String,
    pub caller: CallerSpec,
    pub steps: Vec<Step>,
}

/// Who a case's steps run as.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct CallerSpec {
    pub scopes: Vec<String>,
}

/// One call and what it must return.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Step {
    pub operation: String,
    pub input: Value,
    pub expect: Expect,
    /// Names bound from the `ok` result, each to a JSON Pointer into it.
    #[serde(default, skip_serializing_if = "Map::is_empty")]
    pub save: Map<String, Value>,
}

/// The result a step must have.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Expect {
    /// A result that the value is a subset of.
    Ok(Value),
    /// An error with this stable code.
    Error(String),
}

/// What a surface returned for one call.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    /// The response body.
    Ok(Value),
    /// The stable code of the error.
    Error(String),
}

/// The caller a surface runs a case's steps as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// The Tenant made for the case, as a UUID string.
    pub tenant: String,
    pub scopes: Vec<String>,
}

/// A way in to gnomon. A runner for a surface implements this once, and
/// every case replays through it unchanged.
pub trait Surface {
    /// Sends `operation` with `input` as `caller` and returns what came
    /// back. A transport failure is a panic: it is not a result a case can
    /// expect.
    fn call(&self, caller: &Caller, operation: &str, input: Value)
    -> impl Future<Output = Outcome>;
}

/// The directory of this crate's cases.
pub fn cases_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("cases")
}

/// Reads every `*.json` file of `dir` as a case, in file name order.
pub fn load_cases(dir: &Path) -> Result<Vec<(String, Case)>, String> {
    let mut files: Vec<_> = std::fs::read_dir(dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .collect();
    files.sort();
    files
        .into_iter()
        .map(|path| {
            let text =
                std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
            let case =
                serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))?;
            let file = path.file_name().unwrap().to_string_lossy().into_owned();
            Ok((file, case))
        })
        .collect()
}

/// The names a case has bound so far.
#[derive(Debug, Clone, Default)]
pub struct Bindings(Map<String, Value>);

impl Bindings {
    pub fn bind(&mut self, name: impl Into<String>, value: Value) {
        self.0.insert(name.into(), value);
    }

    /// `value` with every string that is exactly `${name}` replaced by the
    /// value bound to `name`.
    pub fn substitute(&self, value: &Value) -> Result<Value, String> {
        Ok(match value {
            Value::String(s) => match s.strip_prefix("${").and_then(|r| r.strip_suffix('}')) {
                Some(name) => self
                    .0
                    .get(name)
                    .cloned()
                    .ok_or_else(|| format!("no value is bound to ${{{name}}}"))?,
                None => value.clone(),
            },
            Value::Array(a) => Value::Array(
                a.iter()
                    .map(|v| self.substitute(v))
                    .collect::<Result<_, _>>()?,
            ),
            Value::Object(o) => Value::Object(
                o.iter()
                    .map(|(k, v)| Ok((k.clone(), self.substitute(v)?)))
                    .collect::<Result<_, String>>()?,
            ),
            other => other.clone(),
        })
    }
}

/// Whether `actual` holds everything `expected` names. `path` names the
/// place for the message.
pub fn subset(expected: &Value, actual: &Value, path: &str) -> Result<(), String> {
    match (expected, actual) {
        (Value::Object(e), Value::Object(a)) => {
            for (key, want) in e {
                let got = a
                    .get(key)
                    .ok_or_else(|| format!("{path}/{key}: missing from the result"))?;
                subset(want, got, &format!("{path}/{key}"))?;
            }
            Ok(())
        }
        (Value::Array(e), Value::Array(a)) => {
            if e.len() != a.len() {
                return Err(format!(
                    "{path}: expected {} items, got {}",
                    e.len(),
                    a.len()
                ));
            }
            e.iter()
                .zip(a)
                .enumerate()
                .try_for_each(|(i, (w, g))| subset(w, g, &format!("{path}/{i}")))
        }
        (e, a) if e == a => Ok(()),
        (e, a) => Err(format!("{path}: expected {e}, got {a}")),
    }
}

/// Replays one case on `surface`, with a Tenant made for it. The error says
/// which step failed and why.
pub async fn run_case(surface: &impl Surface, case: &Case, tenant: &str) -> Result<(), String> {
    let caller = Caller {
        tenant: tenant.to_owned(),
        scopes: case.caller.scopes.clone(),
    };
    let mut bindings = Bindings::default();
    bindings.bind("tenant", Value::String(tenant.to_owned()));
    for (i, step) in case.steps.iter().enumerate() {
        let fail =
            |why: String| format!("{}: step {} ({}): {why}", case.name, i + 1, step.operation);
        let input = bindings.substitute(&step.input).map_err(&fail)?;
        let outcome = surface.call(&caller, &step.operation, input).await;
        match (&step.expect, outcome) {
            (Expect::Ok(want), Outcome::Ok(got)) => {
                let want = bindings.substitute(want).map_err(&fail)?;
                subset(&want, &got, "").map_err(&fail)?;
                for (name, pointer) in &step.save {
                    let pointer = pointer
                        .as_str()
                        .ok_or_else(|| fail(format!("save {name} is not a JSON Pointer")))?;
                    let saved = got.pointer(pointer).ok_or_else(|| {
                        fail(format!("save {name}: {pointer} is not in the result"))
                    })?;
                    bindings.bind(name.clone(), saved.clone());
                }
            }
            (Expect::Error(want), Outcome::Error(got)) if *want == got => {}
            (Expect::Error(want), Outcome::Error(got)) => {
                return Err(fail(format!("expected the error {want}, got {got}")));
            }
            (Expect::Error(want), Outcome::Ok(got)) => {
                return Err(fail(format!(
                    "expected the error {want}, got the result {got}"
                )));
            }
            (Expect::Ok(_), Outcome::Error(got)) => {
                return Err(fail(format!("expected a result, got the error {got}")));
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;

    #[test]
    fn a_subset_ignores_what_it_leaves_out_and_checks_what_it_names() {
        let actual = json!({ "a": 1, "b": { "c": [1, 2], "d": null } });
        assert!(subset(&json!({ "b": { "c": [1, 2] } }), &actual, "").is_ok());
        assert!(subset(&json!({ "b": { "d": null } }), &actual, "").is_ok());
        assert!(subset(&json!({ "a": 2 }), &actual, "").is_err());
        assert!(subset(&json!({ "b": { "c": [1] } }), &actual, "").is_err());
        assert!(subset(&json!({ "z": 1 }), &actual, "").is_err());
    }

    #[test]
    fn a_placeholder_is_replaced_only_when_it_is_the_whole_string() {
        let mut b = Bindings::default();
        b.bind("id", json!("abc"));
        assert_eq!(
            b.substitute(&json!({ "x": ["${id}", "pre ${id}"] }))
                .unwrap(),
            json!({ "x": ["abc", "pre ${id}"] })
        );
        assert!(b.substitute(&json!("${nope}")).is_err());
    }

    /// Answers each call from a queue and keeps what it was sent.
    struct Fake {
        replies: RefCell<Vec<Outcome>>,
        sent: RefCell<Vec<(String, Value)>>,
    }

    impl Surface for Fake {
        async fn call(&self, _: &Caller, operation: &str, input: Value) -> Outcome {
            self.sent.borrow_mut().push((operation.to_owned(), input));
            self.replies.borrow_mut().remove(0)
        }
    }

    fn case() -> Case {
        serde_json::from_value(json!({
            "name": "c",
            "caller": { "scopes": ["s"] },
            "steps": [
                { "operation": "one", "input": { "t": "${tenant}" },
                  "expect": { "ok": { "id": "x" } }, "save": { "got": "/id" } },
                { "operation": "two", "input": { "id": "${got}" },
                  "expect": { "error": "boom" } }
            ]
        }))
        .unwrap()
    }

    fn block_on<T>(f: impl Future<Output = T>) -> T {
        use std::task::{Context, Poll, Waker};
        let mut f = std::pin::pin!(f);
        match f.as_mut().poll(&mut Context::from_waker(Waker::noop())) {
            Poll::Ready(v) => v,
            Poll::Pending => panic!("the fake surface never waits"),
        }
    }

    #[test]
    fn a_case_runs_its_steps_with_saved_values() {
        let fake = Fake {
            replies: RefCell::new(vec![
                Outcome::Ok(json!({ "id": "x", "more": 1 })),
                Outcome::Error("boom".into()),
            ]),
            sent: RefCell::default(),
        };
        block_on(run_case(&fake, &case(), "T")).unwrap();
        assert_eq!(
            *fake.sent.borrow(),
            [
                ("one".to_owned(), json!({ "t": "T" })),
                ("two".to_owned(), json!({ "id": "x" })),
            ]
        );
    }

    #[test]
    fn a_wrong_code_fails_the_case_and_names_the_step() {
        let fake = Fake {
            replies: RefCell::new(vec![
                Outcome::Ok(json!({ "id": "x" })),
                Outcome::Error("other".into()),
            ]),
            sent: RefCell::default(),
        };
        let err = block_on(run_case(&fake, &case(), "T")).unwrap_err();
        assert!(
            err.contains("step 2") && err.contains("boom") && err.contains("other"),
            "{err}"
        );
    }
}
