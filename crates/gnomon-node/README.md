# gnomon-ai

The Node package of [gnomon](https://github.com/matthew-a-gordon/gnomon-ai), a bi-temporal knowledge graph for agentic AI systems, stored in plain Postgres. It runs gnomon's Rust library in your process as a native addon.

Every Version in gnomon carries two times: when it was true in the world, and when gnomon came to know it. A correction writes a new Version instead of overwriting the old one, every belief traces back to the Episode it came from, and Postgres row-level security keeps Tenants apart.

The package needs Node 20.17.0 or later. npm installs the prebuilt addon for your platform: Linux (x64 and arm64, glibc or musl), macOS on arm64 or Windows on x64.

```sh
npm install gnomon-ai
```

Before the first call, install gnomon's schema in your database. The [README](https://github.com/matthew-a-gordon/gnomon-ai/blob/main/README.md) says how.

## A first call

```js
const gnomon = require('gnomon-ai')

// One client per process, at module scope. It reads the configuration and
// opens no connection. The connection string comes from GNOMON_DATABASE_URL.
const client = new gnomon.Client('gnomon.toml')

async function answer(claims, question) {
  // `claims` are the user's JWT claims, after your application has verified
  // the token. Pass all of them, unchanged.
  const caller = client.asUser(claims)
  await caller.addEpisode({
    scope: 'support',
    content: 'Ada moved the launch to 3 March.',
    reference_time: '2026-12-04T09:00:00Z',
  })
  const context = await caller.context({ query: question })
  return context.text
}
```

`gnomon.toml` names the models gnomon calls:

```toml
[models.main]
adapter = "openai"
base_url = "https://api.openai.com/v1"
model = "your-main-model"
api_key_env = "OPENAI_API_KEY"

[models.small]
adapter = "openai"
base_url = "https://api.openai.com/v1"
model = "your-small-model"
api_key_env = "OPENAI_API_KEY"
```

`new gnomon.Client()` also takes an object in place of the path, or `null` to read the configuration from `GNOMON_*` environment variables alone. Its second argument holds `databaseUrl` and `tls`.

## The calls

Each call is a method of a `Caller` that returns a Promise.

- The Pipeline calls: `addEpisode`, `maintain` and `context`. `addEpisode` waits for its stages unless the request says `wait: false`.
- The Store calls beside them: `getAsOf`, `traverse`, `search`, `citations`, `listNodeEpisodes`, `retractEpisode`, the Erasure calls, Kind registration, and `kindSchemas` for generating your own types from the Kinds.
- The queue: `client.asWorker(tenant, scope)` gives a caller for `runQueue` and `countDue`.

A request is the matching HTTP request body, with the same snake_case keys, and the result is the response body. `OPERATIONS` maps each method to its operation. A failed call throws a `GnomonError` whose `code` is the stable error code. Its `message` is a public detail that is safe to show to your own users: for the codes `database`, `invalid_connection`, `forbidden` and `conflict` it is a fixed text, and the full text, which can name a host, a table or a value from a request, is on `private_detail` for you to log. Only the server's surfaces raise `unauthenticated` and `rate_limited`, so this binding never throws them.

Dropping a Promise does not cancel the call: the Rust work runs to its end. Bound long work with the deadlines the calls take, such as `deadline_ms` on `runQueue`.

## Before you deploy

Read the [consumer guide](https://github.com/matthew-a-gordon/gnomon-ai/blob/main/docs/consumer-guide.md). It covers:

- which hosts run this package and which need the gnomon server, such as Cloudflare Workers and Supabase Edge Functions;
- verifying the token before `asUser`, because gnomon trusts the claims it is given, with a Supabase Auth example, and keeping the Tenant in `app_metadata`, never in `user_metadata`;
- the deadlines that bound each call, since a Promise cannot be cancelled;
- running the queue with `runQueue` when you pass `wait: false`, the pool settings, and the grants Erasure and Kind registration need.

## Licence

Apache-2.0.
