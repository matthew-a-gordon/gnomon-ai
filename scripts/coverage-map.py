"""Writes the coverage map that mutation testing takes each mutant's tests from (#204, #214, ADR-0027).

    python3 scripts/coverage-map.py --exports <dir> [--root <checkout>] [--out <map>]

<dir> holds one `llvm-cov export -format=lcov` file per test binary, named
after the test binary's source file: <dir>/crates/gnomon/tests/embed.rs.lcov
for `tests/embed.rs`, <dir>/crates/gnomon/src/lib.rs.lcov for the crate's unit
tests. scripts/coverage-map.sh runs the suite under `cargo llvm-cov` and
writes them. The map, .cargo/coverage-map.json by default, maps each Rust
source file of the mutated crates to the test files that execute it, and each
SQL function of the migration files to the test files that execute a Rust
line naming it. A function that only other functions call inherits their
test files, and a trigger's function inherits the test files of whatever
writes the trigger's table. The script fails, naming the problem, when a test
file has no export or a SQL function has no test files.
Tests: python3 scripts/test_coverage_map.py
"""

import argparse
import json
import re
import sys
import tomllib
from pathlib import Path

import sql_functions

# The crates whose code is mutated (ADR-0027).
CRATES = ("crates/gnomon", "crates/gnomon-server")
MIGRATIONS = "crates/gnomon/migrations"


def in_crates(relative, *parts):
    """Whether `relative` is under one of `parts` of an in-scope crate."""
    return any(relative.startswith(f"{crate}/{part}/") for crate in CRATES for part in parts)


def executed_lines(export, root):
    """Each in-scope Rust file the lcov export holds, its sources and its
    tests, as a path relative to `root`, with the set of its lines that ran."""
    files, current = {}, None
    for line in export.read_text().splitlines():
        if line.startswith("SF:"):
            try:
                relative = Path(line[3:]).resolve().relative_to(root).as_posix()
            except ValueError:
                current = None
                continue
            current = files.setdefault(relative, set()) if in_crates(relative, "src", "tests") else None
        elif line.startswith("DA:") and current is not None:
            number, count = line[3:].split(",")[:2]
            if int(count) > 0:
                current.add(int(number))
    return files


def rust_references(root, names):
    """Where the Rust of the in-scope crates names each SQL function, and
    writes each table, as {name: {(file, line)}} and {(table, event):
    {(file, line)}}. Whatever follows `//` on a line is left out, so a
    comment that names a function is no call."""
    calls, writes = {}, {}
    write = re.compile(r"\b(insert\s+into|update|delete\s+from)\s+(?:only\s+)?(gnomon\.\w+)", re.IGNORECASE)
    qualified = re.compile(r"\bgnomon\.\w+")
    for crate in CRATES:
        for path in sorted(p for part in ("src", "tests") for p in (root / crate / part).rglob("*.rs")):
            relative = path.relative_to(root).as_posix()
            for number, line in enumerate(path.read_text().splitlines(), 1):
                code = line.split("//", 1)[0]
                for name in qualified.findall(code):
                    if name.lower() in names:
                        calls.setdefault(name.lower(), set()).add((relative, number))
                for verb, table in write.findall(code):
                    writes.setdefault((table.lower(), verb.split()[0].lower()), set()).add((relative, number))
    return calls, writes


def sql_map(root, lines_of):
    """Each SQL function to the test files that reach it. `lines_of` maps each
    test file to the lines it executed, {file: {line}}."""
    functions, triggers = [], []
    for path in sorted((root / MIGRATIONS).glob("*.sql")):
        found, made = sql_functions.read(path, path.read_text())
        functions.extend(found)
        triggers.extend(made)
    names = {f.name for f in functions}
    calls, writes = rust_references(root, names)

    def reached(places):
        return {test for test, lines in lines_of.items() if any(n in lines.get(f, ()) for f, n in places)}

    tests = {name: reached(calls.get(name, ())) for name in names}
    callers = {name: set() for name in names}
    writers = {}
    for f in functions:
        for callee in sql_functions.called_names(f, names):
            callers[callee].add(f.name)
        for table_event in sql_functions.written_tables(f):
            writers.setdefault(table_event, set()).add(f.name)
    for t in triggers:
        if t.function not in tests:
            continue
        for event in t.events:
            tests[t.function] |= reached(writes.get((t.table, event), ()))
            callers[t.function] |= writers.get((t.table, event), set())
    changed = True
    while changed:
        changed = False
        for name in names:
            for caller in callers[name]:
                if not tests[caller] <= tests[name]:
                    tests[name] |= tests[caller]
                    changed = True
    return {name: sorted(found) for name, found in sorted(tests.items())}


def test_files(root):
    """Each source file of a test binary of the in-scope crates: the unit tests of
    the library and of each binary, and each integration test file. A test
    target with `required-features` is an on-demand suite that a plain run
    does not build (ADR-0020), and is left out."""
    found = set()
    for crate in CRATES:
        directory = root / crate
        found.update(directory / "src" / name for name in ("lib.rs", "main.rs") if (directory / "src" / name).exists())
        tests = directory / "tests"
        found.update(tests.glob("*.rs"))
        found.update(tests.glob("*/main.rs"))
        manifest = tomllib.loads((directory / "Cargo.toml").read_text())
        for target in manifest.get("test", []):
            if target.get("required-features"):
                found.discard(directory / target.get("path", f"tests/{target['name']}.rs"))
    return sorted(path.relative_to(root).as_posix() for path in found)


def coverage_map(root, exports):
    rust = {}
    lines_of = {}
    for export in sorted(exports.rglob("*.lcov")):
        test_file = export.relative_to(exports).as_posix().removesuffix(".lcov")
        lines_of[test_file] = executed_lines(export, root)
        for source, lines in lines_of[test_file].items():
            if in_crates(source, "src"):
                found = rust.setdefault(source, set())
                if lines:
                    found.add(test_file)
    return {
        "test_files": list(lines_of),
        "rust": {source: sorted(tests) for source, tests in sorted(rust.items())},
        "sql": sql_map(root, lines_of),
    }


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--exports", type=Path, required=True)
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("--out", type=Path)
    args = parser.parse_args()
    root = args.root.resolve()
    out = args.out or root / ".cargo" / "coverage-map.json"
    result = coverage_map(root, args.exports)
    missing = [test_file for test_file in test_files(root) if test_file not in result["test_files"]]
    if missing:
        for test_file in missing:
            print(f"coverage-map: no coverage export for {test_file}; run scripts/coverage-map.sh", file=sys.stderr)
        return 1
    unmapped = [name for name, tests in result["sql"].items() if not tests]
    if unmapped:
        for name in unmapped:
            print(
                f"coverage-map: no test file reaches the SQL function {name}, through a Rust line that names it, "
                "a function that calls it or a write that fires its trigger",
                file=sys.stderr,
            )
        return 1
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(result, indent=2) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
