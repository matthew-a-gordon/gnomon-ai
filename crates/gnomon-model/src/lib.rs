//! The reference model of the merge and Erasure rules (ADR-0007), and the
//! oracle the database is compared against (ADR-0031).
//!
//! It is a point-wise specification of the merge: for each property, Node,
//! known-at and valid-at instant, the winner is chosen from the Contributions
//! in effect. It does not model the SQL's segments, window functions or
//! replay.
//!
//! Time is whole days. Recorded time is the index of a transaction in the
//! sequence, and every transaction has committed. A read "after `k`
//! transactions" sees the first `k`.
//!
//! A Kind's merge rule can change partway through the sequence. Each
//! Contribution and each bound statement records the rule in force when its
//! transaction stored it, and the merge reads only those recorded rules
//! (ADR-0055).
//!
//! The database is compared with [`run`], its As-of reads, and with [`runs`],
//! the Versions its merge computes. The rest is public for the property tests
//! of the model, `tests/properties.rs`.

use std::collections::BTreeSet;
use std::ops::Range;

/// A day of the Valid-time axis.
pub type Day = i64;

/// A half-open Valid time `[start, stop)` (ADR-0008). An unknown start
/// (`None`) reads as open, and `None` as the stop is the open end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValidTime {
    pub start: Option<Day>,
    pub stop: Option<Day>,
}

impl ValidTime {
    pub fn covers(&self, d: Day) -> bool {
        self.start.is_none_or(|from| from <= d) && self.stop.is_none_or(|to| d < to)
    }
}

/// A merge rule (ADR-0007, ADR-0055). Ranked merge orders by Authority
/// first; latest-wins does not. The SQL calls latest-wins `recency`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Rule {
    #[default]
    LatestWins,
    Ranked,
}

/// A bound of a Valid time: its start or its end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Side {
    From,
    To,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Property {
    Name,
    Aliases,
}

impl Property {
    pub const ALL: [Property; 2] = [Property::Name, Property::Aliases];
}

/// A stated value, or `None` for a JSON null, which ends the property over its
/// Valid time. Values are opaque tokens.
pub type Value = Option<&'static str>;

#[derive(Clone, Copy, Debug, Default)]
pub struct Episode {
    pub scope: usize,
    pub reference: i64,
    pub authority: i64,
}

/// One write of a batch: a Node, the Episode it cites, a Valid time and the
/// properties it states.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Write {
    pub node: usize,
    pub episode: usize,
    pub valid: ValidTime,
    pub values: Vec<(Property, Value)>,
}

/// One transaction of the sequence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Tx {
    /// A batch of writes to Nodes, in one transaction.
    Writes(Vec<Write>),
    /// An End of validity of a Node at a day, citing an Episode.
    EndValidity {
        node: usize,
        episode: usize,
        at: Day,
    },
    /// Retract Episode.
    RetractEpisode(usize),
    /// The Kind of every Node takes this rule from here on.
    SetRule(Rule),
    /// A statement of one bound of the current Version of a Node that holds
    /// at `day`, citing an Episode: its start or its end is `at`.
    StateBound {
        node: usize,
        episode: usize,
        day: Day,
        side: Side,
        at: Day,
    },
}

/// An Edge: its Scope and its endpoints. The first Episode of its Scope wrote
/// it.
#[derive(Clone, Copy, Debug)]
pub struct EdgeAt {
    pub scope: usize,
    pub source: usize,
    pub target: usize,
}

/// The Episodes, Nodes and Edges by index, and the transactions in order.
#[derive(Clone, Debug)]
pub struct Case {
    /// The rule of the Nodes' Kind before the first transaction.
    pub rule: Rule,
    pub episodes: Vec<Episode>,
    /// The Scope of each Node.
    pub node_scopes: Vec<usize>,
    pub edges: Vec<EdgeAt>,
    pub sequence: Vec<Tx>,
}

impl Case {
    /// Episode `e`, or one of Scope 0 at time 0 where there is none.
    pub fn ep(&self, e: usize) -> Episode {
        self.episodes.get(e).copied().unwrap_or_default()
    }

    /// The case as if Episode `e` never existed.
    pub fn without_episode(&self, e: usize) -> Case {
        Case {
            sequence: self.sequence.iter().map(|tx| tx.without(e)).collect(),
            ..self.clone()
        }
    }
}

/// A Contribution as stored: a value or a null of one Episode for one property
/// of a Node over a Valid time, as stated. `tx` is its Recorded time, `ord` its
/// write order within the transaction, and `rule` the rule in force when it
/// was stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Contribution {
    pub node: usize,
    pub episode: usize,
    pub property: Property,
    pub value: Value,
    pub valid: ValidTime,
    pub tx: usize,
    pub ord: usize,
    pub rule: Rule,
}

/// A bound statement as stored: one Episode says that one bound of the
/// Contribution `contribution` (its index in [`Stored::contributions`]) is
/// `at`. The statements one transaction stores form one group and record
/// one rule. `ord` is the order of the statement within its transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BoundStatement {
    pub contribution: usize,
    pub episode: usize,
    pub side: Side,
    pub at: Day,
    pub tx: usize,
    pub ord: usize,
    pub rule: Rule,
}

/// What the sequence stored.
#[derive(Clone, Debug, Default)]
pub struct Stored {
    pub contributions: Vec<Contribution>,
    pub bounds: Vec<BoundStatement>,
    /// Each Episode Retraction, as (Episode, Recorded time).
    pub retractions: Vec<(usize, usize)>,
    /// The Kind's rule after the transactions stored so far.
    pub rule: Rule,
}

impl Stored {
    /// Whether Episode `e` is retracted for a read after `k` transactions.
    pub fn retracted_by(&self, e: usize, k: usize) -> bool {
        self.retractions.iter().any(|&(x, t)| x == e && t < k)
    }
}

/// One Erasure, of the Episode, Node, Edge or Scope of that index.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Erasure {
    Episode(usize),
    Node(usize),
    Edge(usize),
    Scope(usize),
}

/// What the Erasures so far erased. Erasure deletes rows: an erased Episode's
/// Contributions, statements and Episode Retraction are gone, and what remains
/// is merged again (ADR-0007).
#[derive(Clone, Debug, Default)]
pub struct Erased {
    pub episodes: Vec<usize>,
    pub nodes: Vec<usize>,
    pub edges: Vec<usize>,
    pub scopes: Vec<usize>,
}

impl Erased {
    /// What is erased after one more Erasure.
    pub fn erase(mut self, erasure: Erasure) -> Erased {
        match erasure {
            Erasure::Episode(e) => self.episodes.push(e),
            Erasure::Node(n) => self.nodes.push(n),
            Erasure::Edge(i) => self.edges.push(i),
            Erasure::Scope(x) => self.scopes.push(x),
        }
        self
    }

    /// What is erased once Episode `e` is erased too.
    pub fn erase_episode(&self, e: usize) -> Erased {
        self.clone().erase(Erasure::Episode(e))
    }

    pub fn episode_gone(&self, c: &Case, e: usize) -> bool {
        self.episodes.contains(&e) || self.scopes.contains(&c.ep(e).scope)
    }

    pub fn node_gone(&self, c: &Case, n: usize) -> bool {
        let scope = c.node_scopes.get(n).copied().unwrap_or(0);
        self.nodes.contains(&n) || self.scopes.contains(&scope)
    }
}

/// Whether a Contribution counts in a read after `k` transactions: it was
/// recorded by then, and its Episode remains and is not retracted by then.
/// Where it counts is its Valid time as its bound statements leave it
/// ([`valid`]).
pub fn counts(c: &Case, s: &Stored, er: &Erased, k: usize, x: &Contribution) -> bool {
    x.tx < k && !er.episode_gone(c, x.episode) && !s.retracted_by(x.episode, k)
}

/// Whether the group of bound statements stored at `tx` is held whole in a
/// read after `k` transactions (ADR-0008, #182): it records ranked merge, and
/// a Contribution it names whose Episode remains and is not retracted
/// outranks the group's Episode.
pub fn group_held(c: &Case, s: &Stored, er: &Erased, k: usize, tx: usize) -> bool {
    s.bounds.iter().filter(|b| b.tx == tx).any(|b| {
        let x = &s.contributions[b.contribution];
        b.rule == Rule::Ranked
            && !er.episode_gone(c, x.episode)
            && !s.retracted_by(x.episode, k)
            && c.ep(x.episode).authority > c.ep(b.episode).authority
    })
}

/// Whether a bound statement counts for its Contribution in a read after `k`
/// transactions: it was recorded by then, its Episode remains and is not
/// retracted by then, and it is not held. Under the ranked merge it records,
/// it is held when its Episode's Authority is below that of the
/// Contribution's Episode, or its group is held.
pub fn statement_counts(c: &Case, s: &Stored, er: &Erased, k: usize, b: &BoundStatement) -> bool {
    let x = &s.contributions[b.contribution];
    let held = b.rule == Rule::Ranked
        && (c.ep(b.episode).authority < c.ep(x.episode).authority || group_held(c, s, er, k, b.tx));
    b.tx < k && !er.episode_gone(c, b.episode) && !s.retracted_by(b.episode, k) && !held
}

/// A merge key. Tuples order lexicographically.
pub type Key = (i64, i64, usize, usize);

/// The merge order under `rule`: under ranked merge Authority first, then
/// Reference time, then Recorded time, then write order. The greatest wins.
pub fn key(c: &Case, rule: Rule, x: &Contribution) -> Key {
    let ep = c.ep(x.episode);
    let authority = if rule == Rule::Ranked {
        ep.authority
    } else {
        0
    };
    (authority, ep.reference, x.tx, x.ord)
}

/// The order of the bound statements about one bound of a Contribution under
/// `rule`: under ranked merge Authority first, then Reference time, then
/// Recorded time, then order within the transaction; under latest-wins the
/// latest recorded. The greatest is taken.
fn statement_key(c: &Case, rule: Rule, b: &BoundStatement) -> Key {
    let ep = c.ep(b.episode);
    match rule {
        Rule::Ranked => (ep.authority, ep.reference, b.tx, b.ord),
        Rule::LatestWins => (0, 0, b.tx, b.ord),
    }
}

/// The bound statement taken for one bound of Contribution `i`, if any. Of
/// those that count, the rule of the latest recorded orders them, so a held
/// or retracted statement never chooses it (ADR-0055).
pub fn taken(
    c: &Case,
    s: &Stored,
    er: &Erased,
    k: usize,
    i: usize,
    side: Side,
) -> Option<BoundStatement> {
    let counting: Vec<BoundStatement> = s
        .bounds
        .iter()
        .filter(|b| b.contribution == i && b.side == side && statement_counts(c, s, er, k, b))
        .copied()
        .collect();
    let rule = counting.iter().max_by_key(|b| (b.tx, b.ord))?.rule;
    counting
        .into_iter()
        .max_by_key(|b| statement_key(c, rule, b))
}

/// The Valid time of Contribution `i` in a read after `k` transactions: each
/// bound is the one the statement taken for it gives, else its own.
pub fn valid(c: &Case, s: &Stored, er: &Erased, k: usize, i: usize) -> ValidTime {
    let own = s.contributions[i].valid;
    ValidTime {
        start: taken(c, s, er, k, i, Side::From)
            .map(|b| b.at)
            .or(own.start),
        stop: taken(c, s, er, k, i, Side::To).map(|b| b.at).or(own.stop),
    }
}

/// The rule that chooses between Contributions in effect at one place: that
/// of the latest recorded of them (ADR-0055).
pub fn rule_of(xs: &[Contribution]) -> Rule {
    xs.iter()
        .max_by_key(|x| (x.tx, x.ord))
        .map_or(Rule::default(), |x| x.rule)
}

/// The greatest Contribution by merge key under `rule`, the first of equals.
/// `Iterator::max_by_key` takes the last, so this folds.
fn max_by_key(c: &Case, rule: Rule, xs: Vec<Contribution>) -> Option<Contribution> {
    xs.into_iter().reduce(|best, x| {
        if key(c, rule, &best) < key(c, rule, &x) {
            x
        } else {
            best
        }
    })
}

/// The Contributions in effect for one property of a Node at a day.
pub fn candidates(
    c: &Case,
    s: &Stored,
    er: &Erased,
    k: usize,
    node: usize,
    p: Property,
    d: Day,
) -> Vec<Contribution> {
    s.contributions
        .iter()
        .enumerate()
        .filter(|&(i, x)| {
            x.node == node
                && x.property == p
                && counts(c, s, er, k, x)
                && valid(c, s, er, k, i).covers(d)
        })
        .map(|(_, x)| *x)
        .collect()
}

/// The winning Contribution of a property, if any, under the rule of the
/// latest recorded Contribution in effect there.
pub fn winner(
    c: &Case,
    s: &Stored,
    er: &Erased,
    k: usize,
    node: usize,
    p: Property,
    d: Day,
) -> Option<Contribution> {
    let xs = candidates(c, s, er, k, node, p, d);
    max_by_key(c, rule_of(&xs), xs)
}

/// The value of a property at a day: the winner's, where a null is none.
pub fn value_at(
    c: &Case,
    s: &Stored,
    er: &Erased,
    k: usize,
    node: usize,
    p: Property,
    d: Day,
) -> Value {
    winner(c, s, er, k, node, p, d).and_then(|w| w.value)
}

/// An As-of read of a Node: the values of the Version at the day, empty where
/// there is none.
pub type Read = Vec<(Property, &'static str)>;

pub fn read_at(c: &Case, s: &Stored, er: &Erased, k: usize, node: usize, d: Day) -> Read {
    if er.node_gone(c, node) {
        return vec![];
    }
    Property::ALL
        .iter()
        .filter_map(|&p| value_at(c, s, er, k, node, p, d).map(|v| (p, v)))
        .collect()
}

/// A Version of a Node the merge should hold: the days `[start, stop)`, the
/// values it holds over them, and the Episodes it cites, each with the
/// property.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Run {
    pub start: Day,
    pub stop: Day,
    pub values: Read,
    pub citations: BTreeSet<(Property, usize)>,
}

/// The Versions of Node `node` over the days of `window`, in a read after `k`
/// transactions, in order of their days. Days in a row on which the Node holds
/// equal values share one Version, whichever Contributions give them, and a
/// day on which it holds none is in no Version. A Version cites, for each
/// value it holds, every Episode with a Contribution in effect on one of its
/// days that states that value.
pub fn runs(
    c: &Case,
    s: &Stored,
    er: &Erased,
    k: usize,
    node: usize,
    window: Range<Day>,
) -> Vec<Run> {
    let mut runs: Vec<Run> = vec![];
    for d in window {
        let values = read_at(c, s, er, k, node, d);
        if values.is_empty() {
            continue;
        }
        let citations = values.iter().flat_map(|&(p, v)| {
            candidates(c, s, er, k, node, p, d)
                .into_iter()
                .filter(move |x| x.value == Some(v))
                .map(move |x| (p, x.episode))
        });
        match runs.last_mut() {
            Some(run) if run.stop == d && run.values == values => {
                run.citations.extend(citations);
                run.stop = d + 1;
            }
            _ => runs.push(Run {
                start: d,
                stop: d + 1,
                citations: citations.collect(),
                values,
            }),
        }
    }
    runs
}

/// Whether Edge `i` remains: not erased, nor its Scope, an endpoint, or the
/// Episode that wrote it.
pub fn edge_remains(c: &Case, er: &Erased, i: usize) -> bool {
    let Some(edge) = c.edges.get(i) else {
        return false;
    };
    let writer = c
        .episodes
        .iter()
        .position(|e| e.scope == edge.scope)
        .unwrap_or(0);
    !(er.edges.contains(&i)
        || er.scopes.contains(&edge.scope)
        || er.node_gone(c, edge.source)
        || er.node_gone(c, edge.target)
        || er.episode_gone(c, writer))
}

/// The values of a Node at a day after the first `t` transactions, nothing
/// erased, in the order of [`Property::ALL`].
fn values_at(c: &Case, s: &Stored, t: usize, node: usize, d: Day) -> [Value; 2] {
    Property::ALL.map(|p| value_at(c, s, &Erased::default(), t, node, p, d))
}

/// The bounds of the Contributions of Node `node` that count after `t`
/// transactions, as their bound statements leave them. Values change only at
/// one of them, and every bound is a whole day.
fn bounds_of(c: &Case, s: &Stored, t: usize, node: usize) -> Vec<Day> {
    let none = Erased::default();
    s.contributions
        .iter()
        .enumerate()
        .filter(|&(_, x)| x.node == node && counts(c, s, &none, t, x))
        .flat_map(|(i, _)| {
            let v = valid(c, s, &none, t, i);
            [v.start, v.stop]
        })
        .flatten()
        .collect()
}

/// The end of the Version of Node `node` that holds at `d` after `t`
/// transactions: the first bound after `d` where the values change, or the
/// open end.
fn version_end(c: &Case, s: &Stored, t: usize, node: usize, d: Day) -> Option<Day> {
    let here = values_at(c, s, t, node, d);
    bounds_of(c, s, t, node)
        .into_iter()
        .filter(|&b| d < b && values_at(c, s, t, node, b) != here)
        .min()
}

/// The start of the Version of Node `node` that holds at `d` after `t`
/// transactions: the last bound at or before `d` where the values change, or
/// the unknown start.
fn version_start(c: &Case, s: &Stored, t: usize, node: usize, d: Day) -> Option<Day> {
    let here = values_at(c, s, t, node, d);
    bounds_of(c, s, t, node)
        .into_iter()
        .filter(|&b| b <= d && values_at(c, s, t, node, b - 1) != here)
        .max()
}

/// A bound as an instant of the Valid-time axis: `None` is the unknown start
/// on the `From` side and the open end on the `To` side.
fn instant(side: Side, bound: Option<Day>) -> (i8, Day) {
    match (side, bound) {
        (_, Some(d)) => (0, d),
        (Side::From, None) => (-1, 0),
        (Side::To, None) => (1, 0),
    }
}

/// The Contributions of a batch of writes recorded at `t` under `rule`.
fn write_contributions(
    t: usize,
    rule: Rule,
    ws: &[Write],
) -> impl Iterator<Item = Contribution> + '_ {
    ws.iter().enumerate().flat_map(move |(ord, w)| {
        w.values.iter().map(move |&(property, value)| Contribution {
            node: w.node,
            episode: w.episode,
            property,
            value,
            valid: w.valid,
            tx: t,
            ord,
            rule,
        })
    })
}

/// Stores a statement of a bound of the Version of Node `node` that holds at
/// `day`, at transaction `t`, and returns whether the Store accepts it
/// (`gnomon.state_bound_of`). It states that bound of every Contribution of
/// the Node that counts and has it, as its bound statements leave it, on
/// either side: so the Version and its neighbour move together. Stating the
/// bound the Version has stores nothing. It is refused where no Version holds
/// at `day`, where the Version or one of those Contributions would be left
/// empty, where no Contribution has the bound, and where the Episode is
/// retracted (ADR-0028).
fn state_bound(c: &Case, s: &mut Stored, t: usize, tx: &Tx) -> bool {
    let Tx::StateBound {
        node,
        episode,
        day,
        side,
        at,
    } = *tx
    else {
        return false;
    };
    if !values_at(c, s, t, node, day).iter().any(Option::is_some) {
        return false;
    }
    let (start, end) = (
        version_start(c, s, t, node, day),
        version_end(c, s, t, node, day),
    );
    let old = match side {
        Side::From => start,
        Side::To => end,
    };
    if old == Some(at) {
        return true;
    }
    // A Valid time is non-empty when its start is before its end.
    let empty =
        |from: Option<Day>, to: Option<Day>| matches!((from, to), (Some(f), Some(t)) if f >= t);
    let moved = |v: ValidTime, side: Side| match side {
        Side::From => empty(Some(at), v.stop),
        Side::To => empty(v.start, Some(at)),
    };
    if moved(ValidTime { start, stop: end }, side) {
        return false;
    }
    let none = Erased::default();
    let old = instant(side, old);
    let stated: Vec<(usize, Side, ValidTime)> = s
        .contributions
        .iter()
        .enumerate()
        .filter(|&(_, x)| x.node == node && counts(c, s, &none, t, x))
        .flat_map(|(i, _)| {
            let v = valid(c, s, &none, t, i);
            [(i, Side::From, v), (i, Side::To, v)]
        })
        .filter(|&(_, side, v)| {
            let bound = match side {
                Side::From => v.start,
                Side::To => v.stop,
            };
            instant(side, bound) == old
        })
        .collect();
    if stated.is_empty()
        || stated.iter().any(|&(_, side, v)| moved(v, side))
        || s.retracted_by(episode, t)
    {
        return false;
    }
    let rule = s.rule;
    s.bounds.extend(
        stated
            .into_iter()
            .enumerate()
            .map(|(ord, (contribution, side, _))| BoundStatement {
                contribution,
                episode,
                side,
                at,
                tx: t,
                ord,
                rule,
            }),
    );
    true
}

/// Stores transaction `t`, and returns whether the Store accepts it. A
/// retracted Episode takes no new Contribution (ADR-0028), so the Store
/// refuses a whole batch that cites one. An End of validity needs a current
/// Version that holds across its day, not one that starts there. It is held as
/// nulls, from its day to the end of that Version, of each property of that
/// Version, at its Episode's rank. Every row records the rule in force.
fn step(c: &Case, s: &mut Stored, t: usize, tx: &Tx) -> bool {
    match *tx {
        Tx::Writes(ref ws) => {
            if ws.iter().any(|w| s.retracted_by(w.episode, t)) {
                return false;
            }
            s.contributions.extend(write_contributions(t, s.rule, ws));
            true
        }
        Tx::EndValidity { node, episode, at } => {
            let here = values_at(c, s, t, node, at);
            if s.retracted_by(episode, t)
                || !here.iter().any(Option::is_some)
                || values_at(c, s, t, node, at - 1) != here
            {
                return false;
            }
            let valid = ValidTime {
                start: Some(at),
                stop: version_end(c, s, t, node, at),
            };
            let nulls = Property::ALL
                .into_iter()
                .zip(here)
                .filter(|(_, v)| v.is_some())
                .map(|(property, _)| Contribution {
                    node,
                    episode,
                    property,
                    value: None,
                    valid,
                    tx: t,
                    ord: 0,
                    rule: s.rule,
                });
            s.contributions.extend(nulls);
            true
        }
        Tx::RetractEpisode(e) => {
            if !s.retracted_by(e, t) {
                s.retractions.push((e, t));
            }
            true
        }
        Tx::SetRule(rule) => {
            s.rule = rule;
            true
        }
        Tx::StateBound { .. } => state_bound(c, s, t, tx),
    }
}

/// Whether the Store accepts each transaction, and what the whole sequence
/// stores.
pub fn elaborate(c: &Case) -> (Vec<bool>, Stored) {
    let mut s = Stored {
        rule: c.rule,
        ..Stored::default()
    };
    let accepted = c
        .sequence
        .iter()
        .enumerate()
        .map(|(t, tx)| step(c, &mut s, t, tx))
        .collect();
    (accepted, s)
}

/// What the whole sequence stores.
pub fn stored(c: &Case) -> Stored {
    elaborate(c).1
}

impl Tx {
    /// The transaction as if Episode `e` never existed. Its writes keep their
    /// place in the batch with nothing stated, so write order stays aligned,
    /// and its other transactions become empty batches, so Recorded times stay
    /// aligned.
    fn without(&self, e: usize) -> Tx {
        match *self {
            Tx::Writes(ref ws) => Tx::Writes(
                ws.iter()
                    .map(|w| Write {
                        values: if w.episode == e {
                            vec![]
                        } else {
                            w.values.clone()
                        },
                        ..*w
                    })
                    .collect(),
            ),
            Tx::EndValidity { episode, .. } | Tx::StateBound { episode, .. } if episode == e => {
                Tx::Writes(vec![])
            }
            Tx::RetractEpisode(x) if x == e => Tx::Writes(vec![]),
            Tx::EndValidity { .. }
            | Tx::StateBound { .. }
            | Tx::RetractEpisode(_)
            | Tx::SetRule(_) => self.clone(),
        }
    }
}

/// What the model expects of a case before the first Erasure, or after one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Step {
    /// Whether each Edge of the case remains.
    pub edges: Vec<bool>,
    /// `reads[k - 1][node][day]` is the read after `k` transactions.
    pub reads: Vec<Vec<Vec<Read>>>,
}

/// What the model expects of a case and its Erasures.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Outcome {
    /// Whether the Store accepts each transaction.
    pub accepted: Vec<bool>,
    /// `steps[0]` is before any Erasure and `steps[n]` after the first `n`.
    pub steps: Vec<Step>,
}

/// The whole case run through the model: the Erasures come after the
/// sequence, in order, and every Node is read at each day from 0 to
/// `last_day`.
pub fn run(c: &Case, erasures: &[Erasure], last_day: u32) -> Outcome {
    let (accepted, s) = elaborate(c);
    let step = |er: &Erased| Step {
        edges: (0..c.edges.len()).map(|i| edge_remains(c, er, i)).collect(),
        reads: (1..=c.sequence.len())
            .map(|k| {
                (0..c.node_scopes.len())
                    .map(|node| {
                        (0..=last_day)
                            .map(|d| read_at(c, &s, er, k, node, Day::from(d)))
                            .collect()
                    })
                    .collect()
            })
            .collect(),
    };
    let mut er = Erased::default();
    let mut steps = vec![step(&er)];
    for &erasure in erasures {
        er = er.erase(erasure);
        steps.push(step(&er));
    }
    Outcome { accepted, steps }
}
