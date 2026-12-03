use super::zip_support::ZipArchive;
use super::*;
use std::io::{Read, Seek, SeekFrom};

// --- Hand-rolled minimal XML parser ---
// Scoped deliberately narrowly: just enough to read the well-formed,
// machine-generated XML inside a .xlsx/.ods archive (OOXML/ODF's own
// schemas), not a general-purpose replacement for the `xmltree` crate
// this project's separate `xml` feature already depends on for arbitrary
// user-supplied XML - see docs/history's Dependency footprint section. No
// DTD/external-entity support (OOXML/ODF documents never carry one), no
// namespace-URI resolution (this project only ever needs a raw tag/
// attribute name to look up a fixed, known schema element - the `r:id`-
// style prefix on an attribute name is significant on its own, the same
// way `xml_element_to_json`'s `@`-prefixed attributes work for the `xml`
// feature's own reader), and only the 5 predefined entities plus numeric
// character references - what every OOXML/ODF writer actually emits.

pub(crate) struct XmlElement {
    pub(crate) name: String,
    attrs: Vec<(String, String)>,
    children: Vec<XmlElement>,
    text: String,
}

impl XmlElement {
    pub(crate) fn attr(&self, name: &str) -> Option<&str> {
        self.attrs
            .iter()
            .find(|(k, _)| k == name)
            .map(|(_, v)| v.as_str())
    }

    pub(crate) fn child(&self, name: &str) -> Option<&XmlElement> {
        self.children.iter().find(|c| c.name == name)
    }

    pub(crate) fn children_named<'a>(
        &'a self,
        name: &'a str,
    ) -> impl Iterator<Item = &'a XmlElement> {
        self.children.iter().filter(move |c| c.name == name)
    }

    /// Moves a matching child out of `self` instead of cloning its
    /// `text`/sub-tree - the reader's own tree (`root`, built fresh per
    /// sheet/shared-strings-table by `xml_parse`) is never read again
    /// after the values are extracted from it, so there's nothing to
    /// preserve by borrowing-then-cloning here. `swap_remove` reorders
    /// whatever siblings are left, which is fine: every call site either
    /// discards the rest of `self` immediately afterward or never
    /// revisits sibling order.
    pub(crate) fn into_child(mut self, name: &str) -> Option<XmlElement> {
        let idx = self.children.iter().position(|c| c.name == name)?;
        Some(self.children.swap_remove(idx))
    }

    /// Owned counterpart to `children_named` - moves every matching
    /// child out of `self` rather than yielding borrowed references,
    /// for the same reason `into_child` does.
    pub(crate) fn into_children_named<'a>(
        self,
        name: &'a str,
    ) -> impl Iterator<Item = XmlElement> + 'a {
        self.children.into_iter().filter(move |c| c.name == name)
    }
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

// Scans `input.as_bytes()` with a byte cursor rather than first
// materializing a `Vec<char>` (4 bytes per char plus a whole-document
// copy before parsing starts - the same bug `parse_csv` and the
// `xml` feature's own parser were already fixed for). Safe because
// every structural character is single-byte ASCII and a UTF-8
// continuation byte is always `>= 0x80`, so `&input[start..pos]` at
// any cursor stop is always a valid `&str` slice.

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
/// leading `<?xml ... ?>` declaration), and DOCTYPE declarations - only
/// a naive skip-to-`>` for DOCTYPE, since OOXML/ODF documents never
/// carry an internal subset that itself contains a `>` character.
fn xml_skip_misc(bytes: &[u8], pos: &mut usize) -> Result<()> {
    loop {
        xml_skip_ws(bytes, pos);
        if xml_starts_with(bytes, *pos, "<!--") {
            xml_skip_until(bytes, pos, "-->")?;
        } else if xml_starts_with(bytes, *pos, "<?") {
            xml_skip_until(bytes, pos, "?>")?;
        } else if xml_starts_with(bytes, *pos, "<!") {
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
        attrs.push((name.to_string(), xml_decode_entities(raw)));
    }
}

/// Parses one element (and everything nested inside it) starting at `<`.
fn xml_parse_element(input: &str, pos: &mut usize) -> Result<XmlElement> {
    let bytes = input.as_bytes();
    if bytes.get(*pos) != Some(&b'<') {
        bail!("expected '<' to start an element");
    }
    *pos += 1;
    let name = xml_parse_name(input, pos)?.to_string();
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
        } else if xml_starts_with(bytes, *pos, "</") {
            *pos += 2;
            let close_name = xml_parse_name(input, pos)?;
            let close_matches = close_name == name;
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
            children.push(xml_parse_element(input, pos)?);
        } else {
            let start = *pos;
            while bytes.get(*pos).is_some_and(|&b| b != b'<') {
                *pos += 1;
            }
            text.push_str(&xml_decode_entities(&input[start..*pos]));
        }
    }
}

pub(crate) fn xml_parse(input: &str) -> Result<XmlElement> {
    let bytes = input.as_bytes();
    let mut pos = 0;
    xml_skip_misc(bytes, &mut pos)?;
    let root = xml_parse_element(input, &mut pos)?;
    xml_skip_misc(bytes, &mut pos)?;
    Ok(root)
}

// --- Hand-rolled OOXML (.xlsx) reader ---
// Built on the ZIP reader and XML parser above (see docs/history's
// Dependency footprint section). Excel's own date-serial system (day 1 =
// 1900-01-01, with Lotus 1-2-3's fake 1900-02-29 preserved for backward
// compatibility - the famous "Excel 1900 leap year bug") is converted
// using the same `days_from_civil`/`civil_from_days` civil-calendar
// functions the hand-rolled date/time engine already uses, with a
// deliberately simple epoch-shift rule (add 1 to the day count when it's
// below 60, since 60 itself is the one fake calendar day with no real
// Gregorian equivalent) rather than porting calamine's own much more
// elaborate 400/100/4/1-year-block algorithm - verified to produce
// identical results across calamine's *entire* own test suite (203
// date-only cases spanning 1899-9999, 99 datetime cases at whole-second
// precision) before being trusted, not just spot-checked. Number-format
// date detection (`xlsx_is_date_format_code`/`xlsx_is_builtin_date_format_id`)
// is a direct, verified-line-by-line port of calamine's own
// `detect_custom_number_format`/`builtin_format_by_id` (see
// `formats.rs` in calamine's own source) - not reinvented, since it's a
// precise, already-solved state machine (bracketed sections, quoted
// literals, the `_`/`\`/`*` escape/fill characters, AM/PM markers) worth
// getting from a verified-correct reference rather than a fresh attempt.

fn xlsx_cell_ref_to_col(cell_ref: &str) -> Option<usize> {
    let mut col: usize = 0;
    for c in cell_ref.chars() {
        if !c.is_ascii_alphabetic() {
            break;
        }
        col = col * 26 + (c.to_ascii_uppercase() as usize - 'A' as usize + 1);
    }
    if col == 0 { None } else { Some(col - 1) }
}

/// Excel's own day-count epoch bug: serial 60 is the fictitious
/// 1900-02-29 (Lotus 1-2-3 compatibility - 1900 was never actually a
/// leap year), so every serial from 61 onward is one day "ahead" of what
/// the real proleptic Gregorian calendar would say. Shifting serials
/// below 60 forward by one day, then treating day 0 as 1899-12-30
/// uniformly, reproduces this without needing a special-cased day-by-day
/// walk - confirmed against all 203 of calamine's own reference dates.
pub(crate) fn xlsx_serial_to_ymd(serial: f64) -> (i64, u32, u32) {
    let days = serial.trunc();
    if days == 60.0 {
        return (1900, 2, 29); // the fake day itself has no real equivalent
    }
    let shifted = if days < 60.0 { days + 1.0 } else { days };
    let epoch = days_from_civil(1899, 12, 30);
    civil_from_days(epoch + shifted as i64)
}

pub(crate) fn xlsx_serial_to_hms(serial: f64) -> (u32, u32, u32) {
    let frac = serial - serial.trunc();
    let mut total_secs = (frac * 86_400.0).round() as i64;
    if total_secs >= 86_400 {
        total_secs -= 86_400; // rounds up into the next day - drop the carry
    }
    (
        (total_secs / 3600) as u32,
        ((total_secs % 3600) / 60) as u32,
        (total_secs % 60) as u32,
    )
}

fn xlsx_format_serial(serial: f64) -> String {
    let (y, m, d) = xlsx_serial_to_ymd(serial);
    if serial.fract() == 0.0 {
        format!("{y:04}-{m:02}-{d:02}")
    } else {
        let (h, mi, s) = xlsx_serial_to_hms(serial);
        if (h, mi, s) == (0, 0, 0) {
            format!("{y:04}-{m:02}-{d:02}")
        } else {
            format!("{y:04}-{m:02}-{d:02}T{h:02}:{mi:02}:{s:02}")
        }
    }
}

/// Ported directly from calamine's own `detect_custom_number_format`
/// (`formats.rs`) - a state machine over a number-format code string
/// (e.g. `"yyyy-mm-dd"`, `"h:mm:ss AM/PM"`, `"[h]:mm:ss"`) that
/// recognizes date/time-shaped formats without being fooled by quoted
/// literal text, the `_`/`\` escape or `*` fill characters (whatever
/// follows one is a literal, not a format token), or bracketed sections
/// (`[Red]`, `[h]` for an elapsed-time format that can exceed 24 hours).
/// This project doesn't distinguish an elapsed-time format from a real
/// calendar date/time the way calamine's own `CellFormat::TimeDelta` vs
/// `::DateTime` does - matching this project's own pre-existing
/// (calamine-based) behavior, which never made that distinction either.
pub(crate) fn xlsx_is_date_format_code(format: &str) -> bool {
    let mut escaped = false;
    let mut in_quote = false;
    let mut brackets: u8 = 0;
    let mut prev = ' ';
    let mut hms = false;
    let mut ap = false;
    for c in format.chars() {
        if escaped {
            escaped = false;
        } else if matches!(c, '_' | '\\' | '*') {
            escaped = true;
        } else if in_quote {
            if c == '"' {
                in_quote = false;
            }
        } else if c == '"' {
            in_quote = true;
        } else if c == ';' {
            return false; // only the first format section applies
        } else if c == '[' {
            brackets += 1;
        } else if c == ']' {
            if brackets == 1 && hms {
                return true;
            }
            brackets = brackets.saturating_sub(1);
        } else if matches!(c, 'a' | 'A') && !ap && brackets == 0 {
            ap = true;
        } else if brackets == 0
            && ((ap && matches!(c, 'p' | 'm' | '/' | 'P' | 'M'))
                || (!ap && matches!(c, 'd' | 'm' | 'h' | 'y' | 's' | 'D' | 'M' | 'H' | 'Y' | 'S')))
        {
            // Either half of an "a/p" AM/PM marker completes it, or - if
            // we're not mid-marker - any date/time letter token is enough
            // on its own (both were separate branches in calamine's own
            // source, kept as one here only because both just return
            // true; the ap/!ap split still matters, it's just no longer
            // duplicated across two identical bodies).
            return true;
        } else if hms && c.eq_ignore_ascii_case(&prev) {
            // still inside a repeated hms run, e.g. the second 'h' of "hh"
        } else {
            hms = prev == '[' && matches!(c, 'm' | 'h' | 's' | 'M' | 'H' | 'S');
        }
        prev = c;
    }
    false
}

fn xlsx_is_builtin_date_format_id(id: &str) -> bool {
    matches!(
        id,
        "14" | "15" | "16" | "17" | "18" | "19" | "20" | "21" | "22" | "45" | "46" | "47"
    )
}

fn xlsx_parse_shared_strings(xml: &str) -> Result<Vec<String>> {
    let root = xml_parse(xml)?;
    // `root` is never read again after this, so every `<si>` entry's
    // own `text` is moved out via `into_child` rather than cloned - a
    // real, hot allocation for a table that holds one entry per unique
    // string value in the whole workbook.
    Ok(root
        .into_children_named("si")
        .map(|si| {
            if si.child("t").is_some() {
                si.into_child("t").map(|t| t.text).unwrap_or_default()
            } else {
                si.children_named("r")
                    .filter_map(|r| r.child("t"))
                    .map(|t| t.text.as_str())
                    .collect()
            }
        })
        .collect())
}

/// Index `i` in the returned `Vec<bool>` corresponds to style index `i`
/// (a cell's own `s="N"` attribute) - `true` if that style's number
/// format is date/time-shaped.
fn xlsx_parse_styles(xml: &str) -> Result<Vec<bool>> {
    let root = xml_parse(xml)?;
    let mut custom_formats: HashMap<&str, &str> = HashMap::new();
    if let Some(num_fmts) = root.child("numFmts") {
        for nf in num_fmts.children_named("numFmt") {
            if let (Some(id), Some(code)) = (nf.attr("numFmtId"), nf.attr("formatCode")) {
                custom_formats.insert(id, code);
            }
        }
    }
    let mut result = Vec::new();
    if let Some(cell_xfs) = root.child("cellXfs") {
        for xf in cell_xfs.children_named("xf") {
            let is_date = match xf.attr("numFmtId") {
                Some(id) => match custom_formats.get(id) {
                    Some(&code) => xlsx_is_date_format_code(code),
                    None => xlsx_is_builtin_date_format_id(id),
                },
                None => false,
            };
            result.push(is_date);
        }
    }
    Ok(result)
}

/// The header row's cells a BIFF sheet reader has folded, positional.
type BiffHeader = Vec<Option<String>>;

/// Folds one BIFF cell (`.xls` BIFF8 / `.xlsb` BIFF12) into the
/// per-column state a sheet reader accumulates - row 0 into `header`,
/// a data row into its column's `ColumnAccumulatorState` unless
/// `--nrows` already caps it out - while tracking `max_row`/`max_col`
/// for every cell regardless. Byte-for-byte the same split
/// `SheetGrid::from_cells` + `into_column_profiles` did over a
/// resident `(row, col, value)` list, just without materializing that
/// list: a stray cell far outside the real data still only costs its
/// own `String`, never a `max_row x max_col` allocation.
#[allow(clippy::too_many_arguments)]
fn biff_fold_cell(
    row: u32,
    col: u32,
    value: String,
    header: &mut BiffHeader,
    states: &mut Vec<ColumnAccumulatorState>,
    max_row: &mut i64,
    max_col: &mut i64,
    nrows: Option<usize>,
    n_samples: usize,
) {
    *max_row = (*max_row).max(row as i64);
    *max_col = (*max_col).max(col as i64);
    let col = col as usize;
    if row == 0 {
        if col >= header.len() {
            header.resize(col + 1, None);
        }
        header[col] = Some(value);
    } else {
        let data_idx = row as usize - 1;
        if nrows.is_none_or(|limit| data_idx < limit) {
            if col >= states.len() {
                states.resize_with(col + 1, ColumnAccumulatorState::new);
            }
            states[col].push(value, n_samples);
        }
    }
}

/// Turns the state `biff_fold_cell` accumulated into `ColumnProfile`s,
/// replicating `SheetGrid` + `into_column_profiles` exactly: `ncol` is
/// `max_col + 1`, `n_data_rows` is the 0-based max row index (blank
/// rows counted, so `missing_pct` still reflects real gaps), `--nrows`
/// caps `total`. `None` iff the sheet held no cells at all (the "skip
/// this sheet" signal `SheetGrid::empty()` / `is_empty_sheet` gave).
fn biff_finalize_profiles(
    header: BiffHeader,
    mut states: Vec<ColumnAccumulatorState>,
    max_row: i64,
    max_col: i64,
    nrows: Option<usize>,
) -> Option<Vec<ColumnProfile>> {
    if max_row < 0 || max_col < 0 {
        return None;
    }
    let ncol = (max_col + 1) as usize;
    states.resize_with(ncol, ColumnAccumulatorState::new);
    let mut headers: Vec<String> = vec![String::new(); ncol];
    for (col, value) in header.into_iter().enumerate() {
        if let (true, Some(v)) = (col < ncol, value) {
            headers[col] = v;
        }
    }
    let n_data_rows = max_row as usize; // (max_row + 1) rows - 1 header
    let total = nrows.map_or(n_data_rows, |limit| limit.min(n_data_rows));
    Some(
        headers
            .into_iter()
            .zip(states)
            .map(|(name, state)| state.into_profile(name, total))
            .collect(),
    )
}

/// Extracts one already-parsed `<row>` element's `(1-based row number,
/// [(col, value)])` - the per-cell value logic, unchanged, factored
/// out so the streaming driver below can call it one `<row>` subtree
/// at a time. `positional_fallback` is the row number to assume when a
/// row carries no `r=` attribute (its position in file order).
fn xlsx_extract_row(
    row_el: XmlElement,
    shared_strings: &[String],
    is_date_format: &[bool],
    positional_fallback: usize,
) -> (usize, Vec<(usize, String)>) {
    let row_num: usize = row_el
        .attr("r")
        .and_then(|r| r.parse().ok())
        .unwrap_or(positional_fallback);
    let mut cells = Vec::new();
    for c in row_el.into_children_named("c") {
        let Some(col_idx) = c.attr("r").and_then(xlsx_cell_ref_to_col) else {
            continue;
        };
        // `style_idx` is read from `c.attrs` up front, before the
        // match below moves pieces out of `c` in some arms - reading
        // it after would try to borrow `c` after part of it has
        // already been moved. `cell_type` stays a plain `&str` borrow
        // of `c.attrs`: it's used only as the match scrutinee, so that
        // borrow is provably dead before any arm body runs and never
        // actually conflicts with an arm moving `c`.
        let cell_type = c.attr("t").unwrap_or("n");
        let style_idx: usize = c.attr("s").and_then(|s| s.parse().ok()).unwrap_or(0);
        let value = match cell_type {
            "inlineStr" => c
                .into_child("is")
                .map(|is| {
                    if is.child("t").is_some() {
                        is.into_child("t").map(|t| t.text).unwrap_or_default()
                    } else {
                        is.children_named("r")
                            .filter_map(|r| r.child("t"))
                            .map(|t| t.text.as_str())
                            .collect()
                    }
                })
                .unwrap_or_default(),
            "s" => {
                let idx: usize = c
                    .child("v")
                    .map(|v| v.text.as_str())
                    .unwrap_or("0")
                    .parse()
                    .unwrap_or(0);
                shared_strings.get(idx).cloned().unwrap_or_default()
            }
            "str" | "e" => c.into_child("v").map(|v| v.text).unwrap_or_default(),
            "b" => {
                let raw = c.child("v").map(|v| v.text.as_str()).unwrap_or("0");
                (raw.trim() == "1").to_string()
            }
            _ => {
                // "n" (numeric), or absent - OOXML's own default
                // type. Parsed and re-stringified through f64 rather
                // than passed through as the raw XML text verbatim -
                // matching calamine's own fast_float2::parse-then-
                // Display round trip (confirmed directly against its
                // xlsx.rs source), which silently normalizes away a
                // written trailing ".0" on a whole number (e.g.
                // "30.0" in the XML becomes the displayed value
                // "30") - found via exactly this mismatch surfacing
                // in the ODS reader's own calamine-comparison test,
                // then confirmed to be a real, pre-existing xlsx
                // behavior too, not ODS-specific.
                let raw = c.into_child("v").map(|v| v.text).unwrap_or_default();
                match raw.parse::<f64>() {
                    Ok(n) if is_date_format.get(style_idx).copied().unwrap_or(false) => {
                        xlsx_format_serial(n)
                    }
                    Ok(n) => n.to_string(),
                    Err(_) => raw,
                }
            }
        };
        cells.push((col_idx, value));
    }
    (row_num, cells)
}

/// Streams a worksheet's `<sheetData>` one `<row>` subtree at a time -
/// each row's own small DOM is parsed, folded into the per-column
/// `ColumnAccumulatorState`s, then dropped - so the whole sheet's XML
/// is never materialized as one tree the way `xml_parse` would, and
/// no `SheetGrid`/`Vec<Vec<String>>` of values is ever built. Output
/// is byte-identical to the old "parse the whole DOM into a
/// `SheetGrid`, then `into_column_profiles`" path: the header is the
/// row numbered 1, `n_data_rows` is one less than the largest 1-based
/// row number seen (blank rows counted, so `missing_pct` still
/// reflects real gaps), a data row's index is `row_num - 2`, and an
/// empty value or a cell past the header width contributes nothing.
/// Returns `None` for a sheet with no cells at all (the "skip this
/// sheet" signal).
fn xlsx_parse_sheet_profiles<R: std::io::Read>(
    win: &mut XmlByteWindow<R>,
    shared_strings: &[String],
    is_date_format: &[bool],
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Option<Vec<ColumnProfile>>> {
    win.skip_misc()?;
    // Root <worksheet ...> start tag.
    if win.peek()? != Some(b'<') {
        bail!("expected the worksheet root element");
    }
    let (_root_name, _root_attrs, root_sc) = win.consume_start_tag()?;
    if root_sc {
        return Ok(None); // <worksheet/> - nothing at all
    }

    // Walk the worksheet's children, discarding everything (dimension,
    // sheetViews, cols, ...) until <sheetData>.
    let mut sheet_data_open = false;
    loop {
        win.skip_misc()?;
        if win.peek()?.is_none() || win.starts_with("</")? {
            break; // end of worksheet, no <sheetData>
        }
        if win.starts_with("<sheetData")? {
            let (_n, _a, sc) = win.consume_start_tag()?;
            sheet_data_open = !sc;
            break;
        }
        // Some other child element - scan past its whole subtree.
        win.skip_element()?;
    }

    let mut states: Vec<ColumnAccumulatorState> = Vec::new();
    let mut header_cells: Vec<(usize, String)> = Vec::new();
    let mut max_row = 0usize;
    let mut max_col = 0usize;
    let mut rows_seen = 0usize;
    let mut span: Vec<u8> = Vec::new();

    if sheet_data_open {
        loop {
            win.skip_misc()?;
            if win.peek()?.is_none() || win.starts_with("</sheetData>")? {
                break;
            }
            if win.peek()? != Some(b'<') {
                // stray text between rows - not meaningful, skip a byte
                win.discard(1)?;
                continue;
            }
            win.scan_element(&mut span)?;
            let text = std::str::from_utf8(&span).context("worksheet XML is not valid UTF-8")?;
            let mut p = 0usize;
            let el = xml_parse_element(text, &mut p)?;
            if el.name != "row" {
                continue;
            }
            rows_seen += 1;
            let (row_num, cells) = xlsx_extract_row(el, shared_strings, is_date_format, rows_seen);
            max_row = max_row.max(row_num);
            for (col_idx, _) in &cells {
                max_col = max_col.max(col_idx + 1);
            }
            if row_num == 1 {
                header_cells = cells;
                continue;
            }
            // Data row: index is row_num - 2 (row 1 is the header).
            let data_idx = row_num - 2;
            if nrows.is_some_and(|limit| data_idx >= limit) {
                continue; // still counted in max_row above, just not folded
            }
            for (col_idx, value) in cells {
                if value.is_empty() {
                    continue;
                }
                if col_idx >= states.len() {
                    states.resize_with(col_idx + 1, ColumnAccumulatorState::new);
                }
                states[col_idx].push(value, n_samples);
            }
        }
    }

    if max_col == 0 {
        return Ok(None); // no cells anywhere - skip this sheet
    }

    let ncol = max_col;
    states.resize_with(ncol, ColumnAccumulatorState::new);
    let mut headers: Vec<String> = vec![String::new(); ncol];
    for (col, value) in header_cells {
        if col < ncol {
            headers[col] = value;
        }
    }
    let n_data_rows = max_row.saturating_sub(1);
    let total = nrows.map_or(n_data_rows, |limit| limit.min(n_data_rows));

    Ok(Some(
        headers
            .into_iter()
            .zip(states)
            .map(|(name, state)| state.into_profile(name, total))
            .collect(),
    ))
}

/// The OOXML (`.xlsx`) row-source for `render_sql_inline_flat`'s
/// `--sql-mode inline` second pass, for one sheet at a time - the same
/// row-by-row byte-window streaming `xlsx_parse_sheet_profiles`
/// already does (via `xlsx_extract_row`), just folding each row's
/// cells into `sink.accept` instead of a per-column accumulator.
/// `sink.header_len` (already known from Pass 1's own profiled column
/// count) sizes every row directly, so this needs no `max_col`
/// tracking of its own at all - a cell whose column index falls past
/// the header's own width contributes nothing, the same "extra cell
/// past header width is ignored" convention every other flat reader
/// in this project already uses. The header row (`row_num == 1`) is
/// consumed and discarded here directly, never routed through
/// `sink.accept` at all - `sink.has_header` is `false` for this
/// format (see that field's own doc comment), so this row-source
/// owns the header-skip itself instead. Unlike `xlsx_parse_sheet_
/// profiles` (which must scan every row to find the sheet's real
/// `max_row`/`max_col`), this can stop the instant `sink.done` is
/// set - a real, if minor, win `--nrows` didn't get from the
/// profiling pass itself.
fn xlsx_stream_sheet_rows_for_sql<R: std::io::Read>(
    win: &mut XmlByteWindow<R>,
    shared_strings: &[String],
    is_date_format: &[bool],
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    win.skip_misc()?;
    if win.peek()? != Some(b'<') {
        bail!("expected the worksheet root element");
    }
    let (_root_name, _root_attrs, root_sc) = win.consume_start_tag()?;
    if root_sc {
        return Ok(()); // <worksheet/> - nothing at all
    }

    let mut sheet_data_open = false;
    loop {
        win.skip_misc()?;
        if win.peek()?.is_none() || win.starts_with("</")? {
            break;
        }
        if win.starts_with("<sheetData")? {
            let (_n, _a, sc) = win.consume_start_tag()?;
            sheet_data_open = !sc;
            break;
        }
        win.skip_element()?;
    }

    if !sheet_data_open {
        return Ok(());
    }

    let mut rows_seen = 0usize;
    let mut span: Vec<u8> = Vec::new();
    loop {
        if sink.done {
            break;
        }
        win.skip_misc()?;
        if win.peek()?.is_none() || win.starts_with("</sheetData>")? {
            break;
        }
        if win.peek()? != Some(b'<') {
            win.discard(1)?;
            continue;
        }
        win.scan_element(&mut span)?;
        let text = std::str::from_utf8(&span).context("worksheet XML is not valid UTF-8")?;
        let mut p = 0usize;
        let el = xml_parse_element(text, &mut p)?;
        if el.name != "row" {
            continue;
        }
        rows_seen += 1;
        let (row_num, cells) = xlsx_extract_row(el, shared_strings, is_date_format, rows_seen);
        if row_num == 1 {
            continue; // the header row - already reflected in `profiles`
        }
        let mut row: Vec<Option<String>> = vec![None; sink.header_len];
        for (col_idx, value) in cells {
            if col_idx < row.len() && !value.is_empty() {
                row[col_idx] = Some(value);
            }
        }
        sink.accept(row)?;
    }
    Ok(())
}

/// A workbook's own `xl/workbook.xml` names sheets by a relationship id
/// (`r:id`), and `xl/_rels/workbook.xml.rels` resolves that id to the
/// worksheet's actual archive path - a `Target` that's sometimes absolute
/// (`/xl/worksheets/sheet1.xml`, seen from openpyxl) and sometimes
/// relative to `xl/` (`worksheets/sheet1.xml`, seen from xlsxwriter) -
/// both real, both handled, since neither is more "correct" than the
/// other per the OPC spec itself.
fn xlsx_resolve_sheet_paths(workbook_xml: &str, rels_xml: &str) -> Result<Vec<(String, String)>> {
    let workbook = xml_parse(workbook_xml)?;
    let rels = xml_parse(rels_xml)?;

    let mut targets: HashMap<&str, &str> = HashMap::new();
    for rel in rels.children_named("Relationship") {
        if let (Some(id), Some(target)) = (rel.attr("Id"), rel.attr("Target")) {
            targets.insert(id, target);
        }
    }

    let Some(sheets) = workbook.child("sheets") else {
        bail!("no <sheets> element in workbook.xml");
    };
    let mut out = Vec::new();
    for sheet in sheets.children_named("sheet") {
        let (Some(name), Some(rid)) = (sheet.attr("name"), sheet.attr("r:id")) else {
            continue;
        };
        let Some(&target) = targets.get(rid) else {
            continue;
        };
        let path = if let Some(stripped) = target.strip_prefix('/') {
            stripped.to_string()
        } else {
            format!("xl/{target}")
        };
        out.push((name.to_string(), path));
    }
    Ok(out)
}

pub(crate) fn columns_from_xlsx_ooxml(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<(String, Vec<ColumnProfile>)>> {
    let mut zip = ZipArchive::open(path)?;

    let workbook_xml = String::from_utf8(zip.read("xl/workbook.xml")?)
        .context("xl/workbook.xml is not valid UTF-8")?;
    let rels_xml = String::from_utf8(zip.read("xl/_rels/workbook.xml.rels")?)
        .context("xl/_rels/workbook.xml.rels is not valid UTF-8")?;
    let sheet_paths = xlsx_resolve_sheet_paths(&workbook_xml, &rels_xml)?;
    if sheet_paths.is_empty() {
        bail!("no sheets found in {path:?}");
    }

    let shared_strings = match zip.read("xl/sharedStrings.xml") {
        Ok(bytes) => {
            let text =
                String::from_utf8(bytes).context("xl/sharedStrings.xml is not valid UTF-8")?;
            xlsx_parse_shared_strings(&text)?
        }
        Err(_) => Vec::new(),
    };
    let is_date_format = match zip.read("xl/styles.xml") {
        Ok(bytes) => {
            let text = String::from_utf8(bytes).context("xl/styles.xml is not valid UTF-8")?;
            xlsx_parse_styles(&text)?
        }
        Err(_) => Vec::new(),
    };

    let mut out = Vec::new();
    for (sheet_name, sheet_path) in sheet_paths {
        // The worksheet XML - the one genuinely large part - is
        // streamed off a temp file through a bounded byte window,
        // never held resident. sharedStrings/styles stay whole
        // (a cell references them by index in arbitrary order).
        let mut sheet_tmp = zip
            .read_to_temp(&sheet_path)
            .with_context(|| format!("failed to read sheet '{sheet_name}' in {path:?}"))?;
        let mut win = XmlByteWindow::new(std::io::BufReader::new(sheet_tmp.as_file_mut()));
        let Some(profiles) = xlsx_parse_sheet_profiles(
            &mut win,
            &shared_strings,
            &is_date_format,
            nrows,
            n_samples,
        )?
        else {
            continue; // no cells at all - contributes no table
        };
        out.push((sheet_name, profiles));
    }

    // An empty workbook yields zero tables rather than an error
    // here (see the identical comment on the OOXML reader's own
    // empty case above): single-file mode re-raises the clean
    // error, directory mode skips with a note.
    Ok(out)
}

/// The OOXML (`.xlsx`) row-source for `render_sql_inline_flat`'s
/// `--sql-mode inline` second pass - re-resolves the requested sheet's
/// own archive path and re-reads `sharedStrings.xml`/`styles.xml`
/// exactly like `columns_from_xlsx_ooxml` does, then streams that one
/// sheet's own rows via `xlsx_stream_sheet_rows_for_sql`.
pub(crate) fn stream_xlsx_ooxml_sheet_rows_for_sql(
    path: &Path,
    sheet_name: &str,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let mut zip = ZipArchive::open(path)?;

    let workbook_xml = String::from_utf8(zip.read("xl/workbook.xml")?)
        .context("xl/workbook.xml is not valid UTF-8")?;
    let rels_xml = String::from_utf8(zip.read("xl/_rels/workbook.xml.rels")?)
        .context("xl/_rels/workbook.xml.rels is not valid UTF-8")?;
    let sheet_paths = xlsx_resolve_sheet_paths(&workbook_xml, &rels_xml)?;
    let sheet_path = sheet_paths
        .into_iter()
        .find_map(|(name, sheet_path)| (name == sheet_name).then_some(sheet_path))
        .with_context(|| format!("sheet '{sheet_name}' not found in {path:?}"))?;

    let shared_strings = match zip.read("xl/sharedStrings.xml") {
        Ok(bytes) => {
            let text =
                String::from_utf8(bytes).context("xl/sharedStrings.xml is not valid UTF-8")?;
            xlsx_parse_shared_strings(&text)?
        }
        Err(_) => Vec::new(),
    };
    let is_date_format = match zip.read("xl/styles.xml") {
        Ok(bytes) => {
            let text = String::from_utf8(bytes).context("xl/styles.xml is not valid UTF-8")?;
            xlsx_parse_styles(&text)?
        }
        Err(_) => Vec::new(),
    };

    let mut sheet_tmp = zip
        .read_to_temp(&sheet_path)
        .with_context(|| format!("failed to read sheet '{sheet_name}' in {path:?}"))?;
    let mut win = XmlByteWindow::new(std::io::BufReader::new(sheet_tmp.as_file_mut()));
    xlsx_stream_sheet_rows_for_sql(&mut win, &shared_strings, &is_date_format, sink)
}

// --- Hand-rolled ODF (.ods) reader ---
// Built on the same ZIP reader and XML parser .xlsx uses. ODF's own
// spreadsheet schema is considerably simpler than OOXML's for this
// project's purposes: a cell states its own value type directly
// (`office:value-type="date"`) and, for a date, its value is already
// a clean ISO 8601 string (`office:date-value="2024-01-15"`) - no
// epoch-serial arithmetic needed at all, unlike Excel's own system.
//
// The one genuinely tricky real-world convention is cell/row
// compression: `table:number-columns-repeated`/`table:number-rows-
// repeated` let a writer represent a long run of identical
// (typically empty) cells or rows without spelling each one out -
// real LibreOffice-authored files routinely pad a sheet out to its
// full max dimension this way (up to 1,048,576 rows / 16,384 columns
// per the ODF spec's own limits), so naively expanding every repeat
// into a real, materialized cell would be a genuine memory-blowup
// risk, not a hypothetical one. `ods_parse_sheet` tracks logical row/
// column *position* as repeats are walked, but only ever pushes a
// sparse entry for a cell that actually has content - an empty
// repeat, however large, never allocates anything - confirmed
// against calamine's own `ods.rs` (`read_row`/`get_datatype`) for the
// attribute names and priority order, not assumed.

const ODS_MAX_ROWS: usize = 1_048_576;
const ODS_MAX_COLUMNS: usize = 16_384;

fn ods_repeat_count(el: &XmlElement, attr: &str, max: usize) -> usize {
    el.attr(attr)
        .and_then(|s| s.parse::<usize>().ok())
        .unwrap_or(1)
        .clamp(1, max)
}

/// Extracts a cell's value as a display string, in the same priority
/// order as ODF itself defines (a numeric `office:value` wins over a
/// string, etc. - see `get_datatype` in calamine's `ods.rs`, verified
/// directly rather than assumed). `office:time-value` (an ISO 8601
/// duration like `"PT14H30M00S"`, not a plain time-of-day) is
/// deliberately left as its raw duration string rather than guessed
/// at - the same disclosed-gap treatment Avro's own `Duration`
/// logical type already gets elsewhere in this project, for the same
/// reason: a compound value with no single natural string form.
fn ods_cell_text(cell: &XmlElement) -> Option<String> {
    if let Some(v) = cell.attr("office:value") {
        // Parsed and re-stringified through f64 rather than passed
        // through verbatim - matching calamine's own
        // fast_float2::parse-then-Display round trip (confirmed
        // directly against its ods.rs source), which silently
        // normalizes away a written trailing ".0" on a whole number.
        // Found via a real mismatch against calamine's own output
        // for this exact fixture before being trusted.
        return Some(match v.parse::<f64>() {
            Ok(n) => n.to_string(),
            Err(_) => v.to_string(),
        });
    }
    if let Some(v) = cell.attr("office:date-value") {
        return Some(v.to_string());
    }
    if let Some(v) = cell.attr("office:time-value") {
        return Some(v.to_string());
    }
    if let Some(v) = cell.attr("office:boolean-value") {
        return Some((v.eq_ignore_ascii_case("true")).to_string());
    }
    if let Some(v) = cell.attr("office:string-value") {
        return Some(v.to_string());
    }
    if cell.attr("office:value-type") == Some("string") {
        let text: String = cell
            .children_named("text:p")
            .map(|p| p.text.as_str())
            .collect::<Vec<_>>()
            .join("\n");
        if !text.is_empty() {
            return Some(text);
        }
    }
    None
}

/// `(element name, attributes, was-self-closing)` for one start tag.
type OdsStartTag = (String, Vec<(String, String)>, bool);

/// A bounded byte-window over a `Read` for the `.ods` `content.xml`
/// and `.xlsx` worksheet walks - keeps at most one 64 KiB refill of
/// unconsumed bytes plus whatever the current row/record span needs,
/// discarding the consumed prefix. The direct sibling of
/// `xml_support`'s own `XmlWindow` (different feature gate, so a
/// deliberate small duplication) and of the JSON reader's
/// `ByteWindow`.
struct XmlByteWindow<R> {
    reader: R,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
}

impl<R: std::io::Read> XmlByteWindow<R> {
    const CHUNK: usize = 64 * 1024;

    fn new(reader: R) -> Self {
        XmlByteWindow {
            reader,
            buf: Vec::new(),
            pos: 0,
            eof: false,
        }
    }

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

    fn take(&mut self, n: usize, out: &mut Vec<u8>) -> Result<()> {
        for _ in 0..n {
            if self.bump(out)?.is_none() {
                bail!("unexpected end of XML");
            }
        }
        Ok(())
    }

    /// Advances past `n` already-inspected bytes without copying them.
    fn discard(&mut self, n: usize) -> Result<()> {
        self.ensure(n)?;
        self.pos += n.min(self.buf.len() - self.pos);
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
    /// uninterrupted run (a spreadsheet cell's own text), so this is
    /// the same "batch the common case" idea `parse_csv`'s own
    /// `InField` rewrite already applied - a real, profiler-confirmed
    /// hot loop on a large real `.ods`/`.xlsx` sheet. Never observes a
    /// partial multi-byte UTF-8 sequence as a false match, since `<`
    /// is single-byte ASCII and a continuation byte is always
    /// `0x80..=0xBF` - the same reasoning `parse_csv`'s own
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
    /// ends with `needle`. Bulk-copies every run that doesn't even
    /// contain `needle`'s first byte instead of testing `starts_with`
    /// one byte at a time - the same idea as `copy_until_lt` above,
    /// generalized to an arbitrary (short, fixed) needle: comment/PI
    /// bodies and close-tag names are the other long resident runs
    /// this window scans. A first-byte match that isn't a full needle
    /// match (rare) falls back to copying just that one byte and
    /// resuming the scan, exactly matching the old byte-at-a-time
    /// loop's own behavior for that case.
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

    fn skip_until(&mut self, needle: &str) -> Result<()> {
        let mut sink = Vec::new();
        self.copy_until(needle, &mut sink)
    }

    /// Skips whitespace, comments, PIs and a DOCTYPE - the same set
    /// `xml_skip_misc` skips over a resident buffer. Stops at the
    /// next `<` beginning a real tag, or at a non-`<` byte the
    /// caller handles itself.
    fn skip_misc(&mut self) -> Result<()> {
        loop {
            self.skip_ws()?;
            if self.starts_with("<!--")? {
                self.skip_until("-->")?;
            } else if self.starts_with("<?")? {
                self.skip_until("?>")?;
            } else if self.starts_with("<!")? {
                self.skip_until(">")?;
            } else {
                return Ok(());
            }
        }
    }

    /// With the cursor at `<`, copies the whole `<name ...>...</name>`
    /// (or `<name/>`) subtree into `out`, tracking tag-nesting depth;
    /// comments/PIs/CDATA are opaque and a `>` inside a quoted
    /// attribute value doesn't close a tag. Same logic as
    /// `xml_support::XmlWindow::scan_element`.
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
                self.bump(out)?; // '<'
                let (mut in_dq, mut in_sq, mut last_sig) = (false, false, b'<');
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
                    return Ok(());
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

    /// Consumes one element start tag at the cursor (`<name ...>` or
    /// `<name .../>`), returning name/attrs/self-closing via the
    /// module's own `&str`-based `xml_parse_name`/`xml_parse_attrs`
    /// over the scanned tag bytes. Leaves the cursor just past `>`.
    fn consume_start_tag(&mut self) -> Result<OdsStartTag> {
        if self.peek()? != Some(b'<') {
            bail!("expected an element start tag");
        }
        let mut tag = Vec::new();
        self.bump(&mut tag)?; // '<'
        let (mut in_dq, mut in_sq) = (false, false);
        loop {
            let Some(b) = self.bump(&mut tag)? else {
                bail!("unterminated element start tag");
            };
            match b {
                b'"' if !in_sq => in_dq = !in_dq,
                b'\'' if !in_dq => in_sq = !in_sq,
                b'>' if !in_dq && !in_sq => break,
                _ => {}
            }
        }
        let s = std::str::from_utf8(&tag).context("XML is not valid UTF-8")?;
        let mut p = 1usize; // past '<'
        let name = xml_parse_name(s, &mut p)?.to_string();
        let attrs = xml_parse_attrs(s, &mut p)?;
        xml_skip_ws(s.as_bytes(), &mut p);
        let self_closing = xml_starts_with(s.as_bytes(), p, "/>");
        Ok((name, attrs, self_closing))
    }

    /// The name of the element at the cursor (cursor unchanged), for
    /// dispatching a container's children without scanning a full
    /// subtree. A non-UTF-8 name comes back lossily - it just won't
    /// match any container name the caller checks for.
    fn peek_element_name(&mut self) -> Result<String> {
        self.ensure(256)?;
        let rest = &self.buf[self.pos..];
        let after = rest.strip_prefix(b"<").unwrap_or(rest);
        let end = after
            .iter()
            .position(|&b| b.is_ascii_whitespace() || b == b'>' || b == b'/' || b == b'=')
            .unwrap_or(after.len());
        Ok(String::from_utf8_lossy(&after[..end]).into_owned())
    }

    /// Scans one element subtree at the cursor and discards it.
    fn skip_element(&mut self) -> Result<()> {
        let mut sink = Vec::new();
        self.scan_element(&mut sink)
    }
}

/// An empty `<table:table>` (no rows, or self-closing) profiles as a
/// single unnamed, all-null column - exactly what `ods_parse_sheet` +
/// `SheetGrid::from_cells(&[], 1, 1)` + `into_column_profiles`
/// produced for the same shape.
fn ods_empty_table_profiles() -> Vec<ColumnProfile> {
    vec![ColumnAccumulatorState::new().into_profile(String::new(), 0)]
}

/// Streams one `<table:table>`'s rows off `win` (cursor just past
/// that table's own start tag), folding each `<table:table-row>`
/// subtree's cells into per-column `ColumnAccumulatorState`s exactly
/// as `ods_parse_sheet` + `SheetGrid::into_column_profiles` did over
/// a whole-DOM tree - so a sheet's rows are never all resident at
/// once, and no `SheetGrid` of sparse cells is ever built. Leaves
/// the cursor just past the matching `</table:table>`. Logical row 0
/// is the header; `table:number-rows-repeated` / `-columns-repeated`
/// advance logical position without materializing an empty repeat.
fn ods_stream_table_profiles<R: std::io::Read>(
    win: &mut XmlByteWindow<R>,
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    let mut header: Vec<Option<String>> = Vec::new();
    let mut states: Vec<ColumnAccumulatorState> = Vec::new();
    let mut max_row = 0usize;
    let mut max_col = 0usize;
    let mut row_pos = 0usize;
    let mut span: Vec<u8> = Vec::new();

    loop {
        win.skip_misc()?;
        if win.starts_with("</table:table>")? {
            win.discard("</table:table>".len())?;
            break;
        }
        match win.peek()? {
            None => break,
            Some(b'<') => {}
            Some(_) => {
                win.discard(1)?;
                continue;
            }
        }
        win.scan_element(&mut span)?;
        let text = std::str::from_utf8(&span)
            .with_context(|| format!("content.xml in {path:?} is not valid UTF-8"))?;
        let mut p = 0usize;
        let row_el = xml_parse_element(text, &mut p)?;
        if row_el.name != "table:table-row" {
            continue;
        }

        let row_repeat = ods_repeat_count(
            &row_el,
            "table:number-rows-repeated",
            ODS_MAX_ROWS.saturating_sub(row_pos),
        );

        let mut col_pos = 0usize;
        let mut row_cells: Vec<(usize, String)> = Vec::new();
        for cell_el in row_el
            .children_named("table:table-cell")
            .chain(row_el.children_named("table:covered-table-cell"))
        {
            let col_repeat = ods_repeat_count(
                cell_el,
                "table:number-columns-repeated",
                ODS_MAX_COLUMNS.saturating_sub(col_pos),
            );
            if let Some(value) = ods_cell_text(cell_el) {
                for i in 0..col_repeat {
                    row_cells.push((col_pos + i, value.clone()));
                }
                max_col = max_col.max(col_pos + col_repeat - 1);
            }
            col_pos += col_repeat;
        }

        if !row_cells.is_empty() {
            for r in 0..row_repeat {
                let logical = row_pos + r;
                if logical == 0 {
                    for (col, val) in &row_cells {
                        if *col >= header.len() {
                            header.resize(*col + 1, None);
                        }
                        header[*col] = Some(val.clone());
                    }
                } else {
                    let data_idx = logical - 1;
                    if nrows.is_some_and(|limit| data_idx >= limit) {
                        continue;
                    }
                    for (col, val) in &row_cells {
                        if *col >= states.len() {
                            states.resize_with(*col + 1, ColumnAccumulatorState::new);
                        }
                        states[*col].push(val.clone(), n_samples);
                    }
                }
            }
            max_row = max_row.max(row_pos + row_repeat - 1);
        }
        row_pos += row_repeat;
    }

    // `max_row`/`max_col` are 0-based maxima; row 0 is the header, so
    // `n_data_rows` (the row count every `missing_pct` is derived
    // from) is `max_row` and `ncol` is `max_col + 1` - the exact
    // `SheetGrid::from_cells(_, max_row + 1, max_col + 1)` shape.
    let ncol = max_col + 1;
    let mut headers: Vec<String> = vec![String::new(); ncol];
    for (col, value) in header.into_iter().enumerate() {
        if let (true, Some(v)) = (col < ncol, value) {
            headers[col] = v;
        }
    }
    states.resize_with(ncol, ColumnAccumulatorState::new);
    let n_data_rows = max_row;
    let total = nrows.map_or(n_data_rows, |limit| limit.min(n_data_rows));
    Ok(headers
        .into_iter()
        .zip(states)
        .map(|(name, state)| state.into_profile(name, total))
        .collect())
}

/// The ODF (`.ods`) row-source for `render_sql_inline_flat`'s
/// `--sql-mode inline` second pass, for one `<table:table>` at a
/// time - the same streaming shape `ods_stream_table_profiles` uses,
/// folding each row into `sink.accept` instead of a per-column
/// accumulator.
///
/// The one genuinely new piece of state this needs that the
/// profiling version doesn't: `ods_stream_table_profiles` can afford
/// to defer deciding whether a run of entirely-blank repeated rows
/// "counts" until it sees whether a *later* real row extends
/// `max_row` past it (a trailing blank block never does, so it's
/// invisible in the final `n_data_rows` - see that function's own
/// doc comment) - but this row-source has already committed each
/// row to `sink.accept` the instant it's read, and can't un-emit a
/// row later. So a run of blank rows is *held* in `pending_blank_
/// rows` (a count, not materialized) rather than emitted immediately:
/// if a later real row proves the run wasn't trailing after all,
/// every pending blank row is flushed as a genuine all-`NULL` row
/// right before it (preserving positional/count parity with
/// `n_data_rows`, so a column profiling declared `NOT NULL` - fully
/// populated across every *real* row - never receives a phantom
/// `NULL` from a row that was never really "in" the table); if the
/// table ends first, the pending count is simply discarded,
/// reproducing "trailing blank rows invisible" exactly.
fn ods_stream_table_rows_for_sql<R: std::io::Read>(
    win: &mut XmlByteWindow<R>,
    path: &Path,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let mut row_pos = 0usize;
    let mut span: Vec<u8> = Vec::new();
    let mut pending_blank_rows = 0usize;

    loop {
        if sink.done {
            break;
        }
        win.skip_misc()?;
        if win.starts_with("</table:table>")? {
            win.discard("</table:table>".len())?;
            break;
        }
        match win.peek()? {
            None => break,
            Some(b'<') => {}
            Some(_) => {
                win.discard(1)?;
                continue;
            }
        }
        win.scan_element(&mut span)?;
        let text = std::str::from_utf8(&span)
            .with_context(|| format!("content.xml in {path:?} is not valid UTF-8"))?;
        let mut p = 0usize;
        let row_el = xml_parse_element(text, &mut p)?;
        if row_el.name != "table:table-row" {
            continue;
        }

        let row_repeat = ods_repeat_count(
            &row_el,
            "table:number-rows-repeated",
            ODS_MAX_ROWS.saturating_sub(row_pos),
        );

        let mut col_pos = 0usize;
        let mut row_cells: Vec<(usize, String)> = Vec::new();
        for cell_el in row_el
            .children_named("table:table-cell")
            .chain(row_el.children_named("table:covered-table-cell"))
        {
            let col_repeat = ods_repeat_count(
                cell_el,
                "table:number-columns-repeated",
                ODS_MAX_COLUMNS.saturating_sub(col_pos),
            );
            if let Some(value) = ods_cell_text(cell_el) {
                for i in 0..col_repeat {
                    row_cells.push((col_pos + i, value.clone()));
                }
            }
            col_pos += col_repeat;
        }

        if row_cells.is_empty() {
            // Row 0 of this block, if present, is the header - never
            // a data row, so it never contributes to the pending count.
            let data_rows_here = if row_pos == 0 {
                row_repeat.saturating_sub(1)
            } else {
                row_repeat
            };
            pending_blank_rows += data_rows_here;
            row_pos += row_repeat;
            continue;
        }

        for r in 0..row_repeat {
            if sink.done {
                break;
            }
            let logical = row_pos + r;
            if logical == 0 {
                continue; // the header row - already reflected in `profiles`
            }
            while pending_blank_rows > 0 && !sink.done {
                sink.accept(vec![None; sink.header_len])?;
                pending_blank_rows -= 1;
            }
            if sink.done {
                break;
            }
            let mut row: Vec<Option<String>> = vec![None; sink.header_len];
            for (col, val) in &row_cells {
                if *col < row.len() {
                    row[*col] = Some(val.clone());
                }
            }
            sink.accept(row)?;
        }
        row_pos += row_repeat;
    }
    Ok(())
}

/// The ODF (`.ods`) row-source for `render_sql_inline_flat`'s
/// `--sql-mode inline` second pass - re-walks `content.xml`'s own
/// `<office:document-content>` -> `<office:body>` -> `<office:
/// spreadsheet>` container path exactly like `columns_from_ods` does,
/// then streams the requested `<table:table>`'s own rows via
/// `ods_stream_table_rows_for_sql`.
pub(crate) fn stream_ods_sheet_rows_for_sql(
    path: &Path,
    sheet_name: &str,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let mut zip = ZipArchive::open(path)?;
    let mut content = zip
        .read_to_temp("content.xml")
        .context("no content.xml in ODF archive")?;
    let mut win = XmlByteWindow::new(std::io::BufReader::new(content.as_file_mut()));

    let no_spreadsheet = || anyhow!("no <office:spreadsheet> element in {path:?}");

    win.skip_misc()?;
    let (_root, _root_attrs, root_sc) = win.consume_start_tag()?;
    if root_sc {
        return Err(no_spreadsheet());
    }

    for (container, close_tag) in [
        ("office:body", "</office:document-content>"),
        ("office:spreadsheet", "</office:body>"),
    ] {
        let mut entered = false;
        loop {
            win.skip_misc()?;
            if win.peek()?.is_none() || win.starts_with(close_tag)? {
                break;
            }
            if win.peek()? != Some(b'<') {
                win.discard(1)?;
                continue;
            }
            if win.peek_element_name()? == container {
                let (_n, _a, sc) = win.consume_start_tag()?;
                entered = !sc;
                break;
            }
            win.skip_element()?;
        }
        if !entered {
            return Err(no_spreadsheet());
        }
    }

    loop {
        win.skip_misc()?;
        if win.peek()?.is_none() || win.starts_with("</office:spreadsheet>")? {
            bail!("sheet '{sheet_name}' not found in {path:?}");
        }
        if win.peek()? != Some(b'<') {
            win.discard(1)?;
            continue;
        }
        if win.peek_element_name()? == "table:table" {
            let (_n, attrs, sc) = win.consume_start_tag()?;
            let name = attrs
                .iter()
                .find(|(k, _)| k == "table:name")
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| "Sheet1".to_string());
            if name != sheet_name {
                if !sc {
                    // Skip past this non-matching table's own close tag
                    // by scanning it as a throwaway profile pass would -
                    // reuse the existing skip-shaped streaming reader
                    // with no row-sources attached, just discarding.
                    ods_stream_table_profiles(&mut win, path, Some(0), 0)?;
                }
                continue;
            }
            if sc {
                return Ok(()); // an empty table - zero rows, nothing to emit
            }
            return ods_stream_table_rows_for_sql(&mut win, path, sink);
        }
        win.skip_element()?;
    }
}

pub(crate) fn columns_from_ods(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<(String, Vec<ColumnProfile>)>> {
    let mut zip = ZipArchive::open(path)?;
    let mut content = zip
        .read_to_temp("content.xml")
        .context("no content.xml in ODF archive")?;
    let mut win = XmlByteWindow::new(std::io::BufReader::new(content.as_file_mut()));

    let no_spreadsheet = || anyhow!("no <office:spreadsheet> element in {path:?}");

    // Walk `<office:document-content>` -> `<office:body>` ->
    // `<office:spreadsheet>`, consuming only each container's own
    // start tag and skipping non-matching siblings' whole subtrees,
    // so the sheet data is never parsed into one DOM. Only
    // `<table:table-row>` subtrees are ever materialized, one at a
    // time, off a bounded byte window over the decompressed
    // `content.xml` temp file.
    win.skip_misc()?;
    let (_root, _root_attrs, root_sc) = win.consume_start_tag()?;
    if root_sc {
        return Err(no_spreadsheet());
    }

    for (container, close_tag) in [
        ("office:body", "</office:document-content>"),
        ("office:spreadsheet", "</office:body>"),
    ] {
        let mut entered = false;
        loop {
            win.skip_misc()?;
            if win.peek()?.is_none() || win.starts_with(close_tag)? {
                break;
            }
            if win.peek()? != Some(b'<') {
                win.discard(1)?;
                continue;
            }
            if win.peek_element_name()? == container {
                let (_n, _a, sc) = win.consume_start_tag()?;
                entered = !sc;
                break;
            }
            win.skip_element()?;
        }
        if !entered {
            return Err(no_spreadsheet());
        }
    }

    let mut out: Vec<(String, Vec<ColumnProfile>)> = Vec::new();
    loop {
        win.skip_misc()?;
        if win.peek()?.is_none() || win.starts_with("</office:spreadsheet>")? {
            break;
        }
        if win.peek()? != Some(b'<') {
            win.discard(1)?;
            continue;
        }
        if win.peek_element_name()? == "table:table" {
            let (_n, attrs, sc) = win.consume_start_tag()?;
            let name = attrs
                .iter()
                .find(|(k, _)| k == "table:name")
                .map(|(_, v)| v.clone())
                .unwrap_or_else(|| "Sheet1".to_string());
            let profiles = if sc {
                ods_empty_table_profiles()
            } else {
                ods_stream_table_profiles(&mut win, path, nrows, n_samples)?
            };
            out.push((name, profiles));
            continue;
        }
        win.skip_element()?;
    }

    // An empty workbook yields zero tables rather than an error
    // here (see the identical comment on the OOXML reader's own
    // empty case above): single-file mode re-raises the clean
    // error, directory mode skips with a note.
    Ok(out)
}

// --- Hand-rolled OLE2 / Compound File Binary Format reader ---
// Legacy `.xls` isn't ZIP-based at all - it's Microsoft's own
// "structured storage" container ([MS-CFB], a mini filesystem inside
// one file, with a FAT-like allocation table and a directory tree of
// named streams), holding a stream named "Workbook" (or "Book" in
// very old Excel 95 files) that itself contains a BIFF8 record
// stream - the actual spreadsheet data. Every field and offset below
// was checked directly against a genuine file (produced by LibreOffice,
// installed specifically to get one, since no library available in
// this environment can write real .xls) byte-by-byte before being
// trusted, the same discipline this project applies everywhere else -
// notably confirming that even a small, realistic file's "Workbook"
// stream (a few KB) lands in the *mini* stream (sub-4096-byte streams
// are stored 64 bytes at a time inside the root entry's own stream,
// with their own separate mini-FAT allocation table) rather than the
// regular 512-byte sector chain, so that path isn't a rare corner
// case skippable for "big files only" - it's the common case for a
// realistically-sized spreadsheet.

const CFB_FREESECT: u32 = 0xFFFF_FFFF;
const CFB_ENDOFCHAIN: u32 = 0xFFFF_FFFE;

pub(crate) struct CfbFile {
    file: fs::File,
    sector_size: usize,
    mini_sector_size: usize,
    fat: Vec<u32>,
    mini_fat: Vec<u32>,
    mini_stream: Vec<u8>,
    mini_stream_cutoff: u32,
    directory: Vec<CfbDirEntry>,
}

struct CfbDirEntry {
    name: String,
    object_type: u8, // 0 = unused, 1 = storage, 2 = stream, 5 = root storage
    start_sector: u32,
    stream_size: u64,
    /// Directory ids of the red-black tree siblings and of the first
    /// child, `0xFFFF_FFFF` for none ([MS-CFB] 2.6.1).
    left: u32,
    right: u32,
    child: u32,
}

impl CfbFile {
    fn read_u16(data: &[u8], pos: usize) -> Result<u16> {
        let b = data
            .get(pos..pos + 2)
            .context("unexpected end of CFB data")?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    fn read_u32(data: &[u8], pos: usize) -> Result<u32> {
        let b = data
            .get(pos..pos + 4)
            .context("unexpected end of CFB data")?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn sector_offset(&self, sector: u32) -> usize {
        512 + sector as usize * self.sector_size
    }

    /// Follows a regular sector chain (via the main FAT) starting at
    /// `start`, concatenating every sector's raw bytes. Each sector is
    /// read fresh via `Seek`, never assuming the whole file is
    /// resident - a chain can jump to any sector, not just the next
    /// one in file order, so this can't be a simple forward-only scan.
    fn read_chain(&mut self, start: u32) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut sector = start;
        // A sector is in one chain once. A chain that comes back to a sector
        // would be read again and again (a `fat.len()` count of loops of
        // one whole sector each, which is up to 1 MiB for the largest sector
        // size), so a second visit ends the read.
        let mut visited = vec![false; self.fat.len()];
        while sector != CFB_ENDOFCHAIN {
            if let Some(seen) = visited.get_mut(sector as usize) {
                if *seen {
                    bail!("CFB sector chain does not terminate (likely corrupt file)");
                }
                *seen = true;
            }
            let offset = self.sector_offset(sector);
            let mut chunk = vec![0u8; self.sector_size];
            self.file
                .seek(SeekFrom::Start(offset as u64))
                .context("truncated CFB sector chain")?;
            self.file
                .read_exact(&mut chunk)
                .context("truncated CFB sector chain")?;
            out.extend_from_slice(&chunk);
            sector = *self
                .fat
                .get(sector as usize)
                .context("CFB sector chain references an out-of-range sector")?;
        }
        Ok(out)
    }

    /// Follows a mini-sector chain (via the mini FAT) starting at
    /// `start`, extracting 64-byte mini-sectors from the already-read
    /// mini stream (itself the root directory entry's regular stream).
    fn read_mini_chain(&self, start: u32) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        let mut sector = start;
        // As in `read_chain`: a mini-sector is in one chain once.
        let mut visited = vec![false; self.mini_fat.len()];
        while sector != CFB_ENDOFCHAIN {
            if let Some(seen) = visited.get_mut(sector as usize) {
                if *seen {
                    bail!("CFB mini-sector chain does not terminate (likely corrupt file)");
                }
                *seen = true;
            }
            let offset = sector as usize * self.mini_sector_size;
            let chunk = self
                .mini_stream
                .get(offset..offset + self.mini_sector_size)
                .context("truncated CFB mini-sector chain")?;
            out.extend_from_slice(chunk);
            sector = *self
                .mini_fat
                .get(sector as usize)
                .context("CFB mini-sector chain references an out-of-range sector")?;
        }
        Ok(out)
    }

    pub(crate) fn open(path: &Path) -> Result<Self> {
        let mut file = fs::File::open(path).with_context(|| format!("failed to read {path:?}"))?;
        // Read only the fixed 512-byte header up front - a `Read::take`
        // (rather than a fixed-size `read_exact`) so a genuinely
        // too-small file still reaches the length check below with
        // whatever short prefix it actually has, instead of failing on
        // a generic I/O error first.
        let mut header = Vec::new();
        file.by_ref()
            .take(512)
            .read_to_end(&mut header)
            .with_context(|| format!("failed to read {path:?}"))?;
        if header.len() < 512 || header[0..8] != [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1] {
            bail!("not a valid OLE2/Compound File Binary file (bad signature)");
        }
        let sector_shift = Self::read_u16(&header, 30)?;
        let mini_sector_shift = Self::read_u16(&header, 32)?;
        let num_fat_sectors = Self::read_u32(&header, 44)?;
        let first_dir_sector = Self::read_u32(&header, 48)?;
        let mini_stream_cutoff = Self::read_u32(&header, 56)?;
        let first_minifat_sector = Self::read_u32(&header, 60)?;
        let num_minifat_sectors = Self::read_u32(&header, 64)?;
        let first_difat_sector = Self::read_u32(&header, 68)?;
        let num_difat_sectors = Self::read_u32(&header, 72)?;
        if !(6..=20).contains(&sector_shift) || !(2..=20).contains(&mini_sector_shift) {
            bail!("unsupported OLE2 sector size");
        }
        let sector_size = 1usize << sector_shift;
        let mini_sector_size = 1usize << mini_sector_shift;

        // The DIFAT: 109 entries embedded in the header, followed by
        // any number of dedicated DIFAT sectors (each holding
        // sector_size/4 - 1 more entries, plus a trailing pointer to
        // the next DIFAT sector) - read fresh via Seek, never the
        // whole file.
        let mut fat_sector_locations = Vec::new();
        for i in 0..109 {
            let entry = Self::read_u32(&header, 76 + i * 4)?;
            if entry != CFB_FREESECT {
                fat_sector_locations.push(entry);
            }
        }
        if num_difat_sectors > 0 {
            let mut sector = first_difat_sector;
            let entries_per_sector = sector_size / 4 - 1;
            // The header gives the count, and a hostile file can make it
            // 4 billion with a DIFAT sector that points to itself. Each
            // DIFAT sector is in the chain once.
            let mut seen_difat: std::collections::HashSet<u32> = std::collections::HashSet::new();
            for _ in 0..num_difat_sectors {
                if !seen_difat.insert(sector) {
                    bail!("the CFB DIFAT chain does not terminate (likely corrupt file)");
                }
                let offset = 512 + sector as usize * sector_size;
                let mut chunk = vec![0u8; sector_size];
                file.seek(SeekFrom::Start(offset as u64))
                    .context("truncated CFB DIFAT sector")?;
                file.read_exact(&mut chunk)
                    .context("truncated CFB DIFAT sector")?;
                for i in 0..entries_per_sector {
                    let entry = u32::from_le_bytes(chunk[i * 4..i * 4 + 4].try_into().unwrap());
                    if entry != CFB_FREESECT {
                        fat_sector_locations.push(entry);
                    }
                }
                sector = u32::from_le_bytes(
                    chunk[entries_per_sector * 4..entries_per_sector * 4 + 4]
                        .try_into()
                        .unwrap(),
                );
                if sector == CFB_ENDOFCHAIN {
                    break;
                }
            }
        }

        // The FAT itself: each listed sector holds sector_size/4
        // u32 entries - read fresh via Seek, bounded by sector count
        // (small metadata), never the whole file.
        let mut fat = Vec::new();
        // A FAT sector is listed once. A list that names one sector many
        // times would make a FAT of the size of that sector times the count.
        let mut seen_fat: std::collections::HashSet<u32> = std::collections::HashSet::new();
        for &sector in &fat_sector_locations {
            if !seen_fat.insert(sector) {
                bail!("a CFB FAT sector is listed twice (likely corrupt file)");
            }
            let offset = 512 + sector as usize * sector_size;
            let mut chunk = vec![0u8; sector_size];
            file.seek(SeekFrom::Start(offset as u64))
                .context("truncated CFB FAT sector")?;
            file.read_exact(&mut chunk)
                .context("truncated CFB FAT sector")?;
            for i in 0..sector_size / 4 {
                fat.push(u32::from_le_bytes(
                    chunk[i * 4..i * 4 + 4].try_into().unwrap(),
                ));
            }
        }
        let _ = num_fat_sectors; // informational only; fat_sector_locations is authoritative

        let mut cfb = CfbFile {
            file,
            sector_size,
            mini_sector_size,
            fat,
            mini_fat: Vec::new(),
            mini_stream: Vec::new(),
            mini_stream_cutoff,
            directory: Vec::new(),
        };

        // Directory entries: a chain of sector_size-byte sectors, each
        // holding sector_size/128 fixed 128-byte entries.
        let dir_bytes = cfb.read_chain(first_dir_sector)?;
        let mut directory = Vec::new();
        for entry in dir_bytes.chunks(128) {
            if entry.len() < 128 {
                break;
            }
            let name_len = u16::from_le_bytes([entry[64], entry[65]]) as usize;
            // The name field has 64 bytes, so a length over 64 is not a
            // length (the first version sliced the 128-byte entry to
            // `name_len - 2` and panicked for a length over 130).
            if !(2..=64).contains(&name_len) {
                // An unused entry still holds its slot: the sibling and
                // child links of the others are indices into this list.
                directory.push(CfbDirEntry {
                    name: String::new(),
                    object_type: 0,
                    start_sector: CFB_ENDOFCHAIN,
                    stream_size: 0,
                    left: CFB_FREESECT,
                    right: CFB_FREESECT,
                    child: CFB_FREESECT,
                });
                continue;
            }
            // name_len includes the trailing UTF-16 null terminator.
            // `chunks_exact`: an odd length leaves one byte, which is not a
            // code unit (`chunks` gave a one-byte chunk and a panic).
            let name_utf16: Vec<u16> = entry[0..name_len - 2]
                .chunks_exact(2)
                .map(|b| u16::from_le_bytes([b[0], b[1]]))
                .collect();
            let name = String::from_utf16_lossy(&name_utf16);
            let object_type = entry[66];
            let start_sector = u32::from_le_bytes(entry[116..120].try_into().unwrap());
            let stream_size = u64::from_le_bytes(entry[120..128].try_into().unwrap());
            directory.push(CfbDirEntry {
                name,
                object_type,
                start_sector,
                stream_size,
                left: u32::from_le_bytes(entry[68..72].try_into().unwrap()),
                right: u32::from_le_bytes(entry[72..76].try_into().unwrap()),
                child: u32::from_le_bytes(entry[76..80].try_into().unwrap()),
            });
        }
        cfb.directory = directory;

        // The root entry's own stream *is* the mini stream every small
        // stream's data actually lives inside.
        if let Some(root) = cfb.directory.iter().find(|e| e.object_type == 5) {
            let root_start_sector = root.start_sector;
            let root_stream_size = root.stream_size;
            if root_start_sector != CFB_ENDOFCHAIN {
                cfb.mini_stream = cfb.read_chain(root_start_sector)?;
                cfb.mini_stream.truncate(root_stream_size as usize);
            }
        }
        if num_minifat_sectors > 0 {
            let minifat_bytes = cfb.read_chain(first_minifat_sector)?;
            cfb.mini_fat = minifat_bytes
                .chunks(4)
                .filter(|c| c.len() == 4)
                .map(|c| u32::from_le_bytes(c.try_into().unwrap()))
                .collect();
        }

        Ok(cfb)
    }

    pub(crate) fn read_stream(&mut self, name: &str) -> Result<Vec<u8>> {
        let entry = self
            .directory
            .iter()
            .find(|e| e.object_type == 2 && e.name == name)
            .ok_or_else(|| anyhow!("no '{name}' stream in this OLE2 file"))?;
        let start_sector = entry.start_sector;
        let stream_size = entry.stream_size;
        let mut bytes = if stream_size < u64::from(self.mini_stream_cutoff) {
            self.read_mini_chain(start_sector)?
        } else {
            self.read_chain(start_sector)?
        };
        bytes.truncate(stream_size as usize);
        Ok(bytes)
    }

    /// The entries directly inside storage `id` (0 is the root), in
    /// tree order: an in-order walk of the sibling tree under its
    /// first child, with a visit cap so a corrupt (cyclic) tree ends.
    pub(crate) fn children_of(&self, id: usize) -> Vec<usize> {
        let mut out = Vec::new();
        let Some(entry) = self.directory.get(id) else {
            return out;
        };
        let mut stack: Vec<usize> = Vec::new();
        let mut node = entry.child;
        let mut budget = self.directory.len() * 2 + 2;
        loop {
            while node != CFB_FREESECT && (node as usize) < self.directory.len() {
                if budget == 0 {
                    return out;
                }
                budget -= 1;
                stack.push(node as usize);
                node = self.directory[node as usize].left;
            }
            let Some(top) = stack.pop() else {
                break;
            };
            out.push(top);
            node = self.directory[top].right;
        }
        out
    }

    /// `(name, is_storage)` of directory entry `id`.
    pub(crate) fn entry_info(&self, id: usize) -> Option<(&str, bool)> {
        let e = self.directory.get(id)?;
        match e.object_type {
            1 | 5 => Some((e.name.as_str(), true)),
            2 => Some((e.name.as_str(), false)),
            _ => None,
        }
    }

    /// The bytes of stream entry `id`.
    pub(crate) fn read_entry(&mut self, id: usize) -> Result<Vec<u8>> {
        let entry = self
            .directory
            .get(id)
            .filter(|e| e.object_type == 2)
            .context("not a stream in this OLE2 file")?;
        let (start, size) = (entry.start_sector, entry.stream_size);
        let mut bytes = if size < u64::from(self.mini_stream_cutoff) {
            self.read_mini_chain(start)?
        } else {
            self.read_chain(start)?
        };
        bytes.truncate(size as usize);
        Ok(bytes)
    }

    /// Cheap existence check used only for content-based format
    /// dispatch (`columns_from_xlsx`) - avoids reading and copying a
    /// stream's full bytes just to decide whether this OLE2 file looks
    /// like a `.xls` workbook at all.
    pub(crate) fn has_stream(&self, name: &str) -> bool {
        self.directory
            .iter()
            .any(|e| e.object_type == 2 && e.name == name)
    }
}

// --- Hand-rolled BIFF8 (.xls) reader ---
// Sits on top of the OLE2/CFBF reader above (the container format) - a
// `.xls` file's actual spreadsheet content lives in one CFB stream
// named "Workbook" (or, rarely, the older name "Book"), itself a
// stream of BIFF8 records: 2-byte type + 2-byte length + that many
// bytes of data ([MS-XLS] 2.3). Every field layout, record-type
// number, and encoding rule below was ported directly from calamine's
// own `xls.rs`/`cfb.rs`/`formats.rs` (checked against the actual
// installed crate source, not recalled from memory - the same
// discipline every other hand-rolled reader in this project follows),
// then verified end-to-end against calamine's own output on a real,
// LibreOffice-exported `.xls` fixture before being trusted.
//
// Deliberately scoped to BIFF8 only - the version every writer anyone
// would actually feed this tool today produces (Excel 97-2003 itself,
// and LibreOffice's own "MS Excel 97" export filter, confirmed
// directly rather than assumed while building the test fixture for
// this reader). An older BIFF2-5 stream is a clear, disclosed error
// instead of guessed-at - there's no fixture to verify that path
// against, the same "no fixture, no trust" boundary this project
// already draws for SAS7BDAT and (see below) `.xlsb`.
//
// Two more deliberate scope boundaries, both chosen because calamine's
// own reference implementation draws them in the same place, so
// matching them keeps this reader's output provably identical rather
// than accidentally more (or less) capable in an untested way:
//   - Only the SST (shared string table) reads a string that spans a
//     CONTINUE record (`xls_read_dbcs`/`xls_read_rich_extended_string`,
//     mirroring calamine's `read_dbcs`/`read_rich_extended_string`,
//     called through `Record`'s own `continue_record()`). A LABEL
//     cell's inline string and a FORMAT record's custom format code
//     are read through a single non-continuing decode
//     (`xls_decode_plain`, mirroring `XlsEncoding::decode_to`'s own
//     `min(stream.len(), len)` truncate-don't-error behavior) exactly
//     because calamine's `parse_label`/`parse_format` do the same -
//     confirmed directly against their source rather than assumed.
//   - "Compressed" (1-byte-per-character) string content is decoded as
//     Latin-1 (each byte maps directly to the same Unicode code point)
//     rather than through a real per-codepage charset table the way
//     calamine's `XlsEncoding` (via the `codepage`/`encoding_rs`
//     crates) does. This is the same "not standards-complete, correct
//     for the overwhelming common case" tradeoff already made for
//     `is_email`/`is_url` elsewhere in this project - it only differs
//     from a true Windows-1252 decode in the rare 0x80-0x9F control
//     range, and "uncompressed" (real UTF-16LE) content, used for
//     anything outside plain ASCII by any modern writer, is decoded
//     exactly regardless of codepage.

fn xls_read_u16(data: &[u8], pos: usize) -> Result<u16> {
    let b = data
        .get(pos..pos + 2)
        .context("unexpected end of BIFF record data")?;
    Ok(u16::from_le_bytes([b[0], b[1]]))
}

fn xls_read_u32(data: &[u8], pos: usize) -> Result<u32> {
    let b = data
        .get(pos..pos + 4)
        .context("unexpected end of BIFF record data")?;
    Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
}

fn xls_read_i32(data: &[u8], pos: usize) -> Result<i32> {
    Ok(xls_read_u32(data, pos)? as i32)
}

fn xls_read_f64(data: &[u8], pos: usize) -> Result<f64> {
    let b = data
        .get(pos..pos + 8)
        .context("unexpected end of BIFF record data")?;
    Ok(f64::from_le_bytes(b.try_into().unwrap()))
}

fn xls_builtin_format_is_date(ifmt: u16) -> bool {
    matches!(ifmt, 14..=22 | 45 | 46 | 47)
}

/// A BIFF record's data, plus any CONTINUE records ([MS-XLS 2.4.54])
/// immediately following it - a record whose content exceeds the
/// ~8KB per-record limit is split across a base record and one or
/// more CONTINUE records, and only a handful of field types (notably
/// SST strings) are ever read across that boundary. Mirrors
/// calamine's own `Record`/`RecordIter` exactly, including
/// `continue_record()`'s "advance to the next stored continuation, or
/// report none left" contract.
struct XlsRecord<'a> {
    typ: u16,
    data: &'a [u8],
    cont: Vec<&'a [u8]>,
}

impl<'a> XlsRecord<'a> {
    fn continue_record(&mut self) -> bool {
        if self.cont.is_empty() {
            false
        } else {
            self.data = self.cont.remove(0);
            true
        }
    }

    fn skip(&mut self, mut len: usize) -> Result<()> {
        while len > 0 {
            if self.data.is_empty() && !self.continue_record() {
                bail!("BIFF CONTINUE record ended before an expected field could be skipped");
            }
            let l = len.min(self.data.len());
            self.data = &self.data[l..];
            len -= l;
        }
        Ok(())
    }
}

struct XlsRecordIter<'a> {
    stream: &'a [u8],
}

impl<'a> Iterator for XlsRecordIter<'a> {
    type Item = Result<XlsRecord<'a>>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.stream.len() < 4 {
            return if self.stream.is_empty() {
                None
            } else {
                Some(Err(anyhow!("truncated BIFF record header")))
            };
        }
        let typ = match xls_read_u16(self.stream, 0) {
            Ok(v) => v,
            Err(e) => return Some(Err(e)),
        };
        let len = match xls_read_u16(self.stream, 2) {
            Ok(v) => v as usize,
            Err(e) => return Some(Err(e)),
        };
        if self.stream.len() < len + 4 {
            return Some(Err(anyhow!("truncated BIFF record body")));
        }
        let (record_bytes, rest) = self.stream.split_at(len + 4);
        self.stream = rest;
        let data = &record_bytes[4..];

        // Splice in every immediately-following CONTINUE record
        // (type 0x003C) - these aren't independent records, just this
        // one's overflow content.
        let mut cont = Vec::new();
        loop {
            if self.stream.len() < 4 {
                break;
            }
            let next_typ = match xls_read_u16(self.stream, 0) {
                Ok(v) => v,
                Err(e) => return Some(Err(e)),
            };
            if next_typ != 0x003C {
                break;
            }
            let cont_len = match xls_read_u16(self.stream, 2) {
                Ok(v) => v as usize,
                Err(e) => return Some(Err(e)),
            };
            if self.stream.len() < cont_len + 4 {
                return Some(Err(anyhow!("truncated BIFF CONTINUE record")));
            }
            let (chunk, rest) = self.stream.split_at(cont_len + 4);
            cont.push(&chunk[4..]);
            self.stream = rest;
        }

        Some(Ok(XlsRecord { typ, data, cont }))
    }
}

/// Decodes `len` characters from a single, non-continuing buffer -
/// used for the two field types calamine itself never reads across a
/// CONTINUE boundary (a LABEL cell's inline string, a FORMAT record's
/// custom format code). Truncates cleanly if `data` runs short rather
/// than erroring, mirroring `XlsEncoding::decode_to`'s own
/// `min(stream.len(), len)` behavior exactly (verified directly
/// against calamine's `cfb.rs` source) - a malformed/truncated file
/// degrades to a shorter string, not a hard failure, the same
/// leniency this project's other plain-text-ish formats (TOML/YAML/
/// INI truncated mid-file) already show.
fn xls_decode_plain(data: &[u8], len: usize, high_byte: bool) -> String {
    if high_byte {
        let l = (data.len() / 2).min(len);
        let units: Vec<u16> = data[..2 * l]
            .chunks_exact(2)
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        char::decode_utf16(units)
            .map(|r| r.unwrap_or('\u{FFFD}'))
            .collect()
    } else {
        let l = data.len().min(len);
        data[..l].iter().map(|&b| b as char).collect()
    }
}

/// `XLUnicodeString` [MS-XLS 2.5.294], BIFF8 form only: a 2-byte
/// `cch`, a 1-byte flags byte (bit 0 = uncompressed/UTF-16 vs
/// compressed/1-byte), then the character data itself.
fn xls_parse_unicode_string(data: &[u8]) -> Result<String> {
    if data.len() < 3 {
        if data.len() == 2 && xls_read_u16(data, 0)? == 0 {
            return Ok(String::new());
        }
        bail!("truncated BIFF unicode string");
    }
    let cch = xls_read_u16(data, 0)? as usize;
    let high_byte = data[2] & 0x1 != 0;
    Ok(xls_decode_plain(&data[3..], cch, high_byte))
}

/// `ShortXLUnicodeString` [MS-XLS 2.5.240], BIFF8 form: a 1-byte
/// `cch`, a 1-byte flags byte, then the character data itself - used
/// for a BOUNDSHEET8 record's sheet name.
fn xls_parse_short_string(data: &[u8]) -> Result<String> {
    if data.len() < 2 {
        bail!("truncated BIFF short string");
    }
    let cch = data[0] as usize;
    let high_byte = data[1] & 0x1 != 0;
    Ok(xls_decode_plain(&data[2..], cch, high_byte))
}

/// CONTINUE-aware character decode, used only by SST string reading
/// (`xls_read_rich_extended_string`) - mirrors calamine's `read_dbcs`
/// exactly, including erroring (rather than silently truncating) if
/// the CONTINUE chain runs out mid-string, and re-reading a fresh
/// compressed/uncompressed flag byte from the start of each
/// continuation, per [MS-XLS 2.5.293].
fn xls_read_dbcs(r: &mut XlsRecord, mut len: usize, mut high_byte: bool) -> Result<String> {
    let mut units: Vec<u16> = Vec::with_capacity(len);
    while len > 0 {
        if r.data.is_empty() {
            if !r.continue_record() {
                bail!("BIFF SST string ran past the end of its CONTINUE chain");
            }
            if r.data.is_empty() {
                bail!("empty BIFF CONTINUE record mid-string");
            }
            high_byte = r.data[0] & 0x1 != 0;
            r.data = &r.data[1..];
            continue;
        }
        if high_byte {
            if r.data.len() < 2 {
                bail!(
                    "a double-byte SST character was split across a CONTINUE record \
                         boundary (not expected in a well-formed BIFF8 file)"
                );
            }
            units.push(u16::from_le_bytes([r.data[0], r.data[1]]));
            r.data = &r.data[2..];
        } else {
            units.push(r.data[0] as u16);
            r.data = &r.data[1..];
        }
        len -= 1;
    }
    Ok(char::decode_utf16(units)
        .map(|r| r.unwrap_or('\u{FFFD}'))
        .collect())
}

/// `XLUnicodeRichExtendedString` [MS-XLS 2.5.293] - one SST entry.
/// Beyond the plain unicode string, it can carry a formatting-run
/// block (`rgRun`, skipped - this project only ever wants a cell's
/// plain text) and an "ExtRst" phonetic-text block (also skipped);
/// both are just byte-counted and stepped over via `XlsRecord::skip`,
/// which itself is CONTINUE-aware.
fn xls_read_rich_extended_string(r: &mut XlsRecord) -> Result<String> {
    if r.data.is_empty() {
        return Ok(String::new());
    }
    if r.data.len() < 3 {
        bail!("truncated BIFF rich string header");
    }
    let cch = xls_read_u16(r.data, 0)? as usize;
    let flags = r.data[2];
    r.data = &r.data[3..];
    let high_byte = flags & 0x1 != 0;

    let mut c_run = 0usize;
    let mut cb_ext_rst = 0usize;
    if flags & 0x8 != 0 {
        if r.data.len() < 2 {
            bail!("truncated BIFF rich string cRun field");
        }
        c_run = xls_read_u16(r.data, 0)? as usize;
        r.data = &r.data[2..];
    }
    if flags & 0x4 != 0 {
        if r.data.len() < 4 {
            bail!("truncated BIFF rich string cbExtRst field");
        }
        cb_ext_rst = xls_read_i32(r.data, 0)? as usize;
        r.data = &r.data[4..];
    }

    let s = xls_read_dbcs(r, cch, high_byte)?;
    r.skip(c_run * 4)?;
    r.skip(cb_ext_rst)?;
    Ok(s)
}

/// SST (Shared String Table) [MS-XLS 2.4.265]: an 8-byte header
/// (`cstTotal`/`cstUnique`, both unused here - the string count is
/// just "however many rich extended strings are packed into the
/// record and its CONTINUE chain") followed by that many entries.
fn xls_parse_sst(r: &mut XlsRecord) -> Result<Vec<String>> {
    if r.data.len() < 8 {
        bail!("truncated SST record");
    }
    r.data = &r.data[8..];
    let mut sst = Vec::new();
    while !r.data.is_empty() || r.continue_record() {
        sst.push(xls_read_rich_extended_string(r)?);
    }
    Ok(sst)
}

/// RK's compact 4-byte numeric encoding [MS-XLS 2.5.122]: the 4 bytes
/// become the *high* 32 bits of an IEEE-754 double (low 32 implicit
/// zero), except the low 2 bits of the first byte are repurposed as
/// flags rather than being part of the value - bit 0 (`fX100`) means
/// "divide the final value by 100", bit 1 (`fInt`) means "this is a
/// 30-bit integer, left-shifted by 2, rather than a truncated
/// double". Ported field-for-field from calamine's own `rk_num`.
fn xls_rk_decode(val: [u8; 4]) -> Result<f64> {
    let d100 = val[0] & 1 != 0;
    let is_int = val[0] & 2 != 0;
    let mut v = [0u8; 8];
    v[4..8].copy_from_slice(&val);
    v[4] &= 0xFC;
    let raw = if is_int {
        (i32::from_le_bytes(v[4..8].try_into().unwrap()) >> 2) as f64
    } else {
        f64::from_le_bytes(v)
    };
    Ok(if d100 { raw / 100.0 } else { raw })
}

fn xls_numeric_cell_text(value: f64, is_date: bool) -> String {
    if is_date {
        xlsx_format_serial(value)
    } else {
        value.to_string()
    }
}

/// NUMBER [MS-XLS 2.4.190]: row/col/XF-index + a plain 8-byte double.
fn xls_parse_number(data: &[u8], is_date_by_xf: &[bool]) -> Result<(u32, u32, String)> {
    let d = data.get(0..14).context("truncated NUMBER record")?;
    let row = xls_read_u16(d, 0)? as u32;
    let col = xls_read_u16(d, 2)? as u32;
    let ifmt = xls_read_u16(d, 4)? as usize;
    let v = xls_read_f64(d, 6)?;
    let is_date = is_date_by_xf.get(ifmt).copied().unwrap_or(false);
    Ok((row, col, xls_numeric_cell_text(v, is_date)))
}

/// RK [MS-XLS 2.5.122 cell record form]: row/col/XF-index + the
/// 4-byte RK-encoded value.
fn xls_parse_rk(data: &[u8], is_date_by_xf: &[bool]) -> Result<(u32, u32, String)> {
    let d = data.get(0..10).context("truncated RK record")?;
    let row = xls_read_u16(d, 0)? as u32;
    let col = xls_read_u16(d, 2)? as u32;
    let ifmt = xls_read_u16(d, 4)? as usize;
    let val: [u8; 4] = d[6..10].try_into().unwrap();
    let v = xls_rk_decode(val)?;
    let is_date = is_date_by_xf.get(ifmt).copied().unwrap_or(false);
    Ok((row, col, xls_numeric_cell_text(v, is_date)))
}

/// MULRK [MS-XLS 2.4.176]: several RK cells across one row packed
/// into a single record - row, first column, `(ifmt, value)` per
/// column, then the last column index.
fn xls_parse_mul_rk(data: &[u8], is_date_by_xf: &[bool]) -> Result<Vec<(u32, u32, String)>> {
    if data.len() < 6 {
        bail!("truncated MULRK record");
    }
    let row = xls_read_u16(data, 0)? as u32;
    let col_first = xls_read_u16(data, 2)? as u32;
    let col_last = xls_read_u16(data, data.len() - 2)? as u32;
    let expected = 6 + 6 * (col_last.saturating_sub(col_first) as usize + 1);
    if data.len() != expected {
        bail!("MULRK record length does not match its own column range");
    }
    let body = &data[4..data.len() - 2];
    let mut out = Vec::new();
    for (i, chunk) in body.chunks_exact(6).enumerate() {
        let ifmt = xls_read_u16(chunk, 0)? as usize;
        let val: [u8; 4] = chunk[2..6].try_into().unwrap();
        let v = xls_rk_decode(val)?;
        let is_date = is_date_by_xf.get(ifmt).copied().unwrap_or(false);
        out.push((row, col_first + i as u32, xls_numeric_cell_text(v, is_date)));
    }
    Ok(out)
}

/// LABEL [MS-XLS 2.4.148] (and the near-identical RString, 0x00D6):
/// row/col/XF-index (unused - a label's own value is never a date)
/// + an `XLUnicodeString`.
fn xls_parse_label(data: &[u8]) -> Result<(u32, u32, String)> {
    if data.len() < 6 {
        bail!("truncated LABEL record");
    }
    let row = xls_read_u16(data, 0)? as u32;
    let col = xls_read_u16(data, 2)? as u32;
    let s = xls_parse_unicode_string(&data[6..])?;
    Ok((row, col, s))
}

/// LABELSST [MS-XLS 2.4.149]: row/col/XF-index + a 4-byte index into
/// the SST. A file with a LABELSST whose index is somehow out of
/// range (shouldn't happen in a well-formed file) is skipped rather
/// than fabricating a value, the same "no fixture, no trust" caution
/// this project applies elsewhere.
fn xls_parse_label_sst(data: &[u8], sst: &[String]) -> Result<Option<(u32, u32, String)>> {
    if data.len() < 10 {
        bail!("truncated LABELSST record");
    }
    let row = xls_read_u16(data, 0)? as u32;
    let col = xls_read_u16(data, 2)? as u32;
    let idx = xls_read_u32(data, 6)? as usize;
    Ok(sst.get(idx).map(|s| (row, col, s.clone())))
}

fn xls_error_code_to_string(code: u8) -> Result<String> {
    Ok(match code {
        0x00 => "#NULL!",
        0x07 => "#DIV/0!",
        0x0F => "#VALUE!",
        0x17 => "#REF!",
        0x1D => "#NAME?",
        0x24 => "#NUM!",
        0x2A => "#N/A",
        0x2B => "#GETTING_DATA",
        e => bail!("unrecognized BIFF error code {e:#04x}"),
    }
    .to_string())
}

/// BoolErr [MS-XLS 2.4.21 / 2.5.16]: row/col/XF-index, then either a
/// boolean byte or an error-code byte, selected by a trailing flag
/// byte.
fn xls_parse_bool_err(data: &[u8]) -> Result<(u32, u32, String)> {
    if data.len() < 8 {
        bail!("truncated BoolErr record");
    }
    let row = xls_read_u16(data, 0)? as u32;
    let col = xls_read_u16(data, 2)? as u32;
    let s = match data[7] {
        0x00 => (data[6] != 0).to_string(),
        0x01 => xls_error_code_to_string(data[6])?,
        e => bail!("unrecognized BIFF BoolErr fError byte {e:#04x}"),
    };
    Ok((row, col, s))
}

/// A FORMULA record's cached result value [MS-XLS 2.5.198.2] - an
/// 8-byte field that's either a plain double, or (signalled by its
/// last 2 bytes both being 0xFF) a tagged bool/error/blank/"string
/// follows in the next STRING record" marker. Ported directly from
/// calamine's `parse_formula_value`; this project deliberately reads
/// only this cached value; it doesn't parse the formula's own token
/// stream (`rgce`) into a formula string, mirroring how the OOXML
/// reader already only surfaces a formula cell's cached `<v>` value.
fn xls_parse_formula_value(data: &[u8], is_date: bool) -> Result<Option<String>> {
    let d = data.get(0..8).context("truncated FORMULA cached value")?;
    if d[6] == 0xFF && d[7] == 0xFF {
        return Ok(match d[0] {
            0x00 => None, // string result: the next STRING (0x0207) record carries it
            0x01 => Some((d[2] != 0).to_string()),
            0x02 => Some(xls_error_code_to_string(d[2])?),
            0x03 => Some(String::new()),
            e => bail!("unrecognized BIFF formula cached-value type {e:#04x}"),
        });
    }
    let v = xls_read_f64(d, 0)?;
    Ok(Some(xls_numeric_cell_text(v, is_date)))
}

/// BoundSheet8 [MS-XLS 2.4.28]: a 4-byte absolute stream offset to
/// this sheet's own BOF, a visibility byte and a sheet-type byte
/// (neither needed here - see the module doc comment above for why
/// this project doesn't filter by sheet type), then the sheet's name
/// as a `ShortXLUnicodeString`.
fn xls_parse_boundsheet(data: &[u8]) -> Result<(usize, String)> {
    if data.len() < 6 {
        bail!("truncated BOUNDSHEET8 record");
    }
    let pos = xls_read_u32(data, 0)? as usize;
    let mut name = xls_parse_short_string(&data[6..])?;
    name.retain(|c| c != '\0');
    Ok((pos, name))
}

/// The BIFF version a stream was written in (3, 4, 5, or 8), and the
/// single-byte code page its pre-BIFF8 strings use. BIFF8 strings are
/// UTF-16 or "compressed" Latin-1 and never need the code page;
/// BIFF3-5 strings are 8-bit bytes in the file's CODEPAGE [MS-XLS
/// 2.4.52] - Windows-1252 when the record is absent, the Western
/// default every Excel of that era wrote.
struct XlsText {
    biff: u8,
    table: Option<&'static [u16; 256]>,
    /// The East Asian code page (932/936/949/950) the BIFF3-5 strings
    /// are in, when the CODEPAGE record names one (`--features cjk`).
    #[cfg_attr(not(feature = "cjk"), allow(dead_code))]
    cjk: Option<CjkEncoding>,
}

/// An East Asian CODEPAGE value as the encoding that decodes it.
fn xls_codepage_cjk(cp: Option<u16>) -> Option<CjkEncoding> {
    match cp? {
        932 => Some(CjkEncoding::ShiftJis),
        936 => Some(CjkEncoding::Gb18030),
        949 => Some(CjkEncoding::EucKr),
        950 => Some(CjkEncoding::Big5),
        _ => None,
    }
}

impl XlsText {
    fn decode(&self, bytes: &[u8]) -> String {
        #[cfg(feature = "cjk")]
        if let Some(enc) = self.cjk {
            return cjk_support::decode(enc, bytes);
        }
        match self.table {
            Some(t) => codepage_support::decode(t, bytes),
            None => bytes.iter().map(|&b| b as char).collect(),
        }
    }

    /// A BIFF2-5 byte string: an 8- or 16-bit length, then that many
    /// code-page bytes (truncated cleanly if the record runs short,
    /// like `xls_decode_plain`).
    fn byte_string(&self, data: &[u8], wide_len: bool) -> Result<String> {
        let (len, rest) = if wide_len {
            (
                xls_read_u16(data, 0)? as usize,
                data.get(2..).unwrap_or(&[]),
            )
        } else {
            (
                *data.first().context("truncated BIFF byte string")? as usize,
                &data[1..],
            )
        };
        Ok(self.decode(&rest[..len.min(rest.len())]))
    }
}

#[cfg(all(test, feature = "cjk"))]
mod xls_cjk_tests {
    use super::*;

    /// BIFF3-5 strings are bytes in the file's CODEPAGE; the East Asian
    /// ones (no writer here produces them, so the bytes are Python's
    /// `'日本語'.encode('cp932')` and friends) decode as that page.
    #[test]
    fn biff5_strings_in_an_east_asian_code_page_decode() {
        for (cp, bytes, want) in [
            (932u16, &b"\x93\xfa\x96\x7b\x8c\xea"[..], "日本語"),
            (936, b"\xd6\xd0\xce\xc4", "中文"),
            (949, b"\xc7\xd1\xb1\xdb", "한글"),
            (950, b"\xa4\xa4\xa4\xe5", "中文"),
        ] {
            let text = XlsText {
                biff: 5,
                table: Some(xls_codepage_table(cp)),
                cjk: xls_codepage_cjk(Some(cp)),
            };
            assert_eq!(text.decode(bytes), want, "code page {cp}");
        }
        assert_eq!(xls_codepage_cjk(Some(1252)), None);
        assert_eq!(xls_codepage_cjk(None), None);
    }
}

/// A CODEPAGE record's value as a single-byte table: Windows code
/// pages by number, the DOS ones, and Excel's own aliases (32768 is
/// Mac Roman, 32769 Windows-1252, per xlrd's and OpenOffice's maps).
/// 367 (ASCII) and anything unknown fall back to Windows-1252; the East
/// Asian pages (932/936/949/950) are `xls_codepage_cjk`'s.
fn xls_codepage_table(cp: u16) -> &'static [u16; 256] {
    let name = match cp {
        437 | 737 | 775 | 850 | 852 | 855 | 857 | 858 | 860 | 861 | 862 | 863 | 864 | 865 | 866
        | 869 | 720 => format!("CP{cp}"),
        874 | 1250..=1258 => format!("WINDOWS-{cp}"),
        10000 | 32768 => "MACINTOSH".to_string(),
        10007 => "MACCYRILLIC".to_string(),
        10006 => "MACGREEK".to_string(),
        10081 => "MACTURKISH".to_string(),
        10029 => "MACLATIN2".to_string(),
        _ => "WINDOWS-1252".to_string(),
    };
    codepage_support::table(&name)
        .or_else(|| codepage_support::table("WINDOWS-1252"))
        .expect("the Windows-1252 table is always present")
}

/// Parses the workbook-globals substream - the BIFF record stream
/// from the very start of the "Workbook" stream up to its first EOF
/// record - collecting everything needed to read the per-sheet
/// substreams that follow: each sheet's name and absolute byte
/// offset (BOUNDSHEET8), the shared string table (SST), and a
/// per-cell-format ("XF") table resolved down to a simple `is this
/// format a date/time?` bool (from FORMAT's custom format-code text,
/// or the fixed built-in-format-ID ranges when no FORMAT record
/// overrides it) - mirroring OOXML's own `numFmtId`-indexed
/// `is_date_format` table in spirit, just built from BIFF8's own
/// record types instead of `styles.xml`.
struct XlsWorkbookGlobals {
    sheet_positions: Vec<(usize, String)>,
    sst: Vec<String>,
    is_date_by_xf: Vec<bool>,
    text: XlsText,
}

fn xls_parse_workbook_globals(stream: &[u8]) -> Result<XlsWorkbookGlobals> {
    let mut biff: Option<u8> = None;
    let mut codepage: Option<u16> = None;
    let mut custom_date_formats: HashMap<u16, bool> = HashMap::new();
    // BIFF3/4 FORMAT records carry no index of their own: a format's
    // index is its position among them.
    let mut next_format_index: u16 = 0;
    let mut xfs: Vec<u16> = Vec::new();
    let mut sheet_positions: Vec<(usize, String)> = Vec::new();
    let mut sst: Vec<String> = Vec::new();

    for record in (XlsRecordIter { stream }) {
        let mut r = record?;
        let text = XlsText {
            biff: biff.unwrap_or(8),
            table: codepage.map(xls_codepage_table),
            cjk: xls_codepage_cjk(codepage),
        };
        match r.typ {
            // BOF [MS-XLS 2.4.21]: BIFF5/7/8 use 0x0809 with the
            // version in the record; BIFF3 and BIFF4 have their own
            // record types. Only the very first one (this substream's
            // own) sets the version.
            0x0809 | 0x0209 | 0x0409 if biff.is_none() => {
                biff = Some(match (r.typ, xls_read_u16(r.data, 0)?) {
                    (0x0809, 0x0600) => 8,
                    (0x0809, 0x0500) => 5,
                    (0x0209, _) => 3,
                    (0x0409, _) => 4,
                    (_, v) => bail!(
                        "this .xls file uses an unrecognized BIFF version (0x{v:04X}) - \
                             BIFF3, BIFF4, BIFF5/7 (Excel 5/95), and BIFF8 (Excel 97-2003) are \
                             supported"
                    ),
                });
            }
            0x0042 => codepage = Some(xls_read_u16(r.data, 0)?),
            0x041E if text.biff == 8 => {
                // Format [MS-XLS 2.4.126] - only a fixed set of custom
                // format IDs is valid; anything else is skipped
                // exactly as calamine's own `parse_format` does
                // (logging and moving on, not failing the file).
                if r.data.len() >= 2 {
                    let ifmt = xls_read_u16(r.data, 0)?;
                    if matches!(ifmt, 5..=8 | 23..=26 | 41..=44 | 63..=66 | 164..=382) {
                        let code = xls_parse_unicode_string(&r.data[2..])?;
                        custom_date_formats.insert(ifmt, xlsx_is_date_format_code(&code));
                    }
                }
            }
            0x041E if text.biff == 5 => {
                // BIFF5 FORMAT: its index, then a byte string. Every
                // format a BIFF5 file uses is written out, built-ins
                // included, so all of them are taken at their word.
                if r.data.len() >= 3 {
                    let ifmt = xls_read_u16(r.data, 0)?;
                    let code = text.byte_string(&r.data[2..], false)?;
                    custom_date_formats.insert(ifmt, xlsx_is_date_format_code(&code));
                }
            }
            0x041E | 0x001E => {
                // BIFF4 FORMAT (two unused bytes, then a byte string)
                // or BIFF2/3 FORMAT (just the byte string), indexed by
                // order.
                let body = if r.typ == 0x041E {
                    r.data.get(2..).unwrap_or(&[])
                } else {
                    r.data
                };
                if !body.is_empty() {
                    let code = text.byte_string(body, false)?;
                    custom_date_formats.insert(next_format_index, xlsx_is_date_format_code(&code));
                }
                next_format_index = next_format_index.saturating_add(1);
            }
            0x00E0 => {
                // XF [MS-XLS 2.4.353], BIFF5 and BIFF8 alike - only the
                // format index (ifmt, at byte offset 2) is needed here.
                if r.data.len() >= 4 {
                    xfs.push(xls_read_u16(r.data, 2)?);
                }
            }
            0x0243 | 0x0443 => {
                // BIFF3/BIFF4 XF: a 1-byte font index, then a 1-byte
                // format index.
                if r.data.len() >= 2 {
                    xfs.push(u16::from(r.data[1]));
                }
            }
            0x0085 => {
                sheet_positions.push(if text.biff == 8 {
                    xls_parse_boundsheet(r.data)?
                } else {
                    // BIFF5 BOUNDSHEET: offset, visibility, type, then
                    // the name as a byte string.
                    let pos = xls_read_u32(r.data, 0)? as usize;
                    let mut name = text.byte_string(r.data.get(6..).unwrap_or(&[]), false)?;
                    name.retain(|c| c != '\0');
                    (pos, name)
                });
            }
            0x00FC => {
                sst = xls_parse_sst(&mut r)?;
            }
            0x000A => break, // EOF of the workbook-globals substream
            _ => {}
        }
    }

    let Some(biff) = biff else {
        bail!("no BOF record found - not a valid BIFF workbook stream");
    };

    let is_date_by_xf: Vec<bool> = xfs
        .iter()
        .map(|&ifmt| {
            custom_date_formats
                .get(&ifmt)
                .copied()
                .unwrap_or_else(|| biff >= 5 && xls_builtin_format_is_date(ifmt))
        })
        .collect();

    Ok(XlsWorkbookGlobals {
        sheet_positions,
        sst,
        is_date_by_xf,
        text: XlsText {
            biff,
            table: (biff < 8).then(|| xls_codepage_table(codepage.unwrap_or(1252))),
            cjk: if biff < 8 {
                xls_codepage_cjk(codepage)
            } else {
                None
            },
        },
    })
}

/// Shared row-assembly state for both BIFF8 (`.xls`) and BIFF12
/// (`.xlsb`) SQL row-sources - neither format has a per-row marker
/// guaranteed to fire for a genuinely blank row (BIFF8 has no row
/// marker at all; BIFF12's own `BrtRowHdr` isn't written for a row
/// with nothing in it either), so a blank row sitting between two
/// real ones never produces a decoded cell of its own. Both formats'
/// own profiling readers (`biff_fold_cell`) still count such a row as
/// part of the table anyway, since `n_data_rows = max_row` is derived
/// purely from the *highest* row number any cell ever names - so this
/// reproduces that by tracking `last_emitted_row`: the instant a cell
/// names a row more than one past the last row actually emitted, the
/// gap is filled with genuine all-`NULL` rows first. There's no
/// equivalent *trailing*-blank-row ambiguity to worry about here the
/// way ODF's own `ods_stream_table_rows_for_sql` has, since `max_row`
/// can never extend past the last row a real cell actually named.
/// Relies on the same "every real BIFF8/BIFF12 writer emits rows in
/// ascending order" assumption already disclosed elsewhere in this
/// reader for `sample_values` ordering. Doesn't bound real I/O via
/// `sink.done` - matching both profiling readers' own pre-existing
/// behavior, `--nrows` here only ever trims the *kept* output.
struct BiffRowBuilder {
    current_row: Option<u32>,
    row_buf: Vec<Option<String>>,
    last_emitted_row: u32,
}

impl BiffRowBuilder {
    fn new() -> Self {
        BiffRowBuilder {
            current_row: None,
            row_buf: Vec::new(),
            last_emitted_row: 0,
        }
    }

    fn accept_cell(
        &mut self,
        row: u32,
        col: u32,
        val: String,
        sink: &mut InlineRowSink<'_>,
    ) -> Result<()> {
        if row == 0 {
            return Ok(()); // the header row - already reflected in `profiles`
        }
        if self.current_row != Some(row) {
            if let Some(prev_row) = self.current_row.take() {
                if !sink.done {
                    sink.accept(std::mem::take(&mut self.row_buf))?;
                }
                self.last_emitted_row = prev_row;
            }
            for gap_row in (self.last_emitted_row + 1)..row {
                if sink.done {
                    break;
                }
                sink.accept(vec![None; sink.header_len])?;
                self.last_emitted_row = gap_row;
            }
            self.current_row = Some(row);
            self.row_buf = vec![None; sink.header_len];
        }
        let col = col as usize;
        if col < self.row_buf.len() {
            self.row_buf[col] = Some(val);
        }
        Ok(())
    }

    fn finish(mut self, sink: &mut InlineRowSink<'_>) -> Result<()> {
        if self.current_row.is_some() && !sink.done {
            sink.accept(std::mem::take(&mut self.row_buf))?;
        }
        Ok(())
    }
}

/// Walks every cell-bearing record in one BIFF8 worksheet substream,
/// calling `on_cell(row, col, value)` for each decoded cell in file
/// order - factored out of `xls_parse_sheet_profiles`'s own former
/// inline loop (a pure extraction, verified byte-identical) so the
/// `--sql-mode inline` second pass (`xls_stream_sheet_rows_for_sql`)
/// can drive the identical per-record decode logic with a different
/// destination for each cell, instead of risking a second,
/// independently-written copy of this dispatch drifting apart from
/// the original.
fn xls_walk_sheet_cells(
    stream: &[u8],
    sst: &[String],
    is_date_by_xf: &[bool],
    text: &XlsText,
    mut on_cell: impl FnMut(u32, u32, String) -> Result<()>,
) -> Result<()> {
    let mut fmla_pos: (u32, u32) = (0, 0);
    for record in (XlsRecordIter { stream }) {
        let r = record?;
        match r.typ {
            0x0203 => {
                let (row, col, val) = xls_parse_number(r.data, is_date_by_xf)?;
                on_cell(row, col, val)?;
            }
            0x027E => {
                let (row, col, val) = xls_parse_rk(r.data, is_date_by_xf)?;
                on_cell(row, col, val)?;
            }
            0x00BD => {
                for (row, col, val) in xls_parse_mul_rk(r.data, is_date_by_xf)? {
                    on_cell(row, col, val)?;
                }
            }
            0x0204 | 0x00D6 if text.biff == 8 => {
                let (row, col, val) = xls_parse_label(r.data)?;
                on_cell(row, col, val)?;
            }
            0x0204 | 0x00D6 => {
                // BIFF3-5 LABEL/RSTRING: row, col, XF, then a byte
                // string with a 16-bit length.
                let row = xls_read_u16(r.data, 0)? as u32;
                let col = xls_read_u16(r.data, 2)? as u32;
                let val = text.byte_string(r.data.get(6..).unwrap_or(&[]), true)?;
                on_cell(row, col, val)?;
            }
            0x00FD => {
                if let Some((row, col, val)) = xls_parse_label_sst(r.data, sst)? {
                    on_cell(row, col, val)?;
                }
            }
            0x0205 => {
                let (row, col, val) = xls_parse_bool_err(r.data)?;
                on_cell(row, col, val)?;
            }
            // FORMULA: BIFF5/8 0x0006, BIFF3 0x0206, BIFF4 0x0406 -
            // the same row/col/XF/cached-value head in all three.
            0x0006 | 0x0206 | 0x0406 => {
                let d = r.data.get(0..14).context("truncated FORMULA record")?;
                let row = xls_read_u16(d, 0)? as u32;
                let col = xls_read_u16(d, 2)? as u32;
                fmla_pos = (row, col);
                let ifmt = xls_read_u16(d, 4)? as usize;
                let is_date = is_date_by_xf.get(ifmt).copied().unwrap_or(false);
                if let Some(val) = xls_parse_formula_value(&d[6..14], is_date)? {
                    on_cell(row, col, val)?;
                }
            }
            0x0207 => {
                let val = if text.biff == 8 {
                    xls_parse_unicode_string(r.data)?
                } else {
                    text.byte_string(r.data, true)?
                };
                on_cell(fmla_pos.0, fmla_pos.1, val)?;
            }
            0x000A => break, // EOF of this worksheet's substream
            _ => {}
        }
    }
    Ok(())
}

/// Parses one worksheet's own BIFF substream (starting at the byte
/// offset its BOUNDSHEET8 record gave), folding each cell straight
/// into per-column `ColumnAccumulatorState`s via `biff_fold_cell` -
/// no intermediate `(row, col, value)` list or `SheetGrid`. Returns
/// `None` for a sheet with no cells at all. A FORMULA cell's cached
/// value is used directly; if that cache says "the real value is a
/// string", the STRING record immediately following supplies it
/// (`fmla_pos` tracks which cell that belongs to, since STRING
/// carries no row/col of its own). Assumes BIFF's usual row-ascending
/// record order (real writers always emit it) - a genuinely
/// out-of-order stream could reorder a column's `sample_values`,
/// where the old `SheetGrid` BTreeMap sort would not have.
fn xls_parse_sheet_profiles(
    stream: &[u8],
    sst: &[String],
    is_date_by_xf: &[bool],
    text: &XlsText,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Option<Vec<ColumnProfile>>> {
    let mut header: BiffHeader = Vec::new();
    let mut states: Vec<ColumnAccumulatorState> = Vec::new();
    let mut max_row: i64 = -1;
    let mut max_col: i64 = -1;

    xls_walk_sheet_cells(stream, sst, is_date_by_xf, text, |row, col, val| {
        biff_fold_cell(
            row,
            col,
            val,
            &mut header,
            &mut states,
            &mut max_row,
            &mut max_col,
            nrows,
            n_samples,
        );
        Ok(())
    })?;

    Ok(biff_finalize_profiles(
        header, states, max_row, max_col, nrows,
    ))
}

/// The BIFF8 (`.xls`) row-source for `render_sql_inline_flat`'s
/// `--sql-mode inline` second pass, for one sheet's already-extracted
/// substream at a time - reuses `xls_walk_sheet_cells` directly, the
/// same per-record decode dispatch `xls_parse_sheet_profiles` itself
/// uses, just assembling complete rows via `BiffRowBuilder` (see its
/// own doc comment for why a blank row needs real handling here)
/// instead of folding into a per-column accumulator.
fn xls_stream_sheet_rows_for_sql(
    stream: &[u8],
    sst: &[String],
    is_date_by_xf: &[bool],
    text: &XlsText,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let mut builder = BiffRowBuilder::new();
    xls_walk_sheet_cells(stream, sst, is_date_by_xf, text, |row, col, val| {
        builder.accept_cell(row, col, val, sink)
    })?;
    builder.finish(sink)
}

pub(crate) fn columns_from_xls(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<(String, Vec<ColumnProfile>)>> {
    let mut cfb = CfbFile::open(path)?;
    let stream = cfb
        .read_stream("Workbook")
        .or_else(|_| cfb.read_stream("Book"))
        .context("no 'Workbook'/'Book' stream in this OLE2 file - not a valid .xls")?;

    let XlsWorkbookGlobals {
        sheet_positions,
        sst,
        is_date_by_xf,
        text,
    } = xls_parse_workbook_globals(&stream)?;
    if sheet_positions.is_empty() {
        bail!("no sheets found in {path:?}");
    }

    let mut out = Vec::new();
    for (pos, sheet_name) in sheet_positions {
        let sheet_stream = stream
            .get(pos..)
            .context("BOUNDSHEET8 position past the end of the Workbook stream")?;
        let Some(profiles) =
            xls_parse_sheet_profiles(sheet_stream, &sst, &is_date_by_xf, &text, nrows, n_samples)?
        else {
            continue; // empty sheet (or a non-tabular one, e.g. a chart)
        };
        out.push((sheet_name, profiles));
    }

    // An empty workbook yields zero tables rather than an error
    // here (see the identical comment on the OOXML reader's own
    // empty case above): single-file mode re-raises the clean
    // error, directory mode skips with a note.
    Ok(out)
}

/// The BIFF8 (`.xls`) row-source for `render_sql_inline_flat`'s
/// `--sql-mode inline` second pass - re-opens the CFB container,
/// re-parses the workbook globals, and streams the requested sheet's
/// own cells via `xls_stream_sheet_rows_for_sql`.
pub(crate) fn stream_xls_sheet_rows_for_sql(
    path: &Path,
    sheet_name: &str,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let mut cfb = CfbFile::open(path)?;
    let stream = cfb
        .read_stream("Workbook")
        .or_else(|_| cfb.read_stream("Book"))
        .context("no 'Workbook'/'Book' stream in this OLE2 file - not a valid .xls")?;

    let XlsWorkbookGlobals {
        sheet_positions,
        sst,
        is_date_by_xf,
        text,
    } = xls_parse_workbook_globals(&stream)?;
    let pos = sheet_positions
        .into_iter()
        .find_map(|(pos, name)| (name == sheet_name).then_some(pos))
        .with_context(|| format!("sheet '{sheet_name}' not found in {path:?}"))?;
    let sheet_stream = stream
        .get(pos..)
        .context("BOUNDSHEET8 position past the end of the Workbook stream")?;
    xls_stream_sheet_rows_for_sql(sheet_stream, &sst, &is_date_by_xf, &text, sink)
}

/// A bare BIFF2-4 file - no OLE2 container, just one worksheet's
/// record stream from byte 0 - as its BIFF version, or `None`. BIFF2
/// has different cell records and no fixture to verify them against,
/// so it's recognized only to be refused clearly.
pub(crate) fn raw_biff_version(path: &Path) -> Option<u8> {
    let mut head = [0u8; 8];
    let mut f = fs::File::open(path).ok()?;
    std::io::Read::read_exact(&mut f, &mut head).ok()?;
    let typ = u16::from_le_bytes([head[0], head[1]]);
    let len = u16::from_le_bytes([head[2], head[3]]);
    match (typ, len) {
        (0x0009, 4) => Some(2),
        (0x0209, 6) => Some(3),
        (0x0409, 6) => Some(4),
        _ => None,
    }
}

/// Reads a bare BIFF3/4 worksheet file: its globals (CODEPAGE,
/// FORMAT, XF) and cells share one substream, so the same bytes are
/// parsed for both. A BIFF4 *workbook* (BOF type 0x0100, several
/// sheets in one bare stream) is refused - nothing verifiable writes
/// one.
fn raw_biff_stream(path: &Path) -> Result<(Vec<u8>, XlsWorkbookGlobals)> {
    match raw_biff_version(path) {
        Some(2) => bail!(
            "{path:?} is a BIFF2 (Excel 2.x) worksheet - only BIFF3 and later are supported; \
                 re-save it from a newer Excel/LibreOffice"
        ),
        Some(_) => {}
        None => bail!("{path:?} isn't a bare BIFF3/BIFF4 worksheet"),
    }
    let stream = fs::read(path).with_context(|| format!("failed to read {path:?}"))?;
    let bof_type = xls_read_u16(&stream, 6)?;
    if bof_type == 0x0100 {
        bail!(
            "{path:?} is a BIFF4 workbook (several sheets in one bare stream) - only single \
                 BIFF3/BIFF4 worksheets are supported"
        );
    }
    let globals = xls_parse_workbook_globals(&stream)?;
    Ok((stream, globals))
}

/// The table name a bare BIFF3/4 worksheet gets: it has no sheet name
/// of its own, and this is the name Excel shows for it.
pub(crate) const RAW_BIFF_SHEET_NAME: &str = "Sheet1";

pub(crate) fn columns_from_raw_biff(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<(String, Vec<ColumnProfile>)>> {
    let (stream, g) = raw_biff_stream(path)?;
    Ok(
        xls_parse_sheet_profiles(&stream, &g.sst, &g.is_date_by_xf, &g.text, nrows, n_samples)?
            .map(|profiles| vec![(RAW_BIFF_SHEET_NAME.to_string(), profiles)])
            .unwrap_or_default(),
    )
}

pub(crate) fn stream_raw_biff_rows_for_sql(
    path: &Path,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let (stream, g) = raw_biff_stream(path)?;
    xls_stream_sheet_rows_for_sql(&stream, &g.sst, &g.is_date_by_xf, &g.text, sink)
}

// --- Hand-rolled BIFF12 (.xlsb) reader ---
// `.xlsb` shares its outer container with `.xlsx` - the exact same
// OPC ZIP-of-parts layout (`xl/workbook.bin`, `xl/worksheets/*.bin`,
// `xl/sharedStrings.bin`, `xl/styles.bin`, and - still plain XML even
// here - `xl/_rels/*.rels`) - so this reuses `ZipArchive` and
// `xml_parse` directly. What's different is every part's own
// content: BIFF12 binary records instead of XML elements. BIFF12's
// own record framing is considerably simpler than BIFF8's: a 1- or
// 2-byte variable-length record *type* (high bit of the first byte
// signals a second byte) followed by a 1-to-4-byte base-128 varint
// *length* - no fixed 16-bit length cap, so (unlike BIFF8) there's no
// CONTINUE-record concept to handle at all. Every field layout below
// was read from calamine's own `xlsb/mod.rs`/`xlsb/cells_reader.rs`
// source first, the same discipline as every other hand-rolled
// reader in this project - RK's compact numeric encoding turned out
// to be byte-for-byte identical to BIFF8's own, so `xls_rk_decode`
// is reused directly rather than reimplemented.
//
// Verification here needed one more step than usual, because
// calamine itself turned out not to be a fully reliable oracle for
// this format - see `xlsb_parse_bundle_sh`'s own doc comment for a
// real bug this uncovered (independently reproduced in a second,
// unrelated implementation - Python's `pyxlsb` - not just calamine),
// and docs/history's Dependency footprint section for the full writeup.

struct XlsbSheetEntry {
    name: String,
    part_path: String,
}

struct Biff12RecordIter<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Biff12RecordIter<'a> {
    fn new(data: &'a [u8]) -> Self {
        Biff12RecordIter { data, pos: 0 }
    }

    fn read_u8(&mut self) -> Result<u8> {
        let b = *self
            .data
            .get(self.pos)
            .context("unexpected end of BIFF12 record stream")?;
        self.pos += 1;
        Ok(b)
    }

    fn read_type(&mut self) -> Result<u16> {
        let b = self.read_u8()?;
        Ok(if b & 0x80 != 0 {
            let b2 = self.read_u8()?;
            (b & 0x7F) as u16 | (((b2 & 0x7F) as u16) << 7)
        } else {
            b as u16
        })
    }

    fn read_len(&mut self) -> Result<usize> {
        let mut b = self.read_u8()?;
        let mut len = (b & 0x7F) as usize;
        let mut shift = 7;
        for _ in 1..4 {
            if b & 0x80 == 0 {
                break;
            }
            b = self.read_u8()?;
            len += ((b & 0x7F) as usize) << shift;
            shift += 7;
        }
        Ok(len)
    }
}

impl<'a> Iterator for Biff12RecordIter<'a> {
    type Item = Result<(u16, &'a [u8])>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.pos >= self.data.len() {
            return None;
        }
        let typ = match self.read_type() {
            Ok(t) => t,
            Err(e) => return Some(Err(e)),
        };
        let len = match self.read_len() {
            Ok(l) => l,
            Err(e) => return Some(Err(e)),
        };
        let body = match self.data.get(self.pos..self.pos + len) {
            Some(b) => b,
            None => return Some(Err(anyhow!("truncated BIFF12 record body"))),
        };
        self.pos += len;
        Some(Ok((typ, body)))
    }
}

/// The streaming sibling of `Biff12RecordIter` - the same 1-2 byte
/// record type + 1-4 byte LEB128 length framing, read off any `Read`
/// instead of indexing a resident `&[u8]`, with each record's body
/// read into one reused buffer. Used for a `.xlsb` worksheet part,
/// which is the only genuinely large `.bin` (workbook/sharedStrings/
/// styles all stay slice-based); a caller loops `while let
/// Some((typ, body)) = it.next_record()?`. The body slice borrows the
/// iterator, so it's valid only until the next `next_record` call -
/// exactly how the slice iter's borrow already worked in practice.
struct Biff12StreamIter<R> {
    reader: R,
    body: Vec<u8>,
}

/// A BIFF12 record's own length varint is at most 4 bytes (28 bits ->
/// ~256 MiB), so a value past this is a corrupt/adversarial stream,
/// not a real record - reject it before `resize` allocates for it.
const BIFF12_MAX_RECORD: usize = 256 * 1024 * 1024;

impl<R: std::io::Read> Biff12StreamIter<R> {
    fn new(reader: R) -> Self {
        Biff12StreamIter {
            reader,
            body: Vec::new(),
        }
    }

    /// One byte, or `None` at a clean end-of-stream (between records).
    fn read_u8_opt(&mut self) -> Result<Option<u8>> {
        let mut b = [0u8; 1];
        loop {
            match self.reader.read(&mut b) {
                Ok(0) => return Ok(None),
                Ok(_) => return Ok(Some(b[0])),
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(e).context("I/O error reading a BIFF12 record"),
            }
        }
    }

    fn read_u8(&mut self) -> Result<u8> {
        self.read_u8_opt()?
            .context("unexpected end of BIFF12 record stream")
    }

    fn read_type_len(&mut self, first: u8) -> Result<(u16, usize)> {
        let typ = if first & 0x80 != 0 {
            let b2 = self.read_u8()?;
            (first & 0x7F) as u16 | (((b2 & 0x7F) as u16) << 7)
        } else {
            first as u16
        };
        let mut b = self.read_u8()?;
        let mut len = (b & 0x7F) as usize;
        let mut shift = 7;
        for _ in 1..4 {
            if b & 0x80 == 0 {
                break;
            }
            b = self.read_u8()?;
            len += ((b & 0x7F) as usize) << shift;
            shift += 7;
        }
        Ok((typ, len))
    }

    fn next_record(&mut self) -> Result<Option<(u16, &[u8])>> {
        let Some(first) = self.read_u8_opt()? else {
            return Ok(None);
        };
        let (typ, len) = self.read_type_len(first)?;
        if len > BIFF12_MAX_RECORD {
            bail!("BIFF12 record body length {len} exceeds the sane maximum");
        }
        self.body.resize(len, 0);
        self.reader
            .read_exact(&mut self.body)
            .context("truncated BIFF12 record body")?;
        Ok(Some((typ, &self.body)))
    }
}

/// A BIFF12 `XLWideString`: a 4-byte character count followed by
/// that many UTF-16LE code units - always UTF-16, never BIFF8's
/// compressed/uncompressed split, and never spanning a CONTINUE
/// record (BIFF12 has none), so this is considerably simpler than
/// the `.xls` reader's own string decoding.
fn xlsb_wide_str(data: &[u8]) -> Result<String> {
    let cch = xls_read_u32(data, 0)? as usize;
    let bytes = data
        .get(4..4 + cch * 2)
        .context("truncated BIFF12 wide string")?;
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .collect();
    Ok(char::decode_utf16(units)
        .map(|r| r.unwrap_or('\u{FFFD}'))
        .collect())
}

fn xlsb_parse_relationships(rels_xml: &str) -> Result<HashMap<String, String>> {
    let root = xml_parse(rels_xml)?;
    let mut out = HashMap::new();
    for rel in root.children_named("Relationship") {
        if let (Some(id), Some(target)) = (rel.attr("Id"), rel.attr("Target")) {
            out.insert(id.to_string(), target.to_string());
        }
    }
    Ok(out)
}

/// `BrtBundleSh` [MS-XLSB 2.4.316]: a fixed `hsState`/`itabID` header,
/// then a length-prefixed relationship-ID string (the length itself
/// prefixed by a 4-byte `cch`, or the sentinel `0xFFFFFFFF` for "no
/// relationship"), then a length-prefixed sheet name.
///
/// Microsoft's own published spec example shows that fixed header as
/// exactly 8 bytes (`hsState` then `itabID`, 4 bytes each), and most
/// real files - confirmed directly against this project's own
/// `sample.xlsb` fixture - do use exactly that. But a second, equally
/// real fixture (Apache POI's own `Simple.xlsb`, from POI's own
/// `test-data` corpus) has 4 extra reserved bytes there instead (12
/// bytes total) - confirmed by hand, byte-for-byte, against that
/// file's actual `xl/_rels/workbook.bin.rels` contents, not assumed.
/// That discrepancy isn't hypothetical: it's *exactly* what makes
/// both calamine and Python's independent `pyxlsb` library fail on
/// this exact file - both hardcode the 8-byte offset, so both slice
/// out a garbled 1-character "relationship ID" that can't be found
/// in the real relationships map (calamine panics with "no entry
/// found for key", pyxlsb raises `KeyError`) - a genuine bug shared
/// by two independent, unrelated implementations, not a quirk of one
/// library's own code.
///
/// Rather than hardcode either offset, this tries the documented
/// 8-byte header first and only falls back to 12 if that produces a
/// relationship ID that isn't actually present in the relationships
/// map already parsed from `xl/_rels/workbook.bin.rels` - a real
/// structural corroboration check against already-known-good data,
/// not a guess, the same "verify before trusting a fixed offset"
/// discipline this project applies everywhere else (compare the
/// preamble-detection and dBase/Stata version-sniffing heuristics).
fn xlsb_parse_bundle_sh(
    body: &[u8],
    relationships: &HashMap<String, String>,
) -> Result<Option<XlsbSheetEntry>> {
    for header_len in [8usize, 12usize] {
        if body.len() < header_len + 4 {
            continue;
        }
        let rel_char_count = xls_read_u32(body, header_len)?;
        if rel_char_count == 0xFFFF_FFFF {
            return Ok(None); // no relationship for this bundle entry
        }
        let rel_bytes_end = header_len + 4 + rel_char_count as usize * 2;
        if rel_bytes_end > body.len() {
            continue;
        }
        let rel_id = xlsb_wide_str(&body[header_len..])?;
        if let Some(target) = relationships.get(&rel_id) {
            let name = xlsb_wide_str(&body[rel_bytes_end..])?;
            return Ok(Some(XlsbSheetEntry {
                name,
                part_path: format!("xl/{target}"),
            }));
        }
    }
    Ok(None)
}

/// Parses `xl/workbook.bin`'s `BrtBundleSh` records into an ordered
/// sheet list. `BrtWbProp`'s 1904-date-system flag is deliberately
/// not tracked here - the `.xlsx`/`.xls` readers don't handle that
/// date system either (see docs/history's Known limitations), and this
/// reader stays consistent with that existing, disclosed gap rather
/// than fixing it for just one of the three formats.
fn xlsb_parse_workbook(
    data: &[u8],
    relationships: &HashMap<String, String>,
) -> Result<Vec<XlsbSheetEntry>> {
    let mut sheets = Vec::new();
    for record in Biff12RecordIter::new(data) {
        let (typ, body) = record?;
        if typ == 0x009C {
            // BrtBundleSh
            if let Some(entry) = xlsb_parse_bundle_sh(body, relationships)? {
                sheets.push(entry);
            }
        }
    }
    Ok(sheets)
}

/// `xl/styles.bin`: `BrtFmt` [MS-XLSB 2.4.148] custom format
/// definitions (format id as `u16`, then the format code as a wide
/// string), followed later by *two* separate XF tables that share
/// the exact same per-entry record type (`BrtXF`, [MS-XLSB 2.4.826]):
/// `cellStyleXfs` (named style definitions like "Normal"/"Percent",
/// never referenced by a cell directly) and `cellXfs` (the real
/// per-cell format table a cell's own style reference indexes into).
/// A flat scan collecting every `BrtXF` record regardless of which
/// section it's in was tried first and is wrong - confirmed by a
/// real mismatch against calamine on `poi_various.xlsb` (a genuine
/// date cell rendered as its raw, unresolved serial number instead
/// of a date), traced to `cellStyleXfs`'s own entries shifting every
/// later cell's style-ref index by however many style-only entries
/// preceded the real `cellXfs` table. Fixed by mirroring calamine's
/// own two-phase read exactly: only `BrtFmt` records immediately
/// following `BrtBeginFmts` (up to its own declared count) populate
/// the custom-format table, and only `BrtXF` records immediately
/// following `BrtBeginCellXFs` (0x0269, likewise count-bounded) ever
/// get pushed into the returned table - anything in between,
/// including a `cellStyleXfs` section's own `BrtXF` entries, is
/// walked past and ignored, the same way calamine's own top-level
/// dispatch loop only reacts to those two specific begin-markers.
fn xlsb_parse_styles(data: &[u8]) -> Result<Vec<bool>> {
    let mut custom_date_formats: HashMap<u16, bool> = HashMap::new();
    let mut is_date_by_xf: Vec<bool> = Vec::new();
    let mut iter = Biff12RecordIter::new(data);
    while let Some(record) = iter.next() {
        let (typ, body) = record?;
        match typ {
            0x0267 => {
                // BrtBeginFmts - a u32 count, then exactly that many
                // BrtFmt records follow (skipping anything else).
                if body.len() < 4 {
                    continue;
                }
                let count = xls_read_u32(body, 0)?;
                let mut seen = 0u32;
                while seen < count {
                    let Some(next) = iter.next() else { break };
                    let (t, b) = next?;
                    if t == 0x002C && b.len() >= 2 {
                        let fmt_code = xls_read_u16(b, 0)?;
                        let fmt_str = xlsb_wide_str(&b[2..])?;
                        custom_date_formats.insert(fmt_code, xlsx_is_date_format_code(&fmt_str));
                        seen += 1;
                    }
                }
            }
            0x0269 => {
                // BrtBeginCellXFs - the *real* cell format table,
                // same count-then-entries shape as BrtBeginFmts.
                if body.len() < 4 {
                    continue;
                }
                let count = xls_read_u32(body, 0)?;
                let mut seen = 0u32;
                while seen < count {
                    let Some(next) = iter.next() else { break };
                    let (t, b) = next?;
                    if t == 0x002F && b.len() >= 4 {
                        let fmt_code = xls_read_u16(b, 2)?;
                        let is_date = custom_date_formats
                            .get(&fmt_code)
                            .copied()
                            .unwrap_or_else(|| xls_builtin_format_is_date(fmt_code));
                        is_date_by_xf.push(is_date);
                        seen += 1;
                    }
                }
                break; // cellXfs is always the last table this reader needs
            }
            _ => {}
        }
    }
    Ok(is_date_by_xf)
}

/// `xl/sharedStrings.bin`: every `BrtSSTItem` [MS-XLSB 2.4.822] is a
/// 1-byte (unused here) rich-text flag byte followed by a plain wide
/// string - collected in file order, matching the index a
/// `BrtCellIsst` cell record refers to.
fn xlsb_parse_shared_strings(data: &[u8]) -> Result<Vec<String>> {
    let mut sst = Vec::new();
    for record in Biff12RecordIter::new(data) {
        let (typ, body) = record?;
        if typ == 0x0013 && !body.is_empty() {
            sst.push(xlsb_wide_str(&body[1..])?);
        }
    }
    Ok(sst)
}

/// A cell record's shared header [MS-XLSB 2.5.9]: `col` as a `u32`
/// at offset 0, then a 24-bit style/XF reference at offset 4 (byte 7
/// is unused padding) - the value-specific payload starts at offset
/// 8 for every cell record type.
fn xlsb_cell_style_ref(buf: &[u8]) -> usize {
    u32::from_le_bytes([buf[4], buf[5], buf[6], 0]) as usize
}

/// Walks every cell-bearing record in one worksheet part
/// (`xl/worksheets/sheetN.bin`), calling `on_cell(row, col, value)`
/// for each decoded cell - factored out of `xlsb_parse_sheet_
/// profiles`'s own former inline loop (a pure extraction, verified
/// byte-identical) so the `--sql-mode inline` second pass (`xlsb_
/// stream_sheet_rows_for_sql`) can drive the identical per-record
/// decode logic with a different destination for each cell.
/// `BrtRowHdr` carries the current row for every cell record that
/// follows until the next one (cell records themselves carry only a
/// column); a formula cell's cached result
/// (`BrtFmlaNum`/`BrtFmlaBool`/`BrtFmlaString`/`BrtFmlaError`) is
/// read the exact same way as its non-formula counterpart - this
/// reader deliberately never parses the formula token stream itself,
/// matching the `.xls`/`.xlsx` readers' own "cached value only"
/// scope. `BrtCellBlank` (an explicitly-blank cell) is silently
/// skipped, the same "absent = missing" convention every other
/// reader in this project already uses.
fn xlsb_walk_sheet_cells<R: std::io::Read>(
    reader: R,
    sst: &[String],
    is_date_by_xf: &[bool],
    mut on_cell: impl FnMut(u32, u32, String) -> Result<()>,
) -> Result<()> {
    let mut row: u32 = 0;
    let mut iter = Biff12StreamIter::new(reader);
    while let Some((typ, body)) = iter.next_record()? {
        match typ {
            0x0000 => {
                // BrtRowHdr
                if body.len() >= 4 {
                    row = xls_read_u32(body, 0)?;
                }
            }
            0x0092 => break, // BrtEndSheetData
            0x0002 => {
                // BrtCellRk
                let d = body.get(0..12).context("truncated BrtCellRk record")?;
                let col = xls_read_u32(d, 0)?;
                let style_ref = xlsb_cell_style_ref(d);
                let val: [u8; 4] = d[8..12].try_into().unwrap();
                let v = xls_rk_decode(val)?;
                let is_date = is_date_by_xf.get(style_ref).copied().unwrap_or(false);
                on_cell(row, col, xls_numeric_cell_text(v, is_date))?;
            }
            0x0003 | 0x000B => {
                // BrtCellError | BrtFmlaError
                let d = body
                    .get(0..9)
                    .context("truncated BIFF12 error cell record")?;
                let col = xls_read_u32(d, 0)?;
                on_cell(row, col, xls_error_code_to_string(d[8])?)?;
            }
            0x0004 | 0x000A => {
                // BrtCellBool | BrtFmlaBool
                let d = body
                    .get(0..9)
                    .context("truncated BIFF12 bool cell record")?;
                let col = xls_read_u32(d, 0)?;
                on_cell(row, col, (d[8] != 0).to_string())?;
            }
            0x0005 | 0x0009 => {
                // BrtCellReal | BrtFmlaNum
                let d = body
                    .get(0..16)
                    .context("truncated BIFF12 numeric cell record")?;
                let col = xls_read_u32(d, 0)?;
                let style_ref = xlsb_cell_style_ref(d);
                let v = xls_read_f64(d, 8)?;
                let is_date = is_date_by_xf.get(style_ref).copied().unwrap_or(false);
                on_cell(row, col, xls_numeric_cell_text(v, is_date))?;
            }
            0x0006 | 0x0008 => {
                // BrtCellSt | BrtFmlaString
                let col = xls_read_u32(body, 0)?;
                let s = xlsb_wide_str(
                    body.get(8..)
                        .context("truncated BIFF12 string cell record")?,
                )?;
                on_cell(row, col, s)?;
            }
            0x0007 => {
                // BrtCellIsst
                let d = body.get(0..12).context("truncated BrtCellIsst record")?;
                let col = xls_read_u32(d, 0)?;
                let idx = xls_read_u32(d, 8)? as usize;
                if let Some(s) = sst.get(idx) {
                    on_cell(row, col, s.clone())?;
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Parses one worksheet part (`xl/worksheets/sheetN.bin`), folding
/// each cell straight into per-column `ColumnAccumulatorState`s via
/// `biff_fold_cell` (returns `None` for a sheet with no cells).
fn xlsb_parse_sheet_profiles<R: std::io::Read>(
    reader: R,
    sst: &[String],
    is_date_by_xf: &[bool],
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Option<Vec<ColumnProfile>>> {
    let mut header: BiffHeader = Vec::new();
    let mut states: Vec<ColumnAccumulatorState> = Vec::new();
    let mut max_row: i64 = -1;
    let mut max_col: i64 = -1;

    xlsb_walk_sheet_cells(reader, sst, is_date_by_xf, |row, col, val| {
        biff_fold_cell(
            row,
            col,
            val,
            &mut header,
            &mut states,
            &mut max_row,
            &mut max_col,
            nrows,
            n_samples,
        );
        Ok(())
    })?;

    Ok(biff_finalize_profiles(
        header, states, max_row, max_col, nrows,
    ))
}

/// The BIFF12 (`.xlsb`) row-source for `render_sql_inline_flat`'s
/// `--sql-mode inline` second pass, for one worksheet part at a time -
/// reuses `xlsb_walk_sheet_cells` directly, assembling complete rows
/// via the same `BiffRowBuilder` the `.xls` row-source uses (see its
/// own doc comment for why a blank row needs real handling here too -
/// `BrtRowHdr` isn't written for a row with nothing in it either).
fn xlsb_stream_sheet_rows_for_sql<R: std::io::Read>(
    reader: R,
    sst: &[String],
    is_date_by_xf: &[bool],
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let mut builder = BiffRowBuilder::new();
    xlsb_walk_sheet_cells(reader, sst, is_date_by_xf, |row, col, val| {
        builder.accept_cell(row, col, val, sink)
    })?;
    builder.finish(sink)
}

pub(crate) fn columns_from_xlsb(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<(String, Vec<ColumnProfile>)>> {
    let mut zip = ZipArchive::open(path)?;

    let rels_xml = String::from_utf8(zip.read("xl/_rels/workbook.bin.rels")?)
        .context("xl/_rels/workbook.bin.rels is not valid UTF-8")?;
    let relationships = xlsb_parse_relationships(&rels_xml)?;

    let workbook_bin = zip.read("xl/workbook.bin")?;
    let sheet_entries = xlsb_parse_workbook(&workbook_bin, &relationships)?;
    if sheet_entries.is_empty() {
        bail!("no sheets found in {path:?}");
    }

    let sst = match zip.read("xl/sharedStrings.bin") {
        Ok(bytes) => xlsb_parse_shared_strings(&bytes)?,
        Err(_) => Vec::new(),
    };
    let is_date_by_xf = match zip.read("xl/styles.bin") {
        Ok(bytes) => xlsb_parse_styles(&bytes)?,
        Err(_) => Vec::new(),
    };

    let mut out = Vec::new();
    for entry in sheet_entries {
        // The worksheet `.bin` - the one large part - streams off a
        // temp file through the record iterator; workbook/
        // sharedStrings/styles stay whole `read`s (small, and the
        // string table is indexed by cell in arbitrary order).
        let mut sheet_tmp = zip
            .read_to_temp(&entry.part_path)
            .with_context(|| format!("failed to read sheet '{}' in {path:?}", entry.name))?;
        let Some(profiles) = xlsb_parse_sheet_profiles(
            std::io::BufReader::new(sheet_tmp.as_file_mut()),
            &sst,
            &is_date_by_xf,
            nrows,
            n_samples,
        )?
        else {
            continue; // empty sheet (or a non-tabular one, e.g. a chart)
        };
        out.push((entry.name, profiles));
    }

    // An empty workbook yields zero tables rather than an error
    // here (see the identical comment on the OOXML reader's own
    // empty case above): single-file mode re-raises the clean
    // error, directory mode skips with a note.
    Ok(out)
}

/// The BIFF12 (`.xlsb`) row-source for `render_sql_inline_flat`'s
/// `--sql-mode inline` second pass - re-resolves the requested
/// sheet's own archive part and re-reads `sharedStrings.bin`/
/// `styles.bin` exactly like `columns_from_xlsb` does, then streams
/// that one worksheet part's own rows via `xlsb_stream_sheet_rows_
/// for_sql`.
pub(crate) fn stream_xlsb_sheet_rows_for_sql(
    path: &Path,
    sheet_name: &str,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let mut zip = ZipArchive::open(path)?;

    let rels_xml = String::from_utf8(zip.read("xl/_rels/workbook.bin.rels")?)
        .context("xl/_rels/workbook.bin.rels is not valid UTF-8")?;
    let relationships = xlsb_parse_relationships(&rels_xml)?;

    let workbook_bin = zip.read("xl/workbook.bin")?;
    let sheet_entries = xlsb_parse_workbook(&workbook_bin, &relationships)?;
    let part_path = sheet_entries
        .into_iter()
        .find_map(|entry| (entry.name == sheet_name).then_some(entry.part_path))
        .with_context(|| format!("sheet '{sheet_name}' not found in {path:?}"))?;

    let sst = match zip.read("xl/sharedStrings.bin") {
        Ok(bytes) => xlsb_parse_shared_strings(&bytes)?,
        Err(_) => Vec::new(),
    };
    let is_date_by_xf = match zip.read("xl/styles.bin") {
        Ok(bytes) => xlsb_parse_styles(&bytes)?,
        Err(_) => Vec::new(),
    };

    let mut sheet_tmp = zip
        .read_to_temp(&part_path)
        .with_context(|| format!("failed to read sheet '{sheet_name}' in {path:?}"))?;
    xlsb_stream_sheet_rows_for_sql(
        std::io::BufReader::new(sheet_tmp.as_file_mut()),
        &sst,
        &is_date_by_xf,
        sink,
    )
}

// --- Outlook `.msg` (an OLE2 container of MAPI properties) ---
//
// A `.msg` is a Compound File: the message's properties sit in the root
// storage, each recipient in a `__recip_version1.0_#N` storage and each
// attachment in an `__attach_version1.0_#N` one ([MS-OXMSG]). Text
// properties are streams named `__substg1.0_<id><type>` (type 001F is
// UTF-16LE, 001E is the 8-bit code page); numbers and times are in the
// 16-byte records of `__properties_version1.0`. The message is rewritten
// as an RFC 5322 message, so the mailbox reader and its people, headers
// and body handling do the rest.

#[derive(Default)]
struct MsgProps {
    strings: HashMap<u16, String>,
    ints: HashMap<u16, i32>,
    times: HashMap<u16, u64>,
}

/// The properties held directly in storage `children` (the entries of
/// a message, recipient or attachment storage). `header` is the length
/// of the property stream's fixed head: 32 for the message, 8 for a
/// recipient or attachment.
fn msg_read_props(cfb: &mut CfbFile, children: &[usize], header: usize) -> MsgProps {
    let mut props = MsgProps::default();
    let mut names: Vec<(String, usize)> = Vec::new();
    for &c in children {
        if let Some((name, false)) = cfb.entry_info(c) {
            names.push((name.to_string(), c));
        }
    }
    for (name, id) in &names {
        if name == "__properties_version1.0" {
            let Ok(bytes) = cfb.read_entry(*id) else {
                continue;
            };
            for rec in bytes.get(header..).unwrap_or(&[]).as_chunks::<16>().0 {
                let tag = u32::from_le_bytes([rec[0], rec[1], rec[2], rec[3]]);
                let (prop, ty) = ((tag >> 16) as u16, (tag & 0xFFFF) as u16);
                match ty {
                    0x0003 => {
                        props
                            .ints
                            .insert(prop, i32::from_le_bytes([rec[8], rec[9], rec[10], rec[11]]));
                    }
                    0x0040 => {
                        props.times.insert(
                            prop,
                            u64::from_le_bytes([
                                rec[8], rec[9], rec[10], rec[11], rec[12], rec[13], rec[14],
                                rec[15],
                            ]),
                        );
                    }
                    _ => {}
                }
            }
        }
    }
    for (name, id) in &names {
        let Some(rest) = name.strip_prefix("__substg1.0_") else {
            continue;
        };
        if rest.len() != 8 {
            continue;
        }
        let (Ok(prop), Ok(ty)) = (
            u16::from_str_radix(&rest[..4], 16),
            u16::from_str_radix(&rest[4..], 16),
        ) else {
            continue;
        };
        if ty != 0x001F && ty != 0x001E {
            continue;
        }
        let Ok(bytes) = cfb.read_entry(*id) else {
            continue;
        };
        let text = if ty == 0x001F {
            let units: Vec<u16> = bytes
                .as_chunks::<2>()
                .0
                .iter()
                .map(|b| u16::from_le_bytes(*b))
                .collect();
            String::from_utf16_lossy(&units)
        } else {
            match super::codepage_support::table("windows-1252") {
                Some(table) => super::codepage_support::decode(table, &bytes),
                None => String::from_utf8_lossy(&bytes).into_owned(),
            }
        };
        // Streams are padded with NULs; the value ends at the first.
        let text = text.split('\0').next().unwrap_or("").to_string();
        props.strings.entry(prop).or_insert(text);
    }
    props
}

/// The SMTP address of a mailbox: `address` when it is one, else the
/// display name when the name is itself an address. A message that has no
/// SMTP address for a person (the Exchange address of type `EX` is a path
/// such as `/o=Org/ou=Group/cn=Recipients/cn=id`) can still show the
/// address as the name of the person.
fn msg_address<'a>(name: Option<&'a str>, address: Option<&'a str>) -> Option<&'a str> {
    address
        .map(str::trim)
        .filter(|a| a.contains('@') && !a.contains(char::is_whitespace))
        .or_else(|| name.map(str::trim).filter(|n| is_email(n)))
}

/// The address in a text of the form `"Name" <address>` or `address`.
fn msg_embedded_address(text: &str) -> Option<&str> {
    let text = text.trim();
    if is_email(text) {
        return Some(text);
    }
    let (open, close) = (text.rfind('<')?, text.rfind('>')?);
    let inside = text.get(open + 1..close)?.trim();
    (open < close && is_email(inside)).then_some(inside)
}

/// `"Name" <address>`, a bare address, or just a name; `None` when
/// there is neither.
fn msg_mailbox(name: Option<&str>, address: Option<&str>) -> Option<String> {
    let name = name.map(str::trim).filter(|n| !n.is_empty());
    let address = msg_address(name, address);
    match (name, address) {
        (Some(n), Some(a)) if !n.eq_ignore_ascii_case(a) => {
            let quoted = n.replace('\\', "\\\\").replace('"', "\\\"");
            Some(format!("\"{quoted}\" <{a}>"))
        }
        (_, Some(a)) => Some(a.to_string()),
        (Some(n), None) => {
            let quoted = n.replace('\\', "\\\\").replace('"', "\\\"");
            Some(format!("\"{quoted}\""))
        }
        (None, None) => None,
    }
}

/// An RFC 5322 `Date:` value for a Windows FILETIME (100 ns ticks since
/// 1601-01-01 UTC).
fn msg_filetime_date(ticks: u64) -> Option<String> {
    const EPOCH_DIFF: u64 = 11_644_473_600;
    let secs = (ticks / 10_000_000).checked_sub(EPOCH_DIFF)? as i64;
    let (days, rem) = (secs.div_euclid(86_400), secs.rem_euclid(86_400));
    let (y, m, d) = civil_from_days(days);
    const DAYS: [&str; 7] = ["Thu", "Fri", "Sat", "Sun", "Mon", "Tue", "Wed"];
    const MONTHS: [&str; 12] = [
        "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
    ];
    Some(format!(
        "{}, {:02} {} {} {:02}:{:02}:{:02} +0000",
        DAYS[days.rem_euclid(7) as usize],
        d,
        MONTHS[m as usize - 1],
        y,
        rem / 3600,
        rem % 3600 / 60,
        rem % 60
    ))
}

/// The `From` mailbox of a message, from its string properties.
///
/// The sender (0x0C1A name, 0x5D01 SMTP address, else 0x0C1F address of
/// an SMTP-typed or at-sign-bearing field) or else the person it is sent
/// on behalf of (0x0042, 0x5D02, 0x0065). The first of the two that has an
/// address; if neither has one, the first with a name (a name with no
/// address is still the name of the sender).
fn msg_sender(strings: &HashMap<u16, String>) -> Option<String> {
    let text = |p: u16| strings.get(&p).map(String::as_str);
    let from_addr = |smtp: u16, addr: u16, kind: u16| -> Option<&str> {
        text(smtp).filter(|a| a.contains('@')).or_else(|| {
            let a = text(addr)?;
            (text(kind).is_some_and(|k| k.eq_ignore_ascii_case("SMTP")) || a.contains('@'))
                .then_some(a)
        })
    };
    let senders = [
        (text(0x0C1A), from_addr(0x5D01, 0x0C1F, 0x0C1E)),
        (text(0x0042), from_addr(0x5D02, 0x0065, 0x0064)),
    ];
    senders
        .iter()
        .find(|(n, a)| msg_address(*n, *a).is_some())
        .and_then(|(n, a)| msg_mailbox(*n, *a))
        .or_else(|| senders.iter().find_map(|(n, a)| msg_mailbox(*n, *a)))
}

/// Rewrites an Outlook `.msg` file as an RFC 5322 message (CRLF line
/// ends, UTF-8): `From`, `To`, `Cc`, `Bcc`, `Subject`, `Date`,
/// `Message-ID`, `In-Reply-To` and the plain-text body (the HTML body,
/// labelled so, when that is all there is). Not carried: attachments
/// and the compressed-RTF body.
pub(crate) fn msg_to_rfc822(path: &Path) -> Result<Vec<u8>> {
    let mut cfb = CfbFile::open(path)?;
    let top = cfb.children_of(0);
    let has_props = top
        .iter()
        .any(|&c| cfb.entry_info(c) == Some(("__properties_version1.0", false)));
    if !has_props {
        bail!("not an Outlook .msg message (it has no property stream)");
    }
    let msg = msg_read_props(&mut cfb, &top, 32);
    let text = |p: u16| msg.strings.get(&p).map(String::as_str);
    let from = msg_sender(&msg.strings);
    let (mut to, mut cc, mut bcc) = (Vec::new(), Vec::new(), Vec::new());
    for &c in &top {
        let Some((name, true)) = cfb.entry_info(c).map(|(n, s)| (n.to_string(), s)) else {
            continue;
        };
        if !name.starts_with("__recip_version1.0_#") {
            continue;
        }
        let inside = cfb.children_of(c);
        let r = msg_read_props(&mut cfb, &inside, 8);
        let rt = |p: u16| r.strings.get(&p).map(String::as_str);
        // The SMTP address, else the plain address of an SMTP-typed or
        // at-sign-bearing field, else the address that the recipient's
        // display name (0x5FF6) carries.
        let address = rt(0x39FE)
            .filter(|a| a.contains('@'))
            .or_else(|| {
                let a = rt(0x3003)?;
                (rt(0x3002).is_some_and(|k| k.eq_ignore_ascii_case("SMTP")) || a.contains('@'))
                    .then_some(a)
            })
            .or_else(|| rt(0x5FF6).and_then(msg_embedded_address));
        let Some(mailbox) = msg_mailbox(rt(0x3001), address) else {
            continue;
        };
        match r.ints.get(&0x0C15) {
            Some(2) => cc.push(mailbox),
            Some(3) => bcc.push(mailbox),
            _ => to.push(mailbox),
        }
    }
    let mut out = String::new();
    let header = |out: &mut String, key: &str, value: &str| {
        // A header value is one line.
        let value: String = value
            .chars()
            .map(|c| if c == '\r' || c == '\n' { ' ' } else { c })
            .collect();
        out.push_str(key);
        out.push_str(": ");
        out.push_str(value.trim());
        out.push_str("\r\n");
    };
    if let Some(f) = &from {
        header(&mut out, "From", f);
    }
    for (key, list) in [("To", &to), ("Cc", &cc), ("Bcc", &bcc)] {
        if !list.is_empty() {
            header(&mut out, key, &list.join(", "));
        }
    }
    if let Some(subject) = text(0x0037) {
        header(&mut out, "Subject", subject);
    }
    if let Some(date) = msg.times.get(&0x0039).and_then(|t| msg_filetime_date(*t)) {
        header(&mut out, "Date", &date);
    }
    if let Some(id) = text(0x1035) {
        header(&mut out, "Message-ID", id);
    }
    if let Some(id) = text(0x1042) {
        header(&mut out, "In-Reply-To", id);
    }
    let (body, html) = match (text(0x1000), text(0x1013)) {
        (Some(b), _) => (b, false),
        (None, Some(h)) => (h, true),
        (None, None) => ("", false),
    };
    header(
        &mut out,
        "Content-Type",
        if html {
            "text/html; charset=utf-8"
        } else {
            "text/plain; charset=utf-8"
        },
    );
    out.push_str("\r\n");
    // Lines the body already ends with are not doubled.
    out.push_str(&body.replace("\r\n", "\n").replace('\n', "\r\n"));
    out.push_str("\r\n");
    Ok(out.into_bytes())
}

/// Hostile compound files (findings of the audit of phase 0c,
/// docs/history/34-graph-parser-fuzzing.md).
#[cfg(test)]
mod cfb_hostile_tests {
    use super::*;

    const FREE: u32 = 0xFFFF_FFFF;
    const END: u32 = 0xFFFF_FFFE;

    /// A compound file header: signature, sector sizes, one FAT sector
    /// (sector 0), the first directory sector, and the DIFAT fields.
    fn header(
        sector_shift: u16,
        first_dir: u32,
        fat_sectors: &[u32],
        first_difat: u32,
        num_difat: u32,
    ) -> Vec<u8> {
        let mut h = vec![0u8; 512];
        h[0..8].copy_from_slice(&[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1]);
        h[30..32].copy_from_slice(&sector_shift.to_le_bytes());
        h[32..34].copy_from_slice(&6u16.to_le_bytes());
        h[44..48].copy_from_slice(&(fat_sectors.len() as u32).to_le_bytes());
        h[48..52].copy_from_slice(&first_dir.to_le_bytes());
        h[56..60].copy_from_slice(&4096u32.to_le_bytes());
        h[60..64].copy_from_slice(&END.to_le_bytes());
        h[68..72].copy_from_slice(&first_difat.to_le_bytes());
        h[72..76].copy_from_slice(&num_difat.to_le_bytes());
        for i in 0..109 {
            let v = fat_sectors.get(i).copied().unwrap_or(FREE);
            h[76 + i * 4..80 + i * 4].copy_from_slice(&v.to_le_bytes());
        }
        h
    }

    fn sector(entries: &[(usize, u32)], size: usize) -> Vec<u8> {
        let mut s = FREE.to_le_bytes().repeat(size / 4);
        for (i, v) in entries {
            s[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
        }
        s
    }

    fn open_bytes(name: &str, bytes: &[u8]) -> Result<CfbFile> {
        let path =
            std::env::temp_dir().join(format!("sniff-cfb-{}-{name}.bin", std::process::id()));
        fs::write(&path, bytes).unwrap();
        let result = CfbFile::open(&path);
        let _ = fs::remove_file(&path);
        result
    }

    /// The directory sector is its own successor. With 1 MiB sectors the
    /// first version read it 262,145 times (the length of the FAT) into
    /// one buffer, 256 GiB from a file of 2 MiB.
    #[test]
    fn a_sector_chain_that_loops_is_an_error() {
        let size = 1 << 20;
        let mut file = header(20, 1, &[0], END, 0);
        file.resize(512, 0);
        // Sector 0 is the FAT: sector 0 is a FAT sector, sector 1 loops.
        file.extend(sector(&[(0, 0xFFFF_FFFD), (1, 1)], size));
        // Sector 1 is the directory.
        file.extend(vec![0u8; size]);
        let err = open_bytes("loop", &file)
            .err()
            .expect("an error")
            .to_string();
        assert!(err.contains("does not terminate"), "{err}");
    }

    /// The header says 4 billion DIFAT sectors, and the one DIFAT sector
    /// points to itself. The first version read it 4 billion times.
    #[test]
    fn a_difat_chain_that_loops_is_an_error() {
        let mut file = header(9, 2, &[0], 1, u32::MAX);
        // Sector 0: the FAT. Sector 1: a DIFAT sector with no entries and a
        // link to sector 1. Sector 2: the directory.
        file.extend(sector(&[(0, 0xFFFF_FFFD), (1, 0xFFFF_FFFC), (2, END)], 512));
        file.extend(sector(&[(127, 1)], 512));
        file.extend(vec![0u8; 512]);
        let err = open_bytes("difat", &file)
            .err()
            .expect("an error")
            .to_string();
        assert!(err.contains("DIFAT"), "{err}");
    }

    /// A header that lists one FAT sector 109 times would build a FAT 109
    /// times the size of that sector.
    #[test]
    fn a_fat_sector_listed_twice_is_an_error() {
        let mut file = header(9, 1, &[0, 0], END, 0);
        file.extend(sector(&[(0, 0xFFFF_FFFD), (1, END)], 512));
        file.extend(vec![0u8; 512]);
        let err = open_bytes("twice", &file)
            .err()
            .expect("an error")
            .to_string();
        assert!(err.contains("listed twice"), "{err}");
    }

    /// Directory entries with a name length that is odd (5) and over the
    /// size of the entry (24,929). The first version sliced the entry to
    /// `name_len - 2` bytes, and panicked ("range end index 24927 out of
    /// range for slice of length 128"), and for an odd length `chunks(2)`
    /// gave a one-byte chunk that it indexed twice.
    #[test]
    fn a_directory_name_length_that_is_not_a_length_is_an_unused_entry() {
        let mut dir = vec![0u8; 512];
        dir[64..66].copy_from_slice(&5u16.to_le_bytes());
        dir[128 + 64..128 + 66].copy_from_slice(&24929u16.to_le_bytes());
        let mut file = header(9, 1, &[0], END, 0);
        file.extend(sector(&[(0, 0xFFFF_FFFD), (1, END)], 512));
        file.extend(dir);
        let cfb = open_bytes("name-length", &file).expect("opens");
        assert_eq!(cfb.children_of(0), Vec::<usize>::new());
    }

    /// The input of the fuzz run that found it, byte for byte: a Outlook
    /// file with one directory entry changed.
    #[test]
    fn the_file_that_the_fuzz_run_found_gives_no_panic() {
        let path = Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/malformed_msg_directory_name_length.msg");
        assert!(CfbFile::open(&path).is_ok());
        let _ = msg_to_rfc822(&path);
    }

    /// The same file with the FAT sector listed once opens.
    #[test]
    fn the_same_file_with_one_listing_opens() {
        let mut file = header(9, 1, &[0], END, 0);
        file.extend(sector(&[(0, 0xFFFF_FFFD), (1, END)], 512));
        file.extend(vec![0u8; 512]);
        assert!(open_bytes("once", &file).is_ok());
    }
}

#[cfg(test)]
mod msg_tests {
    use super::*;

    fn strings(pairs: &[(u16, &str)]) -> HashMap<u16, String> {
        pairs.iter().map(|(k, v)| (*k, v.to_string())).collect()
    }

    #[test]
    fn a_mailbox_is_a_name_and_an_address() {
        assert_eq!(
            msg_mailbox(Some("Jane Smith"), Some("jane@example.org")).as_deref(),
            Some("\"Jane Smith\" <jane@example.org>")
        );
        assert_eq!(
            msg_mailbox(None, Some("jane@example.org")).as_deref(),
            Some("jane@example.org")
        );
        assert_eq!(
            msg_mailbox(
                Some("Jane Smith"),
                Some("/o=Org/ou=Group/cn=Recipients/cn=jane")
            )
            .as_deref(),
            Some("\"Jane Smith\"")
        );
        assert_eq!(msg_mailbox(None, Some("/o=Org/cn=jane")), None);
        assert_eq!(msg_mailbox(Some("  "), None), None);
    }

    /// The display name of a person is their address, and the file has no
    /// SMTP address for them (the Exchange address is a path). The name is
    /// the address, and the header says so with no quotes around it.
    #[test]
    fn a_display_name_that_is_an_address_is_the_address() {
        assert_eq!(
            msg_mailbox(Some("jane@example.org"), None).as_deref(),
            Some("jane@example.org")
        );
        assert_eq!(
            msg_mailbox(Some("jane@example.org"), Some("/o=Org/cn=jane")).as_deref(),
            Some("jane@example.org")
        );
        // A name that only has an at sign in it is not an address.
        assert_eq!(
            msg_mailbox(Some("Jane @ Acme"), None).as_deref(),
            Some("\"Jane @ Acme\"")
        );
    }

    #[test]
    fn an_address_inside_a_display_name_is_found() {
        assert_eq!(
            msg_embedded_address("\"Accounts Testing\" <accounts@example.org>"),
            Some("accounts@example.org")
        );
        assert_eq!(
            msg_embedded_address(" a@example.org "),
            Some("a@example.org")
        );
        assert_eq!(msg_embedded_address("Accounts Testing"), None);
        assert_eq!(msg_embedded_address("> a@example.org <"), None);
        assert_eq!(msg_embedded_address("<>"), None);
    }

    #[test]
    fn the_sender_is_the_first_person_who_has_an_address() {
        // The sender has a name and an Exchange address only; the person it
        // is sent for has an SMTP address (0x5D02): that one is the From.
        let s = strings(&[
            (0x0C1A, "Assistant"),
            (0x0C1E, "EX"),
            (0x0C1F, "/o=Org/ou=Group/cn=Recipients/cn=assistant"),
            (0x0042, "Boss"),
            (0x5D02, "boss@example.org"),
        ]);
        assert_eq!(
            msg_sender(&s).as_deref(),
            Some("\"Boss\" <boss@example.org>")
        );
        // The sender has an empty SMTP stream and an SMTP-typed address.
        let s = strings(&[
            (0x0C1A, "Jane"),
            (0x5D01, ""),
            (0x0C1E, "SMTP"),
            (0x0C1F, "jane@example.org"),
        ]);
        assert_eq!(
            msg_sender(&s).as_deref(),
            Some("\"Jane\" <jane@example.org>")
        );
        // Neither has an address: the name of the sender stands alone.
        let s = strings(&[(0x0C1A, "Old Sender"), (0x0042, "Other")]);
        assert_eq!(msg_sender(&s).as_deref(), Some("\"Old Sender\""));
        assert_eq!(msg_sender(&strings(&[])), None);
    }
}
