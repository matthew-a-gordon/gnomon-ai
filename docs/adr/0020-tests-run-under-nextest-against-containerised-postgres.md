---
status: accepted
---

# Tests run under nextest against containerised Postgres

The Rust suites talk to Postgres through `tokio-postgres` and `query_typed`, the same driver and statement mode as the Store (ADR-0001), so neither the Store nor the harness sends a named statement unless a test opts in. They run under plain `cargo test` with `#[tokio::test]` and under `cargo nextest`, and every test passes under both. The harness starts its server with the `testcontainers` crate: one container per image, named, published on loopback with an ephemeral port, its data on a tmpfs, and removed when it stops. Each test gets a fresh database made with `CREATE DATABASE ... TEMPLATE` from a template that holds the migration files, applied in order, each in one transaction, built once per server and migration set. `GNOMON_TEST_DATABASE_URL` replaces the container with a server someone else runs. The same test code runs against every server, and an image parameter, `GNOMON_TEST_IMAGE`, picks the container. We chose this because the tests must exercise the Store's own statement mode, isolate tests from each other on a shared server, start fast, and never collide with the other projects and agents that share the developer's machine.

## The four lanes

The suite runs in four lanes, and none replaces another:

1. A plain container of `pgvector/pgvector:pg17`.
2. A plain container of `supabase/postgres` 17.x.
3. The Supabase CLI local stack, with the migration files copied under timestamped names and applied by the CLI, and a small set of tests pointed at it through `GNOMON_TEST_DATABASE_URL`.
4. PgBouncer and Supavisor in transaction mode at their default settings, again through `GNOMON_TEST_DATABASE_URL`, which points at the pooler. The harness builds templates and creates test databases straight on the server behind it, through `GNOMON_TEST_DIRECT_DATABASE_URL`, so only callers go through the pooler.

Lane 3 exists apart from lane 2 because the two test different things. The bare image tests the database. The CLI stack tests the path a Supabase consumer takes: the files the CLI applies, as the stack's `postgres` role, and PostgREST in front of the database, which must reach no gnomon table or function. Lane 3 runs only those tests, not the whole suite (#80, from the test plan of #89). The Supabase image in lane 2 covers the database, and the accepted loss is behaviour tests against the CLI stack's own roles and settings. Lane 3 runs with the stack's pooler off. Supavisor is lane 4's.

## What CI runs, and when

GitHub Actions runs `.github/workflows/ci.yml` on each pull request and on demand (`workflow_dispatch`), never on a push to `main`. Four jobs run in parallel:

| Job | Runs | Required |
|---|---|---|
| `test-pg17` | `cargo nextest run --workspace`, which is lane 1 | Yes |
| `test-supabase` | The same with `GNOMON_TEST_IMAGE=supabase`, which is lane 2 | Yes |
| `lint` | `cargo fmt --all --check`, `cargo deny check bans licenses sources`, and `cargo clippy --workspace --all-targets --all-features -- -D warnings` | Yes |
| `advisories` | `cargo deny check advisories` | No |

A ruleset on `main` requires the three checks marked above, accepted only from GitHub Actions, and requires the branch to be up to date, so the pull request run tests what lands on `main`. The repository admin role can bypass it, so the owner can still commit documents directly. No run caches the build or its dependencies, except the Lean toolchain cache (ADR-0031). It holds the Lean toolchain's release archive and the Lake build in `lean/.lake`, keyed on the toolchain pin and the Lake manifest. The `lean`, `test-pg17`, `test-supabase` and `mutants` jobs restore it, the `lean` job saves it when it finds none, and `.github/workflows/lean-cache.yml` seeds it on `main`. The cache holds the archive and not the unpacked toolchain. `scripts/install-elan.sh` checks the archive against the SHA-256 in `.github/lean-toolchain.sha256` and unpacks it on every run, so every file of the toolchain comes from an archive that the run itself checked. The pinned digest is the one GitHub records for the release asset. Nobody publishes a digest of the 3.1 GiB unpacked tree, so a restored tree could only be trusted, not checked. The archive is 580 MiB, about what the cache would download for the unpacked tree, and unpacking it took 3.6 seconds on a local machine. We accept that each new pull request builds the Rust code from nothing, and that a direct commit to `main` runs no tests. The builds leave out debug information.

`cargo deny` checks the dependencies, dev-dependencies included, against the rules in `deny.toml`. gnomon is Apache-2.0 and ships its dependencies inside its artifacts, so only the permissive licences listed there pass, and any other needs an exception that names one crate and gives the reason. crates.io is the only source. `ring`, `openssl-sys` and `native-tls` are banned (ADR-0021). A crate in two versions warns. Bans, licences and sources depend only on `Cargo.lock`, the crates it names and `deny.toml`, so the required `lint` job runs them with `--locked` and its verdict on one commit does not change between runs. The job still needs the network, to download `cargo deny` and to fetch the crates. Advisories depend on the RustSec database, which changes daily, so they stay out of the required checks.

`.github/workflows/advisories.yml` also runs the advisory check each week and through `workflow_dispatch`, so an advisory published while no pull request is open is still seen. When the check does not succeed, a second job opens an issue, or comments on the one it already opened. `.github/workflows/lean-cache.yml` seeds the Lean toolchain cache on `main`, because a pull request run can restore a cache that a run on `main` saved and `ci.yml` never runs there. It runs weekly (Sundays, 04:41 UTC), on a push to `main` that changes `lean/lean-toolchain` or `lean/lake-manifest.json`, and through `workflow_dispatch`. Its steps are the `lean` job's cache steps: the same restore, `scripts/install-elan.sh`, `lake build --wfail`, and a save only on a miss. A new pin is seeded when it lands, and the weekly run reads the cache, so GitHub does not evict it after 7 days unused. It runs no test, and its token only reads.

GitHub runs a schedule, and accepts `workflow_dispatch`, only for a workflow file on `main`, and it disables the schedules of a public repository that has had no activity for 60 days.

Both test jobs get their database image with `scripts/pull-test-image.sh`, because `public.ecr.aws` refuses pulls at times ("Rate exceeded", "Data limit exceeded"; #117). The script pulls the pinned image, tries again after a delay when the registry refuses (4 attempts, 20 seconds apart), and then pulls the same image by digest from a second registry, with the same retries, (`ghcr.io` for Supabase, `mirror.gcr.io` for pgvector) and tags it with the name the harness requests, so no test pulls inside its time limit. When every attempt fails, the step fails and shows the registry errors. The digests are in `ci.yml` beside each image, and a new image tag changes them too. The fallback adds no secret and no action.

`mise.toml` is where a tool version is chosen, for development and for the workflows, and `mise.lock` records the checksum of each prebuilt download. The workflows install from it with `jdx/mise-action` in locked mode, so a tool that the lockfile does not hold fails the job, and each job names its tools in `MISE_ENABLE_TOOLS`. A developer therefore runs the tools CI runs.

Some versions are stated again where `mise.toml` cannot be read, and `crates/gnomon/tests/release.rs` fails when a copy drifts. The harness and its lane scripts name the Supabase CLI, `scripts/install-elan.sh` names elan, each workflow names the mise it installs with, and the tests of the oldest supported Python and Node name the floors that the package manifests declare.

Two toolchains stay outside mise. `scripts/install-elan.sh` checks the Lean toolchain's archive against a committed digest before it runs anything, because `mise.lock` records none for it (ADR-0031). rustup is on the runner already and reads `rust-toolchain.toml`. `release.yml`'s npm publish job also sets up its own Node, because it runs only on a version tag, where a pull request cannot test a change to it.

The repository is public, so the workflow tokens only read the repository, no workflow uses a stored secret, pull request runs are triggered by `pull_request` and never `pull_request_target`, and every third-party action is pinned to a full commit SHA. The one token that can write belongs to the weekly workflow's report job: it writes issues, and that job runs no third-party action. Lanes 3 and 4 run on demand.

Only the performance suite asserts a time budget, and CI does not run it, because it needs a quiet machine. CI builds it through Clippy's `--all-features`. The time limits in `.config/nextest.toml` stop a hung test and are not budgets.

`rust-toolchain.toml` selects the `stable` channel, so CI, the release builds and developers use the current stable Rust, and a new release can turn `lint` red on a commit that passed before. `rust-version` in `Cargo.toml` is the minimum the project claims. No job builds with an older compiler, so raise it when code needs a newer one. Nothing is released, so a recent minimum costs no consumer anything.

## Considered options

- `sqlx` as the test driver. Its `statement_cache_capacity(0)` still sends named statements (the `prototype/pooler-prepared-statements` tag), so the suites would not test the statement mode the Store uses.
- One container per test process. nextest runs each test in its own process, so this would start a container for every test. Instead the first process starts the container, later processes find it by name and reuse it, and a file lock in Cargo's target directory keeps two processes from starting it, or building a template, at once.
- Removing the container from the test process. testcontainers-rs has no reaper container, and a container held in a static is never dropped, so a test process cannot remove it reliably. A watcher inside the container stops Postgres once no client has been connected for about 30 seconds, and Docker then removes the container. This works whether the run passed, failed or was killed.
- Applying the migrations in every test. Correct, but slower than copying a template, and it repeats the cluster-wide role setup that two chains must not race on.
- `criterion` for the performance suite. The performance suite asserts each budget within one run and writes a JSON record of it, and `scripts/perf-compare.py` compares the records of a before run and an after run. That needs no benchmark framework, so the suite is a separate on-demand test target.

## Consequences

- Other projects share the machine, so no test assumes a port. Containers publish on `127.0.0.1` with an ephemeral port, and each run names its containers with `GNOMON_TEST_CONTAINER_PREFIX`, so a teardown removes only its own.
- A new test checks behaviour through the Store. It reads an internal table, the catalog or a query plan only where no public call shows the result, or where `CODING_STANDARDS.md` asks for a plan test. Moving the older tests to this rule (#89) comes after code complete.
- Tests run in parallel against one server. A test that changes cluster-wide state, such as roles, does so under the server's lock.
- Template databases outlive the tests and stay on an external server, named by the embedding dimension and a hash of the migration files, so a changed file gets a new template. Test databases are dropped when their test ends.
- A run can start at any moment of the previous container's idle shutdown and still get a working server (#117). Under the file lock the harness reads the state of the container of its fixed name. The name stays fixed, because the plan script, the teardown commands and the performance script rely on it. A running container is reused after the harness takes a lease: a file it creates in the container with `docker exec`, which the watcher deletes while restarting its idle count from its next one-second sleep, so a server whose lease the watcher sees gets a whole idle period. The watcher can still miss a lease made while it runs the query that ends the old idle period, and then stops the server. If the lease fails, or the container dies while the harness waits for it to answer, the container is stopping and the harness claims again. The retry covers nothing later: a server that dies after it has answered fails the tests that use it. A stopped, created or dead container with the run's label is removed, as is a running one that publishes no port. A removing or paused one is waited for. Then a fresh one starts under the same name. The wait is bounded at 240 seconds, and its error names the container and its state. A container of that name without the run's label is not the harness's: the run fails and leaves it alone. The file lock lives in the target directory and container names are host-wide, so two worktrees with one prefix do not share the lock. Give each its own prefix.
- The oracle tests, from the first ticket that writes Versions, use `proptest`, so a failing sequence of writes shrinks to a short one.
- Lanes 1 and 2 need Docker, and their consumer-path tests need `uvx` for Alembic and the pinned Supabase CLI, which CI installs. Lanes 3 and 4 need the Supabase CLI and the pooler images, and they reuse the same tests through `GNOMON_TEST_DATABASE_URL`.
