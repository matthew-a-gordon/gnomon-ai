"""The exceptions of gnomon: one class for each stable error code.

`GnomonError` is the base. Every subclass carries its code as `code`, the same
string that the HTTP API puts in the `code` of its problem details. A code is
never renamed or reused, so a handler can match on it or on the class.
"""

from __future__ import annotations


class GnomonError(Exception):
    """An error gnomon reports. `code` is the stable string."""

    code: str = "unknown"

    def __init__(self, message: str = "") -> None:
        super().__init__(message)
        self.message = message


class SchemaVersionError(GnomonError):
    code = "schema_version"


class InvalidEmbeddingDimensionError(GnomonError):
    code = "invalid_embedding_dimension"


class InvalidKindError(GnomonError):
    code = "invalid_kind"


class KindConflictError(GnomonError):
    code = "kind_conflict"


class InvalidWriteError(GnomonError):
    code = "invalid_write"


class TenantRequiredError(GnomonError):
    code = "tenant_required"


class TenantMismatchError(GnomonError):
    code = "tenant_mismatch"


class InvalidConnectionError(GnomonError):
    code = "invalid_connection"


class StageClaimLostError(GnomonError):
    code = "stage_claim_lost"


class ForbiddenError(GnomonError):
    code = "forbidden"


class ConflictError(GnomonError):
    code = "conflict"


class UnavailableError(GnomonError):
    code = "unavailable"


class RolledBackError(GnomonError):
    code = "rolled_back"


class DatabaseError(GnomonError):
    code = "database"


class EpisodeIdReusedError(GnomonError):
    code = "episode_id_reused"


class BackgroundUnreadableError(GnomonError):
    code = "background_unreadable"


class BackgroundOtherScopeError(GnomonError):
    code = "background_other_scope"


class TooMuchBackgroundError(GnomonError):
    code = "too_much_background"


class InvalidRequestError(GnomonError):
    code = "invalid_request"


class RateLimitedError(GnomonError):
    code = "rate_limited"


class UnauthenticatedError(GnomonError):
    """A token was refused. The server raises it, and the binding takes
    verified claims, so a binding does not."""

    code = "unauthenticated"


BY_CODE: dict[str, type[GnomonError]] = {
    cls.code: cls for cls in GnomonError.__subclasses__()
}
