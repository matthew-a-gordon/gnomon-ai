# The SQL boundary

- `crates/gnomon/tests/sql_boundary.rs` is seam 2: adversarial tests that connect as a caller role
  with claims set, bypassing the Rust core. No caller role, and not the login role, holds an INSERT,
  UPDATE, DELETE or TRUNCATE privilege on any gnomon table or column, whether or not default
  privileges grant callers everything first, and each caller role executes exactly the read
  functions, the helpers they call and the write functions the test lists (#81). Among the helpers
  is `gnomon.check_write_scope`, the check every write function runs first, which `maintain` runs as
  the caller before its first model call. Called directly, it passes for a Scope the caller may
  write and refuses another Tenant and a Scope the caller cannot see (#49). It asks
  `gnomon.require_writable_scope`, as the four Erasures do, and the gap reads ask
  `gnomon.require_visible_scope`. Both refuse a Scope that is not known to be among the caller's,
  as with a JSON `null` in the claim, as they refuse an absent one (ADR-0024). The write functions
  are definers owned by `gnomon_writer`, and Kind registration, the merge-rule setter and the four
  search index trigger functions are owned by `gnomon_definer`. The four Erasures are definers owned by
  `gnomon_eraser` (#83). The three roles are NOLOGIN and NOINHERIT, cannot bypass RLS, own no table
  and are members of no role, and no caller role belongs to any of them. `gnomon_definer` holds no
  write privilege on the Episodes, Versions, Citations, Contributions, statements, bound statements
  or Episode Retractions. Every policy reads only the caller's Tenant and allowed Scopes, but two
  kinds: the eraser's, which check the Tenant alone, and the search index trigger's on the BM25
  counts of its own transaction. Every gnomon function sets a search path that starts with
  `pg_catalog` and ends with `pg_temp`. `gnomon.search`, `search_full_text`, `search_vector` and
  `resolve_full_text` set `jit = off` as well (#122, and #86 for `search_vector`), and the catalog
  test fails if one of them does not. Temporary domains a caller names like built-in types run
  nothing of the caller's as `gnomon_definer`, `gnomon_writer` or `gnomon_eraser`, through Kind
  registration, the merge-rule setter, recording an Episode, creating and writing a Node, which
  fires the search index trigger, a Summary and an Erasure. With default privileges that grant
  callers everything on tables, sequences, functions and schemas, the last file's revoke block
  leaves the grants a chain without them has. Acting as `gnomon_writer`, a transaction can delete no
  committed Version, Citation, Summary, Community, member or Citation of either, can reopen or move
  no closed Recorded time, can close an open one only at its own start, and can change no value,
  Recorded-time start or closing mark, while it may delete the rows its own write made and reopen a
  Version it closed itself. A restore with pg_dump keeps old transaction marks that a later
  transaction's id can equal, so the tests give committed rows the writer's own id as their mark, as
  the superuser can with triggers off, and show the writer still deletes none of them, reopens no
  closed Version among them, and closes and keeps the Version, Summary or Community its write
  replaces or ends. They show that no Citation or member joins a Summary or Community so marked,
  that a Version recorded or closed after the transaction started still refuses the write, and, with
  no restored marks, that a transaction deletes and reopens the rows it wrote itself (#487, #488).
  The writer's inserts meet the checks the write functions make first: no Citation of a closed
  Version, no Sentence of a Node's Version, no statement's Contribution that differs from
  the statement, no bound statement naming another Node or Edge than its Contribution's, and no
  statement while another transaction holds its Node's lock. The checks it calls find nothing of
  the caller's when they name another Tenant. No function commits a Summary or Community without a Citation, or a
  Community without a Node, even when the claims change before the commit (#75), and the write,
  patch, Retract Episode and Erasure paths commit only Versions that Episodes cite. For bound
  statements they show that a caller cannot state a bound across a Tenant or Scope or of closed
  history, that a Refinement rewrites no committed Version and adds no right to any caller, and that
  a stated bound is the start of its period in UTC whatever the session's time zone. For ranked
  merge they show that no caller can set a Kind's merge rule until the deployment grants
  `gnomon.set_merge_rule`, and then only in its own Tenant. No caller role can insert or update the
  merge rule a Contribution or bound statement records, and no write function takes one (ADR-0055).
  No read function returns a Version's merge rule, and none returns whole Version rows, read from
  the catalog (ADR-0055). The merge, its compute step, the write path's recompute and an Erasure's
  replay take no rule, and no function reads a Kind's rule at a past Recorded time. The compute
  step, `gnomon.merge_candidates`, is granted to `gnomon_writer` and `gnomon_eraser` alone, as the
  merge is, runs as the invoker and is `stable`, read from the catalog.
  For tenancy they show that no caller role can switch the mode or write the tenancy row, that in
  multi-tenant mode claims that bind no Tenant reach no row of the former default Tenant, and that
  after the switch the first Tenant's claims see every row of every table with a Tenant, read from
  the catalog. For Edges they show that
  a caller cannot join a Node in another Tenant or in a Scope it cannot see, and that the foreign
  keys refuse a cross-Tenant endpoint even with the insert trigger off; that no caller reads or
  traverses another Tenant's or Scope's Edges, or reads an Edge that names a Node outside its
  Scopes. For the reserved Edge Kinds they cover both Kinds and both caller roles. A caller cannot
  join a Node of another Tenant or of a Scope it cannot see, or a Node to itself. Creating one from
  the higher Node ID stores the lower as the source, and creating it again in either order returns
  the Edge there is. The same pair in another Scope is an Edge of its own, which a caller of the
  first Scope alone neither reads, traverses nor collides with. Another Tenant reads neither Edge
  and cannot address them through its Nodes. With the grant to register Kinds, no caller registers,
  redefines, reuses or specializes either name, or sets its merge rule, and no caller turns off the
  trigger that refuses the names. For statements they show that no caller states about another
  Tenant's or Scope's Node, a closed Version or another Node's Version, and that a Correction closes
  the earlier Version with no way to reopen or rewrite it. For Retract Episode they show that it
  deletes no committed row and closes a Version in Recorded time only, and that no caller retracts
  an Episode of another Tenant or in a Scope it cannot see. For Erasure they show that the
  migrations grant `gnomon.erase_episode` to no role and hand it to `gnomon_eraser`, that a caller
  without the grant cannot erase, that a caller with it cannot erase in another Tenant, with claims
  of another Tenant, or an Episode of another Tenant or of a Scope it cannot see, and that nothing
  is deleted when it is refused. They also show that a caller cannot forge the bypass Erasure has:
  it cannot become `gnomon_eraser`, `gnomon_definer` or `gnomon_writer`, no setting turns
  `gnomon.running_as_eraser()` on and no caller may even call it, Erasure's parts and the shared
  merge are refused to it, and after an Erasure in its own transaction it still cannot delete or
  rewrite what the Erasure replayed. No role can update an Episode, not even the eraser, which may
  lock one for an Erasure, or the migrating role, which owns the table. Last, an Erasure refuses a
  transaction that already wrote what the Episode touched. For erasing a Node, an Edge or a Scope
  they show that the migrations grant
  `gnomon.erase_node`, `gnomon.erase_edge` and `gnomon.erase_scope` to no role and hand them to
  `gnomon_eraser`. A caller without the grant cannot run them. A caller with it cannot erase in
  another Tenant, under another Tenant's claims, or in the nil Tenant. It cannot erase another
  Tenant's Node or Edge by its ID, or a Node, an Edge or a Scope it cannot see, an Edge of a hidden
  Scope that joins its own Node among them. Nothing is deleted when an Erasure is refused. No caller
  can call Erasure's shared parts. After an Erasure that erased an Edge of a Scope the caller cannot
  see, the result does not name it. In the same transaction the caller still sees nothing of that
  Scope and still cannot erase its other Edges. Once the Erasure commits, the Edge is gone. For
  full-text Search they show that no caller reads another Tenant's or Scope's search texts, token
  rows or BM25 counts, directly or through `gnomon.search_full_text`, and that the counts a caller
  reads are its own Scope's. No caller writes a search text, a token row, a count or a change to the
  counts, as its own statement or from a trigger of its own on a temporary table, and no caller
  calls the functions that write or delete the search texts and token rows.
  Every read that a caller role may execute and that takes a Tenant, taken from the catalog, returns
  rows to a direct call naming the caller's own Tenant and none to one naming another, or refuses
  it (42501 or 9GT02), under both caller roles, with the other Tenant's ids passed beside the
  caller's. The data gives each read rows of its own: Nodes, Edges, a Correction, a Summary, a
  Community, stage records, embeddings, gaps and a gap failure. A read the catalog lists that has no
  call in the test fails it (#200).
  `gnomon.delete_unused_vector`, `gnomon.apply_search_count_delta`,
  `gnomon.record_search_count_delta` and `gnomon.index_changed_search_texts`, the four search index
  trigger functions, one for each job, are definers owned by `gnomon_definer` that no role may
  execute, so no caller attaches one to a table. The same test lists each trigger that calls a
  function of `gnomon_definer`, with its table and the function of its job, and the caller roles
  hold SELECT on the five tables and nothing else. The catalog test names the definer's two policies
  on the counts: it changes the counts only of a Scope whose changes its own transaction recorded,
  and records only its own transaction's changes, and every writer policy needs the Scope in both
  the allowed and the writable Scopes. The three commit-time cleanups that read their rows under the
  claims at commit, the count apply, `gnomon.forget_gap_failure` and
  `gnomon.request_maintain_after_erasure`, each call `gnomon.refuse_changed_tenant`, an invoker that
  reads no table and that only `gnomon_definer` and `gnomon_eraser` execute (ADR-0056). A test lists
  the deferrable triggers from the catalog and fails for one that is neither of these nor named as
  following another rule (the vector cleanup, which refuses a change of either claim, and the two
  invoker checks of a concurrent write). Another fires each trigger alone, with the other cleanup
  triggers turned off in its own transaction. After the write it changes the claims to another
  Tenant's, with the Scope and with none, and to claims that bind no Tenant, and expects `42501` and
  the rows as they were. A superuser's delete by hand with no claims is refused the same way. A
  change of the Scope claim alone commits and the work is done (#75). For the search texts, their
  token rows and their full vectors
  (#86), a test reads each table directly as each caller role, under the claims of each
  Scope of two Tenants and of no Scope. It asks for the rows of one Tenant and Scope at a time, the
  search texts of Versions, of Summaries, of Communities and those with bits each on their own. A
  caller of another Tenant or another Scope sees no row, and one of that Tenant and Scope sees them
  all. Vector Search through `gnomon.search_vector` returns only the caller's own Tenant and Scope.
  Through `gnomon.store_embedding` no caller stores a vector in another Scope or Tenant, in none, or
  for a text that only another Scope has. As the writer role itself, an update can change only the
  bits of a search text. It is refused where the row's own Scope has no vector of the text though
  another Scope does, and it leaves the bits of the stored vector whatever it supplied. A
  transaction that stores a vector, or replaces a source it wrote itself that used one, and then
  sets claims that do not show its Scope cannot commit. So no commit skips the check for an unused
  vector. On the search texts, callers hold SELECT, the writer SELECT and UPDATE of the bits, the
  definer SELECT, INSERT and DELETE, and the eraser SELECT and DELETE. On the token rows the writer
  holds nothing and the others the same. On the full vectors, callers hold SELECT, the writer SELECT
  and INSERT, and the definer and the eraser SELECT and DELETE. No caller may execute the trigger
  functions. The eraser's policies are the only ones on the three tables that reach beyond the
  caller's Scopes. With pgvector in a schema of its own, which the caller roles could not reach
  before the files ran, the store call and the search work, and a caller whose search path puts a
  look-alike `binary_quantize` first still gets the same result. For stage records they show that no
  caller reads another Tenant's or Scope's stage records or usage counts, directly or through the
  read functions; that no caller writes one through `gnomon.stage_pending`, `gnomon.add_stage_usage`
  or `gnomon.finish_stage` for another Tenant's or Scope's Episode; and that a claim, by a user or a
  worker, naming another Tenant or another Scope's Episode, or under claims that bind no Tenant or
  Scope, claims nothing and leaves those records pending. For Summaries and Communities they show
  that each caller sees only its own Tenant's and Scopes' rows, and that no caller may run the
  Summary deletes, while an Erasure of a Node removes its Summary in a Scope the caller cannot see
  and not the Summary of a Node it did not erase. For Resolution's name table they show that a
  caller reads only its own Tenant's and Scopes' name rows and resolves only those; that it writes
  no name row in any Scope, either as its own statement or from a trigger of its own on a temporary
  table, nor calls the functions that derive the rows; that `gnomon.store_embedding` refuses a name
  of another Scope or Tenant, and one the caller's Scope does not have; and that callers hold SELECT
  alone, the writer SELECT and UPDATE of the bits, the definer role SELECT, INSERT and DELETE, and
  the eraser SELECT and DELETE, with the eraser's policy the one that reaches every Scope of the
  Tenant. The pgvector-schema test also resolves a name, so the definer role reaches pgvector's
  schema. For Search they show that a caller finds only its own Tenant's and Scopes' Versions,
  Summaries and Communities through `gnomon.search`, and nothing when the call names another Tenant.
  `gnomon.search`, `search_full_text`, `search_vector`, `read_summaries` and `read_communities`
  refuse a valid-at of `infinity` or `-infinity` with 22023 and a message naming the value, for a
  user and a worker (#135). At the largest finite `timestamptz` each finds the Summary or Community
  of the caller's Scope.
  No caller writes a Summary's search text, token row or vector, as its own statement or from a
  trigger of its own on a temporary table, or attaches the search index trigger to a table of its
  own. `gnomon.search_texts`, which gives a source's text and which callers run for the gap listing,
  returns only texts of the caller's own Tenant and Scopes. Last, raw `gnomon.search` calls as a
  caller of one Scope return the same rows, every score, rank and count included, after another
  Scope gains Episodes, Edges from the caller's Node and a Summary of it, while a caller of both
  Scopes gets different ones. For Sentences and the gap listing they show that a caller stores a
  Sentence only of an Edge Version it sees, through `gnomon.store_sentence`: another Tenant's or
  Scope's Edge Version, a Node Version, no Version and a text with no word are refused, and another
  Tenant's and Scope's Sentences are not there to read. Storing and replacing writes no Version and
  changes no Recorded time or transaction mark. Replacing its Sentence removes the old text's bits
  and full vector in the same transaction, so vector Search no longer finds it. The same text's
  embeddings in another Scope and another Tenant stay, and no row of any table names the old text
  with the Version. The gap listing of a caller of one Scope, or of two, names only rows and texts
  of its own Tenant and Scope, each missing embedding by its text and that text's hash alone, though
  the other Scope has a Version without a Sentence. A Scope it cannot see, another Tenant, claims of
  no Tenant and a page token of no kind are refused, and so is a token of a missing embedding with
  an ID or without a hash, and one of another kind with a hash or without an ID. The writer holds
  SELECT on `gnomon.sentence`, INSERT on its four columns and UPDATE of the text alone, and no
  DELETE or TRUNCATE on the embedding tables. `gnomon.store_sentence` is a definer and
  `gnomon.list_gaps` an invoker, both with the search path `pg_catalog, pg_temp` and executable by
  the two caller roles alone.
