---
status: accepted
---

# Every Store write runs at READ COMMITTED, and the write functions refuse a higher level

The Store opens every transaction, a single call's and a caller's `Transaction` alike, with `begin isolation level read committed; set local role <role>`, one simple query and one round trip, whatever the server's, database's, role's or connection's default. Every function a caller can execute that writes or erases calls `gnomon.require_read_committed()` before anything else. These are the definer functions of ADR-0009 but the search index trigger: the write functions, Kind registration, the merge-rule setter and the four Erasures. At REPEATABLE READ or SERIALIZABLE it raises SQLSTATE `9GI01`, so the call fails having changed nothing, whoever opened the transaction and however. READ UNCOMMITTED is let through, because PostgreSQL runs it as READ COMMITTED. The read functions do not call it and run at any level. We chose this because the Store takes locks and then reads what the transaction that held each lock committed: the Node locks of ADR-0007, the full-vector locks of ADR-0010 and the second look after them, the merges, the merge-rule setter, Summaries, Communities, Sentences, Retract Episode and the Erasures. At READ COMMITTED each statement takes a new snapshot and sees that commit. At a higher level every statement reads with the snapshot of the transaction's first one and can miss it.

## The SQLSTATE

`9GI01` is in gnomon's own class, `9G`, beside `9GK01`, `9GK02`, `9GW01`, `9GT01`, `9GT02`, `9GS01` and `9GU01`, and `gnomon::READ_COMMITTED_REQUIRED` names it. The class was `GN` until ADR-0032 moved every code to `9G`, a class the SQL standard leaves to implementations, and kept the letter after the class. It is not 40001 or 40P01, which the Store treats as a conflict and runs again, and which a caller's own retry loop is likely to treat as transient. A transaction run again at the same level fails again, so a retry only repeats the failure. It is not a standard class 25 or 0A code either, because PostgreSQL raises those for other causes and a caller could not tell them apart. The Store opens every transaction at READ COMMITTED, so its callers never meet this SQLSTATE. If one did, it would arrive as `Error::Database`.

## Who runs a transaction again after a conflict

PostgreSQL ends a serialization failure (40001) or a deadlock (40P01) by rolling one transaction back in full. The Store treats these as a conflict. A foreign key to a full vector that fails because another transaction deleted or took the vector arrives as 40001 too, since the statement catches the failure and raises 40001 in its place (ADR-0010, ADR-0032). Who runs the transaction again depends on who opened it:

- A single Store call: the Store, up to 8 times (`CONFLICT_RETRIES`), and then it returns `Error::Conflict`.
- A caller-held `Transaction`: the caller. Its call returns `Error::Conflict`, and the caller runs the whole transaction again.
- Raw SQL: the caller, on the Postgres error.

## Considered options

- Rely on the default. PostgreSQL's is READ COMMITTED, but a server, a database, a role, a connection string's options or a pooler can set `default_transaction_isolation` to another.
- Send `set transaction isolation level read committed` after `begin`. It works, but `begin isolation level read committed` does the same in the statement the Store already sends.
- Set the level inside each write function. PostgreSQL refuses it once the transaction has run a query, and a call is always after one.
- Make every write correct at REPEATABLE READ or SERIALIZABLE. Each lock-then-read would need to be redone and shown to hold, and SERIALIZABLE adds serialization failures to writes that overlap without conflicting. No consumer has asked for either.
- Refuse with 40001. The Store would run the call 8 more times for nothing, and a caller's retry loop might never end.
- Refuse with a standard code such as 25000 or 0A000. A caller could not tell this refusal from other causes of the same code.
- Check the level in the internal functions the write functions call. The entry points are what a caller executes, and the catalog lists them: every definer function that is not a trigger. A test checks each one, so a new write function fails it until it calls the check.
- Refuse READ UNCOMMITTED too. PostgreSQL runs it as READ COMMITTED, so nothing would be gained.

## Consequences

- A caller of raw SQL must open a writing transaction at READ COMMITTED, or at READ UNCOMMITTED. The README says so.
- Every write and Erasure makes one more function call, which reads one setting and sends nothing. The Store sends no extra statement.
- A new function that writes or erases must call `gnomon.require_read_committed()` first. `read_committed.rs` lists the definer functions from the catalog and calls each at both higher levels, so one that does not fails the test.
- `gnomon.switch_to_multi_tenant()` writes, but it is the operator's, not a caller's, and does not call the check.
- ADR-0010 said, by reading and not by a test, that a transaction at REPEATABLE READ could leave a full vector that came from an erased value. A test with the check and the explicit level both removed ran two overlapping deletions of a vector's last two uses under a default of REPEATABLE READ. The case failed with a serialization failure on the search counts before it reached the second look, so that run did not show a vector left behind. The suite now runs the same case under each higher default with the Store as built, and no vector is left.
- This changes no lock and removes no deadlock (#131).
