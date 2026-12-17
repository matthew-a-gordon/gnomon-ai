# The rule that a caller sees both of an Edge's Nodes shapes what gnomon answers and does not isolate the Edge

Reads and Search report an Edge only to a caller who can see both of its Nodes. Row-level security does not enforce this: an Edge, its Versions and its Sentences belong to the Edge's Scope, and a caller of that Scope can select them with plain SQL, endpoint IDs included, while the hidden Node's own rows stay hidden. We chose this because whoever wrote the Edge into the Scope could see both Nodes, so its rows are that Scope's data, and ADR-0024's isolation is between the rows of Tenants and Scopes. A call that breaks the rule is a correctness bug, not a vulnerability.

The rule covers Edge reads, traversal and Search, and it is about Edges only. Lookups by an ID the caller already holds (`list_citations`, `list_statements`, `search_texts`) and the gap listings follow row-level security alone. Search still returns a Summary that describes a Node the caller cannot see, because the Summary is text in the caller's own Scope. Search's word counts still include the Sentences of Edges it leaves out, because the counts are kept per Scope.

## Considered Options

- Policies on `gnomon.edge`, `gnomon.version` and `gnomon.sentence` that check both endpoints. That would make the rule a security boundary, at the price of a lookup of both Nodes for every row those tables' readers and writers touch.
