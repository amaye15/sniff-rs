//! `sniff-rs agent init|install|print`: write the MCP server and the
//! instruction text into the configuration of AI assistants. The design,
//! the documentation each path comes from, and the verification are in
//! `docs/history/36-agent-files.md`.
//!
//! Every edit is computed by a pure function from the old bytes of a file
//! (`json_install`, `block_install`, `toml_install`, ...), and only then
//! applied. A file that an editor cannot read is refused, never changed:
//! a JSON file with comments, a Markdown file with unbalanced markers, a
//! TOML file that does not scan, text that is not UTF-8.

use super::*;
use json_support::{Map, Value};
use std::io::Write as _;
use std::process::Command;

// ---------------------------------------------------------------------------
// The assistants and the files each one gets
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
enum Assistant {
    Claude,
    Cursor,
    Codex,
    Gemini,
    Vscode,
    Windsurf,
}

/// Every assistant, in the order of the output lines.
const ASSISTANTS: [Assistant; 6] = [
    Assistant::Claude,
    Assistant::Cursor,
    Assistant::Codex,
    Assistant::Gemini,
    Assistant::Vscode,
    Assistant::Windsurf,
];

impl Assistant {
    fn name(self) -> &'static str {
        match self {
            Assistant::Claude => "claude",
            Assistant::Cursor => "cursor",
            Assistant::Codex => "codex",
            Assistant::Gemini => "gemini",
            Assistant::Vscode => "vscode",
            Assistant::Windsurf => "windsurf",
        }
    }

    fn parse(s: &str) -> Option<Assistant> {
        ASSISTANTS.into_iter().find(|a| a.name() == s)
    }
}

/// The name of our key and of our server.
const NAME: &str = "sniff-rs";

pub(crate) const MD_BEGIN: &str = "<!-- sniff-rs:begin -->";
pub(crate) const MD_END: &str = "<!-- sniff-rs:end -->";
pub(crate) const TOML_BEGIN: &str = "# sniff-rs:begin";
pub(crate) const TOML_END: &str = "# sniff-rs:end";

/// The Codex server table, between the TOML markers.
const TOML_TABLE: &[&str] = &[
    "[mcp_servers.sniff-rs]",
    "command = \"sniff-rs\"",
    "args = [\"mcp\"]",
];

/// The server entry: `{"command": "sniff-rs", "args": ["mcp"]}`, with
/// `"type": "stdio"` first where the schema asks for it (VS Code; the
/// Cursor documentation lists `type` as required).
pub(crate) fn server_entry(with_type: bool) -> Value {
    let mut m = Map::new();
    if with_type {
        m.insert("type".to_string(), Value::from("stdio"));
    }
    m.insert("command".to_string(), Value::from(NAME));
    m.insert("args".to_string(), Value::Array(vec![Value::from("mcp")]));
    Value::Object(m)
}

// ---------------------------------------------------------------------------
// The instruction text
// ---------------------------------------------------------------------------

/// The one-line description of the skill and of the Cursor rule.
const DESCRIPTION: &str = "Profile data files and query the knowledge graph of a folder with sniff-rs. Use it for questions about data files, their schemas, how files relate, or what a folder holds.";

/// The instruction text. Headings start at `#`; the marked block in
/// another file's text moves each one down one level.
const BODY: &str = "# sniff-rs

sniff-rs profiles data files and makes a knowledge graph of a folder.
For each column of a file, it gives the type of the data, the type that
the data should have, the missing %, sample values and the reason.
The graph links files and tables through joins, shared identifiers
(emails, IDs, DOIs), references, imports and similar text.

## When to use it

Use sniff-rs for questions about:

- a data file: its columns, types, missing values and sample values;
- the schema of a file or a table;
- how files relate: joins, shared keys, references;
- what a folder holds.

## MCP tools (server `sniff-rs`)

- `report`: an overview of the whole graph. Start with this tool.
- `search`: find nodes by words.
- `explain`: everything about one node, with the evidence of each link.
- `neighbors`: the nodes near one node.
- `path`: the shortest routes between two nodes.
- `subgraph`: a part of the graph, as a `graph.json` object.
- `communities`: the groups of nodes, and how well they split.
- `rank`: the most connected or the most important nodes.
- `profile_file`: the data dictionary of one file in the folder.
- `rebuild`: read the folder again after files change.

Name a node by an id from a result: a relative file path, `file#table`,
`kind:value` (for example `email:alice@example.com`), or a unique label.

## Without the MCP server

- `sniff-rs graph .` makes the graph of the current folder. It writes
  `graph.json` and `GRAPH_REPORT.md` to `<folder>.graph/` next to the
  folder.
- `sniff-rs search . \"some words\"` finds nodes by words.
- `sniff-rs explain . NODE` shows everything about one node.
- `sniff-rs FILE - --output-format json` prints the data dictionary of
  one file.

A query command also accepts the `graph.json` that `sniff-rs graph`
wrote. That is faster than a new read of the folder.

## Trust the evidence, not the link

A graph is a set of claims. Each link has a confidence: EXTRACTED (found
in the data), INFERRED or AMBIGUOUS (a guess). Before you rely on an
INFERRED or AMBIGUOUS link, read its `evidence` in the result of
`explain` or `path`. No sniff-rs tool changes a file.
";

/// `.claude/skills/sniff-rs/SKILL.md`.
pub(crate) fn skill_md() -> String {
    format!("---\nname: {NAME}\ndescription: {DESCRIPTION}\n---\n\n{BODY}")
}

/// `.cursor/rules/sniff-rs.mdc`: an "Apply Intelligently" rule (a
/// description, no globs, `alwaysApply: false`).
pub(crate) fn cursor_rule() -> String {
    format!("---\ndescription: {DESCRIPTION}\nalwaysApply: false\n---\n\n{BODY}")
}

/// The lines between (and with) the Markdown markers: the instruction
/// text with each heading one level down.
pub(crate) fn md_block_lines() -> Vec<String> {
    let mut lines = vec![MD_BEGIN.to_string()];
    for line in BODY.lines() {
        if line.starts_with('#') {
            lines.push(format!("#{line}"));
        } else {
            lines.push(line.to_string());
        }
    }
    lines.push(MD_END.to_string());
    lines
}

fn toml_block_lines() -> Vec<String> {
    let mut lines = vec![TOML_BEGIN.to_string()];
    lines.extend(TOML_TABLE.iter().map(|s| s.to_string()));
    lines.push(TOML_END.to_string());
    lines
}

/// What `sniff-rs agent print` shows for `assistant`.
fn printed(assistant: Option<Assistant>) -> String {
    match assistant {
        Some(Assistant::Claude) => skill_md(),
        Some(Assistant::Cursor) => cursor_rule(),
        Some(Assistant::Codex | Assistant::Gemini | Assistant::Vscode) => {
            let mut s = md_block_lines().join("\n");
            s.push('\n');
            s
        }
        Some(Assistant::Windsurf) | None => BODY.to_string(),
    }
}

// ---------------------------------------------------------------------------
// Pure edits
// ---------------------------------------------------------------------------

/// What an edit does to one file.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Change {
    Unchanged,
    /// The new bytes of the file (a new file when it did not exist).
    Write(Vec<u8>),
    Remove,
    /// `--uninstall` of our own file that the user edited.
    Kept,
}

/// Whether `command` runs sniff-rs: its file name is `sniff-rs` (or
/// `sniff-rs.exe`). An absolute path to the binary counts, so an entry
/// that the user pointed at the binary stays as it is.
fn runs_sniff_rs(command: &str) -> bool {
    let name = command.rsplit(['/', '\\']).next().unwrap_or(command);
    name == NAME || name.eq_ignore_ascii_case("sniff-rs.exe")
}

/// Whether an existing server entry already does what `ours` does: it
/// runs sniff-rs, its first argument is `mcp`, and it has every other key
/// of `ours` (such as `"type": "stdio"`) with the same value. Other keys
/// (`env`, `cwd`, more arguments) are the user's, and stay.
pub(crate) fn entry_is_current(existing: &Value, ours: &Value) -> bool {
    let (Some(e), Some(o)) = (existing.as_object(), ours.as_object()) else {
        return false;
    };
    let command = e
        .get("command")
        .and_then(Value::as_str)
        .is_some_and(runs_sniff_rs);
    let args = e
        .get("args")
        .and_then(Value::as_array)
        .and_then(|a| a.first())
        .and_then(Value::as_str)
        == Some("mcp");
    let rest = o
        .iter()
        .filter(|(k, _)| *k != "command" && *k != "args")
        .all(|(k, v)| e.get(k) == Some(v));
    command && args && rest
}

/// A JSON file as read: its top-level object, and whether it had a UTF-8
/// byte order mark and CRLF line ends (both are kept).
struct JsonDoc {
    map: Map,
    bom: bool,
    crlf: bool,
}

fn parse_json_doc(bytes: &[u8]) -> std::result::Result<JsonDoc, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| "it is not UTF-8 text".to_string())?;
    let (bom, body) = match text.strip_prefix('\u{feff}') {
        Some(rest) => (true, rest),
        None => (false, text),
    };
    let crlf = body.contains("\r\n");
    if body.trim().is_empty() {
        return Ok(JsonDoc {
            map: Map::new(),
            bom,
            crlf,
        });
    }
    let value = json_support::from_str(body).map_err(|e| {
        format!("it is not plain JSON ({e}); a comment or a trailing comma is not plain JSON")
    })?;
    match value {
        Value::Object(map) => Ok(JsonDoc { map, bom, crlf }),
        _ => Err("its top level is not a JSON object".to_string()),
    }
}

/// The text of `map`: 2-space indentation and a final newline, with the
/// byte order mark and the line ends of the file it came from.
fn render_json(map: &Map, bom: bool, crlf: bool) -> Vec<u8> {
    let mut s = String::new();
    if bom {
        s.push('\u{feff}');
    }
    let mut body = json_support::to_pretty_string(&Value::Object(map.clone()));
    body.push('\n');
    if crlf {
        body = body.replace('\n', "\r\n");
    }
    s.push_str(&body);
    s.into_bytes()
}

/// `map` without `key`, the other keys in their order.
fn without(map: &Map, key: &str) -> Map {
    let mut out = Map::new();
    for (k, v) in map.iter() {
        if k != key {
            out.push_unique(k.clone(), v.clone());
        }
    }
    out
}

/// Adds or replaces `container."sniff-rs"`, and keeps every other key in
/// its order. An entry that already runs `sniff-rs mcp` stays as it is.
pub(crate) fn json_install(
    old: Option<&[u8]>,
    container: &str,
    entry: &Value,
) -> std::result::Result<Change, String> {
    let JsonDoc { mut map, bom, crlf } = match old {
        None => JsonDoc {
            map: Map::new(),
            bom: false,
            crlf: false,
        },
        Some(bytes) => parse_json_doc(bytes)?,
    };
    let mut servers = match map.get(container) {
        None => Map::new(),
        Some(Value::Object(c)) => {
            if c.get(NAME).is_some_and(|e| entry_is_current(e, entry)) {
                return Ok(Change::Unchanged);
            }
            c.clone()
        }
        Some(_) => return Err(format!("its \"{container}\" is not a JSON object")),
    };
    servers.insert(NAME.to_string(), entry.clone());
    map.insert(container.to_string(), Value::Object(servers));
    Ok(Change::Write(render_json(&map, bom, crlf)))
}

/// What `json_uninstall` does: the change, and whether the backup goes
/// too (the file is then its backup again, byte for byte).
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct JsonRemoval {
    pub(crate) change: Change,
    pub(crate) restored_backup: bool,
}

/// Removes `container."sniff-rs"`, and `container` when that leaves it
/// empty. When the result is the content of the backup, the backup's own
/// bytes come back (so a file that `install` reformatted gets its old
/// formatting back). A file with nothing else in it is removed.
pub(crate) fn json_uninstall(
    old: Option<&[u8]>,
    backup: Option<&[u8]>,
    container: &str,
) -> std::result::Result<JsonRemoval, String> {
    let unchanged = JsonRemoval {
        change: Change::Unchanged,
        restored_backup: false,
    };
    let Some(bytes) = old else {
        return Ok(unchanged);
    };
    let JsonDoc { map, bom, crlf } = parse_json_doc(bytes)?;
    let Some(Value::Object(servers)) = map.get(container) else {
        return Ok(unchanged);
    };
    if servers.get(NAME).is_none() {
        return Ok(unchanged);
    }
    let rest = without(servers, NAME);
    let mut keep = map.clone();
    keep.insert(container.to_string(), Value::Object(rest.clone()));
    let dropped = if rest.is_empty() {
        without(&map, container)
    } else {
        keep.clone()
    };
    if let Some(b) = backup
        && let Ok(doc) = parse_json_doc(b)
    {
        let was = json_support::to_pretty_string(&Value::Object(doc.map));
        let now_keep = json_support::to_pretty_string(&Value::Object(keep));
        let now_dropped = json_support::to_pretty_string(&Value::Object(dropped.clone()));
        if was == now_keep || was == now_dropped {
            return Ok(JsonRemoval {
                change: Change::Write(b.to_vec()),
                restored_backup: true,
            });
        }
    }
    let change = if dropped.is_empty() {
        Change::Remove
    } else {
        Change::Write(render_json(&dropped, bom, crlf))
    };
    Ok(JsonRemoval {
        change,
        restored_backup: false,
    })
}

/// `--install` of our own file: written whole.
pub(crate) fn own_install(old: Option<&[u8]>, content: &str) -> Change {
    if old == Some(content.as_bytes()) {
        Change::Unchanged
    } else {
        Change::Write(content.as_bytes().to_vec())
    }
}

/// `--uninstall` of our own file: removed only while it is what we wrote.
pub(crate) fn own_uninstall(old: Option<&[u8]>, content: &str) -> Change {
    match old {
        None => Change::Unchanged,
        Some(b) if b == content.as_bytes() => Change::Remove,
        Some(_) => Change::Kept,
    }
}

// --- Marked blocks (Markdown and TOML) -------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Marker {
    Begin,
    End,
}

/// The byte offset where each line starts, and the length of the text at
/// the end: line `i` is `text[starts[i]..starts[i + 1]]`, with its line
/// end.
fn line_starts(text: &str) -> Vec<usize> {
    let mut starts = vec![0];
    for (i, b) in text.bytes().enumerate() {
        if b == b'\n' && i + 1 < text.len() {
            starts.push(i + 1);
        }
    }
    if text.is_empty() {
        return vec![0];
    }
    starts.push(text.len());
    starts
}

/// Line `i` without its line end.
fn line_text<'a>(text: &'a str, starts: &[usize], i: usize) -> &'a str {
    let line = &text[starts[i]..starts[i + 1]];
    let line = line.strip_suffix('\n').unwrap_or(line);
    line.strip_suffix('\r').unwrap_or(line)
}

/// The one block: the line of the begin marker and the line of the end
/// marker. Any other count, or an end before the begin, is refused.
fn find_block(markers: &[(usize, Marker)]) -> std::result::Result<Option<(usize, usize)>, String> {
    let begins: Vec<usize> = markers
        .iter()
        .filter(|(_, m)| *m == Marker::Begin)
        .map(|(l, _)| *l)
        .collect();
    let ends: Vec<usize> = markers
        .iter()
        .filter(|(_, m)| *m == Marker::End)
        .map(|(l, _)| *l)
        .collect();
    match (begins.as_slice(), ends.as_slice()) {
        ([], []) => Ok(None),
        ([b], [e]) if b < e => Ok(Some((*b, *e))),
        _ => {
            let mut lines: Vec<String> = markers
                .iter()
                .take(10)
                .map(|(l, _)| (l + 1).to_string())
                .collect();
            if markers.len() > 10 {
                lines.push("...".to_string());
            }
            Err(format!(
                "it has {} begin and {} end markers of sniff-rs (lines {}); fix them by hand",
                begins.len(),
                ends.len(),
                lines.join(", ")
            ))
        }
    }
}

/// Replaces the block, or appends it after a blank line. An appended
/// block's lines end with CRLF when the file has one; a replaced block
/// keeps the line end of its begin marker, so a second run finds the same
/// bytes.
fn block_install(
    text: &str,
    markers: &[(usize, Marker)],
    ours: &[String],
    append_refusal: Option<&str>,
) -> std::result::Result<Change, String> {
    let starts = line_starts(text);
    let mut out = String::with_capacity(text.len() + 4096);
    match find_block(markers)? {
        Some((b, e)) => {
            let (start, end) = (starts[b], starts[e + 1]);
            let eol = if text[start..starts[b + 1]].ends_with("\r\n") {
                "\r\n"
            } else {
                "\n"
            };
            let old_block = &text[start..end];
            let mut new_block = ours.join(eol);
            if old_block.ends_with('\n') {
                new_block.push_str(eol);
            }
            if old_block == new_block {
                return Ok(Change::Unchanged);
            }
            out.push_str(&text[..start]);
            out.push_str(&new_block);
            out.push_str(&text[end..]);
        }
        None => {
            if let Some(reason) = append_refusal {
                return Err(reason.to_string());
            }
            let eol = if text.contains("\r\n") { "\r\n" } else { "\n" };
            if !text.is_empty() {
                out.push_str(text);
                if !text.ends_with('\n') {
                    out.push_str(eol);
                }
                out.push_str(eol);
            }
            out.push_str(&ours.join(eol));
            out.push_str(eol);
        }
    }
    Ok(Change::Write(out.into_bytes()))
}

/// Removes the block and the blank line before it. A file that holds
/// nothing else is removed.
fn block_uninstall(text: &str, markers: &[(usize, Marker)]) -> std::result::Result<Change, String> {
    let Some((b, e)) = find_block(markers)? else {
        return Ok(Change::Unchanged);
    };
    let starts = line_starts(text);
    let mut start = starts[b];
    let end = starts[e + 1];
    if b > 0 && line_text(text, &starts, b - 1).is_empty() {
        start = starts[b - 1];
    }
    let mut out = String::with_capacity(text.len());
    out.push_str(&text[..start]);
    out.push_str(&text[end..]);
    if out.is_empty() {
        Ok(Change::Remove)
    } else {
        Ok(Change::Write(out.into_bytes()))
    }
}

fn utf8(bytes: &[u8]) -> std::result::Result<&str, String> {
    std::str::from_utf8(bytes).map_err(|_| "it is not UTF-8 text".to_string())
}

/// The marker lines of a Markdown text, outside fenced code blocks, and
/// whether the text ends inside a fence that is not closed. A marker line
/// has at most three spaces before the marker and nothing after it.
fn md_markers(text: &str) -> (Vec<(usize, Marker)>, bool) {
    let starts = line_starts(text);
    let mut out = Vec::new();
    let mut fence: Option<(u8, usize)> = None;
    for i in 0..starts.len() - 1 {
        let line = line_text(text, &starts, i);
        let line = if i == 0 {
            line.strip_prefix('\u{feff}').unwrap_or(line)
        } else {
            line
        };
        let indent = line.len() - line.trim_start_matches(' ').len();
        let rest = &line[indent..];
        if indent <= 3 {
            let ch = rest.bytes().next().unwrap_or(0);
            let run = rest.bytes().take_while(|&b| b == ch).count();
            match fence {
                None if (ch == b'`' || ch == b'~') && run >= 3 => {
                    // A backtick fence's info string has no backtick.
                    if ch == b'~' || !rest[run..].contains('`') {
                        fence = Some((ch, run));
                        continue;
                    }
                }
                Some((c, n)) if ch == c && run >= n && rest[run..].trim().is_empty() => {
                    fence = None;
                    continue;
                }
                _ => {}
            }
        }
        if fence.is_some() || indent > 3 {
            continue;
        }
        match rest.trim_end() {
            MD_BEGIN => out.push((i, Marker::Begin)),
            MD_END => out.push((i, Marker::End)),
            _ => {}
        }
    }
    (out, fence.is_some())
}

/// Writes our block into a Markdown file (created when missing).
pub(crate) fn md_install(old: Option<&[u8]>) -> std::result::Result<Change, String> {
    let text = match old {
        None => "",
        Some(b) => utf8(b)?,
    };
    let (markers, open_fence) = md_markers(text);
    let refusal = open_fence.then_some(
        "it ends inside a code fence that is not closed, so a block at its end would be code; close the fence first",
    );
    block_install(text, &markers, &md_block_lines(), refusal)
}

pub(crate) fn md_uninstall(old: Option<&[u8]>) -> std::result::Result<Change, String> {
    let Some(b) = old else {
        return Ok(Change::Unchanged);
    };
    let text = utf8(b)?;
    let (markers, _) = md_markers(text);
    block_uninstall(text, &markers)
}

// --- TOML ------------------------------------------------------------------

/// A value, as far as the checks need it.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TomlVal {
    Str(String),
    Array(Vec<TomlVal>),
    Table,
    Other,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum TomlStmtKind {
    /// `[a.b]`
    Table(Vec<String>),
    /// `[[a.b]]`
    ArrayTable(Vec<String>),
    /// `key = value`, with the full path (the table's path, then the key).
    Pair(Vec<String>, TomlVal),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct TomlStmt {
    /// The line where the statement starts.
    pub(crate) line: usize,
    pub(crate) kind: TomlStmtKind,
}

/// What a scan of a TOML text finds: the statements, and the marker lines
/// (comment lines of their own, outside every string and array).
#[derive(Debug, Default)]
pub(crate) struct TomlScan {
    pub(crate) statements: Vec<TomlStmt>,
    pub(crate) markers: Vec<(usize, Marker)>,
}

/// Deeper arrays and inline tables than this are refused (the JSON parser
/// has the same limit).
const TOML_MAX_DEPTH: usize = 128;

/// A scanner for the structure of TOML 1.1: tables, keys, and values as
/// far as their ends. It does not check numbers or dates. Every error
/// names its line.
struct TomlScanner<'a> {
    s: &'a str,
    b: &'a [u8],
    pos: usize,
    line: usize,
    depth: usize,
}

impl<'a> TomlScanner<'a> {
    fn peek(&self) -> Option<u8> {
        self.b.get(self.pos).copied()
    }

    fn at(&self, s: &str) -> bool {
        self.b[self.pos..].starts_with(s.as_bytes())
    }

    fn err<T>(&self, what: &str) -> std::result::Result<T, String> {
        Err(format!("{what} at line {}", self.line + 1))
    }

    fn bump(&mut self) {
        if self.peek() == Some(b'\n') {
            self.line += 1;
        }
        self.pos += 1;
    }

    fn spaces(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t')) {
            self.pos += 1;
        }
    }

    /// From `#` to the end of the line (not the line end).
    fn comment(&mut self) -> &'a str {
        let start = self.pos;
        while let Some(c) = self.peek() {
            if c == b'\n' || (c == b'\r' && self.b.get(self.pos + 1) == Some(&b'\n')) {
                break;
            }
            self.pos += 1;
        }
        &self.s[start..self.pos]
    }

    /// A line end: `\n` or `\r\n`.
    fn newline(&mut self) -> bool {
        if self.at("\r\n") {
            self.pos += 2;
            self.line += 1;
            true
        } else if self.peek() == Some(b'\n') {
            self.pos += 1;
            self.line += 1;
            true
        } else {
            false
        }
    }

    /// Spaces, then a comment, then a line end or the end of the text.
    fn end_of_line(&mut self) -> std::result::Result<(), String> {
        self.spaces();
        if self.peek() == Some(b'#') {
            self.comment();
        }
        if self.pos == self.b.len() || self.newline() {
            Ok(())
        } else {
            self.err("expected the end of the line")
        }
    }

    /// Spaces, line ends and comments, inside an array or an inline table.
    fn blank(&mut self) {
        loop {
            self.spaces();
            if self.peek() == Some(b'#') {
                self.comment();
            }
            if !self.newline() {
                return;
            }
        }
    }

    fn simple_key(&mut self) -> std::result::Result<String, String> {
        match self.peek() {
            Some(b'"') => {
                if self.at("\"\"\"") {
                    return self.err("a multi-line string cannot be a key");
                }
                self.pos += 1;
                self.basic_string()
            }
            Some(b'\'') => {
                if self.at("'''") {
                    return self.err("a multi-line string cannot be a key");
                }
                self.pos += 1;
                self.literal_string()
            }
            _ => {
                let start = self.pos;
                while matches!(
                    self.peek(),
                    Some(b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'_' | b'-')
                ) {
                    self.pos += 1;
                }
                if self.pos == start {
                    return self.err("expected a key");
                }
                Ok(self.s[start..self.pos].to_string())
            }
        }
    }

    fn key(&mut self) -> std::result::Result<Vec<String>, String> {
        let mut path = vec![self.simple_key()?];
        loop {
            self.spaces();
            if self.peek() != Some(b'.') {
                return Ok(path);
            }
            self.pos += 1;
            self.spaces();
            path.push(self.simple_key()?);
        }
    }

    /// `\xHH`, `\uXXXX` or `\UXXXXXXXX` after the backslash and the letter.
    fn hex_escape(&mut self, digits: usize) -> std::result::Result<char, String> {
        let Some(hex) = self.s.get(self.pos..self.pos + digits) else {
            return self.err("a cut escape");
        };
        let Ok(n) = u32::from_str_radix(hex, 16) else {
            return self.err("an escape that is not hexadecimal");
        };
        self.pos += digits;
        char::from_u32(n).map_or_else(|| self.err("an escape that is no character"), Ok)
    }

    /// The escape after a backslash in a basic string.
    fn escape(&mut self, out: &mut String) -> std::result::Result<(), String> {
        let Some(c) = self.peek() else {
            return self.err("a cut escape");
        };
        self.pos += 1;
        match c {
            b'b' => out.push('\u{8}'),
            b't' => out.push('\t'),
            b'n' => out.push('\n'),
            b'f' => out.push('\u{c}'),
            b'r' => out.push('\r'),
            b'e' => out.push('\u{1b}'),
            b'"' => out.push('"'),
            b'\\' => out.push('\\'),
            b'x' => out.push(self.hex_escape(2)?),
            b'u' => out.push(self.hex_escape(4)?),
            b'U' => out.push(self.hex_escape(8)?),
            _ => return self.err("an unknown escape"),
        }
        Ok(())
    }

    /// The rest of a basic string, after its opening quote.
    fn basic_string(&mut self) -> std::result::Result<String, String> {
        let mut out = String::new();
        loop {
            let start = self.pos;
            while let Some(c) = self.peek() {
                if c == b'"' || c == b'\\' || c == b'\n' || c == b'\r' {
                    break;
                }
                self.pos += 1;
            }
            out.push_str(&self.s[start..self.pos]);
            match self.peek() {
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.pos += 1;
                    self.escape(&mut out)?;
                }
                _ => return self.err("a string that does not end on its line"),
            }
        }
    }

    fn literal_string(&mut self) -> std::result::Result<String, String> {
        let start = self.pos;
        while let Some(c) = self.peek() {
            match c {
                b'\'' => {
                    let s = self.s[start..self.pos].to_string();
                    self.pos += 1;
                    return Ok(s);
                }
                b'\n' | b'\r' => break,
                _ => self.pos += 1,
            }
        }
        self.err("a string that does not end on its line")
    }

    /// The closing delimiter of a multi-line string at `pos`: a run of
    /// three to five quotes (up to two belong to the string). A shorter run
    /// is content, and the result is `false`.
    fn ml_close(&mut self, quote: u8, out: &mut String) -> std::result::Result<bool, String> {
        let run = self.b[self.pos..]
            .iter()
            .take_while(|&&c| c == quote)
            .count();
        if run < 3 {
            for _ in 0..run {
                out.push(quote as char);
            }
            self.pos += run;
            return Ok(false);
        }
        if run > 5 {
            return self.err("too many quotes at the end of a multi-line string");
        }
        for _ in 0..run - 3 {
            out.push(quote as char);
        }
        self.pos += run;
        Ok(true)
    }

    /// The rest of a multi-line string, after its three opening quotes.
    fn ml_string(&mut self, quote: u8) -> std::result::Result<String, String> {
        let mut out = String::new();
        // A line end right after the opening quotes is not content.
        self.newline();
        loop {
            let start = self.pos;
            while let Some(c) = self.peek() {
                if c == quote || (quote == b'"' && c == b'\\') {
                    break;
                }
                self.bump();
            }
            out.push_str(&self.s[start..self.pos]);
            match self.peek() {
                None => return self.err("a multi-line string that does not end"),
                Some(b'\\') => {
                    self.pos += 1;
                    // A backslash at the end of a line joins the lines.
                    let save = (self.pos, self.line);
                    self.spaces();
                    if self.newline() {
                        loop {
                            self.spaces();
                            if !self.newline() {
                                break;
                            }
                        }
                    } else {
                        (self.pos, self.line) = save;
                        self.escape(&mut out)?;
                    }
                }
                Some(_) => {
                    if self.ml_close(quote, &mut out)? {
                        return Ok(out);
                    }
                }
            }
        }
    }

    fn value(&mut self) -> std::result::Result<TomlVal, String> {
        match self.peek() {
            Some(b'"') => {
                if self.at("\"\"\"") {
                    self.pos += 3;
                    self.ml_string(b'"').map(TomlVal::Str)
                } else {
                    self.pos += 1;
                    self.basic_string().map(TomlVal::Str)
                }
            }
            Some(b'\'') => {
                if self.at("'''") {
                    self.pos += 3;
                    self.ml_string(b'\'').map(TomlVal::Str)
                } else {
                    self.pos += 1;
                    self.literal_string().map(TomlVal::Str)
                }
            }
            Some(b'[') => {
                self.pos += 1;
                self.enter()?;
                let mut items = Vec::new();
                loop {
                    self.blank();
                    if self.peek() == Some(b']') {
                        self.pos += 1;
                        break;
                    }
                    items.push(self.value()?);
                    self.blank();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b']') => {
                            self.pos += 1;
                            break;
                        }
                        _ => return self.err("expected , or ] in an array"),
                    }
                }
                self.depth -= 1;
                Ok(TomlVal::Array(items))
            }
            Some(b'{') => {
                self.pos += 1;
                self.enter()?;
                loop {
                    self.blank();
                    if self.peek() == Some(b'}') {
                        self.pos += 1;
                        break;
                    }
                    self.key()?;
                    self.spaces();
                    if self.peek() != Some(b'=') {
                        return self.err("expected = in an inline table");
                    }
                    self.pos += 1;
                    self.spaces();
                    self.value()?;
                    self.blank();
                    match self.peek() {
                        Some(b',') => self.pos += 1,
                        Some(b'}') => {
                            self.pos += 1;
                            break;
                        }
                        _ => return self.err("expected , or } in an inline table"),
                    }
                }
                self.depth -= 1;
                Ok(TomlVal::Table)
            }
            _ => {
                // A number, a boolean or a date: up to the end of the value.
                let start = self.pos;
                while let Some(c) = self.peek() {
                    if matches!(c, b'\n' | b'\r' | b'#' | b',' | b']' | b'}') {
                        break;
                    }
                    self.pos += 1;
                }
                while self.pos > start && matches!(self.b[self.pos - 1], b' ' | b'\t') {
                    self.pos -= 1;
                }
                if self.pos == start {
                    return self.err("a value is missing");
                }
                Ok(TomlVal::Other)
            }
        }
    }

    fn enter(&mut self) -> std::result::Result<(), String> {
        self.depth += 1;
        if self.depth > TOML_MAX_DEPTH {
            return self.err("arrays or inline tables nested too deep");
        }
        Ok(())
    }

    fn scan(mut self) -> std::result::Result<TomlScan, String> {
        let mut out = TomlScan::default();
        let mut table: Vec<String> = Vec::new();
        if self.at("\u{feff}") {
            self.pos += 3;
        }
        loop {
            self.spaces();
            if self.newline() {
                continue;
            }
            let line = self.line;
            match self.peek() {
                None => return Ok(out),
                Some(b'#') => {
                    match self.comment().trim_end() {
                        TOML_BEGIN => out.markers.push((line, Marker::Begin)),
                        TOML_END => out.markers.push((line, Marker::End)),
                        _ => {}
                    }
                    self.end_of_line()?;
                }
                Some(b'[') => {
                    let array = self.at("[[");
                    self.pos += if array { 2 } else { 1 };
                    self.spaces();
                    let path = self.key()?;
                    self.spaces();
                    let close = if array { "]]" } else { "]" };
                    if !self.at(close) {
                        return self.err("a table header that does not close");
                    }
                    self.pos += close.len();
                    self.end_of_line()?;
                    table = path.clone();
                    let kind = if array {
                        TomlStmtKind::ArrayTable(path)
                    } else {
                        TomlStmtKind::Table(path)
                    };
                    out.statements.push(TomlStmt { line, kind });
                }
                Some(_) => {
                    let key = self.key()?;
                    self.spaces();
                    if self.peek() != Some(b'=') {
                        return self.err("expected = after a key");
                    }
                    self.pos += 1;
                    self.spaces();
                    let value = self.value()?;
                    self.end_of_line()?;
                    let mut path = table.clone();
                    path.extend(key);
                    out.statements.push(TomlStmt {
                        line,
                        kind: TomlStmtKind::Pair(path, value),
                    });
                }
            }
        }
    }
}

pub(crate) fn toml_scan(text: &str) -> std::result::Result<TomlScan, String> {
    TomlScanner {
        s: text,
        b: text.as_bytes(),
        pos: 0,
        line: 0,
        depth: 0,
    }
    .scan()
}

/// The first statement outside our block that defines our server, or
/// that makes `mcp_servers` something a `[mcp_servers.sniff-rs]` table
/// cannot go into.
fn toml_conflict(scan: &TomlScan, block: Option<(usize, usize)>) -> Option<String> {
    let ours = ["mcp_servers", NAME];
    let inside = |line: usize| block.is_some_and(|(b, e)| line > b && line < e);
    for st in &scan.statements {
        if inside(st.line) {
            continue;
        }
        let n = st.line + 1;
        let found = match &st.kind {
            TomlStmtKind::Table(p) | TomlStmtKind::ArrayTable(p) | TomlStmtKind::Pair(p, _)
                if p.len() >= 2 && p[..2] == ours =>
            {
                format!(
                    "line {n} already defines [mcp_servers.sniff-rs] outside the sniff-rs block"
                )
            }
            TomlStmtKind::Pair(p, _) if p.len() == 1 && p[0] == "mcp_servers" => format!(
                "line {n} sets mcp_servers to a value, so a [mcp_servers.sniff-rs] table cannot be added"
            ),
            TomlStmtKind::ArrayTable(p) if p.len() == 1 && p[0] == "mcp_servers" => format!(
                "line {n} makes mcp_servers an array of tables, so a [mcp_servers.sniff-rs] table cannot be added"
            ),
            _ => continue,
        };
        return Some(found);
    }
    None
}

/// Whether the statements of our block define the server so that it runs
/// `sniff-rs mcp`: the table header first, then its keys only.
fn toml_block_is_current(scan: &TomlScan, (b, e): (usize, usize)) -> bool {
    let inner: Vec<&TomlStmt> = scan
        .statements
        .iter()
        .filter(|s| s.line > b && s.line < e)
        .collect();
    let Some((first, rest)) = inner.split_first() else {
        return false;
    };
    let ours = vec!["mcp_servers".to_string(), NAME.to_string()];
    if first.kind != TomlStmtKind::Table(ours.clone()) {
        return false;
    }
    let mut command = false;
    let mut args = false;
    for st in rest {
        let TomlStmtKind::Pair(p, v) = &st.kind else {
            return false;
        };
        if p.len() != 3 || p[..2] != ours[..] {
            return false;
        }
        match (p[2].as_str(), v) {
            ("command", TomlVal::Str(c)) => command = runs_sniff_rs(c),
            ("args", TomlVal::Array(a)) => {
                args = a.first() == Some(&TomlVal::Str("mcp".to_string()));
            }
            _ => {}
        }
    }
    command && args
}

/// Writes our `[mcp_servers.sniff-rs]` block into a Codex `config.toml`.
pub(crate) fn toml_install(old: Option<&[u8]>) -> std::result::Result<Change, String> {
    let text = match old {
        None => "",
        Some(b) => utf8(b)?,
    };
    let scan = toml_scan(text).map_err(|e| format!("it does not read as TOML ({e})"))?;
    let block = find_block(&scan.markers)?;
    if let Some(reason) = toml_conflict(&scan, block) {
        return Err(reason);
    }
    if let Some(b) = block
        && toml_block_is_current(&scan, b)
    {
        return Ok(Change::Unchanged);
    }
    block_install(text, &scan.markers, &toml_block_lines(), None)
}

pub(crate) fn toml_uninstall(old: Option<&[u8]>) -> std::result::Result<Change, String> {
    let Some(b) = old else {
        return Ok(Change::Unchanged);
    };
    let text = utf8(b)?;
    let scan = toml_scan(text).map_err(|e| format!("it does not read as TOML ({e})"))?;
    block_uninstall(text, &scan.markers)
}

// ---------------------------------------------------------------------------
// Where the files are
// ---------------------------------------------------------------------------

/// A non-empty environment variable, as a path.
fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

/// The home directory: `HOME`, or `USERPROFILE` on Windows.
fn home_dir() -> Result<PathBuf> {
    #[cfg(windows)]
    let home = env_path("USERPROFILE").or_else(|| env_path("HOME"));
    #[cfg(not(windows))]
    let home = env_path("HOME");
    home.ok_or_else(|| {
        anyhow!("cannot find the home directory: HOME (USERPROFILE on Windows) is not set")
    })
}

/// The configuration places of each assistant, after the variables that
/// its documentation names.
struct Places {
    home: PathBuf,
    /// `CLAUDE_CONFIG_DIR`, else `~/.claude`.
    claude_dir: PathBuf,
    /// `$CLAUDE_CONFIG_DIR/.claude.json`, else `~/.claude.json`.
    claude_json: PathBuf,
    cursor_dir: PathBuf,
    /// `CODEX_HOME`, else `~/.codex`.
    codex_dir: PathBuf,
    /// `$GEMINI_CLI_HOME/.gemini`, else `~/.gemini`.
    gemini_dir: PathBuf,
    /// The Devin configuration directory that the Windsurf documentation
    /// names: `$XDG_CONFIG_HOME/devin` or `~/.config/devin`; on Windows
    /// `%APPDATA%\devin`.
    windsurf_dir: PathBuf,
}

impl Places {
    fn from_env() -> Result<Places> {
        let home = home_dir()?;
        let claude_config = env_path("CLAUDE_CONFIG_DIR");
        let claude_dir = claude_config
            .clone()
            .unwrap_or_else(|| home.join(".claude"));
        let claude_json = claude_config
            .unwrap_or_else(|| home.clone())
            .join(".claude.json");
        let codex_dir = env_path("CODEX_HOME").unwrap_or_else(|| home.join(".codex"));
        let gemini_dir = env_path("GEMINI_CLI_HOME")
            .unwrap_or_else(|| home.clone())
            .join(".gemini");
        #[cfg(windows)]
        let config_home =
            env_path("APPDATA").unwrap_or_else(|| home.join("AppData").join("Roaming"));
        #[cfg(not(windows))]
        let config_home = env_path("XDG_CONFIG_HOME")
            .filter(|p| p.is_absolute())
            .unwrap_or_else(|| home.join(".config"));
        Ok(Places {
            cursor_dir: home.join(".cursor"),
            windsurf_dir: config_home.join("devin"),
            home,
            claude_dir,
            claude_json,
            codex_dir,
            gemini_dir,
        })
    }

    /// `~/rest` for a path under the home directory, else the path.
    fn show(&self, path: &Path) -> String {
        match path.strip_prefix(&self.home) {
            Ok(rest) => {
                let parts: Vec<String> = rest
                    .components()
                    .map(|c| c.as_os_str().to_string_lossy().into_owned())
                    .collect();
                format!("~/{}", parts.join("/"))
            }
            Err(_) => path.display().to_string(),
        }
    }
}

/// How one file is edited.
enum Kind {
    Json {
        container: &'static str,
        entry: Value,
    },
    Markdown,
    Toml,
    Own(String),
}

/// One file to edit.
struct Target {
    path: PathBuf,
    /// The path as the output line shows it.
    shown: String,
    /// Directories up to here (not included) that a removal leaves empty
    /// are removed too.
    base: PathBuf,
    kind: Kind,
}

/// One thing a command does.
enum Step {
    File(Target),
    /// The Claude Code user-scope server, through the `claude` program.
    ClaudeServer {
        claude_json: PathBuf,
    },
    /// Nothing to write; the line says why or what to do.
    Note {
        target: String,
        note: String,
    },
}

/// `rel` under `dir`, with `/` in `rel` for each separator.
fn join(dir: &Path, rel: &str) -> PathBuf {
    let mut p = dir.to_path_buf();
    for part in rel.split('/') {
        p.push(part);
    }
    p
}

fn init_steps(dir: &Path, shown_dir: Option<&str>, assistants: &[Assistant]) -> Vec<Step> {
    let file = |rel: &str, kind: Kind| {
        Step::File(Target {
            path: join(dir, rel),
            shown: match shown_dir {
                None => rel.to_string(),
                Some(d) => join(Path::new(d), rel).display().to_string(),
            },
            base: dir.to_path_buf(),
            kind,
        })
    };
    let json = |container, with_type| Kind::Json {
        container,
        entry: server_entry(with_type),
    };
    let mut steps = Vec::new();
    for &a in assistants {
        match a {
            Assistant::Claude => {
                steps.push(file(".mcp.json", json("mcpServers", false)));
                steps.push(file(
                    ".claude/skills/sniff-rs/SKILL.md",
                    Kind::Own(skill_md()),
                ));
            }
            Assistant::Cursor => {
                steps.push(file(".cursor/mcp.json", json("mcpServers", true)));
                steps.push(file(".cursor/rules/sniff-rs.mdc", Kind::Own(cursor_rule())));
            }
            Assistant::Codex => steps.push(file("AGENTS.md", Kind::Markdown)),
            Assistant::Gemini => {
                steps.push(file(".gemini/settings.json", json("mcpServers", false)));
                steps.push(file("GEMINI.md", Kind::Markdown));
            }
            Assistant::Vscode => {
                steps.push(file(".vscode/mcp.json", json("servers", true)));
                steps.push(file(".github/copilot-instructions.md", Kind::Markdown));
            }
            Assistant::Windsurf => steps.push(Step::Note {
                target: "windsurf".to_string(),
                note: "no project file; `sniff-rs agent install` registers the server for the user"
                    .to_string(),
            }),
        }
    }
    steps
}

/// The `code --add-mcp` argument for VS Code's user configuration.
fn vscode_add_mcp() -> String {
    let mut m = Map::new();
    m.insert("name".to_string(), Value::from(NAME));
    if let Value::Object(entry) = server_entry(true) {
        for (k, v) in entry.iter() {
            m.insert(k.clone(), v.clone());
        }
    }
    let mut s = String::new();
    json_support::write_compact_object(&mut s, &m);
    s
}

fn install_steps(places: &Places, assistants: &[Assistant], uninstall: bool) -> Vec<Step> {
    let mut steps = Vec::new();
    for &a in assistants {
        let (dir, files): (&Path, Vec<(PathBuf, Kind)>) = match a {
            Assistant::Claude => (
                &places.claude_dir,
                vec![(
                    join(&places.claude_dir, "skills/sniff-rs/SKILL.md"),
                    Kind::Own(skill_md()),
                )],
            ),
            Assistant::Cursor => (
                &places.cursor_dir,
                vec![(
                    places.cursor_dir.join("mcp.json"),
                    Kind::Json {
                        container: "mcpServers",
                        entry: server_entry(true),
                    },
                )],
            ),
            Assistant::Codex => (
                &places.codex_dir,
                vec![(places.codex_dir.join("config.toml"), Kind::Toml)],
            ),
            Assistant::Gemini => (
                &places.gemini_dir,
                vec![(
                    places.gemini_dir.join("settings.json"),
                    Kind::Json {
                        container: "mcpServers",
                        entry: server_entry(false),
                    },
                )],
            ),
            Assistant::Vscode => {
                let note = if uninstall {
                    "VS Code keeps user servers in the mcp.json of a profile; open it with the command MCP: Open User Configuration, and remove sniff-rs there".to_string()
                } else {
                    format!(
                        "its place depends on the OS and the VS Code profile; run: code --add-mcp '{}'",
                        vscode_add_mcp()
                    )
                };
                steps.push(Step::Note {
                    target: "vscode user mcp.json".to_string(),
                    note,
                });
                continue;
            }
            Assistant::Windsurf => (
                &places.windsurf_dir,
                vec![(
                    places.windsurf_dir.join("mcp_config.json"),
                    Kind::Json {
                        container: "mcpServers",
                        entry: server_entry(false),
                    },
                )],
            ),
        };
        let installed = dir.is_dir();
        let missing = format!(
            "{} is not installed: {} does not exist",
            a.name(),
            places.show(dir)
        );
        for (path, kind) in files {
            let shown = places.show(&path);
            if installed {
                steps.push(Step::File(Target {
                    path,
                    shown,
                    base: dir.to_path_buf(),
                    kind,
                }));
            } else {
                steps.push(Step::Note {
                    target: shown,
                    note: missing.clone(),
                });
            }
        }
        if a == Assistant::Claude {
            if installed {
                steps.push(Step::ClaudeServer {
                    claude_json: places.claude_json.clone(),
                });
            } else {
                steps.push(Step::Note {
                    target: CLAUDE_SERVER.to_string(),
                    note: missing.clone(),
                });
            }
        }
    }
    steps
}

// ---------------------------------------------------------------------------
// Applying the steps
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Status {
    Created,
    Updated,
    Unchanged,
    Removed,
    Kept,
    Skipped,
}

impl Status {
    fn word(self) -> &'static str {
        match self {
            Status::Created => "created",
            Status::Updated => "updated",
            Status::Unchanged => "unchanged",
            Status::Removed => "removed",
            Status::Kept => "kept",
            Status::Skipped => "skipped",
        }
    }
}

/// One output line. `failed` marks a file left alone because of a problem
/// (the exit status is then 1).
struct Line {
    status: Status,
    target: String,
    note: Option<String>,
    failed: bool,
}

impl Line {
    fn new(status: Status, target: &str) -> Line {
        Line {
            status,
            target: target.to_string(),
            note: None,
            failed: false,
        }
    }

    fn note(mut self, note: impl Into<String>) -> Line {
        self.note = Some(note.into());
        self
    }

    fn refused(target: &str, reason: impl Into<String>) -> Line {
        Line {
            failed: true,
            ..Line::new(Status::Skipped, target).note(reason)
        }
    }

    fn text(&self) -> String {
        let mut s = format!("{:<9} {}", self.status.word(), self.target);
        if let Some(n) = &self.note {
            s.push_str(&format!(" ({n})"));
        }
        s
    }
}

struct Ctx {
    dry_run: bool,
    uninstall: bool,
    /// `init`: symbolic links are refused under the project.
    no_symlinks: bool,
}

const CLAUDE_SERVER: &str = "claude user-scope MCP server sniff-rs";

/// The backup of `path`: `<path>.sniff-rs-backup`.
fn backup_of(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".sniff-rs-backup");
    path.with_file_name(name)
}

/// The file name of a backup, for an output line.
fn backup_name(backup: &Path) -> String {
    backup
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// Refuses a symbolic link at `path` or at any directory between `base`
/// and it. A missing part is fine: it is created later.
fn check_no_symlinks(base: &Path, path: &Path) -> std::result::Result<(), String> {
    let Ok(rel) = path.strip_prefix(base) else {
        return Err("it is outside the project".to_string());
    };
    let mut p = base.to_path_buf();
    for c in rel.components() {
        p.push(c);
        match fs::symlink_metadata(&p) {
            Ok(m) if m.file_type().is_symlink() => {
                return Err(format!(
                    "{} is a symbolic link, and init does not follow links",
                    p.display()
                ));
            }
            Ok(_) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(format!("cannot read {}: {e}", p.display())),
        }
    }
    Ok(())
}

/// The file to read and write: `path`, or for `install` the file that a
/// symbolic link at `path` points to (so the link stays a link).
fn resolve(ctx: &Ctx, t: &Target) -> std::result::Result<PathBuf, String> {
    if ctx.no_symlinks {
        check_no_symlinks(&t.base, &t.path)?;
        check_no_symlinks(&t.base, &backup_of(&t.path))?;
        return Ok(t.path.clone());
    }
    match fs::symlink_metadata(&t.path) {
        Ok(m) if m.file_type().is_symlink() => fs::canonicalize(&t.path)
            .map_err(|e| format!("it is a symbolic link that leads nowhere ({e})")),
        _ => Ok(t.path.clone()),
    }
}

/// The bytes of `path`, `None` when it does not exist.
fn read_existing(path: &Path) -> std::result::Result<Option<Vec<u8>>, String> {
    match fs::metadata(path) {
        Ok(m) if !m.is_file() => return Err("it is not a regular file".to_string()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("cannot read it: {e}")),
        Ok(_) => {}
    }
    fs::read(path)
        .map(Some)
        .map_err(|e| format!("cannot read it: {e}"))
}

/// Writes `bytes` to `path` through a new file in the same directory and
/// a rename, so a reader never sees half a file. The new file gets the
/// permissions of the old one.
fn write_file(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let dir = path.parent().unwrap_or(Path::new("."));
    fs::create_dir_all(dir)?;
    let mut name = std::ffi::OsString::from(".");
    name.push(path.file_name().unwrap_or_default());
    name.push(format!(".sniff-rs-tmp{}", std::process::id()));
    let tmp = dir.join(name);
    let _ = fs::remove_file(&tmp);
    let written = write_and_rename(&tmp, path, bytes);
    if written.is_err() {
        let _ = fs::remove_file(&tmp);
    }
    written
}

fn write_and_rename(tmp: &Path, path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let mut f = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(tmp)?;
    f.write_all(bytes)?;
    f.sync_all()?;
    drop(f);
    if let Ok(m) = fs::metadata(path) {
        fs::set_permissions(tmp, m.permissions())?;
    }
    fs::rename(tmp, path)
}

/// Removes the directories above `path` that are empty now, up to `base`.
fn remove_empty_parents(path: &Path, base: &Path) {
    let mut dir = path.parent();
    while let Some(d) = dir {
        if d == base || !d.starts_with(base) || fs::remove_dir(d).is_err() {
            break;
        }
        dir = d.parent();
    }
}

fn apply_file(ctx: &Ctx, t: &Target) -> Vec<Line> {
    let shown = t.shown.as_str();
    let path = match resolve(ctx, t) {
        Ok(p) => p,
        Err(reason) => return vec![Line::refused(shown, reason)],
    };
    let old = match read_existing(&path) {
        Ok(o) => o,
        Err(reason) => return vec![Line::refused(shown, reason)],
    };
    let backup = backup_of(&path);
    let mut restored_backup = false;
    let edit = match (&t.kind, ctx.uninstall) {
        (Kind::Json { container, entry }, false) => json_install(old.as_deref(), container, entry)
            .map_err(|r| {
                let mut s = String::new();
                json_support::write_compact_object(
                    &mut s,
                    &[(NAME.to_string(), entry.clone())].into_iter().collect(),
                );
                format!(
                    "{r}; add {} under \"{container}\" by hand",
                    &s[1..s.len() - 1]
                )
            }),
        (Kind::Json { container, .. }, true) => {
            let backup_bytes = match fs::symlink_metadata(&backup) {
                Ok(m) if m.is_file() => fs::read(&backup).ok(),
                _ => None,
            };
            json_uninstall(old.as_deref(), backup_bytes.as_deref(), container).map(|r| {
                restored_backup = r.restored_backup;
                r.change
            })
        }
        (Kind::Markdown, false) => md_install(old.as_deref()),
        (Kind::Markdown, true) => md_uninstall(old.as_deref()),
        (Kind::Toml, false) => toml_install(old.as_deref()),
        (Kind::Toml, true) => toml_uninstall(old.as_deref()),
        (Kind::Own(content), false) => Ok(own_install(old.as_deref(), content)),
        (Kind::Own(content), true) => Ok(own_uninstall(old.as_deref(), content)),
    };
    let change = match edit {
        Ok(c) => c,
        Err(reason) => return vec![Line::refused(shown, reason)],
    };
    let mut lines = Vec::new();
    let backup_shown = format!("{shown}.sniff-rs-backup");
    match change {
        Change::Unchanged => lines.push(Line::new(Status::Unchanged, shown)),
        Change::Kept => lines.push(Line::new(Status::Kept, shown).note("edited by you")),
        Change::Write(bytes) => {
            // A JSON file that exists is copied once before its rewrite.
            let needs_backup = matches!(t.kind, Kind::Json { .. })
                && old.is_some()
                && !restored_backup
                && fs::symlink_metadata(&backup).is_err();
            if needs_backup {
                if !ctx.dry_run
                    && let Err(e) = fs::copy(&path, &backup)
                {
                    lines.push(Line::refused(
                        shown,
                        format!("cannot write the backup {backup_shown}: {e}"),
                    ));
                    return lines;
                }
                lines.push(Line::new(Status::Created, &backup_shown));
            }
            // Our own file that is not the current text (an edit, or the
            // text of an older version) is copied once before it is
            // replaced. An older copy is never replaced.
            let mut own_note = None;
            if matches!(t.kind, Kind::Own(_)) && old.is_some() {
                let name = backup_name(&backup);
                if fs::symlink_metadata(&backup).is_err() {
                    if !ctx.dry_run
                        && let Err(e) = fs::copy(&path, &backup)
                    {
                        lines.push(Line::refused(
                            shown,
                            format!("cannot write the backup {backup_shown}: {e}"),
                        ));
                        return lines;
                    }
                    own_note = Some(format!("old copy in {name}"));
                } else {
                    own_note = Some(format!(
                        "an older copy stays in {name}; the replaced text has no copy"
                    ));
                }
            }
            if !ctx.dry_run
                && let Err(e) = write_file(&path, &bytes)
            {
                lines.push(Line::refused(shown, format!("cannot write it: {e}")));
                return lines;
            }
            let status = if old.is_some() {
                Status::Updated
            } else {
                Status::Created
            };
            let mut line = Line::new(status, shown);
            if let Some(note) = own_note {
                line = line.note(note);
            }
            lines.push(line);
            if restored_backup {
                if !ctx.dry_run
                    && let Err(e) = fs::remove_file(&backup)
                {
                    lines.push(Line::refused(
                        &backup_shown,
                        format!("cannot remove it: {e}"),
                    ));
                    return lines;
                }
                lines.push(Line::new(Status::Removed, &backup_shown));
            }
        }
        Change::Remove => {
            // The backup of our own file stays: it holds the user's text.
            let kept_backup = matches!(t.kind, Kind::Own(_))
                && fs::symlink_metadata(&backup).is_ok_and(|m| m.is_file());
            if !ctx.dry_run {
                if let Err(e) = fs::remove_file(&path) {
                    lines.push(Line::refused(shown, format!("cannot remove it: {e}")));
                    return lines;
                }
                remove_empty_parents(&path, &t.base);
            }
            let mut line = Line::new(Status::Removed, shown);
            if kept_backup {
                line = line.note(format!("old copy kept in {}", backup_name(&backup)));
            }
            lines.push(line);
        }
    }
    lines
}

/// The `claude` program on `PATH` (only absolute directories are
/// searched, so a program in the current directory is never run).
fn find_on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        if !dir.is_absolute() {
            continue;
        }
        #[cfg(windows)]
        for ext in ["exe", "cmd", "bat"] {
            let p = dir.join(format!("{name}.{ext}"));
            if p.is_file() {
                return Some(p);
            }
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let p = dir.join(name);
            if fs::metadata(&p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0) {
                return Some(p);
            }
        }
    }
    None
}

const CLAUDE_ADD: [&str; 8] = ["mcp", "add", "--scope", "user", NAME, "--", NAME, "mcp"];
const CLAUDE_REMOVE: [&str; 5] = ["mcp", "remove", NAME, "--scope", "user"];

/// The user-scope entry of our server in Claude Code's `.claude.json`
/// (its top-level `mcpServers`). The file is only read.
fn claude_entry(claude_json: &Path) -> Option<Value> {
    let bytes = fs::read(claude_json).ok()?;
    let doc = parse_json_doc(&bytes).ok()?;
    doc.map.get("mcpServers")?.get(NAME).cloned()
}

fn apply_claude_server(ctx: &Ctx, claude_json: &Path) -> Line {
    let entry = claude_entry(claude_json);
    let (args, status): (&[&str], Status) = if ctx.uninstall {
        if entry.is_none() {
            return Line::new(Status::Unchanged, CLAUDE_SERVER);
        }
        (&CLAUDE_REMOVE, Status::Removed)
    } else {
        match entry {
            Some(e) if entry_is_current(&e, &server_entry(false)) => {
                return Line::new(Status::Unchanged, CLAUDE_SERVER);
            }
            Some(_) => {
                return Line::refused(
                    CLAUDE_SERVER,
                    format!(
                        "a user-scope server named sniff-rs runs another command; to replace it, run: claude {}, then: claude {}",
                        CLAUDE_REMOVE.join(" "),
                        CLAUDE_ADD.join(" ")
                    ),
                );
            }
            None => (&CLAUDE_ADD, Status::Created),
        }
    };
    let command = format!("claude {}", args.join(" "));
    let Some(claude) = find_on_path("claude") else {
        return Line::new(Status::Skipped, CLAUDE_SERVER)
            .note(format!("claude is not on PATH; run: {command}"));
    };
    if ctx.dry_run {
        return Line::new(status, CLAUDE_SERVER).note(command);
    }
    match Command::new(&claude)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
    {
        Ok(out) if out.status.success() => Line::new(status, CLAUDE_SERVER).note(command),
        Ok(out) => {
            let text = String::from_utf8_lossy(if out.stderr.is_empty() {
                &out.stdout
            } else {
                &out.stderr
            })
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("no message")
            .to_string();
            Line::refused(CLAUDE_SERVER, format!("{command} failed: {text}"))
        }
        Err(e) => Line::refused(CLAUDE_SERVER, format!("{command} could not start: {e}")),
    }
}

// ---------------------------------------------------------------------------
// The command line
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Action {
    Init,
    Install,
    Print,
}

struct Options {
    action: Action,
    dir: Option<String>,
    assistants: Vec<Assistant>,
    named: bool,
    dry_run: bool,
    uninstall: bool,
}

fn parse_assistants(list: &str, into: &mut Vec<Assistant>) -> Result<()> {
    for name in list.split(',') {
        let name = name.trim();
        match Assistant::parse(name) {
            Some(a) => {
                if !into.contains(&a) {
                    into.push(a);
                }
            }
            None => bail!(
                "unknown assistant {name:?} - choose from {}",
                ASSISTANTS.map(Assistant::name).join(", ")
            ),
        }
    }
    Ok(())
}

fn parse_options(raw: &[String]) -> Result<Option<Options>> {
    let Some(first) = raw.first() else {
        bail!("usage: sniff-rs agent <init|install|print> [OPTIONS] (see sniff-rs agent --help)");
    };
    let action = match first.as_str() {
        "-h" | "--help" => return Ok(None),
        "init" => Action::Init,
        "install" => Action::Install,
        "print" => Action::Print,
        other => bail!("unknown agent command {other:?} - use init, install or print"),
    };
    let mut o = Options {
        action,
        dir: None,
        assistants: Vec::new(),
        named: false,
        dry_run: false,
        uninstall: false,
    };
    let mut i = 1;
    while i < raw.len() {
        let arg = raw[i].as_str();
        if let Some(list) = arg.strip_prefix("--assistant=") {
            parse_assistants(list, &mut o.assistants)?;
            o.named = true;
            i += 1;
            continue;
        }
        match arg {
            "-h" | "--help" => return Ok(None),
            "--dry-run" if action != Action::Print => o.dry_run = true,
            "--uninstall" if action != Action::Print => o.uninstall = true,
            "--assistant" => {
                i += 1;
                let v = raw
                    .get(i)
                    .ok_or_else(|| anyhow!("--assistant requires a value"))?;
                parse_assistants(v, &mut o.assistants)?;
                o.named = true;
            }
            _ if arg.starts_with('-') && arg != "-" => {
                bail!("unrecognized flag {arg} for sniff-rs agent {first}")
            }
            _ if action == Action::Init && o.dir.is_none() => o.dir = Some(arg.to_string()),
            _ => bail!("unexpected argument {arg:?} (see sniff-rs agent --help)"),
        }
        i += 1;
    }
    if action == Action::Print && o.assistants.len() > 1 {
        bail!("sniff-rs agent print takes one assistant");
    }
    // The output follows a fixed order, whatever the order of the list.
    o.assistants.sort();
    if !o.named {
        o.assistants = ASSISTANTS.to_vec();
    }
    Ok(Some(o))
}

pub(crate) fn run_agent(raw: &[String]) -> Result<()> {
    let Some(o) = parse_options(raw)? else {
        print!("{AGENT_HELP_TEXT}");
        return Ok(());
    };
    let (steps, ctx) = match o.action {
        Action::Print => {
            let one = if o.named {
                o.assistants.first().copied()
            } else {
                None
            };
            print!("{}", printed(one));
            return Ok(());
        }
        Action::Init => {
            let dir = PathBuf::from(o.dir.as_deref().unwrap_or("."));
            if !dir.is_dir() {
                bail!("{} is not a directory", dir.display());
            }
            let shown = o.dir.as_deref().filter(|d| *d != ".");
            (
                init_steps(&dir, shown, &o.assistants),
                Ctx {
                    dry_run: o.dry_run,
                    uninstall: o.uninstall,
                    no_symlinks: true,
                },
            )
        }
        Action::Install => {
            let places = Places::from_env()?;
            (
                install_steps(&places, &o.assistants, o.uninstall),
                Ctx {
                    dry_run: o.dry_run,
                    uninstall: o.uninstall,
                    no_symlinks: false,
                },
            )
        }
    };
    let mut failed = 0;
    let stdout = std::io::stdout();
    let mut out = stdout.lock();
    for step in &steps {
        let lines = match step {
            Step::File(t) => apply_file(&ctx, t),
            Step::ClaudeServer { claude_json } => vec![apply_claude_server(&ctx, claude_json)],
            Step::Note { target, note } => vec![Line::new(Status::Skipped, target).note(note)],
        };
        for line in lines {
            failed += usize::from(line.failed);
            writeln!(out, "{}", line.text()).context("failed to write to stdout")?;
        }
    }
    out.flush().ok();
    if o.dry_run {
        eprintln!("dry run: nothing was written");
    }
    if failed > 0 {
        bail!(
            "{failed} file{} not changed because of a problem; see the lines above",
            if failed == 1 { " was" } else { "s were" }
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn s(c: &Change) -> String {
        match c {
            Change::Write(b) => String::from_utf8(b.clone()).unwrap(),
            other => format!("{other:?}"),
        }
    }

    #[test]
    fn the_instruction_text_is_short_and_has_every_part() {
        assert!(BODY.lines().count() < 60, "{}", BODY.lines().count());
        for word in [
            "report",
            "search",
            "explain",
            "neighbors",
            "path",
            "subgraph",
            "communities",
            "rank",
            "profile_file",
            "rebuild",
            "sniff-rs graph .",
            "sniff-rs search",
            "sniff-rs explain",
            "--output-format json",
            "evidence",
            "INFERRED",
            "AMBIGUOUS",
        ] {
            assert!(BODY.contains(word), "{word}");
        }
        // No fence and no marker: the block must not hide its own end.
        assert!(!BODY.contains("```") && !BODY.contains("sniff-rs:"));
        // `!` before a backtick runs a command in a Claude Code skill.
        assert!(!BODY.contains("!`"));
        assert!(skill_md().starts_with("---\nname: sniff-rs\ndescription: "));
        assert!(cursor_rule().contains("\nalwaysApply: false\n---\n"));
        let block = md_block_lines();
        assert_eq!(block.first().unwrap(), MD_BEGIN);
        assert_eq!(block[1], "## sniff-rs");
        assert_eq!(block.last().unwrap(), MD_END);
    }

    #[test]
    fn json_keeps_other_keys_in_order_and_is_idempotent() {
        let old = br#"{"z": 1, "mcpServers": {"other": {"command": "x"}}, "a": [1.5, 1e3]}"#;
        let entry = server_entry(false);
        let Change::Write(new) = json_install(Some(old), "mcpServers", &entry).unwrap() else {
            panic!()
        };
        let text = String::from_utf8(new.clone()).unwrap();
        assert_eq!(
            text,
            "{\n  \"z\": 1,\n  \"mcpServers\": {\n    \"other\": {\n      \"command\": \"x\"\n    },\n    \"sniff-rs\": {\n      \"command\": \"sniff-rs\",\n      \"args\": [\n        \"mcp\"\n      ]\n    }\n  },\n  \"a\": [\n    1.5,\n    1000.0\n  ]\n}\n"
        );
        assert_eq!(
            json_install(Some(&new), "mcpServers", &entry).unwrap(),
            Change::Unchanged
        );
        // The uninstall with the backup gives the old bytes back.
        let r = json_uninstall(Some(&new), Some(old), "mcpServers").unwrap();
        assert_eq!(r.change, Change::Write(old.to_vec()));
        assert!(r.restored_backup);
        // Without a backup, the rest in 2-space form.
        let r = json_uninstall(Some(&new), None, "mcpServers").unwrap();
        assert!(s(&r.change).contains("\"other\""));
        assert!(!s(&r.change).contains("sniff-rs"));
    }

    #[test]
    fn json_refuses_comments_and_odd_shapes_and_keeps_a_users_absolute_path() {
        let entry = server_entry(true);
        for bad in [
            &b"{\n  // a comment\n  \"servers\": {}\n}\n"[..],
            b"{\"servers\": {},}",
            b"[1, 2]",
            b"{\"servers\": []}",
            b"\xff\xfe{}",
        ] {
            assert!(json_install(Some(bad), "servers", &entry).is_err());
            assert!(
                json_uninstall(Some(bad), None, "servers").is_err() || bad == b"{\"servers\": []}"
            );
        }
        let users = br#"{"servers": {"sniff-rs": {"type": "stdio", "command": "/opt/bin/sniff-rs", "args": ["mcp", "/data"], "env": {"A": "1"}}}}"#;
        assert_eq!(
            json_install(Some(users), "servers", &entry).unwrap(),
            Change::Unchanged
        );
        // Without the type the schema needs, it is replaced in place.
        let old = br#"{"servers": {"a": {}, "sniff-rs": {"command": "sniff-rs", "args": ["mcp"]}, "b": {}}}"#;
        let new = s(&json_install(Some(old), "servers", &entry).unwrap());
        let (a, ours, b) = (
            new.find("\"a\"").unwrap(),
            new.find("\"sniff-rs\"").unwrap(),
            new.find("\"b\"").unwrap(),
        );
        assert!(a < ours && ours < b && new.contains("\"type\": \"stdio\""));
    }

    #[test]
    fn json_of_ours_only_is_removed_and_an_empty_file_is_an_empty_object() {
        let entry = server_entry(false);
        let Change::Write(new) = json_install(None, "mcpServers", &entry).unwrap() else {
            panic!()
        };
        let r = json_uninstall(Some(&new), None, "mcpServers").unwrap();
        assert_eq!(r.change, Change::Remove);
        let Change::Write(new) = json_install(Some(b"  \n"), "mcpServers", &entry).unwrap() else {
            panic!()
        };
        let r = json_uninstall(Some(&new), Some(b"  \n"), "mcpServers").unwrap();
        assert_eq!(r.change, Change::Write(b"  \n".to_vec()));
        // A BOM and CRLF line ends stay.
        let old = "\u{feff}{\r\n  \"x\": true\r\n}\r\n".as_bytes();
        let new = s(&json_install(Some(old), "mcpServers", &entry).unwrap());
        assert!(new.starts_with('\u{feff}') && !new.replace("\r\n", "").contains('\n'));
    }

    #[test]
    fn markdown_block_appends_replaces_and_comes_out_byte_for_byte() {
        for old in ["", "# Notes\n", "# Notes\r\n\r\nText\r\n", "a\n\n\n"] {
            let o = if old.is_empty() {
                None
            } else {
                Some(old.as_bytes())
            };
            let Change::Write(new) = md_install(o).unwrap() else {
                panic!()
            };
            assert_eq!(md_install(Some(&new)).unwrap(), Change::Unchanged);
            let back = md_uninstall(Some(&new)).unwrap();
            if old.is_empty() {
                assert_eq!(back, Change::Remove);
            } else {
                assert_eq!(s(&back), old);
            }
            if old.contains('\r') {
                let t = String::from_utf8(new).unwrap();
                assert_eq!(t.matches('\n').count(), t.matches("\r\n").count());
            }
        }
        // An edited block is replaced in place; the text after it stays.
        let old = format!("top\n\n{MD_BEGIN}\nold text\n{MD_END}\nafter\n");
        let new = s(&md_install(Some(old.as_bytes())).unwrap());
        assert!(new.starts_with("top\n\n<!-- sniff-rs:begin -->\n## sniff-rs\n"));
        assert!(new.ends_with("<!-- sniff-rs:end -->\nafter\n"));
        assert_eq!(
            s(&md_uninstall(Some(new.as_bytes())).unwrap()),
            "top\nafter\n"
        );
    }

    #[test]
    fn markdown_refuses_unbalanced_markers_and_skips_fenced_ones() {
        for bad in [
            format!("{MD_BEGIN}\n"),
            format!("{MD_END}\n{MD_BEGIN}\n"),
            format!("{MD_BEGIN}\n{MD_END}\n{MD_BEGIN}\n{MD_END}\n"),
        ] {
            assert!(md_install(Some(bad.as_bytes())).is_err(), "{bad}");
            assert!(md_uninstall(Some(bad.as_bytes())).is_err(), "{bad}");
        }
        // Markers in a fence are an example, not a block.
        let doc = format!("```text\n{MD_BEGIN}\n```\n~~~~\n{MD_END}\n~~~~\n");
        let new = s(&md_install(Some(doc.as_bytes())).unwrap());
        assert!(new.starts_with(&doc));
        assert_eq!(s(&md_uninstall(Some(new.as_bytes())).unwrap()), doc);
        // A fence that is not closed would swallow an appended block.
        assert!(md_install(Some(b"```\ncode\n")).is_err());
    }

    #[test]
    fn toml_block_and_its_refusals() {
        let old = "model = \"o3\"\n\n[mcp_servers.other]\ncommand = \"x\"\n";
        let Change::Write(new) = toml_install(Some(old.as_bytes())).unwrap() else {
            panic!()
        };
        let text = String::from_utf8(new.clone()).unwrap();
        assert!(text.ends_with(
            "command = \"x\"\n\n# sniff-rs:begin\n[mcp_servers.sniff-rs]\ncommand = \"sniff-rs\"\nargs = [\"mcp\"]\n# sniff-rs:end\n"
        ));
        assert_eq!(toml_install(Some(&new)).unwrap(), Change::Unchanged);
        assert_eq!(s(&toml_uninstall(Some(&new)).unwrap()), old);
        // A user's absolute path in our block stays.
        let edited = text.replace("command = \"sniff-rs\"", "command = '/opt/bin/sniff-rs'");
        assert_eq!(
            toml_install(Some(edited.as_bytes())).unwrap(),
            Change::Unchanged
        );
        for (bad, why) in [
            (
                "[mcp_servers.sniff-rs]\ncommand = \"x\"\n",
                "already defines",
            ),
            (
                "[mcp_servers]\n\"sniff-rs\" = { command = \"x\" }\n",
                "already defines",
            ),
            ("mcp_servers.sniff-rs.command = \"x\"\n", "already defines"),
            (
                "[ mcp_servers . 'sniff-rs' . env ]\nA = \"1\"\n",
                "already defines",
            ),
            (
                "mcp_servers = { a = { command = \"x\" } }\n",
                "sets mcp_servers",
            ),
            ("[[mcp_servers]]\n", "array of tables"),
            ("x = \"\"\"\nunclosed\n", "does not read as TOML"),
            ("x = [1, 2\n", "does not read as TOML"),
            ("# sniff-rs:begin\n", "markers"),
        ] {
            let e = toml_install(Some(bad.as_bytes())).unwrap_err();
            assert!(e.contains(why), "{bad:?}: {e}");
        }
        // A marker inside a multi-line string is text, not a marker.
        let s_in = "x = \"\"\"\n# sniff-rs:begin\n\"\"\"\n";
        let new = toml_install(Some(s_in.as_bytes())).unwrap();
        assert!(matches!(new, Change::Write(_)));
    }

    #[test]
    fn the_toml_scanner_reads_strings_keys_and_values() {
        let text = r#"
a.b = "x\"y\u00e9"   # comment
'c d' = 'lit'
e = """
two "" quotes ""and"""
f = '''x''''
g = [ 1, [2, 3], { h = 1 }, # comment
  "s",
]
i = 1979-05-27 07:32:00Z
[t."u.v"]
w = true
[[arr]]
"#;
        let scan = toml_scan(text).unwrap();
        let kinds: Vec<&TomlStmtKind> = scan.statements.iter().map(|s| &s.kind).collect();
        assert_eq!(
            kinds[0],
            &TomlStmtKind::Pair(
                vec!["a".into(), "b".into()],
                TomlVal::Str("x\"y\u{e9}".into())
            )
        );
        assert_eq!(
            kinds[2],
            &TomlStmtKind::Pair(
                vec!["e".into()],
                TomlVal::Str("two \"\" quotes \"\"and".into())
            )
        );
        assert_eq!(
            kinds[3],
            &TomlStmtKind::Pair(vec!["f".into()], TomlVal::Str("x'".into()))
        );
        assert_eq!(
            kinds[6],
            &TomlStmtKind::Table(vec!["t".into(), "u.v".into()])
        );
        assert_eq!(
            kinds[7],
            &TomlStmtKind::Pair(vec!["t".into(), "u.v".into(), "w".into()], TomlVal::Other)
        );
        assert_eq!(kinds[8], &TomlStmtKind::ArrayTable(vec!["arr".into()]));
        let deep = format!("x = {}{}\n", "[".repeat(200), "]".repeat(200));
        assert!(toml_scan(&deep).unwrap_err().contains("too deep"));
    }

    #[test]
    fn own_files_are_removed_only_when_unedited() {
        let c = skill_md();
        assert_eq!(own_install(None, &c), Change::Write(c.clone().into_bytes()));
        assert_eq!(own_install(Some(c.as_bytes()), &c), Change::Unchanged);
        assert_eq!(own_uninstall(Some(c.as_bytes()), &c), Change::Remove);
        assert_eq!(own_uninstall(Some(b"mine"), &c), Change::Kept);
        assert_eq!(own_uninstall(None, &c), Change::Unchanged);
    }

    #[test]
    fn the_options_parse_and_sort_the_assistants() {
        let raw = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let o = parse_options(&raw(&[
            "init",
            "d",
            "--assistant",
            "vscode,claude",
            "--dry-run",
        ]))
        .unwrap()
        .unwrap();
        assert_eq!(o.assistants, [Assistant::Claude, Assistant::Vscode]);
        assert_eq!(o.dir.as_deref(), Some("d"));
        assert!(o.dry_run && !o.uninstall);
        let o = parse_options(&raw(&["install"])).unwrap().unwrap();
        assert_eq!(o.assistants, ASSISTANTS);
        assert!(parse_options(&raw(&["install", "d"])).is_err());
        assert!(parse_options(&raw(&["print", "--dry-run"])).is_err());
        assert!(parse_options(&raw(&["print", "--assistant", "claude,codex"])).is_err());
        assert!(parse_options(&raw(&["init", "--assistant", "emacs"])).is_err());
        assert!(parse_options(&raw(&["frob"])).is_err());
        assert!(parse_options(&raw(&["init", "--help"])).unwrap().is_none());
    }

    #[test]
    fn runs_sniff_rs_reads_the_file_name() {
        for yes in [
            "sniff-rs",
            "/usr/local/bin/sniff-rs",
            r"C:\bin\sniff-rs.exe",
        ] {
            assert!(runs_sniff_rs(yes), "{yes}");
        }
        for no in ["sniff", "sniff-rs-dev", "/x/sniff-rs/other", ""] {
            assert!(!runs_sniff_rs(no), "{no}");
        }
    }
}
