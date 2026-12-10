# Findings: a Lean merge model as the oracle of the property tests

PROTOTYPE, branch and tag `prototype/lean-merge-model`, cut from `main` at `cee25fd`. Throwaway code
kept as a primary source.

**Question.** Can a Lean 4 model replace the hand-written Rust oracles as the specification the
property tests check the database against? And do proofs about that model find errors the oracles
miss?

**Answer.** Yes for the merge values, with conditions (see Recommendation). Lean, the Rust oracle and
the database agree on the existing generator. The Lean model also covers End of validity and Retract
Episode, which the Rust oracle cannot, and the database agrees with it there too. The proofs found no
error in the model. The work of stating them found an ambiguity in ADR-0007's account of Erasure, and
one proof found a condition the ADR does not mention. The extended generator found one SQL residue
bug. Proofs say nothing about the SQL, as settled before the spike: only the differential tests link
the model to it.

## What was built

- `lean/`: a Lake project pinned to Lean v4.36.0 (`lean-toolchain`).
  - `GnomonModel/Model.lean`: the point-wise model. Writes in batches, End of validity of a Node,
    Retract Episode, Erasure of Episodes, Nodes, Edges and Scopes as a filter over stored rows, and
    the merge order with and without ranked merge. Recorded time is the transaction index, and
    every transaction has committed. An End of validity is stored as the SQL stores it
    (`write_ending` in `0003`): nulls from its day to the end of the Version holding across it, one
    for each property of that Version, at its Episode's rank. The model also says which transactions
    the Store refuses: a write citing a retracted Episode (ADR-0028), and an End of validity with no
    Version holding across its day.
  - `GnomonModel/Theorems.lean`: T1 to T4, T1b, and the counterexample to T1 under the other reading
    of Erasure.
  - `GnomonModel/Lemmas.lean`, `GnomonModel/NeverExisted.lean`: the lemmas.
  - `Main.lean`, `GnomonModel/Json.lean`: the `gnomon-oracle` executable. The whole case goes in as
    JSON on stdin, and the expected reads, Edge existence and accepted transactions come out on
    stdout. Days are integers. A null `from` is the unknown start, and a null `to` is the open end.
- `crates/gnomon/tests/erase_oracle.rs`, behind the cargo feature `lean-oracle`:
  - The sequence is now a `Tx` enum: a batch of writes, an End of validity or a Retract Episode.
  - Lean runs once per case beside the Rust oracle. Every read is compared three ways (database,
    Rust oracle, Lean), and so are Edge existence and which transactions the Store accepts.
  - Under the feature, the reads also run before the first Erasure (step 0).
  - `extended_case()` adds one to three Ends of validity and Retract Episodes to each case. Those
    cases are checked against Lean alone. Precision is out of scope, so the bounds check of
    `support/bounds.rs` runs only on cases of writes alone.

To run: `cd lean && lake build`, then
`cargo nextest run -p gnomon --features lean-oracle --test erase_oracle`. `GNOMON_LEAN_CASES` sets
the number of extended cases (default 32). Runs of more than about 100 cases exceed nextest's
timeout, so use `cargo test ... -- --nocapture` for those.

## 1. Parity

Lean, the Rust oracle and the database agree on the existing generator.

| Run | Cases | Reads | Erasures | Disagreements |
|---|---|---|---|---|
| Existing generator, first model | 32 | 20,592 | 121 | 0 |
| Existing generator, final model | 32 | 21,219 | 122 | 0 |

Edge existence and accepted transactions agreed too. The main question does not fail on parity.

## 2. Proofs

Every theorem is proved. `#print axioms` on each gives the same answer, with no `sorryAx` and no
added axiom:

```
'Gnomon.retract_episode_reads_as_erasure' depends on axioms: [propext, Classical.choice, Quot.sound]
'Gnomon.lower_authority_end_of_validity_never_ends_higher_value' depends on axioms: [propext, Classical.choice, Quot.sound]
'Gnomon.held_end_of_validity_takes_effect_after_erasure' depends on axioms: [propext, Classical.choice, Quot.sound]
'Gnomon.erasures_commute' depends on axioms: [propext, Classical.choice, Quot.sound]
'Gnomon.retract_episode_reads_as_never_existed' depends on axioms: [propext, Classical.choice, Quot.sound]
```

Those three are Lean's standard axioms. No proof uses `native_decide`. The counterexample is checked
with kernel `decide`.

The user reviewed the statements against ADR-0007 before any proof work, and decided:

- Erasure means deleting the Episode's rows and merging again from what remains (Q1 below).
- "The same Versions" means every point-wise read gives the same values. It does not cover Version
  identity, bounds, precision, or whether rows exist.
- T2 drops the assumption that the higher-Authority Contribution is a value. It covers a null too,
  every later read and every set of other Erasures.

| Theorem | Statement | Status |
|---|---|---|
| T1 | From its Recorded time on, Retract Episode gives the same reads as an Erasure of the Episode, under any other Erasures. | Proved |
| T2 | Under ranked merge, the winner where a higher-Authority Contribution is in effect is never a null of a lower-Authority End of validity. | Proved |
| T3 | If every Contribution in effect that outranks a held null of an End of validity is from Episode `hi`, then after erasing `hi` the property has no value there. | Proved |
| T4 | Erasing two Episodes in either order gives the same reads. | Proved |
| T1b | T1 with Erasure read as "as if the Episode never existed", under hypotheses (below). | Proved |

**T1 and T4 are close to definitional.** In a point-wise model, Erasure is a filter over stored rows,
so each proof is a few lines. Their real risk is the SQL's replay (`0005_erasure.sql`), and the
differential tests are what cover it. A point-wise model cannot do that job.

**T2 and T3 have content but were easy.** They follow from two facts: the winner is maximal under the
merge order, and what an End of validity stores. The lemma that took the most work says that the
only Contributions recorded at an End of validity's transaction are its own nulls.

**T1b was the real proof.** It runs the sequence and the sequence without the Episode side by side.
The invariant is that the second stores what the first stores, less the Episode's rows. An End of
validity takes its end from earlier state, so the invariant has to be carried through every
transaction. The user agreed one hypothesis: before the Retraction, no other Episode ended a Version
of a Node the Episode contributed to. The proof needed two more, which were not agreed before the
proof work and need the user's review:

1. The Retraction is the Episode's first Retract Episode.
2. No batch after the Retraction cites the Episode. The Store refuses such a batch whole
   (ADR-0028), which drops the other writes in it. Without the Episode those writes are accepted.

So the second hypothesis is a real difference between the two readings, not something the proof
needed for convenience.

## 3. New findings

### The SQL: an End of validity keeps naming a Version an Erasure deleted

`gnomon.statement.version_id` records the Version an End of validity ended "as it stood", with no
foreign key. When an Erasure of another Episode replays the Node, it deletes that Version, but the
statement row keeps its ID. `assert_no_residue` refuses this ("gnomon.statement still holds an
erased ID or value").

Reproduction in three transactions: `an_end_of_validity_names_no_version_an_erasure_deleted` in
`erase_oracle.rs`, behind the feature. It fails at the tag.

1. Episode 0 states a name on days [1, 10).
2. Episode 1 states an Alias over the same days, so one Version holds both.
3. Episode 0 ends that Version at day 5.
4. Erasing Episode 1 leaves the statement naming the deleted Version.

It was found by the extended generator, not by a disagreement with Lean, so the Rust oracle could
have found it too, given End of validity in its generator. The reads were right. Only the residue was
wrong. The extended runs therefore skip the no-residue checks (`check_with(.., false)`). Cause: the
SQL. Fixing it needs a new migration file (ADR-0006), and it needs an issue.

### The ADR: two readings of "an Erasure of the Episode"

ADR-0007 says Retract Episode leaves the Versions "as an Erasure of the Episode would leave them". The
ADR's body and the SQL describe Erasure as deleting the Episode's rows and recomputing. Another
Episode's End of validity keeps the end it was stored with (the `0005` comment: "Another Episode's End
of validity stays, because the instant it states is its own"). The `0005_erasure.sql` header also
says "the history as if the Episode had never existed". That is a different claim, and it is false
here. The checked `example` in `Theorems.lean` shows it:

1. Episode 0 states "a" on [1, 10), and Episode 1 states "a" on [10, 20). One Version holds "a" on
   [1, 20).
2. Episode 2 ends that Version at day 5, which stores nulls on [5, 20).
3. Episode 0 is retracted.

After the Retraction, and after an Erasure of Episode 0, day 12 has no name. As if Episode 0 never
existed, the End of validity is refused, since no Version holds across day 5, and day 12 reads "a".
T1b gives exactly when the two readings agree. Cause: ADR and comment wording. As agreed, no ADR is
changed here. The "as if never existed" phrase is a candidate for a later wording fix.

### Retract Episode keeps Edge rows that Erasure deletes

T1 is about reads. Retract Episode deletes nothing, so an Edge whose only Contributions came from the
retracted Episode keeps its row with no Version. An Erasure deletes that row. T1 should not be read
as "Retract Episode equals Erase Episode" on the tables.

### No disagreement on the extended cases

There were Ends of validity, held statements under ranked merge, Retract Episodes, refused writes and
replays after Erasure. Every read agreed with Lean, before every Erasure and after each.

| Run | Cases | Reads | Writes accepted / refused | Ends of validity accepted / refused | Retract Episodes |
|---|---|---|---|---|---|
| First generator | 300 | 188,100 | 785 / 111 | 56 / 394 | 132 |
| Day biased into a write | 300 | 204,633 | 808 / 107 | 112 / 336 | 140 |

In the second run, the transaction counters were shared with the other tests of the same process,
whose counts were subtracted. Even with the bias, three in four Ends of validity are refused, so a stronger generator
would aim them at Versions as the model computes them.

## 4. Costs

| Cost | Measure |
|---|---|
| Lean model (`Model.lean`) | 156 lines of code, comments and blank lines excluded |
| Rust oracle it runs beside | 68 lines for values and Erasure (`oracle`, `Erased`, `first_episode`, `covers`), plus 59 for precision (`support/bounds.rs`), which Lean does not model |
| JSON glue | 83 lines of Lean (`Json.lean`, `Main.lean`), 160 lines of Rust (`mod lean`) |
| Proofs | 640 lines: `Lemmas.lean` 192, `NeverExisted.lean` 362, proof bodies in `Theorems.lean` 86 |
| Proof-to-model ratio | 4.1 in all (Cedar's was 3.4 in 2024). T1 to T4 alone: about 250 lines, 1.6. T1b alone: about 390 lines, 2.5 |
| Time per case in Lean | 31 to 36 ms, 1.3 to 2.1% of each case (the database takes about 1.6 to 2.3 s). One run with the regression tests in the same process measured 59 ms, 1.1% |
| Toolchain | 34 s to download Lean v4.36.0, 3.1 GiB on disk unpacked (the research note's 579 MiB is the compressed download). elan came from the AUR |
| Cold build | about 1 s for the whole project. The model imports only `Lean.Data.Json`, not Mathlib |
| Executable | 124 MB, since it links the Lean runtime and library |
| Time on proofs | about 10 minutes of agent wall-clock, by file timestamps, for all five. That is agent time, not a measure of human effort |

The static-library FFI route is not worth it: Lean's share of a case is about 2%. A subprocess per
case also avoids the open question of whether Lean in-process is thread-safe under nextest.

The Lean model is larger than the Rust oracle because it does more. It models End of validity,
Version ends, Retract Episode, and which transactions the Store refuses. Without those, it is about
the same size as the Rust code.

## 5. Recommendation

Yes, replace the Rust merge oracle in `erase_oracle.rs` with the Lean model, under these conditions:

- **Keep `support/bounds.rs` in Rust** until precision is modelled. Precision is out of the model.
- **Retire `node_oracle.rs`'s winner function with it.** `erase_oracle` covers a superset.
- **Decide on CI before adopting.** ADR-0020 caches nothing, and a cold toolchain is 3.1 GiB, so CI
  must either cache `~/.elan` and `lean/.lake` or keep the feature off by default as here. The
  spike added no CI job.
- **Pin and bump deliberately.** `lean-toolchain` pins v4.36.0. Nothing here uses Mathlib, so a bump
  touches only core lemma names. Two were deprecated already: `List.take_succ` and `if_true`.
- **Fix the residue bug first** (finding 1), so the extended runs can keep the no-residue checks on.

Why yes:
- Parity held.
- The cost per case is negligible.
- The model covers statement kinds the Rust oracle never did.
- Writing the statements for review turned ADR-0007's wording into checked claims, and found where
  that wording is ambiguous.

The case against: so far the model has found no SQL bug that a Rust oracle extended with End of
validity and Retract Episode would have missed. If the team does not value the theorems as a
specification of ADR-0007, extending the Rust oracle in its own language is cheaper to maintain.

Not adopted here: no ADR, no `GLOSSARY.md` change, no CI job. Those follow only if the user adopts
the approach.
