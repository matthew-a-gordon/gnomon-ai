"""Reads the SQL functions of the migration files, for the SQL mutation script and
the coverage map (#214, ADR-0027).

The tokenizer knows Postgres's line and block comments (block comments nest),
string literals, quoted identifiers and dollar quoting. It finds each
`create function` and `create procedure` statement and the dollar-quoted body
that follows its `as`. Everything else in a file is top-level DDL, which is
never mutated: a function's mutation sites are all inside its body.
Standard library only.
"""

import re
from dataclasses import dataclass, field

OPERATOR_CHARS = set("+-*/<>=~!@#%^&|`?")
COMPARISONS = {"=", "<>", "!=", "<", "<=", ">", ">="}


@dataclass
class Token:
    kind: str  # word, quoted, string, dollar, number, param, op, punct
    start: int
    end: int
    text: str

    @property
    def word(self):
        """The lowercased text of an unquoted word, or None."""
        return self.text.lower() if self.kind == "word" else None


@dataclass
class Function:
    name: str  # schema-qualified and lowercased, such as gnomon.search_vector
    path: str  # the migration file, as given to `functions`
    body_start: int  # offsets of the body's text inside its dollar quotes
    body_end: int
    tokens: list = field(repr=False)  # the body's tokens, offsets into the file


@dataclass
class Trigger:
    function: str
    table: str
    events: set


_WORD = re.compile(r"[A-Za-z_\u0080-￿][A-Za-z0-9_$\u0080-￿]*")
_NUMBER = re.compile(r"(?:\d+(?:\.(?!\.)\d*)?|\.\d+)(?:[eE][+-]?\d+)?")
_DOLLAR_TAG = re.compile(r"\$(?:[A-Za-z_\u0080-￿][A-Za-z0-9_\u0080-￿]*)?\$")


def tokenize(text, start=0, end=None):
    """The tokens of `text[start:end]`, comments left out. A dollar-quoted
    string is one token; its contents are not tokenized."""
    end = len(text) if end is None else end
    tokens = []
    i = start
    while i < end:
        c = text[i]
        if c.isspace():
            i += 1
        elif text.startswith("--", i):
            newline = text.find("\n", i, end)
            i = end if newline < 0 else newline + 1
        elif text.startswith("/*", i):
            depth, i = 1, i + 2
            while i < end and depth:
                if text.startswith("/*", i):
                    depth, i = depth + 1, i + 2
                elif text.startswith("*/", i):
                    depth, i = depth - 1, i + 2
                else:
                    i += 1
        elif c == "'" or (c in "eEbBxXnN" and text.startswith("'", i + 1)) or (c in "uU" and text.startswith("&'", i + 1)):
            j = text.index("'", i)
            escapes = c in "eE"
            j += 1
            while j < end:
                if escapes and text[j] == "\\":
                    j += 2
                elif text[j] == "'":
                    if text.startswith("'", j + 1):
                        j += 2
                    else:
                        break
                else:
                    j += 1
            tokens.append(Token("string", i, j + 1, text[i : j + 1]))
            i = j + 1
        elif c == '"' or (c in "uU" and text.startswith('&"', i + 1)):
            j = text.index('"', i) + 1
            while j < end:
                if text[j] == '"':
                    if text.startswith('"', j + 1):
                        j += 2
                    else:
                        break
                else:
                    j += 1
            tokens.append(Token("quoted", i, j + 1, text[i : j + 1]))
            i = j + 1
        elif c == "$":
            tag = _DOLLAR_TAG.match(text, i)
            if tag:
                close = text.find(tag.group(), tag.end(), end)
                if close < 0:
                    raise ValueError(f"unterminated dollar quote {tag.group()} at offset {i}")
                tokens.append(Token("dollar", i, close + len(tag.group()), tag.group()))
                i = close + len(tag.group())
            else:
                digits = re.compile(r"\$\d+").match(text, i)
                j = digits.end() if digits else i + 1
                tokens.append(Token("param", i, j, text[i:j]))
                i = j
        elif _WORD.match(text, i):
            m = _WORD.match(text, i)
            tokens.append(Token("word", i, m.end(), m.group()))
            i = m.end()
        elif _NUMBER.match(text, i):
            m = _NUMBER.match(text, i)
            tokens.append(Token("number", i, m.end(), m.group()))
            i = m.end()
        elif c in OPERATOR_CHARS:
            j = i
            while j < end and text[j] in OPERATOR_CHARS and not text.startswith("--", j) and not text.startswith("/*", j):
                j += 1
            # Postgres: a multi-character operator ends in + or - only if it
            # holds one of ~ ! @ # % ^ & | ` ?.
            while j - i > 1 and text[j - 1] in "+-" and not set(text[i:j]) & set("~!@#%^&|`?"):
                j -= 1
            tokens.append(Token("op", i, j, text[i:j]))
            i = j
        elif text.startswith("::", i) or text.startswith(":=", i) or text.startswith("..", i):
            tokens.append(Token("punct", i, i + 2, text[i : i + 2]))
            i += 2
        else:
            tokens.append(Token("punct", i, i + 1, c))
            i += 1
    return tokens


def _qualified_name(tokens, i):
    """The dotted name starting at tokens[i], lowercased, and the index after it."""
    parts = []
    while i < len(tokens) and tokens[i].kind in ("word", "quoted"):
        t = tokens[i]
        parts.append(t.text.lower() if t.kind == "word" else t.text[1:-1])
        if i + 1 < len(tokens) and tokens[i + 1].text == ".":
            i += 2
        else:
            i += 1
            break
    return ".".join(parts), i


def _statements(tokens):
    """The top-level statements of a file, as lists of tokens."""
    statement = []
    for t in tokens:
        if t.text == ";" and t.kind == "punct":
            if statement:
                yield statement
            statement = []
        else:
            statement.append(t)
    if statement:
        yield statement


def read(path, text, schema="gnomon"):
    """The functions and triggers that one migration file creates. An
    unqualified name is taken to be in `schema`."""
    functions, triggers = [], []
    for statement in _statements(tokenize(text)):
        words = [t.word for t in statement]
        if words[:1] != ["create"]:
            continue
        i = 1
        if words[i : i + 2] == ["or", "replace"]:
            i += 2
        if i < len(words) and words[i] in ("function", "procedure"):
            name, after = _qualified_name(statement, i + 1)
            if "." not in name:
                name = f"{schema}.{name}"
            body = next(
                (t for k, t in enumerate(statement[after:], after) if t.kind == "dollar" and statement[k - 1].word == "as"),
                None,
            )
            if body is None:
                continue
            start, end = body.start + len(body.text), body.end - len(body.text)
            functions.append(Function(name, path, start, end, tokenize(text, start, end)))
            continue
        if i < len(words) and words[i] == "constraint":
            i += 1
        if i < len(words) and words[i] == "trigger":
            events, on = set(), None
            for k in range(i + 2, len(words)):
                if words[k] in ("insert", "update", "delete", "truncate"):
                    events.add(words[k])
                if words[k] == "on":
                    on = k
                    break
            if on is None:
                continue
            table, _ = _qualified_name(statement, on + 1)
            execute = words.index("execute", on)
            function, _ = _qualified_name(statement, execute + 2)
            if "." not in table:
                table = f"{schema}.{table}"
            if "." not in function:
                function = f"{schema}.{function}"
            triggers.append(Trigger(function, table, events))
    return functions, triggers


def called_names(function, names, schema="gnomon"):
    """The names in `names` that `function`'s body calls: a qualified or bare
    name followed by `(`, or a qualified name inside a string, as dynamic SQL
    passes one."""
    found = set()
    tokens = function.tokens
    for i, t in enumerate(tokens):
        if t.kind in ("string", "dollar"):
            for name in names:
                if re.search(rf"\b{re.escape(name)}\s*\(", t.text, re.IGNORECASE):
                    found.add(name)
            continue
        if t.kind != "word" or (i > 0 and tokens[i - 1].text == "."):
            continue
        name, after = _qualified_name(tokens, i)
        if after < len(tokens) and tokens[after].text == "(":
            if "." not in name:
                name = f"{schema}.{name}"
            if name in names:
                found.add(name)
    return found - {function.name}


def written_tables(function, schema="gnomon"):
    """Each (table, event) that `function`'s body writes: `insert into`,
    `update` and `delete from`."""
    found = set()
    tokens = function.tokens
    for i, t in enumerate(tokens):
        event, at = None, None
        if t.word == "insert" and i + 1 < len(tokens) and tokens[i + 1].word == "into":
            event, at = "insert", i + 2
        elif t.word == "delete" and i + 1 < len(tokens) and tokens[i + 1].word == "from":
            event, at = "delete", i + 2
        elif t.word == "update" and i + 1 < len(tokens) and tokens[i + 1].kind == "word":
            if tokens[i + 1].word not in ("set", "of", "skip", "nowait"):
                event, at = "update", i + 1
        if event is None:
            continue
        if at < len(tokens) and tokens[at].word == "only":
            at += 1
        table, _ = _qualified_name(tokens, at)
        if table:
            found.add((table if "." in table else f"{schema}.{table}", event))
    return found
