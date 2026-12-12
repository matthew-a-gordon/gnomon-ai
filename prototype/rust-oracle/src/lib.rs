//! Spike: `lean/GnomonModel/Model.lean` ported line for line to Rust, to
//! learn whether proptests of the model itself find what the Lean theorems
//! found. Throwaway: not part of the workspace.

pub type Day = i64;

/// A half-open Valid time `[start, stop)`. `None` as the start is the
/// unknown start, read as open, and `None` as the stop is the open end.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ValidTime {
    pub start: Option<Day>,
    pub stop: Option<Day>,
}

impl ValidTime {
    pub fn covers(&self, d: Day) -> bool {
        self.start.is_none_or(|f| f <= d) && self.stop.is_none_or(|t| d < t)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Property {
    Name,
    Aliases,
}

pub const ALL: [Property; 2] = [Property::Name, Property::Aliases];

/// A stated value, or `None` for a null.
pub type Value = Option<&'static str>;

#[derive(Clone, Copy, Debug, Default)]
pub struct Episode {
    pub scope: usize,
    pub reference: i64,
    pub authority: i64,
}

#[derive(Clone, Debug)]
pub struct Write {
    pub node: usize,
    pub episode: usize,
    pub valid: ValidTime,
    pub values: Vec<(Property, Value)>,
}

#[derive(Clone, Debug)]
pub enum Tx {
    Writes(Vec<Write>),
    EndValidity { node: usize, episode: usize, at: Day },
    RetractEpisode(usize),
}

#[derive(Clone, Debug)]
pub struct Case {
    pub ranked: bool,
    pub episodes: Vec<Episode>,
    pub node_scopes: Vec<usize>,
    pub sequence: Vec<Tx>,
}

impl Case {
    pub fn ep(&self, e: usize) -> Episode {
        self.episodes.get(e).copied().unwrap_or_default()
    }

    /// The case as if Episode `e` never existed (`Case.withoutEpisode`).
    pub fn without_episode(&self, e: usize) -> Case {
        Case {
            sequence: self.sequence.iter().map(|t| t.without(e)).collect(),
            ..self.clone()
        }
    }
}

impl Tx {
    fn without(&self, e: usize) -> Tx {
        match self {
            Tx::Writes(ws) => Tx::Writes(
                ws.iter()
                    .map(|w| {
                        if w.episode == e {
                            Write { values: vec![], ..w.clone() }
                        } else {
                            w.clone()
                        }
                    })
                    .collect(),
            ),
            Tx::EndValidity { episode, .. } if *episode == e => Tx::Writes(vec![]),
            Tx::RetractEpisode(r) if *r == e => Tx::Writes(vec![]),
            other => other.clone(),
        }
    }
}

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

#[derive(Clone, Debug, Default)]
pub struct Stored {
    pub contributions: Vec<Contribution>,
    /// (Episode, Recorded time) of each Episode Retraction.
    pub retractions: Vec<(usize, usize)>,
}

impl Stored {
    pub fn retracted_by(&self, e: usize, k: usize) -> bool {
        self.retractions.iter().any(|&(r, t)| r == e && t < k)
    }
}

#[derive(Clone, Debug, Default)]
pub struct Erased {
    pub episodes: Vec<usize>,
    pub nodes: Vec<usize>,
    pub edges: Vec<usize>,
    pub scopes: Vec<usize>,
}

impl Erased {
    pub fn erase_episode(&self, e: usize) -> Erased {
        let mut er = self.clone();
        er.episodes.insert(0, e);
        er
    }

    pub fn episode_gone(&self, c: &Case, e: usize) -> bool {
        self.episodes.contains(&e) || self.scopes.contains(&c.ep(e).scope)
    }

    pub fn node_gone(&self, c: &Case, n: usize) -> bool {
        self.nodes.contains(&n) || self.scopes.contains(&c.node_scopes.get(n).copied().unwrap_or(0))
    }
}

pub fn counts(c: &Case, s: &Stored, er: &Erased, k: usize, x: &Contribution) -> bool {
    x.tx < k && !er.episode_gone(c, x.episode) && !s.retracted_by(x.episode, k)
}

/// The merge order. Rust's tuple order is `keyLt`'s lexicographic order.
pub type Key = (i64, i64, usize, usize);

pub fn key(c: &Case, x: &Contribution) -> Key {
    let ep = c.ep(x.episode);
    (if c.ranked { ep.authority } else { 0 }, ep.reference, x.tx, x.ord)
}

/// The greatest by key, the first of equals (`maxByKey`).
fn max_by_key(c: &Case, xs: &[Contribution]) -> Option<Contribution> {
    let mut best: Option<Contribution> = None;
    for x in xs.iter().rev() {
        best = match best {
            Some(y) if key(c, x) < key(c, &y) => Some(y),
            _ => Some(*x),
        };
    }
    best
}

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
        .filter(|x| x.node == node && x.property == p && x.valid.covers(d) && counts(c, s, er, k, x))
        .copied()
        .collect()
}

pub fn winner(
    c: &Case,
    s: &Stored,
    er: &Erased,
    k: usize,
    node: usize,
    p: Property,
    d: Day,
) -> Option<Contribution> {
    max_by_key(c, &candidates(c, s, er, k, node, p, d))
}

pub fn value_at(c: &Case, s: &Stored, er: &Erased, k: usize, node: usize, p: Property, d: Day) -> Value {
    winner(c, s, er, k, node, p, d).and_then(|w| w.value)
}

pub type Read = Vec<(Property, &'static str)>;

/// An As-of read of a Node after `k` transactions at day `d`.
pub fn read_at(c: &Case, s: &Stored, er: &Erased, k: usize, node: usize, d: Day) -> Read {
    if er.node_gone(c, node) {
        return vec![];
    }
    ALL.iter()
        .filter_map(|&p| value_at(c, s, er, k, node, p, d).map(|v| (p, v)))
        .collect()
}

fn values_at(c: &Case, s: &Stored, t: usize, node: usize, d: Day) -> Vec<Value> {
    let none = Erased::default();
    ALL.iter().map(|&p| value_at(c, s, &none, t, node, p, d)).collect()
}

fn version_end(c: &Case, s: &Stored, t: usize, node: usize, d: Day) -> Option<Day> {
    let none = Erased::default();
    let here = values_at(c, s, t, node, d);
    let mut acc: Option<Day> = None;
    for x in s.contributions.iter().filter(|x| x.node == node && counts(c, s, &none, t, x)) {
        for b in [x.valid.start, x.valid.stop].into_iter().flatten() {
            if d < b && values_at(c, s, t, node, b) != here {
                acc = Some(acc.map_or(b, |a| a.min(b)));
            }
        }
    }
    acc
}

fn write_contributions(t: usize, ws: &[Write]) -> Vec<Contribution> {
    ws.iter()
        .enumerate()
        .flat_map(|(i, w)| {
            w.values.iter().map(move |&(p, v)| Contribution {
                node: w.node,
                episode: w.episode,
                property: p,
                value: v,
                valid: w.valid,
                tx: t,
                ord: i,
            })
        })
        .collect()
}

/// Stores transaction `t`: whether the Store accepts it, and what is stored.
pub fn step(c: &Case, s: &Stored, t: usize, tx: &Tx) -> (bool, Stored) {
    match *tx {
        Tx::Writes(ref ws) => {
            if ws.iter().any(|w| s.retracted_by(w.episode, t)) {
                (false, s.clone())
            } else {
                let mut s2 = s.clone();
                s2.contributions.extend(write_contributions(t, ws));
                (true, s2)
            }
        }
        Tx::EndValidity { node, episode, at } => {
            let here = values_at(c, s, t, node, at);
            if s.retracted_by(episode, t)
                || !here.iter().any(Option::is_some)
                || values_at(c, s, t, node, at - 1) != here
            {
                return (false, s.clone());
            }
            let stop = version_end(c, s, t, node, at);
            let mut s2 = s.clone();
            for (&p, v) in ALL.iter().zip(&here) {
                if v.is_some() {
                    s2.contributions.push(Contribution {
                        node,
                        episode,
                        property: p,
                        value: None,
                        valid: ValidTime { start: Some(at), stop },
                        tx: t,
                        ord: 0,
                    });
                }
            }
            (true, s2)
        }
        Tx::RetractEpisode(e) => {
            if s.retracted_by(e, t) {
                (true, s.clone())
            } else {
                let mut s2 = s.clone();
                s2.retractions.push((e, t));
                (true, s2)
            }
        }
    }
}

pub fn elaborate(c: &Case) -> (Vec<bool>, Stored) {
    let mut s = Stored::default();
    let mut oks = vec![];
    for (t, tx) in c.sequence.iter().enumerate() {
        let (ok, s2) = step(c, &s, t, tx);
        oks.push(ok);
        s = s2;
    }
    (oks, s)
}

pub fn stored(c: &Case) -> Stored {
    elaborate(c).1
}
