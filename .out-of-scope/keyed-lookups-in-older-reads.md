# Rewriting older reads to the keyed lookup rule

gnomon will not rewrite its existing plain joins and bare function calls only to match the keyed lookup rule of `CODING_STANDARDS.md` or the sub-select rule that policies follow.

## Why this is out of scope

No slow plan has been seen for any of these reads. A rewrite changes SQL in several migration files and needs a plan test for each read, and it must return the same rows in the same order. That is a large change to Store reads with no failure to fix.

The rule still applies to a new read, and to an existing one that a change rewrites. After the first tagged release a slow read can be fixed by a new migration file (ADR-0006).

## When to reconsider

- A measurement shows one of these reads missing a budget, or its plan changing with the data or after `analyze`.
- A ticket rewrites one of these reads for another reason.

## Prior requests

- #129: "The word count reads of the full-text functions have no offset 0 and no plan test"
- #130: "gnomon.search joins its candidates to edge and community_member by plain joins"
- #136: "Reads in resolve_full_text and search_texts do not follow the keyed lookup rule"
- #118: "Store functions call allowed_scopes() and tenant_id() bare in their own queries"
