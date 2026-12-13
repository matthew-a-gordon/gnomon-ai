---
status: accepted
---

# gnomon's SQLSTATEs are in class 9G, the SQL raises a code for every failure Rust tells apart, and Rust maps codes and never names

gnomon's own SQLSTATEs are in class `9G`. The letter after the class names the area, as it did in the old class `GN`: `9GK01` an invalid Kind, `9GK02` a Kind conflict, `9GW01` an invalid write, `9GT01` a Tenant required, `9GT02` a Tenant mismatch, `9GS01` a stage claim lost, `9GI01` READ COMMITTED required (ADR-0026), and `9GU01` usage counts refused. The `pub const` names in the core crate (`INVALID_KIND` and the rest) kept their names and changed their values, and `USAGE_REJECTED` is new. The SQL raises a code for every failure the Rust code needs to tell apart, so `Error::from_statement` and the Pipeline read the SQLSTATE alone, and never a constraint, table or schema name. Where the failure is a standard one that the Store already handles, the SQL raises the standard code: a foreign key to a full vector that fails because another transaction deleted or took the vector is caught in the statement and raised again as the serialization failure `40001`. We chose this because the class `GN` falls in the range the SQL standard reserves for itself (classes beginning A to H), and because the Store recognised two failures by name: a full vector's foreign key by its constraint name, and a refused usage record by a check violation on the table `gnomon.stage_usage`. Renaming either would have turned a retryable conflict into a hard error, or broken the Pipeline's fallback of writing a stage record without its counts, with no test failing. The class could change for free only before the first `v*` tag (ADR-0029), so it changed in the migration files 0001 to 0005 themselves.

## The class

The standard defines the classes whose first character is a digit from 0 to 4 or a letter from A to H, and leaves those that begin with 5 to 9 or I to Z to implementations. PostgreSQL's own implementation classes are `53` to `58`, `72`, `P0` and `XX`, so no class beginning with 9 clashes with the standard or with PostgreSQL. `9G` keeps the G of gnomon.

## Full-vector foreign keys

Each statement that can fail on the foreign key from a search text or a name row to a full vector runs in a block of its own, `begin ... exception when foreign_key_violation`, that raises `40001` with a message that names the vector:

- the insert of search texts in `gnomon.index_search_text` and of name rows in `gnomon.index_node_names`, which became PL/pgSQL to hold the block;
- the updates in `gnomon.store_embedding` that give rows their bits: the `derive_bits` trigger fills `q`, the generated `embedded_hash` becomes non-null, and the key is checked;
- the deletes of a full vector in `gnomon.delete_unused_embeddings` and in the commit check of `gnomon.maintain_search_index`.

The deletes and the updates know the vector they touch, and their messages name its hash and Scope. An insert writes many rows in one statement, and the key's failure does not say which, because PostgreSQL leaves the key's values out of the detail for a role that cannot read every column. So the message names each text of the call that has no full vector stored now, and the deleted one is among them. The inserts' other foreign keys, to their sources, do not fail there: a source is the transaction's own row, or a Version whose Sentence row the transaction holds. The commit check's delete has no test that makes it fail: no schedule was found in which another transaction takes the vector while that commit finds it unused, since the rows the check looks after are the transaction's own. It is wrapped all the same, because the rule is every statement that can fail on the keys.

`Error::from_statement` already maps `40001` to `Error::Conflict`, so the constant `FULL_VECTOR_KEYS` and its check of the constraint name are gone. A raw SQL caller's retry loop, which knows `40001`, now runs such a transaction again too.

## Usage rejection

`gnomon.add_stage_usage` checks its arguments by the rules of the table's checks before it inserts: a stage name and a model name of the table's shapes, counts that are present and zero or more, and a cost that is absent or zero or more. One that fails raises `9GU01` and adds nothing. The message names the argument and never its value. The table's checks stay, behind the function's. `Error::is_usage_rejection` matches `9GU01` alone.

A Store call gets `9GU01` as `Error::Database`, and `Error::sqlstate()` returns it. Spec #278 asked for `Error::InvalidWrite`, but that variant holds only a message, so the Pipeline could not tell a refused count from any other refused write after the mapping. Before this, a refused count already reached callers as `Error::Database`, from the check violation. `Error::InvalidWrite` keeps its message alone, because a SQLSTATE field would change a public variant's shape for the sake of one caller inside the crate. The human confirmed this mapping on 2026-12-12. `READ_COMMITTED_REQUIRED` also maps to `Error::Database`, on purpose (ADR-0026). The mapping of each `9G` code is one function, so the drift test below can check that each has a branch. The two passed through as `Error::Database` share one.

## The drift test

A unit test over the migration text compiled into the crate, with no database, collects every `errcode = '...'` literal. Each is in class `9G` or on a list of standard codes, and each `9G` code has a `pub const` and a branch of the mapping. Each `pub const` SQLSTATE of the crate root is raised by some file. The list of standard codes holds those the SQL raises by hand today: `40001` (`serialization_failure`), `42501` (`insufficient_privilege`) and `22023` (`invalid_parameter_value`). The SQL names them by condition name, so the test accepts a name or a code. Adding a standard code to the list is a decision for review, as adding a `9G` code is.

## The driver error

`Error::Forbidden`, `Error::Conflict` and `Error::Database` carry an opaque gnomon `DatabaseError`, not a `tokio_postgres::Error`, so a driver upgrade is not a breaking change for gnomon's consumers. It offers `code()` and `message()` as strings, displays as the driver's error does, so the three variants print what they printed, and returns the driver's error from `source()`. `Error::sqlstate()` returns `Option<&str>`. `Error` has no `From<tokio_postgres::Error>`, which would be public and tie a consumer to the driver's version all the same, so the crate converts with a private function. A dependent crate's test that needs a `DatabaseError` and has no database turns on the `test-util` feature and calls `DatabaseError::unknown_setting`, which names no driver type either. No release build turns the feature on.

## Non-exhaustive types

Every public enum of the core crate, and every public struct the Store or the Pipeline returns, is `#[non_exhaustive]`, so a variant or a field can be added in a minor release. Input structs a consumer builds are not marked: #280 decides builders for them before 0.1. The core crate denies clippy's `exhaustive_enums` and `exhaustive_structs`, so a new public type cannot go unmarked, and each input struct carries an `#[expect]` whose `reason` says who builds it.

- A struct a consumer builds is an input type even if a call returns it too: `ValidTime`, `StageError`, `StageUsage`, `DerivedCitation`, and each ID, which a consumer makes from a UUID it holds.
- An enum a consumer builds, such as `StageWrite` or `StageOutcome`, is marked like any other, since the attribute does not stop a variant being built.
- A variant's own fields are not marked, so a field added to a struct variant, such as `Error::Unavailable`, is still a breaking change.

Outside the core, a match on one of these enums needs a wildcard arm, so a new `ErrorCode` no longer fails to compile the server or the Python binding. Their tests walk `ErrorCode::ALL` instead, and a test in the core holds `ALL` to every code of the type.

## Considered options

- Keeping `GN`. It sits in the range the standard reserves, and a future standard class `GN` would collide with it.
- A letter class such as `NM`. Letters I to Z are left to implementations too, but PostgreSQL and its extensions use letter classes of their own, and a digit-led class from 9 is clear of both.
- A gnomon conflict code in place of `40001`. The Store would still map it to `Error::Conflict`, but every raw caller's retry loop would have to learn it, and it would say nothing more than `40001` does.
- Pinning the constraint names with a test. A test can stop a rename in this repository, but not an operator's or a consumer's migration, and it leaves the Rust reading names.
- Re-exporting `tokio_postgres`. Consumers would depend on the driver's version through gnomon, so a driver upgrade would still break them.
- Folding undecodable rows into `Error::Database`. `Error::UnexpectedRow` names the function and the column, and a `Database` error with no SQLSTATE would hide that.
- Marking input structs `#[non_exhaustive]` now. Consumers could no longer build them with struct literals, before #280 settles builders.

## Consequences

- No migration file raises a `GN` code. The README names the codes, and ADR-0026 names the class.
- Each wrapped statement starts a subtransaction where it runs: once for each call that indexes search texts, once for each that indexes name rows, once for each `store_embedding`, and once for each full vector a call or a commit deletes. The write latency of the performance suite's patch case and long-text writes moved by 7% or less (Cost, below).
- A raw caller that matched `23503` for a full vector's key gets `40001` instead, and one that matched a check violation on `gnomon.stage_usage` gets `9GU01` first.
- A row the Store cannot read, with a column of another type, a null where none belongs or a name outside an enum's values, is `Error::UnexpectedRow`. A function that returns a column fewer reaches the caller as `Error::Database` with SQLSTATE `42703` instead, because the Store names each column it selects, so Postgres refuses the statement before any row reaches a decoder. The human confirmed this on 2026-12-12.
- `crates/gnomon/tests/vector_search.rs` renames both keys in its own database and gets `Error::Conflict` from each statement but the commit check's delete. `crates/gnomon/tests/pool.rs` shows that a `23503` naming a full vector's key is `Error::Database`.

## Cost

The timed set of #292 ran the `patch` and `writes` stages of `scripts/perf.sh` on 2026-12-12. The before run was the integration base `c8ea529`, and the after run `a9cae11`. They ran back to back on one quiet host, with fsync off as the script sets it. `scripts/perf-compare.py` reports no findings. The after run of the patch case on the Supabase image was flagged for I/O pressure, which peaked at 14.0, and the run counts.

The p95 of each write, in milliseconds, before and after:

| Case | pgvector | Supabase |
| --- | --- | --- |
| Long text: create | 18.3 to 17.9 | 20.7 to 20.9 |
| Long text: patch | 18.7 to 18.3 | 20.8 to 21.2 |
| Long text: transaction of 25 creates | 390.9 to 400.3 | 437.0 to 466.2 |
| Patch, bounded, on 10 Contributions, large Store | 10.6 to 9.3 | 10.4 to 11.0 |
| Patch, bounded, on 100 Contributions, large Store | 11.3 to 11.3 | 12.4 to 12.3 |
| Patch, bounded, on 500 Contributions, large Store | 25.7 to 25.9 | 28.7 to 28.0 |
| Patch, open-ended, on 500 Contributions, large Store | 79.0 to 78.2 | 83.8 to 82.9 |
| Patch rewriting 200 Versions, large Store | 191.5 to 198.8 | 228.2 to 227.0 |

Every change is within 7%. The largest is the transaction of 25 creates on Supabase, +7%, which runs the most wrapped statements: one search text block for each create. The small Store's p95s moved by about as much. One p50 moved more: the bounded patch on 100 Contributions in the large Store on Supabase, 5.4 to 6.9 ms (+29%), in the run with I/O pressure. Its p95 fell 1%, and its ratio to the small Store, 1.22, is under the budget of 1.5.
