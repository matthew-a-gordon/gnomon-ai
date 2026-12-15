---
status: accepted
---

# Adapters live in this repository and release under their own versions

The eve and Deep Agents adapters are thin packages over gnomon's clients (ADR-0040), and both frameworks move quickly. In the week to 2026-12-14 eve went from 1.10.0 to 1.14.0 and Python `deepagents` from 0.7.46 to 0.7.53, and Deep Agents 0.7.0 changed its backend interface incompatibly.

## Where they live

- The adapters are in this repository, under `adapters/`, and gnomon's maintainers own them. An adapter someone else writes for a third framework lives in their repository and follows the same pattern.
- The Deep Agents adapter is Python only. A TypeScript one waits for an application that needs it.

| What | Directory | Package |
|---|---|---|
| TypeScript HTTP client | `clients/typescript` | npm `gnomon-ai-client` |
| Python HTTP client | `clients/python` | PyPI `gnomon-ai-client`, import `gnomon_client` |
| eve adapter | `adapters/eve` | npm `gnomon-ai-eve` |
| Deep Agents adapter | `adapters/deepagents` | PyPI `gnomon-ai-deepagents`, import `gnomon_deepagents` |

- An adapter leaves both the binding and the HTTP client optional, as npm optional peer dependencies or the PyPI extras `[binding]` and `[http]`, so an application installs the one it uses.
- The Python client and the Deep Agents adapter need Python 3.12, as the wheel does. A lower floor waits for someone to ask.

## Versions

- The HTTP clients release under gnomon's one version number. Each adapter has its own, with its own tags, such as `eve-v0.2.0`, and publishes from a second release workflow.
- An adapter accepts one range of its framework, from the oldest version it is tested on up to the next version allowed to break it: `deepagents` below 0.8, eve below 2. There are no maintenance branches for older framework versions.
- An adapter accepts one gnomon minor version, such as 0.3.1 or later and below 0.4, and the server runs that same minor.

## Tests

- An adapter's tests run the framework's real agent loop, with a scripted model, against a real gnomon server and Postgres. gnomon's own model calls go to a stub too, so the tests need no model keys. The binding passes the same tests (ADR-0040).
- A pull request runs them on the locked framework version and on gnomon built from the same commit.
- A daily job runs them on the newest framework release inside the supported range and on the newest above it, and opens an issue when it fails.
- An adapter release also passes them against the published gnomon packages at the bottom and top of its range.

## macOS builds

The Apple silicon builds of ADR-0040 pass the same release smoke test as the Linux ones: install the package and call `run_queue` against a migrated database. GitHub's Apple silicon runners cannot run Docker, so the job installs Postgres and pgvector with Homebrew.

## eve's registry

The project asks eve's maintainers for a listing once the adapter is published and works end to end. Until then the docs give a plain `npm install`.

## Considered options

- A repository for each adapter. A core change, such as the binding deadline or the new claims, would need a gnomon release before an adapter could test against it.
- Documentation only. Every application would write the retries, recall and claim building of ADR-0036 to ADR-0039 again.
- One version number for adapters and gnomon. A framework change would force a release of the crates, server, image and bindings.
- An exact framework pin, or no upper limit. A pin blocks an application from upgrading its framework, and no limit lets a breaking framework release install.
- No upper limit on gnomon. It saves an adapter release after each gnomon minor, and lets an application install a pair nobody has tested. gnomon is before 1.0, so a minor release may break a client.
- A scoped npm name such as `@gnomon-ai/eve`. PyPI has no scopes, so the two registries would not match.

## Consequences

None of this is built.

- Each gnomon minor release is followed by a release of each adapter.
- The server rejects a request field it does not know. A patch release that adds one needs the server upgraded before the client.
- The repository owner sets up trusted publishing on npm and PyPI for the four new packages, as `docs/releasing.md` describes for `gnomon-ai`. The names were free on 2026-12-14 and nothing reserves them.
