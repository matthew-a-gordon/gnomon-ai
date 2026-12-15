---
status: accepted
---

# Adapters reach gnomon through a binding or a server, and neither comes second

An adapter can run gnomon inside the application's process, through a binding, or call `gnomon serve` over HTTP. The consuming applications want the first as much as the second. MCP cannot carry an adapter, because ADR-0038 keeps the Operations it needs for updating, listing and erasing off MCP.

## Transports

- An adapter takes a client that the application creates: a binding's client, or an HTTP client with the same method names. The claims are the same either way (ADR-0039).
- MCP stays the route for an agent with no adapter.
- The first adapter is built end to end over HTTP. It is not finished until the binding passes the same tests and has every memory feature that HTTP has.

## When gnomon is slow or down

- Recall gives up after 3 seconds and the turn goes on (ADR-0037).
- A failed write is retried inside the same handler, only for `unavailable` and network errors, with 3 attempts within 10 seconds. Then the adapter logs the Episode ID and drops the message. It keeps no queue of its own.

## Connections and the queue

- The application creates one client per process. The pool stays as ADR-0016 has it, behind a transaction-mode pooler on a serverless host.
- `gnomon serve` runs the queue with its worker. A worker-only server can do this for a deployment whose adapters run in-process.
- Without a server, the application calls the queue from its own schedule, and the adapter ships an example.

## Changes to gnomon

- One bounded call in the bindings finds the Tenant and Scope pairs with due work, through the Store function of ADR-0036, and runs them.
- `context`, `search` and an `add_episode` that does not wait take an optional deadline in the bindings. When it passes, the call ends and frees its connection.
- gnomon publishes HTTP clients for TypeScript and Python. They are generated from the OpenAPI document, are separate from the native packages and release under the same version number.
- Both bindings ship macOS builds for Apple silicon. This amends ADR-0016, which builds for Linux only.

## Considered options

- HTTP only. There is one path to build and test, and the agent's process holds no database URL or model keys. It would make every consumer deploy a server.
- A binding only. A builder who uses a gnomon that someone else hosts cannot have access to its database.
- Adapters over MCP. MCP does not expose all the Operations they need.
- Adapters that run the waiting `add_episode` in the background, as Graphiti's library asks its callers to. It needs no queue. A serverless host can freeze the work part way, and a waiting call is outside the arrival order (ADR-0036).
- Running the queue after each turn in the agent's function. Slow model calls would run there, and a frozen function would leave a stage leased for 6 minutes.
- A durable retry queue in each adapter. It would close the gap an outage leaves and is much more to build.
- Each adapter writing its own HTTP client. A third adapter would write it again.

## Consequences

None of this is built.

- An outage longer than 10 seconds leaves a gap in memory. The framework's own history still has those messages while it keeps them.
- Each adapter is tested on two transports.
- Without a server, words are searchable at once and facts appear after the next scheduled run. An application that schedules nothing gets no facts.
- The scheduled call lets the application's process list, across Tenants, which Scopes have due work. A binding already trusts the application with that reach.
- A Node binding call still cannot be cancelled, so the deadline is what bounds it.
- Releases gain a macOS build and test job. The server binary stays Linux only.
