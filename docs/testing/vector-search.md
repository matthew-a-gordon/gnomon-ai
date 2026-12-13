# Vector Search

The full-text plan tests are described in [Full-text Search](full-text-search.md).

## Tests

- `crates/gnomon/tests/vector_search.rs` is seam 1 for the vector branch of Search (ADR-0010). A
  search is the one Search call with every other branch and signal weighted 0. A Node Version is in
  the gap listing with its text and hash, and is found by vector once the one call stores that
  text's embedding, and not before. A Node Version's text is its marked strings and numbers in mark
  order, one on each line, those inside lists and objects among them, and a text that is empty or
  only white space is no gap. The tests compute every hash without the Store's function. A second
  Node with the same text, a Refinement and a Node written later share the full vector stored first,
  whatever vector a later call passes, and none is a gap. One call attaches a vector to a Node
  Version, an Edge Version's Sentence, a Summary, a Community and a name that share its text. The
  same text in another Scope stays a gap, even for a caller who writes both Scopes, its rows get no
  bits, and it takes a full vector of its own. A write and a store of the same text in two open
  transactions leave the new row without bits. It is a gap, and the next call attaches the vector
  stored first. No call leaves a full vector that no row uses. The test covers a refused hash, one
  transaction that stores a vector and replaces its text as a Node, a Summary, a Community and a
  Sentence, a write of the same text again, a replaced Sentence, a rename, a Retraction and three
  Erasures. A vector goes at commit when a transaction drops its other uses, by a Sentence or an
  Erasure, and then replaces the text of its own that kept it, a Summary or an Alias. Two
  overlapping transactions that each drop one of its last two uses delete it. The test runs every
  pair of a replaced Sentence, an Erase Edge and an Erase Episode, under the database's default and
  again with `default_transaction_isolation` set to each higher level, since the Store opens every
  transaction at READ COMMITTED whatever the default (ADR-0026). Another test runs two Erase
  Nodes whose Edges are in a Scope the caller cannot see. An Erase Episode and an Erase Node that
  each want a vector the other uses do not deadlock: the Erase Node fails with a serialization
  failure, and erases the Node when it runs again. A write that takes a vector another transaction
  deletes, a Sentence or an Erasure that deletes one another transaction takes, and a call that
  stores an embedding whose stored vector is deleted meanwhile each succeed when the Store runs the
  call again. With both foreign keys to a full vector renamed in the test's database, each statement
  that can fail on them returns `Error::Conflict` with SQLSTATE 40001 to a caller's `Transaction`:
  a search text and an Alias's name row that take a vector another transaction deletes, a delete of
  a vector another transaction took, and bits given to a row from a vector another transaction
  deletes. In raw SQL, a Sentence that takes a deleted vector fails with 40001, and the message names
  the vector's hash (ADR-0032). A Sentence replaced while its Version is closed does not deadlock, and one stored
  while its Edge is erased waits and is refused. The same text in another Tenant takes no vector.
  The top K come back nearest first at full precision, each distance within 1e-5 of the exact cosine
  distance an oracle computes in the test. Results honour the valid-at and known-at instants, a
  Version closed by a later write after its embedding was stored among them. A Version is found at
  the start of its Valid time and not at the end. An Edge Version has no
  text to embed until its Sentence is stored. A wrong length, a zero vector, a NaN or infinite
  element, a limit below 1 and a Scope the caller cannot see are refused. Recall@10 is measured on
  clustered synthetic 1,536-dimension vectors drawn as prototype 5 drew them: a Scope of 1,000 texts
  inside a Tenant whose other Scope holds 9,000 near the same subtopics, at prototype 5's "now" and
  its past known-at, for the small Scope and for both. The exact top 10 comes from the vectors the
  test generated, and each recall must be within 0.05 of prototype 5's 1.00; the test prints each
  value and the server's pgvector version. A second recall test (#86) loads Versions, Summaries and
  Communities of one Scope near the same subtopics, 1,500 texts of Versions and 1,000 rows of each
  of the other two. It compares `Caller::search` by vector alone with the exact top 10 of all three
  together, at the same two As-of instants. The recall of all three and the recall of each type's
  own rows among those top 10s must each reach the same threshold. The plan test loads 1,000 texts
  in one Scope and reads `pg_stat_xact_user_tables` before and after one search in the caller's
  transaction: the full-vector table must be read by exactly 400 index scans fetching 400 rows and
  no sequential scan, at the default settings and with `enable_nestloop` off, which stands in for
  the planner's one-row misestimate under RLS. It fails if the re-rank's primary-key pin is dropped.
  Another (#86) stores ten vectors of Versions and ten of Summaries among the texts of the full-text
  plan tests, and searches near each group. It counts the index entries read: the scan of the 20
  rows with bits, then one lookup by key of each result's search text and of its Version or Summary.
  Four more plan tests (#86) count index entries and probes. With bits on every row, the bit scan
  must read the covering index and fetch no row but those of the results. With 8,000 texts and 4,000
  names embedded and no statistics, replacing one Sentence must read the full vectors, the search
  texts and the names only by key, and so must writing one Summary. One pool of 400 candidates, or
  the limit when that is larger, must cover Versions and Summaries together. No test asserts timing.
  Erasing an Episode deletes the search texts of the Versions, Summaries and Communities it erases
  or recomputes and the full vectors only they used, and keeps one a surviving Version shares.
  Erasing a Node deletes the full vectors of its Edges and its Summary in a Scope the caller cannot
  see, and keeps the one another Edge of that Scope shares.

## Vector Search's embeddings and the suites that load many

The functions that use pgvector keep the search path `pg_catalog, <pgvector's schema>, pg_temp` that
`0004_search.sql` sets, so the suites run unchanged whether pgvector is in `public` or in
`extensions`. A test that calls a pgvector function itself as the superuser looks the schema up in
`pg_extension`.

The recall and plan tests load thousands of Versions through `support::vectors::load`, and Summaries
and Communities through `load_derived`. Both insert the rows as the superuser with
`session_replication_role = replica`, because only that gives them a past Recorded time, and write
their search texts through `support::vectors::index`. They then store every embedding through
`gnomon.store_embedding` as the Scope's worker, so the vectors pass every check a caller's do. A
test that stores an embedding names its text: `support::vectors::embed_text` hashes the text without
the Store's function, and `embed_every_gap` fills every missing embedding the gap listing gives.

At commit, a trigger checks, under the claims set then, each full vector the transaction stored, and
each that a row deleted by a foreign key used, and deletes it if nothing uses it. It refuses the
commit when those claims do not show the Scope. A loader that inserts full vectors as the superuser
sets the claims of the Scope's worker first.

The Store has no call for one branch of Search. `support::branches` makes the one Search call with
every other branch and signal weighted 0, and returns the branch's own rank, score or distance for
each Version. The recall test takes about 75 seconds in a debug build, most of it generating 10,000
vectors and storing them.
