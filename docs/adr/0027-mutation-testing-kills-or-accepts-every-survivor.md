---
status: accepted
---

# Mutation testing kills or accepts every survivor, and finds each mutant's tests from coverage

The suite is checked by mutation testing: a tool changes the code in one small way, such as flipping a comparison or replacing a function body with a default, and reruns the tests that cover it. A mutant that every test passes is a survivor. Each survivor is either killed by a new or stronger test, or accepted with a written reason. There is no score target. The Rust code is mutated by `cargo-mutants`, and the SQL functions in the migration files by a script of our own, because no tool mutates PL/pgSQL. Each mutant runs only the test files that cover it, taken from a coverage map, because nearly every test needs Postgres and running the whole suite for each of thousands of mutants would take days. We chose this because a passing suite says nothing about whether its tests would fail on a bug, and the suite is written mostly by agents. A pilot on `src/auth` showed the gap: 26 of 203 viable mutants survived. They included the cut-off that stops a JWKS outage from leaving old keys valid forever, and a refusal whose test asserted only that some error occurred.

## Scope

The crates `gnomon`, `gnomon-server` and `gnomon-model` are mutated, with the SQL in `crates/gnomon/migrations`. The bindings `gnomon-node` and `gnomon-python` are not, because their code mostly converts types and the conformance suite runs the same cases through every surface. `gnomon-conformance` is test tooling and is not mutated.

## A survivor is killed or accepted

A module's mutation sweep is done when no survivor is left unaddressed. The score is reported and never gated on. A score target would treat a missed security check like a missed `Debug` impl, and it invites tests written to raise the number.

An accepted Rust survivor is an `exclude_re` entry in `.cargo/mutants.toml`, written precisely to its function and operator, with a comment giving the reason. `#[mutants::skip]`, with a reason, is used only on a function whose every mutant is equivalent. An accepted SQL survivor is an entry in `.cargo/sql-mutants.toml` that names the function, the operator and the exact text being mutated, never a line number, with the reason. When code changes so that an entry no longer matches, the mutant comes back and is looked at again, rather than staying hidden.

A mutant is accepted only when no test can tell it apart from the original: an equivalent mutant, such as dropping a Tenant predicate that row-level security repeats, or a comparison that differs only at an exact instant of the clock. A survivor that guards a security property is killed even when that needs a seam, such as control of the clock.

## Each mutant's tests come from a coverage map

`cargo-llvm-cov` runs the suite once with instrumentation, and a script turns each test binary's coverage into a map from source file to the test files that execute it. The map is per test file, not per test, and is committed. Each sweep regenerates it before it starts. The generator fails when a test file exists that the map does not name, so a new test file cannot be left out without anyone noticing.

The SQL map is derived from the same coverage. For each SQL function, the generator finds the Rust lines that call it and takes the test files that execute those lines. A function called only by another function or by a trigger, such as `gnomon.index_changed_search_texts`, gets its callers' test files, found by reading the migration files. The generator fails when a function ends up with no test files.

A wrong or stale map can only make a mutant survive that a test left out of the map would have killed. It never makes a mutant look killed. So before anyone writes a test for a survivor that looks like a real gap, that one mutant is run against the whole crate.

## The SQL mutation script

The script finds mutation sites by parsing the SQL inside each function body, skipping comments and top-level DDL, so the sites do not depend on line numbers. It applies one mutant at a time to a migration file. It applies the mutated files to a scratch database first, which takes under a second, and a mutant that fails to apply is unviable, not killed: a syntax error fails every test and would otherwise count as a kill. It runs under its own `GNOMON_TEST_CONTAINER_PREFIX` and removes its container at the end, which also removes the template database each mutant builds (ADR-0020).

A prototype on `gnomon.search_vector` measured about 35 s per mutant when only its covering test file ran: 4 s to rebuild, because the migrations are compiled into the crate, about 1 s to build the template, and 30 to 35 s of tests. The whole crate took about 180 s per mutant. The prototype is archived at the `prototype/sql-mutants` tag.

Since #226 the script writes each mutant into a copy of the files, which the test harness reads through `GNOMON_TEST_MIGRATIONS_DIR` in place of the compiled SQL, so nothing is rebuilt, and it runs mutants in lanes. `docs/testing/mutation.md` gives the measured times.

## Where it runs

Module sweeps run on the developer's machine, worked ticket by ticket by worker agents, with `TMPDIR` under `target/`. `cargo-mutants` builds a copy of the tree for each parallel job, and those copies filled the user's quota in `/tmp` during the pilot.

CI runs `cargo mutants --in-diff` on each pull request as a fifth job, choosing tests from the committed map. It is advisory and reports its survivors in the job summary. It becomes a required check when two things are true: every module sweep is done, and over 15 pull requests the job's 95th percentile time stayed under 20 minutes with no timeout. Before the sweeps are done, a required job would make a pull request that touches a module not yet swept clean up survivors it did not create.

The ticket brief keeps its named mutation (`docs/agents/orchestration.md`). The named mutation shows that the ticket's test kills the bug the ticket described, which no tool can infer, and `--in-diff` shows that the rest of the diff is covered. A ticket's closing comment reports both.

## Considered options

- A score target per module. It is easy to measure, but it weighs every mutant alike and rewards tests written for the number.
- Running each mutant against the whole suite. It needs no map and is never wrong, but it costs about 180 s per mutant for the SQL alone, and days for all of the Rust.
- A map from modules to test files kept by hand, starting from `docs/testing.md`. That document pairs each test file with what it covers, not with the code it runs. `transaction.rs` and `store.rs`, the modules with the most mutants, are run by nearly every database test file, so a hand map would bury the real survivors under false ones.
- A map per test, as Stryker builds. Generating it needs a profile for each of about 850 tests, and a `cargo-mutants` mutant takes its tests only as command-line filters. Per test file removes most of the waste.
- Building the map afresh in each CI run. That adds an instrumented run of the whole suite to every pull request. A stale map errs only toward false survivors, so a committed one is safe.
- Marking accepted SQL survivors with comments in the migration files. Consumers copy those files into their own migration chain (ADR-0006), and a comment added to a migration changes the file.
- Hand-written SQL mutations of the Tenant and visibility functions only. This was the fallback had the prototype measured over two minutes per mutant. It would leave most of the 152 functions untested by mutation.
- A weekly scheduled run in place of the pull request job. It would separate a survivor from the change that made it.

## Consequences

- `cargo-llvm-cov` joins `cargo-mutants` as a development tool, on the developer's machine and in CI. Neither is a dependency, so `deny.toml` is unchanged.
- A new test file must be added to the map before the generator passes.
- A test that expects a failure asserts the error's variant or code. `clippy::assertions_on_result_states` is denied in a new `[workspace.lints.clippy]` table, which catches `assert!(x.is_err())`, Ruff (`B017`, `PT011`) catches a `pytest.raises` of a broad class with no `match`, and an ESLint `no-restricted-syntax` entry catches `assert.throws` and `assert.rejects` in the Node tests with no error to expect (#360). `CODING_STANDARDS.md` states the rule for the cases no lint covers, such as a Rust `unwrap_err()` or a base error class.
- Dropping the explicit Tenant predicates in `gnomon.search_vector` fails no test, because row-level security repeats them. Whether a plan test should pin them is #200. If one does, those mutants are killed rather than accepted.
