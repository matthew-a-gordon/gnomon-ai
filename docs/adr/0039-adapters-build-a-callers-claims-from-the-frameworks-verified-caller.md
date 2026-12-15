---
status: accepted
---

# Adapters build a caller's claims from the framework's verified caller

The Store trusts the claims it is given (ADR-0024), and the server verifies a token for each call (ADR-0018). Neither framework hands an adapter a token that suits this. eve gives a memory provider the caller's attributes and never their token. Deep Agents' Agent Server gives the user object that the application's authenticate function returned, and no user object exists outside Agent Server. So the adapter builds the claims itself, and they are the same whether it reaches gnomon through a binding or a server.

## Who the caller is

- The application supplies one function. It gets what the framework knows about the caller and the Conversation, and returns the user ID, the Tenant, the shared Scopes and which of them are writable, or nothing, which means no memory.
- The adapter never guesses a Tenant from an attribute name.
- A function that leaves out the user ID gets the framework's own identity: eve's `principalId` or Deep Agents' `identity`. In eve this happens only when `principalType` is `user`, so a scheduled run or a service gets no private Scope unless the function names a user ID.
- On Agent Server the function reads only the authenticated user object. The client can set a run's context, so nothing there is verified.

## The claims

The adapter builds `sub`, `app_metadata.tenant_id`, `app_metadata.scopes`, `app_metadata.writable_scopes` and `app_metadata.erasable_scopes`. `erasable_scopes` holds the user's private Scope when the application turns forget on, and is empty otherwise, so the claims enforce what ADR-0038 asks of the adapter.

## How they reach gnomon

- A binding takes the claims as they are.
- For a server, the application supplies a function from claims to token. The adapter ships a helper for an application with no token service, which signs with a key from the environment.
- The application holds the signing key, and gnomon lists a separate issuer entry for it, with a JWKS or a shared secret. ADR-0018 does not change.

## When there is no Tenant, or the wrong one

- In multi-tenant mode gnomon refuses a signed-in caller with no Tenant with `tenant_required`, and the turn fails. The adapter needs no setting for the mode.
- A Conversation belongs to the Tenant of whoever started it. A speaker from another Tenant gets no recall, no recording and no memory tools for that turn. Where a framework does not report who started a Conversation, the application keeps each shared space inside one Tenant.

## Considered options

- Forwarding the user's sign-in token. eve has none to forward. Deep Agents has one only if the authenticate function copies it into the user object, and it can expire during a long or paused run. The sign-in provider would also have to put the Tenant and Scopes into it.
- The adapter signing with a key as the only way. An application with its own token service or key management could not use it.
- Default attribute names for the Tenant. A wrong guess puts memory in the wrong Tenant.
- No default user ID. It is safer across frameworks and asks more of every new application.
- gnomon issuing tokens. ADR-0019 already rejected gnomon as an authorization server.
- A public key written into a user issuer's entry, as a worker issuer has. It would save an application from publishing a JWKS. Left until someone asks.

## Consequences

None of this is built. It needs no change to gnomon beyond the `writable_scopes` and `erasable_scopes` claims of ADR-0033 and ADR-0038.

- The signing key can name any Tenant. A binding trusts the application in the same way.
- gnomon cannot tell whether the framework or the application's function verified the caller.
- eve's built-in `oidc()` marks every caller as a service, so an application that uses it names the user ID in its function.
- eve's OIDC identity is `<issuer>:<subject>`, so one person who uses agents on both frameworks can get two private Scopes. An application that changes how it names users leaves their memory behind.
- Outside Agent Server, the application's function must read something the application verified.
- A token for the MCP route names `mcp_audience`, which is not the HTTP API's audience (ADR-0019), so the token function is told which of the two a call needs.
- Which transport each adapter uses is not decided here.
