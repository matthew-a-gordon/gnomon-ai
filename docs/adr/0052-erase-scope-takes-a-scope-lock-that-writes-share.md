---
status: accepted
---

# Erase Scope takes a Scope lock that writes share

Every transaction that writes to a Scope, or erases something in it, first takes an advisory lock of that Scope in shared mode. Erase Scope takes the lock of the Scope it erases in exclusive mode, and then takes no lock for each of that Scope's own Episodes, Nodes and Edges. It amends ADR-0007.

We chose this for two reasons. One lock for each Episode, Node and Edge made the Erasure of a large Scope fill the server's shared lock table, so an operator could have to raise `max_locks_per_transaction`, which often means a restart on a managed host. And a call that takes no lock, such as recording an Episode or creating a Node, could commit while the Scope was being erased and survive the Erasure (#519).

## The lock

- Scope locks come before any Episode, Node or Edge lock, in order of their keys.
- Creating an Edge takes the lock of the Edge's Scope and of both endpoints' Scopes.
- Erase Scope still locks one by one what reaches in from other Scopes: the Edges of other Scopes that join its Nodes, and the endpoints of other Scopes of the Edges it erases. It holds the locks of those Scopes, and of those with a Summary of one of its Nodes, in shared mode. If it finds a further Scope after taking its Scope locks, it fails with a serialization failure and is run again.
- Erase Episode, Erase Node and Erase Edge take the lock in shared mode and keep their Node and Edge locks. They fail the same way on a further Scope.
- A call that names no Scope, a queue claim or scheduling `maintain`, takes the locks of the Scopes it may write to that are free, without waiting, and leaves out the others. It waits only when none is free. So a Scope being erased holds up no work in the others.
- The key is not the one the Pipeline takes with `lock_scope` to decide whether a mention names a new Node. That lock is exclusive, so every write would queue behind it.

## Considered options

- A fixed number of lock buckets for each Scope, with each Node and Edge hashed to one. It bounds the locks of all four Erasures, but unrelated writes block each other, and a new Episode or Node still takes no lock.
- A chunked and resumable Erase Scope, with a marker that hides the Scope between transactions. An Erasure would no longer be one transaction (ADR-0003) and would leave a marker behind it until it finished. Since Erasure's reads use indexes, its duration alone no longer asks for this.
- Guidance to raise `max_locks_per_transaction`, with no change. It leaves the restart to the operator and does not fix #519.

## Consequences

- Each write takes one more lock for each Scope it touches.
- While a Scope is erased, every write to it waits. A write that waited then goes ahead, unless it reaches its statement timeout first (ADR-0050), so a Scope can be written again after its Erasure. One that names something the Erasure removed is refused. An application stops recording for a user before it erases their Scopes.
- A transaction that writes to several Scopes takes their locks as it goes, so it can deadlock with an Erasure. PostgreSQL rolls one of the two back, and it is run again.
- A write path that takes no Scope lock lets Erase Scope leave its rows behind. Tests cover every write path against a held exclusive lock.
- Erase Scope can still fill the lock table through what reaches in from other Scopes, and through the full vectors that rows of other Scopes share with what it deletes.
