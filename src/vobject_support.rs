
use super::*;

/// Streams RFC 5545/6350 content lines one at a time off a
/// `BufRead`, un-folding continuations as it goes: a logical line
/// may be split across several physical lines, with every
/// continuation line after the first beginning with exactly one
/// space or horizontal tab (stripped here, not kept as part of the
/// value). Never holds more than one already-unfolded logical line
/// (plus a single physical line of lookahead, needed to tell "this
/// next line is a continuation" from "this next line starts a new
/// property") in memory at once - the whole-file `Vec<String>` this
/// replaced held every logical line of the entire document
/// resident, real memory a large real address book or calendar
/// export could actually need. A genuinely blank physical line never
/// carries fold continuation of its own and is skipped outright - it
/// only ever separates unrelated content in these formats (vCard has
/// no comparable meaning for one at all; a real iCalendar file
/// occasionally has one between components, though the spec doesn't
/// require it). Accepts a bare `\n` alongside the spec's own
/// `\r\n`, the same leniency this project's other hand-rolled
/// line-oriented readers already extend.
pub(crate) struct UnfoldingLines<R> {
    lines: std::io::Lines<R>,
    pending: Option<String>,
}

impl<R: std::io::BufRead> UnfoldingLines<R> {
    pub(crate) fn new(reader: R) -> Self {
        UnfoldingLines {
            lines: reader.lines(),
            pending: None,
        }
    }

    fn next_physical(&mut self) -> Result<Option<String>> {
        match self.pending.take() {
            Some(line) => Ok(Some(line)),
            None => self.lines.next().transpose().context("I/O error"),
        }
    }
}

impl<R: std::io::BufRead> Iterator for UnfoldingLines<R> {
    type Item = Result<String>;

    fn next(&mut self) -> Option<Result<String>> {
        let mut logical = loop {
            let first = match self.next_physical() {
                Ok(Some(l)) => l,
                Ok(None) => return None,
                Err(e) => return Some(Err(e)),
            };
            let first = first.strip_suffix('\r').unwrap_or(&first).to_string();
            if !first.is_empty() {
                break first;
            }
        };
        loop {
            match self.next_physical() {
                Ok(Some(next)) => {
                    let trimmed = next.strip_suffix('\r').unwrap_or(&next);
                    if trimmed.starts_with(' ') || trimmed.starts_with('\t') {
                        logical.push_str(&trimmed[1..]);
                    } else {
                        self.pending = Some(next);
                        break;
                    }
                }
                Ok(None) => break,
                Err(e) => return Some(Err(e)),
            }
        }
        Some(Ok(logical))
    }
}

pub(crate) struct ParsedProperty {
    pub(crate) name: String,
    pub(crate) value: String,
}

/// Splits one already-unfolded content line into its property name
/// and raw (still-escaped) value, skipping past any `;`-delimited
/// parameters in between - correctly, not just by searching for the
/// first `:` byte, since a quoted parameter value (`;X-FOO="a:b"`)
/// can legally contain a colon of its own that must not be mistaken
/// for the name/value separator. The property name is upper-cased
/// (both RFC 6350 and RFC 5545 define property names as case-
/// insensitive), giving every reader built on this module one
/// stable, canonical column-name convention regardless of how a
/// particular file happened to write it.
pub(crate) fn parse_property_line(line: &str) -> Result<ParsedProperty> {
    let bytes = line.as_bytes();
    let mut pos = 0;
    while pos < bytes.len() && bytes[pos] != b';' && bytes[pos] != b':' {
        pos += 1;
    }
    if pos == 0 {
        bail!("missing a property name in content line: {line:?}");
    }
    let name = line[..pos].to_ascii_uppercase();
    let mut in_quotes = false;
    while pos < bytes.len() {
        match bytes[pos] {
            b'"' => in_quotes = !in_quotes,
            b':' if !in_quotes => break,
            _ => {}
        }
        pos += 1;
    }
    if pos >= bytes.len() {
        bail!("missing the ':' separating parameters from a value in content line: {line:?}");
    }
    Ok(ParsedProperty {
        name,
        value: line[pos + 1..].to_string(),
    })
}

/// RFC 6350 §3.4 / RFC 5545 §3.3.11's shared backslash-escape
/// grammar: `\\`, `\,`, `\;`, and `\n`/`\N` (a literal newline inside
/// an otherwise single-line value - used constantly by real vCard
/// `NOTE`/`ADR` fields and iCalendar `DESCRIPTION` fields). Any other
/// backslash-escaped character is kept literally (backslash and
/// all) rather than silently dropping the backslash - a real, if
/// non-conformant, escape a lenient real-world file might still
/// contain shouldn't lose information it wasn't asked to lose.
pub(crate) fn unescape_value(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c != '\\' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('n') | Some('N') => out.push('\n'),
            Some('\\') => out.push('\\'),
            Some(',') => out.push(','),
            Some(';') => out.push(';'),
            Some(other) => {
                out.push('\\');
                out.push(other);
            }
            None => out.push('\\'),
        }
    }
    out
}

/// Inserts `(name, value)` into `map`, pooling a repeated property
/// into an array - the same convention this project's own INI
/// reader already uses for a repeated `key=value` line.
pub(crate) fn insert_pooling(map: &mut json_support::Map, name: String, value: JsonValue) {
    match map.get_mut(&name) {
        Some(JsonValue::Array(arr)) => arr.push(value),
        Some(existing) => {
            let prev = std::mem::replace(existing, JsonValue::Null);
            *existing = JsonValue::Array(vec![prev, value]);
        }
        None => {
            map.insert(name, value);
        }
    }
}
