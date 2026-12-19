# Full-text Search

`support::branches` is described in [Vector Search](vector-search.md).

## Tests

- `crates/gnomon/tests/full_text_search.rs` is seam 1 for the full-text branch of Search (ADR-0010),
  through the one Search call with every other branch and signal weighted 0 (`support::branches`). A
  Node is found by a word of its name, and the score of a worked example is BM25's, ln 2. Only what
  a Kind marks as searchable is found: a marked property, one a child Kind inherits, the name, the
  Aliases and an Edge Kind's marked property. A property no Kind marks is never found, and nor is a
  property's name. An Edge Version is found by its Sentence once one is stored. A batch of writes in
  one transaction is found when it commits, and a Version the batch replaced leaves no token rows.
  Inside the write's own transaction its words are found already, and a rolled-back write leaves
  none. Results honour the valid-at instant and the known-at instant, the current belief among them.
  A Version written on a Store's one connection is found by the next call, while no gnomon table
  with a pgvector column holds a row. The ranking, every score included, does not change when a
  Scope outside the caller's allowed set gains Versions with the query's words, while a caller who
  sees both Scopes ranks differently. Erasing an Episode leaves none of its words found and the BM25
  counts as they were before it wrote, and the Version it reopens is found by its name. Erasing a
  Node lowers the counts of a Scope the caller cannot see, whose Edge it erases, and erasing a Scope
  leaves no count of it. Two raw transactions each write two Nodes of one Scope, the second Node of
  each saying the first word of the other, and neither ever waits on a lock of the other, which
  `pg_stat_activity` would show; four Stores writing Nodes whose names share words in one Scope at
  once all commit. A transaction that replaces a Sentence with a one-word one and names a new Node
  adds a text to the Scope while its words fall in one case and stay the same in number in another,
  and it commits in both. Two transactions that make the first writes to a Scope both commit: the
  second waits for the totals row the first has inserted and adds to it. An Erasure that removes a
  Scope's only text while another write to the Scope commits waits for that write and keeps its
  totals, and the count of a word both texts say. After each of these the stored counts equal the
  counts the token rows give, and no committed transaction's changes to them are left, which
  `support::erasure::assert_search_counts_match_the_token_rows` checks. It checks the Scope totals
  against the lengths in the search texts too. Six plan tests (#122, #86, #87) load 4,000 Nodes with a
  Summary each through `support::texts::load_plan_texts` and count one table's reads in one call,
  through `support::texts::reads_of_call`, at the default settings and with `enable_nestloop` off,
  which stands in for the planner's misestimates under RLS. `gnomon.search_full_text` looks up
  search texts by no sequential scan, and by 10 lookups fetching 10 rows for a word that 400 visible
  Versions and Summaries hold alike at a limit of 10, so it stops at the limit. For a word in 400
  texts and one in 10, it reads the rarer word's 10 token rows and looks the commoner one up by key
  in each of those 10 texts, and reads no other token row (max-score, #87). For two words in 400
  texts each, which max-score cannot prune, it reads one word's 400 rows, 40 lookups by key of the
  other, and then the 800 rows of both, and no row of another word. For those two queries it looks
  up search texts by key only: 10 lookups for the first, whose 10 texts it checks once, and 50 for
  the second, its best 40 and then the best texts until 10 are visible. It reads the one count of
  each word, and the Version or Summary of each of 10 results by key. An index-only scan fetches no row
  from an all-visible page, so all but the first test count the index entries read, and a scan of a
  whole index fails them too. Each fails when its lookup is turned back into a plain join. No test
  asserts timing. Another plan test (#86) gives the caller's transaction 5,000 count changes, and
  the branch must read only those of its Scope and its two query words, by key. Two plan tests
  (#561) do the same for the full-text half of Resolution, `gnomon.resolve_full_text`: it reads
  only its transaction's count changes of its Scope and its two mention words, and only the counts
  of those two words, by key.
- The same file tests the full-text branch against unpruned BM25 (#87), a function kept for tests
  only: `crates/gnomon/tests/support/bm25.sql`, which `support::bm25` creates in a schema of its
  own, so no migration ships it. It scores every text that holds a query word from all its words,
  with the same counts and the same expression, and adds a text's parts rarest word first, as the
  branch does, so scores compare to the last bit. Over 3,000 Nodes with Summaries, words drawn from
  a Zipf vocabulary of 300, and a third of the Versions and Summaries recorded later, 72 queries at
  limits of 10 and 100 (`gnomon.search` asks the branch for at least 100), at the current belief
  and at an earlier known-at instant, must give the same IDs, scores and order. Changing the test
  of a text that could still reach the threshold to leave out the other words' bounds fails it.
  Two tests reach the cutoff with a Scope of 20,500 texts in which one word is in all and another
  in 15,000, at a limit of 10: a caller of both Scopes gets the results of the rarer words alone,
  and the rarest word alone when every word is common, while a caller of only the small Scope,
  whose 45 token rows are far below M, gets unpruned BM25. So no result depends on a Scope the
  caller cannot read.

## Full-text Search's counts and the Sentences tests store

Four trigger functions maintain the search tables, each a definer that no role may execute
(ADR-0009). `gnomon.index_changed_search_texts` writes the search texts and token rows. It reads
each source under the caller's claims, so it refuses one those claims do not show rather than index
nothing. `gnomon.record_search_count_delta` records what a change to the token rows does to the BM25
counts, `gnomon.apply_search_count_delta` applies those records to the counts, and
`gnomon.delete_unused_vector` deletes a full vector that nothing uses. Where a test inserts sources
with triggers off, `support::vectors::index` then writes their search texts through
`gnomon.index_search_text`, the function the index trigger calls, with the claims of the Scope's
worker. Tests store Sentences through
`gnomon.store_sentence`, as the Scope's worker with `World::store_sentence_in` or as an end user of
the Scope with `support::store_sentence`.

A write records its changes to the counts in rows of its own transaction, and a deferred trigger
applies them at commit in key order and deletes them. So a test that reads the counts inside the
write's transaction sees them unchanged, and Search adds the transaction's own changes to them. The
Erasure suites leave the counts out of their before-and-after row comparisons and recount them from
the token rows instead.
