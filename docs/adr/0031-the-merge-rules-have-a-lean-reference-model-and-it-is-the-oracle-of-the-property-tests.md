---
status: accepted
---

# The merge rules have a Lean reference model, and it is the oracle of the property tests

A Lean 4 model in `lean/` states the merge and Erasure rules of ADR-0007, and it is the only oracle the property tests compare the database against. Theorems about the model are proved and checked on every pull request. We chose this because the model turns ADR-0007's prose into claims a checker can hold the rules to, and the checker is not an agent in a suite written mostly by agents (ADR-0027). The spike at the `prototype/lean-merge-model` tag found an ambiguity in ADR-0007's account of Erasure by stating its theorems, which prose review had missed. The proofs say nothing about the SQL. Only the differential test links the model to the database, and it stays.

## What the model covers

The model is point-wise, like the Rust oracles it replaces: for each property and valid-at instant, it picks the winner from the Contributions in effect. It does not model the SQL's segments or Erasure's replay. It covers value merge with and without ranked merge, Erasure of Episodes, Nodes, Edges and Scopes, Episode Retraction, End of validity, and which transactions the Store refuses. Recorded time is the order of a sequence of transactions, and every transaction has committed, so commit visibility (ADR-0007) is outside the model. Precision and the other statements are not modelled yet. `support/bounds.rs` stays in Rust for precision.

The theorems, in `lean/GnomonModel/Theorems.lean`:

- **T1.** From its Recorded time on, Episode Retraction gives the same reads as an Erasure of the Episode, under any other Erasures.
- **T2.** Under ranked merge, the winner where a higher-Authority Contribution is in effect is never a null of a lower-Authority End of validity.
- **T3.** An End of validity held back only by Episode `hi` takes effect once `hi` is erased.
- **T4.** Erasing two Episodes in either order gives the same reads.
- **T1b.** T1 with Erasure read as "as if the Episode never existed", under three hypotheses.

"The same reads" means every point-wise read gives the same values. It does not cover Version identity, bounds, precision, or which rows exist. Episode Retraction keeps an Edge row that Erasure deletes.

An Erasure deletes the erased Episode's rows and merges again from what remains. Another Episode's End of validity keeps the end it was stored with. So the result is not always the history as if the Episode never existed: T1b states when the two agree, and the checked `example` beside it shows a case where they differ. T1b's hypotheses are that no other Episode ended a Version the Episode contributed to before its Episode Retraction, that the Episode Retraction is its first, and that no later batch cites the Episode. The last is a consequence of ADR-0028, not a convenience of the proof: the Store refuses a batch that cites a retracted Episode whole, so the other Episodes' writes in it are lost, where without the Episode they would be accepted.

## Considered options

- Extending the Rust oracle with End of validity and Episode Retraction. It would have found the one SQL bug the spike found (#335), which came from the extended generator, not from a proof, and it is cheaper to maintain. It gives no checked statement of the rules.
- Keeping the Lean model and its proofs as a specification beside the Rust oracle. Two specifications to keep in step, and nothing checks the Lean one against the database.
- Linking the model into the test binaries as a static library, as Cedar does through `lean-sys`. The spike measured 31 to 36 ms in Lean per case, 1.3 to 2.1% of each case, so a subprocess costs too little to replace. Whether in-process Lean is safe across nextest's threads is unanswered (`docs/research/lean-reference-model.md`).
- A model of the SQL's algorithm with a proof that it matches the point-wise model. Most of the proof work would go there, and it would prove the algorithm's design, not the SQL. The differential test already checks the SQL.

## Consequences

- The test runs the `gnomon-oracle` executable once per proptest case, with the whole case as JSON on stdin and the expected reads, Edge existence and accepted transactions on stdout. Days are integers, a null `from` is the unknown start and a null `to` the open end.
- Lean is a prerequisite of the test suite, like Docker (ADR-0020). When the executable is missing the oracle test fails and says how to build it. It never skips, because a skip would let a mutation sweep report survivors the oracle would kill. The Rust merge oracle and `node_oracle.rs` are deleted. `erase_oracle.rs` covers what `node_oracle.rs` checked.
- A CI job, `lean`, builds the model with `lake build --wfail`, which checks every proof. A plain `lake build` only warns on a `sorry` and exits 0, and `--wfail` fails the build on that warning. The job then runs `scripts/check-lean-axioms.sh`, which fails when a theorem rests on an axiom beyond Lean's standard three, and then `erase_oracle`. It is required once the owner adds it to the `main` ruleset. It caches the Lean toolchain's release archive and `lean/.lake`, keyed on `lean-toolchain` and `lake-manifest.json`. This is an exception to ADR-0020, under which no run caches: the toolchain is a 580 MiB download and 3.1 GiB unpacked. A script installs elan and the toolchain, and checks each archive against a pinned SHA-256 before anything in it is extracted, as ADR-0020 does for `cargo deny`.
- `lean-toolchain` pins the Lean version. It is bumped by hand, in its own pull request, when a fix is needed or a deprecation breaks the build. The model imports only `Lean.Data.Json`, not Mathlib, so a bump touches only core lemma names.
- A change to the merge or Erasure rules, in SQL or in ADR-0007 or ADR-0008, updates the model and its theorems in the same pull request (`CODING_STANDARDS.md`). The differential test fails when the SQL and the model disagree. A change to a theorem's statement, as against its proof, is called out in the pull request for a person to review, because a wrong statement can still be proved.
- The model is outside mutation testing (ADR-0027). A mutant of it either breaks a proof or disagrees with the database. One that does neither is a gap in the theorems, and the fix is another theorem. The SQL and the Rust stay in scope, with the model as their oracle.
- The spike's costs: the model is 156 lines against 68 for the Rust oracle it replaces, and it does more. The proofs are 640 lines, 4.1 times the model; T1 to T4 alone are about 250. A cold build takes about 1 s once the toolchain is installed, which took 34 s to download.
- Precision and the remaining statements, Correction, Retraction, `holds: null` and statement groups (#182), are later work. Each needs its theorem statements reviewed before its proofs.
