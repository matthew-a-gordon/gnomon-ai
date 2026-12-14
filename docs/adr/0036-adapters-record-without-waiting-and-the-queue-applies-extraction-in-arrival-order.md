---
status: accepted
---

# Adapters record without waiting, and the queue applies Extraction in arrival order

`add_episode` waits for its stages by default, and each stage calls a model. An agent cannot wait for that inside a turn. A worker that runs the stages later was built for one Tenant and a fixed list of Scopes, gives up on a stage after little more than a minute of outage, and promises no order.

## What an adapter does

- It records the user's message when it arrives and the agent's reply when the turn ends. Where a framework has only an end-of-turn hook, it records both there. It runs no job at the end of a session.
- It passes `wait: false`, so a deployment needs a server worker or a scheduled `run_queue`.
- A failed write does not fail the turn. The adapter logs it and retries with the same Episode ID, derived from the framework's message ID, and takes the Reference time from the message, so that a retry matches.
- It records every message, with no filter and no length limit. An application can turn capture off.
- A note the model saves is an ordinary `add_episode`, and the model gets its error. No call writes a Node or an Edge directly.

## What gnomon promises

- When `add_episode` returns, full-text Search finds the Episode's words. The index is written in the transaction that stores the Episode. With `wait: false` the call makes no model or embedder call. Vector matches and Versions come later, with no promised time.
- `add_episode` with `wait: false` takes under 100 ms at p95 with 200,000 visible rows. There is no target for processing time, which depends on the model provider.
- Queued Extraction is applied in arrival order within a Scope. A stage waiting for a retry holds back the later Episodes of its Scope, and a stage that failed for good does not.
- A new read Operation reports the stage statuses of an Episode, over HTTP and the bindings and not over MCP.

## The queue

- Embedding an Episode's Passages is a stage of its own, run ahead of Extraction and outside the arrival order. An Episode that is not evidence has only this stage.
- A temporary failure, such as a provider outage or a rate limit, is retried for 24 hours, with waits growing to at most one hour. A failure that cannot succeed fails at once. A new Operation requeues failed stages, for any caller who may write the Scope, over HTTP and the bindings and not over MCP.
- A write to a Scope schedules `maintain` for that Scope after a delay the deployment sets, one hour by default.
- The worker finds due work through a Store function that only the worker role can call. It returns Tenant and Scope pairs and no content. The worker then processes each pair under row-level security, with claims for that pair alone. A configured Tenant and Scope list is an optional restriction. A scheduled `run_queue` in Node or Python can use the same function.
- The worker runs a configured number of stages at once and takes turns between Tenants.

## Considered options

- Recording both messages when the turn ends. A turn that fails would lose what the user said.
- A job at the end of a session. Extraction already reads the Conversation's earlier messages, and a session often has no clear end.
- Adapters that wait. Every turn would wait on several model calls.
- A direct write of a fact beside `add_episode`. The model would have to choose Kinds and match existing Nodes, which is the Pipeline's job.
- Extraction of a Scope's Episodes at once, with the writes applied in order. It is faster for a busy shared Scope and keeps the same promise. A finished Episode would have to wait in memory, because stage records hold no model output (ADR-0011), with a limit on how many run ahead and handling for expired leases. It can be built later without changing the API.
- No promise of order. Contradiction compares a new Edge with the Edges current at its Reference time, so a newer statement processed first can leave both current.
- A timer that runs `maintain` for every Scope. It spends model calls on users who are idle.
- A filter that skips short messages. It saves a model call and can lose "yes, that one".

## Consequences

None of this is built yet. It amends ADR-0011.

- A waiting `add_episode` runs its own stages and is outside the arrival order.
- A requeued stage runs after later Episodes of its Scope, so the order promise does not cover it.
- One Episode that keeps timing out can hold back its Scope for a day.
- A busy shared Scope is processed one Episode at a time.
- Two concurrent writes can still miss each other's Edges. That is a bug of its own, apart from this order.
- A message recorded again after its Episode was erased is a new record, because Erasure leaves no tombstone. An adapter that replays old messages can bring one back.
