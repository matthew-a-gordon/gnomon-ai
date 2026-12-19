# Kinds, Nodes, Edges and statements

`erase_episode.rs` is described in [Erasure](erasure.md).

- `crates/gnomon/tests/add_episode_verb.rs` is seam 1 for the verb of a root Edge (#434, ADR-0048),
  through `add_episode` with a scripted model. An identical verb, ignoring case and spacing, is cited
  on the held Edge with no model call. A paraphrase or a reversed statement is that Edge when the
  model names it, and keeps its direction and verb. Two verbs between the same Nodes are two Edges,
  also within one Episode. A changed relation ends the old Edge only when the Episode states when.
  The verb is recomputed on Erasure, only an Edge of the Episode's Scope can match, no other Edge
  Kind takes a verb, and `context` returns it. A restatement is kept when the same Episode ends the
  Edge it restates, two statements of one held Edge list it once, and a blank verb keeps the Edge
  without one.
- `crates/gnomon/tests/kinds.rs` is seam 1 for Kind registration: registering and reading Kinds, and
  evaluating their compiled rules with `jsonb_path_match`.
- `crates/gnomon/tests/nodes.rs` is seam 1 for Nodes: writing a patch of property values citing an
  Episode, the merge order, same-transaction replacement, As-of reads and Citations.
- `crates/gnomon/tests/precision.rs` is seam 1 for bound precision (ADR-0008): a bound stored as the
  start of its period in UTC, an unknown start reading as open, the `uncertain` marker inside and
  outside an imprecise bound's period, a Refinement within the earlier period, a bound outside it
  recorded as a Correction, the earlier Version staying readable As-of before the statement, and a
  later write keeping a refined bound. It also covers a bound taking the precision of what ends or
  begins there (#94): an End of validity at `year`, `month` and `day` of a Node and of an Edge, a
  later value cutting the earlier Version at its precision, a value written inside a Version cutting
  both neighbours at its own precisions and marking a read inside the new start period `uncertain`,
  `state_bound` refining such an end or start as a Refinement, and an Erasure of an unrelated
  Episode keeping those precisions. Where one Contribution ends and another begins, refining the end
  or the start moves the Version's bound and its neighbour's together (#164). A bound a retracted
  Episode stated, or a Correction of a retracted Episode that begins at the bound, is left out of
  what `state_bound` states, as the merge leaves it out (#165). The bound statement insert check
  leaves out a retracted Episode's bound statements too (#181): a live Episode can state, of a Node
  or of an Edge, the bound a retracted Episode stated, as a Refinement, and a start a retracted
  Episode stated does not make a new end empty. A bound stated again in the transaction that moved
  it is judged against that transaction's own statement, so stating it back where the Contribution
  gave it is a Correction.
- `crates/gnomon/tests/ranked_merge.rs` is seam 1 for ranked merge and Authority (ADR-0007): a
  higher-Authority Contribution beating a later lower one where Valid times overlap and each period
  keeping its own winner where they do not, equal Authority falling back to Reference time then
  Recorded time, an Episode with no Authority ranking as 0, a child Kind turning ranked merge on and
  being refused when it tries to turn it off, a rule change leaving existing Versions alone, and a
  lower-Authority End of validity or bound statement losing and staying held. These tests predate
  Erasure: the ones that show a held statement taking effect delete the higher-Authority Episode's
  rows as the operator and let the Node's next write recompute its current Versions.
  `erase_episode.rs` shows the same through Erasure itself. A bound stated where Contributions meet ranks as one group (#182), on a Node and
  on an Edge: an Episode whose Authority falls between those of two Contributions that meet, or of
  two properties that end together, moves nothing, whether it states the bound earlier or later.
  Erasing or retracting the higher Episode lets the held statement take effect, whether it moves the
  bound earlier or later (#222), and an Episode with Authority at least each Contribution's moves
  both bounds. Retracting a higher-Authority Episode brings back, on a Node, a lower-Authority value
  it outranked, as erasing it does (#222). A held bound statement that another transaction commits
  after a transaction started, on either side, refuses that transaction's bound statement or patch of
  the Node or Edge as a conflict, although it opens no Version (#551). The patch run again leaves the
  Version whole (#259). A bound statement is held only by the Contributions it states: a
  higher-Authority Contribution of another Node does not hold it.
- `crates/gnomon/tests/merge_candidates.rs` is seam 1 for the merge's compute step,
  `gnomon.merge_candidates` (ADR-0007, #583). Called on its own as `gnomon_writer`, over the whole
  timeline, it returns the Versions the merge wrote and writes no row. Over a narrower window it
  does not widen, and it states no precision at a bound no Contribution in the window states. The
  merge fills such a bound's precision from the open Version that starts or ends there, not from a
  Version a Refinement or a write closed, nor from another Node's Version at the same instant. With
  the Version table renamed in a new session, compute returns the same candidates while the merge
  fails, so compute reads no Version. A merge calls compute once: the planner does not run it a
  second time to estimate rows, as it did when the merge read it through `unnest`. What
  compute returns for generated cases is held against the reference model in `erase_oracle.rs`
  ([The reference model](reference-model.md#the-compute-step-against-the-model), #584).
- `crates/gnomon/tests/recorded_merge_rule.rs` is seam 1 for the merge rule each Contribution and
  bound statement records (ADR-0055): the rule its Kind had when the row was written, its own or an
  ancestor's, on Nodes and on Edges, kept when the rule changes later and when an Erasure replays the
  Node. Where one call stores several rows and `set_merge_rule` commits during it, every row holds
  the rule the Kind had when the call began: a write, a Correction, an End of validity, a Retraction
  and a bound statement. A `set_merge_rule` that commits before a write inserts its Version does
  not fail the write (#548). Each bound statement is judged under its own rule: a held one does not
  choose the rule that orders the others on its bound, one recorded under ranked merge can bring
  back an older end of higher Authority past every bound it names, and a statement group is held or
  applied whole under the rule it recorded, whatever the Kind's rule is later.
- `crates/gnomon/tests/edges.rs` is seam 1 for Edges: an Edge with no property values holding over
  its Valid time and citing its Episode, its values going through Contributions and Versions as a
  Node's do, endpoint Kinds the Edge Kind refuses, endpoints in any Scope the caller can see and
  none in another Tenant, each Edge Version's Sentence or none until the Store stores one, traversal
  As-of an instant with the neighbours' Versions then, a Node with no Versions staying while an Edge
  joins it, the batch As-of read of many Nodes, same-transaction replacement, and ranked merge and
  bound statements on Edges. A Scope's Edges, as Community detection reads them, are those joining
  two of its Nodes, with their Sentences. Last, three plan tests in one Scope of 60 Nodes and 120
  Edges with no statistics (`support::graph_plans`), each with nested loops on and off. A traversal
  (#221) reads its Node and its Node's Edges by one index scan of each key and no other Node or Edge
  of the Scope, then each Edge's Version, its Sentence, the neighbour and the neighbour's Version by
  key, so its cost follows the Node's Edges, not the Scope's Nodes and Edges. The batch As-of read of
  3 Nodes, an unknown ID and a Node of a Scope the caller cannot see (#224) reads one index entry of
  `node` for each Node the caller sees and one of `version` for each Version. A read of one Edge,
  and of one Edge Version, reads the Edge, its Version, its Sentence and its two endpoints by key:
  two index entries of `node`.
- `crates/gnomon/tests/reserved_edge_kinds.rs` is seam 1 for the reserved Edge Kinds `same_as` and
  `different_from` (ADR-0012). A fresh deployment, which has granted no one Kind registration, reads
  both as Edge Kinds below `edge`. Each joins `node` to `node` and is symmetric. They read the same
  after the Tenant registers Node Kinds of its own, and in a second Tenant that first appears after
  the migrations ran and registers nothing. The root Kinds and registered Kinds are not symmetric.
  Each reserved Kind joins Nodes of any Kinds. Creating the Edge from B to A after the one from A to
  B returns the same Edge, and its Version then cites both Episodes. A traversal from either Node
  finds it, whether it follows Edges out, in or both, while the root Kind `edge` keeps its
  direction. A reserved Edge from a Node to itself is refused. With the grant, Kind registration
  refuses either name as an Edge Kind, with a definition of its own, below another Edge Kind, or as
  a Node Kind. It refuses a Kind below either, and the merge-rule setter refuses both, so each reads
  back as before. A reserved Edge cites its Episode. A Retraction ends it, and it stays readable
  As-of before. Stating it again from B to A makes the same Edge hold again. Erasing the Edge
  removes it, and either order then addresses one new Edge. Erasing the one Episode that Edge cites
  erases it. Last, two Nodes joined by `same_as` each keep their own values in a read, in the batch
  As-of read and in a traversal.
- `crates/gnomon/tests/statements.rs` is seam 1 for Correction, End of validity and Retraction
  (ADR-0007): a Correction replacing the earlier Version for the same Valid time, an End of validity
  closing what a Version stated at the stated Valid time while it stays current at earlier valid-at
  instants, a Retraction stopping a Version being current, the earlier Version staying readable
  As-of an earlier known-at instant in each case, each statement recording its Episode, an End of
  validity of an Edge leaving it holding no Version whatever property values remain, and, with
  ranked merge on, a lower-Authority statement not ending a higher-Authority Version, staying held,
  and taking effect when the higher-Authority Episode's rows are deleted. These tests predate
  Erasure: the ones that show a held statement taking effect delete an Episode's `contribution`,
  `statement` and `bound_statement` rows as the operator and let the Node's next write recompute its
  current Versions. `erase_episode.rs` shows the same through Erasure itself. Last, a write in a
  transaction that started before another transaction wrote the same Node or Edge is refused with
  `Error::Conflict` and SQLSTATE 40001, whatever committed in between: a bound statement on a Node
  or an Edge, Retract Episode of the Episode that made one or of a Node's only Episode, an End of
  validity or a Retraction (#259). Retract Episode of an Episode whose only statement on the Node is
  a bound statement records no Contribution, and is refused both where it opens a Version and
  closes none and where it closes one and opens none. A held bound statement, which changes no
  Version, refuses the older transaction too (#551). The transaction run again succeeds with the
  merged result. A transaction that started after the other committed, or that wrote the Node
  itself several times, is not refused, and one open while an Erasure commits merges what the
  Erasure left.
- `crates/gnomon/tests/retract_episode.rs` is seam 1 for Retract Episode (ADR-0003, ADR-0007): an
  Episode Retraction closes every current Version, of a Node or an Edge, that cites the Episode,
  whatever other Episodes it also cites (a Valid time split so that one half is shared, a Version
  taking one property from each of two Episodes, and an Edge whose `holds` the creating Episode
  supplies), with the result matched against an Erasure control (#251), and writes no statement. A
  Version another Episode corroborates is left current and unreported, an Erasure replays the
  Episode Retraction, a Version the Episode cites twice is reported once, As-of reads before the
  Episode Retraction still return the Version with no row of the Episode's added or deleted, and a
  second call retracts nothing. It also covers the two criteria ticket #11 names for Retract
  Episode: the lower-Authority Episode's held End of validity or Correction stops counting, so
  erasing the higher-Authority Episode's rows later leaves it without effect (a control runs the
  same sequence with no Retract Episode and shows it ending the plan), and, with ranked merge on,
  retracting a lower-Authority Episode leaves the Version a higher-Authority Episode supplied. These
  tests predate Erasure, so the ones that erase the higher-Authority Episode delete its rows as the
  operator. Two cases write after the Episode Retraction (#196, ADR-0028, #258): a write that cites
  the retracted Episode alone, and one that repeats a value a standing Episode states, are both
  refused at commit and leave no row of it. A transaction that writes a value citing an Episode and
  retracts it is refused, in either order. A bound statement takes the same commit-time check: one
  that cites a retracted Episode is refused, on a Node and on an Edge, and so is one followed by the Episode
  Retraction in its own transaction, while a call that changes no bound stores nothing and succeeds.
  Before that commit, the Retract Episode's recompute already leaves out the bound its own
  transaction stated, which is recorded at the same instant as the Episode Retraction.
  A catalog test lists every table with an `episode_id` column and whether it takes the check, so a
  new table fails it (#550). Eight cases run the same setup and a later write twice,
  once with Retract Episode and once with Erase Episode, and compare the Versions on a ranked Node
  and a ranked Edge (#256): a bound statement stated before the Episode Retraction and one stated
  after it, both from a lower Authority, one stated after it at the retracted Episode's Authority,
  and a Correction after it over the retracted Episode's Valid time. Four more do the same for an
  Episode retracted while another outranked it (#258): retracting the other then, on a Node and on
  an Edge where the outranked Episode alone states `holds`, leaves what Erasure of both leaves;
  erasing the other leaves the outranked value withdrawn; and erasing a third Episode that touched
  the Node replays the Episode Retraction. #258's own reproduction, where retracting the other
  Episode was refused, now succeeds, and an As-of read before it still returns the Version. A write
  whose transaction started before a Retract Episode that then committed fails as a conflict, which
  the caller retries: where the Retract Episode closed a Version through an Episode that had only a
  bound statement there, and where it closed none but the write would have let the retracted value
  back. A held bound statement refuses an older Retract Episode, and the Retract Episode of a hidden
  bound statement, which changes no Version, refuses an older `state_bound` (#551). A Kind that
  requires a property does not stop Retract Episode, which leaves the Node or Edge without it as
  Erase Episode does (#549). A later write is then refused only when it takes a required property
  away or creates a Version without it where there was none: one that leaves it missing is accepted
  after a retract and after an erase, on a Node and on an Edge, and `{required: null}`, an End of
  validity and a Retract Version that remove it stay refused. A write is judged against what the
  Node or Edge held just before it, so a write after a Retract Episode in the same transaction is
  accepted, a write that takes away what an earlier write of the transaction put back is refused,
  and neither another Node's Versions nor closed history excuses a new Version. A write judges only
  the Versions it opens, and an open Version that only touches the written Valid time counts as held
  before, because the merge joins it to the new Version. The Versions it opens are chosen under the
  rules the Contributions recorded: a lower-Authority null written under ranked merge loses and is
  accepted, and after the Kind turns back to latest-wins a later null is refused (ADR-0055).
- The Erasure oracle test checks how the merge rules combine Node writes, before its first Erasure
  and after each. On a case of writes alone it also checks the precision and `uncertain` marker of
  each Version's bounds at every step ([Erasure](erasure.md)).
