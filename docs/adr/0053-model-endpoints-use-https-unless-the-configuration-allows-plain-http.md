---
status: accepted
---

# A model endpoint is reached over https unless the configuration allows plain http

A base URL may use `http://` to any host today. The API key and the Episode text then cross the network unencrypted, and ADR-0024 makes someone reading network traffic gnomon's concern (#148).

The base URL of a chat role, the embedder and the reranker uses `https`. `http` is accepted for a loopback host, and where that endpoint's configuration sets `allow_plain_http = true`. Any other `http` URL is refused when the configuration is loaded.

We chose this because it matches the other connections. The Store verifies TLS unless the deployment turns it off (ADR-0021), and a JWKS URL is `https` or a loopback `http`. The setting is for a model server on a private network, such as `http://ollama:11434`, which is not a loopback host.

## Considered options

- Accepting `http` to any host and recording the choice. A mistyped scheme would send the key and every Episode in clear text with no sign of it.
- Refusing `http` except on a loopback host. A model server in another container or on a private network would then need a TLS proxy of its own.
- Covering the OTLP endpoint too. Telemetry carries no Episode text and no key (ADR-0051), and a collector is usually reached over plain `http` on a private network.

## Consequences

None of this is built.

- A deployment whose base URL is `http` to a host that is not loopback stops starting until it sets `allow_plain_http`.
- A consumer's own model client, embedder or reranker, including a callback, makes its own connections and is not covered.
