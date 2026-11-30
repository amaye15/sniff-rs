use super::CjkEncoding;

static SJIS: &[u8] = include_bytes!("cjk/sjis.bin");
static EUCJP_0208: &[u8] = include_bytes!("cjk/eucjp0208.bin");
static EUCJP_0212: &[u8] = include_bytes!("cjk/eucjp0212.bin");
static EUCKR: &[u8] = include_bytes!("cjk/euckr.bin");
static GBK: &[u8] = include_bytes!("cjk/gbk.bin");
static BIG5: &[u8] = include_bytes!("cjk/big5.bin");
static GB18030_RUNS: &[u8] = include_bytes!("cjk/gb18030_runs.bin");

// Entry counts of the two-byte tables (rows x columns); the bytes after
// them are the "extras" - code points above U+FFFE and the two-character
// Big5 sequences, which don't fit a u16 entry.
const SJIS_ENTRIES: usize = 60 * 189;
const JIS_ENTRIES: usize = 94 * 94;
const EUCKR_ENTRIES: usize = 126 * 190;
const GBK_ENTRIES: usize = 126 * 191;
const BIG5_ENTRIES: usize = 126 * 191;

/// The characters (one or two code points) a table gives for an entry.
fn lookup(table: &'static [u8], entries: usize, idx: usize) -> Option<(u32, u32)> {
    let v = u16::from_le_bytes([table[idx * 2], table[idx * 2 + 1]]);
    match v {
        0 => None,
        0xFFFF => {
            let extras = &table[entries * 2..];
            let n = extras.len() / 12;
            let (mut lo, mut hi) = (0usize, n);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let rec = &extras[mid * 12..mid * 12 + 12];
                let at = u32::from_le_bytes([rec[0], rec[1], rec[2], rec[3]]) as usize;
                if at == idx {
                    let a = u32::from_le_bytes([rec[4], rec[5], rec[6], rec[7]]);
                    let b = u32::from_le_bytes([rec[8], rec[9], rec[10], rec[11]]);
                    return Some((a, b));
                }
                if at < idx {
                    lo = mid + 1;
                } else {
                    hi = mid;
                }
            }
            None
        }
        cp => Some((u32::from(cp), 0)),
    }
}

/// GB18030's four-byte sequences: the code point for a pointer, from
/// the table of runs (consecutive pointers with consecutive code points).
fn gb18030_four_byte(pointer: u32) -> Option<u32> {
    let n = GB18030_RUNS.len() / 12;
    let field = |i: usize, k: usize| {
        let o = i * 12 + k * 4;
        u32::from_le_bytes([
            GB18030_RUNS[o],
            GB18030_RUNS[o + 1],
            GB18030_RUNS[o + 2],
            GB18030_RUNS[o + 3],
        ])
    };
    // The last run starting at or before `pointer`.
    let (mut lo, mut hi) = (0usize, n);
    while lo < hi {
        let mid = (lo + hi) / 2;
        if field(mid, 0) <= pointer {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let run = lo.checked_sub(1)?;
    let offset = pointer - field(run, 0);
    (offset < field(run, 2)).then(|| field(run, 1) + offset)
}

fn push_cp(out: &mut String, cp: u32) {
    out.push(char::from_u32(cp).unwrap_or('\u{FFFD}'));
}

fn push_pair(out: &mut String, (a, b): (u32, u32)) {
    push_cp(out, a);
    if b != 0 {
        push_cp(out, b);
    }
}

/// A streaming decoder: feed it bytes in any chunking, then `finish`.
/// Anything the standard calls an error becomes one U+FFFD, and a byte
/// the standard says to "restore" is read again afterwards.
pub(crate) struct Decoder {
    enc: CjkEncoding,
    /// A pending lead byte (GB18030's `first`).
    lead: u8,
    second: u8,
    third: u8,
    /// EUC-JP: the pending sequence began with 0x8F (JIS X 0212).
    jis0212: bool,
    /// ISO-2022-JP: the current state, the state escape sequences
    /// return to after an error, and whether the last token was an
    /// escape sequence (two in a row make the second an error).
    iso_state: u8,
    iso_output_state: u8,
    iso_escaped: bool,
}

const ISO_ASCII: u8 = 0;
const ISO_ROMAN: u8 = 1;
const ISO_KATAKANA: u8 = 2;
const ISO_LEAD: u8 = 3;
const ISO_TRAIL: u8 = 4;
const ISO_ESC_START: u8 = 5;
const ISO_ESC: u8 = 6;

/// Bytes to read again before the next input byte.
type Restore = ([u8; 3], usize);
const NONE: Restore = ([0; 3], 0);

fn one(b: u8) -> Restore {
    ([b, 0, 0], 1)
}

impl Decoder {
    pub(crate) fn new(enc: CjkEncoding) -> Self {
        Decoder {
            enc,
            lead: 0,
            second: 0,
            third: 0,
            jis0212: false,
            iso_state: ISO_ASCII,
            iso_output_state: ISO_ASCII,
            iso_escaped: false,
        }
    }

    pub(crate) fn push(&mut self, bytes: &[u8], out: &mut String) {
        for &b in bytes {
            self.feed(b, out);
        }
    }

    /// Ends the stream: a half-finished sequence is one error.
    pub(crate) fn finish(&mut self, out: &mut String) {
        if self.enc == CjkEncoding::Iso2022Jp {
            match self.iso_state {
                ISO_TRAIL => out.push('\u{FFFD}'),
                ISO_ESC_START => out.push('\u{FFFD}'),
                ISO_ESC => {
                    // The half-read escape sequence is an error, and its
                    // first byte is then read again in the output state.
                    out.push('\u{FFFD}');
                    let lead = self.lead;
                    self.lead = 0;
                    self.iso_state = self.iso_output_state;
                    self.feed(lead, out);
                    self.finish(out);
                }
                _ => {}
            }
            self.iso_state = ISO_ASCII;
            self.iso_output_state = ISO_ASCII;
            self.iso_escaped = false;
            self.lead = 0;
            return;
        }
        if self.lead != 0 || self.second != 0 || self.third != 0 {
            out.push('\u{FFFD}');
        }
        self.lead = 0;
        self.second = 0;
        self.third = 0;
        self.jis0212 = false;
    }

    fn feed(&mut self, b: u8, out: &mut String) {
        let (bytes, n) = match self.enc {
            CjkEncoding::ShiftJis => self.shift_jis(b, out),
            CjkEncoding::EucJp => self.euc_jp(b, out),
            CjkEncoding::EucKr => self.euc_kr(b, out),
            CjkEncoding::Gb18030 => self.gb18030(b, out),
            CjkEncoding::Big5 => self.big5(b, out),
            CjkEncoding::Iso2022Jp => self.iso_2022_jp(b, out),
        };
        for &again in &bytes[..n] {
            self.feed(again, out);
        }
    }

    fn shift_jis(&mut self, b: u8, out: &mut String) -> Restore {
        if self.lead != 0 {
            let lead = self.lead;
            self.lead = 0;
            if matches!(b, 0x40..=0xFC) {
                let row = if lead <= 0x9F {
                    lead - 0x81
                } else {
                    lead - 0xC1
                } as usize;
                if let Some(pair) = lookup(SJIS, SJIS_ENTRIES, row * 189 + (b - 0x40) as usize) {
                    push_pair(out, pair);
                    return NONE;
                }
            }
            out.push('\u{FFFD}');
            return if b < 0x80 { one(b) } else { NONE };
        }
        match b {
            0x00..=0x80 => out.push(b as char),
            0xA1..=0xDF => push_cp(out, 0xFF61 + u32::from(b) - 0xA1),
            0x81..=0x9F | 0xE0..=0xFC => self.lead = b,
            _ => out.push('\u{FFFD}'),
        }
        NONE
    }

    fn euc_jp(&mut self, b: u8, out: &mut String) -> Restore {
        if self.lead == 0x8E && matches!(b, 0xA1..=0xDF) {
            self.lead = 0;
            push_cp(out, 0xFF61 + u32::from(b) - 0xA1);
            return NONE;
        }
        if self.lead == 0x8F && matches!(b, 0xA1..=0xFE) {
            self.jis0212 = true;
            self.lead = b;
            return NONE;
        }
        if self.lead != 0 {
            let lead = self.lead;
            self.lead = 0;
            let jis0212 = std::mem::take(&mut self.jis0212);
            if matches!(lead, 0xA1..=0xFE) && matches!(b, 0xA1..=0xFE) {
                let idx = (lead - 0xA1) as usize * 94 + (b - 0xA1) as usize;
                let table = if jis0212 { EUCJP_0212 } else { EUCJP_0208 };
                if let Some(pair) = lookup(table, JIS_ENTRIES, idx) {
                    push_pair(out, pair);
                    return NONE;
                }
            }
            out.push('\u{FFFD}');
            return if b < 0x80 { one(b) } else { NONE };
        }
        match b {
            0x00..=0x7F => out.push(b as char),
            0x8E | 0x8F | 0xA1..=0xFE => self.lead = b,
            _ => out.push('\u{FFFD}'),
        }
        NONE
    }

    fn euc_kr(&mut self, b: u8, out: &mut String) -> Restore {
        if self.lead != 0 {
            let lead = self.lead;
            self.lead = 0;
            if matches!(b, 0x41..=0xFE) {
                let idx = (lead - 0x81) as usize * 190 + (b - 0x41) as usize;
                if let Some(pair) = lookup(EUCKR, EUCKR_ENTRIES, idx) {
                    push_pair(out, pair);
                    return NONE;
                }
            }
            out.push('\u{FFFD}');
            return if b < 0x80 { one(b) } else { NONE };
        }
        match b {
            0x00..=0x7F => out.push(b as char),
            0x81..=0xFE => self.lead = b,
            _ => out.push('\u{FFFD}'),
        }
        NONE
    }

    fn big5(&mut self, b: u8, out: &mut String) -> Restore {
        if self.lead != 0 {
            let lead = self.lead;
            self.lead = 0;
            if matches!(b, 0x40..=0x7E | 0xA1..=0xFE) {
                let idx = (lead - 0x81) as usize * 191 + (b - 0x40) as usize;
                if let Some(pair) = lookup(BIG5, BIG5_ENTRIES, idx) {
                    push_pair(out, pair);
                    return NONE;
                }
            }
            out.push('\u{FFFD}');
            return if b < 0x80 { one(b) } else { NONE };
        }
        match b {
            0x00..=0x7F => out.push(b as char),
            0x81..=0xFE => self.lead = b,
            _ => out.push('\u{FFFD}'),
        }
        NONE
    }

    fn iso_2022_jp(&mut self, b: u8, out: &mut String) -> Restore {
        // `Some(Restore)` ends the byte; the escape states fall through
        // to the shared error path below.
        match self.iso_state {
            ISO_ASCII | ISO_ROMAN | ISO_KATAKANA | ISO_LEAD if b == 0x1B => {
                self.iso_state = ISO_ESC_START;
                NONE
            }
            ISO_ASCII => {
                self.iso_escaped = false;
                if b <= 0x7F && b != 0x0E && b != 0x0F {
                    out.push(b as char);
                } else {
                    out.push('\u{FFFD}');
                }
                NONE
            }
            ISO_ROMAN => {
                self.iso_escaped = false;
                match b {
                    0x5C => out.push('\u{A5}'),
                    0x7E => out.push('\u{203E}'),
                    0x0E | 0x0F => out.push('\u{FFFD}'),
                    0x00..=0x7F => out.push(b as char),
                    _ => out.push('\u{FFFD}'),
                }
                NONE
            }
            ISO_KATAKANA => {
                self.iso_escaped = false;
                match b {
                    0x21..=0x5F => push_cp(out, 0xFF61 - 0x21 + u32::from(b)),
                    _ => out.push('\u{FFFD}'),
                }
                NONE
            }
            ISO_LEAD => {
                self.iso_escaped = false;
                if matches!(b, 0x21..=0x7E) {
                    self.lead = b;
                    self.iso_state = ISO_TRAIL;
                } else {
                    out.push('\u{FFFD}');
                }
                NONE
            }
            ISO_TRAIL => {
                if b == 0x1B {
                    self.iso_state = ISO_ESC_START;
                    out.push('\u{FFFD}');
                    return NONE;
                }
                let lead = self.lead;
                self.lead = 0;
                self.iso_state = ISO_LEAD;
                if matches!(b, 0x21..=0x7E) {
                    let idx = (lead - 0x21) as usize * 94 + (b - 0x21) as usize;
                    if let Some(pair) = lookup(EUCJP_0208, JIS_ENTRIES, idx) {
                        push_pair(out, pair);
                        return NONE;
                    }
                }
                out.push('\u{FFFD}');
                NONE
            }
            ISO_ESC_START => {
                if b == 0x24 || b == 0x28 {
                    self.lead = b;
                    self.iso_state = ISO_ESC;
                    return NONE;
                }
                self.iso_escaped = false;
                self.iso_state = self.iso_output_state;
                out.push('\u{FFFD}');
                one(b)
            }
            _ => {
                // ISO_ESC: the second byte of an escape sequence.
                let lead = self.lead;
                self.lead = 0;
                let new_state = match (lead, b) {
                    (0x28, 0x42) => Some(ISO_ASCII),
                    (0x28, 0x4A) => Some(ISO_ROMAN),
                    (0x28, 0x49) => Some(ISO_KATAKANA),
                    (0x24, 0x40 | 0x42) => Some(ISO_LEAD),
                    _ => None,
                };
                if let Some(state) = new_state {
                    self.iso_state = state;
                    self.iso_output_state = state;
                    let was_escaped = std::mem::replace(&mut self.iso_escaped, true);
                    if was_escaped {
                        out.push('\u{FFFD}');
                    }
                    return NONE;
                }
                self.iso_escaped = false;
                self.iso_state = self.iso_output_state;
                out.push('\u{FFFD}');
                ([lead, b, 0], 2)
            }
        }
    }

    fn gb18030(&mut self, b: u8, out: &mut String) -> Restore {
        if self.third != 0 {
            let (first, second, third) = (self.lead, self.second, self.third);
            self.lead = 0;
            self.second = 0;
            self.third = 0;
            if !matches!(b, 0x30..=0x39) {
                out.push('\u{FFFD}');
                return ([second, third, b], 3);
            }
            let pointer = ((u32::from(first) - 0x81) * 10 + (u32::from(second) - 0x30)) * 1260
                + (u32::from(third) - 0x81) * 10
                + (u32::from(b) - 0x30);
            match gb18030_four_byte(pointer) {
                Some(cp) => push_cp(out, cp),
                None => out.push('\u{FFFD}'),
            }
            return NONE;
        }
        if self.second != 0 {
            if matches!(b, 0x81..=0xFE) {
                self.third = b;
                return NONE;
            }
            let second = self.second;
            self.lead = 0;
            self.second = 0;
            out.push('\u{FFFD}');
            return ([second, b, 0], 2);
        }
        if self.lead != 0 {
            if matches!(b, 0x30..=0x39) {
                self.second = b;
                return NONE;
            }
            let lead = self.lead;
            self.lead = 0;
            if matches!(b, 0x40..=0x7E | 0x80..=0xFE) {
                let idx = (lead - 0x81) as usize * 191 + (b - 0x40) as usize;
                if let Some(pair) = lookup(GBK, GBK_ENTRIES, idx) {
                    push_pair(out, pair);
                    return NONE;
                }
            }
            out.push('\u{FFFD}');
            return if b < 0x80 { one(b) } else { NONE };
        }
        match b {
            0x00..=0x7F => out.push(b as char),
            0x80 => out.push('\u{20AC}'),
            0x81..=0xFE => self.lead = b,
            _ => out.push('\u{FFFD}'),
        }
        NONE
    }
}

/// Decodes a whole byte string.
#[cfg(any(
    test,
    feature = "dbase",
    feature = "mbox",
    feature = "sas7bdat",
    feature = "xlsx"
))]
pub(crate) fn decode(enc: CjkEncoding, bytes: &[u8]) -> String {
    let mut out = String::with_capacity(bytes.len());
    let mut d = Decoder::new(enc);
    d.push(bytes, &mut out);
    d.finish(&mut out);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rs(enc: CjkEncoding) -> &'static encoding_rs::Encoding {
        match enc {
            CjkEncoding::ShiftJis => encoding_rs::SHIFT_JIS,
            CjkEncoding::EucJp => encoding_rs::EUC_JP,
            CjkEncoding::EucKr => encoding_rs::EUC_KR,
            CjkEncoding::Gb18030 => encoding_rs::GB18030,
            CjkEncoding::Big5 => encoding_rs::BIG5,
            CjkEncoding::Iso2022Jp => encoding_rs::ISO_2022_JP,
        }
    }

    fn oracle(enc: CjkEncoding, bytes: &[u8]) -> String {
        rs(enc).decode_without_bom_handling(bytes).0.into_owned()
    }

    const ALL: [CjkEncoding; 6] = [
        CjkEncoding::ShiftJis,
        CjkEncoding::EucJp,
        CjkEncoding::EucKr,
        CjkEncoding::Gb18030,
        CjkEncoding::Big5,
        CjkEncoding::Iso2022Jp,
    ];

    #[test]
    fn table_sizes_match_their_geometry() {
        for (table, entries) in [
            (SJIS, SJIS_ENTRIES),
            (EUCJP_0208, JIS_ENTRIES),
            (EUCJP_0212, JIS_ENTRIES),
            (EUCKR, EUCKR_ENTRIES),
            (GBK, GBK_ENTRIES),
            (BIG5, BIG5_ENTRIES),
        ] {
            assert!(table.len() >= entries * 2);
            assert_eq!((table.len() - entries * 2) % 12, 0);
        }
        assert_eq!(GB18030_RUNS.len() % 12, 0);
    }

    /// Every one- and two-byte sequence (and EUC-JP's three-byte ones),
    /// alone and between ASCII, against encoding_rs.
    #[test]
    fn every_short_sequence_matches_encoding_rs() {
        for enc in ALL {
            for a in 0u16..=255 {
                let one = [a as u8];
                assert_eq!(decode(enc, &one), oracle(enc, &one), "{enc:?} {one:02x?}");
                for b in 0u16..=255 {
                    let two = [a as u8, b as u8];
                    assert_eq!(decode(enc, &two), oracle(enc, &two), "{enc:?} {two:02x?}");
                    let framed = [b'x', a as u8, b as u8, b'y'];
                    assert_eq!(
                        decode(enc, &framed),
                        oracle(enc, &framed),
                        "{enc:?} {framed:02x?}"
                    );
                }
            }
        }
        for a in 0xA1u8..=0xFE {
            for b in 0xA1u8..=0xFE {
                let three = [0x8F, a, b];
                assert_eq!(
                    decode(CjkEncoding::EucJp, &three),
                    oracle(CjkEncoding::EucJp, &three),
                    "{three:02x?}"
                );
            }
        }
    }

    /// All 1.59 million GB18030 four-byte sequences.
    #[test]
    fn every_gb18030_four_byte_sequence_matches_encoding_rs() {
        for p in 0u32..126 * 10 * 126 * 10 {
            let seq = [
                (p / 12600) as u8 + 0x81,
                ((p / 1260) % 10) as u8 + 0x30,
                ((p / 10) % 126) as u8 + 0x81,
                (p % 10) as u8 + 0x30,
            ];
            assert_eq!(
                decode(CjkEncoding::Gb18030, &seq),
                oracle(CjkEncoding::Gb18030, &seq),
                "{seq:02x?}"
            );
        }
    }

    /// Random byte streams, biased towards lead and trail bytes, fed in
    /// random chunks - a chunk boundary must never change the result.
    #[test]
    fn random_streams_match_encoding_rs_at_any_chunking() {
        let mut state = 0x2545_F491_4F6C_DD1Du64;
        let mut rand = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        for enc in ALL {
            for _ in 0..40_000 {
                let len = (rand() % 40) as usize;
                let bytes: Vec<u8> = (0..len)
                    .map(|_| match rand() % 8 {
                        0 => (rand() % 0x80) as u8,
                        1 => 0x30 + (rand() % 10) as u8,
                        2 => 0x8E + (rand() % 2) as u8,
                        3..=5 => 0x81 + (rand() % 0x7E) as u8,
                        6 => 0x40 + (rand() % 0xBF) as u8,
                        7 if rand() % 2 == 0 => {
                            [0x1B, 0x24, 0x28, 0x42, 0x4A, 0x49, 0x40][(rand() % 7) as usize]
                        }
                        _ => rand() as u8,
                    })
                    .collect();
                let expected = oracle(enc, &bytes);
                assert_eq!(decode(enc, &bytes), expected, "{enc:?} {bytes:02x?}");
                let mut d = Decoder::new(enc);
                let mut out = String::new();
                let mut at = 0;
                while at < bytes.len() {
                    let step = 1 + (rand() % 5) as usize;
                    let end = (at + step).min(bytes.len());
                    d.push(&bytes[at..end], &mut out);
                    at = end;
                }
                d.finish(&mut out);
                assert_eq!(out, expected, "{enc:?} chunked {bytes:02x?}");
            }
        }
    }

    /// ISO-2022-JP needs real escape sequences to get anywhere, which
    /// random bytes almost never form: build streams out of them.
    #[test]
    fn iso_2022_jp_structured_streams_match_encoding_rs() {
        const PIECES: [&[u8]; 14] = [
            b"\x1b(B", b"\x1b(J", b"\x1b(I", b"\x1b$@", b"\x1b$B", b"\x1b", b"\x1b$", b"\x1b(",
            b"\x1b(X", b"\x0e", b"\x0f", b"\\~", b"\n", b"\xa4",
        ];
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut rand = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let (mut kanji, mut errors) = (0, 0);
        for _ in 0..60_000 {
            let mut bytes = Vec::new();
            for _ in 0..(rand() % 12) {
                if rand() % 3 == 0 {
                    bytes.extend_from_slice(PIECES[(rand() % PIECES.len() as u64) as usize]);
                } else {
                    for _ in 0..(1 + rand() % 6) {
                        bytes.push(0x21 + (rand() % 0x5E) as u8);
                    }
                }
            }
            let expected = oracle(CjkEncoding::Iso2022Jp, &bytes);
            kanji += expected.chars().filter(|c| *c > '\u{2FFF}').count();
            errors += expected.matches('\u{FFFD}').count();
            assert_eq!(
                decode(CjkEncoding::Iso2022Jp, &bytes),
                expected,
                "{bytes:02x?}"
            );
            let mut d = Decoder::new(CjkEncoding::Iso2022Jp);
            let mut out = String::new();
            for chunk in bytes.chunks(1 + (rand() % 4) as usize) {
                d.push(chunk, &mut out);
            }
            d.finish(&mut out);
            assert_eq!(out, expected, "chunked {bytes:02x?}");
        }
        // The streams really do reach kanji and every error path.
        assert!(kanji > 10_000 && errors > 10_000, "{kanji} {errors}");
    }

    #[test]
    fn labels_resolve_to_the_standards_encodings() {
        use super::super::cjk_encoding_from_label as label;
        assert_eq!(label("shift-jis"), Some(CjkEncoding::ShiftJis));
        assert_eq!(label("cp932"), Some(CjkEncoding::ShiftJis));
        assert_eq!(label("euc-jp"), Some(CjkEncoding::EucJp));
        assert_eq!(label("cp949"), Some(CjkEncoding::EucKr));
        assert_eq!(label("gb2312"), Some(CjkEncoding::Gb18030));
        assert_eq!(label("gbk"), Some(CjkEncoding::Gb18030));
        assert_eq!(label("big5-hkscs"), Some(CjkEncoding::Big5));
        assert_eq!(label("windows-1252"), None);
    }
}
