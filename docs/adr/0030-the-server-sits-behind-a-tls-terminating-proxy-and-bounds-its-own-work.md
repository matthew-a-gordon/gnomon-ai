---
status: accepted
---

# The server sits behind a TLS-terminating proxy and bounds its own work

`gnomon serve` speaks plain HTTP/1 and builds no inbound TLS (ADR-0021), so every deployment that takes traffic from outside its host puts a TLS-terminating proxy in front of it. The proxy owns TLS, rate limits per client and per address, and defence against slow clients spread over many connections. The server defends only what a proxy cannot see or what costs it almost nothing: the order of its own gate, the time and the number of the requests it runs, and a panic in a handler. The README's section on running the server states what the proxy must do.

We chose this because a proxy cannot check a gnomon token, cannot know which operation carries its own deadline, and cannot see a worker die. A server that also carried TLS, per-client limits and connection accounting would repeat what every proxy already does, and each of those would be one more setting an operator must get right.

## What the server does

- Every request passes one gate, the same for HTTP, each MCP tool and stdio: the token is verified, the rate limiter admits the call, the Tenant is checked against the token, and only then is the body read and the call run. A request with no valid token never has its body read.
- An auth refusal gets one of two fixed details: the request has no bearer token, or the token was refused. The response never names the check that failed. The server logs each refusal at `info` with the reason, the route and the operation, and never the token or a claim from it. `gnomon mcp` over stdio still names the reason, because its reader is the operator starting it.
- The listener has a timer, so a client that sends no complete header within 30 seconds is closed.
- Operations with no bound of their own end after `server.request_deadline_seconds`, 60 by default. `maintain` and `run_queue` keep their own deadlines. `add_episode` and the four Erasures have no request deadline, because `add_episode` with `wait` runs every stage inline and a large `erase_scope` would roll back each time. Bounding them is separate work. Each operation's entry says which class it is in.
- At most `server.max_requests_in_flight` requests run at once, 256 by default, over HTTP and MCP together. A request over the cap is refused at once with `unavailable` (HTTP 503, `Retry-After: 1`) rather than queued, because a queued request would only wait on the pool. The probes are not counted, so a busy replica is not killed by its liveness probe.
- A panic in a handler is logged and answered with a 500 problem details response whose detail is a fixed text. The other requests and the process go on.
- `/readyz` keeps its result for one second, and probes that arrive while a check runs wait for that check. A flood of probes holds at most one pool connection.
- After a JWKS's cache time, a request whose `kid` the cached set holds is verified with the cached key at once, up to `MAX_STALE` past the cache time, and the refresh runs in a task of its own. An unknown `kid` and the first load still wait for a fetch, within the cooldown. The bindings never verify tokens, so ADR-0016's rule against background tasks does not reach this.
- A worker loop that panics is logged at `error` with its Scope. The server then shuts down as on SIGTERM, draining within its grace period, and exits non-zero, so the orchestrator restarts it. Readiness would not: a worker-only replica takes no traffic to stop.

## Considered options

- No change in the server, and a proxy documented as mandatory for everything. A proxy cannot make the server check a token before it reads a 2 MiB body, cannot see a dead worker, and cannot tell an Erasure from a Search.
- Everything in the server, so it is safe on an open port. It would duplicate the proxy's TLS and per-client limits, and the server would still need the proxy for TLS.
- A true cap on connections. It needs a hand-written accept loop in place of axum's. Idle connections are bounded by the header timer, and the rest is the proxy's.
- A separate listener for the probes. The one-second cache makes the shared port safe, and a second listener is one more address every deployment must configure and keep private.
- Failing `/readyz` when a worker dies. It stops traffic but restarts nothing, and a worker-only replica takes no traffic.

## Consequences

- An operator who exposes the server's port directly gets no TLS and no per-client limit. SECURITY.md counts a way past the gate as a vulnerability, and a volume attack a proxy should stop as not one.
- A long `add_episode` or Erasure can still hold a slot in the cap and a pool connection until it ends. Statement timeouts and a bounded Erasure are separate work.
- The server depends on `tower-http` for the timeout, concurrency and panic layers.
