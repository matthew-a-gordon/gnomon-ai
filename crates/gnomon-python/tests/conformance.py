"""The Python runner of the conformance suite (#49, ADR-0017).

It reads the cases in `crates/gnomon-conformance/cases` and applies the rules
documented in `crates/gnomon-conformance/src/lib.rs`: `${name}` bindings, `save`
by JSON Pointer, and subset matching. Each step calls the binding's `Caller`
in its sync or async form, and an `error` expectation is compared with the
exception's `code`.

Run as a script, it replays one case file on the database it is given:

    python conformance.py <database-url> <case.json> async|sync

The Rust test `crates/gnomon/tests/conformance_python.rs` calls it once for
each case and each form, on a fresh database.
"""

from __future__ import annotations

import asyncio
import json
import sys
import uuid
from pathlib import Path
from typing import Any

import gnomon
from fake_model import FakeModel

CASES = Path(__file__).resolve().parents[2] / "gnomon-conformance" / "cases"


def load_cases() -> list[tuple[str, dict]]:
    return [(p.name, json.loads(p.read_text())) for p in sorted(CASES.glob("*.json"))]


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
    if operation not in ("add_episode", "get_as_of"):
        raise AssertionError(f"the Python runner has no operation {operation}")
    if use_async:
        async def awaited() -> dict:
            return await getattr(caller, operation)(**request)

        return asyncio.run(awaited())
    return getattr(caller, f"{operation}_sync")(**request)


def run_case(client: gnomon.Client, case: dict, tenant: str, use_async: bool) -> None:
    caller = client.as_user(claims(tenant, case["caller"]["scopes"]))
    bound: dict[str, Any] = {"tenant": tenant}
    for i, step in enumerate(case["steps"], 1):
        where = f"{case['name']}: step {i} ({step['operation']})"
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
            continue
        if "error" in expect:
            raise AssertionError(f"{where}: expected the error {expect['error']}, got {body}")
        try:
            subset(substitute(expect["ok"], bound), body)
        except AssertionError as e:
            raise AssertionError(f"{where}: {e}") from e
        for name, ref in step.get("save", {}).items():
            bound[name] = pointer(body, ref)


def replay(database_url: str, case: dict, use_async: bool) -> None:
    """Replays one case in a fresh Tenant, with a model that extracts nothing."""
    model = FakeModel()
    try:
        client = gnomon.Client(model.config(), database_url=database_url, tls="plaintext")
        run_case(client, case, str(uuid.uuid4()), use_async)
    finally:
        model.close()


if __name__ == "__main__":
    url, file, mode = sys.argv[1], Path(sys.argv[2]), sys.argv[3]
    replay(url, json.loads(file.read_text()), use_async=mode == "async")
    print(f"{file.name}: ok ({mode})")
