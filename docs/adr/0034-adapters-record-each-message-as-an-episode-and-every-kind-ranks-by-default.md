---
status: accepted
---

# Adapters record each message as an Episode, and every Kind ranks by default

An agent's memory is fed by Conversations, and until now an Episode was free text with no speaker and no place in one. A model reading "I moved to Berlin" could not tell who "I" was, "Yes, book that one" meant nothing without the question before it, and an agent's echo of what a user said counted as a second source for it.

- One Episode holds one message. It gains an optional `speaker`, who said it, and an optional Conversation, an opaque key. It gains no message role and no free-form metadata.
- An Episode is evidence or it is not. An agent's reply is not. gnomon keeps it and reads it as background, and the Store refuses any Contribution, statement or Citation of it.
- Adapters capture no tool results by default. An application may add a result it trusts as an Episode of its own.
- A note the agent chooses to save is evidence, with the agent as its speaker. It has Authority -1. What people say has 0, and the application chooses the Authority of anything else it adds.
- Only the application or the adapter sets Authority, speaker and the evidence mark, never the model. The MCP `add_episode` tool takes none of the three, and the server records its Episodes as the agent's notes.
- The adapter takes a person's `speaker` from the verified caller: the display name, or the user ID when there is none. `recorded_by` keeps the ID.
- For an Episode with a Conversation, the Pipeline reads the Episodes just before it in the same Conversation and Scope as background, up to `max_background_episodes`. The caller passes no IDs.
- Every Kind ranks by default, root Kinds included. A Kind can be set to latest-wins, and a child Kind takes the nearest setting above it (amends ADR-0007).

## Considered options

- The reply as extra text on the user's next Episode. Every Episode would stay a source of Versions, but the last reply of a Conversation would be lost.
- Extracting from replies and ranking them low. An echo would still support a value after the user's Episode was erased.
- `Alice: ...` written into the text, with no new field. A message could hold a line that poses as another person.
- Notes that are not evidence. An agent connected only over MCP has no other way to write, so its memory would stay empty.
- Ranked merge turned on by each deployment. Forgetting it, in any new Tenant, would silently rank notes equal to people.
- Removing the per-Kind setting and always ranking. Some Kinds, such as the status of a job, want the latest statement to win whoever made it.
- Notes ranked equal to people. A stale or mistaken note could override what a person said.

## Consequences

None of this is built yet.

- A note cannot end or correct what a person said over the same Valid time on a Kind that ranks. The statement is held, and takes effect if the person's Episode is erased or retracted (ADR-0007). Ranking protects only the same Node or Edge, so a note can still add a second Edge beside the person's.
- Equal Authority gives the order that latest-wins gives, so a consumer that never sets Authority sees no change. One that set it on a Kind that did not rank will see it take effect. No release is tagged.
- Only the Rust crate and SQL can set a Kind to latest-wins. The Python and TypeScript adapters cannot make that exception until it is exposed to them.
- A queued or retried stage gets the same background as a waiting call for an Episode with a Conversation, because the Store holds what the stage record does not (ADR-0011).
- An Episode is immutable, so reusing its ID with another speaker, Conversation or evidence mark is refused like any other difference.
- A reply may repeat what a user said. Erasing the user's Episode leaves those words in the reply, though nothing is derived from them, and `list_node_episodes` does not list a reply, because nothing cites it. Erasing the Scope removes both.
