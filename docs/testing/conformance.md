# The conformance suite

One set of cases, written as data, replays through every surface: the Rust API, both bindings, the
HTTP API and the MCP tools. The results must match (#49, ADR-0017).

- `crates/gnomon-conformance/cases/*.json` holds one case per file. The format is documented in
  `crates/gnomon-conformance/src/lib.rs`: a case names a caller, and each step names an operation,
  its input and the result or error code it must return.
- `crates/gnomon-conformance` also holds `Surface`, the one trait a runner implements, and
  `run_case`, the loop that substitutes `${name}` values, compares results, saves values for later
  steps and returns [the surface report](#the-surface-report). It knows no database and no request
  type.
- `crates/gnomon/src/api.rs` holds the shared request and response types, `ErrorCode` (the stable
  string of every error) and `ApiError`. The types derive `schemars::JsonSchema` at schemars 1, the
  version rmcp uses, and no type derives `utoipa::ToSchema`.
- `crates/gnomon/tests/conformance.rs` is the Rust runner. Each case gets a fresh database with the
  migration files applied and a Pipeline whose model follows the scripted model below.
- The Store operations (#55) are in `crates/gnomon/src/api/store.rs`: `traverse`, `search`,
  `citations`, `list_node_episodes`, `retract_episode`, `erase_episode`, `erase_node`,
  `erase_edge`, `erase_scope`, `register_kind` and `read_kind`. `get_as_of` reads an Episode, a
  Node or an Edge. A list call returns at most `limit` items (default 50, at most 200) and an opaque
  `next_cursor`.

## The surface report

Running a case reports, for each step, the Surface that ran it and whether it ran as setup, so that
no report credits a Surface with work another one did (#322). `run_case` returns one `Ran` a step,
and a failure message names the failing step's, such as
`a case: step 2 (register_kind) on HTTP as setup: ...`. In JSON, as the Python and Node runners
print it for a case that passes, a report is:

```json
[{ "surfaces": ["mcp"], "setup": false }, { "surfaces": ["http"], "setup": true }]
```

A Surface is `rust`, `http`, `mcp`, `python` or `node`.

- The Rust, HTTP, Python and Node runners run every step on their own Surface.
- Over MCP, a step whose Operation is not a tool, such as Kind registration or a queue call, runs
  over the HTTP API as setup (`["http"]`, `setup: true`). Its outcome still has to match `expect`, so
  the case can go on, but it never counts as an MCP pass.
- Over MCP, `context` runs on both (`["mcp", "http"]`, `setup: false`): the runner compares MCP's text
  with the HTTP answer and gives the case the HTTP rows.
- `rotate_keys`, which a runner answers itself, is `[]` and `setup: true`.

The Rust and HTTP runners assert their report on every case in `cases/`, and the Rust drivers of the
Python and Node runners assert the report each one prints. The MCP runner's is asserted by
`the_mcp_runner_reports_which_surface_ran_each_step` in `crates/gnomon-server/tests/mcp.rs`, which
needs no database.

## The Telemetry allowlist

`crates/gnomon/tests/support/telemetry.rs` defines the field names and metric labels that Telemetry
may carry (ADR-0051), and captures in memory the events, spans and metric attributes that gnomon
emits. A name outside the list fails the test. The capture reads names only, never values. It
checks events and spans whose target or module is gnomon's, not those of a dependency.

The Rust, HTTP and MCP runners check after every case, the token cases included, and after the
isolation run. They add no case of their own. The server runs in the test process, so the capture
sees what it emits. In the two runners' test files, each test that starts a server there calls
`Capture::install` first. The test emitters in
`crates/gnomon/tests/conformance.rs` show that a Scope name, Episode text and a token each fail the
capture.

Some of the server's events come from no case, so other tests check them:

- `crates/gnomon-server/tests/log_fields.rs`: a failed connection, and the panic hook.
- `crates/gnomon-server/tests/worker_exit.rs`: the field names of a worker loop's panic. A unit test
  in `crates/gnomon-server/src/serve.rs` reads the whole line, to show that it holds no Scope.
- `crates/gnomon-server/tests/serve.rs`: the fields of the binary's startup line, read from its log.

The listener's failure to accept a connection has no test. It logs `error_kind`, as a failed
connection does.

A test binary declares the module with `#[path]`, and its crate needs `tracing`, `opentelemetry`
with `metrics`, and `opentelemetry_sdk` with `metrics` and `testing`.

## Tenant isolation under concurrency

`crates/gnomon-conformance/src/isolation.rs` describes a run that the cases cannot express: 24
callers in 12 Tenants at once on one database, each writing in its own Scope and reading its own,
its sibling's and a stranger's Episodes (#63). `run_isolation` runs it on any `Surface`, and the
Node and Python runners (`isolation.js`, `isolation.py`) follow the same steps. Every runner has a
test named `tenants_stay_apart_under_concurrency_*`, which also watches the login role's
connections with `support::bystanders`. Lane 4 runs them behind both poolers; see
[Lane 4: the poolers](lane-4.md).

## The scripted model

A case that asserts on the graph needs every surface to write the same graph, so every runner's
model answers with the rules in `crates/gnomon-conformance/src/script.rs`: a name in square
brackets in an Episode is a Node of the first Node Kind offered, the first Node gets an Edge to each
of the others, each Edge Version gets the Sentence "The two are joined.", and each Node Summary and
Community Summary is "Known from the Episodes.". Content with no brackets writes no Node. A root
Edge's verb is the words between the first two names, or "knows". The word `again` repeats the first
Edge each statement is offered, `since 2024-03` starts an Edge in that month, and `no longer` ends
what the new Edge is compared with. A runner whose surface reaches its model over HTTP, such
as a binding, uses `gnomon_conformance::endpoint::ScriptedEndpoint`: a fake chat endpoint with
OpenAI's Chat Completions API that answers with the same rules. `endpoint.config()` is the model
configuration that points both chat roles at it.

## Grants

A case may list `grants`: `erasure` and `kind_registration`. The runner grants EXECUTE on those
functions to `authenticated`, the role every user call runs as, before the case runs, as a
deployment would (ADR-0009). A case without them checks that those calls fail with `forbidden`.

## Token cases

`crates/gnomon-conformance/cases/tokens/` holds the cases for a surface that verifies a JWT: an
expired token, a wrong audience, an unknown issuer, `alg: none`, an asymmetric key used as a shared
secret, a Tenant the token does not carry, and a key rotation (#53, ADR-0018). A step names the kind
of token it is sent with in `token`, and the runner mints it from a test issuer whose JWKS the
verifier trusts. The kinds and the `rotate_keys` operation are listed in the crate's documentation.
The Rust runner sends every call, in these cases and in `cases/`, through `gnomon::auth::Verifier`,
so the server's runner has the same order to follow: verify the token, check a named Tenant against
the token's, read the request.

- `load_cases(&cases_dir())` does not read `tokens/`, so a binding's runner, which takes claims the
  application has verified, runs only `cases/`. A surface that verifies tokens also calls
  `load_cases(&tokens_dir())`.
- A token case needs no database. Its requests are not valid (`known_at` is not a time), so a token
  that is accepted ends in `invalid_request` and one that is refused ends in `unauthenticated`,
  and neither reaches the Store. `every_token_case_passes_on_the_rust_api` runs them without Docker.
- `unauthenticated` is the one code for every refusal of a token (HTTP 401). A Tenant the token
  does not carry is `tenant_mismatch`. Keys that cannot be fetched are `unavailable`.

To add a runner for another surface, implement `Surface::call` (send the operation and input as the
caller, return `Outcome::Ok(body)` or `Outcome::Error(code)` with the Surfaces that ran it, a
`Reply`), then call `load_cases(&cases_dir())` and `run_case` for each case. A runner in another
language reads the same files, applies the same rules and reports in the same shape. A new case needs
no runner change unless it uses a new operation.

## The Python runner

`crates/gnomon-python/tests/conformance.py` is the Python runner (#51). It reads the same case files,
applies the same rules in Python, and calls the binding's `Caller`: `add_episode` and `get_as_of` for
the async form, `add_episode_sync` and `get_as_of_sync` for the sync form. An `error` expectation is
compared with the exception's `code`. The model is a fake chat endpoint
(`crates/gnomon-python/tests/fake_model.py`) that extracts nothing, reached through the configuration
dict, so the cases run through the real HTTP adapter. It does not yet run the Store operations, the
scripted model or `grants`, so the cases those use fail on it until the binding exposes them (#57).

`crates/gnomon/tests/conformance_python.rs` replays every case through the runner, once for each
form, on a fresh database. It also runs the binding's pytest suite, and runs
`crates/gnomon-python/tests/exit.py`, a script whose last act is an async call, 192 times, eight at
once, checking that each exits 0. That catches a thread of the binding's runtime still inside
Python while the interpreter finalizes, which killed about one run in twenty with SIGSEGV before
the binding waited for it at exit. A failed run's message names its exit code or signal. These
tests need the wheel, so they are ignored in a plain `cargo nextest run`. `scripts/test-python.sh` builds the wheel with
`uvx maturin`, installs it with pytest in a throwaway environment, and runs them with
`GNOMON_TEST_PYTHON` set to that interpreter. It takes the usual `GNOMON_TEST_CONTAINER_PREFIX`.
`mise run test:python` runs the script with the pinned uv and Python 3.12.

`scripts/test-python.sh stubs` runs only the stub checks (#58), which need no Docker: the checked-in
`python/gnomon/_gnomon.pyi` must equal what `maturin generate-stubs` writes, mypy's `stubtest` must
accept the installed module against it with no allowlist, and `tests/test_stubs.py` fails when a
function or method in the stub returns or takes `Any` or `Incomplete`. After a change to the binding,
`scripts/test-python.sh update-stubs` rewrites the stub, and the change is committed with it.

## The Node runner

`crates/gnomon-node/tests/conformance.js` is the Node runner (#52). It reads one case file, applies
the same rules in JavaScript and calls the installed package's `Caller.call(operation, input)`, so it
runs every operation in `cases/`. A queue operation (`run_queue`, `count_due`) runs on
`client.asWorker(tenant, firstScope)` and every other on `client.asUser(claims)`. An `error`
expectation is compared with the `GnomonError`'s `code`.

`crates/gnomon/tests/conformance_node.rs` serves the scripted model with `ScriptedEndpoint`, and
runs the runner once for each case on a fresh database with the case's `grants` applied. It also
runs the binding's `node --test` suite (`crates/gnomon-node/tests/client.test.js`). Both tests need
the package, so they are ignored in a plain `cargo nextest run`. `scripts/test-node.sh` builds the
addon with the napi-rs CLI, packs the main package and this platform's package, installs both
tarballs with `npm install --offline` into a throwaway directory, and runs the tests with
`GNOMON_TEST_NODE_MODULES` set to its `node_modules`. It also fails when the checked-in
`native.js`, `native.d.ts` or `api.d.ts` differ from what generates them (#58): napi-rs for the first
two, and `crates/gnomon-node/scripts/api-types.js` for `api.d.ts`, which holds the request and
response types from the server's OpenAPI document. `scripts/test-node.sh types` runs only those
checks, with no Docker. It takes the usual `GNOMON_TEST_CONTAINER_PREFIX`.
`mise run test:node` runs the script with the pinned napi-rs CLI on Node 24.0.0, the oldest Node
the package supports. CI's `test-node` job runs on the same version.

## The HTTP runner

`crates/gnomon-server/tests/http.rs` is the HTTP runner (#54). For each case it starts the server in
the test process on a port of its own, with a fresh database and the case's grants, a Pipeline whose
model follows the scripted model, and the test issuer's keys. Each step is a real `POST /v1/<operation>` with the step's token
as a bearer token. A `200` body is compared as the result, and an error must be
`application/problem+json` whose `code` is compared. It replays `cases/` and `cases/tokens/`, and
the token cases run without Docker. The tests include gnomon's database harness and test issuer
with `#[path]`, from `crates/gnomon/tests/support` and `crates/gnomon/tests/issuer`.

The Pipeline operations have cases too (#56): `context` returns the rows beside their text,
`maintain` writes the missing Summaries once, and an Episode added with `wait: false` returns its
ID at once, leaves its stages due for `count_due`, and is finished by `run_queue`. No runner's
Pipeline has an embedder, so `context` reads by text alone.

## The OpenAPI document

`gnomon_server::openapi` builds the OpenAPI 3.1 document from the route table, and the server serves
it at `GET /v1/openapi.json` without a token. A copy is checked in at
`crates/gnomon-server/openapi.json`. The unit test
`openapi::tests::the_checked_in_document_matches_the_types` fails when a request or response type
changes without the copy, in both CI lanes. To accept a change, run
`GNOMON_TEST_UPDATE_OPENAPI=1 cargo nextest run -p gnomon-server openapi` and commit the file.

`crates/gnomon-server/tests/serve.rs` starts the `gnomon` binary itself with a configuration file
and `GNOMON_DATABASE_URL`, and checks that it answers as the verified caller, that the component
flags turn the HTTP API off and that SIGTERM stops it.

`crates/gnomon-server/tests/panic_hook.rs` checks the panic hook that `main` installs first
(ADR-0030). It builds the example `panicking`, which installs the hook and panics with a marker, and
runs it with the log started and without. Standard error holds the panic's file and line and none of
the marker, and the process exits non-zero. The test builds the example with cargo itself, because a
run of one test target, as the mutation runs make, builds no example. It needs no database.
