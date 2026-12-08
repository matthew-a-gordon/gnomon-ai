"""Runs `cargo mutants` on one module, with only the test files that execute it (#204, ADR-0027).

    python3 scripts/mutants.py [--print] <module>... [-- <cargo mutants arguments>]

<module> is a source file or a directory of one, such as crates/gnomon/src/embed.
The script reads .cargo/coverage-map.json (scripts/coverage-map.sh writes it),
takes the test files that execute any file of the module, and passes them to
`cargo mutants` as cargo target arguments: `--test=<name>` for an integration
test file, `--lib` and `--bins` for a crate's unit tests, and `--package=<name>`
for each crate that holds one. Arguments after `--`,
such as `-j 4`, `--in-place` or `--list`, go to `cargo mutants` unchanged.
.cargo/mutants.toml holds the settings every run shares.

It sets TMPDIR to target/mutants-tmp, so the copies of the tree that
cargo-mutants builds in stay off /tmp, and writes mutants.out under target/
unless CARGO_MUTANTS_OUTPUT says otherwise. --print prints the command and
runs nothing. docs/testing/mutation.md describes a sweep.
Tests: python3 scripts/test_mutants.py
"""

import argparse
import json
import os
import shlex
import subprocess
import sys
import tomllib
from pathlib import Path


def target_argument(test_file):
    """The cargo argument that selects `test_file`'s test binary."""
    parts = Path(test_file).parts
    if parts[2] == "tests":
        return f"--test={Path(parts[3]).stem}"
    return {"lib.rs": "--lib", "main.rs": "--bins"}[parts[-1]]


def package(root, test_file):
    """The name of the package whose crate directory holds `test_file`."""
    manifest = root.joinpath(*Path(test_file).parts[:2], "Cargo.toml")
    return tomllib.loads(manifest.read_text())["package"]["name"]


def command(root, coverage_map, modules, extra):
    sources = {}
    for module in modules:
        prefix = module.rstrip("/")
        found = {s: t for s, t in coverage_map["rust"].items() if s == prefix or s.startswith(prefix + "/")}
        if not found:
            raise SystemExit(f"mutants: the coverage map names no source file under {module}")
        sources.update(found)
    test_files = sorted({t for tests in sources.values() for t in tests})
    if not test_files:
        raise SystemExit(f"mutants: no test file executes {' '.join(modules)}, so every mutant would survive")
    packages = sorted({package(root, t) for t in test_files})
    targets = sorted({target_argument(t) for t in test_files})
    # The packages go in as cargo arguments, not --test-package, because
    # cargo-mutants 27.1 builds and tests the unmutated baseline with only the
    # mutated package, where a test file of the other crate is no target.
    return [
        "cargo",
        "mutants",
        *(f"--file={s}" for s in sorted(sources)),
        *(f"--cargo-arg=--package={p}" for p in packages),
        *(f"--cargo-arg={t}" for t in targets),
        *extra,
    ]


def main():
    argv = sys.argv[1:]
    extra = []
    if "--" in argv:
        at = argv.index("--")
        argv, extra = argv[:at], argv[at + 1 :]
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("modules", nargs="+")
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("--map", type=Path, help="default: <root>/.cargo/coverage-map.json")
    parser.add_argument("--print", action="store_true", help="print the command and run nothing")
    args = parser.parse_args(argv)
    root = args.root.resolve()
    coverage_map = json.loads((args.map or root / ".cargo" / "coverage-map.json").read_text())
    words = command(root, coverage_map, args.modules, extra)
    env = {"TMPDIR": str(root / "target" / "mutants-tmp")}
    if "CARGO_MUTANTS_OUTPUT" not in os.environ:
        env["CARGO_MUTANTS_OUTPUT"] = str(root / "target")
    if args.print:
        print(shlex.join([f"{k}={v}" for k, v in env.items()] + words))
        return 0
    Path(env["TMPDIR"]).mkdir(parents=True, exist_ok=True)
    return subprocess.run(words, cwd=root, env={**os.environ, **env}).returncode


if __name__ == "__main__":
    sys.exit(main())
