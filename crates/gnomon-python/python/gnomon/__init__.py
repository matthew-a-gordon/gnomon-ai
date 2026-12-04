"""The Python binding of gnomon, which runs the core in your process."""

from ._gnomon import Caller, Client, schema_versions, version
from .errors import (
    BackgroundOtherScopeError,
    BackgroundUnreadableError,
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

#: The release, which the wheel, the npm packages, the server and the Rust
#: crate share.
__version__: str = version()

#: The oldest and newest ``gnomon.schema_version`` this release runs against,
#: both included. A database outside it fails each call with
#: ``SchemaVersionError``.
SCHEMA_VERSIONS: tuple[int, int] = schema_versions()

__all__ = [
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
