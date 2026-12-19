# The reference model

`crates/gnomon-model` is a Rust model of the merge and Erasure rules of ADR-0007. It is the only
oracle the property tests of `crates/gnomon/tests/erase_oracle.rs` compare the database against.
Property tests of the model state its rules. ADR-0031 records the decision and what the model
covers.

## Running the model's tests

```sh
cargo nextest run -p gnomon-model
```

They need no database and no Docker. `cargo nextest run --workspace` runs them too, so both test
jobs of CI do ([What CI runs](ci.md)).

- `crates/gnomon-model/tests/model.rs` checks behaviour through the model's public interface, on
  cases small enough to work out by hand. The counter-examples that the properties found are named
  tests here.
- `crates/gnomon-model/tests/properties.rs` holds the property tests.

Each of T1 to T7 and T1b takes 5,000 generated cases, on a new random seed each run.
`GNOMON_MODEL_CASES` sets that number. Run a long search with `cargo test`, because nextest ends a
test after 180 s:

```sh
GNOMON_MODEL_CASES=200000 cargo test -p gnomon-model --test properties
```

The root `Cargo.toml` builds this package with `opt-level = 3` in the test profile, which makes
the properties about ten times as fast.

A failing property prints a shrunk case. proptest saves no failure to a file, so a counter-example
is kept by writing it as a named test in `tests/model.rs`.

## What the properties claim

Each compares reads of the model at every known-at instant, valid-at day and Node of a case. The
doc comment on each function in `properties.rs` is its exact statement. A case starts under one
merge rule and can change it partway (ADR-0055). Each Contribution and bound statement records the
rule in force when it was stored. At each day the rule of the latest recorded Contribution in effect
orders the values there, and each bound statement is judged under its own rule.

- **T1** (`t1_retract_episode_reads_as_erasure`). From its Recorded time on, Episode Retraction
  gives the same reads as an Erasure of the Episode, under any other Erasures.
- **T2** (`t2_lower_authority_end_of_validity_never_ends_a_higher_value`). Where the rule there is
  ranked, the winner where a higher-Authority Contribution is in effect, by the Valid times its
  bound statements leave it, is never a null of a lower-Authority End of validity.
- **T3** (`t3_held_end_of_validity_takes_effect_after_erasure`). An End of validity held back only
  by one Episode takes effect once that Episode is erased, where erasing it changes neither the
  rule at the day nor which other Contributions are in effect there.
- **T4** (`t4_erasures_commute`). Erasing two Episodes in either order gives the same reads.
- **T1b** (`t1b_retract_episode_reads_as_never_existed`). From its Recorded time on, Episode
  Retraction gives the same reads as if the Episode never existed, under three hypotheses: it is
  the Episode's first Retraction, no later batch cites the Episode, and no other Episode ended a
  Version, or stated a bound of one, of a Node the Episode contributed to or stated a bound of
  before the Retraction.
- **T5** (`t5_a_rule_change_reaches_a_value_only_where_something_new_is_stated`). Leaving a rule
  change out gives the same value wherever neither sequence has a Contribution in effect recorded
  after it, nor a bound statement of that Node recorded after it.
- **T6** (`t6_the_latest_recorded_contribution_in_effect_chooses_the_rule`). The winner is the
  greatest under the rule in force when the latest recorded Contribution in effect was written,
  read from the sequence rather than from the stored row.
- **T7** (`t7_the_versions_are_the_reads_grouped_and_cite_each_episode_that_states_their_value`).
  `runs` agrees with the reads: every day with a value is in exactly one Version holding that read,
  a day without one is in none, two Versions that meet hold different values, and a Version cites a
  property and an Episode exactly when a Contribution of that Episode in effect on one of its days
  states the Version's value for it. Only part of this is in a record (ADR-0007's no-op write that
  corroborates a Version). The rest follows `gnomon.merge_candidates`, and the property against the
  database is what ties the two.

Two more tests assert that proptest finds a counter-example to T1b with fewer hypotheses:
`never_existed_without_hypotheses_is_found_false` and
`never_existed_without_the_end_of_validity_hypothesis_is_found_false`. Both run fixed seeds 0 to 7,
so their result does not change from run to run.

## How much 5,000 cases find

The rarest fault known is the one that T1b's hypothesis on Ends of validity guards against. Without
that hypothesis, seeds 0 to 255 of the generator took a median of 1,098 cases to fail and at most
10,432, and 19 of the 256 (7.4%) needed more than 5,000. So a run at the default count misses a
fault that rare about one time in 13. The named tests in `tests/model.rs` pin the known
counter-examples whatever the seed.

## Running the oracle test

```sh
cargo nextest run -p gnomon --test erase_oracle
```

The test needs Docker, as the other database suites do ([Running the database suites](running.md)).
It calls the model in process, through `mod oracle`.

The extended cases add Ends of validity, Episode Retractions, merge rule changes in both directions
and bound statements to the sequence. Before the first Erasure and after each, the test recomputes
the whole timeline of every remaining Node and Edge and fails if that changes a Version (ADR-0055).
After each Erasure they run the same no-residue checks as the cases of writes alone
([Erasure](erasure.md)). They run 32 cases by default, and `GNOMON_ORACLE_CASES` sets that number:

```sh
GNOMON_ORACLE_CASES=300 cargo test -p gnomon --test erase_oracle \
  as_of_reads_with_ends_of_validity_and_episode_retractions_agree_with_the_model -- --nocapture
```

`.config/nextest.toml` gives each test of the binary eight minutes (a 60 s `slow-timeout`,
terminated after 8). A case takes about 4.7 s, so a run of more than about 100 cases passes that
limit: run a longer one with `cargo test` as above. The test prints how many
transactions of each kind the Store accepted and refused, and the time spent in the model.

The extended generator also runs the model, once for each End of validity it draws, on the case's
sequence up to that statement. From the reads at step 0 after the last of those transactions it
picks a Node and a day where one Version holds at the day and the day before, which is where the
model accepts an End of validity. One in five it picks a Node and day where none does instead, so
some are refused. Where there is no Node and day of the kind wanted, it takes one of the other kind.
An aimed statement cites an Episode not yet retracted, where its Node's Scope has one. An End of
validity never comes first in the sequence, so there is always a read to aim at. The generator's
runs are left out of the time in the model that the test prints. A run with `GNOMON_ORACLE_CASES`
set to 32 or more fails unless at least half of the Ends of validity were accepted and some were
refused. A default run, as in CI, only prints the tally, since at 32 cases the share would fall
short by chance in about one run in ten thousand.

## The compute step against the model

`erase_oracle.rs` also holds the merge's compute step, `gnomon.merge_candidates`, against the model
(`the_compute_step_gives_the_versions_the_model_gives_over_the_same_window`, #584). The model's
`runs` groups the days of a window into Versions: days in a row on which a Node holds equal values
share one, whichever Contributions give them, and a day with no value is in none. A Version cites
every Episode whose Contribution in effect on one of its days states its value. T7 states the same
of the model alone.

No record states all of `runs`. ADR-0007 says a repeated statement corroborates the Version it
matches, and its account of the merge query mentions "the Contributions that state its value". That
equal values on days in a row make one Version, and that every Contribution stating the winning
value is cited, the winner or not, is what `merge_candidates` does (its `islands` and `supporters`
steps). The model takes those two rules from the SQL. It takes the winner of each day from its own
point-wise merge, not from the SQL's segments.

The property claims that for each Node of an extended case, at every Recorded time the sequence
produced and over each window, compute returns those Versions, with the same Valid times, values and
Citations. Each case takes the whole timeline and three generated windows. It runs before any
Erasure. It compares no precision, which the model does not have (#343), no Citation's place,
`fresh` mark or the Episode times it carries, and no Edge. Citations are compared as a set of
property and Episode: the merge stores them with `on conflict do nothing`, so one Episode cited
twice for one property, `fresh` and not, is one Citation. The test creates each Edge once with no
property and never writes it again, and the model holds no Edge Contribution, so comparing Edges
would hold one constant Version of each.

A property that reads each day finds a value on the wrong day. This one also compares where each
bound falls, to the microsecond, and which Episodes are cited. The older two properties compare no
Citation. They were not blind to a moved end either: with an end moved one microsecond early, the
writes-only one failed through its precision check, which rebuilds each bound from whole days.

A case takes about 0.3 s, so it runs 128 by default, in about 45 s alone on either image.
`GNOMON_ORACLE_CASES` sets that number too. The test prints how many cases reach each shape it is
there for, and a run of 128 or more fails when a share falls below a floor set from a run of 2,048
(`Shapes::assert_reached`). That run of 2,048 made 100,932 comparisons in 608 s with no
disagreement:

| Shape | Cases of 2,048 |
| --- | --- |
| more than one Version | 1,523 |
| two Versions that meet | 1,106 |
| two Versions with days between them | 1,252 |
| a Version citing two Episodes for one property | 245 |
| a rule change | 917 |
| a stored bound statement | 760 |
| the state of #576 or of #577 | 0 |

The generator reaches neither issue's state, so `compute_and_the_model_agree_on_the_sequence_of_576`
and `..._577` run each issue's own sequence. Compute and the model agree on both, so the property
holds what the Store does there, not what ADR-0008 intends, and a fix of either changes the model
and those tests too.

```sh
GNOMON_ORACLE_CASES=2048 cargo test -p gnomon --test erase_oracle the_compute_step -- --nocapture
```

## Changing the model

A change to the merge or Erasure rules, in the SQL or in ADR-0007 or ADR-0008, updates the model and
its properties in the same pull request (`CODING_STANDARDS.md`). The oracle test fails while the SQL
and the model disagree.

- `crates/gnomon-model/src/lib.rs` is the model: point-wise, for each property and valid-at day,
  the winner among the Contributions in effect, and `runs` over those days. Recorded time is the
  order of the transactions, and every transaction has committed. Its only dependency is the
  standard library.
- `mod oracle` in `erase_oracle.rs` turns the test's case into the model's `Case` and the model's
  reads and runs into the Store's shape. A change to the model's public types changes it.
- A new rule goes into `properties.rs` as a function of a generated case, with a test that passes it
  to `holds`. A rule that needs input the generator does not make changes the generator there, which
  has the shape of the one in `erase_oracle.rs`.

A change to what a property claims, as against how it is checked, is called out in the pull request
body, because a wrong statement can still pass. The model is inside mutation testing: a mutant of it
fails one of its own tests or disagrees with the database, or it is accepted with a reason
([Mutation testing](mutation.md)).

Precision, Correction, Retraction and `holds: null` are not modelled yet. The
test's precision check, `support/bounds.rs`, stays outside the model and runs on cases of writes
alone.
