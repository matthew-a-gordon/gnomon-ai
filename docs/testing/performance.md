# The performance suite

The test container and its variables are described in [Running the database suites](running.md).

`crates/gnomon/tests/performance.rs` is on demand and apart from
[the correctness suite](../testing.md) (ticket #21, ADR-0020: no `criterion`, an on-demand suite
that asserts budgets within one run; `scripts/perf-compare.py` compares two runs). Cargo builds it only with the `performance` feature, so a plain `cargo test`
or `cargo nextest run` of the workspace never builds or runs it.

```sh
scripts/perf.sh                 # both images, then the 4 GiB case on each; about an hour on a quiet machine
scripts/perf.sh search          # fused Search at 50,000 and 200,000 visible rows, on both images
                                # (search50k and search200k run one size)
scripts/perf.sh patch           # the patch cases on a small and a large Store, on both images
scripts/perf.sh capped          # 200,000 visible rows in a container capped at 4 GiB, on both images
scripts/perf.sh words           # Search and Resolution with realistic word frequencies at 50,000 and
                                # 200,000 visible rows, then the long-text writes, on both images
                                # (words50k, words200k and writes run one of them)
PERF_IMAGES=pgvector scripts/perf.sh search

# one case, on one image, with the settings the script uses (see scripts/perf.sh)
GNOMON_TEST_CONTAINER_PREFIX=gnomon-t21 GNOMON_TEST_DATA_DIR=disk \
  cargo test -p gnomon --features performance --test performance fused_search -- --nocapture --test-threads=1
```

It asserts:

- the whole fused Search, `Caller::search` by text and vector, under 100 ms at p95 up to 50,000
  visible rows and under 250 ms up to 200,000 (ADR-0010), on the data shape of prototype 5
  (`prototype/exact-search` tag);
- the same budgets for the rare and mid words of the data set with realistic word frequencies, the
  classes that met them once the full-text branch read by key (#122). When the cases were added
  (#85) no class met them: a rare word then took 150 ms at p95 at 50,000 visible rows on pgvector
  and 487 ms at 200,000 on supabase. After #122 a rare word took 59 to 60 ms at 50,000 and 182 to
  186 ms at 200,000 on the two images, and a mid word 60 to 61 ms and 190 to 191 ms. After #86, two
  of the five runs on supabase at 200,000 missed an asserted budget. ADR-0010 gives the values. The
  human accepted this with no further run, and the budgets stay. Since the full-text branch bounds
  its work on common words (#87), a natural-language question has the same budgets. A query of one
  common word is recorded with no budget: there is no rarer word to prune against, and the cutoff
  keeps that word;
- the same budgets for fused Search over a data set whose Edge Versions have a Sentence and an
  embedding (#540, ADR-0057). It holds the data of the first, plus a Sentence and an embedding on
  every Edge Version, in a database named `gnomon_perf_sentences_<texts>_<hash>`. Search leaves
  out an Edge Version whose Edge has a Node the caller cannot see, and the first data set has no
  Edge Version text to leave out. Its Edges all lie in one Scope, so the timed run never calls the check of a Node
  elsewhere. That check was timed once, by hand, on the 200,000-row first data set with a Node
  elsewhere given to 30% of the rows: the candidate scan of the vector branch took 1,964 ms
  against 74 ms on the table, about 31 ms for every 1,000 such rows, or 16 microseconds a call. So
  Search keeps its budgets while a few Edges in a hundred reach across Scopes, and no test holds
  that bound. The plan with a sub-select per candidate to check the Nodes took 287 ms at p95
  at 50,000 visible rows against 89 ms before. A sub-select in the view's filter made the scan
  serial and its estimated cost 250 times higher, and at 200,000 rows it dropped the parallel scan
  of the vector branch. The check is now a function marked `parallel safe` with a cost of 1
  (`gnomon.sees_node`). Run one after the other on a machine under load, `origin/main` and the
  change gave p95 141.8 and 132.6 ms, then 74.5 and 71.2 ms, at 50,000 visible rows on the first
  data set, and p50 296 and 304 ms at 200,000;
- a recall@10 of at least 0.9 for the full-text branch alone against unpruned BM25 (#87), on
  average over each class's distinct queries, at a limit of 10. It is measured after the timed
  calls, with the reference of `crates/gnomon/tests/support/bm25.sql` (see
  [Full-text Search](full-text-search.md)) created in the data set's database, and the record
  holds it as `full_text_recall_at_10`. Max-score alone gives BM25's top 10, so a query whose top 10
  differs is one the cutoff changed;
- the p50 limit of each patch case on a small Store and on a large one, and that each case takes at
  most 1.5 times as long on the large Store as on the small one at p50 (ADR-0007, #84). The cases
  are bounded patches on Nodes of 10, 100 and 500 Contributions, an open-ended patch on 500, and one
  open-ended patch that rewrites every Version of a Node of 200 Versions. Each limit is 1.5 times
  the p50 the suite measured after #84 on the slower image, and ADR-0007 records them.

How a case measures:

- Search takes 10 discarded warm-up calls, then 100 timed ones, each a fresh text word and a fresh
  query vector near one of 200 subtopic centres. Then it times 50 more, after 5 discarded, with the
  word `text`, which every text holds, so the full-text branch scores every visible row. It times
  the full-text branch alone for that word after every second of them. Those are recorded with no
  budget. A branch alone is its SQL function, over Versions, Summaries and Communities, called as
  the worker in a transaction like the Store's, because the Store has no call for one branch.
- The data set with realistic word frequencies (#85) holds the same Nodes, Versions, times and
  vectors as the other at each size, and a Summary of every tenth Node. Each text has a name of two
  words and a body, 23 to 59 words in all and 41 on average, drawn from a Zipf vocabulary of 50,000
  words whose commonest, `w1`, is in about 82% of the visible texts. A Node's Kind marks the body as
  searchable. The query words are counted over the texts visible at the current belief: a rare word
  is in 8 to 40 of them, and a mid word in 0.6% to 1.5%. Four query classes are timed: a rare word,
  a mid word, one of the three commonest words, and a natural-language question of three of the ten
  commonest words, a mid word and a rare word. Each takes 5 discarded calls and 50 timed ones of the
  whole fused Search, then as many of the full-text branch alone, with the same queries and query
  vectors in every run. Resolution is timed the same way, by a mention of one of the three
  commonest name words and by one of a word in a name and in 8 to 40 visible texts: by the mention
  alone (the full-text half), by the mention with a query vector near a subtopic centre, as the
  Pipeline sends one (#561), and for the same vectors by the vector half alone,
  `gnomon.resolve_vector`, called as the worker like a Search branch. All three are recorded with no
  budget.
- The long-text writes run on a fresh Store whose Kind marks a `text` property as searchable. They
  first create 200 Nodes, each with a name of two words and a text of 100 distinct words of the same
  vocabulary, so the Scope holds the words. Then they time 50 creates of such a Node, after 5
  discarded, 50 patches that replace the text of an earlier Node, after 5 discarded, and 20
  transactions that each create 25 such Nodes, after 2 discarded. Each time includes the commit. No
  limit is asserted.
- The patch case builds two Stores in two databases. The large one first gets 300,000 unrelated
  Nodes of the same Tenant and Scope, each with an Episode, two Contributions, two Versions (the
  first closed) and a Citation of each, inserted with set-based SQL as the superuser with
  `session_replication_role = replica` (`support::perf::add_unrelated_rows`). On each Store it
  writes, through the Store, 23 Nodes of each Contribution count and 20 Nodes of 200 Versions, one a
  day, each with a name of its own. Every timed write on the small Store is followed by the same
  write on the large one, so a change in the machine's load falls on both alike and the ratio
  between them holds. A bounded case takes three Nodes' worth of discarded warm-up writes, then 60
  timed writes: three patches of two properties over 14 days to each of 20 Nodes. The open-ended
  case does the same on the Nodes of 500 Contributions, with patches from a day to the end of time.
  The rewrite case times one patch of a property no Version holds, from the first day to the end of
  time, on each Node of 200 Versions, and discards the first on each Store. It checks that the patch
  closed all 200 Versions and opened 201: the 200 with the new property, and one from the last day
  to the end of time that holds only it. Each time includes the commit.
- The data set is built with set-based SQL (`support/perf_data.sql`, `generate_series`) into a
  database named `gnomon_perf_<texts>_<hash of the migrations and the SQL>`, or
  `gnomon_perf_words_<texts>_<hash>` for realistic word frequencies. It stays on the server, so a
  rerun against a container that is still up skips the build. The generator is seeded and makes
  every ID from a row number, so a build after a change to the migrations holds the same texts,
  vectors, times and IDs as one before it. About 54% of the texts are visible at the current belief,
  so 92,600 texts give about 50,000 visible rows and 370,400 give about 200,000. A case refuses to
  run if its data set is not within 5% of the size it names.
- Two builds of a data set hold the same rows and may not get the same statistics or plans, because
  each takes its own `analyze` sample. On identical data at 50,000 visible rows, 9 of 14 `analyze`
  runs gave the function that then searched Summaries and Communities, `search_full_text_derived`, a
  plan that took about 197 ms, and the other 5 one that took about 16 ms (#122). So a difference
  between the runs of two builds can come from the plans alone. To compare two versions of a
  function, run both on one data set: create each in a schema of its own in the data set's database,
  grant `gnomon_worker` usage on the schema, and compare the rows of each call as text.
- Both data sets also hold one Edge from each Node to the next. Its one Version is current, valid at
  every instant and recorded on 2024-01-01, and has no search text, so no token rows and no
  embedding. The Summaries have search texts and token rows and no embedding. The names of the first
  data set have no embedding. Those of the data set with realistic word frequencies have a full
  vector and bits (#561): the vector of the text their Version holds, so a name lies near that
  text's subtopic centre, and a name that several Versions hold has the vector of the first of them.
  A count of visible Versions that does not leave Edge Versions out includes the Edges' Versions,
  which full-text Search never matches. The sizes the cases name count Node Versions only.
- The Search cases run with prototype 5's settings. `scripts/perf.sh` sets them through
  `GNOMON_TEST_POSTGRES_ARGS`: `shared_buffers` 8 GB, `work_mem` 64 MB, no parallel workers, `fsync`
  off and autovacuum off, with the tables analyzed before the Edges are written and vacuumed and
  frozen after the load. The capped container uses prototype 5's capped settings: `shared_buffers` 1
  GB, `effective_cache_size` 3 GB, `work_mem` 16 MB. The data is loaded on one connection, because
  parallel callers of `gnomon.store_embedding` blocked each other on the shared full vectors and on
  their commits.
- The patch case and the long-text writes run on Postgres's own settings, so autovacuum analyzes
  what the loads write. The harness runs `analyze` after each load as well, the unrelated rows'
  among them. `scripts/perf.sh` turns `fsync` off for both, so they measure the writes and not the
  disk's flush time, which on a shared host swung each commit by up to about 100 ms (#84). Prototype
  4 measured the same way, and ADR-0007's limits were set so. `PERF_PATCH_ARGS=""` runs the case
  with durable commits, for the record: its limits were not set for that, and a slow disk fails
  them. The Search cases and the patch case have their own time limits (`PERF_LIMIT_50K` 25 minutes,
  `PERF_LIMIT_200K` 45 minutes, `PERF_LIMIT_PATCH` 25 minutes), and so do the cases of #85
  (`PERF_LIMIT_WORDS_50K` 30 minutes, `PERF_LIMIT_WORDS_200K` 75 minutes, `PERF_LIMIT_WRITES` 15
  minutes), so a stuck stage fails instead of running for hours.
- In the first data set the query word is a number that one text holds. Those texts have no
  word-frequency structure, so the full-text branch costs less there than a real vocabulary would
  make it cost, which the data set with realistic word frequencies measures.

Three variables for the harness exist for this suite:

- `GNOMON_TEST_MEMORY`, such as `4g`, caps the container's memory, with no swap beyond the cap. It
  sets `--memory` and `--memory-swap` through the container request.
- `GNOMON_TEST_DATA_DIR=disk` keeps the data in the image's anonymous volume instead of the tmpfs
  the correctness suite uses, because a tmpfs would count against the cap. `scripts/perf.sh` removes
  the volume with the container.
- `GNOMON_TEST_POSTGRES_ARGS` appends arguments to the server's command line.

Each case writes a JSON record to `target/tmp/performance/` and prints a summary. The record holds
the date, the commit (with `-dirty` when the tree had changes), the data set's name and its content
(`dataset_content`, the name without the hash of the migrations), the image, the Postgres and
pgvector versions, the CPU count, the host's memory, the container's memory cap (and `docker
inspect`'s view of it), the server settings, the one-minute load average and the I/O pressure
before and after, the load sampling, and the numbers.

A sampler thread reads the one-minute load and the `some avg10` I/O pressure every second from the
start of the record to its end (#139). It is one thread for each record, so a case with several
timed parts, such as the patch case, has one pair of peaks. The record's `machine_load.sampling`
holds the interval, the number of reads, the peak load and the peak I/O pressure.
`machine_load.load_flag` is set when the peak load reached half the CPU count, and
`machine_load.io_flag` when the peak I/O pressure reached 10 (tasks waited on I/O a tenth of the
time). `loaded` is set when either is. The output says `THIS RUN WAS LOADED` for the load flag and
`THIS RUN HAD I/O PRESSURE` for the I/O flag, and a run flagged only for I/O pressure still counts.
Two things make a flag say less than it seems: some
timed parts load Nodes or write Episodes through the Store, so a peak can come from the suite
itself, and the one-minute load lags, so the build of a data set just before a timed part can carry
into it. A budget that fails on a loaded machine is rerun when the machine is quieter. The budgets
stay as they are.

The record of a Search case also holds, under `plans`, the query plans of one call of each class
(#124): the fused Search by a number word and by the word `text`, or each of the four query classes
and the two Resolution classes of the word-frequency cases, each by its mention alone and with an
embedding. Each entry names its class and its query text or mention, and lists `auto_explain`'s JSON
plan of every statement, nested statements included, the Store's own statement last.
`support::plans` takes them. It records what the Store sends for the call: the caller role, the
claims, and the statements with their parameters. It sends
all of that again on a superuser connection that has loaded `auto_explain`, five times unlogged and
then once logged. So PL/pgSQL has the choice of a generic plan that it has on a connection that has
served calls. A case writes its record after its last timed call and takes the plans after that. So
the plans count toward no number, load reading or wall time, and a failure to take one leaves the
numbers on disk. A statement's `duration_ms` includes the cost of measuring each plan node, so it
compares with no timed number. Parameters are cut to 64 bytes. Both images ship `auto_explain`.

## Comparing two runs

`scripts/perf-compare.py BEFORE AFTER` compares the records of a before run and an after run, each a
record file or a directory of them (`python3 scripts/test_perf_compare.py` runs its tests on fixture
records). Records pair on the case, the image and the memory cap, and only when `dataset_content`
matches. An edit to a migration renames a data set, and the seeded generator makes the same content
under the new name, so the pair is made on the content. The script lists every timing in both runs
(each object with `p50_ms` and `p95_ms`, so n, p50, p95, p99 and max) and applies the rules of
*Timing runs* in `docs/agents/orchestration.md`. A finding is one of:

- `budget`: a fused Search p95 at or over an asserted budget (ADR-0010);
- `patch_limit`: a patch p50 over its limit, or the large Store over the size ratio (ADR-0007);
- `p95_regression`: a Search or Resolution p95 up by 20% or more (the cases of the patch writes and
  the long-text writes are not judged so);
- `load`: a run of the pair flagged for load. A run flagged only for I/O pressure raises no finding
  of its own, is named in the report and counts.

With `--before-ref REF`, any finding runs one paired rerun: for each affected case and image,
`scripts/perf.sh` at `REF` (a temporary checkout) and then at this checkout, back to back, on data
built from the same seed. Pause other heavy work on the host first, and do not start during the
Monday disk trim. If a finding of the first comparison comes back, the script says `ASK THE HUMAN`
and exits 2. If none does, it exits 3. With no `--before-ref` it exits 1 on a finding and 0 on none.
The rerun's records go to `--out`.

A before run recorded without peak sampling (made before #139) has only a load reading before and
after. The script judges its flags from those two reads, marks the run `not sampled` in the report,
and does not rerun on that alone: the rerun costs an hour or more, and repeating the two reads would
not find a peak they missed. The after run is always sampled, so a peak in it shows. A before run
made at a ref that predates #139 stays unsampled, so a pair rerun at such a ref has the same limit.

Lane 3 (the Supabase CLI stack) is not needed: the `supabase/postgres` image is the server under
test, and the budgets do not depend on PostgREST or the CLI's roles. The cases take a lock, so they
never overlap, but the run still shares the machine with whatever else runs on it.

## The longest statement of `maintain`

The README's figure for `maintain`'s longest statement comes from one run at #376, with a
temporary harness that is not committed. It loaded a Scope with set-based SQL as the superuser, with
`session_replication_role = replica`, and the numbers of #301 and #377: 50,000 Nodes and 50,000
Edges, each with one Contribution, one Version, a Citation, two statements and one bound statement.
Then it added the rows `maintain` reads, as a Scope that `maintain` had kept up holds them, apart
from a backlog of one in a hundred: a Sentence for each Edge Version but every 250th, a Summary for
each Node but every hundredth with its Citation, 500 Communities of 100 consecutive Nodes with their
members and Citations, the search texts and names of the Versions, Summaries and Communities
(through `gnomon.index_search_text`) and the bits of every text and name but about one in a hundred.
A Store with no statement timeout of its own ran `maintain` twice, with a scripted chat model and
embedder. The server logged every statement over 100 ms (`log_min_duration_statement`) and every
plan over a second (`auto_explain`).

The first run repaired the backlog (200 Sentences, 1,709 embeddings) and took 674 s. The second
changed nothing and took 277 s. Both are thousands of short statements, mostly the check of each
Node's Summary. The longest of `maintain`'s statements over both runs:

| Statement | Longest | Calls over 100 ms |
|---|---|---|
| `gnomon.read_scope_edges` | 784 ms | 4 (760 to 784 ms) |
| `gnomon.read_scope_summaries` | 386 ms | 6 (334 to 386 ms) |
| `gnomon.list_gaps`, a page of 200 gaps | 237 ms | 15 (114 to 237 ms) |
| any write | under 100 ms | 0 |

No statement of `maintain` reached a second, so `auto_explain` logged no plan of one. Read from
the client, the first `read_scope_edges` on the Scope before anything was derived took 0.88 s and
the first 40 pages of the gap listing at most 0.18 s. PostgreSQL 17 in the test container, with its
data on a tmpfs and its default settings, on a 48-core machine. The one-minute load average was 3.13
before the run and 2.00 after it, and between 1.6 and 3.1 at the start of each phase.
