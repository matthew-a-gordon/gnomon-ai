//! The conformance suite's cases, written once as data, and the loop that
//! replays them (#49, ADR-0017).
//!
//! The Rust API, both bindings, the HTTP API and the MCP tools each get a
//! runner. A runner implements [`Surface`], which sends one operation and
//! returns its [`Reply`], and calls [`run_case`] on every case that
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
//! - `grants`, optional, lists what the deployment grants the caller's role
//!   before the case runs: `erasure` (EXECUTE on the four Erasures) and
//!   `kind_registration` (EXECUTE on Kind registration and the merge-rule
//!   setter). The migrations grant neither to anyone (ADR-0009), so a case
//!   that leaves it out runs as a caller that can do neither.
//!
//! # The scripted model
//!
//! Every runner's Pipeline answers its model calls with the rules of
//! [`script`]: a name in square brackets in an Episode is a Node, and the
//! first Node mentioned gets an Edge to each of the others. So a case can
//! assert on the graph an Episode writes, and every surface writes the same
//! one. A surface that reaches its model over HTTP, such as a binding, is
//! given [`endpoint::ScriptedEndpoint`], a fake chat endpoint that answers
//! with the same rules.
//!
//! # The surface report
//!
//! Running a case reports, for each step, the Surface that ran it and whether
//! it ran as setup, so that no report credits a Surface with work another one
//! did. [`run_case`] returns one [`Ran`] per step, in step order, and a
//! failure message names the failing step's. A runner in another language
//! writes the same report as JSON, such as
//! `[{"surfaces": ["python"], "setup": false}]`.
//!
//! - A runner reports its own Surface for a step it runs there.
//! - A runner that hands a step to another Surface names that one and labels
//!   the step as setup. Over MCP, a step whose operation is not a tool, such
//!   as Kind registration or a queue call, runs over the HTTP API as setup.
//!   It still has to match `expect`, so that the case can go on, but it is
//!   never an MCP pass.
//! - `context` over MCP names both MCP and HTTP: the runner compares MCP's
//!   text with the HTTP answer, and gives the case the HTTP rows.
//! - A step the runner answers itself, such as `rotate_keys`, names no
//!   Surface and is setup.
//!
//! A new optional field on a case or a step is not a change of format: a
//! runner that does not know it fails the case it appears in, and the files
//! of other cases still run.
//!
//! # Tenant isolation under concurrency
//!
//! The cases run one caller at a time. [`isolation`] describes a run of
//! many callers in many Tenants at once, which every runner also makes, and
//! [`isolation::run_isolation`] runs it on any [`Surface`].
//!
//! # Token cases
//!
//! `cases/tokens/` holds the cases for a surface that verifies a JWT: the
//! server, MCP and the Rust runner, which sends every call through
//! `gnomon::auth::Verifier`. The bindings take claims that the application
//! has verified, so their runners read `cases/` only, which [`load_cases`]
//! does not descend from, and [`tokens_dir`] names the other directory.
//!
//! A step in a token case may name the token it authenticates with in
//! `token`, and a runner mints it from a test issuer of its own, whose key
//! the deployment's configuration trusts. The kinds are:
//!
//! - `valid`, the default for a user operation: signed by the issuer's
//!   current key, for the case's Tenant and Scopes, for the audience of the
//!   API routes.
//! - `expired`: valid, but `exp` was an hour ago.
//! - `wrong_audience`: valid, but for an audience that no route accepts.
//! - `unknown_issuer`: valid, but its `iss` is not a configured issuer.
//! - `alg_none`: the claims of a valid token, with `alg: none` and no
//!   signature.
//! - `signed_with_public_key`: the claims of a valid token, with `alg:
//!   HS256` and the issuer's public key as the shared secret.
//! - `retired_key` and `rotated_key`: valid, signed by the issuer's first
//!   key and by its second. The issuer publishes the first until the case's
//!   `rotate_keys` step, and the second after it.
//! - `user_with_worker_role`: valid, but its `role` is `gnomon_worker`.
//!
//! The runner's deployment also trusts a worker issuer (ADR-0018): an
//! Ed25519 key of its own, a `typ` and an audience no user issuer has. Its
//! tokens are for the queue routes, `run_queue`, and the kinds are:
//!
//! - `worker`: signed by the worker key, with the worker `typ`, for the
//!   case's Tenant and its first Scope, the role `gnomon_worker`, and an
//!   `exp` 15 minutes ahead.
//! - `worker_expired`: `exp` was an hour ago.
//! - `worker_too_long`: `exp` is a day ahead, longer than a worker token
//!   may last.
//! - `worker_without_role`: its `role` is `authenticated`.
//! - `worker_without_tenant`: it carries no Tenant.
//! - `worker_wrong_type`: its `typ` is `JWT`.
//! - `worker_signed_by_user_key`: the claims of a `worker` token, signed by
//!   the user issuer's current key.
//!
//! A runner sends a queue operation ([`QUEUE_OPERATIONS`]: `run_queue` and
//! `count_due`) to its queue route and every other operation to its user
//! route, so a token of the other set is refused. A step that names no
//! token authenticates with `worker` on a queue operation and `valid` on
//! any other ([`default_token`]), so a case in `cases/` runs the queue as a
//! worker of its Tenant and first Scope.
//!
//! The operation `rotate_keys` is not a gnomon operation. The runner
//! answers it itself by changing which key its test issuer publishes, and
//! returns `{"ok": {}}`.
//!
//! A refused token is the error code `unauthenticated`, and a Tenant that the
//! token does not carry is `tenant_mismatch`. The refusal comes before the
//! request is read, so a step that expects a token to be accepted, with no
//! database in reach, can send a request that is then refused for its own
//! reason, and expect `invalid_request`.

#![forbid(unsafe_code)]

pub mod endpoint;
pub mod isolation;
pub mod script;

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
    /// What the deployment grants the caller's role before the case:
    /// [`GRANT_ERASURE`] and [`GRANT_KIND_REGISTRATION`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub grants: Vec<String>,
    pub steps: Vec<Step>,
}

/// The grant of EXECUTE on the four Erasures, in a case's `grants`.
pub const GRANT_ERASURE: &str = "erasure";

/// The grant of EXECUTE on Kind registration and the merge-rule setter, in a
/// case's `grants`.
pub const GRANT_KIND_REGISTRATION: &str = "kind_registration";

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
    /// The kind of token the step authenticates with, in a token case. Left
    /// out, it is `valid`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub token: Option<String>,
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

/// One of the ways to reach the Operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SurfaceName {
    Rust,
    Http,
    Mcp,
    Python,
    Node,
}

impl std::fmt::Display for SurfaceName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            SurfaceName::Rust => "Rust",
            SurfaceName::Http => "HTTP",
            SurfaceName::Mcp => "MCP",
            SurfaceName::Python => "Python",
            SurfaceName::Node => "Node",
        })
    }
}

/// Which Surfaces ran one step, and whether it ran as setup.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ran {
    /// Every Surface the step's call was sent to. Empty when the runner
    /// answered it itself.
    pub surfaces: Vec<SurfaceName>,
    /// The step ran only so that the case can go on, not on the Surface
    /// under test, and is not a pass for that Surface.
    pub setup: bool,
}

impl Ran {
    /// A step the runner's own Surface ran.
    pub fn on(surface: SurfaceName) -> Ran {
        Ran {
            surfaces: vec![surface],
            setup: false,
        }
    }

    /// A step the runner answered itself, with no Surface, such as
    /// `rotate_keys`.
    pub fn by_the_runner() -> Ran {
        Ran {
            surfaces: Vec::new(),
            setup: true,
        }
    }

    /// A step the runner handed to `surface`, to set up the case.
    pub fn setup_on(surface: SurfaceName) -> Ran {
        Ran {
            surfaces: vec![surface],
            setup: true,
        }
    }
}

/// As a failure message says it, after "step 2 (context)".
impl std::fmt::Display for Ran {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("on ")?;
        if self.surfaces.is_empty() {
            f.write_str("no Surface")?;
        }
        for (i, surface) in self.surfaces.iter().enumerate() {
            if i > 0 {
                f.write_str(" and ")?;
            }
            write!(f, "{surface}")?;
        }
        if self.setup {
            f.write_str(" as setup")?;
        }
        Ok(())
    }
}

/// What came back for one call, and which Surfaces ran it.
#[derive(Debug, Clone, PartialEq)]
pub struct Reply {
    pub outcome: Outcome,
    pub ran: Ran,
}

impl Outcome {
    /// This outcome, of a call the runner's own Surface ran.
    pub fn on(self, surface: SurfaceName) -> Reply {
        Reply {
            outcome: self,
            ran: Ran::on(surface),
        }
    }
}

/// The caller a surface runs a case's steps as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Caller {
    /// The Tenant made for the case, as a UUID string.
    pub tenant: String,
    pub scopes: Vec<String>,
    /// The kind of token this call authenticates with, from the step's
    /// `token`. `None` is [`default_token`] of the operation.
    pub token: Option<String>,
}

/// The queue operations, whose routes take a worker token (ADR-0018).
pub const QUEUE_OPERATIONS: [&str; 2] = ["run_queue", "count_due"];

/// Whether `operation` is a queue operation, sent to a route that takes a
/// worker token and no user token.
pub fn is_queue_operation(operation: &str) -> bool {
    QUEUE_OPERATIONS.contains(&operation)
}

/// The kind of token a step that names none authenticates with: `worker`
/// for a queue operation, and `valid` for any other.
pub fn default_token(operation: &str) -> &'static str {
    if is_queue_operation(operation) {
        "worker"
    } else {
        "valid"
    }
}

/// A way in to gnomon. A runner for a surface implements this once, and
/// every case replays through it unchanged.
pub trait Surface {
    /// Sends `operation` with `input` as `caller` and returns what came
    /// back, and which Surfaces ran it. A transport failure is a panic: it
    /// is not a result a case can expect.
    fn call(&self, caller: &Caller, operation: &str, input: Value) -> impl Future<Output = Reply>;
}

/// The directory of this crate's cases.
pub fn cases_dir() -> std::path::PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("cases")
}

/// The directory of the token cases, for a surface that verifies a JWT.
pub fn tokens_dir() -> std::path::PathBuf {
    cases_dir().join("tokens")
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
            let file = path
                .file_name()
                .expect("a path read from a directory ends in a file name")
                .to_string_lossy()
                .into_owned();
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

/// Replays one case on `surface`, with a Tenant made for it, and reports who
/// ran each step. The error says which step failed, on which Surfaces and
/// why.
pub async fn run_case(
    surface: &impl Surface,
    case: &Case,
    tenant: &str,
) -> Result<Vec<Ran>, String> {
    let mut bindings = Bindings::default();
    bindings.bind("tenant", Value::String(tenant.to_owned()));
    let mut report = Vec::with_capacity(case.steps.len());
    for (i, step) in case.steps.iter().enumerate() {
        let name = format!("{}: step {} ({})", case.name, i + 1, step.operation);
        let input = bindings
            .substitute(&step.input)
            .map_err(|why| format!("{name} not sent: {why}"))?;
        let caller = Caller {
            tenant: tenant.to_owned(),
            scopes: case.caller.scopes.clone(),
            token: step.token.clone(),
        };
        let Reply { outcome, ran } = surface.call(&caller, &step.operation, input).await;
        let fail = |why: String| format!("{name} {ran}: {why}");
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
        report.push(ran);
    }
    Ok(report)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    use std::cell::RefCell;

    #[test]
    fn a_subset_ignores_what_it_leaves_out_and_checks_what_it_names() {
        let actual = json!({ "a": 1, "b": { "c": [1, 2], "d": null } });
        let check = |expected| subset(&expected, &actual, "");
        assert_eq!(check(json!({ "b": { "c": [1, 2] } })), Ok(()));
        assert_eq!(check(json!({ "b": { "d": null } })), Ok(()));
        let refused = |why: &str| Err(why.to_owned());
        assert_eq!(check(json!({ "a": 2 })), refused("/a: expected 2, got 1"));
        assert_eq!(
            check(json!({ "b": { "c": [1] } })),
            refused("/b/c: expected 1 items, got 2")
        );
        assert_eq!(
            check(json!({ "z": 1 })),
            refused("/z: missing from the result")
        );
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
        assert_eq!(
            b.substitute(&json!("${nope}")),
            Err("no value is bound to ${nope}".to_owned())
        );
    }

    /// Answers each call from a queue and keeps what it was sent.
    struct Fake {
        replies: RefCell<Vec<Outcome>>,
        sent: RefCell<Vec<(String, Value)>>,
    }

    impl Surface for Fake {
        async fn call(&self, _: &Caller, operation: &str, input: Value) -> Reply {
            self.sent.borrow_mut().push((operation.to_owned(), input));
            // Operation `two` is one this Surface cannot run.
            let ran = if operation == "two" {
                Ran::setup_on(SurfaceName::Http)
            } else {
                Ran::on(SurfaceName::Mcp)
            };
            let outcome = self.replies.borrow_mut().remove(0);
            Reply { outcome, ran }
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
        let ran = block_on(run_case(&fake, &case(), "T")).unwrap();
        assert_eq!(
            serde_json::to_value(ran).unwrap(),
            json!([
                { "surfaces": ["mcp"], "setup": false },
                { "surfaces": ["http"], "setup": true },
            ])
        );
        assert_eq!(
            *fake.sent.borrow(),
            [
                ("one".to_owned(), json!({ "t": "T" })),
                ("two".to_owned(), json!({ "id": "x" })),
            ]
        );
    }

    /// Keeps the token kind each call was made with.
    struct Tokens(RefCell<Vec<Option<String>>>);

    impl Surface for Tokens {
        async fn call(&self, caller: &Caller, _: &str, _: Value) -> Reply {
            self.0.borrow_mut().push(caller.token.clone());
            Outcome::Ok(json!({})).on(SurfaceName::Rust)
        }
    }

    #[test]
    fn a_step_names_the_token_its_call_is_made_with() {
        let case: Case = serde_json::from_value(json!({
            "name": "c",
            "caller": { "scopes": [] },
            "steps": [
                { "operation": "a", "input": {}, "expect": { "ok": {} } },
                { "operation": "b", "token": "expired", "input": {}, "expect": { "ok": {} } }
            ]
        }))
        .unwrap();
        let surface = Tokens(RefCell::default());
        block_on(run_case(&surface, &case, "T")).unwrap();
        assert_eq!(*surface.0.borrow(), [None, Some("expired".to_owned())]);
    }

    #[test]
    fn the_token_cases_are_a_directory_of_their_own_that_the_cases_loader_skips() {
        let plain = load_cases(&cases_dir()).unwrap();
        let tokens = load_cases(&tokens_dir()).unwrap();
        assert!(!tokens.is_empty());
        for (file, _) in &tokens {
            assert!(plain.iter().all(|(other, _)| other != file), "{file}");
        }
        for (_, case) in &plain {
            assert!(
                case.steps.iter().all(|s| s.token.is_none()),
                "{}: a case that names a token belongs in cases/tokens",
                case.name
            );
        }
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
        assert_eq!(
            err,
            "c: step 2 (two) on HTTP as setup: expected the error boom, got other"
        );
    }

    #[test]
    fn a_failure_names_every_surface_that_ran_the_step() {
        /// Sends every step over two Surfaces.
        struct Both;

        impl Surface for Both {
            async fn call(&self, _: &Caller, _: &str, _: Value) -> Reply {
                Reply {
                    outcome: Outcome::Error("other".into()),
                    ran: Ran {
                        surfaces: vec![SurfaceName::Mcp, SurfaceName::Http],
                        setup: false,
                    },
                }
            }
        }

        let err = block_on(run_case(&Both, &case(), "T")).unwrap_err();
        assert_eq!(
            err,
            "c: step 1 (one) on MCP and HTTP: expected a result, got the error other"
        );
    }

    #[test]
    fn a_failure_says_when_no_surface_ran_the_step() {
        /// Answers every step itself.
        struct Itself;

        impl Surface for Itself {
            async fn call(&self, _: &Caller, _: &str, _: Value) -> Reply {
                Reply {
                    outcome: Outcome::Error("other".into()),
                    ran: Ran::by_the_runner(),
                }
            }
        }

        let err = block_on(run_case(&Itself, &case(), "T")).unwrap_err();
        assert_eq!(
            err,
            "c: step 1 (one) on no Surface as setup: expected a result, got the error other"
        );
    }

    #[test]
    fn every_surface_has_the_name_the_glossary_gives_it() {
        use SurfaceName::{Http, Mcp, Node, Python, Rust};
        let names: Vec<_> = [Rust, Http, Mcp, Python, Node]
            .map(|s| (s.to_string(), serde_json::to_value(s).unwrap()))
            .into();
        let named = |shown: &str, written: &str| (shown.to_owned(), json!(written));
        assert_eq!(
            names,
            [
                named("Rust", "rust"),
                named("HTTP", "http"),
                named("MCP", "mcp"),
                named("Python", "python"),
                named("Node", "node"),
            ]
        );
    }
}
