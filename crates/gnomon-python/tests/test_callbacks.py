"""Tests of the callbacks (#59): the chat model, the embedder and the reranker
replaced with Python async functions.

The model function asks the conformance suite's scripted model, which
`crates/gnomon/tests/conformance_python.rs` serves at
`GNOMON_TEST_SCRIPTED_MODEL_URL`, so the Pipeline writes the graph the
built-in adapter would write. Tests that reach a database also need
`GNOMON_TEST_PYTHON_DATABASE_URL`; without both they are skipped.
"""

from __future__ import annotations

import asyncio
import json
import os
import time
import urllib.request
import uuid

import pytest

import gnomon

DATABASE_URL = os.environ.get("GNOMON_TEST_PYTHON_DATABASE_URL")
SCRIPTED_URL = os.environ.get("GNOMON_TEST_SCRIPTED_MODEL_URL")
needs_database = pytest.mark.skipif(
    DATABASE_URL is None or SCRIPTED_URL is None,
    reason="no GNOMON_TEST_PYTHON_DATABASE_URL or GNOMON_TEST_SCRIPTED_MODEL_URL",
)

# The test database's embedding dimension.
DIMENSION = 1536
EPISODE = {"scope": "support", "content": "[Ada] met [Babbage] and [Lovelace].",
           "reference_time": "2026-03-01T09:00:00Z"}


def ask_scripted(request: dict) -> str:
    """The request sent to the scripted model in OpenAI's Chat Completions
    shape, as a consumer's function would send it to a provider."""
    messages = [{"role": "system", "content": request["instructions"]}]
    messages += [{"role": m["author"], "content": m["text"]} for m in request["messages"]]
    body = {"messages": messages, "response_format": {
        "type": "json_schema", "json_schema": {"name": "reply", "schema": request["schema"]}}}
    sent = urllib.request.Request(
        f"{SCRIPTED_URL}/chat/completions", data=json.dumps(body).encode(),
        headers={"content-type": "application/json"})
    with urllib.request.urlopen(sent, timeout=10) as response:
        return json.load(response)["choices"][0]["message"]["content"]


class Roles:
    """The three functions, which count their calls."""

    def __init__(self) -> None:
        self.calls = {"model": 0, "embedder": 0, "reranker": 0}
        self.kinds: set[str] = set()
        self.queries: list[str] = []

    async def model(self, request: dict) -> str:
        self.calls["model"] += 1
        assert set(request) == {"role", "instructions", "messages", "schema"}
        return await asyncio.to_thread(ask_scripted, request)

    async def embedder(self, texts: list[str], kind: str) -> list[list[float]]:
        self.calls["embedder"] += 1
        self.kinds.add(kind)
        await asyncio.sleep(0)
        return [vector(t) for t in texts]

    async def reranker(self, query: str, documents: list[str]) -> list[dict]:
        self.calls["reranker"] += 1
        self.queries.append(query)
        # The last document first.
        return [{"index": i, "score": float(i)} for i in range(len(documents))]


def vector(text: str) -> list[float]:
    v = [0.0] * DIMENSION
    v[sum(map(ord, text)) % DIMENSION] = 1.0
    return v


def claims(tenant: str) -> dict:
    return {"sub": str(uuid.uuid4()), "role": "authenticated",
            "app_metadata": {"tenant_id": tenant, "scopes": ["support"]}}


def caller_for(**roles):
    tenant = str(uuid.uuid4())
    client = gnomon.Client({}, database_url=DATABASE_URL, tls="plaintext", **roles)
    return client.as_user(claims(tenant)), tenant


def stage(added: dict, name: str) -> str:
    return {s["stage"]: s["status"] for s in added["stages"]}[name]


# Without a database

def test_model_refused_is_an_exception_that_is_not_a_gnomon_error():
    assert issubclass(gnomon.ModelRefused, Exception)
    assert not issubclass(gnomon.ModelRefused, gnomon.GnomonError)
    assert gnomon.ModelRefused("policy").reason == "policy"
    assert str(gnomon.ModelRefused("policy")) == "policy"


def test_a_role_must_be_callable_and_the_deadline_positive():
    url = "host=127.0.0.1 port=1 dbname=x user=x"
    with pytest.raises(TypeError):
        gnomon.Client({}, database_url=url, model="not a function")
    for deadline in (0, -1, float("nan")):
        with pytest.raises(ValueError, match="callback_deadline must be a positive number"):
            gnomon.Client({}, database_url=url, model=Roles().model, callback_deadline=deadline)
    with pytest.raises(ValueError, match="embedder_max_batch must be at least 1"):
        gnomon.Client({}, database_url=url, embedder=Roles().embedder, embedder_max_batch=0)
    # A model function stands in for the configuration's chat roles.
    gnomon.Client({}, database_url=url, model=Roles().model)


# Each role, in both forms

@needs_database
def test_each_role_can_be_an_async_function():
    roles = Roles()
    caller, tenant = caller_for(model=roles.model, embedder=roles.embedder,
                                reranker=roles.reranker)

    async def scenario():
        added = await caller.add_episode(**EPISODE, tenant=tenant)
        assert added["complete"] is True, added
        assert stage(added, "embeddings") == "written"
        found = await caller.context("Ada", tenant=tenant)
        assert found["embedded"] is True
        assert found["reranked"] is True
        return found

    found = asyncio.run(scenario())
    assert roles.calls["model"] > 0
    assert roles.calls["embedder"] > 0
    assert roles.kinds == {"document", "query"}
    assert roles.queries == ["Ada"]
    assert len(found["rows"]) > 1


@needs_database
def test_each_role_works_in_the_sync_form():
    roles = Roles()
    caller, tenant = caller_for(model=roles.model, embedder=roles.embedder,
                                reranker=roles.reranker)
    added = caller.add_episode_sync(**EPISODE, tenant=tenant)
    assert added["complete"] is True, added
    found = caller.context_sync("Ada", tenant=tenant)
    assert found["embedded"] is True and found["reranked"] is True
    assert roles.calls["reranker"] == 1


# Errors

class StatusError(Exception):
    def __init__(self, status_code: int) -> None:
        super().__init__(f"status {status_code}")
        self.status_code = status_code


@needs_database
def test_an_error_raised_in_a_model_function_is_retried_by_the_adapters_rules():
    # An error with no status is a network error: it is retried, and the
    # second attempt succeeds.
    roles = Roles()
    failures = [ConnectionError("Jo's Episode text")]

    async def flaky(request):
        if failures:
            raise failures.pop()
        return await roles.model(request)

    caller, tenant = caller_for(model=flaky)
    added = caller.add_episode_sync(**EPISODE, tenant=tenant)
    assert added["complete"] is True, added
    assert not failures


@needs_database
@pytest.mark.parametrize("error", [StatusError(400), gnomon.ModelRefused("policy")])
def test_a_permanent_error_in_a_model_function_fails_the_stage_without_a_retry(error):
    calls = []

    async def refusing(request):
        calls.append(request)
        raise error

    caller, tenant = caller_for(model=refusing)
    started = time.monotonic()
    added = caller.add_episode_sync(**EPISODE, tenant=tenant)
    assert stage(added, "graph") == "failed"
    assert added["complete"] is False
    # One call: a retry would come after a wait of a second.
    assert len(calls) == 1
    assert time.monotonic() - started < 1


@needs_database
def test_a_failing_reranker_or_embedder_leaves_the_fused_order_and_the_text_search():
    roles = Roles()
    caller, tenant = caller_for(model=roles.model, embedder=roles.embedder,
                                reranker=roles.reranker)
    caller.add_episode_sync(**EPISODE, tenant=tenant)

    async def broken(*_):
        raise StatusError(400)

    broken_caller = gnomon.Client(
        {}, database_url=DATABASE_URL, tls="plaintext", model=roles.model,
        embedder=broken, reranker=broken,
    ).as_user(claims(tenant))
    found = broken_caller.context_sync("Ada", tenant=tenant)
    assert found["embedded"] is False
    assert found["reranked"] is False
    assert found["rows"]


# Deadlines

@needs_database
def test_a_function_that_never_returns_is_cut_off_at_the_deadline():
    roles = Roles()
    caller, tenant = caller_for(model=roles.model, embedder=roles.embedder)
    caller.add_episode_sync(**EPISODE, tenant=tenant)

    async def stuck(*_):
        await asyncio.Event().wait()

    stuck_caller = gnomon.Client(
        {}, database_url=DATABASE_URL, tls="plaintext", model=roles.model,
        embedder=roles.embedder, reranker=stuck, callback_deadline=0.2,
    ).as_user(claims(tenant))

    async def scenario():
        started = time.monotonic()
        found = await stuck_caller.context("Ada", tenant=tenant)
        return found, time.monotonic() - started

    found, took = asyncio.run(scenario())
    # The reranker is not retried: Context answers in the fused order.
    assert found["reranked"] is False
    assert found["rows"]
    assert 0.2 <= took < 5


@needs_database
def test_a_model_function_that_never_returns_fails_the_stage_after_its_retries():
    calls = []

    async def stuck(request):
        calls.append(request)
        await asyncio.Event().wait()

    caller, tenant = caller_for(model=stuck, callback_deadline=0.2)
    added = caller.add_episode_sync(**EPISODE, tenant=tenant)
    assert stage(added, "graph") == "failed"
    # Cut off each time, and retried within the attempt budget: three
    # retries after 1, 2 and 4 seconds.
    assert len(calls) == 4


# Cancellation

@needs_database
def test_cancelling_an_awaited_call_cancels_the_rust_work_but_not_the_function():
    entered = asyncio.Event()
    release = asyncio.Event()
    calls = []
    finished = []

    async def held(request):
        calls.append(request)
        if len(calls) == 1:
            entered.set()
            await release.wait()
            finished.append(True)
        return await asyncio.to_thread(ask_scripted, request)

    caller, tenant = caller_for(model=held)

    async def scenario():
        task = asyncio.ensure_future(caller.add_episode(**EPISODE, tenant=tenant))
        await asyncio.wait_for(entered.wait(), 20)
        task.cancel()
        with pytest.raises(asyncio.CancelledError):
            await task
        # The function was not cancelled: it runs to its end when released.
        release.set()
        for _ in range(100):
            if finished:
                break
            await asyncio.sleep(0.01)
        assert finished == [True]
        # The Rust work stopped, so no later model call follows.
        await asyncio.sleep(1.5)

    asyncio.run(scenario())
    assert len(calls) == 1
