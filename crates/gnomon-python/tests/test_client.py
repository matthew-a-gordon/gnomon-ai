"""Tests of the Python binding: the client's lifecycle, its configuration, both
forms of each call, typed exceptions and cancellation.

The tests that reach a database need `GNOMON_TEST_PYTHON_DATABASE_URL`, a migrated
database that `crates/gnomon/tests/conformance_python.rs` makes. Without it
they are skipped, and the others still run.
"""

from __future__ import annotations

import asyncio
import importlib.metadata
import json
import os
import pathlib
import socket
import threading
import time
import uuid

import pytest
from fake_model import FakeModel

import gnomon
from gnomon import _gnomon

DATABASE_URL = os.environ.get("GNOMON_TEST_PYTHON_DATABASE_URL")
needs_database = pytest.mark.skipif(DATABASE_URL is None, reason="no GNOMON_TEST_PYTHON_DATABASE_URL")

CODES = [
    "schema_version",
    "invalid_embedding_dimension",
    "invalid_kind",
    "kind_conflict",
    "invalid_write",
    "tenant_required",
    "tenant_mismatch",
    "invalid_connection",
    "stage_claim_lost",
    "forbidden",
    "conflict",
    "unavailable",
    "rolled_back",
    "database",
    "episode_id_reused",
    "background_unreadable",
    "background_other_scope",
    "too_much_background",
    "invalid_request",
    "rate_limited",
    "unauthenticated",
]


@pytest.fixture
def model():
    fake = FakeModel()
    yield fake
    fake.close()


def claims(tenant: str, scopes=("support",)) -> dict:
    return {
        "sub": str(uuid.uuid4()),
        "role": "authenticated",
        "app_metadata": {"tenant_id": tenant, "scopes": list(scopes)},
    }


def client_for(model: FakeModel) -> gnomon.Client:
    return gnomon.Client(model.config(), database_url=DATABASE_URL, tls="plaintext")


def as_new_tenant(model: FakeModel, scopes=("support",)):
    """A caller in a Tenant of its own, and the Tenant. A call that names no
    Tenant uses the deployment's default one, which no claims bind."""
    tenant = str(uuid.uuid4())
    return client_for(model).as_user(claims(tenant, scopes)), tenant


EPISODE = {"scope": "support", "content": "Jo reported a billing problem.",
           "reference_time": "2026-03-01T09:00:00Z"}


# The exceptions

def test_the_exception_classes_cover_the_core_error_codes_in_order():
    assert _gnomon.error_codes() == CODES
    assert list(gnomon.BY_CODE) == CODES


def test_the_package_states_its_release_and_the_schema_versions_it_accepts():
    # One version for the wheel and the core it holds (#69).
    assert gnomon.__version__ == importlib.metadata.version("gnomon-ai")
    oldest, newest = gnomon.SCHEMA_VERSIONS
    # The newest is the last migration file's number.
    migrations = pathlib.Path(__file__).parents[2] / "gnomon" / "migrations"
    assert newest == max(int(f.name[:4]) for f in migrations.glob("*.sql"))
    assert 1 <= oldest <= newest


def test_each_exception_carries_its_code_and_is_a_gnomon_error():
    assert issubclass(gnomon.GnomonError, Exception)
    for code, cls in gnomon.BY_CODE.items():
        assert cls.__module__ == "gnomon"
        assert getattr(gnomon, cls.__name__) is cls
        assert cls.code == code
        error = cls("boom")
        assert isinstance(error, gnomon.GnomonError)
        assert isinstance(error, Exception)
        assert error.code == code
        assert error.message == "boom"
        assert str(error) == "boom"
        with pytest.raises(gnomon.GnomonError) as raised:
            raise error
        assert raised.value is error


def test_a_python_subclass_of_an_exception_keeps_its_code():
    class Mine(gnomon.ForbiddenError):
        pass

    assert Mine("no").code == "forbidden"
    assert isinstance(Mine("no"), gnomon.GnomonError)


# The lifecycle

def test_creating_a_client_opens_no_connection(model):
    listener = socket.socket()
    listener.bind(("127.0.0.1", 0))
    listener.listen()
    listener.settimeout(0.5)
    url = f"host=127.0.0.1 port={listener.getsockname()[1]} dbname=x user=x"
    client = gnomon.Client(model.config(), database_url=url, tls="plaintext")
    caller = client.as_user(claims(str(uuid.uuid4())))
    with pytest.raises(socket.timeout):
        listener.accept()

    # The first call opens one. This listener hangs up, so the call fails.
    hung_up = threading.Event()

    def accept_and_close() -> None:
        connection, _ = listener.accept()
        connection.close()
        hung_up.set()

    listener.settimeout(10)
    thread = threading.Thread(target=accept_and_close, daemon=True)
    thread.start()
    with pytest.raises(gnomon.GnomonError):
        caller.add_episode_sync(**EPISODE, wait=False)
    assert hung_up.wait(5)
    listener.close()


def test_the_pool_section_sets_the_connect_timeout(model):
    # A server that accepts and never answers: the login waits until
    # `pool.connect_timeout` ends the call, well before the wait timeout.
    listener = socket.socket()
    listener.bind(("127.0.0.1", 0))
    listener.listen()
    held = []
    thread = threading.Thread(target=lambda: held.append(listener.accept()), daemon=True)
    thread.start()
    url = f"host=127.0.0.1 port={listener.getsockname()[1]} dbname=x user=x"
    config = model.config() | {"pool": {"max": 1, "connect_timeout": 1, "wait_timeout": 60}}
    client = gnomon.Client(config, database_url=url, tls="plaintext")
    caller = client.as_user(claims(str(uuid.uuid4())))
    started = time.monotonic()
    with pytest.raises(gnomon.UnavailableError):
        caller.add_episode_sync(**EPISODE, wait=False)
    assert 1 <= time.monotonic() - started < 10
    listener.close()

    with pytest.raises(ValueError, match="pool"):
        gnomon.Client(model.config() | {"pool": {"max": 0}}, database_url=url)


def test_a_client_needs_a_database_and_models(model, monkeypatch):
    monkeypatch.delenv("GNOMON_DATABASE_URL", raising=False)
    with pytest.raises(ValueError, match="no database"):
        gnomon.Client(model.config())
    with pytest.raises(ValueError, match="main"):
        gnomon.Client({}, database_url="host=x")


def test_configuration_errors_are_value_errors_and_name_no_value(model):
    with pytest.raises(ValueError, match="models"):
        gnomon.Client({"models": {"main": {"adapter": "nope"}}}, database_url="host=x")
    with pytest.raises(ValueError, match="cannot be read"):
        gnomon.Client("/no/such/file.toml", database_url="host=x")
    with pytest.raises(TypeError):
        gnomon.Client(5, database_url="host=x")  # type: ignore[arg-type]


def test_the_configuration_comes_from_a_file_a_dict_or_the_environment(
    model, tmp_path, monkeypatch
):
    toml = tmp_path / "gnomon.toml"
    toml.write_text(
        "\n".join(
            f'[models.{role}]\nadapter = "openai"\nbase_url = "{model.base_url}"\nmodel = "fake"\n'
            for role in ("main", "small")
        )
    )
    url = "host=127.0.0.1 port=1 dbname=x user=x"
    gnomon.Client(toml, database_url=url, tls="plaintext")
    gnomon.Client(str(toml), database_url=url, tls="plaintext")
    gnomon.Client(model.config(), database_url=url, tls="plaintext")

    models = json.loads(json.dumps(model.config()["models"]))
    monkeypatch.setenv("GNOMON_MODELS", json.dumps(models))
    monkeypatch.setenv("GNOMON_DATABASE_URL", url)
    gnomon.Client(tls="plaintext")

    # The overlay also lays an environment variable over a dict.
    monkeypatch.setenv("GNOMON_MODELS__MAIN__ADAPTER", "nope")
    with pytest.raises(ValueError):
        gnomon.Client(model.config(), tls="plaintext")


# The calls

@needs_database
def test_add_episode_and_get_as_of_work_in_async_form(model):
    caller, tenant = as_new_tenant(model)

    async def scenario():
        added = await caller.add_episode(**EPISODE, tenant=tenant, authority=3)
        assert added["complete"] is True
        assert [s["stage"] for s in added["stages"]][0] == "graph"
        read = await caller.get_as_of(
            {"type": "episode", "id": added["episode_id"]}, tenant=tenant
        )
        assert read["episode"]["content"] == EPISODE["content"]
        assert read["episode"]["authority"] == 3
        assert read["episode"]["tenant"] == tenant
        before = await caller.get_as_of(
            {"type": "episode", "id": added["episode_id"]},
            tenant=tenant,
            known_at="2000-01-01T00:00:00Z",
        )
        assert before == {"episode": None, "node": None, "edge": None}

    asyncio.run(scenario())
    assert model.requests > 0


@needs_database
def test_add_episode_and_get_as_of_work_in_sync_form(model):
    caller, tenant = as_new_tenant(model)
    added = caller.add_episode_sync(**EPISODE, tenant=tenant, wait=False)
    assert added["complete"] is False
    assert isinstance(added, dict)
    read = caller.get_as_of_sync({"type": "episode", "id": added["episode_id"]}, tenant=tenant)
    assert read["episode"]["id"] == added["episode_id"]
    assert read["episode"]["retracted"] is None


@needs_database
def test_the_sync_form_refuses_to_run_inside_an_event_loop(model):
    caller, tenant = as_new_tenant(model)

    async def scenario():
        with pytest.raises(RuntimeError, match="async form"):
            caller.add_episode_sync(**EPISODE, tenant=tenant)

    asyncio.run(scenario())


@needs_database
def test_errors_are_typed_exceptions_with_the_stable_code(model):
    caller, tenant = as_new_tenant(model)
    episode_id = str(uuid.uuid4())
    caller.add_episode_sync(**EPISODE, tenant=tenant, episode_id=episode_id, wait=False)
    other = {**EPISODE, "content": "other"}
    with pytest.raises(gnomon.EpisodeIdReusedError) as reused:
        caller.add_episode_sync(**other, tenant=tenant, episode_id=episode_id)
    assert reused.value.code == "episode_id_reused"
    assert isinstance(reused.value, gnomon.GnomonError)

    with pytest.raises(gnomon.InvalidRequestError) as invalid:
        caller.add_episode_sync(**{**EPISODE, "reference_time": "yesterday"}, tenant=tenant)
    assert invalid.value.code == "invalid_request"

    with pytest.raises(gnomon.TenantMismatchError) as mismatch:
        caller.add_episode_sync(**EPISODE, tenant=str(uuid.uuid4()))
    assert mismatch.value.code == "tenant_mismatch"

    async def scenario():
        with pytest.raises(gnomon.EpisodeIdReusedError):
            await caller.add_episode(**other, tenant=tenant, episode_id=episode_id)

    asyncio.run(scenario())


@needs_database
def test_a_user_with_no_scope_is_refused(model):
    caller, tenant = as_new_tenant(model, scopes=[])
    with pytest.raises(gnomon.GnomonError) as refused:
        caller.add_episode_sync(**EPISODE, tenant=tenant)
    assert refused.value.code in {"forbidden", "invalid_write"}


def test_every_operation_has_a_method_and_a_sync_twin():
    assert gnomon.OPERATIONS[:3] == ("add_episode", "maintain", "context")
    assert len(gnomon.OPERATIONS) == 17
    for operation in gnomon.OPERATIONS:
        assert callable(getattr(gnomon.Caller, operation)), operation
        assert callable(getattr(gnomon.Caller, f"{operation}_sync")), operation
        assert getattr(gnomon.Caller, operation).__doc__, operation


def test_a_keyword_no_request_has_is_a_type_error(model):
    client = gnomon.Client(model.config(), database_url="host=127.0.0.1 port=1", tls="plaintext")
    caller = client.as_user(claims(str(uuid.uuid4())))
    with pytest.raises(TypeError):
        caller.search_sync(txet="Jo")  # type: ignore[call-arg]
    with pytest.raises(TypeError):
        caller.retract_episode_sync()  # type: ignore[call-arg]


def test_a_worker_needs_a_uuid_tenant(model):
    client = gnomon.Client(model.config(), database_url="host=127.0.0.1 port=1", tls="plaintext")
    client.as_worker(None, "support")
    client.as_worker(str(uuid.uuid4()), "support")
    with pytest.raises(ValueError, match="UUID"):
        client.as_worker("acme", "support")


@needs_database
def test_the_pipeline_calls_work_in_both_forms(model):
    caller, tenant = as_new_tenant(model)
    added = caller.add_episode_sync(**EPISODE, tenant=tenant)
    maintained = caller.maintain_sync("support", tenant=tenant)
    assert maintained["failures"] == []
    found = caller.context_sync("billing", tenant=tenant, max_tokens=500)
    assert isinstance(found["text"], str) and isinstance(found["rows"], list)

    async def scenario():
        again = await caller.maintain("support", tenant=tenant, valid_at=None)
        assert again["failures"] == []
        await caller.context(query="billing", tenant=tenant)

    asyncio.run(scenario())

    # The queue runs as the worker of one Scope.
    queued = caller.add_episode_sync(**{**EPISODE, "content": "Later."}, tenant=tenant, wait=False)
    worker = client_for(model).as_worker(tenant, "support")
    assert worker.count_due_sync(tenant=tenant)["stages"] >= 1
    ran = worker.run_queue_sync(tenant=tenant, deadline_ms=20000)
    assert ran["left_due"]["stages"] == 0
    read = caller.get_as_of_sync({"type": "episode", "id": queued["episode_id"]}, tenant=tenant)
    assert read["episode"]["content"] == "Later."
    assert added["complete"] is True


@needs_database
def test_the_store_calls_work_in_both_forms(model):
    caller, tenant = as_new_tenant(model)
    added = caller.add_episode_sync(**EPISODE, tenant=tenant)
    episode_id = added["episode_id"]
    nowhere = str(uuid.uuid4())

    assert caller.search_sync(text="billing", tenant=tenant)["results"] == []
    assert caller.traverse_sync(nowhere, tenant=tenant)["steps"] == []
    assert caller.citations_sync(nowhere, tenant=tenant)["citations"] == []
    assert caller.list_node_episodes_sync(nowhere, tenant=tenant)["episodes"] == []
    assert caller.read_kind_sync("no_such_kind", tenant=tenant)["kind"] is None

    # Erasure and Kind registration need a grant this database lacks.
    with pytest.raises(gnomon.ForbiddenError):
        caller.erase_episode_sync(episode_id, tenant=tenant)
    for erase, target in [("erase_node", nowhere), ("erase_edge", nowhere), ("erase_scope", "support")]:
        with pytest.raises(gnomon.ForbiddenError):
            getattr(caller, f"{erase}_sync")(target, tenant=tenant)
    with pytest.raises(gnomon.ForbiddenError):
        caller.register_kind_sync("person", {"type": "node"}, tenant=tenant)

    async def scenario():
        hits = await caller.search(text="billing", tenant=tenant, limit=5)
        assert hits["results"] == []
        retracted = await caller.retract_episode(episode_id, tenant=tenant)
        assert isinstance(retracted["retracted"], list)
        with pytest.raises(gnomon.InvalidRequestError):
            await caller.traverse(nowhere, tenant=tenant, limit=0)

    asyncio.run(scenario())
    read = caller.get_as_of_sync({"type": "episode", "id": episode_id}, tenant=tenant)
    assert read["episode"]["retracted"] is not None


# Cancellation

@needs_database
def test_cancelling_an_awaited_call_cancels_the_rust_future():
    hanging = FakeModel(hang=True)
    try:
        caller, tenant = as_new_tenant(hanging)

        async def scenario():
            task = asyncio.ensure_future(caller.add_episode(**EPISODE, tenant=tenant))
            reached = await asyncio.get_running_loop().run_in_executor(
                None, hanging.received.wait, 20
            )
            assert reached, "the call never reached the model"
            task.cancel()
            with pytest.raises(asyncio.CancelledError):
                await task

        asyncio.run(scenario())
        # The model call was in flight. Dropping the Rust future closed its
        # connection, which the endpoint sees.
        assert hanging.disconnected.wait(10), "the Rust future kept running"
    finally:
        hanging.close()
