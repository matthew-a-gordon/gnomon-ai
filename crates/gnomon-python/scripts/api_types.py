"""Writes Python types for every request and response of the API, from the
OpenAPI document that crates/gnomon-server builds from the same Rust types
(ADR-0017). It is the Python twin of crates/gnomon-node/scripts/api-types.js.

    python scripts/api_types.py [openapi.json [output]]

With no output it writes python/gnomon/api.py. scripts/test-python.sh runs it
into a temporary file and fails when api.py differs; `update-stubs` rewrites
it. The input is the subset of JSON Schema that schemars writes: `type`,
`properties`, `required`, `items`, `$ref`, `oneOf`, `anyOf`, `enum`, `const`
and `additionalProperties`. Any other keyword stops the script, so a change to
the schemas that this does not read cannot pass silently.

An object becomes a TypedDict, and a field an object may leave out is
`NotRequired`. A variant of a `oneOf` gets a class of its own, named after its
parent and the constant that tells it apart, such as `AsOfTargetEpisode`.
"""

from __future__ import annotations

import json
import keyword
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
IGNORED = {"description", "default", "format", "minimum", "maximum", "title", "$comment"}
READ = {
    "type", "properties", "required", "items", "$ref", "oneOf", "anyOf", "enum", "const",
    "additionalProperties",
}
PREFIX = "#/components/schemas/"


def reference(ref: str) -> str:
    if not ref.startswith(PREFIX):
        raise SystemExit(f"cannot read the reference {ref}")
    return ref[len(PREFIX):]


def literal(value: object) -> str:
    return f"Literal[{json.dumps(value)}]"


def union(parts: list[str]) -> str:
    # Each Literal stays on its own: mypy reads `Literal["a", "b"]` as a
    # union, and stubtest wants an alias it reads so to be a union when the
    # module runs too, which `Literal["a"] | Literal["b"]` is.
    return " | ".join(dict.fromkeys(parts))


def pascal(text: str) -> str:
    return "".join(part[:1].upper() + part[1:] for part in str(text).replace("-", "_").split("_"))


def docstring(text: str | None, indent: str) -> str:
    if not text:
        return ""
    body = text.replace("\\", "\\\\").replace('"""', '\\"\\"\\"')
    lines = body.split("\n")
    if len(lines) == 1:
        return f'{indent}"""{body}"""\n'
    inner = "\n".join(f"{indent}{line}".rstrip() for line in lines)
    return f'{indent}"""\n{inner}\n{indent}"""\n'


def comment(text: str | None, indent: str) -> str:
    if not text:
        return ""
    return "".join(f"{indent}# {line}".rstrip() + "\n" for line in text.split("\n"))


class Writer:
    def __init__(self, schemas: dict) -> None:
        self.schemas = schemas
        self.parts: list[str] = []
        self.late: list[str] = []
        self.aliases: dict[str, tuple[str | None, str]] = {}

    def check(self, schema: dict) -> None:
        for key in schema:
            if key not in READ and key not in IGNORED:
                raise SystemExit(f"the schema uses the keyword {key}, which api_types.py does not read")

    def convert(self, schema: object, where: str) -> str:
        """The Python type of one schema that needs no class of its own."""
        if schema is True or (isinstance(schema, dict) and set(schema) <= IGNORED):
            return "Json"
        if schema is False:
            return "Never"
        assert isinstance(schema, dict)
        self.check(schema)
        if "$ref" in schema:
            if "properties" in schema:
                raise SystemExit(f"{where}: a reference with properties of its own needs a name")
            return reference(schema["$ref"])
        if "const" in schema:
            return literal(schema["const"])
        if "enum" in schema:
            return union([literal(v) for v in schema["enum"]])
        alternatives = schema.get("oneOf") or schema.get("anyOf")
        if alternatives:
            return union([self.convert(s, where) for s in alternatives])
        kind = schema.get("type")
        if isinstance(kind, list):
            return union([self.convert({**schema, "type": k}, where) for k in kind])
        if kind == "string":
            return "str"
        if kind == "integer":
            return "int"
        if kind == "number":
            return "float"
        if kind == "boolean":
            return "bool"
        if kind == "null":
            return "None"
        if kind == "array":
            return f"list[{self.convert(schema.get('items', True), where)}]"
        if kind in ("object", None):
            if schema.get("properties"):
                raise SystemExit(f"{where}: an object with properties inside another needs a name")
            extra = schema.get("additionalProperties")
            if extra is False:
                return "dict[str, Never]"
            if isinstance(extra, dict):
                return f"dict[str, {self.convert(extra, where)}]"
            return "dict[str, Json]"
        raise SystemExit(f"{where}: the schema has the type {kind}")

    def typed_dict(self, name: str, schema: dict, base: str | None = None) -> None:
        """A TypedDict for an object schema with properties."""
        self.check(schema)
        extra = schema.get("additionalProperties")
        if isinstance(extra, dict):
            raise SystemExit(f"{name}: a TypedDict cannot type its other members")
        properties = schema.get("properties", {})
        required = set(schema.get("required", []))
        fields = []
        for field, sub in properties.items():
            kind = self.convert(sub, f"{name}.{field}")
            if field not in required:
                kind = f"NotRequired[{kind}]"
            fields.append((field, kind, sub.get("description") if isinstance(sub, dict) else None))
        description = schema.get("description")
        parent = base or "TypedDict"
        if all(f.isidentifier() and not keyword.iskeyword(f) for f, _, _ in fields):
            text = f"class {name}({parent}):\n" + docstring(description, "    ")
            for field, kind, doc in fields:
                text += comment(doc, "    ") + f"    {field}: {kind}\n"
            if not fields and not description:
                text += "    pass\n"
            # A class runs its bases when the module loads, so one with a
            # base comes after every class it could name.
            (self.late if base else self.parts).append(text)
            return
        if base:
            raise SystemExit(f"{name}: a key that is no Python name, in a class with a base")
        # A key such as `from` is no Python name, so the class is written
        # in the functional form.
        text = comment(description, "")
        text += f"{name} = TypedDict(\n    {json.dumps(name)},\n    {{\n"
        for field, kind, doc in fields:
            text += comment(doc, "        ") + f"        {json.dumps(field)}: {json.dumps(kind)},\n"
        text += "    },\n)\n"
        self.parts.append(text)

    def variant_name(self, parent: str, variant: dict, index: int) -> str:
        for sub in variant.get("properties", {}).values():
            if isinstance(sub, dict) and isinstance(sub.get("const"), str):
                return parent + pascal(sub["const"])
        return f"{parent}{index}"

    def named(self, name: str, schema: dict) -> None:
        """The type of one named schema."""
        self.check(schema)
        alternatives = schema.get("oneOf") or schema.get("anyOf")
        if alternatives and any(isinstance(s, dict) and s.get("properties") for s in alternatives):
            members = []
            for index, variant in enumerate(alternatives):
                if not (isinstance(variant, dict) and variant.get("properties")):
                    members.append(self.convert(variant, f"{name}[{index}]"))
                    continue
                variant_name = self.variant_name(name, variant, index)
                base = reference(variant["$ref"]) if "$ref" in variant else None
                rest = {k: v for k, v in variant.items() if k != "$ref"}
                self.typed_dict(variant_name, rest, base)
                members.append(variant_name)
            self.aliases[name] = (schema.get("description"), union(members))
            return
        if schema.get("properties"):
            self.typed_dict(name, schema)
            return
        self.aliases[name] = (schema.get("description"), self.convert(schema, name))

    def written_aliases(self) -> list[str]:
        """Each alias, after every alias it names. An alias is a value the
        module computes when it loads, so what it names must exist by then;
        the classes come first for the same reason."""
        written: list[str] = []
        done: set[str] = set()

        def write(name: str, path: tuple[str, ...]) -> None:
            if name in done:
                return
            if name in path:
                raise SystemExit(f"the aliases {' -> '.join(path)} name each other in a cycle")
            description, value = self.aliases[name]
            for word in re.findall(r"[A-Za-z_]\w*", value):
                if word in self.aliases and word != name:
                    write(word, (*path, name))
            written.append(comment(description, "") + f"{name}: TypeAlias = {value}\n")
            done.add(name)

        for name in sorted(self.aliases):
            write(name, ())
        return written


HEADER = '''"""The request and response types of every operation, as TypedDicts.

Generated by scripts/api_types.py from crates/gnomon-server/openapi.json,
which the server builds from the Rust request and response types. Do not
edit it: run `scripts/test-python.sh update-stubs` and commit the result.

A request is the body the HTTP route of the same operation takes, and a
response is the body it returns (ADR-0017). A `Caller` method takes the
request's fields as arguments and returns the response, typed here. A field
a request or a response may leave out is `NotRequired`.
"""

from __future__ import annotations

from typing import Literal, Never, NotRequired, TypeAlias, TypedDict

# A JSON value, as a request body or a result holds it.
Json: TypeAlias = None | bool | int | float | str | list["Json"] | dict[str, "Json"]
'''


def main() -> None:
    source = Path(sys.argv[1]) if len(sys.argv) > 1 else ROOT.parent / "gnomon-server" / "openapi.json"
    output = Path(sys.argv[2]) if len(sys.argv) > 2 else ROOT / "python" / "gnomon" / "api.py"
    document = json.loads(source.read_text())
    schemas = document["components"]["schemas"]
    writer = Writer(schemas)
    for name in sorted(schemas):
        if name == "Problem":
            continue
        writer.named(name, schemas[name])
    output.write_text(
        HEADER + "\n\n" + "\n\n".join(writer.parts + writer.late + writer.written_aliases())
    )


if __name__ == "__main__":
    main()
