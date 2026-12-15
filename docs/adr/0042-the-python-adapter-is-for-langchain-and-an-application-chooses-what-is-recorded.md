---
status: accepted
---

# The Python adapter is for LangChain, and an application chooses what is recorded

ADR-0041 named a Deep Agents adapter. Deep Agents' `create_deep_agent` and LangChain's `create_agent` accept the same middleware, and an adapter that recalls, records and offers tools needs nothing that only Deep Agents has. An application that records every message can also hold text it must not keep, such as personal data it screens out, or want memory that only an explicit save writes.

## The Python adapter

- It is LangChain middleware and tools, and works with both `create_agent` and `create_deep_agent` (amends ADR-0041).
- It is PyPI `gnomon-ai-langchain`, import `gnomon_langchain`, in `adapters/langchain`. It accepts `langchain` below 2 and keeps the other version rules of ADR-0041.
- Its tests run the real agent loop through both `create_agent` and `create_deep_agent`.

## What is recorded

- An adapter records every message by default (ADR-0036).
- The application can give a function that sees each message before it is recorded, and returns it, returns it edited, or drops it (amends ADR-0036).
- The application can turn recording off. Recall and the memory tools stay.

## Considered options

- A Deep Agents adapter only. An application on `create_agent` would have to move to `create_deep_agent`, which adds filesystem and subagent middleware, to get memory.
- Two Python packages, one for each. They would hold the same code.
- Filtering left to the application, ahead of the framework. It would also change what the model and the framework's own history see.
- Recording off by default. An application that sets nothing would have an agent that remembers nothing it was not asked to save.

## Consequences

None of this is built.

- A dropped or edited message cannot be recovered from gnomon. The framework's own history still has the original while it keeps it.
- `gnomon-ai-langchain` was free on PyPI on 2026-12-14 and nothing reserves it. Trusted publishing is set up for it in place of `gnomon-ai-deepagents`.
