
use super::sas_value_support::{
    NumericKind, classify_format_name, format_spec_name, kind_label, render_numeric,
};
use super::*;
use std::io::Read;

const REC: usize = 80;
const NAMESTR_LEN: usize = 140;
/// Refuse a row wider than this rather than allocate for a corrupt width.
const MAX_ROW_LEN: usize = 64 << 20;
const MEMBER_PREFIX: &[u8] = b"HEADER RECORD*******MEMB";
const READ_CHUNK: usize = 256 << 10;

/// A byte stream with look-ahead, tracking the absolute position (every
/// record boundary in the format is a multiple of 80 from byte 0).
struct Bytes<R: Read> {
    inner: R,
    buf: Vec<u8>,
    start: usize,
    pos: u64,
    eof: bool,
}

impl<R: Read> Bytes<R> {
    fn new(inner: R) -> Self {
        Bytes {
            inner,
            buf: Vec::new(),
            start: 0,
            pos: 0,
            eof: false,
        }
    }

    fn avail(&self) -> usize {
        self.buf.len() - self.start
    }

    fn fill(&mut self, n: usize) -> Result<()> {
        while self.avail() < n && !self.eof {
            if self.start >= READ_CHUNK {
                self.buf.drain(..self.start);
                self.start = 0;
            }
            let old = self.buf.len();
            self.buf.resize(old + READ_CHUNK, 0);
            let got = self.inner.read(&mut self.buf[old..])?;
            self.buf.truncate(old + got);
            if got == 0 {
                self.eof = true;
            }
        }
        Ok(())
    }

    /// Up to `n` bytes from here, fewer only at the end of the file.
    fn peek(&mut self, n: usize) -> Result<&[u8]> {
        self.fill(n)?;
        let end = (self.start + n).min(self.buf.len());
        Ok(&self.buf[self.start..end])
    }

    fn consume(&mut self, n: usize) {
        let n = n.min(self.avail());
        self.start += n;
        self.pos += n as u64;
    }

    /// Exactly `n` bytes, or an error naming what was being read.
    fn take(&mut self, n: usize, what: &str) -> Result<Vec<u8>> {
        let got = self.peek(n)?.to_vec();
        if got.len() < n {
            bail!(
                "XPORT file ends inside {what} (needed {n} bytes, {} left)",
                got.len()
            );
        }
        self.consume(n);
        Ok(got)
    }

    /// Skips to the next 80-byte record boundary.
    fn align(&mut self) {
        let rem = (self.pos % REC as u64) as usize;
        if rem != 0 {
            self.consume(REC - rem);
        }
    }

    /// Whether a member header starts `offset` bytes from here.
    fn member_header_at(&mut self, offset: usize) -> Result<bool> {
        self.fill(offset + MEMBER_PREFIX.len())?;
        Ok(self.buf[self.start..]
            .get(offset..)
            .is_some_and(|rest| rest.starts_with(MEMBER_PREFIX)))
    }
}

struct Header {
    name: String,
    /// The six five-digit fields after `HEADER RECORD!!!!!!!`.
    nums: [u64; 6],
    /// The same 30 columns as one number: `OBSV8` keeps the
    /// observation count there, right-aligned in 15 columns.
    wide: u64,
}

fn parse_header(line: &[u8]) -> Option<Header> {
    if line.len() < REC
        || !line.starts_with(b"HEADER RECORD*******")
        || &line[28..48] != b"HEADER RECORD!!!!!!!"
    {
        return None;
    }
    let name = String::from_utf8_lossy(&line[20..28]).trim().to_string();
    let field = |a: usize, b: usize| -> u64 {
        std::str::from_utf8(&line[a..b])
            .ok()
            .and_then(|t| t.trim().parse::<u64>().ok())
            .unwrap_or(0)
    };
    let mut nums = [0u64; 6];
    for (i, n) in nums.iter_mut().enumerate() {
        *n = field(48 + i * 5, 53 + i * 5);
    }
    Some(Header {
        name,
        nums,
        wide: field(48, 63),
    })
}

pub(super) struct Var {
    name: String,
    label: String,
    is_char: bool,
    width: usize,
    kind: NumericKind,
}

pub(super) struct Member {
    name: String,
    vars: Vec<Var>,
    row_len: usize,
    /// `OBSV8`'s own count; `None` for version 5 or an unstated count.
    obs: Option<u64>,
}

pub(super) struct XptFile<R: Read> {
    rd: Bytes<R>,
    version: u8,
}

fn text(bytes: &[u8]) -> String {
    let mut end = bytes.len();
    while end > 0 && (bytes[end - 1] == b' ' || bytes[end - 1] == 0) {
        end -= 1;
    }
    let t = &bytes[..end];
    match std::str::from_utf8(t) {
        Ok(s) => s.to_string(),
        Err(_) => codepage_support::decode(
            codepage_support::table("WINDOWS-1252").expect("windows-1252 has a table"),
            t,
        ),
    }
}

fn be16(b: &[u8]) -> usize {
    usize::from(u16::from_be_bytes([b[0], b[1]]))
}

impl<R: Read> XptFile<R> {
    pub(super) fn open(inner: R) -> Result<Self> {
        let mut rd = Bytes::new(inner);
        let first = rd.take(REC, "the library header")?;
        let h = parse_header(&first).context("not an XPORT file (no library header)")?;
        let version = match h.name.as_str() {
            "LIBRARY" => 5,
            "LIBV8" => 8,
            other => bail!(
                "unsupported XPORT library header {other:?} (expected LIBRARY or LIBV8) - a PROC CPORT file isn't a transport file; convert it with PROC CIMPORT first"
            ),
        };
        // The real SAS header and the modified timestamp: nothing in them
        // describes the data.
        rd.take(2 * REC, "the library description")?;
        Ok(XptFile { rd, version })
    }

    fn expect(&mut self, v5: &str, v8: &str, what: &str) -> Result<Header> {
        let line = self.rd.take(REC, what)?;
        let h = parse_header(&line).with_context(|| format!("expected the {what} record"))?;
        let want = if self.version == 5 { v5 } else { v8 };
        if h.name != want {
            bail!("expected the {what} record ({want}), found {:?}", h.name);
        }
        Ok(h)
    }

    /// Reads the next member's descriptor up to the start of its data,
    /// or `None` at the end of the file.
    pub(super) fn next_member(&mut self) -> Result<Option<Member>> {
        self.rd.align();
        let head = self.rd.peek(REC)?;
        if head.is_empty() || head.iter().all(|&b| b == b' ' || b == 0) {
            return Ok(None);
        }
        let h = self.expect("MEMBER", "MEMBV8", "member header")?;
        let namestr_len = match h.nums[5] {
            0 | 140 => NAMESTR_LEN,
            136 => bail!(
                "this XPORT file uses 136-byte NAMESTR records (VAX/VMS); only the standard 140-byte layout is supported"
            ),
            other => bail!("unsupported XPORT NAMESTR length {other}"),
        };
        self.expect("DSCRPTR", "DSCPTV8", "descriptor header")?;
        let line1 = self.rd.take(REC, "the member descriptor")?;
        let name = if self.version == 5 {
            text(&line1[8..16])
        } else {
            text(&line1[8..40])
        };
        // The second descriptor record: modification time and the
        // data set's own label, which the dictionary has no place for.
        self.rd.take(REC, "the member descriptor")?;
        let nh = self.expect("NAMESTR", "NAMSTV8", "variable header")?;
        let var_count = nh.nums[1] as usize;
        let raw = self
            .rd
            .take(var_count * namestr_len, "the variable table")?;
        self.rd.align();

        let mut vars = Vec::with_capacity(var_count);
        for i in 0..var_count {
            let n = &raw[i * namestr_len..(i + 1) * namestr_len];
            let ntype = be16(&n[0..2]);
            let width = be16(&n[4..6]);
            let short = text(&n[8..16]);
            let long = text(&n[88..120]);
            let name = if self.version != 5 && !long.is_empty() {
                long
            } else {
                short
            };
            let kind = if ntype == 2 {
                NumericKind::Float
            } else {
                classify_format_name(&text(&n[56..64]))
            };
            vars.push(Var {
                name: if name.is_empty() {
                    format!("VAR{}", i + 1)
                } else {
                    name
                },
                label: text(&n[16..56]),
                is_char: ntype == 2,
                width,
                kind,
            });
        }

        // What follows the variable table: `OBS` in version 5; in
        // version 8/9 optionally a label record before `OBSV8`.
        let line = self.rd.take(REC, "the observation header")?;
        let mut oh = parse_header(&line).context("expected the observation header")?;
        if self.version != 5 && (oh.name == "LABELV8" || oh.name == "LABELV9") {
            self.read_labels(&mut vars, oh.nums[0] as usize, oh.name == "LABELV9")?;
            oh = self.expect("OBS", "OBSV8", "observation header")?;
        } else if oh.name != if self.version == 5 { "OBS" } else { "OBSV8" } {
            bail!("expected the observation header, found {:?}", oh.name);
        }

        let mut row_len = 0usize;
        for v in &vars {
            if !v.is_char && !(2..=8).contains(&v.width) {
                bail!(
                    "numeric variable {:?} is stored in {} bytes; SAS transport numerics are 2-8",
                    v.name,
                    v.width
                );
            }
            row_len = row_len.saturating_add(v.width);
        }
        if row_len > MAX_ROW_LEN {
            bail!("XPORT observation length {row_len} is implausible");
        }
        let obs = (self.version != 5 && oh.wide > 0).then_some(oh.wide);
        Ok(Some(Member {
            name,
            vars,
            row_len,
            obs,
        }))
    }

    fn read_labels(&mut self, vars: &mut [Var], count: usize, v9: bool) -> Result<()> {
        let fixed = if v9 { 10 } else { 6 };
        for _ in 0..count {
            let h = self.rd.take(fixed, "a label entry")?;
            let index = be16(&h[0..2]);
            let name_len = be16(&h[2..4]);
            let label_len = be16(&h[4..6]);
            let (format_len, informat_len) = if v9 {
                (be16(&h[6..8]), be16(&h[8..10]))
            } else {
                (0, 0)
            };
            if index == 0 || index > vars.len() {
                bail!(
                    "label entry names variable {index}, but the file has {}",
                    vars.len()
                );
            }
            let name = self.rd.take(name_len, "a label entry")?;
            let label = self.rd.take(label_len, "a label entry")?;
            let format = self.rd.take(format_len, "a label entry")?;
            self.rd.take(informat_len, "a label entry")?;
            let var = &mut vars[index - 1];
            let name = text(&name);
            if !name.is_empty() {
                var.name = name;
            }
            var.label = text(&label);
            if v9 && !var.is_char {
                let spec = text(&format);
                if !spec.is_empty() {
                    var.kind = classify_format_name(format_spec_name(&spec));
                }
            }
        }
        self.rd.align();
        Ok(())
    }

    /// Hands each observation to `on_row` (the first `limit` of them)
    /// and leaves the stream at the start of the next member. Returns
    /// the number of rows delivered.
    pub(super) fn read_rows(
        &mut self,
        m: &Member,
        limit: Option<u64>,
        mut on_row: impl FnMut(&[u8]) -> Result<()>,
    ) -> Result<u64> {
        let row_len = m.row_len;
        let mut delivered = 0u64;
        if row_len == 0 {
            self.skip_to_next_member()?;
            return Ok(0);
        }
        let mut row = vec![0u8; row_len];
        if let Some(count) = m.obs {
            for done in 0..count {
                if limit.is_some_and(|l| delivered >= l) {
                    // Past what was asked for: skip the rest in one move.
                    let rest = (count - done).saturating_mul(row_len as u64);
                    self.skip_bytes(rest)?;
                    break;
                }
                let got = self.rd.peek(row_len)?;
                if got.len() < row_len {
                    bail!(
                        "the data of member {:?} ends after {done} of the {count} observations it declares",
                        m.name
                    );
                }
                row.copy_from_slice(got);
                self.rd.consume(row_len);
                on_row(&row)?;
                delivered += 1;
            }
            self.rd.align();
            return Ok(delivered);
        }

        let blank = vec![b' '; row_len];
        let mut pending_blank = 0u64;
        loop {
            if limit.is_some_and(|l| delivered >= l) {
                self.skip_to_next_member()?;
                break;
            }
            // A member header can sit inside the span of the next row
            // when padding is shorter than a row.
            let mut off = (REC - (self.rd.pos % REC as u64) as usize) % REC;
            let mut boundary = None;
            while off < row_len {
                if self.rd.member_header_at(off)? {
                    boundary = Some(off);
                    break;
                }
                off += REC;
            }
            if let Some(off) = boundary {
                self.rd.consume(off);
                break;
            }
            let got = self.rd.peek(row_len)?;
            if got.len() < row_len {
                // What's left is either blank padding or the front of a
                // row the file was cut in the middle of.
                let cut = got.iter().any(|&b| b != b' ' && b != 0);
                let n = got.len();
                self.rd.consume(n);
                if cut {
                    bail!(
                        "the data of member {:?} ends in the middle of an observation - the file looks truncated",
                        m.name
                    );
                }
                break;
            }
            row.copy_from_slice(got);
            self.rd.consume(row_len);
            if row.iter().all(|&b| b == b' ') {
                pending_blank += 1;
                continue;
            }
            while pending_blank > 0 {
                if limit.is_some_and(|l| delivered >= l) {
                    break;
                }
                on_row(&blank)?;
                delivered += 1;
                pending_blank -= 1;
            }
            if limit.is_some_and(|l| delivered >= l) {
                continue;
            }
            on_row(&row)?;
            delivered += 1;
        }
        Ok(delivered)
    }

    fn skip_bytes(&mut self, mut n: u64) -> Result<()> {
        while n > 0 {
            let step = n.min(READ_CHUNK as u64) as usize;
            let got = self.rd.peek(step)?.len();
            if got == 0 {
                break;
            }
            self.rd.consume(got);
            n -= got as u64;
        }
        Ok(())
    }

    /// Scans record by record to the next member header (or the end).
    fn skip_to_next_member(&mut self) -> Result<()> {
        self.rd.align();
        loop {
            if self.rd.peek(REC)?.len() < REC || self.rd.member_header_at(0)? {
                return Ok(());
            }
            self.rd.consume(REC);
        }
    }
}

/// One cell as text, `None` for a missing value.
fn cell(var: &Var, bytes: &[u8]) -> Option<String> {
    if var.is_char {
        let s = text(bytes);
        let s = s.trim();
        return (!s.is_empty()).then(|| s.to_string());
    }
    if bytes.iter().all(|&b| b == b' ') {
        return None;
    }
    // `.`, `._` and `.A`-`.Z` followed by zeros are SAS's missing values.
    let b0 = bytes[0];
    if bytes[1..].iter().all(|&b| b == 0) && (b0 == b'.' || b0 == b'_' || b0.is_ascii_uppercase()) {
        return None;
    }
    Some(render_numeric(var.kind, ibm_to_f64(bytes)))
}

/// IBM System/360 hexadecimal float (1 sign bit, 7-bit excess-64
/// base-16 exponent, 24 or 56 fraction bits; a shorter field is the
/// leading bytes of the 8-byte form) to the nearest `f64`.
fn ibm_to_f64(field: &[u8]) -> f64 {
    let mut b = [0u8; 8];
    let n = field.len().min(8);
    b[..n].copy_from_slice(&field[..n]);
    let mantissa = u64::from_be_bytes([0, b[1], b[2], b[3], b[4], b[5], b[6], b[7]]);
    if mantissa == 0 {
        return 0.0;
    }
    let exponent = i32::from(b[0] & 0x7f) - 64;
    // The fraction is `mantissa / 2^56` and the scale `16^exponent`; the
    // power of two is exact, so the only rounding is mantissa -> f64.
    let value = mantissa as f64 * 2f64.powi(4 * exponent - 56);
    if b[0] & 0x80 != 0 { -value } else { value }
}

fn unique_name(used: &mut Vec<String>, raw: &str, index: usize) -> String {
    let base = if raw.trim().is_empty() {
        format!("member{}", index + 1)
    } else {
        raw.trim().to_string()
    };
    let mut name = base.clone();
    let mut n = 2;
    while used.iter().any(|u| u.eq_ignore_ascii_case(&name)) {
        name = format!("{base}_{n}");
        n += 1;
    }
    used.push(name.clone());
    name
}

pub(crate) fn columns_from_xport(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<(String, Vec<ColumnProfile>)>> {
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let mut xpt = XptFile::open(file).with_context(|| format!("failed reading {path:?}"))?;
    let mut used: Vec<String> = Vec::new();
    let mut tables = Vec::new();
    while let Some(member) = xpt
        .next_member()
        .with_context(|| format!("failed reading {path:?}"))?
    {
        let name = unique_name(&mut used, &member.name, tables.len());
        let mut states: Vec<ColumnAccumulatorState> = member
            .vars
            .iter()
            .map(|_| ColumnAccumulatorState::new())
            .collect();
        let mut offsets = Vec::with_capacity(member.vars.len());
        let mut at = 0usize;
        for v in &member.vars {
            offsets.push(at);
            at += v.width;
        }
        let total = xpt
            .read_rows(&member, nrows.map(|n| n as u64), |row| {
                for (i, v) in member.vars.iter().enumerate() {
                    if let Some(s) = cell(v, &row[offsets[i]..offsets[i] + v.width]) {
                        states[i].push(s, n_samples);
                    }
                }
                Ok(())
            })
            .with_context(|| format!("failed reading {path:?}"))? as usize;
        let profiles = member
            .vars
            .iter()
            .zip(states)
            .map(|(v, state)| {
                let current = if v.is_char {
                    "String"
                } else {
                    kind_label(v.kind)
                };
                let mut profile = state.into_profile_with_declared_type(
                    v.name.clone(),
                    total,
                    current.to_string(),
                );
                apply_variable_labels(&mut profile, &v.label, &[]);
                profile
            })
            .collect();
        tables.push((name, profiles));
    }
    if tables.is_empty() {
        bail!("{path:?} is an XPORT file with no data sets in it");
    }
    Ok(tables)
}

/// The `--sql-mode inline` second pass for one member (`table_name` as
/// `columns_from_xport` named it).
pub(crate) fn stream_xport_rows_for_sql(
    path: &Path,
    table_name: &str,
    nrows: Option<usize>,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let mut xpt = XptFile::open(file)?;
    let mut used: Vec<String> = Vec::new();
    let mut index = 0usize;
    while let Some(member) = xpt.next_member()? {
        let name = unique_name(&mut used, &member.name, index);
        index += 1;
        if name != table_name {
            xpt.read_rows(&member, Some(0), |_| Ok(()))?;
            continue;
        }
        let mut offsets = Vec::with_capacity(member.vars.len());
        let mut at = 0usize;
        for v in &member.vars {
            offsets.push(at);
            at += v.width;
        }
        xpt.read_rows(&member, nrows.map(|n| n as u64), |row| {
            let values = member
                .vars
                .iter()
                .enumerate()
                .map(|(i, v)| cell(v, &row[offsets[i]..offsets[i] + v.width]))
                .collect();
            sink.accept(values)
        })?;
        return Ok(());
    }
    bail!("{path:?} has no XPORT member named {table_name:?}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ibm_floats_match_known_encodings() {
        // 1.0, -2.5, 100.0, 0.1 and the largest / smallest exponents.
        assert_eq!(ibm_to_f64(&[0x41, 0x10, 0, 0, 0, 0, 0, 0]), 1.0);
        assert_eq!(ibm_to_f64(&[0xC1, 0x28, 0, 0, 0, 0, 0, 0]), -2.5);
        assert_eq!(ibm_to_f64(&[0x42, 0x64, 0, 0, 0, 0, 0, 0]), 100.0);
        assert_eq!(
            ibm_to_f64(&[0x40, 0x19, 0x99, 0x99, 0x99, 0x99, 0x99, 0x9A]),
            0.1
        );
        assert_eq!(ibm_to_f64(&[0, 0, 0, 0, 0, 0, 0, 0]), 0.0);
        // A 4-byte field is the leading bytes of the 8-byte form.
        assert_eq!(ibm_to_f64(&[0x41, 0x10, 0, 0]), 1.0);
    }
}
