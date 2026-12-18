---
status: accepted
---

# A value is merged under the merge rule recorded when it was stated

A Kind's merge rule can change (ADR-0007, ADR-0034). Each Contribution and each bound statement records the rule in force when it was written. For each property at each instant, the merge chooses under the rule of the latest recorded Contribution it counts there. Each bound statement is judged under its own recorded rule, so under ranked it is held when its Episode's Authority is too low. Where several bound statements move the same bound of a Contribution, the latest recorded one's rule orders them. A held statement, or one of a retracted Episode, does not count, so it does not choose that rule. So a new statement can bring an older one back: a ranked statement can make an earlier one of higher Authority win over a later one recorded under latest-wins. A bound statement changes when a value holds, and its own rule never chooses between values. Moving a bound can still change which Contribution is the latest recorded at an instant, and with it the rule there. We chose this so that Versions depend only on the stored rows, and not on which stretch of Valid time a recompute covered or when it ran. Before this, each recompute applied one rule to its whole window, and a write and its replay did not cover the same window. A write that opened no Version also left no record of its rule. So erasing an unrelated Episode could change a stored value, and a rule change committing during a write failed that write.

## Considered options

- One rule for each recompute, recorded on the Versions it opens. We did this, and dropped it for the reasons above.
- Keep that meaning, and record the window and rule of every write for replay to read back. Replay would agree with the write, but a write to a neighbouring period would still choose a value again under a new rule, though nothing new was stated about it.
- Apply a rule change to the whole Node or Edge at its next write. Any write, about any period, would then choose every past value again.

## Consequences

- A change of merge rule reaches a property at an instant only once something new is stated about it there. A write to a neighbouring period does not.
- Recomputing the whole timeline of a Node or an Edge changes nothing.
- The Store sets the recorded rule and a caller cannot choose it. The merge takes no rule, and an Erasure's replay reads no rule history.
- Each write call reads the Kind's rule once and records that rule on every row the call stores. It takes no lock against `set_merge_rule`.
- A Version can hold properties chosen under different rules, so Versions and read responses carry no merge rule. A Kind's setting can still be read. A Version no longer says how its values were chosen.
- The two rules are called ranked and latest-wins. The code calls the second `recency` until #416 renames it.
- The reference model (ADR-0031) has to change a Kind's rule partway through a sequence.
