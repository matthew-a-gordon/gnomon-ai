//! The eval set's cases, records and grading (#47). Nothing here calls a
//! model or the Store, so `tests/prompt_set_grading.rs` tests it offline.
//!
//! A live run writes one [`Record`] per case as a JSON line. [`verdict`]
//! scores a set of records against [`Thresholds`].

// Each test binary that includes this file uses part of it.
#![allow(dead_code)]
#![allow(clippy::unwrap_used)]

use serde::{Deserialize, Serialize};

/// The labels the contradiction call may give, and `none` for a case where
/// the call was never made, and `same` for an Edge the code matched itself.
pub const LABELS: [&str; 6] = [
    "same",
    "contradicts_and_ended",
    "contradicts_and_wrong",
    "retracted_by_source",
    "unrelated",
    "none",
];

/// A Valid-time bound: the start of its period in UTC, and its precision.
/// An unknown bound is `None` where one is held.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Bound {
    pub at: String,
    pub precision: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ValidTimeRecord {
    pub id: String,
    pub expected_from: Option<Bound>,
    pub expected_to: Option<Bound>,
    pub actual_from: Option<Bound>,
    pub actual_to: Option<Bound>,
    /// Whether the Episode wrote the Edge at all.
    pub edge_found: bool,
}

/// `expected` and `actual` are a seeded Node's key, or `new`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResolutionRecord {
    pub id: String,
    pub expected: String,
    pub actual: String,
    /// Whether the batched judgement call ran. When it did not, Resolution
    /// found no candidate, or the name matched exactly.
    #[serde(default)]
    pub judged: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContradictionRecord {
    pub id: String,
    pub expected_label: String,
    pub actual_label: String,
    /// Whether the Edges hold as the case says after the call.
    pub effect_ok: bool,
}

/// `expected` and `actual` are `repeat`, the statement was cited on the
/// seeded root Edge and on no other, or `new`, it wrote another Edge.
/// `actual` is `none` when it wrote no Edge.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RelationRecord {
    pub id: String,
    pub expected: String,
    pub actual: String,
    /// Whether the seeded Edge holds as the case says after the call.
    pub effect_ok: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "section", rename_all = "snake_case")]
pub enum Record {
    ValidTime(ValidTimeRecord),
    Resolution(ResolutionRecord),
    Contradiction(ContradictionRecord),
    Relation(RelationRecord),
}

impl Record {
    pub fn id(&self) -> &str {
        match self {
            Record::ValidTime(r) => &r.id,
            Record::Resolution(r) => &r.id,
            Record::Contradiction(r) => &r.id,
            Record::Relation(r) => &r.id,
        }
    }
}

pub fn to_line(record: &Record) -> String {
    serde_json::to_string(record).expect("a record serialises")
}

pub fn from_line(line: &str) -> Result<Record, serde_json::Error> {
    serde_json::from_str(line)
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ValidTimeScore {
    /// Bounds checked: two for each case.
    pub bounds: usize,
    /// Bounds whose instant is right, or that are unknown when they should be.
    pub bounds_ok: usize,
    /// Bounds checked for precision: two for each case.
    pub precisions: usize,
    /// Bounds whose precision is right. An unknown bound has no precision, so
    /// it is right when the label has none.
    pub precisions_ok: usize,
    pub edges_missing: usize,
}

pub fn score_valid_time(records: &[ValidTimeRecord]) -> ValidTimeScore {
    let mut s = ValidTimeScore::default();
    for r in records {
        if !r.edge_found {
            s.edges_missing += 1;
        }
        for (expected, actual) in [
            (&r.expected_from, &r.actual_from),
            (&r.expected_to, &r.actual_to),
        ] {
            s.bounds += 1;
            s.precisions += 1;
            if !r.edge_found {
                continue;
            }
            if expected.as_ref().map(|b| &b.at) == actual.as_ref().map(|b| &b.at) {
                s.bounds_ok += 1;
            }
            if expected.as_ref().map(|b| &b.precision) == actual.as_ref().map(|b| &b.precision) {
                s.precisions_ok += 1;
            }
        }
    }
    s
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ResolutionScore {
    pub total: usize,
    pub correct: usize,
    /// The mention went to a Node that is not the right one: a Node when it
    /// should be new, or another Node.
    pub wrong_merges: usize,
    /// The mention made a new Node when an existing one was right.
    pub wrong_splits: usize,
    /// The wrong splits that no judgement call saw: the right Node was not
    /// among the candidates.
    pub wrong_splits_without_judgement: usize,
}

pub fn score_resolution(records: &[ResolutionRecord]) -> ResolutionScore {
    let mut s = ResolutionScore::default();
    for r in records {
        s.total += 1;
        if r.expected == r.actual {
            s.correct += 1;
        } else if r.actual == "new" {
            s.wrong_splits += 1;
            if !r.judged {
                s.wrong_splits_without_judgement += 1;
            }
        } else {
            s.wrong_merges += 1;
        }
    }
    s
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct ContradictionScore {
    pub total: usize,
    pub labels_ok: usize,
    pub effects_ok: usize,
}

pub fn score_contradiction(records: &[ContradictionRecord]) -> ContradictionScore {
    ContradictionScore {
        total: records.len(),
        labels_ok: records
            .iter()
            .filter(|r| r.expected_label == r.actual_label)
            .count(),
        effects_ok: records.iter().filter(|r| r.effect_ok).count(),
    }
}

#[derive(Debug, Default, PartialEq, Eq)]
pub struct RelationScore {
    pub total: usize,
    pub correct: usize,
    /// A new relation cited as a repeat, which loses what it said.
    pub wrong_repeats: usize,
    /// A repeat that made a second Edge.
    pub wrong_splits: usize,
    pub effects_ok: usize,
}

pub fn score_relation(records: &[RelationRecord]) -> RelationScore {
    let count =
        |wanted: &dyn Fn(&RelationRecord) -> bool| records.iter().filter(|r| wanted(r)).count();
    RelationScore {
        total: records.len(),
        correct: count(&|r| r.expected == r.actual),
        wrong_repeats: count(&|r| r.expected == "new" && r.actual == "repeat"),
        wrong_splits: count(&|r| r.expected == "repeat" && r.actual == "new"),
        effects_ok: count(&|r| r.effect_ok),
    }
}

/// The least rate each score may have, and the most wrong merges.
#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct Thresholds {
    pub bounds: f64,
    pub precisions: f64,
    pub resolution: f64,
    pub max_wrong_merge_rate: f64,
    pub contradiction: f64,
    pub effects: f64,
    pub relation: f64,
    pub max_wrong_repeat_rate: f64,
    pub relation_effects: f64,
}

/// The thresholds #47 sets, and those of the relation section (#434).
pub const THRESHOLDS: Thresholds = Thresholds {
    bounds: 0.90,
    precisions: 0.90,
    resolution: 0.90,
    max_wrong_merge_rate: 0.05,
    contradiction: 0.85,
    effects: 0.85,
    relation: 0.90,
    max_wrong_repeat_rate: 0.05,
    relation_effects: 0.85,
};

#[derive(Debug, PartialEq)]
pub struct Verdict {
    pub name: &'static str,
    pub value: f64,
    pub threshold: f64,
    /// Whether a higher value is better. A rate of wrong merges is better low.
    pub at_least: bool,
    pub met: bool,
    /// How many cases the value is over. A section with none has no verdict.
    pub n: usize,
}

fn rate(ok: usize, n: usize) -> f64 {
    if n == 0 { 0.0 } else { ok as f64 / n as f64 }
}

/// One verdict for each threshold. A section with no records is not met.
pub fn verdict(records: &[Record], t: &Thresholds) -> Vec<Verdict> {
    let vt: Vec<_> = records
        .iter()
        .filter_map(|r| match r {
            Record::ValidTime(r) => Some(r.clone()),
            _ => None,
        })
        .collect();
    let res: Vec<_> = records
        .iter()
        .filter_map(|r| match r {
            Record::Resolution(r) => Some(r.clone()),
            _ => None,
        })
        .collect();
    let con: Vec<_> = records
        .iter()
        .filter_map(|r| match r {
            Record::Contradiction(r) => Some(r.clone()),
            _ => None,
        })
        .collect();
    let rel: Vec<_> = records
        .iter()
        .filter_map(|r| match r {
            Record::Relation(r) => Some(r.clone()),
            _ => None,
        })
        .collect();
    let v = score_valid_time(&vt);
    let r = score_resolution(&res);
    let c = score_contradiction(&con);
    let mut out = Vec::new();
    let mut push = |name, value: f64, threshold: f64, at_least: bool, n: usize| {
        let met = n > 0
            && if at_least {
                value >= threshold
            } else {
                value <= threshold
            };
        out.push(Verdict {
            name,
            value,
            threshold,
            at_least,
            met,
            n,
        });
    };
    push(
        "valid_time_bounds",
        rate(v.bounds_ok, v.bounds),
        t.bounds,
        true,
        vt.len(),
    );
    push(
        "valid_time_precisions",
        rate(v.precisions_ok, v.precisions),
        t.precisions,
        true,
        vt.len(),
    );
    push(
        "resolution_accuracy",
        rate(r.correct, r.total),
        t.resolution,
        true,
        res.len(),
    );
    push(
        "wrong_merge_rate",
        rate(r.wrong_merges, r.total),
        t.max_wrong_merge_rate,
        false,
        res.len(),
    );
    push(
        "contradiction_labels",
        rate(c.labels_ok, c.total),
        t.contradiction,
        true,
        con.len(),
    );
    push(
        "contradiction_effects",
        rate(c.effects_ok, c.total),
        t.effects,
        true,
        con.len(),
    );
    let l = score_relation(&rel);
    push(
        "relation_decisions",
        rate(l.correct, l.total),
        t.relation,
        true,
        rel.len(),
    );
    push(
        "wrong_repeat_rate",
        rate(l.wrong_repeats, l.total),
        t.max_wrong_repeat_rate,
        false,
        rel.len(),
    );
    push(
        "relation_effects",
        rate(l.effects_ok, l.total),
        t.relation_effects,
        true,
        rel.len(),
    );
    out
}

// The hand-labelled cases.

#[derive(Debug, Clone, Deserialize)]
pub struct ValidTimeCase {
    pub id: String,
    pub reference_time: String,
    pub text: String,
    pub from: Option<Bound>,
    pub to: Option<Bound>,
}

#[derive(Debug, Clone, Deserialize)]
pub struct Seeded {
    pub key: String,
    pub name: String,
    #[serde(default)]
    pub aliases: Vec<String>,
}

/// `text` says a new person works at the company it names. `expected` is the
/// key of the seeded company it names, or `new`.
#[derive(Debug, Clone, Deserialize)]
pub struct ResolutionCase {
    pub id: String,
    pub reference_time: String,
    pub seeded: Vec<Seeded>,
    pub text: String,
    pub expected: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct SeededEdge {
    /// `works_at` or `lives_in`.
    pub kind: String,
    pub source: String,
    pub target: String,
    pub sentence: String,
    pub from: Option<Bound>,
    pub to: Option<Bound>,
}

/// After the call, the Edge holds at `at`, or does not.
#[derive(Debug, Clone, Deserialize)]
pub struct Probe {
    /// `old` is the seeded Edge. `new` is the Edge the Episode wrote, or the
    /// old one when the Episode stated it again.
    pub edge: String,
    pub at: String,
    pub holds: bool,
}

#[derive(Debug, Clone, Deserialize)]
pub struct ContradictionCase {
    pub id: String,
    pub reference_time: String,
    pub seeded: SeededEdge,
    pub text: String,
    pub expected_label: String,
    pub probes: Vec<Probe>,
    /// Which rule of `contradict.rs` the case tests, if any.
    #[serde(default)]
    pub rule: Option<String>,
}

/// The root Edge a relation case starts from.
#[derive(Debug, Clone, Deserialize)]
pub struct SeededRelation {
    pub source: String,
    pub verb: String,
    pub target: String,
    pub sentence: String,
    pub from: Option<Bound>,
}

/// `text` states a relation between the two Nodes of the seeded Edge.
/// `expected` is `repeat` or `new`.
#[derive(Debug, Clone, Deserialize)]
pub struct RelationCase {
    pub id: String,
    pub reference_time: String,
    pub seeded: SeededRelation,
    pub text: String,
    pub expected: String,
    /// Probes of the seeded Edge, which is `old`.
    pub probes: Vec<Probe>,
}

pub struct Cases {
    pub valid_time: Vec<ValidTimeCase>,
    pub resolution: Vec<ResolutionCase>,
    pub contradiction: Vec<ContradictionCase>,
    pub relation: Vec<RelationCase>,
}

fn read<T: for<'de> Deserialize<'de>>(file: &str) -> Vec<T> {
    let path = format!(
        "{}/tests/prompt_set/cases/{file}",
        env!("CARGO_MANIFEST_DIR")
    );
    let text = std::fs::read_to_string(&path).unwrap_or_else(|e| panic!("{path}: {e}"));
    serde_json::from_str(&text).unwrap_or_else(|e| panic!("{path}: {e}"))
}

pub fn load_cases() -> Cases {
    Cases {
        valid_time: read("valid_time.json"),
        resolution: read("resolution.json"),
        contradiction: read("contradiction.json"),
        relation: read("relation.json"),
    }
}
