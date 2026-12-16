-- gnomon 0005: Erasure. Erase Episode, the Erasure of a Node, an Edge or a
-- Scope, and the list of the Episodes behind a Node (ADR-0003, ADR-0009).
--
-- Erase Episode. Erasure physically deletes an Episode and leaves no tombstone (ADR-0003).
-- In one transaction it deletes the Episode, its Contributions, its
-- statements, its Citations and every Version derived from it alone. It then
-- recomputes every surviving Version the Episode touched, current and
-- closed, from the Contributions that remain (ADR-0007). It is the only route
-- that deletes or rewrites committed history.
--
-- Who runs it. The four Erasure functions are SECURITY DEFINER, owned by
-- `gnomon_eraser`, a NOLOGIN role that owns no table, cannot bypass RLS and
-- has no members (ADR-0009, #83). Its policies check the Tenant against
-- `gnomon.tenant_id()` and nothing else. So an Erasure removes what depends
-- on what it erases in every Scope of the caller's Tenant, even a Scope the
-- caller may not write or read. It removes nothing of another Tenant. The
-- files grant the four to no caller role: each deployment grants them to
-- the roles it chooses.
--
-- Since no policy limits an Erasure to the caller's Scopes, each function
-- checks them itself:
--
--   * The Scope of the named Episode, Node or Edge, or the named Scope, must
--     be one the caller may read (`gnomon.allowed_scopes()`) and write
--     (`gnomon.writable_scopes()`, #81). One it cannot read gets the error
--     an absent one gets, so a caller learns nothing of a hidden Scope. One
--     it may only read is refused with `insufficient_privilege`.
--   * A result names only Nodes and Edges in Scopes the caller can read.
--   * Every other query names its Scope, or reads by IDs that came from a
--     row of the named Scope, so the Tenant policy alone never widens what
--     the named item is.
--
-- The accepted cost is that a bug in an Erasure could remove rows in
-- another Scope of the same Tenant. Another Tenant's rows stay out of reach
-- of every query an Erasure runs, because the policies check the Tenant.
--
-- Recompute is replay, from prototype 4 (`prototype/recompute-cost`,
-- FINDINGS.md). For each Node and Edge the Episode touched:
--
--   1. T0 is the earliest Recorded time at which the Episode touched it.
--      History before T0 owes nothing to the Episode and stays as it is.
--   2. The Episode's rows are deleted (`gnomon.erase_episode_rows`).
--   3. Every Version recorded from T0 on is deleted, with its Citations.
--      A statement of another Episode that names one of them, the Version
--      an End of validity ended or a Retraction retracted, names none from
--      then on, so no row names a Version the Erasure deleted (#335). The
--      statement's Contributions stay, so it still takes effect.
--      Every Version current at T0 is reopened and loses the Citations added
--      from T0 on. The Node or Edge now stands as it stood just before T0.
--   4. Every Recorded time from T0 on at which something that remains was
--      written to the Node or Edge is a step. Each step runs the write
--      path's merge, `gnomon.merge_versions`, at that Recorded time. It
--      merges over the Valid time that step's write named, reads only the
--      rows recorded by then, and uses the merge rule that step's Versions
--      recorded (ADR-0007). A rule change applies to later writes only, so a
--      history can mix rules, and each step keeps the rule it had. A step
--      that opened no Version takes the rule the Kind had at that Recorded
--      time.
--
-- An Erasure deletes the Episode's rows and merges again from what remains,
-- and another Episode's End of validity keeps the end it was stored with. So
-- the result is not always the history as if the Episode had never existed.
-- When another Episode's End of validity ended a Version the erased Episode
-- contributed to, its end still applies to what remains. Without the Episode,
-- that instant can fall where no Version held, and the Store would then have
-- refused the End of validity. ADR-0031's T1b states when the two readings
-- agree. The checked `example` beside T1b in
-- `lean/GnomonModel/Theorems.lean` at the `archive/lean-reference-model`
-- tag shows a case where they differ.
--
-- A statement that lost to a value the erased Episode alone supplied, such as
-- a lower-Authority End of validity, takes effect at the step that recorded
-- it, because the merge no longer finds the value it lost to. Erasing the
-- Episode behind a Retraction makes the retracted Version current again,
-- because the Retraction's null Contributions are gone. As-of reads at a
-- past known-at instant are stable except across an Erasure, which rewrites
-- Recorded-time history (ADR-0007).
--
-- Retract Version records the Episodes behind the Version it retracts, in
-- `gnomon.retracted_version_episode`: each Episode with a Citation of that
-- Version when the Retraction was written. An Erasure deletes the erased
-- Episode's rows there. Another Episode's Retraction that has no row left
-- there is deleted with it, with its Contributions. Nothing that remains
-- supplied the Version it retracted, and its Valid time is that Version's,
-- so it would only blank other values over it. The rule reads those rows and
-- not the Version's Citations, because a replay may have deleted the
-- Version. So a Retraction stays while any Episode behind it remains,
-- whether or not the Version still exists (#346). An Episode that cited the
-- Version only after the Retraction was written does not keep it. A bound
-- statement of another Episode about the erased Episode's Contributions goes
-- too. Another Episode's End of validity stays, because the instant it
-- states is its own, and it takes effect once the values it lost to are
-- gone.
--
-- A Citation of a retracted Episode counts as a Citation of another Episode.
-- The replay applies an Episode Retraction at the step that recorded it: from
-- that step on the merge counts none of the retracted Episode's
-- Contributions or bound statements, as on the write path (#258). So a
-- retracted Episode's value is never left current because Erasure removed
-- the Episode that corroborated or outranked it.
--
-- Erasure also deletes what was derived from the text of every Version it
-- deletes or recomputes, which is every Version of an affected Node or Edge
-- held at or after T0: its search text, token rows and name rows, the full
-- vectors no other row uses, and the Sentence of each such Edge Version
-- (ADR-0013). The Store writes the search text of a Version that survives
-- again from its text as it stands, and the Pipeline writes the rest.
--
-- A Node or Edge the Episode touched that is left with no Contribution, and
-- so with no Version, is erased with it. A Node left so stays as a bare
-- identity while any Edge joins it, and is erased with its last Edge
-- (ADR-0007). An endpoint of an Edge the Erasure erases goes too when nothing
-- is left of it: no Contribution, statement or Version, no other Edge, and
-- no Summary or Community that names it. That holds in whichever Scope the
-- Node is, so the same request removes the same rows for every caller
-- (ADR-0007). A Node no Edge joins and the Episode never touched is left
-- alone, bare or not.
--
-- Locks (ADR-0007, ADR-0052). An Erasure takes these, for the rest of its
-- transaction:
--
--   1. in shared mode, the advisory lock (`gnomon.scope_lock_key`) of the
--      Episode's Scope and of the Scopes of the endpoints of the Edges the
--      Episode touched, which may be erased with them, in order of their
--      keys (`gnomon.lock_scopes`). Every write takes the lock of each Scope
--      it writes to before any other, and Erase Scope holds its own in
--      exclusive mode;
--   2. the advisory lock of the Episode's ID, which Retract Episode also
--      takes;
--   3. the advisory lock (`gnomon.node_lock_key`) of every Node and Edge the
--      Episode touched and of both endpoints of every such Edge, in order of
--      their IDs, so two Erasures, or an Erasure and a Retract Episode,
--      cannot deadlock on these locks;
--   4. the Episode's row FOR UPDATE. A write takes its Node's or Edge's lock
--      and then, through a Contribution's foreign key, a share lock on the
--      Episode's row, so this is the same order. Taking the row waits for
--      every write citing the Episode that is still running. The Erasure
--      then locks whatever those writes touched, and from then on a write
--      that cites the Episode waits for the Erasure and fails its foreign key.
--
-- A Scope that the Erasure finds it reaches only after its Scope locks, such
-- as that of an endpoint of an Edge written meanwhile, fails it with a
-- serialization failure (`gnomon.refuse_further_scope`), because the Scope's
-- lock would come out of order.
--
-- Then, for each full vector its deleted texts used, it takes the advisory
-- lock of that vector, in order of Scope and hash (`gnomon.embedding_lock_key`,
-- see 0004), whether or not another row still appears to use it. It does so
-- once, after every lock above and before it reopens or replays any Version,
-- because a reopened or replayed Version that has one of those texts takes
-- its full vector. Only after the reopen and the replay does it delete the
-- full vectors nothing uses (`gnomon.delete_unused_embeddings`), so one whose
-- text a kept Version still has stays (#191).
--
-- Two Erasures can still deadlock on the full vectors themselves. A replay
-- takes the stored full vector of each text it writes, and waits for a
-- transaction that has deleted it. Two Erase Episodes whose replays each take
-- one that the other deleted deadlock. An Erasure can also deadlock with a
-- call that stores an embedding. The call gives its bits to a row a race left
-- without them, and waits for a name row the Erasure deleted. The Erasure
-- waits to delete the full vector. PostgreSQL rolls one of the two back in
-- full, and the paragraph on conflicts below says who runs it again (#131).
-- 0004 says which cases were run and which were only read.
--
-- Every write to a Node or Edge takes that Node's or Edge's lock, and
-- creating an Edge takes the locks of both its endpoints, in order of their
-- IDs. A write to an affected Node therefore waits until the Erasure
-- commits. A write to an unaffected one does not wait for these locks, but it
-- can wait for a full vector until the Erasure commits. It does when it takes
-- a full vector the Erasure has deleted, and when it replaces a Sentence
-- whose text, with a full vector, the Erasure dropped too. Beside an Erase
-- Episode over 500 Nodes, which took 7.4 to 11.4 s, such a replacement took
-- 7.0 to 8.7 s, against 5.4 to 7.0 ms alone (ADR-0010). An Edge cannot join
-- a Node while an Erasure decides whether to erase it. Reads never wait.
-- A transaction that writes several Nodes takes their locks in the order it
-- writes them, and one that writes to several Scopes takes their locks as it
-- goes, so it can still deadlock with an Erasure. Postgres detects the
-- deadlock and rolls one of them back in full.
--
-- Conflicts and the isolation level (ADR-0026, #132). A deadlock (40P01) or
-- a serialization failure (40001) rolls a transaction back, and whoever
-- opened it runs it again. For a single Store call the Store does, up to 8
-- times. The holder of a Store `Transaction` gets `Error::Conflict` and runs
-- its whole transaction again. So does a caller of raw SQL, on the Postgres
-- error. The locks above are followed by reads that must see what the
-- transaction that held each lock committed. So every Erasure calls
-- `gnomon.require_read_committed()` first. At REPEATABLE READ or
-- SERIALIZABLE it fails with 9GI01 and changes nothing.
--
-- Each advisory lock is an entry in the server's shared lock table, which
-- holds `max_locks_per_transaction * (max_connections +
-- max_prepared_transactions)` entries for every session together. One
-- transaction may hold more than `max_locks_per_transaction` while the table
-- has room. An Erase Episode holds one advisory lock for each Scope it
-- locks, one for the Episode, one for each Node and Edge it touched, one for
-- each endpoint of those Edges and one for each full vector it locks, beside
-- its ordinary table locks. An Erasure that
-- needs more than the table has free fails with SQLSTATE 53200 (out of shared
-- memory). It rolls back and erases nothing. The locks are not batched,
-- because a batch would have to commit, and an Erasure is one transaction. A
-- deployment that erases Episodes cited across many thousands of Nodes, or
-- texts that share many thousands of full vectors with other rows, raises
-- `max_locks_per_transaction` first.
--
-- No caller writes a table, and the writer role's policies refuse every
-- delete or rewrite of committed history (#81). Erasure writes it because
-- it runs as `gnomon_eraser`, whose policies have no such condition, and
-- passes the triggers that check a write. `gnomon.running_as_eraser()` is
-- true only when the current user is that role. No caller role can become
-- it, because it has no members and never logs in, and no setting a caller
-- can change affects the check. The
-- Versions, Citations, statements and Contributions the replay writes carry
-- the Recorded times of the steps they replay. Their transaction mark,
-- `written_in`, and the `closed_in` of each Version the replay closes are
-- '0', which no transaction ever has. So no transaction, not even the
-- Erasure's own, may delete or reopen them afterwards.
--
-- An Erasure runs in a transaction of its own. It refuses to erase when its
-- transaction already wrote to a Node or Edge the Episode touched. It fails
-- with a serialization failure when a transaction that started later wrote
-- one first. The paragraph on conflicts above says who runs it again.
--
-- Erasure reaches the tables beyond the graph's own in three places, and
-- only there:
--
--   `gnomon.erase_episode_rows`  every row that names the Episode: stage
--                                records and usage counts, and Summaries and
--                                Communities with their Citations.
--   `gnomon.erase_version_text`  every row derived from a Version's text:
--                                its search text, with its bits, token rows
--                                and BM25 counts, name rows and Sentences.
--   `gnomon.delete_unused_embeddings`
--                                the full vectors that only the rows deleted
--                                in the other two used and that no Version
--                                it reopens or replays takes again.
--                                `gnomon.erase_episode` calls it once.
--
-- Erase a Node, an Edge or a Scope. Erasure physically deletes what it names
-- and leaves no tombstone (ADR-0003, GLOSSARY.md: Erasure). Beside Erase
-- Episode there are three more:
--
--   gnomon.erase_node(tenant, node)    the Node, its Versions, Contributions,
--                                      statements and Citations, and every
--                                      Edge that joins it.
--   gnomon.erase_edge(tenant, edge)    the Edge, its Versions, Contributions,
--                                      statements, Citations and Sentences.
--   gnomon.erase_scope(tenant, scope)  every row in the Scope, its Episodes
--                                      among them, and every Edge of another
--                                      Scope that joins one of its Nodes.
--
-- Each erased Edge goes as in Erase Episode: its rows, the Sentence of each of
-- its Versions (ADR-0013), and then each endpoint it leaves with nothing. Such
-- an endpoint is erased when no row names it and no other Edge joins it, in
-- whichever Scope it is, as after Erase Episode. The result names it only
-- when the caller can read its Scope.
--
-- None of them recomputes anything, because no Version that survives was
-- derived from what they erase. A Contribution, statement or Citation names an
-- Episode of its own Node's or Edge's Scope. So an Episode that a Scope's
-- Erasure deletes touched only that Scope's Nodes and Edges. A Node's Versions
-- owe nothing to its Edges. The Episodes that wrote an erased Node or Edge
-- stay, apart from a Scope's own. A statement of another Episode about an
-- erased Node or Edge is that Node's or Edge's, so it goes with it.
--
-- An Edge lives in one Scope and may join a Node in any Scope of the Tenant
-- that its writer could see. Erasing a Node, or the Nodes of a Scope, erases
-- every Edge that joins them, whatever the Edge's Scope, even one the caller
-- cannot see, because the foreign key on the Node would refuse the Node's
-- delete while it stood. It erases every Summary of them in every Scope
-- too. Erasing a Scope removes nothing else outside it but those Edges' and
-- Summaries' rows and the endpoints the Edges leave with nothing.
--
-- Like Erase Episode these three are SECURITY DEFINER, owned by
-- `gnomon_eraser`, and granted to no caller role. The Node, Edge or Scope
-- must be one the caller can read and write, as the header says.
--
-- Locks (ADR-0007, ADR-0052), in this order:
--
--   1. the advisory lock (`gnomon.scope_lock_key`) of each Scope it writes
--      to, in order of their keys: those of the Nodes and Edges it erases,
--      of the Edges' endpoints and of the Summaries of the Nodes
--      (`gnomon.reached_scopes`). Erase Scope takes the lock of the Scope it
--      erases in exclusive mode, so every write to it waits, and the others
--      in shared mode, as Erase Node and Erase Edge take all of theirs;
--   2. the advisory lock (`gnomon.node_lock_key`) of every Node and Edge it
--      erases and of both endpoints of every such Edge, in order of their
--      IDs. A write to one of them, and an Edge that would join one, waits
--      until the Erasure commits. Erase Scope takes none for the Episodes,
--      Nodes and Edges of its own Scope, which its Scope lock covers, so the
--      number of locks it holds does not grow with its Scope. It takes them
--      for what reaches in from other Scopes: the Edges that join its Nodes,
--      and the endpoints of the Edges it erases;
--   3. the advisory lock (`gnomon.embedding_lock_key`) of each full vector
--      its deleted texts used that another row still appears to use, once,
--      in order of Scope and hash. Erase Episode locks every one, used or
--      not, because it replays; these replay nothing.
--
-- Each lock step re-reads what it erases, since a write that held a lock
-- first may have added an Edge, and locks what is new until nothing is. A
-- Scope found only after the Scope locks fails the Erasure with a
-- serialization failure, because its lock would come out of order. So two
-- Erase Scopes of Scopes that Edges join do not deadlock on their Scope
-- locks: one waits for the other. The paragraph on conflicts above says who
-- runs an Erasure again. Each advisory lock is an entry in the shared lock
-- table, as Erase Episode's locks are: an Erasure that needs more than the
-- table has free fails with SQLSTATE 53200 and erases nothing.
--
-- A write that arrives during an Erase Scope waits, and then goes ahead,
-- unless it reaches its statement timeout first. What it adds lands in the
-- Scope, and one that names something erased is refused. So an application
-- stops recording for a user before it erases their Scopes.
--
-- An Erasure tells the caller only of what it can see. Its result names the
-- Nodes and Edges it erased in the caller's Scopes, and not those of other
-- Scopes, so a caller learns no ID from a Scope it cannot see.
--
-- Unlike Erase Episode, these Erasures run in any transaction and need no
-- check that a later transaction wrote first. They replay nothing and keep no
-- history of what they erase: every row of it goes, whoever wrote it and
-- whenever. A write that still holds a lock commits first, and the Erasure
-- then erases what it wrote too.
--
-- Copies of the erased bytes stay in dead tuples and index pages until
-- Postgres vacuums the tables (ADR-0003).
--
-- These Erasures reach the tables beyond the graph's own in four places,
-- and only there:
--
--   `gnomon.erase_versioned_rows`  every row of a Node or an Edge: name and
--                                  Alias rows, and the Summaries and
--                                  Communities that drew on a Node. There
--                                  is no adjacency table: Search's
--                                  neighbourhood reads the Edges and their
--                                  Versions (ADR-0010).
--   `gnomon.erase_version_text`    every row derived from a Version's text.
--   `gnomon.erase_episode_rows`    every row that names an Episode, which a
--                                  Scope's Erasure calls for each of its
--                                  Episodes.
--   `gnomon.delete_unused_embeddings`
--                                  the full vectors that only the rows
--                                  deleted in the other three used.
--                                  `gnomon.erase_graph` calls it once.
--
-- Every table of the graph has the `<table>_eraser` policy of 0001, so an
-- Erasure reaches it in every Scope of the Tenant. A table added later
-- needs it too.
--
-- The Episodes behind a Node. Erase Node and Erase Edge keep the Episodes,
-- so a person's name can remain in an Episode's text after their Node is
-- erased (ADR-0003). `gnomon.list_node_episodes` lists each Episode once,
-- with its Scope, that the Node or an Edge that joins it was derived from:
-- the Contributions, statements and bound statements of the Node and of
-- each such Edge, the Citations of their Versions, current and closed, and
-- the Citations of the Node's Summaries, current and closed. Communities are
-- left out, because they cite Episodes about other Nodes too. It is an
-- invoker, so it lists only what the caller can read: a worker reads one
-- Scope, and the call is repeated for each.

-- During an Erasure a Version still changes only in its Recorded-time end.
-- One the replay closes is marked closed by no transaction, and one it
-- reopens is open again.
create function gnomon.version_erasure_update() returns trigger
  language plpgsql security invoker set search_path = pg_catalog, pg_temp
  as $$
  begin
    if (new.tenant_id, new.scope, new.id, new.node_id, new.edge_id, new.props, new.valid_from,
        new.valid_from_precision, new.valid_to, new.valid_to_precision, new.recorded_from,
        new.merge_rule, new.written_in)
      is distinct from
       (old.tenant_id, old.scope, old.id, old.node_id, old.edge_id, old.props, old.valid_from,
        old.valid_from_precision, old.valid_to, old.valid_to_precision, old.recorded_from,
        old.merge_rule, old.written_in)
    then
      raise exception using errcode = 'insufficient_privilege',
        message = 'a Version is immutable apart from the end of its Recorded time';
    end if;
    new.closed_in := case when new.recorded_to = 'infinity' then null else '0'::xid8 end;
    return new;
  end
  $$;

create trigger version_erasure_update before update on gnomon.version
  for each row when (gnomon.running_as_eraser())
  execute function gnomon.version_erasure_update();

-- Erasure (ADR-0003). Every row derived from the text of a Version an
-- Erasure deletes or recomputes goes: its search text and token rows, its
-- name rows and its Sentence. It returns the texts whose full vectors they
-- used. So does every function below that deletes such rows, and each
-- Erasure passes all of them to `gnomon.delete_unused_embeddings` once (see
-- Locks in the header).
create function gnomon.erase_version_text(p_tenant_id uuid, p_versions uuid[])
  returns gnomon.scoped_hash[]
  language plpgsql volatile security invoker set search_path = pg_catalog, pg_temp
  as $$
  begin
    delete from gnomon.sentence s
      where s.tenant_id = p_tenant_id and s.version_id = any(p_versions);
    return gnomon.delete_search_texts(p_tenant_id, p_versions);
  end
  $$;

-- Deletes the Episode and every row that names it: its rows among the
-- Episodes behind a Retraction, another Episode's Retraction that has none
-- of those left (see the header), the bound statements about its
-- Contributions, its Contributions, statements, Citations and retraction
-- mark, its stage records and usage counts, and the Summaries and
-- Communities that cite it.
create function gnomon.erase_episode_rows(p_tenant_id uuid, p_episode_id uuid)
  returns gnomon.scoped_hash[]
  language plpgsql volatile security invoker set search_path = pg_catalog, pg_temp
  as $$
  declare
    v_texts gnomon.scoped_hash[];
    v_retractions bigint[];
  begin
    with gone as (
      delete from gnomon.retracted_version_episode r
        where r.tenant_id = p_tenant_id and r.episode_id = p_episode_id
        returning r.statement_id
    )
    select array_agg(g.statement_id) into v_retractions from gone g;
    delete from gnomon.statement s
      where s.tenant_id = p_tenant_id and s.id = any(v_retractions)
        and not exists (select from gnomon.retracted_version_episode r
                        where r.tenant_id = s.tenant_id and r.statement_id = s.id);
    -- Two deletes, each through an index. One delete with an `or` between the
    -- two conditions reads every bound statement of the Tenant (#377).
    delete from gnomon.bound_statement b
      where b.tenant_id = p_tenant_id and b.episode_id = p_episode_id;
    delete from gnomon.bound_statement b
      using gnomon.contribution c
      where b.tenant_id = p_tenant_id and c.tenant_id = p_tenant_id
        and c.episode_id = p_episode_id and b.contribution_id = c.id;
    delete from gnomon.contribution c
      where c.tenant_id = p_tenant_id and c.episode_id = p_episode_id;
    delete from gnomon.statement s
      where s.tenant_id = p_tenant_id and s.episode_id = p_episode_id;
    delete from gnomon.citation c
      where c.tenant_id = p_tenant_id and c.episode_id = p_episode_id;
    delete from gnomon.episode_retraction r
      where r.tenant_id = p_tenant_id and r.episode_id = p_episode_id;
    delete from gnomon.stage_usage u
      where u.tenant_id = p_tenant_id and u.episode_id = p_episode_id;
    delete from gnomon.stage_record r
      where r.tenant_id = p_tenant_id and r.episode_id = p_episode_id;
    v_texts := gnomon.erase_summaries_and_communities(
      p_tenant_id,
      array(select distinct c.summary_id from gnomon.summary_citation c
            where c.tenant_id = p_tenant_id and c.episode_id = p_episode_id),
      array(select distinct c.community_id from gnomon.community_citation c
            where c.tenant_id = p_tenant_id and c.episode_id = p_episode_id));
    delete from gnomon.episode e
      where e.tenant_id = p_tenant_id and e.id = p_episode_id;
    return v_texts;
  end
  $$;

-- Replays one Node's or Edge's history from T0 (see the header). `p_rules`
-- maps each Recorded time at which the Node or Edge's Versions were opened
-- to the rule they recorded, read before the Erasure deleted them.
create function gnomon.replay_versions(
  p_tenant_id uuid,
  p_scope text,
  p_id uuid,
  p_is_edge boolean,
  p_kind text,
  p_t0 timestamptz,
  p_rules jsonb
) returns void
  language plpgsql volatile security invoker set search_path = pg_catalog, pg_temp
  as $$
  declare
    s record;
    w record;
    v_rule text;
    v_whole boolean;
  begin
    if not gnomon.running_as_eraser() then
      raise exception using errcode = 'insufficient_privilege',
        message = 'only Erasure replays history';
    end if;
    for s in
      select x.at from (
        select c.recorded_at as at from gnomon.contribution c
          where c.tenant_id = p_tenant_id and c.scope = p_scope and c.versioned_id = p_id
            and c.recorded_at >= p_t0
        union
        select b.recorded_at from gnomon.bound_statement b
          where b.tenant_id = p_tenant_id and b.scope = p_scope and b.versioned_id = p_id
            and b.recorded_at >= p_t0
        union
        select er.recorded_at from gnomon.episode_retraction er
          where er.tenant_id = p_tenant_id and er.recorded_at >= p_t0
            and (exists (select from gnomon.contribution c
                         where c.tenant_id = er.tenant_id and c.episode_id = er.episode_id
                           and c.scope = p_scope and c.versioned_id = p_id)
                 or exists (select from gnomon.bound_statement b
                            where b.tenant_id = er.tenant_id and b.episode_id = er.episode_id
                              and b.scope = p_scope and b.versioned_id = p_id))
      ) x
      order by x.at
    loop
      v_rule := coalesce(p_rules ->> s.at::text, gnomon.kind_merge_rule_at(p_tenant_id, p_kind, s.at));

      -- A bound statement can move a bound of the Contribution it names
      -- anywhere, and an Episode Retraction stops the Episode's
      -- Contributions counting wherever they are, so such a step recomputes
      -- the whole Valid time.
      -- Every other step recomputes each Valid time its writes named, in the
      -- order they were written.
      v_whole := exists (
          select from gnomon.bound_statement b
          where b.tenant_id = p_tenant_id and b.scope = p_scope and b.versioned_id = p_id
            and b.recorded_at = s.at)
        or exists (
          select from gnomon.episode_retraction er
          where er.tenant_id = p_tenant_id and er.recorded_at = s.at
            and (exists (select from gnomon.contribution c
                         where c.tenant_id = er.tenant_id and c.episode_id = er.episode_id
                           and c.scope = p_scope and c.versioned_id = p_id)
                 or exists (select from gnomon.bound_statement b
                            where b.tenant_id = er.tenant_id and b.episode_id = er.episode_id
                              and b.scope = p_scope and b.versioned_id = p_id)));
      for w in
        select '-infinity'::timestamptz as vf, 'infinity'::timestamptz as vt, 0::bigint as first
          where v_whole
        union all
        select c.valid_from, c.valid_to, min(c.id)
          from gnomon.contribution c
          where not v_whole
            and c.tenant_id = p_tenant_id and c.scope = p_scope and c.versioned_id = p_id
            and c.recorded_at = s.at
          group by c.valid_from, c.valid_to
        order by 3
      loop
        perform gnomon.merge_versions(
          p_tenant_id, p_scope, p_id, p_is_edge, w.vf, w.vt, s.at, v_rule, true);
      end loop;
    end loop;
  end
  $$;

-- Erases each of the Nodes `p_candidates` that holds nothing: no
-- Contribution, statement, bound statement or Version, no Edge that joins it
-- and no Summary or Community that names it. It does so in whichever Scope
-- the Node is (see the header), and returns the erased Nodes the caller can
-- read, in order of ID.
create function gnomon.erase_empty_nodes(p_tenant_id uuid, p_candidates uuid[])
  returns uuid[]
  language sql volatile security invoker set search_path = pg_catalog, pg_temp
  as $$
    with gone as (
      delete from gnomon.node n
        where n.tenant_id = p_tenant_id and n.id = any(p_candidates)
          and not exists (select from gnomon.contribution c
                          where c.tenant_id = n.tenant_id and c.scope = n.scope
                            and c.node_id = n.id)
          and not exists (select from gnomon.statement s
                          where s.tenant_id = n.tenant_id and s.node_id = n.id)
          and not exists (select from gnomon.bound_statement b
                          where b.tenant_id = n.tenant_id and b.node_id = n.id)
          and not exists (select from gnomon.version v
                          where v.tenant_id = n.tenant_id and v.scope = n.scope
                            and v.node_id = n.id)
          and not exists (select from gnomon.edge e
                          where e.tenant_id = n.tenant_id
                            and (e.source_id = n.id or e.target_id = n.id))
          and not exists (select from gnomon.summary s
                          where s.tenant_id = n.tenant_id and s.node_id = n.id)
          and not exists (select from gnomon.community_member m
                          where m.tenant_id = n.tenant_id and m.scope = n.scope
                            and m.node_id = n.id)
        returning n.id, n.scope
    )
    select coalesce(pg_catalog.array_agg(g.id order by g.id), '{}')
    from gone g
    where g.scope = any(gnomon.allowed_scopes())
  $$;

-- Erase Episode. It returns when the Erasure ran, the Nodes and Edges it
-- recomputed, and the Nodes and Edges it erased because nothing was left of
-- them, each list in order of ID. The header says what it deletes, which
-- locks it takes and how it replays.
create function gnomon.erase_episode(p_tenant_id uuid, p_episode_id uuid)
  returns table (
    erased_at timestamptz,
    recomputed_nodes uuid[],
    recomputed_edges uuid[],
    erased_nodes uuid[],
    erased_edges uuid[]
  )
  language plpgsql volatile security definer set search_path = pg_catalog, pg_temp
  as $$
  declare
    t constant timestamptz := transaction_timestamp();
    v_scope text;
    v_touched uuid[];
    v_plan jsonb := '[]';
    it record;
    v_text uuid[];
    v_texts gnomon.scoped_hash[];
    v_open uuid[] := '{}';
    v_edges uuid[] := '{}';
    v_nodes uuid[] := '{}';
    v_lock uuid[];
    v_locked uuid[] := '{}';
    v_row_locked boolean := false;
    -- The Scopes whose locks are held, null until they are taken.
    v_scopes text[];
    v_reached text[];
    v_id uuid;
  begin
    perform gnomon.require_read_committed();
    if p_tenant_id is null or p_tenant_id is distinct from gnomon.tenant_id() then
      raise exception using errcode = 'insufficient_privilege',
        message = 'Erasure may erase only in the caller''s own Tenant';
    end if;
    -- The eraser's policies show every Scope of the Tenant, so a hidden
    -- Episode is refused here as an absent one is.
    select e.scope into v_scope
      from gnomon.episode e
      where e.tenant_id = p_tenant_id and e.id = p_episode_id
        and e.scope = any(gnomon.allowed_scopes());
    if not found then
      raise exception using errcode = '9GW01',
        message = format('Episode %s is not visible to the caller', p_episode_id);
    end if;
    perform gnomon.refuse_read_only_scope(v_scope);

    -- The Scope locks and the Episode's, then the locks of every Node and
    -- Edge the Episode touched and of their Edges' endpoints, in order of ID,
    -- then the Episode's row, as a write
    -- takes its Node's lock and then, through a foreign key, a lock on the
    -- Episode's row. Locking the row waits for every write citing the
    -- Episode that is still running, and what those wrote is locked next.
    -- After that no write can cite the Episode, so the set is final.
    loop
      select coalesce(array_agg(distinct x.id order by x.id), '{}') into v_touched
        from (
          select c.versioned_id as id from gnomon.contribution c
            where c.tenant_id = p_tenant_id and c.episode_id = p_episode_id
          union
          select s.versioned_id from gnomon.statement s
            where s.tenant_id = p_tenant_id and s.episode_id = p_episode_id
          union
          select b.versioned_id from gnomon.bound_statement b
            where b.tenant_id = p_tenant_id and b.episode_id = p_episode_id
          union
          select v.versioned_id from gnomon.citation c
            join gnomon.version v on v.tenant_id = c.tenant_id and v.id = c.version_id
            where c.tenant_id = p_tenant_id and c.episode_id = p_episode_id
        ) x;
      -- The Episode's Scope, and those of the endpoints of the Edges it
      -- touched, which may be erased with them.
      v_reached := v_scope || gnomon.reached_scopes(p_tenant_id, '{}', v_touched);
      if v_scopes is null then
        v_scopes := v_reached;
        perform gnomon.lock_scopes(p_tenant_id, v_scopes);
        perform pg_catalog.pg_advisory_xact_lock(gnomon.node_lock_key(p_tenant_id, p_episode_id));
        -- Again, because an Erasure that held one of the locks may have
        -- erased it.
        if not exists (select from gnomon.episode e
                       where e.tenant_id = p_tenant_id and e.id = p_episode_id) then
          raise exception using errcode = '9GW01',
            message = format('Episode %s is not visible to the caller', p_episode_id);
        end if;
        continue;
      end if;
      perform gnomon.refuse_further_scope(v_scopes, v_reached);
      v_lock := array(
        select distinct l.id from (
          select unnest(v_touched) as id
          union
          select e.source_id from gnomon.edge e
            where e.tenant_id = p_tenant_id and e.id = any(v_touched)
          union
          select e.target_id from gnomon.edge e
            where e.tenant_id = p_tenant_id and e.id = any(v_touched)
        ) l
        where l.id <> all (v_locked)
        order by l.id);
      exit when cardinality(v_lock) = 0 and v_row_locked;
      foreach v_id in array v_lock loop
        perform pg_catalog.pg_advisory_xact_lock(gnomon.node_lock_key(p_tenant_id, v_id));
      end loop;
      v_locked := v_locked || v_lock;
      if not v_row_locked then
        perform from gnomon.episode e
          where e.tenant_id = p_tenant_id and e.id = p_episode_id
          for update;
        v_row_locked := true;
      end if;
    end loop;

    -- History is rewritten up to the Erasure's own start, and no further.
    -- Every Node and Edge in `v_touched` is in the Episode's Scope. Each was
    -- read from a Contribution, statement, bound statement or Citation that
    -- names the Episode, and by their foreign keys such a row is in the
    -- Scope of that Episode and of the Node, Edge or Version it names. A
    -- Contribution or bound statement of one of them is in its Scope too, so
    -- the guards on those two tables name the Scope, which makes each an
    -- index lookup (#377). The guard on `version` names none: it goes
    -- through `version_no_overlap`, which leads with the Node or Edge.
    if exists (
      select from gnomon.contribution c
      where c.tenant_id = p_tenant_id and c.scope = v_scope
        and c.versioned_id = any(v_touched) and c.recorded_at > t
    ) or exists (
      select from gnomon.version v
      where v.tenant_id = p_tenant_id and v.versioned_id = any(v_touched)
        and (v.recorded_from > t or (v.recorded_to > t and v.recorded_to <> 'infinity'))
    ) or exists (
      select from gnomon.bound_statement b
      where b.tenant_id = p_tenant_id and b.scope = v_scope
        and b.versioned_id = any(v_touched) and b.recorded_at > t
    ) then
      raise exception using errcode = 'serialization_failure',
        message = format('a later transaction wrote what Episode %s touched first; retry the Erasure',
                         p_episode_id);
    end if;
    if exists (
      select from gnomon.contribution c
      where c.tenant_id = p_tenant_id and c.scope = v_scope
        and c.versioned_id = any(v_touched) and c.recorded_at = t
    ) or exists (
      select from gnomon.version v
      where v.tenant_id = p_tenant_id and v.versioned_id = any(v_touched)
        and (v.recorded_from = t or v.recorded_to = t)
    ) or exists (
      select from gnomon.bound_statement b
      where b.tenant_id = p_tenant_id and b.scope = v_scope
        and b.versioned_id = any(v_touched) and b.recorded_at = t
    ) or exists (
      select from gnomon.episode_retraction r
      where r.tenant_id = p_tenant_id and r.episode_id = p_episode_id and r.recorded_at = t
    ) then
      raise exception using errcode = '9GW01',
        message = 'an Erasure runs in a transaction of its own, and this one already wrote '
          'what the Episode touched';
    end if;

    -- The plan: each Node and Edge, its Kind, its T0 and the rule each of
    -- its steps recorded, read before anything is deleted.
    select coalesce(jsonb_agg(jsonb_build_object(
             'id', p.id, 'is_edge', p.is_edge, 'kind', p.kind, 't0', p.t0,
             'rules', coalesce((
               select jsonb_object_agg(r.at::text, r.rule)
               from (
                 select distinct on (v.recorded_from) v.recorded_from as at, v.merge_rule::text as rule
                 from gnomon.version v
                 where v.tenant_id = p_tenant_id and v.versioned_id = p.id and v.recorded_from >= p.t0
                 order by v.recorded_from, v.id desc
               ) r), '{}'::jsonb))
           order by p.id), '[]')
      into v_plan
      from (
        select x.id, e.id is not null as is_edge, coalesce(n.kind, e.kind) as kind,
               (select min(a.at) from (
                  select c.recorded_at as at from gnomon.contribution c
                    where c.tenant_id = p_tenant_id and c.episode_id = p_episode_id
                      and c.versioned_id = x.id
                  union all
                  select s.recorded_at from gnomon.statement s
                    where s.tenant_id = p_tenant_id and s.episode_id = p_episode_id
                      and s.versioned_id = x.id
                  union all
                  select b.recorded_at from gnomon.bound_statement b
                    where b.tenant_id = p_tenant_id and b.episode_id = p_episode_id
                      and b.versioned_id = x.id
                  union all
                  select c.recorded_at from gnomon.citation c
                    join gnomon.version v on v.tenant_id = c.tenant_id and v.id = c.version_id
                    where c.tenant_id = p_tenant_id and c.episode_id = p_episode_id
                      and v.versioned_id = x.id
                ) a) as t0
        from unnest(v_touched) x(id)
        left join gnomon.node n on n.tenant_id = p_tenant_id and n.id = x.id
        left join gnomon.edge e on e.tenant_id = p_tenant_id and e.id = x.id
      ) p;

    -- The Episode's rows, while the Citations still show what it alone
    -- supplied.
    v_texts := gnomon.erase_episode_rows(p_tenant_id, p_episode_id);

    -- The text derived from every Version held at or after T0 goes, of every
    -- Node and Edge. Then the advisory lock of the full vector of each text
    -- the Erasure deleted is taken, in order of Scope and hash, used or not,
    -- before any Version is reopened or replayed. A reopened or replayed
    -- Version that has one of those texts takes its full vector, so its lock
    -- must not come after that wait (see the header).
    for it in
      select (p ->> 'id')::uuid as id, (p ->> 't0')::timestamptz as t0
      from jsonb_array_elements(v_plan) p
    loop
      select coalesce(array_agg(v.id), '{}') into v_text
        from gnomon.version v
        where v.tenant_id = p_tenant_id and v.versioned_id = it.id and v.recorded_to >= it.t0;
      v_open := v_open || array(
        select v.id from gnomon.version v
        where v.tenant_id = p_tenant_id and v.versioned_id = it.id
          and v.recorded_to = 'infinity' and v.recorded_from < it.t0);
      v_texts := v_texts || gnomon.erase_version_text(p_tenant_id, v_text);
    end loop;
    for it in
      select x.scope, x.text_hash from unnest(v_texts) x
      group by x.scope, x.text_hash
      order by x.scope collate "C", x.text_hash collate "C"
    loop
      perform pg_catalog.pg_advisory_xact_lock(
        gnomon.embedding_lock_key(p_tenant_id, it.scope, it.text_hash));
    end loop;

    -- Each Node and Edge back to where it stood just before T0.
    for it in
      select (p ->> 'id')::uuid as id, (p ->> 't0')::timestamptz as t0
      from jsonb_array_elements(v_plan) p
    loop
      delete from gnomon.citation c
        using gnomon.version v
        where c.tenant_id = p_tenant_id and v.tenant_id = p_tenant_id and v.id = c.version_id
          and v.versioned_id = it.id
          and (v.recorded_from >= it.t0 or (v.recorded_to >= it.t0 and c.recorded_at >= it.t0));
      update gnomon.statement s set version_id = null
        where s.tenant_id = p_tenant_id and s.scope = v_scope and s.versioned_id = it.id
          and s.version_id in (select v.id from gnomon.version v
                               where v.tenant_id = p_tenant_id and v.versioned_id = it.id
                                 and v.recorded_from >= it.t0);
      delete from gnomon.version v
        where v.tenant_id = p_tenant_id and v.versioned_id = it.id and v.recorded_from >= it.t0;
      update gnomon.version v set recorded_to = 'infinity'
        where v.tenant_id = p_tenant_id and v.versioned_id = it.id
          and v.recorded_to >= it.t0 and v.recorded_to <> 'infinity';
    end loop;

    for it in
      select (p ->> 'id')::uuid as id, (p ->> 'is_edge')::boolean as is_edge, p ->> 'kind' as kind,
             (p ->> 't0')::timestamptz as t0, p -> 'rules' as rules
      from jsonb_array_elements(v_plan) p
    loop
      perform gnomon.replay_versions(
        p_tenant_id, v_scope, it.id, it.is_edge, it.kind, it.t0, it.rules);
    end loop;

    -- A Version current at T0 that was never closed lost its text-derived
    -- rows above, and the replay neither inserts nor reopens it, so nothing
    -- indexes it again. An update that changes nothing sends it through the
    -- search index trigger, which writes its token and name
    -- rows from its text as it stands, as for a Version the reset reopened.
    -- One the replay closed was indexed then, and the trigger writes nothing
    -- for it twice.
    update gnomon.version v set recorded_to = v.recorded_to
      where v.tenant_id = p_tenant_id and v.id = any(v_open);

    -- Only now, once every Version that stays is indexed, do the full
    -- vectors that nothing uses go. One whose text a reopened or replayed
    -- Version still holds stays with it (#191).
    perform gnomon.delete_unused_embeddings(p_tenant_id, v_texts);

    -- What is left of nothing: each Edge the Episode touched that no row
    -- names any more, then each such Node, and each endpoint of an erased
    -- Edge, that no row names and no Edge joins.
    with gone as (
      delete from gnomon.edge e
        where e.tenant_id = p_tenant_id and e.id = any(v_touched)
          and not exists (select from gnomon.contribution c
                          where c.tenant_id = e.tenant_id and c.scope = e.scope
                            and c.edge_id = e.id)
          and not exists (select from gnomon.statement s
                          where s.tenant_id = e.tenant_id and s.edge_id = e.id)
          and not exists (select from gnomon.bound_statement b
                          where b.tenant_id = e.tenant_id and b.edge_id = e.id)
          and not exists (select from gnomon.version v
                          where v.tenant_id = e.tenant_id and v.scope = e.scope
                            and v.edge_id = e.id)
        returning e.id, e.scope, e.source_id, e.target_id
    )
    select coalesce(array_agg(g.id) filter (where g.scope = any(gnomon.allowed_scopes())), '{}'),
           coalesce(array_agg(g.source_id) || array_agg(g.target_id), '{}')
      into v_edges, v_nodes
      from gone g;
    -- In whichever Scope it is (see the header).
    v_nodes := gnomon.erase_empty_nodes(p_tenant_id, v_touched || v_nodes);

    erased_at := t;
    erased_nodes := array(select u.id from unnest(v_nodes) u(id) order by u.id);
    erased_edges := array(select u.id from unnest(v_edges) u(id) order by u.id);
    recomputed_nodes := array(
      select (p ->> 'id')::uuid from jsonb_array_elements(v_plan) p
      where not (p ->> 'is_edge')::boolean and (p ->> 'id')::uuid <> all (v_nodes)
      order by 1);
    recomputed_edges := array(
      select (p ->> 'id')::uuid from jsonb_array_elements(v_plan) p
      where (p ->> 'is_edge')::boolean and (p ->> 'id')::uuid <> all (v_edges)
      order by 1);
    return next;
  end
  $$;

-- Deletes every row of the Nodes and Edges `p_ids`: first the Summaries of
-- these Nodes, in every Scope of the Tenant, and the Communities that hold
-- them, then what derives from their Versions' text, then their own
-- rows.
create function gnomon.erase_versioned_rows(p_tenant_id uuid, p_ids uuid[])
  returns gnomon.scoped_hash[]
  language plpgsql volatile security invoker set search_path = pg_catalog, pg_temp
  as $$
  declare
    v_texts gnomon.scoped_hash[];
    v_scopes text[];
  begin
    v_scopes := array(
      select n.scope from gnomon.node n
        where n.tenant_id = p_tenant_id and n.id = any(p_ids)
      union
      select e.scope from gnomon.edge e
        where e.tenant_id = p_tenant_id and e.id = any(p_ids));
    v_texts := gnomon.erase_summaries_and_communities(
      p_tenant_id,
      array(select s.id from gnomon.summary s
            where s.tenant_id = p_tenant_id and s.node_id = any(p_ids)),
      array(select distinct m.community_id from gnomon.community_member m
            where m.tenant_id = p_tenant_id and m.node_id = any(p_ids)));
    v_texts := v_texts || gnomon.erase_version_text(p_tenant_id, array(
      select v.id from gnomon.version v
      where v.tenant_id = p_tenant_id and v.versioned_id = any(p_ids)));
    -- These tables' indexes by `versioned_id` lead with the Scope, so the
    -- deletes name the Scopes of the Nodes and Edges, which are few. A row's
    -- Scope is that of its Node or Edge, by the composite foreign keys (#409).
    delete from gnomon.bound_statement b
      where b.tenant_id = p_tenant_id and b.scope = any(v_scopes)
        and b.versioned_id = any(p_ids);
    delete from gnomon.contribution c
      where c.tenant_id = p_tenant_id and c.scope = any(v_scopes)
        and c.versioned_id = any(p_ids);
    delete from gnomon.statement s
      where s.tenant_id = p_tenant_id and s.scope = any(v_scopes)
        and s.versioned_id = any(p_ids);
    delete from gnomon.citation c
      using gnomon.version v
      where c.tenant_id = p_tenant_id and v.tenant_id = p_tenant_id and v.id = c.version_id
        and v.versioned_id = any(p_ids);
    delete from gnomon.version v
      where v.tenant_id = p_tenant_id and v.versioned_id = any(p_ids);
    return v_texts;
  end
  $$;

-- The Scopes an Erasure of the Nodes `p_nodes` and the Edges `p_edges`
-- writes to: theirs, those of the Edges' endpoints, which may be erased with
-- the Edges, and those of the Summaries of the Nodes, which go with them.
create function gnomon.reached_scopes(p_tenant_id uuid, p_nodes uuid[], p_edges uuid[])
  returns text[]
  language sql volatile security invoker set search_path = pg_catalog, pg_temp
  as $$
    select coalesce(pg_catalog.array_agg(x.scope), '{}') from (
      select n.scope from gnomon.node n
        where n.tenant_id = p_tenant_id and n.id = any(p_nodes)
      union
      select e.scope from gnomon.edge e
        where e.tenant_id = p_tenant_id and e.id = any(p_edges)
      union
      select n.scope from gnomon.edge e
        join gnomon.node n on n.tenant_id = e.tenant_id and n.id in (e.source_id, e.target_id)
        where e.tenant_id = p_tenant_id and e.id = any(p_edges)
      union
      select s.scope from gnomon.summary s
        where s.tenant_id = p_tenant_id and s.node_id = any(p_nodes)
    ) x
  $$;

-- The failure of an Erasure that finds, after it has taken its Scope locks,
-- a Scope it holds no lock of. Its lock would come out of order, so the
-- Erasure is run again (ADR-0052).
create function gnomon.refuse_further_scope(p_locked text[], p_reached text[]) returns void
  language plpgsql immutable security invoker set search_path = pg_catalog, pg_temp
  as $$
  begin
    if not p_reached <@ p_locked then
      raise exception using errcode = 'serialization_failure',
        message = 'what the Erasure reaches grew into another Scope while it took its locks; '
          'retry the Erasure';
    end if;
  end
  $$;

-- The Erasure the three definers share (see the header). It erases the Nodes
-- `p_nodes`, the Edges `p_edges`, and, when `p_scope` is given, every Episode,
-- Node and Edge of that Scope. The caller has checked that it sees them.
create function gnomon.erase_graph(
  p_tenant_id uuid,
  p_scope text,
  p_nodes uuid[],
  p_edges uuid[]
)
  returns table (
    erased_at timestamptz,
    erased_episodes uuid[],
    erased_nodes uuid[],
    erased_edges uuid[]
  )
  language plpgsql volatile security invoker set search_path = pg_catalog, pg_temp
  as $$
  declare
    v_episodes uuid[] := '{}';
    v_nodes uuid[];
    v_edges uuid[];
    v_lock uuid[];
    v_locked uuid[] := '{}';
    -- The Scopes whose locks are held, null until they are taken.
    v_scopes text[];
    v_reached text[];
    v_texts gnomon.scoped_hash[];
    v_candidates uuid[];
    v_bare uuid[];
    v_seen_edges uuid[];
    v_id uuid;
  begin
    if not gnomon.running_as_eraser() then
      raise exception using errcode = 'insufficient_privilege',
        message = 'only Erasure erases Nodes, Edges and Scopes';
    end if;

    -- The Scope locks, then the locks of the Nodes and Edges, the Edges that
    -- join the Nodes in every Scope, and their endpoints, in order of ID. The
    -- Scope of `p_scope` is held in exclusive mode, so nothing of it needs a
    -- lock of its own. Each pass reads them again and locks what a write that
    -- held a lock first added, until nothing is new.
    loop
      v_nodes := array(
        select distinct x.id from (
          select unnest(p_nodes) as id
          union
          select n.id from gnomon.node n
            where p_scope is not null and n.tenant_id = p_tenant_id and n.scope = p_scope
        ) x order by x.id);
      v_edges := array(
        select distinct x.id from (
          select unnest(p_edges) as id
          union
          select e.id from gnomon.edge e
            where p_scope is not null and e.tenant_id = p_tenant_id and e.scope = p_scope
          union
          select e.id from gnomon.edge e
            where e.tenant_id = p_tenant_id
              and (e.source_id = any(v_nodes) or e.target_id = any(v_nodes))
        ) x order by x.id);
      -- `p_scope` is null for a Node or an Edge.
      v_reached := pg_catalog.array_remove(
        gnomon.reached_scopes(p_tenant_id, v_nodes, v_edges) || p_scope, null);
      if v_scopes is null then
        v_scopes := v_reached;
        perform gnomon.lock_scopes(p_tenant_id, v_scopes, p_scope);
        continue;
      end if;
      perform gnomon.refuse_further_scope(v_scopes, v_reached);
      v_lock := array(
        select distinct l.id from (
          select unnest(v_nodes || v_edges) as id
          union
          select e.source_id from gnomon.edge e
            where e.tenant_id = p_tenant_id and e.id = any(v_edges)
          union
          select e.target_id from gnomon.edge e
            where e.tenant_id = p_tenant_id and e.id = any(v_edges)
        ) l
        where l.id <> all (v_locked)
          and not exists (select from gnomon.node n
                          where n.tenant_id = p_tenant_id and n.id = l.id and n.scope = p_scope)
          and not exists (select from gnomon.edge e
                          where e.tenant_id = p_tenant_id and e.id = l.id and e.scope = p_scope)
        order by l.id);
      exit when cardinality(v_lock) = 0;
      foreach v_id in array v_lock loop
        perform pg_catalog.pg_advisory_xact_lock(gnomon.node_lock_key(p_tenant_id, v_id));
      end loop;
      v_locked := v_locked || v_lock;
    end loop;
    -- The caller found the Node or Edge it names before any lock was held,
    -- and an Erasure that held one may have erased it since. Such a call is
    -- refused, as one made afterwards is.
    if exists (select from pg_catalog.unnest(p_nodes) u(id)
               where not exists (select from gnomon.node n
                                 where n.tenant_id = p_tenant_id and n.id = u.id)) then
      raise exception using errcode = '9GW01',
        message = format('Node %s is not visible to the caller', p_nodes[1]);
    end if;
    if exists (select from pg_catalog.unnest(p_edges) u(id)
               where not exists (select from gnomon.edge e
                                 where e.tenant_id = p_tenant_id and e.id = u.id)) then
      raise exception using errcode = '9GW01',
        message = format('Edge %s is not visible to the caller', p_edges[1]);
    end if;
    v_episodes := array(
      select e.id from gnomon.episode e
      where e.tenant_id = p_tenant_id and e.scope = p_scope order by e.id);

    -- The erased Edges the caller can see, which are all it is told of, and
    -- the endpoints the erased Edges may leave with nothing, read before the
    -- Edges go.
    v_seen_edges := array(
      select e.id from gnomon.edge e
      where e.tenant_id = p_tenant_id and e.id = any(v_edges)
        and e.scope = any(gnomon.allowed_scopes())
      order by e.id);
    v_candidates := array(
      select distinct x.id from (
        select e.source_id as id from gnomon.edge e
          where e.tenant_id = p_tenant_id and e.id = any(v_edges)
        union
        select e.target_id from gnomon.edge e
          where e.tenant_id = p_tenant_id and e.id = any(v_edges)
      ) x
      where x.id <> all (v_nodes)
      order by x.id);

    v_texts := gnomon.erase_versioned_rows(p_tenant_id, v_edges || v_nodes);
    delete from gnomon.edge e where e.tenant_id = p_tenant_id and e.id = any(v_edges);
    foreach v_id in array v_episodes loop
      v_texts := v_texts || gnomon.erase_episode_rows(p_tenant_id, v_id);
    end loop;
    perform gnomon.delete_unused_embeddings(p_tenant_id, v_texts);
    delete from gnomon.node n where n.tenant_id = p_tenant_id and n.id = any(v_nodes);

    -- Each endpoint left with nothing, in whichever Scope it is, as Erase
    -- Episode erases one.
    v_bare := gnomon.erase_empty_nodes(p_tenant_id, v_candidates);

    erased_at := transaction_timestamp();
    erased_episodes := v_episodes;
    -- Every Node of `v_nodes` is the named one or one of the named Scope,
    -- which the caller can read.
    erased_nodes := array(select u.id from unnest(v_nodes || v_bare) u(id) order by u.id);
    erased_edges := v_seen_edges;
    return next;
  end
  $$;

-- The Tenant check every Erasure makes first.
create function gnomon.erasure_check_tenant(p_tenant_id uuid) returns void
  language plpgsql stable security invoker set search_path = pg_catalog, pg_temp
  as $$
  begin
    if p_tenant_id is null or p_tenant_id is distinct from gnomon.tenant_id() then
      raise exception using errcode = 'insufficient_privilege',
        message = 'Erasure may erase only in the caller''s own Tenant';
    end if;
  end
  $$;

-- Erase a Node. It returns when the Erasure ran, the Episodes it erased
-- (none), the Nodes it erased (this one and each endpoint left with nothing)
-- and the Edges, each list in order of ID.
create function gnomon.erase_node(p_tenant_id uuid, p_node_id uuid)
  returns table (
    erased_at timestamptz,
    erased_episodes uuid[],
    erased_nodes uuid[],
    erased_edges uuid[]
  )
  language plpgsql volatile security definer set search_path = pg_catalog, pg_temp
  as $$
  declare
    v_scope text;
  begin
    perform gnomon.require_read_committed();
    perform gnomon.erasure_check_tenant(p_tenant_id);
    select n.scope into v_scope
      from gnomon.node n
      where n.tenant_id = p_tenant_id and n.id = p_node_id
        and n.scope = any(gnomon.allowed_scopes());
    if not found then
      raise exception using errcode = '9GW01',
        message = format('Node %s is not visible to the caller', p_node_id);
    end if;
    perform gnomon.refuse_read_only_scope(v_scope);
    return query select * from gnomon.erase_graph(p_tenant_id, null, array[p_node_id], '{}');
  end
  $$;

-- Erase an Edge, returning as Erase a Node does.
create function gnomon.erase_edge(p_tenant_id uuid, p_edge_id uuid)
  returns table (
    erased_at timestamptz,
    erased_episodes uuid[],
    erased_nodes uuid[],
    erased_edges uuid[]
  )
  language plpgsql volatile security definer set search_path = pg_catalog, pg_temp
  as $$
  declare
    v_scope text;
  begin
    perform gnomon.require_read_committed();
    perform gnomon.erasure_check_tenant(p_tenant_id);
    -- The eraser's policies show every Scope of the Tenant, so a hidden Edge
    -- is refused here as an absent one is.
    select e.scope into v_scope
      from gnomon.edge e
      where e.tenant_id = p_tenant_id and e.id = p_edge_id
        and e.scope = any(gnomon.allowed_scopes());
    if not found then
      raise exception using errcode = '9GW01',
        message = format('Edge %s is not visible to the caller', p_edge_id);
    end if;
    perform gnomon.refuse_read_only_scope(v_scope);
    return query select * from gnomon.erase_graph(p_tenant_id, null, '{}', array[p_edge_id]);
  end
  $$;

-- Erase a Scope, returning as Erase a Node does, with the Scope's Episodes.
create function gnomon.erase_scope(p_tenant_id uuid, p_scope text)
  returns table (
    erased_at timestamptz,
    erased_episodes uuid[],
    erased_nodes uuid[],
    erased_edges uuid[]
  )
  language plpgsql volatile security definer set search_path = pg_catalog, pg_temp
  as $$
  begin
    perform gnomon.require_read_committed();
    perform gnomon.erasure_check_tenant(p_tenant_id);
    if p_scope is null or not (p_scope = any(gnomon.allowed_scopes())) then
      raise exception using errcode = '9GW01',
        message = format('Scope %s is not visible to the caller', p_scope);
    end if;
    perform gnomon.refuse_read_only_scope(p_scope);
    return query select * from gnomon.erase_graph(p_tenant_id, p_scope, '{}', '{}');
  end
  $$;

-- Deletes the Summaries `p_summaries` and the Communities `p_communities`
-- with their Citations and members. Their search texts and token rows go
-- first. It returns the texts whose full vectors those used.
create function gnomon.erase_summaries_and_communities(
  p_tenant_id uuid,
  p_summaries uuid[],
  p_communities uuid[]
) returns gnomon.scoped_hash[]
  language plpgsql volatile security invoker set search_path = pg_catalog, pg_temp
  as $$
  declare
    v_texts gnomon.scoped_hash[] :=
      gnomon.delete_search_texts(p_tenant_id, p_summaries || p_communities);
  begin
    delete from gnomon.summary_citation c
      where c.tenant_id = p_tenant_id and c.summary_id = any(p_summaries);
    delete from gnomon.summary s
      where s.tenant_id = p_tenant_id and s.id = any(p_summaries);
    delete from gnomon.community_citation c
      where c.tenant_id = p_tenant_id and c.community_id = any(p_communities);
    delete from gnomon.community_member m
      where m.tenant_id = p_tenant_id and m.community_id = any(p_communities);
    delete from gnomon.community c
      where c.tenant_id = p_tenant_id and c.id = any(p_communities);
    return v_texts;
  end
  $$;

-- The Episodes behind a Node (see the header): each Episode once, with its
-- Scope, in order of ID. An invoker, under the caller's policies, so it
-- names only Episodes the caller can read. The Node itself need not be one
-- the caller can read, because an Edge of the caller's Scope may join a Node
-- of another.
create function gnomon.list_node_episodes(p_tenant_id uuid, p_node_id uuid)
  returns table (episode_id uuid, scope text)
  language sql stable security invoker set search_path = pg_catalog, pg_temp
  as $$
    with versioned as (
      select p_node_id as id
      union
      select e.id from gnomon.edge e
        where e.tenant_id = p_tenant_id and e.source_id = p_node_id
      union
      select e.id from gnomon.edge e
        where e.tenant_id = p_tenant_id and e.target_id = p_node_id
    ),
    cited as (
      select c.episode_id from gnomon.contribution c
        where c.tenant_id = p_tenant_id and c.versioned_id in (select id from versioned)
      union
      select s.episode_id from gnomon.statement s
        where s.tenant_id = p_tenant_id and s.versioned_id in (select id from versioned)
      union
      select b.episode_id from gnomon.bound_statement b
        where b.tenant_id = p_tenant_id and b.versioned_id in (select id from versioned)
      union
      select c.episode_id from gnomon.citation c
        join gnomon.version v on v.tenant_id = c.tenant_id and v.id = c.version_id
        where c.tenant_id = p_tenant_id and v.versioned_id in (select id from versioned)
      union
      select c.episode_id from gnomon.summary_citation c
        join gnomon.summary s on s.tenant_id = c.tenant_id and s.id = c.summary_id
        where c.tenant_id = p_tenant_id and s.node_id = p_node_id
    )
    select e.id, e.scope
    from cited x
    join gnomon.episode e on e.tenant_id = p_tenant_id and e.id = x.episode_id
    order by e.id
  $$;

-- An Erasure may leave a gap for `maintain` (#43): a Summary, a Community or
-- a Sentence that its rebuild now needs. The Erasure asks for a run when it
-- commits, so the request's row lock is held for the commit alone and
-- concurrent Erasures of a Scope do not wait for one another on it. A
-- transaction asks once for each Tenant and Scope it deletes from. The
-- request counts, so a run claimed before it finishes leaves the Scope due.
create function gnomon.request_maintain_after_erasure() returns trigger
  language plpgsql volatile security definer set search_path = pg_catalog, pg_temp
  as $$
  declare
    v_key constant text := old.tenant_id::text || '/' || old.scope;
  begin
    if pg_catalog.current_setting('gnomon.maintain_requested', true) is distinct from v_key then
      -- An Erasure of a whole Scope leaves nothing to rebuild and no row of
      -- the Scope.
      if not exists (select from gnomon.episode e
                     where e.tenant_id = old.tenant_id and e.scope = old.scope)
         and not exists (select from gnomon.node n
                         where n.tenant_id = old.tenant_id and n.scope = old.scope) then
        delete from gnomon.maintain_request m
          where m.tenant_id = old.tenant_id and m.scope = old.scope;
        return null;
      end if;
      insert into gnomon.maintain_request as m (tenant_id, scope)
        values (old.tenant_id, old.scope)
        on conflict (tenant_id, scope) do update
          set request_seq = m.request_seq + 1,
              due_at = least(m.due_at, pg_catalog.now());
      perform pg_catalog.set_config('gnomon.maintain_requested', v_key, true);
    end if;
    return null;
  end
  $$;

create constraint trigger episode_request_maintain after delete on gnomon.episode
  deferrable initially deferred
  for each row execute function gnomon.request_maintain_after_erasure();

create constraint trigger node_request_maintain after delete on gnomon.node
  deferrable initially deferred
  for each row execute function gnomon.request_maintain_after_erasure();

create constraint trigger edge_request_maintain after delete on gnomon.edge
  deferrable initially deferred
  for each row execute function gnomon.request_maintain_after_erasure();

insert into gnomon.schema_version (version, name) values (5, '0005_erasure');
