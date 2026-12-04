use super::*;
use std::fs::File;
use std::io::{BufReader, Read, Seek, SeekFrom};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FieldType {
    Character,
    Date,
    Float,
    Numeric,
    Logical,
    Currency,
    DateTime,
    Integer,
    Double,
    Memo,
}

impl FieldType {
    /// Verified directly against the `dbase` crate's own
    /// `FieldType::from(char)` (`field/types.rs`) rather than assumed -
    /// any byte outside this set is a hard, open-time error there too
    /// (`ErrorKind::InvalidFieldType`), not a guess.
    fn from_byte(b: u8) -> Result<Self> {
        Ok(match b {
            b'C' => Self::Character,
            b'D' => Self::Date,
            b'F' => Self::Float,
            b'N' => Self::Numeric,
            b'L' => Self::Logical,
            b'Y' => Self::Currency,
            b'T' => Self::DateTime,
            b'I' => Self::Integer,
            b'B' => Self::Double,
            b'M' => Self::Memo,
            other => bail!(
                "unrecognized dBase field type byte {:?} ({other:#04x})",
                other as char
            ),
        })
    }
}

fn field_type_label(t: FieldType) -> &'static str {
    match t {
        FieldType::Character | FieldType::Memo => "String",
        FieldType::Numeric | FieldType::Float | FieldType::Double | FieldType::Currency => "f64",
        FieldType::Integer => "i64",
        FieldType::Logical => "bool",
        FieldType::Date => "Date",
        FieldType::DateTime => "Timestamp",
    }
}

struct FieldInfo {
    name: String,
    field_type: FieldType,
    field_length: u8,
}

#[derive(Debug, Clone)]
enum Value {
    Character(Option<String>),
    Numeric(Option<f64>),
    Logical(Option<bool>),
    /// (year, month, day)
    Date(Option<(u32, u32, u32)>),
    Float(Option<f32>),
    Integer(i32),
    Currency(f64),
    /// (year, month, day), (hour, minute, second)
    DateTime((u32, u32, u32), (u32, u32, u32)),
    Double(f64),
}

fn value_to_string(v: &Value) -> Option<String> {
    match v {
        Value::Character(s) => s.clone(),
        Value::Numeric(n) => n.map(|x| x.to_string()),
        Value::Logical(b) => b.map(|x| x.to_string()),
        Value::Date(d) => d.map(|(y, m, d)| format!("{y:04}{m:02}{d:02}")),
        Value::Float(f) => f.map(|x| x.to_string()),
        Value::Integer(i) => Some(i.to_string()),
        Value::Currency(c) => Some(c.to_string()),
        Value::DateTime((y, m, d), (h, mi, s)) => {
            Some(format!("{y:04}{m:02}{d:02} {h:02}:{mi:02}:{s:02}"))
        }
        Value::Double(d) => Some(d.to_string()),
    }
}

/// Validates a dBase date exactly the way the `dbase` crate's own
/// `Date::new` does - used both for the header's own last-update date
/// (which the crate validates at *open* time, so a file with an out-
/// of-range last-update month/day fails to open at all - the same
/// constraint this project's own `sniff_format` dBase content-sniffing
/// check already independently relies on) and for every per-field
/// `FieldType::Date`/`DateTime` value.
fn validate_date(year: u32, month: u32, day: u32) -> Result<()> {
    if year > 9999 {
        bail!("dBase date year {year} is out of range (must be <= 9999)");
    }
    if !(1..=12).contains(&month) {
        bail!("dBase date month {month} is out of range (must be 1..=12)");
    }
    if !(1..=31).contains(&day) {
        bail!("dBase date day {day} is out of range (must be 1..=31)");
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum TextMode {
    StrictUtf8,
    LossyUtf8,
    CodePage(&'static [u16; 256]),
    #[cfg(feature = "cjk")]
    Cjk(CjkEncoding),
}

/// How a dBase file's text fields decode, from its header's code page
/// mark: strictly as UTF-8 (`0xf0`), leniently as UTF-8 (`0x00` or a
/// value no writer assigns), or through a legacy single-byte code
/// page. The mark-to-code-page table is the `dbase` crate's own
/// `CodePageMark::from(u8)` (which it matches wherever that defines a
/// mark) extended with the rest of the Visual FoxPro list as the `dbf`
/// Python package records it (`0x26` Russian OEM, `0xCC` Baltic, the
/// Macintosh marks, ...); the tables themselves are
/// `codepage_support`'s, checked against encoding_rs. (The crate's
/// default build - this project's oracle - refuses every named code
/// page; its optional `yore` feature decodes the same single-byte set
/// decoded here.) The four double-byte East Asian code pages (932,
/// 936, 949, 950) decode through `cjk_support` (`--features cjk`); the
/// two Eastern European DOS code pages with no public mapping table
/// (895 Kamenicky, 620 Mazovia) stay disclosed errors.
fn resolve_text_mode(code_page_mark: u8) -> Result<TextMode> {
    let name = match code_page_mark {
        0xf0 => return Ok(TextMode::StrictUtf8),
        0x00 => return Ok(TextMode::LossyUtf8),
        0x01 | 0x09 | 0x0B | 0x0D | 0x0F | 0x11 | 0x15 | 0x18 | 0x19 | 0x1B => "CP437",
        0x02 | 0x0A | 0x0E | 0x10 | 0x12 | 0x14 | 0x16 | 0x1A | 0x1D | 0x25 | 0x37 => "CP850",
        0x03 | 0x57 | 0x58 | 0x59 => "WINDOWS-1252",
        0x04 => "MACINTOSH",
        0x08 | 0x17 | 0x66 => "CP865",
        0x1C | 0x6C => "CP863",
        0x1F | 0x22 | 0x23 | 0x40 | 0x64 | 0x87 => "CP852",
        0x24 => "CP860",
        0x26 | 0x65 => "CP866",
        0x67 => "CP861",
        0x6A => "CP737",
        0x6B => "CP857",
        0x50 | 0x7C => "WINDOWS-874",
        0x7D => "WINDOWS-1255",
        0x7E => "WINDOWS-1256",
        0x96 => "MACCYRILLIC",
        0x97 => "MACLATIN2",
        0x98 => "MACGREEK",
        0xC8 => "WINDOWS-1250",
        0xC9 => "WINDOWS-1251",
        0xCA => "WINDOWS-1254",
        0xCB => "WINDOWS-1253",
        0xCC => "WINDOWS-1257",
        // The four double-byte East Asian code pages: 932 (Shift-JIS),
        // 936 (GBK), 949 (Korean, the EUC-KR superset) and 950 (Big5).
        0x13 | 0x7B | 0x4D | 0x7A | 0x4E | 0x79 | 0x4F | 0x78 => {
            let enc = match code_page_mark {
                0x13 | 0x7B => CjkEncoding::ShiftJis,
                0x4D | 0x7A => CjkEncoding::Gb18030,
                0x4E | 0x79 => CjkEncoding::EucKr,
                _ => CjkEncoding::Big5,
            };
            #[cfg(feature = "cjk")]
            return Ok(TextMode::Cjk(enc));
            #[cfg(not(feature = "cjk"))]
            return Err(cjk_not_compiled_in(enc));
        }
        0x68 | 0x69 => bail!(
            "dBase code page marker {code_page_mark:#04x} names code page {} (no public mapping table), which this reader doesn't decode",
            if code_page_mark == 0x68 {
                "895 (Kamenicky)"
            } else {
                "620 (Mazovia)"
            }
        ),
        _ => return Ok(TextMode::LossyUtf8),
    };
    Ok(TextMode::CodePage(
        codepage_support::table(name).expect("every mapped dBase code page has a table"),
    ))
}

fn decode_text(mode: TextMode, bytes: &[u8]) -> Result<String> {
    match mode {
        TextMode::StrictUtf8 => std::str::from_utf8(bytes)
            .map(str::to_string)
            .context("dBase field content is not valid UTF-8"),
        TextMode::LossyUtf8 => Ok(String::from_utf8_lossy(bytes).into_owned()),
        TextMode::CodePage(table) => Ok(codepage_support::decode(table, bytes)),
        #[cfg(feature = "cjk")]
        TextMode::Cjk(enc) => Ok(cjk_support::decode(enc, bytes)),
    }
}

/// Trims leading/trailing space (`0x20`) bytes, exactly matching the
/// `dbase` crate's own `trim_field_data` - including its one real
/// quirk, verified directly against its source rather than assumed:
/// the scan for the first/last non-space byte stops dead at the
/// *first* NUL byte encountered anywhere in the field (not just a
/// trailing one), so content after an embedded NUL is silently
/// excluded. This project's own reader only ever needs the crate's
/// default `TrimOption::BeginEnd` behavior (this project's code never
/// overrides `ReadingOptions::character_trim`), so that's the only
/// variant implemented.
fn trim_both(bytes: &[u8]) -> &[u8] {
    let mut first: Option<usize> = None;
    let mut last = 0usize;
    for (i, &b) in bytes.iter().enumerate() {
        if b == 0 {
            break;
        }
        if b != b' ' {
            if first.is_none() {
                first = Some(i);
            }
            last = i;
        }
    }
    match first {
        Some(first) => &bytes[first..=last],
        None => &[],
    }
}

fn parse_ascii_digits(bytes: &[u8]) -> u32 {
    bytes
        .iter()
        .fold(0u32, |acc, &b| acc * 10 + u32::from(b - b'0'))
}

/// Decomposes a FoxBase/VFP `DateTime`'s time-of-day word (milliseconds
/// since midnight, stored as a signed `i32`) into hours/minutes/seconds,
/// with the exact same (lenient) range check the `dbase` crate's own
/// `Time::new` applies - `<= 24`/`<= 60`/`<= 60`, not the stricter
/// `< 24`/`< 60`/`< 60` a real time-of-day would need, since this is
/// what the crate being replaced actually does (verified against its
/// source, not tightened here for the sake of "correctness" the
/// original never had either).
fn time_from_word(time_word: i32) -> Result<(u32, u32, u32)> {
    let hours_i = time_word / 3_600_000;
    let rem = time_word - hours_i * 3_600_000;
    let minutes_i = rem / 60_000;
    let rem = rem - minutes_i * 60_000;
    let seconds_i = rem / 1_000;
    let (hours, minutes, seconds) = (hours_i as u32, minutes_i as u32, seconds_i as u32);
    if hours > 24 {
        bail!("dBase DateTime hour {hours} is out of range");
    }
    if minutes > 60 {
        bail!("dBase DateTime minute {minutes} is out of range");
    }
    if seconds > 60 {
        bail!("dBase DateTime second {seconds} is out of range");
    }
    Ok((hours, minutes, seconds))
}

struct Header {
    version: u8,
    num_records: u32,
    offset_to_first_record: u16,
    is_visual_foxpro: bool,
    code_page_mark: u8,
}

/// Reads the fixed 32-byte dBase header. Verified byte-for-byte
/// against the `dbase` crate's own `Header::read_from` (`header.rs`):
/// version (1 byte), last-update date (3 bytes: year-since-1900/month/
/// day - validated here as `Header::read_from` itself does, so an
/// out-of-range month/day fails to open the file at all), record count
/// (`u32` LE), offset to first record / header length (`u16` LE),
/// record size (`u16` LE, read but - like the crate itself - never
/// trusted; the real record size used below is recomputed from the
/// field table), 4 reserved/flag bytes, 12 reserved bytes, table flags
/// (1 byte), code page mark (1 byte), 2 reserved bytes.
fn read_header<R: Read>(r: &mut R) -> Result<Header> {
    let mut buf = [0u8; 32];
    r.read_exact(&mut buf)
        .context("failed reading dBase header")?;
    let version = buf[0];
    let year = 1900 + u32::from(buf[1]);
    let month = u32::from(buf[2]);
    let day = u32::from(buf[3]);
    validate_date(year, month, day).context("dBase header's last-update date is invalid")?;
    let num_records = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
    let offset_to_first_record = u16::from_le_bytes([buf[8], buf[9]]);
    let code_page_mark = buf[29];
    let is_visual_foxpro = matches!(version, 0x30..=0x32);
    Ok(Header {
        version,
        num_records,
        offset_to_first_record,
        is_visual_foxpro,
        code_page_mark,
    })
}

/// Reads one fixed 32-byte field descriptor: name (11 bytes, NUL-
/// padded/terminated), type (1 byte, ASCII), 4 bytes unused by reading
/// (displacement field), length (1 byte), 15 bytes unused by reading
/// (decimal places, flags, autoincrement state, reserved). Verified
/// against `FieldInfo::read_from`/`FieldInfo::SIZE` in the `dbase`
/// crate's `field/mod.rs`.
fn read_field_info<R: Read>(r: &mut R, text_mode: TextMode) -> Result<FieldInfo> {
    let mut buf = [0u8; 32];
    r.read_exact(&mut buf)
        .context("failed reading a dBase field descriptor")?;
    let name_bytes = buf[0..11].split(|&b| b == 0).next().unwrap_or(&[]);
    let name = decode_text(text_mode, name_bytes)?;
    let field_type = FieldType::from_byte(buf[11])?;
    let field_length = buf[16];
    Ok(FieldInfo {
        name,
        field_type,
        field_length,
    })
}

fn read_field_value(
    f: &FieldInfo,
    bytes: &[u8],
    text_mode: TextMode,
    memo: Option<&mut MemoFile>,
) -> Result<Value> {
    Ok(match f.field_type {
        FieldType::Logical => {
            let c = bytes.first().copied().unwrap_or(b' ');
            match c {
                b' ' | b'?' => Value::Logical(None),
                b'1' | b'T' | b't' | b'Y' | b'y' => Value::Logical(Some(true)),
                b'0' | b'F' | b'f' | b'N' | b'n' => Value::Logical(Some(false)),
                _ => Value::Logical(None),
            }
        }
        FieldType::Character => {
            let trimmed = trim_both(bytes);
            if trimmed.is_empty() {
                Value::Character(None)
            } else {
                Value::Character(Some(decode_text(text_mode, trimmed)?))
            }
        }
        FieldType::Numeric => {
            let trimmed = trim_both(bytes);
            if trimmed.is_empty() || trimmed.iter().all(|&c| c == b'*') {
                Value::Numeric(None)
            } else {
                let s = decode_text(text_mode, trimmed)?;
                Value::Numeric(Some(s.trim().parse::<f64>().with_context(|| {
                    format!("dBase Numeric field {s:?} isn't a valid number")
                })?))
            }
        }
        FieldType::Float => {
            let trimmed = trim_both(bytes);
            if trimmed.is_empty() || trimmed.iter().all(|&c| c == b'*') {
                Value::Float(None)
            } else {
                let s = decode_text(text_mode, trimmed)?;
                Value::Float(Some(s.trim().parse::<f32>().with_context(|| {
                    format!("dBase Float field {s:?} isn't a valid number")
                })?))
            }
        }
        FieldType::Date => {
            let trimmed = trim_both(bytes);
            if trimmed.len() < 8 {
                Value::Date(None)
            } else {
                let d = &trimmed[..8];
                if !d.iter().all(u8::is_ascii_digit) {
                    bail!(
                        "dBase Date field isn't 8 ASCII digits: {:?}",
                        String::from_utf8_lossy(d)
                    );
                }
                let year = parse_ascii_digits(&d[0..4]);
                let month = parse_ascii_digits(&d[4..6]);
                let day = parse_ascii_digits(&d[6..8]);
                validate_date(year, month, day)?;
                Value::Date(Some((year, month, day)))
            }
        }
        FieldType::Integer => {
            if bytes.len() < 4 {
                bail!("dBase Integer field is too short");
            }
            Value::Integer(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
        }
        FieldType::Double => {
            if bytes.len() < 8 {
                bail!("dBase Double field is too short");
            }
            Value::Double(f64::from_le_bytes(bytes[..8].try_into().unwrap()))
        }
        FieldType::Currency => {
            if bytes.len() < 8 {
                bail!("dBase Currency field is too short");
            }
            Value::Currency(f64::from_le_bytes(bytes[..8].try_into().unwrap()))
        }
        FieldType::DateTime => {
            if bytes.len() < 8 {
                bail!("dBase DateTime field is too short");
            }
            let jdn = i32::from_le_bytes(bytes[0..4].try_into().unwrap());
            let time_word = i32::from_le_bytes(bytes[4..8].try_into().unwrap());
            // The dBase/VFP `DateTime` on-disk representation stores a
            // Julian Day Number - a different epoch and algorithm from
            // this project's own `civil_from_days` (days since the
            // 1970-01-01 Unix epoch), but the two are
            // related by one fixed, well-known constant: JDN 2440588 is
            // 1970-01-01 itself (the same constant the `dbase` crate's
            // own `Date::to_unix_days` uses: `julian_day - 2440588`).
            // Subtracting it once lets this reuse the project's
            // already-verified civil-calendar conversion directly
            // rather than re-deriving the crate's own separate
            // Julian-day arithmetic from scratch.
            let unix_days = i64::from(jdn) - 2_440_588;
            let (y, m, d) = civil_from_days(unix_days);
            let (h, mi, s) = time_from_word(time_word)?;
            validate_date(u32::try_from(y).unwrap_or(u32::MAX), m, d)?;
            Value::DateTime((y as u32, m, d), (h, mi, s))
        }
        FieldType::Memo => {
            let memo = memo.ok_or_else(|| anyhow!("dBase memo field without a memo file"))?;
            match memo.read(memo_block_index(bytes)?)? {
                None => Value::Character(None),
                Some(data) => {
                    let text = decode_text(text_mode, &data)?;
                    let text = text.trim_end_matches(['\0', '\r', '\n']);
                    Value::Character((!text.is_empty()).then(|| text.to_string()))
                }
            }
        }
    })
}

/// Which memo-file layout a `.dbf`'s `M` fields point into. Read from
/// the header's version byte the way the `dbase` crate's own
/// `Version::supported_memo_type` does: FoxBase (0x02), FoxPro 2 with
/// memo (0xF5) and Visual FoxPro (0x30-0x32) use `.fpt`; dBase III
/// with memo (0x83) a `.dbt`; dBase IV with memo (0x8B) a `.dbt` whose
/// blocks carry a length header. Any other version with an `M` field
/// falls back on whichever sibling file exists.
#[derive(Clone, Copy, PartialEq, Eq)]
enum MemoKind {
    Dbase3,
    Dbase4,
    Fox,
}

/// Cap on one memo value, so a corrupt length or a missing terminator
/// can't make a single read allocate without bound.
const MAX_MEMO_BYTES: usize = 64 * 1024 * 1024;

pub(super) struct MemoFile {
    kind: MemoKind,
    file: File,
    block_size: u64,
}

impl MemoFile {
    /// Finds the memo file next to `dbf_path` (same stem, `.dbt` or
    /// `.fpt` in either case) and reads its header.
    fn open(dbf_path: &Path, version: u8) -> Result<Self> {
        let kind_from_version = match version {
            0x02 | 0xF5 | 0x30..=0x32 | 0xFB => Some(MemoKind::Fox),
            0x83 => Some(MemoKind::Dbase3),
            0x8B | 0xCB => Some(MemoKind::Dbase4),
            _ => None,
        };
        let find = |exts: &[&str]| {
            exts.iter()
                .map(|e| dbf_path.with_extension(e))
                .inspect(|p| crate::note_side_file(p))
                .find(|p| p.is_file())
        };
        let (kind, memo_path) = match kind_from_version {
            Some(MemoKind::Fox) => (MemoKind::Fox, find(&["fpt", "FPT"])),
            Some(k) => (k, find(&["dbt", "DBT"])),
            None => match find(&["fpt", "FPT"]) {
                Some(p) => (MemoKind::Fox, Some(p)),
                None => (MemoKind::Dbase3, find(&["dbt", "DBT"])),
            },
        };
        let memo_path = memo_path.ok_or_else(|| {
            let ext = if kind == MemoKind::Fox { "fpt" } else { "dbt" };
            anyhow!(
                "{dbf_path:?} has memo fields but its memo file ({:?}) isn't there",
                dbf_path.with_extension(ext)
            )
        })?;
        let mut file = File::open(&memo_path)
            .with_context(|| format!("failed to open memo file {memo_path:?}"))?;
        let mut head = [0u8; 32];
        let n = read_up_to(&mut file, &mut head)
            .with_context(|| format!("failed reading memo file {memo_path:?}"))?;
        if n < 8 {
            bail!("memo file {memo_path:?} is too short for a header");
        }
        let block_size = match kind {
            // FoxPro: big-endian block size at offset 6.
            MemoKind::Fox => u64::from(u16::from_be_bytes([head[6], head[7]])),
            // dBase III blocks are always 512 bytes.
            MemoKind::Dbase3 => 512,
            // dBase IV: block length at offset 20, per the dBase IV
            // file layout; the `dbase` crate reads offset 4 instead,
            // so either is accepted, falling back to 512.
            MemoKind::Dbase4 => {
                let at20 = if n >= 22 {
                    u16::from_le_bytes([head[20], head[21]])
                } else {
                    0
                };
                let at4 = u16::from_le_bytes([head[4], head[5]]);
                u64::from(if at20 != 0 {
                    at20
                } else if at4 != 0 {
                    at4
                } else {
                    512
                })
            }
        };
        if block_size == 0 {
            bail!("memo file {memo_path:?} declares a zero block size");
        }
        Ok(MemoFile {
            kind,
            file,
            block_size,
        })
    }

    /// The raw bytes of the memo starting at block `index`, or `None`
    /// when the index is 0 (no memo).
    fn read(&mut self, index: u32) -> Result<Option<Vec<u8>>> {
        if index == 0 {
            return Ok(None);
        }
        let offset = u64::from(index) * self.block_size;
        self.file
            .seek(SeekFrom::Start(offset))
            .context("failed seeking in memo file")?;
        match self.kind {
            MemoKind::Fox => {
                let mut head = [0u8; 8];
                self.file
                    .read_exact(&mut head)
                    .context("memo block header runs past the end of the memo file")?;
                let len = u32::from_be_bytes([head[4], head[5], head[6], head[7]]) as usize;
                if len > MAX_MEMO_BYTES {
                    bail!("memo block declares {len} bytes, past the {MAX_MEMO_BYTES}-byte cap");
                }
                let mut data = vec![0u8; len];
                self.file
                    .read_exact(&mut data)
                    .context("memo data runs past the end of the memo file")?;
                Ok(Some(data))
            }
            MemoKind::Dbase4 => {
                let mut head = [0u8; 8];
                self.file
                    .read_exact(&mut head)
                    .context("memo block header runs past the end of the memo file")?;
                // The length counts the 8-byte block header itself.
                let len = u32::from_le_bytes([head[4], head[5], head[6], head[7]]) as usize;
                let len = len.saturating_sub(8);
                if len > MAX_MEMO_BYTES {
                    bail!("memo block declares {len} bytes, past the {MAX_MEMO_BYTES}-byte cap");
                }
                let mut data = vec![0u8; len];
                let got = read_up_to(&mut self.file, &mut data)?;
                data.truncate(got);
                if let Some(end) = data.iter().position(|&b| b == 0x1A || b == 0x1F) {
                    data.truncate(end);
                }
                Ok(Some(data))
            }
            MemoKind::Dbase3 => {
                // Text runs block after block until a 0x1A terminator
                // (or end of file) - not just one block, which is where
                // the `dbase` crate stops, truncating a longer memo.
                let mut data = Vec::new();
                let mut block = vec![0u8; self.block_size as usize];
                loop {
                    let got = read_up_to(&mut self.file, &mut block)?;
                    if let Some(end) = block[..got].iter().position(|&b| b == 0x1A) {
                        data.extend_from_slice(&block[..end]);
                        break;
                    }
                    data.extend_from_slice(&block[..got]);
                    if got < block.len() {
                        break;
                    }
                    if data.len() > MAX_MEMO_BYTES {
                        bail!(
                            "memo value runs past the {MAX_MEMO_BYTES}-byte cap without a terminator"
                        );
                    }
                }
                Ok(Some(data))
            }
        }
    }
}

/// Reads until `buf` is full or the reader is exhausted.
fn read_up_to<R: Read>(r: &mut R, buf: &mut [u8]) -> Result<usize> {
    let mut n = 0;
    while n < buf.len() {
        match r.read(&mut buf[n..]) {
            Ok(0) => break,
            Ok(k) => n += k,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
            Err(e) => return Err(e.into()),
        }
    }
    Ok(n)
}

/// A memo field's block number: ten ASCII digits in dBase III/FoxPro,
/// or a 4-byte little-endian integer in Visual FoxPro (field length 4).
fn memo_block_index(bytes: &[u8]) -> Result<u32> {
    if bytes.len() == 4 {
        return Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]));
    }
    let t = trim_both(bytes);
    if t.is_empty() {
        return Ok(0);
    }
    if !t.iter().all(u8::is_ascii_digit) {
        bail!(
            "dBase memo field holds {:?}, not a block number",
            String::from_utf8_lossy(t)
        );
    }
    std::str::from_utf8(t)
        .unwrap()
        .parse()
        .context("dBase memo block number is out of range")
}

/// `(reader, header, text_mode, fields, record_data_len)` - named
/// here purely to keep `open_dbase_for_records`'s signature readable
/// (`clippy::type_complexity`).
type DbaseRecordSource = (
    BufReader<File>,
    Header,
    TextMode,
    Vec<FieldInfo>,
    usize,
    Option<MemoFile>,
);

/// Opens `path`, reads its header and field-descriptor table, and
/// seeks the returned reader to the first record - every step
/// `columns_from_dbase` and the `--sql-mode inline` second pass
/// (`stream_dbase_rows_for_sql`) both need identically before either
/// one starts its own per-record loop. Factored out so those two
/// loops can't drift apart on the header/field-table logic itself
/// (the Visual FoxPro backlink adjustment, the memo-field rejection,
/// the field-table-terminator-then-seek dance, the record-size
/// recomputation from the field table rather than the header's own
/// declared size) while still reading their own record bytes
/// independently below.
fn open_dbase_for_records(path: &Path) -> Result<DbaseRecordSource> {
    let file = File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let mut r = BufReader::new(file);

    let header = read_header(&mut r).with_context(|| format!("failed reading {path:?}"))?;
    let text_mode = resolve_text_mode(header.code_page_mark)?;

    // Visual FoxPro stores a 263-byte "backlink" (the path to the
    // database container) right before the field descriptor table -
    // verified against `open_dbase`'s own `BACKLINK_SIZE` handling.
    const BACKLINK_SIZE: u16 = 263;
    let adjusted_offset = if header.is_visual_foxpro {
        header
            .offset_to_first_record
            .checked_sub(BACKLINK_SIZE)
            .ok_or_else(|| anyhow!("dBase file is invalid (BACKLINK_SIZE too big)"))?
    } else {
        header.offset_to_first_record
    };

    let num_fields = usize::from(adjusted_offset)
        .checked_sub(32 + 1)
        .map(|v| v / 32)
        .ok_or_else(|| {
            anyhow!("dBase file's offset to first record is before the end of its header")
        })?;

    // Descriptors end at the 0x0D terminator. The count derived from
    // the header offset is only an upper bound: FoxPro 2 files (and
    // other writers) also put a 263-byte backlink after the
    // terminator without being Visual FoxPro, which the arithmetic
    // alone would misread as eight more descriptors.
    let mut fields = Vec::with_capacity(num_fields);
    for _ in 0..num_fields {
        use std::io::BufRead;
        if r.fill_buf()?.first() == Some(&0x0D) {
            break;
        }
        fields.push(read_field_info(&mut r, text_mode)?);
    }
    let memo = if fields.iter().any(|f| f.field_type == FieldType::Memo) {
        Some(MemoFile::open(path, header.version)?)
    } else {
        None
    };

    // The field-table terminator byte is read but - matching the
    // `dbase` crate's own explicit choice - never checked against its
    // conventional value (0x0D). The explicit seek right after is what
    // actually establishes the first record's position, the same
    // defensive choice `open_dbase` makes rather than trusting the
    // stream position to already be correct.
    let mut terminator = [0u8; 1];
    r.read_exact(&mut terminator)
        .context("failed reading dBase field-table terminator")?;
    r.seek(SeekFrom::Start(u64::from(header.offset_to_first_record)))
        .context("failed seeking to the first dBase record")?;

    // The record's actual on-disk size is recomputed from the field
    // table's own lengths, not trusted from the header's own
    // (sometimes inconsistent) declared record size - matching
    // `open_dbase`'s own `record_size` recomputation exactly.
    let record_data_len: usize = fields.iter().map(|f| f.field_length as usize).sum();

    Ok((r, header, text_mode, fields, record_data_len, memo))
}

pub(crate) fn columns_from_dbase(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    let (mut r, header, text_mode, fields, record_data_len, mut memo) =
        open_dbase_for_records(path)?;

    // One `Vec<Option<String>>` accumulator per field, filled
    // positionally as each record is decoded - not one `HashMap<String,
    // Value>` per row keyed by field name. The HashMap shape used to
    // clone every field's name once per row just to build the map key
    // (`f.name.clone()`), then re-hash that same name once per row per
    // *column* in the profiling pass below (`records.iter().filter_map(
    // |r| r.get(&f.name)...)`) - genuinely O(rows * columns) string
    // clones and hash lookups for information the field table already
    // gives for free, since `fields` is a fixed-order list decided once
    // up front. This is the exact same class of fix already applied to
    // Parquet's own `profile_parquet_file` and JSON's
    // `bucket_object_fields` (see docs/history's Performance section) -
    // positional indexing instead of a per-row name lookup.
    // One `ColumnAccumulatorState` per field (the same shared,
    // bounded-footprint accumulator CSV/fixed-width already use - see
    // its own doc comment) instead of a `Vec<Option<String>>` held for
    // every record, bypassing `ColumnInput`/`profile_column` entirely -
    // the Tier 2 win docs/history's "Streaming reads / memory footprint"
    // section describes.
    let n_fields = fields.len();
    let mut col_states: Vec<ColumnAccumulatorState> = (0..n_fields)
        .map(|_| ColumnAccumulatorState::new())
        .collect();
    let mut deletion_flag = [0u8; 1];
    let mut record_buf = vec![0u8; record_data_len];
    let mut total = 0usize;
    let mut kept = 0usize;
    for _ in 0..header.num_records {
        r.read_exact(&mut deletion_flag)
            .context("failed reading a dBase record's deletion flag")?;
        if deletion_flag[0] == 0x2A {
            r.seek(SeekFrom::Current(record_data_len as i64))
                .context("failed skipping a deleted dBase record")?;
            continue;
        }
        r.read_exact(&mut record_buf)
            .context("failed reading a dBase record")?;

        // Every non-deleted record is still read and decoded
        // regardless of `nrows` (so a malformed record past the
        // cutoff still surfaces as an error, matching this reader's
        // established behavior) - only whether it's *accumulated*
        // is bounded, the same "decode always, keep conditionally"
        // split that lets `nrows` cap memory without changing which
        // records get a chance to error.
        let keep_this_row = match nrows {
            Some(n) => kept < n,
            None => true,
        };
        let mut pos = 0usize;
        for (col_idx, f) in fields.iter().enumerate() {
            let field_bytes = &record_buf[pos..pos + f.field_length as usize];
            pos += f.field_length as usize;
            let value = read_field_value(f, field_bytes, text_mode, memo.as_mut())?;
            if keep_this_row && let Some(s) = value_to_string(&value) {
                col_states[col_idx].push(s, n_samples);
            }
        }
        total += 1;
        if keep_this_row {
            kept += 1;
        }
    }
    if let Some(n) = nrows {
        total = total.min(n);
    }

    let columns = fields
        .into_iter()
        .zip(col_states)
        .map(|(f, state)| {
            let current_type = field_type_label(f.field_type).to_string();
            state.into_profile_with_declared_type(f.name, total, current_type)
        })
        .collect();
    Ok(columns)
}

/// The dBase row-source for `render_sql_inline_flat`'s `--sql-mode
/// inline` second pass, sharing `open_dbase_for_records` with
/// `columns_from_dbase` above. Deliberately mirrors that function's
/// own "decode every non-deleted record regardless of `nrows`" choice
/// rather than stopping early once `sink` has emitted enough rows - a
/// malformed record past the cutoff should surface the identical
/// error on both passes over the same file, not error in Pass 1 but
/// silently succeed in Pass 2 just because this pass stopped reading
/// sooner. `sink.accept` is simply called for every decoded record;
/// `InlineRowSink`'s own `nrows`-vs-`emitted` check already caps what
/// actually gets emitted as literal SQL, the identical "decode
/// always, keep conditionally" split `columns_from_dbase` already
/// uses for its own accumulators, just realized on the SQL side
/// instead. dBase has no header row and no `--skip-rows` concept, so
/// `sink.has_header` must already be `false` (set by `render_sql_
/// inline_flat`'s own construction site) or the very first record
/// would be silently misread as a header line.
pub(crate) fn stream_dbase_rows_for_sql(path: &Path, sink: &mut InlineRowSink<'_>) -> Result<()> {
    let (mut r, header, text_mode, fields, record_data_len, mut memo) =
        open_dbase_for_records(path)?;

    let mut deletion_flag = [0u8; 1];
    let mut record_buf = vec![0u8; record_data_len];
    for _ in 0..header.num_records {
        r.read_exact(&mut deletion_flag)
            .context("failed reading a dBase record's deletion flag")?;
        if deletion_flag[0] == 0x2A {
            r.seek(SeekFrom::Current(record_data_len as i64))
                .context("failed skipping a deleted dBase record")?;
            continue;
        }
        r.read_exact(&mut record_buf)
            .context("failed reading a dBase record")?;

        let mut pos = 0usize;
        let mut row: Vec<Option<String>> = Vec::with_capacity(fields.len());
        for f in &fields {
            let field_bytes = &record_buf[pos..pos + f.field_length as usize];
            pos += f.field_length as usize;
            let value = read_field_value(f, field_bytes, text_mode, memo.as_mut())?;
            row.push(value_to_string(&value));
        }
        sink.accept(row)?;
    }
    Ok(())
}
