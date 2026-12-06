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

"The same document" above means the same profile of JSON Schema. The Pipeline's two HTTP adapters, Anthropic and OpenAI, send a changed copy of the schema, built in `crates/gnomon/src/model/schema.rs`. A model callback is sent the schema as it stands.

Both adapters make these changes:

- A keyword beside an `anyOf`, except `description`, moves into each schema of that `anyOf`. Anthropic refuses `type` or `properties` beside one, and once objects are closed, an object that names some properties beside the `anyOf` and others inside it could hold neither set. A copy stops at 256 KiB. An `anyOf` that would pass that stays as it is, and no object inside it is closed.
- Every object, meaning one with `type` object or with `properties`, gets `additionalProperties: false`, because both vendors refuse an open object.

The Anthropic adapter also removes `minimum`, `maximum`, `exclusiveMinimum`, `exclusiveMaximum`, `minLength`, `maxLength`, `minItems` and `maxItems`. This is the removal the Consequences above name, and it includes the bounds on an array's length. The OpenAI adapter keeps them.

The OpenAI adapter, which asks for strict mode, also makes these changes:

- Every property is required. An optional property becomes an `anyOf` of its schema and `{"type": "null"}`.
- A schema with an `anyOf` at its root is sent as the one property, `reply`, of an object that requires it, because OpenAI's root must be an object. The adapter takes the reply out of that object, and leaves out each optional property that is null, because to the Store a null would end the property.

The reply is always checked against the original schema, whichever adapter or callback answered. The Pipeline passes the schema it was given, not the copy that was sent, to `schema::check` on the first reply and again on the repaired one. The check closes the top level of the original schema where it, or a schema of its root `anyOf`, has `properties`, because the Store refuses a property the Kind does not have and a Kind cannot close itself. The Store still enforces every rule on every write.
