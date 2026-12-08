"""Writes the coverage map that mutation testing takes each mutant's tests from (#204, ADR-0027).

    python3 scripts/coverage-map.py --exports <dir> [--root <checkout>] [--out <map>]

<dir> holds one `llvm-cov export -summary-only` file per test binary, named
after the test binary's source file: <dir>/crates/gnomon/tests/embed.rs.json
for `tests/embed.rs`, <dir>/crates/gnomon/src/lib.rs.json for the crate's unit
tests. scripts/coverage-map.sh runs the suite under `cargo llvm-cov` and
writes them. The map, .cargo/coverage-map.json by default, maps each Rust
source file of the mutated crates to the test files that execute it.
Tests: python3 scripts/test_coverage_map.py
"""

import argparse
import json
import sys
import tomllib
from pathlib import Path

# The crates whose code is mutated (ADR-0027).
CRATES = ("crates/gnomon", "crates/gnomon-server")


def executed_files(export, root):
    """The in-scope source files an export shows at least one line of executing,
    and those it holds without executing, as paths relative to `root`."""
    executed, held = set(), set()
    for data in json.loads(export.read_text())["data"]:
        for file in data["files"]:
            try:
                relative = Path(file["filename"]).resolve().relative_to(root).as_posix()
            except ValueError:
                continue
            if not any(relative.startswith(crate + "/src/") for crate in CRATES):
                continue
            (executed if file["summary"]["lines"]["covered"] > 0 else held).add(relative)
    return executed, held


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
    test_files = []
    for export in sorted(exports.rglob("*.json")):
        test_file = export.relative_to(exports).as_posix().removesuffix(".json")
        test_files.append(test_file)
        executed, held = executed_files(export, root)
        for source in held:
            rust.setdefault(source, set())
        for source in executed:
            rust.setdefault(source, set()).add(test_file)
    return {
        "test_files": test_files,
        "rust": {source: sorted(tests) for source, tests in sorted(rust.items())},
        # Each SQL function of the migration files to its test files. The SQL
        # mutation script's ticket fills it.
        "sql": {},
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
    out.parent.mkdir(parents=True, exist_ok=True)
    out.write_text(json.dumps(result, indent=2) + "\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
