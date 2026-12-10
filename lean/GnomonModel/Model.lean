/-
PROTOTYPE (branch prototype/lean-merge-model). Throwaway: answers whether a
Lean model can replace the Rust oracles of the property tests.

A point-wise specification of the merge (ADR-0007): for each property, Node,
known-at and valid-at instant, the winner is chosen from the Contributions in
effect. It does not model the SQL's segments, window functions or replay.

Time is whole days. Recorded time is the index of a transaction in the
sequence, and every transaction has committed. A read "after `k`
transactions" sees the first `k`.
-/
namespace Gnomon

/-- A day of the Valid-time axis. -/
abbrev Day := Int

/-- A half-open Valid time `[start, stop)` (ADR-0008). An unknown start
(`none`) reads as open, and `none` as the end is the open end. -/
structure ValidTime where
  start : Option Day
  stop : Option Day
  deriving Repr, DecidableEq

def ValidTime.covers (v : ValidTime) (d : Day) : Bool :=
  (match v.start with | none => true | some f => decide (f ≤ d)) &&
  (match v.stop with | none => true | some t => decide (d < t))

inductive Property
  | name
  | aliases
  deriving Repr, DecidableEq

def Property.all : List Property := [.name, .aliases]

/-- A stated value, or `none` for a JSON null, which ends the property over
its Valid time. Values are opaque tokens. -/
abbrev Value := Option String

structure Episode where
  scope : Nat
  reference : Int
  authority : Int
  deriving Repr, Inhabited

/-- One write of a batch: a Node, the Episode it cites, a Valid time and the
properties it states. -/
structure Write where
  node : Nat
  episode : Nat
  valid : ValidTime
  values : List (Property × Value)
  deriving Repr

/-- One transaction of the sequence. -/
inductive Tx
  /-- A batch of writes to Nodes, in one transaction. -/
  | writes (ws : List Write)
  /-- An End of validity of a Node at a day, citing an Episode. -/
  | endValidity (node episode : Nat) (at_ : Day)
  /-- Retract Episode. -/
  | retractEpisode (episode : Nat)
  deriving Repr

/-- An Edge: its Scope and its endpoints. The first Episode of its Scope
wrote it. -/
structure EdgeAt where
  scope : Nat
  source : Nat
  target : Nat
  deriving Repr

structure Case where
  ranked : Bool
  episodes : List Episode
  nodeScopes : List Nat
  edges : List EdgeAt
  sequence : List Tx
  deriving Repr

def Case.ep (c : Case) (e : Nat) : Episode := c.episodes.getD e default

/-- A Contribution as stored: a value or a null of one Episode for one
property of a Node over a Valid time. `tx` is its Recorded time and `ord` its
write order within the transaction. -/
structure Contribution where
  node : Nat
  episode : Nat
  property : Property
  value : Value
  valid : ValidTime
  tx : Nat
  ord : Nat
  deriving Repr, DecidableEq

/-- What the sequence stored: the Contributions, and each Episode Retraction
as (Episode, Recorded time). -/
structure Stored where
  contributions : List Contribution := []
  retractions : List (Nat × Nat) := []
  deriving Repr

/-- What the Erasures so far erased. Erasure deletes rows: an erased
Episode's Contributions, statements and Episode Retraction are gone, and what
remains is merged again (ADR-0007). -/
structure Erased where
  episodes : List Nat := []
  nodes : List Nat := []
  edges : List Nat := []
  scopes : List Nat := []
  deriving Repr

def Erased.eraseEpisode (er : Erased) (e : Nat) : Erased :=
  { er with episodes := e :: er.episodes }

def Erased.episodeGone (c : Case) (er : Erased) (e : Nat) : Bool :=
  er.episodes.contains e || er.scopes.contains (c.ep e).scope

def Erased.nodeGone (c : Case) (er : Erased) (n : Nat) : Bool :=
  er.nodes.contains n || er.scopes.contains (c.nodeScopes.getD n 0)

/-- Whether Episode `e` is retracted for a read after `k` transactions. -/
def Stored.retractedBy (s : Stored) (e k : Nat) : Bool :=
  s.retractions.any fun (e', r) => e' == e && decide (r < k)

/-- Whether a Contribution counts in a read after `k` transactions: it was
recorded by then, its Episode remains and is not retracted by then. -/
def counts (c : Case) (s : Stored) (er : Erased) (k : Nat) (x : Contribution) : Bool :=
  decide (x.tx < k) && !er.episodeGone c x.episode && !s.retractedBy x.episode k

/-- The merge order: under ranked merge Authority first, then Reference time,
then Recorded time, then write order. The greatest wins. -/
def key (c : Case) (x : Contribution) : Int × Int × Nat × Nat :=
  ((if c.ranked then (c.ep x.episode).authority else 0), (c.ep x.episode).reference, x.tx, x.ord)

/-- Strict lexicographic order on merge keys. -/
def keyLt (a b : Int × Int × Nat × Nat) : Bool :=
  decide (a.1 < b.1) || (decide (a.1 = b.1) &&
    (decide (a.2.1 < b.2.1) || (decide (a.2.1 = b.2.1) &&
      (decide (a.2.2.1 < b.2.2.1) || (decide (a.2.2.1 = b.2.2.1) &&
        decide (a.2.2.2 < b.2.2.2))))))

/-- The greatest Contribution by merge key, the first of equals. -/
def maxByKey (c : Case) : List Contribution → Option Contribution
  | [] => none
  | x :: xs =>
    match maxByKey c xs with
    | none => some x
    | some y => if keyLt (key c x) (key c y) then some y else some x

/-- The Contributions in effect for one property of a Node at a day. -/
def candidates (c : Case) (s : Stored) (er : Erased) (k node : Nat) (p : Property) (d : Day) :
    List Contribution :=
  s.contributions.filter fun x =>
    x.node == node && x.property == p && x.valid.covers d && counts c s er k x

/-- The winning Contribution of a property, if any. -/
def winner (c : Case) (s : Stored) (er : Erased) (k node : Nat) (p : Property) (d : Day) :
    Option Contribution :=
  maxByKey c (candidates c s er k node p d)

/-- The value of a property at a day: the winner's, where a null is none. -/
def valueAt (c : Case) (s : Stored) (er : Erased) (k node : Nat) (p : Property) (d : Day) : Value :=
  (winner c s er k node p d).bind (·.value)

/-- An As-of read of a Node: the values of the Version at the day, empty
where there is none. -/
def readAt (c : Case) (s : Stored) (er : Erased) (k node : Nat) (d : Day) : List (Property × String) :=
  if er.nodeGone c node then [] else
  Property.all.filterMap fun p => (valueAt c s er k node p d).map (p, ·)

/-- Whether Edge `i` remains: not erased, nor its Scope, an endpoint, or the
Episode that wrote it. -/
def edgeRemains (c : Case) (er : Erased) (i : Nat) : Bool :=
  match c.edges[i]? with
  | none => false
  | some ed =>
    let writer := (c.episodes.findIdx? (·.scope == ed.scope)).getD 0
    !(er.edges.contains i || er.scopes.contains ed.scope || er.nodeGone c ed.source ||
      er.nodeGone c ed.target || er.episodeGone c writer)

/-! ## Elaboration: what each transaction stores -/

/-- The values of a Node at a day after the first `t` transactions, nothing
erased. -/
def valuesAt (c : Case) (s : Stored) (t node : Nat) (d : Day) : List Value :=
  Property.all.map fun p => valueAt c s {} t node p d

/-- The end of the Version of Node `node` that holds at `d` after `t`
transactions: the first bound after `d` where the values change, or the open
end. Values change only at a bound of a Contribution, and every bound is a
whole day. Only the bounds of Contributions in effect are looked at, since
no other can change a value. -/
def versionEnd (c : Case) (s : Stored) (t node : Nat) (d : Day) : Option Day :=
  let here := valuesAt c s t node d
  let bounds := (s.contributions.filter fun x => x.node == node && counts c s {} t x).flatMap fun x =>
    [x.valid.start, x.valid.stop].filterMap id
  bounds.foldl (fun acc b =>
    if decide (d < b) && valuesAt c s t node b != here then
      match acc with
      | none => some b
      | some a => some (min a b)
    else acc) none

/-- The Contributions of a batch of writes recorded at `t`. -/
def writeContributions (t : Nat) (ws : List Write) : List Contribution :=
  (List.range ws.length).zip ws |>.flatMap fun (i, w) =>
    w.values.map fun (p, v) =>
      { node := w.node, episode := w.episode, property := p, value := v, valid := w.valid,
        tx := t, ord := i }

/-- Stores transaction `t`. Returns whether the Store accepts it, and what is
stored after it. A retracted Episode takes no new Contribution (ADR-0028). An
End of validity needs a current Version that holds across its day, not one
that starts there. It is held as nulls, from its day to the end of that
Version, of each property of that Version, at its Episode's rank. -/
def step (c : Case) (s : Stored) (t : Nat) : Tx → Bool × Stored
  | .writes ws =>
    if ws.any (fun w => s.retractedBy w.episode t) then (false, s)
    else (true, { s with contributions := s.contributions ++ writeContributions t ws })
  | .endValidity node e d =>
    let here := valuesAt c s t node d
    if s.retractedBy e t || !(here.any Option.isSome) || valuesAt c s t node (d - 1) != here then
      (false, s)
    else
      let stop := versionEnd c s t node d
      let nulls := (Property.all.zip here).filterMap fun (p, v) =>
        v.map fun _ =>
          { node := node, episode := e, property := p, value := none,
            valid := { start := some d, stop := stop }, tx := t, ord := 0 }
      (true, { s with contributions := s.contributions ++ nulls })
  | .retractEpisode e =>
    if s.retractedBy e t then (true, s)
    else (true, { s with retractions := s.retractions ++ [(e, t)] })

/-- Runs transactions from Recorded time `t` on. -/
def elaborateFrom (c : Case) : Nat → Stored → List Tx → List Bool × Stored
  | _, s, [] => ([], s)
  | t, s, tx :: rest =>
    let (ok, s') := step c s t tx
    let (oks, s'') := elaborateFrom c (t + 1) s' rest
    (ok :: oks, s'')

/-- Whether the Store accepts each transaction, and what the whole sequence
stores. -/
def elaborate (c : Case) : List Bool × Stored :=
  elaborateFrom c 0 {} c.sequence

def stored (c : Case) : Stored := (elaborate c).2

/-! ## A sequence as if an Episode never existed -/

/-- A transaction as if Episode `e` never existed. Its writes keep their place
in the batch with nothing stated, so write order stays aligned, and its other
transactions become empty batches, so Recorded times stay aligned. -/
def Tx.without (e : Nat) : Tx → Tx
  | .writes ws => .writes (ws.map fun w => if w.episode == e then { w with values := [] } else w)
  | .endValidity n e' d => if e' == e then .writes [] else .endValidity n e' d
  | .retractEpisode e' => if e' == e then .writes [] else .retractEpisode e'

def Case.withoutEpisode (c : Case) (e : Nat) : Case :=
  { c with sequence := c.sequence.map (Tx.without e) }

end Gnomon
