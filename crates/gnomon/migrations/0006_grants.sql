-- gnomon 0006: grants. What each role may do on the schema, its tables and
-- its functions, the two procedures a later file changes definer functions
-- through, and the hand-over of the definer functions to `gnomon_writer`,
-- `gnomon_definer` and `gnomon_eraser` (ADR-0009).

-- Later files. A migration file after this one may replace, recreate or add
-- a definer function, which only its owner may do. It runs in one
-- transaction, because `open_change()`'s record of its grants ends with the
-- transaction, and is laid out as:
--
--   1. `call gnomon.open_change();`
--   2. for each definer function, `set local role <owner>;`, the
--      `create or replace function`, then the return to the migrating role:
--      `select pg_catalog.set_config('role',
--      pg_catalog.current_setting('gnomon.change_migrator'), true);`
--   3. explicit `grant execute` statements;
--   4. `call gnomon.close_change();`
--   5. its own `gnomon.schema_version` insert.
--
-- The setting `gnomon.change_migrator` is part of the layout:
-- `open_change()` sets it to the migrating role, and nothing else sets it.
-- `reset role` in its place returns to the session's own role, which is the
-- migrating role only when the session logged in as it. Under `set role` it
-- is another role, and `close_change()` refuses a file that does not end on
-- the role that opened the change.
--
-- A grant in step 3 on an owner role's function needs that role's
-- privileges, which SET without INHERIT does not carry. A NOINHERIT
-- migrating role, or one already holding SET on an owner role without
-- INHERIT, runs its step-3 grants under `set local role <owner>` and
-- returns as in step 2.
--
-- `create or replace function` keeps the function's owner and grants. A
-- dropped and recreated function loses both, so the file grants again. An
-- invoker function is created by the migrating role, as in the files before
-- this one, and the file revokes PUBLIC's EXECUTE on it, or
-- `close_change()` refuses the file. The role that applied this file, or a
-- superuser, applies a later one: that role owns the `gnomon` schema and
-- the two procedures. The hand-over at the end of this file uses the same
-- two procedures.

-- Lets the migrating role create functions as the owner roles until
-- `close_change()`. For each owner role it grants the migrating role SET on
-- it, when the migrating role cannot set it already, and grants it CREATE on
-- the schema. A CREATEROLE migrating role may grant itself a role it
-- created, and a second migrating role one it holds with ADMIN.
--
-- It remembers two settings, each set with `set_config(..., true)` so it
-- ends with the transaction. `gnomon.change_granted` holds what it granted:
-- an array of the roles, `{}` when it granted none, and empty or unset when
-- no change is open. `gnomon.change_migrator` holds the migrating role, the
-- `current_user` that opened the change, as a plain role name, which a file
-- returns to from an owner role. No table is involved and nothing outlives
-- the file's transaction.
create procedure gnomon.open_change()
  language plpgsql security invoker set search_path = pg_catalog, pg_temp
  as $$
  declare
    r text;
    v_granted text[] := '{}';
  begin
    if coalesce(pg_catalog.current_setting('gnomon.change_granted', true), '') <> '' then
      raise exception 'a change is open already: call gnomon.close_change() first';
    end if;
    foreach r in array array['gnomon_definer', 'gnomon_writer', 'gnomon_eraser'] loop
      if not pg_catalog.pg_has_role(current_user, r, 'SET') then
        execute pg_catalog.format('grant %I to %I', r, current_user);
        v_granted := v_granted || r;
      end if;
      execute pg_catalog.format('grant create on schema gnomon to %I', r);
    end loop;
    perform pg_catalog.set_config('gnomon.change_granted', v_granted::text, true);
    perform pg_catalog.set_config('gnomon.change_migrator', current_user, true);
  end
  $$;

-- Takes back what `open_change()` granted, then refuses a change that left
-- the schema weaker: the exception rolls the file's transaction back. First
-- it refuses a file that did not return to the role that opened the change,
-- such as one that left an owner role with `reset role` while it runs under
-- `set role`, since the SET grants it takes back are the migrating role's.
-- Then it refuses when
--
--   - a definer function in `gnomon` is owned by none of the owner roles;
--   - PUBLIC may execute a function in `gnomon`, a procedure included;
--   - an owner role owns anything in this database but a function in
--     `gnomon`.
--
-- The last check reads `pg_shdepend`, where Postgres records the owner of
-- every object in every catalog: `pg_class`, `pg_type`, `pg_operator`,
-- `pg_proc` and the rest. It leaves out the functions in `gnomon`, which the
-- owner roles are there to own, and the owner roles' default privileges
-- (`pg_default_acl`), which Postgres records there too. A function the
-- owner roles own in another schema counts, since a definer function there
-- would run with their grants.
create procedure gnomon.close_change()
  language plpgsql security invoker set search_path = pg_catalog, pg_temp
  as $$
  declare
    r text;
    v_granted text := pg_catalog.current_setting('gnomon.change_granted', true);
    v_migrator text := pg_catalog.current_setting('gnomon.change_migrator', true);
    v_owners regrole[] := array['gnomon_definer', 'gnomon_writer', 'gnomon_eraser']::regrole[];
    v_found text;
  begin
    if coalesce(v_granted, '') = '' then
      raise exception 'no change is open: call gnomon.open_change() first, in the same transaction';
    end if;
    if v_migrator is distinct from current_user then
      raise exception 'the file did not return to the role that opened the change: '
        'it was opened as %, and closed as %', v_migrator, current_user;
    end if;
    foreach r in array v_owners::text[] loop
      execute pg_catalog.format('revoke create on schema gnomon from %I', r);
    end loop;
    foreach r in array v_granted::text[] loop
      execute pg_catalog.format('revoke %I from %I', r, v_migrator);
    end loop;
    perform pg_catalog.set_config('gnomon.change_granted', '', true);
    perform pg_catalog.set_config('gnomon.change_migrator', '', true);

    select pg_catalog.string_agg(p.oid::regprocedure::text, ', ' order by p.oid::regprocedure::text)
      into v_found
      from pg_catalog.pg_proc p
      where p.pronamespace = 'gnomon'::regnamespace and p.prosecdef
        and p.proowner <> all (v_owners::oid[]);
    if v_found is not null then
      raise exception 'a gnomon definer function is owned by none of gnomon_writer, '
        'gnomon_definer and gnomon_eraser: %', v_found;
    end if;

    select pg_catalog.string_agg(p.oid::regprocedure::text, ', ' order by p.oid::regprocedure::text)
      into v_found
      from pg_catalog.pg_proc p
      where p.pronamespace = 'gnomon'::regnamespace
        and exists (select from pg_catalog.aclexplode(
                                  coalesce(p.proacl, pg_catalog.acldefault('f', p.proowner))) a
                    where a.grantee = 0);
    if v_found is not null then
      raise exception 'PUBLIC may execute a gnomon function: %', v_found;
    end if;

    -- An object `pg_describe_object` cannot name is still listed.
    select pg_catalog.string_agg(o.object, ', ' order by o.object)
      into v_found
      from (select coalesce(pg_catalog.pg_describe_object(d.classid, d.objid, d.objsubid),
                            pg_catalog.format('%s %s', d.classid::regclass, d.objid)) as object
            from pg_catalog.pg_shdepend d
            where d.dbid = (select db.oid from pg_catalog.pg_database db
                            where db.datname = pg_catalog.current_database())
              and d.refclassid = 'pg_catalog.pg_authid'::regclass
              and d.refobjid = any (v_owners::oid[])
              and d.deptype = 'o'
              and (d.classid <> 'pg_catalog.pg_proc'::regclass
                   or not exists (select from pg_catalog.pg_proc p
                                  where p.oid = d.objid
                                    and p.pronamespace = 'gnomon'::regnamespace))
              and d.classid <> 'pg_catalog.pg_default_acl'::regclass) o;
    if v_found is not null then
      raise exception 'gnomon_writer, gnomon_definer or gnomon_eraser owns something '
        'other than a gnomon function: %', v_found;
    end if;
  end
  $$;

-- Grants. First every grant a default privilege made on the schema and on
-- its functions, procedures, tables and sequences is revoked, so each holds
-- only the grants below. The sequences are those of the identity columns,
-- and no caller holds any right on them.
do $$
declare
  g record;
begin
  for g in
    select format('schema %s', n.oid::regnamespace) as object, a.grantee
    from pg_namespace n, aclexplode(n.nspacl) a
    where n.oid = 'gnomon'::regnamespace and a.grantee <> n.nspowner
    union
    select format('routine %s', p.oid::regprocedure), a.grantee
    from pg_proc p, aclexplode(p.proacl) a
    where p.pronamespace = 'gnomon'::regnamespace and a.grantee <> p.proowner
    union
    select format(case when c.relkind = 'S' then 'sequence %s' else 'table %s' end,
                  c.oid::regclass), a.grantee
    from pg_class c, aclexplode(c.relacl) a
    where c.relnamespace = 'gnomon'::regnamespace and a.grantee <> c.relowner
  loop
    execute format(
      'revoke all on %s from %s', g.object,
      case when g.grantee = 0 then 'public' else g.grantee::regrole::text end);
  end loop;
end
$$;
revoke all on schema gnomon from public;
revoke all on all functions in schema gnomon from public;
-- `all functions` leaves out procedures. These two are the migrating role's
-- alone: no caller role may run them.
revoke all on procedure gnomon.open_change(), gnomon.close_change() from public;

-- The schema. PostgREST does not expose it, and only these five roles may
-- reach it.
grant usage on schema gnomon
  to authenticated, gnomon_worker, gnomon_writer, gnomon_definer, gnomon_eraser;

-- The tables. Callers read their own Tenant's and Scopes' rows under RLS
-- and write nothing: they hold no INSERT, UPDATE, DELETE or TRUNCATE
-- privilege on any table or column (#81). Every write goes through a
-- definer function owned by `gnomon_writer`, which reads what the callers
-- read on the tables it writes, inserts only the columns a write may
-- choose, so an ID, a Recorded time, a transaction mark or `recorded_by`
-- always takes its default, updates only the few columns a write changes,
-- and deletes only rows its policies let a transaction delete: those it
-- wrote itself. The definer role reads and writes what Kind registration,
-- the merge-rule setter and the search index trigger need, and holds no
-- write privilege on the Episodes, the Versions, the Citations, the
-- Contributions or the statement tables. The eraser role reads and deletes
-- what Erasure needs, and inserts and closes the rows its replay writes
-- (ADR-0009, #83). No role holds a right on the identity sequences.

grant select on gnomon.schema_version to authenticated, gnomon_worker;

grant select on gnomon.tenancy
  to authenticated, gnomon_worker, gnomon_writer, gnomon_definer, gnomon_eraser;

grant select on gnomon.episode to authenticated, gnomon_worker, gnomon_writer;
grant insert (tenant_id, scope, id, content, reference_time, authority) on gnomon.episode to gnomon_writer;
grant select, delete on gnomon.episode to gnomon_eraser;
-- `select ... for update` needs an UPDATE right on some column, and an
-- Erasure locks the rows of the Episodes it erases. No Erasure updates one.
grant update (content) on gnomon.episode to gnomon_eraser;

grant select on gnomon.kind to authenticated, gnomon_worker, gnomon_writer, gnomon_eraser;
grant select, insert on gnomon.kind to gnomon_definer;

grant select on gnomon.kind_rule to authenticated, gnomon_worker, gnomon_writer, gnomon_eraser;
grant select, insert on gnomon.kind_rule to gnomon_definer;

grant select on gnomon.node to authenticated, gnomon_worker, gnomon_writer, gnomon_definer;
grant select, delete on gnomon.node to gnomon_eraser;
grant insert (tenant_id, scope, id, kind) on gnomon.node to gnomon_writer;

grant select on gnomon.edge to authenticated, gnomon_worker, gnomon_writer, gnomon_definer;
grant select, delete on gnomon.edge to gnomon_eraser;
grant insert (tenant_id, scope, id, kind, source_id, target_id) on gnomon.edge to gnomon_writer;

grant select on gnomon.statement to authenticated, gnomon_worker, gnomon_writer;
grant select, insert, delete on gnomon.statement to gnomon_eraser;
-- An Erasure clears the Version a statement names when its replay deletes
-- that Version (see 0005).
grant update (version_id) on gnomon.statement to gnomon_eraser;
grant insert (tenant_id, scope, node_id, edge_id, episode_id, kind, version_id, valid_from, valid_from_precision, valid_to, valid_to_precision, episode_reference_time, episode_recorded_at) on gnomon.statement to gnomon_writer;

grant select on gnomon.contribution to authenticated, gnomon_worker, gnomon_writer;
grant select, insert, delete on gnomon.contribution to gnomon_eraser;
grant insert (tenant_id, scope, node_id, episode_id, property, value, place, valid_from, valid_from_precision, valid_to, valid_to_precision, episode_reference_time, episode_recorded_at, edge_id, statement_id, merge_rule) on gnomon.contribution to gnomon_writer;

grant select on gnomon.version to authenticated, gnomon_worker, gnomon_definer;
grant select, delete on gnomon.version to gnomon_writer;
grant select, insert, delete on gnomon.version to gnomon_eraser;
grant insert (tenant_id, scope, id, node_id, props, valid_from, valid_from_precision, valid_to, valid_to_precision, edge_id) on gnomon.version to gnomon_writer;
grant update (recorded_to) on gnomon.version to gnomon_writer, gnomon_eraser;

grant select on gnomon.citation to authenticated, gnomon_worker;
grant select, delete on gnomon.citation to gnomon_writer;
grant select, insert, delete on gnomon.citation to gnomon_eraser;
grant insert (tenant_id, scope, version_id, episode_id, property, place, episode_reference_time, episode_recorded_at) on gnomon.citation to gnomon_writer;

-- As Citation's, except that the writer only inserts and the eraser only
-- deletes. No write replaces a statement, so the writer never deletes a row,
-- and no replay writes one, so the eraser never inserts one (see 0001).
grant select on gnomon.retracted_version_episode to authenticated, gnomon_worker, gnomon_writer;
grant select, delete on gnomon.retracted_version_episode to gnomon_eraser;
grant insert (tenant_id, scope, statement_id, episode_id, episode_reference_time, episode_recorded_at) on gnomon.retracted_version_episode to gnomon_writer;

grant select on gnomon.bound_statement to authenticated, gnomon_worker, gnomon_writer;
grant select, delete on gnomon.bound_statement to gnomon_eraser;
grant insert (tenant_id, scope, node_id, episode_id, contribution_id, side, bound_at, bound_precision, episode_reference_time, episode_recorded_at, edge_id, statement_group, merge_rule) on gnomon.bound_statement to gnomon_writer;

grant select on gnomon.kind_merge to authenticated, gnomon_worker, gnomon_writer, gnomon_eraser;
grant select, insert on gnomon.kind_merge to gnomon_definer;

grant select on gnomon.sentence to authenticated, gnomon_worker, gnomon_writer, gnomon_definer;
grant select, delete on gnomon.sentence to gnomon_eraser;
grant insert (tenant_id, scope, version_id, sentence) on gnomon.sentence to gnomon_writer;
grant update (sentence) on gnomon.sentence to gnomon_writer;

grant select on gnomon.episode_retraction to authenticated, gnomon_worker, gnomon_writer;
grant select, delete on gnomon.episode_retraction to gnomon_eraser;
grant insert (tenant_id, episode_id) on gnomon.episode_retraction to gnomon_writer;

grant select on gnomon.stage_record to authenticated, gnomon_worker;
grant select, insert on gnomon.stage_record to gnomon_writer;
grant select, delete on gnomon.stage_record to gnomon_eraser;
grant update (status, attempts, last_error_code, last_error_status, retry_at, lease_until, updated_at) on gnomon.stage_record to gnomon_writer;

grant select on gnomon.stage_usage to authenticated, gnomon_worker;
grant select, insert on gnomon.stage_usage to gnomon_writer;
grant select, delete on gnomon.stage_usage to gnomon_eraser;
grant update (calls, input_tokens, output_tokens, cost_usd) on gnomon.stage_usage to gnomon_writer;

grant select on gnomon.search_text to authenticated, gnomon_worker, gnomon_writer;
grant select, insert, delete on gnomon.search_text to gnomon_definer;
grant select, delete on gnomon.search_text to gnomon_eraser;
grant update (q) on gnomon.search_text to gnomon_writer;

-- The view runs as its caller, who holds these rights on what it reads.
grant select on gnomon.answerable_text to authenticated, gnomon_worker;
grant execute on function gnomon.sees_node(uuid, uuid) to authenticated, gnomon_worker;

grant select on gnomon.search_token to authenticated, gnomon_worker;
grant select, insert, delete on gnomon.search_token to gnomon_definer;
grant select, delete on gnomon.search_token to gnomon_eraser;

grant select on gnomon.search_token_frequency to authenticated, gnomon_worker;
grant select, insert, delete, update on gnomon.search_token_frequency to gnomon_definer;

grant select on gnomon.search_scope_length to authenticated, gnomon_worker;
grant select, insert, delete, update on gnomon.search_scope_length to gnomon_definer;

grant select on gnomon.search_count_delta to authenticated, gnomon_worker;
grant select, insert, delete, update on gnomon.search_count_delta to gnomon_definer;

grant select on gnomon.embedding to authenticated, gnomon_worker;
grant select, insert on gnomon.embedding to gnomon_writer;
grant select, delete on gnomon.embedding to gnomon_definer, gnomon_eraser;

grant select on gnomon.summary to authenticated, gnomon_worker, gnomon_definer;
grant select, delete on gnomon.summary to gnomon_writer, gnomon_eraser;
grant insert (tenant_id, scope, node_id, content, as_of_valid) on gnomon.summary to gnomon_writer;
grant update (recorded_to) on gnomon.summary to gnomon_writer;

grant select on gnomon.summary_citation to authenticated, gnomon_worker;
grant select, delete on gnomon.summary_citation to gnomon_writer, gnomon_eraser;
grant insert (tenant_id, scope, summary_id, episode_id, property, place, episode_reference_time, episode_recorded_at) on gnomon.summary_citation to gnomon_writer;

grant select on gnomon.community to authenticated, gnomon_worker, gnomon_definer;
grant select, delete on gnomon.community to gnomon_writer, gnomon_eraser;
grant insert (tenant_id, scope, lasting_id, content, as_of_valid) on gnomon.community to gnomon_writer;
grant update (recorded_to, ended_on_purpose) on gnomon.community to gnomon_writer;

grant select on gnomon.community_member to authenticated, gnomon_worker;
grant select, delete on gnomon.community_member to gnomon_writer, gnomon_eraser;
grant insert (tenant_id, scope, community_id, node_id) on gnomon.community_member to gnomon_writer;

grant select on gnomon.community_citation to authenticated, gnomon_worker;
grant select, delete on gnomon.community_citation to gnomon_writer, gnomon_eraser;
grant insert (tenant_id, scope, community_id, episode_id, property, place, episode_reference_time, episode_recorded_at) on gnomon.community_citation to gnomon_writer;

grant select on gnomon.gap_failure to authenticated, gnomon_worker, gnomon_writer;
grant insert (tenant_id, scope, version_id, node_id, community_id, text_hash, error_code)
  on gnomon.gap_failure to gnomon_writer;
grant update (error_code, recorded_at) on gnomon.gap_failure to gnomon_writer;
grant delete on gnomon.gap_failure to gnomon_writer;
grant select, delete on gnomon.gap_failure to gnomon_eraser;

grant select on gnomon.maintain_request to authenticated, gnomon_worker;
grant select on gnomon.maintain_request to gnomon_writer;
grant insert (tenant_id, scope, due_at) on gnomon.maintain_request to gnomon_writer;
grant update (due_at, lease_until, claimed_seq, attempts, last_error_code, last_run_at)
  on gnomon.maintain_request to gnomon_writer;
grant select, insert, update, delete on gnomon.maintain_request to gnomon_eraser;

grant select on gnomon.node_name to authenticated, gnomon_worker, gnomon_writer;
grant select, insert, delete on gnomon.node_name to gnomon_definer;
grant select, delete on gnomon.node_name to gnomon_eraser;
grant update (q) on gnomon.node_name to gnomon_writer;

-- The functions. Callers execute the read functions and the helpers those
-- call as the invoker, and the write functions, which run as
-- `gnomon_writer`. Each definer role executes the helpers its own functions
-- call, the internal write functions among them, which no caller may run.
-- Kind registration, the merge-rule setter, Erasure and the search index
-- trigger are granted to no role: a deployment grants the first three to
-- the roles it chooses, and the trigger to none. The functions a deployment
-- may replace, `gnomon.tenant_id()` and the others of 0001, are granted to
-- each role they run as.
grant execute on function gnomon.embedding_dimension()
  to authenticated, gnomon_worker, gnomon_writer, gnomon_definer;
grant execute on function gnomon.uuid_v7()
  to gnomon_writer, gnomon_eraser;
grant execute on function gnomon.require_read_committed()
  to gnomon_writer, gnomon_definer, gnomon_eraser;
grant execute on function gnomon.tenant_id()
  to authenticated, gnomon_worker, gnomon_writer, gnomon_definer, gnomon_eraser;
grant execute on function gnomon.allowed_scopes()
  to authenticated, gnomon_worker, gnomon_writer, gnomon_definer, gnomon_eraser;
-- Callers run `gnomon.writable_scopes()` and `refuse_read_only_scope` as
-- the invoker only through `gnomon.check_write_scope`, the write check
-- `maintain` runs before its first model call. That check also runs
-- `require_writable_scope` and `require_visible_scope`, and the gap reads
-- run `require_visible_scope`.
grant execute on function gnomon.writable_scopes()
  to authenticated, gnomon_worker, gnomon_writer, gnomon_eraser;
grant execute on function gnomon.user_id()
  to gnomon_writer;
grant execute on function gnomon.refuse_read_only_scope(text)
  to authenticated, gnomon_worker, gnomon_writer, gnomon_eraser;
grant execute on function gnomon.require_visible_scope(text, text)
  to authenticated, gnomon_worker, gnomon_writer, gnomon_eraser;
grant execute on function gnomon.require_writable_scope(text, text)
  to authenticated, gnomon_worker, gnomon_writer, gnomon_eraser;
grant execute on function gnomon.default_tenant()
  to authenticated, gnomon_worker, gnomon_writer, gnomon_definer, gnomon_eraser;
grant execute on function gnomon.call_tenant(uuid)
  to authenticated, gnomon_worker;
grant execute on function gnomon.root_kinds()
  to authenticated, gnomon_worker, gnomon_writer, gnomon_definer;
grant execute on function gnomon.root_properties()
  to authenticated, gnomon_worker, gnomon_writer;
grant execute on function gnomon.kind_profile_keywords()
  to gnomon_definer;
grant execute on function gnomon.json_pointer_token(text)
  to gnomon_definer;
grant execute on function gnomon.compile_kind_schema(jsonb, text, text)
  to gnomon_definer;
grant execute on function gnomon.compile_kind_property(jsonb, text)
  to gnomon_definer;
grant execute on function gnomon.kind_endpoints(uuid, text[], text[], text)
  to gnomon_definer;
grant execute on function gnomon.node_builtin_rules()
  to gnomon_writer;
grant execute on function gnomon.kind_merge_rule(uuid, text)
  to authenticated, gnomon_worker, gnomon_writer;
grant execute on function gnomon.edge_builtin_rules()
  to gnomon_writer, gnomon_eraser;
grant execute on function gnomon.reserved_kinds()
  to authenticated, gnomon_worker, gnomon_writer, gnomon_definer;
grant execute on function gnomon.kind_lineage(uuid, text)
  to authenticated, gnomon_worker, gnomon_writer;
grant execute on function gnomon.read_kind(uuid, text)
  to authenticated, gnomon_worker;
grant execute on function gnomon.is_symmetric_kind(text)
  to authenticated, gnomon_worker, gnomon_writer;
grant execute on function gnomon.running_as_eraser()
  to gnomon_writer, gnomon_eraser;
grant execute on function gnomon.record_episode(uuid, text, text, timestamptz, integer)
  to authenticated, gnomon_worker;
grant execute on function gnomon.record_episode_with_id(uuid, text, uuid, text, timestamptz, integer)
  to authenticated, gnomon_worker;
grant execute on function gnomon.read_episode(uuid, uuid)
  to authenticated, gnomon_worker;
grant execute on function gnomon.check_node_value(uuid, text, text, jsonb)
  to gnomon_writer;
grant execute on function gnomon.node_lock_key(uuid, uuid)
  to gnomon_writer, gnomon_eraser;
grant execute on function gnomon.scope_lock_key(uuid, text)
  to gnomon_writer, gnomon_eraser;
grant execute on function gnomon.lock_scopes(uuid, text[], text)
  to gnomon_writer, gnomon_eraser;
grant execute on function gnomon.lock_free_scopes(uuid, text[])
  to gnomon_writer;
grant execute on function gnomon.lock_episode_scope(uuid, uuid)
  to gnomon_writer;
grant execute on function gnomon.reached_scopes(uuid, uuid[], uuid[])
  to gnomon_eraser;
grant execute on function gnomon.refuse_further_scope(text[], text[])
  to gnomon_eraser;
grant execute on function gnomon.create_node(uuid, text, text)
  to authenticated, gnomon_worker;
grant execute on function gnomon.list_citations(uuid, uuid)
  to authenticated, gnomon_worker;
grant execute on function gnomon.period_start(timestamptz, gnomon.time_precision)
  to gnomon_writer;
grant execute on function gnomon.period_end(timestamptz, gnomon.time_precision)
  to authenticated, gnomon_worker, gnomon_writer;
grant execute on function gnomon.read_node(uuid, uuid, timestamptz, timestamptz)
  to authenticated, gnomon_worker;
grant execute on function gnomon.classify_bound(timestamptz, gnomon.time_precision, timestamptz, gnomon.time_precision)
  to gnomon_writer;
grant execute on function gnomon.check_edge_value(uuid, text, text, jsonb)
  to gnomon_writer;
grant execute on function gnomon.lock_for_write(uuid, uuid, boolean)
  to gnomon_writer;
grant execute on function gnomon.refuse_overtaken_write(uuid, text, uuid, boolean)
  to gnomon_writer;
grant execute on function gnomon.admit_write(uuid, uuid, boolean, uuid)
  to gnomon_writer;
grant execute on function gnomon.held_bound_groups(uuid, text, uuid, timestamptz)
  to gnomon_writer, gnomon_eraser;
grant execute on function gnomon.contribution_bound(uuid, bigint, text)
  to gnomon_writer;
grant execute on function gnomon.recompute_versions(uuid, uuid, boolean, timestamptz, timestamptz)
  to gnomon_writer;
grant execute on function gnomon.create_edge(uuid, text, text, uuid, uuid)
  to authenticated, gnomon_worker;
grant execute on function gnomon.state_bound_of(uuid, uuid, boolean, uuid, uuid, text, timestamptz, text)
  to gnomon_writer;
grant execute on function gnomon.state_bound(uuid, uuid, uuid, uuid, text, timestamptz, text)
  to authenticated, gnomon_worker;
grant execute on function gnomon.state_edge_bound(uuid, uuid, uuid, uuid, text, timestamptz, text)
  to authenticated, gnomon_worker;
grant execute on function gnomon.uncertain_at(timestamptz, timestamptz, gnomon.time_precision)
  to authenticated, gnomon_worker;
grant execute on function gnomon.read_edge(uuid, uuid, timestamptz, timestamptz)
  to authenticated, gnomon_worker;
grant execute on function gnomon.read_edge_version(uuid, uuid)
  to authenticated, gnomon_worker;
grant execute on function gnomon.read_nodes(uuid, uuid[], timestamptz, timestamptz)
  to authenticated, gnomon_worker;
grant execute on function gnomon.traverse(uuid, uuid, timestamptz, timestamptz, text, text[])
  to authenticated, gnomon_worker;
grant execute on function gnomon.write_patch_as(uuid, uuid, boolean, uuid, timestamptz, text, timestamptz, text, jsonb, jsonb, text)
  to gnomon_writer;
grant execute on function gnomon.write_patch(uuid, uuid, boolean, uuid, timestamptz, text, timestamptz, text, jsonb, jsonb)
  to gnomon_writer;
grant execute on function gnomon.write_edge(uuid, uuid, uuid, timestamptz, text, timestamptz, text, jsonb, jsonb)
  to authenticated, gnomon_worker;
grant execute on function gnomon.write_node(uuid, uuid, uuid, timestamptz, text, timestamptz, text, jsonb, jsonb)
  to authenticated, gnomon_worker;
grant execute on function gnomon.correct_node(uuid, uuid, uuid, timestamptz, text, timestamptz, text, jsonb, jsonb)
  to authenticated, gnomon_worker;
grant execute on function gnomon.correct_edge(uuid, uuid, uuid, timestamptz, text, timestamptz, text, jsonb, jsonb)
  to authenticated, gnomon_worker;
grant execute on function gnomon.list_statements(uuid, uuid)
  to authenticated, gnomon_worker;
grant execute on function gnomon.write_ending(uuid, uuid, boolean, uuid, text, uuid, timestamptz, text)
  to gnomon_writer;
grant execute on function gnomon.retract_version(uuid, uuid, boolean, uuid, uuid)
  to authenticated, gnomon_worker;
grant execute on function gnomon.end_validity(uuid, uuid, boolean, uuid, timestamptz, text)
  to authenticated, gnomon_worker;
grant execute on function gnomon.retract_episode(uuid, uuid)
  to authenticated, gnomon_worker;
grant execute on function gnomon.merge_versions(uuid, text, uuid, boolean, timestamptz, timestamptz, timestamptz, boolean)
  to gnomon_writer, gnomon_eraser;
grant execute on function gnomon.merge_candidates(uuid, text, uuid, boolean, timestamptz, timestamptz, timestamptz)
  to gnomon_writer, gnomon_eraser;
grant execute on function gnomon.stage_pending(uuid, uuid, text)
  to authenticated, gnomon_worker;
grant execute on function gnomon.claim_stage(uuid, uuid, interval)
  to authenticated, gnomon_worker;
grant execute on function gnomon.finish_stage(uuid, uuid, text, integer, gnomon.stage_status, text, integer, interval)
  to authenticated, gnomon_worker;
grant execute on function gnomon.add_stage_usage(uuid, uuid, text, text, integer, bigint, bigint, numeric)
  to authenticated, gnomon_worker;
grant execute on function gnomon.read_stage_records(uuid, uuid)
  to authenticated, gnomon_worker;
grant execute on function gnomon.read_stage_usage(uuid, uuid)
  to authenticated, gnomon_worker;
grant execute on function gnomon.derived_citations(uuid, text, uuid[], text[], text[])
  to gnomon_writer;
-- Every write function runs this check first. A call that makes model calls
-- before its first write, such as `maintain`, runs it as the caller first,
-- so a caller that may not write the Scope spends no model call.
grant execute on function gnomon.check_write_scope(uuid, text)
  to authenticated, gnomon_worker, gnomon_writer;
grant execute on function gnomon.write_summary(uuid, text, uuid, text, timestamptz, uuid[], text[], text[])
  to authenticated, gnomon_worker;
grant execute on function gnomon.write_community(uuid, text, uuid[], uuid, uuid[], text, timestamptz, uuid[], text[], text[])
  to authenticated, gnomon_worker;
grant execute on function gnomon.end_community(uuid, text, uuid)
  to authenticated, gnomon_worker;
grant execute on function gnomon.read_scope_communities(uuid, text)
  to authenticated, gnomon_worker;
grant execute on function gnomon.read_scope_summaries(uuid, text, timestamptz, timestamptz)
  to authenticated, gnomon_worker;
grant execute on function gnomon.read_scope_edges(uuid, text, timestamptz, timestamptz)
  to authenticated, gnomon_worker;
grant execute on function gnomon.read_summaries(uuid, uuid, timestamptz, timestamptz)
  to authenticated, gnomon_worker;
grant execute on function gnomon.read_communities(uuid, uuid, timestamptz, timestamptz)
  to authenticated, gnomon_worker;
grant execute on function gnomon.read_community(uuid, uuid, timestamptz, timestamptz)
  to authenticated, gnomon_worker;
grant execute on function gnomon.kind_search(uuid, text)
  to authenticated, gnomon_worker, gnomon_definer;
grant execute on function gnomon.text_hash(text)
  to gnomon_definer;
grant execute on function gnomon.search_texts(uuid, text, uuid[])
  to authenticated, gnomon_worker, gnomon_definer;
grant execute on function gnomon.embedding_lock_key(uuid, text, text)
  to gnomon_definer, gnomon_eraser;
grant execute on function gnomon.embedding_in_use(uuid, text, text)
  to gnomon_definer, gnomon_eraser;
grant execute on function gnomon.refuse_changed_tenant(text, uuid)
  to gnomon_definer, gnomon_eraser;
grant execute on function gnomon.delete_unused_embeddings(uuid, gnomon.scoped_hash[])
  to gnomon_definer, gnomon_eraser;
grant execute on function gnomon.delete_search_texts(uuid, uuid[])
  to gnomon_definer, gnomon_eraser;
grant execute on function gnomon.index_search_text(uuid, text, uuid[], boolean)
  to gnomon_definer;
grant execute on function gnomon.search_full_text(uuid, text, timestamptz, timestamptz, integer)
  to authenticated, gnomon_worker;
grant execute on function gnomon.embedding_vector(real[])
  to authenticated, gnomon_worker, gnomon_writer;
grant execute on function gnomon.store_embedding(uuid, text, text, real[])
  to authenticated, gnomon_worker;
grant execute on function gnomon.search_vector(uuid, real[], timestamptz, timestamptz, integer)
  to authenticated, gnomon_worker;
grant execute on function gnomon.node_names(uuid, uuid[])
  to gnomon_definer;
grant execute on function gnomon.index_node_names(uuid, uuid[])
  to gnomon_definer;
grant execute on function gnomon.resolve_full_text(uuid, text, timestamptz, integer)
  to authenticated, gnomon_worker;
grant execute on function gnomon.resolve_vector(uuid, real[], timestamptz, integer)
  to authenticated, gnomon_worker;
grant execute on function gnomon.resolve(uuid, text, real[], timestamptz, integer)
  to authenticated, gnomon_worker;
grant execute on function gnomon.search_mentions(uuid, uuid[], text[], uuid[], text[], timestamptz, timestamptz)
  to authenticated, gnomon_worker;
grant execute on function gnomon.search_connectedness(uuid, uuid[], uuid[], uuid[], timestamptz, timestamptz)
  to authenticated, gnomon_worker;
grant execute on function gnomon.neighbourhood_edges(uuid, uuid[], timestamptz, timestamptz)
  to authenticated, gnomon_worker;
grant execute on function gnomon.search_neighbourhood(uuid, uuid[], integer, timestamptz, timestamptz, integer)
  to authenticated, gnomon_worker;
grant execute on function gnomon.search(uuid, text, real[], timestamptz, timestamptz, uuid[], integer, double precision, double precision, double precision, double precision, double precision, integer)
  to authenticated, gnomon_worker;
grant execute on function gnomon.store_sentence(uuid, uuid, text)
  to authenticated, gnomon_worker;
grant execute on function gnomon.list_gaps(uuid, text, text, uuid, text, integer)
  to authenticated, gnomon_worker;
grant execute on function gnomon.list_episode_gaps(uuid, text, uuid, integer)
  to authenticated, gnomon_worker;
grant execute on function gnomon.record_gap_failure(uuid, text, text, uuid, text, text)
  to authenticated, gnomon_worker;
grant execute on function gnomon.reset_gap_failures(uuid, text, text, uuid, text)
  to authenticated, gnomon_worker;
grant execute on function gnomon.read_gap_failures(uuid, text)
  to authenticated, gnomon_worker;
grant execute on function gnomon.schedule_maintain(uuid, interval)
  to authenticated, gnomon_worker;
grant execute on function gnomon.claim_maintain(uuid, interval)
  to authenticated, gnomon_worker;
grant execute on function gnomon.finish_maintain(uuid, text, integer, text, interval, interval)
  to authenticated, gnomon_worker;
grant execute on function gnomon.count_due(uuid) to authenticated, gnomon_worker;
grant execute on function gnomon.erase_version_text(uuid, uuid[])
  to gnomon_eraser;
grant execute on function gnomon.erase_episode_rows(uuid, uuid)
  to gnomon_eraser;
grant execute on function gnomon.replay_versions(uuid, text, uuid, boolean, timestamptz)
  to gnomon_eraser;
grant execute on function gnomon.erase_empty_nodes(uuid, uuid[])
  to gnomon_eraser;
grant execute on function gnomon.erase_versioned_rows(uuid, uuid[])
  to gnomon_eraser;
grant execute on function gnomon.erase_graph(uuid, text, uuid[], uuid[])
  to gnomon_eraser;
grant execute on function gnomon.erasure_check_tenant(uuid)
  to gnomon_eraser;
grant execute on function gnomon.erase_summaries_and_communities(uuid, uuid[], uuid[])
  to gnomon_eraser;
grant execute on function gnomon.list_node_episodes(uuid, uuid)
  to authenticated, gnomon_worker;

-- Hand the definer functions to their roles, after their grants are
-- revoked: the migration role may revoke them only while it owns the
-- function. Owning a function needs SET ROLE on the new owner, and the owner
-- needs CREATE on the schema, which `gnomon.open_change()` grants for this
-- step and `gnomon.close_change()` takes back.
--
--   gnomon_writer   every function a caller writes through.
--   gnomon_definer  Kind registration, the merge-rule setter and the search
--                   index trigger.
--   gnomon_eraser   Erasure.
--
-- Every other function stays an invoker, and `close_change()` refuses a
-- definer function none of the three roles owns.
--
-- A function a later file creates under an owner role holds no PUBLIC
-- EXECUTE: each owner role's default privileges take it away. They are set
-- under `set local role <owner>`, so they apply to that role and need only
-- SET on it. Naming the role with `for role` would need its privileges, and
-- so INHERIT, which a NOINHERIT migrating role lacks. The statement names no
-- schema: a default privilege given for one schema is added to the global
-- defaults and cannot take PUBLIC's EXECUTE away. The owner roles create
-- objects nowhere else.
--
-- One DO block holds the hand-over, so it is one transaction even when a
-- tool runs each statement in its own. After each owner role it sets the
-- role that ran the block again. `reset role` would return to the session's
-- own role, which differs when a tool applies the file under `set role`.
do $$
declare
  f regprocedure;
  v_migrator text := current_user;
begin
  call gnomon.open_change();
  alter function gnomon.register_kind(uuid, text, text, text, jsonb, text[], text[], text[])
    owner to gnomon_definer;
  alter function gnomon.set_merge_rule(uuid, text, text) owner to gnomon_definer;
  alter function gnomon.erase_episode(uuid, uuid) owner to gnomon_eraser;
  alter function gnomon.erase_node(uuid, uuid) owner to gnomon_eraser;
  alter function gnomon.erase_edge(uuid, uuid) owner to gnomon_eraser;
  alter function gnomon.erase_scope(uuid, text) owner to gnomon_eraser;
  alter function gnomon.delete_unused_vector() owner to gnomon_definer;
  alter function gnomon.apply_search_count_delta() owner to gnomon_definer;
  alter function gnomon.record_search_count_delta() owner to gnomon_definer;
  alter function gnomon.index_changed_search_texts() owner to gnomon_definer;
  alter function gnomon.forget_gap_failure() owner to gnomon_eraser;
  alter function gnomon.request_maintain_after_erasure() owner to gnomon_eraser;
  for f in
    select p.oid::regprocedure from pg_catalog.pg_proc p
    where p.pronamespace = 'gnomon'::regnamespace
      and p.proname = any(array[
        'record_episode', 'record_episode_with_id', 'create_node', 'create_edge', 'write_node', 'write_edge',
        'correct_node', 'correct_edge', 'state_bound', 'state_edge_bound', 'end_validity',
        'retract_version', 'retract_episode', 'stage_pending', 'claim_stage', 'finish_stage',
        'add_stage_usage', 'write_summary', 'write_community', 'end_community',
        'store_embedding',
        'store_sentence', 'record_gap_failure', 'reset_gap_failures',
        'schedule_maintain', 'claim_maintain', 'finish_maintain', 'count_due'])
  loop
    execute format('alter function %s owner to gnomon_writer', f);
  end loop;
  set local role gnomon_writer;
  alter default privileges revoke execute on functions from public;
  execute format('set local role %I', v_migrator);
  set local role gnomon_definer;
  alter default privileges revoke execute on functions from public;
  execute format('set local role %I', v_migrator);
  set local role gnomon_eraser;
  alter default privileges revoke execute on functions from public;
  execute format('set local role %I', v_migrator);
  call gnomon.close_change();
end
$$;

insert into gnomon.schema_version (version, name) values (6, '0006_grants');
