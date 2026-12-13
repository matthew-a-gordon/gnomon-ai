# Lane 4: the poolers

Lane 4 runs the suite through PgBouncer and through Supavisor in transaction mode, each at its
default settings (ADR-0001, ADR-0020, #63).

```sh
crates/gnomon/tests/support/pooler/run-lane-4.sh [extra cargo nextest arguments]
```

The script needs Docker, `npx` (which comes with the Node that mise installs), and what `scripts/test-node.sh` and `scripts/test-python.sh` need.
For each pooler in `LANE4_POOLERS` (default `pgbouncer supavisor`) it:

1. starts the pooler. PgBouncer 1.26.1, pinned by digest, runs in front of a plain
   `pgvector/pgvector:pg17` container, both named with `GNOMON_TEST_CONTAINER_PREFIX` (default
   `gnomon-t5`), on ports Docker picks. That server allows 400 connections instead of 100, since
   PgBouncer opens up to 20 server connections for each test database and nextest runs one test per
   CPU. Supavisor runs in the Supabase CLI stack whose project id is
   `gnomon-t5`, with only the database and the pooler, on ports 30050 to 30059. Before it starts
   anything, the script checks that no container of `gnomon-t5` or of the prefix exists, running or
   not, and that the block is free in every socket state. If either check fails it stops without
   removing anything, since what it found is not its own. A closing connection gets
   `LANE_BLOCK_WAIT` seconds (default 90) to release a port;
2. prints the pooler's settings, so the log shows they are the defaults: PgBouncer's `show config`,
   and Supavisor's image, tenant and environment without secrets. The one setting the lane chooses
   is the pool mode, `transaction`;
3. points `GNOMON_TEST_DATABASE_URL` at the pooler, so every Store and every raw login-role
   connection goes through it, and `GNOMON_TEST_DIRECT_DATABASE_URL` at the server behind it,
   where the harness builds its templates;
4. runs `cargo nextest run --workspace`: the Rust API, the HTTP API and MCP, with their conformance
   cases. Through Supavisor it runs 8 tests at a time (`LANE4_SUPAVISOR_TEST_THREADS`), because the
   CLI stack's Postgres allows 100 connections;
5. runs the bindings in `LANE4_BINDINGS` (default `node python`; empty skips both) with
   `scripts/test-node.sh` and `scripts/test-python.sh`, which build and install the package and
   replay the conformance cases through it;
6. removes what it started, whether the run passed or not, and nothing else.

To check that nothing is left: `docker ps -a --filter name=gnomon-t5`, or the prefix you set.
Lanes 3 and 4 use fixed port blocks, so one run of either at a time.

## Why the block is 30050 to 30059

The block used to be 56050 to 56059, inside Linux's range for outgoing connections, 32768 to 60999
by default (`/proc/sys/net/ipv4/ip_local_port_range`). An outgoing connection can take any port in
that range, and a closing connection likely held the port that lane 3 failed to bind (#138). The
block now lies below the start of the range, as lane 3's does. The block check runs only when
`LANE4_POOLERS` includes `supavisor`, since PgBouncer publishes on ports Docker picks. The container
check always runs. `LANE_PREFLIGHT_ONLY=1` runs the checks and stops, which `tests/lane_ports.rs`
uses. A host that lowers the start of its range below 30059 needs a different
block, or a reservation in `net.ipv4.ip_local_reserved_ports`. `tests/lane_ports.rs` reads the range
and fails if a lane's ports are inside it.

## Statements

The Store sends every statement unnamed and runs every call in an explicit transaction (ADR-0001),
so the lane changes no pooler setting for prepared statements: PgBouncer's
`max_prepared_statements` and Supavisor's named prepared statements stay at their defaults. That
is the only statement mode gnomon has, and every surface goes through the Store.

## Tenant isolation under concurrency

Each surface has an isolation run beside its cases, `tenants_stay_apart_under_concurrency_*`, with
the steps in `crates/gnomon-conformance/src/isolation.rs`. 24 callers in 12 Tenants run at once on
one database: two Stores for the Rust API, two servers for the HTTP API and MCP, and 12 Clients for
each binding (`crates/gnomon-node/tests/isolation.js`, `crates/gnomon-python/tests/isolation.py`).
Each caller writes Episodes in its own Scope and reads them back with its own Tenant, Scope and
`recorded_by`. It finds its sibling's Episode, in its Tenant but another Scope, and a stranger's,
in another Tenant, invisible, and a read naming the stranger's Tenant fails with
`tenant_mismatch`. Six raw login-role connections run beside them, and each of their transactions
must see no claims and no role. Behind a pooler the callers hold more client connections than its
default pool of 20 server connections, so a role or claims left on a server connection would reach
another caller.

The isolation runs and `concurrency.rs` are one nextest test group, run one at a time, so a lane 4
run stays under PgBouncer's default `max_client_conn` of 100.
