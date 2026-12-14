"""Tests of scripts/coverage-map.py on fixture coverage exports and migration files (#204, #214).
Run: python3 scripts/test_coverage_map.py"""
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
        for crate in ("gnomon", "gnomon-server", "gnomon-model"):
            self.write(f"crates/{crate}/Cargo.toml", f'[package]\nname = "{crate}"\n')
            self.write(f"crates/{crate}/src/lib.rs", "")

    def write(self, relative, text):
        path = self.root / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text(text)

    def export(self, test_file, covered, uncovered=(), lines=None):
        """Writes the lcov export `llvm-cov export -format=lcov` gives for
        `test_file`'s binary, with absolute paths, as llvm-cov writes them:
        the files it executed (line 1 of each), the files it holds but did
        not execute, and in `lines` the lines it executed of other files, as
        {file: [line, ...]}."""
        records = {f: {1: 3} for f in covered}
        records.update({f: {1: 0} for f in uncovered})
        for f, executed in (lines or {}).items():
            records.setdefault(f, {1: 0}).update({n: 2 for n in executed})
        out = []
        for f, counts in records.items():
            out.append(f"SF:{self.root / f}")
            out.extend(f"DA:{n},{count}" for n, count in sorted(counts.items()))
            out.append(f"LH:{sum(1 for c in counts.values() if c)}")
            out.append(f"LF:{len(counts)}")
            out.append("end_of_record")
        path = self.exports / (test_file + ".lcov")
        path.parent.mkdir(parents=True, exist_ok=True)
        path.write_text("\n".join(out) + "\n")

    def run(self):
        return subprocess.run(
            [sys.executable, str(SCRIPT), "--root", str(self.root), "--exports", str(self.exports), "--out", str(self.out)],
            capture_output=True,
            text=True,
        )

    def map(self):
        return json.loads(self.out.read_text())


# Migration files for the SQL part of the map. gnomon.search is called from
# Rust; it calls gnomon.search_vector, which nothing else calls.
# gnomon.write_version inserts Versions, and gnomon.index_version is the
# trigger on that insert. gnomon.forgotten has no caller at all.
SEARCH_SQL = """\
create function gnomon.search(p_query text) returns setof uuid language sql as $$
  select id from gnomon.search_vector(p_query) -- a comment naming gnomon.forgotten()
$$;

create function gnomon.search_vector(p_query text) returns setof uuid language sql as $$
  select id from gnomon.version where text = p_query
$$;
"""
WRITE_SQL = """\
create function gnomon.write_version(p_text text) returns void language plpgsql as $fn$
  begin
    insert into gnomon.version (text) values (p_text);
  end
$fn$;

create function gnomon.index_version() returns trigger language plpgsql as $fn$
  begin
    return new;
  end
$fn$;

create trigger version_index after insert on gnomon.version
  for each row execute function gnomon.index_version();
"""
# The Rust that calls them. A name in a comment is no call.
TRANSACTION_RS = """\
fn search() {
    // gnomon.write_version is written elsewhere.
    query("select * from gnomon.search($1)");
}

fn write() {
    query("select gnomon.write_version($1)");
}
"""


class CoverageMap(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.checkout = Checkout(self.dir.name)
        self.checkout.export("crates/gnomon/src/lib.rs", [])
        self.checkout.export("crates/gnomon-server/src/lib.rs", [])
        self.checkout.export("crates/gnomon-model/src/lib.rs", [])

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

    def test_the_models_source_maps_to_its_tests_and_the_erasure_property_test(self):
        c = self.checkout
        tests = ["crates/gnomon-model/tests/properties.rs", "crates/gnomon/tests/erase_oracle.rs"]
        for test_file in tests:
            c.write(test_file, "")
            c.export(test_file, ["crates/gnomon-model/src/lib.rs"])

        result = c.run()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(c.map()["rust"]["crates/gnomon-model/src/lib.rs"], tests)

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


class SqlMap(unittest.TestCase):
    """Each SQL function maps through the Rust lines that call it to the test
    files that execute those lines."""

    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        c = self.checkout = Checkout(self.dir.name)
        c.write("crates/gnomon/migrations/0001_search.sql", SEARCH_SQL)
        c.write("crates/gnomon/migrations/0002_write.sql", WRITE_SQL)
        c.write("crates/gnomon/src/transaction.rs", TRANSACTION_RS)
        for name in ("search", "write", "other"):
            c.write(f"crates/gnomon/tests/{name}.rs", "")
        c.export("crates/gnomon/src/lib.rs", [])
        c.export("crates/gnomon-server/src/lib.rs", [])
        c.export("crates/gnomon-model/src/lib.rs", [])
        # Each test file runs a different part of transaction.rs: search.rs
        # the call of gnomon.search, write.rs the call of
        # gnomon.write_version, other.rs only the comment's line.
        c.export("crates/gnomon/tests/search.rs", [], lines={"crates/gnomon/src/transaction.rs": [1, 3]})
        c.export("crates/gnomon/tests/write.rs", [], lines={"crates/gnomon/src/transaction.rs": [6, 7]})
        c.export("crates/gnomon/tests/other.rs", [], lines={"crates/gnomon/src/transaction.rs": [1, 2]})
        c.write("crates/gnomon/migrations/0003_forgotten.sql", "")

    def tearDown(self):
        self.dir.cleanup()

    def test_a_function_maps_through_the_rust_line_that_calls_it(self):
        result = self.checkout.run()

        self.assertEqual(result.returncode, 0, result.stderr)
        sql = self.checkout.map()["sql"]
        self.assertEqual(sql["gnomon.search"], ["crates/gnomon/tests/search.rs"])
        self.assertEqual(sql["gnomon.write_version"], ["crates/gnomon/tests/write.rs"])

    def test_a_function_called_only_by_another_function_inherits_its_test_files(self):
        result = self.checkout.run()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.checkout.map()["sql"]["gnomon.search_vector"], ["crates/gnomon/tests/search.rs"])

    def test_a_trigger_function_inherits_the_test_files_of_what_writes_its_table(self):
        result = self.checkout.run()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.checkout.map()["sql"]["gnomon.index_version"], ["crates/gnomon/tests/write.rs"])

    def test_a_test_file_that_calls_a_function_itself_maps_to_it(self):
        c = self.checkout
        c.write("crates/gnomon/tests/other.rs", 'fn t() {\n    sql("select gnomon.search_vector($1)");\n}\n')
        c.export("crates/gnomon/tests/other.rs", [], lines={"crates/gnomon/tests/other.rs": [1, 2]})

        result = c.run()

        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(c.map()["sql"]["gnomon.search_vector"], ["crates/gnomon/tests/other.rs", "crates/gnomon/tests/search.rs"])

    def test_a_function_with_no_test_files_fails_the_run_and_is_named(self):
        c = self.checkout
        c.write(
            "crates/gnomon/migrations/0003_forgotten.sql",
            "create function gnomon.forgotten() returns int language sql as $$ select 1 $$;\n",
        )

        result = c.run()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("gnomon.forgotten", result.stderr)
        self.assertNotIn("gnomon.search", result.stderr)


if __name__ == "__main__":
    unittest.main()
