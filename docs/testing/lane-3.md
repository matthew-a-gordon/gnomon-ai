# Lane 3: the Supabase CLI stack

`tests/supabase_cli.rs` is described in [Applying the migration files](migrations.md).

```sh
crates/gnomon/tests/support/supabase/run-lane-3.sh
```

The script needs Docker and `npx`, which comes with the Node that mise installs. It:

1. checks that ports 30030 to 30039 are free in every socket state, and that no container of
   `gnomon-t3` exists, running or not. If either check fails it stops before it starts or removes
   anything, since what it found is not its own. The stack uses only that block, so it never
   collides with another project's stack on the CLI's default ports. A closing connection gets
   `LANE_BLOCK_WAIT` seconds (default 90) to release a port before the script stops;
2. copies the migration files under timestamped names, `<version>_gnomon_<name>.sql`, into the CLI
   project in `crates/gnomon/tests/support/supabase`, whose `config.toml` sets
   `project_id = "gnomon-t3"` and runs only the database, Kong and PostgREST;
3. starts the stack, so the CLI applies the files to its `postgres` database as `postgres`;
4. runs `tests/supabase_cli.rs` with `--run-ignored only` and `GNOMON_TEST_DATABASE_URL` pointed at
   the stack. `GNOMON_TEST_SUPABASE_API_URL` gives those tests the stack's API gateway,
   `http://127.0.0.1:30031`;
5. stops the stack with `supabase stop --project-id gnomon-t3 --no-backup`, whether the run passed
   or not, and stops no other stack.

To check that nothing is left: `docker ps -a --filter name=gnomon-t3`.

## Why the block is 30030 to 30039

The block used to be 56030 to 56039, inside Linux's range for outgoing connections, 32768 to 60999
by default (`/proc/sys/net/ipv4/ip_local_port_range`). An outgoing connection can take any port in
that range. A run failed to bind port 56032 with `address already in use` (#138), and the likely
reason is that a closing connection held it. The cause was not shown. The block now lies below the
start of the range, so no outgoing connection takes one of its ports. The check looks at sockets in
every state, because a check of listening sockets alone cannot see a connection that holds a port.
It also looks at the stack's containers, so a stack that another run owns stops the script before it
starts or removes anything. `LANE_PREFLIGHT_ONLY=1` runs the checks and stops, which
`tests/lane_ports.rs` uses. A host that lowers the start of its range below 30039 needs a different block, or
a reservation in `net.ipv4.ip_local_reserved_ports`. `tests/lane_ports.rs` reads the range and fails
if a lane's ports are inside it.

Lane 3 runs only those tests, not the whole suite: the `supabase/postgres` image of lane 2 covers
the database (ADR-0020). The stack has an `extensions` schema, so the first file creates pgvector
there, which PostgREST does not expose. Where no `extensions` schema exists, pgvector goes in the
migrating role's default schema. The functions that use it keep a search path that names its schema,
so the same files work in either place.
