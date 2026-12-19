---
status: accepted
---

# An End of validity can name properties, and forget reads every Episode that stated them

ADR-0038 left two points open: which call records that one property stopped being true, and which read returns the Episodes that forget erases. The Store can already end one property, with a null in a write or a Correction. `end_validity` takes every property of a Node's Version. A Citation covers only the Episodes that state a value the Version holds, so not one whose value lost to a different value.

## Ending a property

- End of validity takes an optional list of properties, for a Node or an Edge. Each has the value that holds from that date, or nothing.
- "The office moved to Leeds on 1 June, and it no longer has a floor number" is one call: `city: Leeds, floor: null`.
- With no list, the whole Node or Edge ends, as today. With a list, unnamed properties do not change and an Edge stays.
- As today, the change runs from the date to the end of the Version it ends.
- A required property cannot be ended with nothing in its place.
- The Operation needs a date. When a person gives none, an adapter's update tool uses the time of their message.

## The Episodes behind a fact

- Forget erases every Episode that stated anything about a Node property or an Edge, not only those cited for it (amends ADR-0038). That covers values, outranked ones included, bounds, Corrections, ends and Retractions, over past Versions and retracted Episodes too.
- `list_node_episodes` takes an optional property. With one, it lists only the Episodes that stated something about that property of that Node.
- `list_edge_episodes` is new and lists the Episodes that stated something about an Edge or its properties.
- Both return Episode IDs and Scopes in pages, over HTTP and the bindings and not over MCP. The adapter reads each Episode's text with `get_as_of`.

## Considered options

- Plain writes as Operations, with a null ending a property. The Store needs no change, but the history would not show that anything ended.
- Refusing an update with no date. A person often says only that something is over.
- Listing only cited Episodes. After they are erased, an outranked Episode can bring the value back.

## Consequences

None of this is built yet.

- When the message time stands in for the date, an As-of read between the real end and the message still returns the old value.
- Erasing every Episode that stated one property also erases whatever else those Episodes said (ADR-0038).
- Extraction still cannot end a Node property that nothing replaces. Whether it should is [open](https://github.com/workandthrive-ai/gnomon-ai/issues/402).
