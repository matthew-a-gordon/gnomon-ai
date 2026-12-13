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
  `GNOMON_TEST_SUPABASE_CLI` names, as `mise.toml` does for the CLI it installs. Its other tests are lane 3 only, ignored elsewhere. On the
  Supabase CLI stack they show that the CLI applied every file as `postgres`, that PostgREST reaches
  no gnomon table or function, and that no schema PostgREST exposes holds what the files created.
- `crates/gnomon/tests/install.rs` installs the files into a second database on the server, as a
  role that owns it and did not create the gnomon roles. The last file fails to hand the definer
  functions to `gnomon_definer`, `gnomon_writer` and `gnomon_eraser` until a role with ADMIN on all
  three grants the migrating role ADMIN on all three too, with neither SET nor INHERIT: ADMIN on
  `gnomon_definer` alone still fails on `gnomon_writer`, and ADMIN on both still fails on
  `gnomon_eraser`. Then the migrating role keeps no SET on any of them, the owner roles' default
  privileges are those the last file gives them, and the Store accepts the schema. Then, as
  the same migrating role, it applies the upgrade test's seventh file, checks what it left with
  `support::upgrade::check_what_the_seventh_file_left`, and the migrating role holds no SET on an
  owner role afterwards. A second case does the same as a migrating role created NOINHERIT, which
  installs the six files with the same grants, since the last file sets the owner roles' default
  privileges under `set local role` and needs only SET. The seventh file then fails, rolled back,
  because its grants on an owner role's function need that role's privileges, which SET without
  INHERIT does not carry. With those grants made under `set local role <owner>`
  (`support::upgrade::seventh_file_granting_as_the_owners`), it goes through. A third case applies
  the last file one statement at a time, as a tool that commits each statement does, and the
  migrating role still keeps no SET and the owner roles no CREATE, because the hand-over is one
  DO block. A fourth case applies the seventh file from a superuser's session under `set role` to
  the migrating role, as the harness builds a database on the `supabase/postgres` image. A variant
  that returns from each owner role with `reset role`, which then returns to the superuser, fails
  inside `close_change()` with SQLSTATE `P0001`, naming both roles, with the database as it was
  before the file. The seventh file itself, which returns by the name `open_change()` recorded in
  `gnomon.change_migrator`, goes through and leaves no SET. It changes cluster-wide roles, so the step that lets the migrating role act as the three
  roles holds the server's lock, as does the test that no role may act as any of them.
  Four more tests, which need no server, show that the harness reads the files from the directory
  `GNOMON_TEST_MIGRATIONS_DIR` names, as the SQL mutation script's lanes use it, sets the dimension
  in them as in the compiled files, and names a file the directory lacks, and that the third case's
  splitter keeps a `;` inside a comment, a string, a quoted name or a `$$` body.
- `crates/gnomon/tests/upgrade.rs` applies a later migration file on top of the six (#273). The
  test-only seventh file, `crates/gnomon/tests/support/upgrade/0007_later_file.sql`, follows the
  layout the last file describes: `gnomon.open_change()`, each definer function created under its
  owner's role with a return to the migrating role by name, explicit grants, `gnomon.close_change()`, and its own ledger row. It replaces
  `gnomon.record_episode` under `gnomon_writer`, drops `gnomon.count_due(uuid)` and creates
  `gnomon.count_due(uuid, text)` with its grants, and adds `gnomon.count_kinds(uuid)` under
  `gnomon_definer`. It is never in the crate's migration list, and each case applies it to a
  database of its own, as the migrating role logged in as itself (`TestDb::migrator`), under the
  server's lock. The tests check, from the catalog, that after the six files and after the seventh
  no owner role holds CREATE on `gnomon`, the migrating role keeps no SET it lacked, PUBLIC may
  execute no gnomon function, and each definer function has its owner and exactly the grants the
  file states; that no caller role may call either procedure; and, through the Store, that a write
  and its read go through the replaced function. The Store of this build accepts only version 6, so
  that case deletes the file's ledger row 7 first (`upgrade::accept_in_this_build`). Three flawed
  variants, a definer function left with the migrating role, a function PUBLIC may execute and a
  table created under `gnomon_writer`, each fail inside `close_change()` with the database as it
  was before the file, with SQLSTATE `P0001`. So does a function an owner role owns in another
  schema. A change opened twice, or closed without being opened, is refused, and the seventh file
  without its `open_change()` fails at its first step as an owner role and is rolled back. A definer function or a
  function PUBLIC may execute outside `gnomon`, an object of another role, and an object an owner
  role owns in another database on the cluster stop no file. `crates/gnomon/tests/support/upgrade.rs`
  holds the file, its flawed variants and the checks, which assume no particular migrating role,
  so a test of a second migrating role can use them too.
