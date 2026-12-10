-- gnomon 0007, for the tests only: a later migration file in the layout
-- that `gnomon.open_change()` and `gnomon.close_change()` of 0006 serve
-- (#273). The upgrade test applies it on top of the six files, as the
-- migrating role, in one transaction. It is never in the crate's
-- migration list.
--
-- It changes the three kinds of definer function a later file may change:
-- it replaces one, drops one and creates it again with a new signature, and
-- adds one. After each owner role it returns to the migrating role by the
-- name `open_change()` recorded, not with `reset role`, which returns to the
-- session's own role when the file runs under `set role`.

call gnomon.open_change();

-- Replaced under its owner. `create or replace` keeps the function's owner
-- and its grants, so the file grants nothing for it.
set local role gnomon_writer;
create or replace function gnomon.record_episode(
  p_tenant_id uuid,
  p_scope text,
  p_content text,
  p_reference_time timestamptz,
  p_authority integer
) returns uuid
  language plpgsql volatile security definer set search_path = pg_catalog, pg_temp
  as $$
  -- Replaced by 0007_later_file.
  declare
    v_id uuid;
  begin
    perform gnomon.require_read_committed();
    perform gnomon.refuse_read_only_scope(p_scope);
    insert into gnomon.episode (tenant_id, scope, id, content, reference_time, authority)
      values (p_tenant_id, p_scope, gnomon.uuid_v7(), p_content, p_reference_time, p_authority)
      returning id into v_id;
    return v_id;
  end
  $$;
select pg_catalog.set_config('role', pg_catalog.current_setting('gnomon.change_migrator'), true);

-- Dropped and created again under its owner, with a Scope to count in. The
-- new function holds no grant of the old one, so the grants below give it
-- its callers. The Store's call names the Tenant alone and still resolves
-- to it.
set local role gnomon_writer;
drop function gnomon.count_due(uuid);
create function gnomon.count_due(p_tenant_id uuid, p_scope text default null)
  returns table (stages bigint, maintains bigint)
  language plpgsql stable security definer set search_path = pg_catalog, pg_temp
  as $$
  begin
    perform gnomon.require_read_committed();
    return query
      select (select pg_catalog.count(*) from gnomon.stage_record d
              where d.tenant_id = p_tenant_id
                and d.scope = any(gnomon.writable_scopes())
                and (p_scope is null or d.scope = p_scope)
                and (d.status = 'pending'
                     or (d.status = 'retry' and d.retry_at <= pg_catalog.now())
                     or (d.status = 'running' and d.lease_until <= pg_catalog.now()))),
             (select pg_catalog.count(*) from gnomon.maintain_request m
              where m.tenant_id = p_tenant_id
                and m.scope = any(gnomon.writable_scopes())
                and (p_scope is null or m.scope = p_scope)
                and m.due_at <= pg_catalog.now()
                and (m.lease_until is null or m.lease_until <= pg_catalog.now()));
  end
  $$;
select pg_catalog.set_config('role', pg_catalog.current_setting('gnomon.change_migrator'), true);

-- Added under its owner. The owner roles' default privileges keep PUBLIC
-- from executing it.
set local role gnomon_definer;
create function gnomon.count_kinds(p_tenant_id uuid)
  returns bigint
  language plpgsql stable security definer set search_path = pg_catalog, pg_temp
  as $$
  begin
    perform gnomon.require_read_committed();
    return (select pg_catalog.count(*) from gnomon.kind k where k.tenant_id = p_tenant_id);
  end
  $$;
select pg_catalog.set_config('role', pg_catalog.current_setting('gnomon.change_migrator'), true);

grant execute on function gnomon.count_due(uuid, text) to authenticated, gnomon_worker;
grant execute on function gnomon.count_kinds(uuid) to authenticated;

call gnomon.close_change();

insert into gnomon.schema_version (version, name) values (7, '0007_later_file');
