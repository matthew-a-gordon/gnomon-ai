# Steadier rewrite timings and a written rule for recorded timings

The performance suite will not time more Nodes in the rewrite case, and ADR-0020 gets no separate rule for cases that record timings without a budget.

## Why this is out of scope

The rerun rules in `docs/agents/orchestration.md` compare Search and Resolution p95. The rewrite case is judged by its patch limit at p50 (ADR-0007), so the spread of about 20% in its 19 samples stops no ticket by itself. `docs/testing/performance.md` already says which cases only record their timings. #139 changes the sentence in ADR-0020 that its comparison script makes wrong.

## When to reconsider

- The rewrite case stops or misleads a ticket.
- A recorded timing without a budget becomes a condition that a ticket must meet.

## Prior requests

- #119: "The performance suite's rewrite case is too noisy to compare runs"
- #120: "ADR-0020 does not describe performance cases that record timings without a budget"
