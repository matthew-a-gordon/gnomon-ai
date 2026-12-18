# Using gnomon from an application

This guide helps you pick the way your application reaches gnomon and use it safely. It assumes the schema is installed (see "Installing the schema" in the [README](../README.md#installing-the-schema)) and uses the words of the [glossary](../GLOSSARY.md): Tenant, Scope, Episode, Version and so on.

## The interfaces

gnomon is one Rust library with five ways in.

| Interface | Runs | Who verifies the caller's token | What it exposes |
|---|---|---|---|
| Rust crate `gnomon` | in your process | your application | the whole Store API and the Pipeline API |
| Python package `gnomon-ai` | in your process | your application | the Pipeline calls, with the Store calls beside them |
| npm package `gnomon-ai` | in your process | your application | the same calls as the Python package |
| HTTP API (`gnomon serve`) | in its own process | the server | the same calls as the bindings, one `POST /v1/<operation>` route each |
| MCP (`gnomon serve` or `gnomon mcp`) | in its own process | the server | a subset of tools for a model: `context`, `search`, `get_as_of`, `traverse`, `citations`, `add_episode`, `retract_episode`, and `erase_episode` when `mcp.erasure` is on |

The bindings and the HTTP API share one list of operations, one set of request and response bodies, and one set of stable error codes, so a request that works on one works on the others.

- The Pipeline calls are the entry point: `add_episode`, `maintain`, `context`, and, for the queue, `run_queue` and `count_due`.
- The Store calls sit beside them: `get_as_of`, `traverse`, `search`, `citations`, `list_node_episodes`, `retract_episode`, the Erasure calls (`erase_episode`, `erase_node`, `erase_edge`, `erase_scope`), Kind registration (`register_kind`, `read_kind`), and `kind_schemas`, which gives one flattened JSON Schema per Kind for generating your own types.

Neither the bindings nor the HTTP API expose the Store's direct writes, such as `create_node`, `write_edge` or `correct_node`, or `set_merge_rule`. Every Node and Edge they write comes from an Episode through the Pipeline. A deployment that needs the direct writes or merge rules uses the Rust crate.

Beyond the calls, the bindings and the server differ in what they trust and what they bound:

- A binding runs each call with the claims you give it and checks no token. The server verifies a bearer token against the issuers in its configuration before any call.
- A binding's worker caller (`as_worker` in Python, `asWorker` in Node) needs no token. The server's queue routes, `run_queue` and `count_due`, accept only a worker token from a worker issuer (`gnomon token mint-worker`), and refuse a user token. A worker issuer lists its public keys in `public_keys`, each under a `kid`. To rotate a key, list the new one beside the old, mint with `--kid <new>`, and remove the old one once the last token it signed has expired, at most an hour later.
- The server's MCP endpoint takes a token whose `aud` is its issuer's `mcp_audience`. MCP clients ask for a token for the URL in `mcp.resource`, so when it is set, the server refuses to start unless each user issuer's `mcp_audience` is that URL.
- The server bounds its own work. A binding has none of these bounds, so your application sets its own limits.
  - It can cap one Tenant's `add_episode` and `maintain` calls in flight, with `limits.tenant_calls`, which is unset by default. It refuses a call over the cap at once with 429, `rate_limited` and `Retry-After: 1`, as a tool error on MCP. The Python client raises `RateLimitedError`. Stages that an `add_episode` leaves for the worker are not counted, and a token with no Tenant counts in one bucket that all such tokens share.
  - It refuses a body over `server.max_body_bytes`.
  - It runs at most `server.max_model_calls` model calls at once, and shares them between Tenants. A free slot goes to the waiting Tenant that holds the fewest, and one Tenant holds at most `limits.tenant_model_calls`, by default half of the slots and at least one. A call waits for a slot and is never refused. The calls of a single-tenant deployment are one shared pool with no share of its own.
  - It runs at most `server.max_requests_in_flight` requests at once, 256 by default, and refuses one over the cap at once with 503, `unavailable` and `Retry-After: 1`.
  - It ends a call of an Operation with no bound of its own after `server.request_deadline_seconds`, 60 by default, with `unavailable`, and rolls back what the call had not committed.
- A server that takes traffic from outside its host sits behind a TLS-terminating proxy that you run. The proxy owns TLS and the limits per client (README, Running the server).

## Where each interface runs

The bindings are native modules. They load where the host runs a normal Python or Node process on a platform the packages are built for:

- Linux on x86_64 and arm64, with glibc 2.28 or later (manylinux_2_28) or with musl (musllinux_1_2, such as Alpine)

The Python package needs Python 3.12 or later. The npm package needs Node 24 or later.

| Host | Use |
|---|---|
| AWS Lambda (Python 3.12 or later, Node 24 or later) | a binding. The release smoke tests run the Linux packages inside Amazon Linux 2023, which these runtimes use |
| Google Cloud Run and Cloud Run functions | a binding, or the server as a container |
| Vercel Functions (Node, or Python 3.12 or later) | a binding is expected to work. Vercel does not document its function libc or say that native modules load, and no test has run there yet |
| A container, VM or long-running process | a binding, or the server |
| Cloudflare Workers | the server |
| Supabase Edge Functions | the server |
| A browser, or any language other than Rust, Python and Node | the server |
| An MCP client, such as an agent host | the server's MCP endpoint, or `gnomon mcp` over stdio |

Cloudflare Workers run in V8 isolates, and Supabase Edge Functions run TypeScript on Deno. Neither documents loading a native Node module, so both are expected to need the server. That claim is unconfirmed: no primary source we have read says either host refuses a native module, and nobody has tried gnomon's package on them. Treat it as a reason to plan for the server there, and test before you rely on either answer.

## Who the caller is

Every call runs as a caller under Postgres row-level security. The database reads the caller's claims from `request.jwt.claims`, which gnomon sets for each call. The Store does not verify those claims. It trusts whatever it is given.

- With a binding, your application verifies the user's token first, and then passes the verified claims to `as_user` (`asUser` in Node). Never pass claims you have not verified, such as claims decoded from a token without checking its signature, or claims a client sent in a request body.
- With the server, the server verifies each token itself and passes the claims it verified to the Store. Your application sends the token as `Authorization: Bearer <token>`.

Pass all the verified claims unchanged. Do not pick out fields or rename them. The database functions decide what a caller may reach, and the reference versions read three claims:

| Function | Reads |
|---|---|
| `gnomon.tenant_id()` | `app_metadata.tenant_id`, or the default Tenant in single-tenant mode |
| `gnomon.allowed_scopes()` and `gnomon.writable_scopes()` | `app_metadata.scopes` |
| `gnomon.user_id()` | `sub`, which gnomon records as who recorded an Episode |

A token without `app_metadata.scopes` reaches nothing. To read these values from somewhere else, such as a membership table, replace the functions as "Claims, Scopes and who recorded an Episode" in the [README](../README.md#claims-scopes-and-who-recorded-an-episode) describes.

### The Tenant goes in `app_metadata`, never in `user_metadata`

Put the Tenant and the Scopes in `app_metadata`. Never put them in `user_metadata`, and never replace the functions to read them from there. On Supabase Auth, any signed-in user can change their own `user_metadata` (`updateUser` with `data`), and Supabase does not check what they write, so a Tenant there lets a user move into another Tenant. Only a trusted server with the project's secret key can set `app_metadata`, for example with `auth.admin.updateUserById(id, { app_metadata: { tenant_id, scopes } })`. A Custom Access Token hook can add the same claims when Supabase issues each token. The same rule holds for any identity provider: the Tenant and Scopes come from a claim the user cannot edit.

The server reads the Tenant from each issuer's `tenant_claim` setting, which defaults to `app_metadata.tenant_id`. The server refuses to start with a `tenant_claim` that leads into `user_metadata`.

A standard Supabase token holds no gnomon Tenant or Scopes. Its `app_metadata` holds only the sign-in provider until you add them. So a user who signs in with no further setup reaches nothing.

### The Tenant argument

Every call takes an optional `tenant`. On every interface, a call that leaves it out runs in the caller's own Tenant: the HTTP API and the MCP tools read it from the token at the issuer's `tenant_claim`, and the bindings read it from the claims at `app_metadata.tenant_id`. When the claims carry no Tenant either, the call runs in the default Tenant in single-tenant mode and fails with `tenant_required` in multi-tenant mode. A Tenant the claims do not carry fails with `tenant_mismatch`.

### Supabase Auth in a Node function

`getClaims()` verifies the token's signature, against the project's public keys when it uses an asymmetric signing key, or by asking Supabase Auth otherwise. `getSession()` reads the session from storage and checks nothing, so never take claims from it.

```js
const { createClient } = require('@supabase/supabase-js')
const gnomon = require('gnomon-ai')

const supabase = createClient(process.env.SUPABASE_URL, process.env.SUPABASE_PUBLISHABLE_KEY)
const client = new gnomon.Client('gnomon.toml') // once, at module scope

async function handle(request) {
  const token = (request.headers.authorization ?? '').replace(/^Bearer /i, '')
  const { data, error } = await supabase.auth.getClaims(token)
  if (error || !data) {
    return { status: 401 }
  }
  const caller = client.asUser(data.claims) // all of them, unchanged
  const result = await caller.context({
    tenant: data.claims.app_metadata?.tenant_id,
    query: request.body.query,
  })
  return { status: 200, body: result.text }
}
```

### Any issuer in Python

Verify the token with a JWT library against the issuer's keys, then pass the claims on. With PyJWT and Supabase Auth's keys:

```python
import os

import gnomon
import jwt

ISSUER = os.environ["SUPABASE_URL"] + "/auth/v1"
keys = jwt.PyJWKClient(ISSUER + "/.well-known/jwks.json")
client = gnomon.Client("gnomon.toml")  # once, at module scope


async def handle(token: str, query: str) -> str:
    key = keys.get_signing_key_from_jwt(token)
    claims = jwt.decode(
        token, key.key, algorithms=["ES256", "RS256"], audience="authenticated", issuer=ISSUER
    )
    caller = client.as_user(claims)  # all of them, unchanged
    result = await caller.context(query, tenant=claims["app_metadata"].get("tenant_id"))
    return result["text"]
```

## Who recorded an Episode

gnomon records `recorded_by` on each Episode: the caller's `sub` when the Episode is stored. Each edit a person makes is a new Episode, recorded by them, so every Version, Summary and Community leads through its Citations to the people who stated it. gnomon keeps no other record of who made a write, so log what else you need in your application.

A background job that works for a person, such as an import of their upload, should record that person. It passes their user ID to the worker caller, and the Episodes it records name them: `as_worker(tenant, scope, user=user)` in Python, `asWorker(tenant, scope, user)` in Node, and `Store::as_worker(tenant, scope, Some(user))` with the Rust crate. Without a user, `recorded_by` is null. The README's section on [claims](../README.md#claims-scopes-and-who-recorded-an-episode) has the details.

## Grants for Erasure and Kind registration

The migration files grant Erasure (`erase_episode`, `erase_node`, `erase_edge`, `erase_scope`) and Kind registration (`register_kind` and the merge-rule setter) to no role, so these calls fail with `forbidden` until the deployment grants them.

The grant is made to a Postgres role, and every signed-in user's calls run as the role `authenticated`. So granting EXECUTE on these functions to `authenticated` lets every user erase what they can read and write, and register Kinds, through every interface. Grant them only if every user may do that. gnomon cannot yet limit them to some users by a claim, so the choice is every signed-in user or none. Left ungranted, the calls fail with `forbidden` for everyone.

MCP offers `erase_episode` only when `mcp.erasure` is on, and the grant applies there as well.

While `erase_scope` runs, every write to that Scope waits. A write that waited then goes ahead, unless it reaches its statement timeout first. What it adds lands in the Scope, and one that names something the Erasure removed is refused. So stop recording for a user before you erase their Scopes, or what arrives meanwhile is kept.

## Cancellation and deadlines

Python and Node differ in what happens to a call you stop waiting for.

- Python: cancelling the task that awaits a call, for example with `asyncio.timeout`, drops the Rust work. The `_sync` forms cannot be cancelled: they run to their end.
- Node: a Promise cannot be cancelled. Dropping it, or racing it against a timer, does not stop the Rust work, which runs to its end whatever holds the Promise. Use the deadlines below instead.

Each long call has a deadline of its own, and these hold whatever the language does:

- `run_queue` stops claiming stages at its `deadline_ms`. `deadline_ms` defaults to 25000 and may be at most 120000. See the next section for a stage still running then.
- `maintain` ends with `unavailable` at its `deadline_ms`, which has the same default and limit.
- Each stage of `add_episode` fails at `[pipeline] stage_deadline` and is retried later after a backoff. `stage_deadline` defaults to 300 seconds and `lease_margin` to 60.
- Each attempt on a chat model, the embedder or the reranker gives up after `[models] request_timeout_seconds`, which defaults to 120. In a stage it gets no longer than the time the stage has left. The configuration is refused unless this is less than `[pipeline] stage_deadline`, so set it too when you set a `stage_deadline` of 120 or less. It does not apply to a callback, which has the binding's callback deadline ([below](#model-callbacks-and-their-cost)). A Rust consumer who builds an adapter with `embed::embedder` or `rerank::reranker` gets 120 seconds, and `Roles::from_config` applies the configured value.
- A chat model call, or an embedder call of the embeddings stage or `maintain`, that fails with a network error, a 429 or a 5xx, or a chat reply that was cut off, is sent again up to 3 times. Each wait is a random time of up to 1, 2 and then 4 seconds, so workers that failed together do not retry together. When the response has a `Retry-After`, in seconds or as an HTTP date, the wait is the longer of the two. In a stage, a wait that would not end before the stage does is not slept: the call fails at once with the last error. Outside a stage, such as in `maintain`, the same happens to a wait over 30 seconds. A reranker call, and the embedder call of a search or of Resolution, is not retried. A Rust consumer sets the chat budget with `Models::with_budget` and the embedder's with `Pipeline::with_embed_budget`.
- A 429 whose code reports a spend or quota cap is not retried: `insufficient_quota`, `credit_balance_exhausted`, `organization_spend_limit_exceeded`, `project_spend_limit_exceeded`, `api_key_spend_limit_exceeded` or `organization_usage_limit_exceeded`. The stage record's error code names it, such as `model.insufficient_quota` or `embedder.project_spend_limit_exceeded`, in place of `model.status` or `embedder.status`, and its status is 429. The stage is still retried later after its backoff, and fails for good when its attempts run out, so it finishes by itself only if you raise the cap before then. A callback reports no code, so its 429 is always retried.
- A response from a model or a reranker is read up to 4 MiB. A response from an embedder is read up to 64 KiB, plus, for each of `max_batch` texts, 1 KiB and 32 bytes for each of `dimensions` numbers (16,000 when `dimensions` is unset). A larger success fails as a response that cannot be read, and is not retried. A larger error response is still the error its status says, so a 429 or a 5xx is retried.
- The `jina` and `vllm` reranker adapters ask the endpoint not to echo the documents (`return_documents: false`). vLLM 0.34.0 and older ignore that and echo each one, so there a large batch can pass the 4 MiB cap. Lower `max_documents` under `[models.reranker]` to avoid that.

The server ends every other call, the reads, `search`, `context`, Kind registration, `retract_episode` and `count_due` among them, after `server.request_deadline_seconds` (60 by default). The caller gets `unavailable` and can call again, and what the call had not committed is rolled back. A commit already in flight when the deadline falls may still land, so check before you repeat a write that is not safe to repeat. Each Operation's entry in `OPERATIONS` names its deadline class, and the list above is the one that holds today. The server applies no such deadline to `maintain`, `run_queue`, `add_episode` or the four Erasures.

`add_episode` has no deadline of its own beyond its stages. In Node, to bound it, pass `wait: false` and run the stages with `runQueue` and a `deadline_ms`.

A stage that stops part way, because its call was cancelled or its process froze, keeps its lease until `stage_deadline` plus `lease_margin` has passed, 360 seconds with the defaults. Until then no other call takes it: `add_episode` again with the same `episode_id` waits for it, and `run_queue` skips it. The work is not lost. It runs again once the lease ends.

## Running the queue

`add_episode` waits for its stages by default. With `wait: false` it returns once the Episode is stored, and the stages wait in the queue.

The bindings start no worker, timer or connection keepalive of their own. Everything happens inside a call you make, because a serverless host may freeze the process as soon as a response returns. So if you pass `wait: false`, run the queue yourself: call `run_queue` on a worker caller from a scheduled function or job, or run the server's worker (`[server.worker]`). `count_due` says how many stages and Maintain runs are due.

`run_queue` claims due stages and runs them one after another until the queue is empty, `max_stages` have run, or `deadline_ms` passes. A stage still running at the deadline gets `[pipeline] queue_grace` seconds to finish. After that it is abandoned: its lease must end before another worker retries it, and the model calls it made are spent again.

- In a binding, `queue_grace` defaults to 0, so `run_queue` returns by its deadline. That suits a function with a time limit. The cost is that a stage cut off at the deadline waits out its lease, 360 seconds with the defaults, before it runs again.
- In the server, `queue_grace` defaults to 30 seconds, so a running stage usually finishes. A `run_queue` with a 25000 ms deadline can last up to about 55 seconds.

To call `run_queue` from a function with a time limit, set `deadline_ms` plus `queue_grace` below that limit, with room for the function's own work. A larger grace finishes more stages and spends fewer model calls twice, and a call lasts longer. A grace of 0 keeps each call inside its deadline and leaves a cut-off stage to its lease.

## Connections and the pool

A client opens no connection when you create it. Create one per process, at module scope, and reuse it for every request. The pool opens a connection when a call needs one and none is free, and runs nothing between calls. The `[pool]` section of the configuration sets it, in seconds:

- `max`: at most 2 connections in a binding and 10 in the server, unless set.
- `idle_timeout` defaults to 300 seconds. A connection idle for longer is closed when a call would take it next. 0 turns this off.
- `wait_timeout` defaults to 30 seconds. A call that waits that long for a free connection fails with `unavailable`.
- `connect_timeout` defaults to 10 seconds, from the DNS lookup to the login.
- `statement_timeout` defaults to 30 seconds. A statement that runs longer is cancelled.
- `idle_in_transaction_timeout` defaults to 60 seconds. A transaction that sits idle for longer between two statements has its session ended.
- `connection_check_interval` defaults to 5 seconds. While a statement runs, the database server checks this often that the client is still connected, so a statement that a cancelled call left behind ends, and releases its locks.
- `long_statement_timeout` defaults to 0, which is no limit. The four Erasure calls (`erase_episode`, `erase_node`, `erase_edge` and `erase_scope`) run under it in place of `statement_timeout`, because a large Erasure takes many seconds. Set it to bound them, to well over the time your largest Erasure takes. A statement that reaches it fails as one that reaches `statement_timeout` does. `maintain` runs under `statement_timeout`. On a Scope of 50,000 Nodes and 50,000 Edges its longest statement took 0.78 seconds, the read the Community detector starts from, and it grows with the Scope. For a Scope hundreds of times larger, raise `statement_timeout`, or set it to 0, in the process that runs `maintain`. The statement timeout does not bound a `maintain` run: that Scope took 674 seconds the first time and 277 the second, in thousands of statements, none over one second. Its `deadline_ms` bounds a call instead, as [above](#cancellation-and-deadlines), and `Pipeline::maintain` called from Rust has none, so run it under a timeout of your own. The README's database section gives the measurement.

The last four are limits the database enforces. The Store sets the first three in every transaction it opens, and the fourth in the calls that use it, so they hold behind a transaction-mode pooler, and they take precedence over the login role's `statement_timeout`, `idle_in_transaction_session_timeout` and `client_connection_check_interval`. To change one, change it here, not on the role. 0 sets nothing for the first three, so the role's own setting applies. For `long_statement_timeout`, 0 is no limit, and it also overrides a `statement_timeout` on the role. PostgreSQL counts a limit up to about 24.8 days, and a longer value is set as that. The statement timeout does not cover the work the database does at COMMIT, such as gnomon's deferred checks.

Only a PostgreSQL server on Linux, macOS, illumos or a BSD can run the connection check. A server on another system, such as Windows, refuses a non-zero value, so every call fails there unless `connection_check_interval` is 0.

A connection is checked when a call takes it. One that died while it sat idle, for example while a serverless process was frozen, is replaced once, and a second failure fails the call with `unavailable`.

On a serverless host, connect through a transaction-mode pooler, such as Supavisor, PgBouncer or RDS Proxy. gnomon needs no pooler setting for prepared statements. Each function instance has its own pool, so `max` times the number of instances that can run at once must fit within the pooler's client limit. Set `idle_timeout` below the time after which the pooler or a firewall drops an idle connection.

## Model callbacks and their cost

A binding may replace the chat model, the embedder and the reranker with an async function in your language (ADR-0016). The formatter and token counter stay in Rust. A callback's cost and failure rules:

- Each call crosses from Rust to your language and back, with its arguments and result passed as JSON. That cost is small beside the network round trip a model call makes, but it has not been measured.
- A callback runs on your language's event loop. A slow or blocking callback holds up the other work on that loop, and the stage that called it.
- Every callback call runs under a deadline. A callback that has not returned by then is cut off and counts as a network error, which the Pipeline retries within its attempt budget. Neither binding can stop your function: it runs to its end, and its result is not read. So make the function stop its own work, for example with its HTTP client's timeout.
- What a callback raises becomes a typed error by the same rules as a built-in adapter's failure: an error with HTTP status 429 or 5xx is retried, and other statuses and refusals are not.

## Search on a Node with many Edges

Search's neighbourhood branch follows Edges from the seed Nodes. It counts the Episodes that cite every Edge joining a Node before it keeps the 50 most-mentioned, so its cost grows with the Edges a Node has, and the limit of 50 bounds the result and not the work. The performance suite's budgets for the fused Search (p95 under 100 ms at 50,000 visible rows and under 250 ms at 200,000) hold for graphs where no Node has more than 2 Edges. They have not been shown to hold for a Node with thousands of Edges.

In one measurement, over 50,000 Nodes with 5 hub Nodes of 5,000 Edges each, a hub seed took 110 to 126 ms in the neighbourhood branch alone, and five hub seeds took about 555 ms. Connectedness over hub candidates took about 210 ms. So a Search that names a hub as a seed, or reaches one at depth 2, can miss its budget. A hub seed cost the same at depth 1 and at depth 2. Depth 1 only avoids expanding a hub that a seed's neighbour leads to, which cost about 110 ms in the same measurement. If your graph has such a Node, keep it out of the seeds, use depth 1 when a seed sits next to it, and measure with your own data. ADR-0010 has the measurement and its limits, and issue #72 tracks the fix.

## Many workers writing to one Scope

An application can run many model-driven workers at once: one step finds sources, many workers read them in parallel, others check what the readers found, and a last step reads the result. gnomon can be the memory they share. In this section a worker is one of your application's model-driven steps, not gnomon's queue worker. The test [`concurrent_writers.rs`](../crates/gnomon/tests/concurrent_writers.rs) runs this pattern with ten workers and four Episode Retractions. It checks what Retract Episode ends and leaves current, the value ranked merge chooses, As-of reads from before each Episode Retraction, and Context.

- **One Scope per run or phase.** Every worker of the run writes to it and the last step reads it. It keeps one run's findings apart from another's, and `erase_scope` removes a run whole.
- **One Episode per worker output.** Pass each output to `add_episode`, with the Reference time of what the worker read.
- **Authority to choose between workers.** Give the Episode of a worker whose findings should win a higher `authority`, and turn ranked merge on for the Kinds the workers write (`set_merge_rule` with `MergeRule::Ranked`, in the Rust crate). Without ranked merge, Authority decides nothing. With it, a value that several Episodes state for the same property over overlapping Valid times is chosen by Authority, then Reference time, then Recorded time (ADR-0007). Turn it on before the workers write: each value records the rule in force when it was written, and a change of rule reaches a property at an instant only once something new is stated about it there (ADR-0055). Concurrent workers record their Episodes in no fixed order, so two Episodes with the same Authority and Reference time that state different values leave the choice to whichever was recorded last.
- **Retract Episode when a check disproves a finding.** Call `retract_episode` with the Episode's ID. It can land at any time, even while the Episode's graph stage is still running. A write that names a retracted Episode is refused when it commits: a retracted Episode takes no new Contribution, statement, bound statement or Citation (ADR-0028). So a `retract_episode` call that lands during the graph stage ends that stage: `add_episode` returns with the graph stage failed, code `store.invalid_write`, and the stage is not run again. That call retracted nothing, because the stage had written nothing yet. If you want the Versions written and then retracted, so that As-of reads show what the worker found, call `retract_episode` after `add_episode` has returned. A write and a `retract_episode` call that reach their commits at the same instant can still each miss the other (ADR-0028).
- **An As-of read to see what the system believed when a worker decided.** Keep the instant the worker read the graph, and pass it as the known-at instant of `get_as_of` or `context`. Retract Episode leaves that history readable. A later read at that instant returns the same rows only once every transaction that started at or before it has ended, because a write's rows take the start of its transaction as their Recorded time but other transactions see them only at commit. A write that started before the instant and commits after it shows up in a read at that instant made after the commit. If you need a later read to match, pick an instant older than your longest write transaction. An Erasure can still change what a read at any instant returns (ADR-0007).

What Retract Episode changes:

- It records an Episode Retraction. From then on none of the Episode's values count, whether or not they were winning, so the current Versions read as an Erasure of the Episode would leave them, and keep doing so at every later write: a Version only the Episode supported stops being current, one another Episode also supports is replaced by one with only that Episode's values, and a value of the Episode's that another Episode outranked does not come back when that Episode goes. As-of reads at a later known-at instant, Search and Context no longer return the Episode's values.
- The Episode's own Corrections, Ends of validity and Retractions stop counting.
- Summaries and Communities that cite the Episode stay until the Pipeline regenerates them. A Summary that cites it is regenerated at the next refresh whatever the minimum, and no Summary or Community written after the Episode Retraction cites it.
- It deletes nothing. The Episode, its Contributions and its Citations stay, and an As-of read at a known-at instant before the Episode Retraction still returns the retracted Versions.

What Retract Episode leaves current:

- A Version where another Episode states every value the retracted Episode did, over the same Valid time, stays current and is not reported as retracted.
- Retracting the highest-Authority Episode brings back the value it outranked, as Erasure would. Unlike Erasure, Retract Episode deletes nothing and rewrites no closed history.

## Errors

Every failed call carries one of the stable error codes, such as `forbidden`, `tenant_mismatch` or `unavailable`. The Python package raises a subclass of `gnomon.GnomonError` for each code (`gnomon.BY_CODE` maps a code to its class). The npm package throws a `GnomonError` whose `code` is the code. The HTTP API returns RFC 9457 problem details with the same `code`.

The message of an error is its public detail, which is safe to show to your own users. `database`, `invalid_connection`, `forbidden` and `conflict` get a fixed text, because the full text can name a host, a table or a value (ADR-0030). Every other code keeps its own text.

In Python and Node the full text is on the error's `private_detail`. Log it on purpose, and do not show it to your own users.

A call that reaches the statement timeout, the long statement timeout or the idle timeout ([Connections and the pool](#connections-and-the-pool)) fails with `database`, and the transaction that reached it saves nothing. `private_detail` says which limit it was, and a Rust caller gets `Error::Timeout`, which names it. With `idle_in_transaction_timeout` at 0, a session that the login role's own idle timeout ends usually fails with `unavailable` instead, as a lost connection does.

Only the server's Surfaces raise the codes `unauthenticated` and `rate_limited`, so an in-process client never sees them. The Python package keeps `UnauthenticatedError` and `RateLimitedError` so that every code has a class.

A call that conflicts with a concurrent transaction fails with `conflict` (HTTP 409). The Store runs a single call again, up to 8 times, before it returns `conflict`, so a call that returns it has lost each time. Run the call again. Two Erasures, or an Erasure and a write that share a stored text, can deadlock on its full vector and cause this, and PostgreSQL rolls one back in full (ADR-0007, #131). By reading, no erased value is left. A Rust caller that holds a Store transaction gets `conflict` from the transaction and must run the whole transaction again. A caller of raw SQL gets the deadlock error, SQLSTATE 40P01, and must do the same.
