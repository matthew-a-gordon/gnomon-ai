/-
The JSON the Erasure property test sends on stdin and reads back on stdout.

Input:
  { "ranked": bool,
    "episodes": [{"scope": n, "reference": day, "authority": int}],
    "node_scopes": [n], "edges": [{"scope": n, "source": n, "target": n}],
    "sequence": [ {"writes": [{"node": n, "episode": n, "from": day|null,
                               "to": day|null, "values": {"name": tok|null, ...}}]}
                | {"end_validity": {"node": n, "episode": n, "at": day}}
                | {"retract_episode": n} ],
    "erasures": [{"episode": n} | {"node": n} | {"edge": n} | {"scope": n}],
    "days": last day read }

Days are integers; a null `from` is the unknown start and a null `to` the
open end. A property missing from `values` is not stated; a null is a null.

Output:
  { "accepted": [bool per transaction],
    "steps": [ {"edges": [bool], "reads": [[[{"name": tok, ...} | null]]]} ] }

`steps[0]` is before any Erasure and `steps[s]` after the first `s`.
`reads[k-1][node][day]` is the read after `k` transactions.
-/
import Lean.Data.Json
import GnomonModel.Model

namespace Gnomon
open Lean (Json)

def field (j : Json) (k : String) : Except String Json := j.getObjVal? k

def natField (j : Json) (k : String) : Except String Nat := do (← field j k).getNat?

def intField (j : Json) (k : String) : Except String Int := do (← field j k).getInt?

def optDay (j : Json) (k : String) : Except String (Option Day) := do
  match ← field j k with
  | .null => pure none
  | v => some <$> v.getInt?

def arrField (j : Json) (k : String) : Except String (List Json) := do
  pure (← (← field j k).getArr?).toList

def propName : Property → String
  | .name => "name"
  | .aliases => "aliases"

def parseValues (j : Json) : Except String (List (Property × Value)) :=
  Property.all.filterMapM fun p =>
    match j.getObjVal? (propName p) with
    | .error _ => pure none
    | .ok .null => pure (some (p, none))
    | .ok v => do pure (some (p, some (← v.getStr?)))

def parseWrite (j : Json) : Except String Write := do
  pure { node := ← natField j "node", episode := ← natField j "episode",
         valid := { start := ← optDay j "from", stop := ← optDay j "to" },
         values := ← parseValues (← field j "values") }

def parseTx (j : Json) : Except String Tx :=
  match field j "writes", field j "end_validity", field j "retract_episode" with
  | .ok ws, _, _ => do .writes <$> ((← ws.getArr?).toList.mapM parseWrite)
  | _, .ok e, _ => do pure (.endValidity (← natField e "node") (← natField e "episode") (← intField e "at"))
  | _, _, .ok e => do .retractEpisode <$> e.getNat?
  | _, _, _ => .error s!"unknown transaction {j.compress}"

def parseCase (j : Json) : Except String Case := do
  let episodes ← (← arrField j "episodes").mapM fun e => do
    pure ({ scope := ← natField e "scope", reference := ← intField e "reference",
            authority := ← intField e "authority" } : Episode)
  let edges ← (← arrField j "edges").mapM fun e => do
    pure ({ scope := ← natField e "scope", source := ← natField e "source",
            target := ← natField e "target" } : EdgeAt)
  pure { ranked := ← (← field j "ranked").getBool?, episodes,
         nodeScopes := ← (← arrField j "node_scopes").mapM (·.getNat?), edges,
         sequence := ← (← arrField j "sequence").mapM parseTx }

/-- Adds one Erasure to what is erased. -/
def parseErasure (er : Erased) (j : Json) : Except String Erased :=
  match natField j "episode", natField j "node", natField j "edge", natField j "scope" with
  | .ok n, _, _, _ => pure { er with episodes := n :: er.episodes }
  | _, .ok n, _, _ => pure { er with nodes := n :: er.nodes }
  | _, _, .ok n, _ => pure { er with edges := n :: er.edges }
  | _, _, _, .ok n => pure { er with scopes := n :: er.scopes }
  | _, _, _, _ => .error s!"unknown Erasure {j.compress}"

def readJson (r : List (Property × String)) : Json :=
  if r.isEmpty then .null else Json.mkObj (r.map fun (p, v) => (propName p, Json.str v))

def stepJson (c : Case) (s : Stored) (er : Erased) (lastDay : Nat) : Json :=
  let txs := c.sequence.length
  let reads := (List.range txs).map fun k =>
    Json.arr ((List.range c.nodeScopes.length).map fun n =>
      Json.arr ((List.range (lastDay + 1)).map fun d =>
        readJson (readAt c s er (k + 1) n (Int.ofNat d))).toArray).toArray
  Json.mkObj [
    ("edges", Json.arr ((List.range c.edges.length).map fun i =>
      Json.bool (edgeRemains c er i)).toArray),
    ("reads", Json.arr reads.toArray)]

def run (input : String) : Except String Json := do
  let j ← Json.parse input
  let c ← parseCase j
  let lastDay ← natField j "days"
  let (accepted, s) := elaborate c
  let erasures ← arrField j "erasures"
  let (_, ers) ← erasures.foldlM (fun (er, acc) e => do
    let er' ← parseErasure er e
    pure (er', acc ++ [er'])) (({} : Erased), [({} : Erased)])
  pure (Json.mkObj [
    ("accepted", Json.arr (accepted.map Json.bool).toArray),
    ("steps", Json.arr (ers.map (stepJson c s · lastDay)).toArray)])

end Gnomon
