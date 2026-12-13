# The Store API and its connections

- `crates/gnomon/tests/store_api.rs` is seam 1: the Rust core's Store API against real Postgres.
  `Store::connect` opens no connection, which a recording proxy shows, and a Store whose server
  cannot be reached connects and fails its first call with `Error::Unavailable`. `Store::check`
  refuses a database with no gnomon schema, a newer or half-applied chain and an embedding dimension
  pgvector cannot store. A refused check ends its transaction once, by ROLLBACK or by COMMIT, and
  sends nothing after it, whether `Store::check` or a call ran it, and is not run again. A check the
  server refuses for want of a privilege is `Error::Forbidden`, not a missing schema. A connection
  the check finds dead is replaced once, and the check runs on the new one. A failed check is not
  remembered: once the ledger is put right, the next call passes it. Two tests record the wire through a proxy: every call sends only unnamed
  statements, inside one transaction that opens with
  `begin isolation level read committed; set local role ...` in one simple query and sets its
  claims locally, and a batch As-of read of fifty Nodes sends exactly what a read of
  one Node sends, it and a traversal each one Store function call in one transaction.
- `crates/gnomon/tests/times.rs` is seam 1 for the times of the public API (ADR-0001). A time with
  digits below the microsecond is stored truncated toward 2000-01-01. A write and a read are each
  checked against the server's own count of microseconds, up to the last one a `Timestamp` holds.
  `tokio-postgres` converts the `Timestamp` itself (its `with-jiff-1` feature), and one test binds a
  `Timestamp` as a parameter in a caller's own SQL and reads one back from a column. A time outside
  the range of a `jiff::Timestamp`, written from SQL, fails each call that reads it with an error
  and no panic, and a failed read leaves its transaction unable to commit. A retry delay that ends
  past that range is refused and saves nothing.
- `crates/gnomon/tests/unexpected_rows.rs` is seam 1 for rows the Store cannot read (#295, spec
  #278). Each test replaces a read function in its own database with a copy whose result no longer
  matches this build, as an operator might by hand, and the Store call fails with
  `Error::UnexpectedRow` naming the function and the column. A Node Version column of another type,
  or a null where the column holds none, or an unknown merge rule, fails `read_node`. An unknown
  merge rule, of the Edge Version or of the neighbour's Node Version, fails `traverse`. A null
  content fails `read_episode`, an unknown kind of Kind `read_kind`, a content of another type
  `read_summaries`, an unknown stage status `stage_records`, an unknown gap kind `list_gaps`, an
  unknown result kind `search`, and no row at all `count_due`. A ledger version of another type,
  or an embedding dimension that is null, fails the schema check, and a `gnomon.call_tenant` that
  returns null fails every call as it starts. None of these panics, runs again or carries a
  SQLSTATE. A copy that returns a column fewer fails in Postgres instead, with SQLSTATE 42703
  naming the column, because the Store names each column it selects. The unit tests in each module
  of `src/transaction` cover its decoders through a `FakeRow`, with no database: a well-formed row,
  a row at an offset (the neighbour's Node Version in a traversal row among them), a row one column
  short, a column of the wrong type, a null where none belongs, nulls where the columns allow them,
  an unknown name of an enum or a precision, a negative count, and values that are not a JSON
  object.
- `crates/gnomon/tests/connect.rs` is seam 1 for connecting: TLS with certificate verification by
  default, no fallback to plain text when the server refuses TLS, `sslmode=disable` refused,
  `sslmode=verify-full` accepted with the default verification and refused with verification off,
  and verification or TLS off only through an explicit setting. `Store::connect` opens no
  connection, so each test that needs one runs `Store::check` after it, through
  `support::connect_and_check`. A TLS-terminating proxy in `crates/gnomon/tests/support/tls.rs`
  stands in front of the test server with a certificate from a CA each test makes, because the test
  images run without TLS.
- `crates/gnomon/tests/pool.rs` is seam 1 for the connection pool and the public transaction (#82,
  ADR-0016). Calls run at once: while a transaction holds a Node's lock and a single call waits on
  it, a write to another Node and a read on other connections finish. A connection the server closed
  between two calls is replaced, and the second call succeeds. A connection the recording proxy cuts
  unseen fails when the next call sends its BEGIN; the Store closes it, starts the transaction once
  more on a new connection, and sends there exactly what a call sends, with no query to test the
  connection and no second schema check. With every connection held, a call fails with
  `Error::Unavailable` after the wait timeout. A transaction saves nothing when it is dropped or
  rolled back, saves everything at once when it commits, and fails its commit with
  `Error::RolledBack` after a call in it fails, `Error::Forbidden` from a read-only Scope and a
  Tenant mismatch among them. A deadlock between two transactions fails one with `Error::Conflict`,
  which says it can be run again. With `gnomon.tenant_id()` replaced by one that raises the SQLSTATE
  the claims name, a connection exception (class 08) or a shutdown (57P01 to 57P03) is a lost
  connection, a refused privilege `Error::Forbidden` and a serialization failure `Error::Conflict`,
  each with Postgres's message, and any other error the call's own `Error::Database`, a foreign key
  failure that names a full vector's key among them: the Store reads the SQLSTATE alone
  (ADR-0032). A connection the proxy cuts when COMMIT is sent fails with an
  unknown outcome. A call cancelled inside a transaction while it waits on a lock leaves the
  transaction to end, by commit or rollback, without waiting for the statement the server still
  runs. Last, calls are cancelled once the client has sent their first message, their second, and so
  on to 24: as a single call, while a transaction starts, and inside a transaction, which then
  cannot commit. Each is followed by another caller's call on the same pool of one connection. On
  every connection the proxy saw, each transaction ends before the next begins. On a pool of one
  connection, a transaction rolled back after calls that succeeded sends ROLLBACK and its connection
  serves the next call, while one rolled back after a failed call sends nothing more and its
  connection is closed. A transaction refused for a Tenant its caller's claims do not bind sends
  ROLLBACK and its connection serves the next call too. A transaction's `Debug` shows its Tenant,
  and changes once a call in it fails.
- `crates/gnomon/tests/read_committed.rs` covers ADR-0026 (#132). With the test database's
  `default_transaction_isolation` set to `repeatable read`, and again to `serializable`, single
  calls and a `Transaction` write and commit, and the recorded wire shows every transaction opening
  at READ COMMITTED. Raw SQL calls each function a caller can execute that writes or erases, listed
  from the catalog as every definer function but the search index trigger, at REPEATABLE READ and
  at SERIALIZABLE. Each fails with `9GI01`, and every row of every gnomon table and every gnomon
  sequence is unchanged. At READ UNCOMMITTED and READ COMMITTED none fails with `9GI01`. Every
  function the caller roles execute as the invoker succeeds at both higher levels. The calls pass a
  value of each argument's type, so a new write function is called with no test code of its own,
  and a new argument type fails the test until it has a value.
- `crates/gnomon/tests/concurrency.rs` runs 24 Stores at once, as users and workers. They are on 12
  Tenants, two callers to a Tenant, each with its own Scope. Six raw login-role connections run
  beside them as bystanders. Each caller checks that it reads its own Episodes and not its sibling's
  in the other Scope. It also checks that a call naming another caller's Tenant fails. Each
  bystander checks that its transactions see no claims and no role but the login role's. On a server
  reached directly, the test shows Tenant isolation under concurrency. In lane 4, 30 clients share a
  pool of 20 server connections. There the test also shows that no role or claims outlive the call
  that set them. The conformance suite's isolation runs check the same on every other surface; see
  [Lane 4: the poolers](lane-4.md).
