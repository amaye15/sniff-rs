
use super::*;

const MAX_XML_DEPTH: usize = 512;

struct XmlElement {
    name: String,
    attrs: Vec<(String, String)>,
    children: Vec<XmlElement>,
    text: String,
}

fn xml_decode_entities(s: &str) -> String {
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
        let rest: String = chars.clone().take_while(|&c| c != ';').collect();
        let consumed = rest.len() + 1; // + the trailing ';'
        let replacement = match rest.as_str() {
            "lt" => Some('<'),
            "gt" => Some('>'),
            "amp" => Some('&'),
            "apos" => Some('\''),
            "quot" => Some('"'),
            _ if rest.starts_with("#x") || rest.starts_with("#X") => {
                u32::from_str_radix(&rest[2..], 16)
                    .ok()
                    .and_then(char::from_u32)
            }
            _ if rest.starts_with('#') => rest[1..].parse::<u32>().ok().and_then(char::from_u32),
            _ => None,
        };
        match replacement {
            Some(ch) => {
                out.push(ch);
                for _ in 0..consumed {
                    chars.next();
                }
            }
            None => out.push(c), // not a recognized entity - keep the '&' literally
        }
    }
    out
}

/// Strips a namespace prefix (everything up to and including the
/// first `:`) from an element or attribute name - see this module's
/// own doc comment for why this is a deliberate stand-in for real
/// URI-based namespace resolution, not an oversight.
fn xml_strip_prefix(name: String) -> String {
    match name.find(':') {
        Some(i) => name[i + 1..].to_string(),
        None => name,
    }
}

// The parser scans `input.as_bytes()` with a byte cursor rather than
// first materializing a `Vec<char>` (4 bytes per char, plus a full
// copy of the whole document, before parsing even begins - the exact
// bug `parse_csv` was already fixed for). Every structural character
// XML markup cares about (`<`, `>`, `/`, `=`, quotes, ASCII
// whitespace, and the `<!--`/`]]>`/`<![CDATA[`/... delimiters) is
// single-byte ASCII, and a UTF-8 continuation byte is always
// `>= 0x80`, so a byte scan can never stop mid-character - every
// cursor position a span is sliced at is a valid `&str` boundary, so
// `&input[start..pos]` is always sound. (XML's own significant-
// whitespace set in markup is ASCII-only - `#x20 #x9 #xD #xA` - so
// `is_ascii_whitespace` is the right test, not `char::is_whitespace`.)

fn xml_skip_ws(bytes: &[u8], pos: &mut usize) {
    while bytes.get(*pos).is_some_and(u8::is_ascii_whitespace) {
        *pos += 1;
    }
}

fn xml_starts_with(bytes: &[u8], pos: usize, needle: &str) -> bool {
    bytes
        .get(pos..)
        .is_some_and(|rest| rest.starts_with(needle.as_bytes()))
}

fn xml_skip_until(bytes: &[u8], pos: &mut usize, needle: &str) -> Result<()> {
    while !xml_starts_with(bytes, *pos, needle) {
        if *pos >= bytes.len() {
            bail!("unterminated XML construct (expected {needle:?})");
        }
        *pos += 1;
    }
    *pos += needle.len();
    Ok(())
}

/// Skips whitespace, comments, processing instructions (including the
/// leading `<?xml ... ?>` declaration), and DOCTYPE declarations. A
/// DOCTYPE with an internal subset (`<!DOCTYPE svg [ <!ENTITY ... > ]>`,
/// occasionally emitted by SVG-authoring tools) needs its own
/// `]`-then-`>` skip rather than a naive skip-to-first-`>`, since the
/// internal subset's own declarations can themselves contain `>`
/// characters well before the DOCTYPE's real closing one.
fn xml_skip_misc(bytes: &[u8], pos: &mut usize) -> Result<()> {
    loop {
        xml_skip_ws(bytes, pos);
        if xml_starts_with(bytes, *pos, "<!--") {
            xml_skip_until(bytes, pos, "-->")?;
        } else if xml_starts_with(bytes, *pos, "<?") {
            xml_skip_until(bytes, pos, "?>")?;
        } else if xml_starts_with(bytes, *pos, "<!") {
            let has_internal_subset = {
                let mut p = *pos;
                while bytes.get(p).is_some_and(|&b| b != b'>' && b != b'[') {
                    p += 1;
                }
                bytes.get(p) == Some(&b'[')
            };
            if has_internal_subset {
                xml_skip_until(bytes, pos, "]")?;
                xml_skip_ws(bytes, pos);
            }
            xml_skip_until(bytes, pos, ">")?;
        } else {
            return Ok(());
        }
    }
}

fn xml_parse_name<'a>(input: &'a str, pos: &mut usize) -> Result<&'a str> {
    let bytes = input.as_bytes();
    let start = *pos;
    while bytes
        .get(*pos)
        .is_some_and(|&b| !b.is_ascii_whitespace() && b != b'>' && b != b'/' && b != b'=')
    {
        *pos += 1;
    }
    if *pos == start {
        bail!("expected an XML name");
    }
    Ok(&input[start..*pos])
}

/// Parses attributes, stripping a namespace prefix from each name
/// and dropping `xmlns`/`xmlns:*` declarations entirely (they're
/// namespace bindings, not regular attribute data - see this
/// module's own doc comment).
fn xml_parse_attrs(input: &str, pos: &mut usize) -> Result<Vec<(String, String)>> {
    let bytes = input.as_bytes();
    let mut attrs = Vec::new();
    loop {
        xml_skip_ws(bytes, pos);
        match bytes.get(*pos) {
            Some(b'/') | Some(b'>') | None => return Ok(attrs),
            _ => {}
        }
        let name = xml_parse_name(input, pos)?;
        xml_skip_ws(bytes, pos);
        if bytes.get(*pos) != Some(&b'=') {
            bail!("expected '=' after attribute name '{name}'");
        }
        *pos += 1;
        xml_skip_ws(bytes, pos);
        let quote = match bytes.get(*pos) {
            Some(&q @ (b'"' | b'\'')) => q,
            _ => bail!("expected a quoted attribute value for '{name}'"),
        };
        *pos += 1;
        let start = *pos;
        while bytes.get(*pos).is_some_and(|&b| b != quote) {
            *pos += 1;
        }
        if *pos >= bytes.len() {
            bail!("unterminated attribute value for '{name}'");
        }
        let raw = &input[start..*pos];
        *pos += 1; // closing quote
        if name == "xmlns" || name.starts_with("xmlns:") {
            continue;
        }
        attrs.push((xml_strip_prefix(name.to_string()), xml_decode_entities(raw)));
    }
}

/// Parses one element (and everything nested inside it) starting at
/// `<`. `depth` is this element's own nesting level (the root is 1);
/// exceeding `MAX_XML_DEPTH` bails cleanly before recursing further,
/// the structural depth guard this module's own doc comment
/// describes.
fn xml_parse_element(input: &str, pos: &mut usize, depth: usize) -> Result<XmlElement> {
    if depth > MAX_XML_DEPTH {
        bail!("more than {MAX_XML_DEPTH} levels of nested XML elements");
    }
    let bytes = input.as_bytes();
    if bytes.get(*pos) != Some(&b'<') {
        bail!("expected '<' to start an element");
    }
    *pos += 1;
    let name = xml_strip_prefix(xml_parse_name(input, pos)?.to_string());
    let attrs = xml_parse_attrs(input, pos)?;
    xml_skip_ws(bytes, pos);

    if xml_starts_with(bytes, *pos, "/>") {
        *pos += 2;
        return Ok(XmlElement {
            name,
            attrs,
            children: Vec::new(),
            text: String::new(),
        });
    }
    if bytes.get(*pos) != Some(&b'>') {
        bail!("expected '>' or '/>' to close the start tag for '{name}'");
    }
    *pos += 1;

    let mut children = Vec::new();
    let mut text = String::new();
    loop {
        if *pos >= bytes.len() {
            bail!("unexpected end of XML inside element '{name}'");
        }
        if xml_starts_with(bytes, *pos, "<![CDATA[") {
            *pos += "<![CDATA[".len();
            let start = *pos;
            xml_skip_until(bytes, pos, "]]>")?;
            let end = *pos - "]]>".len();
            text.push_str(&input[start..end]);
        } else if xml_starts_with(bytes, *pos, "<!--") {
            xml_skip_until(bytes, pos, "-->")?;
        } else if xml_starts_with(bytes, *pos, "<?") {
            xml_skip_until(bytes, pos, "?>")?;
        } else if xml_starts_with(bytes, *pos, "</") {
            *pos += 2;
            let close_name = xml_parse_name(input, pos)?;
            let close_matches = xml_strip_prefix(close_name.to_string()) == name;
            xml_skip_ws(bytes, pos);
            if bytes.get(*pos) != Some(&b'>') {
                bail!("expected '>' to close end tag '</{close_name}>'");
            }
            *pos += 1;
            if !close_matches {
                bail!("mismatched XML tags: '<{name}>' closed by '</{close_name}>'");
            }
            return Ok(XmlElement {
                name,
                attrs,
                children,
                text,
            });
        } else if bytes[*pos] == b'<' {
            children.push(xml_parse_element(input, pos, depth + 1)?);
        } else {
            let start = *pos;
            while bytes.get(*pos).is_some_and(|&b| b != b'<') {
                *pos += 1;
            }
            text.push_str(&xml_decode_entities(&input[start..*pos]));
        }
    }
}

fn xml_parse(input: &str) -> Result<XmlElement> {
    let bytes = input.as_bytes();
    let mut pos = 0;
    xml_skip_misc(bytes, &mut pos)?;
    let root = xml_parse_element(input, &mut pos, 1)?;
    xml_skip_misc(bytes, &mut pos)?;
    Ok(root)
}

fn xml_element_to_json(el: &XmlElement) -> JsonValue {
    // Build the field list in one pass with an `&str -> index` map so
    // repeated same-name children pool into an array in O(1) each,
    // rather than the old `HashMap<String, Vec<_>>` + separate
    // order-tracking `Vec` + two `child.name.clone()`s per child, then
    // an O(distinct^2) run of `Map::insert`s. The map keys borrow
    // `el.children`, never `fields`, so there's no borrow conflict
    // with mutating `fields[i]`.
    let mut fields: Vec<(String, JsonValue)> = Vec::new();
    let mut index: HashMap<&str, usize, FxBuildHasher> = HashMap::default();

    for (k, v) in &el.attrs {
        fields.push((format!("@{k}"), JsonValue::String(v.clone())));
    }

    for child in &el.children {
        let cv = xml_element_to_json(child);
        match index.get(child.name.as_str()) {
            Some(&i) => match &mut fields[i].1 {
                JsonValue::Array(arr) => arr.push(cv),
                slot => {
                    let first = std::mem::replace(slot, JsonValue::Null);
                    *slot = JsonValue::Array(vec![first, cv]);
                }
            },
            None => {
                index.insert(child.name.as_str(), fields.len());
                fields.push((child.name.clone(), cv));
            }
        }
    }

    let text = el.text.trim();
    if !text.is_empty() {
        if fields.is_empty() {
            return JsonValue::String(text.to_string());
        }
        fields.push(("#text".to_string(), JsonValue::String(text.to_string())));
    }

    if fields.is_empty() {
        JsonValue::Null
    } else {
        // `FromIterator for Map` de-dups last-wins (only relevant for
        // malformed input - a repeated attribute, or a child tag
        // literally named like an `@attr`); the common case is all
        // unique and just appends.
        JsonValue::Object(fields.into_iter().collect())
    }
}

/// Parses one element (`<name ...>...</name>` or `<name/>`) from a
/// complete byte span already carved out by `stream_xml_records`'s
/// scanner, at `start_depth` (2 - a root child's depth in the
/// whole-document parse) so the `MAX_XML_DEPTH` guard fires at exactly
/// the same nesting a DOM parse would.
fn xml_parse_one_element(span: &str, start_depth: usize) -> Result<XmlElement> {
    let bytes = span.as_bytes();
    let mut pos = 0;
    xml_skip_misc(bytes, &mut pos)?;
    xml_parse_element(span, &mut pos, start_depth)
}

/// A bounded byte-window over a `Read` for the XML record scanner -
/// keeps at most one 64 KiB refill of unconsumed bytes plus whatever
/// the current element's span needs, discarding the consumed prefix.
struct XmlWindow<R> {
    reader: R,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
}

impl<R: std::io::Read> XmlWindow<R> {
    const CHUNK: usize = 64 * 1024;

    fn new(reader: R) -> Self {
        XmlWindow {
            reader,
            buf: Vec::new(),
            pos: 0,
            eof: false,
        }
    }

    /// Makes at least `need` unconsumed bytes available if the stream
    /// isn't exhausted (used both for a single `peek` - `need` 1 - and
    /// for multi-byte `starts_with` lookahead).
    fn ensure(&mut self, need: usize) -> Result<()> {
        while self.buf.len() - self.pos < need && !self.eof {
            if self.pos > 0 {
                self.buf.drain(..self.pos);
                self.pos = 0;
            }
            let start = self.buf.len();
            self.buf.resize(start + Self::CHUNK, 0);
            let n = self
                .reader
                .read(&mut self.buf[start..])
                .context("I/O error while reading XML")?;
            self.buf.truncate(start + n);
            if n == 0 {
                self.eof = true;
            }
        }
        Ok(())
    }

    fn peek(&mut self) -> Result<Option<u8>> {
        self.ensure(1)?;
        Ok(self.buf.get(self.pos).copied())
    }

    fn bump(&mut self, out: &mut Vec<u8>) -> Result<Option<u8>> {
        let b = self.peek()?;
        if let Some(b) = b {
            out.push(b);
            self.pos += 1;
        }
        Ok(b)
    }

    /// Advances past `n` bytes, appending them to `out`.
    fn take(&mut self, n: usize, out: &mut Vec<u8>) -> Result<()> {
        for _ in 0..n {
            if self.bump(out)?.is_none() {
                bail!("unexpected end of XML");
            }
        }
        Ok(())
    }

    fn starts_with(&mut self, needle: &str) -> Result<bool> {
        self.ensure(needle.len())?;
        Ok(self.buf[self.pos..].starts_with(needle.as_bytes()))
    }

    fn skip_ws(&mut self) -> Result<()> {
        while self.peek()?.is_some_and(|b| b.is_ascii_whitespace()) {
            self.pos += 1;
        }
        Ok(())
    }

    /// Copies bytes into `out` up to (not including) the next `<`,
    /// refilling as needed - a bulk `extend_from_slice` per resident
    /// run instead of one `bump` call (and its nested `peek`/`ensure`)
    /// per byte. Text content between XML tags is typically one long
    /// uninterrupted run, so this is the same "batch the common case"
    /// idea `parse_csv`'s own `InField` rewrite already applied for
    /// exactly this reason - a real, profiler-confirmed hot loop on a
    /// large real XML file (mostly text-element content). Never
    /// observes a partial multi-byte UTF-8 sequence as a false match,
    /// since `<` is single-byte ASCII and a continuation byte is
    /// always `0x80..=0xBF` - the same reasoning `parse_csv`'s own
    /// byte-level scan already relies on.
    fn copy_until_lt(&mut self, out: &mut Vec<u8>) -> Result<()> {
        loop {
            self.ensure(1)?;
            let rest = &self.buf[self.pos..];
            if rest.is_empty() {
                return Ok(()); // EOF - the caller's own peek() sees it next
            }
            match byte_window_find_byte(rest, b'<') {
                Some(off) => {
                    out.extend_from_slice(&rest[..off]);
                    self.pos += off;
                    return Ok(());
                }
                None => {
                    let n = rest.len();
                    out.extend_from_slice(rest);
                    self.pos += n;
                }
            }
        }
    }

    /// Copies bytes into `out` until `needle` is found; `out` then
    /// ends with `needle`. Errors on EOF first. Bulk-copies every run
    /// that doesn't even contain `needle`'s first byte instead of
    /// testing `starts_with` one byte at a time - the same idea as
    /// `copy_until_lt` above, generalized to an arbitrary (short,
    /// fixed) needle: comment/PI/CDATA bodies and close-tag names are
    /// the other long resident runs this window scans. A first-byte
    /// match that isn't a full needle match (rare - e.g. a lone `-`
    /// inside a comment body that isn't `-->`) falls back to copying
    /// just that one byte and resuming the scan, exactly matching the
    /// old byte-at-a-time loop's own behavior for that case.
    fn copy_until(&mut self, needle: &str, out: &mut Vec<u8>) -> Result<()> {
        let first = needle.as_bytes()[0];
        loop {
            self.ensure(1)?;
            let rest = &self.buf[self.pos..];
            if rest.is_empty() {
                bail!("unterminated XML construct (expected {needle:?})");
            }
            match byte_window_find_byte(rest, first) {
                Some(off) => {
                    out.extend_from_slice(&rest[..off]);
                    self.pos += off;
                    if self.starts_with(needle)? {
                        self.take(needle.len(), out)?;
                        return Ok(());
                    }
                    self.bump(out)?;
                }
                None => {
                    let n = rest.len();
                    out.extend_from_slice(rest);
                    self.pos += n;
                }
            }
        }
    }

    /// Skips whitespace, comments, PIs and a DOCTYPE (with or without
    /// an internal subset) - the prolog before the root element, and
    /// also the inter-element noise between a root's children (root-
    /// level text and CDATA are content the record shape ignores, so
    /// they're skipped too). Stops at the next `<` that begins a tag.
    fn skip_noise(&mut self, allow_text: bool) -> Result<()> {
        let mut sink = Vec::new();
        loop {
            self.skip_ws()?;
            if self.starts_with("<!--")? {
                sink.clear();
                self.copy_until("-->", &mut sink)?;
            } else if self.starts_with("<?")? {
                sink.clear();
                self.copy_until("?>", &mut sink)?;
            } else if self.starts_with("<![CDATA[")? {
                sink.clear();
                self.copy_until("]]>", &mut sink)?;
            } else if self.starts_with("<!")? {
                // DOCTYPE - to `>`, or `]` then `>` for an internal subset.
                sink.clear();
                let mut saw_bracket = false;
                loop {
                    match self.peek()? {
                        None => bail!("unterminated DOCTYPE"),
                        Some(b'[') => {
                            saw_bracket = true;
                            self.pos += 1;
                        }
                        Some(b']') if saw_bracket => {
                            self.pos += 1;
                            saw_bracket = false;
                        }
                        Some(b'>') if !saw_bracket => {
                            self.pos += 1;
                            break;
                        }
                        Some(_) => self.pos += 1,
                    }
                }
            } else if matches!(self.peek()?, Some(b'<') | None) {
                return Ok(());
            } else if allow_text {
                // Root-level text between children - skip a run of it.
                while !matches!(self.peek()?, Some(b'<') | None) {
                    self.pos += 1;
                }
            } else {
                return Ok(()); // in the prolog, a non-`<` here is the caller's problem
            }
        }
    }

    /// With the cursor at `<` starting an element, copies the whole
    /// `<name ...>...</name>` (or `<name/>`) into `out` by tracking
    /// tag nesting depth (comments/PIs/CDATA are opaque, a `>` inside
    /// a quoted attribute value doesn't close a tag).
    fn scan_element(&mut self, out: &mut Vec<u8>) -> Result<()> {
        out.clear();
        let mut depth: usize = 0;
        loop {
            if self.starts_with("<!--")? {
                self.copy_until("-->", out)?;
            } else if self.starts_with("<![CDATA[")? {
                self.copy_until("]]>", out)?;
            } else if self.starts_with("<?")? {
                self.copy_until("?>", out)?;
            } else if self.starts_with("</")? {
                self.take(2, out)?;
                self.copy_until(">", out)?;
                depth = depth.checked_sub(1).context("unbalanced XML close tag")?;
                if depth == 0 {
                    return Ok(());
                }
            } else if self.peek()? == Some(b'<') {
                // A start tag: copy to its unquoted `>`, tracking
                // whether it self-closes.
                self.bump(out)?; // '<'
                let mut in_dq = false;
                let mut in_sq = false;
                let mut last_sig = b'<';
                loop {
                    let Some(b) = self.bump(out)? else {
                        bail!("unterminated XML start tag");
                    };
                    match b {
                        b'"' if !in_sq => in_dq = !in_dq,
                        b'\'' if !in_dq => in_sq = !in_sq,
                        b'>' if !in_dq && !in_sq => break,
                        _ => {}
                    }
                    if !b.is_ascii_whitespace() && !in_dq && !in_sq {
                        last_sig = b;
                    }
                }
                if last_sig != b'/' {
                    depth += 1;
                }
                if depth == 0 {
                    return Ok(()); // a self-closing root-child element
                }
            } else {
                let before = out.len();
                self.copy_until_lt(out)?;
                if out.len() == before {
                    bail!("unexpected end of XML inside an element");
                }
            }
        }
    }
}

/// Streams the `<root><item>...</item>...</root>` "homogeneous
/// records" shape straight off `path` - only the current record's
/// element span and tree are ever resident, never the whole file.
/// Two O(1)-memory forward passes: pass 1 confirms the root has >=2
/// element children that all share one tag; pass 2 hands each child's
/// byte span to `xml_parse_one_element` and folds the record into
/// `on_record`. Returns `Ok(false)` when the root isn't that shape
/// (or can't be cleanly scanned) so `columns_from_xml` can fall back
/// to the whole-DOM path, which stays the authority on malformed
/// input.
fn stream_xml_records(
    path: &Path,
    mut on_record: impl FnMut(json_support::Map) -> Result<()>,
) -> Result<bool> {
    // --- pass 1: is the root a >=2-child, all-same-tag element? ---
    let first_tag = {
        let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
        let mut win = XmlWindow::new(std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file));
        win.skip_noise(false)?;
        if win.peek()? != Some(b'<') || win.starts_with("</")? {
            return Ok(false);
        }
        // root start tag
        let mut scratch = Vec::new();
        win.bump(&mut scratch)?; // '<'
        let (mut in_dq, mut in_sq, mut last_sig) = (false, false, b'<');
        loop {
            let Some(b) = win.bump(&mut scratch)? else {
                return Ok(false);
            };
            match b {
                b'"' if !in_sq => in_dq = !in_dq,
                b'\'' if !in_dq => in_sq = !in_sq,
                b'>' if !in_dq && !in_sq => break,
                _ => {}
            }
            if !b.is_ascii_whitespace() && !in_dq && !in_sq {
                last_sig = b;
            }
        }
        if last_sig == b'/' {
            return Ok(false); // self-closing root - no children
        }
        let mut first: Option<Vec<u8>> = None;
        let mut count = 0usize;
        let mut span = Vec::new();
        loop {
            win.skip_noise(true)?;
            if win.starts_with("</")? || win.peek()?.is_none() {
                break;
            }
            win.scan_element(&mut span)?;
            let name = xml_leading_tag_name(&span);
            match &first {
                None => first = Some(name),
                Some(f) => {
                    if *f != name {
                        return Ok(false); // not homogeneous
                    }
                }
            }
            count += 1;
        }
        if count < 2 {
            return Ok(false);
        }
        first
    };
    let _ = first_tag;

    // --- pass 2: stream each child element into a record ---
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let mut win = XmlWindow::new(std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE, file));
    win.skip_noise(false)?;
    {
        let mut scratch = Vec::new();
        win.bump(&mut scratch)?; // '<'
        let (mut in_dq, mut in_sq) = (false, false);
        loop {
            let Some(b) = win.bump(&mut scratch)? else {
                bail!("unterminated root start tag in {path:?}");
            };
            match b {
                b'"' if !in_sq => in_dq = !in_dq,
                b'\'' if !in_dq => in_sq = !in_sq,
                b'>' if !in_dq && !in_sq => break,
                _ => {}
            }
        }
    }
    let mut span = Vec::new();
    loop {
        win.skip_noise(true)?;
        if win.starts_with("</")? || win.peek()?.is_none() {
            break;
        }
        win.scan_element(&mut span)?;
        let text =
            std::str::from_utf8(&span).with_context(|| format!("invalid UTF-8 in {path:?}"))?;
        let el = xml_parse_one_element(text, 2)
            .with_context(|| format!("failed to parse {path:?} as XML"))?;
        let record = match xml_element_to_json(&el) {
            JsonValue::Object(m) => m,
            other => {
                let mut m = json_support::Map::new();
                m.insert("#text".to_string(), other);
                m
            }
        };
        on_record(record)?;
    }
    Ok(true)
}

/// The tag name (namespace prefix stripped) of an element span the
/// scanner produced, i.e. the bytes after the leading `<` up to the
/// first whitespace, `/`, or `>`.
fn xml_leading_tag_name(span: &[u8]) -> Vec<u8> {
    let rest = span.strip_prefix(b"<").unwrap_or(span);
    let end = rest
        .iter()
        .position(|&b| b.is_ascii_whitespace() || b == b'/' || b == b'>')
        .unwrap_or(rest.len());
    let name = &rest[..end];
    match name.iter().position(|&b| b == b':') {
        Some(i) => name[i + 1..].to_vec(),
        None => name.to_vec(),
    }
}

/// If the root element's children all share one tag name (the
/// common `<root><item>...</item><item>...</item></root>` shape),
/// each becomes a record - mirroring the JSON reader's `[...]`
/// array-of-objects mode. Otherwise the whole document is one
/// record, the same choice TOML and an INI section make for their
/// own single-document shapes.
pub(crate) fn columns_from_xml(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    // Homogeneous `<root><item/>...<item/></root>` records stream
    // straight off the file - each child element's span parsed and
    // folded in, then dropped. Every child is an object (a bare-text
    // child is wrapped as `{"#text": ...}`), so the profiler's
    // all-object-records branch reproduces `profile_json_records`
    // exactly; `--nrows` parses every child but pushes only the
    // first `n`.
    let mut profiler = JsonRecordStreamProfiler::new(n_samples);
    let streamed = stream_xml_records(path, |m| {
        if nrows.is_none_or(|n| profiler.total < n) {
            profiler.push(&JsonValue::Object(m));
        }
        Ok(())
    })?;
    if streamed {
        return Ok(profiler.finish());
    }

    // A non-homogeneous root (or fewer than two element children) -
    // the whole document is one record, and the whole-DOM parse here
    // is also the authority on malformed input.
    let content = fs::read_to_string(path).with_context(|| format!("failed to read {path:?}"))?;
    let root = xml_parse(&content).with_context(|| format!("failed to parse {path:?} as XML"))?;
    let mut records: Vec<json_support::Map> = Vec::new();
    match xml_element_to_json(&root) {
        JsonValue::Object(m) => records.push(m),
        _ => {
            bail!("expected the root XML element in {path:?} to have attributes or child elements")
        }
    }
    if let Some(n) = nrows {
        records.truncate(n);
    }
    Ok(profile_json_records(&records, n_samples))
}

/// The XML row-source for `render_sql_inline_flat` (Phase 18, the
/// seventh format in the recursively-nested, JSON-bridge tier) - a
/// mechanical mirror of `columns_from_xml`'s own dual-mode dispatch
/// just above: a homogeneous `<root><item/>...</root>` document
/// streams each child straight into `json_emit_row_for_sql` via the
/// same `stream_xml_records` scanner (which already parses every
/// child regardless of `--nrows`, matching Pass 1's own "scan
/// everything, keep only the first `n`" convention - `sink.accept`'s
/// own cap handles the rest); a non-homogeneous root falls back to
/// the whole-DOM parse as one single record, exactly like TOML's own
/// one-document-one-row shape. Always in records mode - neither
/// branch ever produces a `"value"`-prefixed column (see `columns_
/// from_xml`'s own doc comment), so `json_bridge_columns_and_mode`'s
/// generic detection needs no XML-specific reasoning either.
pub(crate) fn stream_xml_rows_for_sql(
    path: &Path,
    columns: &[(String, bool)],
    records_mode: bool,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let streamed = stream_xml_records(path, |m| {
        json_emit_row_for_sql(&JsonValue::Object(m), columns, records_mode, sink)
    })?;
    if streamed {
        return Ok(());
    }

    let content = fs::read_to_string(path).with_context(|| format!("failed to read {path:?}"))?;
    let root = xml_parse(&content).with_context(|| format!("failed to parse {path:?} as XML"))?;
    let record = match xml_element_to_json(&root) {
        JsonValue::Object(m) => m,
        _ => {
            bail!("expected the root XML element in {path:?} to have attributes or child elements")
        }
    };
    json_emit_row_for_sql(&JsonValue::Object(record), columns, records_mode, sink)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn stream_records(doc: &str) -> (bool, Vec<JsonValue>) {
        let mut tmp = TempFile::new().unwrap();
        std::io::Write::write_all(&mut tmp, doc.as_bytes()).unwrap();
        let mut out = Vec::new();
        let ok = stream_xml_records(tmp.path(), |m| {
            out.push(JsonValue::Object(m));
            Ok(())
        })
        .unwrap();
        (ok, out)
    }

    /// The byte-window record scanner must carve out exactly the same
    /// child elements the whole-DOM parse sees, no matter where a
    /// tag/attribute/text run straddles a scanner refill - checked
    /// against `xml_parse` + `xml_element_to_json` over the same
    /// document, for shapes with awkward inter-element noise, nested
    /// and self-closing children, CDATA/comments/PIs, a quoted `>`
    /// inside an attribute, and namespace-prefixed tags.
    #[test]
    fn stream_xml_records_matches_the_whole_dom_parse() {
        for body in [
            "<item id=\"0\"><n>Alice</n></item><item id=\"1\"><n>Bob</n></item>",
            "\n  <r><a>1</a><a>2</a><m><s>x &amp; y</s></m></r>\n  <r><a>3</a></r>\n",
            "<row/><row a=\"x &gt; y\"/><row><![CDATA[a < b]]></row>",
            "<e:item xmlns:e=\"urn:x\"><e:v>1</e:v></e:item><e:item><e:v>2</e:v></e:item>",
            "pre <it>1</it> mid <it>2</it> post",
            "<it><!-- c --><k>1</k><?pi ?></it><it><k>2</k></it>",
        ] {
            let doc = format!("<?xml version=\"1.0\"?>\n<root>{body}</root>");
            let (ok, streamed) = stream_records(&doc);
            assert!(ok, "expected {doc:?} to stream as homogeneous records");

            let root = xml_parse(&doc).unwrap();
            let expected: Vec<JsonValue> = root
                .children
                .iter()
                .map(|el| match xml_element_to_json(el) {
                    JsonValue::Object(m) => JsonValue::Object(m),
                    other => {
                        let mut m = json_support::Map::new();
                        m.insert("#text".to_string(), other);
                        JsonValue::Object(m)
                    }
                })
                .collect();
            assert_eq!(streamed, expected, "mismatch for {doc:?}");
        }
    }

    /// A root that isn't a `>= 2`-child single-tag element must make
    /// the scanner return `Ok(false)`, so `columns_from_xml` falls
    /// back to the whole-DOM path.
    #[test]
    fn stream_xml_records_declines_non_homogeneous_roots() {
        for doc in [
            "<root><a>1</a><b>2</b></root>", // mixed child tags
            "<root><only>1</only></root>",   // single child
            "<root/>",                       // self-closing
            "<root>plain text only</root>",  // no element children
        ] {
            let (ok, _) = stream_records(doc);
            assert!(!ok, "expected {doc:?} to decline streaming");
        }
    }

    /// `copy_until_lt`/`copy_until` bulk-copy a run per `ensure`
    /// refill rather than one byte at a time - this proves that loop
    /// is correct when a single text run, a comment body, and a
    /// close-tag name each straddle multiple 64 KiB refills, not just
    /// the small documents the other tests here use. `'<'`/`"-->"`
    /// bytes placed right at chunk-multiple offsets specifically
    /// target the boundary itself.
    #[test]
    fn stream_xml_records_handles_a_text_run_spanning_multiple_window_refills() {
        let long_text = "ab".repeat(100_000); // 200,000 bytes, > 3 CHUNKs
        let doc = format!(
            "<root><item><big>{long_text}</big><!-- {long_text} --></item><item><big>short</big></item></root>"
        );
        let (ok, streamed) = stream_records(&doc);
        assert!(ok);
        let root = xml_parse(&doc).unwrap();
        let expected: Vec<JsonValue> = root
            .children
            .iter()
            .map(|el| match xml_element_to_json(el) {
                JsonValue::Object(m) => JsonValue::Object(m),
                other => {
                    let mut m = json_support::Map::new();
                    m.insert("#text".to_string(), other);
                    JsonValue::Object(m)
                }
            })
            .collect();
        assert_eq!(streamed, expected);
        // Also confirm the long text itself actually round-tripped
        // intact (not truncated at a chunk boundary).
        let JsonValue::Object(first) = &streamed[0] else {
            panic!("expected an object");
        };
        assert_eq!(first.get("big"), Some(&JsonValue::String(long_text)));
    }
}
