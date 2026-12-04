"""The Python binding of gnomon, which runs the core in your process.

Make one `Client` at module scope, then a `Caller` for each user with
`client.as_user(claims)`, where `claims` are the user's verified JWT claims.
Every call runs as that user under row-level security.

The Pipeline calls are the entry point:

- `add_episode(scope, content, reference_time)` stores an Episode and runs its
  stages. It waits for them unless you pass `wait=False`.
- `maintain(scope)` repairs a Scope: missing Sentences, embeddings, summaries
  and Communities.
- `context(query)` gives the rows that answer a query, rendered for a model.

The Store calls sit beside them: `get_as_of`, `traverse`, `search`,
`citations`, `list_node_episodes`, `retract_episode`, the Erasure calls
(`erase_episode`, `erase_node`, `erase_edge`, `erase_scope`) and Kind
registration (`register_kind`, `read_kind`). Erasure and Kind registration
fail with `ForbiddenError` until the deployment grants them.

`client.as_worker(tenant, scope)` gives a caller for the queue: `run_queue`
runs queued stages within a deadline and `count_due` says how many are due.

Each call has an async form and a sync form with the suffix `_sync`. Both take
the fields of the HTTP route's request body as keyword arguments, return its
response body as a dict, and raise a `GnomonError` subclass that carries the
stable `code`. `OPERATIONS` lists every call. `gnomon.api` holds each
request and response as a TypedDict, such as `gnomon.api.AddEpisodeResponse`,
and the stub types each call's result with them.

`Client(model=..., embedder=..., reranker=...)` replaces a role with your own
async function. Raise `ModelRefused` in a model function for a refusal.
Cancelling an awaited call stops the Rust work, but not a function it is
waiting on, so each function call is cut off at `callback_deadline`.
"""

from . import _gnomon
from ._gnomon import (
    BackgroundOtherScopeError,
    BackgroundUnreadableError,
    Caller,
    Client,
    ConflictError,
    DatabaseError,
    EpisodeIdReusedError,
    ForbiddenError,
    GnomonError,
    InvalidConnectionError,
    InvalidEmbeddingDimensionError,
    InvalidKindError,
    InvalidRequestError,
    InvalidWriteError,
    KindConflictError,
    ModelRefused,
    RateLimitedError,
    RolledBackError,
    SchemaVersionError,
    StageClaimLostError,
    TenantMismatchError,
    TenantRequiredError,
    TooMuchBackgroundError,
    UnauthenticatedError,
    UnavailableError,
)

BY_CODE: dict[str, type[GnomonError]] = dict(zip(_gnomon.error_codes(), _gnomon.exception_classes()))
"""The exception class of each stable error code, in the core's order. Every
class is a subclass of `GnomonError` and carries its code as `code`."""

OPERATIONS: tuple[str, ...] = tuple(_gnomon.operations())
"""Every operation, in the documented order. Each is a `Caller` method with a
`_sync` twin."""

__version__: str = _gnomon.version()
"""The release, which the wheel, the npm packages, the server and the Rust
crate share."""

SCHEMA_VERSIONS: tuple[int, int] = _gnomon.schema_versions()
"""The oldest and newest `gnomon.schema_version` this release runs against,
both included. A database outside them fails each call with
`SchemaVersionError`."""

__all__ = [
    "BY_CODE",
    "OPERATIONS",
    "BackgroundOtherScopeError",
    "BackgroundUnreadableError",
    "Caller",
    "Client",
    "ConflictError",
    "DatabaseError",
    "EpisodeIdReusedError",
    "ForbiddenError",
    "GnomonError",
    "InvalidConnectionError",
    "InvalidEmbeddingDimensionError",
    "InvalidKindError",
    "InvalidRequestError",
    "InvalidWriteError",
    "KindConflictError",
    "ModelRefused",
    "RateLimitedError",
    "RolledBackError",
    "SCHEMA_VERSIONS",
    "SchemaVersionError",
    "StageClaimLostError",
    "TenantMismatchError",
    "TenantRequiredError",
    "TooMuchBackgroundError",
    "UnauthenticatedError",
    "UnavailableError",
]
