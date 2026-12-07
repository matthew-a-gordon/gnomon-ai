# PROTOTYPE: SQL mutants, timing (throwaway)

Question: can a script mutate one SQL migration function at a time and test each mutant in under
about two minutes? Answer: yes, when it runs only the test files that cover the function (about 35 s).
Running the whole `gnomon` crate takes about 3 minutes per mutant, which is over the limit.

Run on 2026-12-07 on the 48-core machine, one pgvector container (`GNOMON_TEST_CONTAINER_PREFIX=gnomon-mut`)
kept across mutants. Script: `run.sh` here. Logs went to `target/sql-mutants/` (not committed).

## Per-mutant time

| Part | `--test vector_search` (32 tests) | whole `gnomon` crate (857 tests) |
| --- | --- | --- |
| Rebuild after the `.sql` edit | 4 s | 15 to 19 s |
| Template build | about 1 s (0.8 s to apply all six files by psql) | same |
| Tests | 30 to 35 s | 163 to 186 s |
| Total | about 35 s | about 180 s |

The rebuild is short because only `gnomon` and the test binaries relink in the existing `target/`. The
pilot's 55 to 65 s came from cargo-mutants building a fresh copy of the tree.

## Mutants of `gnomon.search_vector` (`0004_search.sql`)

| # | Mutation (line) | `vector_search` | whole crate |
| --- | --- | --- | --- |
| m1 | drop `t.tenant_id = p_tenant_id and` (1763) | survived | survived |
| m2 | `t.valid_from <= p_valid_at` to `<` (1764) | survived | survived |
| m3 | `p_valid_at < t.valid_to` to `<=` (1764) | survived | survived |
| m4 | Known-at bound `and` to `or` (1767) | killed, 4 tests | not run |
| m5 | `recorded_to = 'infinity'` to `<>` (1766) | killed, 14 tests | not run |
| m6 | drop `e.tenant_id = p_tenant_id and` in the embedding probe (1778) | survived | survived |
| m7 | syntax error (unviable) | all 32 fail in 14 s | not run |

m1 and m6 look equivalent for results: RLS on `search_text` and `embedding` still keeps rows to the
caller's Tenant. The explicit predicate is there for the plan, and no test failed when it was dropped,
so the query plan tests do not pin it either. m2 and m3 are real gaps: no test puts a row exactly on a
Valid-time bound.

## What would complicate a script

- **Unviable mutants look killed.** A migration that won't apply fails every test. The script must
  first apply the mutated files to a scratch database (under 1 s by psql) and mark a failure there as
  unviable.
- **Function to test-file map.** The planned `cargo-llvm-cov` map cannot see SQL. Nine test files name
  `search_vector` or call `.search(`. A grep for the function name and its
  callers in the SQL and the tests could seed the map. Running the whole crate instead costs 3 min.
- **Mutation sites.** Every mutation here was inside a `$fn$` body, edited by line number with sed. A
  real script needs a SQL-aware way to find comparisons, `and`/`or` and `where` terms inside function
  bodies and skip comments and top-level DDL. Line numbers shift between commits.
- **Equivalent mutants are common.** RLS doubles every Tenant predicate, so dropping one survives.
  These need an accepted-survivor list, as `exclude_re` does for Rust.
- **Templates pile up.** Each mutant leaves a `gnomon_template_*` database (13 here, 140 MB). They live
  on the tmpfs, so removing the container clears them. A script should use its own prefix and remove
  its container at the end.
- **Noise.** The same 32 tests took 30 to 42 s across runs.
- **Stale conformance path.** On this checkout, `conformance::every_case_passes_on_the_rust_api` and
  `every_token_case_passes_on_the_rust_api` fail before any mutation: the binary looks for cases under
  an old worktree path (`.../scratchpad/wt180/...`). This is a build-cache problem, not a mutant.
