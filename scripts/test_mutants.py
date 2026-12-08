"""Tests of scripts/mutants.py on a fixture coverage map (#204). Run: python3 scripts/test_mutants.py"""
import json
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("mutants.py")


class Checkout:
    def __init__(self, path):
        self.root = Path(path)
        for crate in ("gnomon", "gnomon-server"):
            path = self.root / "crates" / crate / "Cargo.toml"
            path.parent.mkdir(parents=True)
            path.write_text(f'[package]\nname = "{crate}"\n')

    def write_map(self, rust):
        path = self.root / ".cargo" / "coverage-map.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps({"test_files": [], "rust": rust, "sql": {}}))

    def run(self, *args):
        """Runs the script with --print and returns its exit code, the command
        it would run as a list of words, and its standard error."""
        result = subprocess.run(
            [sys.executable, str(SCRIPT), "--root", str(self.root), "--print", *args],
            capture_output=True,
            text=True,
        )
        return result.returncode, shlex.split(result.stdout), result.stderr


class Runner(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.checkout = Checkout(self.dir.name)
        self.checkout.write_map(
            {
                "crates/gnomon/src/embed/mod.rs": ["crates/gnomon/tests/embed.rs", "crates/gnomon/tests/maintain.rs"],
                "crates/gnomon/src/embed/openai.rs": ["crates/gnomon/src/lib.rs", "crates/gnomon/tests/embed.rs"],
                "crates/gnomon/src/rerank/mod.rs": ["crates/gnomon/tests/rerank.rs", "crates/gnomon-server/tests/http.rs"],
                "crates/gnomon/src/unreached.rs": [],
            }
        )

    def tearDown(self):
        self.dir.cleanup()

    def test_a_module_runs_only_the_test_files_that_execute_its_files(self):
        code, words, stderr = self.checkout.run("crates/gnomon/src/embed", "--", "-j", "4")

        self.assertEqual(code, 0, stderr)
        self.assertEqual(words[words.index("cargo") : words.index("cargo") + 2], ["cargo", "mutants"])
        self.assertIn("--cargo-arg=--package=gnomon", words)
        self.assertNotIn("--cargo-arg=--package=gnomon-server", words)
        self.assertIn("--file=crates/gnomon/src/embed/mod.rs", words)
        self.assertIn("--file=crates/gnomon/src/embed/openai.rs", words)
        self.assertNotIn("--file=crates/gnomon/src/rerank/mod.rs", words)
        cargo_args = sorted(w.removeprefix("--cargo-arg=") for w in words if w.startswith("--cargo-arg="))
        self.assertEqual(cargo_args, ["--lib", "--package=gnomon", "--test=embed", "--test=maintain"])
        self.assertEqual(words[-2:], ["-j", "4"], "arguments after -- go to cargo mutants")

    def test_test_files_of_two_crates_test_both_packages(self):
        code, words, stderr = self.checkout.run("crates/gnomon/src/rerank/mod.rs")

        self.assertEqual(code, 0, stderr)
        self.assertIn("--cargo-arg=--package=gnomon", words)
        self.assertIn("--cargo-arg=--package=gnomon-server", words)
        cargo_args = sorted(w.removeprefix("--cargo-arg=") for w in words if w.startswith("--cargo-arg="))
        self.assertEqual(cargo_args, ["--package=gnomon", "--package=gnomon-server", "--test=http", "--test=rerank"])

    def test_the_build_copies_stay_under_the_target_directory(self):
        code, words, stderr = self.checkout.run("crates/gnomon/src/embed")

        self.assertEqual(code, 0, stderr)
        self.assertIn(f"TMPDIR={self.checkout.root.resolve() / 'target' / 'mutants-tmp'}", words)

    def test_a_module_that_no_test_file_executes_is_refused(self):
        code, words, stderr = self.checkout.run("crates/gnomon/src/unreached.rs")

        self.assertNotEqual(code, 0)
        self.assertIn("no test file executes crates/gnomon/src/unreached.rs", stderr)
        self.assertEqual(words, [])

    def test_a_module_the_map_does_not_name_is_refused(self):
        code, words, stderr = self.checkout.run("crates/gnomon/src/embedder")

        self.assertNotEqual(code, 0)
        self.assertIn("names no source file under crates/gnomon/src/embedder", stderr)


if __name__ == "__main__":
    unittest.main()
