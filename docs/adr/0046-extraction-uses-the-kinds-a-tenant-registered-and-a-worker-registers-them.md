---
status: accepted
---

# Extraction uses the Kinds a Tenant registered, and a worker registers them

The server and both bindings build their Pipeline with an empty list of Kinds, so Extraction writes only the root `node` and `edge`. Registering a Kind changes nothing there. Only a Rust caller can name Kinds to extract. Adapters reach gnomon through a binding or a server (ADR-0040), so their applications could not use an Ontology at all.

## What Extraction uses

- The Pipeline reads the Ontology of the Episode's Tenant from the Store. Every Kind registered there is offered to Extraction, together with the root Kinds and the Kinds gnomon ships for Extraction, such as the standing preference Kind (ADR-0043). The list passed to `Pipeline::new` goes away.
- A Kind has a description, which tells the model what it is for.
- A Kind can be withdrawn from Extraction. It is offered by default. Existing Nodes and Edges keep it, and a direct write can still use it.
- The description and whether the Kind is offered can change. Registering the Kind again with the same declaration replaces them, for later Episodes only. The declaration still never changes.
- When an Episode does not state a required property, Extraction uses the nearest parent Kind that is offered and whose required properties are all stated, ending at the root. It states no Edge properties, so it never uses an Edge Kind that requires one.

## Who registers

- An Ontology belongs to a Tenant. An application registers its Kinds in a Tenant when it creates the Tenant, and in each existing Tenant when it adds a Kind. Registering the same thing twice does nothing.
- The application's backend registers, as a worker. Adapters and end users do not.
- gnomon grants `register_kind` to `gnomon_worker`. No other role gets it unless the deployment grants it.
- Over HTTP, `register_kind` also accepts a worker token (amends ADR-0018).
- A builder who uses a gnomon that someone else hosts gets worker tokens for their Tenant from the host. The signing key stays with the host, because it can name any Tenant.

## Memory with no registration

gnomon and its adapters ship no starter set of Kinds. An application that registers nothing still gets useful memory. It does not today: a root Edge records nothing about its relation, so "works at" and "owns" between the same two Nodes are one Edge. A root Edge is to record its relation, and [What a root Edge records about its relation](https://github.com/workandthrive-ai/gnomon-ai/issues/404) settles how.

## Considered options

- A list of Kinds in the server's configuration. It is the same for every Tenant, and only the host can edit it.
- A set of Kinds every Tenant inherits. It would be data outside any Tenant (ADR-0005).
- Granting `register_kind` to signed-in users. It is every user or none, and any of them could add a Kind that stays for good.
- A description fixed at registration, like the declaration. It is wording for a model, and it needs tuning.
- Failing an Episode that lacks a required property. Nothing from that Episode reaches the graph.
- A starter set of Kinds. A Kind cannot be changed or deleted, so a mistake would stay in every Tenant that took it.

## Consequences

None of this is built.

- A Node that fell back to a parent Kind keeps it, because a Node's Kind never changes.
- A Kind registered only for direct writes is offered to Extraction until it is withdrawn.
- More registered Kinds make longer prompts, and nothing limits their number.
- Whatever holds a worker token can register Kinds, including a job that only runs the queue.
- A Kind still cannot be changed or deleted. An application that needs a different declaration registers a new name.
- A property schema still cannot describe a property. The profile of ADR-0002 refuses `description`.

## Amendment: a property the vendors cannot express is left out (#147)

Both vendors take only closed objects. For an object with no named properties, a model can only answer `{}`, and that could be written as the property's value. An object that requires a property it does not name cannot be satisfied at all.

Extraction leaves out a whole top-level property of a Node Kind when any schema inside it is such an object. A direct write can still set it. A required property that is left out counts as one the Episode did not state, so the fallback to a parent Kind above applies.

Considered options:

- `register_kind` refuses the Kind. It would also block direct writes, which work today.
- Leaving out only the inner object. A Contribution sets a whole property, so a trimmed value could replace a fuller one that a direct write set.

This is not built.
