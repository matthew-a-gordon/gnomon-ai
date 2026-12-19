---
status: accepted
---

# A root Edge records its verb

Memory has to work with no registered Kinds (ADR-0046), where every Edge has the root Kind `edge`. Such an Edge records nothing about its relation. The Pipeline treats the same source, Edge Kind and target as one Edge, so "Ana owns Acme" is cited on the Edge for "Ana works at Acme" and what it said is lost.

## The verb

- The root `edge` Kind declares a property, `verb`. It is held as Contributions, so it is cited, correctable and recomputed on Erasure like any value. The Sentence writer gets it among the values (ADR-0013).
- It is a short free-text phrase with no fixed list, written so that "source, verb, target" reads as a sentence. It holds no names or dates. An ending is an end date and not a new verb, so "Ana left Acme" gives "works at" with an end.
- Registered Edge Kinds do not inherit it, which is an exception to a Kind inheriting what its parent declares. They keep matching on source, Kind and target.

## Telling root Edges apart

- Extraction looks at the current root Edges between the same two Nodes, in both directions. Code matches an identical verb in the same direction, ignoring case and spacing. Otherwise the model says which Edge the statement repeats, or none. Code does not match an identical verb in reverse, because direction carries meaning: "Ben manages Ana" is not a repeat of "Ana manages Ben", and matching it would cite it on that Edge and lose what it said. The model judges a reversed statement, so it can still match one that does say the same, as with "is married to".
- A repeat, including one in reverse ("Ben reports to Ana" for "Ana manages Ben"), counts as stating the stored verb. There is no new Version, the Episode is cited, and the Edge keeps its direction and verb.
- A changed relation, such as "engineer at" to "senior engineer at", is a new Edge, and the old one ends when the Episode states when. Extraction never rewrites a verb. Only a Correction does. As today, a change with no stated time ends nothing.
- Extraction always gives a verb. The Store allows a root Edge without one, which the model judges from its Sentence. When the model gives a blank one, the Edge is written without a verb, so the statement is not lost.

## Considered options

- A column in the Edge's identity, like its Kind. It is never recomputed, so wording from an erased Episode could stay.
- A new Kind for each verb. The Ontology would grow without limit, and a Kind cannot be deleted.
- Matching identical verbs only. "Works at" and "is employed by" would be two Edges.
- A similarity threshold on embeddings. "Likes" and "dislikes" can score close together.
- The latest wording winning. Erasure would be exact, but every paraphrase would make a new Version, Sentence and embeddings, and history would show a change that never happened.
- Matching in one direction only. "Ben no longer reports to Ana" would leave "Ana manages Ben" current.
- Code matching an identical verb in either direction. It would cost no model call for "is married to", but "Ana manages Ben" and "Ben manages Ana" would become one Edge.

## Consequences

Nothing is released, so no stored Edge is converted.

- If the Episode that first stated a verb is erased, the verb stays while another Episode's repeat backs it.
- The comparison runs even when the new statement has no start, although the model labels contradictions only when it has one.
- Two verbs between the same two Nodes in one Episode are both kept.
- Only Edges in the Episode's Scope can match, because the Store refuses a write that cites an Episode from another Scope. Contradiction compares only those too, for every Edge Kind.
- An extra model call happens where the two Nodes already have a root Edge that code does not match.
- How reliably the model judges two verbs as the same is not measured (#396).
