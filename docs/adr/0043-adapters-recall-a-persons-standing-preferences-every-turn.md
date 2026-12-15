---
status: accepted
---

# Adapters recall a person's standing preferences every turn

Procedural memory is what an agent learns about how to do its work. Recall selects rows that match a query built from the last two messages (ADR-0037), so a user who once said "answer in German" is answered in English when the next question is about an invoice.

## The three parts

| | Where it lives | How the agent gets it |
|---|---|---|
| Instructions a developer writes | the framework's own files, such as `AGENTS.md` | the framework loads them |
| Standing preferences | Nodes of a preference Kind | every turn, whatever the query |
| Task know-how the agent works out | Notes and Episodes | when the query matches |

## Standing preferences

- A standing preference applies whatever the task. A rule tied to a task, such as the order of the steps in a reconciliation, is know-how.
- Each one is a Node of a preference Kind, one Node for each topic, such as reply language. A later statement is a new Version.
- gnomon ships the Kind in every Ontology, as it will `same_as` and `different_from` (ADR-0012).
- Only a person's own message, or a change a person approved (ADR-0038), creates or changes one. A Note, a document, a tool result and an agent's reply never do.
- Preferences come only from the Scope the turn writes to: the user's private Scope one-to-one, and the space's Scope in a shared space.
- A `context` request names the Scope to take preferences from. Left out, it returns none. The MCP `context` tool has no such field for now.
- In the recalled block they have their own section, which says that people asked for these earlier and to follow them unless the agent's instructions or the current message say otherwise. The block stays in the user role (amends ADR-0037).
- They count against the token budget of `context`, with a cap of their own that the application can change. The newest are kept, and the block says when some were left out.

## Task know-how

It gets no Kind, no special read and no compiled skills. An adapter's tool for saving a Note tells the model to save the steps once it has worked out how to do something. It stays in the Scope it was learned in, and nothing is copied to a shared Scope (ADR-0033). An application can write reviewed procedures into a shared Scope with its own code.

No Kind is added for semantic or episodic memory. Only standing preferences have to be picked out without matching a query.

## Considered options

- Preferences recalled only when the query matches. It fails where users notice at once.
- Leaving preferences to the application's settings and system prompt. It covers only what the application already has a setting for.
- A flag on a Note, returned every turn as written. It needs no Kind and takes effect at once, but old and new preferences pile up, and ending one would retract a Note that was true when written.
- Preferences from Notes. Text read through a tool could make the agent save an instruction that it then follows in every later Conversation.
- Preferences from every Scope the turn reads. A rule one member sets in a shared space could reach the private chats of others.
- Preferences in the system prompt. Words that people typed would carry system authority.
- A Kind for each category of memory. The others select nothing, and Extraction would have to sort every statement.
- Compiled, verified skills. gnomon records no runs or outcomes: adapters capture no tool results, and an agent's reply is not evidence. It is deferred (#399).

## Consequences

None of this is built yet.

- A preference takes effect once Extraction has run, not when the message is recorded (ADR-0036).
- How reliably Extraction picks out a preference, and how it reads "stop doing that", is not measured.
- No field today says that an Episode is a person's own message. Authority below zero marks a Note, and nothing marks a document or a tool result an application adds. The spec chooses the mark.
- An agent connected only over MCP cannot create a preference, because all it writes are Notes (ADR-0034).
- A member of a shared space can set a preference that binds everyone in that space.
- A user's private preferences do not apply in a shared space.
- A turn whose recall fails or times out runs without preferences.
- What an agent learns through a tool is lost as evidence unless it saves a Note or the application records the result.
