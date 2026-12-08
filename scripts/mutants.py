"""Runs `cargo mutants` on one module, with only the test files that execute it (#204, ADR-0027).

    python3 scripts/mutants.py [--print] <module>... [-- <cargo mutants arguments>]
    python3 scripts/mutants.py [--print] --in-diff <diff> [-- <cargo mutants arguments>]
    python3 scripts/mutants.py --report

<module> is a source file or a directory of one, such as crates/gnomon/src/embed.
The script reads .cargo/coverage-map.json (scripts/coverage-map.sh writes it),
takes the test files that execute any file of the module, and passes them to
`cargo mutants` as cargo target arguments: `--test=<name>` for an integration
test file, `--lib` and `--bins` for a crate's unit tests, and `--package=<name>`
for each crate that holds one. Arguments after `--`,
such as `-j 4`, `--in-place` or `--list`, go to `cargo mutants` unchanged.
.cargo/mutants.toml holds the settings every run shares.

--in-diff mutates only the lines the diff changes, as CI's mutants job does on a
pull request (#205). The modules are the diff's source files of gnomon and
gnomon-server, and the test files also take in the ones the diff adds or
changes. A diff that changes no such source file runs nothing. --report then
prints that run's survivors as Markdown, for the job's summary.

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
import shutil
import subprocess
import sys
import tomllib
from pathlib import Path


# The crates whose code is mutated (ADR-0027).
CRATES = ("crates/gnomon", "crates/gnomon-server")
MUTATED = tuple(f"{c}/src/" for c in CRATES)
TESTS = tuple(f"{c}/tests/" for c in CRATES)

# The lists of mutants cargo-mutants writes, by outcome.
OUTCOMES = ("caught", "missed", "timeout", "unviable")


def target_argument(test_file):
    """The cargo argument that selects `test_file`'s test binary."""
    parts = Path(test_file).parts
    if parts[2] == "tests":
        return f"--test={Path(parts[3]).stem}"
    return {"lib.rs": "--lib", "main.rs": "--bins"}[parts[-1]]


def manifest(root, path):
    """The Cargo.toml of the crate directory that holds `path`."""
    return tomllib.loads(root.joinpath(*Path(path).parts[:2], "Cargo.toml").read_text())


def package(root, test_file):
    """The name of the package whose crate directory holds `test_file`."""
    return manifest(root, test_file)["package"]["name"]


def changed_files(diff):
    """The paths the diff leaves changed or new, as its `+++` headers name them."""
    lines = diff.read_text(errors="replace").splitlines()
    headers = [new for old, new in zip(lines, lines[1:]) if old.startswith("--- ") and new.startswith("+++ ")]
    if any(not h.startswith(("+++ b/", "+++ /dev/null")) for h in headers):
        # cargo-mutants reads other prefixes as a diff that changes nothing.
        raise SystemExit(f"mutants: write {diff.name} with git diff --src-prefix=a/ --dst-prefix=b/")
    # git ends a path that holds a space with a tab.
    return [h.removeprefix("+++ b/").rstrip("\t") for h in headers if h.startswith("+++ b/")]


def nearby_test_files(coverage_map, source):
    """The test files of the nearest directory above `source` that the map has any for."""
    for directory in Path(source).parents:
        found = {
            t for s, tests in coverage_map["rust"].items() if Path(s).is_relative_to(directory) for t in tests
        }
        if found:
            return found
    return set()


def is_test_target(root, path):
    """Whether `path` is a test file that a plain build of its crate has."""
    parts = Path(path).parts
    if len(parts) != 4 or parts[2] != "tests" or not path.endswith(".rs"):
        return False
    targets = manifest(root, path).get("test", [])
    return not any(t.get("required-features") for t in targets if t["name"] == Path(path).stem)


def diff_modules(root, coverage_map, changed):
    """Each source file of the mutated crates that the diff changes, with its
    test files. The committed map may be older than the diff, so a source file
    it gives no test file for takes its neighbours', and every one of them also
    takes the test files the diff itself changes. A test file the diff removed
    is left out."""
    sources = {}
    changed_tests = {p for p in changed if p.startswith(TESTS) and is_test_target(root, p)}
    for source in changed:
        if not (source.startswith(MUTATED) and source.endswith(".rs")):
            continue
        tests = set(coverage_map["rust"].get(source, []))
        if not tests:
            print(f"mutants: the map gives no test file for {source}, so its neighbours' run", file=sys.stderr)
            tests = nearby_test_files(coverage_map, source)
        sources[source] = sorted(t for t in tests | changed_tests if (root / t).exists())
    return sources


def named_modules(coverage_map, modules):
    """Each source file under `modules`, with its test files."""
    sources = {}
    for module in modules:
        prefix = module.rstrip("/")
        found = {s: t for s, t in coverage_map["rust"].items() if s == prefix or s.startswith(prefix + "/")}
        if not found:
            raise SystemExit(f"mutants: the coverage map names no source file under {module}")
        sources.update(found)
    return sources


def command(root, sources, described, extra):
    test_files = sorted({t for tests in sources.values() for t in tests})
    if not test_files:
        raise SystemExit(f"mutants: no test file executes {described}, so every mutant would survive")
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


# The exit codes of cargo-mutants that mean it tested every mutant: all killed,
# survivors, and timeouts.
FINISHED = (0, 2, 3)


def report(out):
    """The results of the last --in-diff run under `out`, as Markdown. A run
    that did not test every mutant is never reported as without survivors."""
    results = out / "mutants.out"
    found = {}
    for name in OUTCOMES:
        path = results / f"{name}.txt"
        found[name] = path.read_text().splitlines() if path.exists() else []
    status = out / "mutants.exit"
    code = int(status.read_text()) if status.exists() else None
    lines = ["## Mutation testing", ""]
    if code not in FINISHED:
        how = "was stopped, or never started" if code is None else f"exited with {code}"
        lines += [f"The run did not finish: `cargo mutants` {how}. The log says why."]
        listing = results / "mutants.json"
        if listing.exists():
            total = len(json.loads(listing.read_text()))
            left = total - sum(len(names) for names in found.values())
            lines += [f"{left} of {total} mutants were not tested."]
        lines += [""]
    elif not found["missed"]:
        lines += ["No survivors in the changed lines.", ""]
    for name, one, many in (
        ("missed", "survivor in the changed lines", "survivors in the changed lines"),
        ("timeout", "timeout, to look at", "timeouts, to look at"),
    ):
        if found[name]:
            count = len(found[name])
            lines += [f"{count} {one if count == 1 else many}:", ""]
            lines += [f"- `{mutant}`" for mutant in found[name]] + [""]
    counts = [len(found[n]) for n in OUTCOMES]
    lines += ["{} killed, {} survived, {} timed out, {} unviable.".format(*counts)]
    return "\n".join(lines)


def forget_last_run(out, rotate):
    """Removes the recorded exit status, so no earlier run's can pass for the
    next one's. `rotate` also moves its results aside, as cargo-mutants does:
    with no mutant to test it writes none of its own."""
    (out / "mutants.exit").unlink(missing_ok=True)
    if rotate and (out / "mutants.out").exists():
        shutil.rmtree(out / "mutants.out.old", ignore_errors=True)
        (out / "mutants.out").rename(out / "mutants.out.old")


def record(out, code):
    out.mkdir(parents=True, exist_ok=True)
    (out / "mutants.exit").write_text(str(code))


def main():
    argv = sys.argv[1:]
    extra = []
    if "--" in argv:
        at = argv.index("--")
        argv, extra = argv[:at], argv[at + 1 :]
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("modules", nargs="*")
    parser.add_argument("--in-diff", type=Path, help="mutate only the lines this diff changes")
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("--map", type=Path, help="default: <root>/.cargo/coverage-map.json")
    parser.add_argument("--report", action="store_true", help="print the last --in-diff run's results")
    parser.add_argument("--print", action="store_true", help="print the command and run nothing")
    args = parser.parse_args(argv)
    root = args.root.resolve()
    out = Path(os.environ.get("CARGO_MUTANTS_OUTPUT", root / "target"))
    if args.report:
        print(report(out))
        return 0
    if bool(args.modules) == bool(args.in_diff):
        parser.error("name modules, or give --in-diff, but not both")
    coverage_map = json.loads((args.map or root / ".cargo" / "coverage-map.json").read_text())
    env = {"TMPDIR": str(root / "target" / "mutants-tmp")}
    if "CARGO_MUTANTS_OUTPUT" not in os.environ:
        env["CARGO_MUTANTS_OUTPUT"] = str(out)
    runs = not args.print and "--list" not in extra
    if runs:
        # Before anything can refuse the run.
        forget_last_run(out, rotate=bool(args.in_diff))
    if args.in_diff:
        diff = args.in_diff.resolve()
        sources = diff_modules(root, coverage_map, changed_files(diff))
        if not sources:
            print(f"mutants: {diff.name} changes no source file of gnomon or gnomon-server", file=sys.stderr)
            if runs:
                record(out, 0)
            return 0
        words = command(root, sources, str(args.in_diff), [f"--in-diff={diff}", *extra])
    else:
        words = command(root, named_modules(coverage_map, args.modules), " ".join(args.modules), extra)
    if args.print:
        print(shlex.join([f"{k}={v}" for k, v in env.items()] + words))
        return 0
    Path(env["TMPDIR"]).mkdir(parents=True, exist_ok=True)
    code = subprocess.run(words, cwd=root, env={**os.environ, **env}).returncode
    if runs and args.in_diff:
        record(out, code)
    return code


if __name__ == "__main__":
    sys.exit(main())
