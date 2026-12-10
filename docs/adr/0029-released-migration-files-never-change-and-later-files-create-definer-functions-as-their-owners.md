---
status: accepted
---

# Released migration files never change, and a later file creates each definer function as its owner

A migration file that a `v*` tag has released never changes, and CI enforces it. A later release changes the schema only through new, higher-numbered files. A later file that replaces, recreates or adds a definer function creates it under the role that owns it, between `call gnomon.open_change()` and `call gnomon.close_change()`, and grants EXECUTE explicitly. `close_change()` checks the result and rolls the file back when it left the schema weaker. In 0.x an upgrade stops every older binary: the Store accepts one schema version. We chose this because ADR-0006 promised unchangeable files without enforcing them, because the `gnomon.schema_version` ledger records only a number, and because a later file could not change a definer function at all. `create or replace` needs ownership, which the migrating role held only during the last file's hand-over. A function dropped and recreated loses its owner and its grants. A new function gets PUBLIC EXECUTE.

## The freeze

The `lint` job runs `scripts/check-migration-freeze.sh` right after its checkout. The script lists every `v*` tag the checked-out commit descends from (`git tag --merged HEAD --list 'v*'`), pre-release tags such as `v0.1.0-rc.1` included, because the release workflow publishes on every `v*` tag. Every file under `crates/gnomon/migrations` at any of those tags must be the same blob in the commit. The script fails with exit code 1 when one was edited, deleted or renumbered. Its message names the file and the tag that froze it, the oldest by version that holds it. With no such tag it passes, so the files may still be rewritten until the first tag, as ADR-0006 allows.

It checks every tag the commit descends from, not only the newest. `git describe` names the tag nearest the commit, and after a hotfix branch is merged with the hotfix as the first parent it names the hotfix tag, so a file released by a later tag on `main` would go unchecked. The script compares the commit, not the working tree. The checkout fetches the whole history and the tags (`fetch-depth: 0`, `fetch-tags: true`): a shallow clone sees no tag and would pass. `crates/gnomon/tests/release.rs` checks both settings and the step.

The ledger stays a number. The freeze makes the number name the SQL that was applied.

## `open_change()` and `close_change()`

The last of the six files, `0006_grants.sql`, defines both procedures. Each is `security invoker` with `search_path = pg_catalog, pg_temp`, and each is revoked from PUBLIC by name, since `revoke ... on all functions` leaves procedures out. No caller role may call them: `authenticated` and `gnomon_worker` get `insufficient_privilege`.

`gnomon.open_change()`, for each of `gnomon_definer`, `gnomon_writer` and `gnomon_eraser`:

- grants the migrating role SET on the role, when `pg_has_role(current_user, role, 'SET')` is false;
- grants the role CREATE on the `gnomon` schema.

A migrating role that created the roles holds ADMIN on them and may grant itself SET. So may a second migrating role that holds ADMIN without SET. The procedure records the roles it granted in the transaction-local setting `gnomon.change_granted`, as an array, `{}` when it granted none, and the migrating role, the `current_user` that opened the change, in a second one, `gnomon.change_migrator`, as a plain role name. It refuses a second open in the same transaction. No table is used, and the settings end with the file's transaction.

`gnomon.close_change()` refuses when no change is open, and when `current_user` is not the role `gnomon.change_migrator` names: the file did not return to the role that opened the change, and the message names both roles. Otherwise it revokes CREATE on `gnomon` from the three roles, revokes the SET grants `gnomon.change_granted` lists from the recorded role, and clears both settings. Then it raises SQLSTATE `P0001`, which rolls back the file's transaction, when any of these holds:

- a `security definer` function in `gnomon` is owned by none of the three roles;
- PUBLIC may execute a function or procedure in `gnomon`;
- one of the three roles owns anything in the current database except a function in `gnomon`. It reads `pg_shdepend`, where PostgreSQL records the owner of every object in every catalog, and leaves out the roles' default privileges. A function they own in another schema counts, since a definer function there would run with their grants.

The error is a plain `P0001` and carries no gnomon SQLSTATE, because a failed migration file is not a Store error. The last file's hand-over uses the same procedures: `open_change()`, its `alter function ... owner to` statements, the default privileges below, then `close_change()`, all in one DO block, so the hand-over is one transaction even when a tool commits each statement on its own. The functions in the earlier files are still created by the migrating role and handed over in the last file, so a chain applied part of the way has no definer function owned by an owner role.

## Default privileges

The last file runs, for each owner role:

```sql
set local role gnomon_writer;
alter default privileges revoke execute on functions from public;
```

then sets the role that ran the hand-over again, by name rather than with `reset role`, which would return to the session's own role when a tool applies the file under `set role`. Without `for role`, the statement applies to the current role, so SET on the owner role is enough. `alter default privileges for role gnomon_writer, ...` would need the owner role's privileges, that is INHERIT on it (`has_privs_of_role` in PostgreSQL's `aclchk.c`), which a NOINHERIT migrating role lacks: it could not install the last file. Both forms leave the same rows in `pg_default_acl`, one per owner role, for functions in every schema, granting EXECUTE to the owner role alone.

So a function an owner role creates never holds PUBLIC EXECUTE. The statement names no schema. In PostgreSQL, default privileges given `in schema` are added to the global defaults, so the per-schema form cannot take away PUBLIC's EXECUTE: #273 measured it on PostgreSQL 17: a function an owner role created afterwards kept the built-in default ACL, which grants PUBLIC EXECUTE, under the per-schema form, and an ACL that grants only its owner under the global one. The owner roles create objects nowhere but `gnomon`, and `close_change()` refuses anything else they own.

## The layout of a later file

A later file runs in one transaction, because `open_change()`'s record of its grants ends with the transaction. It is applied by the role that applied the six files, or by a superuser: that role owns the `gnomon` schema, so it may grant CREATE on it, and owns the two procedures, which no other role may call.

1. `call gnomon.open_change();`
2. For each definer function: `set local role <owner>;`, the `create or replace function`, then the return to the migrating role, `select pg_catalog.set_config('role', pg_catalog.current_setting('gnomon.change_migrator'), true);`.
3. Explicit `grant execute` statements.
4. `call gnomon.close_change();`
5. The file's own `gnomon.schema_version` insert.

`create or replace function` keeps the function's owner and its grants. A function dropped and recreated loses both, so the file grants again in step 3. Grants are never restored automatically: a function whose signature or meaning changed gets only the grants the file states. An invoker function is created by the migrating role, as in the six files, and the file revokes PUBLIC's EXECUTE on it explicitly, or `close_change()` refuses the file. Each owner and each grant appears in the file beside the definition, where a reviewer reads it. The comment near the top of `0006_grants.sql` documents the layout.

The return in step 2 names the migrating role, from `gnomon.change_migrator`, which is part of the layout: `open_change()` sets it, and nothing else sets it. `set_config('role', ..., true)` acts as `set local role`, and SET ROLE's permission check still runs against the session's own role. `reset role` would return to the session's own role, which is the migrating role only when the session logged in as it. A tool that applies the files under `set role`, as the test harness builds a database on the `supabase/postgres` image, would then run the rest of the file, and `close_change()`, as another role. `close_change()` would revoke the SET grants from that role, which only warns, and leave them on the migrating role. So it refuses a file that does not end on the role that opened the change. A file that forgot `open_change()` fails closed: its first step as an owner role fails without the grants, `current_setting('gnomon.change_migrator')` raises when the setting was never made in the session and names the empty role `""` when an earlier change cleared it, and `close_change()` refuses an unopened change. A DO block per function, keeping `current_user` in a variable as the last file's hand-over does, would work as well, but would put each function's body inside another dollar-quoted block.

A grant in step 3 on an owner role's function needs that role's privileges, which SET without INHERIT does not carry. Step 3 relies on the grant `open_change()` makes. A grant with no INHERIT option takes the member's own INHERIT attribute, which a role has unless it was created NOINHERIT. So a migrating role with that attribute inherits the owner role's privileges and may grant EXECUTE on its functions. Two kinds of migrating role do not inherit them: one created NOINHERIT, and one that already holds SET on an owner role without INHERIT, to which `open_change()` grants nothing. Either runs its step-3 grants under `set local role <owner>` and returns as in step 2.

`crates/gnomon/tests/upgrade.rs` applies a test-only seventh file, `crates/gnomon/tests/support/upgrade/0007_later_file.sql`, which the crate never embeds. The file replaces a function `gnomon_writer` owns, drops one and recreates it with a new signature, and adds a definer function under `gnomon_definer`. Flawed variants show `close_change()` refusing each case and leaving the catalog as it was. `crates/gnomon/tests/install.rs` applies the same file as a second migrating role, which did not create the owner roles and holds ADMIN on them. It also installs the six files as a second migrating role created NOINHERIT, shows the seventh file's grants failing for it, and applies the file once its grants run under `set local role <owner>`. It applies the seventh file under `set role`, from a superuser's session, where the file goes through, and a variant that returns with `reset role`, which `close_change()` refuses, leaving the catalog as it was.

## Deploys in 0.x stop everything

`gnomon::migrations::ACCEPTED_SCHEMA_VERSIONS` holds one version, the last file's. Once a release's files are applied, every older binary's Store refuses the database with `schema_version`, and a newer binary refuses the database until they are. So an upgrade is a stop-the-world deploy, in this order:

1. Stop every binary of the older release.
2. Apply the new files.
3. Start the new release.

The ledger has no compatibility column. #270 tracks a friendlier upgrade path, with rolling deploys and a way to list the files a database lacks.

## Considered options

- A digest of each file in the ledger, checked by the Store. A consumer edits `gnomon.embedding_dimension()` before applying the files (ADR-0006), and a migration tool may reformat them, so the digest would fail on databases that are correct. The freeze makes the number enough.
- Checking only the newest tag, found by `git describe`. After a merged hotfix branch it names the hotfix tag and hides a later one.
- Copying the grant steps and the checks into each later file. Each file would repeat the SET and CREATE grants, their revokes and the catalog checks, and any copy could drift or skip a check. One reviewed pair of procedures does it for every file, the last of the six included.
- An owner table that maps each definer function to its role, read by the closing procedure. It is one more object to keep in step with the functions, it outlives the file, and it states each owner away from the function it names.
- Owner arguments to the closing procedure, which would hand each function to its role. The owners would again be stated apart from the definitions. A function the migrating role creates also takes the migrating role's default privileges, not the owner role's, so a new function would hold PUBLIC EXECUTE after the hand-over unless the file revoked it.
- Default privileges `in schema gnomon`, as the spec first wrote them. They cannot revoke PUBLIC's EXECUTE, as above.
- Accepting the previous schema version as well (N-1). A rolling deploy applies the new files while older binaries still run, so it needs an older binary to accept the newer schema. Accepting N-1 lets a newer binary run on the older schema, which is the other direction. It would also need every release to keep running on the schema before it.

## Consequences

- A fix to the schema after a tag is a new file, with a higher number than every released one. A file numbered below a released one, such as `0004a`, passes the check, but a consumer that copies only the new files would apply it last.
- The two procedures, the default privileges and the layout are themselves frozen by the first tag, since they live in the last of the six files. They must be right before 0.1.
- A database built from files no tag released cannot be upgraded and is rebuilt at 0.1. SECURITY.md lists it as unsupported.
- The checks guard against mistakes in shipped files, not against a hostile migrating role, which ADR-0024 leaves to the operator.
- Every 0.x upgrade has downtime: from stopping the older binaries until the new release starts.
- ADR-0006's promise that a released file never changes is now enforced.
