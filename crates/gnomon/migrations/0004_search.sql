-- gnomon 0004: Search. The full-text and vector branches, Resolution, the
-- neighbourhood and fusion, Sentences, and the gap listing (ADR-0010,
-- ADR-0013).
--
-- Search texts (#86). A search text is one searchable text: that of a Node
-- Version, an Edge Version, a Summary or a Community, its source.
-- `gnomon.search_text` holds one row for each source, whichever it is, so
-- one set of tables and functions searches all of them:
--
--   the source   one of three foreign keys, and a check requires exactly
--                one. Deleting the source deletes the row. The row's ID is
--                the source's, so a tie in Search goes to the lower ID of the
--                source.
--   `words`      the length of the text in words, zero when it has none.
--   the times    the source's four time columns. The Valid time of a Summary
--                or a Community runs from its `as_of_valid` to infinity
--                (ADR-0015). Closing the source reaches the row's
--                Recorded-time end through the foreign key
--                `(tenant_id, scope, ..., recorded_to)` with ON UPDATE
--                CASCADE. The other three never change.
--   `text_hash`  the hash of the text to embed, or null when there is none.
--   `q`          the bits of that text's vector, null until one is stored.
--
-- `gnomon.search_token` holds one row for each word of each search text, and
-- refers to it.
--
-- The searchable text. Full-text Search matches a Version on what its Kind
-- marks as searchable (ADR-0002): the properties the Kind or an ancestor
-- names, a Node's `name` and `aliases`, and an Edge Version's Sentence once
-- the Pipeline has stored one (ADR-0013). No other property is indexed.
-- String and number values are indexed, inside arrays and objects too, and
-- keys are not. It matches a Summary or a Community on its text. The
-- `simple` text search configuration splits and lower-cases the words, with
-- no stemming and no stop words, so every image splits a text the same way.
-- Postgres keeps at most 256 positions of one word in a text, so a word's
-- count in one text stops at 256.
--
-- The text to embed. The Store defines it, returns it with the gap (see the
-- gaps below) and hashes exactly that text, SHA-256 of its UTF-8 bytes
-- (`gnomon.text_hash`):
--
--   a Node Version         the string and number values of its marked
--                          properties, in mark order, one value on each
--                          line. Values inside arrays and objects count.
--   an Edge Version        its Sentence, and none until it has one.
--   a Summary, Community   its text.
--   a name or Alias        the name (see Resolution below).
--
-- A text that is empty or only white space has no hash, so it is no gap. A
-- Kind cannot change once registered, so `gnomon.search_texts` builds the
-- text again from its source whenever it is asked. It is the one function
-- that does: the trigger hashes what it returns, and the gap listing returns
-- it to the caller.
--
-- The full-text branch. A consumer searches with query text at a valid-at
-- and a known-at instant. The branch returns the Versions, Summaries and
-- Communities whose searchable text matches, ranked by BM25 and filtered by
-- Tenant, Scope and the As-of instants (ADR-0010).
--
-- GIN on `tsvector` cannot serve this under RLS. Its operator `@@` is not
-- leakproof, so it can never be an index condition, and every visible row
-- would be scanned (prototype 5: 253 ms at 200,000 visible rows). Instead the
-- token table holds one row per word of each text. A lookup is an equality
-- on the word, `texteq`, which is leakproof. It runs through a B-tree that
-- leads with the Tenant and the Scope, so the policy's conditions are index
-- conditions too (ADR-0004, ADR-0005). Prototype 5 measured 4.7 ms at
-- 200,000 visible rows. A token row holds the text's length too (`dl`), so
-- scoring reads no other table.
--
-- The plan (#122). Under RLS the planner can misjudge row counts, so the
-- full-text function reads by key rather than by a join it may plan as a
-- scan. Each query word's counts, and then its token rows, are read by one
-- lookup in a lateral subquery with `offset 0`. The scored texts are then
-- taken best first, ID breaking a tie, and each is looked up by its key and
-- checked at the As-of instants, until `p_limit` are visible. Joined to the
-- Versions instead, 49 scored rows that the planner took for 2,868 were
-- hashed against a sequential scan of 111,346 Versions, 90 of 91 ms. The
-- early stop costs most when almost no scored text is visible at the As-of
-- instants, because it then looks up every one: with none visible, a common
-- word took 348 ms at 50,000 visible rows against 9 ms joined, when it
-- looked up Versions (#122), and 217 to 219 ms as it is now (#86). This
-- function, `search_vector`, `resolve_full_text` and `gnomon.search` run
-- with JIT off. At 200,000 visible rows this branch's plan cost made JIT
-- compile it: 218 ms against 3.6 ms without. The vector branch's reason is
-- below.
--
-- The As-of check reads the time columns of the search text row, and not
-- those of its source (#86). It was measured on both images at 50,000
-- visible rows and 200,608 search texts, for 10 results, against a lookup by
-- key in each of the three source tables, and against one of the search text
-- and then of its source. With no text visible, so that every scored text is
-- looked up, a common word took 217 to 219 ms at p50, against 322 to 324 ms
-- and 429 to 439 ms. For results at the current belief a rare word took 0.9
-- to 1.0 ms, against 1.1 to 1.2 ms and 1.2 to 1.3 ms, and a mid word 2.2 ms,
-- against 2.3 to 2.4 ms and 2.4 to 2.5 ms. The most that either of the
-- others gained at p50 was about 2%, for a common word at the current belief
-- on pgvector (76.2 ms against 77.8 ms). All three returned the same results.
--
-- The counts. Each search text is scored as a whole. Its token rows hold
-- each word, how often the word occurs in the text (`tf`), and the text's
-- length in words (`dl`). Closed sources keep their rows, so a past As-of
-- read finds them. The BM25 counts are kept per Scope: how many texts hold
-- each word, and how many texts with at least one word, and how many words,
-- the Scope holds. They count the texts of every source, so one scale covers
-- a Version's score and a Summary's. Search sums them over the caller's
-- allowed Scopes, which RLS selects, so the ranking reveals nothing about a
-- Scope the caller cannot read (ADR-0010). The counts cover every text of
-- those Scopes whatever its time. The As-of instants decide only which are
-- returned.
--
-- Who writes. Four trigger functions keep the search index, one for each job:
-- `gnomon.index_changed_search_texts` writes the search text and token rows,
-- `gnomon.record_search_count_delta` records the count changes,
-- `gnomon.apply_search_count_delta` applies them to the counts at commit, and
-- `gnomon.delete_unused_vector` deletes the full vectors nothing uses. Each is
-- a definer owned by the NOLOGIN `gnomon_definer` (ADR-0009), and none is
-- granted to any role. No caller can execute one or attach it to a table of
-- its own, because both need EXECUTE. Callers hold SELECT on the search tables
-- and no write privilege, so no caller's statement, nor a trigger of a
-- caller's own, can write them. The functions run under the caller's claims
-- and the definer's policies, and write only what their triggering rows give:
--
--   A Version, Summary     its search text, token rows and, for a Version,
--   or Community inserted  name rows, in its Tenant and Scope. One statement
--                          indexes a whole batch.
--   A Sentence stored      its Version's search text and token rows again,
--                          with the Sentence. Those of a Sentence it replaces
--                          are deleted first, with a full vector that only
--                          they used.
--   An Erasure reopening   the Version's rows again (see Erasure).
--   a Version
--   Token rows written     the count changes of their Scopes, kept for the
--   or deleted             transaction in `gnomon.search_count_delta`.
--   Commit                 the transaction's count changes, applied to the
--                          counts in key order, and a count that reaches zero
--                          is deleted, so an erased Scope leaves no count row.
--                          Each full vector that the transaction stored, or
--                          that a row deleted by a foreign key used, is
--                          deleted too when nothing uses it, before or after
--                          the counts (see below).
--
-- A deleted source's search text goes by the foreign key, and its token rows
-- with it. Only the transaction that wrote the source, or an Erasure, can set
-- that off. Every row is written in the write's own transaction, so a source
-- is findable when the write commits, before its embedding exists (ADR-0010).
-- Within the transaction, Search adds the transaction's own count changes to
-- the counts.
--
-- Why the counts change at commit. Every write in a Scope changes the
-- Scope's row, and most change some word's row. A row changed statement by
-- statement stays locked until commit. Two transactions that each write
-- several Nodes of a Scope would then wait on each other's rows, a deadlock.
-- Each transaction instead records its changes in rows of its own, which no
-- other transaction touches. A deferred trigger applies them once at commit,
-- every word's row in key order and then every Scope's row, so two committing
-- transactions take the count rows in one order, and on those rows they wait
-- at most for each other's commit. A check of a full vector at commit can come
-- after the counts change, and its delete can wait for a transaction that has
-- not begun to commit. That can deadlock (see Transactions that overlap).
--
-- The vector branch. The Pipeline stores an embedding of a text after the
-- write commits. A consumer searches with a query embedding at a valid-at and
-- a known-at instant, and gets the nearest Versions, Summaries and
-- Communities at full precision, exactly over the rows the caller can see,
-- for every Tenant and Scope size (ADR-0010).
--
-- No vector index is used. A vector index scan applies Tenant, Scope and
-- As-of only to the rows it returns, so a small Scope inside a large Tenant
-- loses its own rows: prototype 1 measured HNSW recall@10 of 0.13 for a
-- 100-row Tenant in a 1M-row table. Instead, as prototype 5 measured
-- (`prototype/exact-search`, FINDINGS.md):
--
--   `gnomon.embedding`    the full vector, once for each distinct text of a
--                         Scope, keyed by Tenant, Scope and the text's hash,
--                         with PLAIN storage so a re-rank probe reads one
--                         heap page. Every search text and every name of the
--                         Scope with the hash uses it.
--   `search_text_scan`    the bits that `binary_quantize` gives, the hash and
--                         the four time columns of each search text that has
--                         bits, in a covering B-tree on (tenant_id, scope).
--                         The policy's conditions are its index conditions
--                         (ADR-0005), and the As-of conditions are checked on
--                         the index tuples, which are leakproof `timestamptz`
--                         comparisons (ADR-0004).
--
-- Search scans the bit distance over the covering index, keeps the 400
-- nearest, or the limit when it is larger, and re-ranks them at full
-- precision. That is one pool of candidates for every source, so Versions,
-- Summaries and Communities compete for its places. Prototype 5 found
-- recall@10 of 0.99 at 200,000 visible rows with 400, against 0.83 with 200.
-- Under RLS the planner estimates one row for every scan, so it would join
-- the candidates to the full vectors by scanning every visible full vector
-- (660 ms against 96 ms). The re-rank is pinned: each candidate's full vector
-- is read by one primary-key probe in a lateral subquery with `limit 1`,
-- which the planner cannot pull up into an ordinary join. There is no
-- `halfvec`, no HNSW and no partitioning. pgvector 0.7.0 has everything this
-- uses.
--
-- `search_vector` turns sequential and bitmap scans off, so the bit scan
-- reads the covering index. Those settings hold for the functions it calls
-- too. The policies call `gnomon.tenant_id()`, whose lookup of the default
-- Tenant has no index to use. With sequential scans off, its plan cost is so
-- high that JIT compiles it, although the scan does not run when the claims
-- name the Tenant. So `search_vector` sets JIT off as well. Without that, a
-- direct call on pgvector compiled the lookup five times, and at 50,000
-- visible rows took 300 ms at p50 against 43 ms (#86). `gnomon.search`
-- already ran it with JIT off.
--
-- Where pgvector lives. pgvector is in `public` on most hosts and in
-- `extensions` on Supabase. The functions that use it name its types,
-- operators and functions without a schema, under the path this file sets
-- (see pgvector's names below), which each keeps. The read functions run as
-- the caller and the store function as `gnomon_writer`, so 0001 grants those
-- roles USAGE on that schema when they lack it, and fails when the role that
-- applies it cannot grant that.
--
-- The dimension. The vector columns are of type `vector` and the bit
-- columns `bit varying`, untyped by width, and a check holds each to
-- `gnomon.embedding_dimension()`, the one place that states it (see 0001).
-- A vector index such as HNSW needs a typed width, so a future index will
-- be an expression index with a cast.
--
-- One embedding call. The Pipeline calls `gnomon.store_embedding` with a
-- Scope, the hash of a text and its embedding. The full vector is stored once
-- and attached to every search text and name row of the Scope with that hash,
-- closed ones too. When the text has a full vector already, that one stays
-- and the call's is not used. A hash that nothing in the Scope has is
-- refused.
--
-- A write attaches a stored vector too. Each search text and name row takes
-- the bits of its text's vector when it is written, by one lookup by key in
-- its trigger. So a Refinement, a regenerated Summary or another Node with a
-- text the Scope has embedded is no gap. A write and a store of the same text
-- that overlap see nothing of each other, and leave the new row without
-- bits. The gap listing then names the text, and the next call attaches the
-- vector stored.
--
-- Who writes the vectors. `gnomon.store_embedding` is a definer owned by
-- `gnomon_writer` (ADR-0009, #81). The call's Tenant must be the caller's,
-- and its Scope one it may read and write. Callers write no table. The writer
-- role may insert a full vector and update the bits of a search text or a
-- name row, and nothing else: no update of a full vector, and no delete. It
-- passes these checks:
--
--   RLS          the row is in the caller's Tenant and in one of its Scopes
--                that it may write.
--   The trigger  `gnomon.derive_bits` takes a row's bits from the full vector
--                stored for its hash in its own Tenant and Scope, whatever
--                the statement supplied, and refuses an update with none
--                stored.
--   The key      a row with bits has a foreign key to the full vector of its
--                text, which carries the Scope. So no vector of another
--                Scope or Tenant can be attached, and none goes while a row
--                uses it.
--
-- No full vector is left that no row uses. A row that stops using one is
-- always deleted: no row's hash changes, and no bits are cleared. Rows are
-- deleted in two ways.
--
--   by a call   `gnomon.delete_search_texts` deletes the rows of a replaced
--               Sentence's Version, or of what an Erasure removes, and
--               returns the texts whose full vectors they used.
--               `gnomon.delete_unused_embeddings` then deletes each of those
--               that nothing uses. An Erasure calls it once, for all the rows
--               it deletes, and after every Version it keeps is indexed
--               again.
--   by a key    A transaction that replaces a source it wrote itself deletes
--               the source, and its rows by the foreign key (ADR-0008). The
--               full vector cannot go then, because the replacement may have
--               the same text. So `gnomon.delete_unused_vector` looks at it
--               at commit, as it does at each full vector the transaction
--               stored. It reads under the claims set then, so it refuses a
--               commit whose claims no longer show the Scope.
--
-- Transactions that overlap. Two that each delete, by a call, one of the last
-- two rows that use a full vector each see the other's row. So one that finds
-- full vectors in use takes an advisory lock for each, for the rest of its
-- transaction, and then looks again at every one in new statements. The
-- second waits for the first, sees its delete, and deletes the full vector. A
-- full vector that no other row uses takes no lock. A check at commit takes
-- none either: the rows a key deletes are ones the transaction wrote itself,
-- and no other transaction saw them. The second look needs READ COMMITTED.
-- By reading, and not by a test, a transaction at REPEATABLE READ would look
-- with its old snapshot and could leave the full vector, which may come from
-- an erased value. The Store opens every transaction at READ COMMITTED, and
-- every write function and Erasure refuses a higher level with 9GI01 (see
-- `gnomon.require_read_committed` in 0001, ADR-0026, #132).
--
-- The locks come after the Node locks of ADR-0007. A call takes all of its
-- own before it deletes any full vector, in order of Scope and hash. So two
-- calls do not deadlock on these locks alone, and no call waits for one while
-- another waits for a full vector it has deleted. A transaction of several
-- calls can deadlock on them, as it can on the Node locks.
--
-- A write can also take a full vector while another transaction deletes it,
-- in either order. The later of the two waits, and the foreign key then fails
-- it. Each statement that can fail so runs in a block of its own that catches
-- the foreign key's failure and raises the serialization failure, 40001, in
-- its place, with a message that names the vector. The Store treats 40001 as
-- a conflict and runs a single call again, a raw caller's retry loop knows
-- it, and nothing reads the key's name (ADR-0032). Each block costs a
-- subtransaction, on the write path only where the statement runs. These are
-- the inserts of search texts and name rows, the updates of their bits in
-- `gnomon.store_embedding`, and the deletes of a full vector.
--
-- Those waits are in no fixed order, so they can deadlock. These were run on
-- both images, and each deadlocked:
--
--   two Erase Episodes      each replays a text whose full vector the other
--                           deleted.
--   two Sentences replaced  each new Sentence has the text of the other's
--                           old one, on another Edge.
--   a store and an Erasure  `gnomon.store_embedding` gives its bits to a row
--                           a race left without them, and waits for a name
--                           row the Erasure deleted. The Erasure waits to
--                           delete the full vector.
--   a check at commit and   the check comes after its transaction changed the
--   a write                 counts, and waits to delete a full vector the
--                           write has taken. The write commits, and waits for
--                           the counts. The first transaction used the full
--                           vector itself, dropped its other use and replaced
--                           its own, so it made several calls.
--
-- By reading, and not by a test, any transaction that deletes one full vector
-- and takes another can be one of the two. A transaction that takes two can
-- also deadlock with one that deletes the same two, such as the Erasure of a
-- Node. PostgreSQL fails one of the two and rolls it back in full. The Store
-- treats that as a conflict too (#131).
--
-- The keys. The planner may take any index that leads with the Tenant and the
-- Scope for a lookup by those and a hash, when the tables have no statistics.
-- It then reads the whole Scope. So in the search text and name tables, the
-- only index on every row is the primary key, which leads with the ID, and
-- each other index of a hash covers only the rows its lookups want (#86).
--
-- Erasure (ADR-0003). `gnomon.erase_version_text` deletes the search text,
-- token rows and name rows of every Version an Erasure deletes or recomputes,
-- and its Sentence. `gnomon.erase_summaries_and_communities`, which every
-- Erasure that removes a Summary or Community calls, deletes the search text
-- and token rows of those. Both return the texts whose full vectors the rows
-- used. The Erasure passes them all to `gnomon.delete_unused_embeddings`
-- once, which deletes each that nothing else uses. The counts go down
-- at commit. A full vector shared with a surviving row that has its bits
-- stays, and so does one whose text a reopened or replayed Version still has
-- (#191). One that only erased or recomputed text used goes with its rows,
-- and the Pipeline embeds a new recomputed text afterwards. No search row names an
-- Episode, so `gnomon.erase_episode_rows` needs nothing more.
--
-- Erase Episode inserts the Versions it replays, so they are indexed from
-- their recomputed text. A Version it reopens is the one that stood just
-- before the Episode first touched its Node or Edge, so its text owes nothing
-- to the erased Episode. It is indexed again from its text as it stands, with
-- no Sentence, and so is a Version that was current then and that the Episode
-- never closed.
--
-- Erasure deletes these rows as `gnomon_eraser`, in every Scope of the
-- Tenant. Some belong to an erased Edge or Summary of a Scope the caller
-- cannot see (see 0005). It keeps a full vector another row of that Scope
-- still uses, whether or not the caller can see the Scope. The search index
-- trigger then runs as its own owner, `gnomon_definer`, and needs no more
-- than its usual rights for that: it records the count changes of its own
-- transaction in any Scope of the Tenant, and changes the counts only of a
-- Scope whose changes its own transaction recorded. Everything else it reads
-- and writes, it reads and writes in the caller's Scopes, which hold every
-- Version an Erasure inserts or reopens.
--
-- Resolution. The Pipeline or a consumer matches a mention against the Nodes the graph
-- already has (GLOSSARY: Resolution). The call searches the current names
-- and Aliases of the Nodes the caller can see, by full text and by vector,
-- and returns candidate Nodes, ranked, each with the name or Alias it
-- matched. It returns candidates only. It merges nothing and writes no
-- `same_as` or `different_from` Edge (ADR-0012).
--
-- The name table. `gnomon.node_name` holds one row per distinct name and
-- Alias of each Node Version: the text, whether it is an Alias, its hash,
-- and the Version's Valid time and Recorded-time end. A Version's name and an
-- Alias with the same text are one row, the name's. The rows are written in
-- the write's own transaction, so a Node is found by a new name as soon as
-- the write commits, before the Pipeline embeds it (ADR-0010). Closed
-- Versions keep their rows, which the Recorded-time end marks. Resolution
-- reads only the current ones, `recorded_to = 'infinity'`, through partial
-- indexes. "Current" is the Store's current belief: a name a Node had over
-- an earlier Valid time stays current until a Correction, a Retraction or an
-- Erasure replaces it, because a mention in an Episode may use it. A call may
-- also name a valid-at instant, and then matches only the names that held
-- then.
--
-- Who writes. The name rows are derived from a Version's text, so the search
-- index trigger, `gnomon.index_changed_search_texts`, writes them with its
-- search text (ADR-0009). Callers hold SELECT on the table and no write
-- privilege, and the writer role updates only the bits, through
-- `gnomon.store_embedding`. A Version is closed by an update of its
-- Recorded-time end, which reaches its name rows through the foreign key
-- `(tenant_id, scope, version_id, recorded_to)` with ON UPDATE CASCADE, as it
-- reaches its search text. A Version deleted by the transaction that wrote
-- it, or by an Erasure, takes its name rows with it.
--
-- The full-text half reuses the full-text branch's token table, with no
-- token table of its own. Every Node Kind marks its name and Aliases as
-- searchable (see 0002), so the Versions whose token rows hold a word
-- of the mention include every Node whose name or Alias does. Those token
-- rows are read by key, one lookup for each word of the mention, as the
-- full-text branch reads them. Each such Version's current name rows are
-- then read by key, and each name or Alias is scored on its own, by BM25
-- with k1 = 1.2 and b = 0.75. A word's frequency, the number of texts and
-- their mean length are the counts of the caller's allowed Scopes and the
-- transaction's own changes to them, the same counts that
-- `gnomon.search_full_text` uses. Those counts are of whole Version
-- texts, closed ones and Sentences among them, so the scores rank names
-- against each other and are not BM25 over the names alone. The length is
-- that of the name or Alias in words. The token lookup reaches closed
-- Versions and Edge Versions too, and the probe of their name rows drops
-- them, so its cost grows with a word's history in the Scope. That is the
-- price of one token table, against a second one written on every write. The
-- token rows of Summaries and Communities are read too, and the probe drops
-- them in the same way. A word that only another searchable property holds
-- matches no name, so it finds nothing.
-- A Node's best-scoring name is its match.
--
-- The vector half has its own quantized copy, as prototype 5 measured it
-- (`prototype/exact-search`, FINDINGS.md: 54 ms and recall@10 of 0.95 at
-- 200,000 visible rows). Each name row carries the bits that
-- `binary_quantize` gives for the full vector of its text, once one is
-- stored, behind a covering partial index on (tenant_id, scope) of the
-- current rows that have one. The search scans the bit distance over that
-- index, keeps the 400 nearest, and re-ranks them at full precision through
-- one pinned primary-key probe per candidate, as `gnomon.search_vector` does.
-- A Node's nearest name is its match.
--
-- Full vectors. A name is a text of its Scope as a search text's is, with
-- the same hash and the same full vector, and there is no second full-vector
-- table. A Node Version whose only marked value is its name has one text with
-- it, and one vector. `gnomon.store_embedding` gives every name row of the
-- Scope with a text its bits, replaced names too, which Resolution does not
-- read. A name row written later takes its bits from the stored full vector
-- when it is written, so a Version that keeps its name needs no new
-- embedding. A name that is empty or only white space has no row.
--
-- Erasure deletes the name rows with their Version's search text (see
-- above).
--
-- Neighbourhood search and fusion. A consumer runs one Search call, `gnomon.search`, and gets one fused,
-- ranked list of the Versions, Summaries and Communities that match its
-- query at a valid-at and a known-at instant (ADR-0010, GLOSSARY: Search).
-- Every part is an invoker function under RLS (ADR-0009), so everything it counts is a row the caller can see.
--
-- Three branches find candidates:
--
--   vector          the Versions, Summaries and Communities nearest the
--                   query embedding (`gnomon.search_vector`);
--   full text       the Versions, Summaries and Communities whose
--                   searchable text matches the query by BM25
--                   (`gnomon.search_full_text`);
--   neighbourhood   the Edges that join the seed Nodes, and the Nodes at
--                   their other ends, at depth 1 by default and at most 2.
--
-- Each branch hands fusion its best 100, or the call's limit when that is
-- more, as prototype 5 fused 100 from each branch and as Resolution fuses
-- its halves. Reciprocal rank fusion with k = 60 adds
-- `weight / (60 + rank)` for each branch that found a candidate. The fused
-- best 100, or the limit when that is more, then get two more ranked lists,
-- the graph signals:
--
--   mentions        how many Episodes cite the candidate: the Citations of
--                   every Version of a Node or an Edge, or a Summary's or a
--                   Community's own Citations;
--   connectedness   how many Edges join a Node the candidate is about: the
--                   Node of a Node Version or a Summary, either end of an
--                   Edge Version (the Edge itself left out), or any Node a
--                   Community holds.
--
-- A signal ranks the candidates whose count is above zero, most first, and
-- equal counts share a rank. Its weight adds as a branch's does. Both
-- signals are counted at search time over the rows the caller can see at
-- the As-of instants (ADR-0010): stored counters would leak across Scopes
-- and be wrong for a past read. They rank only candidates the branches
-- found, so a hub never enters on popularity alone. Every weight is set per
-- query: the branches' default to 1 and the signals' to 0.5, a lower weight
-- that leaves them on. A branch weighted 0 adds no candidate.
--
-- What is visible at the As-of instants `(v, k)`, where a null `k` reads the
-- current belief. `v` is a finite instant. Search refuses a null valid-at.
-- It refuses `infinity` and `-infinity` with 22023, and so do
-- `gnomon.read_summaries` and `gnomon.read_communities` (#135). No
-- `Timestamp` holds either, so only raw SQL can send them. At `infinity` the
-- rule for a Summary or a Community below would not hold, because its search
-- text's Valid time ends there.
--
--   A Version       its Valid time contains `v` and its Recorded time `k`.
--   A Summary or    its Recorded time contains `k` and `v >= as_of_valid`
--   a Community     (ADR-0015), so a Search at a past valid-at finds none.
--   An Edge         it holds a Version visible at `(v, k)`, and the caller
--                   sees both of its Nodes. The full-text and vector
--                   branches read `gnomon.answerable_text`, which leaves
--                   out the text of an Edge Version whose Nodes the caller
--                   does not both see (ADR-0057).
--   A mention       an Episode the caller sees, recorded at or before `k`,
--                   cited by a Citation recorded at or before `k`, of a
--                   Version whose Valid time contains `v`, or of the
--                   Summary or Community itself. A
--                   retracted Episode counts until its Episode Retraction is
--                   recorded: at a known-at before that it is a mention, and
--                   at or after it, or in a read of the current belief, it
--                   is not. A retracted Episode was found to state what was
--                   never true, so it no longer makes a Node look mentioned.
--                   A past read still sees what was believed then. Erasure
--                   still counts a retracted Episode as another Episode.
--
-- The neighbourhood. The caller names its seed Nodes, or names none and the
-- branch takes the ten Nodes the vector and full-text branches rank best,
-- by reciprocal rank fusion of their Node Versions. From each seed it
-- follows the visible Edges that join it, in either direction, keeping at
-- most 50 per Node: the most-mentioned at the As-of instants, Edge ID
-- breaking a tie, so the same call follows the same Edges. At depth 2 it
-- does the same from each Node it reached that is not a seed, and adds the
-- Edges depth 1 did not follow. Each Edge followed is a candidate through
-- its Version at `(v, k)`, and so is each Node it reached, apart from the
-- seeds, through its Version then. They rank by depth, then by how many
-- seeds or followed Edges reached them, most first, then by ID. A `same_as` or
-- `different_from` Edge is followed as any other Edge (ADR-0012): Search
-- collapses no two Nodes. A seed the caller cannot see expands to nothing.
--
-- Storing a Sentence (ADR-0013), and the gaps `maintain` repairs. The
-- Pipeline writes the Sentence of an Edge Version in its own stage, from the
-- Version as the Store committed it, and stores it with
-- `gnomon.store_sentence`, a definer owned by `gnomon_writer` (ADR-0009). It
-- takes the Edge's lock (ADR-0007), then inserts the row into
-- `gnomon.sentence`, keyed by the Edge Version, or replaces the text of the
-- one stored already. It writes no Version and changes no Recorded time: the
-- Sentence is held outside the Version's values, so a Version stays
-- immutable. A Sentence is stored for any Edge Version the caller sees,
-- closed ones too, since a Search at a past known-at instant reads them.
--
-- Callers write a Sentence only through the function, which may insert one
-- and change its text, and nothing else: no delete, and no change to its
-- Tenant, Scope or Version. RLS keeps it in the caller's Tenant and Scopes,
-- the insert trigger refuses a Version that is not an Edge Version the caller
-- can see, and a check refuses a text with no word.
--
-- Its words. The search index trigger writes the Version's search text and
-- token rows again on the insert or the update, with the Sentence, in the
-- store's own transaction, and its BM25 count changes are applied at commit.
-- So full-text Search finds the Edge Version by its Sentence when the store
-- commits, before any embedding exists (ADR-0010).
--
-- Its embedding. The Sentence is the Edge Version's text to embed. When the
-- Scope has its vector already, the new search text takes it. Otherwise the
-- text is a gap, and the Pipeline calls `gnomon.store_embedding` with its
-- hash. A replaced Sentence's vector must not stay: vector Search would find
-- the Version by a text it no longer has, and no Erasure would ever find a
-- full vector that no row uses (ADR-0003). So the trigger deletes the old
-- search text with its bits, and the full vector unless another row of the
-- Scope still uses it. It touches only rows of the stored Sentence's own
-- Tenant and Scope.
--
-- A Sentence row is not carried to a new Version: it is keyed by the Edge
-- Version, and an Erasure deletes the Sentence of every Edge Version it
-- recomputes. So a Refinement, a Correction, or an
-- Erasure that reopens or replays an Edge Version leaves that Version with
-- no Sentence, and the gap listing below names it. A Refinement changes no
-- Valid time a Sentence states, so the Pipeline stores the same text again,
-- and the new Version's search text takes its full vector (ADR-0013).
--
-- The gaps (`gnomon.list_gaps`). `maintain` finds what is missing in one
-- Scope and repairs it. The listing is an invoker under RLS, so it reads only
-- the rows the caller sees, and names one Scope of the caller's. The kinds,
-- in the order they are listed:
--
--   sentence    An Edge Version, open or closed, with no Sentence. A Search
--               at a past known-at instant reaches closed Versions, so they
--               are repaired too.
--   embedding   A text of the Scope with no bits, listed once however many
--               rows have it, with its hash and the text itself. It is the
--               text to embed of a search text, open or closed, or a current
--               name or Alias. Resolution reads only current names, so a
--               replaced name is not a gap. An Edge Version with no Sentence
--               has no text to embed, so it is listed for its Sentence only.
--   summary     A Node of the Scope that has a current Version and no
--               current Summary in the Scope. "Current" means an open
--               Recorded time (ADR-0015). A Node with no current Version,
--               bare or retracted, has nothing to summarise.
--   community   A closed Community of the Scope that lost its replacement:
--               no Community of the Scope opened at the instant it closed,
--               and no current Community of the Scope holds any of its
--               Nodes. A Community that `gnomon.end_community` closed is
--               skipped, because it ended on purpose (ADR-0022).
--
-- Why a Community that lost its replacement is a gap. A Community's text is
-- its Summary. `gnomon.write_community` closes the Communities it replaces
-- and adds the new one in one transaction, at one instant,
-- so a closed Community always has a Community that opened when it closed,
-- unless an Erasure deleted every Community that transaction wrote for
-- citing an erased Episode (ADR-0003). The closed row's Nodes then have no
-- current Community, and the Pipeline regenerates one from the Episodes that
-- remain. A row whose replacement stands, closed or open, is ordinary
-- history, whatever Nodes the replacement holds, so a write that regroups
-- Nodes leaves no gap. Nor is a row listed whose Nodes a current Community
-- holds again. Two limits follow. An Erasure that removed every row of a
-- Community leaves nothing to list. And where one transaction replaced
-- several Communities and an Erasure deleted only some of the new ones, the
-- old rows still have a replacement that stands and are not listed.
--
-- A gap with a failure record (`gnomon.record_gap_failure`) is not listed: its
-- last attempt failed for a reason a retry cannot change, and a run of
-- `maintain` that listed it would pay for the same refusal again (#39). The
-- record goes when the gap is repaired, when its Version, Node or Community
-- is deleted, when the last text of its hash leaves the Scope, or when
-- `gnomon.reset_gap_failures` deletes it.
--
-- Paging. The order is fixed: by kind as above, then by ID, or for a missing
-- embedding by hash in byte order. A page holds at most the limit, and the
-- next page starts after the last gap's key, the page token: its kind and its
-- ID, or, for a missing embedding, its kind and its hash. The key of a gap
-- never changes while it is listed, so a gap that is there on every call is
-- listed exactly once however the set changes between pages, and a gap added
-- behind the token is listed on the next pass. The same set lists the same
-- way on every call. The text of each missing embedding on a page is read by
-- key from one of the rows that have it.

-- pgvector's names. The SQL in this file names pgvector's types, functions
-- and operators without a schema, so the file sets `search_path` to
-- `pg_catalog, <pgvector's schema>, pg_temp` for its own statements, and
-- each function that uses pgvector keeps that path with `set search_path
-- from current`. No caller's path can then change what a name means, as
-- long as no untrusted role may CREATE in pgvector's schema. Moving the
-- extension to another schema later breaks those functions. The runner's
-- own path is saved first and restored at the end of the file, because a
-- runner may apply several files in one session or one transaction.
do $$
begin
  perform pg_catalog.set_config('gnomon.saved_search_path',
                                pg_catalog.current_setting('search_path'), false);
  perform pg_catalog.set_config('search_path', (
    select pg_catalog.format('pg_catalog, %I, pg_temp', n.nspname)
    from pg_catalog.pg_extension e
    join pg_catalog.pg_namespace n on n.oid = e.extnamespace
    where e.extname = 'vector'), false);
end
$$;

-- The Kind marks of `p_kind` in a Tenant: a root Kind's, a reserved Kind's,
-- or a registered Kind's, flattened with its ancestors'.
create function gnomon.kind_search(p_tenant_id uuid, p_kind text)
  returns text[]
  language sql stable security invoker set search_path = pg_catalog, pg_temp
  as $$
    select coalesce(
      (select r.search from gnomon.root_kinds() r where r.name = p_kind),
      (select r.search from gnomon.reserved_kinds() r where r.name = p_kind),
      (select k.search from gnomon.kind k where k.tenant_id = p_tenant_id and k.name = p_kind),
      '{}')
  $$;

-- The hash of a text to embed, as search texts, name rows and full vectors
-- hold it: SHA-256 of its UTF-8 bytes, in hex.
create function gnomon.text_hash(p_text text) returns text
  language sql immutable parallel safe security invoker set search_path = pg_catalog, pg_temp
  as $$
    select pg_catalog.encode(pg_catalog.sha256(pg_catalog.convert_to(p_text, 'UTF8')), 'hex')
  $$;

-- The search texts of these sources as they stand now. `p_source` says what
-- `p_ids` are: 'version', 'summary' or 'community'. Each has its source's
-- Tenant, Scope and time columns, the words full-text Search matches, and
-- the text to embed, which is null when it is empty or only white space (see
-- the header). The trigger hashes that text and the gap listing returns it,
-- so the hash is always of the text a caller gets.
create function gnomon.search_texts(p_tenant_id uuid, p_source text, p_ids uuid[])
  returns table (
    tenant_id uuid,
    scope text,
    version_id uuid,
    summary_id uuid,
    community_id uuid,
    valid_from timestamptz,
    valid_to timestamptz,
    recorded_from timestamptz,
    recorded_to timestamptz,
    words tsvector,
    embed_text text
  )
  language sql stable security invoker set search_path = pg_catalog, pg_temp
  as $$
    select x.tenant_id, x.scope, x.version_id, x.summary_id, x.community_id,
           x.valid_from, x.valid_to, x.recorded_from, x.recorded_to, x.words,
           case when x.embed_text ~ '[^[:space:]]' then x.embed_text end
    from (
      select v.tenant_id, v.scope, v.id as version_id, null::uuid as summary_id,
             null::uuid as community_id,
             v.valid_from, v.valid_to, v.recorded_from, v.recorded_to,
             pg_catalog.jsonb_to_tsvector(
               'simple'::pg_catalog.regconfig,
               coalesce((select pg_catalog.jsonb_agg(v.props -> m.mark order by m.ord)
                         from unnest(k.marks) with ordinality m(mark, ord)
                         where v.props ? m.mark), '[]'::jsonb),
               '["string", "numeric"]'::jsonb)
             || case when v.edge_id is not null and 'sentence' = any(k.marks)
                     then pg_catalog.to_tsvector('simple'::pg_catalog.regconfig,
                                                 coalesce(s.sentence, ''))
                     else ''::pg_catalog.tsvector end as words,
             -- An Edge Version's Sentence, or a Node Version's marked values.
             -- `strict` keeps the path from returning an array's elements
             -- twice.
             case when v.edge_id is not null then s.sentence
                  else (select pg_catalog.string_agg(u.value #>> '{}', E'\n'
                                                     order by m.ord, u.ord)
                        from unnest(k.marks) with ordinality m(mark, ord)
                        cross join lateral pg_catalog.jsonb_path_query(
                          v.props -> m.mark,
                          'strict $.** ? (@.type() == "string" || @.type() == "number")')
                          with ordinality u(value, ord)) end as embed_text
      from gnomon.version v
      -- The Version's Node or Edge, and its Sentence, each by its key in a
      -- lateral subquery with `offset 0`: plain joins let the planner, on
      -- tables with no statistics, read every Node and every Edge of the
      -- Scope for 3 Versions (#224).
      left join lateral (
        select x.kind from gnomon.node x
        where x.tenant_id = v.tenant_id and x.id = v.node_id
        offset 0
      ) n on true
      left join lateral (
        select x.kind from gnomon.edge x
        where x.tenant_id = v.tenant_id and x.id = v.edge_id
        offset 0
      ) e on true
      left join lateral (
        select x.sentence from gnomon.sentence x
        where x.tenant_id = v.tenant_id and x.scope = v.scope and x.version_id = v.id
        offset 0
      ) s on true
      cross join lateral (
        select gnomon.kind_search(v.tenant_id, coalesce(n.kind, e.kind)) as marks
        offset 0
      ) k
      where p_source = 'version' and v.tenant_id = p_tenant_id and v.id = any(p_ids)
      union all
      select y.tenant_id, y.scope, null, y.id, null,
             y.as_of_valid, 'infinity', y.recorded_from, y.recorded_to,
             pg_catalog.to_tsvector('simple'::pg_catalog.regconfig, y.content), y.content
      from gnomon.summary y
      where p_source = 'summary' and y.tenant_id = p_tenant_id and y.id = any(p_ids)
      union all
      select c.tenant_id, c.scope, null, null, c.id,
             c.as_of_valid, 'infinity', c.recorded_from, c.recorded_to,
             pg_catalog.to_tsvector('simple'::pg_catalog.regconfig, c.content), c.content
      from gnomon.community c
      where p_source = 'community' and c.tenant_id = p_tenant_id and c.id = any(p_ids)
      offset 0
    ) x
  $$;

-- Writes the search text rows, token rows and, for Versions, name rows of
-- these sources, which the search index trigger calls. A source that has its
-- search text already is skipped, or, with `p_replace`, written again. The
-- texts are read in order of their IDs, for speed alone. At 50,000 texts of
-- 41 words on average, on both images, the count trigger, which sorts the
-- token rows by text, took 2.2 to 2.3 s with this order and 3.8 to 3.9 s
-- without it. Inserting the token rows was faster too, but their primary key
-- was larger (#86, ADR-0010).
create function gnomon.index_search_text(
  p_tenant_id uuid,
  p_source text,
  p_ids uuid[],
  p_replace boolean
)
  returns void
  language plpgsql volatile security invoker set search_path = pg_catalog, pg_temp
  as $$
  begin
    if p_replace then
      perform gnomon.delete_unused_embeddings(
        p_tenant_id, gnomon.delete_search_texts(p_tenant_id, p_ids));
    end if;
    if p_source = 'version' then
      perform gnomon.index_node_names(p_tenant_id, p_ids);
    end if;
    if not p_replace then
      p_ids := array(
        select i.id from unnest(p_ids) i(id)
        left join lateral (
          select true as indexed from gnomon.search_text t
          where t.tenant_id = p_tenant_id and t.id = i.id
          offset 0
        ) t on true
        where t.indexed is null);
    end if;
    -- A search text that takes a full vector another transaction deletes
    -- fails on its key (see the header). Its keys to its source do not fail
    -- here: the source is this transaction's own row, or a Version whose
    -- Sentence row this transaction holds.
    begin
      with texts as materialized (
        select x.*,
               (select coalesce(pg_catalog.sum(pg_catalog.cardinality(u.positions)), 0)::integer
                from pg_catalog.unnest(x.words) u) as length
        from gnomon.search_texts(p_tenant_id, p_source, p_ids) x
        order by coalesce(x.version_id, x.summary_id, x.community_id)
      ),
      written as (
        insert into gnomon.search_text (tenant_id, scope, version_id, summary_id, community_id,
                                        words, text_hash,
                                        valid_from, valid_to, recorded_from, recorded_to,
                                        source_elsewhere, target_elsewhere)
          select x.tenant_id, x.scope, x.version_id, x.summary_id, x.community_id,
                 x.length, gnomon.text_hash(x.embed_text),
                 x.valid_from, x.valid_to, x.recorded_from, x.recorded_to,
                 f.source_elsewhere, f.target_elsewhere
          from texts x
          -- An Edge Version's Nodes that are not in its Scope. The writer
          -- reads the Edge's Scope, so a Node it does not find there is
          -- elsewhere, whether or not it could read it there.
          left join lateral (
            select case when not exists (select from gnomon.node n
                                         where n.tenant_id = e.tenant_id and n.id = e.source_id
                                           and n.scope = e.scope)
                        then e.source_id end as source_elsewhere,
                   case when not exists (select from gnomon.node n
                                         where n.tenant_id = e.tenant_id and n.id = e.target_id
                                           and n.scope = e.scope)
                        then e.target_id end as target_elsewhere
            from gnomon.version v
              join gnomon.edge e on e.tenant_id = v.tenant_id and e.id = v.edge_id
            where v.tenant_id = x.tenant_id and v.id = x.version_id
            offset 0
          ) f on true
      )
      insert into gnomon.search_token (tenant_id, scope, token, text_id, tf, dl)
        select x.tenant_id, x.scope, w.lexeme,
               coalesce(x.version_id, x.summary_id, x.community_id),
               pg_catalog.cardinality(w.positions), x.length
        from texts x
        cross join lateral pg_catalog.unnest(x.words) w;
    exception when foreign_key_violation then
      -- The error does not say which vector, so the message names each text
      -- of these sources that has none stored now. The deleted one is among
      -- them. A source with no text to embed has a null hash, which the
      -- list leaves out.
      raise exception using errcode = 'serialization_failure',
        message = pg_catalog.format(
          'another transaction deleted a full vector that this write took, and committed '
          'first; run the transaction again. It is the vector of one of these texts, which '
          'have none stored now: %s',
          (select pg_catalog.string_agg(
                    distinct gnomon.text_hash(x.embed_text) || ' in Scope ' || x.scope, ', ')
           from gnomon.search_texts(p_tenant_id, p_source, p_ids) x
           where not exists (select from gnomon.embedding e
                             where e.tenant_id = x.tenant_id and e.scope = x.scope
                               and e.text_hash = gnomon.text_hash(x.embed_text))));
    end;
  end
  $$;

-- A text of a Scope, by its hash: one full vector, where one is stored.
create type gnomon.scoped_hash as (scope text, text_hash text);

-- The key of the advisory lock of a text's full vector (see the header).
create function gnomon.embedding_lock_key(p_tenant_id uuid, p_scope text, p_text_hash text)
  returns bigint
  language sql immutable parallel safe security invoker set search_path = pg_catalog, pg_temp
  as $$
    select pg_catalog.hashtextextended(
      p_tenant_id::text || '/' || p_text_hash || '/' || p_scope, 1)
  $$;

-- Whether a search text or a name row uses the full vector of a text. Each
-- lookup has its whole key as constants. As one statement that joins several
-- texts, with no statistics, the planner read every full vector of the Scope
-- for each call, or the Scope's search texts. The embeddings of the
-- 50,000-row data set of number words then took 112 seconds to load on
-- pgvector and did not finish on Supabase. By key, with the keys 0001 gives,
-- they took 38 and 40 seconds. Both used the first test loader after #86.
-- With that loader, the embeddings of the other data sets still took longer
-- than before #86, mostly because of its own statements (ADR-0010). It is
-- volatile, so it sees what has committed since the statement that calls it
-- began.
create function gnomon.embedding_in_use(p_tenant_id uuid, p_scope text, p_text_hash text)
  returns boolean
  language plpgsql volatile security invoker set search_path = pg_catalog, pg_temp
  as $$
  begin
    return exists (select from gnomon.search_text t
                   where t.tenant_id = p_tenant_id and t.scope = p_scope
                     and t.embedded_hash = p_text_hash)
        or exists (select from gnomon.node_name n
                   where n.tenant_id = p_tenant_id and n.scope = p_scope
                     and n.embedded_hash = p_text_hash);
  end
  $$;

-- Deletes the full vectors of these texts that nothing uses, after their rows
-- are deleted. First, in order of Scope and hash, each that still looks used
-- is locked (see the header). Only then is any deleted, so this never waits
-- for one of these locks while another transaction waits for a full vector it
-- has deleted. A full vector that had no use at first, and has one now, was
-- taken meanwhile. Its lock would come out of order, so the call fails and
-- can run again.
create function gnomon.delete_unused_embeddings(
  p_tenant_id uuid,
  p_texts gnomon.scoped_hash[]
)
  returns void
  language plpgsql volatile security invoker set search_path = pg_catalog, pg_temp
  as $$
  declare
    d record;
    v_texts gnomon.scoped_hash[];
    v_locked boolean[] := '{}';
  begin
    -- The order's collation must not reach the values. A value with a
    -- collation of its own cannot use the index of a column without one.
    v_texts := array(
      select (x.scope, x.text_hash)::gnomon.scoped_hash from unnest(p_texts) x
      group by x.scope, x.text_hash
      order by x.scope collate "C", x.text_hash collate "C");
    for d in select x.scope, x.text_hash from unnest(v_texts) with ordinality x(scope, text_hash, i)
             order by x.i loop
      if gnomon.embedding_in_use(p_tenant_id, d.scope, d.text_hash) then
        perform pg_catalog.pg_advisory_xact_lock(
          gnomon.embedding_lock_key(p_tenant_id, d.scope, d.text_hash));
        v_locked := v_locked || true;
      else
        v_locked := v_locked || false;
      end if;
    end loop;
    for d in select x.scope, x.text_hash, x.locked
             from unnest(v_texts, v_locked) with ordinality x(scope, text_hash, locked, i)
             order by x.i loop
      if not gnomon.embedding_in_use(p_tenant_id, d.scope, d.text_hash) then
        -- Another transaction may have taken it since that look, and the
        -- delete then fails on the key (see the header).
        begin
          delete from gnomon.embedding e
            where e.tenant_id = p_tenant_id and e.scope = d.scope and e.text_hash = d.text_hash;
        exception when foreign_key_violation then
          raise exception using errcode = 'serialization_failure',
            message = pg_catalog.format(
              'another transaction took the full vector of the text %s in Scope %s while this '
              'one deleted its last use, and committed first; run it again',
              d.text_hash, d.scope);
        end;
      elsif not d.locked then
        raise exception using errcode = 'serialization_failure',
          message = 'another transaction took an embedding while this one deleted its last '
            'use; run it again';
      end if;
    end loop;
  end
  $$;

-- Deletes the token rows, search text rows and name rows of these sources,
-- and returns the texts whose full vectors they used. Whoever calls it passes
-- those to `gnomon.delete_unused_embeddings`, an Erasure once for all it
-- deletes. The search index trigger calls it as `gnomon_definer` when a
-- Sentence replaces another, and Erasure as `gnomon_eraser`, each under its
-- own policies. The hashes come from the rows as they are deleted, so a
-- vector another transaction attached just before is found too.
create function gnomon.delete_search_texts(p_tenant_id uuid, p_ids uuid[])
  returns gnomon.scoped_hash[]
  language plpgsql volatile security invoker set search_path = pg_catalog, pg_temp
  as $$
  declare
    v_texts gnomon.scoped_hash[];
  begin
    -- The token rows go in one statement, and not one search text at a time
    -- by the foreign key.
    delete from gnomon.search_token k
      where k.tenant_id = p_tenant_id and k.text_id = any(p_ids);
    with texts as (
      delete from gnomon.search_text t
        where t.tenant_id = p_tenant_id and t.id = any(p_ids)
        returning t.scope, t.embedded_hash
    ),
    names as (
      delete from gnomon.node_name n
        where n.tenant_id = p_tenant_id and n.version_id = any(p_ids)
        returning n.scope, n.embedded_hash
    )
    select coalesce(pg_catalog.array_agg((x.scope, x.embedded_hash)::gnomon.scoped_hash), '{}')
      into v_texts
      from (select * from texts union select * from names) x
      where x.embedded_hash is not null;
    return v_texts;
  end
  $$;

-- The vector cleanup. A deferred row trigger of `embedding`, `search_text` and
-- `node_name` (see the header).
create function gnomon.delete_unused_vector() returns trigger
  language plpgsql security definer set search_path = pg_catalog, pg_temp
  as $$
  declare
    d record;
  begin
    -- At commit: a full vector the transaction stored, or one that a row it
    -- deleted used, deleted when nothing uses it (see the header). The
    -- trigger reads what uses it under the caller's claims, so it refuses a
    -- commit whose claims no longer show the Scope rather than keep the
    -- vector unchecked.
    if tg_op = 'DELETE' then
      d := old;
    else
      d := new;
    end if;
    if d.tenant_id is distinct from gnomon.tenant_id()
       or not coalesce(d.scope = any(gnomon.allowed_scopes()), false) then
      raise exception using errcode = 'insufficient_privilege',
        message = 'a transaction that stored an embedding, or deleted a row that used one, '
          'commits under the claims of a caller who can see its Scope, and these claims do '
          'not show it';
    end if;
    if not gnomon.embedding_in_use(d.tenant_id, d.scope, d.text_hash) then
      -- As in `gnomon.delete_unused_embeddings`. No test makes it fail:
      -- no schedule was found in which another transaction takes the
      -- vector while this commit finds it unused.
      begin
        delete from gnomon.embedding e
          where e.tenant_id = d.tenant_id and e.scope = d.scope and e.text_hash = d.text_hash;
      exception when foreign_key_violation then
        raise exception using errcode = 'serialization_failure',
          message = pg_catalog.format(
            'another transaction took the full vector of the text %s in Scope %s while this '
            'one deleted its last use, and committed first; run it again',
            d.text_hash, d.scope);
      end;
    end if;
    return null;
  end
  $$;

-- The check of a commit-time cleanup (ADR-0056). The count apply,
-- `gnomon.forget_gap_failure` and (0005) `gnomon.request_maintain_after_erasure`
-- run as a definer or as the eraser at commit and read their rows under the
-- claims set then. A caller can change those claims after its write (#75).
-- Where the Tenant claim is no longer the Tenant of the row that fired the
-- trigger, row security hides every row the function needs, and it would
-- find nothing and let the commit succeed with its work undone. So each
-- passes the Tenant of its row, and the transaction rolls back when they
-- differ. A claim that binds no Tenant hides the rows too, so it is refused
-- as well, as the vector cleanup refuses it. That holds for a delete by hand,
-- as the schema owner, in a multi-tenant deployment. A change of the Scope
-- claim alone does not refuse: the policies these three run under do not test
-- Scope. The vector cleanup keeps its own,
-- stricter rule, because it must see the Scope of a full vector to check it.
--
-- It reads no table, so it is an invoker, and only the two roles that own a
-- cleanup execute it.
create function gnomon.refuse_changed_tenant(p_cleanup text, p_tenant_id uuid) returns void
  language plpgsql stable security invoker set search_path = pg_catalog, pg_temp
  as $$
  begin
    if p_tenant_id is distinct from gnomon.tenant_id() then
      raise exception using errcode = 'insufficient_privilege',
        message = pg_catalog.format(
          'a transaction whose Tenant claim at commit is not the Tenant of the rows it changed '
          'cannot commit, because %s, which runs at commit, would see none of those rows',
          p_cleanup);
    end if;
  end
  $$;

-- The count apply. A deferred row trigger of `search_count_delta`. It refuses
-- a commit whose Tenant claim is not the Tenant of the row that fired it
-- (`gnomon.refuse_changed_tenant`).
create function gnomon.apply_search_count_delta() returns trigger
  language plpgsql security definer set search_path = pg_catalog, pg_temp
  as $$
  declare
    d record;
  begin
    perform gnomon.refuse_changed_tenant('the count apply', new.tenant_id);
    -- At commit: the transaction's changes to the counts of the Tenant that
    -- fired it, one row at a time, every word's row in key order and then
    -- every Scope's row. Each statement reaches one row by its key. A change
    -- that empties a row deletes it. Then the changes go.
    --
    -- A change that removes texts locks its row first. Otherwise, where it
    -- takes every text this transaction can see, the update would skip the
    -- row without waiting for a transaction that is adding one, and the
    -- delete would then take that text's counts.
    for d in
      select x.* from gnomon.search_count_delta x
      where x.tenant_id = new.tenant_id and x.written_in = new.written_in
      order by x.token is null, x.scope, x.token
    loop
      if d.token is not null and d.versions > 0 then
        insert into gnomon.search_token_frequency as f (tenant_id, scope, token, versions)
          values (d.tenant_id, d.scope, d.token, d.versions)
          on conflict (tenant_id, scope, token)
            do update set versions = f.versions + excluded.versions;
      elsif d.token is not null and d.versions < 0 then
        perform from gnomon.search_token_frequency f
          where f.tenant_id = d.tenant_id and f.scope = d.scope and f.token = d.token
          for update;
        update gnomon.search_token_frequency f set versions = f.versions + d.versions
          where f.tenant_id = d.tenant_id and f.scope = d.scope and f.token = d.token
            and f.versions + d.versions > 0;
        if not found then
          delete from gnomon.search_token_frequency f
            where f.tenant_id = d.tenant_id and f.scope = d.scope and f.token = d.token;
        end if;
      elsif d.token is null and (d.versions <> 0 or d.words <> 0) then
        -- A Scope's net change can add texts while it adds no word or
        -- removes words. The row's check refuses such a change as a
        -- proposed row, even where the insert would only update. So the
        -- row is updated first, and inserted only where there is none,
        -- when the change is all the Scope holds. If another transaction
        -- inserts it meanwhile, the insert adds to that row.
        if d.versions < 0 then
          perform from gnomon.search_scope_length l
            where l.tenant_id = d.tenant_id and l.scope = d.scope
            for update;
        end if;
        update gnomon.search_scope_length l
          set versions = l.versions + d.versions, words = l.words + d.words
          where l.tenant_id = d.tenant_id and l.scope = d.scope
            and l.versions + d.versions > 0;
        if not found and d.versions > 0 then
          insert into gnomon.search_scope_length as l (tenant_id, scope, versions, words)
            values (d.tenant_id, d.scope, d.versions, d.words)
            on conflict (tenant_id, scope)
              do update set versions = l.versions + excluded.versions,
                            words = l.words + excluded.words;
        elsif not found then
          delete from gnomon.search_scope_length l
            where l.tenant_id = d.tenant_id and l.scope = d.scope;
        end if;
      end if;
    end loop;
    delete from gnomon.search_count_delta x
      where x.tenant_id = new.tenant_id and x.written_in = new.written_in;
    return null;
  end
  $$;

-- The record of count changes. A statement trigger of `search_token`.
create function gnomon.record_search_count_delta() returns trigger
  language plpgsql security definer set search_path = pg_catalog, pg_temp
  as $$
  declare
    v_sign bigint;
  begin
    -- Token rows written or deleted: the changes to their Scopes' counts.
    -- A text's rows are always written and deleted together.
    v_sign := case when tg_op = 'INSERT' then 1 else -1 end;
    insert into gnomon.search_count_delta as x (tenant_id, scope, token, versions, words)
      select c.tenant_id, c.scope, c.token, v_sign * pg_catalog.count(*), 0
      from changed c group by c.tenant_id, c.scope, c.token
      union all
      select c.tenant_id, c.scope, null, v_sign * pg_catalog.count(distinct c.text_id),
             v_sign * pg_catalog.sum(c.tf)
      from changed c group by c.tenant_id, c.scope
      on conflict (tenant_id, written_in, scope, token)
        do update set versions = x.versions + excluded.versions,
                      words = x.words + excluded.words;
    return null;
  end
  $$;

-- The index of search texts. A statement trigger of `version`, `sentence`,
-- `summary` and `community`.
create function gnomon.index_changed_search_texts() returns trigger
  language plpgsql security definer set search_path = pg_catalog, pg_temp
  as $$
  declare
    t uuid;
    v_source text;
    v_ids uuid[];
  begin
    -- A Version, Summary or Community inserted, a Sentence stored, or a
    -- Version an Erasure reopened: its search text. The function reads the
    -- source under the caller's claims, so it refuses one they do not let it
    -- see rather than index nothing.
    for t in select distinct c.tenant_id from changed c loop
      if tg_table_name = 'sentence' then
        v_source := 'version';
        v_ids := array(select c.version_id from changed c where c.tenant_id = t);
      else
        v_source := tg_table_name;
        v_ids := array(select c.id from changed c where c.tenant_id = t);
      end if;
      perform gnomon.index_search_text(t, v_source, v_ids, tg_table_name = 'sentence');
      if exists (select from unnest(v_ids) x(id)
                 left join lateral (
                   select true as indexed from gnomon.search_text y
                   where y.tenant_id = t and y.id = x.id
                   offset 0
                 ) s on true
                 where s.indexed is null) then
        raise exception using errcode = 'insufficient_privilege',
          message = pg_catalog.format(
            'a %s is indexed for Search under the claims of a caller who can see it, and '
            'these claims do not show it', pg_catalog.initcap(v_source));
      end if;
    end loop;
    return null;
  end
  $$;

create trigger version_index_search_text after insert on gnomon.version
  referencing new table as changed
  for each statement execute function gnomon.index_changed_search_texts();

-- Only an Erasure leaves a Version without its search text:
-- `gnomon.erase_version_text` deleted that of a Version it then reopens. A
-- caller's update closes a Version, whose search text stays.
create trigger version_reindex_search_text after update on gnomon.version
  referencing new table as changed
  for each statement when (gnomon.running_as_eraser())
  execute function gnomon.index_changed_search_texts();

create trigger sentence_index_search_text_insert after insert on gnomon.sentence
  referencing new table as changed
  for each statement execute function gnomon.index_changed_search_texts();

create trigger sentence_index_search_text_update after update on gnomon.sentence
  referencing new table as changed
  for each statement execute function gnomon.index_changed_search_texts();

create trigger summary_index_search_text after insert on gnomon.summary
  referencing new table as changed
  for each statement execute function gnomon.index_changed_search_texts();

create trigger community_index_search_text after insert on gnomon.community
  referencing new table as changed
  for each statement execute function gnomon.index_changed_search_texts();

create trigger search_token_count_inserted after insert on gnomon.search_token
  referencing new table as changed
  for each statement execute function gnomon.record_search_count_delta();

create trigger search_token_count_deleted after delete on gnomon.search_token
  referencing old table as changed
  for each statement execute function gnomon.record_search_count_delta();

-- Once per Scope a transaction changed, at commit. The first firing applies
-- every change of the transaction in its Tenant, and the rest find none left.
create constraint trigger search_count_delta_apply after insert on gnomon.search_count_delta
  deferrable initially deferred
  for each row when (new.token is null)
  execute function gnomon.apply_search_count_delta();

-- Once per full vector a transaction stored, at commit.
create constraint trigger embedding_unused after insert on gnomon.embedding
  deferrable initially deferred
  for each row execute function gnomon.delete_unused_vector();

-- Once per row with bits that a foreign key deleted, at commit. A write that
-- replaces a source of its own transaction deletes the source's rows so. The
-- foreign key deletes as the table's owner. `gnomon_definer` and
-- `gnomon_eraser` delete rows only in `gnomon.delete_search_texts`, which
-- checks their full vectors itself, an Erasure's in every Scope (0005).
create constraint trigger search_text_unused after delete on gnomon.search_text
  deferrable initially deferred
  for each row
  when (old.q is not null and current_user not in ('gnomon_definer', 'gnomon_eraser'))
  execute function gnomon.delete_unused_vector();

create constraint trigger node_name_unused after delete on gnomon.node_name
  deferrable initially deferred
  for each row
  when (old.q is not null and current_user not in ('gnomon_definer', 'gnomon_eraser'))
  execute function gnomon.delete_unused_vector();

-- Whether the caller sees a Node: a read of the Node under its policy. The
-- view calls it only for an Edge Version with a Node elsewhere. It is a
-- function, not a sub-select in the view, because a sub-select over a table
-- with a policy carries the policy's own sub-selects, and a scan that holds
-- one cannot run in parallel workers. Its cost is declared as 1 because most
-- rows never call it, and a larger cost made the planner avoid the covering
-- index and the parallel scan.
create function gnomon.sees_node(p_tenant_id uuid, p_node_id uuid)
  returns boolean
  language sql stable parallel safe security invoker cost 1
  set search_path = pg_catalog, pg_temp
  as $$
    select exists (
      select from gnomon.node n
      where n.tenant_id = p_tenant_id and n.id = p_node_id
    )
  $$;

-- The search texts Search may answer the caller with: every one the caller
-- sees, except an Edge Version's when the caller cannot see both of its
-- Edge's Nodes (ADR-0057). Row-level security allows such a text, whose
-- Edge is in a Scope the caller reads, so the branches read candidates from
-- this view and apply the rule before their limits. It runs as its caller.
--
-- A caller who sees a text sees every Node of its Scope, so only a Node
-- elsewhere is looked up, and most texts cost nothing here. Looking up the
-- Version, the Edge and both Nodes of every candidate instead took fused
-- Search from 89 ms to 287 ms at p95 at 50,000 visible rows.
create view gnomon.answerable_text with (security_invoker = true) as
  select t.tenant_id, t.scope, t.id, t.version_id, t.summary_id, t.community_id,
         t.text_hash, t.q, t.valid_from, t.valid_to, t.recorded_from, t.recorded_to
  from gnomon.search_text t
  where (t.source_elsewhere is null
         or gnomon.sees_node(t.tenant_id, t.source_elsewhere))
    and (t.target_elsewhere is null
         or gnomon.sees_node(t.tenant_id, t.target_elsewhere));

-- The full-text branch of Search: the Versions, Summaries and Communities
-- whose search text holds a word of `p_query`, As-of the valid-at and
-- known-at instants (a null known-at reads the current belief), best first,
-- at most `p_limit`, each with its rank.
--
-- BM25 with k1 = 1.2 and b = 0.75. The number of search texts, their mean
-- length and each word's frequency are the sums of the counts of the
-- caller's allowed Scopes, which RLS selects, with the changes the caller's
-- own transaction has recorded. So one scale covers all three sources. The
-- words are taken rarest first, the word breaking a tie, and a text's score
-- adds its words' parts in that order, so every path below gives a text the
-- same score to the last bit.
--
-- Max-score (#87). A word's part is below its idf times k1 + 1, its bound.
-- The rarest words are scored first, from their token rows read by key. The
-- best `c_pool` times `p_limit` of their texts visible at the As-of instants,
-- by score so far, get the parts of the other words, by one lookup by key of
-- each token row, and the `p_limit`-th best of their scores is the
-- threshold. It comes from texts visible at the As-of instants, so it is at
-- most the `p_limit`-th best score of the result. When it is above the sum
-- of the other words' bounds, no text that holds only other words can be in
-- the result, so their token rows are not read. The other scored texts get
-- the other words one at a time, rarest first, by one lookup by key each,
-- and a text whose score so far plus the bounds of the words still to come
-- is below the threshold is dropped. Otherwise the next rarest word is
-- scored too. The result is BM25's, in IDs, scores and order.
--
-- The cutoff (#87). Before the token rows of another word are read, and
-- before each round of lookups, the branch counts what it would have read:
-- each word's frequency is its number of token rows, and each lookup is
-- one. When that is more than `c_most_rows`, M, each word in more than
-- `c_common_share`, X, of the texts is left out, or every word but the
-- rarest when all are. "The texts" are those the stored counts give: every
-- search text of the caller's allowed Scopes, at every time, with the
-- caller's own transaction's changes, the same counts BM25 uses. When the
-- words kept are the ones scored already, their scores so far are the
-- result's; otherwise the words kept are scored by max-score with no limit
-- on what they read. A query of one word is always scored whole. The result
-- does not say whether a word was left out. The cutoff never applies to
-- Resolution (`gnomon.resolve_full_text`).
--
-- The values, measured on pgvector over the performance suite's data set
-- with realistic word frequencies, 60 natural-language questions at each
-- size, recall@10 against unpruned BM25 at a limit of 10 (#87, ADR-0010):
-- - M = 12,000. At 200,000 visible rows it gave a recall@10 of 0.962 and
--   49 ms at p95 at a limit of 10, and 74 ms at the limit of 100 that
--   `gnomon.search` asks for. 10,000 gave 0.912 and 51 ms at 100, and
--   20,000 gave 1.0 and 97 ms. At 50,000 rows 12,000 gave 1.0, and 32 ms
--   at 100. A lower M trades recall for time: below 10,000 recall fell
--   under 0.9.
-- - X = 0.1. In those questions the common words are in 25% or more of the
--   texts and the others in 1.5% or fewer, so any X between gave the same
--   results; 0.1 leaves out a word in more than one text in ten.
-- - `c_pool` = 4. It cut the lookups of the slowest question at 200,000
--   rows from 79 ms to 61 ms at a limit of 100, and a pool of 10 saved
--   6 ms more at the cost of more lookups for every question.
create function gnomon.search_full_text(
  p_tenant_id uuid,
  p_query text,
  p_valid_at timestamptz,
  p_known_at timestamptz,
  p_limit integer
)
  returns table (
    kind text,
    id uuid,
    node_id uuid,
    edge_id uuid,
    scope text,
    score double precision,
    rank bigint
  )
  language plpgsql stable security invoker set search_path = pg_catalog, pg_temp set jit = off
  as $$
  declare
    -- M and X of ADR-0010 (#87), set by measurement: see the comment above.
    c_most_rows constant float8 := 12000;
    c_common_share constant float8 := 0.1;
    -- The best texts by score so far that get their whole score, as many
    -- as this times the limit, so the threshold is the limit-th best of them.
    c_pool constant integer := 4;
    v_texts float8;
    v_mean float8;
    -- The query words that occur in the allowed Scopes, rarest first, each
    -- with its frequency (its token rows) and its idf.
    v_tokens text[];
    v_rows float8[];
    v_idf float8[];
    v_n integer;
    v_cut boolean := false;
    -- Max-score scores words 1 to `v_j` from their token rows, and the
    -- texts below hold the scores of words 1 to `v_scored`.
    v_j integer;
    v_scored integer;
    v_read float8;
    v_bound float8;
    -- The texts that hold one of those words, by score so far, best first.
    c_ids uuid[];
    c_scopes text[];
    c_dls integer[];
    c_partials float8[];
    -- The best `c_pool` times `p_limit` of them that are visible, with
    -- their whole scores, the place in `c_ids` of the last, and the
    -- threshold.
    t_ids uuid[];
    t_scopes text[];
    t_versions uuid[];
    t_summaries uuid[];
    t_scores float8[];
    v_last bigint;
    v_threshold float8;
    -- The other texts that could still reach it, with their scores so far.
    r_ids uuid[];
    r_scopes text[];
    r_dls integer[];
    r_scores float8[];
    -- The texts to rank: an ID, a score, and the search text's columns when
    -- the As-of instants are already checked.
    f_ids uuid[];
    f_scores float8[];
    f_scopes text[];
    f_versions uuid[];
    f_summaries uuid[];
    -- The words the cutoff keeps.
    k_tokens text[];
    k_rows float8[];
    k_idf float8[];
  begin
    if p_limit is null or p_limit < 1 then
      raise exception using errcode = 'invalid_parameter_value',
        message = format('a Search returns at least one candidate, not %s', p_limit);
    end if;
    if p_valid_at is null then
      raise exception using errcode = 'invalid_parameter_value',
        message = 'a Search needs a valid-at instant';
    end if;
    if not pg_catalog.isfinite(p_valid_at) then
      raise exception using errcode = 'invalid_parameter_value',
        message = pg_catalog.format('a Search needs a finite valid-at instant, not %s', p_valid_at);
    end if;

    -- The counts, each read once by key. The changes a caller can see are
    -- its own transaction's, whose ID is part of their key.
    select t.versions, t.words / t.versions
    into v_texts, v_mean
    from (
      select pg_catalog.sum(x.versions)::float8 as versions,
             pg_catalog.sum(x.words)::float8 as words
      from (
        select s.versions, s.words from gnomon.search_scope_length s
        where s.tenant_id = p_tenant_id
        union all
        select d.versions, d.words from gnomon.search_count_delta d
        where d.tenant_id = p_tenant_id and d.token is null
          and d.written_in = pg_catalog.pg_current_xact_id_if_assigned()
      ) x
    ) t;
    select pg_catalog.array_agg(w.token order by w.versions, w.token),
           pg_catalog.array_agg(w.versions order by w.versions, w.token),
           pg_catalog.array_agg(pg_catalog.ln(1 + (v_texts - w.versions + 0.5) / (w.versions + 0.5))
                                order by w.versions, w.token)
    into v_tokens, v_rows, v_idf
    from (
      select q.token, f.versions
      from (
        select distinct x.lexeme as token
        from pg_catalog.unnest(pg_catalog.to_tsvector(
               'simple'::pg_catalog.regconfig, coalesce(p_query, ''))) x
      ) q
      cross join lateral (
        select pg_catalog.sum(x.versions)::float8 as versions
        from (
          select c.versions from gnomon.search_token_frequency c
          where c.tenant_id = p_tenant_id and c.token = q.token
          union all
          select d.versions from gnomon.search_count_delta d
          where d.tenant_id = p_tenant_id and d.token = q.token
            and d.written_in = pg_catalog.pg_current_xact_id_if_assigned()
        ) x
        offset 0
      ) f
      where f.versions > 0
    ) w;
    v_n := coalesce(pg_catalog.cardinality(v_tokens), 0);
    if v_n = 0 then
      return;
    end if;

    <<plan>>
    loop
      v_j := 1;
      <<grow>>
      loop
        select pg_catalog.sum(r) into v_read from pg_catalog.unnest(v_rows[1:v_j]) r;
        exit grow when not v_cut and v_read > c_most_rows;
        -- Every word is scored from its token rows, below.
        exit plan when v_j = v_n;

        select pg_catalog.sum(u.idf) * 2.2 into v_bound
        from pg_catalog.unnest(v_idf[v_j + 1:v_n]) u(idf);
        -- Words 1 to `v_j`, from their token rows read by key.
        select pg_catalog.array_agg(c.text_id order by c.partial desc, c.text_id),
               pg_catalog.array_agg(c.scope order by c.partial desc, c.text_id),
               pg_catalog.array_agg(c.dl order by c.partial desc, c.text_id),
               pg_catalog.array_agg(c.partial order by c.partial desc, c.text_id)
        into c_ids, c_scopes, c_dls, c_partials
        from (
          select p.text_id, p.scope, p.dl,
                 pg_catalog.sum(e.idf * p.tf * 2.2
                   / (p.tf + 1.2 * (0.25 + 0.75 * p.dl / v_mean)) order by e.pos) as partial
          from rows from (pg_catalog.unnest(v_tokens[1:v_j]), pg_catalog.unnest(v_idf[1:v_j]))
                 with ordinality e(token, idf, pos)
          cross join lateral (
            select x.text_id, x.scope, x.tf, x.dl from gnomon.search_token x
            where x.tenant_id = p_tenant_id and x.token = e.token
            offset 0
          ) p
          group by p.text_id, p.scope, p.dl
        ) c;
        v_scored := v_j;

        -- With fewer texts than the limit there is no threshold.
        if pg_catalog.cardinality(c_ids) >= p_limit then
          -- The best `c_pool` times `p_limit` visible at the As-of instants,
          -- by score so far, each looked up by key, and then the parts of the other
          -- words, by one lookup by key of each token row. The parts are
          -- added in word order after the score so far, so the sum is the
          -- one a text gets from all its words at once.
          select pg_catalog.array_agg(t.text_id order by t.ord),
                 pg_catalog.array_agg(t.vscope order by t.ord),
                 pg_catalog.array_agg(t.version_id order by t.ord),
                 pg_catalog.array_agg(t.summary_id order by t.ord),
                 pg_catalog.array_agg(t.score order by t.ord),
                 pg_catalog.max(t.ord),
                 (pg_catalog.array_agg(t.score order by t.score desc))[p_limit]
          into t_ids, t_scopes, t_versions, t_summaries, t_scores, v_last, v_threshold
          from (
            select c.ord, c.text_id, v.vscope, v.version_id, v.summary_id, f.score
            from rows from (pg_catalog.unnest(c_ids), pg_catalog.unnest(c_dls),
                            pg_catalog.unnest(c_partials))
                   with ordinality c(text_id, dl, partial, ord)
            cross join lateral (
              select x.scope as vscope, x.version_id, x.summary_id
              from gnomon.answerable_text x
              where x.tenant_id = p_tenant_id and x.id = c.text_id
                and x.valid_from <= p_valid_at and x.valid_to > p_valid_at
                and case
                      when p_known_at is null then x.recorded_to = 'infinity'
                      else x.recorded_from <= p_known_at and x.recorded_to > p_known_at
                    end
              offset 0
            ) v
            -- After the As-of check: the scope is the visible row's.
            cross join lateral (
              select pg_catalog.sum(y.part order by y.pos) as score
              from (
                select 0::bigint as pos, c.partial as part
                union all
                select n.pos, n.idf * x.tf * 2.2 / (x.tf + 1.2 * (0.25 + 0.75 * c.dl / v_mean))
                from rows from (pg_catalog.unnest(v_tokens[v_j + 1:v_n]),
                                pg_catalog.unnest(v_idf[v_j + 1:v_n]))
                       with ordinality n(token, idf, pos)
                cross join lateral (
                  select x.tf from gnomon.search_token x
                  where x.tenant_id = p_tenant_id and x.scope = v.vscope and x.token = n.token
                    and x.text_id = c.text_id
                  offset 0
                ) x
              ) y
            ) f
            order by c.ord
            limit p_limit * c_pool
          ) t;

          -- Strictly above, so a text that holds only other words scores
          -- below the threshold and cannot tie with it.
          if v_threshold > v_bound then
            v_read := v_read + pg_catalog.cardinality(t_ids) * (v_n - v_j);
            -- The other texts that could still reach the threshold. Those
            -- before the last place were not visible.
            select pg_catalog.array_agg(c.text_id order by c.ord),
                   pg_catalog.array_agg(c.scope order by c.ord),
                   pg_catalog.array_agg(c.dl order by c.ord),
                   pg_catalog.array_agg(c.partial order by c.ord)
            into r_ids, r_scopes, r_dls, r_scores
            from rows from (pg_catalog.unnest(c_ids), pg_catalog.unnest(c_scopes),
                            pg_catalog.unnest(c_dls), pg_catalog.unnest(c_partials))
                   with ordinality c(text_id, scope, dl, partial, ord)
            where c.ord > v_last and c.partial + v_bound >= v_threshold;
            -- The other words one at a time, in word order: each text gets
            -- the word's part by one lookup by key, and a text that can no
            -- longer reach the threshold with the words after it is dropped.
            for i in v_j + 1 .. v_n loop
              exit when coalesce(pg_catalog.cardinality(r_ids), 0) = 0;
              -- One lookup for each text left.
              exit grow when not v_cut
                and v_read + pg_catalog.cardinality(r_ids) > c_most_rows;
              v_read := v_read + pg_catalog.cardinality(r_ids);
              select coalesce(pg_catalog.sum(u.idf), 0) * 2.2 into v_bound
              from pg_catalog.unnest(v_idf[i + 1:v_n]) u(idf);
              select pg_catalog.array_agg(c.text_id), pg_catalog.array_agg(c.scope),
                     pg_catalog.array_agg(c.dl), pg_catalog.array_agg(c.score)
              into r_ids, r_scopes, r_dls, r_scores
              from (
                select c.text_id, c.scope, c.dl,
                       case when x.tf is null then c.score
                            else c.score + v_idf[i] * x.tf * 2.2
                                   / (x.tf + 1.2 * (0.25 + 0.75 * c.dl / v_mean))
                       end as score
                from rows from (pg_catalog.unnest(r_ids), pg_catalog.unnest(r_scopes),
                                pg_catalog.unnest(r_dls), pg_catalog.unnest(r_scores))
                       c(text_id, scope, dl, score)
                left join lateral (
                  select x.tf from gnomon.search_token x
                  where x.tenant_id = p_tenant_id and x.scope = c.scope and x.token = v_tokens[i]
                    and x.text_id = c.text_id
                  offset 0
                ) x on true
              ) c
              where c.score + v_bound >= v_threshold;
            end loop;
            -- The best are visible already, and the others are checked below.
            f_ids := t_ids || coalesce(r_ids, '{}');
            f_scores := t_scores || coalesce(r_scores, '{}');
            f_scopes := t_scopes;
            f_versions := t_versions;
            f_summaries := t_summaries;
            exit plan;
          end if;
        end if;
        v_j := v_j + 1;
      end loop;

      -- The cutoff: keep the words in at most `c_common_share` of the
      -- texts, or the rarest when there is none, and score them with no
      -- limit on the rows.
      k_tokens := '{}';
      k_rows := '{}';
      k_idf := '{}';
      for i in 1 .. v_n loop
        if v_rows[i] <= c_common_share * v_texts then
          k_tokens := k_tokens || v_tokens[i];
          k_rows := k_rows || v_rows[i];
          k_idf := k_idf || v_idf[i];
        end if;
      end loop;
      if pg_catalog.cardinality(k_tokens) = 0 then
        k_tokens := v_tokens[1:1];
        k_rows := v_rows[1:1];
        k_idf := v_idf[1:1];
      end if;
      v_cut := true;
      if k_tokens = v_tokens[1:v_scored] then
        -- The words kept are the ones scored already, in the same order.
        f_ids := c_ids;
        f_scores := c_partials;
        exit plan;
      end if;
      v_tokens := k_tokens;
      v_rows := k_rows;
      v_idf := k_idf;
      v_n := pg_catalog.cardinality(v_tokens);
    end loop;

    if f_ids is null and v_n = 1 then
      -- One word: every text that holds it, scored in one statement and
      -- checked best first, as before #87.
      with scored as materialized (
        select p.text_id,
               v_idf[1] * p.tf * 2.2 / (p.tf + 1.2 * (0.25 + 0.75 * p.dl / v_mean)) as score
        from gnomon.search_token p
        where p.tenant_id = p_tenant_id and p.token = v_tokens[1]
      ),
      visible as materialized (
        select s.text_id, s.score, v.vscope, v.version_id, v.summary_id
        from (select o.text_id, o.score from scored o order by o.score desc, o.text_id) s
        cross join lateral (
          select x.scope as vscope, x.version_id, x.summary_id
          from gnomon.answerable_text x
          where x.tenant_id = p_tenant_id and x.id = s.text_id
            and x.valid_from <= p_valid_at and x.valid_to > p_valid_at
            and case
                  when p_known_at is null then x.recorded_to = 'infinity'
                  else x.recorded_from <= p_known_at and x.recorded_to > p_known_at
                end
          offset 0
        ) v
        order by s.score desc, s.text_id
        limit p_limit
      )
      select pg_catalog.array_agg(r.text_id), pg_catalog.array_agg(r.score),
             pg_catalog.array_agg(r.vscope), pg_catalog.array_agg(r.version_id),
             pg_catalog.array_agg(r.summary_id)
      into f_ids, f_scores, f_scopes, f_versions, f_summaries
      from visible r;
    elsif f_ids is null then
      -- Every word, from its token rows read by key, with no threshold.
      select pg_catalog.array_agg(c.text_id), pg_catalog.array_agg(c.score)
      into f_ids, f_scores
      from (
        select p.text_id,
               pg_catalog.sum(e.idf * p.tf * 2.2
                 / (p.tf + 1.2 * (0.25 + 0.75 * p.dl / v_mean)) order by e.pos) as score
        from rows from (pg_catalog.unnest(v_tokens), pg_catalog.unnest(v_idf))
               with ordinality e(token, idf, pos)
        cross join lateral (
          select x.text_id, x.tf, x.dl from gnomon.search_token x
          where x.tenant_id = p_tenant_id and x.token = e.token
          offset 0
        ) p
        group by p.text_id
      ) c;
    end if;

    -- The texts to rank, best first, each not yet checked looked up by key
    -- and checked at the As-of instants, until `p_limit` are visible, and
    -- then the Node or Edge of each, from its source, by key. `unnest` pads
    -- the search text's columns with nulls after the texts already checked.
    return query
      with visible as materialized (
        select s.text_id, s.score,
               coalesce(s.vscope, v.vscope) as vscope,
               coalesce(s.version_id, v.version_id) as version_id,
               coalesce(s.summary_id, v.summary_id) as summary_id
        from (
          select u.text_id, u.score, u.vscope, u.version_id, u.summary_id
          from rows from (pg_catalog.unnest(f_ids), pg_catalog.unnest(f_scores),
                          pg_catalog.unnest(coalesce(f_scopes, '{}')),
                          pg_catalog.unnest(coalesce(f_versions, '{}')),
                          pg_catalog.unnest(coalesce(f_summaries, '{}')))
                 u(text_id, score, vscope, version_id, summary_id)
          order by u.score desc, u.text_id
        ) s
        left join lateral (
          select x.scope as vscope, x.version_id, x.summary_id
          from gnomon.answerable_text x
          where s.vscope is null
            and x.tenant_id = p_tenant_id and x.id = s.text_id
            and x.valid_from <= p_valid_at and x.valid_to > p_valid_at
            and case
                  when p_known_at is null then x.recorded_to = 'infinity'
                  else x.recorded_from <= p_known_at and x.recorded_to > p_known_at
                end
          offset 0
        ) v on true
        where s.vscope is not null or v.vscope is not null
        order by s.score desc, s.text_id
        limit p_limit
      )
      select case when r.version_id is not null then 'version'
                  when r.summary_id is not null then 'summary'
                  else 'community' end,
             r.text_id, coalesce(v.node_id, y.node_id), v.edge_id, r.vscope, r.score,
             pg_catalog.row_number() over (order by r.score desc, r.text_id)
      from visible r
      left join lateral (
        select x.node_id, x.edge_id from gnomon.version x
        where x.tenant_id = p_tenant_id and x.id = r.version_id
        offset 0
      ) v on true
      left join lateral (
        select x.node_id from gnomon.summary x
        where x.tenant_id = p_tenant_id and x.id = r.summary_id
        offset 0
      ) y on true
      order by r.score desc, r.text_id;
  end
  $$;

-- A query or stored embedding as a vector of the embedding dimension. It
-- refuses one of another length, one with a null, NaN or infinite element,
-- and one of length zero, which has no cosine distance.
create function gnomon.embedding_vector(p_embedding real[])
  returns vector
  language plpgsql immutable security invoker set search_path from current
  as $fn$
  begin
    if p_embedding is null or pg_catalog.array_ndims(p_embedding) is distinct from 1
       or pg_catalog.cardinality(p_embedding) <> gnomon.embedding_dimension() then
      raise exception using errcode = 'invalid_parameter_value',
        message = pg_catalog.format('an embedding has %s dimensions, not %s',
                                    gnomon.embedding_dimension(),
                                    coalesce(pg_catalog.cardinality(p_embedding), 0));
    end if;
    if exists (select from pg_catalog.unnest(p_embedding) x
               where x is null or x = 'NaN'::real or x in ('Infinity'::real, '-Infinity'::real)) then
      raise exception using errcode = 'invalid_parameter_value',
        message = 'an embedding holds only finite numbers';
    end if;
    if not exists (select from pg_catalog.unnest(p_embedding) x where x <> 0) then
      raise exception using errcode = 'invalid_parameter_value',
        message = 'an embedding of length zero has no direction';
    end if;
    return p_embedding::vector;
  end
  $fn$;

-- The bits of a search text or a name row, from the stored full vector of
-- its text in its Scope, by one lookup by key, whatever the statement
-- supplied. A row written with no full vector stored has none. An update of
-- its bits with none stored is refused: `gnomon.store_embedding` stores the
-- vector or finds it stored first, so another transaction has deleted it
-- since, and the call can run again. It runs as whoever writes the row.
create function gnomon.derive_bits() returns trigger
  language plpgsql security invoker set search_path from current
  as $fn$
  begin
    new.q := (select binary_quantize(e.embedding)
              from gnomon.embedding e
              where e.tenant_id = new.tenant_id and e.scope = new.scope
                and e.text_hash = new.text_hash);
    if new.q is null and tg_op = 'UPDATE' then
      raise exception using errcode = 'serialization_failure',
        message = pg_catalog.format('no embedding of the text %s is stored in Scope %s',
                                    new.text_hash, new.scope);
    end if;
    return new;
  end
  $fn$;

create trigger search_text_derive_bits before insert or update of q on gnomon.search_text
  for each row execute function gnomon.derive_bits();

create trigger node_name_derive_bits before insert or update of q on gnomon.node_name
  for each row execute function gnomon.derive_bits();

-- Stores the embedding of the text whose hash is `p_text_hash` in Scope
-- `p_scope`, and attaches it to every search text and name row of the Scope
-- with that hash, closed ones too. When a full vector of the text is stored
-- already, it stays, `p_embedding` is not used, and any row without its bits
-- gets them. A hash that no search text and no name row of the Scope has is
-- refused. It runs as `gnomon_writer`, under its policies (ADR-0009).
create function gnomon.store_embedding(
  p_tenant_id uuid,
  p_scope text,
  p_text_hash text,
  p_embedding real[]
)
  returns void
  language plpgsql volatile security definer set search_path from current
  as $fn$
  declare
    v_vector vector;
  begin
    perform gnomon.require_read_committed();
    v_vector := gnomon.embedding_vector(p_embedding);
    perform gnomon.check_write_scope(p_tenant_id, p_scope);
    perform gnomon.lock_scopes(p_tenant_id, array[p_scope]);
    if not exists (select from gnomon.search_text t
                   where t.tenant_id = p_tenant_id and t.scope = p_scope
                     and t.text_hash = p_text_hash and t.q is null)
       and not exists (select from gnomon.search_text t
                       where t.tenant_id = p_tenant_id and t.scope = p_scope
                         and t.embedded_hash = p_text_hash)
       and not exists (select from gnomon.node_name n
                       where n.tenant_id = p_tenant_id and n.scope = p_scope
                         and n.text_hash = p_text_hash and n.q is null)
       and not exists (select from gnomon.node_name n
                       where n.tenant_id = p_tenant_id and n.scope = p_scope
                         and n.embedded_hash = p_text_hash) then
      raise exception using errcode = '9GW01',
        message = pg_catalog.format('no text of Scope %s has the hash %s', p_scope, p_text_hash);
    end if;
    insert into gnomon.embedding (tenant_id, scope, text_hash, embedding)
      values (p_tenant_id, p_scope, p_text_hash, v_vector)
      on conflict (tenant_id, scope, text_hash) do nothing;
    -- The trigger sets the bits from the stored full vector. Another
    -- transaction may delete it before they are written, and their key
    -- then fails (see the header).
    begin
      update gnomon.search_text t set q = null
        where t.tenant_id = p_tenant_id and t.scope = p_scope and t.text_hash = p_text_hash
          and t.q is null;
      update gnomon.node_name n set q = null
        where n.tenant_id = p_tenant_id and n.scope = p_scope and n.text_hash = p_text_hash
          and n.q is null;
    exception when foreign_key_violation then
      raise exception using errcode = 'serialization_failure',
        message = pg_catalog.format(
          'another transaction deleted the full vector of the text %s in Scope %s while this '
          'one gave it to a row, and committed first; run the transaction again',
          p_text_hash, p_scope);
    end;
    -- The gap is repaired, so a failure recorded for it ends (#39).
    delete from gnomon.gap_failure f
      where f.tenant_id = p_tenant_id and f.scope = p_scope and f.text_hash = p_text_hash;
  end
  $fn$;

-- The vector branch of Search: the Versions, Summaries and Communities
-- nearest `p_query` by cosine distance at full precision, As-of the valid-at
-- and known-at instants (a null known-at reads the current belief), nearest
-- first, at most `p_limit`, each with its rank. A null `p_query` finds
-- nothing. Ties go to the lower ID. One pool of candidates covers all three
-- sources. See the header for the plan. It runs with sequential and bitmap
-- scans off, so the bit scan reads the covering index and not the wider
-- table, and with JIT off, because those settings reach the helper functions
-- it calls too.
create function gnomon.search_vector(
  p_tenant_id uuid,
  p_query real[],
  p_valid_at timestamptz,
  p_known_at timestamptz,
  p_limit integer
)
  returns table (
    kind text,
    id uuid,
    node_id uuid,
    edge_id uuid,
    scope text,
    distance double precision,
    rank bigint
  )
  language plpgsql stable security invoker set search_path from current
  set enable_seqscan = off set enable_bitmapscan = off set jit = off
  as $fn$
  declare
    v_query vector;
    v_bits bit varying;
  begin
    if p_limit is null or p_limit < 1 then
      raise exception using errcode = 'invalid_parameter_value',
        message = pg_catalog.format('a Search returns at least one candidate, not %s', p_limit);
    end if;
    if p_valid_at is null then
      raise exception using errcode = 'invalid_parameter_value',
        message = 'a Search needs a valid-at instant';
    end if;
    if not pg_catalog.isfinite(p_valid_at) then
      raise exception using errcode = 'invalid_parameter_value',
        message = pg_catalog.format('a Search needs a finite valid-at instant, not %s', p_valid_at);
    end if;
    if p_query is null then
      return;
    end if;
    v_query := gnomon.embedding_vector(p_query);
    v_bits := binary_quantize(v_query);
    return query
      with candidates as materialized (
        select t.id as tid, t.scope as tscope, t.text_hash as thash
        from gnomon.answerable_text t
        where t.tenant_id = p_tenant_id and t.q is not null
          and t.valid_from <= p_valid_at and p_valid_at < t.valid_to
          and case
                when p_known_at is null then t.recorded_to = 'infinity'
                else t.recorded_from <= p_known_at and p_known_at < t.recorded_to
              end
        order by t.q <~> v_bits, t.id
        limit greatest(400, p_limit)
      ),
      reranked as materialized (
        select c.tid, c.tscope, (f.embedding <=> v_query)::double precision as dist
        from candidates c
        -- The pin: one primary-key probe per candidate (see the header).
        cross join lateral (
          select e.embedding from gnomon.embedding e
          where e.tenant_id = p_tenant_id and e.scope = c.tscope and e.text_hash = c.thash
          limit 1
        ) f
        order by 3, c.tid
        limit p_limit
      )
      -- Then what each is, and its Node or Edge from its source, by key.
      select case when s.version_id is not null then 'version'
                  when s.summary_id is not null then 'summary'
                  else 'community' end,
             r.tid, coalesce(v.node_id, y.node_id), v.edge_id, r.tscope, r.dist,
             pg_catalog.row_number() over (order by r.dist, r.tid)
      from reranked r
      cross join lateral (
        select x.version_id, x.summary_id from gnomon.search_text x
        where x.tenant_id = p_tenant_id and x.scope = r.tscope and x.id = r.tid
        offset 0
      ) s
      left join lateral (
        select x.node_id, x.edge_id from gnomon.version x
        where x.tenant_id = p_tenant_id and x.id = s.version_id
        offset 0
      ) v on true
      left join lateral (
        select x.node_id from gnomon.summary x
        where x.tenant_id = p_tenant_id and x.id = s.summary_id
        offset 0
      ) y on true
      order by r.dist, r.tid;
  end
  $fn$;

-- The name rows of these Versions, from their text as it stands now: the
-- `name` and each of the `aliases` of each Node Version, once per distinct
-- text, the name before an Alias with the same text. A name that is empty
-- or only white space has no row.
create function gnomon.node_names(p_tenant_id uuid, p_versions uuid[])
  returns table (
    tenant_id uuid,
    scope text,
    version_id uuid,
    node_id uuid,
    text_hash text,
    name text,
    alias boolean,
    valid_from timestamptz,
    valid_to timestamptz,
    recorded_to timestamptz
  )
  language sql stable security invoker set search_path = pg_catalog, pg_temp
  as $$
    select distinct on (v.id, h.text_hash)
           v.tenant_id, v.scope, v.id, v.node_id, h.text_hash, x.name, x.alias,
           v.valid_from, v.valid_to, v.recorded_to
    from gnomon.version v
    cross join lateral (
      select v.props ->> 'name' as name, false as alias
      where pg_catalog.jsonb_typeof(v.props -> 'name') = 'string'
      union all
      select a.name, true
      from pg_catalog.jsonb_array_elements_text(
             case when pg_catalog.jsonb_typeof(v.props -> 'aliases') = 'array'
                  then v.props -> 'aliases' else '[]'::jsonb end) a(name)
    ) x
    cross join lateral (select gnomon.text_hash(x.name) as text_hash) h
    where v.tenant_id = p_tenant_id and v.id = any(p_versions) and v.node_id is not null
      and x.name ~ '[^[:space:]]'
    order by v.id, h.text_hash, x.alias
  $$;

-- Writes the name rows of these Versions that have none. A name row that
-- takes a full vector another transaction deletes fails on its key (see the
-- header), and its key to its Version does not fail here, since the Version
-- is this transaction's own row.
create function gnomon.index_node_names(p_tenant_id uuid, p_versions uuid[])
  returns void
  language plpgsql volatile security invoker set search_path = pg_catalog, pg_temp
  as $$
  begin
    insert into gnomon.node_name (tenant_id, scope, version_id, node_id, text_hash, name, alias,
                                  valid_from, valid_to, recorded_to)
      select * from gnomon.node_names(p_tenant_id, p_versions)
      on conflict (tenant_id, scope, version_id, text_hash) do nothing;
  exception when foreign_key_violation then
    -- As in `gnomon.index_search_text`.
    raise exception using errcode = 'serialization_failure',
      message = pg_catalog.format(
        'another transaction deleted a full vector that this write took, and committed '
        'first; run the transaction again. It is the vector of one of these names, which '
        'have none stored now: %s',
        (select pg_catalog.string_agg(distinct n.text_hash || ' in Scope ' || n.scope, ', ')
         from gnomon.node_names(p_tenant_id, p_versions) n
         where not exists (select from gnomon.embedding e
                           where e.tenant_id = n.tenant_id and e.scope = n.scope
                             and e.text_hash = n.text_hash)));
  end
  $$;

-- The full-text half of Resolution: the Nodes whose current names and
-- Aliases hold a word of `p_mention`, each with its best-scoring one, best
-- first, at most `p_limit`. A null `p_valid_at` matches the names of every
-- Valid time. Ties go to the lower Node ID.
create function gnomon.resolve_full_text(
  p_tenant_id uuid,
  p_mention text,
  p_valid_at timestamptz,
  p_limit integer
)
  returns table (
    node_id uuid,
    scope text,
    version_id uuid,
    name text,
    alias boolean,
    score double precision,
    rank bigint
  )
  language sql stable security invoker set search_path = pg_catalog, pg_temp set jit = off
  as $$
    with query as materialized (
      select distinct w.lexeme as token
      from pg_catalog.unnest(pg_catalog.to_tsvector(
             'simple'::pg_catalog.regconfig, coalesce(p_mention, ''))) w
    ),
    totals as materialized (
      select pg_catalog.sum(x.versions)::float8 as versions,
             pg_catalog.sum(x.words)::float8 as words
      from (
        select s.versions, s.words from gnomon.search_scope_length s
        where s.tenant_id = p_tenant_id
        union all
        select d.versions, d.words from gnomon.search_count_delta d
        where d.tenant_id = p_tenant_id and d.token is null
          and d.written_in = pg_catalog.pg_current_xact_id_if_assigned()
      ) x
    ),
    idf as materialized (
      select q.token,
             pg_catalog.ln(1 + (t.versions - f.versions + 0.5) / (f.versions + 0.5)) as idf
      from query q
      cross join totals t
      cross join lateral (
        select pg_catalog.sum(x.versions)::float8 as versions
        from (
          select c.versions from gnomon.search_token_frequency c
          where c.tenant_id = p_tenant_id and c.token = q.token
          union all
          select d.versions from gnomon.search_count_delta d
          where d.tenant_id = p_tenant_id and d.token = q.token
            and d.written_in = pg_catalog.pg_current_xact_id_if_assigned()
        ) x
        offset 0
      ) f
      where f.versions > 0
    ),
    -- The search texts that hold a word of the mention.
    hits as materialized (
      select distinct p.scope, p.text_id
      from idf i
      cross join lateral (
        select x.scope, x.text_id from gnomon.search_token x
        where x.tenant_id = p_tenant_id and x.token = i.token
        offset 0
      ) p
    ),
    -- The current names and Aliases of those that are of Node Versions, read
    -- by key. `offset 0` keeps the
    -- planner from turning the probe into a join that scans every name row
    -- (ADR-0010: under RLS it estimates one row for every scan).
    names as materialized (
      select n.node_id, n.scope, n.version_id, n.name, n.alias, n.words
      from hits h
      cross join lateral (
        select x.node_id, x.scope, x.version_id, x.name, x.alias,
               pg_catalog.to_tsvector('simple'::pg_catalog.regconfig, x.name) as words
        from gnomon.node_name x
        where x.tenant_id = p_tenant_id and x.scope = h.scope and x.version_id = h.text_id
          and x.recorded_to = 'infinity'
          and (p_valid_at is null or (x.valid_from <= p_valid_at and p_valid_at < x.valid_to))
        offset 0
      ) n
    ),
    scored as (
      select n.node_id, n.scope, n.version_id, n.name, n.alias,
             pg_catalog.sum(i.idf * pg_catalog.cardinality(w.positions) * 2.2
               / (pg_catalog.cardinality(w.positions)
                  + 1.2 * (0.25 + 0.75 * l.words / (t.words / t.versions)))) as score
      from names n
      cross join lateral (
        select pg_catalog.sum(pg_catalog.cardinality(y.positions))::float8 as words
        from pg_catalog.unnest(n.words) y
      ) l
      cross join lateral pg_catalog.unnest(n.words) w
      join idf i on i.token = w.lexeme
      cross join totals t
      group by n.node_id, n.scope, n.version_id, n.name, n.alias
    ),
    best as (
      select distinct on (s.node_id) s.*
      from scored s
      order by s.node_id, s.score desc, s.alias, s.version_id, s.name
    )
    select b.node_id, b.scope, b.version_id, b.name, b.alias, b.score,
           pg_catalog.row_number() over (order by b.score desc, b.node_id)
    from best b
    order by b.score desc, b.node_id
    limit p_limit
  $$;

-- The vector half of Resolution: the Nodes whose current names and Aliases
-- have stored embeddings nearest `p_embedding` by cosine distance at full
-- precision, each with its nearest one, nearest first, at most `p_limit`. A
-- null `p_embedding` finds nothing, and a null `p_valid_at` matches the
-- names of every Valid time. Ties go to the lower Node ID. See the header
-- for the plan.
create function gnomon.resolve_vector(
  p_tenant_id uuid,
  p_embedding real[],
  p_valid_at timestamptz,
  p_limit integer
)
  returns table (
    node_id uuid,
    scope text,
    version_id uuid,
    name text,
    alias boolean,
    distance double precision,
    rank bigint
  )
  language plpgsql stable security invoker set search_path from current
  as $fn$
  declare
    v_query vector;
    v_bits bit varying;
  begin
    if p_embedding is null then
      return;
    end if;
    v_query := gnomon.embedding_vector(p_embedding);
    v_bits := binary_quantize(v_query);
    return query
      with candidates as materialized (
        select n.scope as nscope, n.version_id as nversion, n.text_hash as nhash
        from gnomon.node_name n
        where n.tenant_id = p_tenant_id and n.recorded_to = 'infinity' and n.q is not null
          and (p_valid_at is null or (n.valid_from <= p_valid_at and p_valid_at < n.valid_to))
        order by n.q <~> v_bits, n.version_id, n.text_hash
        limit greatest(400, p_limit)
      ),
      reranked as materialized (
        select c.nscope, c.nversion, c.nhash,
               (f.embedding <=> v_query)::double precision as dist
        from candidates c
        -- The pin: one primary-key probe per candidate (see the header).
        cross join lateral (
          select e.embedding from gnomon.embedding e
          where e.tenant_id = p_tenant_id and e.scope = c.nscope and e.text_hash = c.nhash
          limit 1
        ) f
      ),
      named as (
        select x.node_id as nnode, r.nscope, r.nversion, x.name as nname, x.alias as nalias,
               r.dist
        from reranked r
        cross join lateral (
          select y.node_id, y.name, y.alias from gnomon.node_name y
          where y.tenant_id = p_tenant_id and y.scope = r.nscope and y.version_id = r.nversion
            and y.text_hash = r.nhash
          limit 1
        ) x
      ),
      best as (
        select distinct on (m.nnode) m.*
        from named m
        order by m.nnode, m.dist, m.nalias, m.nversion, m.nname
      )
      select b.nnode, b.nscope, b.nversion, b.nname, b.nalias, b.dist,
             pg_catalog.row_number() over (order by b.dist, b.nnode)
      from best b
      order by b.dist, b.nnode
      limit p_limit;
  end
  $fn$;
-- Resolution: the Nodes whose current names and Aliases match `p_mention`,
-- fused from the full-text and vector halves by reciprocal rank fusion with
-- k = 60, as prototype 5 fused Search, best first, at most `p_limit`. Each
-- half hands fusion its best 100, or `p_limit` when that is more, as
-- prototype 5 fused 100 from each branch, so a Node both halves rank just
-- below the top still outranks one a single half ranks first. Each
-- candidate reports what each half found: its matched name or Alias, its
-- score or distance and its rank, or nulls where that half did not find it.
-- Its own name and Alias are those of the half that ranked it higher, the
-- full-text half's on a tie. Ties go to the lower Node ID.
create function gnomon.resolve(
  p_tenant_id uuid,
  p_mention text,
  p_embedding real[],
  p_valid_at timestamptz,
  p_limit integer
)
  returns table (
    node_id uuid,
    scope text,
    name text,
    alias boolean,
    score double precision,
    rank bigint,
    full_text_version_id uuid,
    full_text_name text,
    full_text_alias boolean,
    full_text_score double precision,
    full_text_rank bigint,
    vector_version_id uuid,
    vector_name text,
    vector_alias boolean,
    vector_distance double precision,
    vector_rank bigint
  )
  language plpgsql stable security invoker set search_path = pg_catalog, pg_temp
  as $$
  begin
    if p_limit is null or p_limit < 1 then
      raise exception using errcode = 'invalid_parameter_value',
        message = pg_catalog.format('a Resolution returns at least one candidate, not %s',
                                    p_limit);
    end if;
    return query
      with t as materialized (
        select * from gnomon.resolve_full_text(p_tenant_id, p_mention, p_valid_at,
                                               greatest(100, p_limit))
      ),
      vec as materialized (
        select * from gnomon.resolve_vector(p_tenant_id, p_embedding, p_valid_at,
                                            greatest(100, p_limit))
      ),
      fused as (
        select coalesce(t.node_id, vec.node_id) as node_id,
               coalesce(t.scope, vec.scope) as scope,
               t.version_id as t_version, t.name as t_name, t.alias as t_alias,
               t.score as t_score, t.rank as t_rank,
               vec.version_id as v_version, vec.name as v_name, vec.alias as v_alias,
               vec.distance as v_distance, vec.rank as v_rank,
               coalesce(1.0::float8 / (60 + t.rank), 0)
                 + coalesce(1.0::float8 / (60 + vec.rank), 0) as score
        from t full join vec on vec.node_id = t.node_id
      )
      select f.node_id, f.scope,
             case when f.v_rank is null or f.t_rank <= f.v_rank then f.t_name else f.v_name end,
             case when f.v_rank is null or f.t_rank <= f.v_rank then f.t_alias else f.v_alias end,
             f.score,
             pg_catalog.row_number() over (order by f.score desc, f.node_id),
             f.t_version, f.t_name, f.t_alias, f.t_score, f.t_rank,
             f.v_version, f.v_name, f.v_alias, f.v_distance, f.v_rank
      from fused f
      order by f.score desc, f.node_id
      limit p_limit;
  end
  $$;

-- The mentions of a set of things at the As-of instants (see the header):
-- for each `p_keys[i]`, how many Episodes the caller sees cite `p_ids[i]`,
-- a Node or an Edge through the Citations of its Versions valid at
-- `p_valid_at` and recorded by `p_known_at`, or a Summary or a Community
-- through its own, as `p_kinds[i]`
-- says, in Scope `p_scopes[i]`. One query counts them all, so the cost is
-- one plan, not one per thing.
create function gnomon.search_mentions(
  p_tenant_id uuid,
  p_keys uuid[],
  p_kinds text[],
  p_ids uuid[],
  p_scopes text[],
  p_valid_at timestamptz,
  p_known_at timestamptz
)
  returns table (key uuid, mentions bigint)
  language sql stable security invoker set search_path = pg_catalog, pg_temp
  as $$
    with things as materialized (
      select t.key, t.kind, t.id, t.scope
      from unnest(p_keys, p_kinds, p_ids, p_scopes) t(key, kind, id, scope)
    ),
    -- Each Node's and Edge's Versions are found by its key, then each
    -- Version's Citations by the Version's, in lateral subqueries with
    -- `offset 0`. As plain joins, on tables with no statistics, they read
    -- every Citation of the Tenant and probed the Version of each, in both
    -- parts (#332). A Version is probed by `versioned_id`, the thing's ID,
    -- as well as `node_id` or `edge_id`, as `search_connectedness` probes an
    -- Edge's (#263). With `node_id` or `edge_id` alone, under RLS, each probe
    -- read every Version of the Tenant: the mentions of 3 Nodes and 2 Edges
    -- in a Scope of 180 Versions read, at the default settings, 542 Version
    -- index entries with `node_id` alone and 363 with `edge_id` alone, where
    -- they now read 5.
    cited as (
      select t.key, x.episode_id, x.recorded_at
      from things t
      cross join lateral (
        select v.id, v.scope from gnomon.version v
        where v.tenant_id = p_tenant_id and v.scope = t.scope and v.versioned_id = t.id
          and v.node_id = t.id
          and v.valid_from <= p_valid_at and p_valid_at < v.valid_to
          and (p_known_at is null or v.recorded_from <= p_known_at)
        offset 0
      ) v
      cross join lateral (
        select x.episode_id, x.recorded_at from gnomon.citation x
        where x.tenant_id = p_tenant_id and x.scope = v.scope and x.version_id = v.id
        offset 0
      ) x
      where t.kind = 'node'
      union all
      select t.key, x.episode_id, x.recorded_at
      from things t
      cross join lateral (
        select v.id, v.scope from gnomon.version v
        where v.tenant_id = p_tenant_id and v.scope = t.scope and v.versioned_id = t.id
          and v.edge_id = t.id
          and v.valid_from <= p_valid_at and p_valid_at < v.valid_to
          and (p_known_at is null or v.recorded_from <= p_known_at)
        offset 0
      ) v
      cross join lateral (
        select x.episode_id, x.recorded_at from gnomon.citation x
        where x.tenant_id = p_tenant_id and x.scope = v.scope and x.version_id = v.id
        offset 0
      ) x
      where t.kind = 'edge'
      union all
      select t.key, x.episode_id, null
      from things t
      join gnomon.summary_citation x
        on x.tenant_id = p_tenant_id and x.scope = t.scope and x.summary_id = t.id
      where t.kind = 'summary'
      union all
      select t.key, x.episode_id, null
      from things t
      join gnomon.community_citation x
        on x.tenant_id = p_tenant_id and x.scope = t.scope and x.community_id = t.id
      where t.kind = 'community'
    )
    select c.key, pg_catalog.count(distinct c.episode_id)
    from cited c
    join gnomon.episode e on e.tenant_id = p_tenant_id and e.id = c.episode_id
    where (p_known_at is null or (e.recorded_at <= p_known_at
                                  and (c.recorded_at is null or c.recorded_at <= p_known_at)))
      and not exists (
        select from gnomon.episode_retraction r
        where r.tenant_id = p_tenant_id and r.episode_id = c.episode_id
          and (p_known_at is null or r.recorded_at <= p_known_at))
    group by c.key
  $$;

-- The connectedness of a set of things at the As-of instants: for each key
-- of `p_keys`, how many Edges the caller sees join one of the Nodes paired
-- with it in `p_nodes`, other than the Edge paired with it in `p_skip`.
-- An Edge counts when it holds a Version visible then and the caller sees
-- both of its Nodes. One query counts them all.
create function gnomon.search_connectedness(
  p_tenant_id uuid,
  p_keys uuid[],
  p_nodes uuid[],
  p_skip uuid[],
  p_valid_at timestamptz,
  p_known_at timestamptz
)
  returns table (key uuid, connectedness bigint)
  language sql stable security invoker set search_path = pg_catalog, pg_temp
  as $$
    with about as materialized (
      select distinct a.key, a.node, a.skip
      from unnest(p_keys, p_nodes, p_skip) a(key, node, skip)
      where a.node is not null
    ),
    -- Each Node's Edges are found by a probe of `edge_source` and one of
    -- `edge_target` on its key. As plain joins, on tables with no statistics,
    -- they read every Edge of the Scope from each end (#263).
    joining as materialized (
      select a.key, x.id, x.scope, x.source_id, x.target_id
      from about a
      cross join lateral (
        select x.id, x.scope, x.source_id, x.target_id
        from gnomon.edge x
        where x.tenant_id = p_tenant_id and x.source_id = a.node
        offset 0
      ) x
      where x.id is distinct from a.skip
      union
      select a.key, x.id, x.scope, x.source_id, x.target_id
      from about a
      cross join lateral (
        select x.id, x.scope, x.source_id, x.target_id
        from gnomon.edge x
        where x.tenant_id = p_tenant_id and x.target_id = a.node
        offset 0
      ) x
      where x.id is distinct from a.skip
    ),
    -- Each Edge is checked once, whichever things it joins. Its Version and
    -- each endpoint are probed by key: `offset 0` keeps the planner from
    -- turning a check into a join, which on tables with no statistics read
    -- every Version of the Scope for each Edge (#263) and every Node of the
    -- Scope for each Edge (#224). The Version is probed by `versioned_id`,
    -- the Edge's ID, as well as `edge_id`, so that `version_no_overlap` can
    -- serve the probe by (tenant, ID). Under RLS the planner costs
    -- `version_edge_as_of` with the policy's `scope = any(...)` as one of its
    -- index conditions, at about ten descents, so with `edge_id` alone it
    -- read every Version of the tenant for each Edge instead (#263).
    held as materialized (
      select e.id
      from (select distinct j.id, j.scope, j.source_id, j.target_id from joining j) e
      where exists (
          select from gnomon.version y
          where y.tenant_id = p_tenant_id and y.scope = e.scope and y.edge_id = e.id
            and y.versioned_id = e.id
            and y.valid_from <= p_valid_at and p_valid_at < y.valid_to
            and case
                  when p_known_at is null then y.recorded_to = 'infinity'
                  else y.recorded_from <= p_known_at and p_known_at < y.recorded_to
                end
          offset 0)
        and exists (select from gnomon.node a
                    where a.tenant_id = p_tenant_id and a.id = e.source_id
                    offset 0)
        and exists (select from gnomon.node b
                    where b.tenant_id = p_tenant_id and b.id = e.target_id
                    offset 0)
    )
    select j.key, pg_catalog.count(distinct j.id)
    from joining j
    join held h on h.id = j.id
    group by j.key
  $$;

-- The Edges the neighbourhood follows from each of `p_nodes`: the visible
-- Edges that join it to a Node the caller sees, in either direction, holding
-- a Version at the As-of instants, at most 50 per Node, the most-mentioned
-- first and Edge ID breaking a tie (see the header). Each comes with the
-- Node it was followed from, its Version then and the Node at its other end.
create function gnomon.neighbourhood_edges(
  p_tenant_id uuid,
  p_nodes uuid[],
  p_valid_at timestamptz,
  p_known_at timestamptz
)
  returns table (
    from_node uuid,
    edge_id uuid,
    scope text,
    version_id uuid,
    neighbour_id uuid,
    mentions bigint
  )
  language sql stable security invoker set search_path = pg_catalog, pg_temp
  as $$
    -- Each Node's Edges are found by its key in `edge_source` and in
    -- `edge_target`, in a lateral subquery with `offset 0`: plain joins let
    -- the planner, on tables with no statistics, read every Edge of the Scope
    -- at each depth (#262). Each Edge's Version is found by its
    -- `versioned_id`, which is the Edge's ID: no Node shares an ID with an
    -- Edge, since every ID comes from `gnomon.uuid_v7()`. `version_no_overlap`
    -- leads with that key, while by `edge_id` the planner read every Version
    -- of the Tenant for each Edge (#262). `limit 1` keeps the lookup a
    -- subquery of its own, as `offset 0` would. In a Scope of 60 Nodes, 120
    -- Edges and 180 Versions, a neighbourhood of 16 Edges to depth 2 read 480
    -- Edge index entries and 3,600 Version index entries here, and now reads
    -- 20 of each.
    with nodes as materialized (
      select distinct u as id from pg_catalog.unnest(p_nodes) u
    ),
    joining as materialized (
      select n.id as from_node, e.id, e.scope, e.target_id as neighbour
      from nodes n
      cross join lateral (
        select x.id, x.scope, x.target_id from gnomon.edge x
        where x.tenant_id = p_tenant_id and x.source_id = n.id and x.target_id <> n.id
        offset 0
      ) e
      union all
      select n.id, e.id, e.scope, e.source_id
      from nodes n
      cross join lateral (
        select x.id, x.scope, x.source_id from gnomon.edge x
        where x.tenant_id = p_tenant_id and x.target_id = n.id and x.source_id <> n.id
        offset 0
      ) e
    ),
    held as materialized (
      select j.from_node, j.id, j.scope, v.id as version_id, j.neighbour
      from joining j
      cross join lateral (
        select y.id from gnomon.version y
        where y.tenant_id = p_tenant_id and y.scope = j.scope and y.versioned_id = j.id
          and y.valid_from <= p_valid_at and p_valid_at < y.valid_to
          and case
                when p_known_at is null then y.recorded_to = 'infinity'
                else y.recorded_from <= p_known_at and p_known_at < y.recorded_to
              end
        limit 1
      ) v
      -- The neighbour is probed by its key, as `search_connectedness` probes
      -- an Edge's endpoints (#224).
      where exists (select from gnomon.node n
                    where n.tenant_id = p_tenant_id and n.id = j.neighbour
                    offset 0)
    ),
    edges as materialized (
      select distinct h.id, h.scope from held h
    ),
    mentioned as materialized (
      select m.key, m.mentions
      from (select pg_catalog.array_agg(e.id) as ids, pg_catalog.array_agg(e.scope) as scopes
            from edges e) a
      cross join lateral gnomon.search_mentions(
        p_tenant_id, a.ids, pg_catalog.array_fill('edge'::text, array[coalesce(pg_catalog.cardinality(a.ids), 0)]),
        a.ids, a.scopes, p_valid_at, p_known_at) m
    ),
    ranked as (
      select h.from_node, h.id, h.scope, h.version_id, h.neighbour,
             coalesce(m.mentions, 0) as mentions,
             pg_catalog.row_number() over (
               partition by h.from_node order by coalesce(m.mentions, 0) desc, h.id) as place
      from held h
      left join mentioned m on m.key = h.id
    )
    select r.from_node, r.id, r.scope, r.version_id, r.neighbour, r.mentions
    from ranked r
    where r.place <= 50
  $$;

-- The neighbourhood branch of Search: from the seed Nodes the caller sees,
-- the Edges it follows to depth `p_depth` and the Nodes they reach, each
-- through its Version at the As-of instants, best first, at most `p_limit`,
-- each with its depth and rank (see the header).
create function gnomon.search_neighbourhood(
  p_tenant_id uuid,
  p_seeds uuid[],
  p_depth integer,
  p_valid_at timestamptz,
  p_known_at timestamptz,
  p_limit integer
)
  returns table (
    kind text,
    id uuid,
    node_id uuid,
    edge_id uuid,
    scope text,
    depth integer,
    rank bigint
  )
  language sql stable security invoker set search_path = pg_catalog, pg_temp
  as $$
    -- Each seed, and each Node reached, is found by its key in a lateral
    -- subquery with `offset 0`, then the reached Node's Version by its key:
    -- plain joins let the planner, on tables with no statistics, read every
    -- Node of the Scope for each one (#224).
    with seeds as materialized (
      select distinct n.id
      from pg_catalog.unnest(p_seeds) s(id)
      cross join lateral (
        select x.id from gnomon.node x
        where x.tenant_id = p_tenant_id and x.id = s.id
        offset 0
      ) n
    ),
    depth_one as materialized (
      select 1 as depth, e.*
      from gnomon.neighbourhood_edges(p_tenant_id, array(select s.id from seeds s),
                                      p_valid_at, p_known_at) e
    ),
    -- From each Node depth 1 reached that is not a seed, the Edges it keeps
    -- that depth 1 did not follow already.
    depth_two as materialized (
      select 2 as depth, e.*
      from gnomon.neighbourhood_edges(
             p_tenant_id,
             array(select distinct f.neighbour_id from depth_one f
                   where p_depth >= 2
                     and not exists (select from seeds s where s.id = f.neighbour_id)),
             p_valid_at, p_known_at) e
      where not exists (select from depth_one f where f.edge_id = e.edge_id)
    ),
    reached as materialized (
      select * from depth_one
      union all
      select * from depth_two
    ),
    edge_hits as (
      select 'version'::text as kind, r.version_id as id, null::uuid as node_id, r.edge_id,
             r.scope, pg_catalog.min(r.depth) as depth, pg_catalog.count(*) as times
      from reached r
      group by r.version_id, r.edge_id, r.scope
    ),
    -- The Nodes reached, apart from the seeds, which the branch expands
    -- from and does not return.
    nodes as materialized (
      select r.neighbour_id, pg_catalog.min(r.depth) as depth,
             pg_catalog.count(distinct r.edge_id) as times
      from reached r
      where not exists (select from seeds s where s.id = r.neighbour_id)
      group by r.neighbour_id
    ),
    node_hits as (
      select 'version'::text as kind, nv.id, n.neighbour_id as node_id, null::uuid as edge_id,
             nv.scope, n.depth, n.times
      from nodes n
      cross join lateral (
        select x.tenant_id, x.scope, x.id from gnomon.node x
        where x.tenant_id = p_tenant_id and x.id = n.neighbour_id
        offset 0
      ) nx
      cross join lateral (
        select y.id, y.scope
        from gnomon.version y
        where y.tenant_id = nx.tenant_id and y.scope = nx.scope and y.node_id = nx.id
          and y.versioned_id = nx.id
          and y.valid_from <= p_valid_at and p_valid_at < y.valid_to
          and case
                when p_known_at is null then y.recorded_to = 'infinity'
                else y.recorded_from <= p_known_at and p_known_at < y.recorded_to
              end
        limit 1
      ) nv
    )
    select h.kind, h.id, h.node_id, h.edge_id, h.scope, h.depth,
           pg_catalog.row_number() over (order by h.depth, h.times desc, h.id)
    from (select * from edge_hits union all select * from node_hits) h
    order by h.depth, h.times desc, h.id
    limit p_limit
  $$;

-- Search (ADR-0010): one fused, ranked list of the Versions, Summaries and
-- Communities that match `p_query` and `p_embedding` at `p_valid_at` and
-- `p_known_at` (a null known-at reads the current belief), at most
-- `p_limit`, best first. `p_seeds` names the neighbourhood's seed Nodes; null
-- or empty takes the top Node hits. `p_depth` is 1 or 2, and null is 1. A
-- null weight is its default: 1 for each branch, 0.5 for each signal. Each
-- result reports its rank in each branch and signal that ranked it, and its
-- distance, score, depth or count there. See the header. Ties go to the
-- lower ID.
create function gnomon.search(
  p_tenant_id uuid,
  p_query text,
  p_embedding real[],
  p_valid_at timestamptz,
  p_known_at timestamptz,
  p_seeds uuid[],
  p_depth integer,
  p_vector_weight double precision,
  p_full_text_weight double precision,
  p_neighbourhood_weight double precision,
  p_mentions_weight double precision,
  p_connectedness_weight double precision,
  p_limit integer
)
  returns table (
    kind text,
    id uuid,
    node_id uuid,
    edge_id uuid,
    scope text,
    score double precision,
    rank bigint,
    vector_distance double precision,
    vector_rank bigint,
    full_text_score double precision,
    full_text_rank bigint,
    neighbourhood_depth integer,
    neighbourhood_rank bigint,
    mentions bigint,
    mentions_rank bigint,
    connectedness bigint,
    connectedness_rank bigint
  )
  language plpgsql stable security invoker set search_path = pg_catalog, pg_temp set jit = off
  as $$
  declare
    n integer;
    w_vector double precision := coalesce(p_vector_weight, 1);
    w_full_text double precision := coalesce(p_full_text_weight, 1);
    w_neighbourhood double precision := coalesce(p_neighbourhood_weight, 1);
    w_mentions double precision := coalesce(p_mentions_weight, 0.5);
    w_connectedness double precision := coalesce(p_connectedness_weight, 0.5);
    v_depth integer := coalesce(p_depth, 1);
  begin
    if p_limit is null or p_limit < 1 then
      raise exception using errcode = 'invalid_parameter_value',
        message = pg_catalog.format('a Search returns at least one candidate, not %s', p_limit);
    end if;
    if p_valid_at is null then
      raise exception using errcode = 'invalid_parameter_value',
        message = 'a Search needs a valid-at instant';
    end if;
    if not pg_catalog.isfinite(p_valid_at) then
      raise exception using errcode = 'invalid_parameter_value',
        message = pg_catalog.format('a Search needs a finite valid-at instant, not %s', p_valid_at);
    end if;
    if v_depth not in (1, 2) then
      raise exception using errcode = 'invalid_parameter_value',
        message = pg_catalog.format(
          'a neighbourhood expands to depth 1 or 2, not %s', v_depth);
    end if;
    if exists (select from pg_catalog.unnest(array[w_vector, w_full_text, w_neighbourhood,
                                                   w_mentions, w_connectedness]) x
               where x < 0 or x = 'NaN'::float8 or x = 'Infinity'::float8) then
      raise exception using errcode = 'invalid_parameter_value',
        message = 'a Search weight is a finite number of at least 0';
    end if;
    n := greatest(100, p_limit);
    return query
      with vec as materialized (
        select * from gnomon.search_vector(p_tenant_id, p_embedding, p_valid_at, p_known_at, n)
      ),
      ft as materialized (
        select * from gnomon.search_full_text(p_tenant_id, p_query, p_valid_at, p_known_at, n)
      ),
      -- The seeds the caller named, or the ten Nodes the vector and
      -- full-text branches rank best together.
      seeds as materialized (
        select case
                 when coalesce(pg_catalog.cardinality(p_seeds), 0) > 0 then p_seeds
                 else array(
                   select h.node_id
                   from (select x.node_id, x.rank from vec x
                         where x.kind = 'version' and x.node_id is not null
                         union all
                         select x.node_id, x.rank from ft x
                         where x.kind = 'version' and x.node_id is not null) h
                   group by h.node_id
                   order by pg_catalog.sum(1.0::float8 / (60 + h.rank)) desc, h.node_id
                   limit 10)
               end as ids
      ),
      nb as materialized (
        select x.*
        from seeds s
        cross join lateral gnomon.search_neighbourhood(p_tenant_id, s.ids, v_depth, p_valid_at,
                                                       p_known_at, n) x
      ),
      -- A branch weighted 0 adds no candidate, though the vector and
      -- full-text branches still give the seeds.
      found as (
        select x.kind, x.id, x.node_id, x.edge_id, x.scope from vec x where w_vector > 0
        union
        select x.kind, x.id, x.node_id, x.edge_id, x.scope from ft x where w_full_text > 0
        union
        select x.kind, x.id, x.node_id, x.edge_id, x.scope from nb x where w_neighbourhood > 0
      ),
      fused as materialized (
        select f.kind, f.id, f.node_id, f.edge_id, f.scope,
               v.distance as v_distance, v.rank as v_rank,
               t.score as t_score, t.rank as t_rank,
               b.depth as b_depth, b.rank as b_rank,
               coalesce(w_vector / (60 + v.rank), 0)
                 + coalesce(w_full_text / (60 + t.rank), 0)
                 + coalesce(w_neighbourhood / (60 + b.rank), 0) as base
        from found f
        left join vec v on w_vector > 0 and v.kind = f.kind and v.id = f.id
        left join ft t on w_full_text > 0 and t.kind = f.kind and t.id = f.id
        left join nb b on w_neighbourhood > 0 and b.kind = f.kind and b.id = f.id
        order by base desc, f.id
        limit n
      ),
      -- The graph signals, counted over the fused candidates only, in one
      -- query each.
      mentioned as materialized (
        select m.key, m.mentions
        from (select pg_catalog.array_agg(f.id) as keys,
                     pg_catalog.array_agg(case when f.kind <> 'version' then f.kind
                                               when f.edge_id is not null then 'edge'
                                               else 'node' end) as kinds,
                     pg_catalog.array_agg(case when f.kind = 'version'
                                               then coalesce(f.node_id, f.edge_id)
                                               else f.id end) as ids,
                     pg_catalog.array_agg(f.scope) as scopes
              from fused f) a
        cross join lateral gnomon.search_mentions(p_tenant_id, a.keys, a.kinds, a.ids, a.scopes,
                                                  p_valid_at, p_known_at) m
      ),
      -- The Nodes each candidate is about: a Node Version's or a Summary's
      -- Node, both ends of an Edge Version, and every Node a Community holds.
      about as materialized (
        select f.id as key, f.node_id as node, null::uuid as skip
        from fused f where f.node_id is not null
        union all
        select f.id, u, f.edge_id
        from fused f
        join gnomon.edge e on e.tenant_id = p_tenant_id and e.scope = f.scope and e.id = f.edge_id
        cross join lateral pg_catalog.unnest(array[e.source_id, e.target_id]) u
        union all
        select f.id, m.node_id, null
        from fused f
        join gnomon.community_member m
          on m.tenant_id = p_tenant_id and m.scope = f.scope and m.community_id = f.id
        where f.kind = 'community'
      ),
      connected as materialized (
        select c.key, c.connectedness
        from (select pg_catalog.array_agg(a.key) as keys, pg_catalog.array_agg(a.node) as nodes,
                     pg_catalog.array_agg(a.skip) as skips
              from about a) a
        cross join lateral gnomon.search_connectedness(p_tenant_id, a.keys, a.nodes, a.skips,
                                                       p_valid_at, p_known_at) c
      ),
      counted as (
        select f.*, coalesce(m.mentions, 0) as m_count, coalesce(c.connectedness, 0) as c_count
        from fused f
        left join mentioned m on m.key = f.id
        left join connected c on c.key = f.id
      ),
      ranked as (
        select c.*,
               case when c.m_count > 0
                    then pg_catalog.rank() over (order by c.m_count desc) end as m_rank,
               case when c.c_count > 0
                    then pg_catalog.rank() over (order by c.c_count desc) end as c_rank
        from counted c
      ),
      scored as (
        select r.*,
               r.base + coalesce(w_mentions / (60 + r.m_rank), 0)
                 + coalesce(w_connectedness / (60 + r.c_rank), 0) as total
        from ranked r
      )
      select s.kind, s.id, s.node_id, s.edge_id, s.scope, s.total,
             pg_catalog.row_number() over (order by s.total desc, s.id),
             s.v_distance, s.v_rank, s.t_score, s.t_rank, s.b_depth, s.b_rank,
             s.m_count, s.m_rank, s.c_count, s.c_rank
      from scored s
      order by s.total desc, s.id
      limit p_limit;
  end
  $$;

-- Stores the Sentence of Edge Version `p_version_id`, replacing any stored
-- before. It runs as `gnomon_writer`, under its policies (ADR-0009).
create function gnomon.store_sentence(
  p_tenant_id uuid,
  p_version_id uuid,
  p_sentence text
)
  returns void
  language plpgsql volatile security definer set search_path = pg_catalog, pg_temp
  as $$
  declare
    v_scope text;
    v_edge uuid;
  begin
    perform gnomon.require_read_committed();
    if p_sentence is null or p_sentence !~ '[^[:space:]]' then
      raise exception using errcode = 'invalid_parameter_value',
        message = 'a Sentence holds at least one word';
    end if;
    if p_tenant_id is null or p_tenant_id is distinct from gnomon.tenant_id() then
      raise exception using errcode = 'insufficient_privilege',
        message = 'a Sentence is stored only in the caller''s own Tenant';
    end if;
    -- The locks of the Edge's Scope and of the Edge, as every write to the
    -- Edge takes them, and then the Version again. A write or an Erasure of the Edge that held the lock
    -- may have closed or erased it. Without the lock, a replaced Sentence
    -- and a write that closes the Version can each wait for the other (#86).
    select v.edge_id, v.scope into v_edge, v_scope
      from gnomon.version v
      where v.tenant_id = p_tenant_id and v.id = p_version_id and v.edge_id is not null;
    if found then
      perform gnomon.lock_scopes(p_tenant_id, array[v_scope]);
      perform pg_catalog.pg_advisory_xact_lock(gnomon.node_lock_key(p_tenant_id, v_edge));
      select v.scope into v_scope
        from gnomon.version v
        where v.tenant_id = p_tenant_id and v.id = p_version_id and v.edge_id is not null;
    end if;
    if not found then
      raise exception using errcode = '9GW01',
        message = pg_catalog.format(
          'a Sentence states what an Edge Version says, and %s is not an Edge Version the '
          'caller can see', p_version_id);
    end if;
    perform gnomon.refuse_read_only_scope(v_scope);
    insert into gnomon.sentence as s (tenant_id, scope, version_id, sentence)
      values (p_tenant_id, v_scope, p_version_id, p_sentence)
      on conflict (tenant_id, scope, version_id)
        do update set sentence = excluded.sentence
        where s.sentence is distinct from excluded.sentence;
    -- The gap is repaired, so a failure recorded for it ends (#39).
    delete from gnomon.gap_failure f
      where f.tenant_id = p_tenant_id and f.scope = v_scope and f.version_id = p_version_id;
  end
  $$;

-- The gaps of Scope `p_scope` the caller sees, in the order the header
-- gives, after the page token `(p_after_kind, p_after_id, p_after_hash)`,
-- at most `p_limit`. A null token starts at the first gap. A missing
-- embedding has the hash of the text to embed, `text_hash`, and that text,
-- `embed_text`, and no ID. Every other kind has an ID and neither of those.
create function gnomon.list_gaps(
  p_tenant_id uuid,
  p_scope text,
  p_after_kind text,
  p_after_id uuid,
  p_after_hash text,
  p_limit integer
)
  returns table (
    kind text,
    id uuid,
    text_hash text,
    embed_text text,
    edge_id uuid
  )
  language plpgsql stable security invoker set search_path = pg_catalog, pg_temp
  as $$
  #variable_conflict use_column
  declare
    v_kinds constant text[] := array['sentence', 'embedding', 'summary', 'community'];
    v_after integer := 0;
    v_id uuid := coalesce(p_after_id, '00000000-0000-0000-0000-000000000000');
    v_hash text := coalesce(p_after_hash, '');
  begin
    if p_limit is null or p_limit < 1 then
      raise exception using errcode = 'invalid_parameter_value',
        message = pg_catalog.format('a page holds at least one gap, not %s', p_limit);
    end if;
    if p_after_kind is not null or p_after_id is not null or p_after_hash is not null then
      v_after := pg_catalog.array_position(v_kinds, p_after_kind);
      -- A missing embedding is named by its hash alone, and every other gap
      -- by its ID alone, so a token names one gap.
      if v_after is null
         or (p_after_hash is null) = (v_after = 2)
         or (p_after_id is null) <> (v_after = 2) then
        raise exception using errcode = 'invalid_parameter_value',
          message = pg_catalog.format('%s %s %s is not a page token of the gap listing',
                                      p_after_kind, p_after_id, p_after_hash);
      end if;
    end if;
    if p_tenant_id is null or p_tenant_id is distinct from gnomon.tenant_id() then
      raise exception using errcode = 'insufficient_privilege',
        message = 'the gaps are listed only in the caller''s own Tenant';
    end if;
    perform gnomon.require_visible_scope(p_scope);
    return query
      with page as materialized (
        select g.*
        from (
          (select 1 as ord, v.id, ''::text as hash, v.edge_id
           from gnomon.version v
           where v.tenant_id = p_tenant_id and v.scope = p_scope and v.edge_id is not null
             and not exists (select from gnomon.sentence s
                             where s.tenant_id = v.tenant_id and s.scope = v.scope
                               and s.version_id = v.id)
             and not exists (select from gnomon.gap_failure f
                             where f.tenant_id = v.tenant_id and f.scope = v.scope
                               and f.version_id = v.id)
             and (v_after < 1 or v_after = 1 and v.id > v_id)
           order by v.id
           limit p_limit)
          union all
          (select 2, null, m.text_hash, null
           from (
             select t.text_hash from gnomon.search_text t
             where t.tenant_id = p_tenant_id and t.scope = p_scope
               and t.text_hash is not null and t.q is null
               and (v_after < 2
                    or v_after = 2 and t.text_hash collate "C" > v_hash collate "C")
             union
             select n.text_hash from gnomon.node_name n
             where n.tenant_id = p_tenant_id and n.scope = p_scope
               and n.recorded_to = 'infinity' and n.q is null
               and (v_after < 2
                    or v_after = 2 and n.text_hash collate "C" > v_hash collate "C")
             offset 0
           ) m
           where not exists (select from gnomon.gap_failure f
                             where f.tenant_id = p_tenant_id and f.scope = p_scope
                               and f.text_hash = m.text_hash)
           order by m.text_hash collate "C"
           limit p_limit)
          union all
          (select 3, n.id, '', null
           from gnomon.node n
           where n.tenant_id = p_tenant_id and n.scope = p_scope
             and exists (select from gnomon.version v
                         where v.tenant_id = n.tenant_id and v.scope = n.scope
                           and v.node_id = n.id and v.recorded_to = 'infinity')
             and not exists (select from gnomon.summary s
                             where s.tenant_id = n.tenant_id and s.scope = p_scope
                               and s.node_id = n.id and s.recorded_to = 'infinity')
             and not exists (select from gnomon.gap_failure f
                             where f.tenant_id = n.tenant_id and f.scope = p_scope
                               and f.node_id = n.id)
             and (v_after < 3 or v_after = 3 and n.id > v_id)
           order by n.id
           limit p_limit)
          union all
          (select 4, c.id, '', null
           from gnomon.community c
           where c.tenant_id = p_tenant_id and c.scope = p_scope
             and c.recorded_to <> 'infinity'
             and not c.ended_on_purpose
             and not exists (select from gnomon.gap_failure f
                             where f.tenant_id = c.tenant_id and f.scope = c.scope
                               and f.community_id = c.id)
             and not exists (
               select from gnomon.community r
               where r.tenant_id = c.tenant_id and r.scope = c.scope
                 and r.recorded_from = c.recorded_to)
             and not exists (
               select from gnomon.community_member cm
               join gnomon.community_member rm
                 on rm.tenant_id = cm.tenant_id and rm.scope = cm.scope
                and rm.node_id = cm.node_id
               join gnomon.community r
                 on r.tenant_id = rm.tenant_id and r.scope = rm.scope and r.id = rm.community_id
               where cm.tenant_id = c.tenant_id and cm.scope = c.scope
                 and cm.community_id = c.id and r.recorded_to = 'infinity')
             and (v_after < 4 or v_after = 4 and c.id > v_id)
           order by c.id
           limit p_limit)
          offset 0
        ) g(ord, id, hash, edge_id)
        order by g.ord, g.id, g.hash collate "C"
        limit p_limit
      )
      -- The text of each missing embedding on the page, read by key from one
      -- of the rows that have its hash: a name, or else a search text, whose
      -- text is built again from its source.
      select v_kinds[p.ord], p.id, nullif(p.hash, ''), coalesce(n.name, t.embed_text),
             p.edge_id
      from page p
      left join lateral (
        select x.name from gnomon.node_name x
        where x.tenant_id = p_tenant_id and x.scope = p_scope and x.text_hash = p.hash
          and x.q is null
        offset 0 limit 1
      ) n on true
      left join lateral (
        select b.embed_text
        from (
          select case when x.version_id is not null then 'version'
                      when x.summary_id is not null then 'summary'
                      else 'community' end as source, x.id
          from gnomon.search_text x
          where n.name is null and x.tenant_id = p_tenant_id and x.scope = p_scope
            and x.text_hash = p.hash and x.q is null
          offset 0 limit 1
        ) s
        cross join lateral gnomon.search_texts(p_tenant_id, s.source, array[s.id]) b
        offset 0
      ) t on true
      order by p.ord, p.id, p.hash collate "C";
  end
  $$;

-- The gaps of one Episode's own Versions (#35, #36). The Sentence and
-- embeddings stages of `add_episode` repair these and no others, so a backlog
-- elsewhere in the Scope costs the call nothing; `maintain` repairs the rest
-- through `gnomon.list_gaps`. A Version is the Episode's when it cites the
-- Episode, and an Edge stated with no property value cites its Episode under
-- `holds`. The result holds at most `p_limit` gaps of each kind, in the order
-- of `gnomon.list_gaps` (`sentence`, then `embedding`), and names a gap as it
-- does. An embedding gap is a text of a Version of the Episode, or a current
-- name or Alias of one, with no bits. A Summary or a Community is never the
-- Episode's. The listing is an invoker under RLS and names one Scope of the
-- caller's.
create function gnomon.list_episode_gaps(
  p_tenant_id uuid,
  p_scope text,
  p_episode_id uuid,
  p_limit integer
)
  returns table (
    kind text,
    id uuid,
    text_hash text,
    embed_text text,
    edge_id uuid
  )
  language plpgsql stable security invoker set search_path = pg_catalog, pg_temp
  as $$
  #variable_conflict use_column
  declare
    v_kinds constant text[] := array['sentence', 'embedding'];
  begin
    if p_limit is null or p_limit < 1 then
      raise exception using errcode = 'invalid_parameter_value',
        message = pg_catalog.format('a listing holds at least one gap, not %s', p_limit);
    end if;
    if p_tenant_id is null or p_tenant_id is distinct from gnomon.tenant_id() then
      raise exception using errcode = 'insufficient_privilege',
        message = 'the gaps are listed only in the caller''s own Tenant';
    end if;
    perform gnomon.require_visible_scope(p_scope);
    return query
      with cited as materialized (
        select distinct c.version_id
        from gnomon.citation c
        where c.tenant_id = p_tenant_id and c.scope = p_scope and c.episode_id = p_episode_id
      ),
      page as materialized (
        select g.*
        from (
          (select 1 as ord, v.id, ''::text as hash, v.edge_id
           from gnomon.version v
           where v.tenant_id = p_tenant_id and v.scope = p_scope and v.edge_id is not null
             and v.id in (select version_id from cited)
             and not exists (select from gnomon.sentence s
                             where s.tenant_id = v.tenant_id and s.scope = v.scope
                               and s.version_id = v.id)
             and not exists (select from gnomon.gap_failure f
                             where f.tenant_id = v.tenant_id and f.scope = v.scope
                               and f.version_id = v.id)
           order by v.id
           limit p_limit)
          union all
          (select 2, null, m.text_hash, null
           from (
             select t.text_hash from gnomon.search_text t
             where t.tenant_id = p_tenant_id and t.scope = p_scope
               and t.version_id in (select version_id from cited)
               and t.text_hash is not null and t.q is null
             union
             select n.text_hash from gnomon.node_name n
             where n.tenant_id = p_tenant_id and n.scope = p_scope
               and n.version_id in (select version_id from cited)
               and n.recorded_to = 'infinity' and n.q is null
             offset 0
           ) m
           where not exists (select from gnomon.gap_failure f
                             where f.tenant_id = p_tenant_id and f.scope = p_scope
                               and f.text_hash = m.text_hash)
           order by m.text_hash collate "C"
           limit p_limit)
          offset 0
        ) g(ord, id, hash, edge_id)
      )
      -- The text of each missing embedding, read as `gnomon.list_gaps` reads it.
      select v_kinds[p.ord], p.id, nullif(p.hash, ''), coalesce(n.name, t.embed_text),
             p.edge_id
      from page p
      left join lateral (
        select x.name from gnomon.node_name x
        where x.tenant_id = p_tenant_id and x.scope = p_scope and x.text_hash = p.hash
          and x.q is null
        offset 0 limit 1
      ) n on true
      left join lateral (
        select b.embed_text
        from (
          select case when x.version_id is not null then 'version'
                      when x.summary_id is not null then 'summary'
                      else 'community' end as source, x.id
          from gnomon.search_text x
          where n.name is null and x.tenant_id = p_tenant_id and x.scope = p_scope
            and x.text_hash = p.hash and x.q is null
          offset 0 limit 1
        ) s
        cross join lateral gnomon.search_texts(p_tenant_id, s.source, array[s.id]) b
        offset 0
      ) t on true
      order by p.ord, p.id, p.hash collate "C";
  end
  $$;

-- Records that the last attempt to repair a gap failed for a reason a retry
-- cannot change, so `gnomon.list_gaps` skips it (#39). The gap is an Edge
-- Version without a Sentence (`sentence`, `p_id` the Version), a Node
-- without a Summary (`summary`, the Node), a Community that lost its
-- replacement (`community`, the Community) or a text without an embedding
-- (`embedding`, `p_text_hash`). `p_error_code` names the error and holds no
-- text. A record that exists is replaced. It runs as `gnomon_writer`.
create function gnomon.record_gap_failure(
  p_tenant_id uuid,
  p_scope text,
  p_kind text,
  p_id uuid,
  p_text_hash text,
  p_error_code text
)
  returns void
  language plpgsql volatile security definer set search_path = pg_catalog, pg_temp
  as $$
  begin
    perform gnomon.require_read_committed();
    perform gnomon.check_write_scope(p_tenant_id, p_scope);
    perform gnomon.lock_scopes(p_tenant_id, array[p_scope]);
    if p_kind is null or p_kind <> all (array['sentence', 'embedding', 'summary', 'community'])
       or (p_kind = 'embedding') <> (p_text_hash is not null)
       or (p_kind = 'embedding') = (p_id is not null) then
      raise exception using errcode = 'invalid_parameter_value',
        message = pg_catalog.format('%s %s %s does not name a gap', p_kind, p_id, p_text_hash);
    end if;
    if p_kind = 'sentence' then
      if not exists (select from gnomon.version v
                     where v.tenant_id = p_tenant_id and v.scope = p_scope and v.id = p_id
                       and v.edge_id is not null) then
        raise exception using errcode = '9GW01',
          message = pg_catalog.format('%s is not an Edge Version of Scope %s the caller sees',
                                      p_id, p_scope);
      end if;
      insert into gnomon.gap_failure as f (tenant_id, scope, version_id, error_code)
        values (p_tenant_id, p_scope, p_id, p_error_code)
        on conflict (tenant_id, scope, version_id) where version_id is not null
          do update set error_code = excluded.error_code, recorded_at = pg_catalog.now();
    elsif p_kind = 'summary' then
      if not exists (select from gnomon.node n
                     where n.tenant_id = p_tenant_id and n.scope = p_scope and n.id = p_id) then
        raise exception using errcode = '9GW01',
          message = pg_catalog.format('%s is not a Node of Scope %s the caller sees',
                                      p_id, p_scope);
      end if;
      insert into gnomon.gap_failure as f (tenant_id, scope, node_id, error_code)
        values (p_tenant_id, p_scope, p_id, p_error_code)
        on conflict (tenant_id, scope, node_id) where node_id is not null
          do update set error_code = excluded.error_code, recorded_at = pg_catalog.now();
    elsif p_kind = 'community' then
      if not exists (select from gnomon.community c
                     where c.tenant_id = p_tenant_id and c.scope = p_scope and c.id = p_id) then
        raise exception using errcode = '9GW01',
          message = pg_catalog.format('%s is not a Community of Scope %s the caller sees',
                                      p_id, p_scope);
      end if;
      insert into gnomon.gap_failure as f (tenant_id, scope, community_id, error_code)
        values (p_tenant_id, p_scope, p_id, p_error_code)
        on conflict (tenant_id, scope, community_id) where community_id is not null
          do update set error_code = excluded.error_code, recorded_at = pg_catalog.now();
    else
      if not exists (select from gnomon.search_text t
                     where t.tenant_id = p_tenant_id and t.scope = p_scope
                       and t.text_hash = p_text_hash)
         and not exists (select from gnomon.node_name n
                         where n.tenant_id = p_tenant_id and n.scope = p_scope
                           and n.text_hash = p_text_hash) then
        raise exception using errcode = '9GW01',
          message = pg_catalog.format('no text of Scope %s has the hash %s', p_scope, p_text_hash);
      end if;
      insert into gnomon.gap_failure as f (tenant_id, scope, text_hash, error_code)
        values (p_tenant_id, p_scope, p_text_hash, p_error_code)
        on conflict (tenant_id, scope, text_hash) where text_hash is not null
          do update set error_code = excluded.error_code, recorded_at = pg_catalog.now();
    end if;
  end
  $$;

-- Deletes the failure records of Scope `p_scope` the caller may write and
-- returns how many. With `p_kind` null it deletes every record of the Scope.
-- With a kind and no ID or hash, every record of the kind. With a kind and
-- the ID or the hash that names a gap, that gap's record (#39).
create function gnomon.reset_gap_failures(
  p_tenant_id uuid,
  p_scope text,
  p_kind text,
  p_id uuid,
  p_text_hash text
)
  returns integer
  language plpgsql volatile security definer set search_path = pg_catalog, pg_temp
  as $$
  declare
    v_count integer;
  begin
    perform gnomon.require_read_committed();
    perform gnomon.check_write_scope(p_tenant_id, p_scope);
    if p_kind is not null and p_kind <> all (array['sentence', 'embedding', 'summary', 'community'])
       or p_kind is null and (p_id is not null or p_text_hash is not null)
       or p_kind = 'embedding' and p_id is not null
       or p_kind is distinct from 'embedding' and p_text_hash is not null then
      raise exception using errcode = 'invalid_parameter_value',
        message = pg_catalog.format('%s %s %s does not name gaps', p_kind, p_id, p_text_hash);
    end if;
    perform gnomon.lock_scopes(p_tenant_id, array[p_scope]);
    delete from gnomon.gap_failure f
      where f.tenant_id = p_tenant_id and f.scope = p_scope
        and (p_kind is null
             or p_kind = 'sentence' and f.version_id is not null
                and (p_id is null or f.version_id = p_id)
             or p_kind = 'summary' and f.node_id is not null
                and (p_id is null or f.node_id = p_id)
             or p_kind = 'community' and f.community_id is not null
                and (p_id is null or f.community_id = p_id)
             or p_kind = 'embedding' and f.text_hash is not null
                and (p_text_hash is null or f.text_hash = p_text_hash));
    get diagnostics v_count = row_count;
    return v_count;
  end
  $$;

-- The failure records of Scope `p_scope` the caller sees, in the order of
-- the gap listing: by kind, then by ID or hash (#39).
create function gnomon.read_gap_failures(p_tenant_id uuid, p_scope text)
  returns table (kind text, id uuid, text_hash text, error_code text, recorded_at timestamptz)
  language plpgsql stable security invoker set search_path = pg_catalog, pg_temp
  as $$
  begin
    if p_tenant_id is null or p_tenant_id is distinct from gnomon.tenant_id() then
      raise exception using errcode = 'insufficient_privilege',
        message = 'the failure records are read only in the caller''s own Tenant';
    end if;
    perform gnomon.require_visible_scope(p_scope);
    return query
      select case when f.version_id is not null then 'sentence'
                  when f.text_hash is not null then 'embedding'
                  when f.node_id is not null then 'summary'
                  else 'community' end,
             coalesce(f.version_id, f.node_id, f.community_id), f.text_hash,
             f.error_code, f.recorded_at
      from gnomon.gap_failure f
      where f.tenant_id = p_tenant_id and f.scope = p_scope
      order by 1, 2, f.text_hash collate "C";
  end
  $$;

-- At commit: the failure record of a text goes when no search text and no
-- name row of its Scope has the text's hash any more. The trigger runs in the
-- transaction that deleted the last row, an Erasure's included, so no record
-- outlives its text. It reads every row of the Tenant, as the Erasure does
-- (0005), under the claims at commit, so it refuses a commit whose Tenant
-- claim is not the row's Tenant (`gnomon.refuse_changed_tenant`).
create function gnomon.forget_gap_failure() returns trigger
  language plpgsql security definer set search_path = pg_catalog, pg_temp
  as $$
  begin
    perform gnomon.refuse_changed_tenant('the forgetting of a gap failure', old.tenant_id);
    if exists (select from gnomon.gap_failure f
               where f.tenant_id = old.tenant_id and f.scope = old.scope
                 and f.text_hash = old.text_hash)
       and not exists (select from gnomon.search_text t
                       where t.tenant_id = old.tenant_id and t.scope = old.scope
                         and (t.text_hash = old.text_hash or t.embedded_hash = old.text_hash))
       and not exists (select from gnomon.node_name n
                       where n.tenant_id = old.tenant_id and n.scope = old.scope
                         and (n.text_hash = old.text_hash or n.embedded_hash = old.text_hash)) then
      delete from gnomon.gap_failure f
        where f.tenant_id = old.tenant_id and f.scope = old.scope
          and f.text_hash = old.text_hash;
    end if;
    return null;
  end
  $$;

create constraint trigger search_text_forget_failure after delete on gnomon.search_text
  deferrable initially deferred
  for each row when (old.text_hash is not null)
  execute function gnomon.forget_gap_failure();

create constraint trigger node_name_forget_failure after delete on gnomon.node_name
  deferrable initially deferred
  for each row execute function gnomon.forget_gap_failure();

-- The runner's own search path again (see pgvector's names above).
do $$
begin
  perform pg_catalog.set_config('search_path',
                                pg_catalog.current_setting('gnomon.saved_search_path'), false);
  perform pg_catalog.set_config('gnomon.saved_search_path', '', false);
end
$$;

insert into gnomon.schema_version (version, name) values (4, '0004_search');
