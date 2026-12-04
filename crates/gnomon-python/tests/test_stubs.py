"""Tests of the checked-in stub, `python/gnomon/_gnomon.pyi` (ADR-0016).

These read the stub as text and need neither a database nor the built wheel.
`scripts/test-python.sh stubs` also checks that the stub is the one
`maturin generate-stubs` writes, and runs mypy's `stubtest` against the wheel.
"""

from __future__ import annotations

import ast
import json
from pathlib import Path

import pytest

CRATE = Path(__file__).resolve().parent.parent
PACKAGE = CRATE / "python" / "gnomon"
STUB = PACKAGE / "_gnomon.pyi"
OPENAPI = CRATE.parent / "gnomon-server" / "openapi.json"

# A return type that tells a caller nothing. `Incomplete` is what PyO3's
# generator writes for a type it cannot see.
UNTYPED = {"Any", "Incomplete"}


def functions(tree: ast.AST):
    """Every function and method of the stub, with the name of its class."""
    for node in ast.walk(tree):
        if isinstance(node, ast.ClassDef):
            for member in node.body:
                if isinstance(member, ast.FunctionDef):
                    yield f"{node.name}.{member.name}", member
        elif isinstance(node, ast.Module):
            for member in node.body:
                if isinstance(member, ast.FunctionDef):
                    yield member.name, member


def names(annotation: ast.expr | None) -> set[str]:
    """The names an annotation is made of at its top: `Any`, `typing.Any`, or
    each side of a `|`."""
    if annotation is None:
        return {"missing"}
    if isinstance(annotation, ast.Name):
        return {annotation.id}
    if isinstance(annotation, ast.Attribute):
        return {annotation.attr}
    if isinstance(annotation, ast.BinOp):
        return names(annotation.left) | names(annotation.right)
    if isinstance(annotation, ast.Constant) and isinstance(annotation.value, str):
        return names(ast.parse(annotation.value, mode="eval").body)
    return set()


@pytest.fixture(scope="module")
def tree() -> ast.Module:
    return ast.parse(STUB.read_text())


def test_the_package_is_marked_typed():
    assert (PACKAGE / "py.typed").is_file()


def test_the_stub_has_every_public_function_and_method():
    # A stub with a module-level `__getattr__` marks itself incomplete, which
    # is what PyO3 writes for a module it cannot introspect in full.
    assert "def __getattr__" not in STUB.read_text()
    assert len(list(functions(ast.parse(STUB.read_text())))) > 50


def test_no_function_returns_any_or_incomplete(tree: ast.Module):
    untyped = [
        qualified
        for qualified, function in functions(tree)
        if names(function.returns) & (UNTYPED | {"missing"})
    ]
    assert untyped == []


def test_no_argument_is_typed_any_or_incomplete(tree: ast.Module):
    untyped = []
    for qualified, function in functions(tree):
        arguments = function.args
        for argument in [*arguments.posonlyargs, *arguments.args, *arguments.kwonlyargs]:
            if argument.arg in {"self", "cls"}:
                continue
            if names(argument.annotation) & (UNTYPED | {"missing"}):
                untyped.append(f"{qualified}({argument.arg})")
    assert untyped == []


def responses() -> dict[str, str]:
    """Each operation's response type, as the server's OpenAPI document names
    it."""
    document = json.loads(OPENAPI.read_text())
    named = {}
    for path in document["paths"].values():
        post = path["post"]
        ref = post["responses"]["200"]["content"]["application/json"]["schema"]["$ref"]
        named[post["operationId"]] = ref.rsplit("/", 1)[1]
    return named


def test_every_call_returns_its_operations_response_type(tree: ast.Module):
    caller = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == "Caller")
    calls = {m.name: m for m in caller.body if isinstance(m, ast.FunctionDef)}
    expected = responses()
    assert set(calls) == {*expected, *(f"{name}_sync" for name in expected)}
    for operation, response in expected.items():
        assert ast.unparse(calls[f"{operation}_sync"].returns) == response, operation
        assert (
            ast.unparse(calls[operation].returns) == f"Coroutine[Any, Any, {response}]"
        ), operation


def test_each_response_type_is_a_typed_dict_of_gnomon_api():
    # The stub imports each type from `gnomon.api`, which the server's
    # OpenAPI document generates (scripts/api_types.py).
    stub = ast.parse(STUB.read_text())
    imported = {
        alias.name
        for node in stub.body
        if isinstance(node, ast.ImportFrom) and node.module == "gnomon.api"
        for alias in node.names
    }
    assert set(responses().values()) <= imported
    api = ast.parse((PACKAGE / "api.py").read_text())
    typed_dicts = {
        node.name
        for node in api.body
        if isinstance(node, ast.ClassDef)
        and any(ast.unparse(base) == "TypedDict" for base in node.bases)
    }
    assert set(responses().values()) <= typed_dicts
