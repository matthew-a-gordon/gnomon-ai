---
status: accepted
---

# The model changes and forgets memory only with a person's approval

An agent's memory has to let the model create, read, update and delete. gnomon records sources and computes Versions from them, so update and delete each map onto more than one thing: End of validity, Correction, Retraction and Erasure. Today a model over MCP can retract any Episode in a Scope it can write, which gets around the rule that a Note cannot override what a person said (ADR-0034).

## What the model can do, in an adapter

| | Tool | Needs a person's approval |
|---|---|---|
| Create | save a Note | no |
| Read | `context` and `search` | no |
| Update | change a remembered Node or Edge | yes |
| Delete | forget | yes |
| Delete | retract one of the agent's own Notes | no |

- The adapter's `search` tool is new beside the `context` tool (amends ADR-0037).
- Update says which of two things happened: the fact stopped being true, or it was never true. The model names a Node or an Edge from what it has read. The change is recorded as the person's edit, at the Authority of what people say. A message from the person still updates memory with no call.
- Forget is an Erasure. It takes an Episode, an Edge, one property of a Node or a whole Node. For the last three the adapter collects every Episode cited for it, past values included, and the model adds the replies it finds with Search. The person sees the full text of every Episode before approving.
- The turn that asks to forget would record the fact again. The adapter erases that turn's message and does not record the reply.
- Forget erases only from the user's private Scope, whatever the token allows. Update works in any Scope the run writes to.
- A run with nobody to approve gets neither update nor forget.
- Forget is off until the application turns it on, because a deployment has to grant erasure first.

## Changes to gnomon

- End of validity, Correction and Retraction of a Version become Operations over HTTP and the bindings, and not over MCP. One call records the person's edit as an Episode and applies the change. No Extraction runs on that Episode.
- MCP `retract_episode` retracts only a Note, which the server knows by an Authority below zero (amends ADR-0019). HTTP and the bindings retract any Episode the caller can write.
- MCP `erase_episode` stays behind `mcp.erasure`, off by default.
- A new Operation erases a Conversation, given a Scope and a Conversation, over HTTP and the bindings (amends ADR-0003). An application calls it. Nothing calls it because a session ended or a framework deleted a thread.
- A new read Operation lists the Nodes, Edges and Episodes of a Scope in pages, over HTTP and the bindings and not over MCP.
- An optional `app_metadata.erasable_scopes` claim limits what a token can erase, as `writable_scopes` limits what it can write (ADR-0033). Without the claim nothing changes.

## Considered options

- No erase tool for the model, with erasing left to the application. An agent's memory without delete is missing a basic operation.
- Forget as a Retraction. It would record that something true was never true, and the message would stay readable by ID.
- Forget with no approval. The model would choose what is destroyed, and Erasure cannot be undone.
- Erasing only the Edge or Node. Its Episodes stay, and Search still finds the words.
- No update call, only new messages. Extraction runs later and can misread, and an application needs an exact call to let a person edit their memory.
- Update and forget over MCP. gnomon cannot make an MCP client ask a person, and `destructiveHint` is only a hint. A switch like `mcp.erasure` can be added later.
- Erasing a message also erases the later replies in its Conversation. It still misses other Conversations.
- Erasing a thread's Conversation whenever the framework deletes the thread. eve asks by default to delete private sessions when they end, so memory would not outlast them.

## Consequences

None of this is built yet.

- gnomon cannot check that a person approved. It trusts the adapter to ask, with eve's `approval` or Deep Agents' `interrupt_on`, which needs a checkpointer. Whether either lets an adapter require that the approver is the user of the turn is not known.
- A shared space does not read the speaker's private Scope (ADR-0033), so forget works only in a one-to-one Conversation. Erasing shared memory stays with the application.
- A member of a shared space can change what another member said there. The edit records who made it, and the old Version stays readable in As-of reads.
- An Episode that says other things is erased with them.
- Repeats can survive: a reply in a later Conversation, or a message Search did not return. Only erasing the whole Scope is complete. The framework's own history also keeps the words.
- Any Episode with an Authority below zero counts as a Note for MCP retraction, including another source that an application ranks below people.
- A change approved by a person loses to a source the application ranks above people, where their Valid times overlap (ADR-0007).
- A queued older message of equal or lower Authority does not bring back a retracted fact over the Valid time the Retraction covers, because a Retraction is held like a Contribution. It can still state the fact over other Valid time. This was read from the SQL and not tested.
- End of validity and Retraction of a Version take every property of a Node's Version. A change to one property that was never true is a Correction. Which call records that one property stopped being true is not decided.
- No Operation returns every Episode cited for an Edge or for one property, past Versions included, so forget needs one.
