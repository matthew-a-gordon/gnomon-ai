# gnomon

A bi-temporal knowledge graph for agentic AI systems, stored in plain Postgres. It records what was true in the world and what the system believed, each at any past instant.

## Language

### The graph

**Node**:
A stable identity for a noun the graph knows about. A Node never changes; what is known about it is held in its Versions.
_Avoid_: Entity, vertex, thing

**Edge**:
A stable identity for a verb: a directed relationship between two Nodes. It joins the Nodes themselves, not their Versions. Reads and **Search** report it only to a caller who can see both Nodes.
_Avoid_: Fact, relationship, relation, link

**Verb**:
The short phrase a root Edge records to say how its source relates to its target, such as "works at".
_Avoid_: relation type, predicate, label

**Version**:
One immutable state of a Node or an Edge, carrying its properties, its Valid time and its Recorded time.
_Avoid_: revision, snapshot, record

### The ontology

**Kind**:
A named class of Node or of Edge, declaring its properties and, for an Edge Kind, which Kinds it may join. A Kind may specialize one parent Kind and inherit what it declares. Every Ontology has a root Kind for Nodes and one for Edges.
_Avoid_: type, label, class, entity type

**Ontology**:
The Kinds of one Tenant and the hierarchy among them: the ones gnomon ships to every Tenant and the ones registered in that Tenant.
_Avoid_: schema, taxonomy

**Standing preference**:
Something a person asked an agent to keep doing, whatever the task. An agent follows it unless its instructions or the current message say otherwise.
_Avoid_: preference, instruction, rule, setting

### Time

**Valid time**:
The interval during which a Version was true in the world, as its source states it, not when the system learned it.
_Avoid_: event time, effective time

**Recorded time**:
The interval during which the system held a Version as its current belief. Only gnomon assigns it.
_Avoid_: transaction time, system time

**As-of read**:
A read of the graph as it stood at a chosen valid-at instant and a chosen known-at instant.
_Avoid_: time-travel query, point-in-time read

### Ending a belief

**Correction**:
A new Version that replaces an earlier one because the earlier one was wrong about the same Valid time.
_Avoid_: Invalidation, update, fix

**End of validity**:
A new Version recording that what an earlier one stated was true and stopped being true.
_Avoid_: Invalidation, expiry, close

**Retraction**:
The recorded finding that what a Version stated was never true. The retracted Version stays readable in As-of reads.
_Avoid_: Invalidation, deletion, revocation

**Episode Retraction**:
The recorded finding that nothing an Episode stated ever held. From then on none of its Contributions count, whether or not they were winning when it was recorded, so the graph is left as an Erasure of the Episode would leave it while the Episode itself stays readable. The Versions it ends stay readable in As-of reads, and a new Version holds whatever other Episodes still state.
_Avoid_: soft delete, episode invalidation, revoking an Episode

**Refinement**:
A new Version that states a bound of Valid time the earlier one left unknown and changes nothing else. The earlier Version was incomplete, not wrong.
_Avoid_: Correction, update, enrichment

### Sources and removal

**Episode**:
An immutable record of a source, such as a message, a document, an event or a person's edit. Versions are derived from an Episode that is evidence. One that is not, such as an agent's reply, is kept and read as background, and nothing is derived from it.
_Avoid_: document, source, input

**Note**:
An Episode an agent records on its own judgment, to remember something. It is evidence, ranked below what people say.
_Avoid_: memory, annotation

**Conversation**:
The ordered Episodes from one exchange with an agent. An Episode belongs to at most one Conversation, and need not belong to any.
_Avoid_: thread, session

**Speaker**:
Who said what an Episode records, as the consumer names them. It is not who recorded the Episode.
_Avoid_: author, actor, role

**Reference time**:
When an Episode's source was produced, such as when a message was sent or a document was dated. It is not when gnomon recorded the Episode.
_Avoid_: timestamp, created at, event time

**Contribution**:
One Episode's statement of a value for one property of a Node or an Edge, over a Valid time. A Version's values are chosen from the Contributions that remain.
_Avoid_: claim, assertion, observation

**Bound statement**:
One Episode's statement of where the Valid time of an existing Contribution begins or ends. It gives no value.
_Avoid_: bound, date fix, date statement

**Authority**:
The rank a consumer gives an Episode, used to choose between values that different Episodes state for the same property.
_Avoid_: rank, weight, priority, trust

**Merge rule**:
How a Kind chooses between values that different Episodes state for one property over the same Valid time: ranked, by Authority first, or latest-wins, by Reference time alone. A change of Merge rule reaches a property at an instant only once something new is stated about it there.
_Avoid_: recency, merge strategy, conflict resolution

**Citation**:
The link from a Version, Summary or Community to an Episode it was derived from, optionally naming the property and the place in the Episode.
_Avoid_: support, cites edge, provenance link, reference

**Erasure**:
Physical deletion of an Episode, Node, Edge or Scope, of every Version derived from it alone, of every value and Valid-time bound it alone supplied to a Version that survives, and of every Sentence, Summary or Community that drew on anything it removes, leaving no tombstone. A text drew on whatever its writer was given, whether or not it cites it. The same request always removes the same rows. Erasing a Scope removes everything written to it before the Erasure completes, and does not close the Scope: a later write lands in it.
_Avoid_: delete, purge, hard delete

### Derived content

**Summary**:
Generated prose describing one Node, derived from the Episodes it cites. It belongs to one Scope and cites only Episodes from that Scope.
_Avoid_: description, profile, digest

**Community**:
A group of closely connected Nodes within one Scope, with a generated Summary of the group. A Community keeps its identity while most of its members stay, so its members can change over its life.
_Avoid_: cluster, group, neighborhood

### Search

**Search**:
Finding the Versions, Summaries, Communities and Episodes that match a query, as they stood at an As-of read's valid-at and known-at instants. An Episode has no Valid time, so only known-at applies to it.
_Avoid_: retrieval, lookup, query

**Passage**:
A part of an Episode's content that Search matches and Context shows. A short Episode is one Passage.
_Avoid_: chunk, snippet

**Context**:
The Search results and As-of reads the Pipeline selects for a model within a token budget, returned as typed rows and as text in a chosen format.
_Avoid_: prompt, payload, retrieval result

**Sentence**:
A plain-language sentence stating what one Edge Version says, written by the Pipeline from the Version as committed and used by Search. It leaves out Valid time.
_Avoid_: Fact, gloss, description

**Alias**:
A name a Node is known by, used in **Resolution**. A Node is known by every Alias its **Episodes** state, until a **Correction** removes one.
_Avoid_: synonym, label, handle

**Resolution**:
Matching a mention in an Episode to a Node the graph already has. Nodes never merge: when two Nodes prove to be one thing, a `same_as` Edge says so, and a `different_from` Edge records that two are not.
_Avoid_: entity resolution, linking, dedup

### Isolation

**Tenant**:
The unit of isolation: one customer's graph, isolated from every other Tenant's. A single-tenant deployment has exactly one, the default Tenant, and callers never name it.
_Avoid_: organization, account, workspace

**Scope**:
An opaque key below the Tenant that partitions a Tenant's graph. gnomon gives it no meaning of its own.
_Avoid_: namespace, tier, partition

### Parts of gnomon

**Store**:
The part of gnomon that holds the graph and enforces its guarantees in Postgres. It makes no model calls.
_Avoid_: core, engine, database

**Pipeline**:
The part of gnomon that turns Episodes into Versions with model calls, writing through the Store as any other caller would.
_Avoid_: ingestion, extractor, engine

**Operation**:
One named call of the API, such as `add_episode` or `search`, with one request type and one response type. Every Surface that exposes it serves it under the same name.
_Avoid_: endpoint, method, tool, route

**Surface**:
One way to reach the Operations: the Rust API, HTTP, MCP, the Python binding or the Node binding. A Surface may expose only some Operations, as MCP does.
_Avoid_: transport, interface, frontend

### Observing gnomon

**Usage**:
What the model calls of one **Pipeline** stage, `maintain` run or `context` call used, counted by model: calls, input tokens, output tokens and the cost the provider reported.
_Avoid_: spend, metering, billing record

**Telemetry**:
What gnomon sends out of a call besides its response: logs, spans, metrics and events. It never holds an **Episode**'s text, a token, a claim or a name a consumer chose, such as a **Scope**.
_Avoid_: observability data, diagnostics
