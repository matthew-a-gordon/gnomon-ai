# Research: can the MCP clients behind Deep Agents talk to gnomon's MCP endpoint

Checked on 2026-12-09 against gnomon at commit `1a89313` (`rmcp` 3.12.1, pinned in `crates/gnomon-server/Cargo.toml`), `langchain-mcp-adapters` 0.3.2, `langchain` 1.5.3, `fastmcp` and `fastmcp-slim` 4.2.8, `mcp` 1.30.0 and 2.3.0, and `deepagents` 0.7.47. The note uses the glossary's vocabulary where it applies. It answers ticket #244, which came out of the "Not confirmed" list in `docs/research/deep-agents-memory.md`. It does not decide a design.

## The question

gnomon's MCP endpoint serves only the 2026-07-28 specification (ADR-0019). Can the MCP clients that LangChain Deep Agents uses, `langchain.mcp` (built on `fastmcp`) and `langchain-mcp-adapters`, talk to it? Does the endpoint serve an older protocol era to a client that needs one?

This note does not repeat `docs/research/mcp.md` (what the specification and `rmcp` require of a resource server) or section 9 of `docs/research/deep-agents-memory.md` (the open questions). It starts from their unconfirmed items.

Evidence rules for this note. Every claim cites a primary source: package source downloaded from PyPI or crates.io and read, the repositories' own release notes, the MCP specification at modelcontextprotocol.io, and the official LangChain documentation. "Observed" marks a result from a small experiment I ran on 2026-12-09 against a running gnomon server, described in section 3. Section "What this means for gnomon" is my analysis. Anything I could not confirm is marked unconfirmed and collected at the end.

## Short answer

- Yes for `langchain.mcp`, which is the client the current Deep Agents documentation uses. Observed: `MCPAdapter` over `fastmcp` 4.2.8 and `mcp` 2.3.0 connected to a running gnomon server, listed all seven tools and called `context`. Its default `mode="auto"` probes `server/discover` and gnomon answers it.
- No for `langchain-mcp-adapters`. Observed: version 0.3.2, which resolves to `mcp` 1.30.0, failed with "Unsupported protocol version". The `mcp` 1.x client always opens with an `initialize` handshake at 2025-11-25 and its source has no mention of 2026-07-28. The package cannot be moved to `mcp` 2.x, because it pins `mcp<2.0.0`, and its repository is archived.
- gnomon serves no older era. Its handler lists only 2026-07-28 as supported and turns the legacy session mode off. A legacy `initialize` gets a JSON-RPC error -32022 that names `["2026-07-28"]`. Observed.
- The failure of `langchain-mcp-adapters` does not cost Deep Agents anything today: the Deep Agents tools page loads MCP tools through `langchain.mcp.MCPAdapter` and does not mention `langchain-mcp-adapters`.
- What a test against a real deployment still has to settle is listed at the end. The main items are a real issuer's tokens, the OAuth discovery flow, a full `create_deep_agent` run, and the JS client.

## 1. What gnomon's endpoint serves

From the gnomon source at `1a89313` (`crates/gnomon-server/src/mcp.rs`):

- The handler's `supported_protocol_versions` returns only `ProtocolVersion::V_2026_07_28`.
- The transport config calls `.with_legacy_session_mode(false)` and `.with_stateless_protocol_metadata_required(true)`. The `rmcp` source comment says `legacy_session_mode` applies only to versions before 2026-07-28 ([`tower.rs` in `rmcp` 3.12.1](https://docs.rs/crate/rmcp/3.12.1/source/src/transport/streamable_http_server/tower.rs)).
- A request with no bearer token gets 401 and the `WWW-Authenticate` challenge before `rmcp` sees the body (`guard_request`). This applies to `initialize` and `server/discover` alike.

What `rmcp` 3.12.1 does with a legacy `initialize` under that config, read from the downloaded crate:

1. With `legacy_session_mode` off, `handle_post` takes the stateless branch. It does not create a session.
2. The `initialize` method is exempt from the "metadata required" checks, so the request reaches the handler.
3. `NegotiatingStatelessHttpService` calls `negotiate_protocol_version` (`src/service/server.rs`). That function accepts a client's version only if the version "has an initialize handshake" and the server supports it. 2026-07-28 has no handshake, so the server has nothing to fall back to, and it returns `ErrorData::unsupported_protocol_version`, code -32022, with `requested` and `supported` in `data`.

The existing test `the_server_speaks_2026_07_28_and_lists_context_as_read_only` in `crates/gnomon-server/tests/mcp.rs` asserts only that `initialize` gets "status >= 400 or an error body" and no result. The experiment below pins down the exact reply.

### What the specification says should happen

The versioning page defines "Legacy" as `initialize`-based versions (2025-11-25 and earlier) and "Modern" as 2026-07-28 and later. Its compatibility matrix says the outcome for a legacy client and a modern-only server is "Fails", and that "Legacy clients have no fall-forward mechanism" ([versioning, compatibility matrix](https://modelcontextprotocol.io/specification/2026-07-28/basic/versioning)). A server that supports only modern versions "SHOULD name the protocol versions it supports in any error it returns to an `initialize` request". gnomon does so (see the observed reply below). A dual-era server "MAY serve both eras concurrently on the same endpoint", choosing legacy behavior when the client sends `initialize`. gnomon chose not to be one.

## 2. The two client stacks

### Which one Deep Agents uses

The Deep Agents tools page says to "Install LangChain with the `mcp` extra", import `MCPAdapter` from `langchain.mcp`, and pass the tools to `create_deep_agent` ([Deep Agents, tools](https://docs.langchain.com/oss/python/deepagents/tools.md)). It does not mention `langchain-mcp-adapters`. `deepagents` 0.7.47 itself has no MCP dependency in its `requires_dist` (PyPI).

| Stack | Version | MCP SDK it needs | Release or state |
| --- | --- | --- | --- |
| `langchain.mcp` (`langchain[mcp]`) | `langchain` 1.5.3, extra `mcp` = `fastmcp>=4.0.11` | `fastmcp-slim` 4.0.11 to 4.2.8 require `mcp>=2.0.0` (4.2.x: `>=2.3.0`) | Beta namespace, warns on import ([`langchain/mcp/__init__.py`](https://pypi.org/project/langchain/1.5.3/)) |
| `langchain-mcp-adapters` | 0.3.2 (2026-08-06) | `mcp>=1.24.0,<2.0.0` | Repository archived. The README says "This repository is no longer actively maintained" and points to `langchain.mcp` ([repository](https://github.com/langchain-ai/langchain-mcp-adapters), commit `52a4535`, 2026-09-11) |

The LangChain migration guide tells users to remove `langchain-mcp-adapters`, install `langchain[mcp]` 1.4.0 or later, and replace `MultiServerMCPClient` with `MCPAdapter` ([migration guide](https://docs.langchain.com/oss/python/migrate/langchain-mcp-adapters.md)). The announcement post (2026-09-03) says "servers on the old and the new spec both work" and that FastMCP "falls back to the handshake for a server that hasn't upgraded" ([LangChain blog](https://www.langchain.com/blog/mcp-in-langchain-stateless-protocol-elicitation-and-more)).

### `langchain-mcp-adapters` over `mcp` 1.x

- Source read from the 0.3.2 wheel: `sessions.py` builds an `mcp.ClientSession` over `streamable_http_client`, and `client.py` calls `session.initialize()`.
- In the `mcp` 1.30.0 wheel, `mcp/types.py` sets `LATEST_PROTOCOL_VERSION = "2025-11-25"` and `mcp/shared/version.py` lists `["2024-11-05", "2025-03-26", "2025-06-18", "2025-11-25"]`. A search of the whole 1.30.0 source for "2026" finds nothing. `ClientSession.initialize` sends `initialize` with `LATEST_PROTOCOL_VERSION` and raises `RuntimeError` if the reply names a version outside that list.
- The `mcp` project's own v2.0.0 release notes say 1.x "is in maintenance mode and will only receive security fixes from now on", and that projects not ready to migrate should keep a `<2` bound. The 1.30.0 notes describe it as a "maintenance release of the 1.x line" ([python-sdk releases](https://github.com/modelcontextprotocol/python-sdk/releases)).
- The dependency cap came from a LangChain fix, "cap mcp below 2.0.0 to prevent import failures" (commit `fix(deps): cap mcp below 2.0.0`, 2026-08-06). The package has had no release since.

So no installable combination of `langchain-mcp-adapters` and `mcp` can speak 2026-07-28. A fix would have to come from a new release of an archived repository.

### `langchain.mcp` over `mcp` 2.x

- `MCPAdapter` builds a `fastmcp.Client` for a URL target (`langchain/mcp/adapter.py`). The documentation says `mode="auto"` "(the default) negotiates the newest the server understands" and that `mode="legacy"` pins the handshake era ([MCP connections, protocol eras](https://docs.langchain.com/oss/python/langchain/mcp/connections.md)).
- `fastmcp` 4.2.8's `Client` defaults `mode` to `"auto"` and calls the SDK's `negotiate_auto` (`fastmcp/client/client.py`).
- In `mcp` 2.3.0, `negotiate_auto` (`mcp/client/_probe.py`) sends `server/discover` at the newest modern version first, with headers `MCP-Protocol-Version` and `Mcp-Method` and the per-request `_meta` keys. A successful `DiscoverResult` that lists a modern version is adopted. Only a non-modern failure sends the client back to `initialize`. The module docstring calls this a "denylist": a `-32022` error whose `supported` list is modern-only and disjoint from the client's versions is raised as a real incompatibility rather than a reason to fall back.
- The `mcp` v2.0.0 release notes say the SDK "supports the 2026-07-28 revision ... and serves every earlier revision from the same server" and that `Client(target)` negotiates the version automatically.
- Every `fastmcp` release from 4.0.11 to 4.2.8 requires `mcp>=2.0.0`, so a `langchain[mcp]` install cannot land on `mcp` 1.x (PyPI metadata for `fastmcp-slim`).

## 3. The experiment

I ran gnomon at `1a89313` in process through the existing test harness (`Running::start` with all components and a database URL that cannot connect), using a throwaway test file that I deleted afterwards. The server wrote its URL and a test-issuer token to a file, and I pointed clients at it from separate virtual environments. The tool calls reach the Store, which is unreachable, so they return a tool error. That is enough to exercise the protocol layer, the auth guard and the tool list.

Observed results:

| Client | Result |
| --- | --- |
| `langchain-mcp-adapters` 0.3.2 with `mcp` 1.30.0, `MultiServerMCPClient`, `streamable_http`, bearer header | Failed. Root cause `McpError('Unsupported protocol version')` |
| `langchain.mcp.MCPAdapter(Client(url, auth=token))`, `fastmcp` 4.2.8, `mcp` 2.3.0, default mode | Listed `context`, `search`, `get_as_of`, `traverse`, `citations`, `add_episode`, `retract_episode`. A `context` call returned the tool error "unavailable: the database is unavailable" as text |
| Same with `mode="2026-07-28"` (pinned) | Same as above |
| Same with `mode="legacy"` | Failed with `MCPError Unsupported protocol version` |
| Same, default mode, token missing or invalid | Failed with `MCPError(-32603, 'Server returned an error response')` |

Raw HTTP replies from the same server (curl):

- A legacy `initialize` (`protocolVersion` 2025-11-25), with or without an `MCP-Protocol-Version: 2025-11-25` header: HTTP 200, body `{"jsonrpc":"2.0","id":1,"error":{"code":-32022,"message":"Unsupported protocol version","data":{"requested":"2025-11-25","supported":["2026-07-28"]}}}`.
- `server/discover` at 2026-07-28: HTTP 200 with `supportedVersions: ["2026-07-28"]`, `capabilities: {"tools": {}}`, `ttlMs: 0`, `cacheScope: "private"` and `serverInfo` `gnomon`.
- `server/discover` stamped 2025-11-25: HTTP 400 with the same -32022 body.
- Any request with no token: HTTP 401 with `WWW-Authenticate: Bearer resource_metadata="..."`.

Both outcomes match what the source reading in section 2 predicted.

## 4. Details that could bite

- The legacy `initialize` reply is HTTP 200 with a JSON-RPC error. The streamable HTTP page says a server that does not implement the requested protocol version "MUST respond with `400 Bad Request`" and an `UnsupportedProtocolVersionError`. gnomon does return 400 for a `server/discover` stamped with an old version, but 200 for `initialize`. The `initialize` method is not a modern request, so the rule may not apply to it, and the 200 does not hurt a client that reads the body. A dual-era client that expects a 4xx before falling back reads the body anyway ([streamable HTTP, backward compatibility](https://modelcontextprotocol.io/specification/2026-07-28/basic/transports/streamable-http)). I did not test one.
- The 401 for a missing or invalid token is opaque in the client. With `auth` unset or wrong, `fastmcp` 4.2.8 reports `MCPError(-32603, 'Server returned an error response')`. The `mcp` 2.3.0 transport turns a bare 4xx into that code (`mcp/client/streamable_http.py`), the probe falls back to `initialize`, and the second 401 ends the connect. A user would see no mention of a token. I did not test `auth="oauth"`, which would read the `WWW-Authenticate` challenge.
- A fleet shares one era. The LangChain connections page says passing several servers as a single `MCPConfig` "would negotiate one era for everything the fleet holds", dropping to the oldest era any member needs. A Deep Agents deployment that mixes gnomon with a legacy server in one config would fall to `legacy`, and gnomon would then fail. The page recommends one adapter per server or a `ClientGroup` ([connections](https://docs.langchain.com/oss/python/langchain/mcp/connections.md)). I did not test a mixed fleet.
- `pip install langchain-mcp-adapters` by itself still works and still resolves to a client that cannot reach gnomon, with no install-time warning about it. Old tutorials and the Deep Agents note's own mention of the package lead there.
- The ADR and `docs/research/mcp.md` record `rmcp` 3.11.0, and the code pins 3.12.1. The behavior in section 1 comes from 3.12.1.
- The JS side is not covered. Deep Agents JS uses a different MCP client package. I did not read it.

## What this means for gnomon (my analysis)

- ADR-0019's choice of 2026-07-28 only is compatible with the client Deep Agents documents. The one client that cannot connect is a package its maintainers have archived and replaced.
- Documentation for the tool-only integration should name `langchain[mcp]` 1.4.0 or later, give the bearer-token form (`Client(url, auth=token)`), and say that `langchain-mcp-adapters` cannot reach the endpoint. The migration guide's wording makes that an easy sentence to write.
- Serving a legacy era would only matter for clients stuck on `mcp` 1.x. `rmcp` has the switch (`legacy_session_mode`, `supported_protocol_versions`), but turning it on brings back sessions and the risks `docs/research/mcp.md` lists, and it would need a second suite of conformance tests. Nothing found here argues for it. That stays a design-interview decision.
- A cheap guard would be a conformance test that sends a legacy `initialize` and pins the -32022 reply and its `supported` list, since the present test accepts any error and the specification's SHOULD (name the supported versions) is what a legacy user sees.

## What only a test against a real deployment can settle

- A full `create_deep_agent(..., tools=tools)` run with a real model, calling `context` and `add_episode` against a Store with data. I tested the adapter and tool listing and one call that failed at the Store, not an agent loop.
- A real issuer. My token came from the test issuer. Whether `fastmcp`'s OAuth flow (`auth="oauth"`) discovers gnomon's protected resource metadata, finds an authorization server, and gets a token whose `aud` matches `mcp.resource` (ADR-0019 amendment) needs a real issuer and the documented flow.
- Behavior behind a TLS proxy or gateway: header pass-through for `MCP-Protocol-Version`, `Mcp-Method` and `Mcp-Name`, request body limits, and timeouts on `add_episode` when no worker is running.
- Other `fastmcp` and `mcp` combinations. I ran 4.2.8 with 2.3.0 only. Releases 4.0.11 to 4.2.7 on `mcp` 2.0 to 2.2 might differ, and the SDKs ship often.
- A client that probes with `server/discover` before it has a token, and what it shows the user.
- The JS clients, and Agent Server deployments, where the MCP client may run in another place with other versions.
- Whether gnomon still behaves the same after the next `rmcp` bump. The conformance suite uses `rmcp`'s own client, so it cannot catch a difference that only a Python client shows. A small Python check in CI would.

## Not confirmed

- Whether a dual-era client other than `mcp` 2.x handles the HTTP 200 reply to `initialize` as the specification intends. Only the Python SDK was read.
- The behavior of `fastmcp` 4.2.8 with `auth="oauth"` against gnomon, including how it reads the 401 challenge on a `server/discover` probe.
- The behavior of the JS packages that Deep Agents JS uses for MCP.
- Whether the Deep Agents Agent Server runs MCP tool loading through the same `langchain.mcp` path, or through something else.
- Whether LangChain plans a release of `langchain-mcp-adapters` that supports `mcp` 2.x. The repository is archived and I found no such plan.
