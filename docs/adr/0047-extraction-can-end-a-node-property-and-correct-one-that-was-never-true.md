---
status: accepted
---

# Extraction can end a Node property and correct one that was never true

A person says "I don't have a dog any more". Extraction writes only the values an Episode states, so it can replace `dog_name` with another name and cannot end it. The OpenAI adapter strips nulls, because it fills every property an Episode does not mention with one. ADR-0045 lets a person's approved update end a property, but the first eve adapter has no update or forget, and neither does MCP.

Extraction can end a Node property that nothing replaces, and correct one that was never true.

## What Extraction may do

- The model names the properties in a list separate from the values. A null among the values still means nothing.
- It can only touch a value the Node holds at the Episode's Reference time, and never a required property. Code enforces both.
- "Stopped being true" is an End of validity (ADR-0045). It takes effect on the date the Episode states, and otherwise at its Reference time.
- "Was never true" is a Correction over all Valid time. A deployment that sets `allow_source_retractions` to false gets no such Correction, and the statement changes nothing.
- The model is told to do either only when the Episode says so, never because the Episode does not mention a property.
- Both are statements of the Episode, ranked like any value (ADR-0007).

The preference Kind gnomon ships (ADR-0043) has an optional value, so "stop answering in German" ends it. Recall skips a preference with no value.

## Considered options

- Only an approved change through an adapter's update tool ends a property. Where there is no such tool, the old value stays and the agent acts on it.
- The model quotes the words that ended the value, and code checks that the Episode contains them. It catches an ending with no words behind it, not a misreading of real words.
- A second model call that confirms each ending. It costs a call, and the history already makes a misread recoverable.
- A Kind marking the properties Extraction may not end. Required properties are already protected, and the mark can be added later.
- Treating "I never had a dog" as an ending. It would record that the person once had one.
- Ending the whole preference Node. Extraction cannot end a Node.

## Consequences

None of this is built yet.

- A misread can remove a good value. An As-of read at an earlier known-at still returns it, and a later statement brings it back.
- How often Extraction misreads an ending is not measured (#396).
- If an ending is processed before the older source that states the value, as a backdated import can do, nothing ends and the value stays.
- A deployment with source retractions off keeps a value that a source says was never true, until a later statement replaces or ends it.
