---
status: accepted
---

# Telemetry carries only fields on an allowlist, and Erasure does not reach it

gnomon's rule for logs was a list of things that must not appear: a token, a claim, a model API key, Episode text and the private text of a database error (SECURITY.md, ADR-0030). Nothing tested it, and the queue worker's warning logged a Store error's full text anyway (#489). Telemetry is about to grow: a span on every Surface, metrics, the adapters' spans and events for corrections. Each addition needs a rule that a test can enforce, so the rule is now a list of what Telemetry may carry, and a field that is not on it fails a test.

## What Telemetry may carry

- The Operation's name, the Surface and route, the error code, the SQLSTATE, the outcome, durations, counts, token counts, the cost the provider reported, the model's configured name, the build version and an instance ID.
- The Tenant ID.
- The IDs that gnomon generates: of an Episode, Node, Edge, Version and stage record. They appear in logs, spans and events, and never as metric labels, because each is a new series.
- The other fields of gnomon's own events: a Pipeline stage's name (`stage`), the `bound` and `precision` of a Valid-time bound stored as unknown, the `reason` for that or for a refused call, and the log `message`. The server's events add `error_kind`, the kind of IO failure of a connection that failed or was not accepted, the `file` and `line` of a panic, and `api`, `mcp` and `worker`, the components its startup line says are on. gnomon sets each of them, and none holds a consumer's name or text.
- A metric label is narrower than a field: only the Operation, Surface, outcome, error code, stage, model name and Tenant ID.
- A test with a capturing subscriber fails on any field of an event or span, and any metric attribute, that is not on this list. The adapters' spans follow the same list and add only the framework's own run ID.

## What it never carries

- Episode text or recalled text, a token or a claim, a model API key, and the text of a database or model error. An error is named by its code and SQLSTATE.
- A name that a consumer chooses: a Scope, Speaker, Conversation or Kind name, and the `sub`. A Scope can be `user:<sub>` (ADR-0033), so its name can identify a person.
- gnomon has no mode that exports text. The database holds the content and an ID reaches it under row-level security. The application's own agent tracing already holds the conversation.

## Erasure

Telemetry is outside Erasure, as WAL, backups and replicas are (ADR-0024). Erasure leaves no tombstone, so an ID in a log points at no row afterwards. gnomon offers no call to purge Telemetry, and the consumer guide tells an operator to keep it for a short time of their choosing.

Each Erasure emits an event with its Operation, the Tenant ID, the row counts, the outcome and the duration. It names no actor, because the `sub` is excluded. The application logs who ran it (ADR-0024). The database keeps no receipt (ADR-0003).

## Considered options

- Keeping the blocklist. A test cannot prove that a new field avoids every item on a list in prose, and #489 got through it.
- An opt-in mode that exports text, for debugging. It puts text in the one place that neither Erasure nor this rule reaches.
- Allowing a Scope name. A trace could then be searched by Scope, but a person's name would sit in every trace and survive Erasure of the person.
- A receipt for each Erasure in the database. It would contradict "no tombstone" (ADR-0003) and hold what was erased.

## Consequences

Of this, the test runs on the Rust, HTTP and MCP conformance runners.

- The worker-panic log carries no Scope, and the text of the error the server exits with names none (ADR-0030).
- Episode IDs already appear in the usage and Valid-time events and stay.
- A trace cannot be searched by a person's Scope. An operator joins an Episode ID to its Scope and `recorded_by` in the database. An application that wants a Scope in its own traces puts it in its own spans.
- An ID in a log outlives its Episode. An operator who must expire it sets the retention of their log store.
- The Tenant ID is the only consumer-scoped label, so a deployment with very many Tenants should expect many metric series.
- The allowlist is a list of field names. Adding a field is a change to this ADR's list and to the test's.
