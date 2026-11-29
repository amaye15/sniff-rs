
use super::*;

/// A reader that hands out at most `step` bytes per call, so every
/// code unit - and every surrogate pair - straddles a read boundary
/// somewhere across the sweep.
struct Dribble<'a>(&'a [u8], usize);
impl std::io::Read for Dribble<'_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        let n = self.1.min(buf.len()).min(self.0.len());
        buf[..n].copy_from_slice(&self.0[..n]);
        self.0 = &self.0[n..];
        Ok(n)
    }
}

#[test]
fn utf16_transcoding_is_independent_of_read_boundaries() {
    let text = "a😀é𝄞z漢";
    for big in [false, true] {
        let bytes: Vec<u8> = text
            .encode_utf16()
            .flat_map(|u| {
                if big {
                    u.to_be_bytes()
                } else {
                    u.to_le_bytes()
                }
            })
            .collect();
        for step in 1..=9 {
            let mut out = Vec::new();
            transcode_wide_to_utf8(Dribble(&bytes, step), &mut out, 2, big, Path::new("t"))
                .unwrap();
            assert_eq!(
                String::from_utf8(out).unwrap(),
                text,
                "step {step} big {big}"
            );
        }
    }
}

#[test]
fn utf32_transcoding_is_independent_of_read_boundaries() {
    let text = "a😀é漢";
    let bytes: Vec<u8> = text
        .chars()
        .flat_map(|c| (c as u32).to_le_bytes())
        .collect();
    for step in 1..=9 {
        let mut out = Vec::new();
        transcode_wide_to_utf8(Dribble(&bytes, step), &mut out, 4, false, Path::new("t")).unwrap();
        assert_eq!(String::from_utf8(out).unwrap(), text, "step {step}");
    }
}

#[test]
fn malformed_wide_text_degrades_to_replacement_chars_or_errors() {
    // A lone surrogate becomes U+FFFD; a file cut mid-unit is an error.
    let mut out = Vec::new();
    let lone = [0x00, 0xD8, b'a', 0x00];
    transcode_wide_to_utf8(&lone[..], &mut out, 2, false, Path::new("t")).unwrap();
    assert_eq!(String::from_utf8(out).unwrap(), "\u{FFFD}a");
    let mut out = Vec::new();
    assert!(
        transcode_wide_to_utf8(&[b'a', 0, b'b'][..], &mut out, 2, false, Path::new("t")).is_err()
    );
    let mut out = Vec::new();
    // A high surrogate that ends the file has no partner.
    transcode_wide_to_utf8(&[0x00, 0xD8][..], &mut out, 2, false, Path::new("t")).unwrap();
    assert_eq!(String::from_utf8(out).unwrap(), "\u{FFFD}");
}

#[test]
fn encoding_names_resolve() {
    for ok in [
        "utf-8",
        "UTF8",
        "utf-16",
        "utf-16le",
        "UTF-16BE",
        "utf-32le",
        "latin1",
        "iso-8859-1",
        "windows-1252",
        "cp1252",
        "cp437",
        "ibm437",
        "cp866",
        "koi8-r",
        "macintosh",
        "iso-8859-15",
        "windows-1251",
    ] {
        assert!(parse_text_encoding(ok).is_ok(), "{ok}");
    }
    for east_asian in [
        "shift_jis",
        "Shift-JIS",
        "cp932",
        "euc-jp",
        "iso-2022-jp",
        "euc-kr",
        "cp949",
        "gbk",
        "gb2312",
        "gb18030",
        "big5",
    ] {
        assert!(parse_text_encoding(east_asian).is_ok(), "{east_asian}");
    }
    // No WHATWG decoder (or no table) for these.
    for bad in ["iso-2022-kr", "euc-tw", "nonsense", ""] {
        assert!(parse_text_encoding(bad).is_err(), "{bad}");
    }
}

#[test]
fn bom_detection_prefers_utf32_over_utf16_le() {
    assert!(bom_of(&[0xFF, 0xFE, 0, 0]) == Bom::Utf32Le);
    assert!(bom_of(&[0xFF, 0xFE, b'a', 0]) == Bom::Utf16Le);
    assert!(bom_of(&[0xEF, 0xBB, 0xBF, b'x']) == Bom::Utf8);
    assert!(bom_of(b"plain") == Bom::None);
}
