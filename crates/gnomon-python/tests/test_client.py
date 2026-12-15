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
import re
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


def test_the_wheel_carries_the_readme_and_its_examples_compile():
    # PyPI shows the wheel's description, which is the package README (#70).
    readme = (pathlib.Path(__file__).parents[1] / "README.md").read_text(encoding="utf-8")
    metadata = importlib.metadata.metadata("gnomon-ai")
    assert metadata["Description-Content-Type"].startswith("text/markdown")
    description = metadata["Description"] or metadata.get_payload()
    assert description.strip() == readme.strip()
    # The consumer guide's examples too.
    guide = (pathlib.Path(__file__).parents[3] / "docs" / "consumer-guide.md").read_text(encoding="utf-8")
    for name, text in [("README.md", readme), ("consumer-guide.md", guide)]:
        examples = re.findall(r"```python\n(.*?)```", text, re.DOTALL)
        assert examples, f"{name} has a Python example"
        for example in examples:
            compile(example, name, "exec")
        # The examples call methods the Caller has.
        for method in re.findall(r"caller\.(\w+)\(", text):
            assert hasattr(gnomon.Caller, method), f"{name}: {method}"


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


def test_an_exception_keeps_a_private_detail_apart_from_its_message():
    error = gnomon.ForbiddenError("the caller may not make this call", "permission denied for table episodes")
    assert error.message == "the caller may not make this call"
    assert str(error) == "the caller may not make this call"
    assert error.private_detail == "permission denied for table episodes"
    # The text a consumer shows to its own users, in str and in repr, is the
    # public one.
    assert "episodes" not in repr(error)
    # Nor do the arguments, which a logger or a pickle reads.
    assert "episodes" not in repr(error.args)
    # Raised with a message alone, the private detail is that message.
    assert gnomon.DatabaseError("boom").private_detail == "boom"
    assert gnomon.GnomonError().private_detail == ""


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


def test_the_pool_section_takes_the_database_limits(model):
    url = "postgres://nobody@127.0.0.1:1/none"
    limits = [
        "statement_timeout",
        "idle_in_transaction_timeout",
        "connection_check_interval",
        "long_statement_timeout",
    ]
    # 0 turns a limit off.
    for seconds in (0, 90):
        gnomon.Client(model.config() | {"pool": dict.fromkeys(limits, seconds)}, database_url=url)
    for key in limits:
        with pytest.raises(ValueError, match=f"pool.{key}"):
            gnomon.Client(model.config() | {"pool": {key: -1}}, database_url=url)


def test_the_request_timeout_is_read_and_must_be_below_the_stage_deadline(model):
    url = "postgres://nobody@127.0.0.1:1/none"
    config = model.config()
    config["models"]["request_timeout_seconds"] = 299
    gnomon.Client(config, database_url=url)

    config["models"]["request_timeout_seconds"] = 300
    with pytest.raises(ValueError) as refused:
        gnomon.Client(config, database_url=url)
    assert "models.request_timeout_seconds" in str(refused.value)
    assert "pipeline.stage_deadline" in str(refused.value)


def test_the_scope_lock_timeout_is_read_and_must_be_below_the_statement_timeout(model):
    url = "postgres://nobody@127.0.0.1:1/none"
    config = model.config()
    config["pipeline"] = {"scope_lock_timeout_seconds": 29}
    gnomon.Client(config, database_url=url)

    config["pipeline"] = {"scope_lock_timeout_seconds": 30}
    with pytest.raises(ValueError) as refused:
        gnomon.Client(config, database_url=url)
    assert "pipeline.scope_lock_timeout_seconds" in str(refused.value)
    assert "pool.statement_timeout" in str(refused.value)

    # With no statement timeout, any value is accepted.
    gnomon.Client(config | {"pool": {"statement_timeout": 0}}, database_url=url)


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
def test_a_forbidden_error_shows_the_public_detail_and_keeps_the_full_text_private(model):
    caller, tenant = as_new_tenant(model)
    # Kind registration needs a grant this database lacks, so Postgres refuses
    # it and the message of that refusal names what it refused.
    with pytest.raises(gnomon.ForbiddenError) as refused:
        caller.register_kind_sync("person", {"type": "node"}, tenant=tenant)
    error = refused.value
    assert error.message == "the caller may not make this call"
    assert str(error) == error.message
    assert error.private_detail.startswith("forbidden: ")
    assert error.private_detail != error.message


@needs_database
def test_a_user_with_no_scope_is_refused(model):
    caller, tenant = as_new_tenant(model, scopes=[])
    with pytest.raises(gnomon.GnomonError) as refused:
        caller.add_episode_sync(**EPISODE, tenant=tenant)
    assert refused.value.code in {"forbidden", "invalid_write"}


def test_every_operation_has_a_method_and_a_sync_twin():
    assert gnomon.OPERATIONS[:3] == ("add_episode", "maintain", "context")
    assert len(gnomon.OPERATIONS) == 18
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
def test_a_worker_that_works_for_a_user_records_them(model):
    # A background job for a person passes their user ID, and the Episodes
    # it records name them in `recorded_by`; without one it is null.
    tenant = str(uuid.uuid4())
    client = client_for(model)
    for user, expected in [("user-7", "user-7"), (None, None)]:
        worker = client.as_worker(tenant, "support", user=user)
        added = worker.add_episode_sync(**EPISODE, tenant=tenant, wait=False)
        read = worker.get_as_of_sync({"type": "episode", "id": added["episode_id"]}, tenant=tenant)
        assert read["episode"]["recorded_by"] == expected, user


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


# The queue, and nothing in the background (#61, ADR-0016)

class CountingProxy:
    """A TCP proxy in front of the database that counts the connections
    opened through it and the bytes sent each way."""

    def __init__(self, url: str) -> None:
        self.host = re.search(r"host=(\S+)", url).group(1)
        self.port = int(re.search(r"port=(\d+)", url).group(1))
        self.connections = 0
        self.bytes = 0
        self.lock = threading.Lock()
        self.listener = socket.socket()
        self.listener.bind(("127.0.0.1", 0))
        self.listener.listen()
        port = self.listener.getsockname()[1]
        self.url = re.sub(r"port=\d+", f"port={port}", re.sub(r"host=\S+", "host=127.0.0.1", url))
        threading.Thread(target=self._accept, daemon=True).start()

    def _accept(self) -> None:
        while True:
            try:
                client, _ = self.listener.accept()
            except OSError:
                return
            server = socket.create_connection((self.host, self.port))
            with self.lock:
                self.connections += 1
            for source, sink in ((client, server), (server, client)):
                threading.Thread(target=self._pipe, args=(source, sink), daemon=True).start()

    def _pipe(self, source: socket.socket, sink: socket.socket) -> None:
        try:
            while data := source.recv(65536):
                with self.lock:
                    self.bytes += len(data)
                sink.sendall(data)
        except OSError:
            pass
        finally:
            for s in (source, sink):
                try:
                    s.shutdown(socket.SHUT_RDWR)
                except OSError:
                    pass

    def seen(self) -> tuple[int, int]:
        with self.lock:
            return self.connections, self.bytes

    def close(self) -> None:
        self.listener.close()


@needs_database
def test_a_client_and_its_calls_leave_nothing_running_between_calls(model):
    proxy = CountingProxy(DATABASE_URL)
    try:
        # An idle timeout of 1 second: a reaper or keepalive on a timer would
        # show within the wait below.
        config = model.config() | {"pool": {"idle_timeout": 1}}
        client = gnomon.Client(config, database_url=proxy.url, tls="plaintext")
        tenant = str(uuid.uuid4())
        user = client.as_user(claims(tenant))
        worker = client.as_worker(tenant, "support")
        time.sleep(0.5)
        assert proxy.seen() == (0, 0), "creating the client sent something"

        added = user.add_episode_sync(**{**EPISODE, "content": "[Jo] reported a problem."}, tenant=tenant)
        user.add_episode_sync(**{**EPISODE, "content": "Later."}, tenant=tenant, wait=False)
        ran = worker.run_queue_sync(tenant=tenant)
        assert added["complete"] is True and ran["left_due"]["stages"] == 0

        # After the calls return, nothing reaches the database or the model.
        after_calls, requests = proxy.seen(), model.requests
        assert after_calls[0] >= 1
        time.sleep(2.5)
        assert proxy.seen() == after_calls, "something ran after the calls returned"
        assert model.requests == requests

        # The next call still works: it replaces the connection that sat idle
        # past the timeout when it takes it.
        assert worker.count_due_sync(tenant=tenant) == {"stages": 0, "maintains": 0}
    finally:
        proxy.close()


@needs_database
def test_a_stage_abandoned_at_the_deadline_is_finished_by_another_worker_after_its_lease():
    # The first model request hangs, so the stage is still running when the
    # first call's deadline passes. A binding's `queue_grace` is 0 unless set,
    # so it is abandoned there, and its lease of 2 seconds keeps every worker
    # off it until it ends.
    hanging = FakeModel(hang_first=1)
    try:
        config = hanging.config() | {"pipeline": {"stage_deadline": 2, "lease_margin": 0}}
        config["models"]["request_timeout_seconds"] = 1
        tenant = str(uuid.uuid4())
        first_client = gnomon.Client(config, database_url=DATABASE_URL, tls="plaintext")
        user = first_client.as_user(claims(tenant))
        user.add_episode_sync(**{**EPISODE, "content": "[Jo] reported a problem."},
                              tenant=tenant, wait=False)

        started = time.monotonic()
        first = first_client.as_worker(tenant, "support").run_queue_sync(tenant=tenant, deadline_ms=300)
        assert time.monotonic() - started < 0.9, "the call outlived its deadline"
        assert first["stopped"] == "deadline"
        assert (first["stages"], first["abandoned"]) == (0, 1)
        assert first["left_due"]["stages"] == 0, "the lease still holds the stage"
        assert hanging.disconnected.wait(5), "the abandoned stage kept its model call"

        # Another worker, with a pool of its own as another function would
        # have, finds nothing due until the lease ends, then finishes the stage.
        other = gnomon.Client(config, database_url=DATABASE_URL, tls="plaintext").as_worker(tenant, "support")
        assert other.run_queue_sync(tenant=tenant)["stages"] == 0
        time.sleep(2.2)
        late = other.run_queue_sync(tenant=tenant)
        assert late["stopped"] == "empty" and late["failed"] == 0 and late["succeeded"] >= 1
        assert late["left_due"] == {"stages": 0, "maintains": 0}

        # The abandoned attempt committed nothing, so Jo was written once.
        found = user.search_sync(text="Jo", tenant=tenant, weights={"neighbourhood": 0})
        assert [r["hit"]["of"] for r in found["results"]] == ["node"]
    finally:
        hanging.close()
