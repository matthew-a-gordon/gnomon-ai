# Security policy

gnomon isolates each Tenant's graph and its history in a shared Postgres, so a flaw in that isolation is a security flaw. This page says how to report one and how a fix reaches you.

## Reporting a vulnerability

Report it privately through GitHub's private vulnerability reporting:
<https://github.com/matthew-a-gordon/gnomon-ai/security/advisories/new>

Do not open a public issue, pull request or discussion about it. Include what you can of:

- the version or commit, and the artifact: the Python or npm package, the server binary, the container image, or the Rust crate built from source;
- the PostgreSQL version and host, such as Supabase, DigitalOcean or a self-managed server;
- the steps or code that show the problem, and what a caller gains from it.

You will get an acknowledgement within 7 days, and an assessment of whether it is a vulnerability and how severe it is within 14 days. gnomon has one maintainer, so these are targets, not guarantees.

Please keep the report private until a fix is released or 90 days have passed, whichever comes first. If a fix needs longer, the maintainer will say why and agree a new date with you. With your permission, the advisory credits you.

## What counts

ADR-0024 (`docs/adr/0024-what-gnomon-protects-against.md`) states which risks gnomon defends against in the Store and which it leaves to PostgreSQL and the operator. Report anything that breaks one of its guarantees: a caller reaching another Tenant's or Scope's rows, rewriting history, seeing erased content, injecting SQL, or reading traffic between the Store and the database.

Report these as well, though ADR-0024 does not cover them:

- the server or MCP endpoint accepting a token it should refuse (ADR-0018, ADR-0019), or reaching a Store call without a verified token. The server's gate, which every HTTP, MCP and stdio call passes in the same order, checks the token, the rate limiter and the Tenant before it reads the body or runs the call, so a way past any step of it counts (ADR-0030);
- a token, a claim from a token the server refused, a model API key or Episode text written to a log or an error response, or the private text of a database error, such as a host, a table or a value, in a response where the server should show its fixed detail (ADR-0030);
- a way around one of the server's own bounds, such as a bounded operation that runs past its request deadline or a cap that lets more requests run than `server.max_requests_in_flight` (ADR-0030);
- Episode content that makes the Pipeline cross a Tenant or Scope boundary or reveal a secret.

These are outside gnomon's defences, by ADR-0024, and are not vulnerabilities in gnomon:

- a volume attack that a TLS-terminating proxy should stop: many requests or connections from one client or address, slow clients spread over many connections, or plain HTTP on a port exposed with no proxy. The server bounds its own work (a 30-second header timeout, a request deadline, a cap on requests in flight), and the proxy owns TLS and per-client limits (ADR-0024, ADR-0030, and the README's section on running the server);
- anything that needs the database login role or the schema owner;
- erased bytes that remain in WAL, backups, replicas or on disk;
- a deployment's own replacements of `gnomon.tenant_id()`, `gnomon.allowed_scopes()`, `gnomon.writable_scopes()` or `gnomon.user_id()`.

If you are unsure, report it anyway.

## Supported versions

gnomon has not made a release yet. Until 1.0, only the latest release receives security fixes. From 1.0, this table will name each supported version.

| Version | Supported |
|---|---|
| Latest release | Yes |
| Earlier releases | No |

A database built from migration files that no `v*` tag has released gets no fixes, because those files may still change and no later file is written for them. Rebuild it from the files of 0.1 or later (README, Upgrading).

## How fixes are released

A fix ships as a new release of every artifact at once: the wheels, the npm packages, the server binary and the image share one version (`docs/releasing.md`). The maintainer publishes a GitHub security advisory with the release. It names the affected versions and artifacts, and requests a CVE where one applies.

A fix to the schema ships as a new migration file. A released migration file never changes (ADR-0006), so you apply the new file through your own migration chain as you applied the others, and the release notes name it. Until 1.0 each release accepts one schema version, so stop every binary of the older release before you apply it, then start the fixed release (README, Upgrading).
