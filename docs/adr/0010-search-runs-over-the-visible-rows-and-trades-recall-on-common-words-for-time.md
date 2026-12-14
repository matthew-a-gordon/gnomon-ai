---
status: accepted
---

# Search runs over the visible rows and trades recall on common words for time

The Store's Search returns candidates from three branches, each an invoker function under RLS at the As-of instants: vectors, full text and graph neighbourhood. It fuses them with reciprocal rank fusion, and the Pipeline reranks the fused list with its reranker model.

- The vector branch is exact over the rows the caller can see.
  - Each Node Version, Edge Version, Summary and Community has one search text row (#86), described below. It holds the `bit` form of its text's vector, from `binary_quantize`, and the four time columns, in a covering B-tree on `(tenant_id, scope)`.
  - The full vector is stored once for each distinct text in a Scope, keyed by a hash of that text. Versions, Summaries, Communities, and Node names and Aliases share it.
  - The top 400 by bit distance are re-ranked at full precision. They are one pool of candidates across Versions, Summaries and Communities, which therefore compete for its places.
- The full-text branch reads a token table maintained by trigger in the write's transaction, through a B-tree on leakproof equality. One token table covers every search text. Its BM25 counts are kept per Scope and summed over the caller's allowed Scopes.
- The full-text branch bounds the work it spends on common words. This is built (#87), in `gnomon.search_full_text`, whose comment gives the detail.
  - It prunes by max-score first. A word's BM25 contribution is at most its idf times (k1 + 1), so a text that holds only common words is skipped when that bound is below the k-th score so far. The top k is identical to unpruned BM25.
    - The words are scored rarest first. The k-th score so far is the k-th best whole score of the best 4k texts by score so far that are visible at the As-of instants. It comes from visible texts only, so it is never above the k-th score of the result.
    - The other texts that could still reach it get the commoner words one at a time, each by a lookup by key of one token row, and a text drops out once it cannot reach it.
    - A text's score adds its words' parts rarest word first, the word breaking a tie, on every path, so the scores equal unpruned BM25's to the last bit.
  - It counts what it would read before it reads each word's token rows and before each round of lookups: a word's document frequency in token rows, summed over the caller's allowed Scopes, and one row for each lookup. If that is more than M token rows, it falls back to a cutoff: it drops each word that is in more than X% of the caller's texts. If every query word is above X, it keeps the rarest one. A query of one word is always scored whole.
    - The count is of the plan the branch would settle on, not of all it has read. The lookups that give the best 4k texts their other words are counted after they run, and they are at most 4k for each other word. When the branch scores one more word, it reads the earlier words' token rows again. So M bounds the token rows of the plan it keeps, and a query can read more than M in all before the cutoff applies.
    - "The caller's texts" are those the stored counts give: every search text of the allowed Scopes at every time, with the caller's own transaction's changes, the counts BM25 uses. A count of the texts visible at the As-of instants would cost a read of each, which is the work the cutoff avoids.
  - X and M are constants in the migrations, set by measurement. They are not parameters of Search. M is 12,000 token rows and X is 10%.
  - A Search result does not say whether the cutoff applied.

We chose this because, under RLS, only a leakproof condition can be an index condition (ADR-0004). A vector index scan applies Tenant, Scope and As-of only to the rows it returns. Prototype 1 found HNSW recall@10 of 0.13 for a 100-row Tenant in a 1M-row table. GIN on `tsvector` is not used at all, because `@@` is not leakproof. One plan shape gives exact recall for every Tenant and Scope on core Postgres with pgvector alone, which Supabase and DigitalOcean require: neither offers VectorChord or a BM25 extension. Background and sources are in `docs/research/search.md`.

## Considered options

- HNSW with iterative scans, routed by visible-set size to an exact path for small Tenants. That means two plan shapes, and recall that falls as the table grows.
- A table hash-partitioned by Tenant. The partition count is fixed in the migration chain (ADR-0006), recall falls as partitions grow, and a small Scope inside a large Tenant is still post-filtered.
- Extension fast paths: pgvectorscale labels, VectorChord, AlloyDB ScaNN, pg_search. Each needs its own conformance suite, and on Supabase and DigitalOcean they buy little or nothing.
- A `SECURITY DEFINER` full-text function using GIN. A definer owned by the tables' owner or by a `BYPASSRLS` role escapes row-level security, so its own Tenant check would be the only barrier between Tenants on that call. A definer that stays under row-level security, as gnomon's do (ADR-0009), gains nothing: `@@` is not leakproof, so it still cannot be an index condition.
- BM25 statistics per Tenant. Ranking would reveal how often a term appears in Scopes the caller cannot read.
- An embedding per Node with a time filter. A past read would rank a Node by what it says now.
- One set of token tables, vector tables and functions for Versions and another for Summaries and Communities. This is what #86 replaced. Each had its own pool of 400 candidates, so the one pool can order vector results differently.
- A pool of candidates for each source. It keeps each source's recall apart, at the cost of one scan and one re-rank for each.
- `halfvec`. Measured no faster than full vectors, at 7.1 GB more storage.
- A document-frequency cutoff alone, with no max-score pruning. It is simple and bounded, but it changes ranking for every query that holds a common word, including questions whose rare words would have decided the top k.
- Scoring only the rarest N query words. It is bounded, and it changes ranking for long queries.
- A stop-word list. It depends on the language, and the token table uses the `simple` configuration so that every language splits the same way.
- A looser budget for natural-language questions. `context` sends them on every call, so the budget would no longer measure the normal case.

## Consequences

- Measured on 1.8M embeddings, the whole fused Search took 66 ms at p95 for 50,000 visible rows and 167 to 204 ms for 200,000. The budget is 100 ms at p95 up to 50,000 visible rows and 250 ms up to 200,000.
- That measurement used a query word found in one text. With realistic word frequencies, a natural-language question took 526 ms at p95 for 50,000 visible rows and 1,820 ms for 200,000 (#87). The budgets apply to every query class of the performance suite, natural-language questions included.
  - After the full-text branch read by key (#122), a rare word took 59 to 60 ms at p95 at 50,000 visible rows and 182 to 186 ms at 200,000, and a mid word 60 to 61 ms and 190 to 191 ms, on both images. The performance suite asserts the budgets for those two classes. A common word still took 203 to 206 ms and 822 to 828 ms, and a natural-language question 282 to 285 ms and 1,167 to 1,175 ms.
  - After #86, two of the five runs on Supabase at 200,000 rows with realistic words missed a budget. The human accepted this, and the budgets stay. See "Timings before and after #86" below.
  - The max-score path is tested against an unpruned BM25 function kept for tests only: the top k must match in IDs, scores and order.
  - The cutoff path changes ranking on purpose. Its recall@10 against unpruned BM25, over the full-text branch alone, must be at least 0.9. That floor is lowered only after a measurement is reported.
  - If the budgets are still missed with both paths, the next option is a decision of its own, not a wider cutoff or a looser budget. The `SECURITY DEFINER` function using GIN, judged against the threat model of #81, is the option to revisit.
  - Resolution's full-text half keeps exact BM25 with no cutoff, because a missed candidate can create a duplicate Node. If it misses a budget, max-score pruning is the only allowed change.
  - #87 set M to 12,000 token rows and X to 10%. With them, a natural-language question met both budgets on both images: 78 to 82 ms at p95 at 50,000 visible rows and 228 to 234 ms at 200,000, against 385 to 388 ms and 1,139 to 1,150 ms before. Its recall@10 was 1.0 at 50,000 rows and 0.971 at 200,000. Rare and mid words met their budgets with no change outside the noise. See "Timings before and after #87" below.
  - By reading the design, it does little for a query of one common word: there is no rarer word to prune against, and the cutoff keeps that word. So #87 measures and records the realistic common word, and does not stop when it misses a budget. We judge it on #87's final timings. By the maintainer's decision, #87 did not measure the suite's number-word `text` query, and this record makes no claim about its time after #87. This is an exception to the two statements above that the budgets apply to every query class.
  - Resolution's full-text half has no budget, so #87 leaves it unchanged, although a common name word took 0.6 to 3.5 s at p95 there after #86.
- Larger visible sets need an approximate path: a static partial HNSW index on current Versions with an iterative scan. It is planned, not built. Running the three branches concurrently on separate connections may be enough first, and is to be measured before HNSW is added.
- The pgvector floor is 0.7.0. It becomes 0.8.0 if the HNSW path is added.
- Embeddings arrive after the write commits. The Pipeline adds them, and the token table covers the gap because it is written in the write's own transaction.
- Resolution searches a current-only partial index of Node names and Aliases.
- Edge Versions are searched through their Sentence. Summaries and Communities are searched. Episodes are not searched; they are reached through Citations.
- Search, its full-text and vector branches, `read_summaries` and `read_communities` refuse a valid-at of `infinity` or `-infinity` (#135). Only raw SQL can send these values, because no `Timestamp` holds them. Before #135, Search returned nothing at `infinity`, while the two reads still returned rows. A Summary's search text ends its Valid time there.
  - The SQLSTATE is 22023, `invalid_parameter_value`, the one Search already gives for a null valid-at. The message names the value sent: "a Search needs a finite valid-at instant, not infinity", or "a read of Summaries" or "a read of Communities" in place of "a Search".
  - Every finite instant behaves as before. The largest `Timestamp` finds the open Versions, the Summaries and the Communities. The smallest, in 10000 BC, is before the first instant a `timestamptz` holds, so Postgres refuses the parameter with 22008 before Search runs.
- The embedding dimension is stated once, in `gnomon.embedding_dimension()`, which a consumer edits before applying the files. See the amendment below.
- There is no adjacency table. The neighbourhood branch reads `gnomon.edge` and `gnomon.version` under RLS, through the `edge_source` and `edge_target` indexes on `(tenant_id, source_id, scope)` and `(tenant_id, target_id, scope)`, and the fused Search is measured with it against the budgets above. Two runs after #86 missed one (see "Timings before and after #86"). An adjacency table with one row per Edge Version and direction was planned and not built. The performance suite holds no Node with more than 2 Edges, so its budgets say nothing about hubs. A measurement after #86 did not use the suite. It ran the SQL functions as a caller role under RLS on `pgvector/pgvector:pg17`, over 50,000 Nodes and 55,000 Edges, with 5 hub Nodes of 5,000 Edges each and 1 to 4 Citations per Edge. One hub took 110 to 126 ms in the neighbourhood branch alone, and five hub seeds took about 555 ms, against a fused budget of 100 ms at this size. Connectedness over five hubs among 50 candidates took about 210 ms. Counting mentions for every Edge that joins the Node took about 71 ms of one hub's time, because the branch counts them all and keeps 50 only after that. So the budgets hold for graphs without hubs, and a Node with thousands of Edges misses them. An index is not the fix: `version_edge_as_of` already covers the Version probe. A stored mention count would be wrong for past reads, as the entry below says. We ship with this limit. Issue #72 stays deferred and reopens when a consuming application's graph holds a Node with thousands of Edges. A cap on the Edges examined per Node is the fix to weigh then, and it changes which Edges a hub follows.
- Neighbourhood expansion defaults to depth 1, with a maximum of 2. It keeps at most 50 Edges per Node, choosing the most-mentioned at the As-of instants, with Edge ID as the tie-break.
- Mentions and connectedness are two more fused lists. Mentions counts the Episodes citing a candidate. Connectedness counts its Edges.
  - Both are computed at search time over the visible rows. Stored counters would leak across Scopes and be wrong for past reads.
  - They only reorder candidates the other branches found, so a hub cannot enter on popularity alone.
  - Their weights are set per query.
- Under RLS the planner estimates one row for every scan, so join shapes flip on small differences. The re-rank is pinned to primary-key probes. Unpinned, it scanned every full vector in the visible set: 660 ms against 96 ms.
- The full-text branch is pinned to lookups by key too (#122). `CODING_STANDARDS.md` makes this the rule for SQL read functions.
  - It reads the token rows of each query word by one lookup, and so does Resolution's full-text half.
  - It takes the scored texts best first, ID breaking a tie, looks each one up by key, checks it at the As-of instants, and stops once the limit is visible.
  - Joined instead, the planner took 49 scored rows for 2,868 and hashed them against a sequential scan of 111,346 Versions: 90 of 91 ms. The planner expects 1,000 query words, so the `analyze` sample decided between reading every Summary token row and lookups by key: on identical data at 50,000 visible rows, 9 of 14 samples gave the read of all 433,121 rows, about 197 ms, against about 16 ms.
  - The known cost, accepted: the early stop looks up every scored text when almost none is visible at the As-of instants. With no matching Version visible, a common word took 348 ms at 50,000 visible rows and 1.7 s at 200,000, against 9 ms and 35 ms joined (#122). With no text visible it took 217 to 219 ms at 50,000 once it looked up search texts (#86). With about 1% of the Node Versions visible it was no slower than the join.
- Search, both its branches and Resolution's full-text half run with JIT off: `gnomon.search`, `search_full_text`, `search_vector` and `resolve_full_text` each set it (#122, and #86 for `search_vector` and for the functions as they are now). At 200,000 visible rows the full-text branch's plan cost made JIT inline and optimise it: 218 ms against 3.6 ms without. Resolution's full-text half took 444 ms against 1.7 ms for a rare name word. JIT was not the cause of the slow join above: 72.6 ms with it and 72.7 ms without. The Supabase image ships no JIT library.
- Summing BM25 counts over the allowed Scopes costs more for a caller who holds many Scopes.

### Timings before and after #87

#87 timed the cases with realistic word frequencies, `scripts/perf.sh words`, on both images: the run before it of `73031cb`, the run after it of this change. Each run built its own data set from the same seed. The runs were made on 2 and 3 December 2026, after the human cleared the host of other heavy work. Two bursts of load from other work on the host stopped the run before #87 twice. The stages timed during a burst were discarded, and the stages that had finished before it were kept. Each stage after that started only once the one-minute load had stayed under 12 for five minutes, out of 48 cores. No stage the table uses was flagged for load. † marks a run flagged for I/O pressure only, which counts.

| p95 in ms | Image | Before #87 | After #87 | Budget |
|---|---|---|---|---|
| 50,000: rare word, fused Search | pgvector | 60.1† | 57.9 | 100 |
| 50,000: rare word, fused Search | supabase | 63.8† | 60.8 | 100 |
| 50,000: mid word, fused Search | pgvector | 58.5† | 57.4 | 100 |
| 50,000: mid word, fused Search | supabase | 67.5† | 64.6 | 100 |
| 50,000: question, fused Search | pgvector | 385.2† | 78.1 | 100 |
| 50,000: question, fused Search | supabase | 387.5† | 81.8 | 100 |
| 50,000: common word, fused Search | pgvector | 196.6† | 157.2 | recorded only |
| 50,000: common word, fused Search | supabase | 209.0† | 165.3 | recorded only |
| 50,000: question, full text alone | pgvector | 224.2† | 20.7 | |
| 50,000: question, full text alone | supabase | 222.3† | 20.4 | |
| 50,000: common word, full text alone | pgvector | 216.9† | 102.7 | |
| 50,000: common word, full text alone | supabase | 231.9† | 104.0 | |
| 200,000: rare word, fused Search | pgvector | 198.8† | 175.3† | 250 |
| 200,000: rare word, fused Search | supabase | 185.7† | 185.1† | 250 |
| 200,000: mid word, fused Search | pgvector | 180.8† | 178.8† | 250 |
| 200,000: mid word, fused Search | supabase | 190.3† | 189.5† | 250 |
| 200,000: question, fused Search | pgvector | 1139.0† | 227.8† | 250 |
| 200,000: question, fused Search | supabase | 1150.0† | 233.9† | 250 |
| 200,000: common word, fused Search | pgvector | 1362.8† | 618.2† | recorded only |
| 200,000: common word, fused Search | supabase | 812.6† | 641.1† | recorded only |
| 200,000: question, full text alone | pgvector | 976.6† | 47.2† | |
| 200,000: question, full text alone | supabase | 977.1† | 45.6† | |
| 200,000: common word, full text alone | pgvector | 640.8† | 454.4† | |
| 200,000: common word, full text alone | supabase | 641.1† | 461.3† | |

- Every asserted budget was met after #87, on both images. Rare and mid words on Supabase at 200,000 rows, with load sampled, took 185.1 and 189.5 ms, which closes #134.
- Recall@10 of the full-text branch alone against unpruned BM25 was 1.0 for every class at 50,000 rows on both images. At 200,000 rows it was 1.0 for rare, mid and common words, and 0.971 on average for questions on both images: 51 of 55 distinct questions had the same top 10, and the lowest had 0.5. The 0.962 in the migration's comment is from the measurement that chose M: 60 questions of its own, three of the ten commonest words with a mid and a rare word, on pgvector.
- Known gap: recall is below 0.9 at the limit that `gnomon.search` uses. The floor is judged as the suite measures it, over the full-text branch alone at a limit of 10. `gnomon.search` calls the branch with a limit of at least 100, and with more rows to find the cutoff applies to more questions. The measurement that chose M also took the top 10 of a call at a limit of 100 and compared it with unpruned BM25's top 10, over its 60 questions of three common words with a mid and a rare word, on pgvector. With M = 12,000 that recall was 0.807 at 200,000 visible rows and 0.893 at 50,000, and the branch alone took 73.9 ms and 32.3 ms at p95. At 200,000 rows a larger M costs time: M = 14,000 gave 0.872 and 69.0 ms, still under 0.9, and M = 20,000 gave 0.928 and 97.1 ms, 23 ms more than 12,000. Natural-language questions took 228 to 234 ms at p95 at 200,000 rows after #87, against a budget of 250 ms, so 23 ms more would likely miss it. That estimate was not timed. The human kept M = 12,000 and X = 0.1 knowing this, and a follow-up issue tracks the gap.
- A query of one common word still misses the budget it would have, as the design predicted: 157 to 165 ms at 50,000 rows and 618 to 641 ms at 200,000. That is 20% or more faster than before #87, a cause #87 did not measure. The suite records it only. #87 did not time the number-word `text` query, by the maintainer's decision, so this record has no time for it after #87.
- The run before #87 of pgvector at 200,000 rows took 1,362.8 ms for a common word, against 822 to 828 ms in the runs after #122. A burst of load from other work happened during the build of that stage's data set, not in its timed part, and the suite flagged the run for I/O pressure only.
- Resolution's full-text half is unchanged. A common name word took 644 to 647 ms at p95 at 50,000 rows and 2,893 to 2,900 ms at 200,000 after #87.
- `scripts/perf-compare.py` found one p95 up 20% or more: the full-text branch alone for a rare word on pgvector at 50,000 rows, from 1.9 to 2.5 ms. Its paired rerun, before and after back to back, both flagged for I/O pressure only, gave 1.8 and 1.6 ms, and no finding.
- The long-text writes were within 7% of the run before #87 on both images.

## Amendment: search texts and one embedding call (#86)

This replaces the Search tables of #1 and its story 71, which stored an embedding for each Version's search text.

A search text is one searchable text of a Node Version, an Edge Version, a Summary or a Community. It is an implementation name. `gnomon.search_text` holds one row for each.

- The row's ID is its source's, and a foreign key and a check tie it to exactly one Version, Summary or Community. Deleting the source deletes the row, and closing the source closes it. The Valid time of a Summary or a Community runs from its `as_of_valid` to infinity (ADR-0015).
- It holds the text's length in words, the source's four time columns, the hash of the text to embed, and the bits of that text's vector, which are empty until one is stored. A trigger writes it in the write's own transaction, as it writes the token rows. `0004_search.sql` says how.
- The totals of a Scope still count only texts that have at least one word.

The Store defines the text to embed, returns it with the gap, and hashes exactly that text (SHA-256 of its UTF-8 bytes).

- A Node Version's text is the string and number values of the properties its Kind marks as searchable, in mark order, one on each line. Before this, the Store hashed all of a Version's properties and never gave the text.
- An Edge Version's is its Sentence, so it has no embedding gap until it has one. A Summary's or a Community's is its own text, and a name's is the name. A text that is empty or only white space has no gap.
- A Kind cannot change after registration, so the Store builds the text again from its source and does not store it. The full-text content does not change: an Edge Version still matches on its marked properties too.

`gnomon.store_embedding` is the one call that stores a vector, by Scope and hash.

- It attaches the vector to every search text and name of the Scope with that hash, refuses a hash that nothing in the Scope has, and keeps a vector stored before. A foreign key that carries the Scope, and a trigger that derives the bits, keep a vector out of every other Scope and Tenant.
- A write attaches a vector that is already stored, with one lookup by key for each row, so a repeated text is not a gap. A race can leave a row without bits. The gap listing then names its text, and the next call attaches the stored vector.
- The gap listing has one kind for a missing embedding and lists each text once for each Scope.
- The commit check that refused an unused full vector is now a cleanup. A transaction that stores a vector and then replaces its text commits, and the trigger deletes the vector at the commit if nothing uses it. Refusing would have failed a transaction that regenerates a Summary it has just embedded, which worked when a Summary's vector was in its own row. The trigger refuses to commit when the claims set then do not show the Scope, because it could not check.
- A transaction that replaces a source it wrote itself deletes the source's rows by the foreign key. At commit the trigger also checks the full vector of each such row that had bits. An Erasure, or a Sentence that replaces another, deletes the rows itself and then checks their full vectors. An Erasure does that once for all its rows. Erase Episode locks those full vectors before it reopens or replays any Version and checks them after, so one whose text a kept Version still has stays (#191).
- Two transactions that overlap, each deleting one of the last two rows that use a full vector, each see the other's row. So one that deletes rows itself takes an advisory lock for each full vector it finds still in use, and then looks at all of them again. The second waits for the first and deletes the full vector. If a full vector that had no use at first has one at the second look, another transaction took it meanwhile. The call then fails with a serialization failure, because it holds no lock for that full vector and taking one then would be out of order. The Store runs a single call again. Before #86, by reading the code and not by a test, Versions, Sentences and names had that gap, and no record named it. Summaries and Communities did not, because each kept its vector in its own row.
  - A full vector that nothing else uses takes no lock, and neither does a check at commit. The locks come after the Node locks of ADR-0007. Each call takes all of its own in order of Scope and hash, before it deletes any full vector. So two calls do not deadlock on these locks alone. An earlier form deleted one full vector and then waited for the lock of another, and an Erase Episode and an Erase Node deadlocked on both images. With every lock taken first they did not. A transaction of several calls can deadlock on them, as it can on the Node locks.
  - The lock is held until the transaction commits, so that the second look sees what the first transaction deleted. So replacing a Sentence waits for an Erasure, even on an Edge the Erasure does not touch, when the Erasure holds the lock of the old Sentence's full vector. We accept this wait. It lasts as long as the Erasure still has to run. It was timed on both images with `fsync` off, in three rounds each, with an Erase Episode over 500 Nodes that each had four later patches. The Erasure took 7.4 to 10.5 s on pgvector and 8.3 to 11.4 s on Supabase. Once it held the lock, replacing a Sentence on an Edge it did not touch took 7.0 to 7.8 s on pgvector and 8.0 to 8.7 s on Supabase, and ended 4 to 12 ms after the Erasure. With no Erasure a replacement took 5.4 to 7.0 ms. A larger Erasure makes the wait longer.
  - The second look needs READ COMMITTED. By reading, and not by a test, a transaction at REPEATABLE READ would look with its old snapshot. It could then leave the full vector, which may come from an erased value. The Store opens every transaction at READ COMMITTED whatever the default, and every write function and Erasure refuses a higher level (ADR-0026, #132). A test runs two overlapping deletions of the last two uses under each higher default, and no vector is left.
  - The cost was measured on both images with `fsync` off, against the same function without the lock. Replacing a Sentence whose vector another row shares took 5.30 ms at p50 against 5.17 ms on pgvector, and 6.39 ms against 6.30 ms on Supabase, over 100 runs each. Erasing a Node with 200 Edges whose Sentences other Edges share took 108.3 ms against 104.9 ms, and 121.1 ms against 114.2 ms, over ten runs each. A Sentence whose vector nothing shares takes no lock, and its time differed by less than 0.1 ms. A data load takes no such lock.
- A write can take a full vector while another transaction deletes it, in either order. The later one waits, and the foreign key to the full vector then fails it. The statement catches that failure and raises the serialization failure 40001 in its place, which the Store treats as a conflict, so a single call runs again (ADR-0032). A call that finds its full vector deleted before it can attach it fails with a serialization failure, which the Store handles in the same way.
- Those waits are on the full vectors themselves and in no fixed order, so two transactions can deadlock on them. We accept this for #86, and #131 is for a fix. PostgreSQL rolls one of the two back in full, and the Store runs a single call again, up to 8 times. By reading, no erased value is left.
  - Run on both images: two Erase Episodes deadlock when each replays a text whose full vector the other deleted. On main before #86, through name vectors, all 12 rounds deadlocked on each image. After #86 the one run on each image did. A third transaction paused the calls at that point, so these runs show that it can happen and not how often.
  - Run on both images: two Sentence replacements on different Edges deadlock when each new Sentence has the text of the other's old one. With nothing paused, 15 of 30 rounds deadlocked on each image, and 14 of 30 in a second run. This case did not run on main.
  - Run once on each image, with the order forced: a call that stores an embedding and an Erasure deadlock on one full vector. The call gives its bits to a surviving row that a race left without them, and then waits for a name row the Erasure deleted. The Erasure waits to delete the full vector. With the text as a Node's name, which is also a search text the Erasure deletes, the call waited before it took the full vector. It then failed on the foreign key, with no deadlock. This case did not run on main.
  - Run twice on each image, with the order forced: a check at commit and a write deadlock on a full vector and a count row. The first transaction writes a text with a stored full vector, drops its other use and replaces the text, so it makes several calls. A second transaction has written that text. The first commits. It changes the Scope's counts, and then its check waits for the second before it can delete the full vector. The second commits and waits for the counts. On main the check deleted nothing, so #86 adds this case.
  - Only read: any other pair in which each transaction takes a full vector the other deleted, such as an Erase Episode and a Sentence replacement. So is a transaction that takes two full vectors beside one that deletes the same two, such as the Erasure of a Node. An Erasure of a Node, an Edge or a Scope writes no text, so it takes no full vector, and two of those do not deadlock this way.
  - Before #86 only names took a stored full vector when they were written. Every search text does now, so #86 widens the case.
- Storing a Sentence takes its Edge's lock, as other writes to the Edge do (ADR-0007). Without it, replacing a Sentence while its Version was being closed deadlocked.

Three choices keep these plans independent of statistics, and one keeps JIT from slowing the first. Each was measured on both images.

- `search_vector` runs with sequential and bitmap scans off, so the bit scan reads the covering index. The planner preferred to scan the table, which is wider than the old bits table was. At 50,000 visible rows, on a vacuumed table, with the session's JIT off, the branch took 41.9 ms at p50 against 57.8 ms on pgvector, and 45.3 ms against 53.3 ms on Supabase, with the same results. With no page marked all-visible, which is the worst case for the index, it took 59.7 ms against 58.1 ms on pgvector.
- `search_vector` sets JIT off as well. Its scan settings hold for the functions it calls, and the policies call `gnomon.tenant_id()`, which can read the one-row `tenancy` table for the default Tenant. No index helps that lookup, so the planner takes a sequential scan even with those scans off, and adds 10,000,000,000 to its cost. JIT then compiles the statement, although in these calls the claims named the Tenant and the scan never ran. In a direct call on pgvector, outside `gnomon.search`, JIT compiled it five times at 51 to 53 ms each, and it did not compile the query itself. At 50,000 visible rows, with the session's JIT on, the call took 300.2 ms at p50 and 309.2 ms at p95. With the session's JIT off it took 42.7 ms and 44.1 ms. A copy of the function with `jit = off`, with the session's JIT on, took 43.0 ms and 47.9 ms. A copy without the scan settings took 59.7 ms and 60.8 ms. On Supabase, which has no JIT library, the first three took 44.8 to 45.0 ms at p50. All four returned the same results. These were timed under I/O pressure (10-second averages of 41 to 55).
- The cleanup of unused full vectors looks each text up by its whole key. As one statement that joins the texts, with no statistics, it read every full vector of the Scope for each text, or the Scope's search texts. The check at commit of the first 5,000 rows of a load took 67 s on pgvector and 69 s on Supabase. On Supabase the plan changed for the worse again at about 21,500 full vectors.
- In `search_text` and `node_name`, no index on every row leads with the Tenant and the Scope. The primary key leads with the ID, and each index of a hash covers only the rows its lookups want. With no statistics the planner can take any index with that prefix for a lookup by Tenant, Scope and hash, because the policy's array of Scopes makes the right index look dear, and it then reads the whole Scope. A key on `(tenant_id, scope, id)` did this, and so did `(tenant_id, id, scope)`. An experiment with a key on `(tenant_id, id)` beside a unique key on `(tenant_id, scope, id)`, and one lookup for each text, brought the check to 0.3 to 0.4 s for each 5,000 rows on both images. At 8,000 texts it still read every search text, so the key that leads with the ID replaced those two. With the final keys, the embeddings of the 50,000-row data set of number words loaded in 37.9 s on pgvector and 40.3 s on Supabase. With the joined statement they took 112.1 s on pgvector and did not finish on Supabase. Before #86 they took 48.1 to 48.4 s on pgvector and 51.0 s on Supabase. The times after #86 used the first test loader after #86, with which the other data sets took longer than before #86 (below).

The test data loads were slower after #86 for three reasons, found with plans and timings on both images. The suite's loads and the builds made for this are separate, so their ranges differ. Each build was made once. The builds' one-minute load was 3.0 to 23.8 and their 10-second I/O pressure 22 to 77 at their starts and ends, and that pressure matched background TRIM on one of the host's disks. `auto_explain` logged the plans of some batches or chunks of each build, which adds some time. So the builds show causes and not limits. #86 sets no limit for a load. The sets called 200,000 have that many visible rows. They hold 481,349 Node Versions with a search text each, and the set of realistic words has 24,702 Summaries as well.

- The first test loader after #86 found its rows by a join. Each batch has at most 500 Versions. With no usable statistics for `search_text`, the logged plans of its two statements read and sorted every search text for each batch. In the loader before #86, one statement read all of `version` and the other found its rows by `version`'s key. In the suite's loads, the embeddings of the sets of 200,000 took 439 to 501 s before #86 and 745 to 822 s with the first loader after it. With memory capped at 4 GiB, they took 543 to 609 s and 775 to 820 s. Those of the 50,000-row set of realistic words took 25.2 to 25.4 s and 38.3 s on pgvector, and 26.9 to 27.1 s and 40.9 s on Supabase. In builds of the 200,000-row set of number words, they took 439.9 s before #86, 709.4 s with the first loader after it and 220.9 s with both statements finding their rows by key on pgvector, and 458.8, 741.3 and 229.7 s on Supabase. That does not show that #86 made writes faster, because the keyed loader also avoids the read of all of `version`. In those builds the commits took 9 to 10 s in all before #86 and 20 to 24 s after it. The loader in the repository now finds its rows by key. The timings before #86 used the loader before #86. The rows hold the same values with any of them, but the updated ones may lie in a different order on disk.
- The search texts were written in no order. Before #86 the query that made the token rows sorted them by Version. `gnomon.index_search_text` now reads the texts in order of their IDs. At 200,000 rows of realistic words, the step that writes them took 482.6 s before #86, 515.7 s without the order and 468.1 s with it on pgvector, and 502.8, 534.3 and 500.5 s on Supabase. The pgvector build before #86 ended, and the one without the order began, under a one-minute load of 24 and 17. For each 50,000 of those texts, the order saved 1.5 to 1.8 s in the count trigger, whose sort then gets its rows in order. Inserting the token rows, without their source and triggers, took 2.0 to 2.1 s less on pgvector and 1.4 to 1.6 s less on Supabase. These savings come from two logged chunks of each build. The order has a cost: the primary key of the token rows, which full-text Search reads, took 2,397 MB with it and 2,113 MB without it on both images. Before #86 the Versions' key took 2,343 MB and the Summaries' and Communities' key 278 MB. The index of the token rows by text took 209 MB with the order and 222 MB without it. With number words the key took 152 MB with the order, 147 MB without it and 152 MB before #86, and the index by text took 41, 54 and 41 MB (by Version before #86).
- Each text now has a `search_text` row. At 200,000 rows of number words, the same step took 111.4 s before #86, 132.6 s without the order and 132.7 s with it on pgvector, and 123.4, 150.3 and 146.0 s on Supabase. One build of each cannot show whether the order made the 4.3 s difference on Supabase. Inserting 50,000 such rows alone took 1.95 s on pgvector and 2.30 s on Supabase, at the median of five rounds, each into new empty tables and with no plan logged. Each figure here is what one part added, on pgvector and then Supabase: the plain row 46 and 48 ms, the hash 147 and 180 ms, the generated columns and the checks 341 and 375 ms, the primary key 81 and 78 ms, the six other indexes 325 and 343 ms, the vector lookup by key 396 and 554 ms, and the four foreign keys 617 and 720 ms. In the logged chunks, making the token rows, with the read of the texts and their lengths, also took 0.3 to 0.6 s longer for 50,000 texts than before #86. The step before this one took 1.4 s less than before #86 on pgvector and 1.7 s less on Supabase, where `version` had a generated hash column before #86, so some of this rise may be work that moved. We accept this part as the cost of the new row. No part of it stands out, and #86 asks for most of them.

The full-text branch's As-of check reads the time columns of the search text row. It was measured on both images at 50,000 visible rows and 200,608 search texts, for 10 results, against a lookup by key in each of the three source tables, and against a lookup of the search text and then of its source. With no text visible, so that every scored text is looked up, a common word took 217 to 219 ms at p50, against 322 to 324 ms and 429 to 439 ms. At the current belief a rare word took 0.9 to 1.0 ms, against 1.1 to 1.2 ms and 1.2 to 1.3 ms. Common words, questions and long queries with results took about as long in each. The most that either of the others gained at p50 was about 2%, for a common word at the current belief on pgvector (76.2 ms against 77.8 ms), and all three returned the same results. The check keeps the order and the early stop of #122. The only difference in what it finds is at the valid-at instant `infinity`, which no `Timestamp` holds. A Summary's Valid time ends there, so a raw SQL call at that instant finds no Summary or Community, as it found no Version before. Search now refuses that instant (#135).

### Timings before and after #86

The performance suite missed two budgets after #86, and the human accepted that. Both misses are on Supabase at 200,000 visible rows with realistic word frequencies, where the budget is 250 ms at p95 for the fused Search. In this case the suite asserts the budget for the rare and mid words only. Both runs of this case before #86 met both asserted budgets. Below, runs 1 to 5 are the runs of this case after #86, in order. Three of them met both, and the other two missed one each. Common words and natural-language questions took longer than 250 ms in all seven runs, and the suite only records them.

- Run 4 took 408.7 ms at p95 for a mid word. The logged load was high during it, up to 33.3, between the suite's readings of 4.7 and 5.9.
- Run 5 took 300.6 ms at p95 for a rare word. The logged load was not high during it, at most 7.3. It is the second run of a pair, one before #86 and one after it. Their rule was set before they ran. If the logged load reached 24 in either timed part, or the suite flagged a run for load, the pair would not be judged. It would be reported, and the human asked. Runs flagged for I/O only counted. After a missed budget, or a Search or Resolution p95 up by near or over 20%, the work would stop and the human would be asked. The run before #86 took 184.0 ms for a rare word, so the rise is 63.4%.

The cause of the misses is unknown, and #86 is not ruled out. Two of the issue's stop conditions occurred: a query that met its budget before #86 missed it after, and a Search p95 rose by more than 20%. The human decided to accept the result, with no more runs and no diagnosis. So, by the human's decision, the issue's "Done when" item about timings with no stop condition met is not met as written. Three other p95 values of these runs rose by more than 20%, and the suite asserts no budget for them. A common word took 1,319.7 ms at p95 in run 4, against 833.9 and 865.2 ms before. In run 3, Resolution's rare name word took 14.9 ms, against 2.7 ms in both runs before. In run 4 the full-text branch alone took 38.0 ms at p95 for a mid word, against 14.3 and 14.6 ms. The saved plans of the rare and mid words are the same in all five runs after #86: the same nodes, indexes, tables and buffer hits, with no disk reads, temporary files or JIT. They come from separate calls and do not show the plan of a slow call.

The runs before #86 are of `fe12523`, with the test loader before #86. The runs after it are of `47f49d3`, with the loader that finds its rows by key and with the search texts written in order of their IDs. So full-text Search was timed with the larger token key described above. Every run uses the same texts, vectors, times and IDs, and each builds its own data set, whose updated rows may lie in a different order on disk. `fsync` is off.

Every percentage was computed from the records, before rounding. The values of a cell are in the order of the runs. The cases have different numbers of runs, because only some were run again. † marks a run the suite flagged for I/O pressure only, and ‡ one it flagged for load. The suite reads both only at the start and end of the timed part, so it can miss a peak between them. A separate log read both every 30 seconds. Outside the two load-flagged runs, the load reached 24, the suite's limit on this host, in two more: run 4 of the case above, and the first run before #86 of pgvector at 200,000 rows with realistic words (27.1). In run 3 of the case above the load was 17.4 at the end. The log has no reading in the timed part of five short runs, so it cannot clear them. Three are of 50,000 rows with number words, before #86: the first two on pgvector and the first on Supabase. Two are of the long-text writes: the second before #86 on pgvector and the one after it on Supabase. Three more runs of the long-text writes on pgvector are uncertain, because their one reading is within a second of the start or the end and the log keeps whole seconds. They are the first before #86 and both after it.

The suite also missed I/O peaks. In six runs with no mark, the logged 10-second I/O average reached 10, the suite's limit, during the timed part:

- Supabase, 200,000 rows, realistic words, first run before #86 (29.8)
- pgvector, 200,000 rows, realistic words, second run before #86 (25.6) and the run after it (11.6)
- Supabase, 200,000 rows, number words, the run after #86 (14.7)
- Supabase, 50,000 rows, realistic words, the run after #86 (32.6)
- Supabase, patches, second run after #86 (20.1)

The human accepted pairs whose runs are flagged for I/O only, with a one-minute load under 24. Runs flagged for load are in no accepted pair. They are the first run before #86 of pgvector at 50,000 rows with realistic words, and the second before #86 of the Supabase patches. Run 4 above is not flagged for load, but its logged load was over 24, so that rule does not cover it. The human accepted its result separately. The rule does not cover the pgvector run that reached 27.1 either, and no pair here rests on it.

Of the 14 cases, 11 have a run on each side that the suite did not flag. In six of these, the log shows no load or I/O peak in those runs. In both cases of the long-text writes, at least one of the two runs has no log reading. In the other three, at least one of the two runs had a logged I/O peak: both images at 200,000 rows, pgvector with realistic words and Supabase with number words, and Supabase at 50,000 rows with realistic words. The other three cases have no such pair:

- pgvector patches: both runs after #86 are flagged for I/O only. Their accepted pairs are with the first two runs before #86, which are too. Pairs with the unflagged third run are mixed.
- Supabase patches: the accepted pairs are of the first and third runs before #86 and the first after it, all flagged for I/O only. Pairs with the unflagged second run after #86 are mixed.
- Supabase, 200,000 rows, realistic words: all five runs after #86 are flagged for I/O only. So is the second run before #86, which is the first run of the pair above. Its pairs with runs 1, 2, 3 and 5 are the accepted ones. Pairs with the unflagged first run are mixed.

The runs before #86 were made at four times. The I/O pressure at the first two times matched background TRIM on one of the host's disks. The other two times gave the third run of a case, where it has one, and the first run of the pair above. The cause of the I/O pressure in those runs and in all runs after #86 is unknown, the logged peaks included. Other test runs on the same host started shortly before and during run 4, and another started near the end of run 3. They are a likely cause of the higher load, and not a shown one. Nothing shows that the load caused the miss in run 4.

| p95 in ms | Image | Before #86 | After #86 |
|---|---|---|---|
| 50,000: fused Search | pgvector | 58.9†, 60.3†, 59.3 | 54.7†, 56.2†, 55.5 |
| 50,000: fused Search | supabase | 60.1†, 59.1 | 59.9 |
| 50,000: `search_vector` alone | pgvector | 48.6†, 48.3†, 47.8 | 51.0†, 46.8†, 51.1 |
| 50,000: `search_vector` alone | supabase | 48.8†, 48.2 | 49.4 |
| 50,000: full text alone | pgvector | 3.1†, 2.4†, 2.4 | 1.9†, 1.8†, 1.8 |
| 50,000: full text alone | supabase | 2.6†, 2.6 | 1.9 |
| 50,000: fused Search for "text" | pgvector | 223.7†, 226.3†, 226.2 | 221.0†, 223.8†, 227.8 |
| 50,000: fused Search for "text" | supabase | 239.9†, 233.9 | 230.6 |
| 50,000: full text alone for "text" | pgvector | 174.8†, 175.7†, 171.1 | 171.7†, 174.7†, 175.3 |
| 50,000: full text alone for "text" | supabase | 181.9†, 178.7 | 178.2 |
| 200,000: fused Search | pgvector | 187.2†, 178.4†, 178.5 | 169.1 |
| 200,000: fused Search | supabase | 181.2 | 179.9 |
| 200,000: `search_vector` alone | pgvector | 165.9†, 163.5†, 173.6 | 155.7 |
| 200,000: `search_vector` alone | supabase | 167.2 | 174.0 |
| 200,000: full text alone | pgvector | 2.5†, 2.4†, 2.5 | 1.8 |
| 200,000: full text alone | supabase | 2.9 | 2.1 |
| 200,000: fused Search for "text" | pgvector | 936.6†, 1058.4†, 916.4 | 907.5 |
| 200,000: fused Search for "text" | supabase | 974.7 | 962.4 |
| 200,000: full text alone for "text" | pgvector | 774.1†, 863.7†, 732.0 | 774.1 |
| 200,000: full text alone for "text" | supabase | 796.6 | 792.0 |
| 200,000, 4 GiB: fused Search | pgvector | 228.9†, 227.0†, 229.0 | 217.9 |
| 200,000, 4 GiB: fused Search | supabase | 216.4†, 224.1†, 226.2 | 225.8†, 223.1 |
| 200,000, 4 GiB: `search_vector` alone | pgvector | 190.9†, 160.8†, 160.8 | 158.5 |
| 200,000, 4 GiB: `search_vector` alone | supabase | 168.0†, 181.8†, 167.0 | 163.1†, 169.6 |
| 200,000, 4 GiB: full text alone | pgvector | 2.5†, 2.4†, 2.4 | 1.9 |
| 200,000, 4 GiB: full text alone | supabase | 2.8†, 2.9†, 2.5 | 1.8†, 2.0 |
| 200,000, 4 GiB: fused Search for "text" | pgvector | 1024.6†, 1017.3†, 1015.2 | 999.3 |
| 200,000, 4 GiB: fused Search for "text" | supabase | 1053.8†, 1039.3†, 1040.1 | 1036.0†, 1040.6 |
| 200,000, 4 GiB: full text alone for "text" | pgvector | 822.4†, 820.0†, 829.3 | 815.9 |
| 200,000, 4 GiB: full text alone for "text" | supabase | 841.3†, 846.2†, 842.9 | 843.0†, 838.7 |
| 50,000 realistic: rare word | pgvector | 62.4‡, 62.5 | 56.1†, 58.4 |
| 50,000 realistic: rare word | supabase | 60.0†, 62.9 | 61.2 |
| 50,000 realistic: mid word | pgvector | 61.5‡, 63.0 | 58.0†, 57.7 |
| 50,000 realistic: mid word | supabase | 61.1†, 63.0 | 61.6 |
| 50,000 realistic: common word | pgvector | 206.6‡, 205.5 | 198.2†, 196.3 |
| 50,000 realistic: common word | supabase | 207.0†, 208.5 | 203.1 |
| 50,000 realistic: question | pgvector | 290.0‡, 286.3 | 270.4†, 269.2 |
| 50,000 realistic: question | supabase | 290.7†, 287.3 | 280.4 |
| 50,000 realistic: full text alone, rare word | pgvector | 2.5‡, 2.5 | 1.9†, 2.0 |
| 50,000 realistic: full text alone, rare word | supabase | 2.7†, 2.7 | 1.9 |
| 50,000 realistic: full text alone, mid word | pgvector | 4.8‡, 4.8 | 3.7†, 3.8 |
| 50,000 realistic: full text alone, mid word | supabase | 5.0†, 5.2 | 3.9 |
| 50,000 realistic: full text alone, common word | pgvector | 155.2‡, 147.5 | 143.3†, 141.2 |
| 50,000 realistic: full text alone, common word | supabase | 156.5†, 151.5 | 147.9 |
| 50,000 realistic: full text alone, question | pgvector | 417.3‡, 229.4 | 216.9†, 217.8 |
| 50,000 realistic: full text alone, question | supabase | 230.5†, 238.0 | 221.2 |
| 50,000 realistic: Resolution, common name word | pgvector | 1286.1‡, 717.3 | 635.7†, 658.5 |
| 50,000 realistic: Resolution, common name word | supabase | 739.5†, 746.2 | 651.8 |
| 50,000 realistic: Resolution, rare name word | pgvector | 3.6‡, 2.5 | 2.4†, 2.4 |
| 50,000 realistic: Resolution, rare name word | supabase | 2.5†, 2.5 | 2.6 |
| 200,000 realistic: rare word | pgvector | 185.7†, 184.3 | 172.0 |
| 200,000 realistic: rare word | supabase | 184.6, 184.0† | 184.0†, 190.2†, 185.6†, 185.8†, 300.6† |
| 200,000 realistic: mid word | pgvector | 189.8†, 189.4 | 171.9 |
| 200,000 realistic: mid word | supabase | 189.9, 198.3† | 188.3†, 188.3†, 189.3†, 408.7†, 189.6† |
| 200,000 realistic: common word | pgvector | 821.7†, 825.8 | 775.6 |
| 200,000 realistic: common word | supabase | 833.9, 865.2† | 813.6†, 828.0†, 859.3†, 1319.7†, 847.1† |
| 200,000 realistic: question | pgvector | 1194.6†, 1175.2 | 1111.0 |
| 200,000 realistic: question | supabase | 1173.8, 1214.1† | 1164.6†, 1171.2†, 1180.4†, 1253.8†, 1164.0† |
| 200,000 realistic: full text alone, rare word | pgvector | 2.7†, 2.8 | 2.0 |
| 200,000 realistic: full text alone, rare word | supabase | 2.8, 2.9† | 2.2†, 2.3†, 2.3†, 2.6†, 2.3† |
| 200,000 realistic: full text alone, mid word | pgvector | 14.2†, 14.5 | 11.6 |
| 200,000 realistic: full text alone, mid word | supabase | 14.3, 14.6† | 12.1†, 13.2†, 12.1†, 38.0†, 12.1† |
| 200,000 realistic: full text alone, common word | pgvector | 641.3†, 642.6 | 622.6 |
| 200,000 realistic: full text alone, common word | supabase | 655.2, 680.6† | 642.6†, 647.1†, 670.3†, 717.2†, 653.4† |
| 200,000 realistic: full text alone, question | pgvector | 1406.7†, 993.6 | 952.5 |
| 200,000 realistic: full text alone, question | supabase | 1009.7, 1039.2† | 980.0†, 993.8†, 995.9†, 1041.7†, 982.2† |
| 200,000 realistic: Resolution, common name word | pgvector | 3486.4†, 3201.6 | 2860.7 |
| 200,000 realistic: Resolution, common name word | supabase | 3188.2, 3283.7† | 2915.9†, 2949.8†, 3192.7†, 3123.1†, 2984.9† |
| 200,000 realistic: Resolution, rare name word | pgvector | 2.8†, 2.6 | 2.6 |
| 200,000 realistic: Resolution, rare name word | supabase | 2.7, 2.7† | 2.9†, 2.8†, 14.9†, 3.0†, 2.8† |

Leaving out Supabase at 200,000 rows with realistic words, the largest rise in fused Search's p95 is 4.4%, for Supabase at 200,000 rows with 4 GiB, and that of `search_vector` alone is 6.9%, for pgvector at 50,000 rows. Both compare the highest value after #86 with the lowest before it.

| p50/p95 in ms | Image | Before #86 | After #86 |
|---|---|---|---|
| long text: create | pgvector | 17.1/17.8†, 17.6/18.3 | 17.7/18.3†, 17.6/18.1 |
| long text: create | supabase | 19.2/19.8 | 19.8/21.0 |
| long text: patch | pgvector | 17.1/18.9†, 17.7/19.1 | 17.8/18.6†, 17.8/18.4 |
| long text: patch | supabase | 19.3/20.5 | 20.1/21.0 |
| long text: 25 creates | pgvector | 382.2/397.8†, 373.5/384.8 | 372.0/388.3†, 374.0/387.1 |
| long text: 25 creates | supabase | 403.1/420.5 | 416.9/435.2 |
| patch, bounded on 10 Contributions, small store | pgvector | 8.0/8.5†, 7.3/7.8†, 7.5/8.1 | 7.7/8.2†, 7.7/8.2† |
| patch, bounded on 10 Contributions, small store | supabase | 8.6/9.5†, 16.7/25.6‡, 8.7/9.2† | 9.3/9.9†, 8.9/9.7 |
| patch, bounded on 10 Contributions, large store | pgvector | 8.5/9.0†, 7.8/8.3†, 7.9/8.9 | 8.1/9.6†, 8.1/8.6† |
| patch, bounded on 10 Contributions, large store | supabase | 8.9/9.8†, 16.8/25.6‡, 9.2/9.7† | 9.6/10.3†, 9.1/9.8 |
| patch, bounded on 100 Contributions, small store | pgvector | 4.9/10.5†, 4.8/10.3†, 4.9/10.7 | 4.6/10.6†, 4.7/11.0† |
| patch, bounded on 100 Contributions, small store | supabase | 5.3/12.0†, 7.6/24.8‡, 5.4/11.7† | 5.1/12.0†, 5.3/12.5 |
| patch, bounded on 100 Contributions, large store | pgvector | 5.0/10.7†, 4.6/9.9†, 4.9/10.5 | 4.6/10.3†, 4.6/10.5† |
| patch, bounded on 100 Contributions, large store | supabase | 5.4/12.5†, 7.3/28.1‡, 5.5/12.9† | 5.1/11.8†, 5.3/12.3 |
| patch, bounded on 500 Contributions, small store | pgvector | 16.0/25.0†, 15.6/24.9†, 15.8/24.7 | 16.6/26.5†, 15.9/25.6† |
| patch, bounded on 500 Contributions, small store | supabase | 16.2/26.3†, 16.4/27.0‡, 16.3/26.5† | 15.9/27.1†, 16.3/27.6 |
| patch, bounded on 500 Contributions, large store | pgvector | 15.6/25.2†, 15.4/24.8†, 15.4/24.6 | 14.9/24.5†, 15.4/25.2† |
| patch, bounded on 500 Contributions, large store | supabase | 15.7/26.4†, 15.7/26.6‡, 15.7/26.1† | 15.4/26.3†, 15.9/27.3 |
| patch, open-ended on 500 Contributions, small store | pgvector | 45.6/76.3†, 42.5/75.0†, 44.9/75.4 | 43.2/76.8†, 41.8/76.3† |
| patch, open-ended on 500 Contributions, small store | supabase | 46.0/79.3†, 43.1/78.6‡, 43.5/77.8† | 43.1/79.1†, 43.0/78.8 |
| patch, open-ended on 500 Contributions, large store | pgvector | 46.1/80.6†, 42.2/74.3†, 42.0/74.0 | 41.4/75.2†, 42.0/76.4† |
| patch, open-ended on 500 Contributions, large store | supabase | 42.9/79.6†, 42.8/77.6‡, 46.4/77.9† | 42.7/77.5†, 42.8/78.8 |
| patch, rewriting every one of 200 Versions, small store | pgvector | 191.6/193.9†, 159.6/164.9†, 159.4/161.0 | 182.4/212.1†, 177.3/179.4† |
| patch, rewriting every one of 200 Versions, small store | supabase | 217.3/223.7†, 195.5/209.4‡, 217.6/225.4† | 235.1/240.6†, 242.0/245.3 |
| patch, rewriting every one of 200 Versions, large store | pgvector | 176.7/192.2†, 205.6/212.2†, 206.6/215.3 | 191.9/195.1†, 221.8/227.3† |
| patch, rewriting every one of 200 Versions, large store | supabase | 203.8/218.5†, 208.6/255.2‡, 201.5/206.5† | 218.8/223.3†, 220.2/223.1 |

The human accepted the rewrite of 200 Versions on pgvector as part of the cost of #86. It met its limits: 182.4 ms at p50 on the small Store (the limit is 338.4 ms) and 221.8 ms on the large one (359 ms), and the large Store took 1.05 and 1.25 times as long as the small one (1.5). Each cell has 19 calls, so its p95 is the slowest one. On unchanged code, the three runs before #86 already differ by 20.4% in p95 on the small Store and by 12.0% on the large one, and by 20.2% and 16.9% in p50. In the pairs the human accepted, the p95 changes by -7.5% to +28.6% on the small Store and by -8.1% to +18.2% on the large one. The unflagged third run before #86 is not in those pairs. Against it, the runs after #86 changed by +31.7% and +11.4% on the small Store and by -9.4% and +5.6% on the large one. No pair on the final code has both sides unflagged. An unflagged run of `647787a`, before the texts were written in order, took 177.3 ms at p50 and 180.4 ms at p95 on the small Store, and 220.5 and 227.6 ms on the large one. Against the third run before #86 its p95 is 12.0% and 5.7% higher. These runs do not show how much of the rise comes from the new row.

In the second run before #86, the patches of 10 Contributions missed their p50 limits on Supabase: 16.7 ms on the small Store (the limit is 13.8 ms) and 16.8 ms on the large one (14.4 ms). The suite flagged that run for load, so it is in no accepted pair. In the pgvector case, the largest rise of any other patch is 15.2% in p95, for 10 Contributions on the large Store (8.3 to 9.6 ms). On Supabase, the rewrite of 200 Versions rose by at most 9.7% in p95 against the runs before #86 that were not flagged for load. Against the one that was, which is in no accepted pair, it rose by 17.1%.

The data sets loaded in these times with the suite's loaders, in seconds, for the runs in order. The last two columns are the step that writes the search texts. The loader after #86 finds its rows by key and avoids a read of all of `version`, so these times do not show that #86 made writes faster.

| Data set | Image | Whole load before | After | Embeddings before | After | Search texts before | After |
|---|---|---|---|---|---|---|---|
| 50,000, number words | pgvector | 92, 91, 91 | 71, 70, 73 | 48.4, 48.2, 48.1 | 24.2, 24.0, 24.7 | 26.3, 25.6, 25.8 | 30.0, 29.5, 30.9 |
| 50,000, number words | supabase | 99, 99 | 77 | 51.0, 51.0 | 26.0 | 29.8, 29.5 | 33.9 |
| 200,000, number words | pgvector | 617, 628, 610 | 395 | 443.8, 453.3, 439.3 | 208.8 | 110.3, 110.2, 108.7 | 126.5 |
| 200,000, number words | supabase | 668 | 421 | 472.8 | 217.3 | 124.3 | 142.1 |
| 200,000, number words, 4 GiB | pgvector | 742, 731, 720 | 408 | 561.0, 549.9, 543.3 | 214.1 | 110.0, 113.0, 108.1 | 127.4 |
| 200,000, number words, 4 GiB | supabase | 806, 772, 760 | 435, 435 | 608.6, 575.5, 567.9 | 222.8, 223.4 | 124.9, 125.5, 121.9 | 142.0, 142.4 |
| 50,000, realistic words | pgvector | 169, 167 | 166, 166 | 25.4, 25.2 | 24.0, 24.3 | 115.8, 113.8 | 113.4, 113.0 |
| 50,000, realistic words | supabase | 183, 184 | 182 | 26.9, 27.1 | 26.3 | 124.2, 125.0 | 124.6 |
| 200,000, realistic words | pgvector | 1050, 1068 | 775 | 478.8, 501.1 | 211.5 | 465.0, 462.0 | 456.3 |
| 200,000, realistic words | supabase | 1084, 1117 | 828, 839, 841, 857, 861 | 473.9, 485.1 | 219.8, 221.6, 222.2, 223.4, 228.1 | 490.3, 508.0 | 488.5, 497.0, 497.9, 511.1, 508.7 |

## Amendment: the vector columns and a change of model (#80)

The vector columns are of type `vector` and the quantized columns `bit varying`, with no width in the type. A check on each holds it to `gnomon.embedding_dimension()`: `vector_dims(...)` for a vector, `length(...)` for its bits. That function is the one place that states the dimension, 1536 by default, and a consumer whose model has another width edits that line before applying the files. Bit variables in the functions are `bit varying`, and the functions cast to no width, because a bare `::bit` means `bit(1)`. A future HNSW index needs a typed width, so it will be an expression index with a cast.

A change of embedding model is a migration the consumer writes by hand: add a column, back-fill it with the new model's embeddings, then drop the old column. gnomon ships no files for it. A consumer copies gnomon's files into its own chain, which holds the data, so a model change belongs in that chain. When the dimension changes, the migration needs more than those three steps:

- The new column needs its own dimension check. The checks on the existing columns all call `gnomon.embedding_dimension()`, so they cannot hold two widths at once.
- The functions that read and write the vectors need replacements that use the new column and its width: `gnomon.embedding_vector`, `gnomon.store_embedding`, `gnomon.search_vector` and `gnomon.resolve_vector`, and the trigger function `gnomon.derive_bits`.
- The bits need a new column too, on both tables that hold them, `gnomon.search_text` and `gnomon.node_name`, with the covering index of each. The full vectors are all in `gnomon.embedding`, one for each text of a Scope, so the back-fill embeds each text once. `gnomon.search_texts` gives the text of each search text, and `gnomon.node_name` holds each name.

These points come from reading the schema. Nobody has tried them yet.

