# Running the database suites

You need Docker. The harness starts the server itself with testcontainers.

mise installs the other tools at the versions the repository pins (see Development in the README).
Run `mise run setup` once in a new checkout or worktree.

The commands below assume mise is active in your shell. Otherwise prefix each with `mise exec --`.
`mise run test` and `mise run test:all` run the first and the last.

```sh
cargo nextest run                            # pgvector/pgvector:pg17
GNOMON_TEST_IMAGE=supabase cargo nextest run # supabase/postgres 17.x
scripts/test.sh                              # both images, one after the other
```

The container:

- is named `$GNOMON_TEST_CONTAINER_PREFIX-<image>`, with the prefix defaulting to `gnomon-test`. On
  a machine where several agents or projects run containers, give each its own prefix, such as
  `gnomon-t2`;
- publishes 5432 on `127.0.0.1` only, on an ephemeral port that Docker picks, so it never collides
  with another stack;
- keeps its data on a tmpfs and is removed when it stops;
- stops itself about 30 seconds after the last test process disconnects, whether the run passed,
  failed or was killed. A run that starts within that window reuses it, and a run that starts while
  the container is stopping waits for its removal and starts a fresh one under the same name.

`GNOMON_TEST_IDLE_SECONDS`, a whole number of seconds above 0, replaces those 30 seconds, to keep a
container and its databases for a look after a run. It takes effect when the harness creates the
container, so a container already running keeps its own time. A container that no client has reached
yet waits ten minutes, or the set time if that is longer. A test drops its own database when it
ends. The template databases and the performance data sets stay.

A process that reuses the container tells its watcher with a lease, and the watcher then starts its
idle time again. This does not cover every case: the watcher can miss a lease made while it runs the
query that ends the old idle period, and then stops the container. The harness claims again only if
the container dies while it waits for the server to answer, so a container that stops after that
fails the tests that use it. The wait for a stopping container, or for a new one to answer, ends
after 240 seconds, and the error names the container and its state. A container of that
name that the harness did not make (it lacks the `gnomon.test-db` label of the prefix) is never
removed: the run fails and tells you. The file lock lives in the target directory and container names
are host-wide, so two worktrees with one prefix do not share the lock: give each its own prefix.

To check that nothing is left: `docker ps -a --filter name=gnomon-test`. To remove one by hand:
`docker rm -f gnomon-test-pgvector`.

## The shared harness

The database suites share the harness in `crates/gnomon/tests/support`. Each test gets a fresh
database, created with `CREATE DATABASE ... TEMPLATE` from a template that holds the migration files
of `gnomon::migrations::MIGRATIONS`, applied in order, each in one transaction, as the migration
role. The harness builds that template once per server and migration set.

In each test database the login role, which every caller connects as, has a `statement_timeout` of
60 seconds (`support::STATEMENT_TIMEOUT`). No test's statement comes near it. A statement that runs
for ever, such as a function a SQL mutant makes loop, then fails its test with SQLSTATE `57014`
well inside nextest's time limit, rather than holding a test thread until the limit ends it. The
operator's connections have no such bound. A Store sets its own statement timeout in each
transaction it opens, 30 seconds by default, over the role's 60, so a looping statement of a Store
call fails after 30. An Erasure runs under the long statement timeout instead, whose default of 0
would lift every limit, so `support::connect_options` sets it to the role's 60 and a looping
Erasure fails after 60.

`GNOMON_TEST_MIGRATIONS_DIR`, when set, names a directory the harness reads the migration files from,
by their names, in place of the SQL compiled into the crate. The SQL mutation script sets it to a
lane's copy of the files, so a mutant needs no rebuild ([Mutation testing](mutation.md#sql-mutants)).
Every test that reads the migration SQL reads it through `support::migration_files`, so all of them
see the directory's files. A file missing from the directory fails the test that reads it.
