---
status: accepted
---

# Adapters use a Scope as an audience, and erasing a user erases their private Scopes

gnomon still gives a Scope no meaning of its own. The adapters that make gnomon the memory of an agent framework follow one convention: a Scope stands for an audience, the people who may read what is in it. A thread or session is a Conversation and never a Scope, because a Node and a Summary belong to one Scope (ADR-0014), so a Scope per thread would make the same user a new Node in every thread.

- A user has one private Scope, `user:<id>`, shared by all of the application's agents. An application that needs agents kept apart may use one per user and agent.
- Shared memory is an ordinary Scope, `shared:<name>`, that each reader's claims also list. The Tenant is the widest audience. There is no global Scope, no wildcard and nothing across Tenants.
- The adapter takes the Tenant only from the verified caller. An anonymous caller gets no memory. In multi-tenant mode a signed-in caller with no Tenant gets an error.
- The adapter builds a Scope from the verified user ID and the application's configured shared keys. It does not use a framework's scope key or store namespace, and nothing a framework or a model says grants access.
- In a one-to-one Conversation the adapter writes to the private Scope, and copies nothing to a shared Scope by itself. In a shared space, such as a team channel, it writes to the space's Scope and does not read the speaker's private Scope.
- A subagent uses the Scopes of the user who started the run. A run with no user gets no memory unless the application names a Scope for it.

Erasing a user erases their private Scopes. What they recorded in a shared Scope stays, with their ID as `recorded_by`, and so does what others said about them. Privacy law asks whom data is about, not who recorded it, and gnomon cannot tell. The application decides, with `list_node_episodes`, `erase_episode` and `erase_node`. A Version or Summary comes only from Episodes of its own Scope, so nothing from a private Scope lives on in a shared one.

## Considered options

- A Scope per thread. It splits one person across Nodes, and no Summary could span threads.
- A private Scope per user and agent by default. It keeps less in each, but a user tells every agent the same thing again, and there are more Scopes to erase.
- The framework's own scope strings as Scopes. eve's default namespace changes between Vercel environments and previews, which would lose memory, and LangGraph's `BaseStore` refuses characters that user IDs often hold.
- Erasing every Episode the user recorded in the Tenant, through a new Erasure operation. It removes team knowledge that is not about the user and keeps what others said about them.

## Consequences

Four changes to gnomon follow. None is built yet.

- The reference `gnomon.writable_scopes()` reads an optional `app_metadata.writable_scopes` claim, so a deployment can make a Scope read-only for a user without replacing the function (amends ADR-0005). Without the claim, what a caller may write stays what it may read.
- The Store refuses an empty Scope and one longer than 1,024 bytes.
- The server's worker finds the Scopes with due work itself, across Tenants. A fixed list cannot hold a Scope per user.
- The documentation of Erasure says what erasing a user leaves behind.
