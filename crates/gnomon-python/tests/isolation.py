"""The isolation run of the conformance suite (#63) through the wheel.

24 callers in 12 Tenants run at once on one database, in one event loop with
the async form, with the steps documented in
`crates/gnomon-conformance/src/isolation.rs`. The callers share 12 Clients,
each with its own pool, so behind a pooler their transactions share server
connections.

    python isolation.py <database-url>

The Rust driver, `crates/gnomon/tests/conformance_python.rs`, watches the
login role's connections while this runs.
"""

from __future__ import annotations

import asyncio
import sys
import uuid

import gnomon
from fake_model import FakeModel

CALLERS = 24
ROUNDS = 5
CLIENTS = 12


def read(tenant: str, episode: str) -> dict:
    return {"tenant": tenant, "target": {"type": "episode", "id": episode}}


async def run_caller(
    i: int, client: gnomon.Client, tenants: list[str], latest: list[str | None]
) -> int:
    tenant = tenants[i // 2]
    scope = f"isolation-{i}"
    caller = client.as_user(
        {
            "sub": str(uuid.uuid4()),
            "role": "authenticated",
            "app_metadata": {"tenant_id": tenant, "scopes": [scope]},
        }
    )
    sibling, stranger = i ^ 1, (i + 2) % CALLERS
    recorded_by: object = ...
    checks = 0
    for round_ in range(ROUNDS):
        where = f"caller {i}, round {round_}"
        content = f"isolation caller {i} round {round_}"
        added = await caller.add_episode(
            tenant=tenant,
            scope=scope,
            content=content,
            reference_time="2026-03-01T09:00:00Z",
        )
        episode = added["episode_id"]
        latest[i] = episode

        own = (await caller.get_as_of(**read(tenant, episode)))["episode"]
        if (
            own is None
            or own["tenant"] != tenant
            or own["scope"] != scope
            or own["content"] != content
        ):
            raise AssertionError(f"{where}, own read: read {own!r}")
        if recorded_by is ...:
            recorded_by = own["recorded_by"]
        if own["recorded_by"] != recorded_by:
            raise AssertionError(
                f"{where}, own read: recorded by {own['recorded_by']}, first by {recorded_by}"
            )
        checks += 1

        theirs = latest[sibling]
        if theirs is not None:
            got = await caller.get_as_of(**read(tenant, theirs))
            if got["episode"] is not None:
                raise AssertionError(f"{where}, sibling read: {got!r}")
            checks += 1
        theirs = latest[stranger]
        if theirs is not None:
            got = await caller.get_as_of(**read(tenant, theirs))
            if got["episode"] is not None:
                raise AssertionError(f"{where}, stranger read: {got!r}")
            try:
                got = await caller.get_as_of(**read(tenants[stranger // 2], theirs))
            except gnomon.GnomonError as e:
                if e.code != "tenant_mismatch":
                    raise AssertionError(f"{where}, stranger's Tenant: {e.code}") from e
            else:
                raise AssertionError(f"{where}, stranger's Tenant: {got!r}")
            checks += 2
    return checks


async def run(database_url: str, config: dict) -> None:
    clients = [
        gnomon.Client(config, database_url=database_url, tls="plaintext")
        for _ in range(CLIENTS)
    ]
    tenants = [str(uuid.uuid4()) for _ in range(CALLERS // 2)]
    latest: list[str | None] = [None] * CALLERS
    results = await asyncio.gather(
        *(run_caller(i, clients[i % CLIENTS], tenants, latest) for i in range(CALLERS)),
        return_exceptions=True,
    )
    failures = [str(r) for r in results if isinstance(r, BaseException)]
    checks = sum(r for r in results if isinstance(r, int))
    if not failures and checks <= CALLERS * ROUNDS:
        failures.append(f"only {checks} checks ran, none across callers")
    if failures:
        raise AssertionError("\n".join(failures))
    print(f"{CALLERS} callers on {CALLERS // 2} Tenants, {ROUNDS} rounds: {checks} checks")


if __name__ == "__main__":
    model = FakeModel()
    try:
        asyncio.run(run(sys.argv[1], model.config()))
    finally:
        model.close()
