
use super::*;

/// Same reasoning as every other hand-rolled recursive-descent
/// parser in this project (TOML/YAML/CBOR/MessagePack): this parser
/// never routes through `serde_json`'s own parse-time recursion
/// guard, so it needs its own. Matches `json_support::Parser`'s own
/// `MAX_DEPTH` (128, itself matching `serde_json`'s documented
/// default) rather than picking a new number.
const MAX_DEPTH: u32 = 128;

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: u32,
}

impl<'a> Parser<'a> {
    fn new(s: &'a str) -> Self {
        Parser {
            bytes: s.as_bytes(),
            pos: 0,
            depth: 0,
        }
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn peek_char(&self) -> Option<char> {
        let end = (self.pos + 4).min(self.bytes.len());
        (self.pos + 1..=end)
            .find_map(|e| std::str::from_utf8(&self.bytes[self.pos..e]).ok())
            .and_then(|s| s.chars().next())
    }

    /// U+2028 LINE SEPARATOR / U+2029 PARAGRAPH SEPARATOR.
    fn at_line_separator(&self) -> bool {
        matches!(
            self.bytes.get(self.pos..self.pos + 3),
            Some([0xE2, 0x80, 0xA8 | 0xA9])
        )
    }

    fn error(&self, msg: &str) -> Error {
        anyhow!("{msg} at byte offset {}", self.pos)
    }

    /// Skips ASCII whitespace, `//` line comments, and `/* ... */`
    /// block comments, in any interleaving - the one JSON5 grammar
    /// extension every one of the other three relaxations needs to
    /// sit alongside (a comment can appear anywhere plain whitespace
    /// could).
    fn skip_ws_and_comments(&mut self) -> Result<()> {
        loop {
            match self.peek() {
                Some(b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C) => self.pos += 1,
                Some(0x80..) => {
                    // JSON5's WhiteSpace also takes NBSP, the BOM,
                    // the line/paragraph separators, and any other
                    // Unicode Space_Separator (spec 1.0.0 §6).
                    match self.peek_char() {
                        Some(c) if c.is_whitespace() || c == '\u{FEFF}' => self.pos += c.len_utf8(),
                        _ => return Ok(()),
                    }
                }
                Some(b'/') if self.bytes.get(self.pos + 1) == Some(&b'/') => {
                    self.pos += 2;
                    // A comment ends at any LineTerminator (LF, CR,
                    // LS, PS); stopping at LF alone was enough while
                    // CR is plain whitespace, and LS/PS end it too.
                    while let Some(b) = self.peek() {
                        if b == b'\n' || b == b'\r' || self.at_line_separator() {
                            break;
                        }
                        self.pos += 1;
                    }
                }
                Some(b'/') if self.bytes.get(self.pos + 1) == Some(&b'*') => {
                    self.pos += 2;
                    let start = self.pos;
                    loop {
                        match self.peek() {
                            None => return Err(self.error("unterminated /* comment")),
                            Some(b'*') if self.bytes.get(self.pos + 1) == Some(&b'/') => {
                                self.pos += 2;
                                break;
                            }
                            _ => self.pos += 1,
                        }
                    }
                    let _ = start; // only the end position matters here
                }
                _ => return Ok(()),
            }
        }
    }

    fn expect_byte(&mut self, b: u8, what: &str) -> Result<()> {
        if self.peek() == Some(b) {
            self.pos += 1;
            Ok(())
        } else {
            Err(self.error(&format!("expected {what}")))
        }
    }

    fn parse_value(&mut self) -> Result<JsonValue> {
        self.skip_ws_and_comments()?;
        match self.peek() {
            Some(b'{') => self.parse_object(),
            Some(b'[') => self.parse_array(),
            Some(b'"') => Ok(JsonValue::from(self.parse_string(b'"')?)),
            Some(b'\'') => Ok(JsonValue::from(self.parse_string(b'\'')?)),
            Some(b't') => self.parse_literal("true", JsonValue::from(true)),
            Some(b'f') => self.parse_literal("false", JsonValue::from(false)),
            Some(b'n') => self.parse_literal("null", JsonValue::Null),
            Some(b'-' | b'+' | b'.' | b'0'..=b'9' | b'I' | b'N') => self.parse_number(),
            _ => Err(self.error("expected a value")),
        }
    }

    fn parse_literal(&mut self, lit: &str, value: JsonValue) -> Result<JsonValue> {
        if self.bytes[self.pos..].starts_with(lit.as_bytes()) {
            self.pos += lit.len();
            Ok(value)
        } else {
            Err(self.error(&format!("expected `{lit}`")))
        }
    }

    /// The full JSON5 number grammar (spec 1.0.0 §6): an optional `+`
    /// or `-`; `Infinity`/`NaN`; hex (`0x1F`); and decimals with a
    /// leading or trailing `.` (`.5`, `5.`). `Infinity`/`NaN` can't be a
    /// JSON number, so they stay the literal text - the same fallback
    /// the YAML reader uses for `.inf`/`.nan`. A hex literal too large
    /// for `u64` is an error rather than a rounded float.
    fn parse_number(&mut self) -> Result<JsonValue> {
        let start = self.pos;
        let negative = self.peek() == Some(b'-');
        if matches!(self.peek(), Some(b'+' | b'-')) {
            self.pos += 1;
        }
        for (lit, text) in [("Infinity", "Infinity"), ("NaN", "NaN")] {
            if self.bytes[self.pos..].starts_with(lit.as_bytes()) {
                self.pos += lit.len();
                let text = if negative && text == "Infinity" {
                    "-Infinity"
                } else {
                    text
                };
                return Ok(JsonValue::String(text.to_string()));
            }
        }
        if self.peek() == Some(b'0') && matches!(self.bytes.get(self.pos + 1), Some(b'x' | b'X')) {
            self.pos += 2;
            let hex_start = self.pos;
            while matches!(self.peek(), Some(b) if b.is_ascii_hexdigit()) {
                self.pos += 1;
            }
            if self.pos == hex_start {
                return Err(self.error("expected a hex digit after 0x"));
            }
            let hex = std::str::from_utf8(&self.bytes[hex_start..self.pos]).unwrap();
            let magnitude =
                u64::from_str_radix(hex, 16).map_err(|_| self.error("hex literal too large"))?;
            if !negative {
                return Ok(JsonValue::from(magnitude));
            }
            return i64::try_from(magnitude)
                .ok()
                .and_then(i64::checked_neg)
                .or((magnitude == 1u64 << 63).then_some(i64::MIN))
                .map(JsonValue::from)
                .ok_or_else(|| self.error("hex literal too large"));
        }
        let int_start = self.pos;
        while matches!(self.peek(), Some(b'0'..=b'9')) {
            self.pos += 1;
        }
        let int_digits = self.pos - int_start;
        if int_digits > 1 && self.bytes[int_start] == b'0' {
            return Err(self.error("leading zeros aren't allowed"));
        }
        let mut is_float = false;
        let mut frac_digits = 0;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            let frac_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            frac_digits = self.pos - frac_start;
        }
        if int_digits == 0 && frac_digits == 0 {
            return Err(self.error("expected a digit"));
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return Err(self.error("expected a digit in exponent"));
            }
        }
        // Rust's parsers take neither a leading `+` nor a bare
        // trailing `.`, so both are normalized away first.
        let raw = std::str::from_utf8(&self.bytes[start..self.pos]).unwrap();
        let unsigned = raw.strip_prefix('+').unwrap_or(raw);
        let text = unsigned.replace(".e", ".0e").replace(".E", ".0E");
        let text = text.strip_suffix('.').unwrap_or(&text);
        if !is_float {
            if let Ok(i) = text.parse::<i64>() {
                return Ok(JsonValue::from(i));
            }
            if let Ok(u) = text.parse::<u64>() {
                return Ok(JsonValue::from(u));
            }
        }
        let f: f64 = text
            .parse()
            .map_err(|_| self.error("invalid numeric literal"))?;
        Ok(JsonValue::from(f))
    }

    /// `quote` is `"` or `'` - both accept the identical escape
    /// grammar (the standard JSON set, plus escaping the *other*
    /// quote character, plus a backslash-newline line continuation
    /// that contributes nothing to the string - a real JSON5
    /// feature, cheap to support once escapes are being handled at
    /// all).
    fn parse_string(&mut self, quote: u8) -> Result<String> {
        self.pos += 1; // opening quote
        let mut out = String::new();
        loop {
            match self.peek() {
                None => return Err(self.error("unterminated string")),
                Some(b) if b == quote => {
                    self.pos += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.pos += 1;
                    match self.peek() {
                        Some(b'"') => {
                            out.push('"');
                            self.pos += 1;
                        }
                        Some(b'\'') => {
                            out.push('\'');
                            self.pos += 1;
                        }
                        Some(b'\\') => {
                            out.push('\\');
                            self.pos += 1;
                        }
                        Some(b'/') => {
                            out.push('/');
                            self.pos += 1;
                        }
                        Some(b'b') => {
                            out.push('\u{8}');
                            self.pos += 1;
                        }
                        Some(b'f') => {
                            out.push('\u{c}');
                            self.pos += 1;
                        }
                        Some(b'n') => {
                            out.push('\n');
                            self.pos += 1;
                        }
                        Some(b'r') => {
                            out.push('\r');
                            self.pos += 1;
                        }
                        Some(b't') => {
                            out.push('\t');
                            self.pos += 1;
                        }
                        Some(b'v') => {
                            out.push('\u{b}');
                            self.pos += 1;
                        }
                        Some(b'0')
                            if !matches!(self.bytes.get(self.pos + 1), Some(b'0'..=b'9')) =>
                        {
                            out.push('\0');
                            self.pos += 1;
                        }
                        Some(b'1'..=b'9' | b'0') => {
                            return Err(
                                self.error("a digit can't follow a backslash in a JSON5 string")
                            );
                        }
                        Some(b'\n') => {
                            // Line continuation - the backslash and
                            // the newline it escapes both vanish.
                            self.pos += 1;
                        }
                        Some(b'\r') => {
                            self.pos += 1;
                            if self.peek() == Some(b'\n') {
                                self.pos += 1;
                            }
                        }
                        _ if self.at_line_separator() => self.pos += 3,
                        Some(b'x') => {
                            self.pos += 1;
                            let cp = self.read_hex(2)?;
                            out.push(char::from_u32(cp).unwrap());
                        }
                        Some(b'u') => {
                            self.pos += 1;
                            out.push(self.read_unicode_escape()?);
                        }
                        None => return Err(self.error("unterminated string")),
                        Some(_) => {
                            // Any other escaped character stands for
                            // itself (JSON5's NonEscapeCharacter).
                            let c = self
                                .peek_char()
                                .ok_or_else(|| self.error("invalid UTF-8"))?;
                            out.push(c);
                            self.pos += c.len_utf8();
                        }
                    }
                }
                Some(_) => {
                    // Bulk-copy the run of ordinary bytes up to the
                    // next quote/backslash, the same "don't decode
                    // one byte at a time" discipline this project's
                    // own core JSON string parser already uses -
                    // safe here for the identical reason: a UTF-8
                    // continuation byte is always >= 0x80, so it can
                    // never be mistaken for the single-byte ASCII
                    // quote/backslash bytes this scan stops on.
                    let start = self.pos;
                    while let Some(b) = self.peek() {
                        if b == quote || b == b'\\' {
                            break;
                        }
                        self.pos += 1;
                    }
                    out.push_str(std::str::from_utf8(&self.bytes[start..self.pos]).unwrap());
                }
            }
        }
    }

    fn read_hex(&mut self, n: usize) -> Result<u32> {
        let hex = self
            .bytes
            .get(self.pos..self.pos + n)
            .and_then(|b| std::str::from_utf8(b).ok())
            .filter(|h| h.bytes().all(|b| b.is_ascii_hexdigit()))
            .ok_or_else(|| self.error("invalid hex escape"))?;
        self.pos += n;
        Ok(u32::from_str_radix(hex, 16).unwrap())
    }

    /// The four hex digits after `\u`, joining a UTF-16 surrogate pair
    /// (`\uD83D\uDE00`) into one character. A lone surrogate is an
    /// error rather than a silent U+FFFD.
    fn read_unicode_escape(&mut self) -> Result<char> {
        let hi = self.read_hex(4)?;
        if (0xD800..0xDC00).contains(&hi) {
            if self.bytes.get(self.pos..self.pos + 2) != Some(b"\\u") {
                return Err(self.error("unpaired \\u surrogate"));
            }
            self.pos += 2;
            let lo = self.read_hex(4)?;
            if !(0xDC00..0xE000).contains(&lo) {
                return Err(self.error("unpaired \\u surrogate"));
            }
            let cp = 0x10000 + ((hi - 0xD800) << 10) + (lo - 0xDC00);
            return Ok(char::from_u32(cp).unwrap());
        }
        char::from_u32(hi).ok_or_else(|| self.error("unpaired \\u surrogate"))
    }

    /// A bare identifier key - ECMAScript 5.1's IdentifierName, as
    /// JSON5 specifies: a Unicode letter, `$`, `_`, or a `\uXXXX`
    /// escape to start, then also digits, combining marks, and
    /// ZWNJ/ZWJ. `char::is_alphabetic`/`is_alphanumeric` stand in for
    /// the ID_Start/ID_Continue categories.
    fn parse_unquoted_key(&mut self) -> Result<String> {
        let mut out = String::new();
        loop {
            let c = if self.peek() == Some(b'\\') {
                if self.bytes.get(self.pos + 1) != Some(&b'u') {
                    return Err(self.error("expected \\u in an identifier escape"));
                }
                self.pos += 2;
                let c = self.read_unicode_escape()?;
                if !(c.is_alphanumeric() || c == '_' || c == '$') {
                    return Err(self.error("escaped character isn't valid in an identifier"));
                }
                out.push(c);
                continue;
            } else {
                match self.peek_char() {
                    Some(c) => c,
                    None => break,
                }
            };
            let ok = if out.is_empty() {
                c.is_alphabetic() || c == '_' || c == '$'
            } else {
                c.is_alphanumeric()
                    || c == '_'
                    || c == '$'
                    || c == '\u{200C}'
                    || c == '\u{200D}'
                    || is_combining_mark(c)
            };
            if !ok {
                break;
            }
            out.push(c);
            self.pos += c.len_utf8();
        }
        if out.is_empty() {
            return Err(self.error("expected an object key"));
        }
        Ok(out)
    }

    fn parse_object(&mut self) -> Result<JsonValue> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(anyhow!("JSON5 value nested past {MAX_DEPTH} levels"));
        }
        self.pos += 1; // '{'
        let mut map = json_support::Map::with_capacity(8);
        self.skip_ws_and_comments()?;
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(JsonValue::from(map));
        }
        loop {
            self.skip_ws_and_comments()?;
            let key = match self.peek() {
                Some(b'"') => self.parse_string(b'"')?,
                Some(b'\'') => self.parse_string(b'\'')?,
                _ => self.parse_unquoted_key()?,
            };
            self.skip_ws_and_comments()?;
            self.expect_byte(b':', "':' after object key")?;
            let value = self.parse_value()?;
            map.insert(key, value);
            self.skip_ws_and_comments()?;
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws_and_comments()?;
                    if self.peek() == Some(b'}') {
                        // Trailing comma.
                        self.pos += 1;
                        break;
                    }
                }
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(self.error("expected ',' or '}'")),
            }
        }
        self.depth -= 1;
        Ok(JsonValue::from(map))
    }

    fn parse_array(&mut self) -> Result<JsonValue> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(anyhow!("JSON5 value nested past {MAX_DEPTH} levels"));
        }
        self.pos += 1; // '['
        let mut items = Vec::new();
        self.skip_ws_and_comments()?;
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(JsonValue::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_ws_and_comments()?;
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                    self.skip_ws_and_comments()?;
                    if self.peek() == Some(b']') {
                        // Trailing comma.
                        self.pos += 1;
                        break;
                    }
                }
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(self.error("expected ',' or ']'")),
            }
        }
        self.depth -= 1;
        Ok(JsonValue::Array(items))
    }
}

/// Combining marks (Mn/Mc) commonly used in identifiers - the
/// general-purpose diacritic blocks; a rarer script-specific mark
/// outside them still works in a quoted key.
fn is_combining_mark(c: char) -> bool {
    matches!(c as u32, 0x0300..=0x036F | 0x1AB0..=0x1AFF | 0x1DC0..=0x1DFF | 0x20D0..=0x20FF | 0xFE20..=0xFE2F)
}

pub(crate) fn parse(s: &str) -> Result<JsonValue> {
    let mut parser = Parser::new(s);
    let value = parser.parse_value()?;
    parser.skip_ws_and_comments()?;
    if parser.pos != parser.bytes.len() {
        return Err(parser.error("trailing content after a complete JSON5 value"));
    }
    Ok(value)
}

/// A bounded byte-window over a `Read`, the JSON5-grammar-aware
/// sibling of `json_support::ByteWindow` (kept as a genuinely
/// separate copy rather than shared, matching this module's own
/// "deliberately independent parser" scoping - see this module's own
/// leading doc comment). `scan_value` here has to do real,
/// non-trivial extra work its core-JSON counterpart never needs:
/// a JSON5 comment can legally appear *inside* an object or array's
/// own span (`{a: 1, // note\n b: 2}`), and a naive depth/string
/// scan with no comment awareness could be corrupted by a stray
/// bracket or quote character inside that comment's own text -
/// comments are recognized and copied through verbatim (not
/// stripped; the per-element re-parse via `parse` already knows how
/// to skip them) without ever being depth- or string-tracked.
/// `scan_value`'s own shared multi-byte scan dispatcher - see `json_
/// support`'s own identically-named/shaped helper for the full
/// rationale. Kept as its own separate copy (not shared with `json_
/// support`'s) since `json5`/the core JSON reader are independently
/// togglable features that must never depend on each other.
#[cfg(feature = "simd")]
fn json5_scan_find_any<const N: usize>(haystack: &[u8], needles: [u8; N]) -> Option<usize> {
    super::simd_support::find_any(haystack, needles)
}

#[cfg(not(feature = "simd"))]
fn json5_scan_find_any<const N: usize>(haystack: &[u8], needles: [u8; N]) -> Option<usize> {
    haystack.iter().position(|&x| needles.contains(&x))
}

struct ByteWindow<R> {
    reader: R,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
}

impl<R: std::io::Read> ByteWindow<R> {
    const CHUNK: usize = 64 * 1024;

    fn new(reader: R) -> Self {
        ByteWindow {
            reader,
            buf: Vec::new(),
            pos: 0,
            eof: false,
        }
    }

    /// Ensures at least `need` unconsumed bytes are buffered from
    /// `pos`, or that EOF has genuinely been reached - lets `peek_at`
    /// look more than one byte ahead (needed to recognize a `//`/`/*`
    /// comment opener) without over-reading past what's really there.
    fn fill(&mut self, need: usize) -> Result<()> {
        while self.buf.len() - self.pos < need && !self.eof {
            if self.pos > 0 {
                self.buf.drain(..self.pos);
                self.pos = 0;
            }
            let start = self.buf.len();
            self.buf.resize(start + Self::CHUNK, 0);
            match self.reader.read(&mut self.buf[start..]) {
                Ok(0) => {
                    self.buf.truncate(start);
                    self.eof = true;
                }
                Ok(n) => self.buf.truncate(start + n),
                Err(e) => bail!("I/O error while reading JSON5: {e}"),
            }
        }
        Ok(())
    }

    fn peek_at(&mut self, offset: usize) -> Result<Option<u8>> {
        self.fill(offset + 1)?;
        Ok(self.buf.get(self.pos + offset).copied())
    }

    fn peek(&mut self) -> Result<Option<u8>> {
        self.peek_at(0)
    }

    fn bump(&mut self) -> Result<Option<u8>> {
        let b = self.peek()?;
        if b.is_some() {
            self.pos += 1;
        }
        Ok(b)
    }

    fn skip_ws_and_comments(&mut self) -> Result<()> {
        loop {
            match self.peek()? {
                Some(b' ' | b'\t' | b'\n' | b'\r' | 0x0B | 0x0C) => self.pos += 1,
                Some(b'/') if self.peek_at(1)? == Some(b'/') => {
                    self.pos += 2;
                    while !matches!(self.peek()?, None | Some(b'\n')) {
                        self.pos += 1;
                    }
                }
                Some(b'/') if self.peek_at(1)? == Some(b'*') => {
                    self.pos += 2;
                    loop {
                        match self.peek()? {
                            None => bail!("unterminated /* comment"),
                            Some(b'*') if self.peek_at(1)? == Some(b'/') => {
                                self.pos += 2;
                                break;
                            }
                            _ => self.pos += 1,
                        }
                    }
                }
                _ => return Ok(()),
            }
        }
    }

    /// Consumes exactly one complete JSON5 value's bytes into `out`
    /// (comments included verbatim), by tracking string state and
    /// `{}`/`[]` nesting depth - the same "find where it ends, don't
    /// parse what it means" technique `json_support::ByteWindow::
    /// scan_value` already uses, plus comment recognition (see this
    /// struct's own doc comment for why that's needed here and not
    /// there). The caller hands `out` to `parse` for the real,
    /// validating parse.
    ///
    /// Bulk-copies "ordinary" bytes the same way `json_support`'s own
    /// rewrite does, generalized for this format's own two extra
    /// wrinkles: a string can be closed by *either* `"` or `'`
    /// (whichever opened it, tracked in `in_string: Option<u8>`
    /// rather than a fixed byte), so the in-string bulk-copy's own
    /// candidate set is `[q, b'\\']` with `q` resolved per string
    /// rather than a compile-time constant; and outside a string, a
    /// `/` can start a `//`/`/*` comment *at any point*, not just at
    /// a value boundary, so the depth > 0 bulk-copy's own candidate
    /// set adds `/` as a seventh candidate alongside the five
    /// structural bytes and both quote characters. Finding a `/` via
    /// the bulk copy doesn't yet mean a comment - `self.peek_at(1)`
    /// resolves that exactly the way the original byte-at-a-time
    /// code already did, with a lone, non-comment `/` (a genuine
    /// JSON5 syntax error, caught later by the real parser) falling
    /// through to be pushed as ordinary content and the scan
    /// continuing, matching the old code's own implicit `_ => {}`
    /// handling of that byte exactly.
    fn scan_value(&mut self, out: &mut Vec<u8>) -> Result<()> {
        out.clear();
        let mut depth: i64 = 0;
        let mut in_string: Option<u8> = None;
        loop {
            if let Some(q) = in_string {
                self.fill(1)?;
                let rest = &self.buf[self.pos..];
                if rest.is_empty() {
                    bail!("unexpected end of input inside a JSON5 value");
                }
                match json5_scan_find_any(rest, [q, b'\\']) {
                    Some(off) => {
                        out.extend_from_slice(&rest[..off]);
                        self.pos += off;
                    }
                    None => {
                        let n = rest.len();
                        out.extend_from_slice(rest);
                        self.pos += n;
                        continue;
                    }
                }
                let b = self.buf[self.pos];
                self.pos += 1;
                out.push(b);
                if b == b'\\' {
                    match self.bump()? {
                        Some(esc) => out.push(esc),
                        None => bail!("unexpected end of input inside a JSON5 value"),
                    }
                } else {
                    // b == q, since json5_scan_find_any only ever
                    // returned an offset to one of the two bytes just
                    // matched on above.
                    in_string = None;
                }
            } else if self.peek()? == Some(b'/') && self.peek_at(1)? == Some(b'/') {
                out.push(self.bump()?.unwrap());
                out.push(self.bump()?.unwrap());
                while !matches!(self.peek()?, None | Some(b'\n')) {
                    out.push(self.bump()?.unwrap());
                }
            } else if self.peek()? == Some(b'/') && self.peek_at(1)? == Some(b'*') {
                out.push(self.bump()?.unwrap());
                out.push(self.bump()?.unwrap());
                loop {
                    match self.peek()? {
                        None => bail!("unterminated /* comment"),
                        Some(b'*') if self.peek_at(1)? == Some(b'/') => {
                            out.push(self.bump()?.unwrap());
                            out.push(self.bump()?.unwrap());
                            break;
                        }
                        _ => out.push(self.bump()?.unwrap()),
                    }
                }
            } else if depth > 0 {
                self.fill(1)?;
                let rest = &self.buf[self.pos..];
                if rest.is_empty() {
                    bail!("unexpected end of input inside a JSON5 value");
                }
                match json5_scan_find_any(rest, *b"\"'{}[]/") {
                    Some(off) => {
                        out.extend_from_slice(&rest[..off]);
                        self.pos += off;
                    }
                    None => {
                        let n = rest.len();
                        out.extend_from_slice(rest);
                        self.pos += n;
                        continue;
                    }
                }
                let b = self.buf[self.pos];
                if b == b'/' {
                    // Found via the bulk copy, but a lone '/' isn't
                    // itself special - only a real `//`/`/*` opener
                    // is, checked (and, if so, handled) on the next
                    // iteration by the two comment branches above,
                    // which only ever look at `self.pos` directly
                    // rather than assuming anything was consumed yet.
                    // A '/' that isn't a comment opener falls through
                    // to plain content exactly like every other
                    // consumed byte below.
                    if self.peek_at(1)? == Some(b'/') || self.peek_at(1)? == Some(b'*') {
                        continue;
                    }
                    self.pos += 1;
                    out.push(b);
                    continue;
                }
                self.pos += 1;
                out.push(b);
                match b {
                    b'"' | b'\'' => in_string = Some(b),
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth < 0 {
                            bail!("unbalanced ']' or '}}' in JSON5");
                        }
                    }
                    _ => unreachable!(
                        "json5_scan_find_any only ever returns an offset to one of the seven bytes just matched on above"
                    ),
                }
            } else {
                match self.peek()? {
                    None => {
                        if out.is_empty() {
                            bail!("unexpected end of input inside a JSON5 value");
                        }
                        return Ok(());
                    }
                    Some(b) => {
                        if !out.is_empty()
                            && matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b',' | b']' | b'}')
                        {
                            return Ok(());
                        }
                        self.pos += 1;
                        out.push(b);
                        match b {
                            b'"' | b'\'' => in_string = Some(b),
                            b'{' | b'[' => depth += 1,
                            b'}' | b']' => {
                                depth -= 1;
                                if depth < 0 {
                                    bail!("unbalanced ']' or '}}' in JSON5");
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }
}

/// Streams a top-level JSON5 array element by element straight off a
/// `Read`, handing each to `on_value` and freeing it before reading
/// the next - peak memory is the bounded read window plus one
/// element's own span/tree, never the whole document. Returns
/// `Ok(false)` without consuming anything if the document doesn't
/// open with `[` (once comments/whitespace are skipped) - the
/// top-level object/scalar shapes have no array to stream and stay a
/// disclosed whole-buffer read, the same "single document, nothing
/// to stream" boundary this project's own TOML reader already
/// accepts for its own single-document shape.
fn stream_top_level_array<R: std::io::Read>(
    reader: R,
    mut on_value: impl FnMut(JsonValue) -> Result<()>,
) -> Result<bool> {
    let mut win = ByteWindow::new(reader);
    win.skip_ws_and_comments()?;
    if win.peek()? != Some(b'[') {
        return Ok(false);
    }
    win.pos += 1;
    win.skip_ws_and_comments()?;
    if win.peek()? == Some(b']') {
        win.pos += 1;
        return Ok(true);
    }
    let mut span: Vec<u8> = Vec::new();
    loop {
        win.scan_value(&mut span)?;
        let s = std::str::from_utf8(&span).context("invalid UTF-8 in JSON5")?;
        on_value(parse(s)?)?;
        win.skip_ws_and_comments()?;
        match win.bump()? {
            Some(b',') => win.skip_ws_and_comments()?,
            Some(b']') => break,
            _ => bail!("expected ',' or ']' in a JSON5 array"),
        }
        // A trailing comma right before ']' - the same relaxation
        // this module's own in-memory `parse_array` already grants.
        if win.peek()? == Some(b']') {
            win.pos += 1;
            break;
        }
    }
    Ok(true)
}

/// A JSON5/JSONC file is always a single document (there's no JSON-
/// Lines-style concatenated-records convention for either format).
/// A top-level array streams element by element via `stream_top_
/// level_array` (the one shape genuinely worth streaming - a config
/// *list* can realistically be large where a single config *object*
/// rarely is); anything else (a top-level object, or a bare scalar)
/// falls back to reading the whole file once, matching the dual-mode
/// ending every other JSON-shaped bridge format in this project
/// already uses: a top-level object is a single record, anything
/// else is the same `value`-column fallback.
pub(crate) fn columns_from_json5(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let reader = std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file);
    let mut profiler = JsonRecordStreamProfiler::new(n_samples);
    let mut seen = 0usize;
    // Matches `stream_json_document`'s own `--nrows` behavior
    // exactly: stop pushing (and stop counting toward `total`) the
    // instant the cutoff is reached, rather than counting every
    // element toward `total` while only pushing the kept ones - the
    // latter would desync `JsonRecordStreamProfiler`'s own `pushed_
    // count == total` invariant its dual-mode `finish()` relies on
    // to detect "every value was an object", silently forcing the
    // truncated read into the wrong (fallback `value`-column) shape.
    let is_array = stream_top_level_array(reader, |v| {
        if nrows.is_none_or(|n| seen < n) {
            profiler.push(&v);
        }
        seen += 1;
        Ok(())
    })
    .with_context(|| format!("failed to parse {path:?} as JSON5"))?;
    if is_array {
        return Ok(profiler.finish());
    }

    let text = fs::read_to_string(path).with_context(|| format!("failed to read {path:?}"))?;
    let value = parse(&text).with_context(|| format!("failed to parse {path:?} as JSON5"))?;
    let mut profiler = JsonRecordStreamProfiler::new(n_samples);
    profiler.push(&value);
    Ok(profiler.finish())
}

/// The JSON5/JSONC row-source for `render_sql_inline_flat` (Phase 21,
/// the tenth format in the recursively-nested, JSON-bridge tier) - a
/// mechanical mirror of `columns_from_json5`'s own dual-mode dispatch
/// just above: a top-level array streams each element straight into
/// `json_emit_row_for_sql` via the same `stream_top_level_array`
/// scanner; anything else (a top-level object or bare scalar) falls
/// back to a whole-file read as a single record. Unlike `columns_
/// from_json5`'s own profiling pass (which has to stop *pushing*
/// exactly at `--nrows` to keep `JsonRecordStreamProfiler`'s own
/// `pushed_count == total` invariant intact), this row-source has no
/// such invariant to protect - every element is simply offered to
/// `json_emit_row_for_sql` unconditionally, and `InlineRowSink::
/// accept`'s own cap silently stops keeping rows past the limit.
pub(crate) fn stream_json5_rows_for_sql(
    path: &Path,
    columns: &[(String, bool)],
    records_mode: bool,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let reader = std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file);
    let is_array = stream_top_level_array(reader, |v| {
        json_emit_row_for_sql(&v, columns, records_mode, sink)
    })
    .with_context(|| format!("failed to parse {path:?} as JSON5"))?;
    if is_array {
        return Ok(());
    }

    let text = fs::read_to_string(path).with_context(|| format!("failed to read {path:?}"))?;
    let value = parse(&text).with_context(|| format!("failed to parse {path:?} as JSON5"))?;
    json_emit_row_for_sql(&value, columns, records_mode, sink)
}

#[cfg(test)]
mod scan_value_tests {
    use super::*;

    fn stream_collect(bytes: &[u8]) -> Result<Vec<JsonValue>> {
        let mut out = Vec::new();
        stream_top_level_array(bytes, |v| {
            out.push(v);
            Ok(())
        })?;
        Ok(out)
    }

    #[test]
    fn parse_accepts_the_full_json5_number_and_string_grammar() {
        let v = parse(
            "{a: 0xFF, b: -0x10, c: .5, d: 5., e: +3, f: Infinity, g: -Infinity, h: NaN, \
                 i: +.5e1, s: '\\x41\\v\\0\\q\\uD83D\\uDE00', t: 'a\\\r\nb', \u{2003}u\u{fb}: 1}",
        )
        .unwrap();
        assert_eq!(v["a"], 255);
        assert_eq!(v["b"], -16);
        assert_eq!(v["c"], 0.5);
        assert_eq!(v["d"], 5.0);
        assert_eq!(v["e"], 3);
        assert_eq!(v["f"], "Infinity");
        assert_eq!(v["g"], "-Infinity");
        assert_eq!(v["h"], "NaN");
        assert_eq!(v["i"], 5.0);
        assert_eq!(v["s"], "A\u{b}\0q\u{1F600}");
        assert_eq!(v["t"], "ab");
        assert_eq!(v["u\u{fb}"], 1);
    }

    #[test]
    fn parse_rejects_what_json5_still_forbids() {
        for bad in [
            "{a: 01}",
            "{a: .}",
            "{a: 0x}",
            "{a: '\\1'}",
            "{a: '\\uD800'}",
            "{1a: 1}",
        ] {
            assert!(parse(bad).is_err(), "{bad} should be rejected");
        }
    }

    #[test]
    fn stream_top_level_array_handles_both_quote_styles_and_comments_and_tricky_content() {
        let got = stream_collect(
            r#"[
                    1,
                    {'k': "a]b,c{d"}, // a comment with ] } { chars
                    'x\'y',
                    "p\"q",
                    [true, null],
                    /* a block comment with ] } { chars */ "café",
                ]"#
            .as_bytes(),
        )
        .unwrap();
        assert_eq!(got.len(), 6);
        assert_eq!(got[0], JsonValue::from(1i64));
        assert_eq!(got[2], JsonValue::String("x'y".to_string()));
        assert_eq!(got[3], JsonValue::String("p\"q".to_string()));
        assert_eq!(got[5], JsonValue::String("café".to_string()));
    }

    /// The same "an escaped backslash immediately followed by a real
    /// closing quote" case `json_support`'s own equivalent test
    /// already locks in, proven separately here for *both* of this
    /// format's own quote styles (single and double) at every
    /// padding length from 0 to 40 bytes - the dimension a purely
    /// hand-written test can't otherwise exercise, since `simd_
    /// support::find_any`'s own 32-byte lane means the escape pair
    /// needs to be checked landing at every position relative to a
    /// real lane boundary, not just "somewhere in a short string."
    #[test]
    fn stream_top_level_array_handles_escaped_backslash_then_quote_at_every_boundary_offset_both_quote_styles()
     {
        for pad_len in 0..40 {
            let pad = "x".repeat(pad_len);
            for quote in ['"', '\''] {
                // A string opened and closed with `quote`, containing
                // the padding followed by an escaped backslash, then
                // a second, plain double-quoted string afterward.
                let doc = format!("[{quote}{pad}\\\\{quote}, \"after\"]");
                let got = stream_collect(doc.as_bytes())
                    .unwrap_or_else(|e| panic!("pad_len={pad_len} quote={quote}: {e}"));
                assert_eq!(got.len(), 2, "pad_len={pad_len} quote={quote}");
                assert_eq!(
                    got[0],
                    JsonValue::String(format!("{pad}\\")),
                    "pad_len={pad_len} quote={quote}"
                );
                assert_eq!(got[1], JsonValue::String("after".to_string()));
            }
        }
    }

    /// A `/` landing at every offset relative to a SIMD lane boundary
    /// while scanning ordinary (non-string, depth > 0) content - both
    /// as a genuine `//`/`/*` comment opener and as a plain,
    /// non-comment `/` that must fall through to ordinary content
    /// rather than being mistaken for one.
    #[test]
    fn stream_top_level_array_finds_a_slash_at_every_boundary_offset_both_as_comment_and_plain_content()
     {
        for len in 0..70 {
            let filler = "1,".repeat(len);
            // A real line comment after a run of ordinary content.
            let doc = format!("[[{filler}2 // trailing comment\n]]");
            let got =
                stream_collect(doc.as_bytes()).unwrap_or_else(|e| panic!("comment len={len}: {e}"));
            let mut expected: Vec<JsonValue> = vec![JsonValue::from(1i64); len];
            expected.push(JsonValue::from(2i64));
            assert_eq!(got, vec![JsonValue::Array(expected)], "comment len={len}");

            // A plain (non-comment) '/' inside a string at the same
            // relative offsets - must never be mistaken for a
            // comment opener just because it's a '/'.
            let doc2 = format!(r#"["{}/x"]"#, "y".repeat(len));
            let got2 = stream_collect(doc2.as_bytes())
                .unwrap_or_else(|e| panic!("plain slash len={len}: {e}"));
            assert_eq!(
                got2,
                vec![JsonValue::String(format!("{}/x", "y".repeat(len)))],
                "plain slash len={len}"
            );
        }
    }
}
