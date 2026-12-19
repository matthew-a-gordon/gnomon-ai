//! The grading code of the eval set (#47), and the hand-labelled cases it
//! grades. It needs no network, no key and no Docker. The live run is
//! `tests/prompt_set.rs`, behind the `prompt-set` feature.

#[path = "prompt_set/grade.rs"]
mod grade;

use grade::{
    Bound, ContradictionRecord, Record, RelationRecord, ResolutionRecord, ValidTimeRecord,
};

fn bound(at: &str, precision: &str) -> Option<Bound> {
    Some(Bound {
        at: at.into(),
        precision: precision.into(),
    })
}

fn vt(
    from: Option<Bound>,
    to: Option<Bound>,
    got_from: Option<Bound>,
    got_to: Option<Bound>,
) -> ValidTimeRecord {
    ValidTimeRecord {
        id: "c".into(),
        expected_from: from,
        expected_to: to,
        actual_from: got_from,
        actual_to: got_to,
        edge_found: true,
    }
}

#[test]
fn an_exact_bound_scores_for_both_the_instant_and_the_precision() {
    let r = vt(
        bound("2024-03-01T00:00:00Z", "month"),
        None,
        bound("2024-03-01T00:00:00Z", "month"),
        None,
    );
    let s = grade::score_valid_time(&[r]);
    assert_eq!((s.bounds_ok, s.bounds), (2, 2));
    assert_eq!((s.precisions_ok, s.precisions), (2, 2));
}

#[test]
fn the_right_instant_at_the_wrong_precision_scores_for_the_instant_only() {
    let r = vt(
        bound("2024-03-01T00:00:00Z", "month"),
        None,
        bound("2024-03-01T00:00:00Z", "day"),
        None,
    );
    let s = grade::score_valid_time(&[r]);
    assert_eq!(s.bounds_ok, 2);
    assert_eq!(s.precisions_ok, 1);
}

#[test]
fn a_bound_the_model_dated_when_the_label_says_unknown_is_wrong() {
    let r = vt(None, None, bound("2024-03-01T00:00:00Z", "month"), None);
    let s = grade::score_valid_time(&[r]);
    assert_eq!(s.bounds_ok, 1);
    assert_eq!(s.bounds, 2);
}

#[test]
fn an_episode_that_wrote_no_edge_fails_both_bounds() {
    let mut r = vt(bound("2024-03-01T00:00:00Z", "month"), None, None, None);
    r.edge_found = false;
    let s = grade::score_valid_time(&[r]);
    assert_eq!(s.bounds_ok, 0);
    assert_eq!(s.bounds, 2);
    assert_eq!(s.edges_missing, 1);
}

fn res(id: &str, expected: &str, actual: &str) -> ResolutionRecord {
    ResolutionRecord {
        id: id.into(),
        expected: expected.into(),
        actual: actual.into(),
        judged: true,
    }
}

#[test]
fn a_wrong_split_the_model_never_saw_is_counted_as_a_candidate_miss() {
    let mut unseen = res("a", "n1", "new");
    unseen.judged = false;
    let s = grade::score_resolution(&[unseen, res("b", "n1", "new"), res("c", "n1", "n1")]);
    assert_eq!(s.wrong_splits, 2);
    assert_eq!(s.wrong_splits_without_judgement, 1);
}

#[test]
fn resolution_counts_wrong_merges_and_wrong_splits_apart() {
    let s = grade::score_resolution(&[
        res("a", "n1", "n1"),
        res("b", "new", "new"),
        res("c", "new", "n1"),
        res("d", "n2", "n1"),
        res("e", "n1", "new"),
    ]);
    assert_eq!((s.correct, s.total), (2, 5));
    assert_eq!(s.wrong_merges, 2);
    assert_eq!(s.wrong_splits, 1);
}

fn con(id: &str, expected: &str, actual: &str, effect_ok: bool) -> ContradictionRecord {
    ContradictionRecord {
        id: id.into(),
        expected_label: expected.into(),
        actual_label: actual.into(),
        effect_ok,
    }
}

#[test]
fn contradiction_scores_labels_and_effects_separately() {
    let s = grade::score_contradiction(&[
        con("a", "unrelated", "unrelated", true),
        con("b", "contradicts_and_ended", "contradicts_and_wrong", false),
        con("c", "contradicts_and_ended", "contradicts_and_ended", false),
    ]);
    assert_eq!((s.labels_ok, s.total), (2, 3));
    assert_eq!(s.effects_ok, 1);
}

fn rel(expected: &str, actual: &str, effect_ok: bool) -> RelationRecord {
    RelationRecord {
        id: "c".into(),
        expected: expected.into(),
        actual: actual.into(),
        effect_ok,
    }
}

#[test]
fn a_wrong_repeat_and_a_wrong_split_of_a_relation_are_counted_apart() {
    let s = grade::score_relation(&[
        rel("repeat", "repeat", true),
        rel("new", "new", false),
        rel("new", "repeat", true),
        rel("repeat", "new", false),
        rel("repeat", "none", false),
    ]);
    assert_eq!((s.correct, s.total), (2, 5));
    assert_eq!(s.wrong_repeats, 1);
    assert_eq!(s.wrong_splits, 1);
    assert_eq!(s.effects_ok, 2);
}

#[test]
fn a_run_passes_only_when_every_threshold_is_met() {
    let t = grade::Thresholds {
        bounds: 0.9,
        precisions: 0.9,
        resolution: 0.9,
        max_wrong_merge_rate: 0.1,
        contradiction: 0.8,
        effects: 0.8,
        relation: 0.8,
        max_wrong_repeat_rate: 0.1,
        relation_effects: 0.8,
    };
    let good = vec![
        Record::ValidTime(vt(None, None, None, None)),
        Record::Resolution(res("a", "n1", "n1")),
        Record::Contradiction(con("a", "unrelated", "unrelated", true)),
        Record::Relation(rel("repeat", "repeat", true)),
    ];
    let verdict = grade::verdict(&good, &t);
    assert!(verdict.iter().all(|v| v.met), "{verdict:?}");

    let mut bad = good.clone();
    bad.push(Record::Resolution(res("b", "new", "n1")));
    let verdict = grade::verdict(&bad, &t);
    assert!(
        verdict
            .iter()
            .any(|v| v.name == "wrong_merge_rate" && !v.met)
    );

    let mut bad = good.clone();
    bad.push(Record::Relation(rel("new", "repeat", true)));
    let verdict = grade::verdict(&bad, &t);
    assert!(
        verdict
            .iter()
            .any(|v| v.name == "wrong_repeat_rate" && !v.met)
    );
}

#[test]
fn records_round_trip_through_a_jsonl_line() {
    let r = Record::Resolution(res("a", "n1", "new"));
    let line = grade::to_line(&r);
    assert!(!line.contains('\n'));
    assert_eq!(grade::from_line(&line).unwrap(), r);
}

#[test]
fn the_case_files_are_well_formed() {
    let c = grade::load_cases();
    assert!(c.valid_time.len() >= 20, "{}", c.valid_time.len());
    assert!(c.resolution.len() >= 20, "{}", c.resolution.len());
    assert!(c.contradiction.len() >= 20, "{}", c.contradiction.len());
    assert!(c.relation.len() >= 20, "{}", c.relation.len());
    let mut ids: Vec<&str> = c
        .valid_time
        .iter()
        .map(|c| c.id.as_str())
        .chain(c.resolution.iter().map(|c| c.id.as_str()))
        .chain(c.contradiction.iter().map(|c| c.id.as_str()))
        .chain(c.relation.iter().map(|c| c.id.as_str()))
        .collect();
    let n = ids.len();
    ids.sort();
    ids.dedup();
    assert_eq!(ids.len(), n, "case ids repeat");
    for case in &c.resolution {
        assert!(
            case.expected == "new" || case.seeded.iter().any(|s| s.key == case.expected),
            "{}",
            case.id
        );
    }
    for case in &c.contradiction {
        assert!(
            grade::LABELS.contains(&case.expected_label.as_str()),
            "{}",
            case.id
        );
    }
    for case in &c.relation {
        assert!(
            ["repeat", "new"].contains(&case.expected.as_str()),
            "{}",
            case.id
        );
        // The case tests the model's judgement, not the code's match.
        let verb = format!(" {} ", case.seeded.verb);
        assert!(!case.text.contains(&verb), "{}", case.id);
    }
}
