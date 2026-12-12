---
status: accepted
---

# JWTs are verified per issuer, and worker tokens have an issuer of their own

The server verifies every JWT through one path, and that path reads a list of issuers from the configuration. Each issuer entry has an `iss`, a key source, the audiences it accepts and an algorithm allowlist. The default key source is a JWKS URL, cached with a refresh rate limit and looked up by `kid`. HS256 with a shared secret is an opt-in for one issuer, for a deployment that has nothing else. The verifier refuses `alg: none` and refuses to verify an asymmetric key's token with a shared secret (RFC 8725). Clock skew is a few minutes. There is no `jti` replay store in the first release.

The server does not interpret claims. It passes the verified claims to `as_user`, which sets `request.jwt.claims` and the role for the transaction as PostgREST does, and the deployment's `gnomon.tenant_id()` and `gnomon.allowed_scopes()` resolve Tenant and Scopes from them (ADR-0005). The configuration may name one claim path, defaulting to `app_metadata.tenant_id`, which the server checks against an explicit Tenant argument. We chose this because the deployment already owns the rule, and a server that read claims itself would be a second place for it to drift.

A worker token is a token from one more issuer entry, with its own key that no user issuer shares. The deployment signs it with an Ed25519 or ES256 key. It carries a distinct `typ`, `iss` and `aud`, a role claim of `gnomon_worker`, a Tenant and a short `exp`. The server refuses a worker token on any route that expects a user, and a user token on the queue routes, so there is one verification path and two trust sets that do not overlap. `gnomon token mint-worker --tenant ... --scope ...` creates one from a signing key in the environment. The in-process bindings and the server's own queue worker call `as_worker` directly and use no token.

## Considered options

- HS256 only, with one shared secret for user and worker tokens. It is the simplest to configure, but anyone holding the secret can mint a worker token for any Tenant, and Supabase advises against verifying with the shared secret.
- A server that reads Tenant and Scope claims into typed fields. It would work without the deployment's SQL functions, but ADR-0005 makes those functions the rule.
- A `jti` replay store for worker tokens. Short expiry bounds the risk for now, and a store adds state the server does not otherwise keep.

## Consequences

- No Rust crate found fetches and caches a JWKS and also checks `typ` and audience as this design needs. The verifier uses `jsonwebtoken` with a small cache of its own (`docs/research/jwt.md`).
- A Tenant must never be read from `user_metadata`, which users can edit. The documentation says so.
- Rotating a key is a JWKS change for asymmetric issuers, and a configuration change for an HS256 issuer.
- Whether a Supabase project can sign with EdDSA, and whether Supabase Auth checks `aud` and `iss` on incoming tokens, are not confirmed. A deployment on another host needs only a JWKS URL.
- The conformance suite covers an expired token, a wrong audience, `alg: none`, a user token on a queue route, a worker token on a user route, a mismatched Tenant and a key rotation.

## Amendment: a worker issuer lists its keys by `kid` (#49)

- A worker issuer's key source is `public_keys`, a list of public keys each under a `kid`, and a worker token names its key by `kid`. A token with no `kid`, or one the list does not hold, is refused, and so is a token whose `alg` is not that of the key its `kid` names.
- Rotating a worker key is a configuration change: list the new key beside the old, restart, mint with the new one (`gnomon token mint-worker --kid`), and remove the old one once the last token it signed has expired, at most an hour later. `mint-worker` checks the token it signs against the listed public key, so a signing key that does not match its `kid` fails at once.

## Amendment: the configuration bounds the user issuers' settings (#49)

- A `tenant_claim` whose first key is `user_metadata` is refused when the configuration loads, so the documented rule above is also enforced.
- `jwks_cache_seconds` is at most 3600 (`MAX_JWKS_CACHE_SECONDS`), so a key the issuer withdraws stops working within an hour. The default stays 600.
- `jwks_refresh_cooldown_seconds` of 0 lets every invented `kid` make the server fetch the JWKS. It is refused unless `jwks_url` is on a loopback host, the case of a test's local JWKS, where a fetch costs the issuer nothing. The default stays 30, and any other value is at least 1.

## Amendment: a cached key is used while its refresh runs (#287, ADR-0030)

- ADR-0030 changes when a withdrawn key stops working. The sentence above, "within an hour", held while the first request after the cache time waited for the refresh.
- The server now verifies that request with the cached key at once and refreshes on a task of its own. A withdrawn key stops working once that refresh lands. That is after `jwks_cache_seconds`, at most an hour, plus one fetch, which `FETCH_TIMEOUT` bounds at 10 seconds, while the issuer answers. The refresh also waits out the refresh cooldown (30 seconds by default) after an earlier attempt.
- While the issuer is down the window is unchanged: up to `MAX_STALE` past the cache time.
- An unknown `kid`, the first load and a set past `MAX_STALE` still wait for a fetch.
