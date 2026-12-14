---
status: accepted
---

# The merge rules have a Rust reference model, and property tests state its rules

A Rust model of the merge and Erasure rules of ADR-0007, in the workspace crate `crates/gnomon-model`, is the only oracle the property tests compare the database against. Property tests of the model itself state its rules. Each states a relation between reads of the model, such as "erasing two Episodes in either order gives the same reads", and proptest checks it on generated cases. The model was first written in Lean 4, with proved theorems (the `archive/lean-reference-model` tag). We moved it to Rust for two reasons. A second language is one more thing to maintain and one more place for bugs, and the maintainer cannot yet review it. A spike also showed that property tests find what stating the theorems found.

The model is point-wise. For each property and valid-at instant, it picks the winner from the Contributions in effect. It does not model the SQL's segments or Erasure's replay. It covers value merge with and without ranked merge, Erasure of Episodes, Nodes, Edges and Scopes, Episode Retraction, End of validity, and which transactions the Store refuses. Only the differential test links the model to the database.

## The spike

Beyond finding SQL bugs, the case for Lean was that stating its theorem T1 found an ambiguity in ADR-0007's account of Erasure. The spike, on the branch `prototype/rust-oracle-metamorphic`, ported `lean/GnomonModel/Model.lean` to Rust line for line. It stated "from its Recorded time on, Episode Retraction reads as if the Episode never existed" as a proptest. The generator was `extended_case()` of `erase_oracle.rs`, unchanged in shape, run under 20 fixed seeds.

- With no hypotheses, the property failed under every seed within 17 cases. The shrunk case is a batch that cites the Episode after its Retraction. The Store refuses that batch whole (ADR-0028), but without the Episode it would be accepted.
- With T1b's first two hypotheses, it failed under every seed after 35 to 4,471 cases, with a median of 1,693. The shrunk case has four transactions, like the `example` in `Theorems.lean`, and shows the same thing: another Episode's End of validity keeps the end it was stored with.
- With all three hypotheses (T1b), it held over 20,000 cases, as T1 to T4 did.

The property tests found each of T1b's hypotheses and gave a counter-example for each. Lean gives no counter-example for a false theorem. The model needs no database, so 20,000 cases of one property took 5 to 31 s. The spike did not compare its port with the Lean executable. Its port reproduced the Lean `example` and held T1 to T4, and the migration was to compare the two on generated cases before `lean/` was deleted. It did: the model of `crates/gnomon-model` and the Lean executable gave identical output on 2,000 cases in the suite, and on 100,000 cases at seeds 1 to 10.

## Considered options

- Keeping Lean, with reviewed theorem statements for every rule. The maintainer does not read Lean yet. The proofs are 4.1 times the size of the model. The toolchain is a 580 MiB download that needs a cache exception to ADR-0020.
- Keeping Lean, with theorems only where a rule is subtle. That keeps the second language and the toolchain for fewer theorems.
- A Rust oracle in `crates/gnomon/tests/support/`. It is simpler, but cargo-mutants does not mutate integration-test code, so the oracle would stay outside mutation testing, as the Lean model is.

What we give up: a proof covers every case, and a property test samples. A property that is false only on inputs the generator rarely makes can pass.

## Consequences

- `crates/gnomon-model`, with `publish = false`, holds the model as pure functions. gnomon's tests use it as a dev-dependency. `erase_oracle.rs` calls it in process, with no subprocess and no JSON.
- The model's own tests state T1 to T4 and T1b as property tests and need no database. Each runs 5,000 cases on a pull request, and an environment variable raises the count. Every spike seed found the subtle counter-example within 4,471 cases. If 5,000 cases is too slow in CI, the count drops before any scheduled run is added.
- Each counter-example a property has shrunk stays as a named unit test that shows why a hypothesis exists, as the Lean `example`s did.
- A change to what a property claims, as against how it is checked, is called out in the pull request body for a person to review, because a wrong statement can still pass (`CODING_STANDARDS.md`). A change to the merge or Erasure rules updates the model and its properties in the same pull request.
- The model is inside mutation testing (ADR-0027). A mutant of it must fail one of its properties or disagree with the database in `erase_oracle.rs`, or it is accepted with a reason.
- No run caches the build, with no exception for the model (ADR-0020), and elan is not a prerequisite of the test suite.
- Precision (#343), and Correction, Retraction and statement groups (#344), are not modelled yet. Precision of `month` and `year` bounds will use jiff.
- `docs/research/lean-reference-model.md` stays as the record of the Lean spike.
