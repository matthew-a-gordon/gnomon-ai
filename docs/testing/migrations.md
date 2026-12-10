# Applying the migration files

- `crates/gnomon/tests/alembic.rs` applies the migration files with Alembic itself, through `uvx`
  with Alembic, SQLAlchemy and psycopg pinned: one revision, as the README shows it, runs the files
  with `exec_driver_sql` and no parameters, `alembic upgrade head` applies it, and the Store accepts
  the schema. It runs once with pgvector in the default schema and once with an `extensions` schema,
  and checks that the first file created pgvector and btree_gist there.
- `crates/gnomon/tests/supabase_cli.rs` copies the files into a temporary `supabase/migrations`
  under timestamped names, after a consumer's own migration, and applies them with the Supabase
  CLI's own runner, `supabase migration up`, to a database of the suite's server, with pgvector in
  the default schema and in `extensions`. It needs `npx`, or an installed CLI that
  `GNOMON_TEST_SUPABASE_CLI` names. Its other tests are lane 3 only, ignored elsewhere. On the
  Supabase CLI stack they show that the CLI applied every file as `postgres`, that PostgREST reaches
  no gnomon table or function, and that no schema PostgREST exposes holds what the files created.
- `crates/gnomon/tests/install.rs` installs the files into a second database on the server, as a
  role that owns it and did not create the gnomon roles. The last file fails to hand the definer
  functions to `gnomon_definer`, `gnomon_writer` and `gnomon_eraser` until a role with ADMIN on all
  three grants the migrating role ADMIN on all three too, with neither SET nor INHERIT: ADMIN on
  `gnomon_definer` alone still fails on `gnomon_writer`, and ADMIN on both still fails on
  `gnomon_eraser`. Then the migrating role keeps no SET on any of them and the Store accepts the
  schema. It changes cluster-wide roles, so the step that lets the migrating role act as the three
  roles holds the server's lock, as does the test that no role may act as any of them.
  Three more tests, which need no server, show that the harness reads the files from the directory
  `GNOMON_TEST_MIGRATIONS_DIR` names, as the SQL mutation script's lanes use it, sets the dimension
  in them as in the compiled files, and names a file the directory lacks.
