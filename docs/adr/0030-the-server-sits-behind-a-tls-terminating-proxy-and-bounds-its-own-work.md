---
status: accepted
---

# The server sits behind a TLS-terminating proxy and bounds its own work

`gnomon serve` speaks plain HTTP/1 and builds no inbound TLS, so every deployment that takes traffic from outside its host puts a TLS-terminating proxy in front of it. The proxy owns TLS, rate limits per client and per address, and defence against slow clients spread over many connections. The server defends only what a proxy cannot see or what costs it almost nothing: the order of its own gate, the time and the number of the requests it runs, a panic in a handler, and a dead worker loop. The README's section on running the server states what the proxy must do.

We chose this because a proxy cannot check a gnomon token, cannot know which operation carries its own deadline, and cannot see a worker die. A server that also carried TLS, per-client limits and connection accounting would repeat what every proxy already does, and each of those would be one more setting an operator must get right.

## What the server does

- Every request passes one gate, the same for HTTP, each MCP tool and stdio: the token is verified, the rate limiter admits the call, the Tenant is checked against the token, and only then is the body read and the call run. A request with no valid token never has its body read.
  - Over MCP, the guard verifies the token before rmcp reads the request, and the gate runs the remaining steps once rmcp has read the arguments. The token check still comes before the body, and the rate limiter and the Tenant check come after rmcp has parsed it.
- An auth refusal whose code is `unauthenticated` gets one of two fixed details: the request has no bearer token, or the token was refused. The response never names the check that failed.
  - `tenant_mismatch` keeps its code and detail, because it names the caller's own Tenant check. `unavailable`, for keys that could not be fetched, keeps its code and detail too, because it is the server's trouble and a client should retry it, not sign in again.
  - The server logs each refusal at `info` with the reason, the route and the Operation, and never the token or a claim from it. An MCP refusal made by the guard has no Operation in its log line, because the guard checks the token before the body names the call.
  - `gnomon mcp` over stdio still names the reason at start-up, because its reader is the operator starting it.
- One function in the core, `ApiError::public_detail`, decides the text any Surface shows for an error. An exhaustive match on the code (`ErrorCode::fixed_detail`) means a new code cannot ship without a decision.
  - `database` and `invalid_connection` get "the call could not be completed". `forbidden` and `conflict` get a fixed text of their own: the caller may not make this call, or a concurrent transaction conflicted, nothing was saved, and the call can run again. Every other code keeps the text it has, such as one that names the caller's own Episode ID or a limit.
  - We chose this because the text of a `database`, `invalid_connection`, `forbidden` or `conflict` error can name a host, a table, a function, a policy or a quoted value.
  - The server logs the private part as the code and the SQLSTATE, and no text that could hold a value from a request. The Python and Node bindings use the public detail as an error's message and keep the full text on `private_detail`, for a consumer that logs it on purpose.
- The listener runs hyper with a timer, so a client that sends no complete header within 30 seconds is closed. The 30 seconds is hyper's default, fixed in the code and not configurable. `axum::serve` gives hyper no timer, so the server runs its own accept loop to supply one.
- Operations with no bound of their own end after `server.request_deadline_seconds`, 60 by default. `maintain` and `run_queue` keep their own deadlines. `add_episode` and the four Erasures have no request deadline, because `add_episode` with `wait` runs every stage inline and a large `erase_scope` would roll back each time. Bounding them is separate work.
  - Each Operation's entry says which class it is in, and the type has no default, so an Operation cannot be added without a decision. A call over MCP or stdio takes the class of the Operation it runs.
  - The deadline is a `tokio::time::timeout` at the gate around every step the gate runs. Over HTTP and stdio that is token verification, the body read and the call, so it covers a hung JWKS fetch and a slow body as well as the Operation. Over MCP the guard and rmcp have done the first two before the gate starts, so the deadline covers the rate limiter, the Tenant check and the call. The 10-second fetch timeout bounds a JWKS fetch there, and a slow MCP body is the proxy's to stop.
  - A call the deadline ends answers `unavailable` (HTTP 503). Dropping the call closes the connection of a Store call that was in a transaction, so what it had not committed rolls back. A COMMIT already in flight when the deadline falls may still land, as it may when a connection is lost during a commit.
- At most `server.max_requests_in_flight` requests run at once, 256 by default, over HTTP and MCP together. A request over the cap is refused at once with `unavailable` (HTTP 503, `Retry-After: 1`) rather than queued, because a queued request would only wait on the pool.
  - The cap is a small middleware over a semaphore. It counts every route of the API and of MCP, which includes MCP's protected resource metadata, the OpenAPI document and the 404 and 405 answers. Stdio has no cap.
  - The probes are merged in outside the cap and are not counted, so a busy replica is not killed by its liveness probe.
  - A request holds its slot from the cap until its answer is ready. A slow body therefore holds one until the body ends or, over HTTP on a bounded Operation, the request deadline falls.
- A panic in a handler is logged at `error` and answered with a 500 problem details response with the code `database` and its fixed text, because no code names an internal error and the text of a panic could hold anything. The other requests and the process go on.
  - The log holds the panic's file and line and never its message, because a message can hold a stored value, such as the text of an Episode, and SECURITY.md counts that in a log as a vulnerability. A panic hook that `main` installs writes the file and line, replaces the default hook's text on standard error, and covers every command, `gnomon mcp` over stdio included.
  - The gate catches a panic in the call it runs, which MCP needs because rmcp runs each call in a task of its own. A layer on the router catches one that reaches it. Over MCP the error carries the same code and text.
- `/readyz` keeps its result for one second, and probes that arrive while a check runs wait for that check. A flood of probes holds at most one pool connection.
- After a JWKS's cache time, a request whose `kid` the cached set holds is verified with the cached key at once, up to `MAX_STALE` past the cache time, and the refresh runs in a task of its own. An unknown `kid` and the first load still wait for a fetch, within the cooldown. The bindings never verify tokens, so ADR-0016's rule against background tasks does not reach this.
- A worker loop that panics is logged at `error` with its Scope and, as for a handler, with the panic's location and not its message. ADR-0051 removes the Scope from this event, because a Scope can name a person. The server then shuts down as on SIGTERM, draining within its grace period, and exits non-zero, so the orchestrator restarts it. Readiness would not: a worker-only replica takes no traffic to stop.

## Considered options

- No change in the server, and a proxy documented as mandatory for everything. A proxy cannot make the server check a token before it reads a 2 MiB body, cannot see a dead worker, and cannot tell an Erasure from a Search.
- Everything in the server, so it is safe on an open port. It would duplicate the proxy's TLS and per-client limits, and the server would still need the proxy for TLS.
- A true cap on connections, counted at accept and not on requests. It needs the listener to count open connections and a rule for one over the cap, such as closing it at accept. The listener's own accept loop exists to give hyper a timer, and it counts nothing. Idle connections are bounded by the header timer, and the rest is the proxy's.
- A separate listener for the probes. The one-second cache makes the shared port safe, and a second listener is one more address every deployment must configure and keep private.
- Failing `/readyz` when a worker dies. It stops traffic but restarts nothing, and a worker-only replica takes no traffic.

## Consequences

- An operator who exposes the server's port directly gets no TLS and no per-client limit. SECURITY.md counts a way past the gate as a vulnerability, and a volume attack a proxy should stop as not one.
- A long `add_episode` or Erasure can still hold a slot in the cap and a pool connection until it ends. The Store's statement timeouts now bound the statement behind it (ADR-0050). A bounded Erasure is separate work.
- A request that holds a slot of the cap while it sends its body slowly can use slots up. A slow client spread over many connections is the proxy's to stop. A per-Tenant cap is separate work.
- The server depends on `tower-http` for its catch-panic layer only.
- No `tower-http` layer refuses at once over a cap, because tower's concurrency limit queues a request. So the cap is a small middleware.
- The deadline is a `tokio::time::timeout` at the gate, which can see the gate's steps and the class of the Operation.
