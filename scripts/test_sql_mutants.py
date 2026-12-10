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

    def test_function_repeats_to_take_several(self):
        self.checkout.write("0002_more.sql", "create function gnomon.other(p int) returns bool language sql as $$ select p < 1 $$;\n")
        self.checkout.write("0003_last.sql", "create function gnomon.last(p int) returns bool language sql as $$ select p > 1 $$;\n")

        chosen = {m[0] for m in self.checkout.mutants("--function", "gnomon.other", "--function", "gnomon.find")}

        self.assertEqual(chosen, {"gnomon.other", "gnomon.find"})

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


# Stand-in commands for run mode. Each reads the migration files as mutated
# from the lane's copy, which GNOMON_TEST_MIGRATIONS_DIR names, as the test
# harness does. The apply command fails on a mutant that breaks the SQL, and
# the test command fails, with nextest's exit code for failed tests, when the
# Valid-time bound is flipped, as a real test would.
def stand_in(condition, code):
    """A command that exits `code` when `condition`, a Python expression over
    `sql`, the lane's copy of 0001_search.sql, holds, and 0 otherwise."""
    read = "sql = pathlib.Path(os.environ['GNOMON_TEST_MIGRATIONS_DIR'], '0001_search.sql').read_text()"
    return f"{sys.executable} -c \"import os, sys, pathlib; {read}; sys.exit({code} if {condition} else 0)\""


# The line nextest prints for a test that failed twice, the second time after
# its retry.
FAIL_LINE = "  TRY 2 FAIL [   1.000s] (  1/9) gnomon::search the_bound_holds"


def failing(condition):
    """A stand-in that fails a test as nextest does, naming it and exiting
    100, when `condition` holds."""
    return stand_in(f"({condition}) and not print({FAIL_LINE!r})", 100)


# What nextest prints when a test fails twice, the second time after its retry,
# while another test fails once and is ended by --max-fail before its retry
# ends.
NEXTEST_KILL = """\
  TRY 1 FAIL [   5.722s] (───────) gnomon::search the_bound_holds
  TRY 1 FAIL [   5.804s] (───────) gnomon::pool a_test_ended_before_its_retry_ended
  TRY 2 TERM [   7.259s] ( 30/127) gnomon::pool a_test_ended_before_its_retry_ended
  TRY 2 TERM [   5.699s] ( 31/127) gnomon::pool another_test_ended_by_max_fail
     Summary [  13.802s] 31/127 tests run: 2 passed, 3 failed, 0 skipped
  TRY 2 FAIL [   8.070s] (  3/127) gnomon::search the_bound_holds
error: test run failed"""


# What nextest prints for a test past its time limit (`slow-timeout`'s
# `terminate-after`), tried twice, as captured from cargo-nextest 0.9.152. The
# lines with `[>` are progress, not a test's end.
NEXTEST_TIMEOUT = """\
        SLOW [> 60.000s] (───────) gnomon::search a_slow_test
TRY 1 TRMNTG [>180.000s] (───────) gnomon::search a_slow_test
   TRY 1 TMT [ 180.016s] (───────) gnomon::search a_slow_test
  TRY 2 SLOW [> 60.000s] (───────) gnomon::search a_slow_test
TRY 2 TRMNTG [>180.000s] (───────) gnomon::search a_slow_test
   TRY 2 TMT [ 180.004s] (  1/127) gnomon::search a_slow_test
     Summary [ 360.022s] 1/127 tests run: 0 passed, 1 timed out, 0 skipped
   TRY 2 TMT [ 180.004s] (  1/127) gnomon::search a_slow_test
error: test run failed"""

# The same in a profile without retries.
NEXTEST_TIMEOUT_UNRETRIED = """\
        SLOW [> 60.000s] (───────) gnomon::search a_slow_test
 TERMINATING [>180.000s] (───────) gnomon::search a_slow_test
     TIMEOUT [ 180.016s] (  1/127) gnomon::search a_slow_test
     Summary [ 180.022s] 1/127 tests run: 0 passed, 1 timed out, 0 skipped
     TIMEOUT [ 180.016s] (  1/127) gnomon::search a_slow_test
error: test run failed"""


APPLY = stand_in("'p_at <= i.valid_to' in sql", "'syntax'")
TESTS = failing("'i.valid_from < p_at' in sql")


class RunMode(unittest.TestCase):
    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.checkout = Checkout(self.dir.name)
        self.checkout.write("0001_search.sql", SEARCH)
        self.checkout.write_map({"gnomon.find": ["crates/gnomon/tests/search.rs"]})
        self.checkout.accept(Accepted.TENANT)
        # A copy of the unmutated file, for a stand-in to tell the baseline's
        # run from a mutant's, and a file for it to record its runs in.
        self.original = self.checkout.root / "original.sql"
        self.original.write_text(SEARCH)
        self.runs = self.checkout.root / "runs.txt"

    def tearDown(self):
        self.dir.cleanup()

    def assert_no_lane_left(self):
        """The checkout's file is unmutated and no lane's copy is left."""
        self.assertEqual((self.checkout.migrations / "0001_search.sql").read_text(), SEARCH)
        self.assertEqual(list((self.checkout.root / "target" / "sql-mutants" / "lanes").iterdir()), [])

    def run_mode(self, *args, apply=APPLY, build="true", tests=TESTS):
        return self.checkout.run(
            "run", "--function", "gnomon.find", "--apply-command", apply, "--build-command", build, "--test-command", tests, *args
        )

    def outcomes(self, stdout):
        """Each mutant's outcome, keyed by operator and original text."""
        found = {}
        for line in stdout.splitlines():
            fields = line.split("\t")
            if len(fields) >= 6 and fields[0] in ("killed", "survived", "unviable", "accepted", "timeout", "unconfirmed"):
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
        result = self.run_mode(tests=failing("'where true' in sql"))

        self.assertEqual(self.outcomes(result.stdout)[("drop term", "i.tenant_id = p_tenant_id")], "killed")
        self.assertIn("accepted but killed", result.stdout)

    def test_the_run_reports_each_mutants_time(self):
        result = self.run_mode()

        for line in result.stdout.splitlines():
            fields = line.split("\t")
            if fields[0] in ("killed", "survived", "accepted"):
                self.assertRegex(fields[7], r"^apply \d+\.\ds tests \d+\.\ds( confirm \d+\.\ds)?$")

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

    def test_a_kill_is_confirmed_by_the_failing_tests_passing_on_the_unmutated_files(self):
        runs, original = self.runs, self.original
        # Records whether each run saw the unmutated copy, and which failed
        # tests it was asked to run again.
        output = self.checkout.root / "nextest.txt"
        output.write_text(NEXTEST_KILL)
        tests = stand_in(
            f"(open('{runs}', 'a').write(str(sql == pathlib.Path('{original}').read_text()) + ' ' + os.environ.get('SQL_MUTANTS_ONLY', '-') + chr(10)) "
            f"and False) or ('i.valid_from < p_at' in sql and not print(pathlib.Path('{output}').read_text()))",
            100,
        )

        result = self.run_mode(tests=tests)

        self.assertEqual(self.outcomes(result.stdout)[("<=", "i.valid_from <= p_at")], "killed")
        lines = runs.read_text().splitlines()
        self.assertEqual(lines[0], "True -", "the baseline")
        self.assertEqual([l for l in lines[1:] if l.startswith("True")], ["True gnomon::search the_bound_holds"], "one confirmation, of the failed test")
        killed = [l for l in result.stdout.splitlines() if l.startswith("killed")]
        self.assertTrue(killed[0].endswith("by gnomon::search the_bound_holds"), killed)

    def test_a_mutant_runs_first_the_tests_that_killed_earlier_mutants_of_its_function(self):
        runs, original = self.runs, self.original
        # The test the_tenant_holds fails on every mutant that changes the
        # Tenant predicate; each run writes which tests it was asked for.
        tests = stand_in(
            f"(sql != pathlib.Path('{original}').read_text() and open('{runs}', 'a').write(os.environ.get('SQL_MUTANTS_ONLY', 'all') + chr(10)) and False) "
            "or ('p_tenant_id' not in sql.split('where', 1)[1].split('and', 1)[0] or 'i.tenant_id <>' in sql) "
            "and 'gnomon::search the_tenant_holds' in os.environ.get('SQL_MUTANTS_ONLY', 'gnomon::search the_tenant_holds') "
            "and not print('  TRY 2 FAIL [   1.000s] (  1/9) gnomon::search the_tenant_holds')",
            100,
        )

        result = self.run_mode(tests=tests)

        outcomes = self.outcomes(result.stdout)
        self.assertEqual(outcomes[("=", "i.tenant_id = p_tenant_id")], "killed")
        self.assertEqual(outcomes[("drop term", "i.tenant_id = p_tenant_id")], "killed")
        self.assertEqual(outcomes[("<=", "i.valid_from <= p_at")], "survived")
        # The first kill takes the whole run, and its failed test runs alone
        # on the mutant once more. Each later mutant runs the killer first:
        # the second Tenant mutant dies there, and each other mutant goes on
        # to the whole run.
        asked = runs.read_text().splitlines()
        self.assertEqual(asked.count("all"), 8 - 1)
        self.assertEqual(asked.count("gnomon::search the_tenant_holds"), 1 + 8 - 2)

    def test_a_test_that_fails_in_the_whole_run_but_passes_alone_on_the_mutant_is_unconfirmed(self):
        # Load from the other tests, never the mutant, failed it: run alone on
        # the mutant it passes, so no kill is counted.
        output = self.checkout.root / "nextest.txt"
        output.write_text(NEXTEST_KILL)
        tests = stand_in(
            f"'i.valid_from < p_at' in sql and 'SQL_MUTANTS_ONLY' not in os.environ and not print(pathlib.Path('{output}').read_text())",
            100,
        )

        result = self.run_mode(tests=tests)

        self.assertEqual(self.outcomes(result.stdout)[("<=", "i.valid_from <= p_at")], "unconfirmed")
        self.assertNotIn("killed", self.outcomes(result.stdout).values())

    def test_the_default_container_prefix_is_the_checkouts_own(self):
        record = self.checkout.root / "prefixes.txt"
        tests = stand_in(f"open('{record}', 'a').write(os.environ['GNOMON_TEST_CONTAINER_PREFIX'] + chr(10)) and False", 0)
        other = Checkout(self.dir.name + "/other")
        other.write("0001_search.sql", SEARCH)
        other.write_map({"gnomon.find": ["crates/gnomon/tests/search.rs"]})
        env = {k: v for k, v in os.environ.items() if k != "GNOMON_TEST_CONTAINER_PREFIX"}

        for checkout in (self.checkout, other):
            checkout.run("run", "--function", "gnomon.find", "--apply-command", APPLY, "--build-command", "true", "--test-command", tests, env=env)

        prefixes = set(record.read_text().splitlines())
        self.assertEqual(len(prefixes), 2, "two checkouts, two prefixes, so neither run removes the other's containers")
        self.assertTrue(all(p.startswith("gnomon-sql-mutants-") for p in prefixes), prefixes)

    def test_a_kill_whose_tests_fail_on_the_unmutated_files_too_is_unconfirmed(self):
        # After the baseline, the tests fail whatever the files hold, as when
        # the host or the database fails them.
        count = self.checkout.root / "count"
        tests = failing(f"len(open('{count}', 'a+').write('x') and open('{count}').read()) > 1")

        result = self.run_mode(tests=tests)

        outcomes = self.outcomes(result.stdout)
        self.assertEqual(set(outcomes.values()), {"unconfirmed", "unviable"})
        self.assertIn("unconfirmed 8", result.stdout)
        self.assertNotEqual(result.returncode, 0)

    def test_a_run_whose_only_failures_are_nextest_timeouts_is_a_timeout_not_a_kill(self):
        # As retried (`TRY 2 TMT`) and, in a profile without retries, as not
        # (`TIMEOUT`).
        for printed in (NEXTEST_TIMEOUT, NEXTEST_TIMEOUT_UNRETRIED):
            with self.subTest(printed.splitlines()[-2]):
                tests = stand_in(f"'i.valid_from < p_at' in sql and not print({printed!r})", 100)

                result = self.run_mode(tests=tests)

                self.assertEqual(self.outcomes(result.stdout)[("<=", "i.valid_from <= p_at")], "timeout")
                self.assertNotEqual(result.returncode, 0)

    def test_a_failure_that_times_out_when_run_alone_on_the_mutant_is_a_timeout(self):
        # A test fails in the whole run, and run alone on the mutant it passes
        # nextest's time limit: a hang no test caught in time, not a kill.
        tests = stand_in(
            "'i.valid_from < p_at' in sql and not print("
            f"{NEXTEST_TIMEOUT!r} if 'SQL_MUTANTS_ONLY' in os.environ else {NEXTEST_KILL!r})",
            100,
        )

        result = self.run_mode(tests=tests)

        self.assertEqual(self.outcomes(result.stdout)[("<=", "i.valid_from <= p_at")], "timeout")

    def test_a_failure_beside_a_timeout_is_confirmed_alone_and_kills(self):
        # One test fails on the mutant while another passes the time limit:
        # only the failure is run again, and it alone names the kill.
        asked = self.checkout.root / "asked.txt"
        tests = stand_in(
            f"'i.valid_from < p_at' in sql and (open('{asked}', 'a').write(os.environ.get('SQL_MUTANTS_ONLY', 'all') + chr(10)) or True) "
            f"and not print({NEXTEST_TIMEOUT!r} + chr(10) + {FAIL_LINE!r})",
            100,
        )

        result = self.run_mode(tests=tests)

        self.assertEqual(self.outcomes(result.stdout)[("<=", "i.valid_from <= p_at")], "killed")
        self.assertEqual(asked.read_text().splitlines(), ["all", "gnomon::search the_bound_holds"])
        killed = [l for l in result.stdout.splitlines() if l.startswith("killed")]
        self.assertTrue(killed[0].endswith("by gnomon::search the_bound_holds"), killed)

    def test_a_failed_run_that_names_no_failed_test_is_unconfirmed(self):
        # nextest exits 100 but its output names no test that failed on its
        # own: nothing says the mutant failed a test.
        tests = stand_in("'i.valid_from < p_at' in sql and not print('error: test run failed')", 100)

        result = self.run_mode(tests=tests)

        self.assertEqual(self.outcomes(result.stdout)[("<=", "i.valid_from <= p_at")], "unconfirmed")
        self.assertNotIn("killed", self.outcomes(result.stdout).values())

    def test_two_lanes_give_the_outcomes_of_one(self):
        one = self.outcomes(self.run_mode().stdout)

        two = self.outcomes(self.run_mode("--lanes", "2").stdout)

        self.assertEqual(len(one), 9)
        self.assertEqual(two, one)

    def test_each_lane_has_its_own_containers_and_copy_of_the_files_and_they_run_at_once(self):
        record = self.checkout.root / "lanes.txt"
        # Each run of the tests writes its lane's prefix, copy and times.
        tests = stand_in(
            f"open('{record}', 'a').write(' '.join([os.environ['GNOMON_TEST_CONTAINER_PREFIX'], os.environ['GNOMON_TEST_MIGRATIONS_DIR'], "
            f"os.environ['TMPDIR'], str(__import__('time').time()), str(__import__('time').sleep(0.3) or __import__('time').time())]) + chr(10)) and False",
            0,
        )

        result = self.run_mode("--lanes", "2", "--prefix", "t-sql", tests=tests)

        self.assertIn("survived 7, unviable 1, accepted 1", result.stdout, result.stderr)
        runs = [line.split() for line in record.read_text().splitlines()]
        self.assertEqual({r[0] for r in runs}, {"t-sql-1", "t-sql-2"})
        self.assertEqual(len({(r[0], r[1], r[2]) for r in runs}), 2, "one copy and one TMPDIR per lane")
        spans = sorted((float(r[3]), float(r[4])) for r in runs)
        self.assertTrue(any(b[0] < a[1] for a, b in zip(spans, spans[1:])), "two lanes' tests overlap")

    def test_a_test_command_that_fails_other_than_by_failed_tests_stops_the_run(self):
        # nextest exits 100 when tests fail. Any other failure, such as a test
        # binary that does not build or list, says nothing about the mutant,
        # and counting it killed would hide a survivor.
        result = self.run_mode(tests=stand_in("'i.valid_from < p_at' in sql", 101))

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("exited 101, which is no test failure", result.stderr)
        self.assertNotIn("killed", self.outcomes(result.stdout).values())
        self.assert_no_lane_left()

    def test_a_failing_lane_stops_the_other_lanes_and_every_file_is_restored(self):
        # One lane's tests fail other than by failed tests on the first mutant
        # while the other lane's tests hang on the second.
        original = self.original
        finished = self.checkout.root / "finished"
        tests = stand_in(
            f"('p_at is null and p_tenant_id' in sql and sys.exit(101)) or (sql != pathlib.Path('{original}').read_text() "
            f"and (__import__('time').sleep(30) or pathlib.Path('{finished}').touch()))",
            0,
        )
        started = time.monotonic()

        result = self.run_mode("--lanes", "2", apply="true", tests=tests)

        self.assertLess(time.monotonic() - started, 25, "the hanging lane was stopped")
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("which is no test failure", result.stderr)
        self.assertIn("the run stopped", result.stderr)
        self.assert_no_lane_left()
        time.sleep(1)
        self.assertFalse(finished.exists(), "the other lane's tests were ended, not left running")

    def test_a_mutant_is_written_to_the_lanes_copy_and_never_to_the_checkout(self):
        checkout_file = self.checkout.migrations / "0001_search.sql"
        original = self.original
        seen = self.checkout.root / "seen.txt"
        # Records whether the checkout's file was untouched while the lane's
        # copy held a mutant.
        record = stand_in(
            f"open('{seen}', 'a').write(str(pathlib.Path('{checkout_file}').read_text() == pathlib.Path('{original}').read_text() != sql) + chr(10))",
            0,
        )

        result = self.run_mode(tests=record)

        # The baseline's run sees the unmutated copy, and each of the 8 viable
        # mutants its own.
        self.assertEqual(seen.read_text().split(), ["False"] + ["True"] * 8, result.stderr)
        self.assertEqual(checkout_file.read_text(), SEARCH)

    def test_the_file_is_restored_after_a_full_run(self):
        self.run_mode()

        self.assertEqual((self.checkout.migrations / "0001_search.sql").read_text(), SEARCH)

    def test_the_file_is_restored_when_the_run_is_interrupted(self):
        # The tests pass at once on the unmutated file, the baseline, and hang
        # on the first mutant.
        started = self.checkout.root / "started"
        original = self.original
        slow = stand_in(f"sql != pathlib.Path('{original}').read_text() and (pathlib.Path('{started}').touch() or __import__('time').sleep(30))", 0)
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
            os.killpg(process.pid, signal.SIGINT)
            process.communicate(timeout=20)
        finally:
            if process.poll() is None:
                os.killpg(process.pid, signal.SIGKILL)
                process.communicate()

        self.assertNotEqual(process.returncode, 0)
        self.assert_no_lane_left()


class Resume(unittest.TestCase):
    """A sweep runs for hours: an interrupted run resumes without running
    its finished mutants again, and chosen mutants run again on their own."""

    def setUp(self):
        self.dir = tempfile.TemporaryDirectory()
        self.checkout = Checkout(self.dir.name)
        self.checkout.write("0001_search.sql", SEARCH)
        self.checkout.write_map({"gnomon.find": ["crates/gnomon/tests/search.rs"]})
        self.checkout.accept(Accepted.TENANT)
        self.runs = self.checkout.root / "runs.txt"

    def tearDown(self):
        self.dir.cleanup()

    def counting(self, condition="'i.valid_from < p_at' in sql"):
        """The test stand-in, also writing a line to runs.txt for each run
        of a mutant's whole set of tests, the unmutated files left out."""
        original = self.checkout.root / "original.sql"
        original.write_text((self.checkout.migrations / "0001_search.sql").read_text())
        return failing(
            f"(sql != pathlib.Path('{original}').read_text() and 'SQL_MUTANTS_ONLY' not in os.environ and open('{self.runs}', 'a').write(sql[-120:].replace(chr(10), ' ') + chr(10)) and False) or ({condition})"
        )

    def run_mode(self, *args, tests=None):
        return RunMode.run_mode(self, *args, tests=tests or self.counting())

    def mutant_runs(self):
        return len(self.runs.read_text().splitlines()) if self.runs.exists() else 0

    def summary(self, stdout):
        return [line for line in stdout.splitlines() if line.startswith("killed ")][0].split(";")[0]

    def test_a_results_file_cut_off_part_way_through_a_line_resumes(self):
        self.run_mode()
        results = self.checkout.root / "target" / "sql-mutants" / "results.jsonl"
        lines = results.read_text().splitlines()
        cut = next(l for l in lines if '"outcome": "survived"' in l)
        results.write_text("\n".join([l for l in lines if l != cut] + [cut[:-40]]))
        runs = self.mutant_runs()

        resumed = self.run_mode("--resume")

        self.assertNotIn("Traceback", resumed.stderr)
        self.assertEqual(self.mutant_runs() - runs, 1, "only the mutant whose line was cut off runs again")

    def test_a_survivor_accepted_since_the_earlier_run_resumes_as_accepted(self):
        self.run_mode()
        self.checkout.accept(Accepted.TENANT, dict(Accepted.TENANT, operator="=", replacement="i.tenant_id <> p_tenant_id"))
        runs = self.mutant_runs()

        resumed = self.run_mode("--resume")

        self.assertEqual(self.mutant_runs(), runs, "nothing runs again")
        outcomes = RunMode.outcomes(self, resumed.stdout)
        self.assertEqual(outcomes[("=", "i.tenant_id = p_tenant_id")], "accepted")
        self.assertIn("survived 5, unviable 1, accepted 2", resumed.stdout)

    def test_a_resumed_run_runs_none_of_the_mutants_an_earlier_run_finished(self):
        first = self.run_mode()
        runs = self.mutant_runs()

        again = self.run_mode("--resume")

        self.assertEqual(runs, 8, "8 viable mutants ran tests")
        self.assertEqual(self.mutant_runs(), runs + 0, again.stderr)
        self.assertEqual(self.summary(again.stdout), self.summary(first.stdout))
        self.assertEqual(RunMode.outcomes(self, again.stdout), RunMode.outcomes(self, first.stdout))

    def test_an_interrupted_run_resumes_where_it_stopped(self):
        # The tests hang on the last viable mutant, and the run is interrupted
        # there.
        hang = "'i.valid_from < p_at' in sql or ('p_at < i.valid_to' not in sql and not __import__('time').sleep(30))"
        process = subprocess.Popen(
            [sys.executable, str(SCRIPT), "--root", str(self.checkout.root), "run", "--function", "gnomon.find",
             "--apply-command", APPLY, "--build-command", "true", "--test-command", self.counting(hang)],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, start_new_session=True,
        )
        try:
            deadline = time.monotonic() + 20
            while self.mutant_runs() < 8 and time.monotonic() < deadline:
                time.sleep(0.05)
            os.killpg(process.pid, signal.SIGINT)
            process.communicate(timeout=20)
        finally:
            if process.poll() is None:
                os.killpg(process.pid, signal.SIGKILL)
                process.communicate()
        self.runs.unlink()

        resumed = self.run_mode("--resume")

        self.assertEqual(self.mutant_runs(), 1, "only the interrupted mutant runs again")
        self.assertEqual(len(RunMode.outcomes(self, resumed.stdout)), 9, resumed.stdout + resumed.stderr)
        self.assertIn("killed 1, survived 6, unviable 1, accepted 1", resumed.stdout)

    def test_results_from_other_migration_files_are_not_reused(self):
        self.run_mode()
        self.checkout.write("0001_search.sql", SEARCH.replace("-- A comment at the top", "-- An edited comment"))
        self.runs.unlink()

        self.run_mode("--resume")

        self.assertEqual(self.mutant_runs(), 8)

    def test_chosen_mutants_run_again_by_their_ids(self):
        first = self.run_mode()
        ids = {fields[6]: fields[0] for fields in (l.split("\t") for l in first.stdout.splitlines()) if len(fields) > 7}
        chosen = [i for i, outcome in ids.items() if outcome == "survived"][:2]
        self.runs.unlink()

        again = self.run_mode("--mutant", chosen[0], "--mutant", chosen[1])

        self.assertEqual(self.mutant_runs(), 2)
        self.assertEqual(len(RunMode.outcomes(self, again.stdout)), 2)

    def test_the_survivors_of_the_latest_results_run_again_once_a_test_kills_them(self):
        self.run_mode()
        self.runs.unlink()

        # A new test kills every mutant.
        original = self.checkout.root / "original.sql"
        again = self.run_mode("--survivors", tests=self.counting(f"sql != pathlib.Path('{original}').read_text()"))

        # The first run's kill named its test, which now runs first on each
        # survivor and kills it there.
        self.assertEqual(
            set(RunMode.outcomes(self, again.stdout).values()), {"killed"}, "the survivors, not the accepted or the unviable"
        )
        self.assertEqual(len(RunMode.outcomes(self, again.stdout)), 6, "the 6 survivors, not the kill")
        self.assertIn("killed 6, survived 0", again.stdout)
        resumed = self.run_mode("--resume")
        self.assertIn("killed 7, survived 0, unviable 1, accepted 1", resumed.stdout)

    def test_a_second_run_in_the_same_checkout_is_refused_while_one_runs(self):
        # The first run's tests hang on every mutant.
        first = subprocess.Popen(
            [sys.executable, str(SCRIPT), "--root", str(self.checkout.root), "run", "--function", "gnomon.find",
             "--apply-command", "true", "--build-command", "true",
             "--test-command", self.counting(f"sql != pathlib.Path('{self.checkout.root / 'original.sql'}').read_text() and not __import__('time').sleep(30)")],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, start_new_session=True,
        )
        try:
            deadline = time.monotonic() + 20
            while self.mutant_runs() < 1 and time.monotonic() < deadline:
                time.sleep(0.05)

            second = self.run_mode()
        finally:
            os.killpg(first.pid, signal.SIGKILL)
            first.communicate()

        self.assertNotEqual(second.returncode, 0)
        self.assertIn("another run", second.stderr)
        self.assertEqual(self.mutant_runs(), 1, "the second run ran no mutant")

    def test_resume_does_not_combine_with_choosing_mutants(self):
        for chosen in (["--survivors"], ["--mutant", "0123456789"]):
            result = self.run_mode("--resume", *chosen)

            self.assertNotEqual(result.returncode, 0)
            self.assertIn("--resume", result.stderr)
        self.assertEqual(self.mutant_runs(), 0)

    def test_an_interrupted_run_records_no_result_for_the_mutants_it_stopped(self):
        # Every mutant's tests hang, in two lanes, and the run is interrupted.
        # Ended, the tests exit 0, as if they had passed.
        original = self.checkout.root / "original.sql"
        passes_when_ended = "(__import__('signal').signal(2, lambda *_: sys.exit(0)) or True)"
        process = subprocess.Popen(
            [sys.executable, str(SCRIPT), "--root", str(self.checkout.root), "run", "--function", "gnomon.find", "--lanes", "2",
             "--apply-command", "true", "--build-command", "true",
             "--test-command", self.counting(f"sql != pathlib.Path('{original}').read_text() and {passes_when_ended} and not __import__('time').sleep(30)")],
            stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True, start_new_session=True,
        )
        try:
            deadline = time.monotonic() + 20
            while self.mutant_runs() < 2 and time.monotonic() < deadline:
                time.sleep(0.05)
            os.killpg(process.pid, signal.SIGINT)
            process.communicate(timeout=20)
        finally:
            if process.poll() is None:
                os.killpg(process.pid, signal.SIGKILL)
                process.communicate()
        self.runs.unlink()

        self.run_mode("--resume")

        self.assertEqual(self.mutant_runs(), 8, "every viable mutant ran again: none was recorded as the run stopped")

    def test_an_unknown_mutant_id_fails_before_any_mutant(self):
        result = self.run_mode("--mutant", "0123456789")

        self.assertNotEqual(result.returncode, 0)
        self.assertIn("0123456789", result.stderr)
        self.assertEqual(self.mutant_runs(), 0)

    def test_list_mode_prints_each_mutants_id(self):
        listed = self.checkout.run("list").stdout.splitlines()
        ran = self.run_mode().stdout

        ids = [line.split("\t")[6] for line in listed]
        self.assertEqual(len(set(ids)), 9)
        for i in ids:
            self.assertIn(i, ran)


if __name__ == "__main__":
    unittest.main()
