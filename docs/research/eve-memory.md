# Research: how gnomon could back eve's memory

Checked on 2026-12-09 against eve 1.10.0 (npm `eve`, published 2026-12-07), `ai` 7.1.3, and the `vercel/eve` repository at commit `2f7085a2` on `main`. The note uses the glossary's vocabulary where it applies. It lays out what eve offers a third-party memory store, what constrains an adapter, how other memory services plug into the AI SDK and into eve, and what a design interview has to settle. It does not decide the design.

## The question

Vercel's eve framework runs durable AI agents. What is eve's model for memory, state and persistence, and what extension points would let gnomon act as its memory layer? Does gnomon itself need to change for that?

Constraints already fixed on the gnomon side:

- gnomon is reached through the Rust crate, the Python package, the npm package `gnomon-ai`, the HTTP API or MCP. The npm package runs the Rust core in the caller's process and starts no background task (ADR-0016). The HTTP API is RPC-style POST (ADR-0017). MCP runs over Streamable HTTP and stdio and verifies the caller's JWT (ADR-0019).
- Every call runs as a caller under row-level security. A binding trusts the claims it is given, so the application must verify them first. The server verifies a bearer token itself ([consumer guide](../consumer-guide.md)).
- Tenant and Scope come from `app_metadata.tenant_id` and `app_metadata.scopes` in the claims, unless the deployment replaces the SQL functions (README, "Claims, Scopes and who recorded an Episode").
- The bindings and the HTTP API write only through Episodes and the Pipeline. They do not expose `create_node`, `write_edge` or `register_kind` ([consumer guide](../consumer-guide.md#the-interfaces)).
- gnomon must run on Supabase and DigitalOcean managed PostgreSQL (ADR-0023).

Evidence rules for this note. Every claim about eve cites a primary source: the official docs at eve.dev, the `eve` package from npm, the `vercel/eve` repository, or Vercel's and the AI SDK's own docs. I downloaded the `eve@1.10.0` tarball and read the documentation bundled in it and its type declarations. I diffed the memory pages against `main` on GitHub, and only their front matter differs. Facts about other memory packages come from their published npm packages and READMEs, and the AI SDK's memory page. Statements that are my analysis are marked "Analysis" and sit in section 8. Anything I could not confirm is marked unconfirmed and collected at the end.

## Short answer

- eve is a TypeScript framework from Vercel for durable backend agents. The npm package is `eve`, version 1.10.0, Apache-2.0, Node 24 or later, source in `packages/eve` of [vercel/eve](https://github.com/vercel/eve), docs at [eve.dev/docs](https://eve.dev/docs). Version 1.0.0 shipped on 2026-11-15, so the memory API is under a month old at 1.x.
- eve has a first-class memory API. A memory slot is a file under `agent/memory/` that pairs a `MemoryProvider` with a scope function. A provider is an object with a required `recall["turn.started"]` handler and optional `capture["turn.completed"]`, `capture["compaction.requested"]` and `tools()` handlers ([Build a memory provider](https://eve.dev/docs/memory/custom-provider)). Any store that reads and writes under the slot's scope key can back one. The docs name "a Postgres table, a vector index, or an HTTP API" as examples ([Choose a memory provider, Build your own](https://github.com/vercel/eve/blob/main/docs/memory/_parts/memory/providers.mdx)).
- Six third-party providers already ship for it (Supermemory, Upstash AgentKit, Kybernesis Arcana, Hindsight, memco and claude-mem), beside eve's built-in file memory. All run as TypeScript in the app runtime. A gnomon provider would be another, and eve has a registry (`eve add memory/<name>`) that third parties can host ([Install integrations](https://eve.dev/docs/install-integrations)).
- Conversation and execution state are separate from memory. Every session runs as one workflow on the Workflow SDK, stored in a "world" (Vercel Workflow on Vercel, SQLite locally, or Postgres when self-hosted). A self-hoster can swap the world, but only with an experimental setting, and a world stores workflow records, not memory ([Workflow worlds](https://eve.dev/docs/guides/deployment/workflow-worlds)).
- eve scopes memory by a function of the verified caller, so tenant isolation is the application's job. eve hands the provider an opaque scope key and the raw scope value. It does not hand over the caller's token. The `SessionAuthContext` type has no token field, so a provider cannot forward the end user's JWT to a gnomon server (section 6).
- A native Node addon is a plausible fit but untested. eve bundles `agent/` code and lets a project keep named packages external through `build.externalDependencies`, and its extension docs name "a native addon" as a reason to do so. Vercel documents the Node runtime as supporting "all Node.js APIs" but says nothing about native modules or libc. gnomon's own guide already says the same (section 5).
- eve's recall is "now" only. It has no as-of parameter, no Valid time and no notion of correction or retraction. gnomon's bi-temporal reads would need a gnomon-specific tool to be reachable by the model (section 8).

## 1. What eve is and where it lives

| Item | Fact | Source |
| --- | --- | --- |
| Package | `eve` on npm. Latest 1.10.0 (2026-12-07). The `beta` tag is 0.6.0-beta.20 (2026-06-12). 1.0.0 was published 2026-11-15. | [npm registry](https://registry.npmjs.org/eve) |
| Licence and engine | Apache-2.0. `engines.node` is `>=24`. | `package.json` in the tarball |
| Source | `packages/eve` in [github.com/vercel/eve](https://github.com/vercel/eve) (public, 6,238 stars on the check date). | GitHub |
| Docs | [eve.dev/docs](https://eve.dev/docs). The same files ship in the package at `node_modules/eve/docs/`, and `docs/README.md` there says they "match the installed version exactly". | [README](https://github.com/vercel/eve#readme), `docs/README.md` |
| Peer dependencies | `ai ^7.0.172` (AI SDK), plus optional framework and tracing packages. Direct dependencies include `nitro` 3.0.261103-rc, `undici` and `rolldown`. | `package.json` |
| What it is | "A filesystem-first framework for durable AI agents." An agent is a directory of files (instructions, tools, skills, connections, channels, subagents, schedules, memory). eve compiles and runs it. | [README](https://github.com/vercel/eve#readme), [docs index](https://github.com/vercel/eve/blob/main/docs/README.md) |
| Relation to the AI SDK | eve takes AI SDK language models (`EveLanguageModel`: "every AI SDK language model satisfies it") and adapts the AI SDK's message shapes. The docs do not mention `ToolLoopAgent` or `WorkflowAgent`. eve runs its own agent loop. | [Agent config](https://eve.dev/docs/agent-config), `dist/src/shared/history-message.d.ts` |
| Stability | The upgrade guide for 1.0 lists breaking changes to memory providers (new tool-set type, capture before compaction, `visibility` removed). | [Upgrade agent files](https://github.com/vercel/eve/blob/main/docs/guides/upgrade/agent-files.md) |

## 2. Conversation state and durable execution

### What the docs say

- Work nests as session, turn and step. A session is the whole conversation and can last days. A turn is one user message and the work it triggers. A step is a saved checkpoint, by default one model call plus the inline tool calls after it ([Execution model and durability](https://eve.dev/docs/concepts/execution-model-and-durability)).
- "Every session runs as one workflow on the open-source Workflow SDK (Vercel Workflow when you deploy on Vercel). The workflow runs each turn and saves progress at step boundaries" (same page).
- A crash, timeout or redeploy resumes from the last completed step. A completed step is replayed from its recorded result. An interrupted step runs again, and "recovery doesn't make external effects exactly-once" (same page).
- Conversation history inside a session is "append-only" (same page). It is part of the session's checkpoint.
- A Workflow world "stores each run's event log, step results, pending input, and streams, and queues the work that resumes it" ([Workflow worlds](https://eve.dev/docs/guides/deployment/workflow-worlds)).

### Is it replaceable?

| Layer | Replaceable? | How | Source |
| --- | --- | --- | --- |
| Workflow storage and queue (the world) | Yes on a self-hosted deployment, not on Vercel | `experimental.workflow.world` in the root `agent.ts`. Built-in choices are local (SQLite under `.eve/.workflow-data`), Postgres (`@workflow/world-postgres`) and Vercel Workflow. Another world package must export a default factory or `createWorld()` and target the same `@workflow/*` major version, currently 5.x. | [Workflow worlds](https://eve.dev/docs/guides/deployment/workflow-worlds), [Agent config, Workflow world](https://github.com/vercel/eve/blob/main/docs/_parts/agent-config/workflow-and-retention.md) |
| Session history store | No documented interface | History lives in the checkpoint that the world stores. | Execution model page |
| Per-session working data | No | `defineState(name, initial)` returns a handle with `get()` and `update(fn)`. It "ends with the session". | [State](https://eve.dev/docs/concepts/state) |
| Cross-session context | Yes | The memory slot and provider (section 3). | [Memory](https://eve.dev/docs/memory) |

The docs say the world setting is under `experimental` and "root-only". The Postgres world needs `@workflow/world-postgres` 5.1.1 or later for atomic start hooks and 5.0.4 or later for compaction handoff.

### Retention matters for memory

- A session completes after 30 idle days by default (`limits.sessionTimeoutMs`). "Outside development, the default policy requests deletion when private and unknown-audience sessions end, if the Workflow world supports deletion" ([Sessions, runs and streaming](https://eve.dev/docs/concepts/sessions-runs-and-streaming)).
- `experimental.workflow.retention: 0` deletes run inputs, outputs and stream contents when a run ends. "Local traces, exported telemetry, and data stored by tools, channels, or model providers are not deleted" ([Agent config](https://github.com/vercel/eve/blob/main/docs/_parts/agent-config/workflow-and-retention.md)).
- The docs tell authors to use memory, not `defineState`, "for data that must outlive a session" ([Multi-tenant memory](https://eve.dev/docs/patterns/multi-tenant-memory)).

### A read-only tap on the event stream

A hook under `agent/hooks/` runs "after the agent records an event on its session stream". The docs show a hook that copies every event into the author's own Postgres table, keyed by `(session_id, line, index)`, for "copying sessions and messages to your own database". Hooks cannot add model context ([Hooks](https://eve.dev/docs/guides/hooks)). Hooks and channel handlers do not run again for events an interrupted attempt already wrote, and effects are not exactly-once (Execution model page).

## 3. The memory API

### Slots

- A slot is `agent/memory.ts` (one slot named `memory`) or `agent/memory/<slot>.ts`. "You can't use both forms in the same agent." A subagent declares its own slots. An extension cannot add slots ([Memory](https://eve.dev/docs/memory)).
- Slots are independent. Each has its own recalled context and tools.
- `eve add memory/<name>` installs a provider package and writes the slot file ([Install integrations](https://eve.dev/docs/install-integrations)).

### Signatures

These are from `dist/src/public/memory/index.d.ts` in `eve@1.10.0` ([source on GitHub](https://github.com/vercel/eve/blob/main/packages/eve/src/public/memory/index.ts)), shortened to what an adapter touches.

```ts
// eve/memory
function defineMemory(def: MemoryDefinition): DefinedMemory;
function defineMemoryProvider(provider: MemoryProvider): MemoryProvider;
function defaultNamespace(ctx: MemoryNamespaceContext): string;

interface MemoryDefinition {
  readonly description?: string;                 // prepended to every provider tool description
  readonly namespace?: string | null | ((ctx: { appRoot: string; node: string; slot: string }) =>
                         string | null | Promise<string | null>);
  readonly provider: MemoryProvider;
  readonly scope: string | null | ((ctx: MemoryScopeContext) =>
                  string | readonly string[] | null | Promise<string | readonly string[] | null>);
  readonly supersede?: "hide" | "append";        // default "hide"
}

interface MemoryScopeContext {
  readonly abortSignal: AbortSignal;
  readonly session: { readonly id: string; readonly auth: SessionAuth };
  readonly channel: InstrumentationChannel;
  readonly conversation?: ConversationContext;   // has `space` for shared places such as a Slack channel
}

interface MemoryScope {
  readonly key: string;                          // opaque, versioned digest of namespace and value
  readonly namespace: string;
  readonly value: string | readonly string[];
}

interface MemoryProvider {
  readonly recall: { readonly "turn.started": (ctx: MemoryTurnStartedContext) =>
                       MemoryRecallResult | Promise<MemoryRecallResult> };
  readonly capture?: {
    readonly "turn.completed"?: (ctx: MemoryTurnCompletedContext) => void | Promise<void>;
    readonly "compaction.requested"?: (ctx: MemoryCompactionRequestedContext) => void | Promise<void>;
  };
  readonly tools?: (ctx: MemoryToolsContext) => Promise<MemoryToolSet | null>;
}

type MemoryRecallResult =
  | { readonly messages: readonly { readonly content: string; readonly id?: string }[] }
  | null | undefined;

interface MemoryOperationContext extends SessionContext {   // session.id, session.auth, session.turn,
  readonly abortSignal: AbortSignal;                        // session.parent, session.schedule, conversation
  readonly messages: readonly ModelMessage[];               // AI SDK-shaped history for the phase
  readonly operationId: string;                             // stable per session, turn, step, phase, slot
  readonly memory: { readonly scope: MemoryScope; readonly slot: string };
}
// turn.started and turn.completed add: turn: { id: string; input: readonly ModelMessage[]; sequence: number }
// compaction.requested adds: turn: MemoryTurnContext | null;
//                            compaction: { modelId: string; usageInputTokens: number | null }

interface MemoryToolsContext {                               // channel, conversation, session, abortSignal,
  readonly memory: { readonly scope: MemoryScope; readonly slot: string };  // memory
}
type MemoryToolSet = Readonly<Record<string, ToolDefinition<any, any>>>;   // values come from defineTool()
```

`byPrincipal(ctx)` from `eve/memory/scope` returns one string per signed-in caller. It returns `null` for anonymous and runtime callers, and `local-dev` in local development ([Memory, Scope](https://eve.dev/docs/memory)).

### Call timing

| Phase | When eve calls it | On failure | Source |
| --- | --- | --- | --- |
| `scope` and `namespace` | Resolved per turn and caller, scope first. A `null` from either turns the slot off for that turn: no provider call, no tools, and no fallback to a shared scope. | n/a | [Memory](https://eve.dev/docs/memory) |
| `recall["turn.started"]` | Before the first model call of each turn. Runs again when a different caller sends a message in the session. The result is memoized per turn, principal and clear count. | A throw or an invalid result "fails the turn before the model call". | [Build a memory provider](https://eve.dev/docs/memory/custom-provider), [source](https://github.com/vercel/eve/blob/main/packages/eve/src/memory/definition.ts) |
| `tools()` | Once per turn and caller, with the same scope as recall. Called again with the same scope after a restart within the turn. eve names each tool `<slot>__<key>`. | A throw fails the turn before the model call. | Build a memory provider |
| `capture["turn.completed"]` | After a turn settles with outcome `completed`, with the finished history. | Logged. "Does not rewrite the completed turn." | Build a memory provider, source |
| `capture["compaction.requested"]` | Before compaction rewrites history. eve waits for it. | A throw "fails the compaction before it rewrites history". A compaction that fails during a turn fails the turn. | Build a memory provider, source |

From the source, not the prose: recall and capture are skipped for a caller-scoped slot while the turn has more than one person steering it (`auth.steeredBy` non-empty).

### How recalled content reaches the model

- Recalled messages become user-role messages labelled with the slot, "never as system instructions". They stay outside conversation history, so compaction never summarizes them ([Memory](https://eve.dev/docs/memory), [Context control](https://eve.dev/docs/concepts/context-control)).
- What a turn recalls stays for the rest of the session, just before that turn's input. A message with an `id` updates the earlier record with that `id`. A message without one is added and never replaced. A result of `null`, `undefined` or `{ messages: [] }` adds nothing and keeps the earlier recall ([Build a memory provider](https://eve.dev/docs/memory/custom-provider)).
- `supersede: "hide"` removes older versions when a keyed recall changes. `"append"` keeps them for prompt-cache reuse and tells the model to use the latest, until compaction succeeds.
- When the caller changes and resolves to another scope, eve removes the messages recalled for the earlier scope. "Earlier assistant replies can still contain recalled information. Use separate sessions when participants need hard isolation" ([Memory](https://eve.dev/docs/memory)).
- `clear()` on a session drops recalled messages but "not the provider's store", and the next turn recalls again.
- eve does not truncate or expire provider content. The provider owns size and retention policy.

### Rules the contract puts on a provider

From [Build a memory provider](https://eve.dev/docs/memory/custom-provider), section "Requirements":

- Partition every read and write by `memory.scope.key`. For semantic retrieval "include the key in the query itself, not as a filter after a global search".
- Treat `operationId` as an idempotency key, because eve may run a handler again.
- Treat recalled content as user-controlled data.
- Limits: namespace 1,024 UTF-8 bytes, each scope component 1,024 bytes, a scope tuple at most 16 components, combined canonical namespace and scope 4,096 bytes, and a recall message `id` 1,024 bytes.

### A tool is locked to its scope

"A tool keeps the scope it was created with, so the model can't point it at another tenant or caller." Tools follow eve's approvals and `toModelOutput` like any authored tool ([Build a memory provider](https://eve.dev/docs/memory/custom-provider), [Memory](https://eve.dev/docs/memory)).

### The built-in provider as a reference

`fileMemory()` keeps one bounded document per scope (4,000 characters recalled by default, 2,048 bytes per entry, 65,536 bytes stored). The model edits it with `save_memory` and `remove_memory`. It has no capture handler. It stores to Vercel Blob when deployed with Blob configured, and in process memory under `eve dev` ([File memory](https://eve.dev/docs/memory/file)).

## 4. Other extension points

| Mechanism | What it gives an adapter | Limit | Source |
| --- | --- | --- | --- |
| Authored tools (`defineTool`) | A typed function the model calls. `execute(input, ctx)` gets `ctx.session` (id, turn, auth, parent). | The model chooses when to call it. Nothing happens automatically. | [Session context](https://eve.dev/docs/guides/session-context) |
| MCP connection (`defineMcpClientConnection({ url, description, auth, headers, tools, approval })`) | A remote MCP server's tools. `auth` and `headers` may be functions of the session, for a per-caller token. `protocolVersionDiscovery` (default on) asks the server for its version first, which matches the 2026-07-28 specification's `server/discover`. | The model finds MCP tools with `eve__search` and calls them with `eve__tool`. No automatic recall or capture. | [MCP connections](https://eve.dev/docs/connections/mcp), [Connections](https://eve.dev/docs/connections) |
| OpenAPI connection | The same for an HTTP API with an OpenAPI document. gnomon publishes one at `/v1/openapi.json` (ADR-0017). | Same model-driven use. | [Connections](https://eve.dev/docs/connections) |
| Hooks | Run code on any session event. Good for copying the event stream elsewhere. | Cannot add text to model context. Effects are not exactly-once. | [Hooks](https://eve.dev/docs/guides/hooks) |
| `defineDynamic` | Instructions, tools, skills or models chosen per session, evaluated "before every model call". Network and database work must sit inside `ctx.memo(key, fn)` or it repeats on each model call. The memo survives a cold start. | Not a store. | [Dynamic capabilities](https://eve.dev/docs/guides/dynamic-capabilities) |
| User-role instructions | Application context kept in history. | Compaction rewrites it with history. | [Context control](https://eve.dev/docs/concepts/context-control) |
| Workflow world | Where workflow records live. | Not memory (section 2). | [Workflow worlds](https://eve.dev/docs/guides/deployment/workflow-worlds) |

## 5. Runtime constraints that affect an adapter

### Where memory handlers run

- "Model calls, tool executors, hooks, instrumentation, and connection clients also run there with full Node.js access." The "app runtime" is the workflow's runtime. The sandbox is a separate compute environment for `bash` and file tools ([Execution model](https://eve.dev/docs/concepts/execution-model-and-durability)). Memory handlers are authored code in the same app runtime.
- On Vercel, eve builds to Vercel Build Output. It runs "the web runtime", Vercel Workflow, Vercel Schedules and Vercel Sandbox ([Deploy to Vercel](https://eve.dev/docs/guides/deployment/vercel)). Self-hosted, `eve start` runs a Node server from `.output/` ([Deployment](https://eve.dev/docs/guides/deployment)).
- eve's docs never mention the Edge runtime. `engines.node` is 24 or later, and the docs say Nitro hosts eve's HTTP routes. I found no sign that an eve agent runs on Edge.

### Bundling and native modules

- Every file under `agent/` and everything it imports ships in the deployed function, and runs at instance start. The docs advise loading heavy SDKs with `await import()` inside the handler that needs them ([Deployment, Keep the bundle small](https://eve.dev/docs/guides/deployment)).
- `defineAgent({ build: { externalDependencies: [...] } })` "keeps listed packages unbundled and includes them in the hosted output" ([Agent config](https://github.com/vercel/eve/blob/main/docs/_parts/agent-config/workflow-and-retention.md)). The OpenTelemetry page uses it for `pg`. The extension author guide lists "a native addon" as a reason: packages "that must keep a normal Node.js package layout at runtime" ([author an extension](https://github.com/vercel/eve/blob/main/docs/extensions/_parts/extensions/author-extension.md)).
- Vercel says the Node.js runtime offers "complete Node.js compatibility" and supports "all Node.js APIs" ([Node.js runtime](https://vercel.com/docs/functions/runtimes/node-js)). Neither that page nor the Fluid compute page says anything about native modules or the libc of the function image. gnomon's consumer guide records the same gap: "Vercel does not document its function libc or say that native modules load, and no test has run there yet".
- gnomon's npm package ships one package per platform in `optionalDependencies` (ADR-0016) and needs Node 24 or later (raised from 20.17). eve needs Node 24 or later, so the Node floor does not conflict. Whether eve's hosted output keeps the right optional platform package is unconfirmed.

### Connections and pooling

- Vercel enables Fluid compute by default for projects created after 2025-04-23. It lets "multiple invocations share a single function instance", so a module-level client can serve several turns ([Fluid compute](https://vercel.com/docs/fluid-compute)). Vercel's `attachDatabasePool` from `@vercel/functions` exists to release idle pool clients before a function suspends ([API reference](https://vercel.com/docs/functions/functions-api-reference/vercel-functions-package)). It accepts the JavaScript pool types it lists, not gnomon's Rust pool.
- gnomon's pool is lazy, defaults to 2 connections in a binding, runs no keepalive, and replaces a connection that died while a process was frozen. The guide says to connect through a transaction-mode pooler on a serverless host and to size `max` times the instance count within the pooler's client limit ([consumer guide, Connections and the pool](../consumer-guide.md#connections-and-the-pool), ADR-0016).
- Fluid compute can place several turns in one instance, which changes how many gnomon clients and connections exist at once. Nobody has measured it with gnomon.
- Self-hosted with the Postgres world, eve's own pool defaults to 10 connections per process and queue concurrency to 50 ([Workflow worlds](https://eve.dev/docs/guides/deployment/workflow-worlds)). That is a separate database connection set from gnomon's.

### Timing inside a turn

- Recall blocks the turn's first model call. gnomon's `context` asks Search for up to three times the requested rows, reads each hit, and hands texts to a reranker ([retrieval.md](retrieval.md)). A binding's embedder and reranker are model calls over the network, so a recall's latency has gnomon's two model round trips in it.
- `add_episode` with `wait: true` runs the Pipeline's stages in the call. Each stage may take up to `stage_deadline` (300 seconds by default), and gnomon has no deadline of its own for the whole call ([consumer guide, Cancellation and deadlines](../consumer-guide.md#cancellation-and-deadlines)). With `wait: false` it returns once the Episode is stored, and `run_queue` must run elsewhere.
- eve documents no time limit for a capture handler. Section "Not confirmed" covers it.

### HTTP or MCP

Facts only. The choice is a design question.

- A memory provider is TypeScript running in the app runtime, so it may call the gnomon binding in process, call `POST /v1/context` and the other routes with `fetch`, or call the MCP endpoint with an MCP client library. Supermemory's and Upstash's eve providers use HTTP SDKs, and Hindsight's talks to a server (section 7).
- The MCP route exposes `context`, `search`, `get_as_of`, `traverse`, `citations`, `add_episode`, `retract_episode` and optionally `erase_episode` (ADR-0019). It returns "only the text" for `context`, "because its reader is a model" (ADR-0016). The HTTP API returns rows and text.
- eve's MCP connection is the model-driven path. Its tools are found and called by the model, and nothing is recalled or captured automatically. Only a memory provider gets the `recall` and `capture` timing in section 3.
- gnomon's MCP route needs a token whose `aud` is the server's `mcp_audience` and whose issuer the server trusts (ADR-0019). eve's MCP `auth` function can supply a per-caller `getToken` ([MCP connections](https://eve.dev/docs/connections/mcp)).

## 6. How identity flows through an eve agent

### What eve knows about the caller

- Route auth runs at the channel boundary before any model work. `eveChannel({ auth })` takes an ordered list of `AuthFn`s. Each returns a `SessionAuthContext`, returns null to skip, or throws an `HttpError`. If all skip, the request gets 401. eve "fails closed" in production ([Authentication](https://eve.dev/docs/guides/auth-and-route-protection)).
- Built-in verifiers are `vercelOidc()`, `oidc({ issuer, audiences })`, `jwtHmac()`, `jwtEcdsa()`, `httpBasic()`, `localDev()` and `none()`. A custom `AuthFn` can map any session or API key to a caller.
- The caller type is, from `dist/src/channel/types.d.ts`:

```ts
interface SessionAuthContext {
  readonly attributes: Readonly<Record<string, string | readonly string[]>>;
  readonly authenticator: string;
  readonly issuer?: string;
  readonly principalId: string;
  readonly principalType: string;   // "user", "service", "runtime", ...
  readonly subject?: string;
}
interface SessionAuth {
  readonly current: SessionAuthContext | null;     // the caller of the active turn
  readonly initiator: SessionAuthContext | null;   // the caller that started the session
  readonly steeredBy?: readonly SessionAuthContext[];
}
```

- `oidc()` copies string and string-array claims other than `aud`, `exp`, `iat`, `iss`, `jti`, `nbf` and `sub` into `attributes`, and sets `principalType: "service"` and `principalId` to `<iss>:<sub>`. A custom `AuthFn` is needed to mark a person as `"user"` ([Authentication](https://eve.dev/docs/guides/auth-and-route-protection)).
- Memory scope functions, memory handlers, tools, hooks and connection `auth` and `headers` resolvers all see `session.auth` ([Session context](https://eve.dev/docs/guides/session-context)).

### Tenant

- eve has no Tenant concept. The docs' multi-tenant example reads `caller.attributes.tenantId` and returns a tuple `[tenantId, principalId]` as the scope. The attribute name is the application's own choice ([Multi-tenant memory](https://eve.dev/docs/patterns/multi-tenant-memory)).
- eve says "Route auth doesn't check who may use a session, and eve adds no per-session access list." The application must authorize per user, tenant and session ([Authentication, What reaches ctx.session.auth](https://github.com/vercel/eve/blob/main/docs/guides/_parts/auth-and-route-protection/forwarded-identity-and-tool-auth.md)).
- Shared places have an identity of their own. `ctx.conversation.space` has `id` (such as `slack:T0123:C0456`), `type` (`direct` or `shared`), optional `visibility` and `workspaceId` ([Memory](https://eve.dev/docs/memory)).

### Non-user callers

- A session started by a top-level schedule runs as `principalId: "eve:app"`, `principalType: "runtime"`. `byPrincipal` returns null for it, so memory is off unless the author writes another scope function ([Session context](https://eve.dev/docs/guides/session-context), [Memory](https://eve.dev/docs/memory)).
- Subagents start with no inherited state. `session.parent` is set in a child session. Supermemory's provider skips automatic capture for child sessions and scheduled runs by default, using `session.parent` and `session.schedule` ([provider source](https://github.com/supermemoryai/eve-supermemory)).
- With `forwardPrincipal`, one eve deployment can send its user's identity to another. The receiver must opt in with `trustedForwarders`, and "only identity metadata reaches the receiver, never tokens or credentials".

### What an adapter does not get

- `SessionAuthContext` has no field for the inbound bearer token, and the docs say eve passes metadata, not tokens, between deployments. I found no documented way for a memory handler to read the end user's raw JWT. A gnomon server that wants a verified token therefore needs one the adapter obtains another way, and a gnomon binding needs claims the adapter builds from `auth.current`.
- For outbound calls eve's own pattern is `auth: (ctx) => ({ principalType: "user", getToken })`, where the author's code produces a token per caller ([Connections, Per-caller auth and headers](https://eve.dev/docs/connections)). A static `getToken` works for an app-level credential.

## 7. Precedent: memory services in the AI SDK and in eve

The AI SDK's own page lists three approaches: provider-defined tools, memory providers, and custom tools ([AI SDK, Memory](https://ai-sdk.dev/docs/agents/memory)). It lists Letta, Mem0, Supermemory, Hindsight, MongoDB, Redis Agent Memory and Upstash AgentKit. It does not list Zep, though Zep ships its own package.

| Package | Version | Mechanism | Identity binding | Failure behaviour | Source |
| --- | --- | --- | --- | --- | --- |
| `@mem0/vercel-ai-provider` | 3.0.3 | A language model wrapper. `createMem0(...)` returns a model whose `doGenerate` first calls `addMemories`, then retrieves memories and prepends them as a system message. Standalone `addMemories`, `retrieveMemories` and `searchMemories` exist. | `user_id` in the model's settings, set by the caller per request | Errors are logged and the call continues | [integrations/vercel-ai-sdk](https://github.com/mem0ai/mem0/tree/main/integrations/vercel-ai-sdk), [npm](https://www.npmjs.com/package/@mem0/vercel-ai-provider) |
| `@getzep/zep-vercel-ai` | 1.0.0 | Three layers: `createZepMiddleware` (AI SDK `LanguageModelMiddleware` that injects Zep's context block on each new user turn, optional `persist`), helpers (`getZepContext`, `persistZepTurn`, `createZepOnFinish`) and `createZepTools`. Backed by Zep's temporal knowledge graph. | `userUuid` and `threadUuid` created once with `createZepUserAndThread` and stored by the application | "A Zep outage degrades to 'no memory' and never crashes the host call" | [integrations/vercel-ai](https://github.com/getzep/zep/tree/main/integrations/vercel-ai/typescript), [Zep docs](https://help.getzep.com/vercel-ai-memory) |
| `@letta-ai/vercel-ai-sdk-provider` | 1.4.0 | A language model that talks to a Letta agent. Memory lives in Letta's agent runtime, not in the AI SDK call. | `providerOptions.letta.agent.id` | Not examined | [README](https://github.com/letta-ai/vercel-ai-sdk-provider), [AI SDK memory page](https://ai-sdk.dev/docs/agents/memory) |
| `@supermemory/tools` | 3.2.0 | `supermemoryTools(apiKey, { namespace })` returns AI SDK tools. `withSupermemory(model, opts)` wraps a model (`wrapVercelLanguageModel`) to inject memory. | A `namespace` option. "Without it, every user shares one namespace." | Tool results carry `{ success: false, error }` | [supermemory repo](https://github.com/supermemoryai/supermemory), [npm](https://www.npmjs.com/package/@supermemory/tools) |
| `@supermemory/eve` | 0.3.0 | An eve provider. `recall` loads a profile and an optional auto-search into two keyed messages. `capture["turn.completed"]` records the turn. `tools()` returns search, remember, forget and document tools. | `scope.key` becomes the Supermemory namespace | A recall failure is caught and logged, so the turn still runs | [eve-supermemory](https://github.com/supermemoryai/eve-supermemory) |
| `@vectorize-io/hindsight-eve` | 0.3.1 | An eve provider. One Hindsight bank per eve scope. Recall each turn, automatic retain after each turn, plus a `hindsight__reflect` tool. | One bank per scope key | Not examined | [hindsight repo](https://github.com/vectorize-io/hindsight/tree/main/hindsight-integrations/eve), [eve docs](https://eve.dev/docs/memory) |
| `@upstash/agentkit-eve` | 0.22.0 | An eve provider (`redisMemory`). Ranked Redis Search recall, user-message capture by default, tools to save, search, read past sessions and forget. | Scope key | Not examined | [agentkit repo](https://github.com/upstash/agentkit/tree/main/packages/eve), [eve docs](https://eve.dev/docs/memory) |

Patterns that repeat:

- Outside eve, memory reaches the AI SDK in three ways: a wrapped model or middleware, explicit helper calls around `generateText`, and tools the model calls. Inside eve the same services use the slot, because it gives them recall and capture at fixed points.
- Every service passes identity as a string chosen by the application, such as `user_id`, a namespace or a bank. None verifies the end user's token itself.
- Zep is the closest precedent in shape, because it is a temporal knowledge graph. Its integration still reduces to "inject a context block before the turn, store the turn after it, offer search and write tools". I found no AI SDK memory integration that exposes valid-time reads to the model.
- A failed recall degrades to no memory in Zep's package and Supermemory's eve provider. In eve a throwing recall fails the turn, so a provider that wants to degrade must catch.

## 8. What maps onto a bi-temporal graph, and what does not

This section is my analysis, not cited fact. It uses section 3's contract and the glossary.

### What maps naturally

- `recall["turn.started"]` and Context. Context returns Search results and As-of reads within a token budget, as typed rows and formatted text. A recall handler could pass `turn.input` as the query, take `context`'s text, and return it as messages. Row identity gives stable `id`s: a recalled Node or Edge keyed by its ID would let eve's keyed-update rule replace an older Version's text with a newer one, which fits a graph whose Versions change.
- `capture["turn.completed"]` and Episodes. A finished turn, or its user and assistant messages, is an Episode. Its Reference time is the turn's time, not the time gnomon records it. The Pipeline derives Versions, with Valid time taken from what the source states. gnomon's `add_episode` is resumable by Episode ID (ADR-0011), and a reused ID with different content has its own error code (ADR-0017). That pairs with eve's stable `operationId`, if the IDs can be made compatible.
- `capture["compaction.requested"]` and Episodes. eve waits for this handler and fails the compaction if it throws. It is the point at which detail the summary will lose can be saved as Episodes first.
- `scope` and Tenant plus Scope. eve's scope tuple `[tenantId, principalId]` has the same two-level shape as gnomon's Tenant and Scope. A Scope is "an opaque key", and eve's `scope.value` is a string tuple.
- A shared space and one Scope. `conversation.space.id` is a stable key for a team channel. A Summary or Community belongs to one Scope and cites only Episodes of that Scope, so a channel Scope gives channel-level Summaries.
- Tools locked to a scope and gnomon calls under claims. eve builds a provider's tools with the scope fixed, and gnomon runs every call as a caller under row-level security. Both refuse to let the model name the tenant.
- A forget tool and Retraction or Erasure. A tool such as `memory__retract` maps to `retract_episode`, which leaves history readable in As-of reads. A person's request to delete maps to `erase_episode`, which MCP offers only when `mcp.erasure` is on.
- Provenance. A recalled row can carry its Citations, so the model and the user can see which Episode said it. eve's instrumentation records `id` per recalled record ([Memory](https://eve.dev/docs/memory)).

### What does not map, or maps awkwardly

- No time in eve's recall. Memory handlers receive no clock and no as-of input. Valid time, Recorded time and As-of reads have no home in the contract. The model could reach them only through an extra provider tool (for example `memory__as_of`) or an MCP connection to `get_as_of`.
- Recall is relevance by turn input, and recalled records persist for the session. A fact recalled in turn 2 stays in the prompt in turn 40 even if gnomon recorded a Correction or End of validity meanwhile, unless a later recall returns the same `id`. A bi-temporal store knows the fact changed. eve's slot does not learn that unless the provider recalls it again. `supersede: "hide"` keeps one copy per `id`. An Edge or Node that stopped being current would need the provider to return a replacement or tombstone text for its `id`.
- Writes are asynchronous and model-driven inside gnomon. The bindings and HTTP API offer `add_episode` only. A "save this" tool is an Episode, and extraction happens through the Pipeline's model calls, which may run for minutes. A `save_memory` tool cannot confirm what became a Version. eve's file memory, by contrast, saves exactly the entry the model wrote.
- The Ontology. Kinds must exist before the Pipeline can write typed Versions. `register_kind` is not in the bindings, the HTTP API or MCP. An eve application that expects zero setup cannot supply an Ontology from the model.
- Serverless and the queue. With `wait: false` the stages need `run_queue` from a scheduled function. ADR-0016 says the bindings start no timer of their own. eve has schedules, and a gnomon server can run its own worker, but the eve side needs to run something.
- Delivery semantics. eve may run a handler again with the same `operationId`, and its own docs say effects are not exactly-once. gnomon's `add_episode` is resumable by Episode ID (ADR-0011). Whether an eve `operationId` can serve as an Episode ID is a design question (section 9).
- Compaction versus gnomon Summaries. eve compacts history into a summary and keeps recalled messages outside it. gnomon also derives Summaries and Communities. Two summarizers act on overlapping text, and neither knows about the other.
- Scope fan-out. One eve slot has one scope. A user who should see personal and team memory needs two slots, each with its own tools prefixed by the slot name. gnomon's claims can list several Scopes. Whether one Search or Context call spans them is something to confirm in gnomon, not eve.
- Naming collision. eve's "scope" is who shares a slot and "namespace" is the application domain. gnomon's Scope is one key below a Tenant. The two do not line up one to one, so the mapping needs a written rule.

## 9. Questions a design interview must settle

Grouped by who decides.

### What eve role gnomon plays

1. Is gnomon an eve memory provider (recall and capture at fixed points), an MCP connection the model calls, a set of authored tools, or a mix? The first is the only one that recalls automatically.
2. If it is a provider, does it also expose tools (`search`, `as_of`, `retract`, `erase`)? Which ones, and does a write tool need eve's `approval` (human approval) before it runs?
3. Is the unit published as an npm package (`@gnomon/eve` or inside `gnomon-ai`) with an `eve add memory/gnomon` registry entry? eve asks authors to "open an issue and get maintainer agreement" before adding to the official registry ([Install integrations](https://eve.dev/docs/install-integrations)).

### Transport and runtime

4. In process through the npm binding, over HTTP to `gnomon serve`, or MCP? Section 5 lists the facts. The binding path depends on a native addon loading in eve's hosted output on Vercel, which nobody has tested.
5. Who verifies what? A binding trusts the claims it is given, and eve has already verified the caller at route auth. Does the adapter build claims from `session.auth.current`, or does the application sign a token that gnomon's server verifies?
6. If the server verifies a JWT, who holds the signing key and which issuer entry does gnomon list? A per-caller `getToken` in eve's style needs a minting step. gnomon's worker issuer is for queue routes and is refused on user routes (ADR-0018).
7. What is the recall latency budget before the first model call, given the embedder and reranker round trips? What does the adapter do when gnomon is slow or down: throw (fails the turn in eve) or return null (no memory)?
8. How many gnomon clients and connections can exist at once under Fluid compute, and how does `[pool] max` combine with a transaction-mode pooler?

### Identity

9. Where does the Tenant come from? eve has no Tenant, so the application must put one in `attributes.tenantId` or similar. What does the adapter do when it is missing: return null scope (memory off), as eve's docs do?
10. How do eve's `scope.value`, `scope.key` and `namespace` become gnomon's Tenant and Scope? The key is "a versioned digest" and the default namespace changes with the Vercel project, environment and preview branch, so a deployment that keeps eve's defaults loses memory across previews. Does gnomon use the raw tuple, the digest or a fixed `namespace`?
11. What is `sub` (`recorded_by`) for an Episode captured from a shared channel space, where several people spoke? eve skips caller-scoped capture while several people steer a turn.
12. What about non-user callers (schedules, subagents, `service` principals)? `byPrincipal` turns memory off for them. Is that right for gnomon, or does a team or system Scope want writes from them, perhaps through a worker caller?

### Mapping

13. What is recalled: Context text only, or rows with stable `id`s so eve's keyed update replaces stale Versions? How does the adapter retire a recalled record when its Version ends or is corrected?
14. What does the adapter pass as known-at and valid-at for recall? A fixed "now" at turn start, or something else? Memory handlers get no clock, so the adapter takes its own time, and a replayed handler could differ.
15. What becomes an Episode in capture: the whole turn, only user messages, only the assistant's reply, or tool results? What are its Reference time, Authority and recorded-by? Does the adapter skip child sessions and scheduled runs like Supermemory's?
16. Can `operationId` (a string prefixed `eve-memory-operation-v1`) serve as the Episode ID, or does the adapter map it to one?
17. Does capture wait for the Pipeline (`wait: true`) or return at once (`wait: false`)? If at once, what runs `run_queue`: an eve schedule, a gnomon server worker or the next call?
18. Who registers the Ontology, and when? Can the adapter assume a deployment already did?
19. Which write and delete tools may the model see? Retraction keeps history, and Erasure does not. Erasure sits behind `mcp.erasure` on MCP and needs a grant to run in a binding. Does eve's `clear()` or session end have any effect on gnomon (the docs say a provider's store stays)?
20. How does the model reach As-of reads, if at all? Is a tool such as `memory__as_of` worth its cost in tool descriptions?

### Changes to gnomon itself

Facts so far point to none being required for a first adapter that calls `context` and `add_episode` through the existing interfaces. Candidates a design interview may raise, each unconfirmed as a need:

21. A documented, stable mapping from an external operation ID to an Episode ID, if `operationId` cannot be used directly.
22. A way to ask Context for rows by stable ID, or for a "what changed since" read, so a keyed recall can retire ended Versions.
23. A Tenant and Scope claim path that an eve adapter can set without minting a JWT, such as a documented in-process claims shape for non-token callers. The binding's `as_user(claims)` already accepts this.
24. Documented limits and tests for `add_episode` inside a time-bounded host, and an eve-side hook point for `run_queue`.
25. Whether a Scope should be spelled with characters eve's scope strings can contain (eve allows up to 1,024 bytes per component).

## Not confirmed

- Whether a native Node addon such as `gnomon-ai` loads inside an eve agent deployed to Vercel. Vercel's pages do not say. eve's `externalDependencies` and its extension guide name native addons as a supported reason, but no one has run gnomon there. Whether the per-platform optional package is included in the hosted output is also untested.
- Whether eve's Vercel functions run on Fluid compute, and with which Node version. eve's docs do not say. Vercel's pages say Fluid compute is on by default for projects created after 2025-04-23.
- Whether an eve agent can run on the Edge runtime. The docs are silent and `engines.node` is 24 or later. I treated the answer as no and did not test it.
- How long eve lets a `capture["turn.completed"]` handler run, and whether the step waits for it. From the source I read, the capture effect is not marked blocking (the compaction one is), and a failure is logged. I did not read the code that runs non-blocking effects.
- Whether the recall memo survives a cold start. The source memoizes recall per turn and principal through the same `memo` as dynamic values, and the dynamic docs say a memo survives a cold start ([Dynamic capabilities](https://eve.dev/docs/guides/dynamic-capabilities)). I did not test it.
- Whether `@workflow/world-postgres` and gnomon can share one database. The world creates its own schema through its `bootstrap` command. gnomon uses the `gnomon` schema. I did not read the world's migrations.
- Whether wrapping an eve model in an AI SDK middleware, as Mem0, Zep and Supermemory do, works in eve. eve accepts any AI SDK language model, but the docs do not describe middleware, and such a wrapper would not see eve's session identity.
- The Workflow SDK's own documentation (workflow-sdk.dev). I read what eve says about it, not the SDK's pages.
- The internals of Mem0 (only the 3.0.3 client package, partly), Letta (README and part of the source), Zep (README and docs excerpt), Hindsight's and Upstash's eve providers (npm package metadata and eve's description, not their source). Only `@supermemory/eve` was read in full.
- Whether the eve memory API will stay as it is. It changed at 1.0.0 and eve published ten minor releases between 2026-11-15 and 2026-12-07.
- How eve's MCP client behaves against gnomon's MCP endpoint (tool discovery through `eve__search`, `server/discover`, the audience check). eve's docs describe the client. Nobody has connected the two.
- The latency and load of a gnomon recall inside an eve turn. gnomon's performance suite does not time `context` ([retrieval.md](retrieval.md)).
