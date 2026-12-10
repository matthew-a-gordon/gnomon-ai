# What CI runs

`.github/workflows/ci.yml` runs on each pull request, and on demand through `workflow_dispatch`. It
does not run on pushes to `main`, and it caches no build. `.github/workflows/advisories.yml` runs
weekly. ADR-0020 records why.

| Job | Runs |
|---|---|
| `test-pg17` | `cargo nextest run --workspace` on `pgvector/pgvector:pg17` |
| `test-supabase` | The same on `supabase/postgres` 17.x (`GNOMON_TEST_IMAGE=supabase`) |
| `test-python` | `scripts/test-python.sh` on `pgvector/pgvector:pg17`: the conformance cases and the pytest suite through the built wheel, on Python 3.12 |
| `test-node` | `scripts/test-node.sh` on `pgvector/pgvector:pg17`: the conformance cases and the `node:test` suite through the packed npm packages, on Node 20.17.0 |
| `lint` | `scripts/check-migration-freeze.sh`, which fails when a commit changes a migration file that a `v*` tag released (ADR-0029), `cargo fmt --all --check`, the release notes script's tests, the migration freeze check's tests, the tests of the coverage map, mutation runner and SQL mutation scripts, `cargo deny check bans licenses sources`, `scripts/notices/generate.sh --check`, which fails when `THIRD-PARTY-NOTICES` no longer matches `Cargo.lock`, and `cargo clippy --workspace --all-targets --all-features -- -D warnings` |
| `advisories` | `cargo deny check advisories` |
| `mutants` | Mutation testing of the lines the pull request changes, on `pgvector/pgvector:pg17`; advisory, see below |

The names `test-pg17`, `test-supabase` and `lint` are the required status checks of the ruleset on
`main`. A change to one of them changes the ruleset too. `advisories`, `test-python`, `test-node` and
`mutants` are not required; the owner adds the binding jobs to the ruleset.

The `lint` job checks out the whole history and its tags (`fetch-depth: 0`, `fetch-tags: true`). A
shallow clone sees no `v*` tag, and the freeze check would pass. `crates/gnomon/tests/release.rs`
fails when the job loses either setting or the check.

## The mutants job

`mutants` runs `cargo mutants --in-diff` on the lines a pull request changes, through
`scripts/mutants.py` and the committed coverage map ([Mutation testing](mutation.md)). It does not
run on `workflow_dispatch`, which has no base to compare with. When the pull request changes no
source file of `gnomon` or `gnomon-server`, the job says so in its summary and passes without
installing or building anything. Otherwise its summary lists the survivors and timeouts, or says
there are none, and the job fails when it has either. A run that did not test every mutant says so,
and never that there are no survivors. The mutation step has 30 minutes and the job 40, so a run
stopped for time still reports what it found. SQL is not mutated by this job.

The job sets up what the test jobs do, since a mutant's test files can be any of the suite's: the
Supabase CLI, uv and the database image. Its `install-action` step installs cargo-nextest and
cargo-mutants, each from its maker's release and checked against the SHA-256 that the action's
pinned commit records. A new cargo-mutants version also changes
[Mutation testing](mutation.md).

ADR-0027 says when it becomes a required check: every module sweep is done, and over 15 pull requests
the job's 95th percentile time stayed under 20 minutes with no timeout. Adding it to the ruleset is
the owner's step.

## Releases and tools

`.github/workflows/packages.yml` builds every release artifact and smoke tests it on its target. It
runs on a pull request that changes what it builds, on demand, and from
`.github/workflows/release.yml` on a version tag. `docs/releasing.md` describes both.

To run the dependency checks on your machine, install the version CI runs,
`cargo install cargo-deny --version 0.21.0 --locked`, then run `cargo deny check`. Version 0.22
needs a newer Rust than the pinned toolchain to build. `deny.toml` holds the rules. When the
advisory check in the weekly workflow does not succeed, the workflow opens an issue, or comments on
the open one.

Both test jobs install the pinned Supabase CLI with Supabase's `setup-cli` action and pull their
database image before the tests start, so neither download counts against a test's time limit. The
pull is `scripts/pull-test-image.sh`: it pulls `TEST_IMAGE_REF`, making 4 attempts 20 seconds
apart when the registry refuses, and then pulls `TEST_IMAGE_MIRROR_REF` with the same
retries. That is the same image by digest from a second registry (`ghcr.io` or `mirror.gcr.io`), and
the script tags it `TEST_IMAGE_REF`. If all of that fails, the step fails and its log shows each
registry's error. Both jobs set `GNOMON_TEST_SUPABASE_CLI=supabase`, so the suite runs the installed CLI. The workflow names
each image itself, so a new image tag in `tests/support/server.rs` goes into `ci.yml` too, with the
digest of the mirror (`docker buildx imagetools inspect <ref>` prints it). A test in
`tests/image_pull.rs` fails when `TEST_IMAGE_REF` and the harness's table disagree. Builds
leave out debug information (`CARGO_PROFILE_DEV_DEBUG=0`).

`rust-toolchain.toml` pins the Rust version, and rustup installs it on your machine as it does in
CI. It is also the minimum supported Rust version: change `rust-version` in `Cargo.toml` with it.
`ci.yml` sets the versions of cargo-nextest and uv on the steps that install them. The commit of
`scripts/install-cargo-deny.sh` pins the version of cargo-deny and checks the release archive against
`.github/cargo-deny.sha256`, so a new version changes `VERSION` in the script, the checksum file, and
the command above. `scripts/install-cargo-about.sh` and `.github/cargo-about.sha256` pin cargo-about
the same way.

Lanes 3 and 4 and the performance suite run on demand. Only the performance suite asserts a time
budget.
