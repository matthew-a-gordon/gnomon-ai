---
status: accepted
---

# Memory does not expire, and an end date is Valid time

Other memory layers forget with time: an expiry date, a time-to-live or a recency half-life. Search already has no recency weighting or decay (ADR-0035). Neither of the first two frameworks asks for expiry. Deep Agents never sets a time-to-live, and eve does not expire what a memory provider holds.

gnomon gets no expiry date, no decay and no sweep that removes rows by age.

| The need | How gnomon meets it |
|---|---|
| Something is true until a date | The Valid time of the Version ends on that date |
| Data must be gone after a period | The application finds the old Episodes and erases them |
| Old text should carry less weight | The model reads the Reference time of what it was given |

## True until a date

- "The office is closed until 5 January" is a Version whose Valid time ends then. A read at the present stops returning it, and an As-of read before that date still does. It is not a Retraction or an Erasure.
- Extraction states a start and an end of Valid time for Node properties, as it does for Edges, and only where the Episode states them. Today only Edges get them, so "answer in French until Friday" would hold for good. With the end, the value that held before returns by itself (ADR-0007).
- A Node Summary or a Community is stale when what was true at the valid-at it was written for differs from what is true at the refresh's valid-at (amends ADR-0014). A fact that has ended, or begun, since then counts as one change. Today both sides of the comparison are read at the refresh's valid-at, so the passing of time changes nothing.

## Deleting by age

- A retention rule belongs to the application, which erases what is too old on its own schedule.
- The list of a Scope (ADR-0038) returns Episodes oldest recorded first, each with its Reference time and Recorded time. There is no age filter and no bulk erase.

## Old text

- Episodes and Notes stay findable however old they are. Search and Context never hide one for its age.

## Considered options

- An expiry date on an Episode that hides it without erasing it, as Mem0's `expiration_date` does. Someone has to pick the date, and a wrong one loses a memory with no sign. The Reference time already tells the model that "this week" was a month ago.
- A stored expiry date that gnomon enforces by erasing. It needs a sweep that runs for every deployment, and the rule differs by application.
- An end date only for standing preferences (ADR-0043). "The office is closed until 5 January" has the same need.
- A timer that refreshes a Scope when a Valid time ends. A quiet Scope would cost model calls that nothing asked for.

## Consequences

Relationships already end on a stated date. The rest of this is not built yet.

- Erasing old Episodes also erases every fact that only they supplied, standing preferences said once included. gnomon cannot drop the words and keep the facts.
- A retention rule keyed on Reference time has to read the whole list, because a source recorded late can be older than the cutoff.
- A model may state an end the Episode did not, and the value then drops out of reads at the present.
- A Summary or Community can state an ended fact until the Scope's next refresh, and an end date passing does not cause one. A deployment that sets a minimum number of changes above 1 waits longer.
- The Episode that stated an ended fact is still found by Search.
