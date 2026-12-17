---
status: accepted
---

# An Erasure removes every generated text that drew on what it removes, worked out from the graph

An Erasure removes every Sentence, Summary and Community, current or closed, whose writer was given something the Erasure removes, whether or not the text cites it. Citations cannot show this. A Sentence is written with the names of its Edge's endpoints and cites neither, and Node Summaries and Community Summaries are written from Sentences. So erasing the Episode that named a Node left that name in another Edge's Sentence and another Node's Summary. It amends ADR-0003, ADR-0013 and ADR-0025.

## What an Erasure reaches

The Erasure works the reach out from the graph when it runs, in one place that all four Erasures use, beside the rule that removes what cites an erased Episode. For a Node it reaches:

- the Sentences of its Edges;
- the Summaries of the Node and of its neighbours;
- the Communities that hold any of those Nodes.

Erase Node, Erase Edge and Erase Scope always reach the Nodes at both ends of an Edge they erase. Erase Episode reaches from a Node that survives it only when a name the Node held before is in none of its remaining Versions, because a name is all of a Node that another Node's text holds without a Citation.

## Text written while an Erasure runs

The Pipeline reads, waits on a model and then writes, so it can write an erased name after the Erasure commits. The Store keeps a count for each Scope, which each Erasure that reaches the Scope advances. A writer takes the count when it reads, and passes it to the call that writes a Sentence, a Summary or a Community, which refuses the write if the count has moved. The argument is required. The count says nothing about what was erased, so it is not a tombstone.

## Outside the promise

A model sees earlier Episodes as background and the current values of the Nodes it matched, and could copy them into what it states from the new Episode. An agent's saved reply can repeat a name. An Erasure removes neither, because covering them would delete statements that a different Episode may well have made itself. A copy that gnomon's own code makes into a Contribution is not outside the promise. It is a bug (#539).

## Considered options

- Recording each text's inputs when it is written, and deleting exactly the texts that list an erased one. It deletes less. It needs new tables and write arguments, the Store would have to trust what a writer declares, and Erase Node and Erase Edge delete no Episode, so Citations alone would not carry it.
- Keeping the promise at what cites the erased item, and documenting that names can remain.
- Reaching the neighbours of every Node an Erase Episode recomputes. In agent memory the user's Node is touched by almost every Episode and joins most of the graph, so each Erase Episode would delete most Sentences.
- An optional count. A writer that left it out would reopen the gap with no sign of it.

## Consequences

- An Erasure deletes some texts that never held the erased content. `maintain` and the Pipeline write them again with model calls, and until then they are missing.
- As-of reads lose the closed Summaries and Communities an Erasure reaches.
- The Scopes of the texts it reaches join what an Erasure writes to, so it takes their Scope locks (ADR-0052).
- The check of the count has to serialise with the Erasure. A Sentence write locks its own Edge, and Erase Episode holds no lock of a neighbour's Edge.
- An Erasure also refuses unrelated texts in flight in a Scope it reaches, and they are written again.
- A caller that writes its own text can take a fresh count and write anything, which the Store cannot police.
- The README's data protection section states what is outside the promise.
- One test lets a name travel into a Sentence, a neighbour's Summary and a Community and checks all four Erasures. Another fails when a table with a Scope has no eraser policy, where a delete would remove nothing and report success.
