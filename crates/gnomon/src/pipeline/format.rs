//! Formatters: the text of a [`Context`](super::Context), built from its
//! typed rows (#42, ADR-0016).
//!
//! A [`Formatter`] turns the rows that fit the budget into the text a model
//! reads. Four are built in, and a Rust consumer can pass its own with
//! [`Pipeline::with_formatter`](super::Pipeline::with_formatter). A binding
//! or the HTTP API can only name a built-in, by [`Format`].
//!
//! | [`Format`] | name | shape |
//! |---|---|---|
//! | `Markdown` (default) | `markdown` | one Markdown table per Kind |
//! | `Toon` | `toon` | one flat TOON table per Kind |
//! | `JsonCompact` | `json_compact` | the rows as a JSON array, no white space |
//! | `JsonPretty` | `json_pretty` | the rows as an indented JSON array |
//!
//! # What each format says
//!
//! Every format carries the same facts of a row: its Valid time as two
//! bounds, each with its precision, the `uncertain` marker, the names of the
//! Nodes a `same_as` Edge folded into it, and its Citations when the request
//! asked for them. The JSON formats nest a bound as `{"at", "precision"}`.
//! The flat formats, TOON and Markdown, share one table builder and write a
//! bound as two columns, `valid_from` and `valid_from_precision` (and
//! `valid_to`, `valid_to_precision`). An unknown bound has no instant and the
//! precision `unknown`. A Citation is `episode/property@place`, and a row's
//! Citations are joined by one space. A Correction shows as the corrected
//! Version, and an End of validity as a `valid_to` that is a bound.
//!
//! In the flat formats the tables go in the order their Kind first appears
//! in the rows, and the rows of a table keep their rank order. A Node, an
//! Edge, a Summary and a Community each go in a table named for its Kind, or
//! `summary` and `community`. When a Node Kind and an Edge Kind share a name,
//! those tables are named `node:<kind>` and `edge:<kind>`. A property that
//! has the name of a fixed column goes in a column named `property.<name>`,
//! and a list or object value is written as its compact JSON.
//!
//! # Why Markdown is the default
//!
//! The default was chosen on token cost, and where two formats cost nearly
//! the same, on how widely models have seen the format.
//!
//! Prototype 3 (`prototype/llm-formatters`) rendered one synthetic
//! bi-temporal graph of people, employers and cities in several formats and
//! asked Haiku 5.5 90 questions about it. Accuracy did not separate the
//! formats: 100% in every format with reasoning on, and 70.6% to 76.1% in
//! every format with reasoning off, a spread inside the noise. Input tokens
//! did: a flat TOON table per Kind used 65% fewer than pretty JSON, and
//! compact JSON 29% fewer. Only one model and one synthetic domain were
//! measured.
//!
//! #42 then counted the input tokens of these four built-ins on that
//! prototype's large data set (Haiku 5.5, through OpenRouter, 30 retrievals
//! of about 57 Versions). TOON took 3,545 tokens on average and Markdown
//! 3,707, a gap of 4%. Compact JSON took 8,780 and pretty JSON 12,382. The gap
//! between the two tables is small, models have seen far more Markdown than
//! TOON, so Markdown is the default.
//!
//! A consumer should re-check the choice on its own model and its own data.
//! `docs/context-formats.md` has the counts and how to repeat them.

use std::collections::BTreeSet;
use std::str::FromStr;
use std::sync::Arc;

use serde_json::Value;

use super::context::{
    BoundRow, CitationRow, CommunityRow, ContextRow, EdgeRow, NodeRow, SummaryRow,
};

/// Turns the rows of a Context into text.
///
/// `context` calls [`format`](Formatter::format) once for each row it tries
/// to add, with the rows chosen so far and that row last, and sizes the text
/// that comes back with the Pipeline's [`TokenCounter`](super::TokenCounter).
/// So the budget is spent on the format's own header, delimiters and white
/// space, and a table's header is charged to its first row. A formatter
/// should be a pure function of its rows.
pub trait Formatter: Send + Sync {
    /// The text for `rows`, which are in rank order. `rows` may be empty.
    fn format(&self, rows: &[ContextRow]) -> String;
}

impl<T: Formatter + ?Sized> Formatter for Arc<T> {
    fn format(&self, rows: &[ContextRow]) -> String {
        (**self).format(rows)
    }
}

/// A built-in format, by name. The bindings and the HTTP API choose among
/// these and nothing else (ADR-0016).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[non_exhaustive]
pub enum Format {
    /// One flat TOON table per Kind.
    Toon,
    /// The rows as a compact JSON array.
    JsonCompact,
    /// One Markdown table per Kind.
    #[default]
    Markdown,
    /// The rows as an indented JSON array.
    JsonPretty,
}

impl Format {
    /// Every built-in format.
    pub const ALL: [Format; 4] = [
        Format::Toon,
        Format::JsonCompact,
        Format::Markdown,
        Format::JsonPretty,
    ];

    /// The name a binding or the HTTP API uses.
    pub fn name(self) -> &'static str {
        match self {
            Format::Toon => "toon",
            Format::JsonCompact => "json_compact",
            Format::Markdown => "markdown",
            Format::JsonPretty => "json_pretty",
        }
    }

    /// The built-in [`Formatter`] of this format.
    pub fn formatter(self) -> Arc<dyn Formatter> {
        match self {
            Format::Toon => Arc::new(ToonFormatter),
            Format::JsonCompact => Arc::new(JsonFormatter { pretty: false }),
            Format::Markdown => Arc::new(MarkdownFormatter),
            Format::JsonPretty => Arc::new(JsonFormatter { pretty: true }),
        }
    }
}

/// A format name that no built-in has.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("unknown format {0:?}, expected toon, json_compact, markdown or json_pretty")]
#[non_exhaustive]
pub struct UnknownFormat(pub String);

impl FromStr for Format {
    type Err = UnknownFormat;

    fn from_str(s: &str) -> Result<Format, UnknownFormat> {
        Format::ALL
            .into_iter()
            .find(|f| f.name() == s)
            .ok_or_else(|| UnknownFormat(s.to_owned()))
    }
}

/// The rows as a JSON array, compact or indented.
#[derive(Debug, Clone, Copy)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it to pass to the Pipeline"
)]
pub struct JsonFormatter {
    /// Whether the array is indented.
    pub pretty: bool,
}

impl Formatter for JsonFormatter {
    fn format(&self, rows: &[ContextRow]) -> String {
        let text = if self.pretty {
            serde_json::to_string_pretty(rows)
        } else {
            serde_json::to_string(rows)
        };
        text.expect("rows are plain JSON")
    }
}

/// One flat TOON table per Kind.
#[derive(Debug, Clone, Copy)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it to pass to the Pipeline"
)]
pub struct ToonFormatter;

impl Formatter for ToonFormatter {
    fn format(&self, rows: &[ContextRow]) -> String {
        tables(rows)
            .iter()
            .map(toon_table)
            .collect::<Vec<_>>()
            .join("\n")
    }
}

/// One Markdown table per Kind.
#[derive(Debug, Clone, Copy)]
#[expect(
    clippy::exhaustive_structs,
    reason = "input: a consumer builds it to pass to the Pipeline"
)]
pub struct MarkdownFormatter;

impl Formatter for MarkdownFormatter {
    fn format(&self, rows: &[ContextRow]) -> String {
        tables(rows)
            .iter()
            .map(markdown_table)
            .collect::<Vec<_>>()
            .join("\n\n")
    }
}

/// A flat table of one Kind of row. Both flat formats render it.
struct Table {
    name: String,
    columns: Vec<String>,
    /// Each row's cells: null, a boolean, a number or a string.
    rows: Vec<Vec<Value>>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum RowType {
    Node,
    Edge,
    Summary,
    Community,
}

fn describe(row: &ContextRow) -> (RowType, &str) {
    match row {
        ContextRow::Node(n) => (RowType::Node, &n.kind),
        ContextRow::Edge(e) => (RowType::Edge, &e.kind),
        ContextRow::Summary(_) => (RowType::Summary, "summary"),
        ContextRow::Community(_) => (RowType::Community, "community"),
    }
}

/// Groups `rows` by row type and Kind, in the order each group first
/// appears.
fn tables(rows: &[ContextRow]) -> Vec<Table> {
    let mut groups: Vec<(RowType, &str, Vec<&ContextRow>)> = Vec::new();
    for row in rows {
        let (t, kind) = describe(row);
        match groups
            .iter_mut()
            .find(|(gt, gk, _)| *gt == t && *gk == kind)
        {
            Some((_, _, members)) => members.push(row),
            None => groups.push((t, kind, vec![row])),
        }
    }
    let clashes = |name: &str, t: RowType| groups.iter().any(|(gt, gk, _)| *gk == name && *gt != t);
    groups
        .iter()
        .map(|(t, kind, members)| {
            let name = match t {
                RowType::Node if clashes(kind, *t) => format!("node:{kind}"),
                RowType::Edge if clashes(kind, *t) => format!("edge:{kind}"),
                _ => (*kind).to_owned(),
            };
            build(name, members)
        })
        .collect()
}

fn text(s: &str) -> Value {
    Value::String(s.to_owned())
}

fn optional(s: &Option<String>) -> Value {
    s.as_deref().map_or(Value::Null, text)
}

fn citation(c: &CitationRow) -> String {
    let mut out = c.episode.clone();
    if let Some(p) = &c.property {
        out.push('/');
        out.push_str(p);
    }
    if let Some(place) = &c.place {
        out.push('@');
        out.push_str(place);
    }
    out
}

fn citations(c: &[CitationRow]) -> Value {
    Value::String(c.iter().map(citation).collect::<Vec<_>>().join(" "))
}

/// A property value as a cell. A list or an object becomes its compact JSON.
fn property(v: &Value) -> Value {
    match v {
        Value::Array(_) | Value::Object(_) => Value::String(v.to_string()),
        scalar => scalar.clone(),
    }
}

/// The cells of one row by column name, before the columns are ordered.
struct Cells {
    head: Vec<(&'static str, Value)>,
    properties: Vec<(String, Value)>,
    tail: Vec<(&'static str, Value)>,
}

fn valid_time(from: &BoundRow, to: &BoundRow, uncertain: bool) -> Vec<(&'static str, Value)> {
    let precision =
        |b: &BoundRow| serde_json::to_value(b.precision).expect("a precision is a string");
    vec![
        ("valid_from", optional(&from.at)),
        ("valid_from_precision", precision(from)),
        ("valid_to", optional(&to.at)),
        ("valid_to_precision", precision(to)),
        ("uncertain", Value::Bool(uncertain)),
    ]
}

fn properties(map: &serde_json::Map<String, Value>) -> Vec<(String, Value)> {
    map.iter().map(|(k, v)| (k.clone(), property(v))).collect()
}

fn cells(row: &ContextRow) -> Cells {
    match row {
        ContextRow::Node(n) => {
            let NodeRow {
                node,
                properties: props,
                valid_from,
                valid_to,
                uncertain,
                same_as,
                citations: c,
                ..
            } = n;
            let mut tail = valid_time(valid_from, valid_to, *uncertain);
            tail.push(("same_as", Value::String(same_as.join("; "))));
            if let Some(c) = c {
                tail.push(("citations", citations(c)));
            }
            Cells {
                head: vec![("node", text(node))],
                properties: properties(props),
                tail,
            }
        }
        ContextRow::Edge(e) => {
            let EdgeRow {
                edge,
                source,
                source_name,
                target,
                target_name,
                sentence,
                properties: props,
                valid_from,
                valid_to,
                uncertain,
                citations: c,
                ..
            } = e;
            let mut tail = valid_time(valid_from, valid_to, *uncertain);
            if let Some(c) = c {
                tail.push(("citations", citations(c)));
            }
            Cells {
                head: vec![
                    ("edge", text(edge)),
                    ("source", text(source)),
                    ("source_name", optional(source_name)),
                    ("target", text(target)),
                    ("target_name", optional(target_name)),
                    ("sentence", optional(sentence)),
                ],
                properties: properties(props),
                tail,
            }
        }
        ContextRow::Summary(s) => {
            let SummaryRow {
                node,
                node_name,
                content,
                citations: c,
            } = s;
            Cells {
                head: vec![
                    ("node", text(node)),
                    ("node_name", optional(node_name)),
                    ("content", text(content)),
                ],
                properties: Vec::new(),
                tail: c.iter().map(|c| ("citations", citations(c))).collect(),
            }
        }
        ContextRow::Community(m) => {
            let CommunityRow {
                community,
                members,
                content,
                citations: c,
            } = m;
            Cells {
                head: vec![
                    ("community", text(community)),
                    ("members", Value::String(members.join("; "))),
                    ("content", text(content)),
                ],
                properties: Vec::new(),
                tail: c.iter().map(|c| ("citations", citations(c))).collect(),
            }
        }
    }
}

fn tail_value(c: &Cells, key: &str) -> Value {
    c.tail
        .iter()
        .find(|(k, _)| *k == key)
        .map_or(Value::Null, |(_, v)| v.clone())
}

/// One table from the rows of one row type and Kind. The columns are the
/// row type's fixed head, the union of the rows' properties in name order,
/// and the fixed tail.
fn build(name: String, members: &[&ContextRow]) -> Table {
    let all: Vec<Cells> = members.iter().map(|r| cells(r)).collect();
    let head: Vec<&'static str> = all[0].head.iter().map(|(k, _)| *k).collect();
    // A request asks for Citations of every row or of none, so the first
    // row's tail names the tail. `same_as` is left out when no row has one.
    let mut tail: Vec<&'static str> = all[0].tail.iter().map(|(k, _)| *k).collect();
    if all.iter().all(|c| tail_value(c, "same_as") == text("")) {
        tail.retain(|k| *k != "same_as");
    }
    let fixed: BTreeSet<&str> = head.iter().chain(tail.iter()).copied().collect();
    let keys: BTreeSet<&str> = all
        .iter()
        .flat_map(|c| c.properties.iter().map(|(k, _)| k.as_str()))
        .collect();
    let columns: Vec<String> = head
        .iter()
        .map(|k| (*k).to_owned())
        .chain(keys.iter().map(|k| {
            if fixed.contains(k) {
                format!("property.{k}")
            } else {
                (*k).to_owned()
            }
        }))
        .chain(tail.iter().map(|k| (*k).to_owned()))
        .collect();
    let rows = all
        .iter()
        .map(|c| {
            let mut out: Vec<Value> = c.head.iter().map(|(_, v)| v.clone()).collect();
            for k in &keys {
                out.push(
                    c.properties
                        .iter()
                        .find(|(pk, _)| pk == k)
                        .map_or(Value::Null, |(_, v)| v.clone()),
                );
            }
            out.extend(tail.iter().map(|k| tail_value(c, k)));
            out
        })
        .collect();
    Table {
        name,
        columns,
        rows,
    }
}

// TOON

/// Whether `s` reads as a number to a TOON decoder.
fn numeric(s: &str) -> bool {
    let body = s.strip_prefix('-').unwrap_or(s);
    let mut parts = body.splitn(2, ['e', 'E']);
    let mantissa = parts.next().unwrap_or("");
    let exponent = parts.next();
    let (int, frac) = match mantissa.split_once('.') {
        Some((i, f)) => (i, Some(f)),
        None => (mantissa, None),
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    digits(int)
        && frac.is_none_or(digits)
        && exponent.is_none_or(|e| digits(e.trim_start_matches(['+', '-'])))
}

fn toon_quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// A string cell, quoted only when a decoder would read it as something
/// else or split it.
fn toon_string(s: &str) -> String {
    let plain = !s.is_empty()
        && s == s.trim()
        && !matches!(s, "true" | "false" | "null")
        && !numeric(s)
        && !s.starts_with('-')
        && !s
            .chars()
            .any(|c| c.is_control() || matches!(c, ',' | ':' | '"' | '\\' | '[' | ']' | '{' | '}'));
    if plain { s.to_owned() } else { toon_quote(s) }
}

fn toon_key(s: &str) -> String {
    let mut chars = s.chars();
    let ok = chars
        .next()
        .is_some_and(|c| c.is_ascii_alphabetic() || c == '_')
        && chars.all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '.');
    if ok { s.to_owned() } else { toon_quote(s) }
}

fn toon_cell(v: &Value) -> String {
    match v {
        Value::Null => "null".to_owned(),
        Value::Bool(b) => b.to_string(),
        Value::Number(n) => n.to_string(),
        Value::String(s) => toon_string(s),
        other => toon_string(&other.to_string()),
    }
}

fn toon_table(t: &Table) -> String {
    let columns: Vec<String> = t.columns.iter().map(|c| toon_key(c)).collect();
    let mut out = format!(
        "{}[{}]{{{}}}:",
        toon_key(&t.name),
        t.rows.len(),
        columns.join(",")
    );
    for row in &t.rows {
        out.push_str("\n  ");
        let cells: Vec<String> = row.iter().map(toon_cell).collect();
        out.push_str(&cells.join(","));
    }
    out
}

// Markdown

/// Text safe inside a table cell, a header or a heading: the backslash
/// first, so one before a `|` cannot undo its escape, then the pipe. A line
/// break or other control character becomes a space.
fn markdown_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '|' => out.push_str("\\|"),
            c if c.is_control() => out.push(' '),
            c => out.push(c),
        }
    }
    out
}

fn markdown_cell(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => markdown_escape(s),
        other => markdown_escape(&other.to_string()),
    }
}

fn markdown_table(t: &Table) -> String {
    let mut out = format!("### {}\n\n", markdown_escape(&t.name));
    let header: Vec<String> = t.columns.iter().map(|c| markdown_escape(c)).collect();
    out.push_str(&format!("| {} |\n", header.join(" | ")));
    out.push_str(&format!("|{}\n", "---|".repeat(t.columns.len())));
    let lines: Vec<String> = t
        .rows
        .iter()
        .map(|row| {
            let cells: Vec<String> = row.iter().map(markdown_cell).collect();
            format!("| {} |", cells.join(" | "))
        })
        .collect();
    out.push_str(&lines.join("\n"));
    out
}
