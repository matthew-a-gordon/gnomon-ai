# Research: what should gnomon optimise in Search, Context and traversal?

Checked on 2026-12-08, at `main` commit `1b88b31`.

This note covers speed, accuracy and completeness of the graph read operations: Search, Context, traversal, Community detection and paths. It builds on [search.md](search.md) (checked 2026-11-21) and does not repeat its host survey or its survey of other graph-memory systems.

Each point is marked as follows.

- **Fact**: read in this repository or in the source that owns it, and cited.
- **Inference**: my reasoning from those facts. Nothing marked so has been measured.

File references are `path:line` at the commit above.

## Summary

- gnomon already has hybrid Search: exact vector Search, a hand-built BM25 branch and a graph neighbourhood branch, fused with weighted reciprocal rank fusion, then reranked by the Pipeline.
- Nothing measures whether Search returns the right things. That is the first thing to build.
- The cheapest likely gains are in how the neighbourhood branch is seeded and ordered, and in what the reranker reads.
- The largest completeness gap is that Episodes are not searched.
- Leiden was not removed from `main`, and the removal that waits on a branch takes nothing that gnomon calls.

## 1. What exists today

### Search

**Fact.** `gnomon.search` ([`0004_search.sql`](../../crates/gnomon/migrations/0004_search.sql):2412) runs under row-level security at the As-of instants ([ADR-0010](../adr/0010-search-runs-over-the-visible-rows-and-trades-recall-on-common-words-for-time.md):7).

| Part | How it works | Where |
|---|---|---|
| Vector | Scan of the `binary_quantize` bits in a covering B-tree, best 400 re-ranked at full precision | `0004_search.sql`:1719, 1770 |
| Full text | Token table, BM25, `simple` configuration, max-score pruning, then a common-word cutoff (M = 12,000, X = 0.1) | `0004_search.sql`:1172, 1192-1196 |
| Neighbourhood | Edges of up to 10 seed Nodes, depth 1 by default and 2 at most, 50 Edges per Node by mentions | `0004_search.sql`:2246, 2317, 2488-2504 |
| Fusion | Weighted reciprocal rank fusion, k = 60; weights 1 per branch | `0004_search.sql`:2525-2527 |
| Signals | Mentions and connectedness as two more ranked lists, weight 0.5 each | `0004_search.sql`:2582-2594; `crates/gnomon/src/search.rs`:81-89 |

Each branch returns at least 100 candidates (`0004_search.sql`:2480). Node Versions, Edge Versions (through their Sentence), Summaries and Communities are searched. Episodes are not ([ADR-0010](../adr/0010-search-runs-over-the-visible-rows-and-trades-recall-on-common-words-for-time.md):60).

### Context

**Fact.** `context` ([`context.rs`](../../crates/gnomon/src/pipeline/context.rs)) asks Search for three times the requested rows, at most 100 (line 575). The default limit is 10 (line 106). It then reads each hit, collapses `same_as` pairs, and hands texts to the reranker, whose order replaces the fused order (lines 303-600). It exposes neither Search weights nor depth. Its rows hold no Episode text.

### Traversal

**Fact.** `gnomon.traverse` ([`0003_reads_and_writes.sql`](../../crates/gnomon/migrations/0003_reads_and_writes.sql):1585) follows one hop with keyed lateral lookups. It has no limit parameter. The HTTP operation loads every step and pages in memory, so each page runs the whole traversal again (`crates/gnomon/src/api/store.rs`:389-425). No function finds a path between two Nodes.

### Communities

**Fact.** Vendored sequential Leiden finds Communities inside one Scope, over undirected Edges weighted by their count, without `different_from` (`crates/gnomon/src/pipeline/communities.rs`:8-10). The size cap is 100 and the smallest Community has 3 members (lines 60-63). Communities are flat. Search matches their text, and a Search at a past valid-at finds none ([ADR-0015](../adr/0015-summaries-and-communities-are-versioned-by-recorded-time.md):7).

### Constraints that any change must respect

**Fact.**

- Under row-level security only a leakproof condition can be an index condition. So neither a GIN index on `tsvector` nor a filtered HNSW scan works here; a prototype found HNSW recall@10 of 0.13 for a 100-row Tenant among 1M rows ([ADR-0010](../adr/0010-search-runs-over-the-visible-rows-and-trades-recall-on-common-words-for-time.md):25).
- Supabase and both DigitalOcean editions are required hosts. A missing extension on any of them blocks a dependency on it ([ADR-0023](../adr/0023-gnomon-runs-on-supabase-and-digitalocean-and-other-hosts-are-desirable.md):7-11).
- Store functions run as the invoker ([ADR-0009](../adr/0009-store-functions-run-as-the-invoker.md)). Migrations are plain SQL ([ADR-0006](../adr/0006-migrations-are-plain-sql-files-copied-into-each-consumer-chain.md)).
- Counts that depend on what a caller may see, or on the As-of instants, are computed at search time. Stored counters would leak across Scopes and be wrong for past reads ([ADR-0010](../adr/0010-search-runs-over-the-visible-rows-and-trades-recall-on-common-words-for-time.md):68).

Extensions on the required hosts at PostgreSQL 17:

| Extension | Supabase | DO Standard | DO Advanced |
|---|---|---|---|
| `vector`, `pg_trgm`, `unaccent`, `fuzzystrmatch` | yes | yes | yes |
| `pgrouting`, `rum` | yes | yes | no |
| `vectorscale` | no | yes | no |
| `pg_search`, `pg_textsearch`, `age` | no | no | no |

Sources: [Supabase extensions](https://supabase.com/docs/guides/database/extensions); [DigitalOcean supported extensions](https://docs.digitalocean.com/products/databases/postgresql/details/supported-extensions/).

So gnomon can add `pg_trgm` or `unaccent`, and cannot depend on `pgrouting`, `rum`, `vectorscale` or a BM25 extension.

### Measured performance

**Fact.** The budget for fused Search is 100 ms at p95 up to 50,000 visible rows and 250 ms up to 200,000 ([ADR-0010](../adr/0010-search-runs-over-the-visible-rows-and-trades-recall-on-common-words-for-time.md):45). After #87:

- Rare words, mid words and natural-language questions meet it: at 200,000 rows, 175-190 ms for words and 228-234 ms for questions (lines 98-103).
- One common word does not: 157-165 ms at 50,000 and 618-641 ms at 200,000 (line 114).
- The vector branch alone takes 155-174 ms at 200,000 (lines 218-219; these are from the #86 timings).
- Full-text recall against unpruned BM25 at the limit Search really uses is 0.807 at 200,000 and 0.893 at 50,000 (line 113).
- A Node with 5,000 Edges costs the neighbourhood branch 110-126 ms, and five such seeds about 555 ms (line 65).

## 2. Leiden: was deleting it a mistake?

**Verdict: no. Community detection is intact, and the deletion has not reached `main`.**

**Fact.**

- The deletion is commit `08eacbf`, "Delete the Leiden code that LeidenDetector cannot reach (#208)": 10 files, 201 lines added and 1,060 removed. It is part of the mutation-testing work (#202, [ADR-0027](../adr/0027-mutation-testing-kills-or-accepts-every-survivor.md)).
- `git branch -a --contains 08eacbf` lists `feat/202-*` branches, including `origin/feat/202-mutation-testing`, and not `main`. I found no pull request for that branch. #202 and #208 are open. `main` still holds the whole vendored module.
- Removed, per the closing report on #208: directed graphs; input checks the adapter always passes, with `error.rs`; the returned quality score; move components modularity never read; uncalled `Partition` methods; `Modularity::new`; buffer growth; empty-graph and range guards; a convergence check that could not stop the loop; and unread refinement sizes.
- Kept: local moving, refinement, aggregation, warm start and the size cap.
- The only use of the module outside itself is `LeidenDetector` (`crates/gnomon/src/pipeline/communities.rs`:48), which builds an undirected graph. The removed paths are unreachable through it.
- It worked and is tested. The branch adds `crates/gnomon/tests/leiden.rs`, whose digest tests compare partitions with the published `leiden-rs` 0.8.1 crate. I exported the branch and ran `cargo test -p gnomon --test leiden`: 12 passed. The report on #208 gives 560 mutants with 362 missed before, and 216 with none missed and 8 accepted after. I did not rerun the mutation run.
- One caveat is recorded there: removing the convergence check could differ only through floating-point rounding when one gain is barely above `epsilon`, which no test graph hit.

**Recovery.** Today, nothing needs recovering. After a merge, `git show 08eacbf^:<path>` gives any removed file. The upstream is the `leiden-rs` 0.8.1 crate (MIT or Apache-2.0).

**What was never there.** `crates/gnomon/src/leiden/mod.rs` records that the crate's hierarchy, its other algorithms and quality functions, and its parallel path were left out when the code was vendored. So hierarchical Communities are not something #208 lost. If they are ever wanted, upstream has `hierarchy.rs`.

**Fact.** Leiden guarantees connected communities, which Louvain does not ([Traag, Waltman and van Eck](https://arxiv.org/abs/1810.08473)). **Inference.** There is no reason to change algorithm.

## 3. Candidate improvements

"Helps" uses S (speed), A (accuracy) and C (completeness). Cost is my estimate.

### A. Measure Search relevance

Helps: none directly; it decides everything below. Cost: medium.

**Fact.** The performance suite uses synthetic data in which no Node has more than 2 Edges, and its Search settings disable parallel workers ([performance.md](../testing/performance.md); [ADR-0010](../adr/0010-search-runs-over-the-visible-rows-and-trades-recall-on-common-words-for-time.md):65). Vector recall is measured only on clustered synthetic 1,536-dimension vectors ([vector-search.md](../testing/vector-search.md):39-47). Full-text recall is measured against unpruned BM25, not against what is relevant. The live-model [prompt set](../testing/prompt-set.md) scores Valid time, Resolution and contradiction. Nothing scores Search or Context relevance.

See section 5 for what to build.

### B. Seed the neighbourhood from every kind of hit

Helps: C, A. Cost: low (SQL in one function). Constraints: none found; the Nodes are already visible rows.

**Fact.** The seeds are the ten best Nodes among Node Version hits only (`0004_search.sql`:2488-2504). An Edge Version hit has no `node_id`, so a matching Sentence seeds nothing. A Summary hit and a Community hit seed nothing either.

**Inference.** When the question matches what is said about a link ("who left the board in May") better than any Node's own properties, the branch starts from the wrong place or from nowhere. Add the two ends of Edge Version hits, and the Node of a Summary hit, to the seed ranking.

Evidence: moderate, by analogy. In HippoRAG 2, matching the question to triples and starting graph search from their phrases gave average passage recall@5 of 87.1, against 59.6 when matching the question to nodes ([Gutiérrez et al.](https://arxiv.org/html/2502.14802), Table 4). A Sentence is close to their triple. Their graph, embedder and datasets are not gnomon's.

### C. Order neighbourhood results by something about the question

Helps: A. Cost: low for a first step, medium for PageRank.

**Fact.** The branch orders what it reaches by depth, then the number of times reached, then Version ID (`0004_search.sql`:2397-2399). Neither the question nor the strength of a seed enters. Its rank 1 then weighs as much in fusion as rank 1 of the vector or full-text branch.

**Inference.** At depth 1 most results are reached once, so their order is mostly ID order. Options, cheapest first:

1. Carry each seed's fused score to what it reaches, and sum.
2. Add vector distance from the question to the reached candidate.
3. Personalised PageRank over the depth-2 neighbourhood, restarting at the seeds by their scores.

HippoRAG and HippoRAG 2 use Personalised PageRank (damping 0.5) over the whole graph ([HippoRAG](https://arxiv.org/abs/2405.14831); [HippoRAG 2](https://arxiv.org/html/2502.14802), appendix G). gnomon cannot precompute a score over a whole graph, for the reason ADR-0010 gives for counters. It could only run it at search time over a bounded visible subgraph, in SQL or in Rust. I have found no measurement of PageRank over such a subgraph; their results do not carry over without testing.

### D. Give the reranker a Node's properties

Helps: A. Cost: very low (Rust only). Constraints: longer reranker inputs cost more.

**Fact.** For a Node, the reranker reads its name and the first 300 characters of its Summary, and no other property (`context.rs`:266 and the `Found::Node` arm). A Node with no name gives its Kind and the Summary opening. Yet the vector branch matched the Node on its searchable properties.

**Inference.** A Node found for a property that the Summary does not open with can be ranked low by the reranker. Send the searchable property values too.

### E. Search Episodes

Helps: C, A. Cost: high. Revisits a decision: ADR-0010, "Episodes are not searched".

**Fact.** Episode content is stored as text with no search index (`0001_schema.sql`:506). HippoRAG 2 lost recall@5 without its passage nodes (81.0 against 87.1, Table 4 above). Graphiti searches episodes, and GraphRAG and LightRAG put source text in what they return (see [search.md](search.md), section 3).

**Inference.** Whatever extraction missed or misread cannot be found at all. This is probably the largest completeness gap. A design must settle:

- storage and time cost, since Episode text is usually much longer than the graph derived from it, and the vector scan is already the main cost at 200,000 rows;
- chunking;
- how Erasure and Retraction remove an Episode's search text and vectors;
- which As-of instants apply to an Episode;
- whether it is a fourth source in the one pool of 400 vector candidates or has its own pool.

A narrower first step: have Context return the cited Episode text (or the cited span) with each row. That adds detail but finds nothing new.

### F. Retune or replace the fusion

Helps: A. Cost: low to tune, since the weights are already Search parameters. Needs A.

**Fact.** With k = 60 and weights of 0.5, the two signals together can add 2 × 0.5/61 = 0.0164. The whole spread of one branch from rank 1 to rank 100 is 1/61 − 1/160 = 0.0101. So a candidate at rank 100 of one branch that tops both signals (0.0226) outranks a candidate at rank 1 of one branch with no mentions and no Edges (0.0164).

**Fact.** [Bruch, Gai and Ingber](https://arxiv.org/abs/2210.11934) report that reciprocal rank fusion is sensitive to its parameters, and that a convex combination of normalised scores beats it with few training examples. They studied lexical and semantic lists, not graph signals.

**Inference.** Popularity may be swamping match quality. First run the golden set with each signal at 0. Try score-based fusion only if the weights cannot be made to behave. Where the Pipeline reranks, this matters only for which candidates reach the reranker.

### G. Batch the reads in Context

Helps: S. Cost: low to medium.

**Fact.** After Search, `gather` sends at least one statement per hit: `read_edge`, `read_summaries` or `read_community`. Each Node hit then gets a `traverse` for `same_as` and another `read_summaries`. With citations on, each row gets `list_citations`. Only Node Versions are read in one batch (`context.rs`:303-470). The performance suite does not time `context`.

**Inference.** At the default limit this is roughly 30 to 90 round trips, and several times that at 100 candidates. Between an application and a managed database it may well cost more than Search itself. Batched read functions, as `read_nodes` already is, would fix it.

### H. Make the vector branch cheaper at large visible sets

Helps: S. Cost: low to measure.

**Fact.** [ADR-0010](../adr/0010-search-runs-over-the-visible-rows-and-trades-recall-on-common-words-for-time.md):56 plans a static partial HNSW index, not built, and says concurrent branches are to be measured first. pgvector says exact Search can be sped up by raising `max_parallel_workers_per_gather`, and documents indexes over `subvector` with a re-rank by the full vector ([README](https://github.com/pgvector/pgvector/blob/v0.8.7/README.md)). PostgreSQL lists when a parallel plan cannot be used ([documentation](https://www.postgresql.org/docs/17/when-can-parallel-query-be-used.html)).

**Inference.** Measure, in this order:

1. Parallel workers. The suite turns them off, the policy functions are `parallel safe`, and I have not checked whether the scan would get a parallel plan. Small managed plans may have few workers to give.
2. Concurrent branches on separate connections, as already planned. They would not share a transaction's snapshot unless one is exported.
3. Shorter bit codes for the first pass. This is safe only for embedding models trained to be truncated, so it depends on the consumer's model.

A partial HNSW index still filters after the index scan, so it does not remove the problem that ADR-0010 describes. It stays the last option.

### I. Treat `same_as` Nodes as one in the neighbourhood

Helps: C. Cost: low. Revisits a decision: [ADR-0012](../adr/0012-same-as-and-different-from-are-reserved-edge-kinds.md):9 says Search does not collapse them.

**Fact.** The neighbourhood branch follows `same_as` and `different_from` Edges as any other Edge, and says so on purpose (`0004_search.sql`:503-506). Context drops `same_as` Edge hits and collapses twins that both appear.

**Inference.** A twin's Edges need depth 2, so they are missed at the default. A `different_from` Edge also carries the walk to a Node known to be something else. Following `same_as` at no depth cost, and not following `different_from`, would expand without collapsing rows. Whether that respects ADR-0012 is the maintainer's call.

### J. Hubs and unbounded traversal

Helps: S. Cost: low to medium.

**Fact.** Mentions are counted for every Edge of a Node before the cap of 50 (`0004_search.sql`:2293-2310). #72 (deferred) records that a cap on the Edges examined is the fix to weigh, and that it changes which Edges a hub follows. Connectedness is not capped. `traverse` has no limit. #224 (open) records that Node reads in `traverse` scan the Scope when tables have no statistics.

**Inference.** Do not reopen #72 without a consumer graph that has hubs. A limit and a keyset cursor in `gnomon.traverse` are worth doing on their own, because paging now repeats the whole read.

### K. Full-text matching

Helps: A, C. Cost: medium. Constraints: ADR-0010 chose `simple` so every language splits the same way, and rejected stop-word lists.

**Fact.** Search indexes with `to_tsvector('simple', ...)` (`0004_search.sql`:683, 710, 716). `simple` lowercases and optionally drops stop words; stemming needs a Snowball dictionary for a named language ([PostgreSQL dictionaries](https://www.postgresql.org/docs/17/textsearch-dictionaries.html)). `unaccent` and `pg_trgm` are on all required hosts. No migration uses either, although [prompt-set.md](../testing/prompt-set.md):103-104 mentions trigram search of names.

**Inference.** Accent folding is language-neutral enough to consider. Stemming would need a language per consumer or Scope, which is a larger decision. The vector branch already covers much of the same ground, so measure before either. Fix the trigram sentence in `prompt-set.md` or confirm what it means.

Smaller, related and untested: a Node Version and the Summary of the same Node take separate places in the results, and an Edge Version without a Sentence matches only its searchable properties, not the names of its ends.

### L. The existing full-text and common-word gaps

#169 (recall 0.807 at Search's limit) and #170 (one common word misses the budget) are open and deferred by decision. ADR-0010:51 names a `SECURITY DEFINER` function over GIN as the option to revisit if budgets stay missed. The same record, line 32, notes that a definer that stays under row-level security gains nothing, so that option means a definer that escapes it. **Inference.** Leave both unless the golden set shows the recall gap changing results.

### M. Paths between Nodes

Helps: C (a new capability). Cost: medium.

**Fact.** gnomon has none. `pgrouting` is missing on DigitalOcean Advanced Edition, requires PostGIS and is mostly GPL-2.0-or-later ([README](https://github.com/pgRouting/pgrouting)). Its functions take the edges as an SQL string ([`pgr_dijkstra`](https://docs.pgrouting.org/latest/en/pgr_dijkstra.html)).

**Inference.** A bounded bidirectional breadth-first search in PL/pgSQL, with keyed lookups, a depth limit and a cap on Edges per Node, fits the constraints. It answers "how are these two connected", given two known Nodes, for instance from `context`'s centre Nodes. I found no consumer need recorded for it. Wait for one.

### N. Community levels and a whole-Scope answer

Helps: C for broad questions. Cost: high, mostly model calls.

**Fact.** GraphRAG answers corpus-wide questions by getting a partial answer from every Community summary and then combining them, and reports better comprehensiveness and diversity than a vector baseline on such questions ([Edge et al.](https://arxiv.org/abs/2404.16130)). It uses hierarchical Leiden ([pipeline.md](pipeline.md)). In HippoRAG 2's comparison on factual and multi-hop questions, GraphRAG's average F1 was below a plain dense retriever (49.6 against 57.0, Table 2). [Han et al.](https://arxiv.org/abs/2502.11371) find that RAG and GraphRAG have different strengths and that combining them helps (I read the abstract only). Zep chose label propagation so Communities can be updated incrementally ([Rasmussen et al.](https://arxiv.org/html/2501.13956v1)).

**Inference.** This is an answering mode, not a Search optimisation. It belongs to the Pipeline, would be limited to one Scope per Community (ADR-0014) and to the present (ADR-0015), and should wait for a consumer that asks broad questions.

## 4. Ranked recommendation

| Rank | Change | Helps | Cost | Evidence |
|---|---|---|---|---|
| 1 | A. Golden set and ablation | enables the rest | medium | the gap is a fact |
| 2 | D. Node properties to the reranker | A | very low | gap is a fact, gain untested |
| 3 | B. Seed from Edge Version and Summary hits | C, A | low | moderate, by analogy |
| 4 | G. Batch Context's reads (time it first) | S | low to medium | statements counted, time untested |
| 5 | C. Order the neighbourhood by seed score and similarity; PageRank only if that falls short | A | low, then medium | moderate for PageRank on other graphs |
| 6 | F. Tune signal weights and fusion | A | low | arithmetic is a fact, effect untested |
| 7 | E. Search Episodes (needs a new decision) | C, A | high | good in other systems |
| 8 | H. Parallel scan and concurrent branches | S | low to measure | untested |
| 9 | I. `same_as` and `different_from` in the neighbourhood | C, A | low | inference only |
| 10 | `traverse` limit and cursor (J) | S | low | reading the code |

D and B come before the golden set is finished only if the maintainer accepts them on their face; both are small. E is ranked seventh because of its cost, not its likely value. If the golden set shows that many expected answers exist only in Episode text, it should move to second.

Not now: hubs (#72), #169 and #170, K, M and N. Not recommended: depending on `pgrouting`, `vectorscale`, `rum`, Apache AGE or a BM25 extension; replacing Leiden; stored degree, mention or centrality scores.

## 5. How to measure

**A golden set**, run as an ordinary test against Postgres:

- A few small, fixed graphs with their Episodes, each in the shape of a likely consumer.
- Questions with the expected Nodes, Edges and Episodes, labelled by hand. Include exact names, paraphrases, questions answered by a Sentence, two-hop questions, past valid-at and known-at, a detail that extraction dropped, a `same_as` pair, and a broad question.
- Real embeddings, recorded once and replayed, as the recorded model client does for models, so the run is free and repeatable.
- Recall@k and mean reciprocal rank for each branch alone, for fused Search, and for Context with and without the reranker.
- Ablation through the existing weights: each branch and signal at 0 in turn. A weight of 0 for the vector or full-text branch removes its candidates but it still supplies seeds (`0004_search.sql`:2511-2517).

**Recall of the vector first pass** on real embeddings: the best 100 by full precision over all visible rows, against what the 400-candidate bit pass returns, for each embedding model a consumer uses.

**Public benchmarks**, as occasional runs through the Pipeline: [LongMemEval](https://arxiv.org/abs/2410.10813) covers extraction, multi-session and temporal reasoning, knowledge updates and abstention; [LoCoMo](https://arxiv.org/abs/2402.17753) covers long conversations. MuSiQue and 2WikiMultiHopQA, as used by HippoRAG 2, test multi-hop. These cost model calls and score answers, so they supplement the golden set. For scale: Zep reports 71.2% on LongMemEval-S with gpt-4o against 60.2% for the whole conversation in the prompt, and a drop on one question type ([Rasmussen et al.](https://arxiv.org/html/2501.13956v1), Table 2). Those are the vendor's own figures.

**Speed cases to add**: `context` end to end with a delay on each round trip; a graph with hubs and realistic degrees; parallel workers on; Edge Sentences present, which the synthetic data lacks.

## 6. Open questions

1. What do the consuming applications ask: exact facts, multi-hop, change over time, or broad themes? This decides E, M and N.
2. How many rows does a caller see in practice, and do real graphs have hubs?
3. Is Search used mostly through `context`, with a reranker? If so, candidate recall matters more than fused order.
4. Would the maintainer revisit "Episodes are not searched", given its storage and Erasure costs?
5. Should `context` expose Search weights and depth, so consumers can tune?
6. Does following `same_as` for free in the neighbourhood count as collapsing under ADR-0012?

## 7. Neo4j Graph Data Science

**Fact.** Neo4j Graph Data Science (GDS) is a library of parallel graph algorithms and machine learning pipelines, called as Cypher procedures. An algorithm runs on a projection of the database loaded into an in-memory graph catalog ([introduction](https://neo4j.com/docs/graph-data-science/current/introduction/), read at version 2026.10). Neo4j's full-text and vector indexes belong to the database, not to GDS.

**Fact.** The Community Edition includes all algorithms and is limited to 4 CPU cores (same page). The [source repository](https://github.com/neo4j/graph-data-science) says that the distributed library also holds closed sources, and that its sources alone build OpenGDS under GPL-3.0.

**Inference.** gnomon cannot depend on GDS without running Neo4j. Implement any algorithm from its original description, not from OpenGDS code. GDS also assumes one projection that an algorithm may read in full. gnomon's reads depend on what the caller may see and on the As-of instants (section 1), so a score computed ahead over a whole graph could leak or be wrong for past reads. Ranking would run at search time over a bounded visible subgraph. Batch work inside one Scope is possible, as the Community refresh already shows.

| Category | Algorithms, in part | For gnomon (inference) |
|---|---|---|
| [Centrality](https://neo4j.com/docs/graph-data-science/current/algorithms/centrality/) | PageRank, Article Rank, degree, betweenness, closeness, HITS | Personalised PageRank only (candidate C) |
| [Community detection](https://neo4j.com/docs/graph-data-science/current/algorithms/community/) | Leiden, Louvain, label propagation, connected components, modularity and conductance metrics | Leiden is there already. The two metrics could monitor Communities |
| [Similarity](https://neo4j.com/docs/graph-data-science/current/algorithms/similarity/) | Node similarity, k-nearest neighbours, with filtered forms | Possibly, to find duplicate Nodes |
| [Path finding](https://neo4j.com/docs/graph-data-science/current/algorithms/pathfinding/) | BFS, Dijkstra, A*, Yen's, spanning and Steiner trees, flows | Wait for a need (candidate M), except as below |
| [Node embeddings](https://neo4j.com/docs/graph-data-science/current/machine-learning/node-embeddings/) | FastRP, node2vec, GraphSAGE, HashGNN | Not now: stored vectors computed from the graph have the visibility and As-of problem above |
| [Link prediction](https://neo4j.com/docs/graph-data-science/current/algorithms/linkprediction/) | Common neighbours, Adamic-Adar, preferential attachment | Not as a source of Edges: a predicted link rests on no Episode |

The GDS list also has DAG algorithms and a Pregel API for writing new algorithms. Neither bears on retrieval here (inference).

Two ideas that sections 3 and 4 do not cover. Neither is ranked.

**Duplicate Nodes by shared neighbours.** **Fact.** Resolution matches a mention by an exact name or Alias, or else judges candidates found by full text and, with an embedder, by vector (`crates/gnomon/src/pipeline/resolve.rs`:1-13). **Inference.** A maintenance pass inside one Scope could compare Nodes by the neighbours they share, and send likely pairs to a model to judge for a `same_as` Edge. It might catch duplicates with unlike names. First measure how many duplicates Resolution leaves. A design must settle what such an Edge cites.

**A connected subgraph for Context.** **Fact.** [G-Retriever](https://arxiv.org/abs/2402.07630) frames graph retrieval as a prize-collecting Steiner tree problem and reports that it beats its baselines on textual graph tasks (abstract only). GDS offers a [prize-collecting Steiner tree](https://neo4j.com/docs/graph-data-science/current/algorithms/prize-collecting-steiner-tree/). **Inference.** Context could use it to return a small connected explanation of its best hits in place of separate rows. It would run at search time over a bounded subgraph. Try it only after the golden set shows that answers fail for lack of the linking Edges.

## 8. Not verified

- The GDS algorithm lists are from its category pages. I did not read each algorithm's page or run GDS.
- No change proposed here was prototyped or timed. All gains are expected, not measured.
- I did not run the performance suite, the Community tests that need Postgres, or the mutation run.
- DigitalOcean's extension lists are from its documentation; no CI lane tests DigitalOcean.
- The HippoRAG, GraphRAG, LongMemEval, LoCoMo, Leiden, Bruch and Han claims rest on abstracts. HippoRAG 2 and Zep claims rest on their full text. Their results come from their own authors and setups.
- I did not check whether any required host limits parallel workers.
