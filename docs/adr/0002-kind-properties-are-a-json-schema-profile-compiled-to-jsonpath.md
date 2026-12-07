---
status: accepted
---

# Kind property schemas are a JSON Schema profile compiled to jsonpath

A Kind declares its properties in a profile of JSON Schema 2020-12: `type`, `properties`, `required`, `enum`, `const`, `items`, minimum and maximum, length bounds, `anyOf`, and `format` limited to `date`, `date-time` and `uuid`. Registering a Kind rejects any other keyword, flattens the Kind with its ancestors, and compiles one jsonpath rule per property, stored as data with that Kind definition. The Store's write functions evaluate the rules with `jsonb_path_match`, so every host accepts or rejects the same write and one conformance suite covers it. We chose JSON Schema because the Pipeline sends the same document to structured-output model APIs and clients generate types from it with standard tools.

## Considered options

- pg_jsonschema. Hosted Supabase ships it, but DigitalOcean managed Postgres lists it for neither edition. The same write would pass on one host and fail on another. It stays an optional extra a deployment may enable, never part of the guarantee.
- A notation of gnomon's own. Every client language would have to translate it to JSON Schema for structured output.
- A vendored PL/pgSQL JSON Schema validator. Draft 4 only and unmaintained, inside the tenant-isolation boundary.
- Validation in clients only. Any caller that bypasses a client could write invalid Versions.

## Consequences

- A Kind marks which of its properties feed Search, and a child Kind inherits the marks. Node Kinds default to the name and Aliases. Edge Kinds default to the Sentence (ADR-0010).
- No property type refers to a Node. Anything that points at a Node is an Edge, so it gets its own Valid time, traversal, endpoint rules, Citations and Erasure.
- `like_regex` is POSIX and JSON Schema `pattern` is ECMA-262, so `pattern` is left out or restricted to a subset both read the same way. `oneOf` has no clean jsonpath form and is left out.
- Anthropic's structured output rejects numeric and length bounds, so the Pipeline strips them from the request and checks them on the reply. The Store enforces them on every write.

## Amendment: what the adapters change in a Kind's schema (#159)

"The same document" above means the same profile of JSON Schema. The Pipeline's two HTTP adapters, Anthropic and OpenAI, send a changed copy of a Kind's schema. The changes are made in `crates/gnomon/src/model/schema.rs`. A model callback, which is a chat model the caller supplies as a function, is sent the schema as it stands.

Both adapters make these changes:

- A keyword beside an `anyOf`, except `description`, is merged into each schema of that `anyOf`. `properties`, `required` and `items` are combined. For any other keyword, the schema inside keeps its own value.
- This is done because Anthropic refuses `type` or `properties` beside an `anyOf`. It is also done because an object that names some properties beside the `anyOf` and others inside it could hold neither set once it is closed.
- The copies add at most 256 KiB to a schema in all. An `anyOf` that would pass that is left as it is. The schemas inside it also get none of the other changes below.
- Every schema for objects gets `additionalProperties: false`, because the code records that both vendors refuse an open object.

The Anthropic adapter also removes `minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum`, `minLength`, `maxLength`, `minItems` and `maxItems`. The Consequences above name the numeric and length bounds. The bounds on an array's length go too. The OpenAI adapter keeps all of them.

The OpenAI adapter asks for strict mode, and also makes these changes:

- Every property is required, and a `required` entry that names no property is dropped. An optional property becomes an `anyOf` of its schema and `{"type": "null"}`.
- A schema with an `anyOf` at its root is sent as the one property, `reply`, of an object that requires it, because OpenAI's root must be an object.
- The adapter reads the model's reply back into the shape of the original schema. It takes the reply out of that object. It leaves out each optional property that is null, because to the Store a null would end the property. It also leaves out a null on an optional property whose own schema allows null, because strict mode cannot tell the two apart.

The Pipeline checks each reply it accepts against the original schema, not the copy that was sent. `Models::call` in `crates/gnomon/src/model/call.rs` gives `request.schema` to `read`, which calls `schema::check`. It does so for the first reply and for the second one, which the model writes after the Pipeline tells it what the first broke. Which client answered makes no difference. The check goes beyond the original schema in two ways:

- It closes the top level of the original schema, and of each schema of an `anyOf` there, where `properties` is named. The Store refuses a property the Kind does not have, and a Kind cannot close itself.
- It refuses a value that fits one schema of an `anyOf` only because that schema is open, when the value was written for another and breaks a bound there. An adapter may have sent that bound or left it out.
