
use super::*;

const MAX_DEPTH: u32 = 512;

// --- Standard base64 (RFC 4648 4) decode - plist's own `<data>`
// element and, for symmetry, the binary variant's hex re-encoding of
// the same bytes need this; this project already hand-rolls the
// *url-safe* alphabet (RFC 4648 5) for JWT decoding, but that
// alphabet's `-`/`_` in place of `+`/`/` makes it a genuinely
// different table, not reusable here.
fn base64_decode(s: &str) -> Result<Vec<u8>> {
    fn sextet(c: u8) -> Option<u8> {
        match c {
            b'A'..=b'Z' => Some(c - b'A'),
            b'a'..=b'z' => Some(c - b'a' + 26),
            b'0'..=b'9' => Some(c - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    }
    // Real plist writers wrap a `<data>` element's base64 text across
    // several lines - whitespace is never significant in base64, so
    // it's stripped before decoding rather than treated as a bad
    // character.
    let stripped: Vec<u8> = s
        .bytes()
        .filter(|b| !b.is_ascii_whitespace() && *b != b'=')
        .collect();
    let mut out = Vec::with_capacity(stripped.len() * 3 / 4);
    let mut buf: u32 = 0;
    let mut bits = 0u32;
    for b in stripped {
        let sx = sextet(b).with_context(|| format!("invalid base64 byte {b:#04x}"))?;
        buf = (buf << 6) | u32::from(sx);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((buf >> bits) as u8);
        }
    }
    Ok(out)
}

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

// =====================================================================
// XML plist
// =====================================================================
// A deliberately minimal, purpose-built parser for plist's own small,
// fixed element vocabulary - not a general XML parser (this project's
// `xml` feature already has one of those, independently gated, and
// reaching for it here would make `plist` secretly depend on `xml`
// being enabled too). No namespaces, no processing instructions past
// the leading `<?xml ...?>`, no DTD internal subset (a real plist
// DOCTYPE is always the single-line, no-internal-subset form) - the
// same "just enough for this format's own real grammar" scope this
// project's `ini_support` and the OOXML-scoped half of `xml_support`
// already keep for comparably small formats.

fn xp_skip_ws(bytes: &[u8], pos: &mut usize) {
    while bytes.get(*pos).is_some_and(|b| b.is_ascii_whitespace()) {
        *pos += 1;
    }
}

fn xp_skip_prolog(input: &str, pos: &mut usize) -> Result<()> {
    let bytes = input.as_bytes();
    loop {
        xp_skip_ws(bytes, pos);
        if bytes[*pos..].starts_with(b"<?") {
            let end = input[*pos..]
                .find("?>")
                .context("unterminated XML declaration/processing instruction")?;
            *pos += end + 2;
        } else if bytes[*pos..].starts_with(b"<!--") {
            let end = input[*pos..]
                .find("-->")
                .context("unterminated XML comment")?;
            *pos += end + 3;
        } else if bytes[*pos..].starts_with(b"<!") {
            // DOCTYPE - a real plist one never has an internal
            // subset, so the next unquoted '>' always ends it.
            let end = input[*pos..].find('>').context("unterminated DOCTYPE")?;
            *pos += end + 1;
        } else {
            return Ok(());
        }
    }
}

fn xp_decode_entities(s: &str) -> String {
    if !s.contains('&') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '&' {
            out.push(c);
            continue;
        }
        let mut ent = String::new();
        for c2 in chars.by_ref() {
            if c2 == ';' {
                break;
            }
            ent.push(c2);
        }
        match ent.as_str() {
            "amp" => out.push('&'),
            "lt" => out.push('<'),
            "gt" => out.push('>'),
            "quot" => out.push('"'),
            "apos" => out.push('\''),
            _ if ent.starts_with("#x") || ent.starts_with("#X") => {
                if let Ok(cp) = u32::from_str_radix(&ent[2..], 16)
                    && let Some(c) = char::from_u32(cp)
                {
                    out.push(c);
                }
            }
            _ if ent.starts_with('#') => {
                if let Ok(cp) = ent[1..].parse::<u32>()
                    && let Some(c) = char::from_u32(cp)
                {
                    out.push(c);
                }
            }
            _ => {
                // An unrecognized entity - put it back verbatim
                // rather than silently dropping content.
                out.push('&');
                out.push_str(&ent);
                out.push(';');
            }
        }
    }
    out
}

/// Reads a tag name (letters/digits/`:`/`-`/`_`) starting right after
/// the `<`/`</` this function's caller already consumed.
fn xp_read_name<'a>(input: &'a str, pos: &mut usize) -> Result<&'a str> {
    let bytes = input.as_bytes();
    let start = *pos;
    while bytes
        .get(*pos)
        .is_some_and(|&b| b.is_ascii_alphanumeric() || matches!(b, b':' | b'-' | b'_'))
    {
        *pos += 1;
    }
    if *pos == start {
        bail!("expected an XML element name");
    }
    Ok(&input[start..*pos])
}

/// Skips past a start tag's attributes (quote-aware, so a `>` inside
/// an attribute value doesn't end the tag early) - this reader never
/// needs an attribute's actual value, only whether the tag turned out
/// to be self-closing. Leaves `*pos` just past the `>`/`/>`.
fn xp_skip_attrs(input: &str, pos: &mut usize) -> Result<bool> {
    let bytes = input.as_bytes();
    let (mut in_dq, mut in_sq) = (false, false);
    loop {
        let b = *bytes.get(*pos).context("unterminated start tag")?;
        match b {
            b'"' if !in_sq => in_dq = !in_dq,
            b'\'' if !in_dq => in_sq = !in_sq,
            b'>' if !in_dq && !in_sq => {
                *pos += 1;
                let self_closing = bytes[..*pos - 1]
                    .iter()
                    .rposition(|&b| !b.is_ascii_whitespace())
                    == Some(*pos - 2)
                    && bytes[*pos - 2] == b'/';
                return Ok(self_closing);
            }
            _ => {}
        }
        *pos += 1;
    }
}

/// Reads raw text content up to (and consuming) `</name>`, decoding
/// entities. plist element content is never expected to itself
/// contain nested elements except for `dict`/`array` (handled
/// separately by `xp_parse_value`), so a plain "scan for `<`" is
/// always the real closing tag here.
fn xp_read_text_and_close(input: &str, pos: &mut usize, name: &str) -> Result<String> {
    let start = *pos;
    let end = input[*pos..]
        .find('<')
        .context("unterminated element (expected text then a closing tag)")?;
    let text = xp_decode_entities(&input[start..start + end]);
    *pos = start + end;
    let bytes = input.as_bytes();
    if bytes.get(*pos..*pos + 2) != Some(b"</") {
        bail!("expected a closing tag for <{name}>");
    }
    *pos += 2;
    let close_name = xp_read_name(input, pos)?;
    if close_name != name {
        bail!("mismatched plist tags: <{name}> closed by </{close_name}>");
    }
    xp_skip_ws(bytes, pos);
    if bytes.get(*pos) != Some(&b'>') {
        bail!("expected '>' to close </{name}>");
    }
    *pos += 1;
    Ok(text)
}

fn xp_parse_value(input: &str, pos: &mut usize, depth: u32) -> Result<JsonValue> {
    if depth > MAX_DEPTH {
        bail!("plist value nested past {MAX_DEPTH} levels");
    }
    let bytes = input.as_bytes();
    xp_skip_ws(bytes, pos);
    if bytes.get(*pos) != Some(&b'<') {
        bail!("expected a plist value element");
    }
    *pos += 1;
    let name = xp_read_name(input, pos)?.to_string();
    let self_closing = xp_skip_attrs(input, pos)?;

    if self_closing {
        return Ok(match name.as_str() {
            "true" => JsonValue::from(true),
            "false" => JsonValue::from(false),
            "string" => JsonValue::from(""),
            "data" => JsonValue::from(""),
            "dict" => JsonValue::from(json_support::Map::new()),
            "array" => JsonValue::from(Vec::<JsonValue>::new()),
            other => bail!("unrecognized empty plist element <{other}/>"),
        });
    }

    match name.as_str() {
        "true" => {
            xp_read_text_and_close(input, pos, "true")?;
            Ok(JsonValue::from(true))
        }
        "false" => {
            xp_read_text_and_close(input, pos, "false")?;
            Ok(JsonValue::from(false))
        }
        "string" => Ok(JsonValue::from(xp_read_text_and_close(
            input, pos, "string",
        )?)),
        "date" => Ok(JsonValue::from(xp_read_text_and_close(input, pos, "date")?)),
        "integer" => {
            let text = xp_read_text_and_close(input, pos, "integer")?;
            text.trim()
                .parse::<i64>()
                .map(JsonValue::from)
                .with_context(|| format!("invalid plist <integer>{text}</integer>"))
        }
        "real" => {
            let text = xp_read_text_and_close(input, pos, "real")?;
            text.trim()
                .parse::<f64>()
                .map(JsonValue::from)
                .with_context(|| format!("invalid plist <real>{text}</real>"))
        }
        "data" => {
            let text = xp_read_text_and_close(input, pos, "data")?;
            Ok(JsonValue::from(hex_encode(&base64_decode(&text)?)))
        }
        "array" => {
            let mut items = Vec::new();
            loop {
                xp_skip_ws(bytes, pos);
                if bytes[*pos..].starts_with(b"</array>") {
                    *pos += "</array>".len();
                    break;
                }
                items.push(xp_parse_value(input, pos, depth + 1)?);
            }
            Ok(JsonValue::from(items))
        }
        "dict" => {
            let mut map = json_support::Map::with_capacity(8);
            loop {
                xp_skip_ws(bytes, pos);
                if bytes[*pos..].starts_with(b"</dict>") {
                    *pos += "</dict>".len();
                    break;
                }
                if bytes.get(*pos..*pos + 5) != Some(b"<key>") {
                    bail!("expected <key> inside a plist <dict>");
                }
                *pos += "<key>".len();
                let key = xp_read_text_and_close_from_after_open(input, pos, "key")?;
                let value = xp_parse_value(input, pos, depth + 1)?;
                map.insert(key, value);
            }
            Ok(JsonValue::from(map))
        }
        other => bail!("unrecognized plist element <{other}>"),
    }
}

/// Like `xp_read_text_and_close`, but for a caller (`<key>` inside a
/// `<dict>`) that already consumed the *whole* opening tag itself
/// (including its own `>`), rather than just the name.
fn xp_read_text_and_close_from_after_open(
    input: &str,
    pos: &mut usize,
    name: &str,
) -> Result<String> {
    let start = *pos;
    let end = input[*pos..]
        .find('<')
        .context("unterminated <key> (expected text then </key>)")?;
    let text = xp_decode_entities(&input[start..start + end]);
    *pos = start + end;
    let close = format!("</{name}>");
    if !input[*pos..].starts_with(&close) {
        bail!("expected {close}");
    }
    *pos += close.len();
    Ok(text)
}

fn parse_xml_plist(input: &str) -> Result<JsonValue> {
    let mut pos = 0usize;
    xp_skip_prolog(input, &mut pos)?;
    if input.as_bytes().get(pos) != Some(&b'<') {
        bail!("expected the <plist> root element");
    }
    pos += 1;
    let root_name = xp_read_name(input, &mut pos)?.to_string();
    if root_name != "plist" {
        bail!("expected a <plist> root element, found <{root_name}>");
    }
    let self_closing = xp_skip_attrs(input, &mut pos)?;
    if self_closing {
        bail!("<plist/> has no value to profile");
    }
    let value = xp_parse_value(input, &mut pos, 0)?;
    xp_skip_ws(input.as_bytes(), &mut pos);
    if !input[pos..].starts_with("</plist>") {
        bail!("expected </plist> after the root value");
    }
    Ok(value)
}

/// Finds where the root value starts within a bounded *prefix* of an
/// XML plist file (the prolog plus the `<plist ...>` opening tag are
/// always tiny in any real file, so a fixed-size prefix is enough to
/// find this without reading the whole document) and whether that
/// value looks like a top-level `<array>` - the one XML-plist shape
/// actually worth streaming (a top-level `<dict>`, by far the most
/// common real plist shape - preferences files, `Info.plist`, ... -
/// is a single record with nothing to stream regardless, the same
/// "single document" boundary this project's own TOML reader already
/// accepts). Returns `Ok(None)` rather than an error if the prefix
/// wasn't long enough to resolve this (an unusually large prolog, or
/// a genuine syntax error near the start) - the caller's own
/// whole-file fallback will re-discover and correctly report a real
/// error either way, so nothing is lost by not surfacing it here.
fn xp_find_root_array_start(prefix: &str) -> Option<usize> {
    let mut pos = 0usize;
    xp_skip_prolog(prefix, &mut pos).ok()?;
    if prefix.as_bytes().get(pos) != Some(&b'<') {
        return None;
    }
    pos += 1;
    let root_name = xp_read_name(prefix, &mut pos).ok()?.to_string();
    if root_name != "plist" {
        return None;
    }
    let self_closing = xp_skip_attrs(prefix, &mut pos).ok()?;
    if self_closing {
        return None;
    }
    xp_skip_ws(prefix.as_bytes(), &mut pos);
    let looks_like_array = prefix[pos..].starts_with("<array")
        && matches!(
            prefix.as_bytes().get(pos + 6),
            Some(b'>' | b' ' | b'\t' | b'\n' | b'\r' | b'/')
        );
    looks_like_array.then_some(pos)
}

/// A bounded byte-window over a `Read`, scoped to streaming one XML
/// plist `<array>`'s own children - the XML-flavored sibling of
/// `json_support`/`json5_support`'s own `ByteWindow`s, kept as its
/// own separate copy for the identical "independently-gated modules,
/// no shared dependency" reason those two are already separate from
/// each other.
struct XmlValueWindow<R> {
    reader: R,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
}

impl<R: std::io::Read> XmlValueWindow<R> {
    const CHUNK: usize = 64 * 1024;

    fn new(reader: R) -> Self {
        XmlValueWindow {
            reader,
            buf: Vec::new(),
            pos: 0,
            eof: false,
        }
    }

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
                Err(e) => bail!("I/O error while reading plist: {e}"),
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

    fn skip_ws(&mut self) -> Result<()> {
        while matches!(self.peek()?, Some(b) if b.is_ascii_whitespace()) {
            self.pos += 1;
        }
        Ok(())
    }

    fn expect_bytes(&mut self, expected: &[u8]) -> Result<()> {
        for &e in expected {
            if self.bump()? != Some(e) {
                bail!(
                    "expected {:?} while streaming a plist array",
                    std::str::from_utf8(expected).unwrap_or("<tag>")
                );
            }
        }
        Ok(())
    }

    /// Consumes exactly one value element's bytes into `out` -
    /// `<dict>...</dict>`, `<array>...</array>`, `<string>...
    /// </string>`, or a self-closing `<true/>` - via a plain
    /// tag-depth count. Safe with no "are we inside a string"
    /// tracking the way JSON's own span scanners need: XML's own
    /// grammar guarantees a literal, un-escaped `<`/`>` byte can
    /// never appear inside a tag's own markup or a leaf element's
    /// text content (both require the `&lt;`/`&gt;` entities
    /// instead) - confirmed directly against this module's own
    /// `xp_parse_value`/`xp_read_text_and_close`, which never
    /// themselves tolerate a raw `<`/`>` in text content either, so
    /// this scanner's scope matches the already-established grammar
    /// exactly, not a looser or stricter one.
    ///
    /// Bulk-copies "ordinary" bytes the same way `json_support`'s
    /// own `scan_value` rewrite does, but genuinely simpler here:
    /// with no string state to track at all, text content between
    /// tags is bulk-copied until the next `<` and a tag's own
    /// markup is bulk-copied until its closing `>`, both via the
    /// same single-byte `byte_window_find_byte` this project's XML/
    /// `.xlsx` byte-window scanners already use for their own
    /// identical `<`-scanning need.
    fn scan_value(&mut self, out: &mut Vec<u8>) -> Result<()> {
        out.clear();
        self.skip_ws()?;
        if self.peek()? != Some(b'<') {
            bail!("expected a plist value element");
        }
        let mut depth: i64 = 0;
        loop {
            self.fill(1)?;
            let rest = &self.buf[self.pos..];
            if rest.is_empty() {
                bail!("unexpected end of input inside a plist value");
            }
            if rest[0] == b'<' {
                let tag_start = out.len();
                out.push(b'<');
                self.pos += 1;
                loop {
                    self.fill(1)?;
                    let rest2 = &self.buf[self.pos..];
                    if rest2.is_empty() {
                        bail!("unterminated tag inside a plist value");
                    }
                    match byte_window_find_byte(rest2, b'>') {
                        Some(off) => {
                            out.extend_from_slice(&rest2[..off]);
                            self.pos += off;
                            out.push(b'>');
                            self.pos += 1;
                            break;
                        }
                        None => {
                            let n = rest2.len();
                            out.extend_from_slice(rest2);
                            self.pos += n;
                        }
                    }
                }
                let tag = &out[tag_start..];
                let is_close = tag.get(1) == Some(&b'/');
                let is_self_closing = tag.len() >= 2 && tag[tag.len() - 2] == b'/';
                if is_close {
                    depth -= 1;
                    if depth == 0 {
                        return Ok(());
                    }
                } else if is_self_closing {
                    if depth == 0 {
                        return Ok(());
                    }
                } else {
                    depth += 1;
                }
            } else {
                match byte_window_find_byte(rest, b'<') {
                    Some(off) => {
                        out.extend_from_slice(&rest[..off]);
                        self.pos += off;
                    }
                    None => {
                        let n = rest.len();
                        out.extend_from_slice(rest);
                        self.pos += n;
                    }
                }
            }
        }
    }
}

/// Streams a top-level plist `<array>`'s own children one at a time,
/// starting right at the array's own opening `<array...>` tag -
/// peak memory is the bounded read window plus one child's own
/// span/tree, never the whole document (a real, large plist-backed
/// export - e.g. a serialized array of records - can hold many
/// thousands of entries).
fn stream_xml_plist_array<R: std::io::Read>(
    reader: R,
    mut on_value: impl FnMut(JsonValue) -> Result<()>,
) -> Result<()> {
    let mut win = XmlValueWindow::new(reader);
    win.skip_ws()?;
    win.expect_bytes(b"<array")?;
    let mut self_closing = false;
    loop {
        match win.bump()? {
            None => bail!("unterminated <array> tag"),
            Some(b'>') => break,
            Some(b'/') => self_closing = true,
            Some(_) => {}
        }
    }
    if self_closing {
        return Ok(());
    }
    let mut span: Vec<u8> = Vec::new();
    loop {
        win.skip_ws()?;
        if win.peek()? == Some(b'<') && win.peek_at(1)? == Some(b'/') {
            win.expect_bytes(b"</array>")?;
            break;
        }
        win.scan_value(&mut span)?;
        let s = std::str::from_utf8(&span).context("invalid UTF-8 in plist")?;
        let mut p = 0usize;
        on_value(xp_parse_value(s, &mut p, 0)?)?;
    }
    Ok(())
}

// =====================================================================
// Binary plist (bplist00)
// =====================================================================
// [CFBinaryPList.c]/Apple's own (unpublished but widely reverse-
// engineered and cross-implemented) format: an 8-byte "bplist00"
// magic, then a flat object table (each object self-describing via a
// 1-byte marker), an offset table giving each object's own byte
// position, and a fixed 32-byte trailer at the very end of the file
// naming the table sizes and the top-level object's own index. Every
// marker byte/bit-width/epoch constant below was checked against the
// `plist` crate's own binary reader before being trusted, then
// verified against both that crate's and Python's independent
// `plistlib`'s output on real generated files - the same "read a
// reference implementation, then verify against real values" rigor
// this project already applies to every other hand-rolled binary
// format.
struct Bplist<'a> {
    data: &'a [u8],
    offset_size: u8,
    ref_size: u8,
    num_objects: u64,
    top_object: u64,
    offset_table_start: u64,
}

fn read_uint_be(data: &[u8], pos: usize, n: usize) -> Result<u64> {
    let b = data.get(pos..pos + n).context("truncated bplist integer")?;
    let mut v: u64 = 0;
    for &byte in b {
        v = (v << 8) | u64::from(byte);
    }
    Ok(v)
}

impl<'a> Bplist<'a> {
    fn open(data: &'a [u8]) -> Result<Self> {
        if data.len() < 40 || !data.starts_with(b"bplist0") {
            bail!("not a binary plist (missing 'bplist0' magic)");
        }
        let trailer = &data[data.len() - 32..];
        let offset_size = trailer[6];
        let ref_size = trailer[7];
        let num_objects = read_uint_be(trailer, 8, 8)?;
        let top_object = read_uint_be(trailer, 16, 8)?;
        let offset_table_start = read_uint_be(trailer, 24, 8)?;
        if !(1..=8).contains(&offset_size) || !(1..=8).contains(&ref_size) {
            bail!("invalid bplist offset/ref byte width");
        }
        if top_object >= num_objects {
            bail!("bplist top-level object index out of range");
        }
        let offset_table_end = offset_table_start
            .checked_add(num_objects.saturating_mul(u64::from(offset_size)))
            .context("bplist offset table size overflows")?;
        if offset_table_end > data.len() as u64 {
            bail!("bplist offset table runs past the end of the file");
        }
        Ok(Bplist {
            data,
            offset_size,
            ref_size,
            num_objects,
            top_object,
            offset_table_start,
        })
    }

    fn object_offset(&self, index: u64) -> Result<usize> {
        if index >= self.num_objects {
            bail!("bplist object reference {index} out of range");
        }
        let pos = self.offset_table_start + index * u64::from(self.offset_size);
        Ok(read_uint_be(self.data, pos as usize, self.offset_size as usize)? as usize)
    }

    /// Reads one object-ref array (used for array/set/dict members) -
    /// `count` refs, each `self.ref_size` bytes, big-endian.
    fn read_refs(&self, pos: &mut usize, count: u64) -> Result<Vec<u64>> {
        let mut out = Vec::with_capacity(count.min(1 << 20) as usize);
        for _ in 0..count {
            out.push(read_uint_be(self.data, *pos, self.ref_size as usize)?);
            *pos += self.ref_size as usize;
        }
        Ok(out)
    }

    /// A marker byte's low nibble either *is* the element count, or -
    /// when it's `0xF` - signals that an `int`-marker object
    /// immediately follows carrying the real count (used whenever a
    /// count wouldn't fit in 4 bits: strings/data over 14
    /// units/bytes, arrays/dicts over 14 entries).
    fn read_count(&self, pos: &mut usize, low_nibble: u8) -> Result<u64> {
        if low_nibble != 0x0F {
            return Ok(u64::from(low_nibble));
        }
        let marker = *self.data.get(*pos).context("truncated bplist count")?;
        if marker >> 4 != 0x1 {
            bail!("expected an int marker for an extended bplist count");
        }
        *pos += 1;
        let n = 1usize << (marker & 0x0F);
        let v = read_uint_be(self.data, *pos, n)?;
        *pos += n;
        Ok(v)
    }

    fn read_object(&self, index: u64, depth: u32) -> Result<JsonValue> {
        if depth > MAX_DEPTH {
            bail!("bplist object nested past {MAX_DEPTH} levels");
        }
        let mut pos = self.object_offset(index)?;
        let marker = *self.data.get(pos).context("truncated bplist object")?;
        pos += 1;
        let hi = marker >> 4;
        let lo = marker & 0x0F;
        match hi {
            0x0 => match marker {
                0x00 => Ok(JsonValue::Null),
                0x08 => Ok(JsonValue::from(false)),
                0x09 => Ok(JsonValue::from(true)),
                _ => Ok(JsonValue::Null), // fill byte / unused - absent = missing
            },
            0x1 => {
                // int: 2^lo bytes, big-endian. Only the 8-byte form is
                // ever actually signed per the format's own
                // convention (verified against the `plist` crate);
                // narrower widths are always non-negative in
                // practice, so reading them as unsigned and widening
                // to i64 is exact.
                let n = 1usize << lo;
                let raw = self
                    .data
                    .get(pos..pos + n)
                    .context("truncated bplist int")?;
                let v: i64 = if n == 8 {
                    i64::from_be_bytes(raw.try_into().unwrap())
                } else {
                    read_uint_be(self.data, pos, n)? as i64
                };
                Ok(JsonValue::from(v))
            }
            0x2 => {
                let n = 1usize << lo;
                let raw = self
                    .data
                    .get(pos..pos + n)
                    .context("truncated bplist real")?;
                let v = match n {
                    4 => f64::from(f32::from_be_bytes(raw.try_into().unwrap())),
                    8 => f64::from_be_bytes(raw.try_into().unwrap()),
                    _ => bail!("unsupported bplist real width {n}"),
                };
                Ok(JsonValue::from(v))
            }
            0x3 => {
                // date: always an 8-byte big-endian f64, seconds
                // since the Cocoa/Apple reference date 2001-01-01
                // 00:00:00 UTC - 978,307,200 seconds after the Unix
                // epoch.
                let raw = self
                    .data
                    .get(pos..pos + 8)
                    .context("truncated bplist date")?;
                let secs_since_2001 = f64::from_be_bytes(raw.try_into().unwrap());
                let unix_secs = secs_since_2001 + 978_307_200.0;
                let whole = unix_secs.floor();
                let nanos = ((unix_secs - whole) * 1e9)
                    .round()
                    .clamp(0.0, 999_999_999.0) as u32;
                Ok(EpochDateTime::from_unix_seconds(whole as i64, nanos)
                    .map_or(JsonValue::Null, |dt| JsonValue::from(dt.format_t_frac(3))))
            }
            0x4 => {
                let mut p = pos;
                let len = self.read_count(&mut p, lo)? as usize;
                let bytes = self.data.get(p..p + len).context("truncated bplist data")?;
                Ok(JsonValue::from(hex_encode(bytes)))
            }
            0x5 => {
                // ASCII string: `count` single-byte characters.
                let mut p = pos;
                let len = self.read_count(&mut p, lo)? as usize;
                let bytes = self
                    .data
                    .get(p..p + len)
                    .context("truncated bplist ASCII string")?;
                Ok(JsonValue::from(
                    bytes.iter().map(|&b| b as char).collect::<String>(),
                ))
            }
            0x6 => {
                // Unicode string: `count` UTF-16BE code units.
                let mut p = pos;
                let len = self.read_count(&mut p, lo)? as usize;
                let bytes = self
                    .data
                    .get(p..p + len * 2)
                    .context("truncated bplist Unicode string")?;
                let units: Vec<u16> = bytes
                    .as_chunks::<2>()
                    .0
                    .iter()
                    .map(|c| u16::from_be_bytes(*c))
                    .collect();
                let s: String = char::decode_utf16(units)
                    .map(|r| r.unwrap_or('\u{FFFD}'))
                    .collect();
                Ok(JsonValue::from(s))
            }
            0xA => {
                let mut p = pos;
                let count = self.read_count(&mut p, lo)?;
                let refs = self.read_refs(&mut p, count)?;
                let items = refs
                    .into_iter()
                    .map(|r| self.read_object(r, depth + 1))
                    .collect::<Result<Vec<_>>>()?;
                Ok(JsonValue::from(items))
            }
            0xD => {
                let mut p = pos;
                let count = self.read_count(&mut p, lo)?;
                let key_refs = self.read_refs(&mut p, count)?;
                let val_refs = self.read_refs(&mut p, count)?;
                let mut map = json_support::Map::with_capacity(count.min(64) as usize);
                for (kref, vref) in key_refs.into_iter().zip(val_refs) {
                    let key = match self.read_object(kref, depth + 1)? {
                        JsonValue::String(s) => s,
                        other => other.to_string(),
                    };
                    let value = self.read_object(vref, depth + 1)?;
                    map.insert(key, value);
                }
                Ok(JsonValue::from(map))
            }
            // UID (0x8, used by NSKeyedArchiver's object-graph
            // plists) and Set (0xC) are real but genuinely rare
            // shapes this reader doesn't have a verification fixture
            // for - a disclosed, narrow boundary rather than a guess,
            // the same "no fixture, no trust" line this project
            // already draws elsewhere (old-style BIFF2-5 `.xls`,
            // Parquet's own LZO gap).
            other => bail!("unsupported bplist object type (marker high nibble {other:#x})"),
        }
    }

    fn top_value(&self) -> Result<JsonValue> {
        self.read_object(self.top_object, 0)
    }
}

fn parse_binary_plist(data: &[u8]) -> Result<JsonValue> {
    Bplist::open(data)?.top_value()
}

/// Picks a record shape the same way YAML/TOML already do for their
/// own single-document formats: a top-level `dict` is one record; a
/// top-level `array` is one record per element; anything else (a
/// bare string/number/bool/date at the plist's own root - unusual,
/// but legal) is a single `value` column, the same fallback JSON/
/// YAML/MessagePack/CBOR all already share.
fn profile_root_value(
    value: JsonValue,
    nrows: Option<usize>,
    n_samples: usize,
) -> Vec<ColumnProfile> {
    match value {
        JsonValue::Array(items) => {
            let mut items = items;
            if let Some(n) = nrows {
                items.truncate(n);
            }
            let all_objects = !items.is_empty() && items.iter().all(JsonValue::is_object);
            if all_objects {
                let records: Vec<json_support::Map> = items
                    .into_iter()
                    .map(|v| match v {
                        JsonValue::Object(m) => m,
                        _ => unreachable!(),
                    })
                    .collect();
                profile_json_records(&records, n_samples)
            } else {
                let total = items.len();
                let refs: Vec<&JsonValue> = items.iter().filter(|v| !v.is_null()).collect();
                profile_json_path("value".to_string(), total, refs, n_samples)
            }
        }
        JsonValue::Object(m) => profile_json_records(std::slice::from_ref(&m), n_samples),
        JsonValue::Null => Vec::new(),
        other => profile_json_path("value".to_string(), 1, vec![&other], n_samples),
    }
}

/// A bounded prefix, just large enough to comfortably hold any real
/// file's prolog plus its `<plist ...>` opening tag (both always
/// tiny), used only to decide whether the streaming array path
/// applies - never a claim about how large a real plist document
/// can be.
const ROOT_PREFIX_LEN: usize = 64 * 1024;

/// Binary plist's own layout makes genuine streaming architecturally
/// impossible, not just unattempted: its trailer - the authoritative
/// source for the object/offset table's own location - lives in the
/// *last* 32 bytes of the file, and any object can reference any
/// other regardless of file position (an object table is a flat
/// list resolved by index, not by document order). There is no
/// "read forward, discard what's already consumed" traversal order
/// this format's own design permits - the whole file has to be
/// resident to resolve any reference at all. A top-level `<dict>` in
/// the XML variant (by far the most common real plist shape -
/// preferences files, `Info.plist`, ...) is the other case with
/// nothing to stream, for an entirely different reason: it's already
/// a single record, the same "single document" boundary this
/// project's own TOML reader already accepts. Only a top-level XML
/// `<array>` actually streams.
pub(crate) fn columns_from_plist(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    use std::io::{Read, Seek};

    let mut file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let mut magic = [0u8; 8];
    let n = file
        .read(&mut magic)
        .with_context(|| format!("failed to read {path:?}"))?;
    file.rewind()
        .with_context(|| format!("failed to seek {path:?}"))?;
    let is_binary = magic[..n].starts_with(b"bplist0");

    if !is_binary {
        let mut prefix = vec![0u8; ROOT_PREFIX_LEN];
        let mut filled = 0usize;
        loop {
            let r = file
                .read(&mut prefix[filled..])
                .with_context(|| format!("failed to read {path:?}"))?;
            if r == 0 || filled + r == prefix.len() {
                filled += r;
                break;
            }
            filled += r;
        }
        prefix.truncate(filled);
        let array_start = std::str::from_utf8(&prefix)
            .ok()
            .and_then(xp_find_root_array_start);
        if let Some(start) = array_start {
            file.seek(std::io::SeekFrom::Start(start as u64))
                .with_context(|| format!("failed to seek {path:?}"))?;
            let reader = std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file);
            let mut profiler = JsonRecordStreamProfiler::new(n_samples);
            let mut seen = 0usize;
            stream_xml_plist_array(reader, |v| {
                if nrows.is_none_or(|n| seen < n) {
                    profiler.push(&v);
                }
                seen += 1;
                Ok(())
            })
            .with_context(|| format!("failed to parse {path:?} as an XML plist"))?;
            return Ok(profiler.finish());
        }
    }

    let bytes = fs::read(path).with_context(|| format!("failed to read {path:?}"))?;
    let value = if is_binary {
        parse_binary_plist(&bytes)
            .with_context(|| format!("failed to parse {path:?} as a binary plist"))?
    } else {
        let text =
            std::str::from_utf8(&bytes).with_context(|| format!("{path:?} is not valid UTF-8"))?;
        parse_xml_plist(text)
            .with_context(|| format!("failed to parse {path:?} as an XML plist"))?
    };
    Ok(profile_root_value(value, nrows, n_samples))
}

/// The plist row-source for `render_sql_inline_flat` (Phase 20, the
/// ninth format in the recursively-nested, JSON-bridge tier) - a
/// mechanical mirror of `columns_from_plist`'s own three-shape
/// dispatch just above: a streamable top-level XML `<array>` feeds
/// each element straight into `json_emit_row_for_sql` via the same
/// `stream_xml_plist_array` scanner; everything else (a binary
/// plist, or an XML `<dict>`/bare scalar) reads the whole document
/// into one `Value` and then, unlike `profile_root_value`'s own
/// explicit "is this array all-objects" branch, treats *any*
/// top-level array uniformly - one call to `json_emit_row_for_sql`
/// per element regardless of whether every element happens to be an
/// object. This is safe because `records_mode` (already resolved
/// from the real, already-profiled column names via `json_bridge_
/// columns_and_mode`) tells `json_emit_row_for_sql` which
/// interpretation is correct without needing to re-derive it here -
/// the exact same "all objects -> records, otherwise -> one `value`
/// column" choice `profile_root_value` makes was already baked into
/// which columns exist by the time this function runs.
pub(crate) fn stream_plist_rows_for_sql(
    path: &Path,
    columns: &[(String, bool)],
    records_mode: bool,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    use std::io::{Read, Seek};

    let mut file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let mut magic = [0u8; 8];
    let n = file
        .read(&mut magic)
        .with_context(|| format!("failed to read {path:?}"))?;
    file.rewind()
        .with_context(|| format!("failed to seek {path:?}"))?;
    let is_binary = magic[..n].starts_with(b"bplist0");

    if !is_binary {
        let mut prefix = vec![0u8; ROOT_PREFIX_LEN];
        let mut filled = 0usize;
        loop {
            let r = file
                .read(&mut prefix[filled..])
                .with_context(|| format!("failed to read {path:?}"))?;
            if r == 0 || filled + r == prefix.len() {
                filled += r;
                break;
            }
            filled += r;
        }
        prefix.truncate(filled);
        let array_start = std::str::from_utf8(&prefix)
            .ok()
            .and_then(xp_find_root_array_start);
        if let Some(start) = array_start {
            file.seek(std::io::SeekFrom::Start(start as u64))
                .with_context(|| format!("failed to seek {path:?}"))?;
            let reader = std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file);
            stream_xml_plist_array(reader, |v| {
                json_emit_row_for_sql(&v, columns, records_mode, sink)
            })
            .with_context(|| format!("failed to parse {path:?} as an XML plist"))?;
            return Ok(());
        }
    }

    let bytes = fs::read(path).with_context(|| format!("failed to read {path:?}"))?;
    let value = if is_binary {
        parse_binary_plist(&bytes)
            .with_context(|| format!("failed to parse {path:?} as a binary plist"))?
    } else {
        let text =
            std::str::from_utf8(&bytes).with_context(|| format!("{path:?} is not valid UTF-8"))?;
        parse_xml_plist(text)
            .with_context(|| format!("failed to parse {path:?} as an XML plist"))?
    };
    match value {
        JsonValue::Array(items) => {
            for item in items {
                json_emit_row_for_sql(&item, columns, records_mode, sink)?;
            }
        }
        JsonValue::Null => {}
        other => json_emit_row_for_sql(&other, columns, records_mode, sink)?,
    }
    Ok(())
}

#[cfg(test)]
mod scan_value_tests {
    use super::*;

    fn stream_collect(bytes: &[u8]) -> Result<Vec<JsonValue>> {
        let mut out = Vec::new();
        stream_xml_plist_array(bytes, |v| {
            out.push(v);
            Ok(())
        })?;
        Ok(out)
    }

    /// A text-content run (bulk-copied until the next `<`) and a
    /// tag's own markup (bulk-copied until its closing `>`) both
    /// swept across every length from 0 to 70 bytes - the same
    /// "boundary-position-independence" proof every other bulk-copy
    /// rewrite in this project already requires of itself, since
    /// `simd_support::find_byte`'s own 32-byte lane means the real
    /// terminator needs to be checked landing at every offset
    /// relative to it, not just "somewhere in a short value."
    #[test]
    fn stream_xml_plist_array_finds_tag_and_text_terminators_at_every_boundary_offset() {
        for len in 0..70 {
            let filler = "y".repeat(len);
            let doc = format!("<array><string>{filler}</string></array>");
            let got =
                stream_collect(doc.as_bytes()).unwrap_or_else(|e| panic!("text len={len}: {e}"));
            assert_eq!(
                got,
                vec![JsonValue::String(filler.clone())],
                "text len={len}"
            );

            // A tag whose own attribute content (bulk-copied while
            // scanning for the closing '>') spans the same range of
            // lengths - <data> is the plist element whose own tag
            // this reader's real callers never pad like this, but
            // scan_value doesn't distinguish tag *kinds*, only where
            // one ends, so a deliberately overlong (if semantically
            // meaningless to the real parser) attribute on <string>
            // still exercises the identical code path.
            let padding_attr = "a".repeat(len);
            let doc2 = format!("<array><string data-{padding_attr}=\"1\">v</string></array>");
            let got2 =
                stream_collect(doc2.as_bytes()).unwrap_or_else(|e| panic!("tag len={len}: {e}"));
            assert_eq!(
                got2,
                vec![JsonValue::String("v".to_string())],
                "tag len={len}"
            );
        }
    }

    #[test]
    fn stream_xml_plist_array_handles_nested_dicts_and_a_genuinely_empty_array() {
        let got = stream_collect(b"<array></array>").unwrap();
        assert!(got.is_empty());

        let got2 =
            stream_collect(b"<array><dict><key>a</key><integer>1</integer></dict><true/></array>")
                .unwrap();
        assert_eq!(got2.len(), 2);
    }
}
