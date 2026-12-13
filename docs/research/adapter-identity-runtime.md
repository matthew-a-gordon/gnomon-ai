# Research: identity claims in Deep Agents' Agent Server, and native addons in eve on Vercel

Checked on 2026-12-09. The note answers two questions that the "Not confirmed" lists in `docs/research/deep-agents-memory.md` and `docs/research/eve-memory.md` left open. It does not repeat what those notes and ADR-0016 and ADR-0018 already establish. It decides nothing about the design.

## The questions

1. Can the Agent Server's authenticated user (`rt.server_info.user`, a `BaseUser` protocol) carry arbitrary verified claims, such as a tenant id, to a backend method? Do `StoreBackend` calls bypass the Agent Server's store authorization handlers?
2. Does eve's hosted output on Vercel load a native Node addon, such as gnomon's npm binding (ADR-0016)? What do the Vercel and eve docs say, and what could only a test settle?

## Short answer

- Yes, the user object carries arbitrary claims. Whatever dictionary the deployment's `@auth.authenticate` function returns becomes the user, with every key kept, and a backend method can read it through `get_runtime().server_info.user` or through the `Runtime` that a `StoreBackend` namespace factory receives. I ran this and read nested claims such as `app_metadata.tenant_id` in the same shape ADR-0018 names. The server does not verify the claims. The authenticate function does, or nothing does.
- No, `StoreBackend` calls are not checked by the store authorization handlers. The handlers run only in the server's `/store` HTTP routes. A store call made inside a graph uses the store object directly. I read the source and I ran it: a handler that prefixed every namespace changed nothing for in-graph calls. One LangChain docs page describes the opposite, and the source and the run disagree with it.
- A native addon is not documented as supported or unsupported anywhere I could find, by Vercel or by eve. eve's docs name native addons as a reason to use `build.externalDependencies`, and a Vercel docs page deploys a package with a native addon, which is as close to a statement as exists. Nobody has tested gnomon's package there, and section 4 lists what only a test can settle.

## 1. What I read and ran

| Item | Version or ref |
| --- | --- |
| `langgraph` | 1.3.0 (PyPI wheel) |
| `langgraph-api` (the Agent Server's Python code) | 0.19.3 (PyPI wheel) |
| `langgraph-runtime-inmem` | 0.39.0 (PyPI wheel) |
| `langgraph-sdk` | 0.4.14 (PyPI wheel) |
| `langgraph-cli` | 0.5.0 |
| `deepagents` | 0.7.46 |
| `@langchain/langgraph` (JS runtime types) | 1.7.7, tag `@langchain/langgraph@1.7.7` |
| `eve` | 1.10.0 on npm (engines `node >=24`), repository `vercel/eve` at commit 1eb8488 (2026-12-09) |
| `@vercel/nft` | repository `vercel/nft`, default branch on 2026-12-09 |
| `libfx` | 0.0.19 on npm |

The Agent Server's Python package is published as a wheel, so I read its source. The server's production database layer is not in that wheel. It talks to a separate core over gRPC, and I could not read that core.

I also ran `langgraph dev` (the local Agent Server, in-memory runtime, the same `langgraph-api` code) with a custom auth module, a store authorization handler and a one-node graph. "Observed" below marks results from that run. The run used Python 3.12, no model and no network, and its scratch files stayed outside the repository.

## 2. Can the authenticated user carry arbitrary claims?

### What the types say

- `BaseUser` is a `typing.Protocol` with four properties (`is_authenticated`, `display_name`, `identity`, `permissions`) and three dunder methods (`__getitem__`, `__contains__`, `__iter__`) that the docstrings call "your minimal user dict" (`langgraph_sdk/auth/types.py` in the `langgraph-sdk` 0.4.14 wheel). The protocol names no tenant or claim field, but it does not forbid extra keys.
- `ServerInfo` has `assistant_id`, `graph_id` and `user: BaseUser | None`. Its docstring says the user "supports both attribute access (e.g. `user.identity`) and dict-like access (e.g. `user["identity"]`)", and it is `None` "when running open-source LangGraph without LangSmith deployments" ([`langgraph/runtime.py` L60-L77](https://github.com/langchain-ai/langgraph/blob/1.3.0/libs/langgraph/langgraph/runtime.py#L60)).
- An authenticate function may return a string, a `MinimalUserDict`, any mapping that has `identity`, or an object with `identity` and `permissions`. The docstring lists those forms (`Authenticator` in the same file).
- The docs say the same in prose. The custom auth page says "You can add any custom fields you want (e.g., OAuth tokens, roles, org IDs, etc.)", and its example reads a returned `github_token` back with `config["configurable"].get("langgraph_auth_user")` ([custom auth](https://docs.langchain.com/langsmith/custom-auth.md)).

### What the server does with the returned value

- `normalize_user` wraps a returned dict in `ProxyUser(DotDict(user))`. `DotDict` keeps every key, turns nested dicts into nested `DotDict`s, and answers `user["k"]`, `user.k`, `"k" in user` and `user.dict()`. `ProxyUser.dict()` adds `identity`, `is_authenticated` and `display_name` to the underlying keys (`langgraph_api/auth/custom.py` L582-L764 in the `langgraph-api` 0.19.3 wheel).
- When a run is created the server stores the user in the run's config as `configurable["langgraph_auth_user"]`, with `langgraph_auth_user_id` and `langgraph_auth_permissions` beside it (`models/run.py` and `utils/__init__.py::merge_auth` in the same wheel). When the worker later picks the run up, `set_auth_ctx_for_run` runs `normalize_user` again, so a user that was serialized to a dict between the request and the worker comes back as a `ProxyUser` with its extra keys.
- `langgraph` core builds `ServerInfo` from that config. `_build_server_info` reads `configurable["langgraph_auth_user"]` and accepts it if it is a `BaseUser` or has an `identity` attribute ([`langgraph/pregel/main.py` L4525-L4552](https://github.com/langchain-ai/langgraph/blob/1.3.0/libs/langgraph/langgraph/pregel/main.py#L4525)). The comment there says the server's `ProxyUser` gives `permissions` through `__getattr__`, which is why the check falls back to `hasattr`.
- The server never forwards the request's `Authorization` header to the graph. `should_include_header` returns false for `authorization`, `x-api-key`, `x-service-key` and `x-tenant-id` whatever the `configurable_headers` patterns say (`utils/headers.py` in the same wheel). A raw end-user JWT reaches a backend only if the authenticate function copies it into the returned dict.
- When an encryption key is configured, the user is serialized for storage. `ProxyUser` has `model_dump`, so its extra keys survive. A plain `BaseUser` subclass would keep only identity, authenticated flag and display name (`encryption/middleware.py` in the same wheel).

### Observed

My authenticate function returned `{"identity": "user-alice", "tenant_id": "tenant-1", "app_metadata": {"tenant_id": "tenant-1", "roles": ["admin"]}, "scopes": ["a", "b"]}` for one bearer token and a different tenant for another. A graph node and a `StoreBackend` namespace factory then read the user from `Runtime.server_info.user`:

- The type was `ProxyUser`. `u["tenant_id"]` and `u.tenant_id` both returned the tenant. `u["app_metadata"]["tenant_id"]` and `u.app_metadata.tenant_id` returned the nested claim, and `"tenant_id" in u` was true. `u.dict()` returned every key, plus the three defaults.
- `permissions` was empty because my function returned no `permissions` key. `identity`, `is_authenticated`, `display_name` and `permissions` are the only key names the server treats specially.
- A `StoreBackend` built with `namespace=lambda rt: ("mem", rt.server_info.user["tenant_id"], rt.server_info.user.identity)` wrote its file under `("mem", "tenant-1", "user-alice")` for the first caller and `("mem", "tenant-2", "user-bob")` for the second. Because `StoreBackend` calls `get_runtime()` inside each method (deep-agents-memory.md, "What the backend is not told"), a custom `BackendProtocol` can read the same object the same way. I did not run a custom backend, only `StoreBackend`.

### JS

The JS runtime types `ServerInfo.user` as `Record<string, any>` ([`runnable_types.ts` L49-L58](https://github.com/langchain-ai/langgraphjs/blob/@langchain/langgraph@1.7.7/libs/langgraph-core/src/pregel/runnable_types.ts#L49)), so arbitrary keys fit the type. I did not run a JS graph on Agent Server. deep-agents-memory.md already records that the JS `StoreBackend` namespace factory receives `{state, config, assistantId}` and not `serverInfo`, so a JS backend would read the user from `config.configurable.langgraph_auth_user` (a documented key) instead.

### What this does not establish

- The server does not check the claims. The deployment's own authenticate function has to verify the token and choose the keys. A `tenant_id` key is as trustworthy as that function, and no more.
- The object lives in the run's config and is stored with the run. A large claim set is stored with every run.

## 3. Do `StoreBackend` calls bypass the store authorization handlers?

They do. Three pieces of source agree.

- The handlers run only in the HTTP routes. `langgraph_api/api/store.py` defines `handle_event` and calls it in `put_item`, `get_item`, `delete_item`, `search_items` and `list_namespaces`, each time before it touches the store. No other module in `langgraph-api` or `langgraph-runtime-inmem` calls the store handler.
- The graph gets the raw store. `stream.py` does `store = await api_store.get_store()` and passes it to `get_graph(..., store=store, ...)`. `get_graph` then compiles the graph with `update = {"checkpointer": checkpointer, "store": store}` (`langgraph_api/stream.py` L287-L296 and `graph.py` L419-L423 in the same wheel). `get_store()` returns the custom store or the default store itself, with no wrapper. `StoreBackend` calls `get_store()` from `langgraph.config`, which returns that object.
- JS graphs are the same. The sidecar reaches the store through `/store_get`, `/store_put` and the like in `js/remote.py`, which call a function the source names `_get_passthrough_store` and then `store.aget` and `store.aput` directly.

### Observed

My `@auth.on.store` handler rewrote every namespace to `("HANDLER", <identity>, ...)`. Then:

- A graph node's `store.aput(("memories",), "direct", ...)` and a `StoreBackend` write were stored at `("memories",)` and `("mem", tenant, identity)`. Listing namespaces from inside the graph showed no `HANDLER` prefix anywhere.
- The same caller's HTTP `store.list_namespaces()` returned an empty list, and `store.get_item(["memories"], "direct")` returned `None`. The handler had rewritten those requests to `("HANDLER", "user-alice", ...)`, where nothing was stored.

So the handler governs the HTTP path and the graph's own writes land outside it. The two paths do not see each other's rewriting.

### The docs disagree

The "Isolate store data per user" page says "The server uses the validated or rewritten namespace for the actual read or write". Its graph-node example calls `store.aput(("memories", "preferences"), ...)` and claims "the server persists data at `("user-a", "memories", "preferences")`". Its Deep Agents section says to use `namespace=lambda rt: ("memories",)` and "auth adds user identity" ([store-auth](https://docs.langchain.com/langsmith/store-auth.md)). The source and my run say that does not happen for calls made inside the graph, so a deployment that follows those two examples shares one namespace across users. The same page's other pattern, "explicit namespace + deny", also does nothing for in-graph calls. I did not find an issue or release note about this. The page may describe intended behavior that the code does not yet have, or the production core may differ, which the next point covers.

### What I could not read or run

- The production Agent Server uses a Postgres-backed core behind a gRPC store client. The wheel I read sends store calls from the graph to that core through the same `get_store()`, and the handler code is Python that runs in the API process, so I see no way for the core to apply it. That is an inference. I ran only the local in-memory build, not a Postgres-backed deployment.
- A custom store set in `langgraph.json` (`store.path`) goes through the same `get_store()`, so it is not wrapped either.

## 4. Does eve's hosted output on Vercel load a native addon?

### What eve documents

- `defineAgent({ build: { externalDependencies: [...] } })` "keeps listed packages unbundled and includes them in the hosted output" ([agent config](https://github.com/vercel/eve/blob/main/docs/_parts/agent-config/workflow-and-retention.md)).
- The extension author guide lists, as a reason to use it, "Packages that must keep a normal Node.js package layout at runtime, such as a native addon or an SDK that loads package-relative assets" ([author an extension](https://github.com/vercel/eve/blob/main/docs/extensions/_parts/extensions/author-extension.md)).
- The subagents page puts `build: { externalDependencies: ["native-package"] }` in its example ([subagents](https://github.com/vercel/eve/blob/main/docs/subagents/index.mdx)). It is a placeholder name, but it shows the intended use.
- The build side, from source: eve passes the list to Nitro as `traceDeps` (`create-host-nitro.ts`), and a rolldown plugin keeps the packages external. After the build, `checkExternalDependencyOutput` resolves each listed package from the output directory with `import.meta.resolve`. It fails the build with "the build output cannot resolve it" if the package is missing. That check proves the package's JavaScript entry resolves from the output. It does not load the addon, and it does not look for the per-platform package ([`external-dependency-output-check.ts`](https://github.com/vercel/eve/blob/main/packages/eve/src/internal/nitro/host/external-dependency-output-check.ts)).
- eve's own test for this feature builds fixtures that are plain JavaScript packages (`app-external-dependencies.scenario.test.ts`). I found no test or doc in the repository that builds a real `.node` file. The word "native" in eve's changelog mostly refers to other things. The one install-time mention is a note about "unapproved native codec builds" when pnpm installs `just-bash`.
- The tracing library behind Nitro's external tracing, `nf3`, says it exists because bundling fails with "modules rely on relative paths, native bindings, or dynamic imports", and that it copies the runtime-needed `node_modules` found by `@vercel/nft` ([nf3 readme](https://github.com/unjs/nf3)). `@vercel/nft` has code that emits a `.node` file when a traced module requires it (`src/node-file-trace.ts`, `sharedLibEmit`). I did not read Nitro's own call into `nf3` or run it.

### What Vercel documents

- The Node.js runtime page says it offers "complete Node.js compatibility" and "access to all Node.js APIs" ([Node.js runtime](https://vercel.com/docs/functions/runtimes/node-js)). It says nothing about native addons, the operating system or the CPU architecture. I read or searched the Node.js runtime, Node.js versions, advanced Node configuration, Functions limitations, Fluid compute, configuring runtime and Functions API reference pages, and searched the docs index. None says anything about native addons in functions, the libc, or the CPU architecture. The build image page names Amazon Linux 2023 for builds, not for functions ([build image](https://vercel.com/docs/builds/build-image.md)).
- The limitations page says the 250 MB uncompressed limit is "enforced by AWS" ([Functions limitations](https://vercel.com/docs/functions/limitations)). That is the only text I found that ties functions to AWS Lambda, and it does not name the Lambda runtime image.
- The limitations page also shows packages that ship binaries running in functions. Its Puppeteer section deploys `@sparticuz/chromium`, which ships a compressed Chromium executable, and says Next.js "keeps `puppeteer-core` and `@sparticuz/chromium` out of the server bundle by default". That is an executable, not a Node addon, so it is only partly relevant.
- A Vercel docs page for `libfx` is the closest statement. It says "`libfx` includes its native addon and Vercel's World, so you don't install anything else", gives `vercel deploy` as the deploy step, and has `withDurableHarness` keep "libfx's native addon out of the server bundle" on Next.js ([Running fx durably on Vercel](https://vercel.com/docs/agent-harnesses/fx)). The npm package for `libfx` 0.0.19 ships its addon as `optionalDependencies` for four targets: darwin x64, darwin arm64, linux x64 gnu and linux arm64 gnu. It has no musl and no Windows package. That is the same per-platform shape as gnomon's, and it suggests, without stating it, that Vercel functions are glibc Linux on x64 or arm64. It is Vercel's own product on a Vercel page, so it counts as first-party evidence that this pattern deploys. It is not eve, and it is not a general guarantee.
- Vercel's Node versions page uses `26.x` in its `engines` example. eve's changelog says new projects pin `engines.node` to `26.x` so Vercel deploys them on `nodejs26.x`, and the npm package says `>=24`. gnomon's package needs Node 24 or later (raised from 20.17), so the floors do not conflict (already in eve-memory.md).

### What gnomon's loader does that matters here

I read `crates/gnomon-node/native.js`, which napi-rs generated. It chooses a package by platform, and on Linux it first decides glibc or musl: it reads `/usr/bin/ldd`, then falls back to `process.report`, then to running `ldd --version` in a child process. It then does `require('./gnomon.linux-x64-gnu.node')` and falls back to `require('gnomon-ai-linux-x64-gnu')`. The `require` strings are literals, which a static tracer can follow, and a bundler that does not mark `gnomon-ai` as external would try to resolve every platform's package. This is why the package has to be listed in `build.externalDependencies`. Whether the function image answers those libc probes as the loader expects is something only a run can show.

### What only a test could settle

None of these has a primary-source answer. Each needs one deployment of an eve agent that lists `gnomon-ai` in `build.externalDependencies` and calls a trivial binding method.

1. Whether the function image loads `gnomon-ai-linux-x64-gnu` or `gnomon-ai-linux-arm64-gnu`. That covers its glibc version against the 2.28 floor, and whether the libc probes above report glibc.
2. Whether the hosted output contains the platform package and its `.node` file. npm installs only the optional package that matches the build machine, and eve's post-build check does not look for it. The output has to be listed, or the function has to run, to know. A pnpm or monorepo layout adds symlinks that eve's fixtures cover only for plain JavaScript.
3. Whether the function's CPU architecture matches the build's. Vercel's pages do not state either one for functions.
4. Whether the addon fits under the size limit and what it adds to cold start. I did not build the addon here, and the limitations page gives 250 MB uncompressed, or 5 GB with large functions (beta).
5. How the pool and the process-wide Tokio runtime (ADR-0016) behave when Fluid compute freezes and resumes an instance. eve-memory.md already lists this as unmeasured.

## 5. What this changes in the earlier notes

- The first "Not confirmed" item of `deep-agents-memory.md` (store authorization handlers) and the second (claims on `rt.server_info.user`) now have answers for the local Agent Server. The production core remains unread.
- The first item of eve-memory.md's "Not confirmed" list (native addon on Vercel) is narrower: eve's docs and Vercel's `libfx` page point toward yes, and a deployment test is still the only way to turn "expected to work" into "works". The consumer guide's row for Vercel Functions already says that.
- For ADR-0018, the shape of the user object matches what the ADR's claim path expects (`app_metadata.tenant_id` as a nested key), and the Agent Server passes no token to a backend unless the deployment's own authenticate function does. Whether a backend trusts claims it is handed, as a binding does, or asks a gnomon server to verify a token is still the open question in eve-memory.md and deep-agents-memory.md.

## Not confirmed

- The production Agent Server (Postgres and the gRPC core). I ran only `langgraph dev`, so the claim that the store handlers never apply to in-graph calls rests on the Python source plus that run. I did not read or run a Postgres-backed deployment.
- A custom `BackendProtocol` reading `server_info.user`. I ran `StoreBackend`, which uses the same `get_runtime()` path, and not a custom class.
- JS graphs on Agent Server: the type allows arbitrary keys, and the JS sidecar's store route is a passthrough. I ran no JS graph.
- Whether LangChain intends the store-auth page to describe in-graph calls. I found no issue or release note either way.
- Whether Vercel Functions use AWS Lambda images, which libc and which CPU architecture they have, and whether they load a native addon. Vercel's pages do not say. The evidence is the "enforced by AWS" sentence and the `libfx` page.
- What Nitro does when it traces a package that has per-platform optional dependencies. I read eve's side and the `nf3` and `@vercel/nft` pages, and I did not run a build.
- Whether eve's own hosted output on Vercel runs `libfx`-style addons. I found no eve code or docs that mention `libfx`.
