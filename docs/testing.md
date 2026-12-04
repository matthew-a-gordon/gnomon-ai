# Testing

The suite runs with plain `cargo test` or with `cargo nextest run`, and every test passes under
both. ADR-0020 records why the suite is built this way. The performance suite is separate and runs
only on demand: see [The performance suite](testing/performance.md).

## What each file covers

| File | Covers |
|---|---|
| [What CI runs](testing/ci.md) | The CI jobs, the required checks, the dependency checks and the pinned versions. |
| [Running the database suites](testing/running.md) | Docker, the commands, the test container and the shared harness. |
| [Lane 3: the Supabase CLI stack](testing/lane-3.md) | The script, its ports and what the lane covers. |
| [Applying the migration files](testing/migrations.md) | `alembic.rs`, `supabase_cli.rs` and `install.rs`. |
| [The Store API and its connections](testing/store.md) | `store_api.rs`, `times.rs`, `connect.rs`, `pool.rs`, `read_committed.rs` and `concurrency.rs`. |
| [Kinds, Nodes, Edges and statements](testing/graph.md) | `kinds.rs`, `nodes.rs`, `precision.rs`, `ranked_merge.rs`, `edges.rs`, `reserved_edge_kinds.rs`, `statements.rs`, `retract_episode.rs` and `node_oracle.rs`. |
| [Erasure](testing/erasure.md) | `erase_episode.rs`, `erase_graph.rs`, `erase_oracle.rs`, Erasure's locks and `max_locks_per_transaction`. |
| [Stage records, derived text and the gap listing](testing/stages-and-derived-text.md) | `stages.rs`, `summaries.rs`, `sentences.rs` and `gaps.rs`. |
| [Communities](testing/stages-and-derived-text.md) | `communities.rs`, the Pipeline's Community refresh against a scripted model (#38). |
| [Full-text Search](testing/full-text-search.md) | `full_text_search.rs`, the BM25 counts and how tests store Sentences. |
| [Vector Search](testing/vector-search.md) | `vector_search.rs`, embeddings and how tests load many of them. |
| [Resolution](testing/resolution.md) | `resolution.rs`, name rows and how tests load many of them. |
| `add_episode.rs` | The Pipeline's `add_episode` (#28): a scripted model client, so no network and no key. Resume, lease, concurrency, conflict reruns and the prompts the model gets. |
| `valid_time.rs` | Valid-time extraction and conversion (#29): recorded model replies in `tests/recordings/valid_time/cases.json` (relative phrases, years, months, days, instants, an unstated time, disagreements), the string and precision check, and the Store's Refinement and Correction of a converted bound. |
| `sentence_stage.rs` | The Sentence stage (#35): batches, a Sentence written from the merged Version, no Valid time in the input, conflict reruns, and a backlog of other Episodes' gaps beyond the stage's limit that the stage leaves alone. A scripted model client. |
| `node_summaries.rs` | Node Summaries (#37): written from a Node's Versions and its Edges' Sentences with the union of their Citations, one per Scope, a regenerated Summary closing the old row, the minimum number of changes, an Erasure leaving a Summary missing until it is rebuilt from the rest, and no Summary in a Search at a past valid-at. A scripted model client. |
| `embedding_stage.rs` | The embeddings stage (#36): each missing text embedded as a document, batches of at most `max_batch`, a partial failure that keeps stored vectors, a repeated text that costs no call, texts of other Episodes left to `maintain`, conflict reruns, usage on the stage record. A scripted model client and embedder. |
| `embed.rs` | The embedder role (#36): the configuration, the built embedder, batching and usage over a local HTTP server. The request and response contract tests read recorded vendor responses in `src/embed/responses`. No database. |
| `add_episode_resolution.rs` | Resolution inside `add_episode` (#31): exact matches, candidates found by vector as well as by text when the Pipeline has an embedder (metered on the graph stage, and text alone when it has none or the call fails), the batched judgement, doubt, `different_from` recording. A scripted model client, so no network and no key. |
| `queue.rs` | The queue worker (#43, ADR-0011): `run_queue` runs queued stages and reports what it ran and left due, the stage limit and the deadline, a stage abandoned at the deadline and finished after its lease, a crashed worker's lease, exponential backoff and the last attempt staying failed, a refusal never retried, two workers claiming without overlap, `maintain` queued by an Erasure or a schedule, and the worker loop stopping on its `Stop`. A scripted model client. Lane 4 runs it through the poolers. |
| `add_episode_lock.rs` | The Scope's lock inside `add_episode` (#32): two concurrent Episodes naming one new company make one Node, a mention that gained a match under the lock is judged again with no lock held (`pg_locks` is read during every model call), a lock timeout runs the write again and leaves the stage due, and the write queues behind an Erasure. A scripted model client. |
| `add_episode_lock_load.rs` | A measurement, ignored by default (#32, #131): a bulk load into one Scope with one worker and with several, with and without Erasures beside it. Prints the lock waits and the deadlocks the server counted. See the header for the command. |
| `add_episode_contradiction.rs` | Contradiction between Edges inside `add_episode` (#33): each label, the unknown-start and starts-before rules, `allow_source_retractions`, `same`, an Edge found by its ends and Kind, and Retract Episode and Erasure undoing it. A scripted model client. |
| `add_episode_stale_plan.rs` | A contradiction plan that went stale under the Scope's lock (#33): a resolution that changes on a pass with passes to spare is planned again, and one that changes on the last pass fails the stage as `graph.stale_plan` for a retry with nothing written. A scripted model client that adds Nodes to the Scope between its calls. |
| `gap_failures.rs` | Failure records of gaps (#39): a recorded gap is not listed until its record is reset, repairing a gap ends its record, no record outlives its Version, Node or Community, and the record of a text goes in the transaction that deletes its last row, an Erasure included. |
| `no_residue_pipeline.rs` | No residue across the Pipeline's tables (#46): random Episodes through `add_episode`, `maintain`, then random Erasures with a rebuild after them. After each step every table is read from the catalog (`support::erasure::assert_no_residue`): no stage record, usage row, Sentence, embedding, token row, Summary, Community or failure record names the erased Episode or holds a value only it stated, every Version cites an Episode that stated its name and plan, no stage record holds text, and the rebuild gives neither model an erased value. Same `TestDb` and `World` as the Store's no-residue suite, so the same images. A scripted model client and embedder. |
| `maintain.rs` | `maintain` (#39, ADR-0025): every gap repaired in the order Sentences, embeddings, Node Summaries, Communities, the embeddings of what those wrote, a second run that calls nothing, the minimum number of changes ignored, a backlog beyond one stage's limit cleared, a rebuild after an Erasure that returns no erased value, refusals recorded and skipped until reset, a back-fill of missing embeddings. A scripted model client and embedder. |
| [The prompt set](testing/prompt-set.md) | `prompt_set.rs` and `prompt_set_grading.rs` (#47): hand-labelled cases run against live models for Valid time, Resolution and contradiction labels, the thresholds and the recorded run. On demand, behind the `prompt-set` feature. |
| `untrusted_episode.rs` | Untrusted Episode text (#34, ADR-0007): with ranked merge on, injected text that makes the model label pairs `contradicts_and_ended`, `contradicts_and_wrong` or `retracted_by_source` ends nothing a higher-Authority Episode stated, the statement stays held and applies if that Episode is erased, Retract Episode undoes it, and a reply outside the labels or schema fails the stage. Fixtures in `tests/recordings/untrusted/cases.json`. A scripted model client. |
| [Search](testing/search.md) | `search.rs`, the one call that fuses the branches. |
| [Tenants, Scopes and who recorded an Episode](testing/tenants-and-scopes.md) | `tenancy.rs`, `writable_scopes.rs` and `recorded_by.rs`. |
| [The SQL boundary](testing/sql-boundary.md) | `sql_boundary.rs`, the adversarial tests that connect as a caller role. |
| [The performance suite](testing/performance.md) | `performance.rs`, `scripts/perf.sh`, the budgets and how a case measures. |
| [Query plans](testing/query-plans.md) | `query_plans.rs` and exploring plans with `scripts/plans.sh`. |
