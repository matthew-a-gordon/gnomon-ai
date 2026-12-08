"""Mutates the SQL functions of the migration files, one mutant at a time (#214, ADR-0027).

    python3 scripts/sql-mutants.py list [--function <name> | --file <migration>]
    python3 scripts/sql-mutants.py run (--function <name> | --file <migration>)

A mutant is one change inside a function's body: a comparison flipped at its
bound (`<` and `<=`, `>` and `>=`, `=` and `<>`), an `and` swapped with `or`,
or one term of a `where` clause or join condition dropped (replaced by `true`
in a chain of `and`, by `false` in a chain of `or`). Comments, string literals,
top-level DDL and the function's header are never mutated.

List mode prints one line per mutant, tab-separated: where it is, the function,
the operator, the original text, the replacement, and `accepted` or `-`.

Run mode, for each mutant of one function or one migration file:
  1. applies the mutated migration files to a scratch database, and counts a
     failure there as unviable;
  2. rebuilds the test binaries in the existing target directory;
  3. runs the function's test files from the coverage map's `sql` part;
  4. reports it killed, survived, timeout, unviable or accepted, with its time.
It first runs the same steps on the unmutated files, and stops if they fail.
It restores every migration file on every exit path, interruption included.
While a mutant is applied, a copy of each original file sits under
target/sql-mutants/backup; a run that finds one there refuses to start, since
only a run killed outright leaves one behind. Copy it back by hand.

The scratch database is a container of its own, `<prefix>-scratch`, and the
tests run with GNOMON_TEST_CONTAINER_PREFIX=<prefix>. The prefix is
`$GNOMON_TEST_CONTAINER_PREFIX-sql-mutants`, or `gnomon-sql-mutants` when that
is unset. At the end the script removes every container whose name starts
with the prefix, and with them the template databases each mutant built.
--apply-command, --build-command and --test-command replace the steps with
shell commands, run in the checkout with SQL_MUTANTS_FUNCTION and
SQL_MUTANTS_TEST_FILES (space-separated) set; the containers are left alone
when no step uses them.

Accepted mutants are the entries of .cargo/sql-mutants.toml. An entry names the
function, the operator, the original text and the replacement, never a line
number, with the reason; it accepts every mutant of that function with that
operator and text. An entry that matches no mutant is reported, and its mutant
is back. docs/testing/mutation.md describes a sweep.
Tests: python3 scripts/test_sql_mutants.py
"""

import argparse
import json
import os
import shlex
import shutil
import signal
import subprocess
import sys
import time
import tomllib
from dataclasses import dataclass
from pathlib import Path

import mutants
import sql_functions
from sql_functions import COMPARISONS

MIGRATIONS = Path("crates/gnomon/migrations")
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
    replacement_text: str  # what replaces text[start:end]
    replacement: str  # the original text as mutated, for people
    accepted: bool = False

    def key(self):
        return (self.function, self.operator, self.original, self.replacement)

    def row(self, root):
        where = f"{self.path.relative_to(root).as_posix()}:{self.line}"
        return [where, self.function, self.operator, self.original, self.replacement]


class Body:
    """A function body's tokens, with its brackets matched: parentheses,
    square brackets, `case ... end` and `begin ... end`."""

    def __init__(self, text, tokens):
        self.text, self.tokens = text, tokens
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


def function_mutants(function, text, root):
    body = Body(text, function.tokens)
    tokens = body.tokens
    found = []

    def add(start_index, end_index, operator, replace, start, end, replacement_text):
        original = body.render(start_index, end_index)
        replacement = body.render(start_index, end_index, replace)
        line = text.count("\n", 0, start) + 1
        found.append(
            Mutant(function.name, function.path, line, start, end, operator, original, replacement_text, replacement)
        )

    assignments = body.assignments()
    for i, t in enumerate(tokens):
        if t.kind == "op" and t.text in FLIP and i not in assignments:
            a = body.extent(i, -1, TERM_STOPS, comparisons=True)
            b = body.extent(i, 1, TERM_STOPS, comparisons=True)
            if a < i < b:
                add(a, b, t.text, {i: FLIP[t.text]}, t.start, t.end, FLIP[t.text])
        elif t.word in BOOLEAN_WORDS and i not in body.between_ands:
            a = body.extent(i, -1, CLAUSE_WORDS | BOOLEAN_WORDS)
            b = body.extent(i, 1, CLAUSE_WORDS | BOOLEAN_WORDS)
            if a < i < b:
                swapped = "or" if t.word == "and" else "and"
                swapped = swapped.upper() if t.text.isupper() else swapped
                add(a, b, t.word, {i: swapped}, t.start, t.end, swapped)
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
                original = body.render(a, b)
                line = text.count("\n", 0, tokens[a].start) + 1
                found.append(
                    Mutant(function.name, function.path, line, tokens[a].start, tokens[b].end, "drop term", original, identity, identity)
                )
    found.sort(key=lambda m: (m.start, m.operator != "drop term"))
    return found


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
        missing = [k for k in ("function", "operator", "original", "replacement", "reason") if not entry.get(k)]
        if missing:
            raise SystemExit(f"sql-mutants: entry {n} of {path} has no {', '.join(missing)}")
    return entries


def select(root, args):
    """The mutants of the functions the arguments name, marked accepted from
    the accepted-SQL file, and that file's entries that match none of them."""
    functions = read_functions(root, args.migrations)
    known = {f.name for f, _ in functions}
    if args.function:
        if args.function not in known:
            raise SystemExit(f"sql-mutants: no migration file creates {args.function}")
        functions = [(f, t) for f, t in functions if f.name == args.function]
    if args.file:
        wanted = (root / args.file).resolve()
        functions = [(f, t) for f, t in functions if Path(f.path).resolve() == wanted]
        if not functions:
            raise SystemExit(f"sql-mutants: {args.file} creates no function")
    found = [m for f, text in functions for m in function_mutants(f, text, root)]
    entries = read_accepted(args.accepted or root / ".cargo" / "sql-mutants.toml")
    keys = {(e["function"], e["operator"], e["original"], e["replacement"]) for e in entries}
    for m in found:
        m.accepted = m.key() in keys
    in_scope = {f.name for f, _ in functions}
    matched = {m.key() for m in found}
    stale = [
        e
        for e in entries
        if (e["function"] in in_scope or e["function"] not in known)
        and (e["function"], e["operator"], e["original"], e["replacement"]) not in matched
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
        print("\t".join(m.row(root) + ["accepted" if m.accepted else "-"]))
    return 0


class Interrupted(Exception):
    pass


def on_signal(signum, frame):
    raise Interrupted(signal.Signals(signum).name)


class Scratch:
    """The scratch database container, started on first use."""

    def __init__(self, prefix, root, migrations, log):
        self.name = f"{prefix}-scratch"
        self.root, self.migrations, self.log = root, migrations, log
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
                raise SystemExit(f"sql-mutants: the scratch database {self.name} did not start")
            time.sleep(0.5)
        self.started = True

    def apply(self):
        """Applies the migration files, each in one transaction, to a fresh
        database, as the test harness builds its template. True if they apply."""
        if not self.started:
            self.start()
        psql = ["docker", "exec", "-i", self.name, "psql", "-U", "postgres", "-v", "ON_ERROR_STOP=1", "-q"]
        with open(self.log, "a") as log:
            reset = subprocess.run(
                psql + ["-d", "postgres", "-c", "drop database if exists scratch with (force)", "-c", "create database scratch"],
                stdout=log, stderr=log,
            )
            if reset.returncode != 0:
                raise SystemExit(f"sql-mutants: could not create the scratch database; see {self.log}")
            for path in sorted((self.root / self.migrations).glob("*.sql")):
                with open(path) as sql:
                    result = subprocess.run(psql + ["-d", "scratch", "--single-transaction", "-f", "-"], stdin=sql, stdout=log, stderr=log)
                if result.returncode != 0:
                    return False
        return True


def remove_containers(prefix):
    names = subprocess.run(
        ["docker", "ps", "-aq", "--filter", f"name=^{prefix}-"], capture_output=True, text=True
    ).stdout.split()
    if names:
        subprocess.run(["docker", "rm", "-f", *names], stdout=subprocess.DEVNULL)


def shell(command, root, env, log, timeout=None):
    """Runs a shell command in its own process group; its exit code, or None
    on timeout."""
    with open(log, "a") as out:
        out.write(f"$ {command}\n")
        out.flush()
        process = subprocess.Popen(command, shell=True, cwd=root, env=env, stdout=out, stderr=out, start_new_session=True)
        try:
            return process.wait(timeout=timeout)
        except subprocess.TimeoutExpired:
            os.killpg(process.pid, signal.SIGKILL)
            process.wait()
            return None
        except BaseException:
            try:
                os.killpg(process.pid, signal.SIGINT)
                process.wait(timeout=10)
            except (ProcessLookupError, subprocess.TimeoutExpired):
                os.killpg(process.pid, signal.SIGKILL)
            raise


def cargo_targets(root, test_files):
    packages = sorted({mutants.package(root, t) for t in test_files})
    targets = sorted({mutants.target_argument(t) for t in test_files})
    return [f"--package={p}" for p in packages] + targets


def run_mode(root, args):
    if not (args.function or args.file):
        raise SystemExit("sql-mutants: run takes --function or --file")
    found = select(root, args)
    coverage_map = json.loads((args.map or root / ".cargo" / "coverage-map.json").read_text())
    tests_of = {}
    for name in sorted({m.function for m in found}):
        test_files = coverage_map.get("sql", {}).get(name, [])
        if not test_files:
            raise SystemExit(f"sql-mutants: the coverage map gives {name} no test files; run scripts/coverage-map.sh")
        tests_of[name] = test_files

    work = root / "target" / "sql-mutants"
    backup = work / "backup"
    if backup.exists() and any(backup.iterdir()):
        left = sorted(p.relative_to(root).as_posix() for p in backup.iterdir())
        raise SystemExit(
            "sql-mutants: an earlier run did not finish and left the original of each file it mutated in "
            + ", ".join(left)
            + ". Compare each with its migration file, copy it back if it differs, and delete it."
        )
    logs = work / "logs"
    shutil.rmtree(logs, ignore_errors=True)
    logs.mkdir(parents=True)
    prefix = args.prefix or f"{os.environ.get('GNOMON_TEST_CONTAINER_PREFIX', 'gnomon')}-sql-mutants"
    uses_docker = args.apply_command is None or args.test_command is None
    scratch = Scratch(prefix, root, args.migrations, logs / "scratch.log")
    tmp = root / "target" / "mutants-tmp"
    tmp.mkdir(parents=True, exist_ok=True)

    paths = sorted({m.path for m in found})
    originals = {p: Path(p).read_text() for p in paths}

    def restore():
        for p, text in originals.items():
            if Path(p).read_text() != text:
                Path(p).write_text(text)
        shutil.rmtree(backup, ignore_errors=True)

    def env_for(function):
        return {
            **os.environ,
            "GNOMON_TEST_CONTAINER_PREFIX": prefix,
            "TMPDIR": str(tmp),
            "SQL_MUTANTS_FUNCTION": function,
            "SQL_MUTANTS_TEST_FILES": " ".join(tests_of[function]),
        }

    def step_commands(function):
        if args.build_command and args.test_command:
            return args.build_command, args.test_command
        targets = shlex.join(cargo_targets(root, tests_of[function]))
        build = args.build_command or f"cargo nextest run --no-run {targets}"
        test = args.test_command or f"cargo nextest run --no-fail-fast {targets}"
        return build, test

    def apply(function, log):
        if args.apply_command is None:
            return scratch.apply()
        return shell(args.apply_command, root, env_for(function), log) == 0

    if uses_docker:
        # A container an earlier run left, killed outright, would block the
        # scratch container's name.
        remove_containers(prefix)
    counts = {"killed": 0, "survived": 0, "timeout": 0, "unviable": 0, "accepted": 0}
    notes = []
    previous = {s: signal.signal(s, on_signal) for s in (signal.SIGTERM, signal.SIGHUP)}
    try:
        timeouts, baselines = {}, {}
        for function in tests_of:
            # The baseline: the unmutated files must apply and pass, once for
            # each set of test files.
            if tuple(tests_of[function]) in baselines:
                timeouts[function] = baselines[tuple(tests_of[function])]
                continue
            log = logs / f"baseline-{function}.log"
            build, test = step_commands(function)
            if not apply(function, log):
                raise SystemExit(f"sql-mutants: the unmutated migration files do not apply; see {log}")
            if shell(build, root, env_for(function), log) != 0:
                raise SystemExit(f"sql-mutants: the unmutated build failed; see {log}")
            started = time.monotonic()
            if shell(test, root, env_for(function), log) != 0:
                raise SystemExit(f"sql-mutants: the unmutated tests of {function} fail; see {log}")
            timeouts[function] = args.timeout or max(60.0, 3 * (time.monotonic() - started))
            baselines[tuple(tests_of[function])] = timeouts[function]
            print(f"baseline\t{function}\ttests {time.monotonic() - started:.1f}s, timeout {timeouts[function]:.0f}s", flush=True)

        backup.mkdir(parents=True, exist_ok=True)
        for p in paths:
            (backup / Path(p).name).write_text(originals[p])
        for n, m in enumerate(found, 1):
            function = m.function
            build, test = step_commands(function)
            log = logs / f"{n:03}.log"
            text = originals[m.path]
            Path(m.path).write_text(text[: m.start] + m.replacement_text + text[m.end :])
            with open(log, "w") as out:
                out.write("\t".join(m.row(root)) + "\n")
            times = []
            t0 = time.monotonic()
            applied = apply(function, log)
            times.append(f"apply {time.monotonic() - t0:.1f}s")
            if not applied:
                outcome = "unviable"
            else:
                t0 = time.monotonic()
                if shell(build, root, env_for(function), log) != 0:
                    raise SystemExit(f"sql-mutants: the build failed on mutant {n}, which changes only SQL; see {log}")
                times.append(f"build {time.monotonic() - t0:.1f}s")
                t0 = time.monotonic()
                code = shell(test, root, env_for(function), log, timeout=timeouts[function])
                times.append(f"tests {time.monotonic() - t0:.1f}s")
                if code is None:
                    outcome = "timeout"
                elif code != 0:
                    outcome = "killed"
                    if m.accepted:
                        notes.append(f"accepted but killed, so its entry can go: {' '.join(m.row(root))}")
                else:
                    outcome = "accepted" if m.accepted else "survived"
            Path(m.path).write_text(text)
            counts[outcome] += 1
            print("\t".join([outcome] + m.row(root) + [" ".join(times)]), flush=True)
    except (KeyboardInterrupt, Interrupted) as e:
        print(f"sql-mutants: interrupted ({e or 'SIGINT'}); the migration files are restored", file=sys.stderr)
        return 130
    finally:
        restore()
        for s, handler in previous.items():
            signal.signal(s, handler)
        if uses_docker:
            remove_containers(prefix)

    for note in notes:
        print(note)
    viable = counts["killed"] + counts["survived"]
    score = f"{counts['killed']}/{viable}" if viable else "-"
    print(
        f"killed {counts['killed']}, survived {counts['survived']}, unviable {counts['unviable']}, "
        f"accepted {counts['accepted']}, timeout {counts['timeout']}; score {score}; logs in {logs.relative_to(root)}"
    )
    return 1 if counts["survived"] or counts["timeout"] else 0


def main():
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parent.parent)
    parser.add_argument("--migrations", type=Path, default=MIGRATIONS, help=f"default: {MIGRATIONS}")
    parser.add_argument("--accepted", type=Path, help="default: <root>/.cargo/sql-mutants.toml")
    parser.add_argument("--map", type=Path, help="default: <root>/.cargo/coverage-map.json")
    sub = parser.add_subparsers(dest="mode", required=True)
    for mode in ("list", "run"):
        p = sub.add_parser(mode)
        p.add_argument("--function", help="one function, such as gnomon.search_vector")
        p.add_argument("--file", help="one migration file, such as crates/gnomon/migrations/0004_search.sql")
    run = sub.choices["run"]
    run.add_argument("--prefix", help="the container prefix; default $GNOMON_TEST_CONTAINER_PREFIX-sql-mutants")
    run.add_argument("--timeout", type=float, help="seconds; default three times the unmutated tests, at least 60")
    run.add_argument("--apply-command", help="replaces applying the files to the scratch database")
    run.add_argument("--build-command", help="replaces the cargo build of the test binaries")
    run.add_argument("--test-command", help="replaces the cargo test run")
    args = parser.parse_args()
    root = args.root.resolve()
    return (list_mode if args.mode == "list" else run_mode)(root, args)


if __name__ == "__main__":
    sys.exit(main())
