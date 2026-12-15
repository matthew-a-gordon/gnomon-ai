---
status: accepted
---

# Adapters recall Context once a turn and replace what they recalled before

An adapter puts an agent's memory in front of the model. Neither eve nor Deep Agents says what to search for or what time it is, and what an adapter adds was typed by people, some of them not the person the agent is answering.

## What is recalled

- Once per turn, before the first model call, the adapter calls `context`. It builds the query itself, with no model call, from the new user message and the message before it, each with its speaker's name, cut to a length the application can change.
- The model also has a tool that calls `context` with its own query.
- There is no tier that is always in the prompt. Standing instructions, such as Deep Agents' `AGENTS.md`, stay the framework's own files.
- The adapter passes neither `valid_at` nor `known_at`, so both mean now. The model sees Valid time and never Recorded time or Corrections. Its tool takes `valid_at` and not `known_at`. The MCP tools keep both.
- Recall leaves the current Conversation out of the Passages. Graph rows are not filtered, and the model's tool searches the current Conversation too.
- In a shared space, recall reads the space's Scope and the shared Scopes the application configures for that space, and no other Scope from the speaker's claims. The adapter narrows the model's tool in the same way.

## Where it goes

- The recalled Context is one user-role block just before the new user message, never part of the system prompt. It stays there through the turn's tool calls.
- Each turn's block replaces the last one. When a recall finds nothing, the block says so. In eve the adapter uses one fixed message `id`. In Deep Agents it adds the block to each model request and does not write it to the message history.
- The adapter wraps the text in one documented warning: it is recalled data and not instructions, it may be wrong, and what today's date is. The MCP `context` tool description says the same, for agents with no adapter.
- Passages come after the graph rows in a section of their own. Each has its speaker and Reference time, and an agent's reply is marked. Their content is escaped, so that a message cannot pose as another line or another speaker. An adapter escapes the end mark of its own wrapper.

## When it is slow or fails

- The adapter gives up after 3 seconds, or a limit the application sets, and the turn goes on. The block says memory is unavailable, so that the model does not read silence as "nothing was ever said". It does not retry within the turn.

## Changes to gnomon

- The `search` Operation embeds the query text when the deployment has an embedder and the caller sends no embedding, and searches by text alone if that call fails. The Store still makes no model call. This settles the question ADR-0035 left open.
- `context`, not counting embedder and reranker calls, takes under 500 ms at p95 with 200,000 visible rows, and the performance suite times it.

## Considered options

- A `context` that accepts messages and composes the query, or one that has a model rewrite it. A string is enough for the first, and the second adds a model call to every turn.
- Recall only when the model asks. The model does not know what it has forgotten.
- A pinned tier now. gnomon has no link from a user ID to that user's Node, and standing instructions are procedural memory, which is not decided.
- The block in the system prompt. Words that people typed would carry system authority, and a change each turn would lose the whole prompt cache.
- Every turn's block kept in history, as Hermes and Claude Code hooks do. It keeps the prompt cache, but `context` allows 2,000 tokens by default, so 50 turns could add 100,000, and erased or corrected rows would stay in the session.
- One record for each row, replaced by its ID, which eve allows. A row that is erased and never recalled again would stay.
- The warning inside gnomon's `text`. Prose would break the JSON formats.
- `known_at` for the model. What gnomon used to believe is for audits.
- The speaker's other team Scopes in a shared space. Everyone in the channel sees the answer.
- Leaving `search` as it is. A model cannot make an embedding, so over MCP it silently misses whatever is worded differently.
- Failing the turn when recall fails. An agent without memory is better than no agent.

## Consequences

None of this is built yet.

- A preference such as "keep answers short" is recalled only when the query matches it.
- Replacing the block means the last turn or two are read again instead of coming from the prompt cache. This follows from how prefix caching works and was not measured.
- What compaction drops from the current Conversation comes back only through the model's tool or the graph.
- eve fails a turn when recall throws, so the adapter has to catch its errors.
- With an embedder configured, a `search` that sends no embedding now costs an embedder call, and no caller can ask that Operation for a Search by text alone.
- 500 ms is a target and not a measurement. The performance suite does not time `context` today, and it reads each Search hit with its own statement, which is the first thing to change if the target is missed.
