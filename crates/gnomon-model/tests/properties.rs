//! The theorems about the merge rules, stated from ADR-0007's wording as
//! property tests of the model. They need no database. A change to what one
//! claims, as against how it is checked, is called out in the pull request
//! body, because a wrong statement can still pass (CODING_STANDARDS.md).
//!
//! "The same Versions" is read point-wise: two histories give the same
//! Versions when every As-of read, at every known-at (after `k` transactions)
//! and every valid-at day, gives the same values.
//!
//! Each property quantifies within a generated case: over its steps of
//! Erasures (before the first and after each), every `k`, every Node and
//! every day from 0 to [`LAST_DAY`], which lies on or beyond every bound the
//! generator states.
//!
//! `GNOMON_MODEL_CASES` sets how many cases each takes, by default [`CASES`].
//! nextest ends a test after 180 s (`.config/nextest.toml`), so run a long
//! search with `cargo test`:
//! `GNOMON_MODEL_CASES=200000 cargo test -p gnomon-model`.

#![allow(clippy::unwrap_used)]

use gnomon_model::*;
use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, TestError, TestRng, TestRunner};

/// The cases each property takes by default.
const CASES: u32 = 5_000;

// ---------------------------------------------------------------------------
// The generator: the shape of `extended_case()` in
// `crates/gnomon/tests/erase_oracle.rs`, with the model aiming the Ends of
// validity. That test also picks how each bound is stated, which the model
// does not see.

/// The Scope of each Node, by index.
const NODE_SCOPES: [usize; 3] = [0, 0, 1];

const SCOPES: usize = 2;

const fn edge(scope: usize, source: usize, target: usize) -> EdgeAt {
    EdgeAt {
        scope,
        source,
        target,
    }
}

const EDGES: [EdgeAt; 3] = [edge(0, 0, 2), edge(1, 2, 1), edge(0, 0, 1)];

/// The last day read. No generated bound is later.
const LAST_DAY: u32 = 32;

/// The share of generated Ends of validity aimed at a Version. The Store
/// refuses the rest.
const AIMED: f64 = 0.8;

#[derive(Debug, Clone)]
struct Generated {
    case: Case,
    /// One of every Episode, and up to three of a Node, an Edge or a Scope.
    erasures: Vec<Erasure>,
}

impl Generated {
    /// What is erased before the first Erasure and after each.
    fn steps(&self) -> Vec<Erased> {
        let mut steps = vec![Erased::default()];
        for &erasure in &self.erasures {
            steps.push(steps.last().unwrap().clone().erase(erasure));
        }
        steps
    }
}

fn case() -> impl Strategy<Value = Generated> {
    (
        any::<bool>(),
        proptest::collection::vec((1..4i64, 0..3i64), 1..3),
        proptest::collection::vec((1..4i64, 0..3i64), 1..3),
    )
        .prop_flat_map(|(ranked, support, billing)| {
            let episodes: Vec<Episode> = support
                .into_iter()
                .map(|t| (0, t))
                .chain(billing.into_iter().map(|t| (1, t)))
                .map(|(scope, (reference, authority))| Episode {
                    scope,
                    reference,
                    authority,
                })
                .collect();
            let n = episodes.len();
            let value = |xs: &'static [&'static str]| {
                prop_oneof![
                    2 => Just(None),
                    1 => Just(Some(None)),
                    4 => proptest::sample::select(xs).prop_map(|s| Some(Some(s))),
                ]
            };
            let in_scope = episodes.clone();
            let write = (
                0..NODE_SCOPES.len(),
                0..2usize,
                proptest::option::weighted(0.8, 1..25i64),
                proptest::option::weighted(0.8, 1..8i64),
                value(&["a", "b", "c"]),
                value(&["x", "y"]),
            )
                .prop_filter_map(
                    "a write states something",
                    move |(node, slot, start, len, name, aliases)| {
                        let values: Vec<_> = [(Property::Name, name), (Property::Aliases, aliases)]
                            .into_iter()
                            .filter_map(|(p, v)| v.map(|v| (p, v)))
                            .collect();
                        if values.is_empty() {
                            return None;
                        }
                        // An Episode of the Node's Scope.
                        let mine: Vec<usize> = (0..in_scope.len())
                            .filter(|&e| in_scope[e].scope == NODE_SCOPES[node])
                            .collect();
                        Some(Write {
                            node,
                            episode: mine[slot % mine.len()],
                            valid: ValidTime {
                                start,
                                stop: len.map(|l| start.unwrap_or(1) + l),
                            },
                            values,
                        })
                    },
                );
            // Every Episode is erased, in some order, among up to three
            // Erasures of a Node, an Edge or a Scope.
            let graph = prop_oneof![
                (0..NODE_SCOPES.len()).prop_map(Erasure::Node),
                (0..EDGES.len()).prop_map(Erasure::Edge),
                (0..SCOPES).prop_map(Erasure::Scope),
            ];
            let erasures = proptest::collection::vec(graph, 0..4).prop_flat_map(move |graph| {
                Just(
                    (0..n)
                        .map(Erasure::Episode)
                        .chain(graph)
                        .collect::<Vec<_>>(),
                )
                .prop_shuffle()
            });
            (
                Just(ranked),
                Just(episodes),
                proptest::collection::vec(proptest::collection::vec(write, 1..4), 1..6),
                erasures,
            )
        })
        .prop_map(|(ranked, episodes, sequence, erasures)| Generated {
            case: Case {
                ranked,
                episodes,
                node_scopes: NODE_SCOPES.to_vec(),
                edges: EDGES.to_vec(),
                sequence: sequence.into_iter().map(Tx::Writes).collect(),
            },
            erasures,
        })
}

/// A statement the extended generator puts among the transactions: an End of
/// validity, aimed or not, with the picks that choose its Node and day and
/// Episode, or an Episode Retraction.
#[derive(Debug, Clone)]
enum Statement {
    EndOfValidity {
        aimed: bool,
        pick: usize,
        episode: usize,
    },
    EpisodeRetraction(usize),
}

/// The cases of [`case`] with one to three Ends of validity and Episode
/// Retractions put among the transactions.
fn extended_case() -> impl Strategy<Value = Generated> {
    case()
        .prop_flat_map(|generated| {
            let n = generated.case.episodes.len();
            let len = generated.case.sequence.len();
            let statement = prop_oneof![
                3 => (1..=len, proptest::bool::weighted(AIMED), any::<(usize, usize)>())
                    .prop_map(|(i, aimed, (pick, episode))| {
                        (i, Statement::EndOfValidity { aimed, pick, episode })
                    }),
                1 => (0..=len, 0..n).prop_map(|(i, e)| (i, Statement::EpisodeRetraction(e))),
            ];
            (Just(generated), proptest::collection::vec(statement, 1..4))
        })
        .prop_map(|(mut generated, mut statements)| {
            // In the order of their places, so that each End of validity is
            // aimed at the sequence before it, statements included.
            statements.sort_by_key(|(i, _)| *i);
            let c = &mut generated.case;
            for (k, (i, statement)) in statements.into_iter().enumerate() {
                let place = i + k;
                let tx = match statement {
                    Statement::EndOfValidity {
                        aimed,
                        pick,
                        episode,
                    } => {
                        let (node, at) = aim(c, place, aimed, pick);
                        let retracted =
                            |e: usize| c.sequence[..place].contains(&Tx::RetractEpisode(e));
                        let mine: Vec<usize> = (0..c.episodes.len())
                            .filter(|&e| c.episodes[e].scope == NODE_SCOPES[node])
                            .collect();
                        let live: Vec<usize> =
                            mine.iter().copied().filter(|&e| !retracted(e)).collect();
                        let cite = if aimed && !live.is_empty() {
                            live
                        } else {
                            mine
                        };
                        Tx::EndValidity {
                            node,
                            episode: cite[episode % cite.len()],
                            at,
                        }
                    }
                    Statement::EpisodeRetraction(e) => Tx::RetractEpisode(e),
                };
                c.sequence.insert(place, tx);
            }
            generated
        })
}

/// The Node and day of an End of validity placed after the first `place`
/// transactions of the case. The Store accepts one of a Node at day `d` only
/// where one Version of it holds at `d - 1` and at `d`. When `aimed` it picks
/// such a Node and day, and otherwise one where none does, both by `pick`.
/// Where there is none of the kind wanted, it takes one of the other.
fn aim(c: &Case, place: usize, aimed: bool, pick: usize) -> (usize, Day) {
    let so_far = Case {
        sequence: c.sequence[..place].to_vec(),
        ..c.clone()
    };
    let s = stored(&so_far);
    let none = Erased::default();
    let (hit, miss): (Vec<_>, Vec<_>) = (0..NODE_SCOPES.len())
        .flat_map(|n| (1..=Day::from(LAST_DAY)).map(move |d| (n, d)))
        .partition(|&(n, d)| {
            let here = read_at(&so_far, &s, &none, place, n, d);
            !here.is_empty() && here == read_at(&so_far, &s, &none, place, n, d - 1)
        });
    let candidates = match (aimed, hit.is_empty(), miss.is_empty()) {
        (true, false, _) | (false, _, true) => hit,
        _ => miss,
    };
    candidates[pick % candidates.len()]
}

// ---------------------------------------------------------------------------
// The properties.

fn days() -> impl Iterator<Item = Day> {
    0..=Day::from(LAST_DAY)
}

/// Each Episode Retraction of the sequence, as (Recorded time, Episode).
fn retractions(c: &Case) -> impl Iterator<Item = (usize, usize)> {
    c.sequence
        .iter()
        .enumerate()
        .filter_map(|(r, tx)| match *tx {
            Tx::RetractEpisode(e) => Some((r, e)),
            _ => None,
        })
}

/// Each End of validity of the sequence, as (Recorded time, Node, Episode).
fn ends_of_validity(c: &Case) -> impl Iterator<Item = (usize, usize, usize)> {
    c.sequence
        .iter()
        .enumerate()
        .filter_map(|(t, tx)| match *tx {
            Tx::EndValidity { node, episode, .. } => Some((t, node, episode)),
            _ => None,
        })
}

/// T1. ADR-0007: "An Episode Retraction is not ranked: from its Recorded time
/// on, the merge counts none of the retracted Episode's Contributions and none
/// of its bound statements ... The Versions then come out as an Erasure of the
/// Episode would leave them, at every later write too."
///
/// Every read after the Retraction of `e`, under any step of Erasures, equals
/// the read with `e` erased as well. Erasure deletes `e`'s rows and merges
/// again from what remains, and another Episode's End of validity keeps the
/// end it was stored with.
fn t1(g: &Generated) -> Result<(), TestCaseError> {
    let c = &g.case;
    let s = stored(c);
    for (r, e) in retractions(c) {
        for er in g.steps() {
            let erased = er.erase_episode(e);
            for k in r + 1..=c.sequence.len() {
                for node in 0..c.node_scopes.len() {
                    for d in days() {
                        prop_assert_eq!(
                            read_at(c, &s, &er, k, node, d),
                            read_at(c, &s, &erased, k, node, d),
                            "retract {} at {}: k={} node={} day={} {:?}",
                            e,
                            r,
                            k,
                            node,
                            d,
                            er
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

/// T2. ADR-0007: "With ranked merge on, Authority ranks statements as it ranks
/// values. A Correction, End of validity or Retraction from a lower-Authority
/// Episode loses to the values a higher-Authority Episode supplied where their
/// Valid times overlap."
///
/// Where a Contribution of a higher-Authority Episode to the same Node and
/// property is in effect, a value or a null, the winner is never a null of the
/// End of validity, which alone records at its transaction.
fn t2(g: &Generated) -> Result<(), TestCaseError> {
    let c = &g.case;
    if !c.ranked {
        return Ok(());
    }
    let s = stored(c);
    for (t, node, lo) in ends_of_validity(c) {
        for er in g.steps() {
            for k in 1..=c.sequence.len() {
                for p in Property::ALL {
                    for d in days() {
                        let higher = s.contributions.iter().any(|h| {
                            h.node == node
                                && h.property == p
                                && h.valid.covers(d)
                                && counts(c, &s, &er, k, h)
                                && c.ep(lo).authority < c.ep(h.episode).authority
                        });
                        if higher {
                            let w = winner(c, &s, &er, k, node, p, d);
                            prop_assert!(
                                w.is_none_or(|w| w.tx != t),
                                "End of validity at {t} wins: k={k} {p:?} day={d} {er:?}"
                            );
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// T3. ADR-0007: the losing statement "stays held, like any losing
/// Contribution, and takes effect if the higher-Authority Episode is erased."
///
/// Take a null the End of validity stored, in effect at `d`. If every
/// Contribution in effect that outranks it is of one other Episode `hi`, then
/// once `hi` is erased the property has no value at `d`.
fn t3(g: &Generated) -> Result<(), TestCaseError> {
    let c = &g.case;
    let s = stored(c);
    for (t, node, lo) in ends_of_validity(c) {
        for er in g.steps() {
            for k in 1..=c.sequence.len() {
                for p in Property::ALL {
                    for d in days() {
                        let in_effect = candidates(c, &s, &er, k, node, p, d);
                        for n in in_effect.iter().filter(|n| n.tx == t) {
                            let above: Vec<usize> = in_effect
                                .iter()
                                .filter(|x| key(c, n) < key(c, x))
                                .map(|x| x.episode)
                                .collect();
                            for hi in (0..c.episodes.len()).filter(|&hi| hi != lo) {
                                if above.iter().all(|&x| x == hi) {
                                    let erased = er.erase_episode(hi);
                                    prop_assert_eq!(
                                        value_at(c, &s, &erased, k, node, p, d),
                                        None,
                                        "held End of validity at {}, hi={}: k={} {:?} day={} {:?}",
                                        t,
                                        hi,
                                        k,
                                        p,
                                        d,
                                        er
                                    );
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// T4. Erasing two Episodes in either order gives the same Versions.
fn t4(g: &Generated) -> Result<(), TestCaseError> {
    let c = &g.case;
    let s = stored(c);
    for er in g.steps() {
        for a in 0..c.episodes.len() {
            for b in a + 1..c.episodes.len() {
                let ab = er.erase_episode(a).erase_episode(b);
                let ba = er.erase_episode(b).erase_episode(a);
                for k in 1..=c.sequence.len() {
                    for node in 0..c.node_scopes.len() {
                        for d in days() {
                            prop_assert_eq!(
                                read_at(c, &s, &ab, k, node, d),
                                read_at(c, &s, &ba, k, node, d),
                                "erase {} and {}: k={} node={} day={} {:?}",
                                a,
                                b,
                                k,
                                node,
                                d,
                                er
                            );
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// The hypotheses of T1b on the Retraction of `e` at `r`.
struct Hypotheses {
    /// `r` is the first Episode Retraction of `e`.
    first: bool,
    /// No batch after `r` cites `e`. The Store refuses such a batch whole
    /// (ADR-0028), which drops the other writes in it, while without `e` it
    /// accepts them.
    later: bool,
    /// Before `r`, no other Episode ended a Version of a Node that `e`
    /// contributed to.
    ends: bool,
}

fn hypotheses(c: &Case, s: &Stored, r: usize, e: usize) -> Hypotheses {
    Hypotheses {
        first: !c.sequence[..r].contains(&Tx::RetractEpisode(e)),
        later: c.sequence[r + 1..]
            .iter()
            .all(|tx| !matches!(tx, Tx::Writes(ws) if ws.iter().any(|w| w.episode == e))),
        ends: c.sequence[..r].iter().all(|tx| match *tx {
            Tx::EndValidity { node, episode, .. } if episode != e => !s
                .contributions
                .iter()
                .any(|x| x.node == node && x.episode == e),
            _ => true,
        }),
    }
}

/// From its Recorded time on, Retract Episode gives the Versions the sequence
/// would give if the Episode never existed, for each Retraction that `assumed`
/// accepts.
fn never_existed(
    g: &Generated,
    assumed: impl Fn(&Hypotheses) -> bool,
) -> Result<(), TestCaseError> {
    let c = &g.case;
    let s = stored(c);
    for (r, e) in retractions(c) {
        if !assumed(&hypotheses(c, &s, r, e)) {
            continue;
        }
        let without = c.without_episode(e);
        let without_s = stored(&without);
        for er in g.steps() {
            for k in r + 1..=c.sequence.len() {
                for node in 0..c.node_scopes.len() {
                    for d in days() {
                        prop_assert_eq!(
                            read_at(c, &s, &er, k, node, d),
                            read_at(&without, &without_s, &er, k, node, d),
                            "retract {} at {}, as if it never existed: k={} node={} day={} {:?}",
                            e,
                            r,
                            k,
                            node,
                            d,
                            er
                        );
                    }
                }
            }
        }
    }
    Ok(())
}

/// T1b. T1 under the other reading of Erasure: from its Recorded time on,
/// Retract Episode gives the Versions the sequence would give if the Episode
/// never existed, provided that it is the first Retraction of the Episode, no
/// later batch cites it, and no other Episode ended a Version of a Node it
/// contributed to before the Retraction.
fn t1b(g: &Generated) -> Result<(), TestCaseError> {
    never_existed(g, |h| h.first && h.later && h.ends)
}

// ---------------------------------------------------------------------------
// Running.

fn config(cases: u32) -> Config {
    Config {
        cases,
        // The generator drops a write that states nothing, about one case in
        // two, and proptest's limit on such drops does not grow with `cases`.
        max_local_rejects: cases.saturating_mul(4).max(65_536),
        failure_persistence: None,
        ..Config::default()
    }
}

fn holds(property: fn(&Generated) -> Result<(), TestCaseError>) {
    let cases = std::env::var("GNOMON_MODEL_CASES").ok().map_or(CASES, |v| {
        v.parse()
            .unwrap_or_else(|_| panic!("GNOMON_MODEL_CASES is not a whole number: {v}"))
    });
    let result = TestRunner::new(config(cases)).run(&extended_case(), |g| property(&g));
    if let Err(e) = result {
        panic!("{e}");
    }
}

/// The fixed seeds of the naive statements, each a generator's seed with all
/// its bytes alike. Without the hypothesis on Ends of validity, seeds 0 to 7
/// took at most 3,291 cases to fail, and of seeds 0 to 19 one took 6,474.
const SEEDS: u8 = 8;

/// Asserts that proptest finds a counter-example to `property`, a false one,
/// within [`CASES`] cases under each fixed seed.
fn is_found_false(property: fn(&Generated) -> Result<(), TestCaseError>) {
    for seed in 0..SEEDS {
        let rng = TestRng::from_seed(RngAlgorithm::ChaCha, &[seed; 32]);
        let config = Config {
            max_shrink_iters: 0,
            ..config(CASES)
        };
        let result = TestRunner::new_with_rng(config, rng).run(&extended_case(), |g| property(&g));
        // The reason is checked, since proptest reports a panic as a failure too.
        assert!(
            matches!(&result, Err(TestError::Fail(why, _)) if why.message().contains("never existed")),
            "seed {seed}: {result:?}"
        );
    }
}

#[test]
fn t1_retract_episode_reads_as_erasure() {
    holds(t1);
}

#[test]
fn t2_lower_authority_end_of_validity_never_ends_a_higher_value() {
    holds(t2);
}

#[test]
fn t3_held_end_of_validity_takes_effect_after_erasure() {
    holds(t3);
}

#[test]
fn t4_erasures_commute() {
    holds(t4);
}

#[test]
fn t1b_retract_episode_reads_as_never_existed() {
    holds(t1b);
}

/// The naive statement, with no hypotheses.
#[test]
fn never_existed_without_hypotheses_is_found_false() {
    is_found_false(|g| never_existed(g, |_| true));
}

/// With the two hypotheses that keep the sequences comparable, and without
/// the one about Ends of validity.
#[test]
fn never_existed_without_the_end_of_validity_hypothesis_is_found_false() {
    is_found_false(|g| never_existed(g, |h| h.first && h.later));
}
