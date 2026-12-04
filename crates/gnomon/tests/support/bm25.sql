-- Unpruned BM25 over the full-text branch's tables, for tests only (#87).
--
-- It scores every search text that holds a query word, from all of its
-- words, filters by the As-of instants, and returns the best `p_limit`, as
-- `gnomon.search_full_text` did before #87. It reads the same counts and
-- writes a word's part with the same expression, and adds a text's parts
-- rarest word first, the word breaking a tie, as the Store does. BM25 does
-- not fix that order, but floating point sums depend on it, so the scores
-- compare to the last bit. It is an invoker under RLS, as the branch is.
create schema if not exists gnomon_test;
grant usage on schema gnomon_test to gnomon_worker, authenticated;

create or replace function gnomon_test.search_full_text_unpruned(
  p_tenant_id uuid,
  p_query text,
  p_valid_at timestamptz,
  p_known_at timestamptz,
  p_limit integer
)
  returns table (id uuid, scope text, score double precision, rank bigint)
  language sql stable security invoker set search_path = pg_catalog, pg_temp set jit = off
  as $$
    with totals as (
      select x.versions, x.words / x.versions as mean
      from (
        select sum(y.versions)::float8 as versions, sum(y.words)::float8 as words
        from (
          select s.versions, s.words from gnomon.search_scope_length s
          where s.tenant_id = p_tenant_id
          union all
          select d.versions, d.words from gnomon.search_count_delta d
          where d.tenant_id = p_tenant_id and d.token is null
            and d.written_in = pg_current_xact_id_if_assigned()
        ) y
      ) x
    ),
    frequency as (
      select q.token, sum(c.versions)::float8 as versions
      from (select distinct w.lexeme as token
            from unnest(to_tsvector('simple'::regconfig, coalesce(p_query, ''))) w) q
      join (select c.token, c.versions from gnomon.search_token_frequency c
            where c.tenant_id = p_tenant_id
            union all
            select d.token, d.versions from gnomon.search_count_delta d
            where d.tenant_id = p_tenant_id and d.token is not null
              and d.written_in = pg_current_xact_id_if_assigned()) c
        on c.token = q.token
      group by q.token
      having sum(c.versions) > 0
    ),
    words as (
      select f.token, ln(1 + (t.versions - f.versions + 0.5) / (f.versions + 0.5)) as idf,
             row_number() over (order by f.versions, f.token) as pos
      from frequency f cross join totals t
    ),
    scored as (
      select p.text_id,
             sum(w.idf * p.tf * 2.2 / (p.tf + 1.2 * (0.25 + 0.75 * p.dl / t.mean))
                 order by w.pos) as score
      from words w
      cross join totals t
      join gnomon.search_token p on p.tenant_id = p_tenant_id and p.token = w.token
      group by p.text_id
    )
    select s.text_id, x.scope, s.score, row_number() over (order by s.score desc, s.text_id)
    from scored s
    join gnomon.search_text x on x.tenant_id = p_tenant_id and x.id = s.text_id
    where x.valid_from <= p_valid_at and x.valid_to > p_valid_at
      and case
            when p_known_at is null then x.recorded_to = 'infinity'
            else x.recorded_from <= p_known_at and x.recorded_to > p_known_at
          end
    order by s.score desc, s.text_id
    limit p_limit
  $$;

grant execute on function gnomon_test.search_full_text_unpruned(uuid, text, timestamptz, timestamptz, integer)
  to gnomon_worker, authenticated;
