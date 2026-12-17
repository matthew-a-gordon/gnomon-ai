# Rewriting older reads to the keyed lookup rule

gnomon will not rewrite its existing plain joins and bare function calls only to match the keyed lookup rule of `CODING_STANDARDS.md` or the sub-select rule that policies follow.

## Why this is out of scope

No slow plan has been seen for any of these reads. A rewrite changes SQL in several migration files and needs a plan test for each read, and it must return the same rows in the same order. That is a large change to Store reads with no failure to fix.

Resolution's two reads of the count tables are no longer in this scope. They read `gnomon.search_count_delta` with no `written_in` while Search's equivalent reads did, so each Resolution scanned the whole table. #561 keyed them as Search's are, by `written_in` for the changes and by token for the counts, and two plan tests in `crates/gnomon/tests/full_text_search.rs` cover them.

The rule still applies to a new read, and to an existing one that a change rewrites. After the first tagged release a slow read can be fixed by a new migration file (ADR-0006).

## When to reconsider

- A measurement shows one of these reads missing a budget, or its plan changing with the data or after `analyze`.
- A ticket rewrites one of these reads for another reason.

## Prior requests

- #129: "The word count reads of the full-text functions have no offset 0 and no plan test". Done for Resolution's count reads in #561 (a plan test, and `written_in` on the changes). The `offset 0` it asks for on the subquery that sums the counts of a word is not added: the subquery is an aggregate, and both plan tests pass with nested loops off without it.
- #130: "gnomon.search joins its candidates to edge and community_member by plain joins"
- #136: "Reads in resolve_full_text and search_texts do not follow the keyed lookup rule". Done for Resolution's count reads in #561, as for #129. The reads of `gnomon.search_texts` stay out of scope.
- #118: "Store functions call allowed_scopes() and tenant_id() bare in their own queries"
