from _typeshed import SupportsGetItem
from collections.abc import Awaitable, Callable, Coroutine
from gnomon.api import AddEpisodeResponse, CitationsResponse, ContextResponse, DueView, EraseEpisodeResponse, GetAsOfResponse, GraphErasureResponse, KindSchemasResponse, KindView, ListNodeEpisodesResponse, MaintainResponse, ReadKindResponse, RetractEpisodeResponse, RunQueueResponse, SearchResponse, TraverseResponse
from os import PathLike
from typing import Any, Final, Literal, SupportsFloat, SupportsIndex, final
from typing_extensions import disjoint_base

__all__ = ["BackgroundOtherScopeError", "BackgroundUnreadableError", "Caller", "Client", "ConflictError", "DatabaseError", "EpisodeIdReusedError", "ForbiddenError", "GnomonError", "InvalidConnectionError", "InvalidEmbeddingDimensionError", "InvalidKindError", "InvalidRequestError", "InvalidWriteError", "KindConflictError", "ModelRefused", "RateLimitedError", "RolledBackError", "SchemaVersionError", "StageClaimLostError", "TenantMismatchError", "TenantRequiredError", "TooMuchBackgroundError", "UnauthenticatedError", "UnavailableError", "error_codes", "exception_classes", "operations", "schema_versions", "version"]

class BackgroundOtherScopeError(GnomonError):
    """
    The error with the code `BackgroundOtherScope`.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> BackgroundOtherScopeError: ...

class BackgroundUnreadableError(GnomonError):
    """
    The error with the code `BackgroundUnreadable`.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> BackgroundUnreadableError: ...

@final
class Caller:
    """
    A [`Client`] acting as one user, or as the worker of one Scope. Every
    call has an async form, which returns an awaitable, and a sync form with
    the suffix `_sync`. Both take the fields of the operation's request as
    keyword arguments, the required ones also by position, and return the
    response as a dict.
    """
    def add_episode(self, /, scope: str, content: str, reference_time: str, *, tenant: str | None = None, authority: int | None = None, episode_id: str | None = None, wait: bool | None = None, background: list[str] | None = None) -> Coroutine[Any, Any, AddEpisodeResponse]:
        """
        Stores an Episode and runs its stages. `wait` defaults to true: the
        call returns when every stage has run. With `wait=False` it returns
        once the Episode is stored and `run_queue` runs the stages.
        """
    def add_episode_sync(self, /, scope: str, content: str, reference_time: str, *, tenant: str | None = None, authority: int | None = None, episode_id: str | None = None, wait: bool | None = None, background: list[str] | None = None) -> AddEpisodeResponse:
        """
        The sync form of `add_episode`, for a plain script.
        """
    def citations(self, /, version_id: str, *, tenant: str | None = None, limit: int | None = None, cursor: str | None = None) -> Coroutine[Any, Any, CitationsResponse]:
        """
        The Episodes a Node or Edge Version cites, a page at a time.
        """
    def citations_sync(self, /, version_id: str, *, tenant: str | None = None, limit: int | None = None, cursor: str | None = None) -> CitationsResponse:
        """
        The sync form of `citations`, for a plain script.
        """
    def context(self, /, query: str, *, tenant: str | None = None, valid_at: str | None = None, known_at: str | None = None, limit: int | None = None, max_tokens: int | None = None, center_nodes: list[str] | None = None, include_citations: bool | None = None, format: Literal["toon", "json_compact", "markdown", "json_pretty"] | None = None) -> Coroutine[Any, Any, ContextResponse]:
        """
        The rows the caller may read that answer `query`, within a token
        budget, as of a valid time and a known time, with the rows rendered as
        `text` for a model's context.
        """
    def context_sync(self, /, query: str, *, tenant: str | None = None, valid_at: str | None = None, known_at: str | None = None, limit: int | None = None, max_tokens: int | None = None, center_nodes: list[str] | None = None, include_citations: bool | None = None, format: Literal["toon", "json_compact", "markdown", "json_pretty"] | None = None) -> ContextResponse:
        """
        The sync form of `context`, for a plain script.
        """
    def count_due(self, /, *, tenant: str | None = None) -> Coroutine[Any, Any, DueView]:
        """
        How many stages and Maintain runs are due in the worker's Scope.
        """
    def count_due_sync(self, /, *, tenant: str | None = None) -> DueView:
        """
        The sync form of `count_due`, for a plain script.
        """
    def erase_edge(self, /, edge_id: str, *, tenant: str | None = None) -> Coroutine[Any, Any, GraphErasureResponse]:
        """
        Erases an Edge and its Versions. Needs the Erasure grant.
        """
    def erase_edge_sync(self, /, edge_id: str, *, tenant: str | None = None) -> GraphErasureResponse:
        """
        The sync form of `erase_edge`, for a plain script.
        """
    def erase_episode(self, /, episode_id: str, *, tenant: str | None = None) -> Coroutine[Any, Any, EraseEpisodeResponse]:
        """
        Erases an Episode and everything only it supported. Fails with
        `ForbiddenError` unless the deployment granted Erasure.
        """
    def erase_episode_sync(self, /, episode_id: str, *, tenant: str | None = None) -> EraseEpisodeResponse:
        """
        The sync form of `erase_episode`, for a plain script.
        """
    def erase_node(self, /, node_id: str, *, tenant: str | None = None) -> Coroutine[Any, Any, GraphErasureResponse]:
        """
        Erases a Node, its Versions and its Edges. Needs the Erasure grant.
        """
    def erase_node_sync(self, /, node_id: str, *, tenant: str | None = None) -> GraphErasureResponse:
        """
        The sync form of `erase_node`, for a plain script.
        """
    def erase_scope(self, /, scope: str, *, tenant: str | None = None) -> Coroutine[Any, Any, GraphErasureResponse]:
        """
        Erases a whole Scope. Needs the Erasure grant.
        """
    def erase_scope_sync(self, /, scope: str, *, tenant: str | None = None) -> GraphErasureResponse:
        """
        The sync form of `erase_scope`, for a plain script.
        """
    def get_as_of(self, /, target: dict[str, str], *, tenant: str | None = None, valid_at: str | None = None, known_at: str | None = None) -> Coroutine[Any, Any, GetAsOfResponse]:
        """
        Reads an Episode, a Node or an Edge as of a valid time and a known
        time. `target` is `{"type": "episode" | "node" | "edge", "id": ...}`.
        """
    def get_as_of_sync(self, /, target: dict[str, str], *, tenant: str | None = None, valid_at: str | None = None, known_at: str | None = None) -> GetAsOfResponse:
        """
        The sync form of `get_as_of`, for a plain script.
        """
    def kind_schemas(self, /, *, tenant: str | None = None) -> Coroutine[Any, Any, KindSchemasResponse]:
        """
        The JSON Schema of every Kind the Tenant registered, flattened with
        its ancestors: `{"kinds": [{"name", "of", "schema"}, ...]}`. A
        consumer runs its own generator over the schemas.
        """
    def kind_schemas_sync(self, /, *, tenant: str | None = None) -> KindSchemasResponse:
        """
        The sync form of `kind_schemas`, for a plain script.
        """
    def list_node_episodes(self, /, node_id: str, *, tenant: str | None = None, limit: int | None = None, cursor: str | None = None) -> Coroutine[Any, Any, ListNodeEpisodesResponse]:
        """
        The Episodes that mention a Node, a page at a time.
        """
    def list_node_episodes_sync(self, /, node_id: str, *, tenant: str | None = None, limit: int | None = None, cursor: str | None = None) -> ListNodeEpisodesResponse:
        """
        The sync form of `list_node_episodes`, for a plain script.
        """
    def maintain(self, /, scope: str, *, tenant: str | None = None, valid_at: str | None = None, deadline_ms: int | None = None) -> Coroutine[Any, Any, MaintainResponse]:
        """
        Repairs a Scope: fills the Sentences, embeddings, Node summaries and
        Communities that are missing or stale, as of `valid_at` (default now).
        It stops with `UnavailableError` once `deadline_ms` passes.
        """
    def maintain_sync(self, /, scope: str, *, tenant: str | None = None, valid_at: str | None = None, deadline_ms: int | None = None) -> MaintainResponse:
        """
        The sync form of `maintain`, for a plain script.
        """
    def read_kind(self, /, name: str, *, tenant: str | None = None) -> Coroutine[Any, Any, ReadKindResponse]:
        """
        Reads a Kind by name.
        """
    def read_kind_sync(self, /, name: str, *, tenant: str | None = None) -> ReadKindResponse:
        """
        The sync form of `read_kind`, for a plain script.
        """
    def register_kind(self, /, name: str, of: dict[str, Any], *, tenant: str | None = None, parent: str | None = None, properties: dict[str, Any] | None = None, search: list[str] | None = None) -> Coroutine[Any, Any, KindView]:
        """
        Registers a Node or Edge Kind. `of` is `{"type": "node"}`, or
        `{"type": "edge", "source": [...], "target": [...]}`. Fails with
        `ForbiddenError` unless the deployment granted Kind registration.
        """
    def register_kind_sync(self, /, name: str, of: dict[str, Any], *, tenant: str | None = None, parent: str | None = None, properties: dict[str, Any] | None = None, search: list[str] | None = None) -> KindView:
        """
        The sync form of `register_kind`, for a plain script.
        """
    def retract_episode(self, /, episode_id: str, *, tenant: str | None = None) -> Coroutine[Any, Any, RetractEpisodeResponse]:
        """
        Retracts an Episode: it stays in history, and what it supported
        stops being believed from now on.
        """
    def retract_episode_sync(self, /, episode_id: str, *, tenant: str | None = None) -> RetractEpisodeResponse:
        """
        The sync form of `retract_episode`, for a plain script.
        """
    def run_queue(self, /, *, tenant: str | None = None, deadline_ms: int | None = None, max_stages: int | None = None) -> Coroutine[Any, Any, RunQueueResponse]:
        """
        Runs queued stages until the queue is empty, `deadline_ms` passes or
        `max_stages` have run. Call it on a caller from `Client.as_worker`.
        A stage still running at the deadline gets the `pipeline.queue_grace`
        setting to finish, then is abandoned, and another worker finishes it
        once its lease ends. In a binding it is 0 unless set, so the call
        returns by its deadline.
        """
    def run_queue_sync(self, /, *, tenant: str | None = None, deadline_ms: int | None = None, max_stages: int | None = None) -> RunQueueResponse:
        """
        The sync form of `run_queue`, for a plain script.
        """
    def search(self, /, *, tenant: str | None = None, text: str | None = None, embedding: list[float] | None = None, valid_at: str | None = None, known_at: str | None = None, seeds: list[str] | None = None, depth: int | None = None, weights: dict[str, float] | None = None, limit: int | None = None) -> Coroutine[Any, Any, SearchResponse]:
        """
        Searches the graph by `text`, an `embedding`, or `seeds` and their
        neighbourhood, with the signals weighted by `weights`.
        """
    def search_sync(self, /, *, tenant: str | None = None, text: str | None = None, embedding: list[float] | None = None, valid_at: str | None = None, known_at: str | None = None, seeds: list[str] | None = None, depth: int | None = None, weights: dict[str, float] | None = None, limit: int | None = None) -> SearchResponse:
        """
        The sync form of `search`, for a plain script.
        """
    def traverse(self, /, node_id: str, *, tenant: str | None = None, direction: Literal["outgoing", "incoming", "both"] | None = None, kinds: list[str] | None = None, valid_at: str | None = None, known_at: str | None = None, limit: int | None = None, cursor: str | None = None) -> Coroutine[Any, Any, TraverseResponse]:
        """
        The Edges from and to a Node, a page at a time: pass the
        `next_cursor` of one page as the `cursor` of the next.
        """
    def traverse_sync(self, /, node_id: str, *, tenant: str | None = None, direction: Literal["outgoing", "incoming", "both"] | None = None, kinds: list[str] | None = None, valid_at: str | None = None, known_at: str | None = None, limit: int | None = None, cursor: str | None = None) -> TraverseResponse:
        """
        The sync form of `traverse`, for a plain script.
        """

@final
class Client:
    """
    One client per process, made at module scope. Creating it reads the
    configuration and opens no connection and starts no task.
    """
    def __new__(cls, /, config: str | PathLike[str] | dict[str, Any] | None = None, *, database_url: str | None = None, tls: Literal["verify", "unverified", "plaintext"] = ..., model: Callable[[dict[str, Any]], Awaitable[Any]] | None = None, embedder: Callable[[list[str], str], Awaitable[Any]] | None = None, reranker: Callable[[str, list[str]], Awaitable[Any]] | None = None, embedder_max_batch: SupportsIndex | None = None, callback_deadline: SupportsFloat | SupportsIndex | None = None) -> Client:
        """
        `config` is the path of a TOML file, a dict, or `None` for the
        environment alone; `GNOMON_*` variables are laid over a file or dict.
        The connection string is `database_url`, else `GNOMON_DATABASE_URL`.
        The pool's settings are the configuration's `pool` section, and it
        keeps at most 2 connections unless `pool.max` says otherwise
        (ADR-0016).

        `model`, `embedder` and `reranker` replace a role with an async
        function, in place of the configuration's `models` entry (#59):

        - `model(request)` gets `{"role", "instructions", "messages":
          [{"author", "text"}], "schema"}` and returns the reply's JSON text,
          or `{"text": ..., "usage": ...}`. It serves both chat roles.
        - `embedder(texts, kind)` gets a list of texts and `"document"` or
          `"query"`, and returns one vector for each text. It gets at most
          `embedder_max_batch` texts at once (default 64).
        - `reranker(query, documents)` returns `[{"index", "score"}]`.

        Raise `ModelRefused` for a refusal, which is not retried. An error
        with an HTTP status in `status_code` or `status` is retried after 429
        or 5xx only; any other error is retried as a network error. Each call
        is cut off after `callback_deadline` seconds (default 120).
        """
    def as_user(self, /, claims: dict[str, Any]) -> Caller:
        """
        A caller that runs each call as the user `claims` names, under
        row-level security. `claims` are the verified claims of the user, such
        as the claims of a JWT that the application has checked.
        """
    def as_worker(self, /, tenant: str | None, scope: str, user: str | None = None) -> Caller:
        """
        A caller that runs the queue (`run_queue`, `count_due`) in one Tenant
        and Scope, as `gnomon_worker`. A `tenant` of `None` is the default
        Tenant of a single-tenant deployment. `user` is the person a
        background job works for, if any: an Episode the worker records names
        them in `recorded_by`, which is null without one.
        """

class ConflictError(GnomonError):
    """
    The error with the code `Conflict`.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> ConflictError: ...

class DatabaseError(GnomonError):
    """
    The error with the code `Database`.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> DatabaseError: ...

class EpisodeIdReusedError(GnomonError):
    """
    The error with the code `EpisodeIdReused`.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> EpisodeIdReusedError: ...

class ForbiddenError(GnomonError):
    """
    The error with the code `Forbidden`.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> ForbiddenError: ...

@disjoint_base
class GnomonError(Exception):
    """
    An error gnomon reports. `code` is the stable string. `message` is the
    public detail, which is safe to show to a user of the consumer, and
    `private_detail` is the full text of the error, which can name a host, a
    table or a value from a request, so a consumer logs it and does not show
    it. A `private_detail` left out is the `message`.
    """
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> GnomonError: ...
    def __repr__(self, /) -> str: ...
    def __str__(self, /) -> str: ...
    @property
    def args(self, /) -> tuple[str]:
        """
        The public detail alone. Python sets `args` to the arguments the
        error was built with, and a logger, `repr(error.args)` or a consumer
        that shows them would show the private detail too.
        """
    @args.setter
    def args(self, /, args: SupportsGetItem[int, str]) -> None:
        """
        Setting `args`, as `BaseException` allows, sets the message to the
        first of them, or to nothing for none. The private detail stays.
        """
    @property
    def code(self, /) -> str:
        """
        The code of an error that has no more particular class. Every code
        has one, so gnomon never raises `GnomonError` itself.

        This is a property and each subclass has a class attribute of the
        same name, so `ForbiddenError.code` and `error.code` both give the
        code. A class attribute here would be `Final` in the stub, and a
        subclass could not override it.
        """
    @property
    def message(self, /) -> str:
        """
        The public detail: the text a consumer may show to its own users.
        """
    @property
    def private_detail(self, /) -> str:
        """
        The full text of the error. It can name a host, a table, a function
        or a value from a request, so log it and do not show it.
        """

class InvalidConnectionError(GnomonError):
    """
    The error with the code `InvalidConnection`.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> InvalidConnectionError: ...

class InvalidEmbeddingDimensionError(GnomonError):
    """
    The error with the code `InvalidEmbeddingDimension`.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> InvalidEmbeddingDimensionError: ...

class InvalidKindError(GnomonError):
    """
    The error with the code `InvalidKind`.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> InvalidKindError: ...

class InvalidRequestError(GnomonError):
    """
    The error with the code `InvalidRequest`.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> InvalidRequestError: ...

class InvalidWriteError(GnomonError):
    """
    The error with the code `InvalidWrite`.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> InvalidWriteError: ...

class KindConflictError(GnomonError):
    """
    The error with the code `KindConflict`.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> KindConflictError: ...

@disjoint_base
class ModelRefused(Exception):
    """
    Raise it in a model function to say the model refused. The Pipeline does
    not retry a refusal, as it does not retry a vendor's.
    """
    def __new__(cls, /, reason: str = ...) -> ModelRefused: ...
    def __str__(self, /) -> str: ...
    @property
    def reason(self, /) -> str: ...

class RateLimitedError(GnomonError):
    """
    The error with the code `RateLimited`.
    Only the server's surfaces, HTTP and MCP, raise this code. The
    Python binding runs in the caller's process, has no rate limiter and
    never raises it. The class stays so that a consumer which maps HTTP
    errors onto these classes has one for every code.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> RateLimitedError: ...

class RolledBackError(GnomonError):
    """
    The error with the code `RolledBack`.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> RolledBackError: ...

class SchemaVersionError(GnomonError):
    """
    The error with the code `SchemaVersion`.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> SchemaVersionError: ...

class StageClaimLostError(GnomonError):
    """
    The error with the code `StageClaimLost`.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> StageClaimLostError: ...

class TenantMismatchError(GnomonError):
    """
    The error with the code `TenantMismatch`.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> TenantMismatchError: ...

class TenantRequiredError(GnomonError):
    """
    The error with the code `TenantRequired`.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> TenantRequiredError: ...

class TooMuchBackgroundError(GnomonError):
    """
    The error with the code `TooMuchBackground`.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> TooMuchBackgroundError: ...

class UnauthenticatedError(GnomonError):
    """
    The error with the code `Unauthenticated`.
    Only the server's surfaces, HTTP and MCP, raise this code. The Python
    binding runs in the caller's process, verifies no token and never
    raises it. The class stays so that a consumer which maps HTTP errors
    onto these classes has one for every code.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> UnauthenticatedError: ...

class UnavailableError(GnomonError):
    """
    The error with the code `Unavailable`.
    """
    code: Final[str]
    def __new__(cls, /, message: str = ..., private_detail: str | None = None) -> UnavailableError: ...

def error_codes() -> list[str]:
    """
    The stable error codes, in the core's order.
    """

def exception_classes() -> list[type[GnomonError]]:
    """
    The exception class of each code, in the order of `error_codes()`.
    """

def operations() -> list[str]:
    """
    Every operation, which is also the name of its `Caller` method, so
    that a test can check that each has a method and a `_sync` twin.
    """

def schema_versions() -> tuple[int, int]:
    """
    The oldest and newest `gnomon.schema_version` this build runs
    against, both included.
    """

def version() -> str:
    """
    The release this build belongs to, which the wheel shares (#69).
    """
