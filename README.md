# gnomon

> **gno·mon** /ˈnoʊ.mɒn/ (*NOH-mon*) &nbsp; *noun*
>
> 1. The part of a sundial that casts the shadow by which the time is read.
> 2. *Geometry.* The figure left when a parallelogram is removed from one corner of a larger, similar parallelogram.
>
> *Origin:* Greek *gnōmōn*, "indicator, one who knows," from *gignōskein*, "to know."

Gnomon is a bi-temporal knowledge graph for agentic AI systems. It is built on plain Postgres and needs no dedicated graph database.

Every Version in gnomon carries two times: when it was true in the world, and when the system came to know it. An agent can therefore ask what was true at a past instant and what it believed at a past instant as two separate questions. A correction writes a new version instead of overwriting the old one. Every belief traces back to the source it came from. Tenants are isolated by Postgres row-level security.

The name fits on both counts. A gnomon tells the time by the shadow it casts, and the word comes from the Greek for "one who knows."

## Status

The data model is in place, and so is the packaging of the Python package, the npm package, the server binary and its container image. No `v*` tag exists yet, so nothing is released. Until the first tag the schema's migration files may still be rewritten, and a database built from them has to be rebuilt at 0.1 ([Upgrading](#upgrading)).

## Using gnomon

An application reaches gnomon through the Rust crate, the Python package `gnomon-ai`, the npm package `gnomon-ai`, or the server's HTTP API and MCP endpoint. `docs/consumer-guide.md` helps you choose one and use it safely: which hosts run the packages, how to pass a verified caller, cancellation and deadlines, running the queue, and the pool settings.

## Installing the schema

gnomon never changes your schema itself. Its schema is six plain SQL files in `crates/gnomon/migrations`, `0001_schema.sql` to `0006_grants.sql`. Copy them into your own migration chain, and your tooling applies them like any other migration, in order, each in one transaction. A `#NNN` in a comment in these files is an issue of this project on GitHub. Every gnomon object lives in the `gnomon` schema. Keep that schema out of PostgREST's exposed schemas, so clients reach the Store only through gnomon.

The files state the embedding dimension once, in `gnomon.embedding_dimension()` in `0001_schema.sql`:

```sql
create function gnomon.embedding_dimension() returns integer
  language sql immutable parallel safe security invoker set search_path = pg_catalog, pg_temp
  as $$ select 1536 $$;
```

If your embedding model has another width, edit `1536` before you apply the files. Change nothing else.

### With psql

```sh
for f in migrations/gnomon/*.sql; do
  psql -v ON_ERROR_STOP=1 --single-transaction -f "$f" "$DATABASE_URL"
done
```

### With Alembic

Copy the files into a `gnomon/` directory beside your `versions/` directory, and add one revision that runs them. `no_parameters` sends the SQL to the driver as written, so neither Alembic nor the driver reads a `%` or a `:` in it as a placeholder.

```python
"""gnomon's migration files."""

from pathlib import Path

from alembic import op

revision = "gnomon_0006"
down_revision = None  # your chain's head
branch_labels = None
depends_on = None

GNOMON = Path(__file__).resolve().parent.parent / "gnomon"
FILES = [
    "0001_schema.sql",
    "0002_kinds.sql",
    "0003_reads_and_writes.sql",
    "0004_search.sql",
    "0005_erasure.sql",
    "0006_grants.sql",
]


def upgrade() -> None:
    for name in FILES:
        sql = (GNOMON / name).read_text(encoding="utf-8")
        op.get_bind().exec_driver_sql(sql, execution_options={"no_parameters": True})


def downgrade() -> None:
    raise NotImplementedError("gnomon's migrations have no downgrade")
```

### With the Supabase CLI

Copy each file into `supabase/migrations` as `<timestamp>_gnomon_<name>.sql`, with timestamps after your own latest migration and in the files' order, such as `20250101000001_gnomon_0001_schema.sql`. Supabase has an `extensions` schema, which PostgREST does not expose, and the first file creates pgvector and btree_gist there.

### Upgrading

A database built from files that no `v*` tag has released cannot be upgraded: until the first tag the files may still be rewritten, and no later file is written for them. Drop it and rebuild it at 0.1 from the released files.

A file never changes once a `v*` tag has released it, pre-release tags such as `v0.1.0-rc.1` included. CI fails when a commit edits, deletes or renumbers a file that any `v*` tag it descends from holds (`scripts/check-migration-freeze.sh`). A later release adds files with higher numbers. Copy only the new ones: with psql, apply them in order, each in one transaction (`psql -v ON_ERROR_STOP=1 --single-transaction -f <file>`); with Alembic, add a revision that runs them after your head; with the Supabase CLI, give them timestamps after your latest migration. Apply them as the role that applied the first six files, or as a superuser: that role owns the `gnomon` schema and the two procedures a later file calls, `gnomon.open_change()` and `gnomon.close_change()`. The Store refuses to run against a schema whose `gnomon.schema_version` is not the one it expects.

Each 0.x release accepts one schema version, so an upgrade is a stop-the-world deploy (ADR-0029). Do these steps in order:

1. Stop every binary of the older release: servers, workers and applications that use the bindings. Once the new files are applied, an older binary's Store refuses the database.
2. Apply the new files.
3. Start the new release.

Rolling deploys are not supported yet (#270).

#### Writing a later file

This part is for contributors. A later file that replaces, recreates or adds a definer function creates it under the role that owns it, between `call gnomon.open_change()` and `call gnomon.close_change()`. The file runs in one transaction, because `open_change()`'s record of its grants ends with the transaction. It is laid out as:

1. `call gnomon.open_change();`
2. For each definer function: `set local role <owner>;`, the `create or replace function`, then the return to the migrating role, `select pg_catalog.set_config('role', pg_catalog.current_setting('gnomon.change_migrator'), true);`.
3. Explicit `grant execute` statements. A dropped and recreated function has lost its grants, and nothing restores them.
4. `call gnomon.close_change();`
5. The file's own `gnomon.schema_version` insert.

`close_change()` rolls the file back when:

- a definer function in `gnomon` is owned by none of `gnomon_writer`, `gnomon_definer` and `gnomon_eraser`;
- PUBLIC may execute a function or procedure in `gnomon`;
- one of those three roles owns anything else in the database.

So revoke PUBLIC's EXECUTE on each new invoker function explicitly. It also refuses a file that did not return to the role that opened the change.

The setting `gnomon.change_migrator` is part of the layout: `open_change()` sets it to the migrating role, and nothing else sets it. `reset role` in place of the return in step 2 goes back to the session's own role, which is the migrating role only when the session logged in as it. A tool that applies the files under `set role` would end on another role, and `close_change()` refuses the file.

A grant in step 3 on an owner role's function needs that role's privileges, which SET without INHERIT does not carry. The grant `open_change()` makes carries INHERIT when the migrating role has the INHERIT attribute, as roles do unless created NOINHERIT. A NOINHERIT migrating role, or one that already holds SET on an owner role without INHERIT, runs its step-3 grants under `set local role <owner>` and returns as in step 2.

The comment above the procedures in `crates/gnomon/migrations/0006_grants.sql` gives the same layout, and `crates/gnomon/tests/support/upgrade/0007_later_file.sql` is an example. ADR-0029 records why.

### What the database needs

- The floor is PostgreSQL 17, pgvector 0.7.0 or later, and btree_gist (ADR-0023). The first file creates each extension when it is missing, in the `extensions` schema when that schema exists and in the migrating role's default schema otherwise. btree_gist is a trusted extension, so a role with CREATE on the database may create it. On Azure Flexible Server, add `vector` and `btree_gist` to `azure.extensions` first.
- The functions that use pgvector keep a search path of `pg_catalog`, pgvector's schema and `pg_temp`, set when the files run. So no untrusted role may have CREATE on pgvector's schema, and moving the extension to another schema later breaks those functions.
- The role that applies the files needs CREATE on the database, the right to create pgvector, and CREATEROLE when the gnomon roles `authenticated`, `gnomon_worker`, `gnomon_writer`, `gnomon_definer` and `gnomon_eraser` do not exist yet. `gnomon_writer`, `gnomon_definer` and `gnomon_eraser` are NOLOGIN and NOINHERIT, cannot bypass row-level security and are members of no role, and no caller role may be a member of any of them. The first file refuses a role of these names that holds more than that, but it does not check what they own. `gnomon.close_change()` does, in the handover at the end of `0006_grants.sql` and at the end of each file a later release adds to change a definer function, and refuses the file when one of the three owns anything but a gnomon function, so that row-level security holds each to its policies. When the callers or these roles lack USAGE on pgvector's schema, the first file grants it, so the role must be able to. The last file hands every write function to `gnomon_writer`, Kind registration, the merge-rule setter and the search index trigger to `gnomon_definer`, and Erasure to `gnomon_eraser`, which needs the role to act as each for that step. A role that created them holds ADMIN on each and grants itself that for the step. When another role created the gnomon roles, for example for another database on the same cluster, the last file fails with `permission denied to grant role "gnomon_definer"` (or `"gnomon_writer"` or `"gnomon_eraser"`) until a role with ADMIN on all three runs `grant gnomon_definer, gnomon_writer, gnomon_eraser to <migrating role> with admin option, inherit false, set false`. The migrating role may be NOINHERIT. `tests/install.rs` shows each case.
- Grant `authenticated` and `gnomon_worker` to the role the Store logs in as. That login role should not own gnomon's tables, because a table's owner is not held to row-level security. The files grant Kind registration (`gnomon.register_kind`, `gnomon.set_merge_rule`) and Erasure (`gnomon.erase_episode`, `gnomon.erase_node`, `gnomon.erase_edge`, `gnomon.erase_scope`) to no role. Grant EXECUTE on them to the roles you choose.
- Erasure takes advisory locks, each an entry in the server's shared lock table of `max_locks_per_transaction * (max_connections + max_prepared_transactions)` entries. `erase_scope` takes one for its Scope and none for each of that Scope's own Episodes, Nodes and Edges, however large the Scope is. It takes more only for what reaches in from other Scopes (each of those Scopes, each of their Edges that joins one of its Nodes, and each endpoint they hold of an Edge it erases), and for each stored embedding that its deleted texts share with other rows. `erase_episode`, `erase_node` and `erase_edge` take one for each Scope they reach and each Node and Edge they touch. An Erase Episode across 500 Nodes that only that Episode held took 502 of them, one for the Scope, one for the Episode and one for each Node. In a test on PostgreSQL 17 with `max_connections` 100 and the default `max_locks_per_transaction` of 64, a table of 6,400 entries, one transaction held 5,000 advisory locks and failed at 20,000. So 500 Nodes need no change to the setting. Raise it before you erase Episodes cited across many thousands of Nodes, Scopes that many thousands of other Scopes' Edges reach into, or texts that share many thousands of embeddings with other rows.
- While `erase_scope` runs, every write to that Scope waits. A write that waited then goes ahead, unless it reaches its statement timeout first. What it adds lands in the Scope, and one that names something the Erasure removed is refused. Stop recording for a user before you erase their Scopes.
- A large Erasure can take many seconds. An Erase Episode across 500 Nodes that only that Episode held took 1.1 seconds, in a Scope that also held 50,000 other Nodes, 50,000 Edges, 200,000 statements and 100,000 bound statements. Before Erasure's other reads went through an index it took 12 seconds, and before the indexes on the Node or Edge of `statement` and `bound_statement` it took 29 seconds. Each is the median of three runs on PostgreSQL 17 with default settings, on a 48-core machine with the database in memory, so expect longer on a disk. A large Erasure can outlast the Store's [statement timeout](#connecting), 30 seconds by default, so the four Erasure calls run under `[pool] long_statement_timeout` instead, which has no limit by default. To bound them, set it in the process that runs them to well over the time your largest Erasure takes; an Erasure that reaches it fails with `Error::Timeout` and saves nothing. Leave it at 0 to have none, and note that 0 also overrides a `statement_timeout` on the login role. The ordinary `statement_timeout` still bounds every other call.
- To switch a deployment to multi-tenant mode as a role other than the one that applied the files, grant it EXECUTE on `gnomon.switch_to_multi_tenant()`, SELECT on `gnomon.tenancy` and UPDATE (mode, switched_at) on it.
- A restore with pg_dump, pg_upgrade or a physical backup keeps the history of Versions, Citations, Summaries and Communities safe. Each Version, Citation, Summary, Community, Summary Citation, Community member and Community Citation keeps the mark of the transaction that wrote it in `written_in`, and a closed Version keeps the mark of the one that closed it in `closed_in`. A restore with pg_dump onto a new cluster keeps those marks, but the new cluster counts transaction ids from the start again, so a later transaction can hold an id an old row carries. So each mark is paired with the time its transaction started. The writer deletes such a row only when its `written_in` is the current transaction's id and its start time is the current transaction's start. That time is `recorded_from` for a Version, a Summary or a Community, `recorded_at` for a Citation of a Version, and the `recorded_from` of its Summary or Community for a Summary's Citation, a Community's member or a Community's Citation. The writer reopens a Version only when the same holds of `closed_in` and `recorded_to`. It adds a Citation or a member to a Summary or Community only when the same holds of the Summary's or Community's `written_in` and `recorded_from`. A restored row whose mark matches stays committed history.

### Claims, Scopes and who recorded an Episode

The database trusts the claims in `request.jwt.claims`, which the Store sets for each call from what the application passes it. The Store does not verify them: the application verifies the token first and passes `Store::as_user` the claims it verified. So the login role, and raw SQL, must never reach end users.

Callers hold no write privilege on any gnomon table. Every write goes through a Store function owned by `gnomon_writer`, which runs under its own row-level security policies (ADR-0009, ADR-0024). Four functions decide what a call may reach. The reference versions read these claims:

| Function | Returns | Reads |
|---|---|---|
| `gnomon.tenant_id()` | the call's Tenant | `app_metadata.tenant_id`, or the default Tenant in single-tenant mode |
| `gnomon.allowed_scopes()` | the Scopes the caller may read | `app_metadata.scopes` |
| `gnomon.writable_scopes()` | the Scopes the caller may write | the same Scopes as `gnomon.allowed_scopes()` |
| `gnomon.user_id()` | who records an Episode or its Retraction | `sub`, or null when it is missing or empty |

A token without `app_metadata.tenant_id` and `app_metadata.scopes` therefore reaches nothing until you add those claims or replace the functions. A write needs its Scope in both lists, so a caller may read a Scope it may not write: every write to it is refused with `insufficient_privilege` and the message "Scope ... is read-only for the caller". A row in a writable Scope may still refer to one there, such as an Edge to a Node of a read-only Scope or a Summary of it. Erasure needs the named Episode's, Node's or Edge's Scope, or the named Scope, to be readable and writable, and a hidden one fails as an absent one does. It still removes what depends on it in every Scope of the Tenant, and its result names only what the caller can read (see Data protection below).

A background job acts as a worker for one Tenant and Scope. `Store::as_worker(tenant, scope, user)` sets the claims `{"role": "gnomon_worker", "sub": <user>, "app_metadata": {"tenant_id": <tenant>, "scopes": [<scope>]}}`, with no `sub` when `user` is `None`. Pass the user a job works for, such as the person whose upload it imports, and the Episodes it records name them in `recorded_by`. Without one, `recorded_by` is null, and gnomon still records the Episode.

`Caller::read_episode` returns `recorded_by`, and for a retracted Episode when it was retracted and by whom. Whoever can read the Episode can read both, and erasing it removes both. Each edit by a person is an Episode of its own, so a Version, Summary or Community leads to who stated it through its Citations, and a write that cites an older Episode shows who recorded that one. gnomon records nothing else about who made a write: not who ran an Erasure, registered a Kind or set a merge rule. Your application logs what it needs (ADR-0003).

To resolve any of the four your own way, replace it with `create or replace function` after the files run, keeping its signature. These rules apply to all four, because each runs as the caller during a read, as `gnomon_writer` during a write, as `gnomon_eraser` during an Erasure and as `gnomon_definer` during Kind registration, the merge-rule setter and the search index trigger:

- Read only the claims, or reach other data through a `SECURITY DEFINER` function of your own.
- Do not depend on `current_user`.
- Grant whatever outside gnomon it calls to `authenticated`, `gnomon_worker`, `gnomon_writer`, `gnomon_definer` and `gnomon_eraser`.
- Answer for worker claims too. Tell a worker call by its `role` claim, because a worker call may carry `sub`.
- End every `search_path` it sets, or that a function it calls sets, in `pg_temp` (ADR-0009).
- Write it in PL/pgSQL, as the reference versions are. A SQL function with a `SET` clause is never inlined, and PostgreSQL 17 plans its body again for each statement that calls it, while PL/pgSQL keeps its plans for the session. One write runs hundreds of statements that call these functions (ADR-0005).

gnomon's policies call each function in a sub-select of its own, so PostgreSQL runs it once for a statement and not once for each row the policy checks, and the conditions stay index conditions. A policy of your own that calls them should do the same, and cast a Scope set so that `any` reads it as one array:

```sql
using (tenant_id = (select gnomon.tenant_id())
       and scope = any ((select gnomon.allowed_scopes())::text[]))
```

For example, a deployment that keeps each user's Scopes in a membership table of its own:

```sql
create schema membership;
create table membership.member (
  user_id text not null,
  scope text not null,
  writable boolean not null,
  primary key (user_id, scope)
);

create function membership.scopes(p_writable boolean) returns text[]
  language plpgsql stable security definer set search_path = pg_catalog, pg_temp
  as $$
  begin
    return (
      select coalesce(pg_catalog.array_agg(m.scope order by m.scope), '{}')
      from membership.member m
      where m.user_id = nullif(pg_catalog.current_setting('request.jwt.claims', true), '')::jsonb
                          ->> 'sub'
        and (m.writable or not p_writable));
  end
  $$;
revoke all on function membership.scopes(boolean) from public;
grant usage on schema membership
  to authenticated, gnomon_worker, gnomon_writer, gnomon_definer, gnomon_eraser;
grant execute on function membership.scopes(boolean)
  to authenticated, gnomon_worker, gnomon_writer, gnomon_definer, gnomon_eraser;

create or replace function gnomon.allowed_scopes() returns text[]
  language plpgsql stable parallel safe security invoker set search_path = pg_catalog, pg_temp
  as $$
  declare
    c jsonb := nullif(pg_catalog.current_setting('request.jwt.claims', true), '')::jsonb;
  begin
    if c ->> 'role' = 'gnomon_worker' then
      return array(select pg_catalog.jsonb_array_elements_text(c -> 'app_metadata' -> 'scopes'));
    end if;
    return membership.scopes(false);
  end
  $$;

create or replace function gnomon.writable_scopes() returns text[]
  language plpgsql stable parallel safe security invoker set search_path = pg_catalog, pg_temp
  as $$
  declare
    c jsonb := nullif(pg_catalog.current_setting('request.jwt.claims', true), '')::jsonb;
  begin
    if c ->> 'role' = 'gnomon_worker' then
      return gnomon.allowed_scopes();
    end if;
    return membership.scopes(true);
  end
  $$;
```

`tests/writable_scopes.rs` runs this example for reads, writes and Erasure. The Scope rule must stay a set of keys, so the policies keep their index conditions (ADR-0005).

## Data protection

This section is not legal advice. It says what gnomon removes, so you can decide what your obligations need.

Erase Episode (`Caller::erase_episode`) removes an Episode and everything gnomon derived from it alone, in every Scope of the Tenant, in one transaction (ADR-0003, ADR-0007):

| Data | Removed |
|---|---|
| The Episode and its text | Yes, at commit |
| Values that only this Episode gave, in current and closed Versions | Yes |
| Search rows and embeddings from that text | Yes |
| Summaries and Communities that cite it | Yes |
| The same value from another Episode | No. Erase that Episode too |
| `recorded_by` user IDs on other Episodes | No |
| Old row copies on disk | When PostgreSQL vacuums the tables |
| Backups, WAL and replicas | No. The operator controls them |
| The application, its logs and model providers | No. The application controls them |

Erase Node and Erase Edge keep the Episodes they were derived from, so a person's name can remain in an Episode's text after their Node is gone. To remove a person:

1. List the Episodes behind their Node with `Caller::list_node_episodes`. It returns each Episode once, with its Scope: those behind the Node's values and statements, behind each Edge that joins it, and behind its Summaries. It leaves out Communities, because they cite Episodes about other Nodes. Search the Episode text too, because the list cannot find a name that appears only there. The list holds only what the caller can read, so a caller who cannot read every relevant Scope gets a shorter list. A worker reads one Scope, so call it with the worker of each.
2. Erase those Episodes. If one also concerns other people, first record a new Episode without this person, and write what it states.
3. Erase their Node.
4. Remove the data held outside gnomon.

Erase Scope removes a Scope's Episodes, Nodes and Edges in one call, which suits data held in a Scope of its own.

Every Erasure runs as `gnomon_eraser`, whose policies check the Tenant alone. The named Episode, Node, Edge or Scope must be one the caller can read and write. What depends on it goes in every Scope of the Tenant, such as an Edge of another Scope that joins an erased Node, or a Node left with nothing once its last Edge goes. So the same request removes the same rows whoever makes it, and the result names only the Nodes and Edges the caller can read (ADR-0009).


## Connecting

The Store connects as a login role of your deployment, which may switch to the `authenticated` and `gnomon_worker` roles:

```rust
let store = Store::connect(&url, &ConnectOptions::default()).await?;
store.check().await?; // optional: fail at startup if the schema is not the one this build expects
```

`Store::connect` opens no connection. The Store keeps a small pool: it opens a connection when a call needs one and none is free, keeps at most 10 by default (`ConnectOptions::max_connections`), and runs no background task. A call waits at most 30 seconds for a free connection (`wait_timeout`) and then fails with `Error::Unavailable`. `connect_timeout` (10 seconds by default) bounds opening a connection, from the DNS lookup to the login, and fails the call with `Error::Unavailable` and reason `Connect` when it expires. `idle_timeout` closes a connection that sat idle longer than it, when a call would take it next. The server and the bindings take these from the configuration's `[pool]` section (`max`, and `idle_timeout`, `wait_timeout` and `connect_timeout` in seconds), where `max` defaults to 10 in the server and 2 in a binding and `idle_timeout` defaults to 300 seconds. The first connection checks the schema version and the embedding dimension, and `Store::check` runs that check on its own.

Every transaction the Store opens also sets three limits on itself, and a fourth applies to the calls that run long. Each has a `ConnectOptions` setter and a `[pool]` key of the same name, in seconds:

| Limit | Default | What it does |
| --- | --- | --- |
| `statement_timeout` | 30 | Cancels a statement that runs longer. |
| `idle_in_transaction_timeout` | 60 | Ends the session of a transaction that sits idle longer between two statements. |
| `connection_check_interval` | 5 | Checks this often, while a statement runs, that the Store is still connected, so a statement that a cancelled call left behind ends and releases its locks. |
| `long_statement_timeout` | 0 | Replaces `statement_timeout` for the four Erasure calls, so a large one is not cut off by the ordinary limit. 0 is no limit. |

The Store sets them locally, so they hold behind a transaction-mode pooler (ADR-0050), and they take precedence over the login role's `statement_timeout`, `idle_in_transaction_session_timeout` and `client_connection_check_interval`. To change one, change it here, not on the role. 0 (`Duration::ZERO`) sets nothing for the first three, so the role's own setting applies. For `long_statement_timeout`, 0 is no limit: the call sets `statement_timeout` to 0, which also overrides a limit on the login role. A call that uses it puts the ordinary limit back when it ends, so a later call in the same `Transaction` runs under that again. PostgreSQL counts a limit up to about 24.8 days, and a longer value is set as that. PostgreSQL stops the statement clock when COMMIT arrives, so the work it does to commit, such as gnomon's deferred checks, has no limit from it.

`maintain` runs under `statement_timeout`, not the long one. On a Scope of 50,000 Nodes, 50,000 Edges, 200,000 statements and 100,000 bound statements, with a Summary for every Node but one in a hundred, 500 Communities and every text embedded but about one in a hundred, its longest statement took 0.78 seconds. That was the read of the Scope's Edge Versions and their Sentences that the Community detector starts from (`gnomon.read_scope_edges`). The read of the Scope's Summaries took 0.39 seconds at most, and a page of 200 gaps from the gap listing 0.24 seconds. No write took as long as 0.1 seconds. The numbers are from a PostgreSQL 17 server with default settings and its data in memory, on a 48-core machine whose load average was between 1.6 and 3.1, so expect longer on a disk. The longest read grows with the Scope, so for a Scope hundreds of times larger, raise `statement_timeout`, or set it to 0, in the process that runs `maintain`. The statement timeout does not bound a `maintain` run: the first run on that Scope took 674 seconds and a second, with nothing left to write, 277 seconds, in thousands of short statements, none over one second. A deadline around the run bounds it instead. A `maintain` call to the server or a binding ends at its `deadline_ms`, 25 seconds by default and at most 120, and answers `unavailable`; each repair commits on its own, so the call keeps what it repaired. A `maintain` that `run_queue` claims ends once that call's `deadline_ms` and `[pipeline] queue_grace` have passed, and is tried again later. `Pipeline::maintain`, called from Rust, has no deadline of its own, so run it under one, such as `tokio::time::timeout`. Those runs of 674 and 277 seconds called `Pipeline::maintain` directly.

A statement or an idle transaction that reaches its limit saves nothing and fails with `Error::Timeout`, which names the limit. The server and the bindings report it with the error code `database`. With the idle timeout at 0, a session that the login role's own idle timeout ends usually arrives as `Error::Unavailable`, as a lost connection does.

Only a PostgreSQL server on Linux, macOS, illumos or a BSD can run the connection check. A server on another system, such as Windows, refuses a non-zero value, so every call fails there unless `connection_check_interval` is 0.

By default the Store connects with TLS and verifies the server's certificate and host name against the platform's trusted roots. The connection string's `sslmode` cannot turn that off, and `sslmode=verify-full` asks for what the Store does already. A managed Postgres often signs its servers with a CA of its own. Trust that CA with `ConnectOptions::default().tls(Tls::trust_pem(ca_pem)?)`. `Tls::unverified()` encrypts without verifying the certificate, and `Tls::plaintext()` turns TLS off. Use either only where you have decided you need it.

The Store works through transaction-mode poolers such as PgBouncer and Supavisor at their default settings. Every call is one transaction that sets its role and its claims locally, and every statement is sent unnamed, so the Store needs no pooler setting for prepared statements.

Each call on a `Caller` is a transaction of its own. To make several calls in one, start a transaction:

```rust
let worker = store.as_worker(tenant, Scope::new("ingest"), None);
let mut tx = worker.transaction(tenant).await?;
tx.store_sentence(version, &sentence).await?;
tx.write_stages(&[finish]).await?;
tx.commit().await?;
```

Nothing in it is saved until `commit` succeeds. Dropping it saves nothing, and `commit` fails once a call in it has failed. It holds one pooled connection until it ends, so make model calls before you start it.

### The isolation level and raw SQL

Every Store call and every `Transaction` opens at READ COMMITTED, whatever `default_transaction_isolation` the server, the database, the role or the connection sets (ADR-0026). Raw SQL that calls a gnomon write function or an Erasure must open its transaction at READ COMMITTED too, with `begin isolation level read committed`, or at READ UNCOMMITTED, which PostgreSQL runs as READ COMMITTED. At REPEATABLE READ or SERIALIZABLE the function fails with SQLSTATE `9GI01` (`gnomon::READ_COMMITTED_REQUIRED`) and changes nothing, and the same transaction fails again however often it runs. The read functions run at any level.

A serialization failure (40001) or a deadlock (40P01) rolls the whole transaction back. A write whose stored embedding another transaction deleted meanwhile, or a delete of one that another transaction took, fails with 40001 too. The Store runs a single call again, up to 8 times, before it returns `Error::Conflict`. A `Transaction` returns `Error::Conflict` at once, and raw SQL gets the Postgres error. Either way, run the whole transaction again.

gnomon's own SQLSTATEs are in class `9G`, which the SQL standard leaves to implementations, and each has a constant in the `gnomon` crate: `9GK01` an invalid Kind (`INVALID_KIND`), `9GK02` a Kind conflict (`KIND_CONFLICT`), `9GW01` an invalid write (`INVALID_WRITE`), `9GT01` a Tenant required (`TENANT_REQUIRED`), `9GT02` a Tenant mismatch (`TENANT_MISMATCH`), `9GS01` a stage claim lost (`STAGE_CLAIM_LOST`), `9GI01` READ COMMITTED required (`READ_COMMITTED_REQUIRED`) and `9GU01` usage counts refused (`USAGE_REJECTED`). Match on the code, never on a message or a constraint name (ADR-0032).

## Running the server

`gnomon serve` answers the HTTP API and MCP over plain HTTP/1 and builds no inbound TLS (ADR-0030). It listens on `server.listen`, which defaults to `127.0.0.1:8080`, and the container image sets `GNOMON_SERVER__LISTEN=0.0.0.0:8080` so that a published port reaches it. Any deployment that takes traffic from outside its host must put a TLS-terminating proxy in front of it. Do not expose the server's port to the internet.

The proxy must:

- terminate TLS, so that tokens and request bodies never cross a network in clear text;
- limit requests per client and per address. The server's cap on requests in flight is shared by every client, so one client can use every slot, and requests with no token still reach the server;
- limit slow clients that send a header or a body slowly over many connections, which the server's header timeout alone does not stop;
- keep `/healthz` and `/readyz` private unless you mean to expose them. They take no token, and `/readyz` reports whether the database and the issuers' keys are usable, so route them only from the orchestrator's probes.

The server bounds its own work where a proxy cannot see it:

- A client that sends no complete request header within 30 seconds is disconnected. The time is fixed.
- A request with no valid token is refused before the server reads its body, so an unauthenticated client cannot make it read a body of up to `server.max_body_bytes` on every request.
- An Operation with no bound of its own ends after `server.request_deadline_seconds`, 60 by default and at least 1, and answers `unavailable` (HTTP 503), rolling back what it had not committed. `maintain` and `run_queue` keep their own deadlines: `maintain` ends at its `deadline_ms`, and `run_queue` stops claiming stages at its own, each 25 seconds by default and at most 120. `add_episode` and the four Erasures have no request deadline for now.
- At most `server.max_requests_in_flight` requests run at once over the HTTP API and MCP together, 256 by default and at least 1. A request over the cap is refused at once with `unavailable`, HTTP 503 and `Retry-After: 1`, and is not queued. `/healthz` and `/readyz` do not count.
- With `limits.tenant_calls` set, one Tenant has at most that many `add_episode` and `maintain` calls in flight, and a call over it is refused at once with `rate_limited`, HTTP 429 and `Retry-After: 1`. It is unset by default.
- At most `server.max_model_calls` model, embedder and reranker calls run at once, and one Tenant holds at most `limits.tenant_model_calls` of them, by default half and at least one. A free slot goes to the waiting Tenant that holds the fewest, and a call waits for one and is never refused.
- One attempt on a chat model, the embedder or the reranker ends after `models.request_timeout_seconds`, 120 by default, and sooner when its stage has less time left. The configuration is refused unless it is less than `pipeline.stage_deadline`.
- A graph write or Community write waits for its Scope's lock for `pipeline.scope_lock_timeout_seconds`, 5 by default and at least 1, then rolls back and runs again. The configuration is refused unless it is less than a non-zero `pool.statement_timeout` (30 by default), so the lock's own limit always ends the wait first. With `pool.statement_timeout` at 0, any value is accepted.
- A panic in a handler is logged and answered with a 500, and the process goes on. The log holds the panic's file and line and not its message, which could hold a stored value, and the same holds for `gnomon mcp`. A worker loop that panics is logged without its Scope, which can name a person, and the server then drains as it does on SIGTERM and exits with a non-zero status, so the orchestrator restarts it.

These bounds sit on the inbound request. The database and the model calls behind it have their own: the limits in [Connecting](#connecting) bound each statement, and `models.request_timeout_seconds` bounds each model attempt. ADR-0030 gives the reasons for the server's bounds and the options it rejected, and ADR-0050 does the same for the database limits. `docs/consumer-guide.md` says what a caller sees when a bound refuses its request.

## Development

[mise](https://mise.jdx.dev) installs the toolchains and tools at the versions the repository pins. The machine needs mise, git, curl, a C compiler and Docker, on Linux. After cloning, run:

```sh
mise trust && mise bootstrap
```

`mise bootstrap` activates mise in bash and zsh, so open a new shell afterwards to have those versions on `PATH` in this directory, or prefix a command with `mise exec --`. `mise tasks` lists the tasks, among them `mise run lint` and `mise run test`. Development uses the current Node LTS, and `mise run test:node` runs on Node 24, the oldest the npm package supports.

`mise.toml` names the versions and `mise.lock` records each download's URL and checksum. `rust-toolchain.toml` selects stable Rust. After a version change, run `mise install && mise lock` and commit `mise.lock` and `.mise/`.

`docs/testing.md` explains how to run the test suites. They need Docker and start their own Postgres containers.

## Security

Report a vulnerability privately, as `SECURITY.md` describes. It also says which versions receive fixes and how a fix is released.

## Licence

gnomon is copyright 2026 Matt Gordon and licensed under the Apache License, Version 2.0, in `LICENSE`. The licences of the third-party code compiled into its artifacts are in `THIRD-PARTY-NOTICES`. Every wheel, npm package, container image and GitHub release carries a copy of both.
