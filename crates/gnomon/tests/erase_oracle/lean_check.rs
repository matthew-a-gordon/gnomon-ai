//! Temporary (#367): the Rust model of `crates/gnomon-model` and the Lean
//! executable give identical output for the extended cases of the Erasure
//! property test, with their Erasures. #368 deletes this file, with its `mod`
//! lines in `erase_oracle.rs`, together with `lean/`.
//!
//! It needs the oracle executable, `GNOMON_LEAN_ORACLE` or else the one
//! `lake build` in `lean/` writes, and fails without it.
//! `GNOMON_LEAN_CHECK_CASES` sets its number of cases, by default [`CASES`].
//! nextest ends a test of this binary after 8 minutes, so run a long search
//! with `cargo test`, and `PROPTEST_RNG_SEED` for a run that can be repeated.

use super::{Case, EDGES, Erasure, LAST_DAY, NODE_SCOPES, Tx, Write, extended_case, oracle};
use gnomon_model::{Outcome, Property, Read};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use serde_json::{Map, Value, json};
use std::io::Write as _;
use std::path::PathBuf;
use std::process::{Command, Stdio};

/// The cases it takes by default, about as long as the other tests of the
/// binary.
const CASES: u32 = 2_000;

/// The oracle executable: `GNOMON_LEAN_ORACLE`, else the one `lake build`
/// writes in `lean/`.
fn exe() -> PathBuf {
    std::env::var_os("GNOMON_LEAN_ORACLE").map_or_else(
        || {
            PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                .join("../../lean/.lake/build/bin/gnomon-oracle")
        },
        PathBuf::from,
    )
}

/// A write as Lean takes it: an Alias is its token `x`, where the Store takes
/// `["x"]`.
fn write(w: &Write) -> Value {
    let mut values = w.values();
    if let Some(Value::Array(tokens)) = values.get_mut("aliases") {
        let token = tokens.remove(0);
        values.insert("aliases".into(), token);
    }
    json!({ "node": w.node, "episode": w.episode, "from": w.from, "to": w.to,
            "values": values })
}

/// The case as Lean takes it, the contract of `lean/GnomonModel/Json.lean`.
fn input(case: &Case) -> Value {
    json!({
        "ranked": case.ranked,
        "episodes": case.episodes.iter().map(|e| json!({
            "scope": e.scope, "reference": e.reference_day, "authority": e.authority,
        })).collect::<Vec<_>>(),
        "node_scopes": NODE_SCOPES,
        "edges": EDGES.iter().map(|e| json!({
            "scope": e.scope, "source": e.source, "target": e.target,
        })).collect::<Vec<_>>(),
        "sequence": case.sequence.iter().map(|tx| match tx {
            Tx::Writes(ws) => json!({ "writes": ws.iter().map(write).collect::<Vec<_>>() }),
            Tx::EndOfValidity { node, episode, at } => json!({
                "end_validity": { "node": node, "episode": episode, "at": at },
            }),
            Tx::EpisodeRetraction(e) => json!({ "retract_episode": e }),
        }).collect::<Vec<_>>(),
        "erasures": case.erasures.iter().map(|e| match e {
            Erasure::Episode(n) => json!({ "episode": n }),
            Erasure::Node(n) => json!({ "node": n }),
            Erasure::Edge(n) => json!({ "edge": n }),
            Erasure::Scope(n) => json!({ "scope": n }),
        }).collect::<Vec<_>>(),
        "days": LAST_DAY,
    })
}

/// What the Lean executable writes for the case.
fn lean_output(case: &Case) -> Value {
    let exe = exe();
    let input = input(case).to_string();
    let mut child = Command::new(&exe)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap_or_else(|e| {
            panic!(
                "the Lean oracle {} could not start ({:?}). Build it with `lake build` in lean/",
                exe.display(),
                e.kind()
            )
        });
    child
        .stdin
        .take()
        .unwrap()
        .write_all(input.as_bytes())
        .unwrap();
    let out = child.wait_with_output().unwrap();
    assert!(
        out.status.success(),
        "the Lean oracle failed on {input}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    serde_json::from_slice(&out.stdout).unwrap()
}

/// A read of the Rust model as Lean writes one: `null` where there is none.
fn read(r: &Read) -> Value {
    if r.is_empty() {
        return Value::Null;
    }
    let values: Map<String, Value> = r
        .iter()
        .map(|&(p, v)| {
            let key = match p {
                Property::Name => "name",
                Property::Aliases => "aliases",
            };
            (key.to_string(), json!(v))
        })
        .collect();
    Value::Object(values)
}

/// What the Rust model gives for the case, in the shape Lean writes.
fn rust_output(case: &Case) -> Value {
    let Outcome { accepted, steps } = oracle::outcome(case);
    let steps: Vec<Value> = steps
        .iter()
        .map(|s| {
            let reads: Vec<Vec<Vec<Value>>> = s
                .reads
                .iter()
                .map(|k| k.iter().map(|n| n.iter().map(read).collect()).collect())
                .collect();
            json!({ "edges": s.edges, "reads": reads })
        })
        .collect();
    json!({ "accepted": accepted, "steps": steps })
}

#[test]
fn the_rust_model_gives_what_the_lean_model_gives() {
    let cases = std::env::var("GNOMON_LEAN_CHECK_CASES")
        .ok()
        .map_or(CASES, |v| {
            v.parse()
                .unwrap_or_else(|_| panic!("GNOMON_LEAN_CHECK_CASES is not a whole number: {v}"))
        });
    let mut runner = TestRunner::new(Config {
        cases,
        // The generator drops a write that states nothing, and proptest's
        // limit on such drops does not grow with `cases`.
        max_local_rejects: cases.saturating_mul(4).max(65_536),
        failure_persistence: None,
        ..Config::default()
    });
    let compared = std::cell::Cell::new(0u32);
    let result = runner.run(&extended_case(), |case| {
        prop_assert_eq!(rust_output(&case), lean_output(&case));
        compared.set(compared.get() + 1);
        Ok(())
    });
    if let Err(e) = result {
        panic!("{e}");
    }
    println!("{} cases, 0 differences", compared.get());
}
