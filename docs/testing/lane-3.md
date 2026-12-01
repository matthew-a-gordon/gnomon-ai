# Lane 3: the Supabase CLI stack

`tests/supabase_cli.rs` is described in [Applying the migration files](migrations.md).

```sh
crates/gnomon/tests/support/supabase/run-lane-3.sh
```

The script needs Docker and `npx`. It:

1. checks that ports 56030 to 56039 are free. The stack uses only that block, so it never collides
   with another project's stack on the CLI's default ports;
2. copies the migration files under timestamped names, `<version>_gnomon_<name>.sql`, into the CLI
   project in `crates/gnomon/tests/support/supabase`, whose `config.toml` sets
   `project_id = "gnomon-t3"` and runs only the database, Kong and PostgREST;
3. starts the stack, so the CLI applies the files to its `postgres` database as `postgres`;
4. runs `tests/supabase_cli.rs` with `--run-ignored only` and `GNOMON_TEST_DATABASE_URL` pointed at
   the stack. `GNOMON_TEST_SUPABASE_API_URL` gives those tests the stack's API gateway,
   `http://127.0.0.1:56031`;
5. stops the stack with `supabase stop --project-id gnomon-t3 --no-backup`, whether the run passed
   or not, and stops no other stack.

To check that nothing is left: `docker ps -a --filter name=gnomon-t3`.

Lane 3 runs only those tests, not the whole suite: the `supabase/postgres` image of lane 2 covers
the database (ADR-0020). The stack has an `extensions` schema, so the first file creates pgvector
there, which PostgREST does not expose. Where no `extensions` schema exists, pgvector goes in the
migrating role's default schema. The functions that use it keep a search path that names its schema,
so the same files work in either place.
