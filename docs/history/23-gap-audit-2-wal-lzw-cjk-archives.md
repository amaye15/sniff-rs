## Gap audit 2: write-ahead logs, LZW, durations, directories, East Asian encodings, archives

A second "find solutions for the remaining gaps" pass over the known
limitations, fixing every one that has a real oracle to verify against.
Each is also a line in `CHANGELOG.md`'s `[Unreleased]`.

- **SQLite write-ahead logs are read.** A database with an uncheckpointed
  `-wal` sibling used to be refused. `DbFile` pairs the main file with an
  optional `WalOverlay`: the WAL's 32-byte header (magic `0x377f0682`/
  `0x377f0683`, page size, salts) and each 24-byte frame header are
  validated, the cumulative checksum chain (little- or big-endian word
  order per the magic) is verified, a frame counts only when its salts
  match the header's, and only frames up to the last *commit* frame (a
  nonzero database-size field) apply - so a torn or corrupt tail, or a
  transaction that was rolled back after spilling, is ignored exactly as
  SQLite ignores it. `read_page` prefers the newest frame for a page and
  falls back to the main file; a zero-byte `.db` with only a log reads
  too. Verified against a live WAL database written by SQLite with
  checkpointing disabled (`edge_sqlite_wal_pending`, `_logonly`), against
  Python's `sqlite3` reading the same pair, and with truncated/corrupted
  log tails.
- **PDF `LZWDecode`.** MSB-first variable-width codes (9-12 bits), clear
  256 / end 257, the `/EarlyChange` switch (default 1, `0` supported), a
  4096-entry cap, then the same `/Predictor` post-processing Flate uses.
  A stream cut short salvages its valid prefix, like Flate. Checked
  against the spec's own worked example and against qpdf (via pikepdf)
  decoding the committed fixtures to identical bytes for both settings.
  A pitfall worth recording: `pikepdf.Pdf.save()` *re-encodes* LZW streams
  to Flate by default, so the first fixtures silently weren't LZW at all
  and the integration test passed against the old binary too; they were
  rebuilt with `stream_decode_level=none, compress_streams=False`, and the
  check that a baseline binary *refuses* the fixture is what caught it.
- **Avro `duration`** (fixed(12): months, days, milliseconds as three
  little-endian u32) renders as an ISO 8601 duration (`P1M2DT3.5S`,
  `P0D`, `P14M`), not a debug-formatted struct.
- **YAML: an anchor alone on its line** (`&root` then a block mapping or
  sequence) names the block below it, at the same or a deeper indent,
  instead of producing zero columns. Checked against PyYAML. Still not
  supported: explicit `? key` complex keys.
- **`sniff-rs diff` accepts directories.** `profile_directory_as_diff_columns`
  profiles every recognized file with bare-CLI defaults and names tables
  `<path qualifier>__<table>` through `combine_qualifier_from_path`/
  `CombinedTableNamer`, so a live folder diffs cleanly against a saved
  `--combine --output-format json` dictionary of an earlier snapshot. An
  unreadable recognized file is an error naming it (a silently missing
  table would read as a dropped one); a directory with nothing
  recognizable is an error, not an empty diff.
- **East Asian encodings (`--features cjk`, in `full`).** Shift_JIS,
  EUC-JP, ISO-2022-JP, EUC-KR (= WHATWG's, a CP949 superset), GBK/GB18030
  (one decoder, as in the standard) and Big5 (with HKSCS). `cjk_support`
  implements the WHATWG decoders' state machines directly (including the
  "restore the byte" rule, GB18030's four-byte ranges and ISO-2022-JP's
  escape states); the index tables are `src/cjk/*.bin`, ~225 KB, generated
  by `tools/gen_cjk_tables` (not part of the build - run `cargo run
  --release -- ../../src/cjk` there) by decoding every legal byte sequence
  with `encoding_rs`. Table format: little-endian u16 per (lead, trail)
  cell, `0` = no character, `0xFFFF` = look in the sorted 12-byte extras
  that follow (code points above U+FFFE and Big5's two-character
  sequences). Verified against `encoding_rs` (a dev-dependency) by
  exhaustion - every one-, two-, framed two-, and EUC-JP three-byte
  sequence, all 1.59 million GB18030 four-byte sequences - plus random
  byte streams (biased to lead/trail ranges and ESC sequences) fed in
  random chunk sizes, and a structured ISO-2022-JP generator that asserts
  it really reaches kanji and every error path (random bytes almost never
  form an escape sequence, so unguided fuzzing would pass vacuously).
  A deliberately broken rule fails the suite. Wired into `--encoding`
  (streamed, 64 KiB at a time, state carried across chunks), dBase marks
  `0x13/0x7B` (932), `0x4D/0x7A` (936), `0x4E/0x79` (949), `0x4F/0x78`
  (950), SAS7BDAT's EUC-JP/EUC-KR/CP949/CP950/BIG-5/GB18030/WINDOWS-936/
  CP932 names, MBOX/RFC 2047 charsets (including the usual `gb2312`,
  `iso-2022-jp`, `shift_jis`, `euc-kr`, `big5`), and BIFF3-5's CODEPAGE
  932/936/949/950. Fixtures were written with Python's own codecs
  (`edge_encoding_{shift_jis,euc_jp,euc_kr,gbk,gb18030,big5}.csv`,
  `edge_dbase_cp{932,936,949,950}.dbf` via the `dbf` package,
  `edge_mbox_cjk_charsets.mbox` from `email`, with Python's non-standard
  charset aliases `eucgb2312_cn`/`big5_tw` rewritten to what real mail
  writes) and every expected string round-trips there first. Without the
  feature each name is an error that says to rebuild with `--features cjk`.
- **A zip or tar archive of several files is a dataset.** `sniff-rs
  bundle.zip` (also `.tar`, `.tar.gz`, an extensionless tar.gz or tar.xz,
  and piped tar streams) extracts every regular file into a scratch
  directory named for the archive (`TempDir`, removed on drop) and runs
  `run_directory_combined` on it - one dictionary, tables named
  `<path>__<table>`, written next to the archive unless an output path or
  `--output-dir` says otherwise (and `--load-into` still loads one shared
  database). `safe_member_path` skips any member whose name would escape
  the directory (`..`, absolute, a drive letter, a backslash) and
  `__MACOSX`-style junk; more than 100,000 members is refused. An empty
  archive is still refused, and a directory walk still skips a multi-file
  archive. Disclosed: a piped zip needs `--format`-free sniffing it can't
  have (zip has no magic of its own), so stdin zip isn't recognized; and
  the progress lines name the scratch paths.

Checked by a fixture x output-mode matrix (every fixture in
`tests/fixtures` through md, json, json-schema, sql inline and staging)
against a build of `main`: the only differences are the intended ones -
new fixtures, the encoding hint text in "invalid UTF-8" errors, and the
files whose behaviour these changes deliberately alter.
