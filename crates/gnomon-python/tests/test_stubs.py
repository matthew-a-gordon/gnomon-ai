"""Tests of the checked-in stub, `python/gnomon/_gnomon.pyi` (ADR-0016).

These read the stub as text and need neither a database nor the built wheel.
`scripts/test-python.sh stubs` also checks that the stub is the one
`maturin generate-stubs` writes, and runs mypy's `stubtest` against the wheel.
"""

from __future__ import annotations

import ast
from pathlib import Path

import pytest

PACKAGE = Path(__file__).resolve().parent.parent / "python" / "gnomon"
STUB = PACKAGE / "_gnomon.pyi"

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


def test_every_call_returns_a_dict_and_every_async_call_a_coroutine(tree: ast.Module):
    caller = next(n for n in tree.body if isinstance(n, ast.ClassDef) and n.name == "Caller")
    calls = {m.name: m for m in caller.body if isinstance(m, ast.FunctionDef)}
    assert calls, "the stub has no Caller methods"
    for name, function in calls.items():
        returned = ast.unparse(function.returns)
        if name.endswith("_sync"):
            assert returned == "dict[str, Any]", name
        else:
            assert returned == "Coroutine[Any, Any, dict[str, Any]]", name
