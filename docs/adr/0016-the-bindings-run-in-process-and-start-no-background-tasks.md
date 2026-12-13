---
status: accepted
---

# The bindings expose both APIs, run in the consumer's process and start no background tasks

The Python (PyO3) and Node (napi-rs) bindings expose the Pipeline API as the main entry point and the Store API beside it, so a consumer who only wants `add_episode` and `context` never touches a Store call, and one who needs an As-of read, Retract Episode or Erasure in-process can still make it. A binding owns one process-global tokio runtime, and the core takes a runtime handle. A binding starts no timer, worker or keepalive of its own. Everything it does happens inside a call the consumer made, because a serverless host may freeze a function as soon as its response returns, and a stage stranded half-way by a frozen task would only be recovered when its lease ran out.

The queue is run by a bounded call, `run_queue`, which claims due stage records, runs them, and returns when a deadline or a stage limit is reached or the queue is empty (ADR-0011). The server's polling loop is a loop around the same call. In the bindings `add_episode` waits for its stages by default (`wait: true`). A consumer who wants `wait: false` runs `run_queue` from its own scheduler, or runs the server's worker.

A consumer may replace three of the Pipeline's seams with a function in its own language, and the rest stay in Rust:

- `ModelClient`, `Embedder` and `Reranker` take async callbacks. Each call is a network round trip, so the cost of crossing the FFI is small beside it.
- `Formatter` and `TokenCounter` cannot be replaced from a binding. A binding names one of the built-in formats, and `context` sizes rows with the bytes-based estimate. A Rust consumer can still implement either trait.
- `CommunityDetector` cannot be replaced from a binding.

`context` returns the rows it selected alongside the formatted text, in the same order. The rows are the ones that fit the budget in the chosen format, so a consumer who wants another shape builds it from the rows in its own language, with no FFI round trip per row. A consumer whose shape is longer than the chosen format picks the closest built-in or leaves headroom in the budget. The row types come from the shared Rust types, and a row's properties are plain JSON. The HTTP API returns the rows and the text. MCP returns only the text, because its reader is a model.

We chose this because ADR-0001 put the Pipeline in the core so that it is written once, and a consumer in a serverless function needs the whole of it without deploying a long-lived process.

## Connections

A consumer creates one client object per process, at module scope, and creating it opens no connection. The pool is small and lazy: a default maximum of 2 in the bindings and 10 in the server, a minimum of 0, and connections open on first use. The Rust core's pool is `deadpool-postgres`, and nothing runs between calls: no keepalive, no reaper and no health check on a timer. `pool.max` and `pool.idle_timeout` are set in the deployment configuration, which the bindings read from a file path, a dict or object, or the environment. Model calls run before the transaction that writes their output (#23), so a connection is held only for the short transaction.

- A connection is checked when a call takes it from the pool, at no cost: the pool drops one whose socket the client has seen close, and one idle for longer than `pool.idle_timeout`, if that is set. A healthy call sends no extra query.
- A connection that died unseen, such as one a server or a network dropped while it sat idle, fails when its transaction starts: the `begin`, the claims or the first schema check reports it lost. The Store closes it and starts the transaction once more on another connection. A second failure fails the call with `Error::Unavailable`. A connection lost after its transaction started is not replaced, and the call fails.
- A call waits at most 30 seconds for a free connection by default (`ConnectOptions::wait_timeout` in the core), then fails with `Error::Unavailable`. A transaction a consumer holds keeps its connection until it ends, so a slow holder makes others wait.

## Types

Property values cross the bindings as plain JSON (a Python dict or a JS object), and the Store validates them on every write (ADR-0002). `gnomon kinds export --format json-schema` writes one flattened schema per Kind from a deployment's registry, and a consumer runs its own generator in its build. The bindings generate no Kind-specific classes. The Python package ships `.pyi` stubs and a `py.typed` marker, and the Node package ships `.d.ts` files. Both are generated, checked into the repository, and a CI test fails when the checked-in files differ from the build. napi-rs generates the `.d.ts` files. PyO3's `experimental-inspect` feature and `maturin generate-stubs` generate the `.pyi` stubs, from the oldest Python version the wheels support (`abi3-py312`).

- An async method is built with `pyo3_async_runtimes::tokio::future_into_py`, which returns `Bound<PyAny>`, so its `#[pyo3(signature = ...)]` states its Python return type, such as `collections.abc.Coroutine[typing.Any, typing.Any, Context]`. Plain JSON values are annotated the same way.
- Each exception is a `#[pyclass(extends = PyException)]`, because PyO3 does not introspect `create_exception!` yet.
- The module is an inline `#[pymodule] mod` with no `#[pymodule_init]` function that takes the module, so the stubs are complete.
- CI also runs mypy `stubtest` against the built module, and a test fails when a public function or method in the stubs returns `typing.Any` or `Incomplete`. That catches a missing annotation.
- A `FromPyObject` or `IntoPyObject` wrapper names an argument's or a result's Python type through `INPUT_TYPE` and `OUTPUT_TYPE`, where a `Bound<PyAny>` would say `Incomplete`. A string in `#[pyo3(signature = ...)]` is copied into the stub without its import, so it is not used for a type that needs one.
- The Node request and response types in `api.d.ts` are generated from the server's OpenAPI document (`npm run types`), which is built from the same Rust types, and a CI test fails when the checked-in file differs.

## Packaging

The crate, the wheels, the npm packages and the server binary release together under one version number. Each release embeds the range of `gnomon.schema_version` it accepts, and the core refuses to run outside it (ADR-0006). CI builds on a version tag and publishes through PyPI trusted publishing and npm provenance, so no registry token is stored.

- Python: abi3 wheels with `abi3-py312` as the floor (the first stable ABI that lets a Rust class extend `Exception`, which the exceptions above need), for manylinux_2_28 and musllinux on x86_64 and arm64.
- Node: one package per platform in `optionalDependencies`, for the same targets.
- Server: a static musl binary for linux x64 and arm64, and a container image built from it.

The OTLP exporter is behind an `otlp` Cargo feature that is off by default. The server binary builds with it, and the wheels and npm packages build without it.

## Considered options

- Synchronous `Formatter` and `TokenCounter` callbacks. No consumer asked for a format beyond the four built-ins, and the typed rows let one build any other shape without a callback. The token counter would cross the FFI once per candidate row, up to 100 times per call, to buy back budget the conservative estimate leaves unused. Deferred, with the conditions for reconsidering in `.out-of-scope/binding-formatter-and-token-counter-callbacks.md`.
- Configuration only, with no callbacks. It would avoid the cancellation and callback-latency questions below, but a consumer with a model provider gnomon has no adapter for would need a proxy.
- Telling serverless consumers to deploy the server for its worker. The bindings would be smaller, but it removes the reason for in-process bindings in ADR-0001.
- A larger pool with a background keepalive. It cuts reconnect time on a warm function, but the keepalive is a background task, and many concurrent function instances could exhaust a pooler's connection limit.
- Hand-written `.pyi` stubs checked with `stubtest`, which PyO3's typing guide still calls the best current solution. Every new method or changed argument would need a second edit in a second file, and `stubtest` reports a missing one only after the fact. Most of PyO3's generator is done (PyO3 issue 5137), and the gaps that matter to gnomon have the workarounds above.
- `pyo3-stub-gen`. It is released and widely used, but it needs its own macro on every item, placed before PyO3's, a `stub_gen` binary and an `rlib` crate type. A `future_into_py` method needs a return override in it too. It is the fallback if a gap in PyO3's generator blocks the bindings.
- Generating typed classes per Kind at install or import time. It needs a database connection at build time and a generator in each language.
- Separate version numbers per package. A consumer would have to match binding and server versions against a schema version.

## Consequences

- Dropping a Python awaitable cancels the Rust future, and dropping a JS Promise does not. Neither passes cancellation to a callback, so every callback runs under the call's deadline (`docs/research/bindings.md`).
- Callback latency has not been measured.
- PyO3 marks `experimental-inspect` as in development, so its output can change between PyO3 releases. PyO3 is pinned and bumped on purpose, and the checked-in stubs show any change in the pull request that bumps it.
- Cloudflare Workers and Supabase Edge Functions are expected to rule out a native module, so they use the server. That rests on a claim the research did not confirm from a primary source.
- Free-threaded Python wheels wait until the stable ABI covers them. The builds target Linux only, so macOS, Windows and WASI are not shipped.
- The conformance suite replays each case through the Rust API, both bindings, the HTTP API and the MCP tools (ADR-0017).
