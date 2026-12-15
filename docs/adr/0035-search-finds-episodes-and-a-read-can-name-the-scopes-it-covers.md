---
status: accepted
---

# Search finds Episodes, and a read can name the Scopes it covers

ADR-0010 left Episodes out of Search: they were reached through Citations. An agent's memory needs more. Nothing cites an agent's reply (ADR-0034), so no read could find what the agent said, and a detail that extraction missed could not be found at all.

- Search finds Episodes, agent replies included, by full text and by vector (amends ADR-0010).
- Episodes come back in a list of their own, by default, with their own limit. They have their own BM25 counts and their own pool of vector candidates, so how Versions, Summaries and Communities rank does not change.
- Each hit says who the speaker is, the Reference time and whether the Episode is evidence. The speaker's name is part of the searchable text.
- A long Episode is split into Passages, each with its own words and vector. Search returns the Episode once, with its best Passage and where that Passage sits. Context shows the Passage and never the whole Episode.
- Known-at applies to an Episode and valid-at does not. Search leaves out an Episode recorded after known-at, or retracted by then. A retracted Episode stays readable by ID.
- One filter is added: a Conversation, either only that one or all but that one. There is no speaker, date, Kind or property filter.
- There is no recency weighting or decay. Equal scores go to the newer Episode.
- In Context, graph rows take two thirds of the token budget and Passages one third, and what one side leaves unused goes to the other. The caller can change the share, and zero leaves Episodes out. A reranker orders each side on its own.
- `search`, `context`, `get_as_of`, `traverse`, `citations` and `list_node_episodes` take an optional list of Scopes that narrows the read to them. It never widens a read, and naming a Scope the claims do not allow is an error. It is a convenience for an adapter and not a security boundary, so the MCP tools do not offer it to the model. The shared-space rule of ADR-0033 needs it.
- A deployment cannot switch Episode search off.
- The latency budgets of ADR-0010 cover the whole Search, Episodes included, and Passages count as visible rows.

## Considered options

- Context returns the cited Episode text beside each row. It adds detail but finds nothing new, and nothing cites a reply.
- Measure what extraction loses before deciding. The case of the agent's reply needs no measurement.
- Only Episodes that are evidence. Finding replies is a main reason to search Episodes.
- Full text only. A chat message is short, so a question worded differently often shares no word with it.
- One ranked list with the graph results. Long messages would shift the BM25 counts, and so the ranking of everything else.
- Valid-at bounds the Reference time. A message sent in 2026 saying "I lived in Berlin in 2020" would be hidden from a read of 2020.
- A budget of its own for Episodes. A Search could then take nearly twice as long.
- A switch for each deployment. A caller can already ask for no Episodes, and searching them shows nobody anything they could not read before.
- A different token for each turn in a shared space, in place of the list of Scopes. An adapter that calls over HTTP or MCP would have to get one for every such turn.

## Consequences

None of this is built yet.

- An Episode that repeats what was erased stays, and Search can now find it. A reply may hold a user's words after their Episode is erased, and erasing a Node keeps the Episodes that name it. How an agent's memory finds and removes these is still open.
- Erasing an Episode must remove its Passages, their words and their vectors (ADR-0003).
- Every deployment pays for the storage and the embeddings of its Episodes.
- The vector scan already takes 155 to 174 ms of the 250 ms budget at 200,000 visible rows, so meeting the budgets may need the graph and the Episodes searched side by side.
- `search` does not embed the query text, only Context does. A caller of `search` that sends no embedding gets no vector match. Whether that changes is still open.
