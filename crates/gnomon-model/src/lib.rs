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
//! [`run`] is what the Erasure property test compares the database with. The
//! rest is public for the property tests of the model, `tests/properties.rs`.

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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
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
    /// Whether the merge ranks by Authority first.
    pub ranked: bool,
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
/// of a Node over a Valid time. `tx` is its Recorded time and `ord` its write
/// order within the transaction.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Contribution {
    pub node: usize,
    pub episode: usize,
    pub property: Property,
    pub value: Value,
    pub valid: ValidTime,
    pub tx: usize,
    pub ord: usize,
}

/// What the sequence stored.
#[derive(Clone, Debug, Default)]
pub struct Stored {
    pub contributions: Vec<Contribution>,
    /// Each Episode Retraction, as (Episode, Recorded time).
    pub retractions: Vec<(usize, usize)>,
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
pub fn counts(c: &Case, s: &Stored, er: &Erased, k: usize, x: &Contribution) -> bool {
    x.tx < k && !er.episode_gone(c, x.episode) && !s.retracted_by(x.episode, k)
}

/// A merge key. Tuples order lexicographically.
pub type Key = (i64, i64, usize, usize);

/// The merge order: under ranked merge Authority first, then Reference time,
/// then Recorded time, then write order. The greatest wins.
pub fn key(c: &Case, x: &Contribution) -> Key {
    let ep = c.ep(x.episode);
    let authority = if c.ranked { ep.authority } else { 0 };
    (authority, ep.reference, x.tx, x.ord)
}

/// The greatest Contribution by merge key, the first of equals.
/// `Iterator::max_by_key` takes the last, so this folds.
fn max_by_key(c: &Case, xs: Vec<Contribution>) -> Option<Contribution> {
    xs.into_iter()
        .reduce(|best, x| if key(c, &best) < key(c, &x) { x } else { best })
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
        .filter(|x| {
            x.node == node && x.property == p && x.valid.covers(d) && counts(c, s, er, k, x)
        })
        .copied()
        .collect()
}

/// The winning Contribution of a property, if any.
pub fn winner(
    c: &Case,
    s: &Stored,
    er: &Erased,
    k: usize,
    node: usize,
    p: Property,
    d: Day,
) -> Option<Contribution> {
    max_by_key(c, candidates(c, s, er, k, node, p, d))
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

/// The end of the Version of Node `node` that holds at `d` after `t`
/// transactions: the first bound after `d` where the values change, or the
/// open end. Values change only at a bound of a Contribution in effect, and
/// every bound is a whole day.
fn version_end(c: &Case, s: &Stored, t: usize, node: usize, d: Day) -> Option<Day> {
    let none = Erased::default();
    let here = values_at(c, s, t, node, d);
    s.contributions
        .iter()
        .filter(|x| x.node == node && counts(c, s, &none, t, x))
        .flat_map(|x| [x.valid.start, x.valid.stop])
        .flatten()
        .filter(|&b| d < b && values_at(c, s, t, node, b) != here)
        .min()
}

/// The Contributions of a batch of writes recorded at `t`.
fn write_contributions(t: usize, ws: &[Write]) -> impl Iterator<Item = Contribution> + '_ {
    ws.iter().enumerate().flat_map(move |(ord, w)| {
        w.values.iter().map(move |&(property, value)| Contribution {
            node: w.node,
            episode: w.episode,
            property,
            value,
            valid: w.valid,
            tx: t,
            ord,
        })
    })
}

/// Stores transaction `t`, and returns whether the Store accepts it. A
/// retracted Episode takes no new Contribution (ADR-0028), so the Store
/// refuses a whole batch that cites one. An End of validity needs a current
/// Version that holds across its day, not one that starts there. It is held as
/// nulls, from its day to the end of that Version, of each property of that
/// Version, at its Episode's rank.
fn step(c: &Case, s: &mut Stored, t: usize, tx: &Tx) -> bool {
    match *tx {
        Tx::Writes(ref ws) => {
            if ws.iter().any(|w| s.retracted_by(w.episode, t)) {
                return false;
            }
            s.contributions.extend(write_contributions(t, ws));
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
    }
}

/// Whether the Store accepts each transaction, and what the whole sequence
/// stores.
pub fn elaborate(c: &Case) -> (Vec<bool>, Stored) {
    let mut s = Stored::default();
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
            Tx::EndValidity { episode, .. } if episode == e => Tx::Writes(vec![]),
            Tx::RetractEpisode(x) if x == e => Tx::Writes(vec![]),
            Tx::EndValidity { .. } | Tx::RetractEpisode(_) => self.clone(),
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
