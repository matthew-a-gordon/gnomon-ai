//! Seam 1, the oracle test for Erasure (ADR-0003, ADR-0007, ADR-0020). An
//! independent oracle picks each property's winner straight from the
//! Contributions that remain: under ranked merge the highest Authority, then
//! the latest Reference time, then the latest Recorded time, then the later
//! write, and without it the same order with no Authority.
//!
//! Each case writes random sequences from a few Episodes, some batched in one
//! transaction, to three Nodes in two Scopes, joined by three Edges, two of
//! which cross from one Scope to the other. It then erases every Episode in
//! turn, with up to three Erasures of a Node, an Edge or a Scope among them. A write remains while its
//! Episode, its Node and their Scopes do, and an Edge remains while it, the
//! Episode that wrote it, both its endpoints and their Scopes do. After each
//! Erasure the oracle is compared with As-of reads of every Node at every
//! known-at instant the sequence produced and at points across the
//! Valid-time axis, and with which Edges exist. Each write states each bound
//! as an instant or as its day, and the oracle also gives the precision of
//! each returned Version's bounds, and so its `uncertain` marker, from the
//! Contributions that remain (`support/bounds.rs`, #94). The no-residue check of
//! `support/erasure.rs` then reads every table past RLS: no row names an
//! Episode, Node, Edge or Version the Erasure removed, and the token and name
//! rows of each Version it recomputed are those its text as it stands gives.
//! The BM25 counts of every Scope must be those its token rows give.
//! The expected number of disagreements is zero, and proptest shrinks a
//! failing sequence to a short one.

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

    fn covers(&self, d: f64) -> bool {
        self.from.is_none_or(|f| f64::from(f) <= d) && self.to.is_none_or(|t| d < f64::from(t))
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

/// One transaction of the sequence: a batch of writes, or (PROTOTYPE, only
/// from the extended generator) an End of validity of a Node at a whole day
/// or a Retract Episode, which the Rust oracle cannot model.
#[derive(Debug, Clone)]
#[cfg_attr(not(feature = "lean-oracle"), allow(dead_code))]
enum Tx {
    Writes(Vec<Write>),
    EndValidity {
        node: usize,
        episode: usize,
        at: u32,
    },
    RetractEpisode(usize),
}

impl Tx {
    fn writes(&self) -> &[Write] {
        match self {
            Tx::Writes(ws) => ws,
            _ => &[],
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
    /// generator Ends of validity and Retract Episodes.
    sequence: Vec<Tx>,
    /// The Erasures, in the order they run: one of every Episode, and up to
    /// three of a Node, an Edge or a Scope.
    erasures: Vec<Erasure>,
}

/// What the Erasures so far have erased.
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

    fn is_node_erased(&self, n: usize) -> bool {
        self.nodes.contains(&n) || self.scopes.contains(&NODE_SCOPES[n])
    }

    /// Whether the Edge is gone: erased, its Scope erased, an endpoint
    /// erased, or the Episode that wrote it erased.
    fn is_edge_erased(&self, case: &Case, k: usize) -> bool {
        let EdgeAt {
            scope,
            source,
            target,
        } = EDGES[k];
        self.edges.contains(&k)
            || self.scopes.contains(&scope)
            || self.is_node_erased(source)
            || self.is_node_erased(target)
            || self.is_episode_erased(case, first_episode(case, scope))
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

/// The values the oracle expects of Node `node` at valid-at `d` after the
/// first `txs` transactions, from the Contributions that remain.
fn oracle(
    case: &Case,
    node: usize,
    txs: usize,
    erased: &Erased,
    d: f64,
) -> Option<Map<String, Value>> {
    if erased.is_node_erased(node) {
        return None;
    }
    let mut out = Map::new();
    for property in ["name", "aliases"] {
        // (Authority under ranked merge, Reference time, Recorded time as the
        // transaction's index, the write's index within it): the greatest
        // wins.
        let winner = case.sequence[..txs]
            .iter()
            .enumerate()
            .flat_map(|(t, tx)| tx.writes().iter().enumerate().map(move |(i, w)| (t, i, w)))
            .filter(|(_, _, w)| {
                w.node == node && !erased.is_episode_erased(case, w.episode) && w.covers(d)
            })
            .filter_map(|(t, i, w)| {
                let s = case.episodes[w.episode];
                let authority = if case.ranked { s.authority } else { 0 };
                w.values()
                    .get(property)
                    .cloned()
                    .map(|v| ((authority, s.reference_day, t, i), v))
            })
            .max_by_key(|(k, _)| *k);
        if let Some((_, v)) = winner
            && !v.is_null()
        {
            out.insert(property.into(), v);
        }
    }
    (!out.is_empty()).then_some(out)
}

/// The bounds of the writes to Node `node` in the first `txs` transactions
/// whose Episode remains.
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

#[test]
fn as_of_reads_after_every_erasure_agree_with_an_oracle_over_the_remaining_contributions() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (db, store, tenant) = rt.block_on(setup());
    let mut runner = TestRunner::new(Config {
        cases: 32,
        failure_persistence: None,
        ..Config::default()
    });
    let reads = std::cell::Cell::new(0);
    let counts = std::cell::Cell::new([0usize; 4]);
    #[cfg(feature = "lean-oracle")]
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
         Scopes), {} reads after them, 0 disagreements",
        episodes + nodes + edges + scopes,
        reads.get()
    );
    #[cfg(feature = "lean-oracle")]
    lean::report(start.elapsed());
}

/// PROTOTYPE: the cases of `case()` with one to three Ends of validity and
/// Retract Episodes put among the transactions. An End of validity cites an
/// Episode of the Node's Scope, at a day that may or may not fall inside a
/// Version, and a write that cites an Episode already retracted is refused:
/// Lean predicts which transactions the Store accepts.
#[cfg(feature = "lean-oracle")]
fn extended_case() -> impl Strategy<Value = Case> {
    case()
        .prop_flat_map(|case| {
            let n = case.episodes.len();
            let len = case.sequence.len();
            let statement = prop_oneof![
                3 => (0..NODE_SCOPES.len(), 0..2usize, 2..30u32, any::<usize>()).prop_map(
                    |(node, slot, at, pick)| (Some((node, slot, at, pick)), None)
                ),
                1 => (0..n).prop_map(|e| (None, Some(e))),
            ];
            (
                Just(case),
                proptest::collection::vec((0..=len, statement), 1..4),
            )
        })
        .prop_map(|(mut case, statements)| {
            for (i, (end, retract)) in statements.into_iter().rev() {
                let tx = match (end, retract) {
                    (Some((node, slot, at, pick)), _) => {
                        let mine: Vec<usize> = (0..case.episodes.len())
                            .filter(|&e| case.episodes[e].scope == NODE_SCOPES[node])
                            .collect();
                        // Mostly a day strictly inside a write to the Node, so
                        // that a Version often holds across it.
                        let inside: Vec<(u32, u32)> = case
                            .sequence
                            .iter()
                            .flat_map(Tx::writes)
                            .filter(|w| w.node == node)
                            .map(|w| (w.from.unwrap_or(1), w.to.unwrap_or(w.from.unwrap_or(1) + 8)))
                            .filter(|(f, t)| t - f >= 2)
                            .collect();
                        let at = match inside.get(pick % (inside.len() + 1)) {
                            Some((f, t)) => f + 1 + at % (t - f - 1),
                            None => at,
                        };
                        Tx::EndValidity {
                            node,
                            episode: mine[slot % mine.len()],
                            at,
                        }
                    }
                    (None, Some(e)) => Tx::RetractEpisode(e),
                    (None, None) => unreachable!(),
                };
                case.sequence.insert(i.min(case.sequence.len()), tx);
            }
            case
        })
}

/// PROTOTYPE: the extended cases checked against Lean alone, before every
/// Erasure and after each.
#[cfg(feature = "lean-oracle")]
#[test]
fn as_of_reads_with_ends_of_validity_and_episode_retractions_agree_with_the_lean_model() {
    let rt = tokio::runtime::Runtime::new().unwrap();
    let (db, store, tenant) = rt.block_on(setup());
    let cases: u32 = std::env::var("GNOMON_LEAN_CASES")
        .ok()
        .map_or(32, |v| v.parse().unwrap());
    let mut runner = TestRunner::new(Config {
        cases,
        failure_persistence: None,
        ..Config::default()
    });
    let start = std::time::Instant::now();
    let reads = std::cell::Cell::new(0);
    let result = runner.run(&extended_case(), |case| {
        let (wrong, n, _) = rt.block_on(check_with(&db, &store, tenant, &case, false));
        reads.set(reads.get() + n);
        prop_assert!(wrong.is_empty(), "{:#?}", wrong);
        Ok(())
    });
    drop(db);
    result.unwrap();
    println!("{} reads, 0 disagreements", reads.get());
    lean::report(start.elapsed());
}

/// PROTOTYPE finding. Episode 0 states a name and Episode 1 an Alias over
/// the same days, so one Version holds both. Episode 0 ends it at day 5, and
/// its statement row names that Version. Erasing Episode 1 replays the Node
/// and deletes the Version, but the statement row still names it. The
/// no-residue check refuses that. Fails at the tag.
#[cfg(feature = "lean-oracle")]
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
            Tx::EndValidity {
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

/// Writes the case, runs its Erasures in turn and compares the reads after
/// each with the oracle. Returns the disagreements, the number of reads made
/// and the number of Erasures of Episodes, Nodes, Edges and Scopes that ran.
async fn check(
    db: &TestDb,
    store: &Store,
    tenant: TenantId,
    case: &Case,
) -> (Vec<String>, usize, [usize; 4]) {
    check_with(db, store, tenant, case, true).await
}

/// As [`check`], with the no-residue checks after each Erasure only when
/// `residue` is set. PROTOTYPE: the extended cases leave them out, because an
/// End of validity keeps naming a Version an Erasure deleted (see
/// `an_end_of_validity_names_no_version_an_erasure_deleted`).
async fn check_with(
    db: &TestDb,
    store: &Store,
    tenant: TenantId,
    case: &Case,
    residue: bool,
) -> (Vec<String>, usize, [usize; 4]) {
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
            Tx::EndValidity {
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
            Tx::RetractEpisode(e) => writer
                .retract_episode(tenant, episodes[*e])
                .await
                .map(|r| r.recorded_at),
        };
        #[cfg(feature = "lean-oracle")]
        lean::tally(tx, outcome.is_ok());
        match outcome {
            Ok(i) => instants.push(Some(i)),
            Err(gnomon::Error::InvalidWrite(_)) => instants.push(None),
            Err(e) => panic!("{tx:?}: {e:?}"),
        }
    }

    let mut wrong = Vec::new();
    // Only a case of writes alone is the Rust oracle's.
    let rust_oracle = case.sequence.iter().all(|tx| matches!(tx, Tx::Writes(_)));
    if rust_oracle && instants.iter().any(Option::is_none) {
        wrong.push(format!("a write was refused: {instants:?}"));
    }
    #[cfg(feature = "lean-oracle")]
    let lean = lean::expect(case);
    #[cfg(feature = "lean-oracle")]
    {
        let accepted: Vec<bool> = instants.iter().map(Option::is_some).collect();
        if accepted != lean.accepted {
            wrong.push(format!(
                "the Store accepted {accepted:?}, Lean {:?}",
                lean.accepted
            ));
        }
    }

    let mut reads = 0;
    let mut ran = [0usize; 4];
    let mut erased = Erased::default();
    // Step 0 reads before any Erasure, and step `s` after the first `s`. The
    // Rust oracle has only ever been compared after an Erasure, and the
    // reads before one are made only beside Lean.
    let steps = std::iter::once(None).chain(case.erasures.iter().copied().map(Some));
    for (step, erasure) in steps.enumerate() {
        #[cfg(not(feature = "lean-oracle"))]
        if erasure.is_none() {
            continue;
        }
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
            if residue {
                assert_erasure_left_no_residue(db, tenant, &before, &recomputed_of).await;
                assert_search_counts_match_the_token_rows(&db.admin().await).await;
            }
        }
        for (k, edge) in edges.iter().enumerate() {
            let expected = !erased.is_edge_erased(case, k);
            let got = exists(db, "edge", edge.0).await;
            if got != expected {
                wrong.push(format!("{erased:?}: Edge {k} exists is not {expected}"));
            }
            #[cfg(feature = "lean-oracle")]
            if got != lean.steps[step].edges[k] {
                wrong.push(format!(
                    "{erased:?}: Edge {k} exists is {got}, Lean {}",
                    lean.steps[step].edges[k]
                ));
            }
        }
        #[cfg(not(feature = "lean-oracle"))]
        let _ = step;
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
                    #[cfg(feature = "lean-oracle")]
                    {
                        let lean = &lean.steps[step].reads[txs - 1][n][day as usize];
                        if got != *lean {
                            wrong.push(format!(
                                "{erased:?}, Node {n}, after transaction {txs}, at day {d}: \
                                 read {got:?}, Lean {lean:?}"
                            ));
                        }
                    }
                    if rust_oracle {
                        let expected = oracle(case, n, txs, &erased, d);
                        if got != expected {
                            wrong.push(format!(
                                "{erased:?}, Node {n}, after transaction {txs}, at day {d}: \
                                 read {got:?}, oracle {expected:?}"
                            ));
                        }
                        #[cfg(feature = "lean-oracle")]
                        {
                            let lean = &lean.steps[step].reads[txs - 1][n][day as usize];
                            if expected != *lean {
                                wrong.push(format!(
                                    "{erased:?}, Node {n}, after transaction {txs}, at day {d}: \
                                     oracle {expected:?}, Lean {lean:?}"
                                ));
                            }
                        }
                    }
                    // Precision is out of the Lean model, and the bounds
                    // oracle knows writes alone.
                    if let (true, Some(v)) = (rust_oracle, &version) {
                        let (valid_time, uncertain) =
                            bounds::expected(&remaining(case, n, txs, &erased), v.valid_time, d);
                        if (v.valid_time, v.uncertain) != (valid_time, uncertain) {
                            wrong.push(format!(
                                "{erased:?}, Node {n}, after transaction {txs}, at day {d}: \
                                 read {:?} uncertain {}, oracle {valid_time:?} uncertain \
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

/// The last day of the Valid-time axis the reads cover.
const LAST_DAY: u32 = 32;

/// PROTOTYPE: the Lean merge model of `lean/`, run as a subprocess once per
/// case. It takes the whole case as JSON on stdin and gives the expected
/// reads on stdout (`lean/GnomonModel/Json.lean`).
#[cfg(feature = "lean-oracle")]
mod lean {
    use super::{Case, EDGES, Erasure, LAST_DAY, NODE_SCOPES, Tx, Write};
    use serde_json::{Map, Value, json};
    use std::io::Write as _;
    use std::path::PathBuf;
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

    fn exe() -> PathBuf {
        std::env::var_os("GNOMON_LEAN_ORACLE").map_or_else(
            || {
                PathBuf::from(env!("CARGO_MANIFEST_DIR"))
                    .join("../../lean/.lake/build/bin/gnomon-oracle")
            },
            PathBuf::from,
        )
    }

    fn token(v: Option<Option<&'static str>>) -> Option<Value> {
        v.map(|v| v.map_or(Value::Null, |s| json!(s)))
    }

    fn write(w: &Write) -> Value {
        let mut values = Map::new();
        if let Some(v) = token(w.name) {
            values.insert("name".into(), v);
        }
        if let Some(v) = token(w.aliases) {
            values.insert("aliases".into(), v);
        }
        json!({ "node": w.node, "episode": w.episode, "from": w.from, "to": w.to,
                "values": values })
    }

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
                Tx::EndValidity { node, episode, at } => json!({
                    "end_validity": { "node": node, "episode": episode, "at": at },
                }),
                Tx::RetractEpisode(e) => json!({ "retract_episode": e }),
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

    pub fn expect(case: &Case) -> Expected {
        let input = input(case).to_string();
        let start = Instant::now();
        let mut child = Command::new(exe())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap_or_else(|e| panic!("{e}: build the Lean oracle with `cd lean && lake build`"));
        child
            .stdin
            .take()
            .unwrap()
            .write_all(input.as_bytes())
            .unwrap();
        let out = child.wait_with_output().unwrap();
        NANOS.fetch_add(
            u64::try_from(start.elapsed().as_nanos()).unwrap(),
            Ordering::Relaxed,
        );
        RUNS.fetch_add(1, Ordering::Relaxed);
        assert!(
            out.status.success(),
            "Lean oracle failed on {input}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        let v: Value = serde_json::from_slice(&out.stdout).unwrap();
        let bools = |v: &Value| -> Vec<bool> {
            v.as_array()
                .unwrap()
                .iter()
                .map(|b| b.as_bool().unwrap())
                .collect()
        };
        let arr = |v: &Value| v.as_array().unwrap().clone();
        Expected {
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
        }
    }

    /// Counts of transactions by kind and outcome: accepted and refused
    /// batches of writes, Ends of validity and Retract Episodes.
    pub static TALLY: [AtomicU64; 6] = [const { AtomicU64::new(0) }; 6];

    pub fn tally(tx: &Tx, ok: bool) {
        let kind = match tx {
            Tx::Writes(_) => 0,
            Tx::EndValidity { .. } => 2,
            Tx::RetractEpisode(_) => 4,
        };
        TALLY[kind + usize::from(!ok)].fetch_add(1, Ordering::Relaxed);
    }

    /// Prints the time spent in Lean beside the time of the whole run.
    pub fn report(total: std::time::Duration) {
        let t: Vec<u64> = TALLY.iter().map(|a| a.load(Ordering::Relaxed)).collect();
        println!(
            "Transactions accepted/refused: writes {}/{}, Ends of validity {}/{}, \
             Retract Episodes {}/{}",
            t[0], t[1], t[2], t[3], t[4], t[5]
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
