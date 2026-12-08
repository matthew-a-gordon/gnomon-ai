"""Tests of scripts/coverage-map.py on fixture coverage exports (#204). Run: python3 scripts/test_coverage_map.py"""
import json
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("coverage-map.py")


class Checkout:
    """A throwaway tree with the in-scope crates' layout, and a directory of
    exports named after the test file each one covers."""

    def __init__(self, path):
        self.root = Path(path) / "repo"
        self.exports = Path(path) / "exports"
        self.out = self.root / ".cargo" / "coverage-map.json"
        for crate in ("gnomon", "gnomon-server"):
            self.write(f"crates/{crate}/Cargo.toml", f'[package]\nname = "{crate}"\n')
            self.write(f"crates/{crate}/src/lib.rs", "")

    def write(self, relative, text):
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def export(self, test_file, covered, uncovered=()):
        """Writes the summary export `llvm-cov export -summary-only` gives for
        `test_file`'s binary: the files it executed and the files it holds but
        did not execute, with absolute paths, as llvm-cov writes them."""
        files = [self.file_summary(f, 3) for f in covered] + [self.file_summary(f, 0) for f in uncovered]
        path = self.exports / (test_file + ".json")
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps({"type": "llvm.coverage.json.export", "version": "2.0.1", "data": [{"files": files}]}))

    def file_summary(self, relative, covered):
        lines = {"count": 10, "covered": covered, "percent": covered * 10.0}
        return {"filename": str(self.root / relative), "summary": {"lines": lines}}

    def run(self):
        return subprocess.run(
            [sys.executable, str(SCRIPT), "--root", str(self.root), "--exports", str(self.exports), "--out", str(self.out)],
            capture_output=True,
            text=True,
        )

    def map(self):
        return json.loads(self.out.read_text())


class CoverageMap(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.checkout = Checkout(self.dir.name)
        self.checkout.export("crates/gnomon/src/lib.rs", [])
        self.checkout.export("crates/gnomon-server/src/lib.rs", [])

    def tearDown(self):
        self.dir.cleanup()

    def test_a_source_file_maps_to_every_test_file_that_executes_it(self):
        c = self.checkout
        c.write("crates/gnomon/tests/embed.rs", "")
        c.write("crates/gnomon/tests/maintain.rs", "")
        c.write("crates/gnomon/tests/rerank.rs", "")
        c.export("crates/gnomon/tests/embed.rs", ["crates/gnomon/src/embed/mod.rs", "crates/gnomon/src/embed/openai.rs"])
        c.export("crates/gnomon/tests/maintain.rs", ["crates/gnomon/src/embed/mod.rs"], ["crates/gnomon/src/embed/openai.rs"])
        c.export("crates/gnomon/tests/rerank.rs", ["crates/gnomon/src/rerank/mod.rs"], ["crates/gnomon/src/embed/mod.rs"])

        result = c.run()

        self.assertEqual(result.returncode, 0, result.stderr)
        rust = c.map()["rust"]
        self.assertEqual(rust["crates/gnomon/src/embed/mod.rs"], ["crates/gnomon/tests/embed.rs", "crates/gnomon/tests/maintain.rs"])
        self.assertEqual(rust["crates/gnomon/src/embed/openai.rs"], ["crates/gnomon/tests/embed.rs"])
        self.assertEqual(rust["crates/gnomon/src/rerank/mod.rs"], ["crates/gnomon/tests/rerank.rs"])

    def test_a_test_file_with_no_export_fails_the_run_and_is_named(self):
        c = self.checkout
        c.write("crates/gnomon/tests/embed.rs", "")
        c.write("crates/gnomon-server/tests/http.rs", "")
        c.export("crates/gnomon/tests/embed.rs", ["crates/gnomon/src/embed/mod.rs"])

        result = c.run()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("crates/gnomon-server/tests/http.rs", result.stderr)
        self.assertFalse(c.out.exists(), "no map is written")

    def test_a_test_file_behind_a_required_feature_is_left_out(self):
        # The on-demand suites build only with their feature (ADR-0020), so the
        # instrumented run of the suite does not run them.
        c = self.checkout
        c.write(
            "crates/gnomon/Cargo.toml",
            '[package]\nname = "gnomon"\n\n[[test]]\nname = "performance"\npath = "tests/performance.rs"\nrequired-features = ["performance"]\n',
        )
        c.write("crates/gnomon/tests/performance.rs", "")

        result = c.run()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("crates/gnomon/tests/performance.rs", c.map()["test_files"])


if __name__ == "__main__":
    unittest.main()
