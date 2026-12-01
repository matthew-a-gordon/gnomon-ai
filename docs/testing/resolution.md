# Resolution

The full-text plan tests are described in [Full-text Search](full-text-search.md),
`support::vectors::load` in [Vector Search](vector-search.md) and the no-residue check in
[Erasure](erasure.md).

## Tests

- `crates/gnomon/tests/resolution.rs` is seam 1 for Resolution (ADR-0010, ADR-0012). A mention's
  text returns the Nodes whose current names and Aliases hold its words, ranked by BM25 per name,
  each with the name or Alias that matched, and a mention's embedding returns them by the stored
  embeddings of their names at full precision; the two halves are fused by reciprocal rank fusion
  with k = 60, and each candidate reports what each half found and at what rank. A Node both halves
  rank second outranks one a single half ranks first, even in a call for one candidate, and another
  Scope's names never change a score the caller sees. A name or Alias a later write replaced matches
  nothing, and nor does its embedding. A name of an earlier Valid time stays current unless the
  mention names a valid-at instant. A property a Kind marks as searchable is found by full-text
  Search and never by Resolution. A Node renamed in one call is found under its new name by the
  next, and within one transaction, through full text, before the new name has an embedding. A name
  whose text already has a full vector in the Scope, a Sentence's or another Node's name, is matched
  by vector with no embedding stored for it. Storing an embedding refuses a name no row of the Scope
  has, a Scope the caller cannot see and a vector Search would refuse. A replaced name's may be
  stored, and no mention matches it. Erasing an Episode deletes the name rows and full vector of an
  Alias only it gave and keeps a full vector another Node's name shares; erasing a Node deletes its
  names and their full vectors. The recall test loads 5,000 Nodes with one to three current names
  and some replaced ones through `support::vectors::load_names`, and compares recall@10 by Node with
  prototype 5's 0.97 within 0.05. The plan test counts the full-vector probes of the re-rank, 400 of
  one row each, with `enable_nestloop` on and off. Another (#122) loads the texts of the full-text
  plan tests and counts the index entries the full-text half reads of `gnomon.search_token`: the 410
  token rows of the mention's two words, those of Summaries among them, with `enable_nestloop` on
  and off. No test asserts timing.

## Resolution's names and the suites that load many

The search index trigger writes a Node Version's name rows in the write's own transaction, so a test
that inserts Versions with triggers off writes none. `support::vectors::load_names` inserts its
Nodes and Versions as the superuser with `session_replication_role = replica`, as `load` does, then
derives their name rows with `gnomon.index_node_names` and stores the embedding of every name
through `gnomon.store_embedding` as the Scope's worker. Those of replaced names are stored too, so a
search of replaced names would find them. The no-residue check treats the name rows of a recomputed
Version as it treats its search text and token rows: they must be exactly those its name and Aliases
give as they stand now.
