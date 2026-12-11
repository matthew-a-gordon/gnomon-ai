"""What mutation testing mutates, where its files are, and how a test file is
named to cargo (ADR-0027). scripts/mutants.py, scripts/coverage-map.py and
scripts/sql-mutants.py import it, so the three cannot disagree.

Standard library only. Their tests cover it: scripts/test_mutants.py,
scripts/test_coverage_map.py and scripts/test_sql_mutants.py.
"""

import tomllib
from pathlib import Path

# The crates whose code is mutated (ADR-0027). scripts/coverage-map.sh names
# the same crates with --package, and .cargo/mutants.toml leaves out the
# others with exclude_globs. The Lean reference model in lean/ is outside
# them and is not mutated: a mutant of it breaks a proof or disagrees with the
# database, and one that does neither is a gap in the theorems (ADR-0031).
CRATES = ("crates/gnomon", "crates/gnomon-server")

# The migration files whose SQL functions are mutated, under the checkout.
MIGRATIONS = Path("crates/gnomon/migrations")

# The coverage map, under the checkout. scripts/coverage-map.sh writes it.
COVERAGE_MAP = Path(".cargo/coverage-map.json")


def manifest(root, path):
    """The Cargo.toml of the crate directory that holds `path`."""
    return tomllib.loads(root.joinpath(*Path(path).parts[:2], "Cargo.toml").read_text())


def package(root, test_file):
    """The name of the package whose crate directory holds `test_file`."""
    return manifest(root, test_file)["package"]["name"]


def on_demand(root, crate):
    """The test files of `crate` behind `required-features`: on-demand suites,
    such as the performance suite, that a plain build does not have
    (ADR-0020). Each is a path relative to `root`."""
    targets = manifest(root, crate).get("test", [])
    return {
        (Path(crate) / t.get("path", f"tests/{t['name']}.rs")).as_posix()
        for t in targets
        if t.get("required-features")
    }


def target_argument(test_file):
    """The cargo argument that selects `test_file`'s test binary."""
    parts = Path(test_file).parts
    if parts[2] == "tests":
        return f"--test={Path(parts[3]).stem}"
    return {"lib.rs": "--lib", "main.rs": "--bins"}[parts[-1]]


def cargo_targets(root, test_files):
    """The cargo arguments that build and run only `test_files`: a
    `--package` for each crate that holds one, then each one's target."""
    packages = sorted({package(root, t) for t in test_files})
    targets = sorted({target_argument(t) for t in test_files})
    return [f"--package={p}" for p in packages] + targets
