"""Mutates the SQL functions of the migration files (#214, #226, ADR-0027).

    python3 scripts/sql-mutants.py list [--function <name>]... [--file <migration>]
    python3 scripts/sql-mutants.py run (--function <name>... | --file <migration>)
        [--lanes N] [--test-threads N] [--resume | --mutant ID... | --survivors]

A mutant is one change inside a function's body: a comparison flipped at its
bound (`<` and `<=`, `>` and `>=`, `=` and `<>`), an `and` swapped with `or`,
or one term of a `where` clause or join condition dropped (replaced by `true`
in a chain of `and`, by `false` in a chain of `or`). Comments, string literals,
top-level DDL and the function's header are never mutated.

List mode prints one line per mutant, tab-separated: where it is, the function,
the operator, the original text, the replacement, `accepted` or `-`, and its
ID, which comes from the function, operator and text, never the line.

Run mode builds the test binaries once, then runs the mutants in lanes, each
lane taking the next mutant as it comes free. A lane has its own copy of the
migration files, under target/sql-mutants/lanes, its own containers and its
own TMPDIR. The checkout's migration files are never written. For each mutant
a lane writes it into its copy and:
  1. applies its copy to a scratch database, and counts a failure there as
     unviable;
  2. runs the function's test files from the coverage map's `sql` part, with
     GNOMON_TEST_MIGRATIONS_DIR naming its copy, which the test harness reads
     in place of the SQL compiled into the crate, so nothing is rebuilt. The
     tests that killed the function's latest mutants run first, and the rest
     only when they pass. The first test failure ends a run, and a test that
     fails once and then passes is no failure;
  3. on a failure, runs the failed tests again alone on the mutant, unless
     they ran alone already, and then on the unmutated copy: a kill counts
     only when they fail on the mutant and pass on the unmutated copy, and is
     otherwise unconfirmed;
  4. reports it killed, survived, timeout, unconfirmed, unviable or accepted,
     with its time, and appends it to target/sql-mutants/results.jsonl.
A run whose only failures are nextest's time limit is a timeout, not a kill,
and a run that names no failed test is unconfirmed.
A test command that fails other than by failed tests stops the run. It first
runs the same steps on the unmutated files, once for each set of test files,
and stops if they fail. --resume skips each mutant the results file holds a
result for, made on the same migration files and test files; --mutant runs
chosen mutants and --survivors those whose latest result is survived, timeout
or unconfirmed. One run at a time uses a checkout.

The prefix is `$GNOMON_TEST_CONTAINER_PREFIX-sql-mutants`, or
`gnomon-sql-mutants-<six hex digits from the checkout's path>` when that is
unset. Lane N's scratch database is
`<prefix>-N-scratch`, and its tests run with
GNOMON_TEST_CONTAINER_PREFIX=<prefix>-N. Between mutants a lane drops the
databases of its test server, the template each mutant built among them. At
the end the script removes every container whose name starts with the prefix.
--apply-command, --build-command and --test-command replace the steps with
shell commands, run in the checkout with GNOMON_TEST_MIGRATIONS_DIR,
SQL_MUTANTS_FUNCTION and SQL_MUTANTS_TEST_FILES (space-separated) set, and
SQL_MUTANTS_ONLY (`binary test`, separated by `, `) when only those tests are
to run;
the containers are left alone when no step uses them. The test command exits
100 when tests fail, as nextest does.

Accepted mutants are the entries of .cargo/sql-mutants.toml. An entry names the
function, the operator, the original text and the replacement, never a line
number, with the reason; it accepts every mutant of that function with that
operator and text. An entry that matches no mutant is reported, and its mutant
is back. docs/testing/mutation.md describes a sweep.
Tests: python3 scripts/test_sql_mutants.py
"""

import argparse
import fcntl
import hashlib
import json
import os
import re
import shlex
import shutil
import signal
import subprocess
import sys
import threading
import time
import tomllib
from dataclasses import dataclass, replace
from pathlib import Path

import sql_functions
from mutation_scope import COVERAGE_MAP, MIGRATIONS, cargo_targets, package
from sql_functions import COMPARISONS

FLIP = {"<": "<=", "<=": "<", ">": ">=", ">=": ">", "=": "<>", "<>": "=", "!=": "="}

# Words that end an operand of a comparison, and of `and` and `or`.
CLAUSE_WORDS = {
    "where", "on", "when", "then", "else", "if", "elsif", "while", "select", "from", "having", "return",
    "returning", "loop", "into", "using", "limit", "offset", "order", "group", "by", "union", "except",
    "intersect", "exit", "continue", "perform", "raise", "set", "values", "filter", "over", "as", "do",
    "window", "fetch", "for", "join", "inner", "left", "right", "full", "cross", "natural", "lateral",
}
BOOLEAN_WORDS = {"and", "or"}
TERM_STOPS = CLAUSE_WORDS | BOOLEAN_WORDS | {"not"}
WHERE_ENDS = {
    "group", "order", "limit", "offset", "having", "window", "returning", "union", "intersect", "except",
    "for", "fetch", "loop", "into", "on", "do", "then",
}
ON_ENDS = WHERE_ENDS | {"join", "inner", "left", "right", "full", "cross", "natural", "where"}


@dataclass
class Mutant:
    function: str
    path: Path
    line: int
    start: int
    end: int
    operator: str
    original: str
    splice: str  # what the mutant writes over the file's text[start:end]
    replacement: str  # the original text as mutated, as people read it
    accepted: bool = False
    id: str = ""  # stable across edits elsewhere; see `identify`

    def key(self):
        return (self.function, self.operator, self.original, self.replacement)

    def row(self, root):
        where = f"{self.path.relative_to(root).as_posix()}:{self.line}"
        return [where, self.function, self.operator, self.original, self.replacement]


ENTRY_FIELDS = ("function", "operator", "original", "replacement")


def entry_key(entry):
    """An accepted entry's match for `Mutant.key`."""
    return tuple(entry[k] for k in ENTRY_FIELDS)


class Body:
    """A function body's tokens, with its brackets matched: parentheses,
    square brackets, `case ... end` and `begin ... end`."""

    def __init__(self, tokens):
        self.tokens = tokens
        self.close, self.open = {}, {}
        stack = []
        skip = set()
        for i, t in enumerate(tokens):
            if i in skip:
                continue
            if t.text in ("(", "[") or t.word in ("case", "begin"):
                stack.append(i)
            elif t.text in (")", "]") and stack:
                self.pair(stack.pop(), i)
            elif t.word == "end":
                following = tokens[i + 1].word if i + 1 < len(tokens) else None
                if following in ("if", "loop"):
                    continue
                if following == "case":
                    skip.add(i + 1)
                if stack and tokens[stack[-1]].kind == "word":
                    self.pair(stack.pop(), i)
        self.between_ands = set()
        for i, t in enumerate(tokens):
            if t.word == "between":
                j = self.next_same_level(i)
                while j is not None and tokens[j].word != "and":
                    j = self.next_same_level(j)
                if j is not None:
                    self.between_ands.add(j)

    def pair(self, a, b):
        self.close[a], self.open[b] = b, a

    def next_same_level(self, i):
        """The index after tokens[i] at its own level, skipping a bracketed
        group, or None at the end or at a closing bracket."""
        j = self.close.get(i, i) + 1
        if j >= len(self.tokens) or j in self.open or self.tokens[j].text in (")", "]"):
            return None
        return j

    def stops(self, t, stop_words, comparisons):
        return (
            t.text in (",", ";", ":=")
            or t.word in stop_words
            or (comparisons and t.kind == "op" and t.text in COMPARISONS)
        )

    def extent(self, i, step, stop_words, comparisons=False):
        """The last index reached from tokens[i] going `step` at the same
        level, before a stop word, a separator or an unmatched bracket."""
        last, j = i, i + step
        while 0 <= j < len(self.tokens):
            t = self.tokens[j]
            if step > 0 and j in self.close:
                last, j = self.close[j], self.close[j] + 1
                continue
            if step < 0 and j in self.open:
                last, j = self.open[j], self.open[j] - 1
                continue
            if j in self.close or j in self.open or t.text in ("(", ")", "[", "]"):
                break
            if j in self.between_ands:
                last, j = j, j + step
                continue
            if self.stops(t, stop_words, comparisons):
                break
            last, j = j, j + step
        return last

    def render(self, a, b, replace=None):
        """The source of tokens a..b with each run of whitespace or comments
        between two tokens as one space, and tokens[k] replaced by
        replace[k] where given."""
        replace = replace or {}
        out = []
        for k in range(a, b + 1):
            if k > a and self.tokens[k].start > self.tokens[k - 1].end:
                out.append(" ")
            out.append(replace.get(k, self.tokens[k].text))
        return "".join(out)

    def same_level(self, i, ends, commas=False):
        """The indices after tokens[i] at its own level up to the first end
        word, `;`, unmatched bracket or, unless `commas`, comma."""
        found = []
        j = self.next_same_level(i)
        while j is not None:
            t = self.tokens[j]
            if t.text == ";" or (t.text == "," and not commas) or t.word in ends:
                break
            found.append(j)
            j = self.next_same_level(j)
        return found

    def assignments(self):
        """The `=` tokens that assign rather than compare: in a `set` list,
        the options of `raise ... using`, `get diagnostics` and a `declare`
        section."""
        found = set()
        for i, t in enumerate(self.tokens):
            if t.word == "set":
                found.update(self.same_level(i, {"where", "from", "returning"}, commas=True))
            elif t.word in ("raise", "get"):
                found.update(self.same_level(i, set(), commas=True))
            elif t.word == "declare":
                j = i + 1
                while j < len(self.tokens) and self.tokens[j].word != "begin":
                    found.add(j)
                    j = self.close.get(j, j) + 1
        return {j for j in found if self.tokens[j].text == "="}


def function_mutants(function, text):
    """Every mutant of `function`, whose file's text is `text`, in order."""
    body = Body(function.tokens)
    tokens = body.tokens
    found = []

    def add(a, b, operator, start, end, splice, replace=None):
        """A mutant of tokens a..b that writes `splice` over text[start:end],
        shown as tokens a..b with `replace`, or as `splice` alone."""
        original = body.render(a, b)
        replacement = body.render(a, b, replace) if replace else splice
        line = text.count("\n", 0, start) + 1
        found.append(Mutant(function.name, function.path, line, start, end, operator, original, splice, replacement))

    assignments = body.assignments()
    for i, t in enumerate(tokens):
        if t.kind == "op" and t.text in FLIP and i not in assignments:
            a = body.extent(i, -1, TERM_STOPS, comparisons=True)
            b = body.extent(i, 1, TERM_STOPS, comparisons=True)
            if a < i < b:
                add(a, b, t.text, t.start, t.end, FLIP[t.text], {i: FLIP[t.text]})
        elif t.word in BOOLEAN_WORDS and i not in body.between_ands:
            a = body.extent(i, -1, CLAUSE_WORDS | BOOLEAN_WORDS)
            b = body.extent(i, 1, CLAUSE_WORDS | BOOLEAN_WORDS)
            if a < i < b:
                swapped = "or" if t.word == "and" else "and"
                swapped = swapped.upper() if t.text.isupper() else swapped
                add(a, b, t.word, t.start, t.end, swapped, {i: swapped})
        if t.word == "where" or (t.word == "on" and i > 0 and tokens[i - 1].word != "distinct"):
            if t.word == "on" and i + 1 < len(tokens) and tokens[i + 1].word == "conflict":
                continue
            clause = body.same_level(i, WHERE_ENDS if t.word == "where" else ON_ENDS)
            connective = "or" if any(tokens[j].word == "or" for j in clause) else "and"
            identity = "false" if connective == "or" else "true"
            terms, term = [], []
            for j in clause:
                if tokens[j].word == connective and j not in body.between_ands:
                    terms.append(term)
                    term = []
                else:
                    term.append(j)
            terms.append(term)
            for term in terms:
                if not term:
                    continue
                a, b = term[0], body.close.get(term[-1], term[-1])
                if body.render(a, b).lower() in ("true", "false"):
                    continue
                add(a, b, "drop term", tokens[a].start, tokens[b].end, identity)
    found.sort(key=lambda m: (m.start, m.operator != "drop term"))
    return found


def identify(mutants):
    """Gives each mutant an ID from its function, operator and text, and
    which of the function's mutants with that text it is, never its line,
    so an edit elsewhere in the files leaves the ID alone."""
    seen = {}
    for m in mutants:
        n = seen[m.key()] = seen.get(m.key(), 0) + 1
        m.id = hashlib.sha256("\0".join((*m.key(), str(n))).encode()).hexdigest()[:10]


def read_functions(root, migrations):
    found = []
    for path in sorted((root / migrations).glob("*.sql")):
        text = path.read_text()
        functions, _ = sql_functions.read(path, text)
        found.extend((f, text) for f in functions)
    return found


def read_accepted(path):
    if not path.exists():
        return []
    entries = tomllib.loads(path.read_text()).get("accepted", [])
    for n, entry in enumerate(entries, 1):
        missing = [k for k in (*ENTRY_FIELDS, "reason") if not entry.get(k)]
        if missing:
            raise SystemExit(f"sql-mutants: entry {n} of {path} has no {', '.join(missing)}")
    return entries


def select(root, args):
    """The mutants of the functions the arguments name, marked accepted from
    the accepted-SQL file, and that file's entries that match none of them."""
    functions = read_functions(root, args.migrations)
    known = {f.name for f, _ in functions}
    if args.function:
        for name in args.function:
            if name not in known:
                raise SystemExit(f"sql-mutants: no migration file creates {name}")
        functions = [(f, t) for f, t in functions if f.name in args.function]
    if args.file:
        wanted = (root / args.file).resolve()
        functions = [(f, t) for f, t in functions if Path(f.path).resolve() == wanted]
        if not functions:
            raise SystemExit(f"sql-mutants: {args.file} creates no function")
    found = [m for f, text in functions for m in function_mutants(f, text)]
    identify(found)
    entries = read_accepted(args.accepted or root / ".cargo" / "sql-mutants.toml")
    keys = {entry_key(e) for e in entries}
    for m in found:
        m.accepted = m.key() in keys
    in_scope = {f.name for f, _ in functions}
    matched = {m.key() for m in found}
    stale = [
        e
        for e in entries
        if (e["function"] in in_scope or e["function"] not in known)
        and entry_key(e) not in matched
    ]
    for e in stale:
        print(
            f"sql-mutants: the accepted entry for {e['function']} {e['operator']} `{e['original']}` -> "
            f"`{e['replacement']}` matches no mutant, so its mutant is back; remove or rewrite the entry",
            file=sys.stderr,
        )
    return found


def list_mode(root, args):
    for m in select(root, args):
        print("\t".join(m.row(root) + ["accepted" if m.accepted else "-", m.id]))
    return 0


class Interrupted(Exception):
    pass


def on_signal(signum, frame):
    raise Interrupted(signal.Signals(signum).name)


class LaneError(Exception):
    """A failure that says nothing about a mutant, such as a database that
    will not start, so the run stops rather than report a false outcome."""


# nextest's exit code for a run in which tests failed. Any other non-zero
# code, such as a build or a test listing that failed, is no kill.
TESTS_FAILED = 100

# The status nextest prints for each test as it ends, such as
# `FAIL [   0.123s] (  3/127) gnomon::install the_test`, or `TRY 2 TMT [ 180.004s]
# ...` when retried. The status may hold spaces (`FAIL + LEAK`, `ABORT SIG 9`)
# and the counter may be `(───────)`. A line whose time starts `[>`, such as
# `TRY 1 TRMNTG [>180.000s]`, is progress, not a test's end, and is no match.
STATUS = re.compile(r"^\s*(?:TRY \d+ )?([A-Z][A-Z0-9 +/-]*?)\s+\[\s*[\d.]+s\]\s+\([^)]*\)\s+(\S+)\s+(\S+)\s*$")

# The statuses of a test that failed on its own, as nextest prints them
# without a retry and, shorter, after `TRY N`. A test that --max-fail ended
# because another failed shows `TERM`; `PASS` after a failed try is a test
# that failed once and then passed, which is no failure.
FAILED = re.compile(r"FAIL|FAIL \+ LEAK|FL\+LK|LEAK-FAIL|LKFAIL|XFAIL|ABORT|ABORT SIG \d+|SIG \d+|SIG(?!TERM)[A-Z]+|SEGV|ABRT|BUS|ILL|FPE|KILL")

# The statuses of a test past nextest's time limit, without a retry and after
# `TRY N`.
TIMED_OUT = {"TIMEOUT", "TMT"}


def failures(output):
    """The tests that a nextest run's output shows failing on their own or
    past its time limit, as {(binary, test): status}, each by the last status
    nextest gave it."""
    last = {}
    for line in output.splitlines():
        match = STATUS.match(line)
        if match:
            last[(match.group(2), match.group(3))] = match.group(1)
    return {test: status for test, status in last.items() if status in TIMED_OUT or FAILED.fullmatch(status)}


def join_tests(tests):
    """Tests, as (binary, test), written `binary test`, separated by `, `: the
    form of SQL_MUTANTS_ONLY and of a kill's `by`."""
    return ", ".join(" ".join(t) for t in tests)


def split_tests(text):
    """The tests `join_tests` wrote."""
    return [tuple(t.split(" ", 1)) for t in text.split(", ")]


class Outcome:
    KILLED = "killed"
    SURVIVED = "survived"
    TIMEOUT = "timeout"
    UNCONFIRMED = "unconfirmed"
    UNVIABLE = "unviable"
    ACCEPTED = "accepted"
    ALL = (KILLED, SURVIVED, TIMEOUT, UNCONFIRMED, UNVIABLE, ACCEPTED)


class Processes:
    """The process groups the lanes are running, so a stop can end them all."""

    def __init__(self):
        self.lock = threading.Lock()
        self.running = set()
        self.stopping = threading.Event()

    def check_stopping(self):
        """Raises LaneError once the run is stopping: a command's result
        after then says nothing about the mutant."""
        if self.stopping.is_set():
            raise LaneError("stopped")

    def shell(self, command, root, env, log, timeout=None):
        """Runs a shell command in its own process group, appending its
        output to `log`; its exit code, or None on timeout."""
        with open(log, "a") as out:
            out.write(f"$ {command}\n")
            out.flush()
            with self.lock:
                self.check_stopping()
                process = subprocess.Popen(
                    command, shell=True, cwd=root, env=env, stdout=out, stderr=out, start_new_session=True
                )
                self.running.add(process)
            try:
                return process.wait(timeout=timeout)
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGKILL)
                process.wait()
                return None
            finally:
                with self.lock:
                    self.running.discard(process)

    def stop(self):
        """Ends every running command: SIGINT, then SIGKILL after 10 s."""
        with self.lock:
            self.stopping.set()
            running = list(self.running)
        for process in running:
            try:
                os.killpg(process.pid, signal.SIGINT)
            except ProcessLookupError:
                pass
        for process in running:
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                os.killpg(process.pid, signal.SIGKILL)


class Scratch:
    """A lane's scratch database container, started on first use."""

    def __init__(self, prefix, migrations):
        self.name = f"{prefix}-scratch"
        self.migrations = migrations
        self.started = False

    def start(self):
        image = "pgvector/pgvector:pg17"
        subprocess.run(
            ["docker", "run", "-d", "--rm", "--name", self.name, "--label", "gnomon.sql-mutants=1",
             "--tmpfs", "/var/lib/postgresql/data", "-e", "POSTGRES_HOST_AUTH_METHOD=trust", image],
            check=True, stdout=subprocess.DEVNULL,
        )
        # The image's entrypoint runs a server for its first-start setup,
        # stops it and starts the real one, so wait for the setup to end.
        deadline = time.monotonic() + 120
        while True:
            logs = subprocess.run(["docker", "logs", self.name], capture_output=True, text=True)
            setup_done = "init process complete" in logs.stdout + logs.stderr
            if setup_done and subprocess.run(["docker", "exec", self.name, "pg_isready", "-U", "postgres", "-q"]).returncode == 0:
                break
            if time.monotonic() > deadline:
                raise LaneError(f"the scratch database {self.name} did not start")
            time.sleep(0.5)
        self.started = True

    def apply(self, log_path):
        """Applies the lane's migration files, each in one transaction, to a
        fresh database, as the test harness builds its template, writing
        psql's output to `log_path`. True if they apply."""
        if not self.started:
            self.start()
        psql = ["docker", "exec", "-i", self.name, "psql", "-U", "postgres", "-v", "ON_ERROR_STOP=1", "-q"]
        with open(log_path, "a") as log:
            reset = subprocess.run(
                psql + ["-d", "postgres", "-c", "drop database if exists scratch with (force)", "-c", "create database scratch"],
                stdout=log, stderr=log,
            )
            if reset.returncode != 0:
                raise LaneError(f"could not create the scratch database; see {log_path}")
            for path in sorted(self.migrations.glob("*.sql")):
                with open(path) as sql:
                    result = subprocess.run(psql + ["-d", "scratch", "--single-transaction", "-f", "-"], stdin=sql, stdout=log, stderr=log)
                if result.returncode != 0:
                    return False
        return True


def drop_test_databases(prefix):
    """Drops every database of a lane's test server but Postgres's own: the
    template each mutant built and anything a test left, which would
    otherwise fill the server's tmpfs over a sweep. A server that has
    stopped holds none."""
    drop = (
        "select format('drop database %I with (force)', datname) from pg_database "
        "where datname not in ('postgres', 'template0', 'template1') \\gexec\n"
    )
    subprocess.run(
        ["docker", "exec", "-i", f"{prefix}-pgvector", "sh", "-c",
         'psql -X -q -h /var/run/postgresql -U "$GNOMON_ADMIN" -d postgres'],
        input=drop, text=True, capture_output=True,
    )


def remove_containers(prefix):
    names = subprocess.run(
        ["docker", "ps", "-aq", "--filter", f"name=^{prefix}-"], capture_output=True, text=True
    ).stdout.split()
    if names:
        subprocess.run(["docker", "rm", "-f", *names], stdout=subprocess.DEVNULL)


def binary_filter(root, test_file):
    """The nextest filter that selects `test_file`'s test binary."""
    parts = Path(test_file).parts
    name = package(root, test_file)
    if parts[2] == "tests":
        return f"binary_id({name}::{Path(parts[3]).stem})"
    return {"lib.rs": f"binary_id({name})", "main.rs": f"(package({name}) & kind(bin))"}[parts[-1]]


class Lane:
    """One lane: its own copy of the migration files, which its mutants are
    written to, its own containers and its own TMPDIR. The checkout's files
    are never written."""

    def __init__(self, number, work, prefix, originals):
        self.number = number
        self.dir = work / "lanes" / str(number)
        self.migrations = self.dir / "migrations"
        self.tmp = self.dir / "tmp"
        self.prefix = f"{prefix}-{number}"
        self.originals = originals
        shutil.rmtree(self.dir, ignore_errors=True)
        self.migrations.mkdir(parents=True)
        self.tmp.mkdir()
        for path, text in originals.items():
            (self.migrations / path.name).write_text(text)
        self.scratch = Scratch(self.prefix, self.migrations)

    def write(self, mutant):
        text = self.originals[mutant.path]
        (self.migrations / mutant.path.name).write_text(text[: mutant.start] + mutant.splice + text[mutant.end :])

    def restore(self, mutant):
        (self.migrations / mutant.path.name).write_text(self.originals[mutant.path])


# How many of the tests that killed a function's latest mutants run first on
# its next mutant.
KILLERS = 5

# The outcomes `--survivors` runs again: each needs a look, and a new test
# may have killed it.
RUN_AGAIN = {Outcome.SURVIVED, Outcome.TIMEOUT, Outcome.UNCONFIRMED}


class Results:
    """target/sql-mutants/results.jsonl: one line for each mutant a run
    finished, written as it finishes. The latest line for a mutant's ID is
    its result. A line counts for `--resume` only while the migration files
    and the function's test files are what they were when it was written."""

    def __init__(self, path):
        self.path = path
        self.latest = {}
        if path.exists():
            text = path.read_text()
            for line in text.splitlines():
                try:
                    record = json.loads(line)
                except json.JSONDecodeError:
                    # A run killed outright part way through writing a
                    # line: that mutant has no result and runs again.
                    continue
                self.latest[record["id"]] = record
            if text and not text.endswith("\n"):
                with open(path, "a") as f:
                    f.write("\n")

    def add(self, record):
        with open(self.path, "a") as f:
            f.write(json.dumps(record) + "\n")
            f.flush()
            self.latest[record["id"]] = record


def fingerprint(*parts):
    return hashlib.sha256(json.dumps(parts).encode()).hexdigest()[:16]


def run_mode(root, args):
    if not (args.function or args.file):
        raise SystemExit("sql-mutants: run takes --function or --file")
    if args.lanes < 1:
        raise SystemExit("sql-mutants: --lanes takes 1 or more")
    found = select(root, args)
    coverage_map = json.loads((args.map or root / COVERAGE_MAP).read_text())
    tests_of = {}
    for name in sorted({m.function for m in found}):
        test_files = coverage_map.get("sql", {}).get(name, [])
        if not test_files:
            raise SystemExit(f"sql-mutants: the coverage map gives {name} no test files; run scripts/coverage-map.sh")
        tests_of[name] = test_files

    work = root / "target" / "sql-mutants"
    logs = work / "logs"
    logs.mkdir(parents=True, exist_ok=True)
    # The lanes, logs and results are the checkout's, so one run at a time.
    # The lock goes with the process, however it ends.
    run_lock = open(work / "run.lock", "w")
    try:
        fcntl.flock(run_lock, fcntl.LOCK_EX | fcntl.LOCK_NB)
    except BlockingIOError:
        raise SystemExit(f"sql-mutants: another run is using {work.relative_to(root)}; wait for it to end") from None
    # Without the variable, a prefix of the checkout's own, so that a sweep
    # in another checkout never removes this one's containers.
    checkout_hash = hashlib.sha256(str(root.resolve()).encode()).hexdigest()[:6]
    prefix = args.prefix or (
        f"{os.environ['GNOMON_TEST_CONTAINER_PREFIX']}-sql-mutants"
        if os.environ.get("GNOMON_TEST_CONTAINER_PREFIX")
        else f"gnomon-sql-mutants-{checkout_hash}"
    )
    uses_docker = args.apply_command is None or args.test_command is None
    migration_dir = root / args.migrations
    originals = {p.resolve(): p.read_text() for p in sorted(migration_dir.glob("*.sql"))}
    found = [replace(m, path=Path(m.path).resolve()) for m in found]
    results = Results(work / "results.jsonl")
    migrations_print = fingerprint(sorted((p.name, t) for p, t in originals.items()))

    def tests_print(function):
        return fingerprint(tests_of[function])

    if args.resume and (args.mutant or args.survivors):
        raise SystemExit("sql-mutants: --resume skips mutants with a result, so it takes no --mutant or --survivors")
    if args.mutant:
        unknown = sorted(set(args.mutant) - {m.id for m in found})
        if unknown:
            raise SystemExit(f"sql-mutants: no mutant of the functions named has the ID {', '.join(unknown)}")
        found = [m for m in found if m.id in args.mutant]
    if args.survivors:
        found = [m for m in found if results.latest.get(m.id, {}).get("outcome") in RUN_AGAIN]
    earlier = {}
    if args.resume:
        for m in found:
            record = results.latest.get(m.id)
            if record and record["migrations"] == migrations_print and record["tests"] == tests_print(m.function):
                earlier[m.id] = record
    todo = [m for m in found if m.id not in earlier]
    processes = Processes()
    # Held to print, count and record an outcome, which the lanes do at once.
    print_lock = threading.Lock()
    counts = dict.fromkeys(Outcome.ALL, 0)
    notes = []

    def say(line):
        with print_lock:
            print(line, flush=True)

    def report(m, outcome, times, by):
        with print_lock:
            if outcome == Outcome.KILLED and m.accepted:
                notes.append(f"accepted but killed, so its entry can go: {' '.join(m.row(root))}")
            counts[outcome] += 1
            results.add({
                "id": m.id, "function": m.function, "operator": m.operator, "original": m.original,
                "replacement": m.replacement, "outcome": outcome, "times": " ".join(times), "by": by,
                "migrations": migrations_print, "tests": tests_print(m.function),
            })
            print("\t".join([outcome] + m.row(root) + [m.id, " ".join(times)] + ([f"by {by}"] if by else [])), flush=True)

    def finish():
        for note in notes:
            print(note)
        viable = counts["killed"] + counts["survived"]
        score = f"{counts['killed']}/{viable}" if viable else "-"
        print(
            f"killed {counts['killed']}, survived {counts['survived']}, unviable {counts['unviable']}, "
            f"accepted {counts['accepted']}, timeout {counts['timeout']}, unconfirmed {counts['unconfirmed']}; "
            f"score {score}; logs in {logs.relative_to(root)}, results in {results.path.relative_to(root)}"
        )
        return 1 if any(counts[o] for o in RUN_AGAIN) else 0

    def env_for(lane, function):
        return {
            **os.environ,
            "GNOMON_TEST_CONTAINER_PREFIX": lane.prefix,
            "GNOMON_TEST_MIGRATIONS_DIR": str(lane.migrations),
            "TMPDIR": str(lane.tmp),
            "SQL_MUTANTS_FUNCTION": function,
            "SQL_MUTANTS_TEST_FILES": " ".join(tests_of[function]),
        }

    def targets_of(test_files):
        return shlex.join(cargo_targets(root, test_files))

    # The test binaries are built once, in a target directory of the run's
    # own, and every run of the tests reuses that build: nextest reads the
    # binaries from the files the build writes and never calls cargo, so a
    # build in the checkout during a sweep changes nothing under it.
    all_test_files = sorted({t for files in tests_of.values() for t in files})
    binaries, cargo_metadata = work / "binaries.json", work / "cargo-metadata.json"
    build = args.build_command or (
        f"cargo nextest list --list-type binaries-only --message-format json {targets_of(all_test_files)} > {shlex.quote(str(binaries))}"
        f" && cargo metadata --format-version 1 --all-features --no-deps > {shlex.quote(str(cargo_metadata))}"
    )
    build_env = {**os.environ, "CARGO_TARGET_DIR": str(work / "target")}

    def test_command(function, only=None):
        """The command that runs `function`'s test files, or only the tests
        in `only`, {(binary, test): _}, when given."""
        if args.test_command:
            return args.test_command
        # The first failure ends the run, since one kills the mutant; a test
        # that fails once and then passes is no failure.
        threads = f" --test-threads={args.test_threads}" if args.test_threads else ""
        if only:
            tests = " | ".join(f"(binary_id({b}) & test(={t}))" for b, t in only)
        else:
            tests = " | ".join(binary_filter(root, t) for t in tests_of[function])
        return (
            f"cargo nextest run --binaries-metadata {shlex.quote(str(binaries))} --cargo-metadata {shlex.quote(str(cargo_metadata))}"
            f" --max-fail=1:immediate --retries=1{threads} -E {shlex.quote(tests)}"
        )

    def apply(lane, function, log):
        if args.apply_command is None:
            applied = lane.scratch.apply(log)
        else:
            applied = processes.shell(args.apply_command, root, env_for(lane, function), log) == 0
        processes.check_stopping()
        return applied

    def run_tests(lane, function, log, timeout=None, only=None):
        """The test command's exit code, or None on timeout, and its output.
        With `only`, {(binary, test): _}, only those tests run, and
        SQL_MUTANTS_ONLY names them, as `binary test`, separated by `, `."""
        before = log.stat().st_size if log.exists() else 0
        env = env_for(lane, function)
        if only is not None:
            env["SQL_MUTANTS_ONLY"] = join_tests(only)
        code = processes.shell(test_command(function, only), root, env, log, timeout=timeout)
        processes.check_stopping()
        with open(log) as f:
            f.seek(before)
            return code, f.read()

    # Each function's tests that killed its latest mutants, newest first,
    # from the results file and then this run.
    killers = {}

    def killed_by(function, tests):
        known = [t for t in killers.get(function, []) if t not in tests]
        killers[function] = (list(tests) + known)[:KILLERS]

    for record in results.latest.values():
        if record["outcome"] == Outcome.KILLED and record.get("by") and record["migrations"] == migrations_print:
            killed_by(record["function"], split_tests(record["by"]))
    errors = []
    lanes = []
    previous = {s: signal.signal(s, on_signal) for s in (signal.SIGTERM, signal.SIGHUP)}

    def in_lanes(items, work_on):
        """Runs `work_on(lane, item)` for each item, the lanes taking the next
        item as each comes free, and raises the first lane's failure."""
        queue = list(items)
        queue.reverse()
        queue_lock = threading.Lock()

        def worker(lane):
            try:
                while not processes.stopping.is_set():
                    with queue_lock:
                        if not queue:
                            return
                        item = queue.pop()
                    work_on(lane, item)
            except BaseException as e:  # noqa: BLE001 - every failure stops the run
                if not processes.stopping.is_set():
                    errors.append(e)
                processes.stop()

        threads = [threading.Thread(target=worker, args=(lane,), daemon=True) for lane in lanes]
        for t in threads:
            t.start()
        try:
            for t in threads:
                while t.is_alive():
                    t.join(0.2)
        finally:
            if any(t.is_alive() for t in threads):
                processes.stop()
                for t in threads:
                    t.join()
        if errors:
            raise errors[0]

    for m in found:
        if m.id in earlier:
            record = earlier[m.id]
            outcome = record["outcome"]
            if outcome in (Outcome.SURVIVED, Outcome.ACCEPTED):
                # An entry added or removed since: the mutant ran the same.
                outcome = Outcome.ACCEPTED if m.accepted else Outcome.SURVIVED
            counts[outcome] += 1
            by = [f"by {record['by']}"] if record.get("by") else []
            say("\t".join([outcome] + m.row(root) + [m.id, "earlier run"] + by))
    try:
        if not todo:
            return finish()
        if uses_docker:
            # A container an earlier run left, killed outright, would block a
            # lane's container names.
            remove_containers(prefix)
        lanes.extend(Lane(n, work, prefix, originals) for n in range(1, args.lanes + 1))
        (logs / "build.log").write_text("")
        if processes.shell(build, root, build_env, logs / "build.log") != 0:
            raise SystemExit(f"sql-mutants: the build failed; see {logs / 'build.log'}")

        # The baseline: the unmutated files must apply and pass, once for each
        # set of test files.
        timeouts = {}
        sets = {}
        for function in sorted({m.function for m in todo}):
            sets.setdefault(tuple(tests_of[function]), function)

        def baseline(lane, item):
            test_files, function = item
            log = logs / f"baseline-{function}.log"
            log.write_text("")
            if not apply(lane, function, log):
                raise LaneError(f"the unmutated migration files do not apply; see {log}")
            started = time.monotonic()
            code, _ = run_tests(lane, function, log)
            if code != 0:
                raise LaneError(f"the unmutated tests of {function} fail; see {log}")
            took = time.monotonic() - started
            timeouts[test_files] = args.timeout or max(60.0, 3 * took)
            say(f"baseline\t{function}\ttests {took:.1f}s, timeout {timeouts[test_files]:.0f}s")

        in_lanes(sets.items(), baseline)

        def confirm(lane, m, function, log, timeout, code, output, ran_alone):
            """The outcome of a mutant whose tests exited `code` with `output`,
            and the tests that killed it. A kill counts only when the tests
            that failed fail again run alone on the mutant, so the load of the
            other tests did not fail them, unless `ran_alone` says they did
            already, and pass on the unmutated files, run again at once in the
            same lane."""
            if code is None:
                return Outcome.TIMEOUT, None
            if code == 0:
                return (Outcome.ACCEPTED if m.accepted else Outcome.SURVIVED), None
            if code != TESTS_FAILED:
                raise LaneError(f"the tests of mutant {m.id} exited {code}, which is no test failure; see {log}")
            for alone in ([] if ran_alone else [True]) + [False]:
                failed = failures(output)
                if not failed:
                    # nextest names no test that failed: nothing says the
                    # mutant failed one.
                    return Outcome.UNCONFIRMED, None
                own = [t for t, status in failed.items() if status not in TIMED_OUT]
                if not own:
                    # nextest's own time limit, which load alone can pass:
                    # looked at, never counted a kill.
                    return Outcome.TIMEOUT, None
                if not alone:
                    lane.restore(m)
                code, output = run_tests(lane, function, log, timeout=timeout, only=dict.fromkeys(own))
                if code not in (0, None, TESTS_FAILED):
                    raise LaneError(f"the confirming tests of mutant {m.id} exited {code}, which is no test failure; see {log}")
                if alone and code is None:
                    return Outcome.TIMEOUT, None
                if alone and code == 0:
                    # They pass alone on the mutant: the others' load failed them.
                    return Outcome.UNCONFIRMED, None
            # On the unmutated files.
            return (Outcome.KILLED, own) if code == 0 else (Outcome.UNCONFIRMED, None)

        def mutant(lane, m):
            function = m.function
            log = logs / f"{m.id}.log"
            with open(log, "w") as out:
                out.write("\t".join(m.row(root)) + "\n")
            lane.write(m)
            by = None
            try:
                times = []
                t0 = time.monotonic()
                applied = apply(lane, function, log)
                times.append(f"apply {time.monotonic() - t0:.1f}s")
                if not applied:
                    outcome = Outcome.UNVIABLE
                else:
                    t0 = time.monotonic()
                    timeout = timeouts[tuple(tests_of[function])]
                    # The tests that killed the function's earlier mutants
                    # run first: when one fails, the whole run is not needed.
                    code = 0
                    first = killers.get(function)
                    if first:
                        code, output = run_tests(lane, function, log, timeout=timeout, only=dict.fromkeys(first))
                    killers_failed = code != 0
                    if code == 0:
                        code, output = run_tests(lane, function, log, timeout=timeout)
                    times.append(f"tests {time.monotonic() - t0:.1f}s")
                    t0 = time.monotonic()
                    outcome, killers_of_this = confirm(lane, m, function, log, timeout, code, output, killers_failed)
                    if code == TESTS_FAILED:
                        times.append(f"confirm {time.monotonic() - t0:.1f}s")
                    if outcome == Outcome.KILLED:
                        by = join_tests(killers_of_this)
                        with print_lock:
                            killed_by(function, killers_of_this)
            finally:
                lane.restore(m)
                if uses_docker:
                    drop_test_databases(lane.prefix)
            report(m, outcome, times, by)

        in_lanes(todo, mutant)
    except (KeyboardInterrupt, Interrupted) as e:
        processes.stop()
        print(f"sql-mutants: interrupted ({e or 'SIGINT'}); the checkout's migration files were never changed", file=sys.stderr)
        return 130
    except LaneError as e:
        raise SystemExit(f"sql-mutants: {e}; the run stopped")
    finally:
        processes.stop()
        for lane in lanes:
            shutil.rmtree(lane.dir, ignore_errors=True)
        for s, handler in previous.items():
            signal.signal(s, handler)
        if uses_docker:
            remove_containers(prefix)

    return finish()


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("--migrations", type=Path, default=MIGRATIONS, help=f"default: {MIGRATIONS}")
    parser.add_argument("--accepted", type=Path, help="default: <root>/.cargo/sql-mutants.toml")
    parser.add_argument("--map", type=Path, help="default: <root>/.cargo/coverage-map.json")
    sub = parser.add_subparsers(dest="mode", required=True)
    for mode in ("list", "run"):
        p = sub.add_parser(mode)
        p.add_argument("--function", action="append", help="a function, such as gnomon.search_vector; repeat for more")
        p.add_argument("--file", help="one migration file, such as crates/gnomon/migrations/0004_search.sql")
    run = sub.choices["run"]
    run.add_argument(
        "--prefix",
        help="the container prefix; default $GNOMON_TEST_CONTAINER_PREFIX-sql-mutants, or "
        "gnomon-sql-mutants-<six hex digits from the checkout's path> when that is unset",
    )
    run.add_argument("--timeout", type=float, help="seconds; default three times the unmutated tests, at least 60")
    run.add_argument("--apply-command", help="replaces applying the files to the scratch database")
    run.add_argument("--resume", action="store_true", help="skip the mutants the results file has a current result for")
    run.add_argument("--mutant", action="append", metavar="ID", help="run only this mutant; repeat for more")
    run.add_argument("--survivors", action="store_true", help="run only the mutants whose latest result is survived, timeout or unconfirmed")
    run.add_argument("--lanes", type=int, default=1, help="mutants run at once, each lane with its own containers; default 1")
    run.add_argument("--test-threads", type=int, help="tests each lane runs at once; default nextest's, one per core")
    run.add_argument("--build-command", help="replaces the one cargo build of the test binaries")
    run.add_argument("--test-command", help="replaces the cargo test run")
    args = parser.parse_args()
    root = args.root.resolve()
    return (list_mode if args.mode == "list" else run_mode)(root, args)


if __name__ == "__main__":
    sys.exit(main())
