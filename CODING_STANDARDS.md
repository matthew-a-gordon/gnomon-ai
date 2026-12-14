# Coding standards

Code review applies these rules. A rule that a formatter, a lint or a test can check belongs in that check, not here.

## SQL read functions

Under row-level security the planner can misjudge row counts, so a join's plan can change with the query or after `analyze` (ADR-0010).

- Join rows the function computed to a table by a keyed lookup in a lateral subquery with `offset 0`. Cover the lookup with a plan test that counts the table's reads with nested loops off and asserts no time, as `the_re_rank_reads_each_candidates_full_vector_by_one_primary_key_probe` does. A function that departs from this says why in its comment, with the measurement.
- End a subquery in `from` with `offset 0` when it reads a table and its column is used more than once. Otherwise PostgreSQL may copy it to each use and run it each time.

## The Rust reference model

A change to the merge or Erasure rules, in SQL or in ADR-0007 or ADR-0008, updates the Rust model in `crates/gnomon-model` and its properties in the same pull request. A change to what a property claims, as against how it is checked, is called out in the pull request body, because a wrong statement can still pass (ADR-0031).

## Tests

A test that expects a failure asserts its variant or code, so that another failure does not pass it (ADR-0027).
