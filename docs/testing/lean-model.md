# The Lean reference model

`lean/` holds a Lean 4 model of the merge and Erasure rules of ADR-0007, the theorems proved about
it, and the `gnomon-oracle` executable. The model is the only oracle the Erasure property test,
`crates/gnomon/tests/erase_oracle.rs`, compares the database against. ADR-0031 records the decision,
what the model covers and what its theorems say.

## Installing elan

elan installs and selects Lean toolchains, as rustup does for Rust. `mise run setup` installs it
when the machine has none, at the version `mise.toml` pins, and builds the model
(see Development in the README). `mise run lean` builds the model again.

CI installs it with `scripts/install-elan.sh` instead. The script checks elan's release archive
against the SHA-256 in `.github/elan.sha256` and the pinned toolchain's archive against the one in
`.github/lean-toolchain.sha256`, before it extracts or runs anything, and then unpacks the toolchain
where elan looks for it (ADR-0031, [What CI runs](ci.md)).

`lean/lean-toolchain` pins the Lean version, `leanprover/lean4:v4.36.0`. elan downloads that
toolchain the first time a command runs in `lean/`. It is about 580 MiB to download and 3.1 GiB
unpacked in `~/.elan`, and every checkout on the machine shares it. The pin is bumped by hand, in a
pull request of its own (ADR-0031). A bump also changes `.github/lean-toolchain.sha256` to the
SHA-256 digest GitHub records for the new release's `lean-<version>-linux.tar.zst` asset, which
this prints:

```sh
gh api repos/leanprover/lean4/releases/tags/v<version> \
  --jq '.assets[] | select(.name == "lean-<version>-linux.tar.zst") | .digest'
```

The script refuses an archive that does not match the file, and a file that names another
version's archive than the pin.

## Building the model

```sh
cd lean && lake build --wfail
```

The build checks every proof and fails on a broken one. A `sorry` only warns
(``declaration uses `sorry` ``), and a plain `lake build` still succeeds, so build with `--wfail`
as CI does: it fails on any warning, the `sorry` included, and on one a cached build replays. The
build also writes the oracle executable, `lean/.lake/build/bin/gnomon-oracle`. Once the toolchain is
installed it takes a few seconds. Build again after any change under `lean/`: the test runs
whatever executable it finds.

`scripts/check-lean-axioms.sh` runs `#print axioms` on T1 to T4 and T1b, and fails when one rests
on an axiom beyond Lean's standard three (`propext`, `Classical.choice` and `Quot.sound`). A
`sorry` shows up there as `sorryAx`. CI runs it after the build, and a new theorem goes into the
script's list. To print the axioms of another declaration, run `#print axioms` from a scratch file
outside the checkout:

```sh
cat > /tmp/axioms.lean <<'EOF'
import GnomonModel
#print axioms Gnomon.retract_episode_reads_as_erasure
EOF
cd lean && lake env lean /tmp/axioms.lean
```

## Running the oracle test

```sh
cargo nextest run -p gnomon --test erase_oracle
```

The test needs Docker, as the other database suites do ([Running the database suites](running.md)),
and the oracle executable. It runs `GNOMON_LEAN_ORACLE` when that is set, and otherwise the
executable `lake build` writes. Without one it fails with a message that names `lake build`. It
never skips, so a mutation sweep cannot report survivors the oracle would kill (ADR-0031).

The executable runs once per proptest case. The whole case goes in as JSON on stdin, and the
expected reads, Edge existence and accepted transactions come out on stdout.
`lean/GnomonModel/Json.lean` gives the format. Days are integers, a null `from` is the unknown start
and a null `to` the open end. Lean takes under 2% of each case.

The extended cases add Ends of validity and Episode Retractions to the sequence. After each Erasure
they run the same no-residue checks as the cases of writes alone ([Erasure](erasure.md)). They run
32 cases by default, and `GNOMON_LEAN_CASES` sets that number:

```sh
GNOMON_LEAN_CASES=300 cargo test -p gnomon --test erase_oracle \
  as_of_reads_with_ends_of_validity_and_episode_retractions_agree_with_the_lean_model -- --nocapture
```

`.config/nextest.toml` gives each test of the binary eight minutes (a 60 s `slow-timeout`,
terminated after 8). A case takes 3.3 s alone and about 4 s under load, so a run of more than about
120 cases passes that limit: run a longer one with `cargo test` as above. The test prints how many
transactions of each kind the Store accepted and refused, and the time spent in Lean.

The extended generator also runs the executable, once for each End of validity it draws, on the
case's sequence up to that statement. From the reads at step 0 after the last of those transactions
it picks a Node and a day where one Version holds at the day and the day before, which is where the
model accepts an End of validity. One in five it picks a Node and day where none does instead, so
some are refused. Where there is no Node and day of the kind wanted, it takes one of the other kind.
An aimed statement cites an Episode not yet retracted, where its Node's Scope has one. An End of
validity never comes first in the sequence, so there is always a read to aim at. The generator
needs nothing beyond the output described above. Its runs are left out of the time in Lean that the
test prints. A run with `GNOMON_LEAN_CASES` set to 32 or more fails unless at least half of the
Ends of validity were accepted and some were refused. A default run, as in CI, only prints the
tally, since at 32 cases the share would fall short by chance in about one run in ten thousand.

## Changing the model

A change to the merge or Erasure rules, in the SQL or in ADR-0007 or ADR-0008, updates the model and
its theorems in the same pull request (`CODING_STANDARDS.md`). The oracle test fails while the SQL
and the model disagree.

- `GnomonModel/Model.lean` is the model: point-wise, for each property and valid-at day, the winner
  among the Contributions in effect. Recorded time is the order of the transactions, and every
  transaction has committed.
- `GnomonModel/Theorems.lean` states T1 to T4 and T1b, and holds the checked example where Episode
  Retraction does not read as if the Episode never existed. `GnomonModel/Lemmas.lean` and
  `GnomonModel/NeverExisted.lean` hold the lemmas they are proved from.
- `GnomonModel/Json.lean` and `Main.lean` are the executable. A change to the JSON changes
  `mod lean` in `erase_oracle.rs` with it.

A change to a theorem's statement, as against its proof, is called out in the pull request body,
because a wrong statement can still be proved. The model is outside mutation testing
([Mutation testing](mutation.md)): a mutant of it breaks a proof or disagrees with the database, and
one that does neither shows a gap in the theorems.

Precision, Correction, Retraction, `holds: null` and statement groups are not modelled yet. The
test's precision check, `support/bounds.rs`, stays in Rust and runs on cases of writes alone.
