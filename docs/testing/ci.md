# What CI runs

`.github/workflows/ci.yml` runs on each pull request, and on demand through `workflow_dispatch`. It
does not run on pushes to `main`, and it caches no Rust build. Its one cache of its own is the Lean
toolchain archive and Lake build ([The lean job](#the-lean-job)), which
`.github/workflows/lean-cache.yml` seeds on `main`
([The Lean cache workflow](#the-lean-cache-workflow)). `.github/workflows/advisories.yml` runs
weekly. ADR-0020 records why.

| Job | Runs |
|---|---|
| `test-pg17` | `cargo nextest run --workspace` on `pgvector/pgvector:pg17` |
| `test-supabase` | The same on `supabase/postgres` 17.x (`GNOMON_TEST_IMAGE=supabase`) |
| `test-python` | `scripts/test-python.sh` on `pgvector/pgvector:pg17`: the conformance cases and the pytest suite through the built wheel, on Python 3.12 |
| `test-node` | `scripts/test-node.sh` on `pgvector/pgvector:pg17`: the conformance cases and the `node:test` suite through the packed npm packages, on Node 24.0.0 |
| `lint` | the migration freeze check `scripts/check-migration-freeze.sh` (ADR-0029), `cargo fmt --all --check`, the release notes script's tests, the migration freeze check's tests, the tests of the coverage map, mutation runner and SQL mutation scripts, `cargo deny check bans licenses sources`, `scripts/notices/generate.sh --check`, which fails when `THIRD-PARTY-NOTICES` no longer matches `Cargo.lock`, and `cargo clippy --workspace --all-targets --all-features -- -D warnings` |
| `advisories` | `cargo deny check advisories` |
| `mutants` | Mutation testing of the lines the pull request changes, on `pgvector/pgvector:pg17`; advisory, see below |
| `lean` | `lake build --wfail` in `lean/`, which checks every proof of the Lean reference model, `scripts/check-lean-axioms.sh`, and the Erasure property test (`--test erase_oracle`) on `pgvector/pgvector:pg17`; see below |

The names `test-pg17`, `test-supabase` and `lint` are the required status checks of the ruleset on
`main`. A change to one of them changes the ruleset too. `advisories`, `test-python`, `test-node`,
`mutants` and `lean` are not required; the owner adds the binding jobs and `lean` to the ruleset.

The `lint` job checks out the whole history and its tags (`fetch-depth: 0`, `fetch-tags: true`). A
shallow clone sees no `v*` tag, and the freeze check would pass. `crates/gnomon/tests/release.rs`
fails when the job loses either setting or the check.

## The lean job

`lean` checks the Lean reference model and compares the database with it (ADR-0031,
[The Lean reference model](lean-model.md)). Its steps, in order:

1. Restore the cache of `~/.cache/gnomon-lean`, which holds the toolchain's release archive, and
   `lean/.lake`, keyed on `lean/lean-toolchain` and `lean/lake-manifest.json`.
2. `scripts/install-elan.sh`: download the pinned elan release and check it against the SHA-256 in
   `.github/elan.sha256`. Take the archive of the toolchain `lean/lean-toolchain` names,
   `lean-<version>-linux.tar.zst`, from the cache or else from the Lean release, and check it
   against the SHA-256 in `.github/lean-toolchain.sha256`. Both checks use
   `sha256sum --check --strict` and run before anything in either archive is extracted or runs, and
   a wrong checksum fails the step. Then install elan and unpack the toolchain where elan looks for
   it, so elan downloads nothing.
3. `lake build --wfail` in `lean/`. It checks every proof, and `--wfail` fails it on a `sorry`,
   which `lake build` alone only warns about.
4. `scripts/check-lean-axioms.sh`, which fails when T1 to T4 or T1b rests on an axiom beyond
   `propext`, `Classical.choice` and `Quot.sound`.
5. Save the cache, when step 1 found none for the key.
6. Install the pinned Rust toolchain and cargo-nextest, pull the test database image, and run
   `cargo nextest run -p gnomon --test erase_oracle`.

The toolchain is a 580 MiB download and 3.1 GiB unpacked, so this cache is the one exception to
ADR-0020's rule that no run caches. It holds the toolchain's archive, not the unpacked toolchain and
not elan, which always comes from the checksum-verified script. The script checks the archive and
unpacks it on every run, cache hit or not, so every file of the toolchain comes from an archive the
run itself checked. A restored tree of 3.1 GiB could only be trusted, since nobody publishes its
digest, while GitHub records one for the archive. Restoring the archive downloads about what
restoring the unpacked tree would, and unpacking it took 3.6 seconds on a local machine. A new
toolchain pin or Lake manifest gives a new key, and the first run under it downloads the archive.
GitHub scopes a cache that a pull request run saves to that pull request, and a run on `main` saves
one that every pull request can restore. `ci.yml` does not run on pushes to `main`, so
`lean-cache.yml` saves that one.

Every other job that runs the Erasure property test gets the oracle the same way: `test-pg17` and
`test-supabase`, which run the whole suite, and `mutants`, since a mutant's test files can include
it. Each restores the same cache, without saving it, runs `scripts/install-elan.sh` and builds the
model with `lake build --wfail` before its tests. The build takes a few seconds once the toolchain is
there, so the jobs build the executable themselves and do not wait for the `lean` job to share it.

`crates/gnomon/tests/release.rs` fails when the install script checks either checksum after it
extracts or runs anything, when it lets elan download the toolchain, when
`.github/lean-toolchain.sha256` names another archive than the pinned toolchain's, when a job
installs elan another way, when the cache key loses either file, when a job that runs the Erasure
property test does not build the oracle first, or when `lean-cache.yml` restores or saves another
cache than the `lean` job.

## The Lean cache workflow

`.github/workflows/lean-cache.yml` seeds the Lean cache on `main` (ADR-0020). A pull request run can
restore a cache that a run on `main` saved, so every new pull request starts with the toolchain
archive and the Lake build. It runs:

- weekly, on Sundays at 04:41 UTC. The run reads the cache, and GitHub evicts a cache that nothing
  has read for 7 days, so the weekly run keeps it;
- on a push to `main` that changes `lean/lean-toolchain` or `lean/lake-manifest.json`, so the new
  key is seeded as soon as it lands;
- on demand, through `workflow_dispatch`.

Its steps are the `lean` job's cache steps: restore with the same paths and key,
`scripts/install-elan.sh`, `lake build --wfail` in `lean/`, and save only when the restore missed.
It runs no test, and its token only reads.

GitHub disables the scheduled workflows of a public repository after 60 days with no activity in
it. After such a gap the cache may have been evicted, and a maintainer runs the workflow once:

```sh
gh workflow run lean-cache.yml --ref main
```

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
Supabase CLI, uv, the Lean oracle and the database image. Its `install-action` step installs
cargo-nextest and cargo-mutants, each from its maker's release and checked against the SHA-256 that
the action's pinned commit records. A new cargo-mutants version also changes
[Mutation testing](mutation.md).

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
`.github/cargo-deny.sha256`, so a new version changes `VERSION` in the script and the checksum file. `scripts/install-cargo-about.sh` and `.github/cargo-about.sha256` pin cargo-about
the same way. `scripts/install-elan.sh` and `.github/elan.sha256` pin elan the same way.
`lean/lean-toolchain` pins the Lean toolchain, and `.github/lean-toolchain.sha256` its archive's checksum, so a new pin
changes both ([The Lean reference model](lean-model.md)).

Lanes 3 and 4 and the performance suite run on demand. Only the performance suite asserts a time
budget.

The workflows do not read `mise.toml`, which pins the same tools for development. So a new version of
cargo-nextest, uv, cargo-deny, cargo-about, elan, the Supabase CLI, the napi-rs CLI or the oldest
supported Node also changes `mise.toml`, followed by `mise install && mise lock`.
