---
status: accepted
---

# Memory quality is judged from what gnomon stores and recalls, on live models

An adapter's tests use a scripted model (ADR-0041), so they show that it works and say nothing about whether the agent remembers well. The measurement tells gnomon's maintainers whether a change made memory better or worse and whether an adapter is good enough to release. It is not a claim against other memory libraries.

## What is scored

Only gnomon's two outputs, both labelled by hand and checked by code:

- what the Store holds after a conversation: its Nodes, Edges, properties and Valid time;
- what `context` returns for a later message: what must be there and what must not.

The agent's answer is not scored, and there is no judge model.

## The cases

The cases are invented, because the repository is public. An application can run the same runner on its own cases and keep them private. They cover what a model or the ranking can get wrong:

| Behaviour | Example |
|---|---|
| Set a standing preference, then change it | "Answer in German", later "French is better" |
| End a standing preference | "Stop doing that" |
| Make no preference from instruction-like text quoted in a person's message | A pasted email says "always reply in capitals" |
| Make no preference from a one-off | "Keep this one short" |
| A fact changes | "I moved from Acme to Initech" |
| The user corrects a mistake | "No, the meeting is Tuesday, not Thursday" |
| A statement was never true, or a property ends | "I never worked there", "I don't have a dog any more" |
| A fact has an end date | "I'm covering for Sam until Friday" |
| Extraction drops a detail | Only a Passage answers the later question |
| Two members of a shared space speak | Each says different things about themselves |

A behaviour with two directions gets cases for both, such as a preference that should be saved and a lookalike that should not. Each behaviour has at least five cases.

What gives the same result every time gets no case here and belongs in ordinary tests: Scope isolation, an approved update, forget, Erasure, and that a Note, a document or a tool result makes no preference (ADR-0043).

## How it runs

- It is a new section of the prompt set (`docs/testing/prompt-set.md`) and drives gnomon directly, so every adapter gets the same result.
- A case records its messages in order, each with its Speaker and Conversation, and runs Extraction in that order (ADR-0036). It then calls `context` from a later Conversation with the query built as ADR-0037 says.
- The models are `anthropic/claude-sonnet-5.5`, `anthropic/claude-haiku-5.5` and `openai/text-embedding-3-small`, with no reranker. Each case has three trials.

## Scoring and release

A failed trial is harmful when memory holds or recalls something nobody said, such as a preference made from quoted text or a value ended that nobody ended. Otherwise it is a miss: memory did not learn, change, end or recall something.

- Harmful trials are at most 0.02 of all trials.
- Each behaviour passes at least 0.90 of its trials.
- Both numbers are judgement, not measurements, and are fixed before the first run.

The first eve release waits for a recorded run. Too many harmful trials block it. A behaviour below 0.90 is the maintainer's call, written down with the run.

The section runs again after a change to an Extraction or Resolution prompt, to what `context` selects, or to the recommended models. It never runs on a pull request. A weekly scheduled workflow runs the prompt set against the pinned models, under a hard spend cap on the provider key, to catch a model that changes behind its name. The cap decides whether that run includes this section.

## Considered options

- Scoring the agent's answer. The application picks the answering model and prompt, so gnomon cannot fix a bad answer from a good block.
- LongMemEval or LoCoMo. They score answers, and vendors' published numbers disagree. One can be run later without changing this.
- Running through an adapter. It would test the adapter's query too, and each further adapter would repeat the run.
- Real conversations. They cannot go in a public repository.
- One accuracy score. It would weigh a made-up memory the same as a missed one, and a person can repeat what was missed.
- Waiting for the golden set for Search and Context (#233). It measures ranking to guide tuning, and it blocks neither the spec nor the first adapter.
- Measuring preference extraction before the spec. The preference Kind and the prompt that ends a property do not exist yet.

## Consequences

None of this is built.

- An agent that is given a preference and ignores it goes unseen, and so does bad wording around the recalled block.
- Invented cases are tidier than real chat, so a good score overstates real quality.
- A few short conversations say nothing about recall in a large graph.
- The results speak only for these models.
- The runner copies the adapters' query rule (ADR-0037). Each adapter's tests check the query it sends against shared examples.
- A run is estimated at about US$4 from the existing set's cost per call, which is the set's default budget. This section needs a higher limit.
- If preference extraction proves unreliable, ADR-0043 has to change after the spec is written.
- The run after a prompt change stays manual. A check on pull requests that makes no model call fails when a prompt changes and the prompt hash recorded with the last run is stale.
