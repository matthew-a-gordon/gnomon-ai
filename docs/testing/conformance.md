# The conformance suite

One set of cases, written as data, replays through every surface: the Rust API, both bindings, the
HTTP API and the MCP tools. The results must match (#49, ADR-0017).

- `crates/gnomon-conformance/cases/*.json` holds one case per file. The format is documented in
  `crates/gnomon-conformance/src/lib.rs`: a case names a caller, and each step names an operation,
  its input and the result or error code it must return.
- `crates/gnomon-conformance` also holds `Surface`, the one trait a runner implements, and
  `run_case`, the loop that substitutes `${name}` values, compares results and saves values for later
  steps. It knows no database and no request type.
- `crates/gnomon/src/api.rs` holds the shared request and response types, `ErrorCode` (the stable
  string of every error) and `ApiError`. The types derive `schemars::JsonSchema` at schemars 1, the
  version rmcp uses, and no type derives `utoipa::ToSchema`.
- `crates/gnomon/tests/conformance.rs` is the Rust runner. Each case gets a fresh database with the
  migration files applied and a Pipeline whose model extracts nothing.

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
caller, return `Outcome::Ok(body)` or `Outcome::Error(code)`), then call `load_cases(&cases_dir())`
and `run_case` for each case. A runner in another language reads the same files and applies the same
rules. A new case needs no runner change unless it uses a new operation.

## The Python runner

`crates/gnomon-python/tests/conformance.py` is the Python runner (#51). It reads the same case files,
applies the same rules in Python, and calls the binding's `Caller`: `add_episode` and `get_as_of` for
the async form, `add_episode_sync` and `get_as_of_sync` for the sync form. An `error` expectation is
compared with the exception's `code`. The model is a fake chat endpoint
(`crates/gnomon-python/tests/fake_model.py`) that extracts nothing, reached through the configuration
dict, so the cases run through the real HTTP adapter.

`crates/gnomon/tests/conformance_python.rs` replays every case through the runner, once for each
form, on a fresh database. It also runs the binding's pytest suite. Both tests need the wheel, so
they are ignored in a plain `cargo nextest run`. `scripts/test-python.sh` builds the wheel with
`uvx maturin`, installs it with pytest in a throwaway environment, and runs them with
`GNOMON_TEST_PYTHON` set to that interpreter. It takes the usual `GNOMON_TEST_CONTAINER_PREFIX`.

## The HTTP runner

`crates/gnomon-server/tests/http.rs` is the HTTP runner (#54). For each case it starts the server in
the test process on a port of its own, with a fresh database, a Pipeline whose model extracts
nothing and the test issuer's keys. Each step is a real `POST /v1/<operation>` with the step's token
as a bearer token. A `200` body is compared as the result, and an error must be
`application/problem+json` whose `code` is compared. It replays `cases/` and `cases/tokens/`, and
the token cases run without Docker. The tests include gnomon's database harness and test issuer
with `#[path]`, from `crates/gnomon/tests/support` and `crates/gnomon/tests/issuer`.

`crates/gnomon-server/tests/serve.rs` starts the `gnomon` binary itself with a configuration file
and `GNOMON_DATABASE_URL`, and checks that it answers as the verified caller, that the component
flags turn the HTTP API off and that SIGTERM stops it.
