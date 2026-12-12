//! Spike: T1 to T4 and T1b of `lean/GnomonModel/Theorems.lean` as proptests
//! of the Rust port of the model. The generator is `extended_case()` of
//! `crates/gnomon/tests/erase_oracle.rs`, the same shape, with `aim` asking
//! the Rust model instead of the Lean executable.
//!
//! The question: stated the naive way, does a proptest find the ambiguity in
//! ADR-0007's account of Erasure that stating T1 found, and how soon? Each
//! property runs under fixed seeds, and the report gives how many generated
//! cases each seed took to fail, and the shrunk counter-example.

use proptest::prelude::*;
use proptest::test_runner::{Config, RngAlgorithm, TestCaseError, TestError, TestRng, TestRunner};
use rust_oracle_spike::*;
use std::cell::Cell;

const NODE_SCOPES: [usize; 3] = [0, 0, 1];
const EDGES: usize = 3;
const SCOPES: usize = 2;
const LAST_DAY: Day = 32;
const AIMED: f64 = 0.8;

/// Seeds per property, and the cases each seed may take.
const SEEDS: u8 = 20;
const MAX_CASES: u32 = 20_000;
/// Cases per seed for a property expected to hold.
const PASS_CASES: u32 = 1_000;

#[derive(Debug, Clone, Copy)]
enum Erasure {
    Episode(usize),
    Node(usize),
    Edge(usize),
    Scope(usize),
}

#[derive(Debug, Clone)]
struct Gen {
    case: Case,
    erasures: Vec<Erasure>,
}

impl Gen {
    /// What is erased before the first Erasure and after each.
    fn steps(&self) -> Vec<Erased> {
        let mut er = Erased::default();
        let mut out = vec![er.clone()];
        for e in &self.erasures {
            match *e {
                Erasure::Episode(n) => er.episodes.insert(0, n),
                Erasure::Node(n) => er.nodes.insert(0, n),
                Erasure::Edge(n) => er.edges.insert(0, n),
                Erasure::Scope(n) => er.scopes.insert(0, n),
            }
            out.push(er.clone());
        }
        out
    }
}

fn case() -> impl Strategy<Value = Gen> {
    (
        any::<bool>(),
        proptest::collection::vec((1..4u32, 0..3i32), 1..3),
        proptest::collection::vec((1..4u32, 0..3i32), 1..3),
    )
        .prop_flat_map(|(ranked, support, billing)| {
            let episodes: Vec<Episode> = support
                .into_iter()
                .map(|t| (0, t))
                .chain(billing.into_iter().map(|t| (1, t)))
                .map(|(scope, (reference, authority))| Episode {
                    scope,
                    reference: reference.into(),
                    authority: authority.into(),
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
                proptest::option::weighted(0.8, 1..25u32),
                proptest::option::weighted(0.8, 1..8u32),
                value(&["a", "b", "c"]),
                value(&["x", "y"]),
            )
                .prop_filter_map(
                    "a write states something",
                    move |(node, slot, from, len, name, aliases)| {
                        if name.is_none() && aliases.is_none() {
                            return None;
                        }
                        let mine: Vec<usize> = (0..in_scope.len())
                            .filter(|&e| in_scope[e].scope == NODE_SCOPES[node])
                            .collect();
                        let episode = mine[slot % mine.len()];
                        let mut values = vec![];
                        if let Some(v) = name {
                            values.push((Property::Name, v));
                        }
                        if let Some(v) = aliases {
                            values.push((Property::Aliases, v));
                        }
                        Some(Write {
                            node,
                            episode,
                            valid: ValidTime {
                                start: from.map(Day::from),
                                stop: len.map(|l| Day::from(from.unwrap_or(1) + l)),
                            },
                            values,
                        })
                    },
                );
            let graph = prop_oneof![
                (0..NODE_SCOPES.len()).prop_map(Erasure::Node),
                (0..EDGES).prop_map(Erasure::Edge),
                (0..SCOPES).prop_map(Erasure::Scope),
            ];
            let erasures = proptest::collection::vec(graph, 0..4).prop_flat_map(move |graph| {
                Just((0..n).map(Erasure::Episode).chain(graph).collect::<Vec<_>>()).prop_shuffle()
            });
            (
                Just(ranked),
                Just(episodes),
                proptest::collection::vec(proptest::collection::vec(write, 1..4), 1..6),
                erasures,
            )
        })
        .prop_map(|(ranked, episodes, sequence, erasures)| Gen {
            case: Case {
                ranked,
                episodes,
                node_scopes: NODE_SCOPES.to_vec(),
                sequence: sequence.into_iter().map(Tx::Writes).collect(),
            },
            erasures,
        })
}

#[derive(Debug, Clone)]
enum Statement {
    EndOfValidity { aimed: bool, pick: usize, episode: usize },
    EpisodeRetraction(usize),
}

fn extended_case() -> impl Strategy<Value = Gen> {
    case()
        .prop_flat_map(|g| {
            let n = g.case.episodes.len();
            let len = g.case.sequence.len();
            let statement = prop_oneof![
                3 => (1..=len, proptest::bool::weighted(AIMED), any::<(usize, usize)>())
                    .prop_map(|(i, aimed, (pick, episode))| {
                        (i, Statement::EndOfValidity { aimed, pick, episode })
                    }),
                1 => (0..=len, 0..n).prop_map(|(i, e)| (i, Statement::EpisodeRetraction(e))),
            ];
            (Just(g), proptest::collection::vec(statement, 1..4))
        })
        .prop_map(|(mut g, mut statements)| {
            statements.sort_by_key(|(i, _)| *i);
            for (k, (i, statement)) in statements.into_iter().enumerate() {
                let place = i + k;
                let tx = match statement {
                    Statement::EndOfValidity { aimed, pick, episode } => {
                        let (node, at) = aim(&g.case, place, aimed, pick);
                        let retracted = |e: &usize| {
                            g.case.sequence[..place]
                                .iter()
                                .any(|tx| matches!(tx, Tx::RetractEpisode(r) if r == e))
                        };
                        let mine: Vec<usize> = (0..g.case.episodes.len())
                            .filter(|&e| g.case.episodes[e].scope == NODE_SCOPES[node])
                            .collect();
                        let live: Vec<usize> = mine.iter().copied().filter(|e| !retracted(e)).collect();
                        let cite = if aimed && !live.is_empty() { live } else { mine };
                        Tx::EndValidity { node, episode: cite[episode % cite.len()], at }
                    }
                    Statement::EpisodeRetraction(e) => Tx::RetractEpisode(e),
                };
                g.case.sequence.insert(place, tx);
            }
            g
        })
}

/// A Node and day for an End of validity after the first `place`
/// transactions: where one Version holds at `d - 1` and at `d` when aimed,
/// and where none does otherwise.
fn aim(case: &Case, place: usize, aimed: bool, pick: usize) -> (usize, Day) {
    let so_far = Case { sequence: case.sequence[..place].to_vec(), ..case.clone() };
    let s = stored(&so_far);
    let none = Erased::default();
    let (hit, miss): (Vec<_>, Vec<_>) = (0..NODE_SCOPES.len())
        .flat_map(|n| (1..=LAST_DAY).map(move |d| (n, d)))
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
// The properties. Each quantifies over what the theorem does, within the
// case: every step of Erasures, read after `k` transactions, Node and day.

const DAYS: std::ops::RangeInclusive<Day> = 0..=LAST_DAY + 1;

fn retractions(c: &Case) -> impl Iterator<Item = (usize, usize)> + '_ {
    c.sequence.iter().enumerate().filter_map(|(r, tx)| match tx {
        Tx::RetractEpisode(e) => Some((r, *e)),
        _ => None,
    })
}

fn fail(msg: String) -> Result<(), TestCaseError> {
    Err(TestCaseError::fail(msg))
}

/// T1: from its Recorded time on, Episode Retraction reads as an Erasure of
/// the Episode.
fn t1(g: &Gen) -> Result<(), TestCaseError> {
    let c = &g.case;
    let s = stored(c);
    for (r, e) in retractions(c) {
        for er in g.steps() {
            for k in r + 1..=c.sequence.len() {
                for node in 0..NODE_SCOPES.len() {
                    for d in DAYS {
                        let a = read_at(c, &s, &er, k, node, d);
                        let b = read_at(c, &s, &er.erase_episode(e), k, node, d);
                        if a != b {
                            return fail(format!("retract {e} at {r}: k={k} node={node} day={d}: {a:?} vs {b:?}"));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// The hypotheses of T1b that a variant of "as if it never existed" assumes.
#[derive(Clone, Copy)]
struct Hyp {
    first: bool,
    later: bool,
    ends: bool,
}

/// "As if the Episode never existed": from its Recorded time on, Episode
/// Retraction reads as the sequence without the Episode. With no hypotheses
/// this is ADR-0007's other reading, stated naively. With all three it is
/// T1b.
fn never_existed(g: &Gen, h: Hyp) -> Result<(), TestCaseError> {
    let c = &g.case;
    let s = stored(c);
    for (r, e) in retractions(c) {
        let first = !c.sequence[..r].iter().any(|tx| matches!(tx, Tx::RetractEpisode(x) if *x == e));
        let later = c.sequence[r + 1..]
            .iter()
            .all(|tx| !matches!(tx, Tx::Writes(ws) if ws.iter().any(|w| w.episode == e)));
        let ends = c.sequence[..r].iter().all(|tx| match *tx {
            Tx::EndValidity { node, episode, .. } if episode != e => {
                !s.contributions.iter().any(|x| x.node == node && x.episode == e)
            }
            _ => true,
        });
        if (h.first && !first) || (h.later && !later) || (h.ends && !ends) {
            continue;
        }
        let w = c.without_episode(e);
        let sw = stored(&w);
        for er in g.steps() {
            for k in r + 1..=c.sequence.len() {
                for node in 0..NODE_SCOPES.len() {
                    for d in DAYS {
                        let a = read_at(c, &s, &er, k, node, d);
                        let b = read_at(&w, &sw, &er, k, node, d);
                        if a != b {
                            return fail(format!(
                                "retract {e} at {r}: k={k} node={node} day={d}: {a:?}, as if never existed {b:?}"
                            ));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// T2: under ranked merge, where a higher-Authority Contribution is in
/// effect, the winner is never a null of a lower-Authority End of validity.
fn t2(g: &Gen) -> Result<(), TestCaseError> {
    let c = &g.case;
    if !c.ranked {
        return Ok(());
    }
    let s = stored(c);
    for (t, tx) in c.sequence.iter().enumerate() {
        let Tx::EndValidity { node, episode: lo, .. } = *tx else { continue };
        for er in g.steps() {
            for k in 1..=c.sequence.len() {
                for p in ALL {
                    for d in DAYS {
                        let higher = s.contributions.iter().any(|h| {
                            h.node == node
                                && h.property == p
                                && h.valid.covers(d)
                                && counts(c, &s, &er, k, h)
                                && c.ep(lo).authority < c.ep(h.episode).authority
                        });
                        if higher && winner(c, &s, &er, k, node, p, d).is_some_and(|w| w.tx == t) {
                            return fail(format!("end of validity at {t} wins: k={k} {p:?} day={d}"));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

/// T3: an End of validity held back only by Episode `hi` takes effect once
/// `hi` is erased.
fn t3(g: &Gen) -> Result<(), TestCaseError> {
    let c = &g.case;
    let s = stored(c);
    for (t, tx) in c.sequence.iter().enumerate() {
        let Tx::EndValidity { node, episode: lo, .. } = *tx else { continue };
        for er in g.steps() {
            for k in 1..=c.sequence.len() {
                for p in ALL {
                    for d in DAYS {
                        let cands = candidates(c, &s, &er, k, node, p, d);
                        for n in s.contributions.iter().filter(|n| {
                            n.tx == t && n.property == p && n.node == node && n.valid.covers(d)
                                && counts(c, &s, &er, k, n)
                        }) {
                            let above: Vec<usize> = cands
                                .iter()
                                .filter(|x| key(c, n) < key(c, x))
                                .map(|x| x.episode)
                                .collect();
                            for hi in (0..c.episodes.len()).filter(|&hi| hi != lo) {
                                if above.iter().all(|&x| x == hi)
                                    && value_at(c, &s, &er.erase_episode(hi), k, node, p, d).is_some()
                                {
                                    return fail(format!("held end of validity at {t}, hi={hi}: k={k} {p:?} day={d}"));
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

/// T4: erasing two Episodes in either order gives the same reads.
fn t4(g: &Gen) -> Result<(), TestCaseError> {
    let c = &g.case;
    let s = stored(c);
    let n = c.episodes.len();
    for er in g.steps() {
        for a in 0..n {
            for b in a + 1..n {
                let ab = er.erase_episode(a).erase_episode(b);
                let ba = er.erase_episode(b).erase_episode(a);
                for k in 1..=c.sequence.len() {
                    for node in 0..NODE_SCOPES.len() {
                        for d in DAYS {
                            if read_at(c, &s, &ab, k, node, d) != read_at(c, &s, &ba, k, node, d) {
                                return fail(format!("erase {a},{b}: k={k} node={node} day={d}"));
                            }
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

// ---------------------------------------------------------------------------
// Running.

fn runner(seed: u8, cases: u32) -> TestRunner {
    let mut bytes = [0u8; 32];
    bytes[0] = seed;
    TestRunner::new_with_rng(
        Config { cases, failure_persistence: None, ..Config::default() },
        TestRng::from_seed(RngAlgorithm::ChaCha, &bytes),
    )
}

fn show(g: &Gen) -> String {
    let mut out = format!("ranked={} episodes=", g.case.ranked);
    for (i, e) in g.case.episodes.iter().enumerate() {
        out += &format!("[{i}: scope {} ref {} auth {}] ", e.scope, e.reference, e.authority);
    }
    for (t, tx) in g.case.sequence.iter().enumerate() {
        out += &format!("\n  {t}: ");
        match tx {
            Tx::Writes(ws) => {
                out += "writes";
                for w in ws {
                    out += &format!(
                        " {{node {} ep {} [{:?},{:?}) {:?}}}",
                        w.node, w.episode, w.valid.start, w.valid.stop, w.values
                    );
                }
            }
            Tx::EndValidity { node, episode, at } => {
                out += &format!("end validity node {node} ep {episode} at {at}");
            }
            Tx::RetractEpisode(e) => out += &format!("retract episode {e}"),
        }
    }
    out + &format!("\n  erasures: {:?}", g.erasures)
}

/// Runs a property expected to fail under each seed. Reports how many
/// generated cases each took to fail and seed 0's shrunk counter-example.
fn hunt(name: &str, prop: impl Fn(&Gen) -> Result<(), TestCaseError>) -> Vec<Option<usize>> {
    let start = std::time::Instant::now();
    let mut found = vec![];
    let mut shrunk = None;
    for seed in 0..SEEDS {
        let calls = Cell::new(0usize);
        let first = Cell::new(None);
        let result = runner(seed, MAX_CASES).run(&extended_case(), |g| {
            calls.set(calls.get() + 1);
            let r = prop(&g);
            if r.is_err() && first.get().is_none() {
                first.set(Some(calls.get()));
            }
            r
        });
        if let Err(TestError::Fail(reason, g)) = result {
            if shrunk.is_none() {
                shrunk = Some(format!("{reason}\n  {}", show(&g)));
            }
        }
        found.push(first.get());
    }
    let mut n: Vec<usize> = found.iter().flatten().copied().collect();
    n.sort();
    println!(
        "\n== {name}: failed under {}/{SEEDS} seeds; cases to first failure: min {:?}, median {:?}, max {:?} ({:.1?})",
        n.len(),
        n.first(),
        n.get(n.len() / 2),
        n.last(),
        start.elapsed()
    );
    if let Some(s) = shrunk {
        println!("shrunk counter-example:\n{s}");
    }
    found
}

/// Runs a property expected to hold under each seed.
fn hold(name: &str, prop: impl Fn(&Gen) -> Result<(), TestCaseError>) {
    let start = std::time::Instant::now();
    for seed in 0..SEEDS {
        if let Err(e) = runner(seed, PASS_CASES).run(&extended_case(), |g| prop(&g)) {
            panic!("{name} failed under seed {seed}: {e}");
        }
    }
    println!(
        "\n== {name}: held over {} cases ({:.1?})",
        u32::from(SEEDS) * PASS_CASES,
        start.elapsed()
    );
}

#[test]
fn naive_never_existed_is_found_false() {
    let none = Hyp { first: false, later: false, ends: false };
    let found = hunt("never existed, no hypotheses", |g| never_existed(g, none));
    assert!(found.iter().all(Option::is_some));
}

#[test]
fn never_existed_with_the_comparability_hypotheses_is_found_false() {
    // `first` and `later` only keep the two sequences comparable. What is
    // left is the ambiguity stating T1 found.
    let h = Hyp { first: true, later: true, ends: false };
    let found = hunt("never existed, first + later", |g| never_existed(g, h));
    assert!(found.iter().all(Option::is_some));
}

#[test]
fn t1b_holds() {
    hold("T1b", |g| never_existed(g, Hyp { first: true, later: true, ends: true }));
}

#[test]
fn t1_holds() {
    hold("T1", t1);
}

#[test]
fn t2_holds() {
    hold("T2", t2);
}

#[test]
fn t3_holds() {
    hold("T3", t3);
}

#[test]
fn t4_holds() {
    hold("T4", t4);
}

/// The checked `example` of `Theorems.lean:207`, to check the port.
#[test]
fn the_lean_counterexample_reads_the_same() {
    let w = |episode, from, to| Write {
        node: 0,
        episode,
        valid: ValidTime { start: Some(from), stop: Some(to) },
        values: vec![(Property::Name, Some("a"))],
    };
    let c = Case {
        ranked: false,
        episodes: vec![Episode { scope: 0, reference: 1, authority: 0 }; 3],
        node_scopes: vec![0],
        sequence: vec![
            Tx::Writes(vec![w(0, 1, 10)]),
            Tx::Writes(vec![w(1, 10, 20)]),
            Tx::EndValidity { node: 0, episode: 2, at: 5 },
            Tx::RetractEpisode(0),
        ],
    };
    let none = Erased::default();
    assert!(read_at(&c, &stored(&c), &none, 4, 0, 12).is_empty());
    assert!(read_at(&c, &stored(&c), &none.erase_episode(0), 4, 0, 12).is_empty());
    let wo = c.without_episode(0);
    assert_eq!(elaborate(&wo).0, vec![true, true, false, true]);
    assert_eq!(read_at(&wo, &stored(&wo), &none, 4, 0, 12), vec![(Property::Name, "a")]);
}
