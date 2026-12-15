---
status: accepted
---

# The Store sets statement, idle and connection-check timeouts in each transaction

Every transaction the Store opens sets three limits on itself with transaction-local settings, in the same round trip as its isolation level and its role (ADR-0026): a statement timeout of 30 seconds, an idle-in-transaction timeout of 60 seconds and a connection check interval of 5 seconds. A fourth limit, the long statement timeout, replaces the statement timeout in the four Erasure calls and has no limit by default. Each comes from `[pool]` and has a `ConnectOptions` setter. A value of 0 hands the first three back to the login role, which then applies its own setting.

We chose this because ADR-0024 left the timeouts to the operator, on the login role, and nothing set them by default. A statement that nobody bounded kept running after the stage that sent it was dropped, because PostgreSQL notices a closed client only when it next writes to it. It held the Node locks it had taken until it ended by itself. A consumer that held a Store transaction across a model call pinned a pool connection with no cap. A library that takes these risks on should bound them by default, and let an operator change the bound in one place.

## What the Store sets

- `statement_timeout` is 30 seconds. A statement that runs longer is cancelled and the transaction saves nothing.
- `idle_in_transaction_session_timeout` is 60 seconds. PostgreSQL ends the session of a transaction that sits idle longer between two statements.
- `client_connection_check_interval` is 5 seconds. While a statement runs, the server checks that often that the client is still connected, so a statement that a dropped call left behind ends within seconds and releases its locks.
- `long_statement_timeout` is 0, which is no limit. `erase_episode`, `erase_node`, `erase_edge` and `erase_scope` switch to it before they call their function and put the ordinary limit back when they end, so a later call in the same `Transaction` runs under the ordinary limit again. An Erasure holds one lock per Node and Edge it touches, and a large one takes many seconds.
- The settings are local to the transaction, so they hold under a transaction-mode pooler such as PgBouncer or Supavisor, and the Store's values take precedence over the login role's own `statement_timeout`, `idle_in_transaction_session_timeout` and `client_connection_check_interval`. A role's settings apply at login, not at `set role`, so until now only the login role's settings applied, and often there were none.
- A value of 0 sets nothing for the first three, so the login role's setting applies. The long statement timeout is the exception: 0 sends `statement_timeout = 0`, which overrides a limit on the login role, because the Erasure must have no limit when the operator has set none.
- PostgreSQL counts each limit in a 32-bit number of milliseconds, about 24.8 days. The setters hold a longer value as that longest value, so the Store compares elapsed time with the limit the server holds.
- The `[pool]` keys are `statement_timeout`, `idle_in_transaction_timeout`, `connection_check_interval` and `long_statement_timeout`, in seconds, as the section's other keys are. The server and both bindings read them through `PoolConfig::options`.
- `maintain` does not use the long timeout. The spec planned for it to, and #376 measured its longest statement on a Scope of 50,000 Nodes and 50,000 Edges at 0.78 seconds, the read the Community detector starts from, and no write took 0.1 seconds. That is far inside 30 seconds, so `maintain` runs under the ordinary limit and no second call needed a key. The docs give the numbers and say to raise `statement_timeout` in the process that runs `maintain` for a Scope hundreds of times larger. The statement timeout does not bound a `maintain` run, which is thousands of short statements.

## What a caller sees

- A statement that reaches its limit fails as `Error::Timeout`, and the error names which limit it was, the statement timeout or the idle timeout. The server and the bindings report it under the code `database`, with the limit in the private detail, because ADR-0032 maps SQLSTATEs to errors and the Surfaces' codes stay as they were. A statement timeout is not one to run again, and an idle timeout is.
- PostgreSQL gives a cancel request and a statement timeout the same SQLSTATE, `57014`. Rust maps codes and never names (ADR-0032), so the message cannot tell them apart. The Store compares the time the statement took with the statement timeout in force: a `57014` that comes sooner is a cancel request and stays `Error::Database`. With no limit in force, because the long timeout is 0, every `57014` is a cancel request.
- PostgreSQL ends an idle session without a message the client can match, so the next statement sees a closed connection. The Store names the idle limit when the transaction had been idle at least that long by its own clock. Otherwise the error is a lost connection, as it is when the idle timeout is 0 and the login role's own timeout ends the session.
- PostgreSQL stops the statement clock when COMMIT arrives. The work it does at COMMIT, such as gnomon's deferred checks, has no statement timeout.

## The connection check

The connection check works only where the server can watch the client's socket: Linux, macOS, illumos and the BSDs. PostgreSQL 17 refuses a non-zero value on a system that cannot, such as Windows, so every Store call fails there until `connection_check_interval` is 0. Spec #282 guessed that such a server accepts the setting and does nothing, and #297 read the source and found that it does not. The human decided to keep the default of 5 seconds, so the docs tell an operator of a server on another system to set it to 0. The setting exists from PostgreSQL 14, below the floor of 17, and any role may set it.

## The Scope lock timeout

The Scope lock timeout (#303) is `[pipeline] scope_lock_timeout_seconds`, 5 seconds by default and at least 1. A Scope lock wait is a statement, so the statement timeout would cut a longer wait off before its own limit fired and the wait would fail as a timeout instead of a conflict. Configuration therefore refuses a value at or above a non-zero `[pool] statement_timeout`, with an error that names both keys. With the statement timeout at 0, any value is accepted. 0 is refused for the Scope lock timeout itself, because `lock_scope` turns a wait of 0 into 1 ms, not into PostgreSQL's wait forever, and that is not what an operator who writes 0 expects.

## Considered options

- Timeouts left to the operator, with guidance in the README and the consumer guide. This was ADR-0024 as it stood. It sets nothing for the operator who reads no guidance.
- Connection-level settings in the startup packet. A transaction-mode pooler drops them, so they would not hold on every call.
- One key for each long call. Erasure's four calls and `maintain` would each have their own, and an operator would have to tune five numbers. One long timeout is enough, and #376's measurement showed that `maintain` needs none.
- A new error code on the Surfaces for a timeout. #297 kept `database`, so nothing changed in the server or the bindings, and `private_detail` names the limit.

## Consequences

- A server that upgrades gets the three ordinary limits at once. An Erasure that runs longer than 30 seconds is not cut off, because it runs under the long timeout, and an operator who relied on a login role's longer `statement_timeout` for other calls sets it in `[pool]` instead, since the Store's value overrides the role's.
- A consumer's own `Transaction` runs under the same limits, so holding one idle for over 60 seconds fails visibly and does not pin a pool connection.
- The test harness keeps its own 60-second `statement_timeout` on the login role, so a looping statement still fails inside nextest's time limit. A test shows that the Store's local values win over it and that the role's value stays in force for a plain login session.
- The begin batch carries up to three more `set local` statements, in the same round trip. No test asserts their order.
- The HTTP hardening work (ADR-0030) bounds the inbound request. This work bounds the database and the model calls behind it. A request deadline can still end a call whose statement runs on, and the connection check is what ends that statement.
