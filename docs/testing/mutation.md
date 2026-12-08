# Mutation testing

A passing suite says nothing about whether its tests would fail on a bug. Mutation testing checks
that: a tool changes the code in one small way, such as flipping a comparison or replacing a
function's body with a default value, and runs the tests that cover the change. ADR-0027 records
the decisions. `cargo-mutants` mutates the Rust of `gnomon` and `gnomon-server`. The bindings and
the conformance tooling are not mutated. The SQL mutation script, `scripts/sql-mutants.py`, mutates
the SQL functions of the migration files ([SQL mutants](#sql-mutants)).

## Terms

- **Mutant**: one small change to the code. `cargo-mutants` names each by file, line, function and
  change, such as `crates/gnomon/src/rerank/mod.rs:123:30: replace * with + in <impl Reranker for
  Limited<R>>::rerank`.
- **Killed**: at least one test fails on the mutant. `cargo-mutants` calls it *caught*.
- **Survivor**: every test passes on the mutant. `cargo-mutants` calls it *missed*. A survivor is
  either killed by a new or stronger test, or accepted.
- **Unviable**: the mutant does not build. It says nothing about the tests and needs no action.
- **Timeout**: the tests ran past the time limit. `cargo-mutants` reports it apart from the others.
  Look at each one: a mutant that made a loop never end is caught, and a test that was only slow
  needs a longer timeout before the mutant can be judged.
- **Equivalent mutant**: a mutant no test can tell apart from the original, because it behaves the
  same, such as dropping a Tenant predicate that row-level security repeats, or a comparison that
  differs only at one exact instant of the clock.
- **Accepted mutant**: a survivor recorded with the reason no test can kill it. Only an equivalent
  mutant is accepted. A survivor that guards a security property is killed, even when that needs a
  seam such as control of the clock.

There is no score target. A module's sweep reports its score, killed over killed and survived, and
is done when every survivor is killed or accepted.

## The tools

`cargo-mutants` and `cargo-llvm-cov` are development tools, not dependencies of any crate, so
`deny.toml` does not cover them. Install them once, with the toolchain's LLVM tools:

```sh
cargo install cargo-mutants --version 27.1.0 --locked
cargo install cargo-llvm-cov --version 0.9.4 --locked
rustup component add llvm-tools-preview   # in the checkout, for the pinned toolchain
```

`.cargo/mutants.toml` holds the settings every run shares: nextest as the test runner, the crates
in scope, a test timeout of three times the unmutated run and never under 60 seconds, and the
accepted survivors.

## The coverage map

Nearly every test needs Postgres, so running the whole suite for each mutant would take days.
Each mutant runs only the test files that execute its source file, taken from the coverage map,
`.cargo/coverage-map.json`:

```json
{
  "test_files": ["crates/gnomon/src/lib.rs", "crates/gnomon/tests/embed.rs", "..."],
  "rust": {
    "crates/gnomon/src/embed/mod.rs": ["crates/gnomon/tests/embed.rs", "..."]
  },
  "sql": {
    "gnomon.search_vector": ["crates/gnomon/tests/vector_search.rs", "..."]
  }
}
```

`test_files` names every test binary the run covered, by its source file: `src/lib.rs` for a
crate's unit tests, `src/main.rs` for a binary's. `rust` maps each source file of the two crates to
the test files that execute at least one of its lines. A source file that no test executes maps to
an empty list.

`sql` maps each SQL function of the migration files, such as `gnomon.search_vector`, to its test
files. A function's test files are those that execute a Rust line naming it as `gnomon.<name>`, in
the crates' sources or in a test file itself. What follows `//` on a line is left out, so a comment
naming a function is no call. A function that another function calls inherits its caller's test
files, and a trigger's function inherits the test files of whatever writes the trigger's table with
the trigger's event: a Rust line or a function that inserts into, updates or deletes from it. The
script finds those calls, writes and triggers by reading the migration files. Following a line
rather than a file matters: `transaction.rs` names most functions, and nearly every test file
executes some of it.

A function inherits its callers' test files even when Rust also calls it directly, because both
paths run it. `gnomon.search_vector` is called directly only by `vector_search.rs` and
`sql_boundary.rs`, but every Search through the Store reaches it through `gnomon.search`, so it maps
to 18 test files. That costs time per mutant, against the prototype's one test file, and buys a
mutant the tests of every path that runs it.

Regenerate it before each sweep starts, and commit it with the sweep:

```sh
GNOMON_TEST_CONTAINER_PREFIX=gnomon-map scripts/coverage-map.sh
```

The script runs the suite of the two crates once under `cargo llvm-cov nextest`, on the default
image, so it needs Docker. nextest runs every test binary through `scripts/coverage-runner.sh`,
which keeps a coverage profile for each binary. The script exports each profile with `llvm-cov` in
lcov format, which lists the lines that ran. It names each export after the binary's source file
and passes the exports to `scripts/coverage-map.py`, which writes the map. A test that starts the server binary adds that
process's coverage to its own test file. On the 48-core machine the first run took about 12
minutes, half of it the instrumented build in `target/llvm-cov-target`, and later runs 5 to 7
minutes. Two runs in a row gave the same file. The variables of the server binary all start with
`GNOMON_`, and the server refuses one it does not know, so the script's own variables do not.

`scripts/coverage-map.py` fails, naming the file, when a test file has no export, so a new test
file cannot be left out of the map. It also fails, naming the function, when no test file reaches a
SQL function by any of the three ways above. Test files behind `required-features`, the on-demand
performance suite and prompt set, are not part of the run and are left out. When tests fail, the
script still writes the map, since a failed test executed code up to its failure, and then exits
non-zero. On a machine without the Supabase CLI, the `supabase_cli.rs` tests fail this way.

A wrong or stale map can only make a mutant survive that a test left out of the map would have
killed. It never makes a mutant look killed. So before you write a test for a survivor that looks
like a real gap, run that one mutant against the whole crate (see below).

## Running a sweep

`scripts/mutants.py` runs `cargo mutants` on one module, with the module's test files from the map.
Name a source file or a directory. Arguments after `--` go to `cargo mutants`:

```sh
scripts/coverage-map.sh                                        # first, a fresh map
python3 scripts/mutants.py crates/gnomon/src/embed --print     # the command it runs
python3 scripts/mutants.py crates/gnomon/src/embed -- --list   # the mutants, without running them
GNOMON_TEST_CONTAINER_PREFIX=gnomon-embed \
  python3 scripts/mutants.py crates/gnomon/src/embed -- -j 4
```

It passes each test file as a cargo target argument (`--test=embed`, or `--lib` for unit tests) to
both the build and the test run, so a mutant builds only the test binaries it runs. It sets
`TMPDIR` to `target/mutants-tmp`, so the copies of the tree `cargo-mutants` builds in stay off
`/tmp`, and writes `target/mutants.out`. There, `caught.txt`, `missed.txt`, `timeout.txt` and
`unviable.txt` list the mutants by outcome, and `outcomes.json` holds them all. Give each sweep its
own `GNOMON_TEST_CONTAINER_PREFIX` when a module's test files need the database.

To run one survivor against both crates' whole suites, leave out the runner and name the mutant.
On a machine without the Supabase CLI, leave out `supabase_cli.rs`, whose tests fail there:

```sh
cargo mutants --in-place --file crates/gnomon/src/rerank/mod.rs \
  --re 'RerankError::is_transient -> bool with true' --test-package gnomon,gnomon-server \
  --cargo-test-arg=-E --cargo-test-arg='not binary(supabase_cli)'
```

That took 13 minutes for three mutants, against about 20 seconds of tests each from the map.

Code behind a Cargo feature that the sweep does not turn on survives every sweep, because a mutant there
changes nothing that builds. gnomon-server's `otlp` feature, which holds the OTLP exporter in
`src/telemetry.rs`, is one. Such a mutant is not equivalent, so it is not accepted. Run it with the
feature on instead:

```sh
cargo mutants --in-place --file crates/gnomon-server/src/telemetry.rs \
  --cargo-arg=--package=gnomon-server --cargo-arg=--features=otlp --cargo-arg=--test=serve
```

`with_the_otlp_feature_it_exports_the_spans_of_a_request` kills `Telemetry::shutdown with ()` and
`exporter -> ... with Ok(Default::default())` this way (#211). CI does not yet run that test (#229).

### Build copies or one in-place build

`cargo-mutants` either builds each mutant in copies of the tree, one per job (`-j`), or mutates
the checkout and builds in its existing target directory (`--in-place`, one mutant at a time). The
sweep of the embedder and the reranker (#204) measured both on the 48-core machine, with the same
69 mutants, of which 48 build, and the same test files. Each setup ran the whole sweep once; the
per-mutant figures are medians over its mutants:

| Setup | Whole sweep | Build per mutant (median) | Tests per mutant (median) |
|---|---|---|---|
| `--in-place`, existing `target/` | 28 min | 5.1 s | 18.2 s |
| `-j 4`, build copies under `target/mutants-tmp` | 12.5 min | 11.9 s, and up to 134 s for each copy's first build | 32.2 s |

Use build copies with `-j 4` for a sweep: the four jobs finish in under half the time, though each
mutant takes longer while they share the machine. Keep to 6 jobs or fewer on a shared machine. Use
`--in-place` for a handful of mutants, such as one survivor against the whole crate, where each
copy's first build would cost more than it saves. An in-place run changes the checkout's files while
it runs, so edit nothing until it ends. It puts each file back after its mutant.

The copies share one `GNOMON_TEST_CONTAINER_PREFIX`, and with it the test container, while each has
its own target directory and so its own harness lock ([Running the database suites](running.md)).
The measured sweep saw no failure from that: every mutant the copies killed, the in-place run killed
too, or was killed by a test the sweep added.

The sweep of the transaction module (#209), whose 60 test files all need the database, did see
failures, and on a host loaded by other sweeps they made mutants look killed:

- When every copy is building for longer than the container's idle time, the container stops, and
  the copies that test next build the template at once. Tests then fail on a template that another
  copy dropped (`..._building" does not exist`, or `terminating connection due to administrator
  command`). Set `GNOMON_TEST_IDLE_SECONDS` to longer than the sweep, so the template is built once,
  and remove the container when the sweep ends.
- Three suites at once can use up the server's connections (`remaining connection slots are
  reserved`).
- `cargo-mutants` 27.1.0 copies files by reflink where the filesystem can, such as btrfs, and a
  reflinked copy loses its executable bit. A test that runs a script of the repo, such as
  `query_plans`'s `the_plans_script_shows_the_nested_plans_of_a_search_as_a_caller`, fails the
  baseline in every copy. Filter it out of the copies' run (`--cargo-test-arg=-E`) and run it in
  place.
- Tests that time a lock or read the planner's statistics fail under load:
  `add_episode_lock::a_lock_timeout_runs_the_write_again_and_does_not_fail_the_episode`,
  `edges::a_traversal_reads_its_nodes_edges_and_their_rows_by_key`, and
  `no_residue_pipeline`'s test, which can pass nextest's time limit.

So a kill counts only when its test fails because of the mutant, not because of the host. Read the
failure in each caught mutant's log, run again those that failed only in one of these ways, and
run each survivor in place against the whole crate, as *Running a sweep* shows.

## The lines a change touches

CI's `mutants` job ([What CI runs](ci.md)) mutates only the lines a pull request changes. To run the
same on a branch, give the runner its diff against the base. `git diff` must write the `a/` and `b/`
prefixes: a configuration such as `diff.mnemonicPrefix` writes others, which `cargo-mutants` reads
as a diff that changes nothing, so the runner refuses them.

```sh
git -c core.quotePath=false diff --no-ext-diff --src-prefix=a/ --dst-prefix=b/ origin/main...HEAD > target/branch.diff
GNOMON_TEST_CONTAINER_PREFIX=gnomon-diff \
  python3 scripts/mutants.py --in-diff target/branch.diff -- --in-place
python3 scripts/mutants.py --report                     # the survivors, as the job lists them
```

The diff must match the checkout, so commit first. The runner mutates the changed source files of
`gnomon` and `gnomon-server`, and runs the test files the map gives for any of them, plus the test
files the diff adds or changes. A source file the map gives no test file for, such as a new one,
takes the test files of its directory. A survivor there may be false, as with any stale map.

## Accepting a survivor

An accepted Rust survivor is an `exclude_re` entry in `.cargo/mutants.toml`, with a comment giving
the reason. Write the regular expression precisely to the function and the change, so that it
matches that mutant alone and stops matching when the code changes:

```toml
exclude_re = [
    # Equivalent: <the reason no test can tell it apart>.
    'replace <= with < in Window::contains',
]
```

`cargo-mutants` searches the mutant's name for the expression, the name as `--list` prints it with
its file, line and column. Leave the line and column out, so an entry survives unrelated edits, and
name the function so it cannot match a mutant elsewhere. One case needs the column: two operators of
one function can give mutants with the same name, of which only one is equivalent. When the code changes so that an entry no
longer matches, the mutant comes back in the next sweep and is looked at again.
`#[mutants::skip]`, with a reason, is for a function whose every mutant is equivalent, and nothing
less.

An accepted SQL survivor goes in `.cargo/sql-mutants.toml` ([below](#accepting-a-sql-survivor)).

## SQL mutants

No off-the-shelf tool mutates PL/pgSQL, so `scripts/sql-mutants.py` does, with the standard library
only. It reads the migration files with a tokenizer that knows comments, string literals, quoted
identifiers and dollar quoting, finds each function's dollar-quoted body, and makes three kinds of
mutant inside it:

- a comparison flipped at its bound: `<` and `<=`, `>` and `>=`, `=` and `<>`;
- an `and` swapped with `or`, or the reverse. The `and` of a `between` is left alone;
- one term of a `where` clause or join condition dropped: replaced with `true` in a chain of `and`,
  or with `false` in a chain of `or`, so the clause stays valid SQL.

It never mutates a comment, a string literal, top-level DDL such as a table's `check` or a policy,
or a function's header. An `=` that assigns is no comparison: in a `set` list, the options of
`raise ... using`, `get diagnostics`, and a `declare` section.

```sh
python3 scripts/sql-mutants.py list --function gnomon.search_vector
python3 scripts/sql-mutants.py list --file crates/gnomon/migrations/0004_search.sql
GNOMON_TEST_CONTAINER_PREFIX=gnomon-search \
  python3 scripts/sql-mutants.py run --function gnomon.search_vector
```

List mode prints a line per mutant, tab-separated: the file and line, the function, the operator,
the original text, the replacement, and `accepted` or `-`. The line is for people. Nothing else
uses it.

Run mode takes one function or one migration file. It first runs the steps below on the unmutated
files, and stops if they fail. Then, for each mutant, it writes the mutant into the migration file
and:

1. applies all the migration files, each in one transaction, to a fresh database in a scratch
   container, as the test harness builds its template. A mutant that fails to apply is
   **unviable**: a syntax error fails every test, and would otherwise look killed;
2. rebuilds the test binaries in the existing target directory. The migrations are compiled into
   the crate, so only `gnomon` and the test binaries relink;
3. runs the function's test files from the map's `sql` part with `cargo nextest`;
4. reports the mutant **killed**, **survived**, **timeout**, **unviable** or **accepted**, with the
   time each step took. The timeout is three times the unmutated tests, never under 60 seconds.

It prints the counts and the score at the end, and exits non-zero when a mutant survived or timed
out. An accepted mutant still runs, and one that a test now kills is reported, since its entry can
go. The logs, one per mutant, are in `target/sql-mutants/logs`.

The scratch container is `<prefix>-scratch`, and the tests run with
`GNOMON_TEST_CONTAINER_PREFIX=<prefix>`, so their container is `<prefix>-pgvector`. The prefix is
`$GNOMON_TEST_CONTAINER_PREFIX-sql-mutants`, or `gnomon-sql-mutants` when the variable is unset, so
two sweeps with their own prefixes never share a server. At the end the script removes every
container whose name starts with the prefix, and with them the template database each mutant
built: they would otherwise pile up, one per mutant.

The script puts each migration file back after its mutant, and on every way out, an interruption
included. While a mutant is in the file, the original is copied under
`target/sql-mutants/backup`. Only a run killed outright leaves that copy behind, and the next run
refuses to start until you compare it with the migration file, copy it back if they differ, and
delete it. Edit no migration file while a run is going.

On `gnomon.search_vector`, the prototype (branch `prototype/sql-mutants`) measured about 4 s to rebuild,
about 1 s for the template and 30 to 35 s for the tests of its one test file, against about 180 s a
mutant for the whole crate.

### Accepting a SQL survivor

An accepted SQL survivor is an entry in `.cargo/sql-mutants.toml`, with the four fields list mode
prints and the reason:

```toml
[[accepted]]
function = "gnomon.search_vector"
operator = "drop term"
original = "t.tenant_id = p_tenant_id"
replacement = "true"
reason = "Equivalent: <the reason no test can tell it apart>."
```

It names no line number, so it survives edits elsewhere in the file. It accepts every mutant of the
function with that operator and text, so one entry covers a predicate the function repeats word for
word. The cost: a later edit that adds the same text to the function again is accepted with it,
unlooked at, so a reviewer of that edit checks the entry's reason still holds. When the function
changes so that an entry matches no mutant, the script says so on each run, and the mutant comes
back to be looked at again. Comments in the migration files are no place for
an acceptance: consumers copy those files into their own migration chain (ADR-0006), and a
released file never changes.

## In a ticket

A ticket's closing comment reports the named mutation's failing run (`docs/agents/orchestration.md`)
and the survivors in the lines the branch changed, as the `mutants` job lists them. A sweep also
reports its summary before and after.
