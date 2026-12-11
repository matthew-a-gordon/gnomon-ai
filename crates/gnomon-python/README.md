# gnomon-ai

The Python package of [gnomon](https://github.com/matthew-a-gordon/gnomon-ai), a bi-temporal knowledge graph for agentic AI systems, stored in plain Postgres. It runs gnomon's Rust library in your process.

Every Version in gnomon carries two times: when it was true in the world, and when gnomon came to know it. A correction writes a new Version instead of overwriting the old one, every belief traces back to the Episode it came from, and Postgres row-level security keeps Tenants apart.

The package needs Python 3.12 or later. Wheels are built for Linux (x86_64 and arm64, glibc 2.28 or later or musl), macOS on arm64 and Windows on x64.

```sh
pip install gnomon-ai
```

Before the first call, install gnomon's schema in your database. The [README](https://github.com/matthew-a-gordon/gnomon-ai/blob/main/README.md) says how.

## A first call

```python
import asyncio

import gnomon

# One client per process, at module scope. It reads the configuration and
# opens no connection. The connection string comes from GNOMON_DATABASE_URL.
client = gnomon.Client("gnomon.toml")


async def main(claims: dict) -> None:
    # `claims` are the user's JWT claims, after your application has verified
    # the token. Pass all of them, unchanged.
    caller = client.as_user(claims)
    await caller.add_episode(
        "support",
        "Ada moved the launch to 3 March.",
        "2026-12-04T09:00:00Z",
    )
    context = await caller.context("When is the launch?")
    print(context["text"])


# verified_claims: the claims of a token your application has verified.
asyncio.run(main(verified_claims))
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

`gnomon.Client` also takes a dict in place of the path, or `None` to read the configuration from `GNOMON_*` environment variables alone.

## The calls

Each call is a method of a `Caller`, with an async form and a sync form whose name ends in `_sync`. The sync form refuses to run in a thread with a running event loop.

- The Pipeline calls: `add_episode`, `maintain` and `context`. `add_episode` waits for its stages unless you pass `wait=False`.
- The Store calls beside them: `get_as_of`, `traverse`, `search`, `citations`, `list_node_episodes`, `retract_episode`, the Erasure calls, Kind registration, and `kind_schemas` for generating your own types from the Kinds.
- The queue: `client.as_worker(tenant, scope)` gives a caller for `run_queue` and `count_due`.

The arguments are the fields of the matching HTTP request body, and the result is the response body as a dict, typed by its TypedDict in `gnomon.api` (`gnomon.api.AddEpisodeResponse`, for example). `gnomon.OPERATIONS` lists every call. A failed call raises a subclass of `gnomon.GnomonError` whose `code` is the stable error code. Its `message`, and so its `str`, is a public detail that is safe to show to your own users: for the codes `database`, `invalid_connection`, `forbidden` and `conflict` it is a fixed text, and the full text, which can name a host, a table or a value from a request, is on `private_detail` for you to log. Only the server's Surfaces raise `unauthenticated` and `rate_limited`, so this binding never raises them.

## Before you deploy

Read the [consumer guide](https://github.com/matthew-a-gordon/gnomon-ai/blob/main/docs/consumer-guide.md). It covers:

- which hosts run this package and which need the gnomon server;
- verifying the token before `as_user`, because gnomon trusts the claims it is given, and keeping the Tenant in `app_metadata`, never in `user_metadata`;
- what cancelling a call does: cancelling the awaiting task stops the Rust work, and a `_sync` call runs to its end;
- running the queue with `run_queue` when you pass `wait=False`, the pool settings, and the grants Erasure and Kind registration need.

## Licence

Apache-2.0.
