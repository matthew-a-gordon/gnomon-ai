"""Tests of scripts/mutants.py on a fixture coverage map (#204). Run: python3 scripts/test_mutants.py"""
import json
import os
import shlex
import subprocess
import sys
import tempfile
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("mutants.py")


def diff(*paths):
    """A `git diff` that changes one line of each of `paths`."""
    return "".join(
        f"diff --git a/{p} b/{p}\n--- a/{p}\n+++ b/{p}\n@@ -1 +1 @@\n-old\n+new\n" for p in paths
    )


class Checkout:
    def __init__(self, path):
        self.root = Path(path)
        for crate in ("gnomon", "gnomon-server", "gnomon-model"):
            path = self.root / "crates" / crate / "Cargo.toml"
            path.parent.mkdir(parents=True)
            path.write_text(f'[package]\nname = "{crate}"\n')

    def write_map(self, rust):
        path = self.root / ".cargo" / "coverage-map.json"
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(json.dumps({"test_files": [], "rust": rust, "sql": {}}))

    def write(self, path, text=""):
        path = self.root / path
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)
        return path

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

class InDiff(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.checkout = Checkout(self.dir.name)
        for name in ("embed", "maintain", "rerank"):
            self.checkout.write(f"crates/gnomon/tests/{name}.rs")
        self.checkout.write_map(
            {
                "crates/gnomon/src/embed/mod.rs": ["crates/gnomon/tests/embed.rs"],
                "crates/gnomon/src/rerank/mod.rs": ["crates/gnomon/tests/rerank.rs"],
            }
        )

    def tearDown(self):
        self.dir.cleanup()

    def run_diff(self, text):
        path = self.checkout.write("pr.diff", text)
        code, words, stderr = self.checkout.run("--in-diff", str(path), "--", "--in-place")
        cargo_args = sorted(w.removeprefix("--cargo-arg=") for w in words if w.startswith("--cargo-arg="))
        return code, words, cargo_args, stderr

    def test_the_changed_source_files_run_their_test_files(self):
        code, words, cargo_args, stderr = self.run_diff(diff("crates/gnomon/src/embed/mod.rs", "README.md"))

        self.assertEqual(code, 0, stderr)
        self.assertEqual([w for w in words if w.startswith("--file=")], ["--file=crates/gnomon/src/embed/mod.rs"])
        self.assertIn(f"--in-diff={self.checkout.root.resolve() / 'pr.diff'}", words)
        self.assertEqual(cargo_args, ["--package=gnomon", "--test=embed"])
        self.assertEqual(words[-1], "--in-place")

    def test_a_test_file_the_diff_adds_or_changes_runs_too(self):
        # The map is older than the pull request, so it cannot name a new test
        # file. A test file behind required-features is not a target here.
        self.checkout.write(
            "crates/gnomon/Cargo.toml",
            '[package]\nname = "gnomon"\n[[test]]\nname = "performance"\nrequired-features = ["performance"]\n',
        )
        for name in ("bounds", "performance"):
            self.checkout.write(f"crates/gnomon/tests/{name}.rs")
        self.checkout.write("crates/gnomon/tests/support/mod.rs")

        code, _, cargo_args, stderr = self.run_diff(
            diff(
                "crates/gnomon/src/embed/mod.rs",
                "crates/gnomon/tests/bounds.rs",
                "crates/gnomon/tests/performance.rs",
                "crates/gnomon/tests/support/mod.rs",
            )
        )

        self.assertEqual(code, 0, stderr)
        self.assertEqual(cargo_args, ["--package=gnomon", "--test=bounds", "--test=embed"])

    def test_a_test_file_the_diff_removed_is_not_run(self):
        (self.checkout.root / "crates/gnomon/tests/rerank.rs").unlink()

        code, _, cargo_args, stderr = self.run_diff(
            diff("crates/gnomon/src/embed/mod.rs", "crates/gnomon/src/rerank/mod.rs")
        )

        self.assertEqual(code, 0, stderr)
        self.assertEqual(cargo_args, ["--package=gnomon", "--test=embed"])

    def test_a_source_file_the_map_does_not_name_runs_its_directorys_test_files(self):
        code, words, cargo_args, stderr = self.run_diff(diff("crates/gnomon/src/embed/local.rs"))

        self.assertEqual(code, 0, stderr)
        self.assertIn("--file=crates/gnomon/src/embed/local.rs", words)
        self.assertEqual(cargo_args, ["--package=gnomon", "--test=embed"])
        self.assertIn("the map gives no test file for crates/gnomon/src/embed/local.rs", stderr)

    def test_a_change_to_the_model_runs_its_tests_and_the_erasure_property_test(self):
        self.checkout.write("crates/gnomon/tests/erase_oracle.rs")
        self.checkout.write("crates/gnomon-model/tests/properties.rs")
        self.checkout.write_map(
            {
                "crates/gnomon-model/src/lib.rs": [
                    "crates/gnomon-model/tests/properties.rs",
                    "crates/gnomon/tests/erase_oracle.rs",
                ]
            }
        )

        code, words, cargo_args, stderr = self.run_diff(diff("crates/gnomon-model/src/lib.rs"))

        self.assertEqual(code, 0, stderr)
        self.assertIn("--file=crates/gnomon-model/src/lib.rs", words)
        self.assertEqual(
            cargo_args,
            ["--package=gnomon", "--package=gnomon-model", "--test=erase_oracle", "--test=properties"],
        )

    def test_a_diff_that_changes_no_mutated_source_runs_nothing(self):
        path = self.checkout.write(
            "pr.diff",
            diff("README.md", "crates/gnomon/tests/embed.rs", "crates/gnomon-node/src/lib.rs")
            + "diff --git a/crates/gnomon/src/gone.rs b/crates/gnomon/src/gone.rs\n"
            + "--- a/crates/gnomon/src/gone.rs\n+++ /dev/null\n@@ -1 +0,0 @@\n-old\n",
        )

        code, words, stderr = self.checkout.run("--in-diff", str(path))

        self.assertEqual((code, words), (0, []), stderr)
        self.assertIn("changes no source file of gnomon, gnomon-server, gnomon-model", stderr)

    def test_a_diff_without_the_a_and_b_prefixes_is_refused(self):
        # `git diff` writes i/ and w/ under diff.mnemonicPrefix, which
        # cargo-mutants reads as a diff that changes nothing.
        path = self.checkout.write("pr.diff", diff("x").replace("a/", "i/").replace("b/", "w/"))

        code, words, stderr = self.checkout.run("--in-diff", str(path))

        self.assertNotEqual(code, 0)
        self.assertIn("--src-prefix=a/ --dst-prefix=b/", stderr)

# Stands in for `cargo mutants`: writes the results STUB names, as cargo-mutants
# lays them out, and exits with its code.
STUB = """#!/usr/bin/env python3
import json, os, sys
from pathlib import Path
stub = json.loads(os.environ["STUB"])
if "mutants" in stub:
    out = Path(os.environ["CARGO_MUTANTS_OUTPUT"]) / "mutants.out"
    out.mkdir(parents=True)
    (out / "mutants.json").write_text(json.dumps([{}] * stub["mutants"]))
    for name in ("caught", "missed", "timeout", "unviable"):
        (out / f"{name}.txt").write_text("".join(f"{m}\\n" for m in stub.get(name, [])))
sys.exit(stub["exit"])
"""


class Report(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.checkout = Checkout(self.dir.name)
        self.checkout.write("crates/gnomon/tests/embed.rs")
        self.checkout.write_map({"crates/gnomon/src/embed/mod.rs": ["crates/gnomon/tests/embed.rs"]})
        self.diff = self.checkout.write("pr.diff", diff("crates/gnomon/src/embed/mod.rs"))
        self.checkout.write("bin/cargo", STUB).chmod(0o755)

    def tearDown(self):
        self.dir.cleanup()

    def script(self, *args, stub=None):
        env = {k: v for k, v in os.environ.items() if k != "CARGO_MUTANTS_OUTPUT"}
        env["PATH"] = f"{self.checkout.root / 'bin'}{os.pathsep}{env['PATH']}"
        env["STUB"] = json.dumps(stub)
        command = [sys.executable, str(SCRIPT), "--root", str(self.checkout.root), *args]
        return subprocess.run(command, capture_output=True, text=True, env=env)

    def run_then_report(self, **stub):
        run = self.script("--in-diff", str(self.diff), stub=stub)
        self.assertEqual(run.returncode, stub["exit"], run.stderr)
        report = self.script("--report")
        self.assertEqual(report.returncode, 0, report.stderr)
        return report.stdout

    def test_the_report_lists_the_survivors_and_timeouts(self):
        report = self.run_then_report(
            exit=2, mutants=4, caught=["a"], unviable=["b"], missed=["embed.rs:3:5: replace x"],
            timeout=["embed.rs:9:1: replace y"],
        )

        self.assertIn("1 survivor in the changed lines", report)
        self.assertIn("embed.rs:3:5: replace x", report)
        self.assertIn("1 timeout", report)
        self.assertIn("embed.rs:9:1: replace y", report)
        self.assertIn("1 killed, 1 survived, 1 timed out, 1 unviable", report)

    def test_a_run_that_killed_every_mutant_reports_no_survivors(self):
        report = self.run_then_report(exit=0, mutants=1, caught=["a"])

        self.assertIn("No survivors in the changed lines", report)

    def test_changed_lines_with_no_mutant_report_no_survivors(self):
        self.run_then_report(exit=2, mutants=1, missed=["an earlier run's survivor"])

        report = self.run_then_report(exit=0)

        self.assertIn("No survivors in the changed lines", report)
        self.assertNotIn("an earlier run's survivor", report)

    def test_a_run_that_failed_does_not_report_no_survivors(self):
        # Exit 4: the tests failed on the unmutated tree.
        report = self.run_then_report(exit=4, mutants=3)

        self.assertIn("did not finish", report)
        self.assertIn("exited with 4", report)
        self.assertIn("3 of 3 mutants were not tested", report)
        self.assertNotIn("No survivors", report)

    def test_a_run_that_was_stopped_reports_what_it_found_so_far(self):
        # A step timeout kills the runner, so it records no exit status.
        self.checkout.write("target/mutants.out/mutants.json", "[{}, {}, {}]")
        self.checkout.write("target/mutants.out/missed.txt", "embed.rs:3:5: replace x\n")

        report = self.script("--report").stdout

        self.assertIn("did not finish", report)
        self.assertIn("embed.rs:3:5: replace x", report)
        self.assertIn("2 of 3 mutants were not tested", report)

    def test_a_refused_diff_leaves_no_earlier_result_to_report(self):
        self.run_then_report(exit=0, mutants=1, caught=["a"])
        self.diff.write_text(diff("x").replace("a/", "i/").replace("b/", "w/"))
        self.assertNotEqual(self.script("--in-diff", str(self.diff), stub={"exit": 0}).returncode, 0)

        report = self.script("--report").stdout

        self.assertIn("did not finish", report)
        self.assertNotIn("No survivors", report)

    def test_a_later_sweep_does_not_take_the_diff_runs_exit_status(self):
        self.run_then_report(exit=0, mutants=1, caught=["a"])
        self.script("crates/gnomon/src/embed", stub={"exit": 4})

        report = self.script("--report").stdout

        self.assertIn("did not finish", report)


if __name__ == "__main__":
    unittest.main()
