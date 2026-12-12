//! Seam 1, the oracle test for Erasure (ADR-0003, ADR-0007, ADR-0020,
//! ADR-0031). The oracle is the Lean reference model of `lean/`, which picks
//! each property's winner from the Contributions in effect (`mod lean`).
//!
//! Each case writes random sequences from a few Episodes, some batched in one
//! transaction, to three Nodes in two Scopes, joined by three Edges, two of
//! which cross from one Scope to the other. It then erases every Episode in
//! turn, with up to three Erasures of a Node, an Edge or a Scope among them.
//! Before the first Erasure and after each, the model is compared with As-of
//! reads of every Node at every known-at instant the sequence produced and at
//! points across the Valid-time axis, with which Edges exist, and with which
//! transactions the Store accepted. The extended cases add Ends of validity
//! and Episode Retractions to the sequence.
//!
//! Each write states each bound as an instant or as its day. Precision is
//! outside the model, so on a case of writes alone `support/bounds.rs` gives
//! the precision of each returned Version's bounds, and so its `uncertain`
//! marker, from the Contributions that remain (#94). The no-residue check of
//! `support/erasure.rs` then reads every table past RLS: no row names an
//! Episode, Node, Edge or Version the Erasure removed, and the token and name
//! rows of each Version it recomputed are those its text as it stands gives.
//! The BM25 counts of every Scope must be those its token rows give.
//! The expected number of disagreements is zero, and proptest shrinks a
//! failing sequence to a short one.
//!
//! The oracle executable is `GNOMON_LEAN_ORACLE`, else
//! `lean/.lake/build/bin/gnomon-oracle`, which `lake build` in `lean/` writes.
//! Without it the test fails and names that command; it never skips
//! (docs/testing/lean-model.md).

#![allow(clippy::unwrap_used)]

mod support;

use gnomon::{
    AsOf, Bound, EdgeId, EndOfValidity, EpisodeId, KindOf, MergeRule, NewEdge, NewEpisode, NewKind,
    NodeId, Patch, ROOT_EDGE_KIND, ROOT_NODE_KIND, Scope, Store, TenantId, ValidTime,
};
use proptest::prelude::*;
use proptest::test_runner::{Config, TestRunner};
use serde_json::{Map, Value, json};
use support::TestDb;
use support::bounds::{self, DayBounds, day as at};
use support::erasure::{Residue, assert_no_residue, assert_search_counts_match_the_token_rows};
use tokio_postgres::types::Type;
use uuid::Uuid;

const SCOPES: [&str; 2] = ["support", "billing"];
const RANKED_KIND: &str = "ranked_person";

/// The Scope of each Node, by index.
const NODE_SCOPES: [usize; 3] = [0, 0, 1];

/// An Edge of the case: its Scope, its source Node and its target Node, each
/// by index.
#[derive(Debug, Clone, Copy)]
struct EdgeAt {
    scope: usize,
    source: usize,
    target: usize,
}

/// The first Edge crosses from support to billing's Node, the second from
/// billing to support's, and the third stays in support.
const EDGES: [EdgeAt; 3] = [
    EdgeAt {
        scope: 0,
        source: 0,
        target: 2,
    },
    EdgeAt {
        scope: 1,
        source: 2,
        target: 1,
    },
    EdgeAt {
        scope: 0,
        source: 0,
        target: 1,
    },
];

/// What the oracle needs of one Episode: its Scope, its Reference time in
/// whole days and its Authority.
#[derive(Debug, Clone, Copy)]
struct EpisodeTraits {
    scope: usize,
    reference_day: u32,
    authority: i32,
}

fn traits(scope: usize, reference_day: u32, authority: i32) -> EpisodeTraits {
    EpisodeTraits {
        scope,
        reference_day,
        authority,
    }
}

/// One write: the Node it writes and the Episode it cites, both by index, a
/// Valid time in whole days (`None` for an unknown bound), whether each bound
/// is stated as its day rather than as an instant, and a value or a null for
/// each property it states.
#[derive(Debug, Clone)]
struct Write {
    node: usize,
    episode: usize,
    from: Option<u32>,
    to: Option<u32>,
    from_day: bool,
    to_day: bool,
    name: Option<Option<&'static str>>,
    aliases: Option<Option<&'static str>>,
}

impl Write {
    fn values(&self) -> Map<String, Value> {
        let mut m = Map::new();
        if let Some(v) = self.name {
            m.insert("name".into(), v.map_or(Value::Null, |s| json!(s)));
        }
        if let Some(v) = self.aliases {
            m.insert("aliases".into(), v.map_or(Value::Null, |s| json!([s])));
        }
        m
    }

    fn bounds(&self) -> DayBounds {
        DayBounds {
            from: self.from,
            from_day: self.from_day,
            to: self.to,
            to_day: self.to_day,
        }
    }
}

/// One transaction of the sequence: a batch of writes, or, from the extended
/// generator alone, an End of validity of a Node at a whole day or an Episode
/// Retraction.
#[derive(Debug, Clone)]
enum Tx {
    Writes(Vec<Write>),
    EndOfValidity {
        node: usize,
        episode: usize,
        at: u32,
    },
    EpisodeRetraction(usize),
}

impl Tx {
    fn writes(&self) -> &[Write] {
        match self {
            Tx::Writes(ws) => ws,
            Tx::EndOfValidity { .. } | Tx::EpisodeRetraction(_) => &[],
        }
    }
}

/// One Erasure, of the Episode, Node, Edge or Scope of that index.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Erasure {
    Episode(usize),
    Node(usize),
    Edge(usize),
    Scope(usize),
}

#[derive(Debug, Clone)]
struct Case {
    ranked: bool,
    /// The first Episode of each Scope writes that Scope's Edges.
    episodes: Vec<EpisodeTraits>,
    /// Transactions of one to three writes each, and from the extended
    /// generator Ends of validity and Episode Retractions.
    sequence: Vec<Tx>,
    /// The Erasures, in the order they run: one of every Episode, and up to
    /// three of a Node, an Edge or a Scope.
    erasures: Vec<Erasure>,
}

/// What the Erasures so far have erased. It names the step in a
/// disagreement, skips an Erasure of an Episode already gone, and gives the
/// precision check the writes that remain.
#[derive(Debug, Default)]
struct Erased {
    episodes: Vec<usize>,
    nodes: Vec<usize>,
    edges: Vec<usize>,
    scopes: Vec<usize>,
}

impl Erased {
    fn is_episode_erased(&self, case: &Case, e: usize) -> bool {
        self.episodes.contains(&e) || self.scopes.contains(&case.episodes[e].scope)
    }
}

/// The first Episode of a Scope, which wrote that Scope's Edges.
fn first_episode(case: &Case, scope: usize) -> usize {
    case.episodes.iter().position(|e| e.scope == scope).unwrap()
}

fn case() -> impl Strategy<Value = Case> {
    (
        any::<bool>(),
        proptest::collection::vec((1..4u32, 0..3i32), 1..3),
        proptest::collection::vec((1..4u32, 0..3i32), 1..3),
    )
        .prop_flat_map(|(ranked, support, billing)| {
            let traits: Vec<EpisodeTraits> = support
                .into_iter()
                .map(|t| (0, t))
                .chain(billing.into_iter().map(|t| (1, t)))
                .map(|(scope, (reference_day, authority))| EpisodeTraits {
                    scope,
                    reference_day,
                    authority,
                })
                .collect();
            let n = traits.len();
            let value = |xs: &'static [&'static str]| {
                prop_oneof![
                    2 => Just(None),
                    1 => Just(Some(None)),
                    4 => proptest::sample::select(xs).prop_map(|s| Some(Some(s))),
                ]
            };
            let in_scope = traits.clone();
            let write = (
                0..NODE_SCOPES.len(),
                0..2usize,
                proptest::option::weighted(0.8, 1..25u32),
                proptest::option::weighted(0.8, 1..8u32),
                any::<(bool, bool)>(),
                value(&["a", "b", "c"]),
                value(&["x", "y"]),
            )
                .prop_filter_map(
                    "a write states something",
                    move |(node, slot, from, len, (from_day, to_day), name, aliases)| {
                        if name.is_none() && aliases.is_none() {
                            return None;
                        }
                        // An Episode of the Node's Scope.
                        let mine: Vec<usize> = (0..in_scope.len())
                            .filter(|&e| in_scope[e].scope == NODE_SCOPES[node])
                            .collect();
                        let e = mine[slot % mine.len()];
                        Some(Write {
                            node,
                            episode: e,
                            from,
                            to: len.map(|l| from.unwrap_or(1) + l),
                            from_day,
                            to_day,
                            name,
                            aliases,
                        })
                    },
                );
            // Every Episode is erased, in some order, among up to three
            // Erasures of a Node, an Edge or a Scope.
            let graph = prop_oneof![
                (0..NODE_SCOPES.len()).prop_map(Erasure::Node),
                (0..EDGES.len()).prop_map(Erasure::Edge),
                (0..SCOPES.len()).prop_map(Erasure::Scope),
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
                Just(traits),
                proptest::collection::vec(proptest::collection::vec(write, 1..4), 1..6),
                erasures,
            )
        })
        .prop_map(|(ranked, episodes, sequence, erasures)| Case {
            ranked,
            episodes,
            sequence: sequence.into_iter().map(Tx::Writes).collect(),
            erasures,
        })
}

/// The bounds of the writes to Node `node` in the first `txs` transactions
/// whose Episode remains, for the precision check. A Node that is gone has no
/// Version to check.
fn remaining(case: &Case, node: usize, txs: usize, erased: &Erased) -> Vec<DayBounds> {
    case.sequence[..txs]
        .iter()
        .flat_map(Tx::writes)
        .filter(|w| w.node == node && !erased.is_episode_erased(case, w.episode))
        .map(Write::bounds)
        .collect()
}

/// A database with the ranked Kind registered, and a Store whose worker may
/// register Kinds and erase.
async fn setup() -> (TestDb, Store, TenantId) {
    let db = TestDb::migrated().await;
    db.grant_kind_registration("gnomon_worker").await;
    db.grant_erasure("gnomon_worker").await;
    let store = Store::connect(&db.login_url(), &support::connect_options())
        .await
        .unwrap();
    let tenant = support::tenant();
    let caller = store.as_worker(tenant, Scope::new(SCOPES[0]), None);
    caller
        .register_kind(&NewKind {
            tenant: Some(tenant),
            name: RANKED_KIND.into(),
            of: KindOf::Node,
            parent: None,
            properties: json!({ "type": "object", "properties": {} }),
            search: vec![],
        })
        .await
        .unwrap();
    caller
        .set_merge_rule(tenant, RANKED_KIND, MergeRule::Ranked)
        .await
        .unwrap();
    (db, store, tenant)
}

/// Cases of writes alone, checked against the model before every Erasure and
/// after each, with the precision check and the no-residue checks.
#[test]
fn as_of_reads_before_and_after_every_erasure_agree_with_the_lean_model() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (db, store, tenant) = rt.block_on(setup());
    let mut runner = TestRunner::new(Config {
        cases: CASES,
        failure_persistence: None,
        ..Config::default()
    });
    let reads = std::cell::Cell::new(0);
    let counts = std::cell::Cell::new([0usize; 4]);
    let start = std::time::Instant::now();
    let result = runner.run(&case(), |case| {
        let (wrong, n, ran) = rt.block_on(check(&db, &store, tenant, &case));
        reads.set(reads.get() + n);
        let mut c = counts.get();
        for (total, more) in c.iter_mut().zip(ran) {
            *total += more;
        }
        counts.set(c);
        prop_assert!(wrong.is_empty(), "{:#?}", wrong);
        Ok(())
    });
    drop(db);
    result.unwrap();
    let [episodes, nodes, edges, scopes] = counts.get();
    println!(
        "{} Erasures ({episodes} of Episodes, {nodes} of Nodes, {edges} of Edges, {scopes} of \
         Scopes), {} reads before and after them, 0 disagreements",
        episodes + nodes + edges + scopes,
        reads.get()
    );
    lean::report(start.elapsed());
}

/// The cases of `case()` with one to three Ends of validity and Episode
/// Retractions put among the transactions. A write that cites an Episode
/// already retracted is refused: the model predicts which transactions the
/// Store accepts. An End of validity comes after at least one transaction and
/// cites an Episode of its Node's Scope. [`AIMED`] of them are aimed at a
/// Version that exists (`aim`) and cite an Episode not yet retracted, where
/// there is one. The rest are aimed where no Version is, so the Store refuses
/// them (#340).
fn extended_case() -> impl Strategy<Value = Case> {
    case()
        .prop_flat_map(|case| {
            let n = case.episodes.len();
            let len = case.sequence.len();
            let statement = prop_oneof![
                3 => (1..=len, proptest::bool::weighted(AIMED), any::<(usize, usize)>())
                    .prop_map(|(i, aimed, (pick, episode))| {
                        (i, Statement::EndOfValidity { aimed, pick, episode })
                    }),
                1 => (0..=len, 0..n).prop_map(|(i, e)| (i, Statement::EpisodeRetraction(e))),
            ];
            (Just(case), proptest::collection::vec(statement, 1..4))
        })
        .prop_map(|(mut case, mut statements)| {
            // In the order of their places, so that each End of validity is
            // aimed at the sequence before it, statements included.
            statements.sort_by_key(|(i, _)| *i);
            for (k, (i, statement)) in statements.into_iter().enumerate() {
                let place = i + k;
                let tx = match statement {
                    Statement::EndOfValidity {
                        aimed,
                        pick,
                        episode,
                    } => {
                        let (node, at) = aim(&case, place, aimed, pick);
                        let retracted = |e: &usize| {
                            case.sequence[..place]
                                .iter()
                                .any(|tx| matches!(tx, Tx::EpisodeRetraction(r) if r == e))
                        };
                        let mine: Vec<usize> = (0..case.episodes.len())
                            .filter(|&e| case.episodes[e].scope == NODE_SCOPES[node])
                            .collect();
                        let live: Vec<usize> =
                            mine.iter().copied().filter(|e| !retracted(e)).collect();
                        let cite = if aimed && !live.is_empty() {
                            live
                        } else {
                            mine
                        };
                        Tx::EndOfValidity {
                            node,
                            episode: cite[episode % cite.len()],
                            at,
                        }
                    }
                    Statement::EpisodeRetraction(e) => Tx::EpisodeRetraction(e),
                };
                case.sequence.insert(place, tx);
            }
            case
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

/// The share of generated Ends of validity aimed at a Version. The other
/// fifth keeps the model's account of refused statements tested (#340).
const AIMED: f64 = 0.8;

/// A Node and a day, by index and in whole days.
type NodeDay = (usize, u32);

/// The Node and day of an End of validity placed after the first `place`
/// transactions of the case. The model reads every Node after them at every
/// day of the axis, and the Store accepts an End of validity of a Node at day
/// `d` only where one Version of it holds at `d - 1` and at `d`. When `aimed`
/// it picks such a Node and day, and otherwise one where none does, both by
/// `pick`. Where there is none of the kind wanted, it takes one of the other.
fn aim(case: &Case, place: usize, aimed: bool, pick: usize) -> NodeDay {
    let so_far = Case {
        ranked: case.ranked,
        episodes: case.episodes.clone(),
        sequence: case.sequence[..place].to_vec(),
        erasures: vec![],
    };
    let reads = lean::reads(&so_far).swap_remove(place - 1);
    let (hit, miss): (Vec<NodeDay>, Vec<NodeDay>) = (0..NODE_SCOPES.len())
        .flat_map(|n| (1..=LAST_DAY).map(move |d| (n, d)))
        .partition(|&(n, d)| {
            let (before, here) = (&reads[n][d as usize - 1], &reads[n][d as usize]);
            here.is_some() && here == before
        });
    let candidates = match (aimed, hit.is_empty(), miss.is_empty()) {
        (true, false, _) | (false, _, true) => hit,
        _ => miss,
    };
    candidates[pick % candidates.len()]
}

/// The extended cases, checked against the model before every Erasure and
/// after each, with the no-residue checks. `GNOMON_LEAN_CASES` sets their
/// number, by default [`CASES`].
#[test]
fn as_of_reads_with_ends_of_validity_and_episode_retractions_agree_with_the_lean_model() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (db, store, tenant) = rt.block_on(setup());
    let long: Option<u32> = std::env::var("GNOMON_LEAN_CASES").ok().map(|v| {
        v.parse()
            .unwrap_or_else(|_| panic!("GNOMON_LEAN_CASES is not a whole number: {v}"))
    });
    let cases = long.unwrap_or(CASES);
    let mut runner = TestRunner::new(Config {
        cases,
        failure_persistence: None,
        ..Config::default()
    });
    let start = std::time::Instant::now();
    let reads = std::cell::Cell::new(0);
    let result = runner.run(&extended_case(), |case| {
        let (wrong, n, _) = rt.block_on(check(&db, &store, tenant, &case));
        reads.set(reads.get() + n);
        prop_assert!(wrong.is_empty(), "{:#?}", wrong);
        Ok(())
    });
    drop(db);
    result.unwrap();
    println!("{} reads, 0 disagreements", reads.get());
    lean::report(start.elapsed());
    // The generator aims most Ends of validity at a Version and keeps some
    // that the Store refuses (#340). A long run, with `GNOMON_LEAN_CASES` set
    // to [`CASES`] or more, asserts that at least half were accepted and some
    // refused. A run of [`CASES`] draws about 45, a quarter of them refused,
    // and would fail by chance in about one run in ten thousand, so a default
    // run, as in CI, only prints the tally above.
    let (accepted, refused) = lean::ends_of_validity();
    if long.is_some_and(|n| n >= CASES) {
        assert!(
            accepted >= refused && refused > 0,
            "Ends of validity accepted/refused: {accepted}/{refused}"
        );
    }
}

/// The reproduction of #335. Episode 0 states a name and Episode 1 an Alias
/// over the same days, so one Version holds both. Episode 0 ends it at day 5,
/// and its statement row names that Version. Erasing Episode 1 replays the
/// Node and deletes the Version, and the no-residue checks must find no
/// statement row naming it.
#[tokio::test]
async fn an_end_of_validity_names_no_version_an_erasure_deleted() {
    let (db, store, tenant) = setup().await;
    let write = |episode, name, aliases| Write {
        node: 0,
        episode,
        from: Some(1),
        to: Some(10),
        from_day: false,
        to_day: false,
        name,
        aliases,
    };
    let case = Case {
        ranked: false,
        episodes: vec![traits(0, 1, 0), traits(0, 1, 0), traits(1, 1, 0)],
        sequence: vec![
            Tx::Writes(vec![write(0, Some(Some("a")), None)]),
            Tx::Writes(vec![write(1, None, Some(Some("x")))]),
            Tx::EndOfValidity {
                node: 0,
                episode: 0,
                at: 5,
            },
        ],
        erasures: vec![Erasure::Episode(1)],
    };
    let (wrong, _, ran) = check(&db, &store, tenant, &case).await;
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_eq!(ran, [1, 0, 0, 0]);
}

/// The case the random sequences shrank to with `PROPTEST_RNG_SEED=1`. Node
/// 2's Version of "a" from day 10 on is current when Episode 3 states a null
/// Alias before day 2, and that write leaves it open. Erasing Episode 3 once
/// deleted the Version's token and name rows and indexed it again nowhere, so
/// neither full-text Search nor Resolution found the Node.
#[tokio::test]
async fn erasing_an_episode_keeps_the_search_text_of_a_current_version_it_never_closed() {
    let (db, store, tenant) = setup().await;
    let case = Case {
        ranked: false,
        episodes: vec![
            traits(0, 1, 2),
            traits(0, 1, 2),
            traits(1, 3, 0),
            traits(1, 3, 1),
        ],
        sequence: vec![
            Tx::Writes(vec![Write {
                node: 2,
                episode: 2,
                from: Some(10),
                to: None,
                from_day: false,
                to_day: false,
                name: Some(Some("a")),
                aliases: None,
            }]),
            Tx::Writes(vec![Write {
                node: 2,
                episode: 3,
                from: None,
                to: Some(2),
                from_day: false,
                to_day: false,
                name: None,
                aliases: Some(None),
            }]),
        ],
        erasures: vec![
            Erasure::Episode(3),
            Erasure::Episode(2),
            Erasure::Episode(1),
            Erasure::Episode(0),
        ],
    };
    let (wrong, _, ran) = check(&db, &store, tenant, &case).await;
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_eq!(ran, [4, 0, 0, 0]);
}

/// The case of issue #99, which the random sequences shrank to. One of its
/// Erasures adds texts to the net count of the Scope `support` and removes
/// words from it. The commit once proposed that net change as a new row of
/// the Scope's totals, which the row's check refused although the row exists.
#[tokio::test]
async fn an_erasure_that_adds_texts_and_removes_words_commits() {
    let (db, store, tenant) = setup().await;
    let write = |episode, from, to, name, aliases| Write {
        node: 1,
        episode,
        from,
        to,
        from_day: false,
        to_day: false,
        name,
        aliases: Some(Some(aliases)),
    };
    let case = Case {
        ranked: false,
        episodes: vec![
            traits(0, 3, 1),
            traits(0, 3, 0),
            traits(1, 3, 0),
            traits(1, 2, 0),
        ],
        sequence: vec![
            Tx::Writes(vec![write(0, None, None, None, "y")]),
            Tx::Writes(vec![
                write(0, Some(6), Some(7), None, "x"),
                write(1, Some(1), None, Some(Some("a")), "x"),
            ]),
        ],
        erasures: vec![
            Erasure::Episode(1),
            Erasure::Episode(0),
            Erasure::Episode(3),
            Erasure::Episode(2),
        ],
    };
    let (wrong, _, ran) = check(&db, &store, tenant, &case).await;
    assert!(wrong.is_empty(), "{wrong:#?}");
    assert_eq!(ran, [4, 0, 0, 0]);
}

/// A user of both Scopes, who writes and reads every Node and Edge.
fn user_of_both_scopes(store: &Store, tenant: TenantId) -> gnomon::Caller<'_> {
    let claims = json!({
        "role": "authenticated",
        "app_metadata": { "tenant_id": tenant.0.to_string(), "scopes": SCOPES }
    });
    match claims {
        Value::Object(m) => store.as_user(m),
        _ => unreachable!(),
    }
}

/// Whether a Node or Edge row exists, read past RLS.
async fn exists(db: &TestDb, table: &str, id: Uuid) -> bool {
    db.admin()
        .await
        .query_typed(
            &format!("select from gnomon.{table} where id = $1"),
            &[(&id, Type::UUID)],
        )
        .await
        .unwrap()
        .len()
        == 1
}

/// The IDs of every Episode, Node, Edge and Version of the Tenant, read past
/// RLS, in that order.
async fn ids(db: &TestDb, tenant: TenantId) -> [Vec<Uuid>; 4] {
    let admin = db.admin().await;
    let mut out: [Vec<Uuid>; 4] = Default::default();
    for (i, table) in ["episode", "node", "edge", "version"].iter().enumerate() {
        out[i] = admin
            .query_typed(
                &format!("select id from gnomon.{table} where tenant_id = $1"),
                &[(&tenant.0, Type::UUID)],
            )
            .await
            .unwrap()
            .iter()
            .map(|r| r.get(0))
            .collect();
    }
    out
}

/// Checks that an Erasure left no residue. What it removed comes from the
/// rows before and after it, because the Erasure of a Node names no Edge of
/// a Scope its caller cannot see. The Versions it recomputed are those that
/// survive of the Nodes and Edges it reports recomputing.
async fn assert_erasure_left_no_residue(
    db: &TestDb,
    tenant: TenantId,
    before: &[Vec<Uuid>; 4],
    recomputed_of: &[Uuid],
) {
    let after = ids(db, tenant).await;
    let gone: Vec<Vec<Uuid>> = before
        .iter()
        .zip(&after)
        .map(|(b, a)| b.iter().filter(|id| !a.contains(id)).copied().collect())
        .collect();
    let admin = db.admin().await;
    let recomputed: Vec<Uuid> = admin
        .query_typed(
            "select id from gnomon.version
             where tenant_id = $1 and versioned_id = any($2) and id = any($3)",
            &[
                (&tenant.0, Type::UUID),
                (&recomputed_of, Type::UUID_ARRAY),
                (&before[3], Type::UUID_ARRAY),
            ],
        )
        .await
        .unwrap()
        .iter()
        .map(|r| r.get(0))
        .collect();
    assert_no_residue(
        &admin,
        &Residue {
            episodes: &gone[0],
            nodes: &gone[1],
            edges: &gone[2],
            versions: &gone[3],
            recomputed: &recomputed,
            markers: &[],
        },
    )
    .await;
}

/// Writes the case, runs its Erasures in turn and compares the reads before
/// the first and after each with the model. After each Erasure it runs the
/// no-residue checks. Returns the disagreements, the number of reads made and
/// the number of Erasures of Episodes, Nodes, Edges and Scopes that ran.
async fn check(
    db: &TestDb,
    store: &Store,
    tenant: TenantId,
    case: &Case,
) -> (Vec<String>, usize, [usize; 4]) {
    // The model runs first, so a missing executable fails the case before
    // any write.
    let expected = lean::expect(case);
    let writer = user_of_both_scopes(store, tenant);
    let mut episodes: Vec<EpisodeId> = Vec::new();
    for (i, s) in case.episodes.iter().enumerate() {
        episodes.push(
            writer
                .record_episode(&NewEpisode {
                    tenant: Some(tenant),
                    scope: Scope::new(SCOPES[s.scope]),
                    content: format!("Episode {i}: {s:?}"),
                    reference_time: at(f64::from(s.reference_day)),
                    authority: Some(s.authority),
                })
                .await
                .unwrap(),
        );
    }
    let kind = if case.ranked {
        RANKED_KIND
    } else {
        ROOT_NODE_KIND
    };
    // The Nodes start bare, so every value they hold is one a write states.
    let mut client = db.login().await;
    let tx = client.transaction().await.unwrap();
    tx.batch_execute("set local role authenticated")
        .await
        .unwrap();
    tx.query_typed(
        "select set_config('request.jwt.claims', $1, true)",
        &[(
            &json!({
                "role": "authenticated",
                "app_metadata": { "tenant_id": tenant.0.to_string(), "scopes": SCOPES }
            })
            .to_string(),
            Type::TEXT,
        )],
    )
    .await
    .unwrap();
    let mut nodes = Vec::new();
    for scope in NODE_SCOPES {
        let id: Uuid = tx
            .query_typed(
                "select gnomon.create_node($1, $2, $3)",
                &[
                    (&tenant.0, Type::UUID),
                    (&SCOPES[scope], Type::TEXT),
                    (&kind, Type::TEXT),
                ],
            )
            .await
            .unwrap()[0]
            .get(0);
        nodes.push(NodeId(id));
    }
    tx.commit().await.unwrap();
    let mut edges: Vec<EdgeId> = Vec::new();
    for EdgeAt {
        scope,
        source,
        target,
    } in EDGES
    {
        edges.push(
            writer
                .create_edge(
                    &NewEdge {
                        tenant: Some(tenant),
                        scope: Scope::new(SCOPES[scope]),
                        kind: ROOT_EDGE_KIND.into(),
                        source: nodes[source],
                        target: nodes[target],
                    },
                    &Patch::new(
                        episodes[first_episode(case, scope)],
                        ValidTime::UNKNOWN,
                        Map::new(),
                    ),
                )
                .await
                .unwrap()
                .0,
        );
    }

    // The Recorded time of each transaction, or `None` where the Store
    // refused it with `InvalidWrite`.
    let mut instants = Vec::new();
    for tx in &case.sequence {
        let outcome = match tx {
            Tx::Writes(ws) => {
                let batch: Vec<_> = ws
                    .iter()
                    .map(|w| {
                        (
                            nodes[w.node],
                            Patch::new(episodes[w.episode], w.bounds().valid_time(), w.values()),
                        )
                    })
                    .collect();
                writer
                    .write_nodes(tenant, &batch)
                    .await
                    .map(|o| o[0].recorded_at)
            }
            Tx::EndOfValidity {
                node,
                episode,
                at: d,
            } => writer
                .end_node_validity(
                    tenant,
                    nodes[*node],
                    &EndOfValidity {
                        episode: episodes[*episode],
                        at: Bound::At(at(f64::from(*d))),
                    },
                )
                .await
                .map(|o| o.recorded_at),
            Tx::EpisodeRetraction(e) => writer
                .retract_episode(tenant, episodes[*e])
                .await
                .map(|r| r.recorded_at),
        };
        lean::tally(tx, outcome.is_ok());
        match outcome {
            Ok(i) => instants.push(Some(i)),
            Err(gnomon::Error::InvalidWrite(_)) => instants.push(None),
            Err(e) => panic!("{tx:?}: {e:?}"),
        }
    }

    let mut wrong = Vec::new();
    // Precision is outside the model, and the precision check knows writes
    // alone.
    let writes_alone = case.sequence.iter().all(|tx| matches!(tx, Tx::Writes(_)));
    let accepted: Vec<bool> = instants.iter().map(Option::is_some).collect();
    if accepted != expected.accepted {
        wrong.push(format!(
            "the Store accepted {accepted:?}, Lean {:?}",
            expected.accepted
        ));
    }

    let mut reads = 0;
    let mut ran = [0usize; 4];
    let mut erased = Erased::default();
    // Step 0 reads before any Erasure, and step `s` after the first `s`.
    let steps = std::iter::once(None).chain(case.erasures.iter().copied().map(Some));
    for (step, erasure) in steps.enumerate() {
        if let Some(erasure) = erasure {
            // An Erasure of something already gone is skipped, as a caller
            // that found it gone would skip it.
            let before = ids(db, tenant).await;
            let mut recomputed_of = Vec::new();
            match erasure {
                Erasure::Episode(e) => {
                    if erased.is_episode_erased(case, e) {
                        continue;
                    }
                    let scope = Scope::new(SCOPES[case.episodes[e].scope]);
                    let done = store
                        .as_worker(tenant, scope, None)
                        .erase_episode(tenant, episodes[e])
                        .await
                        .unwrap();
                    recomputed_of.extend(done.recomputed_nodes.iter().map(|n| n.0));
                    recomputed_of.extend(done.recomputed_edges.iter().map(|k| k.0));
                    erased.episodes.push(e);
                    ran[0] += 1;
                }
                Erasure::Node(n) => {
                    if !exists(db, "node", nodes[n].0).await {
                        continue;
                    }
                    store
                        .as_worker(tenant, Scope::new(SCOPES[NODE_SCOPES[n]]), None)
                        .erase_node(tenant, nodes[n])
                        .await
                        .unwrap();
                    erased.nodes.push(n);
                    ran[1] += 1;
                }
                Erasure::Edge(k) => {
                    if !exists(db, "edge", edges[k].0).await {
                        continue;
                    }
                    store
                        .as_worker(tenant, Scope::new(SCOPES[EDGES[k].scope]), None)
                        .erase_edge(tenant, edges[k])
                        .await
                        .unwrap();
                    erased.edges.push(k);
                    ran[2] += 1;
                }
                Erasure::Scope(s) => {
                    if erased.scopes.contains(&s) {
                        continue;
                    }
                    let scope = Scope::new(SCOPES[s]);
                    store
                        .as_worker(tenant, scope.clone(), None)
                        .erase_scope(tenant, &scope)
                        .await
                        .unwrap();
                    erased.scopes.push(s);
                    ran[3] += 1;
                }
            }
            assert_erasure_left_no_residue(db, tenant, &before, &recomputed_of).await;
            assert_search_counts_match_the_token_rows(&db.admin().await).await;
        }
        for (k, edge) in edges.iter().enumerate() {
            let got = exists(db, "edge", edge.0).await;
            if got != expected.steps[step].edges[k] {
                wrong.push(format!(
                    "{erased:?}: Edge {k} exists is {got}, Lean {}",
                    expected.steps[step].edges[k]
                ));
            }
        }
        // Every known-at instant, and the current belief. A refused
        // transaction has none: a read at the one before it covers it.
        let known: Vec<(usize, AsOf)> = instants
            .iter()
            .enumerate()
            .filter_map(|(t, i)| i.map(|i| (t + 1, AsOf::at(at(0.0), i))))
            .chain([(case.sequence.len(), AsOf::current(at(0.0)))])
            .collect();
        for (txs, as_of) in known {
            let mut previous: Vec<Option<gnomon::NodeVersion>> = vec![None; nodes.len()];
            for day in 0..=LAST_DAY {
                let d = f64::from(day);
                let as_of = AsOf {
                    valid_at: at(d),
                    ..as_of
                };
                let read = writer.read_nodes(tenant, &nodes, as_of).await.unwrap();
                reads += 1;
                for (n, node) in nodes.iter().enumerate() {
                    let version = read.iter().find(|v| v.node == *node).cloned();
                    let got = version.as_ref().map(|v| v.values.clone());
                    let want = &expected.steps[step].reads[txs - 1][n][day as usize];
                    if got != *want {
                        wrong.push(format!(
                            "{erased:?}, Node {n}, after transaction {txs}, at day {d}: \
                             read {got:?}, Lean {want:?}"
                        ));
                    }
                    if let (true, Some(v)) = (writes_alone, &version) {
                        let (valid_time, uncertain) =
                            bounds::expected(&remaining(case, n, txs, &erased), v.valid_time, d);
                        if (v.valid_time, v.uncertain) != (valid_time, uncertain) {
                            wrong.push(format!(
                                "{erased:?}, Node {n}, after transaction {txs}, at day {d}: \
                                 read {:?} uncertain {}, bounds {valid_time:?} uncertain \
                                 {uncertain}",
                                v.valid_time, v.uncertain
                            ));
                        }
                    }
                    if let (Some(p), Some(v)) = (&previous[n], &version)
                        && p.values == v.values
                        && p.id != v.id
                    {
                        wrong.push(format!(
                            "{erased:?}, Node {n}, after transaction {txs}: Versions {} \
                                 and {} meet at day {d} with equal values",
                            p.id, v.id
                        ));
                    }
                    previous[n] = version;
                }
            }
        }
    }
    (wrong, reads, ran)
}

/// The number of cases of each property test, and the default of
/// `GNOMON_LEAN_CASES`. It keeps each property test well inside the eight
/// minutes `.config/nextest.toml` gives each test of this binary.
const CASES: u32 = 32;

/// The last day of the Valid-time axis the reads cover.
const LAST_DAY: u32 = 32;

/// The Lean reference model of `lean/`, the test's only merge oracle
/// (ADR-0031). Its executable runs once per case: it takes the whole case as
/// JSON on stdin and gives the expected reads, Edge existence and accepted
/// transactions on stdout (`lean/GnomonModel/Json.lean`).
mod lean {
    use super::{Case, EDGES, Erasure, LAST_DAY, NODE_SCOPES, Tx, Write};
    use serde_json::{Map, Value, json};
    use std::io::Write as _;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::Instant;

    /// Time spent in the Lean program, in nanoseconds, and the number of runs.
    pub static NANOS: AtomicU64 = AtomicU64::new(0);
    pub static RUNS: AtomicU64 = AtomicU64::new(0);

    /// One read: the Version's values, or `None` where there is none.
    pub type Read = Option<Map<String, Value>>;

    pub struct Step {
        pub edges: Vec<bool>,
        /// `reads[k - 1][node][day]`, the read after `k` transactions.
        pub reads: Vec<Vec<Vec<Read>>>,
    }

    pub struct Expected {
        pub accepted: Vec<bool>,
        pub steps: Vec<Step>,
    }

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

    /// A write as the model takes it: an Alias is its token `x`, where the
    /// Store takes `["x"]`.
    fn write(w: &Write) -> Value {
        let mut values = w.values();
        if let Some(Value::Array(tokens)) = values.get_mut("aliases") {
            let token = tokens.remove(0);
            values.insert("aliases".into(), token);
        }
        json!({ "node": w.node, "episode": w.episode, "from": w.from, "to": w.to,
                "values": values })
    }

    /// The case as the model takes it. The keys, `end_validity` and
    /// `retract_episode` among them, are the contract of
    /// `lean/GnomonModel/Json.lean`, so they keep their names when the Rust
    /// names change.
    pub fn input(case: &Case) -> Value {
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

    /// A Lean read as the Store returns it: an Alias token `x` is `["x"]`.
    fn read(v: &Value) -> Read {
        let m = v.as_object()?;
        Some(
            m.iter()
                .map(|(k, v)| {
                    let v = if k == "aliases" {
                        json!([v])
                    } else {
                        v.clone()
                    };
                    (k.clone(), v)
                })
                .collect(),
        )
    }

    /// What the model expects of the case. It panics when the oracle cannot
    /// run, with the reason [`expect_from`] gives, so a test without the
    /// executable fails and never skips (ADR-0031).
    pub fn expect(case: &Case) -> Expected {
        let start = Instant::now();
        let expected = run(case);
        NANOS.fetch_add(
            u64::try_from(start.elapsed().as_nanos()).unwrap(),
            Ordering::Relaxed,
        );
        RUNS.fetch_add(1, Ordering::Relaxed);
        expected
    }

    /// The model's reads of the case before any Erasure, `reads[k - 1][node]
    /// [day]` after `k` transactions, for the generator to aim at. These runs
    /// are left out of the time [`report`] gives per case.
    pub fn reads(case: &Case) -> Vec<Vec<Vec<Read>>> {
        run(case).steps.swap_remove(0).reads
    }

    /// What the model expects of the case, or a panic with the reason
    /// [`expect_from`] gives when the oracle cannot run.
    fn run(case: &Case) -> Expected {
        expect_from(&exe(), case).unwrap_or_else(|e| panic!("{e}"))
    }

    /// What the model at `exe` expects of the case, or why it could not run.
    pub fn expect_from(exe: &Path, case: &Case) -> Result<Expected, String> {
        let input = input(case).to_string();
        let mut child = Command::new(exe)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|e| {
                format!(
                    "the Lean oracle {} could not start ({:?}). Build it with `lake build` in \
                     lean/, or set GNOMON_LEAN_ORACLE to its path (docs/testing/lean-model.md)",
                    exe.display(),
                    e.kind()
                )
            })?;
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        if !out.status.success() {
            return Err(format!(
                "the Lean oracle failed on {input}: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        let bools = |v: &Value| -> Vec<bool> {
            v.as_array()
                .unwrap()
                .iter()
                .map(|b| b.as_bool().unwrap())
                .collect()
        };
        let arr = |v: &Value| v.as_array().unwrap().clone();
        Ok(Expected {
            accepted: bools(&v["accepted"]),
            steps: arr(&v["steps"])
                .iter()
                .map(|s| Step {
                    edges: bools(&s["edges"]),
                    reads: arr(&s["reads"])
                        .iter()
                        .map(|k| {
                            arr(k)
                                .iter()
                                .map(|n| arr(n).iter().map(read).collect())
                                .collect()
                        })
                        .collect(),
                })
                .collect(),
        })
    }

    /// Counts of transactions by kind and outcome: accepted and refused
    /// batches of writes, Ends of validity and Episode Retractions.
    pub static TALLY: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

    /// The places in [`TALLY`] of the accepted batches of writes, Ends of
    /// validity and Episode Retractions. The refused ones of each kind follow.
    const WRITES: usize = 0;
    const END_OF_VALIDITY: usize = 2;
    const EPISODE_RETRACTION: usize = 4;

    pub fn tally(tx: &Tx, ok: bool) {
        let kind = match tx {
            Tx::Writes(_) => WRITES,
            Tx::EndOfValidity { .. } => END_OF_VALIDITY,
            Tx::EpisodeRetraction(_) => EPISODE_RETRACTION,
        };
        TALLY[kind + usize::from(!ok)].fetch_add(1, Ordering::Relaxed);
    }

    /// The transactions of one kind, by its place in [`TALLY`], that the Store
    /// accepted and refused so far.
    fn counted(kind: usize) -> (u64, u64) {
        let [accepted, refused] = [kind, kind + 1].map(|i| TALLY[i].load(Ordering::Relaxed));
        (accepted, refused)
    }

    /// The Ends of validity the Store accepted and refused so far.
    pub fn ends_of_validity() -> (u64, u64) {
        counted(END_OF_VALIDITY)
    }

    /// Prints the time spent in Lean beside the time of the whole run.
    pub fn report(total: std::time::Duration) {
        let t = |kind: usize| {
            let (accepted, refused) = counted(kind);
            format!("{accepted}/{refused}")
        };
        println!(
            "Transactions accepted/refused: writes {}, Ends of validity {}, Episode Retractions {}",
            t(WRITES),
            t(END_OF_VALIDITY),
            t(EPISODE_RETRACTION)
        );
        let runs = RUNS.load(Ordering::Relaxed).max(1);
        let lean = NANOS.load(Ordering::Relaxed);
        println!(
            "Lean oracle: {runs} runs, {:.1} ms per case in Lean, {:.1} ms per case in all \
             ({:.2}% in Lean)",
            lean as f64 / runs as f64 / 1e6,
            total.as_nanos() as f64 / runs as f64 / 1e6,
            100.0 * lean as f64 / total.as_nanos() as f64
        );
    }
}

/// Without the oracle executable the test fails, and says how to build it. It
/// never skips (ADR-0031).
#[test]
fn a_missing_oracle_executable_fails_with_the_build_command() {
    let missing = std::path::Path::new("/nonexistent/gnomon-oracle");
    let case = Case {
        ranked: false,
        episodes: vec![traits(0, 1, 0)],
        sequence: vec![],
        erasures: vec![],
    };
    let Err(message) = lean::expect_from(missing, &case) else {
        panic!("a missing oracle executable gave expected reads");
    };
    assert_eq!(
        message,
        "the Lean oracle /nonexistent/gnomon-oracle could not start (NotFound). Build it with \
         `lake build` in lean/, or set GNOMON_LEAN_ORACLE to its path \
         (docs/testing/lean-model.md)"
    );
}
