# Research: how LangChain Deep Agents reads and writes memory, and what a third-party store must implement

Checked on 2026-12-09 against `deepagents` 0.7.46 (PyPI), `deepagents` 1.17.2 (npm), `langgraph` 1.3.0, `langgraph-checkpoint` 4.3.2, `langgraph-checkpoint-postgres` 3.2.1, `@langchain/langgraph` 1.7.7, `@langchain/langgraph-checkpoint` 1.2.3 and `@langchain/langgraph-checkpoint-postgres` 1.2.0. The note uses the glossary's vocabulary where it applies. LangGraph has its own word "namespace" for a store key prefix, and the glossary says not to use that word for a Scope, so this note writes "BaseStore namespace" for LangGraph's and "Scope" for gnomon's. The note lays out the interfaces Deep Agents exposes for memory and persistence, what a store behind them has to provide, and what a design interview has to settle. It does not decide the design.

## The question

How could gnomon act as the memory layer for LangChain Deep Agents, and does gnomon itself need changes for that? This note answers the first half: which interfaces Deep Agents (Python and JS) exposes for memory and persistence, and what a third-party store has to implement to sit behind them.

Constraints already fixed:

- gnomon runs the Store under row-level security as the caller. Every row has a Tenant (ADR-0005), and the database reads verified claims that the application passes in (README, "Claims, Scopes and who recorded an Episode").
- Every Node and Edge that the bindings and the HTTP API write comes from an Episode through the Pipeline. The direct writes (`create_node`, `write_edge`, `correct_node`) are in the Rust crate only (consumer guide, "The interfaces").
- The Python package `gnomon-ai` and the npm package `gnomon-ai` run in the caller's process and start no background tasks (ADR-0016). The server speaks an RPC-style HTTP API (ADR-0017) and MCP (ADR-0019).
- Erasure is deterministic and physical. Retraction ends a belief and leaves it readable in As-of reads (GLOSSARY.md, ADR-0003).

Evidence rules for this note. Every claim cites a primary source: the packages' published source, the langchain-ai repositories at release tags, official pages on docs.langchain.com, or a vendor's own repository. I downloaded the PyPI wheels and npm tarballs and read them, and I read the GitHub repositories at the tags named in section 1. Where the docs and the source disagree, I say so and prefer the source. "Observed" marks a result from a small experiment I ran against `deepagents` 0.7.46 in a throwaway virtual environment, using a scripted fake chat model and `InMemoryStore` (no network, no real model). Sections 8 and 9 are my analysis and are labeled as such. Anything I could not confirm is marked unconfirmed and collected at the end.

## Short answer

- Current versions on 2026-12-09: Python `deepagents` 0.7.46 (released 2026-12-07, classifier "Development Status :: 4 - Beta"), npm `deepagents` 1.17.2 (released 2026-12-08). The two packages are not at feature parity (section 1).
- Deep Agents has no memory store of its own. Memory is files in a virtual filesystem that the model reads and writes with built-in tools (`ls`, `read_file`, `write_file`, `edit_file`, `glob`, `grep`, and `delete` when the backend supports it). The only storage interface is `BackendProtocol`, a file-shaped interface (section 2).
- A third-party backend must implement `ls`, `read`, `grep`, `glob`, `write` and `edit`, and in practice `download_files`, which the memory and skills middleware call. In Python each method has a sync form and an async form (the async default runs the sync one in a thread). In JS each method returns a value or a Promise. Failures come back as a result object with an `error` string, not as an exception (section 2).
- No `BackendProtocol` method receives a Tenant, user or runtime argument. Identity reaches a backend through its constructor or through LangGraph's context variables. Observed: a custom backend can call `get_runtime()` and read the run's `context` and `thread_id` (sections 2 and 6).
- Only `StoreBackend` touches LangGraph's `BaseStore`. It calls `get`, `put`, `search` and `batch` with delete operations. It never sends a search `query`, an `index` argument, a TTL, or a namespace listing, so semantic search and the index config of a store are unused by Deep Agents itself. Its `ls`, `glob` and `grep` load every item in the BaseStore namespace and filter in the client (section 3).
- An implementer of `BaseStore` has to write `batch` and `abatch` in Python and `batch` in JS. The other methods are inherited. The LangGraph docs say five async methods are required, which the source contradicts (section 3).
- `MemoryMiddleware` reads the configured memory files once per thread, in `before_agent`, and caches them in checkpointed state. Observed: after the store changed between two turns of one thread, the second turn still used the old text, and a new thread used the new text. Nothing writes memory except the model, through the file tools (section 5).
- A checkpointer is the other persistence interface. It is keyed by `thread_id`, has no Tenant concept, and needs `get_tuple`, `list`, `put`, `put_writes` and `delete_thread` (async only in JS). Deep Agents keeps files, messages, loaded memory and summarization state in it (section 4).
- Tenancy enters in three places: the BaseStore namespace factory for `StoreBackend`, the `thread_id` for the checkpointer, and, on LangSmith Agent Server only, `rt.server_info.user`. Observed: `server_info` is `None` outside Agent Server. The character rules for namespace components disagree between Deep Agents and `BaseStore`, so an email address as a user ID fails (section 6).
- Third-party precedents exist and are close to gnomon's problem. Zep's own `ZepStore` is a `BaseStore` that delegates exact-key operations to a key-value store and routes `search` to its graph. MongoDB's VFS adapter answers `grep` with hybrid search. Neither is a bi-temporal graph (section 7).
- My analysis: Episodes, Search, Context, tenancy and history map well onto what the interfaces ask for. Path-addressed overwrite, byte-exact read, directory listing, literal grep, synchronous write and "delete" do not map directly (section 8).

## 1. Versions and release state

| Package | Version | Released | Source checked |
| --- | --- | --- | --- |
| `deepagents` (PyPI) | 0.7.46 | 2026-12-07 | [tag `deepagents==0.7.46`](https://github.com/langchain-ai/deepagents/tree/deepagents==0.7.46) |
| `deepagents` (npm) | 1.17.2 | 2026-12-08 | [tag `deepagents@1.17.2`](https://github.com/langchain-ai/deepagentsjs/tree/deepagents@1.17.2) |
| `langgraph` (PyPI) | 1.3.0 | 2026-12-08 | wheel |
| `langgraph-checkpoint` (PyPI) | 4.3.2 | 2026-11-14 | [tag `checkpoint==4.3.2`](https://github.com/langchain-ai/langgraph/tree/checkpoint==4.3.2/libs/checkpoint) |
| `langgraph-checkpoint-postgres` (PyPI) | 3.2.1 | 2026-11-14 | [tag `checkpointpostgres==3.2.1`](https://github.com/langchain-ai/langgraph/tree/checkpointpostgres==3.2.1/libs/checkpoint-postgres) |
| `@langchain/langgraph` (npm) | 1.7.7 | 2026-12-03 | [tag `@langchain/langgraph@1.7.7`](https://github.com/langchain-ai/langgraphjs) |
| `@langchain/langgraph-checkpoint` (npm) | 1.2.3 | 2026-11-17 | [tag `@langchain/langgraph-checkpoint@1.2.3`](https://github.com/langchain-ai/langgraphjs/tree/@langchain/langgraph-checkpoint@1.2.3/libs/checkpoint) |
| `@langchain/langgraph-checkpoint-postgres` (npm) | 1.2.0 | 2026-12-01 | [tag `@langchain/langgraph-checkpoint-postgres@1.2.0`](https://github.com/langchain-ai/langgraphjs/tree/@langchain/langgraph-checkpoint-postgres@1.2.0/libs/checkpoint-postgres) |

Release dates come from PyPI, npm and the GitHub releases pages ([deepagents releases](https://github.com/langchain-ai/deepagents/releases), [deepagentsjs releases](https://github.com/langchain-ai/deepagentsjs/releases)). Both repositories are MIT licensed.

Points that matter for anyone who builds on the interfaces:

- The Python package is pre-1.0 and moves fast. Version 0.7.0 (2026-07-29) is followed by 46 patch releases in 131 days ([CHANGELOG](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/CHANGELOG.md)).
- Version 0.7.0 broke the backend interface. It removed backend factories (a backend must now be an instance), removed `ls_info`, `glob_info` and `grep_raw` in favor of `ls`, `glob` and `grep`, removed `files_update` from `WriteResult` and `EditResult`, made `StoreBackend`'s `namespace` mandatory, and made `write_file` create or overwrite (it was create-only). It also made the agent see a recursive `delete` tool whenever the backend supports it ([CHANGELOG, 0.7.0](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/CHANGELOG.md)).
- The JS package is behind Python on these points. It keeps two protocol versions, `BackendProtocolV1` (deprecated) and `BackendProtocolV2` (current), still accepts a backend factory function, still defaults `backend` to a factory (`(config) => new StateBackend(config)`), and has no `artifactsRoot` on `CompositeBackend` ([protocol.ts](https://github.com/langchain-ai/deepagentsjs/blob/deepagents@1.17.2/libs/deepagents/src/backends/protocol.ts), [agent.ts L188](https://github.com/langchain-ai/deepagentsjs/blob/deepagents@1.17.2/libs/deepagents/src/agent.ts#L188), [composite.ts](https://github.com/langchain-ai/deepagentsjs/blob/deepagents@1.17.2/libs/deepagents/src/backends/composite.ts)).
- Docs lag the source in places (sections 2 and 3). The docs site publishes Markdown for every page (for example [backends.md](https://docs.langchain.com/oss/python/deepagents/backends.md)), so a reader can compare them.

## 2. The backend abstraction

### Where the backend sits

`create_deep_agent` ([graph.py L296](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/deepagents/graph.py#L296)) takes `backend`, `memory` (a list of file paths), `skills`, `store`, `checkpointer` and `context_schema`. It defaults `backend` to `StateBackend()` ([L732](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/deepagents/graph.py#L732)), builds a middleware stack that all share that one backend, and passes `store` and `checkpointer` straight to LangChain's `create_agent`, which compiles a LangGraph graph. The JS `createDeepAgent` has the same parameters, with `contextSchema` and `memory` ([types.ts L459-L482](https://github.com/langchain-ai/deepagentsjs/blob/deepagents@1.17.2/libs/deepagents/src/types.ts#L459)).

### Python: `BackendProtocol`

`BackendProtocol` is an abstract base class, and every method has a default that raises `NotImplementedError` ([protocol.py L404](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/deepagents/backends/protocol.py#L404)). Paths are absolute and start with `/`. Each method has an `a`-prefixed async twin whose default is `asyncio.to_thread(<sync method>)`, so an implementer may write the sync form only. The signatures:

| Method | Signature | Result | Called by |
| --- | --- | --- | --- |
| `ls` | `(path: str)` | `LsResult(error, entries: list[FileInfo])` | the `ls` tool; `SkillsMiddleware` (lists each skills source) |
| `read` | `(file_path: str, offset: int = 0, limit: int = 2000)` | `ReadResult(error, file_data, total_lines, start_line, end_line, next_offset, ...)` | the `read_file` tool |
| `grep` | `(pattern: str, path: str \| None = None, glob: str \| None = None, *, max_count: int \| None = None)` | `GrepResult(error, matches: list[GrepMatch], truncated)` | the `grep` tool |
| `glob` | `(pattern: str, path: str \| None = None)` | `GlobResult(error, matches: list[FileInfo], truncated, truncation_reason)` | the `glob` tool |
| `write` | `(file_path: str, content: str)` | `WriteResult(error, path)` | the `write_file` tool; summarization and large-result offload |
| `edit` | `(file_path: str, old_string: str, new_string: str, replace_all: bool = False)` | `EditResult(error, path, occurrences)` | the `edit_file` tool; summarization (appends to its history file) |
| `delete` | `(file_path: str)` | `DeleteResult(error, path)` | the `delete` tool. Optional: the default raises, and the tool is hidden when the backend does not override it |
| `upload_files` | `(files: list[tuple[str, bytes]])` | `list[FileUploadResponse(path, error)]` | summarization (media), binary offload (`/blobs/<sha256>`) |
| `download_files` | `(paths: list[str])` | `list[FileDownloadResponse(path, content: bytes \| None, error)]` | `MemoryMiddleware`, `SkillsMiddleware`, summarization (reads its own history file), binary offload |

`FileInfo` needs only `path`. `FileData` is `{content: str, encoding: "utf-8" | "base64", created_at?, modified_at?}`. Error codes `file_not_found`, `permission_denied`, `is_directory` and `invalid_path` are standard for upload and download. The docs say to return a result with `error` set and not to raise ([backends, custom backends](https://docs.langchain.com/oss/python/deepagents/backends.md#custom-backends)). Source facts to know:

- The class docstring says `grep` matches a literal string, not a regex. A backend may deviate, and the MongoDB adapter does (section 7).
- `glob` has a detailed shared contract (basename match without `/`, anchored match with `/`, brace expansion, no `..`), and `FileInfo.path` must be absolute, because the permission check matches deny rules against absolute paths only.
- `SandboxBackendProtocol` adds `execute` and `id` for shell backends. Without it, the `execute` tool returns an error. A memory backend does not need it.
- `BackendConsumer` is an optional protocol: `create_deep_agent` calls `bind_backend(backend)` on any middleware that has it ([L810](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/deepagents/backends/protocol.py#L810)).
- `delete` is recursive. On a key-value backend it removes the exact key and every key under `<path>/`.

### JS: `BackendProtocolV2`

The JS interface is `BackendProtocolV2` ([v2/protocol.ts L34](https://github.com/langchain-ai/deepagentsjs/blob/deepagents@1.17.2/libs/deepagents/src/backends/v2/protocol.ts#L34)), which extends the V1 interface minus `read`, `readRaw`, `grepRaw`, `lsInfo` and `globInfo`. Each method returns `MaybePromise<T>`, so there are no separate async methods:

- `ls(path)` returns `LsResult {error?, files?}`.
- `read(filePath, offset = 0, limit = 500)` returns `ReadResult {error?, content?: string | Uint8Array, mimeType?, totalLines?, startLine?, endLine?, nextOffset?}`.
- `readRaw(filePath)` returns `ReadRawResult {error?, data?: FileData}`. This one has no Python counterpart.
- `write(filePath, content)`, `edit(filePath, oldString, newString, replaceAll?)`, `grep(pattern, path?, glob?, maxCount?)`, `glob(pattern, path?)` and optional `delete?(filePath)`.
- Optional `uploadFiles?` and `downloadFiles?` (from V1, [v1/protocol.ts L134-L145](https://github.com/langchain-ai/deepagentsjs/blob/deepagents@1.17.2/libs/deepagents/src/backends/v1/protocol.ts#L134)).

`FileDataV2` holds `content: string | Uint8Array`, a `mimeType`, an optional `encoding` and two ISO timestamps. A backend that returns the V1 shapes is adapted by `adaptBackendProtocol`. A backend may also be a factory `(runtime: BackendRuntime) => backend`, which is deprecated but still resolved on every tool call by `resolveBackend` ([protocol.ts L650-L676](https://github.com/langchain-ai/deepagentsjs/blob/deepagents@1.17.2/libs/deepagents/src/backends/protocol.ts#L650)).

### Behavior differences between Python and JS that bite an implementer

- `download_files` is effectively required in Python. `MemoryMiddleware` and `SkillsMiddleware` call it without a fallback, so a backend that leaves the default in place raises `NotImplementedError` when `memory=` or `skills=` is set ([memory.py L297-L326](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/deepagents/middleware/memory.py#L297)). The docs list it as optional, for sandboxes only. In JS, `loadMemoryFromBackend` falls back to `read` when `downloadFiles` is missing ([memory.ts L220-L238](https://github.com/langchain-ai/deepagentsjs/blob/deepagents@1.17.2/libs/deepagents/src/middleware/memory.ts#L220)).
- A failed memory download is an error in Python (`ValueError`, except `file_not_found`) and a logged-and-skipped condition in JS (`console.debug`, [memory.ts L305-L313](https://github.com/langchain-ai/deepagentsjs/blob/deepagents@1.17.2/libs/deepagents/src/middleware/memory.ts#L305)).
- The docs' protocol reference still says `write` has create-only semantics and that `WriteResult` carries `files_update` ([backends.md, protocol reference](https://docs.langchain.com/oss/python/deepagents/backends.md#protocol-reference)). The 0.7.46 source and changelog say otherwise (write overwrites, no `files_update`).

### Routing: `CompositeBackend`

`CompositeBackend(default, routes, *, artifacts_root="/")` sends each path to the backend with the longest matching prefix and strips the prefix before the call ([composite.py L228-L291](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/deepagents/backends/composite.py#L228)). The docs example routes `/memories/` and `/skills/` to `StoreBackend` and leaves everything else on `StateBackend`. Observed: a backend routed at `/memories/` receives `/AGENTS.md` for the agent path `/memories/AGENTS.md`, so it never sees the route prefix. `ls` of `/` merges the default backend with the route directories. In Python, `artifacts_root` moves the offloaded artifacts (`/conversation_history/`, `/large_tool_results/`, `/blobs/`) under a chosen prefix.

### Built-in backends

`StateBackend` (default, thread-scoped, lives in the checkpointed `files` channel), `StoreBackend` (BaseStore, cross-thread), `FilesystemBackend`, `LocalShellBackend`, `CompositeBackend`, `ContextHubBackend` (a LangSmith Context Hub repo, with commits) and `LangSmithSandbox` ([backends/__init__.py](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/deepagents/backends/__init__.py)).

### What the backend is not told

No method takes a Tenant, a user, a thread or a runtime. Two ways to get identity exist, and both are used in the source:

1. Constructor state. A backend object is built once, so per-user state cannot live there unless the backend is built per request.
2. LangGraph context variables. `StoreBackend` calls `get_store()` and `get_runtime()` inside each method ([store.py L143-L190](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/deepagents/backends/store.py#L143)), and `StateBackend` reads graph state through `CONFIG_KEY_READ` and `CONFIG_KEY_SEND` ([state.py L1-L100](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/deepagents/backends/state.py#L76)). Observed: a plain `BackendProtocol` subclass that calls `langgraph.runtime.get_runtime()` inside `ls`, `read`, `grep`, `glob`, `edit` and `download_files` gets the run's `context` object (the one passed as `context=` to `ainvoke`) and `execution_info.thread_id`, in both the sync path (`invoke`) and the async path (`ainvoke`).

### Who calls the backend, observed

I ran one agent turn with a scripted model that called `ls`, `read_file`, `edit_file`, `grep` and `glob` on `/memories/`. The recording backend saw `download_files(['/AGENTS.md'])` (from `MemoryMiddleware`, before the first model call), then `read('/AGENTS.md', 0, 1000)`, `ls('/')`, `grep('bullets', '/', None, max_count=1000)`, `edit(...)` and `glob('*.md', '/')`. The tools ran in parallel, so their order varied. With `ainvoke` the async twins were called (`adownload_files`, `aread`, `als`, `aedit`). The `read_file` tool asked for 1000 lines, not the default 2000, and `grep` always passed `max_count`. A backend must therefore accept `max_count` on `grep`. The base class checks the signature for it with `_method_accepts_max_count` and caps results afterward when the method does not accept the argument.

## 3. Long-term memory through LangGraph's `BaseStore`

### How Deep Agents uses the store

`StoreBackend` is the only code in Deep Agents that talks to a `BaseStore`. I searched both packages for any other store access and found none ([store.py](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/deepagents/backends/store.py), [store.ts](https://github.com/langchain-ai/deepagentsjs/blob/deepagents@1.17.2/libs/deepagents/src/backends/store.ts)). A file is one store item: the BaseStore namespace comes from the namespace factory, the key is the file path (for example `/AGENTS.md`), and the value is `{content, encoding, created_at, modified_at}`.

| Backend method | Store calls |
| --- | --- |
| `read`, `download_files` | `get(namespace, path)` |
| `write` | `get`, then `put(namespace, path, value)`, with no `index` argument |
| `edit` | `get`, then `put` (read-modify-write, not atomic) |
| `delete` | paginated `search(namespace)` to find keys under the path, then `batch([PutOp(namespace, key, None), ...])` |
| `ls`, `glob`, `grep` | paginated `search(namespace, limit=100, offset=...)` with no `query` and no `filter`, until it has every item, then filter in Python or TypeScript |

So a namespace with N files costs N items per `ls`, `glob` or `grep`. The code says it filters locally "to avoid coupling to store-specific filter semantics" ([store.py L330-L340](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/deepagents/backends/store.py#L327)). It never calls `list_namespaces`, never sets a TTL, never reads `score`, and never passes `query`. Semantic search is therefore not used by Deep Agents. It is available only to code that you write (a tool, or LangMem) against the same store. If the store has an index config, every `put` embeds the item's fields (default: the whole value, `fields=["$"]`), because `StoreBackend` passes no `index` argument ([base.py, `IndexConfig`](https://github.com/langchain-ai/langgraph/blob/checkpoint==4.3.2/libs/checkpoint/langgraph/store/base/__init__.py#L578)).

### What `BaseStore` requires of an implementer (Python)

`BaseStore` ([base/__init__.py L708](https://github.com/langchain-ai/langgraph/blob/checkpoint==4.3.2/libs/checkpoint/langgraph/store/base/__init__.py#L708)) has two abstract methods: `batch(ops: Iterable[Op]) -> list[Result]` and `abatch(...)`. Everything else (`get`, `put`, `delete`, `search`, `list_namespaces` and their async twins) builds `Op` objects and calls `batch` or `abatch`. Zep's integration states the same thing in its README: "Only the two abstract methods (`batch` / `abatch`) are implemented" ([ZepStore README](https://github.com/getzep/zep/blob/5e9f35d7c7dcc7eb1d92f180d9296f39a8c64de8/integrations/langgraph/python/README.md)). The LangGraph docs say all five async methods are required ([stores, build a custom store](https://docs.langchain.com/oss/python/langgraph/stores.md#build-a-custom-store)). That matches no abstract-method check in the source. It describes what a store has to behave like, not what the class enforces. The same docs page says there is no conformance suite for custom stores.

The four operation types, in `langgraph.store.base`:

| Op | Fields | Result |
| --- | --- | --- |
| `GetOp` | `namespace: tuple[str, ...]`, `key: str`, `refresh_ttl: bool = True` | `Item` or `None` |
| `SearchOp` | `namespace_prefix`, `filter: dict \| None`, `limit = 10`, `offset = 0`, `query: str \| None`, `refresh_ttl` | `list[SearchItem]` (an `Item` plus `score`) |
| `PutOp` | `namespace`, `key`, `value: Mapping \| None` (`None` means delete), `index: False \| list[str] \| None`, `ttl: float \| None` (minutes) | `None` |
| `ListNamespacesOp` | `match_conditions` (prefix or suffix with `*` wildcards), `max_depth`, `limit = 100`, `offset = 0` | `list[tuple[str, ...]]` |

- `Item` has `value` (a JSON-like dict), `key`, `namespace`, `created_at` and `updated_at`. That is the whole of its time model.
- `filter` supports exact match and `$eq`, `$ne`, `$gt`, `$gte`, `$lt` and `$lte`.
- A store that cannot do semantic search should raise `NotImplementedError` when `query` is set (docs). `InMemoryStore`, `PostgresStore` and the others take an `index` config (`dims`, `embed`, `fields`) for that. `BaseStore` has class attributes `supports_ttl` and `ttl_config`.
- `put` of an `Item` with `ttl` set on a store whose `supports_ttl` is false raises. Namespace labels are validated by the public methods and, if a store calls `validate_op_namespace`, by `batch` too.
- Python stores that run on an event loop can subclass `AsyncBatchedBaseStore`, which queues operations and runs them in a background task ([batch.py](https://github.com/langchain-ai/langgraph/blob/checkpoint==4.3.2/libs/checkpoint/langgraph/store/base/batch.py)). Its constructor needs a running loop.

### What `BaseStore` requires of an implementer (JS)

The JS `BaseStore` ([store/base.ts L407](https://github.com/langchain-ai/langgraphjs/blob/@langchain/langgraph-checkpoint@1.2.3/libs/checkpoint/src/store/base.ts#L407)) has one abstract method: `batch(operations): Promise<OperationResults>`. `get`, `search(namespacePrefix, {filter, limit, offset, query})`, `put`, `delete` and `listNamespaces` call it. It has no TTL. Operation shapes are `GetOperation`, `SearchOperation`, `PutOperation` (`value: null` means delete) and `ListNamespacesOperation`. `IndexConfig` is `{dims, embeddings: Embeddings, fields?}`. Items carry `createdAt` and `updatedAt` as `Date`.

### Namespace rules, and a mismatch

Three sets of rules apply to a namespace component, and they do not agree. I tested each.

| Component | Deep Agents `StoreBackend` | Python `BaseStore` | JS `BaseStore` |
| --- | --- | --- | --- |
| `alice` | accepted | accepted | accepted |
| `alice@example.com` | accepted (the regex allows `@` and `.`) | rejected (`InvalidNamespaceError`, no `.`) | rejected |
| `org:acme` | accepted (the regex allows `:`) | accepted | rejected (no `:`) |
| `a.b` | accepted | rejected | rejected |

Observed with `InMemoryStore` from `langgraph-checkpoint` 4.3.2 and `@langchain/langgraph-checkpoint` 1.2.3. The sources: `_NAMESPACE_COMPONENT_RE` in [store.py L46](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/deepagents/backends/store.py#L46) and [store.ts L46](https://github.com/langchain-ai/deepagentsjs/blob/deepagents@1.17.2/libs/deepagents/src/backends/store.ts#L46), `_validate_namespace_labels` in [base/__init__.py L1325](https://github.com/langchain-ai/langgraph/blob/checkpoint==4.3.2/libs/checkpoint/langgraph/store/base/__init__.py#L1325), and `validateNamespace` in [store/base.ts L24](https://github.com/langchain-ai/langgraphjs/blob/@langchain/langgraph-checkpoint@1.2.3/libs/checkpoint/src/store/base.ts#L24). The Deep Agents docs name `@`, `.`, `+` and `:` as allowed, and the same docs recommend `rt.server_info.user.identity` as a component. A user identity that is an email address passes Deep Agents' check and then fails in the store. Both namespace roots are also constrained: a store rejects a root label of `langgraph` for writes.

`PostgresStore` (first-party) explains the dot rule: it joins the namespace with `.` into a `prefix` text column ([store/postgres/base.py L1284](https://github.com/langchain-ai/langgraph/blob/checkpointpostgres==3.2.1/libs/checkpoint-postgres/langgraph/store/postgres/base.py#L1284)).

### First-party Postgres store, as a reference

`PostgresStore` and `AsyncPostgresStore` create `store(prefix text, key text, value jsonb, created_at, updated_at, expires_at, ttl_minutes, PRIMARY KEY (prefix, key))`, a `text_pattern_ops` index on `prefix`, and, when an index config is set, a `store_vectors(prefix, key, field_name, embedding vector(dims))` table with a foreign key back to `store` and an optional HNSW or IVF index ([base.py L64-L146](https://github.com/langchain-ai/langgraph/blob/checkpointpostgres==3.2.1/libs/checkpoint-postgres/langgraph/store/postgres/base.py#L64)). There is no tenant column and no row-level security. Isolation is whatever the namespace prefix says. The JS package has a `PostgresStore` too ([store/index.ts](https://github.com/langchain-ai/langgraphjs/blob/@langchain/langgraph-checkpoint-postgres@1.2.0/libs/checkpoint-postgres/src/store/index.ts)).

### Agent Server

LangSmith Agent Server provisions a Postgres store and checkpointer. It can use a custom `BaseStore` instead: `langgraph.json` takes a `store.path` that points to an async context manager yielding a store, and a custom store replaces the built-in one entirely. The docs mark the feature alpha ([custom store](https://docs.langchain.com/langsmith/custom-store.md)). The docs link a matching page for custom checkpointers, which I did not read.

## 4. Short-term thread state: the checkpointer

### What Deep Agents puts in it

The checkpointer stores LangGraph state per thread. For a Deep Agent that state includes `messages`; `files` (the `StateBackend` channel, a `DeltaChannel` with a snapshot every 50 steps, [filesystem.py L1408-L1412](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/deepagents/middleware/filesystem.py#L1408)); `memory_contents` and `skills_metadata` (loaded once per thread, section 5); and the summarization event and session ID. With the default `StateBackend`, anything the agent writes as a file, including offloaded conversation history, is therefore in the checkpoint. The docs say the same: short-term memory is the thread's state, long-term memory is the store ([memory](https://docs.langchain.com/oss/python/deepagents/memory.md)).

### What `BaseCheckpointSaver` requires

Python ([checkpoint/base/__init__.py L199](https://github.com/langchain-ai/langgraph/blob/checkpoint==4.3.2/libs/checkpoint/langgraph/checkpoint/base/__init__.py#L199)). Nothing is decorated abstract. These methods raise `NotImplementedError` until overridden, each with an `a`-prefixed async twin:

- Base set, which the conformance suite requires: `get_tuple(config) -> CheckpointTuple | None`, `list(config, *, filter, before, limit) -> Iterator[CheckpointTuple]`, `put(config, checkpoint, metadata, new_versions) -> RunnableConfig`, `put_writes(config, writes, task_id, task_path="")`, `delete_thread(thread_id)`.
- Optional extensions: `delete_for_runs(run_ids)`, `copy_thread(source, target)`, `prune(thread_ids, *, strategy)` and `get_delta_channel_history(*, config, channels)`. The last has a working default that walks `get_tuple` and `parent_config`, and the docstrings warn that `prune` and `copy_thread` must keep the full ancestor chain for `DeltaChannel` state, which `files` uses.
- `get_tuple` must return pending writes in `writes_sort_key` order, `(task_path, task_id, idx)`.

JS ([base.ts L180-L239](https://github.com/langchain-ai/langgraphjs/blob/@langchain/langgraph-checkpoint@1.2.3/libs/checkpoint/src/base.ts#L180)): five abstract async methods, `getTuple`, `list` (an async generator), `put`, `putWrites` and `deleteThread`. `getDeltaChannelHistory` has a default.

Conformance tests exist for both: [`langgraph-checkpoint-conformance`](https://github.com/langchain-ai/langgraph/tree/checkpoint==4.3.2/libs/checkpoint-conformance) 0.0.2 (Python, with base and extended capability sets) and [`@langchain/langgraph-checkpoint-validation`](https://github.com/langchain-ai/langgraphjs/tree/@langchain/langgraph-checkpoint@1.2.3/libs/checkpoint-validation) (JS).

### Keys and tenancy

The key is `thread_id`, with `checkpoint_ns` and `checkpoint_id` below it. The caller passes it in `config["configurable"]["thread_id"]` ([persistence docs via going-to-production](https://docs.langchain.com/oss/python/deepagents/going-to-production.md)). The first-party `PostgresSaver` creates `checkpoints`, `checkpoint_blobs` and `checkpoint_writes` tables whose primary keys start with `thread_id`, and has no tenant column ([checkpoint/postgres/base.py L46-L80](https://github.com/langchain-ai/langgraph/blob/checkpointpostgres==3.2.1/libs/checkpoint-postgres/langgraph/checkpoint/postgres/base.py#L46)). Thread ownership is an Agent Server feature (authorization handlers), not part of the saver interface.

## 5. Middleware and hooks: when they read and write

All of these call the one `backend` instance. Nothing in Deep Agents writes to memory on its own initiative except the offload paths below. The model decides what to remember.

| Component | Reads | Writes | Notes |
| --- | --- | --- | --- |
| `MemoryMiddleware` (when `memory=[paths]`) | `download_files(sources)` in `before_agent`, then injects the text into the system prompt in `wrap_model_call` | nothing | Skipped when `memory_contents` is already in state ([memory.py L297-L326](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/deepagents/middleware/memory.py#L297)). The prompt tells the model to call `edit_file` to save what it learns. HTML comments are stripped before injection. |
| `SkillsMiddleware` (when `skills=[dirs]`) | `ls` of each source, then `download_files` of each `SKILL.md`, in `before_agent` | nothing | Skipped when `skills_metadata` is already a list in state ([skills.py L1158-L1180](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/deepagents/middleware/skills.py#L1158)). Skill bodies are read on demand with `read_file`. |
| File tools (`FilesystemMiddleware`) | `read_file`, `ls`, `glob`, `grep` | `write_file`, `edit_file`, `delete` | The only path by which the model changes memory. Permission rules (`permissions=`) run in the middleware, before the backend, and "direct backend usage does not currently incorporate `permissions`" ([graph.py docstring](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/deepagents/graph.py#L296)). |
| Summarization | `download_files` for its own history file | `write` or `edit` to `/conversation_history/{session_id}.md` before it replaces old messages with a summary; `upload_files` for inline media | The summary text names the path so the model can `read_file` it. The session ID is internal and per invocation ([summarization.py L843-L877](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/deepagents/middleware/summarization.py#L843)). The JS docstring says the file is named by thread ID. |
| Tool-result and human-message eviction | `read_file` later, by the model | `write` to `/large_tool_results/{tool_call_id}` (default threshold 20,000 tokens) and `/conversation_history/{uuid}.md` (human messages over 50,000 tokens) | Defaults in [filesystem.py L2008-L2009](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/deepagents/middleware/filesystem.py#L2008). |
| Binary offload (opt-in `offload_binary_content`) | `download_files` | `upload_files` to `/blobs/<sha256>` | Warns and turns off when `/blobs/` routes to `StateBackend`. |
| Subagents (`task` tool) | the same backend | the same backend | The general-purpose subagent gets the parent's backend. A subagent with `mode="fork"` also gets `MemoryMiddleware` ([graph.py L817](https://github.com/langchain-ai/deepagents/blob/deepagents==0.7.46/libs/deepagents/deepagents/graph.py#L817)). |

### Memory is read once per thread

Observed. I ran three invocations with `InMemorySaver` and a `StoreBackend` routed at `/memories/`: turn 1 on thread `t1` (the memory file said "concise"), then I changed the file directly in the store, then turn 2 on `t1`, then turn 1 on a new thread `t2`. The system prompt that reached the model held the old text on turn 2 of `t1` and the new text on `t2`. The cause is in the source: `memory_contents` is an ordinary state channel marked private only for the input and output schemas (`PrivateStateAttr`), so the checkpointer persists it, and `before_agent` returns early when the key exists. An update made outside the agent is visible to a thread only if the key is cleared. The model's own `edit_file` call does change the file, but the injected prompt text on later turns of the same thread stays as loaded.

### The documented patterns

The memory docs describe three scopes (agent, user, organization), each a different namespace factory behind a route, and a "background consolidation" pattern. In that pattern a second deep agent runs on a cron schedule, reads recent threads through the LangGraph SDK (`client.threads.search`, `get_state`) and merges facts into the memory files ([memory, background consolidation](https://docs.langchain.com/oss/python/deepagents/memory.md#background-consolidation)). They also say shared memory is a prompt-injection path and recommend read-only access to organization memory through `permissions` ([going to production, scoping](https://docs.langchain.com/oss/python/deepagents/going-to-production.md)). Past conversations are searchable only by wrapping `threads.search` in a tool; the checkpointer interface has no search.

## 6. Where tenancy and identity enter

| Place | What it carries | Python | JS |
| --- | --- | --- | --- |
| Namespace factory of `StoreBackend` | the BaseStore namespace, so isolation between users, assistants or organizations | `Callable[[Runtime], tuple[str, ...]]`. `Runtime` has `context`, `store`, `execution_info` (`thread_id`, `run_id`, `checkpoint_id`) and `server_info` ([runtime.py L27-L125](https://github.com/langchain-ai/langgraph/blob/1.3.0/libs/langgraph/langgraph/runtime.py#L27)) | `(context: StoreBackendContext) => string[]` where the context is `{state, config, assistantId}`, or a static array ([store.ts L106-L135](https://github.com/langchain-ai/deepagentsjs/blob/deepagents@1.17.2/libs/deepagents/src/backends/store.ts#L106)) |
| `context_schema` and `context=` on invoke | per-run data that tools, middleware and namespace factories read, for example `user_id` or `org_id` | `rt.context` | `contextSchema`; the JS `Runtime` has `context` too, but the JS `StoreBackend` does not pass it to the namespace factory |
| `rt.server_info` | assistant ID, graph ID and the authenticated user (`user.identity`), set by LangSmith Agent Server | `ServerInfo`, which is `None` when running open-source LangGraph without Agent Server. Observed: `None` in a local run | the JS `Runtime` has a `serverInfo` field ([runnable_types.ts L118](https://github.com/langchain-ai/langgraphjs/blob/@langchain/langgraph@1.7.7/libs/langgraph-core/src/pregel/runnable_types.ts#L118)), but the JS namespace factory does not receive it |
| `config["configurable"]` | `thread_id`, and on Agent Server auth fields such as `langgraph_auth_user_id` | `get_config()` | `getConfig()`; the JS docs use `config.configurable.langgraph_auth_user_id` for the user ([backends.md](https://docs.langchain.com/oss/javascript/deepagents/backends.md)) |
| `thread_id` | the checkpointer key, caller-chosen | in `config` | in `config` |
| Agent Server authorization handlers | rewrite or check the namespace on calls to the server's `/store` API | by default "store namespaces are shared across all callers" ([store-auth](https://docs.langchain.com/langsmith/store-auth.md)) | same |

Facts about these:

- With no namespace factory, Python 0.7.46 refuses to build a `StoreBackend` (the keyword has no default). JS 1.17.2 falls back to `[assistantId, "filesystem"]` and then to `["filesystem"]`, a single shared namespace, and the JS docs say the parameter becomes required in v1.9.0, which is already past ([store.ts L339-L359](https://github.com/langchain-ai/deepagentsjs/blob/deepagents@1.17.2/libs/deepagents/src/backends/store.ts#L339), [backends.md](https://docs.langchain.com/oss/javascript/deepagents/backends.md)).
- The JS memory docs show `namespace: (rt) => [rt.serverInfo.user.identity]` ([memory.md](https://docs.langchain.com/oss/javascript/deepagents/memory.md)). The 1.17.2 source passes `{state, config, assistantId}`, not a runtime, so that example does not match the code I read.
- The Agent Server authorization handlers act on requests to the server's own store routes. `StoreBackend` calls the store object inside the graph process. I found no source that routes those calls through the handlers, so I treat them as separate paths (unconfirmed).
- Neither `BaseStore` nor `BaseCheckpointSaver` verifies identity. Both trust the namespace or `thread_id` they are given, as gnomon's Store trusts the claims it is given.

## 7. Existing third-party implementations

| Project | Interface | What it does | What it teaches |
| --- | --- | --- | --- |
| [`ZepStore`](https://github.com/getzep/zep/blob/5e9f35d7c7dcc7eb1d92f180d9296f39a8c64de8/integrations/langgraph/python/src/zep_langgraph/store.py) (Zep, `zep-langgraph`) | `BaseStore` | A "hybrid delegate". An inner key-value store (default `InMemoryStore`) answers `get`, `put`, `delete` and `list_namespaces`. Every `put` is also sent to Zep with `graph.episode.add(graph_uuid, type="json")`. `search` goes to Zep's semantic graph search. | Zep says a graph "cannot faithfully honour exact-key get / update / hard delete / read-after-write", and notes that its ingestion is asynchronous, so a written value is not searchable at once ([README](https://github.com/getzep/zep/blob/5e9f35d7c7dcc7eb1d92f180d9296f39a8c64de8/integrations/langgraph/python/README.md)). Its primary path is not the store: graph nodes and tools call Zep directly. Each Zep graph is addressed by a server-generated UUID. |
| [`langchain-mongodb-deepagents-vfs`](https://github.com/langchain-ai/langchain-mongodb/tree/fd5a9016c8bc10d17432e2f515837b22b6f1f07c/libs/langchain-mongodb-deepagents-vfs) (LangChain, MongoDB) | `BackendProtocol` | Files live in S3. The backend answers `grep`, `glob` and `ls` from MongoDB Atlas (vector, full-text and `$rankFusion` hybrid search) and passes `read`, `write`, `edit`, `upload_files` and `download_files` through. | `grep` is not literal here: it takes a natural-language query and returns `GrepMatch` entries ordered by relevance, with rank expressed only by list order because `GrepMatch` has no score ([backend.py L281-L304](https://github.com/langchain-ai/langchain-mongodb/blob/fd5a9016c8bc10d17432e2f515837b22b6f1f07c/libs/langchain-mongodb-deepagents-vfs/langchain_mongodb_deepagents_vfs/backend.py#L281)). Listed on the docs site's backend page. |
| [`langchain-azure-storage`](https://github.com/langchain-ai/langchain-azure/tree/main/libs/azure-storage) | `BackendProtocol` | Azure Blob Storage as workspace, memory and artifact files. | Listed on the [backends integrations page](https://docs.langchain.com/oss/python/integrations/backends.md). I did not read its source. |
| [`langgraph-store-mongodb`](https://github.com/langchain-ai/langchain-mongodb/tree/fd5a9016c8bc10d17432e2f515837b22b6f1f07c/libs/langgraph-store-mongodb) | `BaseStore` | A Mongo-backed store with vector search and an optional reranker config. | Listed with the Postgres, Redis, CockroachDB, SingleStore and other stores on the [store integrations page](https://docs.langchain.com/oss/python/integrations/long-term-memory/index.md). |
| [`deepagents-backends`](https://pypi.org/project/deepagents-backends/) 0.2.0 (community, 2026-04-17) | `BackendProtocol` | S3 and PostgreSQL file backends. The Postgres table is keyed by `path` alone. | Its source defines `ls_info`, `grep_raw` and `glob_info` and returns a string from `read`. The 0.7.0 release removed those names, so I expect it to fail against 0.7.46 (I did not run it). It shows the cost of the interface's churn. |
| `PostgresSaver`, `PostgresStore` | checkpointer, `BaseStore` | First-party, plain Postgres (sections 3 and 4). | No tenant column. |
| [LangMem](https://github.com/langchain-ai/langmem/tree/162f0c57208c13e21c5d3fac580bcdb7b74f42cd) | uses a `BaseStore` | Memory tools that call `store.search`, `put` and the async twins (for example [knowledge/tools.py](https://github.com/langchain-ai/langmem/blob/162f0c57208c13e21c5d3fac580bcdb7b74f42cd/src/langmem/knowledge/tools.py)). | This is the code that does use a store's semantic `query`. The latest PyPI release is 0.0.30 (2025-10-27). I did not test it with Deep Agents. |
| Mem0 | none | Its LangGraph guide calls `MemoryClient.search` and `add` inside graph nodes and keeps `mem0_user_id` in graph state ([guide](https://docs.mem0.ai/integrations/langgraph)). | I found no Mem0 `BaseStore` or `BackendProtocol` in the Mem0 repository search I ran (unconfirmed, section "Not confirmed"). |

The two vendor precedents that matter most are opposite choices for the same mismatch. Zep keeps a key-value store beside its graph to honor the `BaseStore` contract. MongoDB keeps file semantics for reads and writes and puts the retrieval engine behind `grep`.

## 8. What maps onto a bi-temporal graph and what does not (my analysis)

This section is my reading of sections 2 to 7 against the glossary and the consumer guide. It is not from a source.

### What maps naturally

- A memory write is a source, and gnomon records sources. An Episode is immutable, carries a Reference time, an Authority and `recorded_by`, and keeps Citations from every Version it supports. A `write_file` or `edit_file` of memory text could be an Episode. That gives memory what `StoreBackend` lacks: `put` overwrites and keeps only `created_at` and `updated_at`, while gnomon keeps every earlier state readable by an As-of read at a known-at instant.
- Corrections, Ends of validity and Retractions are vocabulary the file tools lack. The memory prompt tells the model to record when the user corrects it. gnomon distinguishes a wrong belief (Correction, Retraction) from a true one that stopped being true (End of validity). A flat file cannot say which.
- The Tenant and Scope model fits the namespace idea. A BaseStore namespace such as `(user_id,)` or `(org_id,)` is close to a Scope under a Tenant. gnomon takes the Tenant from verified claims and rejects a mismatch (`tenant_mismatch`), where `StoreBackend` takes whatever tuple the factory returns.
- Recall fits Search and Context better than `grep`. Context returns a token-budgeted text block and typed rows, selected by hybrid Search, which is closer to what an injected memory block needs than a literal substring match. The MongoDB adapter is a precedent for answering `grep` this way.
- A tool-shaped integration needs no backend. Deep Agents accepts any tool and loads tools from MCP servers ([tools](https://docs.langchain.com/oss/python/deepagents/tools.md)). gnomon's MCP tools (`context`, `search`, `get_as_of`, `citations`, `add_episode`, `retract_episode`) are the shape of a memory tool already.
- Erasure and per-user removal are things the file interfaces cannot express and a compliant memory needs.

### What does not map directly

- Path-addressed overwrite. A file path is a mutable name for the latest text. gnomon has no path. An Episode ID is fixed by its content, Scope, Reference time and Authority, and reusing an ID with other values fails with `episode_id_reused`. A path-to-Episode index would have to live somewhere.
- Byte-exact read. `read_file` and `download_files` return stored text unchanged. gnomon stores the Episode text unchanged (readable through `get_as_of` on an Episode), but the graph holds derived Versions, Summaries and Sentences, not the file. Reading a path as "what I wrote" is an Episode read. Reading it as "what we know" is Context.
- `ls`, `glob` and literal `grep`. The agent's file tools expect a directory tree and exact matches. I found no call that lists Episodes in a Scope, in the consumer guide's list or among the Rust `Store` methods I searched. Search returns Versions, Summaries and Communities, not lines. A `GrepMatch` needs a path, a 1-indexed line and the line text.
- Edit as exact string replacement. `edit_file` is a read-modify-write on one file. In gnomon the equivalent is a new Episode, and the Pipeline decides how Versions change.
- Synchronous write. The file tools return immediately. `add_episode` runs Pipeline stages with model calls and waits for them by default. A stage has a 300 second deadline and a retry lease of 360 seconds (consumer guide, "Cancellation and deadlines"). With `wait: false` it returns once the Episode is stored, and the derived Versions arrive after a worker runs the queue. Zep describes the same lag.
- `delete`. It is recursive and physical on key-value backends. gnomon has two things that could stand for it, Retraction (reversible in reads, history kept) and Erasure (physical, deterministic, needs a role grant that the migrations give to no role by default). They answer different questions, and the agent's tool does not say which it means.
- Time. No Deep Agents tool, backend method or BaseStore operation takes a valid-at or known-at instant. The bi-temporal read is unreachable through the file interface unless a new tool exposes it, or a run fixes the instants once.
- Read scope. The generated `SearchRequest` and `ContextRequest` types in the Python binding have no `scope` field, so a read covers the Scopes the claims allow. A write names one Scope. A namespace-per-call model reads one namespace.
- Structured values. `BaseStore` items are arbitrary JSON, filterable by field. gnomon's Kinds are registered JSON Schema profiles. An arbitrary `put` value has no Kind.

### Which interface fits which part

- `BackendProtocol` at one route (such as `/memories/`) is the path through which the existing `memory=` and `edit_file` flow would reach gnomon unchanged. It carries the file-shape mismatches above.
- `BaseStore` is used by Deep Agents only through `StoreBackend`, so implementing it helps only code that calls the store directly, such as LangMem, a custom tool, or the Agent Server `/store` API. ZepStore's authors treat it as secondary for the same reason.
- The checkpointer is a separate matter. It holds execution state, not knowledge, and its contract (full ancestor chains, `DeltaChannel` snapshots, `thread_id` keys, no Tenant) has little in common with gnomon's data model. First-party `PostgresSaver` already works on plain Postgres.
- A tool-only integration (MCP or HTTP tools, no backend) touches none of these interfaces and none of their churn.

## 9. Questions the design interview has to settle

1. Which integration shapes are in scope: tools only (MCP or HTTP, or a Python and JS package of LangChain tools), a `BackendProtocol` route, a `BaseStore`, or a combination? A checkpointer is likely out of scope, but that is a decision.
2. If there is a backend, which paths does it own? Routing only `/memories/` leaves summarization history, large tool results and blobs in `StateBackend`. Routing `/` sends all of them to gnomon as Episodes.
3. What is a "file" in gnomon: an Episode, a Node of a Kind with a text property, or an Episode plus an external path index? The bindings and the HTTP API cannot write Nodes directly, only Episodes. Does the design need direct Node writes, which only the Rust crate has?
4. What does each file operation return and mean: `read` (original text or derived Context), `write` and `edit` (a new Episode), `ls` and `glob` (what lists them, given no list-Episodes call), `grep` (literal or ranked Search), `delete` (Retraction, Erasure, or refused)?
5. How does the memory reach the prompt? `MemoryMiddleware` loads fixed paths once per thread and caches them, without the user's query. Context needs a query. Is the injected block a file the backend assembles, a custom middleware, or a tool the model calls? How stale may it be within a thread, given the observed caching?
6. How does verified identity reach gnomon? A binding wants all verified claims unchanged (`as_user`), and the HTTP API and MCP want a bearer token. A backend method gets neither. Candidate carriers are a constructor argument, `context=` on invoke, `config["configurable"]`, or `rt.server_info.user`. Can Agent Server's authenticated user carry the claims gnomon needs, and where does the Tenant come from?
7. How do BaseStore namespace components map to Tenant and Scope, given the character mismatch (an email-shaped user ID fails in `BaseStore` in both languages and `:` fails in JS)? Does gnomon's Scope accept what Deep Agents will pass?
8. How slow may a write be? Does a memory write wait for the Pipeline (`wait: true`), return after the Episode is stored (`wait: false`) with the queue run elsewhere, and what does the agent read back in the meantime? Which side's timeout applies?
9. What happens when two agents or threads edit the same memory at once? `StoreBackend` has no concurrency control. gnomon has ranked merge by Authority, Reference time and Recorded time, only for Kinds set to ranked merge, and only through the Rust crate's `set_merge_rule`.
10. Is bi-temporal access exposed to the model (a tool with valid-at and known-at), fixed per run (the instants at run start), or hidden?
11. Which Authority and Reference time does a memory Episode get? `add_episode` requires `reference_time` and `scope`, and a file tool call carries neither.
12. What does the agent see on an error? The backend contract returns an `error` string, and gnomon has stable codes (`forbidden`, `tenant_mismatch`, `unavailable`, `conflict`). Which codes become model-readable messages, and which are retried?
13. Where does the package live and which versions does it support? The Python interface changed incompatibly in 0.7.0 and ships a patch about every three days. The JS interface has two protocol versions. One package for each language, pinned to a range, needs an owner and a compatibility test against the live packages.
14. For the tool-only path: does the MCP endpoint, which serves the 2026-07-28 specification (ADR-0019), work with Deep Agents' MCP client? See the unconfirmed list.
15. What in gnomon would have to change, if anything? Facts from this note that bear on it: no list of Episodes in a Scope, no scope field on `search` and `context`, no key for upsert-by-name, an async Pipeline behind a synchronous-looking write, and a direct-write API only in the Rust crate. Which of these matter depends on the answers above.

## Not confirmed

- Whether `StoreBackend` calls bypass the Agent Server's store authorization handlers. I read the docs and found no statement either way, and I did not run Agent Server.
- Whether the Agent Server's authenticated user object (`rt.server_info.user`) can carry arbitrary verified claims, such as `app_metadata.tenant_id`, to the backend. The docs name `identity`, and the type is a `BaseUser` protocol, which I did not read in full.
- Whether `langchain.mcp` (beta, built on `fastmcp`) or `langchain-mcp-adapters` can talk to a server that serves only MCP 2026-07-28. `langchain-mcp-adapters` 0.3.2 requires `mcp<2`, and `mcp` 1.30.0 lists protocol versions up to 2025-11-25 in its source. The `mcp` 2.x line (2.3.0) mentions 2026-07-28. I did not test any client against gnomon. Also unconfirmed: whether gnomon's endpoint serves the older era to such a client (ADR-0019 chose the current specification, and the MCP research note covers `rmcp`'s legacy mode).
- How `AsyncPostgresStore` and the JS stores behave under a call from `StoreBackend`'s sync methods inside a running event loop. I read the batching code but ran no Postgres.
- Whether Mem0 or Zep publishes a `BackendProtocol` for Deep Agents. A code search of `mem0ai/mem0` and `getzep/zep` for `deepagents` returned nothing, and the docs pages I read show none, but I did not search their issue trackers or other repositories.
- The source of `langchain-azure-storage` and the behavior of the Azure Blob backend against 0.7.46. I read only its listing.
- Whether `deepagents-backends` 0.2.0 fails on 0.7.46. I read its method names and compared them with the 0.7.0 changelog. I did not run it.
- The exact Agent Server contract for a custom checkpointer. The custom store page links to one, and I did not read it.
- Whether the JS `StoreBackend` and Python `StoreBackend` agree on item format for a shared store. The Python value is `{content: str, encoding, created_at, modified_at}`. The JS `convertStoreItemToFileData` accepts a string, a line array or a byte array and a `mimeType`, and I did not run a cross-language read.
- Semantic-search behavior of `PostgresStore` when `index` is set and `StoreBackend` puts a whole file value: I read the migrations and the default, and did not measure embedding cost.
- Behavior of `MemoryMiddleware` when the checkpointer is absent (so no thread state persists). With no checkpointer the cache does not outlive one invocation, which I expect but did not run.
