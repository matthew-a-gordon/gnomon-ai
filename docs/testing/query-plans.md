# Query plans

The performance suite, its data sets and `scripts/perf.sh` are described in
[The performance suite](performance.md). The test container and its variables are described in
[Running the database suites](running.md).

## Tests

- `crates/gnomon/tests/query_plans.rs` covers the query plans that performance work reads (#124),
  here because CI does not run the performance suite. A Search's plans include a statement nested in
  it that reads the token table, and its own plan finds one row for a worker of the Node's Scope and
  none for a worker of another. A record is on disk before its first plan is taken, and then saves
  the plans of a Search and of a Resolution under the classes they were taken for.
  `scripts/plans.sh` shows the nested plans of a Search as each caller role, and the Search finds no
  row under another Scope's claims. The role holds on a connection `\connect` opens and under
  `psql`'s `-X`, and a Scope with quotes, a backslash and spaces reaches the claims unchanged. That
  test does nothing against a server `GNOMON_TEST_DATABASE_URL` names.
- `crates/gnomon/tests/query_plans.rs` also shows that an Erase Episode's reads of a Node's or an
  Edge's rows go through an index (#301, #377), on analyzed tables that hold 10,000 rows of
  statements, bound statements, Contributions and Versions and 5,000 Community members, all of other
  Nodes and Edges. The reads are the foreign key checks on statements and bound statements of the
  Nodes and Edge it deletes; the `not exists` probes before it deletes them; the history guards on
  the Nodes and Edges it touched; the deletes of the Episode's bound statements; the delete of the
  statement of a Retraction the Erasure removes; and the reset of the statements that name a
  rewound Version. Each probe or delete touches at most 6 blocks a time, the pages from an index's
  root to one leaf, its metapage and the next leaf, and each guard at most 16, so a read of the
  whole Scope, or of the Tenant's part of an index that leads with the Scope, fails the test. A
  read that is not through the index the test names fails it too. Its Erasure runs once, under
  `auto_explain`, in a transaction that is rolled back. Erase Node, Erase Edge and Erase Scope run
  the same foreign key checks and the same probe before a Node is deleted, and the test does not
  run them.
- `crates/gnomon/tests/query_plans.rs` also shows that the deletes of `statement`,
  `bound_statement` and `contribution` rows in `erase_versioned_rows` go through an index (#409),
  as Erase Node, Erase Edge and Erase Scope run them, on analyzed tables that hold 10,000 rows of
  each kind of other Nodes and Edges. The IDs they delete may lie in several Scopes, so the deletes
  name the Scopes of the Nodes and Edges, and use the indexes on `versioned_id` that lead with the
  Scope. Each delete touches at most 24 blocks, where a scan of a table is over 200. An Erase Scope
  of a small Scope may use any index that leads with the Scope, so the test names no index for it.
  Each Erasure runs once, under `auto_explain`, in a transaction that is rolled back.

## Exploring query plans

```sh
scripts/plans.sh                                  # lists the container's databases
scripts/plans.sh gnomon_perf_words_92593_<hash>   # psql on one of them
scripts/plans.sh -r authenticated -t <tenant> -s <scope> <database>
```

`scripts/plans.sh` opens `psql` in a running test container, on the database named. The session has
a caller role, `gnomon_worker` or with `-r` `authenticated`, and claims in the shape the Store sets
for a worker: the role, the Tenant (`-t`) and one Scope (`-s`), by default those of the performance
data sets. `auto_explain` is on for nested statements, with `analyze` and buffers, so each statement
shows the plans of the statements inside the functions it calls, as notices. The container is
`$GNOMON_TEST_CONTAINER_PREFIX-$GNOMON_TEST_IMAGE`, as the harness names it. SQL piped to the
script, and any `psql` arguments after the database, work as usual. The script sets the role and the
settings as connection options, so a connection that `\connect` opens has them too. `reset role`
therefore keeps the caller role. `set role none` returns to the superuser, who bypasses row-level
security. For example, a fused Search by text:

```sql
select * from gnomon.search('21000000-0000-4000-8000-000000000021', 'w100', null, '2025-01-01',
                            null, '{}', 1, 1, 1, 1, 0.5, 0.5, 10);
```

PL/pgSQL plans a statement with its parameters for its first five executions in a session, and after
those it may keep one generic plan. Run a call six times to see what a connection that has served
calls can choose.

To explore a performance data set, run one case by hand with `GNOMON_TEST_IDLE_SECONDS` set, so the
container outlives it. Use the settings of `scripts/perf.sh`, which are part of what decides a plan.
`scripts/perf.sh` itself removes each container when its stage ends.

```sh
export GNOMON_TEST_CONTAINER_PREFIX=gnomon-explore  # perf.sh removes the gnomon-t21 containers
GNOMON_TEST_IDLE_SECONDS=3600 GNOMON_TEST_DATA_DIR=disk \
  GNOMON_TEST_POSTGRES_ARGS="$(sed -n 's/^uncapped_args="\(.*\)"$/\1/p' scripts/perf.sh)" \
  cargo test -p gnomon --features performance --test performance word_frequencies_at_50k -- --nocapture --test-threads=1
scripts/plans.sh                                  # then name the data set it lists
docker rm -f -v gnomon-explore-pgvector               # remove the container and its volume
```
