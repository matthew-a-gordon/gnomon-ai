# What CI runs

`.github/workflows/ci.yml` runs on each pull request, on each merge group of the merge queue
(`merge_group`), and on demand through `workflow_dispatch`. It does not run on pushes to `main`, and
it caches nothing: `crates/gnomon/tests/release.rs` fails when a workflow restores or saves a cache.
`.github/workflows/advisories.yml` runs weekly. ADR-0020 records why.

| Job | Runs |
|---|---|
| `test-pg17` | `cargo nextest run --workspace` on `pgvector/pgvector:pg17` |
| `test-supabase` | The same on `supabase/postgres` 17.x (`GNOMON_TEST_IMAGE=supabase`) |
| `test-python` | `scripts/test-python.sh` on `pgvector/pgvector:pg17`: the conformance cases and the pytest suite through the built wheel, on Python 3.12 |
| `test-node` | `mise run test:node` (`scripts/test-node.sh`) on `pgvector/pgvector:pg17`: the conformance cases and the `node:test` suite through the packed npm packages, on Node 24.0.0 |
| `lint` | the migration freeze check `scripts/check-migration-freeze.sh` (ADR-0029), `cargo fmt --all --check`, `ruff check` and ESLint on the Node package's tests, which check only that a test expecting a failure says which one (ADR-0027), the release notes script's tests, the migration freeze check's tests, the tests of the coverage map, mutation runner and SQL mutation scripts, `cargo deny check bans licenses sources`, `scripts/notices/generate.sh --check`, which fails when `THIRD-PARTY-NOTICES` no longer matches `Cargo.lock`, and `cargo clippy --workspace --all-targets --all-features -- -D warnings` |
| `advisories` | `cargo deny check advisories` |
| `mutants` | Mutation testing of the lines the pull request changes, on `pgvector/pgvector:pg17`; advisory, see below |

The names `test-pg17`, `test-supabase`, `lint`, `test-python` and `test-node` are the required status
checks of the ruleset on `main`. A change to one of them changes the ruleset too. `advisories` and
`mutants` are not required.

The `lint` job checks out the whole history and its tags (`fetch-depth: 0`, `fetch-tags: true`). A
shallow clone sees no `v*` tag, and the freeze check would pass. `crates/gnomon/tests/release.rs`
fails when the job loses either setting or the check.

## The mutants job

`mutants` runs `cargo mutants --in-diff` on the lines a pull request changes, through
`scripts/mutants.py` and the committed coverage map ([Mutation testing](mutation.md)). It does not
run on `merge_group` or `workflow_dispatch`: the pull request run has already reported on the lines.
When the pull request changes no source file of `gnomon`, `gnomon-server` or `gnomon-model`, the job
says so in its summary and passes without installing or building anything. Otherwise its summary
lists the survivors and timeouts, or says there are none, and the job fails when it has either. A
run that did not test every mutant says so, and never that there are no survivors. The mutation step
has 30 minutes and the job 40, so a run stopped for time still reports what it found. SQL is not
mutated by this job.

The job sets up what `test-pg17` does, since a mutant's test files can be any of the suite's: the
Supabase CLI, uv and the database image. mise installs
cargo-nextest and cargo-mutants, each checked against the SHA-256 that `mise.lock` records. A new
cargo-mutants version also changes [Mutation testing](mutation.md).

ADR-0027 says when it becomes a required check: every module sweep is done, and over 15 pull requests
the job's 95th percentile time stayed under 20 minutes with no timeout. Adding it to the ruleset is
the owner's step.

## Releases and tools

`.github/workflows/packages.yml` builds every release artifact and smoke tests it on its target. It
runs on a pull request that changes what it builds, on demand, and from
`.github/workflows/release.yml` on a version tag. `docs/releasing.md` describes both.

To run the dependency checks on your machine, run `mise exec -- cargo deny check`, which uses the
version CI runs, as `mise.toml` pins it. `mise run lint` runs the lint job's checks. Stay on
cargo-deny 0.21, because 0.22 needs a newer Rust than the pinned toolchain to build. `deny.toml` holds the rules. When the
advisory check in the weekly workflow does not succeed, the workflow opens an issue, or comments on
the open one.

`test-pg17`, `test-supabase` and `mutants` install the pinned Supabase CLI with mise and set
`GNOMON_TEST_SUPABASE_CLI=supabase`, so the suite runs the installed CLI. Those three, `test-python`
and `test-node` pull their database image before the tests start, so no download counts against a
test's time limit. The pull is `scripts/pull-test-image.sh`: it pulls `TEST_IMAGE_REF`, making 4
attempts 20 seconds apart when the registry refuses, and then pulls `TEST_IMAGE_MIRROR_REF` with the
same retries. That is the same image by digest from a second registry (`ghcr.io` or
`mirror.gcr.io`), and the script tags it `TEST_IMAGE_REF`. If all of that fails, the step fails and
its log shows each registry's error. The workflow names each image itself, so a new image tag in
`tests/support/server.rs` goes into `ci.yml` too, with the digest of the mirror (`docker buildx
imagetools inspect <ref>` prints it). A test in `tests/image_pull.rs` fails when `TEST_IMAGE_REF`
and the harness's table disagree. Builds leave out debug information (`CARGO_PROFILE_DEV_DEBUG=0`).

`rust-toolchain.toml` selects stable Rust, and rustup installs it on your machine as it does in
CI. `rust-version` in `Cargo.toml` is the minimum the project claims; no job tests an older one.
`mise.toml` sets the version of every other tool the workflows use, and `jdx/mise-action` installs
them from it, checked against `mise.lock`.

Lanes 3 and 4 and the performance suite run on demand. Only the performance suite asserts a time
budget.

A new version is chosen in `mise.toml`, followed by `mise install && mise lock`. A new Supabase CLI
version also changes the copies that `crates/gnomon/tests/release.rs` checks. `release.yml`'s
npm publish job is the one job that sets up its own Node.
