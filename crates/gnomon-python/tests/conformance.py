"""The Python runner of the conformance suite (#49, ADR-0017).

It reads the cases in `crates/gnomon-conformance/cases` and applies the rules
documented in `crates/gnomon-conformance/src/lib.rs`: `${name}` bindings, `save`
by JSON Pointer, and subset matching. Each step calls the binding's `Caller`
method named after the operation, in its sync or async form, with the step's
input as keyword arguments. A queue operation (`run_queue`, `count_due`) runs
as the worker of the case's Tenant and first Scope, and every other as a user
with the case's Scopes. An `error` expectation is compared with the
exception's `code`.

The report names, for each step, the Surface that ran it and whether it ran as
setup, in the shape of `gnomon_conformance::Ran`. This runner runs every step
on the Python binding. A failure message names it too.

Run as a script, it replays one case file on the database it is given:

    python conformance.py <database-url> <case.json> <config.json> async|sync

The config is the model configuration as JSON. The Rust driver,
`crates/gnomon/tests/conformance_python.rs`, serves the scripted model
(`gnomon_conformance::endpoint`), passes its configuration, and calls this
once for each case and each form, on a fresh database to which the case's
`grants` were applied. A case that passes prints its report as JSON.
"""

from __future__ import annotations

import asyncio
import json
import sys
import uuid
from pathlib import Path
from typing import Any

import gnomon

QUEUE_OPERATIONS = {"run_queue", "count_due"}


def substitute(value: Any, bound: dict[str, Any]) -> Any:
    if isinstance(value, str):
        if value.startswith("${") and value.endswith("}"):
            name = value[2:-1]
            if name not in bound:
                raise AssertionError(f"no value is bound to ${{{name}}}")
            return bound[name]
        return value
    if isinstance(value, list):
        return [substitute(v, bound) for v in value]
    if isinstance(value, dict):
        return {k: substitute(v, bound) for k, v in value.items()}
    return value


def subset(expected: Any, actual: Any, path: str = "") -> None:
    """Raises AssertionError unless `actual` holds everything `expected` names."""
    if isinstance(expected, dict) and isinstance(actual, dict):
        for key, want in expected.items():
            if key not in actual:
                raise AssertionError(f"{path}/{key}: missing from the result")
            subset(want, actual[key], f"{path}/{key}")
    elif isinstance(expected, list) and isinstance(actual, list):
        if len(expected) != len(actual):
            raise AssertionError(f"{path}: expected {len(expected)} items, got {len(actual)}")
        for i, (want, got) in enumerate(zip(expected, actual)):
            subset(want, got, f"{path}/{i}")
    elif expected != actual or type(expected) is not type(actual):
        raise AssertionError(f"{path}: expected {expected!r}, got {actual!r}")


def pointer(document: Any, ref: str) -> Any:
    """The value a JSON Pointer names."""
    node = document
    for part in ref.split("/")[1:]:
        part = part.replace("~1", "/").replace("~0", "~")
        node = node[int(part)] if isinstance(node, list) else node[part]
    return node


def claims(tenant: str, scopes: list[str]) -> dict:
    """Verified claims, in the shape `gnomon.tenant_id()` and
    `gnomon.allowed_scopes()` read."""
    return {
        "sub": str(uuid.uuid4()),
        "role": "authenticated",
        "app_metadata": {"tenant_id": tenant, "scopes": scopes},
    }


def call(caller: gnomon.Caller, operation: str, request: dict, use_async: bool) -> dict:
    """Sends one operation and returns its body, or raises a GnomonError.

    The async form runs in its own event loop for each call, so the sync form
    never runs inside a loop, which it refuses.
    """
    if operation not in gnomon.OPERATIONS:
        raise AssertionError(f"the Python runner has no operation {operation}")
    if use_async:
        async def awaited() -> dict:
            return await getattr(caller, operation)(**request)

        return asyncio.run(awaited())
    return getattr(caller, f"{operation}_sync")(**request)


def run_case(client: gnomon.Client, case: dict, tenant: str, use_async: bool) -> list[dict]:
    """Replays the case's steps and returns the report, one entry a step."""
    scopes = case["caller"]["scopes"]
    user = client.as_user(claims(tenant, scopes))
    worker = client.as_worker(tenant, scopes[0])
    bound: dict[str, Any] = {"tenant": tenant}
    report: list[dict] = []
    for i, step in enumerate(case["steps"], 1):
        where = f"{case['name']}: step {i} ({step['operation']}) on Python"
        ran = {"surfaces": ["python"], "setup": False}
        caller = worker if step["operation"] in QUEUE_OPERATIONS else user
        request = substitute(step["input"], bound)
        expect = step["expect"]
        try:
            body = call(caller, step["operation"], request, use_async)
        except gnomon.GnomonError as e:
            if "error" not in expect:
                raise AssertionError(f"{where}: expected a result, got the error {e.code}") from e
            if expect["error"] != e.code:
                raise AssertionError(
                    f"{where}: expected the error {expect['error']}, got {e.code}"
                ) from e
            report.append(ran)
            continue
        if "error" in expect:
            raise AssertionError(f"{where}: expected the error {expect['error']}, got {body}")
        try:
            subset(substitute(expect["ok"], bound), body)
        except AssertionError as e:
            raise AssertionError(f"{where}: {e}") from e
        for name, ref in step.get("save", {}).items():
            bound[name] = pointer(body, ref)
        report.append(ran)
    return report


def replay(database_url: str, case: dict, config: dict, use_async: bool) -> list[dict]:
    """Replays one case in a fresh Tenant, with the models `config` names."""
    client = gnomon.Client(config, database_url=database_url, tls="plaintext")
    return run_case(client, case, str(uuid.uuid4()), use_async)


if __name__ == "__main__":
    url, file, config, mode = sys.argv[1], Path(sys.argv[2]), Path(sys.argv[3]), sys.argv[4]
    report = replay(
        url,
        json.loads(file.read_text()),
        json.loads(config.read_text()),
        use_async=mode == "async",
    )
    print(json.dumps(report))
