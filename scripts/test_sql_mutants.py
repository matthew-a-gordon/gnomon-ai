"""Tests of scripts/sql-mutants.py on fixture migration files (#214). Run: python3 scripts/test_sql_mutants.py"""
import json
import os
import signal
import subprocess
import sys
import tempfile
import time
import unittest
from pathlib import Path

SCRIPT = Path(__file__).with_name("sql-mutants.py")

# A migration file with one function whose body holds every kind of site, and
# the same operators in places that are never mutated: comments, string
# literals, top-level DDL and the function's own header.
SEARCH = """\
-- A comment at the top: a = b and c < d.
create table gnomon.item (
  tenant_id uuid not null,
  valid_from timestamptz not null,
  valid_to timestamptz not null,
  check (valid_from < valid_to and tenant_id is not null)
);

create policy item_tenant on gnomon.item using (tenant_id = gnomon.caller_tenant());

/* A block comment: x <= y or z <> w. */
create function gnomon.find(p_tenant_id uuid, p_at timestamptz)
  returns setof uuid
  language plpgsql stable set enable_seqscan = off
  as $fn$
  begin
    -- In the body, but a comment: p_at <= now() and false.
    if p_at is null or p_tenant_id is null then
      raise exception using errcode = 'invalid_parameter_value', message = 'a <= b and c';
    end if;
    return query
      select i.tenant_id from gnomon.item i
      where i.tenant_id = p_tenant_id
        and i.valid_from <= p_at and p_at < i.valid_to;
  end
  $fn$;
"""


class Checkout:
    """A throwaway checkout: migration files, the coverage map's SQL part, and
    the accepted-SQL file."""

    def __init__(self, path):
        self.root = Path(path)
        self.migrations = self.root / "crates" / "gnomon" / "migrations"
        self.migrations.mkdir(parents=True)
        self.accepted = self.root / ".cargo" / "sql-mutants.toml"
        self.accepted.parent.mkdir(parents=True)
        self.write_map({})

    def write(self, name, text):
        (self.migrations / name).write_text(text)

    def write_map(self, sql):
        (self.root / ".cargo" / "coverage-map.json").write_text(json.dumps({"test_files": [], "rust": {}, "sql": sql}))

    def accept(self, *entries):
        lines = []
        for entry in entries:
            lines.append("[[accepted]]")
            for key, value in entry.items():
                lines.append(f"{key} = {json.dumps(value)}")
            lines.append("")
        self.accepted.write_text("\n".join(lines))

    def run(self, *args, **kwargs):
        return subprocess.run(
            [sys.executable, str(SCRIPT), "--root", str(self.root), *args],
            capture_output=True,
            text=True,
            **kwargs,
        )

    def mutants(self, *args):
        """The mutants list mode prints, as (function, operator, original,
        replacement, accepted) tuples."""
        result = self.run("list", *args)
        if result.returncode != 0:
            raise AssertionError(result.stderr)
        found = []
        for line in result.stdout.splitlines():
            fields = line.split("\t")
            found.append((fields[1], fields[2], fields[3], fields[4], fields[5] == "accepted"))
        return found


class ListMode(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.checkout = Checkout(self.dir.name)
        self.checkout.write("0001_search.sql", SEARCH)

    def tearDown(self):
        self.dir.cleanup()

    def test_sites_are_found_inside_the_dollar_quoted_body_and_nowhere_else(self):
        mutants = self.checkout.mutants()

        self.assertEqual(
            sorted(m[:4] for m in mutants),
            sorted(
                [
                    ("gnomon.find", "or", "p_at is null or p_tenant_id is null", "p_at is null and p_tenant_id is null"),
                    ("gnomon.find", "=", "i.tenant_id = p_tenant_id", "i.tenant_id <> p_tenant_id"),
                    ("gnomon.find", "<=", "i.valid_from <= p_at", "i.valid_from < p_at"),
                    ("gnomon.find", "<", "p_at < i.valid_to", "p_at <= i.valid_to"),
                    ("gnomon.find", "and", "i.tenant_id = p_tenant_id and i.valid_from <= p_at", "i.tenant_id = p_tenant_id or i.valid_from <= p_at"),
                    ("gnomon.find", "and", "i.valid_from <= p_at and p_at < i.valid_to", "i.valid_from <= p_at or p_at < i.valid_to"),
                    ("gnomon.find", "drop term", "i.tenant_id = p_tenant_id", "true"),
                    ("gnomon.find", "drop term", "i.valid_from <= p_at", "true"),
                    ("gnomon.find", "drop term", "p_at < i.valid_to", "true"),
                ]
            ),
        )

    def test_a_term_of_an_or_is_dropped_by_making_it_false(self):
        self.checkout.write(
            "0001_search.sql",
            "create function gnomon.any_of(p int) returns setof int language sql as $$\n"
            "  select x from gnomon.t where (x > p) or x = 0\n$$;\n",
        )

        drops = [m[2:4] for m in self.checkout.mutants() if m[1] == "drop term"]

        self.assertEqual(drops, [("(x > p)", "false"), ("x = 0", "false")])

    def test_a_join_condition_is_a_site_and_the_and_of_a_between_is_not(self):
        self.checkout.write(
            "0001_search.sql",
            "create function gnomon.joined(p int) returns setof int language sql as $$\n"
            "  select a.x from gnomon.a a join gnomon.b b on b.id = a.id and b.n between 1 and p\n"
            "  left join lateral (select 1) c on true\n"
            "  insert into gnomon.c values (1) on conflict do nothing\n$$;\n",
        )

        mutants = [m[1:4] for m in self.checkout.mutants()]

        self.assertIn(("drop term", "b.id = a.id", "true"), mutants)
        self.assertIn(("drop term", "b.n between 1 and p", "true"), mutants)
        self.assertNotIn("true", [m[1] for m in mutants], "a condition of just true has nothing to drop")
        self.assertEqual([m for m in mutants if m[0] == "and"], [("and", "b.id = a.id and b.n between 1 and p", "b.id = a.id or b.n between 1 and p")])

    def test_assignments_are_not_comparisons(self):
        self.checkout.write(
            "0001_search.sql",
            "create function gnomon.assign(p int) returns int language plpgsql as $fn$\n"
            "  declare v int := 0; n int;\n"
            "  begin\n"
            "    update gnomon.t set a = p, b = 2 where c = p;\n"
            "    get diagnostics n = row_count;\n"
            "    v := gnomon.other(q => p);\n"
            "    return v;\n"
            "  end\n$fn$;\n",
        )

        mutants = [m[1:3] for m in self.checkout.mutants()]

        self.assertEqual(mutants, [("drop term", "c = p"), ("=", "c = p")])

    def test_list_mode_takes_one_function_or_one_file(self):
        self.checkout.write("0002_more.sql", "create function gnomon.other(p int) returns bool language sql as $$ select p < 1 $$;\n")

        by_function = {m[0] for m in self.checkout.mutants("--function", "gnomon.other")}
        by_file = {m[0] for m in self.checkout.mutants("--file", "crates/gnomon/migrations/0001_search.sql")}

        self.assertEqual(by_function, {"gnomon.other"})
        self.assertEqual(by_file, {"gnomon.find"})

    def test_an_unknown_function_fails_and_is_named(self):
        result = self.checkout.run("list", "--function", "gnomon.missing")

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("gnomon.missing", result.stderr)


class Accepted(unittest.TestCase):
    TENANT = {
        "function": "gnomon.find",
        "operator": "drop term",
        "original": "i.tenant_id = p_tenant_id",
        "replacement": "true",
        "reason": "Equivalent: row-level security repeats the Tenant predicate.",
    }

    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.checkout = Checkout(self.dir.name)
        self.checkout.write("0001_search.sql", SEARCH)

    def tearDown(self):
        self.dir.cleanup()

    def test_an_entry_accepts_the_mutant_it_names_by_function_operator_and_text(self):
        self.checkout.accept(self.TENANT)

        accepted = [m[:4] for m in self.checkout.mutants() if m[4]]

        self.assertEqual(accepted, [("gnomon.find", "drop term", "i.tenant_id = p_tenant_id", "true")])

    def test_an_entry_for_another_function_or_operator_accepts_nothing(self):
        self.checkout.accept({**self.TENANT, "function": "gnomon.other"}, {**self.TENANT, "operator": "="})

        self.assertEqual([m for m in self.checkout.mutants() if m[4]], [])

    def test_a_stale_entry_brings_its_mutant_back_and_is_named(self):
        self.checkout.accept(self.TENANT)
        self.checkout.write("0001_search.sql", SEARCH.replace("where i.tenant_id = p_tenant_id", "where i.tenant_id = $1"))

        result = self.checkout.run("list")
        mutants = self.checkout.mutants()

        self.assertIn(("gnomon.find", "drop term", "i.tenant_id = $1", "true", False), mutants)
        self.assertEqual([m for m in mutants if m[4]], [])
        self.assertIn("i.tenant_id = p_tenant_id", result.stderr)
        self.assertIn("matches no mutant", result.stderr)

    def test_an_entry_without_a_reason_fails(self):
        entry = dict(self.TENANT)
        del entry["reason"]
        self.checkout.accept(entry)

        result = self.checkout.run("list")

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("entry 1 of", result.stderr)
        self.assertIn("has no reason", result.stderr)


# Stand-in commands for run mode. Each sees the migration files as mutated.
# The apply command fails on a mutant that breaks the SQL, and the test
# command fails when the Valid-time bound is flipped, as a real test would.
APPLY = f"{sys.executable} -c \"import sys,pathlib; sys.exit('syntax' if 'p_at <= i.valid_to' in pathlib.Path('crates/gnomon/migrations/0001_search.sql').read_text() else 0)\""
TESTS = f"{sys.executable} -c \"import sys,pathlib; sys.exit(1 if 'i.valid_from < p_at' in pathlib.Path('crates/gnomon/migrations/0001_search.sql').read_text() else 0)\""


class RunMode(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.checkout = Checkout(self.dir.name)
        self.checkout.write("0001_search.sql", SEARCH)
        self.checkout.write_map({"gnomon.find": ["crates/gnomon/tests/search.rs"]})
        self.checkout.accept(Accepted.TENANT)

    def tearDown(self):
        self.dir.cleanup()

    def run_mode(self, *args, apply=APPLY, build="true", tests=TESTS):
        return self.checkout.run(
            "run", "--function", "gnomon.find", "--apply-command", apply, "--build-command", build, "--test-command", tests, *args
        )

    def outcomes(self, stdout):
        """Each mutant's outcome, keyed by operator and original text."""
        found = {}
        for line in stdout.splitlines():
            fields = line.split("\t")
            if len(fields) >= 6 and fields[0] in ("killed", "survived", "unviable", "accepted"):
                found[(fields[3], fields[4])] = fields[0]
        return found

    def test_each_mutant_is_unviable_killed_survived_or_accepted(self):
        result = self.run_mode()

        outcomes = self.outcomes(result.stdout)
        self.assertEqual(outcomes[("<", "p_at < i.valid_to")], "unviable")
        self.assertEqual(outcomes[("<=", "i.valid_from <= p_at")], "killed")
        self.assertEqual(outcomes[("=", "i.tenant_id = p_tenant_id")], "survived")
        self.assertEqual(outcomes[("drop term", "i.tenant_id = p_tenant_id")], "accepted")
        self.assertEqual(len(outcomes), 9)
        self.assertIn("killed 1, survived 6, unviable 1, accepted 1", result.stdout)
        self.assertNotEqual(result.returncode, 0, "a survivor fails the run")

    def test_an_accepted_mutant_is_still_run_and_reported_if_it_is_killed(self):
        # An accepted mutant that a test now kills no longer needs its entry.
        result = self.run_mode(tests=f"{sys.executable} -c \"import sys,pathlib; sys.exit(1 if 'where true' in pathlib.Path('crates/gnomon/migrations/0001_search.sql').read_text() else 0)\"")

        self.assertEqual(self.outcomes(result.stdout)[("drop term", "i.tenant_id = p_tenant_id")], "killed")
        self.assertIn("accepted but killed", result.stdout)

    def test_the_run_reports_each_mutants_time(self):
        result = self.run_mode()

        for line in result.stdout.splitlines():
            fields = line.split("\t")
            if fields[0] in ("killed", "survived", "accepted"):
                self.assertRegex(fields[-1], r"^apply \d+\.\ds build \d+\.\ds tests \d+\.\ds$")

    def test_the_commands_get_the_functions_test_files_from_the_map(self):
        out = self.checkout.root / "args.txt"
        record = f"{sys.executable} -c \"import os; open('{out}', 'a').write(os.environ['SQL_MUTANTS_TEST_FILES'] + chr(10))\""

        self.run_mode(tests=record)

        self.assertEqual(set(out.read_text().split("\n")) - {""}, {"crates/gnomon/tests/search.rs"})

    def test_a_function_with_no_test_files_in_the_map_fails_before_any_mutant(self):
        self.checkout.write_map({})

        result = self.run_mode()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("gnomon.find", result.stderr)
        self.assertIn("no test files", result.stderr)

    def test_the_file_is_restored_after_every_mutant_and_a_failing_command(self):
        # The build passes on the unmutated file and fails on the first mutant.
        original = self.checkout.root / "original.sql"
        original.write_text(SEARCH)
        migration = self.checkout.migrations / "0001_search.sql"
        build = f"{sys.executable} -c \"import sys,pathlib; sys.exit(pathlib.Path('{migration}').read_text() != pathlib.Path('{original}').read_text())\""

        result = self.run_mode(build=build)

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("the build failed on mutant 1", result.stderr)
        self.assertEqual((self.checkout.migrations / "0001_search.sql").read_text(), SEARCH)

    def test_the_file_is_restored_after_a_full_run(self):
        self.run_mode()

        self.assertEqual((self.checkout.migrations / "0001_search.sql").read_text(), SEARCH)

    def test_the_file_is_restored_when_the_run_is_interrupted(self):
        # The tests pass at once on the unmutated file, the baseline, and hang
        # on the first mutant.
        started = self.checkout.root / "started"
        original = self.checkout.root / "original.sql"
        original.write_text(SEARCH)
        migration = self.checkout.migrations / "0001_search.sql"
        slow = (
            f"{sys.executable} -c \"import time,pathlib; m = pathlib.Path('{migration}').read_text() != pathlib.Path('{original}').read_text(); "
            f"m and pathlib.Path('{started}').touch(); m and time.sleep(30)\""
        )
        process = subprocess.Popen(
            [sys.executable, str(SCRIPT), "--root", str(self.checkout.root), "run", "--function", "gnomon.find",
             "--apply-command", "true", "--build-command", "true", "--test-command", slow],
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            start_new_session=True,
        )
        try:
            deadline = time.monotonic() + 20
            while not started.exists() and time.monotonic() < deadline:
                time.sleep(0.05)
            self.assertTrue(started.exists(), "the first mutant's tests started")
            self.assertNotEqual((self.checkout.migrations / "0001_search.sql").read_text(), SEARCH, "a mutant is applied")
            os.killpg(process.pid, signal.SIGINT)
            process.communicate(timeout=20)
        finally:
            if process.poll() is None:
                os.killpg(process.pid, signal.SIGKILL)
                process.communicate()

        self.assertNotEqual(process.returncode, 0)
        self.assertEqual((self.checkout.migrations / "0001_search.sql").read_text(), SEARCH)

    def test_a_run_refuses_to_start_over_the_backup_of_an_unfinished_run(self):
        # A run killed outright cannot restore its file, so it leaves the
        # backup, and the next run stops rather than mutate a mutant.
        backup = self.checkout.root / "target" / "sql-mutants" / "backup" / "0001_search.sql"
        backup.parent.mkdir(parents=True)
        backup.write_text(SEARCH)

        result = self.run_mode()

        self.assertNotEqual(result.returncode, 0)
        self.assertIn(str(backup.relative_to(self.checkout.root)), result.stderr)
        self.assertEqual(self.outcomes(result.stdout), {})


if __name__ == "__main__":
    unittest.main()
