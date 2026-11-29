## Dependency footprint

This project already declines whole formats over dependency weight (see
DuckDB/SPSS below) - the same instinct applies one level down, to
individual crates within formats that *are* supported. A handful of
dependencies were hand-rolled away entirely once actually looked at,
because what they provided was a small, bounded piece of functionality
this project could just implement directly rather than depend on:

- **`tempfile` → `TempFile`/`TempDir`.** The only thing `decompress_if_needed`
  actually needs is a real on-disk scratch file (several readers need
  genuine random file access, not a stream - Parquet, SQLite, Excel) that's
  cleaned up on drop. `TempFile` (in `src/lib.rs`, right above
  `decompress_if_needed`) does this in about 40 lines: `create_new` (fails
  if the path already exists, rather than silently truncating or
  following it) for the same collision/symlink-race safety `tempfile`
  provides internally, with a pid + nanosecond-timestamp + call-counter
  name standing in for `tempfile`'s RNG-backed uniqueness - overkill for a
  single-process CLI, but the safety property (atomic create-or-fail, not
  a check-then-create race) is the part actually worth keeping.
  `tests/integration.rs` and `benches/end_to_end.rs` each carry their own
  near-identical `TempDir` (a whole scratch *directory*, recursively
  removed on drop) for the same reason, duplicated rather than shared
  since tests/benches/the lib are three separate compilation units here.
- **`clap` → a hand-written arg loop.** This CLI has no subcommands and no
  short flags besides the automatic `-h`/`-V`, just nine long options plus
  two positionals - `Args::parse_from` (above the `Args` struct) is a
  single `while` loop over `std::env::args()` handling `--flag value` and
  `--flag=value` forms, with the numeric/char/comma-list parsing each
  option already needed anyway. The one deliberate behavior change: clap
  prints its own error and exits with its own reserved code before this
  project's `main` ever runs; the hand-rolled version returns this
  crate's own `Result<Args>` instead (at the time this was written, still
  backed by `anyhow` - see that dependency's own entry further below for
  why it was removed too, afterward), so a bad flag flows through the
  exact same `Error: ...`-and-exit-1 path every other error in this tool
  already uses - one less special case, not a regression, and nothing
  currently depends on clap's specific exit code.
- **`serde`'s `derive` feature dropped.** The only two places this project
  ever used `#[derive(Serialize)]` were `ColumnProfile` and a small local
  `DataDictionary` wrapper in `render_json` - both replaced with a direct,
  hand-written `impl serde::Serialize` using `serialize_struct`. This
  surfaced a real, easy-to-miss trap worth recording: the first attempt at
  this used `serde_json::Value`/the `json!` macro instead (building the
  output as a `Map` rather than implementing `Serialize` by hand), and
  `serde_json::Map` is backed by a plain `BTreeMap` unless the
  `preserve_order` feature is enabled (which pulls in `indexmap` - the
  wrong direction for this exercise entirely) - so it silently re-sorted
  every field alphabetically (`current_type, description, ideal_type,
  missing_pct, name, notes, sample_values` instead of the documented
  `name, current_type, ideal_type, ...` order shown earlier in this file).
  None of the existing tests caught this - they parse JSON output and
  look values up by key, which is correct behavior for JSON's own
  semantics (object key order isn't meaningful) but meant a real,
  visible regression against this project's own documented output shape
  went unnoticed by `cargo test`. Only caught by actually running the
  binary and reading the output by hand before trusting the change - the
  same discipline this file's design-philosophy section applies
  everywhere else, here applied to a build-system change rather than a
  heuristic.
- **`flate2` → a hand-rolled DEFLATE/gzip decoder.** gzip is the one
  compression format this project reads unconditionally (no feature
  gate), so it's the one place hand-rolling pays off without touching an
  optional feature's own dependency budget. `inflate`/`gzip_decompress`
  (in `src/lib.rs`, right above the "Transparent gzip/zstd decompression"
  section) implement RFC 1951 (DEFLATE: stored/fixed/dynamic Huffman
  blocks) and RFC 1952 (the gzip container: header, optional FEXTRA/
  FNAME/FCOMMENT/FHCRC fields, and a CRC32+ISIZE footer actually verified
  against what was decompressed, not just parsed) - decode-only, since
  this tool never writes gzip, closely following the structure of
  `puff.c` (Mark Adler's own minimal reference inflate implementation)
  rather than inventing an approach from first principles. Real DEFLATE
  decoders are notoriously easy to get subtly wrong, so this got
  correspondingly heavier verification before being trusted: byte-exact
  diffed against Python's independent `zlib`/`gzip` modules across eight
  real files generated with the system `gzip` command at multiple
  compression levels (empty, a 2-byte file, highly repetitive content,
  random/incompressible content forcing stored blocks, and a 28MB/
  300,000-row CSV to check performance isn't pathological - all correct,
  0.54s end-to-end), plus a hand-built file exercising all four optional
  gzip header fields at once (FHCRC/FEXTRA/FNAME/FCOMMENT - none of which
  the system `gzip` command ever sets on its own) and two deliberately
  checksum-corrupted files to confirm the CRC32/ISIZE verification
  actually catches real corruption rather than just being present in the
  code. `tests/fixtures/edge_gzip_dynamic_huffman.csv.gz` (3,000 rows,
  large/repetitive enough that zlib's encoder reaches for multiple
  dynamic Huffman blocks, not just the trivial single-block case
  `sample.csv.gz` already covers), `edge_gzip_all_optional_header_fields
  .csv.gz`, and `malformed_gzip_checksum.csv.gz` carry the smaller,
  representative slice of that verification forward as permanent,
  committed regression coverage (`src/lib.rs`'s own `#[cfg(test)]`
  block plus two new `tests/integration.rs` cases), rather than relying
  on the throwaway scratch files the fuller manual verification pass used.
- **`anyhow` → a hand-rolled `Error`/`Context`/`Result`/`bail!`.** Done
  last, and done anyway despite `anyhow` itself having *zero* transitive
  dependencies of its own (confirmed via `cargo tree` before starting -
  the rewrite was always going to net exactly one crate removed, a poor
  ratio purely by dependency count), because the actual rewrite turned
  out to be low-risk and mechanical rather than something to weigh
  against that ratio: `Error` (message + optional boxed `source`, the
  same shape anyhow's own context chain has), a `Context` trait
  implemented once for any `Result<T, E: Into<Error>>` *and* for
  `Option<T>`, and `bail!`/`anyhow!` as local `macro_rules!` wrapping
  `format!` - about 100 lines total, replacing `use anyhow::{Context,
  Result, bail};` at the top of `src/lib.rs`. The one piece worth calling
  out: `impl<E: std::error::Error> From<E> for Error` is a *single*
  blanket impl, and it's what makes `?` keep working unchanged at every
  one of this project's ~150 explicit `.context()`/`.with_context()`/
  `bail!`/`anyhow!` call sites (plus every bare `?` on a lower-level
  error) across every reader - `io::Error`, `serde_json::Error`,
  `csv::Error`, `chrono::ParseError`, `rusqlite::Error`,
  `apache_avro::Error`, `parquet`/`arrow`'s errors, `calamine`'s,
  `toml_edit`'s, `serde_norway`'s, `dbase`'s, `dta`'s, `sas7bdat`'s, and
  more all already implement the standard `std::error::Error` trait (a
  very standard convention almost every published crate follows), so one
  impl bridges all of them at once - no per-crate special-casing needed,
  confirmed by both the default and `--features full` builds compiling
  clean *on the first attempt* after the swap, with all 122+60 (default)
  and 131+156 (full) tests still passing unchanged. `Error` deliberately
  does *not* implement `std::error::Error` itself - the same choice
  anyhow's own `Error` type makes, and for the same reason: it would
  conflict with core's reflexive `impl<T> From<T> for T` once `Error:
  Into<Error>` is also relied on by the `Context` impl covering the
  "wrap a `Result<T, Error>` this project's own code already returned"
  case. `Error`/`Result` are `pub` (a small, deliberate extension of this
  crate's otherwise-minimal public surface - see the "only supported
  entry point" note elsewhere in this file) purely because `main.rs`
  needs to name `run()`'s return type, the same reason `anyhow::Result`
  used to appear there. Manually spot-verified across several real,
  multi-level error chains before trusting the mechanical pass alone
  (a missing file, a truncated gzip header nested three levels deep
  through `decompress`/`read gzip header`/the underlying io error, a
  corrupted Parquet footer, a wrong Avro magic number, a broken xlsx
  zip archive, and a TOML parse error whose multi-line pointer-diagram
  `Display` output survives the `.to_string()` bridge intact) - nothing
  byte-identical to anyhow's own `Debug` formatting was required, since
  no test in this project ever asserted on that exact chain layout, only
  on specific substrings appearing somewhere in stderr.
- **`csv` → a hand-rolled `parse_csv`.** The riskiest hand-roll in this
  list, precisely because - unlike `anyhow` - this one *is* real,
  correctness-sensitive parsing logic, of exactly the kind this section
  elsewhere argues against touching. Done anyway, but only after
  confirming the actual behavior needed (not a naive delimiter-split)
  directly against `csv-core`'s own `reader.rs` state machine
  (`transition_nfa`) rather than assumed from RFC 4180 alone - real CSV
  in the wild, and several of this project's own committed fixtures,
  lean on behavior RFC 4180 doesn't even specify: CRLF/bare-LF/bare-CR
  all independently ending a record, a genuinely blank line producing no
  record at all (not a one-empty-field row), content immediately after a
  quoted field's closing quote appending to the same field rather than
  erroring, and a leading UTF-8 BOM stripped only at the very start of
  the file. `parse_csv` (`src/lib.rs`, right above `columns_from_csv`) is
  a straightforward character-by-character state machine matching that
  behavior exactly, operating on `char`s rather than raw bytes so
  multi-byte UTF-8 content already read into memory via `fs::
  read_to_string` (which also gets UTF-8 validation, and gzip-file-style
  BOM handling, for free) is never split mid-character. Reading the
  whole file up front rather than streaming also let `columns_from_csv`
  drop the two-pass seek-and-resume dance the old `csv`-crate-based
  version needed to skip preamble rows without losing the header - see
  that function's own git history for the seek-poisoning bug that
  approach caused - since "skip N rows, then strictly length-check the
  rest against the header" is now just slicing an already-parsed
  `Vec<Vec<String>>`. Verified two ways before being trusted: the
  existing test suite's *own* adversarial CSV coverage (near-miss
  checksums for IBAN/credit-card/ISBN/EAN/VIN/IMEI, WKT geometry and
  coordinate pairs with embedded commas inside quotes, embedded JSON with
  escaped quotes, BOM handling, ragged rows, both preamble-detection
  signals) passed unchanged with zero code changes needed beyond the
  parser swap itself, and five shapes that suite's fixtures don't happen
  to stress - a newline embedded in a quoted field, content after a
  closing quote, mixed CRLF/LF/CR in one file, consecutive blank lines,
  and an unterminated quote (confirmed to consume the rest of the file
  as one field rather than hang or panic) - were checked by hand and
  turned into permanent unit tests on `parse_csv` directly rather than
  left as one-off manual checks.
- **`chrono` → a hand-rolled civil-calendar and date/time parser -
  everywhere except `xlsx`.** The most research-heavy hand-roll of this
  whole effort, precisely because it looked the *most* dangerous going
  in: 40+ independently-verified date formats, RFC 2822's weekday
  cross-validation, and the already-documented %y/%Y quirks this file's
  own comments rely on getting right. Done by reading chrono's own
  source (`format/parse.rs`, `format/scan.rs`, `format/parsed.rs`)
  directive-by-directive rather than assuming strptime conventions carry
  over exactly - several details only surfaced this way: `%Y` scans 1-4
  digits, not exactly 4 (the literal reason the %y-before-%Y ordering
  trick elsewhere in this file works at all); `%y`'s real pivot is
  `< 70` (00-69 -> 2000s, 70-99 -> 1900s), which turned out to be one
  year off from this file's own older paraphrase of the same rule -
  fixed in place once found; `%z` accepts any run of `:`/whitespace
  between hour and minute digits, not just a single optional colon; and
  `%a` is genuinely cross-validated against the parsed date's *computed*
  weekday, not just shape-matched. The civil-calendar conversion itself
  (`days_from_civil`/`civil_from_days`, backing both the format parser's
  weekday check and the Avro/SAS7BDAT epoch-to-date paths) is Howard
  Hinnant's well-known algorithm, not derived from scratch - verified
  against Python's `datetime` module across leap-year and century-
  boundary cases (year 1, year 9999, 1600/1900/2000/2100/2400) before
  anything else was built on top of it. `EpochDate`/`EpochTime`/
  `EpochDateTime` (near `matches_date_format`) cover the separate,
  simpler need the Avro/SAS7BDAT readers have: turning a stored epoch
  offset into one of a handful of fixed output strings, not general
  parsing. One real bug the adversarial test suite caught immediately:
  the first attempt at the month/weekday-name scanner (`&v[..3]`)
  panicked on multi-byte UTF-8 input (💥, repeated é) with "byte index 3
  is not a char boundary" - fixed by checking `str::is_char_boundary`
  first (which doubles as the length check, per its own documented
  contract, and correctly fails the match rather than panicking when a
  3-byte prefix would land mid-character - an all-ASCII month/weekday
  name could never match there anyway). All 11 of this file's own
  existing `matching_date_format`/`matching_time_format` tests -
  covering RFC 3339 with `Z`/numeric offset, international and
  full-month variants, RFC 2822 and Unix `ctime()` forms, RFC 2822 with
  a literal `GMT` zone, the weekday-mismatch rejection, the two-digit-
  year ordering trick, Oracle-style and compact-ISO forms, and 12h/24h
  time - passed unchanged the moment the parser was wired in, before the
  UTF-8 fix was even found (the adversarial-input tests are what caught
  it, not these). `chrono` didn't disappear entirely, though: it's now
  an *optional* dependency, gated behind `xlsx` only, because calamine's
  own `as_datetime()` API returns a real `chrono::NaiveDateTime`
  regardless of what this project's own code does - `xlsx_cell_to_string`
  was already fully-qualifying `chrono::NaiveTime::MIN` and needed no
  changes at all, it just lost its unconditional top-level `use`.
  Verified across every affected feature combination individually, not
  just the two usual endpoints - `--features avro` alone, `--features
  sas7bdat` alone, and `--features xlsx` alone all needed their own
  clean-build and clippy check, since (unlike every earlier dependency
  removed in this section) chrono's removal wasn't simply "gone or not
  gone" across the default/full split; it depended on *which specific
  feature* was active.

- **`calamine` → hand-rolled, one format at a time - `.xlsx` first.**
  Unlike every other dependency in this section, `calamine` isn't one
  format's worth of parsing - it bundles four genuinely different file
  formats (OOXML `.xlsx`, legacy binary BIFF8/OLE2 `.xls`, binary-record
  `.xlsb`, and ODF `.ods`) behind one `--features xlsx` flag. `.xlsx`
  went first because it's both the most common in practice and the most
  tractable: a ZIP archive of XML documents, and this project already
  had (or could cheaply build) both halves. `ZipArchive` (`src/lib.rs`,
  right after `gzip_decompress`) is a from-scratch ZIP reader following
  PKWARE's own APPNOTE.TXT spec - reads exclusively from the central
  directory (the archive's authoritative index, at the end of the file)
  rather than trusting local file headers in file order, since a local
  header's size/CRC fields aren't even guaranteed reliable (the "data
  descriptor" flag bit means they can be zeroed there, with the real
  values written *after* the compressed data instead) - and reuses
  `inflate` directly for compression method 8 (DEFLATE), since a ZIP
  entry's compressed stream is byte-for-byte the same format gzip's own
  body already is. `xml_parse` is a second from-scratch piece, a minimal
  DOM parser scoped deliberately to what well-formed, machine-generated
  OOXML/ODF XML actually needs (no DTD/external-entity support, no
  namespace-URI resolution) - not a general replacement for the separate
  `xmltree` crate this project's own `xml` feature still depends on for
  arbitrary user-supplied XML, which remains untouched.

  The genuinely hard part was Excel's own date-serial system: day 1 =
  1900-01-01, with Lotus 1-2-3's fictitious 1900-02-29 preserved for
  backward compatibility (the well-known "Excel 1900 leap year bug").
  `xlsx_serial_to_ymd` converts this with a deliberately simple
  epoch-shift rule (shift serials below 60 forward by a day, then treat
  day 0 as 1899-12-30 uniformly, special-casing serial 60 itself since
  it has no real Gregorian equivalent) reusing the same
  `days_from_civil`/`civil_from_days` civil-calendar functions the
  hand-rolled date/time engine already has - rather than porting
  calamine's own considerably more elaborate 400/100/4/1-year-block
  algorithm (`excel_to_standard_datetime` in its `datatype.rs`, built
  that way specifically to avoid floating-point precision loss at large
  serial values). Verified by extracting calamine's *entire own* test
  suite for this (203 date-only reference cases spanning 1899-9999, 99
  datetime cases with millisecond precision) into a throwaway harness
  and confirming every single case matched before trusting the simpler
  approach - not spot-checked, the complete set. Number-format date
  detection (`xlsx_is_date_format_code`/`xlsx_is_builtin_date_format_id`)
  is a direct, line-by-line port of calamine's own
  `detect_custom_number_format`/`builtin_format_by_id` (`formats.rs`) -
  a precise, already-solved state machine (bracketed `[Red]`/elapsed-time
  sections, quoted literal text, the `_`/`\` escape and `*` fill
  characters, AM/PM markers) worth taking from a verified-correct
  reference rather than re-deriving; calamine's own 22-case test suite
  for it (itself ported from openpyxl) was ported over too, and caught a
  real regression during a clippy-driven refactor (merging two identical
  `return true` branches) before it shipped - confirming the port stayed
  correct even after being rewritten for a lint.

  `columns_from_xlsx` now dispatches on file extension: `.xlsx` goes to
  this new reader, everything else `--features xlsx` still covers
  (`.xls`/`.xlsb`/`.ods`) still goes to calamine, completely unchanged -
  the feature flag's own boundary and behavior are identical either way,
  this is purely an internal swap. Verified two ways before the dispatch
  was wired in: every one of this project's own real `.xlsx` fixtures
  (inline strings, shared strings with real deduplication, native
  date/datetime cells across multiple number formats, unicode content,
  multi-sheet workbooks, formula-result and error cells) produced
  *identical* output - table names, column names, current/ideal types,
  missing percentages, and sample values - through both the new reader
  and calamine side by side, and every feature combination that could
  plausibly differ (`--features xlsx` alone, `--features full`, and the
  default build with neither) was rebuilt and clippy-checked separately,
  not just the usual two endpoints.
- **Zip64 in `ZipArchive`** (shared by `.xlsx`/`.ods`/`.xlsb`/`.npz`).
  An archive with more than 65,535 entries, or sizes/offsets past 4 GiB,
  stores the real 64-bit values in a Zip64 end-of-central-directory
  record (found through the 20-byte locator right before the classic
  one) and in each entry's Zip64 extra field (ID `0x0001`, holding only
  the fields whose 32-bit slot is `0xFFFFFFFF`, in APPNOTE 4.5.3's fixed
  order). `open` reads both, and rejects a central directory that runs
  past the end of the file before allocating for it; entry sizes are
  `u64` throughout, and `read` reads an entry through `take` instead of
  pre-allocating its declared size. Verified with a hand-built fully
  Zip64 `.npz` (`edge_npz_zip64.npz` - every size, offset, and count
  behind a sentinel, one stored and one deflated entry) that Python's
  `zipfile` and NumPy both read identically, and against a real
  80,000-array `np.savez` archive, which used to be refused.

- **`.ods` next, reusing the same ZIP/XML infrastructure.** ODF's own
  spreadsheet schema turned out considerably simpler than OOXML's for
  this project's purposes: a cell states its own value type directly
  (`office:value-type="date"`) and a date's value is already a clean ISO
  8601 string (`office:date-value="2024-01-15"`) - no epoch-serial
  arithmetic at all, unlike Excel's own system. The one genuinely tricky
  real-world convention is cell/row compression:
  `table:number-columns-repeated`/`table:number-rows-repeated` let a
  writer represent a long run of identical (almost always empty) cells
  or rows without spelling each one out, and real LibreOffice-authored
  files routinely pad a sheet out to ODF's own actual maximum dimensions
  this way (1,048,576 rows x 16,384 columns) - naively expanding every
  repeat into a real, materialized cell would be a genuine memory-blowup
  risk, not a hypothetical one; `ods_parse_sheet` tracks logical row/
  column position as repeats are walked but only ever records a sparse
  entry for a cell that actually has content, so an empty repeat, however
  large, never allocates anything. Verified directly against this exact
  pathological shape, not just reasoned about: a hand-built fixture with
  a `table:number-rows-repeated="1048573"` trailing block (over 17
  billion logical empty cells) plus a repeated *empty* cell sitting in
  the middle of a real data row (to prove the gap doesn't misalign the
  columns after it) both resolve correctly and complete essentially
  instantly. `ods_cell_text`'s attribute-priority order and
  `columns_from_ods`'s overall shape were checked directly against
  calamine's own `ods.rs` (`read_row`/`get_datatype`) before being
  trusted, the same "verify against the source" discipline as `.xlsx`.

  This pass also caught a real, pre-existing latent bug in the `.xlsx`
  reader itself, found via the exact same calamine-comparison test that
  had already passed cleanly for every `.xlsx` fixture: calamine parses
  a numeric cell's raw value through `fast_float2::parse` and
  re-stringifies the resulting `f64` (confirmed directly against both
  its `xlsx.rs` and `ods.rs` source) rather than passing the original
  XML text through verbatim, which silently normalizes away a written
  trailing `.0` on a whole number (`"30.0"` in the XML becomes the
  displayed value `"30"`). Every `.xlsx` fixture tested so far happened
  to be written by a tool (openpyxl, xlsxwriter) that never emits an
  unnecessary trailing `.0` for a whole-number cell, so this gap was
  invisible until the `.ods` fixture's own writer (odfpy) did emit one
  and the comparison test caught the mismatch immediately - both readers
  now parse-and-re-stringify numeric values the same way calamine does,
  not just the one that happened to surface it first.

- **`.xls` (legacy BIFF8/OLE2) - the largest piece of this whole effort,
  in two genuinely separate layers.** Unlike `.xlsx`/`.ods` (one archive
  format, ZIP, wrapping one document format, XML), a `.xls` file is a
  binary *container* format (OLE2/Compound File Binary, [MS-CFB] - a
  small filesystem-in-a-file, unrelated to ZIP) holding a binary
  *content* format inside it (BIFF8 records, [MS-XLS]) - each needed its
  own from-scratch reader, verified independently before being wired
  together.

  Getting a genuine test fixture came first and needed real, explicit
  user authorization: no tool already available in this environment can
  write a real `.xlsb`, and (it turned out, after investigation) none can
  write a real `.xls` either - `openpyxl`/`xlsxwriter` (used for every
  `.xlsx` fixture so far) only write the modern OOXML format. The user
  chose to install LibreOffice specifically to solve this
  (`brew install --cask libreoffice`, a real ~1GB+ application install,
  confirmed with the user first given its size and system-modifying
  nature), whose own "MS Excel 97" export filter genuinely does write
  BIFF8/OLE2 - every `.xls` fixture in this project, including the ones
  reused below, is a real LibreOffice-produced conversion of this
  project's own existing, already-trusted `.xlsx` fixtures, not a
  synthetic byte-level construction.

  **The container layer** (`CfbFile`, right after the ZIP/XML
  infrastructure): [MS-CFB]'s 512-byte header, a FAT (File Allocation
  Table - sector-chain pointers, assembled from a 109-entry table
  embedded in the header plus any number of overflow DIFAT sectors for
  larger files), a directory stream (128-byte entries: UTF-16LE name,
  object type, start sector, size), and - the genuinely tricky part - a
  *mini*-FAT/mini-stream subsystem for any stream under 4096 bytes
  (stored 64 bytes at a time inside the root directory entry's own
  regular stream, with its own separate mini-FAT). Confirmed directly,
  not assumed, that this isn't a rare corner case: even a small,
  realistic spreadsheet's own "Workbook" stream lands in the mini-stream
  path. Verified byte-exact against a real file - header, FAT, mini-FAT,
  directory entries, and the first 20 bytes of the extracted "Workbook"
  stream (a BOF record, the mandatory first record of any BIFF8 stream)
  all independently re-derived in Python and diffed against the Rust
  reader's own output. That verification caught a real lesson worth
  recording: an early version of the test itself failed on what looked
  like an off-by-one in the reader, and turned out instead to be a manual
  hex-transcription error in the *test's own* expected-bytes literal, not
  the reader - re-deriving the expected bytes fresh a second time (rather
  than trusting the first hand-transcription) is what caught it. `.xls`
  detection in the `columns_from_xlsx` dispatcher checks for a real
  "Workbook" (or the older name, "Book") stream inside a valid OLE2
  container, the same content-over-extension principle `sniff_format`
  and the `.xlsx`/`.ods` dispatch already use.

  **The content layer** (BIFF8 records) was researched the same way
  every hand-rolled format in this project is - reading calamine's own
  `xls.rs`/`cfb.rs`/`formats.rs` source field-by-field before writing a
  line of Rust, not recalled from memory. A BIFF record is simple framing
  (2-byte type + 2-byte length + that many bytes), but any record can be
  followed by CONTINUE records carrying its overflow past an ~8KB
  per-record cap - and, confirmed directly against calamine's own
  dispatch code rather than assumed, only the shared string table (SST)
  actually reads a value that spans a CONTINUE boundary; a LABEL cell's
  inline string and a FORMAT record's custom format code are each read
  from a single non-continuing buffer (truncating cleanly if the record
  runs short, mirroring `XlsEncoding::decode_to`'s own behavior) exactly
  because calamine's own `parse_label`/`parse_format` do the same - this
  reader matches that boundary rather than exceeding it in an untested
  way. RK's compact 4-byte numeric encoding (the 4 bytes become an IEEE
  double's high 32 bits, with the low 2 bits of the first byte
  repurposed as "divide by 100"/"this is a shifted 30-bit integer" flags)
  and date detection (an XF record's format index resolved through
  either a FORMAT record's custom format-code text or a fixed
  built-in-ID range) both reuse machinery already built and verified for
  `.xlsx` - `xlsx_is_date_format_code` directly, and the same
  `xlsx_serial_to_ymd`/`xlsx_format_serial` epoch-conversion functions,
  since `.xls` uses the identical 1900 date-serial system. A FORMULA
  cell's cached result value is read (row/col plus an 8-byte tagged
  field: a plain double, or - signalled by a trailing `0xFFFF` - a
  bool/error/blank/"string follows in the next STRING record" marker);
  like the `.xlsx` reader, this project deliberately reads only that
  cached value, not the formula's own token stream, into a formula
  string.

  Two scope boundaries were chosen deliberately, both disclosed rather
  than silently assumed (the first was later narrowed - see the BIFF3-5
  entry just below): this reader targets BIFF8 only (Excel 97-2003 -
  the version every writer anyone would actually feed this tool today
  produces, LibreOffice's own filter included; an older BIFF2-5 stream is
  a clear, actionable error rather than guessed-at, since there's no
  fixture to verify that path against - the same "no fixture, no trust"
  boundary SAS7BDAT already draws). And "compressed" (1-byte-per-char)
  string content decodes as Latin-1 rather than through a real
  per-codepage charset table the way calamine's own `XlsEncoding` does -
  the same "not standards-complete, correct for the overwhelming common
  case" tradeoff already made for `is_email`/`is_url` elsewhere in this
  project; it only differs from true Windows-1252 in the rare 0x80-0x9F
  control range, and "uncompressed" (real UTF-16LE) content - what any
  modern writer uses for non-ASCII text - decodes exactly regardless of
  codepage, confirmed directly against a real fixture carrying café/日本語
  content converted through LibreOffice.

  Verified against calamine's own output on six real fixtures - reusing
  this project's own existing, already-trusted `.xlsx` fixtures
  (converted through LibreOffice rather than authored from scratch, since
  they were already known-good): the standard `type_detection` fixture
  (UUID/Email/IPv4/date semantic types all surviving the BIFF8 path),
  native date *and* datetime cells (the same high-impact "raw day-count
  serial instead of a real date" bug class documented for `.xlsx` above,
  proven fixed on the BIFF8 path on the first attempt), shared strings
  (SST + LABELSST), formula and error cells (FORMULA/STRING/BOOLERR,
  including a real `#DIV/0!` cached error value), a multi-sheet workbook,
  and unicode content. Every one matched calamine's output exactly -
  table names, column names, current/ideal types, missing percentages,
  and sample values - before the dispatcher was wired to prefer this
  reader over calamine for `.xls`.

- **BIFF3, BIFF4, and BIFF5/7 `.xls`, added later - the "no fixture"
  boundary above turned out to be closable.** No tool here writes them
  (modern LibreOffice dropped its Excel 5.0/95 export filter), but Apache
  POI's test corpus has real ones (`testEXCEL_95.xls`, `testEXCEL_4.xls`,
  `testEXCEL_3.xls`), and `xlrd` - which reads BIFF2-8 - is an
  independent oracle for all of them. The differences from BIFF8, each
  read from the OpenOffice Excel file-format documentation and xlrd's
  source: strings are 8-bit bytes in the file's CODEPAGE (0x0042; absent
  means Windows-1252, and Excel's aliases 32768/32769 are Mac
  Roman/Windows-1252), with LABEL/STRING carrying a 16-bit length and
  BOUNDSHEET/FORMAT an 8-bit one; there's no SST; BIFF5's FORMAT carries
  its own index and writes only custom formats (built-ins 0-163 stay
  implicit, so the built-in date range still applies), while BIFF3/4
  write every format and index them by position; BIFF3/4 XF records
  (0x0243/0x0443) hold a one-byte format index at offset 1; FORMULA is
  0x0206/0x0406 in BIFF3/4 with the same head. BIFF5 lives in an OLE2
  `Book` stream exactly like BIFF8; BIFF3/4 files are bare record
  streams of one worksheet, detected by their BOF (0x0209/0x0409) and
  named `Sheet1`. A BIFF4 *workbook* (several sheets in one bare stream)
  and BIFF2 (different cell records) are refused clearly - nothing here
  can produce or verify either. Two fixtures are POI's files patched in
  place (same length, via `olefile` for the OLE2 one) so the date paths
  are exercised - a custom `m/d/y` format, a built-in format 14, and a
  BIFF4 positional format 18 - plus a cp1252 `ü`; see
  `tests/fixtures/poi_biff_PROVENANCE.md`. All four files and xlrd's own
  BIFF4 sample match xlrd column for column (every value, every row
  count), every existing spreadsheet fixture is byte-identical in JSON
  and SQL output, and inline SQL loads them into SQLite. BIFF8's own
  compressed strings still decode as Latin-1 rather than through the
  CODEPAGE (a BIFF8 file always stores non-ASCII as UTF-16 in practice).
- **`.xlsb` (Excel Binary Workbook, BIFF12) - initially declined, then
  revisited once a real verification fixture turned out to be reachable
  after all.** This was first written up as a permanent gap: LibreOffice
  (the only tool available in this environment that can write legacy
  Excel binary formats at all) has no working `.xlsb` export filter -
  confirmed through genuine effort, not assumed from one failure (a plain
  `--convert-to xlsb` reports no export filter found; explicitly naming
  the filter, `xlsb:Calc MS Excel 2007 Binary`, is accepted but fails at
  the actual file-write step, `SfxBaseModel::impl_store failed`). But
  "no tool here can *write* one" and "no genuine `.xlsb` file is
  reachable at all" turned out to be two different claims - the second
  one was never actually checked before the gap was declared permanent.
  It doesn't hold: Apache POI's own `test-data/spreadsheet/` directory
  (Apache-2.0 licensed, the same license family already trusted for
  `parquet-testing` elsewhere in this file) ships several real,
  genuinely-Excel-produced `.xlsb` files as part of POI's own test suite.
  Four were vendored into this project's own `tests/fixtures/`
  (`poi_simple.xlsb`, `poi_date.xlsb`, `poi_sample.xlsb`,
  `poi_various.xlsb` - see `tests/fixtures/poi_xlsb_PROVENANCE.md` for
  the exact source and license) specifically because no tool anywhere in
  this environment can generate a synthetic one - the same "vendor a
  real file when self-generation is genuinely impossible" call already
  made for the OLE2/CFBF layer of `.xls` verification, just one level
  further since even *conversion* wasn't available here.

  **The container layer needed nothing new.** `.xlsb` uses the exact
  same OPC ZIP-of-parts layout `.xlsx` already does (`xl/workbook.bin`,
  `xl/worksheets/*.bin`, `xl/sharedStrings.bin`, `xl/styles.bin`, and -
  still plain XML even here - `xl/_rels/*.rels`), so this reuses
  `ZipArchive` and `xml_parse` directly; only each part's own *content*
  differs (binary BIFF12 records instead of XML elements). BIFF12's own
  record framing turned out simpler than BIFF8's: a 1- or 2-byte
  variable-length record type (the first byte's high bit signals a
  second byte) followed by a 1-to-4-byte base-128 varint length - no
  fixed 16-bit length cap the way BIFF8 has, so there's no CONTINUE-
  record concept to handle at all. RK's compact numeric encoding turned
  out byte-for-byte identical to BIFF8's own, so `xls_rk_decode` is
  reused directly rather than reimplemented - confirmed field-by-field
  against calamine's `cells_reader.rs`, not assumed from the similar name.

  **This pass surfaced three real, independently-confirmed bugs - two in
  calamine 0.36.1's own `.xlsb` reader, and one in this project's own
  first draft, caught the same way this project catches everything else:
  by testing against real files and treating any mismatch as worth
  understanding, not dismissing.**
    1. A `BrtBundleSh` [MS-XLSB 2.4.316] record's relationship-ID string
       is prefixed by a fixed header whose documented size (Microsoft's
       own published spec example) is 8 bytes (`hsState` + `itabID`, 4
       bytes each). `poi_sample.xlsb` genuinely uses that 8-byte form -
       but `poi_simple.xlsb`, an equally real file, has 4 extra reserved
       bytes there instead (12 bytes total), confirmed by hand-decoding
       its raw bytes against its own `xl/_rels/workbook.bin.rels`
       contents until the relationship ID and sheet name both came out
       clean. calamine hardcodes the 8-byte offset and panics on this
       file (`"no entry found for key"`, indexing straight into a
       `HashMap` with `[]` rather than `.get()`) - and, checked
       specifically because a second, independent implementation is
       better evidence than one library's own bug, Python's `pyxlsb`
       hardcodes the identical assumption and fails the identical way
       (`KeyError`). `xlsb_parse_bundle_sh` tries the documented 8-byte
       header first and only falls back to 12 if the resulting
       relationship ID isn't actually present in the already-parsed
       relationships map - a real structural corroboration check against
       known-good data, not a guess, matching this project's usual
       "verify before trusting a fixed offset" discipline (compare the
       preamble-detection and dBase/Stata version-sniffing heuristics).
       `xlsb_reader_succeeds_on_a_real_file_that_breaks_calamine_and_pyxlsb`
       locks this in, independently re-verified by hand (a from-scratch
       byte-level scan of `poi_simple.xlsb`'s own worksheet parts, not
       just "the code didn't crash") to confirm the resolved content -
       one real header cell, two genuinely empty sheets - is actually
       correct, not merely non-panicking.
    2. This project's own first draft of the styles-table reader
       collected every `BrtXF` [MS-XLSB 2.4.826] record in the file into
       one flat list. That's wrong: `styles.bin` has *two* separate XF
       tables sharing that same per-entry record type - `cellStyleXfs`
       (named style definitions like "Normal", never referenced by a
       cell directly) and `cellXfs` (the real per-cell format table a
       cell's own style reference indexes into) - and a flat scan lets
       `cellStyleXfs`'s own entries shift every later cell's index by
       however many style-only entries came first. Found via a genuine
       mismatch against calamine on `poi_various.xlsb`: a real date cell
       rendered as its raw, unresolved serial number instead of a date.
       Fixed by mirroring calamine's own two-phase read exactly -
       `BrtBeginFmts`/`BrtBeginCellXFs` each declare their own entry
       count up front, and only entries immediately following the
       *right* marker, up to that count, are ever collected.
    3. Having fixed its own bug, this project's reader then disagreed
       with calamine on the very same file (`poi_various.xlsb`) a second
       time, on a *different* column - and this time the mismatch traced
       back to calamine itself, not this project's code. calamine's
       `next_cell` (the function `worksheet_range()` actually uses) has
       a match arm for `BrtCellError` (a literal error value) but none
       at all for `BrtFmlaError` (a *formula* cell whose cached result is
       an error) - it falls into that function's own catch-all
       `_ => continue`, silently dropping the cell instead of surfacing
       `"#NAME?"`. Confirmed directly against `xlsb/cells_reader.rs`'s
       source. This reader treats `BrtFmlaError` the same as
       `BrtCellError`, matching the `.xls`/`.xlsx` readers' own existing
       formula-error handling rather than reproducing calamine's gap.
    4. A fourth, separate calamine bug surfaced independently while
       chasing the *first* attempted fix for bug 2 above: `poi_date.xlsb`
       still failed to resolve its one real cell's date even after this
       project's own styles-table fix, so the file's `xl/styles.bin` was
       checked directly against calamine's `read_styles` source rather
       than assumed correct. That function's top-level dispatch loop
       calls `iter.read_type()` for every record, but only calls
       `fill_buffer()` - the call that actually advances the reader past
       a record's *body* - inside its `0x0267`/`0x0269` match arms; every
       other record type's body is silently never consumed. The first
       non-zero-length, non-matching record in the file (and
       `poi_date.xlsb`'s `styles.bin` has several - fonts, fills, and
       more - before its real `BrtBeginCellXFs`) permanently desyncs the
       rest of the stream, so calamine's own CLI-facing output for this
       file shows the cell's raw, unresolved serial (`"41286"`) instead
       of a date. This reader's own `Biff12RecordIter` has no equivalent
       bug - every record's length is consumed unconditionally in one
       place, `next()` itself, regardless of what type it is - so it
       resolves the date correctly.
       `xlsb_reader_resolves_a_date_calamine_fails_to_because_of_its_own_stream_desync_bug`
       and `xlsb_reader_captures_a_formula_error_cell_calamine_silently_drops`
       lock bugs 3 and 4 in as permanent regression tests, each with the
       full diagnosis in its own doc comment - and
       `xlsb_reader_matches_calamine_output_exactly` was narrowed to just
       `poi_sample.xlsb`, the one fixture with no known calamine bug
       affecting it, rather than comparing against a now-known-wrong
       oracle on the other three.

- **`calamine`/`chrono` demoted from real dependencies to dev-only ones,
  once `.xlsb` closed the last format still reading through them.** With
  every format `--features xlsx` documents (`.xlsx`/`.ods`/`.xls`/
  `.xlsb`) now dispatched by content to its own hand-rolled reader,
  `columns_from_xlsx_calamine`/`xlsx_cell_to_string` had exactly one job
  left: producing the "expected" side of the
  `*_matches_calamine_output_exactly` cross-verification tests. Rather
  than delete that verification capability outright, both moved to
  `[dev-dependencies]` in `Cargo.toml` and both functions became
  `#[cfg(all(test, feature = "xlsx"))]` - the exact same "dev-only, never
  touches the shipped binary" treatment this project's own benchmarking
  section already gives `criterion` (see "Benchmarking" below), applied
  here for the first time to a crate that used to be load-bearing at
  runtime. Confirmed with `cargo tree --features xlsx -e normal` (no
  `calamine`/`chrono` anywhere in the shipped build's dependency graph)
  versus `cargo tree --features xlsx -e normal,dev` (both present) -
  the distinction is real, not just a `Cargo.toml` comment, and
  `cargo build --features xlsx`/`--features full` compile with zero
  trace of either crate. All four `*_matches_calamine_output_exactly`
  tests, and the three tests documenting real calamine bugs found while
  building `.xlsb`, keep working completely unchanged - `cargo test`
  still links calamine for test binaries, exactly the way `cargo bench`
  already links criterion. The one real behavior change: `columns_from_xlsx`'s
  previous last-resort fallback (hand a file matching none of the four
  known content signatures to calamine, in case it's some other
  OOXML/OLE2-flavored format this project doesn't otherwise recognize)
  is now a direct, disclosed error instead - since the file was already
  routed here as `InputFormat::Xlsx` by extension or OLE2-magic
  sniffing, reaching this point with no signature matching means a
  corrupted file or a genuinely unsupported structure, not a case worth
  silently deferring to a crate no longer in the build at all.

- **`serde_norway` → a hand-rolled YAML parser, no intermediate value
  type.** Every other nested-format bridge in this file leans on a
  ready-made dynamic `Value` type from the crate being kept
  (`toml::Value`, `rmpv::Value`, `ciborium::Value`) to convert into
  `serde_json::Value` - this is the one exception, since the crate being
  *removed* was that ready-made type itself. `yaml_support::parse_yaml_documents`
  produces `serde_json::Value` directly: a line-based, indentation-aware
  recursive-descent parser (`YLine` - indent + content + line number, the
  same shape `xlsx_support`'s CFB/BIFF8 line-oriented parsing already
  established the pattern for), with a character-stream sub-parser for
  flow collections (`{}`/`[]`, not indentation-sensitive, so they're free
  to span physical lines without any special handling - the consumed
  span's own newline count tells the line-based parser how far to
  advance). The trickiest structural piece: an inline value right after
  `- `/`key: ` (`- key: value`, `key: [1, 2]`, a nested mapping whose
  *later* keys align to a column with no dash/key prefix on their own
  line) is handled uniformly by re-anchoring that text as a synthetic
  `YLine` at the column it actually starts on and delegating straight
  back into the normal recursive parser (`parse_inline_value`), rather
  than duplicating block-mapping/sequence/scalar logic for the "already
  mid-line" case.

  Scoped deliberately, the same "confident common case, disclosed gap on
  the rest" discipline as everywhere else in this file: this project's
  own former `serde_norway`-based reader already only passed ~74% of the
  `yaml-test-suite` spec-compliance corpus (see the real-world-corpus-
  validation section above), so 100% fidelity was never the bar. Covered:
  block and flow mappings/sequences at arbitrary depth, literal (`|`)
  and folded (`>`) block scalars with chomping and an explicit indent
  indicator, a folded multi-line plain scalar, single/double-quoted
  scalars (full backslash-escape grammar), `#` comments respecting quote
  state, `---`/`...` multi-document streams, leading `%`-directives, the
  five `!!core` tags (forcing `str`/`int`/`float`/`bool`/`null`
  interpretation - including on an explicitly-quoted scalar, e.g.
  `!!int "45"`), and YAML 1.2's core-schema null/bool/int/float
  resolution. Deliberately *not* YAML 1.1's `yes`/`no`/`on`/`off` boolean
  words - checked directly, not assumed, that this matches the crate
  being replaced: `serde_norway` is a maintained fork of the archived
  `serde_yaml`, and its name is a direct nod to the classic "Norway
  problem" (a bare `NO` silently resolving to `false`) that fork exists
  to avoid, so *not* coercing those words is the correct continuation of
  existing behavior, not a new limitation. An anchor's own value
  (`key: &name ...`) is read completely normally; only *dereferencing*
  it elsewhere via an alias (`*name`) or merge key (`<<: *name`) is out
  of scope, producing a clear, disclosed error - see below for why that
  split, rather than a flat "anchors unsupported," is what shipped.
  Explicit complex mapping keys (`? key\n: value`) and any non-core tag
  beyond a best-effort strip-and-parse-the-rest remain out of scope,
  each a real, disclosed gap rather than a guess.

  Verified two ways before being trusted, mirroring this project's own
  established rigor for every hand-rolled reader: this project's *own*
  existing YAML fixtures and unit tests (including the multi-document
  `sample.yaml`, the top-level-scalar-sequence edge case, and the
  malformed-input test) passed unchanged on the first attempt: and,
  since no synthetic fixture set substitutes for genuinely messy
  real-world YAML, three real files were pulled and cross-checked
  against Python's independent `PyYAML` library - a real Docker Compose
  file (`docker/awesome-compose`), a real Kubernetes Deployment manifest
  (`kubernetes/website`'s own example), and a real GitHub Actions
  workflow (`actions/starter-workflows`). This surfaced three real bugs,
  each fixed and locked in as a permanent test before the parser was
  trusted:
    1. **Block scalars measured against the wrong reference indentation.**
       `key: |` re-anchored the scalar's body-indentation check against
       the *synthetic* column right after `key: ` (an artifact of the
       inline-value delegation described above) rather than the key's
       own real indentation - producing an empty string, and - worse -
       silently orphaning the *next* key entirely, since the body lines
       never satisfied that wrong reference and were left unconsumed for
       the outer mapping loop to choke on. Fixed by threading a second,
       separate `parent_indent` through the block-node/scalar functions
       specifically for this purpose, distinct from the structural
       `indent` the inline-delegation mechanism needs for its own,
       different job (aligning a nested mapping/sequence's *later*
       keys/items to a real column) - the two coincide everywhere except
       through that one delegation path, which is exactly where the bug
       was hiding.
    2. **A block sequence indented the *same* as its own key** (`key:`
       immediately followed by `- item` with no extra indentation, not
       more) - found in the real Kubernetes manifest's own `containers:`
       field, a real, common style YAML explicitly permits as an
       exception to its usual "children more indented than parent" rule.
       The mapping-value logic required strictly-greater indentation
       before treating what followed as a nested value, so the sequence
       was skipped entirely and its content misread as if it were a
       sibling mapping key one level up. Fixed with `is_nested_value_line`,
       which extends the exception specifically (and only) to a
       same-indent line that's itself a sequence item - a same-indent
       *mapping* key still isn't given this exception, since that would
       be genuinely ambiguous.
    3. **`on`/`off`/`yes`/`no` silently becoming booleans** - not a bug
       in this project's own parser, but the *opposite* finding: cross-
       checking the real GitHub Actions workflow against PyYAML's
       default `safe_load` showed its own top-level `on:` key resolving
       to the literal boolean `True`, exactly the "Norway problem" this
       project's own design choice (above) was built to avoid. Confirmed
       directly, not assumed, and recorded as positive evidence the
       design choice was correct, not just theoretically justified.
  A fourth issue was a real correctness gap rather than a cross-tool
  mismatch, found by deliberately testing the declared-out-of-scope
  anchor/alias case rather than just documenting it and moving on: an
  anchor's own value (`defaults: &defaults` followed by a nested block)
  was, before this fix, misread as the literal string `"&defaults"`,
  and - the more serious half - the block it should have introduced was
  silently dropped from the output entirely (never consumed by anything,
  so it just vanished, taking the *next* sibling key down with it too).
  That's a real violation of this project's own "never silently
  misread" principle, not an acceptable shape for an out-of-scope
  feature to fail in. `strip_anchor_prefix` closes the gap for the
  anchor's own value (the tag carries no information the type-detection
  heuristics need, so simply discarding it and reading the value
  underneath normally is both correct and free), while a bare `*alias`
  reference - genuinely unresolvable without anchor-table bookkeeping
  this parser doesn't do - now produces a clear, actionable error
  instead of either silently misreading it as a literal string or
  losing data around it. `tests/fixtures/edge_yaml_same_indent_sequence.yaml`
  and its own integration test lock in the Kubernetes-manifest finding
  at the full-pipeline level; the block-scalar, anchor-value, and
  alias-error findings are locked in as `#[cfg(test)]` unit tests
  directly on `yaml_support::parse_yaml_documents`, alongside the
  now-confirmed `on`/`off`/`yes`/`no` non-coercion behavior.

  **A later pass resolved aliases and merge keys**, closing that gap.
  Anchors are recorded as their values finish parsing (after `- &a`,
  `key: &a`, or a flow scalar `&a x`) into a per-document table
  (`ANCHORS`, thread-local, reset by `parse_document`, since YAML scopes
  an anchor to its document); `*name` copies the recorded value, and an
  alias with no earlier anchor is a clear error. `<<` (yaml.org's merge
  key) takes a mapping or a sequence of mappings: explicit keys win, and
  among merge sources the earlier one wins. Alias expansion is capped at
  `MAX_ALIAS_EXPANSION_NODES` (1,000,000 copied values per document) so a
  "billion laughs" chain of aliases-of-aliases fails cleanly instead of
  exhausting memory. Not covered: an anchor directly on a flow collection
  (`&a [1, 2]`) or on a whole document root, and a flow-mapping merge
  key. `edge_yaml_merge.yaml`, which used to prove the disclosed error,
  now proves the merge.

- **`rust-ini` → a hand-rolled INI parser, the smallest and lowest-risk
  hand-roll in this whole effort.** INI's own grammar is far smaller
  than any nested format this project has replaced so far - no
  indentation sensitivity, no nested collections, just sections and
  flat `key=value`/`key:value` lines - so `ini_support::parse_ini`
  (`src/lib.rs`) is a straightforward line-oriented parser: a line is a
  comment (`;`/`#`), a `[section]` header, blank, or a key-value pair,
  with a name-to-index map alongside an ordered `Vec` of sections so
  that re-opening a `[section]` already seen earlier in the file appends
  into that *same* section rather than creating a duplicate - matching
  rust-ini's own `ListOrderedMultimap`-backed behavior, confirmed
  directly against its source rather than assumed. Section (and,
  within a section, key) order is real, observable output shape here,
  the reason for the ordered `Vec` instead of a plain `HashMap`.

  Value parsing mirrors rust-ini's own quoting/escaping rules, also
  checked directly against its source: leading whitespace is skipped
  once, then a value is built from zero or more `"..."`/`'...'` quoted
  segments interleaved with unquoted trailing text - a real, if unusual,
  rust-ini convention this replicates exactly (its own documented
  example, `key='Single Quote' with extra value`, resolves to
  `Single Quote with extra value`: the text right after a closing quote
  is *not* re-trimmed of its own leading whitespace, only trailing, so
  the space between the quoted segment and the trailing text survives
  into the concatenated result). The backslash-escape grammar itself
  (`\0 \a \b \t \r \n \xHHHH`, an escaped newline as a line-continuation
  contributing nothing to the value, any other `\c` reducing to the
  literal character `c`) is shared identically between quoted and
  unquoted text, matching rust-ini's own single shared implementation
  for both rather than two separate ones.

  One deliberate divergence, made and disclosed rather than silently
  matched: rust-ini requires a comment's `;`/`#` to be the *literal*
  first character of the line (checked against its source: with the
  `inline-comment` Cargo feature off, which is this project's own
  configuration, a `;`/`#` preceded by even one space is a hard parse
  error, not a recognized comment) - this parser is deliberately more
  lenient, treating a comment as `;`/`#` after leading whitespace is
  trimmed, the more standard and expected INI convention, since no real
  file this project tested against ever exercised rust-ini's stricter
  (and, on inspection, likely accidental) rule.

  Verified two ways: a dedicated `ini_reader_matches_rust_ini_output_exactly`
  test cross-checks this parser against `rust-ini` itself (kept as a
  dev-only oracle, the same treatment calamine/chrono and rust-ini's own
  YAML-era counterpart already get) on this project's existing fixtures
  plus a new `tests/fixtures/edge_ini_quoting_and_escapes.ini` covering
  every quoting/escaping rule above in one small, committed file; and,
  transiently and not committed (matching this project's usual large-
  external-corpus practice), against two real files already referenced
  elsewhere in this document's own real-world-corpus-validation
  write-up - a genuine `php.ini-production` (1,878 lines) and a real
  Samba `smb.conf.default` (223 lines). Both matched `rust-ini`'s own
  output exactly (after filtering empty sections on both sides, the same
  filter `columns_from_ini` itself already applies - rust-ini eagerly
  creates an empty `Properties` entry for every `[header]` line even
  with no keys following, while this parser creates a section lazily on
  its first key; a real, confirmed difference that never surfaces past
  that existing filter) - zero hand-rolled-parser bugs found, the
  cleanest result of any hand-roll in this whole effort.

- **`xmltree` → a *second*, independent hand-rolled XML parser, not a
  shared one.** This project already had one hand-rolled XML parser -
  `xlsx_support`'s own, built earlier for reading OOXML/ODF parts inside
  `.xlsx`/`.ods` archives - but it couldn't simply be reused here, for
  two real reasons rather than a style preference. First, `xml` and
  `xlsx` are independently toggleable Cargo features (a build with
  `--features xml` alone must compile and work without anything gated
  behind `xlsx`), so nothing in one feature's code can reference the
  other's. Second, and more fundamentally, the two need genuinely
  *different* behavior: the OOXML/ODF parser deliberately *preserves* a
  namespace prefix verbatim (`r:id` is looked up as literally the string
  `"r:id"`, since this project already knows OOXML's own fixed schema
  prefixes), while a general-purpose reader for arbitrary, unknown,
  real-world XML needs to *strip* prefixes instead - confirmed
  empirically, not assumed: `xmltree::Element.name` is documented as
  excluding namespace info entirely, and a synthetic file mixing a plain
  `<link>` with a namespaced `<atom:link>` and a namespaced `xsi:type`
  attribute produced a single merged `link` column and a plain `@type`
  attribute through the old xmltree-based reader - independently
  consistent with this project's own prior real-world validation, which
  found the identical merge on a real BBC RSS feed mixing a plain
  `<link>` with an Atom-namespaced one under one flattened name (see the
  "seventh pass, for XML" entry in this document's own real-world-
  corpus-validation write-up above). `xml_support` (`src/lib.rs`) is
  accordingly a second, separately-scoped implementation - substantial
  structural overlap with the OOXML/ODF one (both are hand-rolled
  recursive-descent parsers over the same core XML grammar: entities,
  CDATA, comments, processing instructions, attributes, nesting), but a
  real and deliberate divergence in namespace handling, matching the
  same "controlled duplication across independently-gated format
  modules" precedent this project already accepts elsewhere (e.g.
  `zip_read_u16` and `CfbFile::read_u16` inside `xlsx_support` itself).

  Namespace handling here is real URI-based resolution's cheap,
  deliberately scoped stand-in: any element or attribute name containing
  a colon has everything up to and including the first colon stripped -
  no validation that the prefix was ever actually declared via an
  `xmlns:prefix="..."` binding, and no real scoping (a prefix is
  stripped the same way regardless of which element declared it, or
  whether it was ever redeclared partway through the document). Real
  namespace resolution requires tracking a stack of prefix-to-URI
  bindings as the document is descended - genuine complexity this
  project's own reader has no use for, since it never reads the resolved
  URI at all, only ever the bare local name. `xmlns`/`xmlns:*`
  attributes themselves are dropped rather than exposed as regular
  `@xmlns...` attributes, matching `xml-rs`'s own behavior (`xmltree`'s
  own underlying parsing crate, confirmed empirically) of treating them
  as namespace bindings, not attribute data.

  Depth protection became strictly better as a side effect of hand-
  rolling, not just an afterthought carried over: the *old* xmltree-
  based reader needed a separate pre-parse text scanner
  (`xml_nesting_too_deep`) specifically because `xmltree::Element::parse`
  has no recursion limit of its own (confirmed empirically: a
  50,000-level-deep adversarial document reliably stack-overflowed the
  compiled binary), and that scanner's own doc comment disclosed a real,
  narrow false-negative gap - a literal unescaped `>` inside an
  attribute value could end its tag scan early. This project's own new
  recursive-descent parser needs no equivalent pre-scan at all: it
  carries an explicit depth counter through its own real recursion and
  bails cleanly the instant it's exceeded, a strictly stronger guarantee
  than a heuristic text scan can offer, since it's tracking genuine
  parse state rather than guessing at tag boundaries from raw text.
  `xml_nesting_too_deep` is gone entirely, not kept alongside the new
  parser - the four tests that used to exercise it directly now exercise
  the new parser's own depth guard through its real public entry point
  instead, and every existing depth-related fixture and integration test
  (including the 50,000-level adversarial one) passed against the new
  parser unchanged.

  Verified two ways: a dedicated `xml_reader_matches_xmltree_output_exactly`
  test cross-checks this parser against `xmltree` itself (kept as a
  dev-only oracle, the same treatment every other replaced crate in this
  section already gets) on this project's existing fixtures plus a new
  `tests/fixtures/edge_xml_namespaces.xml` covering the exact plain/
  namespaced-element and namespaced-attribute merge described above; and,
  transiently and not committed (matching this project's usual large-
  external-corpus practice), against the same four real files this
  project's own original xmltree-based validation used - live BBC News
  and NASA RSS feeds, Apache Maven's own real `pom.xml`, and a real SVG
  icon using a *default* (unprefixed) namespace declaration, a
  meaningfully different shape from the prefixed-namespace cases above
  since it exercises elements that have no colon in their name at all.
  All four matched `xmltree`'s own output exactly, including Maven's
  `pom.xml` producing the identical 244 flattened columns this project's
  own prior validation already documented - zero hand-rolled-parser bugs
  found on real content, the cleanest large-scale real-world result of
  any hand-roll in this effort alongside `rust-ini`'s.

- **`zstd` → a hand-rolled RFC 8878 decoder - the most algorithmically
  complex hand-roll of this whole effort, and the last one needed to get
  the default build down to genuinely zero non-`std` dependencies for
  every format this project reads.** Unlike DEFLATE/gzip (already
  hand-rolled, needing only Huffman coding), Zstandard needs a second,
  independent entropy coder - FSE (Finite State Entropy / tANS) - plus an
  LZ77-style sequence-execution stage with its own three-slot
  repeat-offset state machine, layered as frame → block → literals
  section → sequences section. Every algorithmic piece was verified
  against RFC 8878's own text first, then cross-checked against the
  actual vendored C reference source inside the `zstd-sys` crate for the
  parts where the RFC's prose alone left real ambiguity:
    - **Bitstream direction.** FSE- and Huffman-coded data is read
      *backward* from a sentinel bit (the highest set bit of the buffer's
      last byte); a `BackwardBitReader` walks a single global LSB-first
      bit index downward from there. FSE table *descriptions* (the
      probability distributions themselves) are read *forward* instead -
      a second, much simpler `ForwardBitReader` - confirmed by tracing
      RFC 8878's own "0145" Huffman worked example (bytes `0x10, 0x0D`)
      by hand, bit by bit, before trusting either reader.
    - **FSE table construction.** `fse_read_ncount` (the probability-table
      parser) and `fse_build_table` (the spread-and-assign decode-table
      builder) were checked digit-for-digit against RFC 8878's own worked
      examples (its Accuracy_Log=8 probability-decoding example, and its
      Table 21 baseline/Number_of_Bits worked example) *and* against
      `FSE_readNCount_body`/`FSE_buildDTable_internal` in zstd's vendored
      `entropy_common.c`/`fse_decompress.c` - the RFC's own more manual
      "sort states, assign widths" description and the C reference's
      simpler incremental-per-symbol-counter approach were proven
      equivalent by hand before the simpler one was implemented.
    - **The predefined LL/ML/OF distributions** (RFC 8878 3.1.1.3.2.2) are
      hand-transcribed as `const` arrays, but their fully-*built* decode
      tables are also hardcoded directly from RFC 8878's own Appendix A
      (which states outright that its tables exist "to crosscheck that an
      implementation has built its decoding tables correctly") - a unit
      test builds each from its raw distribution via this project's own
      `fse_build_table` and asserts the result matches Appendix A's
      tables exactly, so the general table-builder (needed anyway for
      `FSE_Compressed` mode) gets proven correct against an independent
      source, not just self-consistency.
    - **The repeat-offset state machine** (RFC 8878 3.1.1.5) - resolving
      offset codes 0 and 1 into one of three "repeat" slots, with a
      documented but easy-to-mistranspose exception when the current
      sequence's literals length is zero - was the one place the RFC's
      own worked example (Table 18) didn't reconcile with a first attempt
      at the prose description. Rather than keep guessing at the table,
      `ZSTD_decodeSequence` in the vendored `zstd_decompress_block.c` was
      read directly: offset codes ≥2 resolve via a precomputed `OF_base`
      array that already has the RFC's "-3" folded in
      (`OF_base[code] = (1<<code) - 3`, confirmed against several code
      values by hand); codes 0 and 1 resolve through `prevOffset[]`
      indexed directly by a small computed selector (`ll0`, or
      `1 + ll0 + extrabit`), which - once traced through by hand for
      every one of its four sub-cases (code 0 with ll≠0/ll==0, code 1
      with ll≠0/ll==0) - matches the RFC's *prose* description of the
      shift-by-one exception exactly, even though it never reconciled
      with the specific numbers in the RFC's own Table 18 (left
      unresolved rather than chased further, since the C reference is the
      actual, deployed, battle-tested implementation and the real
      correctness arbiter used throughout this validation - real,
      independently-produced compressed files - is what a hand-transcribed
      table's numbers can't substitute for).
    - **A genuine, sequence-vs-FSE-internal field mix-up** was caught before
      it ever reached real-file testing: a literals-length/match-length/
      offset *value*'s own extra-bit count (`LL_bits`/`ML_bits`/the offset
      code itself) is completely separate from the FSE table entry's own
      state-transition `nb_bits`/`baseline` (used only to advance to the
      *next* FSE state) - conflating the two, an easy mistake since both
      are just "some bits associated with this table entry," was found and
      fixed by re-reading `ZSTD_decodeSequence`'s own `llBits`/`llnbBits`-
      style dual naming before it shipped.

  **Real-world corpus validation** (the same practice used for every
  other format's own validation pass, see below): every one of this
  project's 129 committed test fixtures, compressed via the real `zstd`
  CLI at three levels (1/3/19) each - 387 files total - decompresses
  byte-exact through this decoder. A purpose-built larger fixture
  (`tests/fixtures/edge_zstd_dynamic_tables.csv.zst`, 3,000 rows) is what
  actually found this decoder's one real, shipped bug: an off-by-one in
  `fse_read_ncount`'s accuracy-log recompute
  (`nbbits = bit_length(remaining - 1)` instead of the correct
  `bit_length(remaining)`) that only misbehaves when `remaining` lands
  exactly on a power of 2 - invisible on every small fixture (none of
  which happened to hit that exact boundary) and even on RFC 8878's own
  worked example (which happens not to cross a power-of-2 boundary
  either), but real and reproducible on large, real-content files, the
  same "small fixtures alone don't stress this" lesson every other
  hand-roll in this project has already hit at least once. A second, real
  discrepancy - not a bug in the decoder itself - was found by comparing
  behavior against the actual `zstd` CLI: a genuinely zero-byte `.zst`
  file was being silently treated as valid empty content, while real
  `zstd -d` correctly rejects it ("unexpected end of file"), since even
  an empty stream needs its mandatory 4-byte magic number; fixed to match.
  A 500-iteration bit-flip fuzz pass (1-20 random bit flips each, across a
  real 158 KB compressed source-code fixture) produced zero panics and
  zero out-of-bounds accesses - every corrupted input failed with a
  clean, actionable error - confirming the decoder's error handling, not
  just its happy path, holds up under adversarial input the same way
  every other hand-rolled reader in this project has already been proven
  to. Content-checksum verification (RFC 8878's optional XXH64 trailer,
  hand-rolled the same as CRC32 was for gzip) was confirmed to genuinely
  discriminate, not just be present in the code, via a deliberately
  corrupted checksum byte that's correctly rejected.
  `tests/fixtures/malformed_zstd_checksum.csv.zst` and
  `zstd_with_a_corrupted_checksum_gives_an_actionable_error_not_a_panic`
  lock this in as a permanent regression test, alongside
  `zstd_with_fse_compressed_tables_reads_correctly_end_to_end` (the
  dynamic-tables fixture, through the full CLI pipeline) and
  `zstd_reader_matches_the_zstd_crate_output_exactly` (a direct
  byte-for-byte cross-verification against the real `zstd` crate, kept as
  a dev-only oracle the same way every other hand-roll in this section
  keeps its own replaced crate around for exactly this purpose).

  Deliberately out of scope, matching this decoder's actual real-world use
  case here (decompressing whatever `.zst` file a user points this tool
  at, never producing one): dictionary support (this project's own `.zst`
  reading never needs it), and encoding of any kind.

- **`npyz` → a hand-rolled NumPy `.npy`/`.npz` reader (`npy_support`).**
  Unlike most of this list, npyz's own on-disk format is small and
  fully specified rather than algorithmically complex - the real work
  here was replacing its typed Rust API (`DType`/`TypeStr`/`Field`,
  built from a general Python-literal parser via the separate
  `py_literal` crate) with narrow, purpose-built equivalents that only
  need to understand the exact grammar `numpy.save` actually emits, the
  same "just enough, not a general evaluator" scope every other small
  parser in this project already keeps (`ini_support`, the OOXML-scoped
  half of `xml_support`). A minimal recursive-descent `PyParser` reads
  only what an NPY header dict can ever contain - a top-level `{...}`
  dict, nested `(...)`/`[...]` sequences (treated identically; NPY never
  cares which), single/double-quoted strings with backslash escapes,
  `True`/`False`, and signed integers - verified against four real
  `numpy.save` outputs inspected byte-for-byte (a plain 1D array, a
  structured/record array, a Fortran-order 2D array, and a record field
  with its own fixed-size sub-array shape, e.g.
  `('vec', '<f4', (3,))`) rather than assumed from the NPY format spec's
  prose alone. `TypeStr` parsing (endianness character + type character +
  byte width, with `U`'s own byte-width-is-4×code-point-count rule) and
  the record-dtype-from-a-list-of-2/3-tuples conversion were checked
  field-by-field against npyz's own `type_str.rs`/`header.rs` before being
  trusted, the same "verify against source" discipline as every other
  hand-roll in this file - not just re-derived from the spec and assumed
  correct.

  `.npz` reuses `zip_support::ZipArchive` (see that module's own entry
  above) rather than a second ZIP reader or the `zip` crate npyz's own
  `npz` feature depended on - a real simplification this hand-roll
  enabled, since `xlsx` and `npy` are independently-toggleable features
  that both only ever needed a small, generic "open by name, decompress,
  CRC-check" ZIP reader with no format-specific divergence between them
  (unlike the deliberately *duplicated* OOXML-scoped and general-purpose
  XML parsers, which do genuinely disagree on namespace handling - see
  that pair's own entry above for why duplication was the right call
  there and sharing is the right call here). `ZipArchive` itself moved
  out of `xlsx_support` into a new `zip_support` module gated
  `#[cfg(any(feature = "xlsx", feature = "npy"))]` so either feature
  alone still compiles it without requiring the other.

  Verified two ways: dedicated cross-verification tests
  (`npy_reader_matches_the_npyz_crate_output_exactly`,
  `npz_reader_matches_the_npyz_crate_output_exactly`) compare this
  reader's output against `npyz` itself (kept as a dev-only oracle, the
  same treatment every other replaced crate in this section already
  gets) on this project's own fixtures plus a new
  `tests/fixtures/edge_npy_big_endian_and_subarray.npy` - covering two
  real numpy shapes with zero prior test coverage in this project, found
  while auditing the new reader against npyz's own source: a non-native
  (`>`) byte order (no existing fixture used one) and a fixed-size
  sub-array field (`DType::Array` nested inside a `DType::Record` - no
  existing fixture had one either); and, transiently and not committed
  (matching this project's usual real-world-corpus practice), against
  real scikit-learn-bundled datasets (Iris as a structured array, the
  Diabetes dataset as a plain 2D array, Wine via `np.savez`), a
  `savez_compressed`-produced archive (genuinely DEFLATE-compressed
  `.npz` entries, not stored), a big-endian array, and Unicode-string and
  fixed-width-byte-string arrays - all matched the `npyz` oracle exactly,
  and a 600-file bit-flip fuzz pass (300 each against a real `.npy` and a
  real `.npz`) produced zero panics.

- **`rmpv`/`rmp` → a hand-rolled MessagePack decoder (`msgpack_support`).**
  MessagePack's own wire format (msgpack.org's spec) is small and
  completely specified by one table - `rmp`'s own `marker.rs`, checked
  directly rather than recalled from memory, gives every marker byte's
  exact meaning in one place (fixint/fixmap/fixarray/fixstr's bit-packed
  ranges, the `0xc0`-`0xdf` fixed-purpose bytes, and the big-endian
  multi-byte length/value encodings) - so this hand-roll was mostly
  mechanical, a single `match` on the marker byte. The hand-rolled
  `Value` enum deliberately isn't a byte-for-byte port of `rmpv::Value`:
  integers collapse to a plain `Int(i64)` with a separate `UInt(u64)`
  used only for the one case that genuinely can't fit `i64` (a `uint64`
  marker whose value exceeds `i64::MAX`), mirroring the
  `as_i64().or_else(as_u64())` fallback every call site in this project's
  own `msgpack_value_to_json` already used - so the *behavior* matches
  exactly without needing `rmpv::Integer`'s own richer internal
  representation.

  Two adversarial-safety details were carried over deliberately, not
  independently discovered but *confirmed* by reading `rmpv`'s own
  decoder before trusting the port: a string/binary length field
  (`str32`/`bin32`'s length is a full `u32`) reads via
  `Read::take(len).read_to_end(&mut buf)` with only a 64 KiB
  pre-allocation cap, so a few bytes claiming gigabytes can't force a
  huge allocation before any real data backs it up - and, more
  significantly, `read_array`/`read_map` build their `Vec` with `.push()`
  in a loop rather than `(0..len).map(...).collect()`, because the latter
  would let an attacker-controlled `array32`/`map32` length (again, a
  full `u32`) size an eager allocation via the iterator's own size hint
  *before* a single element is decoded. This is a real, previously-fixed
  issue in this exact ecosystem, not a theoretical one - `rmpv`'s own
  `read_array_data`/`read_map_data` carry an identical fix with a comment
  linking a GitHub issue (3Hren/msgpack-rust#151) recording the original
  report. Both were verified as still closed in the new code, not just
  copied on faith: a handful of bytes claiming a `u32::MAX`-element
  array, string, or map each fail cleanly with a peak memory footprint
  under 1 MB (measured, not assumed).

  **Real-world/adversarial testing found one genuine bug, in the deeper
  pipeline this decoder feeds into, not in the decoding itself.** A
  MessagePack-decoded `serde_json::Value` tree never passes through
  `serde_json`'s own parser, so it never benefits from that parser's
  built-in recursion limit (the protection every plain `.json`/`.jsonl`
  file gets for free, confirmed directly: feeding the equivalent
  1-key-per-level nesting as JSON *text* fails cleanly at parse time with
  serde_json's own "recursion limit exceeded", well before reaching
  `profile_json_path` at all). `rmpv::decode::MAX_DEPTH` is 1024, and this
  project's own first draft matched it exactly on the theory that
  swapping decoders shouldn't change what depth a file is willing to
  accept - but real testing (a hand-built, genuinely 900-level-deep
  MessagePack structure, since Python's own `msgpack` packer recurses
  and hits *its own* limit before producing anything deeper) found a real
  stack overflow through the *compiled binary itself*, not just a unit
  test - confirmed to be a debug-build-specific stack-frame-size issue,
  not a logic bug (the identical structure decodes correctly in a
  `--release` build all the way past 1024, where the depth guard then
  correctly and cleanly rejects it) - but `cargo test` and a plain
  `cargo build`/`cargo run` both default to the debug profile, so this
  was a real, reachable gap, not a hypothetical one. Binary-searching the
  actual crash boundary in a debug build placed it between 700 and 900
  levels - and independently, `ciborium` (at the time still a real
  dependency, for this project's own CBOR reader - it's a dev-only
  cross-verification oracle now, see below) defaults to a 256-level
  recursion limit for exactly this reason, with its own doc comment
  reading "Set a high
  recursion limit at your own risk (of stack exhaustion)!" - real,
  independent corroboration this is a known risk class for this shape of
  recursive decoder, not something specific to this project's own code.
  `MAX_DEPTH` was lowered to 256 to match, giving comfortable margin
  under the empirically found danger zone while remaining far deeper than
  any legitimate MessagePack document would plausibly nest.
  `tests/fixtures/malformed_deeply_nested.msgpack` (50,000 levels, hand-
  built the same way the crash-reproducing fixture was, matching the
  scale of this project's own `malformed_deeply_nested.xml`) and
  `deeply_nested_msgpack_fails_cleanly_instead_of_a_stack_overflow` lock
  the fix in as a permanent regression test, run through the compiled
  binary rather than in-process specifically because that's how the
  original crash was actually reproduced.

  Verified two ways: `msgpack_reader_matches_the_rmpv_crate_output_exactly`
  cross-checks this decoder against `rmpv` itself (kept as a dev-only
  oracle, the same treatment every other replaced crate in this section
  already gets) on this project's existing fixtures plus a new
  `tests/fixtures/edge_msgpack_wide_markers.msgpack` - this project's
  existing MessagePack fixtures are all small enough to only ever
  exercise the fix-sized marker ranges (fixstr/fixarray/fixmap/fixint),
  so the wider str8/str16, array16, map16, bin8, and the `uint64`-
  exceeding-`i64::MAX` case had zero prior coverage, found the same way
  the big-endian/sub-array gaps were found while auditing the NumPy
  reader against its own predecessor's source; and, transiently and not
  committed (matching this project's usual real-world-corpus practice), a
  500-record synthetic dataset exercising nested maps/arrays/negative
  integers/large integers together, a `str16`/`array16`/`map16`-forcing
  document, an explicit `uint64` beyond `i64::MAX`, `bin8`/`bin16` binary
  payloads, and an `f32`-forced float - all matched the `rmpv` oracle
  exactly - plus a 400-file bit-flip fuzz pass against the 500-record
  dataset, zero panics.

- **`toml` → a hand-rolled TOML parser (`toml_support`).** The largest
  hand-roll in this section by grammar surface, not by algorithmic
  complexity - TOML's on-disk format is plain, well-specified text, but
  correctly implementing its *redefinition* rules (which key/table paths
  may be extended, and by which of dotted-keys vs. `[header]` vs.
  `[[header]]`, and in which order) turned out to be considerably subtler
  than the tokenizing itself, and got the rules wrong on a first read of
  the spec's own prose - see below. Bridges straight to `serde_json::Value`
  like `serde_norway`'s YAML replacement did (no intermediate `toml::Value`
  stand-in, since there's no behavior of the old dependency worth
  preserving beyond "produces the right JSON shape"), except for the
  *document-structure* layer (`[header]`/`[[header]]`/dotted-key
  resolution), which needs its own small tree type (`TomlNode`/
  `TomlTable`) carrying two extra bits of state per table beyond its
  entries.

  **The redefinition rules needed toml-test's own fixtures to get right,
  not just the spec text.** A first reading of the spec's prose
  ("dotted keys create tables... the `[table]` form can be used to define
  sub-tables within tables defined via dotted keys") led to implementing
  a single `explicit: bool` per table, closing it to *both* further
  dotted-key extension *and* `[header]` redefinition once set - which
  is wrong, confirmed by toml-test's own `append-with-dotted-keys-*`
  fixtures and, on a closer second read, by the spec's own worked example
  immediately preceding that sentence (`[fruit]` / `apple.color = "red"` /
  `apple.taste.sweet = true` / commented-out `# [fruit.apple]  # INVALID`)
  - the commenting-out convention used throughout the spec for "do not do
  this" examples was misread the first time as showing valid syntax. The
  real rule needs *two* independent flags: `via_header` (set only by
  `[header]`/`[[header]]`, closes the table to *dotted-key* traversal from
  any later statement, but not to more header-based sub-tables nested
  under it - the standard "supertable" pattern) and `dotted_owned` (set by
  *any* dotted-key statement touching the table, closes it to a *later*
  `[header]` redefinition, but never to more dotted-key extension - `a.b`
  can always be extended by further `a.b.x = ...` statements, a real and
  common pattern the spec's own worked example relies on). Both flags gate
  the same header-redefinition check (`via_header || dotted_owned`); only
  `via_header` gates the dotted-key-traversal check. Every
  `append-with-dotted-keys-*`/`redefine-*`/`duplicate-key-*` fixture in
  toml-test - the ones that actually exercise this interaction - passes
  with this two-flag model; the single-flag version failed several of
  them.

  **Multi-line string closing needed the same "verify against the
  corpus, not just the prose" treatment.** A run of quote characters at
  the end of a multi-line string can include up to 2 *literal* quotes
  immediately before the real 3-quote closing delimiter (`""""` closes as
  "1 literal quote + delimiter", per the spec's own `str4`/`str5`
  examples) - a first implementation generalized this as "however long
  the run, the last 3 close and everything before is literal," which
  wrongly *accepts* toml-test's own `multiline-quotes-01` invalid fixture
  (a run of exactly 6 quotes, which the spec intends as unrepresentable:
  the first 3 would already form a valid close, leaving 3 dangling quotes
  with nothing to attach to). Fixed by capping the literal-quote
  allowance at 2 (a run of 6+ is a hard error) - verified against
  toml-test's own `string/multiline-quotes.toml` (the positive case, runs
  of 4 and 5) and `multiline-quotes-01.toml` (the negative case, a run of
  6) together, not just whichever one was checked first.

  **Targets TOML 1.1.0** (matching the `toml = "1.1.4+spec-1.1.0"` crate
  being replaced), which relaxes several 1.0.0 rules: optional seconds in
  local time/datetime values (`13:37`, not just `13:37:00`), newlines and
  a trailing comma inside inline tables (previously single-line-only with
  no trailing comma), and two new string escapes (`\e` for ESC, `\xHH`
  for the first 256 code points). Datetime values are parsed into a small
  structured representation and *re-serialized* to match
  `toml_datetime::Datetime`'s own `Display` impl exactly (checked
  directly against its source, not assumed) rather than kept as the
  original substring - the reference crate always normalizes the
  date/time separator to `T` regardless of whether the source used a
  space (RFC 3339 permits both), and right-trims trailing zeros from
  fractional seconds, both of which a verbatim substring copy would get
  wrong for the cross-verification oracle test to catch.

  **Real-world/adversarial testing found the same class of stack-safety
  gap this pass already knew to check for** (having just found it in
  MessagePack's own decoder): TOML's array and inline-table grammar
  recurses with no depth limit of its own, and a hand-built
  `[[[...]]]`-nested array genuinely stack-overflowed a debug build
  somewhere between 5,000 and 10,000 levels - deeper than MessagePack's
  own danger zone (different recursion shape, lighter per-frame cost),
  but real and reachable all the same, since `cargo test`/`cargo run`
  both default to the debug profile that actually exhibits it. Capped at
  512 (`MAX_TOML_DEPTH`), matching this project's own XML depth guard for
  the same "comfortable margin, far deeper than any real document would
  nest" reasoning.

  Verified three ways: **(1)** the full `toml-lang/toml-test` conformance
  suite, filtered to exactly the files that list applies to a 1.1.0
  parser (`tests/files-toml-1.1.0`, itself part of the suite) rather than
  the full valid/invalid directories, which mix in 1.0.0-only fixtures
  this parser correctly disagrees with (e.g. the 1.0.0 suite marks
  optional-seconds datetimes and inline-table trailing commas as
  *invalid*, which 1.1.0 - and this parser - correctly accept) - 220/220
  valid files accepted, 494/494 invalid files rejected, zero panics.
  **(2)** `toml_reader_matches_the_toml_crate_output_exactly` cross-checks
  this parser against the real `toml` crate (kept as a dev-only oracle,
  the same treatment every other replaced crate in this section already
  gets) on this project's own fixtures plus a new
  `tests/fixtures/edge_toml_v1_1_features.toml` (the 1.1.0 features
  above, all with zero prior coverage in this project's fixtures); and,
  transiently and not committed (matching this project's usual real-
  world-corpus practice), against 41 real `Cargo.toml` files pulled from
  this machine's own crates.io registry cache plus this project's own -
  all matched the `toml` crate's output exactly, zero panics. **(3)** a
  400-file bit-flip fuzz pass against a real fixture, zero panics.
  `tests/fixtures/malformed_deeply_nested.toml` (50,000 levels, matching
  the scale of this project's other `malformed_deeply_nested.*`
  fixtures) and `deeply_nested_toml_fails_cleanly_instead_of_a_stack_overflow`
  lock the depth-guard fix in as a permanent regression test, run through
  the compiled binary rather than in-process, matching how the original
  crash was actually reproduced.

- **`ciborium` → a hand-rolled CBOR decoder (`cbor_support`).** RFC 8949's
  own byte format is a single small table, the same shape as MessagePack's
  - verified directly against `ciborium-ll`'s own `hdr.rs`/`dec.rs`
  (`pull_title`), not recalled from memory: an initial byte splits into a
  3-bit major type (0-7) and a 5-bit "additional info" that's either the
  value itself (0-23), a length-prefixed follow-on read (24/25/26/27 mean
  1/2/4/8 more big-endian bytes), reserved (28-30), or "indefinite length"
  (31). `read_value`/`read_value_from` are split the way they are
  specifically because a generic `Read` has no peek/pushback: decoding an
  indefinite-length array/map/bytes/text has to read the next byte to check
  for the `0xFF` break marker, and - if it isn't one - feed that
  already-consumed byte back into `read_value_from` rather than reading a
  fresh one.

  A genuinely different wire format from MessagePack under the surface
  similarity, in three specific ways that shaped the implementation:
    1. **Wider integers.** CBOR's own integer range is asymmetric and wider
       than `i64` on *both* ends (an unsigned major-type-0 value up to
       `u64::MAX`, a negative major-type-1 value down to `-1 - u64::MAX`) -
       confirmed directly against `ciborium::value::Integer`'s own internal
       `i128` representation (and its own test data,
       `neg!(-18446744073709551616)` round-tripping through raw bytes
       `3bffffffffffffffff`) rather than assumed, so `cbor_support::Value::Integer`
       is `i128`-based too, preserving the old ciborium-based reader's own
       already-correct `i64::try_from(..).unwrap_or_else(|_| i128::from(..).to_string())`
       overflow-to-string fallback exactly.
    2. **Real indefinite-length chunking** (RFC 8949 §3.2.3), a legitimate
       encoding no MessagePack marker has an equivalent for: an
       indefinite-length bytes/text value is a sequence of *definite*-length
       chunks of the *same* major type, concatenated, terminated by the
       break byte - a chunk of the wrong major type is a hard, disclosed
       error, matching the spec's own prohibition and verified directly
       against `ciborium`'s own `deserialize_byte_buf`/`deserialize_string`.
       UTF-8 is validated once over the fully-assembled text bytes, and -
       deliberately unlike MessagePack's looser hex-dump-on-invalid-UTF8
       fallback - invalid UTF-8 in a CBOR text item is a hard error, matching
       both RFC 8949's own requirement and `ciborium`'s confirmed behavior
       (`core::str::from_utf8`, propagated as an error, not lossily
       recovered).
    3. **Major type 7's mixed grab-bag** (booleans, null, "undefined",
       unassigned simple values, and three float widths sharing one major
       type) needed its own research pass on how `ciborium::Value` -
       which has no dedicated `Simple`/`Undefined` variant at all -
       represents each case, since the old reader's oracle behavior had to
       be matched exactly. Confirmed by reading `ciborium`'s own
       deserialization dispatch (`de/mod.rs`): `false`/`true` map to `Bool`,
       and - the one genuinely non-obvious finding - both `null` (info 22)
       *and* `undefined` (info 23) collapse to the identical `Value::Null`,
       routed through the same `deserialize_option`/`visit_none` path
       internally. Any *other* simple value (an unassigned info 0-19, or an
       out-of-range byte following the info-24 escape) is a hard decode
       error in `ciborium` (`Err(h.expected("known simple value"))`), not a
       silent fallback - `cbor_support` matches this exactly rather than
       guessing at a value for an encoding CBOR itself leaves undefined.
       Half-precision (binary16) floats (info 25) need their own
       conversion with no existing dependency to lean on (the `half` crate
       isn't otherwise used anywhere in this project, and adding it would
       be a new dependency contrary to the point of this hand-roll) -
       `f16_to_f64` converts via plain floating-point arithmetic rather
       than bit manipulation, hand-verified against eight known reference
       bit patterns (1.0, 2.0, -2.0, +inf, -inf, NaN, the smallest
       subnormal at 2^-24, the smallest normal at 2^-14) before being
       trusted.

  Tag handling (major type 6) was checked, not assumed, to need no special
  casing: `ciborium::value::de` only special-cases specific tags (bignum,
  etc.) when deserializing a `Value` *into some other target type* - when
  the target type *is* `Value` itself, every tag decodes uniformly
  (`Value::Tag(tag, Box::new(inner))`) regardless of its number, confirmed
  directly in its source. `cbor_support` does the same, and `value_to_json`
  keeps the old reader's own best-effort JSON rendering
  (`{"tag(N)": <inner>}`) unchanged for oracle compatibility.

  `MAX_DEPTH` (256) was set from the start to match `ciborium`'s own
  documented default recursion limit, rather than discovered after a crash
  the way MessagePack's was - by this point in the dependency-removal
  effort the debug-build stack-safety risk class (a hand-rolled decoder
  that bridges to `serde_json::Value` without ever passing through
  `serde_json`'s own parse-time recursion guard) was already known from
  the MessagePack and TOML hand-rolls, so this one was designed defensively
  up front. Verified empirically anyway, not just assumed safe by
  design: a hand-built 50,000-level-deep definite-length array
  (`tests/fixtures/malformed_deeply_nested.cbor`) fails cleanly on a debug
  build with no crash, and a boundary check (255 levels succeeds, exactly
  256 fails) confirmed the guard fires precisely where intended.

  Verified two ways: `cbor_reader_matches_the_ciborium_crate_output_exactly`
  cross-checks this decoder against `ciborium` itself (kept as a dev-only
  oracle, the same treatment every other replaced crate in this section
  already gets) on this project's existing fixtures; and, transiently and
  not committed (matching this project's usual real-world-corpus practice,
  via Python's independent `cbor2` library), a 20-record realistic dataset
  mixing negative/positive integers, floats, nested maps/arrays, byte
  strings, and a tag (date-time), plus dedicated hand-built-bytes fixtures
  for indefinite-length arrays/maps/bytes/text, integers beyond `i64`'s
  range on both ends, and half-precision floats - every one matched the
  expected values by hand before being trusted, and three of these
  (indefinite-length chunking, the `i128` integer range, and half-precision
  floats) are now permanent fixtures/tests
  (`edge_cbor_indefinite_length.cbor`, `edge_cbor_big_integers.cbor`,
  `edge_cbor_float16.cbor`) since none of them had any prior coverage even
  under the old ciborium-based reader. A 500-iteration bit-flip fuzz pass
  against the realistic dataset produced zero panics and zero hangs -
  every corrupted input either decoded successfully by coincidence or
  failed with a clean, actionable error.

- **`regex` → hand-rolled forward-scanning parsers (`weblog_support`/
  `syslog_support`).** The one dependency in this whole effort that never
  needed a general-purpose engine in the first place: `weblog`/`syslog`
  only ever construct a small, fixed number of hardcoded patterns (never a
  user-supplied or dynamically-built regex), so replacing `regex::Regex`
  meant writing purpose-built parsers for those specific grammars, not a
  general regex engine - a much smaller scope than every other hand-roll
  in this section, closer in spirit to `csv`'s hand-rolled state machine
  than to a from-scratch reimplementation of `regex` itself.

  Every field in all four patterns (Common Log, Combined Log, the nested
  `"METHOD path PROTOCOL"` request, RFC 5424) is delimited by a literal
  character, a fixed-width run, or an unambiguous dash-vs-something
  choice - so a single left-to-right scan (read a token, expect a literal,
  repeat) reproduces each pattern exactly with no backtracking required at
  all. `\d{3}` immediately followed by a literal space doesn't even need
  special handling for "what if there's a 4th digit": reading exactly 3
  digits and letting the *next* `expect_char(' ')` call reject a 4th digit
  in place reproduces the regex's own greedy-with-no-shorter-backtrack
  behavior for that specific shape - confirmed by reasoning through why
  `\d{3}` (fixed count, not a range) has no shorter alternative to
  backtrack to, not assumed. `<(\d{1,3})>`, by contrast, genuinely does
  need its explicit cap respected as a hard boundary (not "read digits
  then let the next check reject"): the group literally cannot consume a
  4th digit as part of itself regardless of what follows, so
  `read_digits_capped` enforces the max directly.

  **RFC 3164's `([^:\[]+?)(?:\[(\d+)\])?:` looked like it would need real
  backtracking (a non-greedy quantifier plus a trailing optional group),
  and turned out not to.** TAG's own character class already excludes `:`
  and `[` outright - not just "avoided while greedy," genuinely
  unable to consume either - so its true end is a hard structural
  boundary (the first `:` or `[` encountered scanning forward), not
  something a backtracking search has to discover by trial and error.
  Landing on `[` *requires* the bracket-digits-close pattern to fully
  match right there, with no fallback: TAG cannot extend past the `[` to
  try a different split point if the bracket doesn't parse cleanly, so a
  malformed bracket at that position fails the whole line, matching the
  regex's own lack of any viable backtrack there. This was reasoned
  through carefully before being trusted (not just implemented and hoped
  for) precisely because it's the one place in this hand-roll where
  getting the backtracking-equivalence argument wrong would have been
  easy to miss in testing - real syslog tags are simple enough that a
  subtly-wrong implementation could still pass on ordinary input.

  Verified two ways: **(1)**
  `weblog_reader_matches_the_regex_crate_output_exactly` and
  `syslog_reader_matches_the_regex_crate_output_exactly` cross-check both
  parsers against the real `regex` crate (kept as a dev-only oracle, the
  same treatment every other replaced crate in this section already gets)
  on this project's existing fixtures, including the trickiest real cases
  already on file - RFC 3164 with no `<PRI>` prefix, a tag containing a
  space (`"syslogd 1.4.1"`), a message with embedded colons and brackets
  (`"[12345.678] eth0: link up"`), RFC 5424 with and without a numeric UTC
  offset. **(2)** transiently and not committed (matching this project's
  usual real-world-corpus practice), against the exact same two real
  files this project's own prior real-world validation pass already used
  for these formats (see the "tenth pass" entry above) - `loghub`'s real
  1,999-line `Linux_2k.log` (production `/var/log/messages` excerpt) for
  RFC 3164, and Elastic's real 10,000-line Apache Combined Log dataset -
  both re-fetched fresh rather than assumed unchanged. Every RFC 3164 line
  matched the `regex` oracle exactly; the Apache dataset matched on all
  9,999 well-formed lines and failed on the *same* single line both times
  (line 8899, a literal missing closing quote on the user-agent field -
  genuine pre-existing data corruption, not a parser disagreement,
  confirmed identical to this project's own prior documented finding for
  this exact file). **(3)** a 1,200-line randomized-mutation fuzz pass
  (character insertion/deletion/replacement/swap applied to one baseline
  line per grammar, 300 mutations each) compared *both* parsers' verdicts
  on every mutated line - not just "does it panic," but "do the two
  parsers agree on match-or-no-match, and on every extracted field when
  they do" - with zero disagreements across all 1,200 cases, and
  separately zero panics/hangs confirmed via the compiled binary directly
  on the same corpus.

- **`dbase` → a hand-rolled reader (`dbase_support`).** Unlike DuckDB
  (still declined - see "No DuckDB" in the Known limitations section
  below), dBase's own on-disk format turned out genuinely simple to hand-
  roll once actually read rather than assumed complex by association with
  "a database format": a fixed 32-byte header, a fixed 32-byte-per-field
  descriptor table (count derived arithmetically from the header's own
  declared offset to the first record, not a scan for the conventional
  `0x0D` terminator byte - which is read but, matching the `dbase` crate's
  own explicit choice, never actually checked against that value), and
  fixed-length ASCII/binary records with a single leading deletion-flag
  byte. Verified field-by-field against the `dbase` crate's own
  `header.rs`/`field/mod.rs`/`field/types.rs`/`reading.rs`/`file.rs`
  rather than assumed from a spec summary - this surfaced several
  behaviors worth calling out because they're easy to get wrong by
  reasoning from "how would I design this" instead of reading the actual
  crate:
    1. **The record's real on-disk size is recomputed from the field
       table's own summed lengths, and the header's own separately-stored
       record-length field is read but never trusted** - confirmed
       directly in `open_dbase`'s own comment ("Some files seem not to
       include the DELETION_FLAG_SIZE into the record size, but we rely on
       it"). This reader does the same recomputation, not a shortcut that
       happened to look equivalent.
    2. **A DateTime field's on-disk representation is a Julian Day Number
       plus a milliseconds-since-midnight word, not this project's own
       Unix-epoch-day convention** - but the two are related by exactly
       one fixed, well-known constant (JDN 2,440,588 is 1970-01-01 itself,
       confirmed directly against the `dbase` crate's own
       `Date::to_unix_days`), so `dbase_support` reuses this project's
       already-verified `civil_from_days` after one subtraction, rather
       than re-deriving the crate's own separate Julian-day arithmetic
       (Howard Hinnant's algorithm proving out again, the same way it
       already did for Excel's 1900-epoch date serials).
    3. **Text decoding is genuinely limited in the exact same way the
       `dbase` crate's own *default* build already is, not a new gap this
       hand-roll introduces.** A dBase file's header carries a code-page
       marker byte; correctly decoding any of the ~20 *named* legacy
       single-byte code pages (CP437, CP1252, CP932, ...) needs a real
       per-codepage byte-to-codepoint table, which the `dbase` crate only
       provides behind two *optional* features (`yore`/`encoding_rs`) -
       and this project's own prior `Cargo.toml` entry for the crate never
       enabled either. Confirmed directly in `CodePageMark::to_encoding`
       (`header.rs`): without those features, every named code page
       resolves to `None`, and `open_dbase` hard-errors with
       `UnsupportedCodePage` before a single record is ever read - only
       the UTF-8 marker (strict) and the undefined/unrecognized-byte case
       (lossy) ever actually worked. `dbase_support` reproduces this exact
       boundary rather than "fixing" it into a bigger hand-roll than
       verification could support - a real, disclosed limitation
       inherited faithfully, not silently narrowed further or quietly
       widened without the codepage tables to back it up. **A later pass
       added those tables** (`codepage_support`, below): every
       single-byte code page a dBase mark names now decodes, and only the
       double-byte East Asian pages (932/936/949/950) and the two DOS
       pages with no public table (895 Kamenicky, 620 Mazovia) still
       refuse.
    4. **Memo fields (external `.dbt`/`.fpt` files) started as a
       disclosed error** for want of a fixture, and a later pass reads
       them (`MemoFile`). The layout comes from the header version byte,
       as in the crate's `Version::supported_memo_type` (FoxBase/FoxPro
       2/Visual FoxPro use `.fpt`, dBase III/IV `.dbt`; any other version
       with an `M` field uses whichever sibling exists), and the memo file
       is found next to the `.dbf` in either case. A record's block number
       is ten ASCII digits, or a 4-byte little-endian integer in a 4-byte
       Visual FoxPro field; block 0 or blanks mean no memo. `.fpt` blocks
       carry a big-endian type/length header (block size is big-endian at
       offset 6); dBase IV blocks carry `FF FF 08 00` plus a length that
       counts its own 8 bytes; dBase III text runs block after block to a
       0x1A terminator - the crate reads only one 512-byte block there,
       truncating any longer memo, which is why the fixtures aren't in its
       oracle comparison. Memo text decodes through the file's code page
       and is capped at 64 MiB per value. Verified against files the
       `dbf` Python package wrote (dBase III, FoxPro 2, Visual FoxPro,
       each with a 1,119-byte memo spanning blocks, a short non-ASCII
       memo, and an empty one); the dBase IV file is hand-built from the
       published layout, since no available tool writes one. The FoxPro 2
       file surfaced a second real gap: FoxPro 2 writers also put the
       263-byte Visual FoxPro backlink after the field descriptors, so the
       descriptor count computed from the header offset read eight
       phantom fields and failed on the first; descriptors are now read
       until their 0x0D terminator, with the offset only an upper bound.
       A missing memo file is a clear error naming the path it looked for.
    5. **`trim_field_data`'s one real quirk was worth preserving exactly,
       not smoothing over**: its leading/trailing-space scan stops dead at
       the *first* NUL byte encountered anywhere in a field (not just a
       trailing one), so content after an embedded NUL is silently
       excluded - confirmed directly in the crate's own implementation,
       including the fact that only the `BeginEnd` trim variant (the
       crate's own default, and the only one this project's code ever
       uses) actually needs implementing.

  Verified two ways: **(1)**
  `dbase_reader_matches_the_dbase_crate_output_exactly` cross-checks this
  reader against the real `dbase` crate (kept as a dev-only oracle, the
  same treatment every other replaced crate in this section already gets)
  on this project's existing fixtures. **(2)** transiently and not
  committed (matching this project's usual real-world-corpus practice,
  re-fetched fresh rather than assumed unchanged), against the same real
  US Census Bureau TIGER/Line shapefile's `.dbf` component this project's
  own prior real-world validation pass already used (see the "eleventh
  pass" entry above) - 56 real state/territory records, zero panics,
  matching the `dbase` crate's output exactly via the same oracle test,
  and reproducing the identical FIPS-leading-zero and declared-`f64`-but-
  really-`i64` land/water-area findings that prior pass already
  documented. A 500-iteration bit-flip fuzz pass against that same real
  file produced zero panics and zero hangs. Four scenarios this project's
  existing fixtures never exercised - a soft-deleted record, genuine
  multi-byte UTF-8 field content, a named-code-page file (a disclosed
  error), and a Memo-field file (also a disclosed error) - are now
  permanent fixtures/tests (`edge_dbase_deleted_records.dbf`,
  `edge_dbase_unicode.dbf`, `malformed_dbase_unsupported_codepage.dbf`
  (since renamed `edge_dbase_cp1252_marked_ascii.dbf`, when named code
  pages started decoding),
  `malformed_dbase_memo_field.dbf`), the first two additionally verified
  against the real `dbase` crate via the same oracle before being trusted.

- **Single-byte code pages (`codepage_support`), shared by dBase and
  SAS7BDAT.** 50 tables of 256 entries - the DOS pages (437, 737, 775,
  850, 852, 855, 857, 858, 860-866, 869, 720), windows-874/1250-1258,
  ISO-8859-2..16, KOI8-R/U, and the Mac pages - generated from Python's
  own codec tables and checked byte for byte against encoding_rs for the
  27 it implements (`tables_match_encoding_rs_where_it_has_the_encoding`;
  `encoding_rs` is a dev-only oracle, already in the dev graph through
  `sas7bdat`). That check found three places Python's tables and the
  WHATWG standard encoding_rs follows differ, and the tables follow
  WHATWG: windows-* pages map an undefined byte in 0x80-0x9F to the C1
  control of the same value but U+FFFD above it, windows-1255 assigns
  0xCA (U+05BA), and WHATWG's koi8-u is KOI8-RU (0xAE/0xBE are ў/Ў). The
  dBase mark-to-page table is the `dbase` crate's own, extended with the
  rest of the Visual FoxPro list the `dbf` Python package records (0x26
  Russian OEM, 0xCC Baltic, the Mac marks); fixtures in CP1252, CP866,
  and CP437 were written with that package. SAS resolves its encoding
  names the way encoding_rs does where encoding_rs knows them (ISO-8859-9
  is windows-1254, ISO-8859-11 and CP874 are windows-874, MACUKRAINE is
  x-mac-cyrillic); for the DOS and other Mac pages the reference crate
  falls back to UTF-8, while this reader uses the real page. All 29
  readable files in pandas' own SAS test corpus now read (the 4 that used
  to refuse declare ISO-8859-15 or WINDOWS-1251), and every string sample
  matches pandas' own decode except `test16.sas7bdat`, which declares
  ISO-8859-1 over UTF-8 bytes - the same mojibake the reference crate
  produces. `sas7bdat_pandas_windows1251.sas7bdat` (pandas' `datetime`
  fixture, BSD-3) is vendored as a regression test.

- **`dta` → a hand-rolled reader (`stata_support`).** The largest hand-roll
  in this whole effort by scope, not by algorithmic complexity - Stata's
  own `.dta` format has been revised 18 times (releases 102-119, the
  `dta` crate's own documented ReadStat-derived range) across two
  genuinely different container shapes (a fixed binary layout for
  102-116, an XML-tagged layout for 117+), with real byte-width changes
  to variable names, display formats, and variable labels scattered
  across that history. Verified field-by-field against the `dta` crate's
  own `release.rs` (every version-dependent field width lives there as
  one clean comparison table, not scattered through the reader), rather
  than assumed from a spec summary - this is the same
  "read the actual crate before implementing" discipline as every other
  hand-roll in this section, just applied across a much wider version
  matrix than any format tackled here before.

  Several things worth calling out, each confirmed by reading the crate's
  own source rather than inferred from the format's reputation:
    1. **This project's usage never needs 23 of the crate's own 90-plus
       source files** - `columns_from_stata` only ever reads a header, a
       schema, and records, never writing, never the separate `.dct`
       dictionary format, never async I/O, never value labels or
       characteristics *content* (only their byte *extent*, to skip past
       them), and originally never strL *resolution* (a later pass added
       it - see the Architecture section's Stata entry). Scoping to exactly this usage surface - rather than porting
       the crate wholesale - is what kept an otherwise 18-release format
       tractable to hand-roll at all.
    2. **Missing-value detection never needs the crate's own 27-variant
       `MissingValue` enum.** This project's `raw_values` already treats
       every missing value identically (`None`, filtered out) regardless
       of *which* of Stata's 27 missing codes (`.`, `.a`-`.z`) a value
       carries - so `stata_support` only ever needs a boolean "is this
       value missing," derived directly from each numeric type's own
       range/bit-pattern check (verified against the `dta` crate's
       `stata_byte.rs`/`stata_int.rs`/`stata_long.rs`/`stata_float.rs`/
       `stata_double.rs`, each carrying its own precise sentinel table).
       Double's own history is the most intricate of the five: V104/V105
       used the exact bit pattern `0x54C0_0000_0000_0000` (2^333) as system
       missing - a value that falls *inside* the normal valid `f64` range,
       so it must be matched exactly rather than range-checked - while
       V106-112 switched to "any positive value above pandas' own
       `OLD_VALID_RANGE` maximum," and 113+ moved to reserved NaN bit
       patterns. All three eras are handled, not just the modern one.
    3. **A DTA `DateTime` field's on-disk value is a Julian Day Number
       plus a milliseconds-since-midnight word - the same underlying
       problem this project's dBase hand-roll already solved, and the
       same fix applies again**: JDN 2,440,588 is 1970-01-01, so
       subtracting that constant and reusing `civil_from_days` sidesteps
       porting the crate's own separate Julian-day arithmetic a second
       time in the same session.
    4. **Pre-118 files decode text as Windows-1252, and - unlike dBase's
       ~20 named legacy codepages, which needed a disclosed
       "unsupported" boundary - this needed no equivalent gap at all.**
       Stata only ever has this one legacy single-byte encoding to
       support (verified directly against `encoding_rs`'s own `data.rs`
       table, the same crate the `dta` dependency itself already used for
       this), so `stata_support` embeds that exact 128-entry table
       instead. The one genuinely non-obvious detail, also confirmed
       against the source rather than assumed: five bytes with no real
       windows-1252 assignment (`0x81`/`0x8D`/`0x8F`/`0x90`/`0x9D`) map to
       their own C1-control code point under the WHATWG encoding standard
       `encoding_rs` implements, rather than erroring or falling back to a
       replacement character the way Python's stricter `cp1252` codec
       does - cross-checked against Python's `cp1252` for the other 123
       bytes' *assigned* mappings before trusting the five-byte
       divergence as real rather than a transcription error.
    5. **A DoS-safety guard genuinely new to this hand-roll, not present
       in the crate it replaces**: unlike dBase's field count (inherently
       bounded by a `u16` header offset) or CBOR/MessagePack's per-value
       length prefixes (already guarded by this project's own established
       `PREALLOC_MAX` pattern), Stata's V119 variable count is a real,
       unbounded `u32` with nothing in the file format itself capping it -
       a corrupted or adversarial header could claim millions of
       variables and force a huge upfront allocation before a single byte
       of real schema data is read. `MAX_VARIABLES` (1,000,000, far above
       any real Stata file's variable count) and `MAX_ROW_LEN` (100 MB,
       guarding against that many maximum-width string variables even
       under the first cap) are checked before any buffer sized from
       either value is allocated - the same class of guard this project
       has now added independently to three different hand-rolled binary
       readers for the same underlying reason.
    6. **Skipping the characteristics section replicates the crate's own
       forward-compatibility rule exactly, not just the one entry type
       this reader knows about**: a binary-format expansion field's type
       byte can be `0` (terminator), `1` (a real characteristic), or -
       per the format's own documented allowance for future extension -
       anything else, and all three of the non-zero-terminator cases are
       skipped identically by byte count. Confirmed directly against the
       `dta` crate's own `characteristic_reader.rs`, which draws exactly
       this "any unrecognized type is safe to skip" boundary rather than
       treating an unknown type as a format violation.

  Verified two ways: **(1)**
  `stata_reader_matches_the_dta_crate_output_exactly` cross-checks this
  reader against the real `dta` crate (kept as a dev-only oracle, the
  same treatment every other replaced crate in this section already
  gets) on this project's existing fixtures - `sample.dta` (release 118,
  XML) and `type_detection.dta` (release 114, binary), the same two
  container shapes this format actually has. **(2)** transiently and not
  committed (matching this project's usual real-world-corpus practice),
  against six real files spanning four format releases and both
  container shapes: the same three official Stata-press teaching
  datasets this project's own prior real-world validation pass already
  used (`auto.dta`, `census.dta`, `nlswork.dta` - re-fetched fresh from
  Stata 18's current data page, landing on releases 118/117/118
  respectively, not necessarily the exact releases that earlier pass
  saw), plus three older exports of the same `auto.dta` teaching dataset
  pulled from Stata-press's own archived per-version data pages
  specifically to reach the *binary* container (releases 8/9's export is
  release 113, release 10-12's is 114, release 13's is already
  XML/117) - closing a real gap the three modern files alone would have
  left (all XML). Every one of the six matched the `dta` crate's own
  output exactly, including `nlswork.dta`'s ~28,000 rows. A 600-iteration
  bit-flip fuzz pass (300 each against a real binary-format and a real
  XML-format file) produced zero panics and zero hangs. No fix was
  needed anywhere in this pass - the cleanest real-world result of any
  hand-roll in this effort alongside TOML's own equally clean pass.

- **`apache-avro` (+ `num-bigint`) → a hand-rolled reader (`avro_support`).**
  Avro's own binary encoding turned out to be one of the *simplest* wire
  formats hand-rolled in this whole effort - no Huffman coding, no
  dictionary encoding, no page structure, just zigzag varints and
  concatenated fields - but its *schema* is one of the most elaborate:
  named-type registries, recursive self-reference, unions, and a dozen
  logical types layered on top of a handful of primitives. Verified
  directly against the `apache-avro` crate's own `reader/block.rs`
  (Object Container File structure), `util.rs` (zigzag varint encoding),
  `decode.rs` (per-type binary layout and the array/map negative-block-
  count convention), `codec.rs` (which codecs mean what, and - critically -
  that `apache-avro`'s own `Cargo.toml` already declares `snappy`/
  `zstandard` as real, always-enabled features of this project's existing
  dependency, not optional ones a user could have left off), and
  `schema/name.rs` (namespace resolution) - not assumed from the public
  Avro spec alone, since a hand-roll aiming for byte-exact oracle parity
  needs to match the *crate's* specific choices, not just "a" valid
  reading of the spec.

  Several things worth calling out, each a direct consequence of reading
  the source first:
    1. **Schema parsing and binary decoding merge into a single pass**,
       unlike every other nested format this project bridges through an
       intermediate dynamic value type (JSON, YAML, MessagePack, CBOR,
       TOML all decode to a generic value tree *first*, then flatten it
       against the schema *separately* - `avro_value_to_json`'s own old
       two-argument `(value, schema)` co-recursion, kept only as this
       hand-roll's oracle now). Avro doesn't need that: the schema is
       already in hand at every step of decoding, so `decode_to_json`
       converts straight to `serde_json::Value` as it reads, with no
       intermediate `Value` enum of its own at all.
    2. **A self-referential schema (a record naming itself inside one of
       its own fields - a real, common shape for tree/list-like data, not
       a contrived edge case) needs no `Rc`/`RefCell` graph-building
       trick.** Every named type (record/enum/fixed) is registered by its
       fully-qualified name into a flat `HashMap<String, Schema>` as it's
       parsed; a bare-name reference anywhere in the tree - forward,
       backward, or to itself - becomes a `Schema::Ref(name)` marker that
       is *never* resolved during parsing, only looked up lazily once
       decoding (which only starts after the whole schema has been fully
       parsed) actually reaches it. Since the name table is complete by
       the time any lookup happens, there's no chicken-and-egg ordering
       problem to solve at all - confirmed against a real, three-level-
       deep self-referential recursion (`edge_avro_named_type_refs.avro`,
       an "employee has a manager, who is also an employee" chain)
       flattening correctly at every level.
    3. **Two of Avro's three codecs this project already supported were
       already free.** Deflate is Avro's own raw-RFC-1951 (no gzip/zlib
       wrapper, no checksum) - exactly what this project's own `inflate`
       (built for gzip) already implements, reused directly. Zstandard is
       a standard zstd frame - exactly what `zstd_support` (built for the
       top-level `.zst` format) already decodes, reused directly by
       widening that module's own feature gate from `zstd` alone to
       `any(zstd, avro)`, the same "one decoder, two independent features"
       arrangement `zip_support` already has for `xlsx`/`npy`. Only
       Snappy - Avro's *most common* production codec in Kafka/Hadoop
       pipelines - needed a genuine new hand-roll.
    4. **Snappy's raw block format (not its separate, higher-level "frame"
       format, confirmed `apache-avro` uses the former via `snap::raw::*`)
       is a simple literal/copy scheme**, verified directly against the
       `snap` crate's own `decompress.rs` and the bit-layout table its
       `build.rs` generates: a tag byte's low 2 bits select a literal
       (length in the remaining 6 bits, or - if that field reads 60-63 -
       the real length minus one follows as 1-4 raw little-endian bytes)
       or a back-reference copy with a 1/2/4-byte offset. The trailing
       4-byte big-endian CRC32 checksum Avro's own snappy codec appends is
       the *standard* IEEE polynomial (`crc32fast`, confirmed in
       `codec.rs`) - not the Castagnoli variant `snap`'s own internal
       frame-format machinery uses elsewhere - so this project's own
       `crc32` (already hand-rolled for gzip) verifies it directly, no
       second checksum implementation needed.
    5. **A decimal's unscaled two's-complement bytes are converted to a
       scaled string via hand-rolled schoolbook long division**, not a
       bignum library - the same "just enough, not a general-purpose
       dependency" scoping as every other precisely-bounded conversion in
       this project. `apache-avro`'s own `BigDecimal` extension (whose
       scale is embedded *in the value*, via a nested length-prefixed
       bytes-plus-zigzag-long encoding, unlike the schema-carried scale of
       standard `decimal`) reuses the identical digit-shifting logic with
       a value-supplied, possibly negative, scale. This path carries
       lower verification confidence than the rest of this reader,
       matching the same disclosed gap this project's prior real-world
       Avro pass already recorded: no tool available while building this
       project's own fixtures can write `big-decimal` test data, so it's
       implemented directly from the crate's source rather than cross-
       checked against a real file - the same honest boundary already
       drawn for `Duration`'s own best-effort rendering.

  Verified two ways: **(1)**
  `avro_reader_matches_the_apache_avro_crate_output_exactly` cross-checks
  this reader against the real `apache-avro` crate (kept as a dev-only
  oracle, the same treatment every other replaced crate in this section
  already gets) on this project's existing fixtures plus a new
  `edge_avro_named_type_refs.avro` (generated with `fastavro`, matching
  this project's established fixture-generation convention) covering the
  named-type-reference/self-recursion mechanism above, which had zero
  prior coverage even under the old apache-avro-based reader. **(2)**
  transiently and not committed (matching this project's usual real-
  world-corpus practice), against the same corpora this project's own
  prior Avro validation pass used - the Apache Avro project's own
  `weather.avro`/`weather-snappy.avro`/`weather-zstd.avro` interop
  fixtures and the five `userdata*.avro` files from the widely-used
  Teradata/kylo sample-data collection - all re-fetched fresh, all eight
  matching the `apache-avro` crate's own output exactly via the same
  oracle. A 900-iteration bit-flip fuzz pass (300 each against the
  uncompressed, snappy, and zstd real files) produced zero panics and
  zero hangs - the low proportion of inputs that still decoded
  successfully after mutation (most bit flips landed in the schema's own
  JSON text, correctly producing a clean parse error rather than a
  crash) is expected for a format whose header is largely human-readable
  text, not a gap.

- **`rusqlite` → a hand-rolled reader (`sqlite_support`).** The one
  crate in this whole effort where "read the crate's own source" - the
  discipline behind every other hand-roll in this file - genuinely
  doesn't apply: `rusqlite` is a thin FFI binding over the real, linked
  SQLite C library, not a Rust reimplementation of the on-disk format, so
  there's no Rust source tree that actually describes the file's byte
  layout. The authoritative source here was SQLite's own published file-
  format specification (sqlite.org/fileformat2.html, cross-checked
  against sqlite.org/datatype3.html for affinity rules) instead - fetched
  and quoted directly rather than recalled from memory, the same
  discipline every other hand-roll in this file applies to a crate's
  source, just pointed at a different kind of authoritative document.

  Scope is deliberately narrow, matching exactly what this project's own
  usage ever asked SQLite to do: list user tables from `sqlite_master`,
  then an unfiltered, unordered full table scan (`SELECT * FROM t`) per
  table - no `WHERE`/`JOIN`/aggregation/index lookups of any kind. That
  narrowness is what makes a full embedded-database engine tractable to
  hand-roll at all: only the **table b-tree** (never an index b-tree)
  ever needs walking, and a plain depth-first left-to-right traversal of
  its cells is already exactly the rowid-ascending order a real, index-
  free `SELECT *` returns.

  The format itself layers cleanly: a 100-byte file header (magic string,
  page size - including the special `0x0001` encoding for 65536, and
  reserved-bytes-per-page, which together give the *usable* page size
  every offset formula below is computed against); a big-endian varint
  (up to 9 bytes, the first 8 contributing 7 bits each behind a
  continuation bit, the 9th contributing a full 8 bits with none) used
  throughout for lengths, rowids, and record header fields; b-tree pages
  (an 8- or 12-byte header plus a cell-pointer array) of four types, of
  which only two - table leaf (`0x0d`) and table interior (`0x05`) -
  are ever walked, since a table using the other two (an index b-tree)
  means `WITHOUT ROWID` storage (see below); a table leaf cell (varint
  payload size, varint rowid, initial payload bytes, and - only past a
  computed local-payload threshold - a 4-byte pointer into a linked list
  of overflow pages, each a 4-byte next-page pointer plus payload bytes);
  and, inside that payload, SQLite's own record format (a varint-prefixed
  header of one serial-type varint per column, each code mapping to a
  fixed-width integer/float, one of two zero-width shortcuts for the
  integers 0/1, or a length-derived BLOB/TEXT). Every formula (`X = U -
  35` for the max local payload, `M = ((U-12)*32/255) - 23` for the
  minimum, `K = M + ((P-M) % (U-4))` for the actual local size once a
  payload overflows) is sqlite.org's own, quoted directly rather than
  re-derived, the same "verify against source" bar every other hand-roll
  in this file already holds itself to.

  Two things genuinely beyond raw b-tree/record decoding were needed to
  match `SELECT *`'s real behavior, both found by testing against
  `rusqlite` rather than reasoned out in advance:
    1. **Column names have no home in the record format at all** - a row
       is just positional values, so the table's own `CREATE TABLE`
       statement (stored as a `TEXT` column in `sqlite_master`) has to be
       parsed to get column names in order. `parse_create_table` is
       deliberately not a general SQL parser, the same "just enough, not
       a general evaluator" scope every other small hand-rolled parser in
       this project keeps (`ini_support`, `toml_support`'s document-
       structure layer): a quote-and-comment-aware character scanner
       finds the top-level `(...)` column-list span, splits it into
       comma-separated items at paren-depth zero (so a `CHECK(a > 0)` or
       `DECIMAL(10,2)`'s own internal comma never causes a false split),
       and classifies each item as a table-level constraint (skipped) or
       a column definition (first token = the name, quoted via
       `"..."`/`` `...` ``/`'...'`/`[...]` or bare). This also has to
       resolve two more real SQLite behaviors the record format alone
       can't reveal: an `INTEGER PRIMARY KEY` column (inline, or a
       single-column table-level `PRIMARY KEY(col)` referencing an
       `INTEGER`-typed column, per SQLite's own documented rule - checked
       for a trailing `DESC`, which specifically disables the alias) is a
       rowid alias, so a `NULL` serial type in *that* column's record
       position means "use the cell's own rowid," not a genuine null; and
       `WITHOUT ROWID` in the table's tail (after the column list) means
       the table is stored as an index b-tree keyed by its declared
       primary key instead - a real, disclosed, unsupported shape (see
       below), not a guess.
    2. **A real oracle-comparison mismatch, not a hypothetical one,
       caught a genuine SQLite storage-format subtlety the file-format
       page alone doesn't mention**: this project's own `sample.sqlite`
       fixture's `amount REAL` column, cross-checked against `rusqlite`,
       disagreed on one row's `current_type` - `mixed(String: 1, f64: 1,
       i64: 1)` from this reader versus `mixed(String: 1, f64: 2)` from
       `rusqlite`. Tracing it down (and confirming against
       sqlite.org/datatype3.html directly rather than assuming) landed on
       a specific, well-documented optimization: "a column with REAL
       affinity... forces integer values into floating point
       representation... small floating point values with no fractional
       component and stored in columns with REAL affinity are written to
       disk as integers in order to take up less space and are
       automatically converted back into floating point as the value is
       read out. This optimization is completely invisible at the SQL
       level and can only be detected by examining the raw bits of the
       database file" - exactly the raw bits this reader examines
       directly. `column_affinity_is_real` implements sqlite.org's own
       five-rule "Determination Of Column Affinity" algorithm (checked in
       order: `"INT"` → INTEGER, `"CHAR"`/`"CLOB"`/`"TEXT"` → TEXT,
       `"BLOB"` or empty → BLOB, `"REAL"`/`"FLOA"`/`"DOUB"` → REAL,
       otherwise NUMERIC - substrings quoted verbatim from the spec, not
       paraphrased) against each column's declared type (bounded to just
       the type-name span via `first_keyword_boundary`, since a type can
       be multiple words like `DOUBLE PRECISION` or `UNSIGNED BIG INT`,
       and a real column-constraint keyword like `DEFAULT`/`CHECK` must
       not be swept into the affinity check), and `apply_affinity`
       converts an integer-serial-type value back to a float exactly when
       the owning column has REAL affinity - matching the one affinity
       documented to do this on *read*, deliberately not extended to
       NUMERIC affinity's own similar write-time integer-storage
       optimization, which sqlite.org does *not* document as being
       converted back (a well-known asymmetry, and the reason "declare
       REAL if you want floats back" is common SQLite advice).

  **WAL (write-ahead log) reconciliation was a disclosed scope boundary
  here, and is read now - see "Gap audit 2" below; the paragraph that
  follows is the original reasoning, kept for history.** The real SQLite C library transparently
  merges a `-wal` sibling file's committed-but-not-yet-checkpointed
  frames into what a reader sees on every open; reimplementing that would
  mean parsing a second file format and its own frame/checksum layout for
  a case this project's own usage (profiling a data file, typically
  captured or shipped at rest) rarely exercises. Rather than silently
  serve stale data - a wrong answer with no indication anything was
  missed - `check_no_pending_wal` looks for a sibling `-wal` file and, if
  it carries more than just its own 32-byte header (i.e. at least one
  real frame), hard-errors with an actionable message (checkpoint the
  database, or close every connection cleanly, first) rather than guess.
  A `WITHOUT ROWID` table gets the same "clean, disclosed boundary" over
  a silent wrong answer, but the *other* failure-isolation treatment this
  project already uses elsewhere (a bad Parquet nested column, a bad
  `.npz` array): one table using it doesn't take down the rest of the
  file - `profile_table`'s error is caught per-table and turned into a
  single placeholder column carrying a clear note, exactly like the
  `.npz` per-array isolation pattern.

  Verified two ways: **(1)**
  `sqlite_reader_matches_the_rusqlite_crate_output_exactly` cross-checks
  this reader against `rusqlite` itself (kept as a dev-only dependency for
  exactly this purpose - genuinely a different codebase, not just a
  different Rust parser of the same spec, unlike every other oracle in
  this file) on this project's existing fixtures plus two new ones this
  pass added: `edge_sqlite_overflow_pages.sqlite` (a 15,000-byte `TEXT`
  value, well past the ~4,061-byte local-payload threshold on a default
  4,096-byte page, alongside an ordinary short value in the same table -
  exercising both the overflow-chain-assembly path and the plain local-
  payload path together) and `edge_sqlite_table_level_primary_key.sqlite`
  (a table-level `PRIMARY KEY(id)` rowid alias, as opposed to the inline
  `INTEGER PRIMARY KEY` form). A third new fixture,
  `edge_sqlite_without_rowid.sqlite`, deliberately isn't run through the
  oracle comparison - a `WITHOUT ROWID` table is expected to diverge from
  `rusqlite`'s real data by design - and instead gets its own dedicated
  test confirming the disclosed-placeholder shape. **(2)** transiently
  and not committed (matching this project's usual real-world-corpus
  practice), against two well-known real sample databases already
  referenced elsewhere in this document - a fresh copy of Chinook (246
  pages, ~1 MB) and the Northwind SQLite port (6,031 pages, ~23.6 MB,
  large enough to force genuine multi-level b-tree interior pages and
  real overflow chains) - both matched `rusqlite`'s output exactly via
  the same oracle, including the just-fixed REAL-affinity conversion on
  Northwind's own numeric columns. A 500-iteration bit-flip fuzz pass (1-
  20 random bit flips each) against the real Chinook file, run through
  the compiled release binary, produced zero panics, zero hangs, and no
  unexpected exit codes.

- **`sas7bdat` → a hand-rolled reader (`sas7bdat_support`).** SAS
  Institute never published a file-format specification, so - unlike
  every hand-roll before it in this list, and like SQLite's own spec-vs-
  FFI-binding distinction but for a different underlying reason - there
  was no single authoritative document to verify against. The reference
  crate's own extensively-commented source stood in for one instead: many
  of its comments record a specific real-world fixture that caught a
  specific bug, which is exactly the kind of hard-won detail worth
  carrying forward rather than re-deriving from first principles. Scope
  is deliberately narrower than the reference crate's own: that crate is
  built for high-throughput batch/SIMD scanning across several
  performance-motivated execution-class fast paths; this reader collapses
  all of that back into the one underlying mechanism every file actually
  uses - walk a page's subheader pointers (if any), decompress or borrow
  whatever they reference, then fall back to whatever contiguous row
  bytes remain on the page - since a single straightforward full-table
  read has no need for a fast-path split at all. A column's label
  becomes its `description`; value labels aren't read, since SAS keeps
  them in a separate `.sas7bcat` catalog file.

  The format layers similarly to Stata's own binary form (unsurprising,
  since both are proprietary statistical-package formats of a similar
  vintage): a fixed header (32-byte magic, an alignment-offset byte pair
  that determines 32- vs 64-bit pointer width, an endianness byte, a
  numeric text-encoding code, header/page sizes each independently
  sanity-range-checked); pages classified by a bitmasked type field into
  Meta/Data/Mix/Amd/Meta2/Comp/CompTable/Unknown; a page's subheaders
  (if any) reached via a pointer array immediately following its header,
  each pointer carrying an offset/length/compression-mode triple *plus* a
  separate flag byte (`is_compressed_data`); and, inside a subheader, a
  fixed 4-byte signature (0xF7F7F7F7 for row-size metadata, 0xF6F6F6F6
  for column count, and five more `0xFFFF_FFxx`-shaped constants for
  column name/attribute/format/text entries) dispatching to one of a
  handful of known layouts. Every constant, offset, and struct layout was
  read directly from the reference crate's own `probe.rs`/`pages.rs`/
  `layout.rs`/`internal.rs` before being trusted, the same discipline
  applied to every other hand-roll's source crate in this list.

  Two real bugs shipped in this reader's first draft, both found only
  because the oracle comparison was run against genuine files rather than
  trusted on the strength of the port - the exact scenario this project's
  own real-world-validation discipline exists for:
    1. **A missing pointer field, not a missing case.** The reference
       crate's row-extraction pointer struct carries a 4th field
       (`is_compressed_data`) that this reader's first draft simply never
       read, having been modeled on the *metadata*-parsing pointer shape
       (which only ever needs 3 fields, since it never reaches the
       "otherwise treat as row data" fallback at all). Without that flag,
       a compression-mode-0 pointer whose signature wasn't one of the
       known metadata signatures was *always* treated as raw row data -
       when the real rule requires `is_compressed_data` to be set too.
       The result was real, reproducible corruption on real files
       (`productsales.sas7bdat`, `cars.sas7bdat`, `load_log.sas7bdat`):
       metadata bytes sliced into row-length chunks and decoded as
       numeric values, producing a handful of giant near-zero floating-
       point strings (`f64::from_bits` on effectively-random bytes)
       spliced into otherwise-correct columns, and non-existent extra
       text values inflating `missing_pct`.
    2. **Two fields with the same name, different scope.** A `Mix`
       page's trailing data row is capped by `rows_per_page` - a
       *file-wide* value from the ROW_SIZE metadata subheader - while a
       `Data` page's rows are capped by its own *per-page* header field.
       This reader's first draft used the per-page field for both page
       kinds (since a Mix page's own header carries a superficially
       similar-looking count field at the same offset), and had never
       parsed `rows_per_page` from the ROW_SIZE subheader at all. Without
       the correct file-wide cap, a Mix page's leftover unused space past
       its one genuine trailing row - padding, whenever it happened to be
       an exact multiple of the row length - read as extra phantom rows.
       This produced the identical symptom as bug 1 on the same real
       files (garbage values spliced into real columns), which is what
       made it easy to mistake for a single bug at first - only after
       fixing the pointer-flag issue and re-running the oracle comparison
       did the *second*, independent cause become visible on the same
       fixtures.
  A third, non-panic-inducing but still real finding: `encoding_rs` (the
  crate the reference implementation delegates text-encoding resolution
  to) implements the WHATWG Encoding Standard, which - for real-world
  web-compatibility reasons documented in the standard itself, since
  virtually all content ever labeled "ISO-8859-1" in practice is actually
  Windows-1252 - defines `"iso-8859-1"` as a plain *alias* for the
  `windows-1252` decoder, not genuine Latin-1. This reader's first draft
  implemented true Latin-1 instead (a reasonable-looking, wrong
  assumption), caught by an oracle mismatch on a real fixture
  (`test16.sas7bdat`) whose CJK/Cyrillic/Hangul text only diverged from
  the reference crate's own output in the specific high-byte range this
  quirk affects - confirmed directly against `encoding_rs` itself
  (`Encoding::for_label(b"iso-8859-1").name()` returns `"windows-1252"`)
  before trusting the fix. Text decoding is otherwise the same disclosed-
  boundary choice dBase's own reader already makes for its ~20 legacy
  codepages: UTF-8/US-ASCII and Windows-1252 (reusing the exact table
  already verified for Stata's own hand-roll) are decoded directly; every
  other named encoding SAS can declare (~70 more, including several
  genuinely complex multi-byte/stateful schemes - Shift-JIS, EUC-JP/KR,
  Big5, GB18030, ISO-2022-\*) is a clear, disclosed error rather than a
  guess, the same dependency-weight tradeoff already declined elsewhere
  in this file (see "No DuckDB").

  RLE (`"SASYZCRL"`) and RDC/binary (`"SASYZCR2"`) row decompression are
  ported algorithm-for-algorithm from the reference crate's own
  `compression.rs`, including its own worked byte-level test cases as
  this reader's own verification - the `wild_copy`/`wild_fill` SIMD-style
  buffer-overrun tricks are omitted (pure throughput optimizations,
  irrelevant to a single-pass full read), but every length/bounds check
  they sit alongside is kept, including the specific DoS-safety fix the
  reference crate's own comments document: RDC's fill/copy tokens can
  amplify a few input bytes into thousands of output bytes, so every
  emit is bounds-checked against the row's declared length *before*
  writing, not just compared after the fact. A SAS date/datetime/time
  value only converts to a real date if it's a whole number within the
  target field's integer range (`i32` for date/time, `i64` for datetime)
  - ported from the reference crate's own `try_i64_from_f64`/
  `try_i32_from_f64` - and, when it isn't (a genuinely fractional value,
  or one too extreme to represent), falls back to rendering as a plain
  number instead of a date. This fallback was a real gap in this reader's
  first draft (a plain epoch-offset conversion with no fallback and, more
  urgently, an `i64::MAX`/`MIN`-adjacent addition that could panic on
  overflow on adversarial input), found by an oracle mismatch on
  `dates_null.sas7bdat`'s own deliberately-extreme test value
  (`"253717747199.999"`, a genuinely fractional datetime the reference
  crate renders as a raw number rather than forcing a wrong date) and
  fixed to match, using saturating/checked arithmetic throughout so an
  out-of-range value degrades to the same fallback rather than crashing.

  Verified two ways: **(1)**
  `sas7bdat_reader_matches_the_sas7bdat_crate_output_exactly` cross-checks
  this reader against the real `sas7bdat` crate (kept as a dev-only
  dependency for exactly this purpose) on `sas7bdat_people_nonascii
  .sas7bdat` - a real file vendored from the reference crate's own MIT-
  licensed test fixtures (see `tests/fixtures/sas7bdat_PROVENANCE.md`),
  the same "vendor a real file when self-generation is genuinely
  impossible" call already made for the POI `.xlsb` fixtures, and a real
  gap this format had standing since it was first wired up (see Known
  limitations) - no tool available in this environment can *write* a
  genuine `.sas7bdat` file at all, so this is the first non-malformed-
  input fixture this format has ever had. **(2)** transiently and not
  committed (matching this project's usual real-world-corpus practice),
  against two corpora: the reference crate's own remaining bundled
  fixtures (its adversarial fuzz-regression files, each confirmed to
  fail identically on both readers rather than merely "not crash" on
  either) and, more substantially, all 30 files in pandas' own real
  `.sas7bdat` test corpus (`pandas/tests/io/sas/data` - genuinely diverse
  real and edge-case files: a corrupt file, zero-row and zero-variable
  datasets, wide multi-hundred-column tables, a multi-page metadata
  file, real production log data, non-ASCII text in several legacy
  encodings). Both fixes above were found on real files in this corpus,
  not synthesized in advance. Of the 30, 26 matched the `sas7bdat` crate's
  output exactly after both fixes; the remaining 4 use a text encoding
  outside this reader's deliberately-scoped support (`ISO-8859-15` on 3,
  `WINDOWS-1251` on 1) and fail with a disclosed, actionable error on
  both readers' own terms (this reader refuses cleanly; the oracle
  decodes them, which is expected - the scope boundary is intentional,
  not a bug). A 1,000-iteration bit-flip fuzz pass (500 each against two
  different real files, run through the compiled release binary)
  produced zero panics, zero hangs, and no unexpected exit codes.

- **`arrow`/`parquet` → hand-rolled readers, now fully cut over
  (`parquet_support`).** Unlike every entry above this one, this wasn't a
  single-session hand-roll - it's the campaign's largest, spanning many
  sessions, explicitly chosen by the user over two narrower alternatives
  (a flat-columns-only reader leaving nested types and Arrow IPC/Feather
  on the `arrow`/`parquet` crates, or stopping the campaign here and
  keeping both crates outright) specifically because of its size:
  `arrow`+`parquet` together were the largest dependency in this project
  by a wide margin, and - uniquely among everything hand-rolled so far -
  Parquet's own footer metadata is encoded with Thrift's compact
  protocol, a real general-purpose serialization framework, not a single
  bespoke binary layout the way every other format here has been. Arrow
  IPC/Feather added a *second*, entirely separate general-purpose
  framework (FlatBuffers) on top. See the "Cutover" entry at the end of
  this pair's own writeup (after the Arrow IPC half below) for how both
  readers actually replaced the crate-based ones in the live CLI, and
  how `arrow`/`parquet` themselves ended up moving to
  `[dev-dependencies]`, matching every other crate in this document's
  history. What follows is kept as the original running log of each
  phase, in the order it actually happened, rather than rewritten after
  the fact into a single finished-feeling narrative - that history is
  worth keeping precisely because of how large and multi-session this
  hand-roll was.

  **Phase A (this session): the Thrift compact protocol's read side, and
  Parquet's footer schema.** `parquet` itself hand-rolls its own minimal
  Thrift decoder rather than depending on a general Thrift library or
  code-generating from the official `.thrift` IDL at build time
  (documented in the crate's own `THRIFT.md`) - for the same reasons
  every other hand-roll in this project exists, per that file's own
  words: "performance and flexibility." That made it this phase's
  authoritative source, the same role a pure-Rust crate's source has
  played for every hand-roll before it: every field ID, enum
  discriminant, and union-variant encoding below was read directly from
  `parquet_thrift.rs` (the wire protocol itself) and
  `file/metadata/thrift/mod.rs` / `basic.rs` (Parquet's own struct/enum
  definitions, written as comments alongside the crate's hand-written
  serialization code, since there's no separate `.thrift` file in the
  crate to read structs from directly) before being trusted.

  The wire protocol: ULEB128 varints and zigzag-encoded signed integers
  (identical shape to Avro's own, a format this project already hand-
  rolled a Thrift-free decoder for); struct fields identified by a 1-byte
  header packing either a 4-bit field-ID *delta* from the previous field
  or (when the delta doesn't fit, i.e. exceeds 15, or the field ID
  actually decreases) a zero-delta marker followed by the field's full
  zigzag `i16` ID - with one real compact-protocol-specific quirk found
  by reading the reference source rather than assumed from a generic
  Thrift description: a `bool` *struct field*'s value is encoded directly
  in the field-type nibble itself (`BooleanTrue`/`BooleanFalse` are
  distinct field types), not as a separate payload byte the way every
  other primitive type is. List/set headers have the analogous packed-
  nibble-with-varint-overflow shape. Every unrecognized field ID is
  skipped via a single recursive `skip` function keyed only on the wire
  type (not needing to know what the field *means*), which is what lets
  every struct reader here stay a short, flat loop with no exhaustive
  field list to keep in sync as Parquet's own schema gains fields over
  time (bloom filters, page indexes, geospatial statistics, and others
  are all skipped this way, since this project doesn't currently surface
  any of them).

  Parquet's own footer: `FileMetaData` (num_rows, `created_by`, and a
  flat, depth-first-traversal-order list of `SchemaElement`s - Thrift has
  no native support for a recursive/nested struct, so Parquet's own
  schema tree is linearized with a `num_children` count driving
  reconstruction, not reconstructed in this phase yet) -> `RowGroup` ->
  `ColumnChunk` -> `ColumnMetaData` (physical type, encodings used,
  compression codec, value/byte counts, data/dictionary page offsets).
  `LogicalType` - the modern (2.4.0+) per-column type-annotation
  mechanism (superseding the older `ConvertedType` enum, still read
  alongside it since older files only ever set that one) - is a genuine
  Thrift *union*: exactly one of 18 fields is present, selected by field
  ID rather than a separate discriminant byte, with several variants
  (`Decimal`/`Time`/`Timestamp`/`Integer`, plus three - `Variant`/
  `Geometry`/`Geography` - this reader doesn't need individually and
  collapses to one disclosed `Other` catch-all) carrying their own nested
  struct payload rather than being empty.

  **A real, if minor, bug found via real-world testing, the same
  methodology every other hand-roll in this project already used**: this
  phase's own oracle-comparison test (`footer_matches_parquet_crate_metadata`,
  cross-checking against the real `parquet` crate's own
  `ParquetMetaDataReader` - still a live runtime dependency at this phase,
  so no dev-only gating needed yet) passed cleanly on this project's own 6
  committed Parquet fixtures, but a further sweep against the official
  `apache/parquet-testing` corpus (`data/`, 79 files - the same corpus
  this project's prior real-world Parquet validation pass already used,
  see the fourth-pass entry elsewhere in this document) surfaced one real
  gap: `unknown-logical-type.parquet` carries a `LogicalType` union
  variant id of 2555 - not one of Parquet's 18 currently-defined variants,
  clearly a deliberately-adversarial forward-compatibility test case. The
  reference crate's own macro for this exact union is named
  `thrift_union_with_unknown!`, specifically to stay forward-compatible
  with a future format version's new variant; this reader's first draft
  hard-errored on an unrecognized id instead, fixed to match by falling
  back to `Other` (still correctly advancing the reader past the unknown
  variant's own payload bytes, using its wire type - a real requirement,
  not just error-message politeness, since the reader would otherwise
  desync on every field after it). Locked in with a vendored copy of the
  real file (`tests/fixtures/parquet_unknown_logical_type.parquet` - see
  `tests/fixtures/parquet_PROVENANCE.md`), the same "vendor a real file
  when self-generation is genuinely impossible" call already made for the
  POI `.xlsb` and `sas7bdat` fixtures, since no ordinary writer tool can
  produce a file with a not-yet-assigned union variant id to re-derive
  this fixture synthetically.

  With that fix, 77 of the 79 real corpus files match the oracle exactly
  (transient, not committed, matching this project's usual real-world-
  corpus practice). The remaining 2 are both cases where the *oracle
  itself* fails to parse the footer, not this reader:
  `alp_extended.zstd.parquet` (an experimental encoding value this
  version of the `parquet` crate doesn't recognize either - this reader
  fails identically, for the same reason, matching CLAUDE.md's own prior
  documented finding for this exact file) and, more interestingly,
  `dict-page-offset-zero.parquet` - already documented elsewhere in this
  file as a known limitation of the *current*, crate-based reader
  ("page/buffer-decoding errors") - where this hand-rolled footer parser
  succeeds cleanly (1 row group, 2 schema elements, 39 rows) where the
  reference crate's own footer parser itself rejects the file
  ("Expected list element type of I64 but got I16"). This is not yet
  locked in as a passing regression test, since there's no oracle left to
  cross-check the *decoded values* against until this reader can read
  page data too (the next phase) - a footer that parses without error
  doesn't yet prove the row group/column chunk offsets it found are being
  interpreted correctly, only that they were read without crashing.

  **Deliberately not started yet, in order**: reconstructing the nested
  `SchemaElement` list into a real tree (needed before any column can be
  matched to its schema node); page header parsing (the same Thrift
  primitives, a much smaller additional struct); the actual value
  encodings (PLAIN first, then RLE/bit-packing hybrid for definition/
  repetition levels and dictionary indices, then `RLE_DICTIONARY` -
  together the overwhelming common case for real files - with
  `DELTA_BINARY_PACKED`/`DELTA_LENGTH_BYTE_ARRAY`/`DELTA_BYTE_ARRAY`/
  `BYTE_STREAM_SPLIT` after); compression codec wiring (Snappy, Gzip, and
  Zstd are *already* hand-rolled elsewhere in this project for other
  formats and only need plugging in here; LZO/Brotli/LZ4/LZ4_RAW are not
  yet hand-rolled anywhere in this project and would each be a new,
  separate undertaking); nested Struct/List/Map reconstruction from
  definition/repetition levels; and, last, Arrow IPC/Feather's own
  FlatBuffers-based schema/`RecordBatch` framework, entirely unstarted.
  None of this is wired into `columns_from_parquet` yet - `parquet_support`
  is a real but currently dormant module (`#[allow(dead_code)]`,
  exercised only by its own tests), and the crate stays a live runtime
  dependency until every behavior this project currently documents and
  tests for Parquet/Arrow IPC (nested types, every compression codec,
  Map non-string-key isolation, named-timezone support, INT96 legacy
  timestamps, Decimal128, dictionary-encoding resolution, and more) is
  matched, verified, and cut over in one deliberate step - not
  incrementally swapped out from under a working build.

  **Phase B (this session): schema tree reconstruction, page headers, the
  RLE/bit-packing hybrid, PLAIN decoding for every physical type,
  dictionary encoding, and `LogicalType`-aware value rendering - still not
  wired into `columns_from_parquet`.** `build_schema`/`schema_from_array_helper`
  turn Phase A's flat, depth-first `SchemaElement` list into a real
  `SchemaNode` tree (verified field-by-field against the `parquet` crate's
  own `schema/types.rs`), and `collect_leaves`/`schema_leaves` walk it into
  the flat `ColumnDescriptor` list (path, max definition/repetition level,
  physical/converted/logical type) every later step keys off - the same
  `build_tree` logic that crate uses internally. Page headers
  (`ParquetPageHeader`/`DataPageHeaderV1`/`DataPageHeaderV2`/
  `DictionaryPageHeader`) are just more Thrift structs read with the exact
  same field-ID-loop-with-skip machinery Phase A already built. The RLE/
  bit-packing hybrid encoding (shared by definition/repetition levels and
  by `RLE_DICTIONARY` indices) was verified directly against
  `util/bit_util.rs`'s own doc comment for one specific, easy-to-get-wrong
  detail: a bit-packed run's values are consumed **LSB-first**, not MSB-
  first the way a naive big-endian reading of "pack N-bit values into
  bytes" would assume. PLAIN decoding covers all seven physical types,
  including INT96's legacy 12-byte (8-byte nanoseconds-of-day + 4-byte
  Julian day) layout, reusing the same Julian-day-2,440,588-is-the-Unix-
  epoch constant this project's own dBase reader already established.
  `LogicalType`/`ConvertedType`-aware rendering covers DECIMAL (both the
  INT32/INT64-backed and BYTE_ARRAY/FIXED_LEN_BYTE_ARRAY-backed forms, via
  a near-duplicate of `avro_support`'s own schoolbook-long-division
  decimal-to-string conversion - deliberately not shared, since `avro`/
  `parquet` are independently togglable features, the same tradeoff made
  throughout this section), DATE, TIME/TIMESTAMP at all three units
  (millis/micros/nanos), and Float16 (see below). Compression codec
  dispatch needed no new algorithmic work at all: Parquet's GZIP codec
  wraps the *full* gzip container (reusing `gzip_decompress` directly),
  while Snappy and Zstd are raw blocks/frames with no extra framing
  (reusing `snappy_support::snappy_decompress`, newly extracted from
  `avro_support` into its own `any(avro, parquet)`-gated module for this
  purpose, and the existing `zstd_support::zstd_decompress`, whose own
  feature gate widened the same way). Scope for this phase is deliberately
  narrow and disclosed up front, matching this project's usual "confident
  common case, explicit gap" discipline: only `max_rep_level == 0`
  columns (no repeated fields, i.e. no arrays) are decoded at all, and
  Data Page V2 and every non-PLAIN/non-dictionary encoding
  (`DELTA_BINARY_PACKED`/`DELTA_LENGTH_BYTE_ARRAY`/`DELTA_BYTE_ARRAY`/
  `BYTE_STREAM_SPLIT`) and non-{Uncompressed,Snappy,Gzip,Zstd} codec
  (LZO/Brotli/LZ4/LZ4_RAW) bail with a clear, disclosed error rather than
  attempting a guess - all explicitly deferred to a later phase, per the
  plan Phase A already laid out.

  **Verification used a genuinely independent oracle, not the Arrow path
  this project's own live reader depends on**: `parquet::record::Row` /
  `Field` - a separate, non-Arrow read API the same crate also exposes -
  so a bug shared between this hand-roll and the Arrow bridge code
  wouldn't get invisibly rubber-stamped by comparing against itself.
  `oracle_field_to_string` remaps several of that API's own rendering
  quirks to match this project's already-established conventions (Decimal/
  Date/Timestamp all need this already; Float16 needed a new one, see
  below) rather than trusting `Field`'s raw `Display` output verbatim -
  the same "don't trust the oracle crate's own formatting, normalize it"
  treatment this project's other cross-verification oracles already get.

  **A real bug was found - in the *test harness*, not the decoder itself -
  via the same real-world-corpus methodology every other hand-roll in this
  project already used.** The two core fixtures
  (`sample.parquet`/`type_detection.parquet`, both single-row-group files)
  passed cleanly on the first attempt, but a further sweep against the
  official `apache/parquet-testing` corpus (`data/`, the same 79-file
  corpus Phase A's own footer test already used) showed several
  multi-row-group files decoding to values that looked wildly,
  structurally wrong - not a formatting difference, but e.g. a `group`
  column's row 0 reading as `"empty-geometries"` when both the oracle
  *and* an independently-run `pyarrow` check agreed the real value was
  `"all"`. Manually hand-tracing the file's own raw Thrift bytes
  byte-by-byte (the same "verify against actual bytes, don't trust a
  first read of the spec" discipline as every other hand-roll's own
  verification) confirmed the *decoder's* own page-header and dictionary-
  page parsing were correct throughout. The actual bug was in
  `decode_column_chunk_matches_the_record_api` itself: its per-row-group
  `mine` vector is indexed from 0 for *that* row group, but the test was
  comparing it against `oracle_rows[row_idx]` - the *global*, whole-file
  row list - so anything past the first row group silently compared
  against the wrong rows. Invisible on both committed fixtures precisely
  *because* they only have one row group each (index 0 is both the local
  and the global row index there), and only surfaced by a real multi-row-
  group file from the wider corpus. Fixed by threading a running
  `global_row` offset (incremented by each row group's own decoded row
  count) through the comparison loop.

  **Two more real, narrower gaps were found and fixed once this test bug
  no longer masked genuine results**: this reader's own printable-text
  heuristic for an un-annotated (no UTF8 `LogicalType`/`ConvertedType`)
  `BYTE_ARRAY`/`FIXED_LEN_BYTE_ARRAY` value was wrong - checked directly
  against `arrow-cast`'s own `DisplayIndex for &GenericBinaryArray` (the
  exact code this project's *own, currently-live* `columns_from_parquet`
  already depends on for this), which always hex-dumps such a value with
  no "does it happen to look like text" heuristic at all. Removed in favor
  of always hex-dumping, matching the behavior this project's live reader
  already has today. Separately, `LogicalType::Float16` had no rendering
  case at all (falling through to a raw 2-byte hex dump instead of a real
  float) - `f16_bytes_to_f64` (a deliberate, disclosed duplicate of
  `cbor_support`'s own already-hand-verified half-precision conversion
  formula, not shared for the same independently-togglable-features reason
  as the decimal conversion above) closes this. Fixing Float16 rendering
  then surfaced a *third*, oracle-side-only issue: `half::f16`'s own
  `Display` impl always shows a decimal point (`Field::Float16(f16::ONE)`
  formats as `"1.0"`, confirmed directly in the `parquet` crate's own
  `record/api.rs` test module), unlike this project's established `f32`/
  `f64` rendering convention (which drops a trailing `.0`, since Rust's own
  float `Display` already does) - normalized in `oracle_field_to_string`
  the same way every other oracle-specific quirk in that function already
  is, not treated as a reason to change this reader's own, already-
  consistent rendering.

  **INT96 timestamps surfaced a genuine oracle limitation, not a bug in
  this reader - confirmed by reading the source on both sides, not just
  picking whichever output looked more familiar.** The `record` API oracle
  renders every INT96 value at fixed millisecond precision -
  `record::api::convert_int96`'s own body is `Field::TimestampMillis(value
  .to_millis())`, discarding real sub-millisecond precision at the point
  of conversion, confirmed directly in the crate's source. But this
  project's own *live* `columns_from_parquet` doesn't go through the
  `record` API at all - it reads through Arrow, whose own INT96-to-Arrow
  conversion (confirmed in `parquet::arrow::array_reader::primitive_array`'s
  `IntoBuffer for Vec<Int96>` impl) targets `Timestamp(Nanosecond, _)` by
  default, not milliseconds. This reader's own nanosecond-precision INT96
  rendering is therefore the behavior actually worth matching; the
  record-API oracle is the one that's lossy here, in a way `oracle_field_
  to_string` can't fix by reformatting (the precision is already gone by
  the time `Field::TimestampMillis` exists). INT96 columns are excluded
  from this specific cross-check with a comment explaining exactly this,
  rather than either silently passing a wrong comparison or forcing this
  reader to (incorrectly) truncate to match a lossy oracle.

  **Final numbers after all of the above**: both committed fixtures still
  match the oracle value-for-value on every in-scope column, and a fresh,
  full sweep of the 79-file real-world corpus (transient, not committed,
  same practice as every other corpus pass in this document) - now
  correctly bucketing failures by *cause* rather than reporting an
  undifferentiated pass/fail count - shows 43 of 63 flat, single-segment-
  path-schema files matching the oracle exactly, 16 skipped for having a
  nested/repeated column (out of scope for this phase, see above), 18
  hitting this reader's own already-disclosed, on-the-roadmap gaps (Data
  Page V2 encoding, `BYTE_STREAM_SPLIT`, or the LZ4/LZ4_RAW codecs - all
  named above as deliberately not started yet), 2 hitting the oracle
  crate's own pre-existing decoding limits (`dict-page-offset-zero.parquet`
  and `nation.dict-malformed.parquet`, both already documented elsewhere in
  this file as known `parquet`/`arrow` crate limits from this project's
  prior real-world Parquet validation pass) - and **zero** genuine,
  unexplained mismatches. The corpus test itself now asserts this last
  count is zero, rather than only logging failures for a human to eyeball,
  so a future regression here fails loudly rather than blending into an
  expected-gaps list.

  **Phase C (this session): `BYTE_STREAM_SPLIT` and the LZ4/LZ4_RAW
  compression codecs - still not wired into `columns_from_parquet`.**
  Picked as the next two easiest remaining gaps: `BYTE_STREAM_SPLIT` needs
  no new page-framing work at all (it slots into the existing Data Page V1
  decode path as a third encoding alongside PLAIN/RLE_DICTIONARY), and
  LZ4's block format is simpler than the Snappy/Zstd decoders this project
  already hand-rolled.

  `BYTE_STREAM_SPLIT` is a byte-transposition scheme, not compression: a
  page of `N` fixed-width values has each value's bytes reordered so all
  byte-position-0s come first, then all byte-position-1s, and so on -
  friendlier to compress and to SIMD-vectorize than plain interleaved
  little-endian values. Verified directly against the `parquet` crate's
  own `encodings/decoding.rs` (`impl GetDecoder for i32/i64/f32/f64/
  FixedLenByteArray` - the only five types that ever route this encoding
  to a real decoder) and `byte_stream_split_decoder.rs`'s own
  `join_streams_const`/`join_streams_variable`: value `i`'s byte `j` lives
  at `src[i + j*stride]` where `stride` is the value count - the inverse
  of PLAIN's own `src[i*type_size + j]` layout. `byte_stream_split_type_size`
  resolves the per-type byte width (4 for INT32/FLOAT, 8 for INT64/DOUBLE,
  `type_length` for FIXED_LEN_BYTE_ARRAY) and `decode_byte_stream_split`
  does the de-interleaving; BOOLEAN/INT96/BYTE_ARRAY have no
  `BYTE_STREAM_SPLIT` arm in the reference crate at all (a variable-length
  or non-fixed-byte-count value can't be byte-transposed this way), so
  those stay a disclosed error.

  LZ4 support needed two real pieces: `lz4_block_decompress` (the actual
  LZ4 block algorithm - a sequence of token-prefixed literal-then-match
  operations, verified directly against `lz4_flex`'s own safe decoder,
  `block/decompress_safe.rs::decompress_internal`, the exact function
  this project's own `parquet` dependency already uses for this at
  runtime) backing `CompressionCodec::Lz4Raw` directly, and
  `lz4_decompress` for the older, deprecated `CompressionCodec::Lz4`
  value, which is nominally Hadoop-framed (`lz4_try_hadoop_framed`: zero
  or more concatenated frames, each an 8-byte big-endian `(decompressed_
  size, compressed_size)` header followed by that many bytes of a raw LZ4
  block - verified against the `parquet` crate's own `lz4_hadoop_codec::
  try_decompress_hadoop`, including its citation of Hadoop's own
  `Lz4Codec.cc` as the framing's origin).

  **A real, genuinely surprising finding, not assumed from the reference
  crate's own code alone**: the reference crate's `LZ4HadoopCodec` carries
  a documented backward-compatibility fallback ("to be backward compatible
  with older versions of this library and older versions of parquet-cpp")
  for files that set the deprecated `LZ4` codec ID but don't actually use
  Hadoop framing - and a real file in the `apache/parquet-testing` corpus,
  literally named `non_hadoop_lz4_compressed.parquet`, hits exactly this
  case. Confirmed by hand-decoding its actual page bytes (not just trusting
  the filename): its first 8 bytes, read as a Hadoop frame header, claim
  an implausible ~4-billion-byte decompressed size for a 16-byte page -
  clearly not valid framing - while the *entire* 18-byte page decodes
  cleanly as a single bare LZ4 block (one 16-byte literal run, no match
  needed) to exactly the page's own declared `uncompressed_page_size`.
  `lz4_decompress` mirrors this with its own two-tier fallback (try
  Hadoop framing; on any error, retry the whole input as one bare raw
  block) - narrower than the reference crate's own three-tier chain (which
  has a middle tier for a standalone LZ4 "frame" format,
  `lz4_flex::frame::FrameDecoder`) since no real fixture in this project's
  corpus sweep ever needed that middle tier, the same "no fixture, no
  trust" boundary already drawn elsewhere in this project (old-style
  BIFF2-5 `.xls`, SAS7BDAT's non-Latin1/UTF-8 codepages).

  Verified two ways, matching every other phase in this section: the same
  independent `parquet::record` API oracle on the two core fixtures (both
  still passing on every in-scope column) and a fresh real-world corpus
  sweep, which moved from 43/63 to 50/63 exact matches once both features
  landed (the 2 `BYTE_STREAM_SPLIT` files and all 5 LZ4/LZ4_RAW/Hadoop-LZ4
  files in the corpus now match exactly), still with zero genuine,
  unexplained mismatches - the corpus test's own `assert!` on that count
  continues to pass. Three real corpus files were vendored as permanent
  fixtures (`tests/fixtures/parquet_byte_stream_split.parquet`,
  `parquet_lz4_hadoop_framed.parquet`, `parquet_lz4_non_hadoop_fallback
  .parquet` - see `tests/fixtures/parquet_PROVENANCE.md`) with their own
  dedicated tests, rather than relying on the transient, uncommitted
  corpus sweep alone to keep proving this - the same "vendor a real file
  when self-generation is genuinely impossible" call already made for the
  `unknown-logical-type.parquet` fixture above, since no ordinary writer
  tool exposes Hadoop's legacy LZ4 framing, its backward-compatible
  fallback, or `BYTE_STREAM_SPLIT` as an option.

  **Phase D (this session): Data Page V2 - still not wired into
  `columns_from_parquet`.** Picked next because it unlocks real files
  outright (several corpus files use V2 purely for its own framing, not
  for a delta encoding) and because most of the actual value-decoding
  machinery already existed from Phase B/C - V2 needed new *framing*
  logic, not a new decoder. `decode_present_values` (the PLAIN/
  RLE_DICTIONARY/`BYTE_STREAM_SPLIT` dispatch) and
  `interleave_present_values_with_nulls` (definition-level-driven null
  placement) were extracted out of the V1 `DataPage` branch into their own
  shared functions specifically so V2 could reuse them unchanged, rather
  than duplicating that dispatch a second time - a page's value encoding
  means the same thing regardless of which page format carries it.

  V2's own framing differs from V1 in two ways, both verified directly
  against the `parquet` crate's own `file/serialized_reader.rs` and
  `column/reader.rs` rather than assumed from the format's prose spec:
  first, its repetition/definition level streams carry no length prefix
  of their own at all (V1's own 4-byte-length-prefix convention doesn't
  apply here), since `DataPageHeaderV2` already gives their exact byte
  lengths directly (`repetition_levels_byte_length`/
  `definition_levels_byte_length`); second, *only* the trailing value data
  is ever compressed (gated by the header's own `is_compressed` flag,
  default true) - the level bytes are always stored raw, confirmed via
  `serialized_reader.rs`'s own `offset = rep_levels_byte_length +
  def_levels_byte_length` calculation, which is exactly how many leading
  bytes of the page are excluded from decompression. `column/reader.rs`
  also confirmed a real, easy-to-miss detail: V2 levels are always
  `Encoding::RLE` - the same RLE/bit-packing hybrid stream this project's
  own `decode_rle_bit_packed_hybrid` (built for V1's levels and dictionary
  indices) already implements, with no separate encoding choice the way
  V1's own `definition_level_encoding`/`repetition_level_encoding` header
  fields nominally allow.

  **Two real, separate bugs were found by this phase, neither one where
  it was expected.** First: `rle_boolean_encoding.parquet` uses
  `Encoding::RLE` as a genuine *value* encoding, not just a level
  encoding - confirmed directly against the `parquet` crate's own
  `RleValueDecoder::set_data`, this is only ever valid for BOOLEAN, and
  keeps V1's own 4-byte length-prefix convention even though nothing else
  about it resembles a V1 length-prefixed stream. Added as a new
  `Encoding::Rle` arm in `decode_present_values`.

  Second, and more consequential: `concatenated_gzip_members.parquet`
  exposed a real, general bug in `gzip_decompress` itself - the function
  every GZIP-compressed format in this project reads through, not
  something Parquet-specific. RFC 1952 §2.2 permits a gzip stream to hold
  multiple concatenated "members" with nothing before, between, or after
  them, and every real gzip implementation decodes and concatenates every
  member's output, not just the first - but this function's first draft
  (written well before Parquet support existed) only ever decoded one
  member and returned, silently discarding anything after it. This
  produced a genuinely confusing downstream symptom on the Parquet side
  ("truncated PLAIN value", not a gzip-level error, since the truncated
  buffer still looked like a valid-but-short prefix) rather than pointing
  at the real cause directly - exactly the kind of gap real-world corpus
  testing exists to surface that a synthetic single-member fixture never
  would. Fixed by looping until the underlying reader is genuinely
  exhausted, checked via `BufRead::fill_buf`'s own non-consuming peek (the
  only way to distinguish "one more member follows" from "the stream is
  done" without speculatively reading past a real end). A related
  regression this fix could easily have introduced, caught and fixed
  before it shipped: a *genuinely* empty, 0-byte input has zero gzip
  members, which is invalid per every real gzip decompressor (confirmed:
  Python's `gzip.decompress(b"")` raises `EOFError`) - a naive "loop while
  more data is available" restructuring would silently treat this as a
  valid empty stream instead of the `"failed to read gzip header"` error
  it always correctly produced before. `gzip_decompress` now only treats
  "nothing left to read" as a clean stop *between* members, never in place
  of the mandatory first one - locked in by
  `gzip_decompress_rejects_a_genuinely_empty_input` alongside
  `gzip_decompress_concatenates_every_member_not_just_the_first` (built
  from two copies of an existing fixture's own bytes back to back, no new
  fixture needed for that half of the fix).

  **Final numbers**: both core fixtures still match the oracle value-for-
  value, and the real-world corpus sweep moved from 50/63 to 56/63 exact
  matches (63 total minus the same 2 unrelated pre-existing oracle-crate
  limits and the 5 remaining delta-encoding files, all now failing with
  their own specific, correctly-identified `DeltaBinaryPacked`/
  `DeltaByteArray`/`DeltaLengthByteArray` "not supported yet" errors rather
  than a generic "Data Page V2 isn't supported" catch-all) - zero genuine,
  unexplained mismatches, the corpus test's own `assert!` on that count
  still passing. Three more real corpus files were vendored as permanent
  fixtures (`tests/fixtures/parquet_v2_rle_boolean.parquet`,
  `parquet_v2_concatenated_gzip.parquet`, `parquet_v2_empty_compressed
  .parquet` - see `tests/fixtures/parquet_PROVENANCE.md`) with their own
  dedicated tests, the same "no ordinary writer tool exposes this as an
  option" reasoning as Phase C's own vendored files (pyarrow's own writer
  defaults to Data Page V1, with no option to force V2 or its RLE-boolean-
  value encoding).

  **Phase E (this session): the three delta encodings
  (`DELTA_BINARY_PACKED`/`DELTA_LENGTH_BYTE_ARRAY`/`DELTA_BYTE_ARRAY`) -
  still not wired into `columns_from_parquet`.** The last remaining
  encoding gap for flat schemas, picked next because every one of this
  corpus's own delta-encoded files was already failing with a specific,
  correctly-identified "not supported yet" error rather than anything
  unexplained - a clean, well-scoped unit of work with no ambiguity about
  what was missing.

  `DELTA_BINARY_PACKED` (INT32/INT64) is the foundation the other two
  build on, verified field-by-field against the `parquet` crate's own
  `DeltaBitPackDecoder` (`encodings/decoding.rs`) before writing a line of
  Rust: a header (`block_size` - a uleb128 varint, must be a positive
  multiple of 128; `mini_blocks_per_block` - uleb128, must evenly divide
  `block_size`; `total_value_count` - uleb128, trusted from the caller's
  own already-known `num_present` instead, the same "decode exactly what's
  needed" choice every other decoder in this module already makes;
  `first_value` - a zigzag varint, checked to fit `i32` when the physical
  type is INT32, matching the reference's own checked - not wrapping -
  conversion for specifically this one field), then, per block: `min_delta`
  (zigzag varint), one raw *byte-aligned* (not bit-packed) bit-width byte
  per miniblock, then each miniblock's own `values_per_mini_block`
  (`block_size / mini_blocks_per_block`, always a multiple of 32) deltas
  bit-packed at that miniblock's own width - reusing this project's
  existing `read_bits` directly, since Parquet's own spec confirms delta
  encoding shares the identical LSB-first bit-packing convention the RLE/
  bit-packing hybrid already uses (both ride the same underlying
  `BitReader` in the reference crate). Each delta reconstructs via
  `value[i] = value[i-1].wrapping_add(raw + min_delta)`, in `i64` even for
  INT32 columns - correct because truncating a wrapping-mod-2^64 result to
  its low 32 bits at the very end is mathematically identical to
  performing the same wrapping arithmetic natively in 32-bit width
  throughout (2^32 evenly divides 2^64), letting one shared `i64`
  implementation correctly serve both physical types without duplicating
  it per width. One easy-to-miss detail confirmed directly in the
  reference rather than assumed from the format's general description: a
  miniblock's full bit-packed span is present on disk whenever it holds
  *any* real value (even one mixed with encoder-chosen padding in the same
  miniblock), but a miniblock holding zero real values at all (only
  possible as a trailing miniblock in the final block) contributes zero
  bytes to the stream - `delta_binary_packed_decode_i64` tracks this via a
  single running `remaining` counter, matching the reference's own
  `next_block`/`block_end_offset` computation.

  `DELTA_LENGTH_BYTE_ARRAY` (BYTE_ARRAY only) is a `DELTA_BINARY_PACKED`
  stream of every value's length, immediately followed by every value's
  raw bytes concatenated in declaration order with no further per-value
  framing - `decode_delta_length_byte_array` decodes the length stream via
  the function above (which is why that function threads an explicit
  `pos: &mut usize` through rather than just returning a value list: its
  callers need to know exactly where the stream ends, not just what it
  decoded), then reads each value's own bytes at that already-known
  length. `DELTA_BYTE_ARRAY` (BYTE_ARRAY and FIXED_LEN_BYTE_ARRAY) layers
  prefix-compression on top: a `DELTA_BINARY_PACKED` stream of each
  value's shared-prefix length with its *predecessor*, then a second,
  immediately-following `DELTA_BINARY_PACKED` stream of each value's own
  suffix length, then every suffix's raw bytes concatenated in order -
  `decode_delta_byte_array` reconstructs each value as `previous[..prefix_
  len] + suffix`, carrying the reference decoder's own bounds check
  (a prefix length that exceeds the previous value's own length is a
  disclosed error, not a panic) forward unchanged.

  **Verification found zero bugs** - a first for this hand-roll campaign's
  Parquet phases, matching the same "clean pass" experience TOML's own
  hand-roll had (see that entry's own writeup above): both core fixtures
  passed on the first attempt, and the real-world corpus sweep went
  straight from 56/63 to 61/63 exact matches with no fix cycle needed in
  between - the careful field-by-field verification against the reference
  decoder's own source before writing any code (rather than after, the
  more common order in this campaign's earlier Parquet phases) paid off
  directly here. The only two remaining corpus mismatches are the same
  pre-existing, already-documented oracle-crate limits (`dict-page-offset
  -zero.parquet`, `nation.dict-malformed.parquet`) - meaning **every
  flat-schema encoding gap this reader ever had is now closed**: zero
  files in the corpus fail with a disclosed "not supported yet" roadmap
  message any more. Three more real corpus files were vendored as
  permanent fixtures (`tests/fixtures/parquet_delta_binary_packed.parquet`,
  `parquet_delta_length_byte_array.parquet`, `parquet_delta_byte_array
  .parquet` - see `tests/fixtures/parquet_PROVENANCE.md`) with their own
  dedicated tests, since pyarrow's own writer has no option to force any
  of the three delta encodings on write - including real, hard-to-
  synthesize edge cases a hand-built fixture might not happen to exercise
  (`delta_binary_packed.parquet`'s own `bitwidth0` column name states its
  own edge case directly: a miniblock where every delta is identical).

  **Phase F (this session): nested Struct/List/Map reconstruction from
  definition/repetition levels - still not wired into
  `columns_from_parquet`.** By far the largest, most intricate piece of
  this whole hand-roll campaign - genuinely the hardest part of the
  Parquet format, comparable in complexity to the rest of the reader
  combined - picked next specifically because it builds directly on
  machinery already in place (this phase's own leaf-level decoding reuses
  `decode_present_values`/`decompress_page_bytes`/the RLE/bit-packing
  hybrid decoder unchanged) rather than requiring an entirely new parsing
  framework the way Arrow IPC's own FlatBuffers layer still would, and
  because 16 real corpus files were already sitting there, unlockable,
  with concrete ground truth to verify against.

  **The algorithm** (Dremel-style record assembly - reconstructing nested
  objects/arrays from a leaf column's own flat, physically-columnar
  definition-level/repetition-level/value triples) was deliberately *not*
  independently derived from the Parquet/Dremel papers' own prose. Given
  how easy this specific algorithm is to get subtly wrong (the official
  `parquet` crate's own implementation of it - see below - has a
  documented bug), this project's usual "verify against the real crate's
  source" discipline was tightened here to "translate the real crate's
  own working implementation line-for-line," not just check against it
  after the fact: `record/reader.rs`'s `Reader` enum (`PrimitiveReader`/
  `OptionReader`/`GroupReader`/`RepeatedReader`/`KeyValueReader`) and its
  `reader_tree`/`read_field`/`current_def_level`/`current_rep_level`/
  `advance_columns` methods were read in full before a line of this
  project's own `ReaderNode`/`build_reader_tree` was written, and the
  resulting structure is a direct, deliberate mirror of that reference -
  `ReaderNode::read_field` reads as a translation of `Reader::read_field`,
  not an independently-invented algorithm. Verified by hand against
  `nested_types.parquet`'s own real schema (a 3-level LIST and a MAP)
  before being trusted: tracing the exact definition/repetition-level
  threshold and schema path the reference would compute at every step of
  `reader_tree`, confirming this project's own `build_reader_tree`
  produces the identical structure - and it did, on the first real
  end-to-end test against that file, matching `pyarrow`'s own independent
  `to_pydict()` output exactly across every row and every nesting shape
  (a populated struct, a null struct, a populated list, an empty list, a
  populated map, an empty map).

  One deliberate, disclosed scope narrowing versus the reference: there is
  no dedicated `KeyValueReader`/Map reader variant. A MAP-annotated group
  is built as `Repeated` wrapping a synthetic two-field `Group` (`key`,
  `value`) - structurally identical to how a 3-level LIST wraps its own
  single `element` field, just with two fields instead of one - so a Map
  reconstructs as a JSON *array* of `{"key":..., "value":...}` objects
  rather than the reference's native keyed JSON object. This loses no
  information (every entry, key, and value is still reconstructed with
  full fidelity) and has a real advantage over the reference's own
  approach found directly while testing: a Map with a non-string key type
  (a real, legal shape - confirmed on two separate real corpus files,
  `nested_maps.snappy.parquet` and `map_no_value.parquet`) can't be
  represented as a native JSON object key at all, which is exactly why
  Arrow's own JSON writer (used as this phase's oracle, see below) refuses
  to serialize such a column outright - this reader's array-of-pairs
  representation has no such restriction, since a key of any type flows
  through the same `render_value_json` any other leaf value does. The
  Parquet spec's own further-documented edge case - a MAP whose
  `key_value` group carries no value field at all, "treat as a list" per
  the reference's own comment - is also handled, reducing to a plain
  `Repeated` over just the keys (found and fixed via a real corpus file,
  `map_no_value.parquet`, whose own `my_map_no_v` column exercises exactly
  this). The legacy 2-level LIST convention (superseded by the modern
  3-level form pyarrow and every other current writer default to) is a
  clear, disclosed error rather than a guess - no real fixture in this
  project's corpus sweep uses it, so there was nothing to verify a hand-
  roll against.

  **The oracle for this phase had to be chosen carefully, and choosing it
  became a real finding in its own right.** Every earlier Parquet phase
  in this campaign cross-checked against `parquet::record::Row` (the same
  crate's own non-Arrow read API) - but that same crate's own
  `record/reader.rs` carries a documented, upstream-acknowledged
  admission this project hadn't previously had reason to read closely:
  "the current implementation does not correctly handle repeated fields
  ([#2394])... workloads looking to handle such schema should use the
  other APIs." Discovered while researching this phase specifically, not
  assumed safe by analogy with every prior phase's own successful use of
  that oracle - continuing to rely on it here would have meant verifying
  this project's own new, unproven code against another implementation
  that's *itself* known-wrong for exactly this case. Arrow's own JSON
  writer (`arrow::json::writer::ArrayWriter`, reading via `parquet::
  arrow::arrow_reader::ParquetRecordBatchReaderBuilder`) was used instead
  - a genuinely independent, actively-maintained code path, and also the
  more relevant one to match regardless, since it's what this project's
  own *live* `columns_from_parquet` already depends on for nested columns
  today (`arrow_batch_to_json_rows`). Enabling it needed the `parquet`
  crate's own `json` Cargo feature (for `Row::to_json_value`, initially
  considered before the above finding ruled that oracle out, then kept
  enabled anyway since Arrow's own writer needed no extra feature but
  `json` was already wired up) - checked before assuming it was free, the
  same discipline as every other dependency-cost decision in this section:
  `cargo tree` confirmed it adds exactly one new edge (`serde_json`,
  already this project's own core dependency) and zero new crates.

  **Real-world corpus testing against this new oracle found four more
  genuine things worth recording, on top of the MAP-without-a-value case
  above** - none of them where a first guess would have placed them:
    1. **Arrow's own JSON writer omits a null struct field entirely**
       rather than emitting `"field": null` (found on `nullable.impala
       .parquet`) - and, separately, **drops a null-*valued* map entry
       entirely** rather than emitting `"key": null` (found on the same
       file's own `g` map column) - both confirmed as the oracle's own
       formatting choice, not a defect in this project's reconstruction
       (which correctly determined the field/entry was absent/null in
       both cases), and normalized in the comparison logic accordingly.
    2. **`arrow-json`'s own float-to-string formatter has a genuine 1-ULP
       rounding bug** - found on `nested_structs.rust.parquet`'s
       `ACTUAL_FRONTAGE.sum` field: this reader's own value
       (`20275.350000000006`) independently confirmed correct against
       `pyarrow`'s own separate C++ implementation (both agreeing
       bit-for-bit), while Arrow's own JSON writer produced
       `20275.35000000001` - traced to its own source
       (`arrow-json`'s `encoder.rs`), which formats every float via the
       `lexical_core` crate rather than `ryu`/std's `Display` (the
       formatter this project's own rendering already uses throughout),
       and confirmed the 1-ULP difference is that crate's own formatting
       bug, not a decoding difference, by comparing both float values'
       raw bit patterns directly (`0x1.3ccd666666668p+14` vs
       `...669p+14`). Compared with a tight relative-error tolerance
       rather than exact equality in the test harness - generous enough
       to absorb this specific known formatting quirk, still tight enough
       to catch a genuinely wrong value.
    3. **A real, pre-existing `parquet`/`arrow` crate limitation**, found
       on `repeated_no_annotation.parquet` (also useful for exercising a
       bare repeated group with no LIST annotation at all - the Parquet
       spec's own "implicitly a required list of required elements" case):
       that file's top-level `FileMetaData.num_rows` field is a stale `0`,
       disagreeing with the real row-group-level count of `6` - confirmed
       correct independently via `pyarrow`'s own successful 6-row read.
       `parquet::arrow::arrow_reader` clamps its own row production
       directly to that stale file-level field (`arrow_reader/mod.rs`:
       `batch_size.min(self.metadata.file_metadata().num_rows())`),
       silently producing zero rows from a file whose row groups
       genuinely hold real data - this reader was already unaffected,
       since it only ever trusts the more granular, authoritative
       row-group-level `num_rows`, never the file-level aggregate.
    4. **Arrow's JSON writer refuses to serialize a Map with non-UTF8
       keys at all** ("Only UTF8 keys supported by JSON MapArray Writer"),
       the same already-documented `arrow-cast`/`ArrayWriter` limitation
       this project's own *live* nested-column bridge
       (`arrow_batch_to_json_rows`) already works around with its own
       per-column isolation fallback - found again here on two more real
       files (`nested_maps.snappy.parquet`, `map_no_value.parquet`),
       confirming it's a real, recurring class of limitation in that
       crate rather than a one-off.

  **Final numbers**: the primary fixture (`nested_types.parquet`) matches
  both a hardcoded, `pyarrow`-verified expectation and the Arrow oracle
  exactly. The real-world corpus sweep (the same 79-file `apache/parquet-
  testing` corpus every other phase in this campaign has used, now swept
  a second time targeting exactly the 16 files the flat-schema sweep
  always skipped) shows 11 of 15 readable nested-schema files matching
  the Arrow oracle exactly - the corpus's 16th nested file
  (`large_string_map.brotli.parquet`) needs the still-unimplemented
  Brotli codec, so it's excluded from this phase's own denominator - with
  the remaining 4 cleanly bucketed as either this reader's own disclosed
  Brotli gap (1) or one of the confirmed oracle-crate limitations above
  (3), and **zero** genuine, unexplained mismatches - the corpus test's
  own `assert!` on that count passing, the same discipline every other
  corpus sweep in this campaign already enforces. Four more real corpus
  files were vendored as permanent fixtures (`tests/fixtures/
  parquet_nested_map_no_value.parquet`, `parquet_nested_repeated_no_
  annotation.parquet`, `parquet_nested_nullable_impala.parquet`, plus the
  already-committed `nested_types.parquet` - see `tests/fixtures/
  parquet_PROVENANCE.md`) with their own dedicated tests; the two files
  that specifically trigger a known oracle limitation
  (`parquet_nested_map_no_value.parquet`, `parquet_nested_repeated_no_
  annotation.parquet`) are tested against a hardcoded, `pyarrow`-verified
  expectation instead of the Arrow oracle directly, for the same reason
  those two limitations exist in the first place.

  **Still deliberately not started at the time**: the LZO/Brotli
  compression codecs (present in this project's own documented Parquet
  compression-codec list, but not exercised by any flat-schema file in
  this corpus - now found to gate exactly one real nested file too,
  `large_string_map.brotli.parquet` - so there's still no real fixture to
  verify a hand-roll against). Brotli was picked up next (see its own
  entry below); LZO remains the one Parquet codec with no real fixture
  anywhere in this project's corpus sweeps to verify a hand-roll against,
  so it stays a disclosed gap.

- **Brotli (RFC 7932) - the largest single hand-roll of this entire
  campaign, chosen deliberately over declaring it a permanent gap.**
  Sized up before starting (the same "measure before committing" step
  every other big-ticket decision in this document gets): a pure-Rust
  reference decoder (`brotli-decompressor`, the exact crate `parquet`'s
  own `brotli` feature depends on) is itself ~6,000 lines of real decode
  logic plus ~13,000 more lines of static dictionary/table data - larger
  than this project's own Zstd decoder, the previous record-holder for
  "most algorithmically complex hand-roll" in this document - to unblock
  exactly one real corpus file. Flagged explicitly to the user as a
  disproportionate-effort decision point rather than assumed; the user
  chose the full hand-roll anyway. Decode-only, matching every other
  hand-roll in this project - large-window Brotli (the rarely-used
  streaming extension permitting windows above 2^24) is a disclosed,
  out-of-scope gap, since Parquet's own Brotli usage is always a single
  self-contained block with an ordinary window and no corpus file
  exercises the extension.

  Verified the same way every other hand-roll in this campaign was: every
  algorithmic detail read directly from `brotli-decompressor`'s own
  source (`decode.rs`, `huffman/mod.rs`, `context.rs`, `transform.rs`,
  `dictionary/mod.rs`) rather than the abstract RFC 7932 prose alone -
  the same "the reference implementation's own source is the real spec"
  discipline this whole campaign already holds itself to. The single
  biggest architectural simplification versus the reference: this reader
  writes into one plain, growable `Vec<u8>` rather than a fixed-size
  ring buffer sized to the window, since this project never needs
  bounded-memory streaming decode - a self-referencing LZ77 copy is just
  "read `length` bytes starting `distance` bytes before the current end
  of output, one byte at a time" (the same overlapping-copy handling
  this project's own LZ4/gzip decoders already use), with no
  ring-buffer wraparound bookkeeping at all. A second simplification: the
  Huffman tables use one flat, `2^max_code_length`-entry array indexed
  directly by "the next N bits read LSB-first as a plain integer" rather
  than the reference's own memory-optimized two-level root/sub-table
  split - a little more memory, a meaningfully simpler and easier-to-
  verify construction, correctness hinging on one specific, confirmed-
  not-assumed detail: canonical Huffman codes are assigned MSB-first by
  the standard algorithm, but Brotli's own encoder always *writes* a
  code's bits to the LSB-first bitstream in bit-reversed order, so the
  table has to be built pre-reversed for a flat "next N bits as a plain
  integer" lookup to work at all.

  **Three real, independently-confirmed bugs were found via testing, not
  reasoned out in advance** - each caught the same way every other
  hand-roll's bugs in this document were caught: real files, a genuine
  independent oracle, and a systematic bisection down to the exact wrong
  line, not just "it didn't crash so it's probably right":
    1. **`log2_floor`'s name doesn't mean what it says.** The reference's
       own `Log2Floor(x)` is *not* the mathematical `floor(log2(x))` (the
       0-indexed bit position of the highest set bit) - it's the number
       of bits needed to represent `x` at all (`floor(log2(x)) + 1` for
       `x > 0`), confirmed by tracing the reference's own `while x != 0 {
       x >>= 1; result += 1; }` loop by hand after a real decode
       diverged. The "obvious" one-less reading silently under-reads the
       correct number of bits per raw symbol value whenever a simple
       Huffman code's `alphabet_size - 1` isn't already one less than a
       power of two (a 4-symbol block-type alphabet needs 2 bits per
       symbol, not 1) - every simple-coded Huffman table in the file
       after the first mismatched read decoded from a silently-shifted
       bit position, corrupting everything downstream.
    2. **The dictionary-vs-backreference cutoff isn't the fixed window
       bound.** This reader's first draft compared a resolved distance
       against a constant `max_backward_distance` computed once at
       stream start. The reference recomputes a *dynamic* `max_distance`
       per command instead: early in the stream (before `output.len()`
       reaches the window bound), a distance can only ever be a genuine
       back-reference if it's within what's actually been produced so
       far, so the real cutoff is `min(pos, max_backward_distance)` (the
       reference's own `custom_dict_size` term is always 0 here, since
       this project's use case never supplies a custom dictionary). Found
       on a real file whose first non-trivial distance (199) legitimately
       exceeded `output.len()` (23) at that point in the stream - not a
       corrupted file, just a real dictionary-word reference that this
       reader's fixed-cutoff first draft mis-classified as an
       out-of-bounds real back-reference instead.
    3. **The ring-buffer short-code add/subtract branch checked the wrong
       variable.** `TakeDistanceFromRingBuffer`'s own reference source
       decides whether to add or subtract the packed `kDistanceShort
       CodeValueOffset` delta based on `distance_code & 0x3`, where
       `distance_code` in that function is `raw_code << 1` (already
       shifted) - not the original, unshifted `raw_code`. This reader's
       first draft checked `raw_code & 0x3` directly, which happens to
       agree with the reference for some raw code values (any where the
       low 2 bits of `raw_code` and `raw_code << 1` coincidentally imply
       the same branch) but silently picks the wrong arithmetic sign for
       others. Found by tracing a real decode's own ring-buffer state
       (`dist_rb`/`dist_rb_idx`) bit-for-bit against a debug-instrumented
       copy of the reference decoder for the exact same input, at the
       exact command where a decoded word's content first diverged from
       ground truth (`"lazynbrown"` instead of `"lazy brown"` - the
       wrong-signed delta silently substituted a nearby-but-wrong ring-
       buffer distance, corrupting one specific 5-byte copy while every
       surrounding command stayed byte-for-byte correct, which is what
       made this the single hardest bug in this hand-roll to isolate -
       everything else "looked" right until the exact corrupted position
       was found by bisecting a live-decoded buffer against the real
       input file's own known plaintext, byte offset by byte offset).
  All three were found using the same debugging methodology: a second,
  independently-instrumented copy of the real `brotli-decompressor`
  crate (vendored locally, `eprintln!` patched directly into its own
  state machine at the exact points needed) run side-by-side against
  this reader on the *same* real compressed input, comparing every
  intermediate value - decoded code lengths, per-command insert/copy
  lengths, resolved distances, and full ring-buffer state - until the
  first point of disagreement pinpointed the exact wrong line. This is a
  more invasive verification technique than most other entries in this
  document needed (most hand-rolls here were verified by comparing final
  output only), used here specifically because Brotli's own state
  (Huffman tables, block-type ring buffers, the 4-slot recent-distance
  cache) is complex enough that "the final output differs" alone gave
  almost no signal about *where* in a multi-thousand-command decode the
  actual bug lived.

  **Verified against real files, not just synthetic round-trips**: eight
  real-`brotli`-CLI-compressed files spanning a deliberately wide range -
  an 11-byte input too short to benefit from entropy coding at all (the
  `ISUNCOMPRESSED` meta-block path); ~2,000 space-separated words from a
  small fixed vocabulary at `-q 11` (multiple literal/insert-copy/
  distance block types, a non-trivial 2-tree literal context map, the
  NPOSTFIX/NDIRECT-parameterized distance encoding - the fixture that
  caught all three bugs above); a real English pangram sentence at three
  quality levels (`-q 11`/`-q 5`/`-q 0` - short, common English words are
  exactly what Brotli's own static dictionary is tuned for, so this is
  the main coverage for dictionary-word references and their 121
  transforms); ~5,000 words from 7 fruit names (highly repetitive,
  forcing long copies and repeated-distance ring-buffer short codes);
  3,000 bytes of genuine random data (the opposite stress case - low
  compressibility, long runs of plain literal decoding); and, for
  interactive validation only (not committed, matching this project's
  own established real-world-corpus practice), this project's own
  358KB `CLAUDE.md` at three quality levels (multiple meta-blocks, heavy
  dictionary usage, extensive block-type switching across a genuinely
  large real document) and the actual official `apache/parquet-testing`
  corpus file that originally motivated this whole hand-roll,
  `large_string_map.brotli.parquet` - which turned out to contain a
  single Map entry with a **1,073,741,824-byte (exactly 1GiB) key of
  all-`a` bytes**, decoded correctly and byte-for-byte uniform by this
  reader without hanging or truncating, a real stress test of long-
  running copy execution at a scale none of the committed fixtures
  approach. That file's own row-group-level oracle comparison (via
  `arrow`'s `ArrayWriter`) independently fails with a pre-existing,
  already-documented, Brotli-unrelated limitation (a "large string"
  buffer-layout issue - confirmed against `pyarrow`'s own independent
  reader hitting a *different* but equally unrelated "nested data
  conversions not implemented" error on the identical file), so it was
  validated by direct content inspection (exact byte length, byte
  uniformity) rather than the usual oracle-comparison harness, and -
  since its own JSON-serialized oracle comparison takes 45+ seconds and
  produces gigabytes of output for a 4KB input file - deliberately not
  committed as a routine fixture; the five smaller, fast, diverse
  fixtures above (`tests/fixtures/edge_brotli_*`) carry the permanent
  regression coverage instead.

  Wired into `decompress_page_bytes` (the same per-codec dispatch
  Snappy/gzip/Zstd/LZ4/LZ4_RAW already use), but `parquet_support`
  remains dormant overall (`#[allow(dead_code)]`) - Brotli closing this
  gap doesn't by itself trigger the cutover, which still waits on LZO
  (the one remaining flat-schema codec gap) and the Arrow IPC `Union`/
  `RunEndEncoded`/`Interval`/`Duration`/`*View` audit before `arrow`/
  `parquet` can move to `[dev-dependencies]` in one deliberate step.

- **`arrow`/`parquet` (Arrow IPC/Feather half) → a hand-rolled reader
  (`arrow_ipc_support`).** The last remaining piece of this
  campaign's original arrow/parquet roadmap: Arrow IPC needs a *second*,
  entirely independent general-purpose serialization framework -
  FlatBuffers - as its own foundation, the same way Parquet needed
  Thrift. Picked up immediately after nested Struct/List/Map
  reconstruction closed out the Parquet side of this dependency, since
  it's now the only piece left. Built the same way every phase of the
  Parquet hand-roll was: every wire-format detail verified directly
  against the real `flatbuffers` crate's own read-side source
  (`table.rs`/`vtable.rs`/`follow.rs`/`vector.rs`/`primitives.rs` - the
  exact crate this project's own `arrow` dependency already uses at
  runtime) rather than the abstract FlatBuffers specification's prose,
  and every Arrow-specific field ID, table layout, and union tag value
  verified against `arrow-ipc`'s own *generated* FlatBuffers bindings
  (`gen/Schema.rs`/`gen/Message.rs`/`gen/File.rs`) - the reference
  implementation's own source standing in as "the real spec" the same way
  it has for every other hand-roll in this document.

  **Phase 1 (this session): the FlatBuffers wire format's read side, and
  Arrow IPC's own file-level framing and Schema/Field/DataType parsing -
  not yet decoding any actual `RecordBatch` buffer data, and not yet
  wired into `columns_from_arrow_ipc`.** The same "footer/schema first,
  actual data next" split Parquet's own Phase A/B used.

  FlatBuffers itself (`fb_root`/`fb_vtable_loc`/`fb_field_slot`/
  `fb_get_*`/`fb_get_ref`/`fb_read_string`/`fb_vector_*` in
  `arrow_ipc_support`): every scalar is little-endian; a *table* begins
  with a 4-byte signed offset (`SOffsetT`) pointing *backward* to its own
  vtable (`vtable_loc = table_loc - soffset`, verified against
  `BackwardsSOffset::follow`); a vtable is a sequence of 2-byte unsigned
  offsets (`VOffsetT`) - its own byte size, the table's own inline byte
  size, then one entry per declared field (`0` meaning "field absent, use
  the default" - a real, common case for a field from a newer schema
  version than the file was written with, not just a theoretical
  possibility) - giving that field's byte offset *within the table's own
  inline data*, at vtable byte offset `4 + 2*field_id` (verified against
  `VTable::get_field`). A "reference" field (string/vector/nested table/
  union payload) stores a 4-byte unsigned *forward* offset (`UOffsetT`)
  at that inline position, itself relative to its own position, which
  must be followed once more to reach the real data (verified against
  `ForwardsUOffset::follow`) - the FlatBuffers root itself is exactly this
  same forward-offset pattern, applied once at the very start of the
  buffer with no vtable involved at all. A *struct* (as opposed to a
  table) has no vtable of its own either - it's packed directly inline at
  a fixed byte layout with no field-presence flexibility, used by Arrow
  IPC for `Block`/`Buffer`/`FieldNode` (verified against `gen/File.rs`'s
  own `Block` - `offset: i64` @0, `metaDataLength: i32` @8, `bodyLength:
  i64` @16, packed into a fixed 24-byte struct with no per-field
  offsets to resolve at all).

  Arrow IPC's own file-level framing (`read_footer`): the file's last 10
  bytes are a 4-byte little-endian footer length followed by the 6-byte
  `ARROW1` magic (verified against `reader.rs`'s own `read_footer_length`
  and `FileReaderBuilder::build`, which seeks straight to those trailing
  10 bytes and works backward from there); the `Footer` table (`gen/
  File.rs`: `VT_VERSION`=4, `VT_SCHEMA`=6, `VT_DICTIONARIES`=8,
  `VT_RECORDBATCHES`=10, `VT_CUSTOM_METADATA`=12) then lives immediately
  before that trailing region, and carries the file's own `Schema` table
  plus two vectors of `Block` structs (`dictionaries`/`recordBatches`)
  giving the absolute file offset and byte lengths of every encapsulated
  message in the file. One real, disclosed difference from the reference
  reader found while researching this: `FileReaderBuilder::build` never
  actually verifies the *leading* `ARROW1` magic at the very start of the
  file at all (it has no reason to, since it never reads those bytes) -
  this reader still checks it anyway, as a cheap, real sanity check
  before trusting the rest of the file, the same "verify what's
  verifiable" discipline every other format's own magic-number check in
  this project already applies.

  Schema/Field/DataType parsing (`parse_schema`/`parse_field`/
  `parse_data_type`): a `Schema` table (`VT_FIELDS`=6) is a vector of
  nested `Field` tables; a `Field` (`VT_NAME`=4, `VT_NULLABLE`=6,
  `VT_TYPE_TYPE`=8, `VT_TYPE_`=10, `VT_DICTIONARY`=12, `VT_CHILDREN`=14,
  `VT_CUSTOM_METADATA`=16) carries its own name, nullability, a
  FlatBuffers *union* discriminant (`type_type`, a `u8` tag - verified
  against `gen/Schema.rs`'s own `Type` enum, e.g. `Int`=2,
  `FloatingPoint`=3, `Utf8`=5, `List`=12, `Struct_`=13, `Map`=17,
  `LargeList`=21) selecting which type-specific table `type_` actually
  points at, and its own `children` vector of nested `Field`s - Arrow
  expresses nesting through the *schema's own field tree* (a List/
  LargeList/FixedSizeList/Map field's children, a Struct field's
  children), a real structural difference from Parquet's flat, depth-
  first `SchemaElement` list with `num_children` counts. `Utf8`/`Binary`/
  `LargeUtf8`/`LargeBinary`/`Bool`/`Struct_`/`List`/`LargeList` are all
  empty marker tables in the FlatBuffers schema (Arrow still writes a
  real, if zero-field, table for them, but this reader never needs to
  dereference it); `Int`/`FloatingPoint`/`FixedSizeBinary`/`Decimal`/
  `Date`/`Time`/`Timestamp`/`FixedSizeList`/`Map` each carry their own
  real fields (bit width and signedness; precision; byte width; precision
  and scale; day-vs-millisecond unit; time unit and bit width; time unit
  and an optional timezone string; list size; keys-sorted flag) resolved
  directly from their own type table.

  Scoped deliberately, the same "confident common case, disclosed gap"
  discipline as every other hand-roll in this project: `Union`,
  `RunEndEncoded`, `Interval`, `Duration`, and the newer `*View` family
  (`BinaryView`/`Utf8View`/`ListView`/`LargeListView`) all resolve to a
  disclosed `ArrowDataType::Other` rather than a guess - none of them are
  types this project's own Parquet reader fully supports either, so
  matching that same scope rather than expanding it here first was a
  deliberate choice, not an oversight.

  **Verified against real files, not just the fixture generator's own
  round-trip.** `type_detection.arrow` (already a committed fixture, a
  flat `Int64` + four `Utf8` columns) parses correctly end to end - name,
  nullability, and resolved type for every one of its five columns, plus
  the correct single-record-batch block count and zero dictionary
  blocks. A second, new fixture (`tests/fixtures/edge_arrow_nested_types
  .arrow`, generated with `pyarrow`) locks in a `Struct`, a `List`, a
  parametric `Decimal(10, 2)`, and a timezone-aware `Timestamp` - every
  field's name and fully-resolved nested structure checked directly
  against what `pyarrow` itself wrote, matching exactly on the first real
  attempt. `Map`/`LargeList`/`LargeUtf8`/`LargeBinary` were additionally
  verified by hand against a second, transient `pyarrow`-generated file
  during development (not committed, since `Map`'s own nested `entries`/
  `key`/`value` structure is the same code path as `Struct`/`List` with
  different tag numbers, not a genuinely different shape needing its own
  permanent regression fixture) - every field again matched exactly,
  including Map's own two-level nesting (`Map` -> `entries: Struct` ->
  `key`/`value`).

  **Phase 2 (this session): `RecordBatch`/`DictionaryBatch` message
  parsing, buffer decoding for every scalar/nested/dictionary-encoded
  type in scope, `BodyCompression` (`LZ4_FRAME`/`ZSTD`), and the
  Streaming IPC format as a second entry point - still not wired into
  `columns_from_arrow_ipc`.** The buffer/node consumption order Phase 1
  had already researched and written up turned out to be exactly right,
  confirmed field-by-field a second time directly against
  `RecordBatchDecoder::create_array` (`reader.rs`) before writing a line
  of decode code: primitives (`Bool`/`Int`/`Float16`/`Float32`/`Float64`/
  `FixedSizeBinary`/`Decimal`/`Date`/`Time`/`Timestamp`) consume one
  `FieldNode` and 2 buffers `[validity, values]`; `Utf8`/`Binary`/
  `LargeUtf8`/`LargeBinary` consume 3 `[validity, offsets, values]`;
  `List`/`LargeList`/`Map` consume 2 `[validity, offsets]` then recurse
  into the child field's own node/buffers (the child array is decoded
  *whole*, then sliced per row via that row's own offset range - lists
  don't get their own separate node/buffer slice per row the way a
  struct's children do); `FixedSizeList` consumes 1 `[validity]` then
  recurses; `Struct` consumes 1 `[validity]` then recurses into every
  child in schema order; `Null` consumes a node but zero buffers; a
  dictionary-encoded field (any `Field` carrying a `DictionaryEncoding`,
  regardless of its own `type_type`/`type_` - see below) consumes 2
  buffers `[validity, indices]`, resolving each index against a
  separately-tracked dictionary rather than the field's own buffers.

  **A dictionary-encoded field's own value type and its index type are
  two genuinely separate things, confirmed directly against
  `convert.rs`'s own `get_data_type`/`From<crate::Field> for Field`**:
  `type_type`/`type_` on a dictionary field describe the *dictionary's
  values* (what index 0, 1, 2, ... each resolve to), while a *separate*
  `dictionary` field (`Field::VT_DICTIONARY`=12, a `DictionaryEncoding`
  table - `VT_ID`=4/`VT_INDEXTYPE`=6/`VT_ISORDERED`=8) carries the
  integer type actually stored per row plus the id used to look the
  right `DictionaryBatch` up by. `collect_dictionary_fields` walks the
  schema recursively (a dictionary-encoded field can appear nested inside
  a List/Struct/Map, not just at the top level) building one
  `dict_id -> value-typed field` map, since a `DictionaryBatch` message
  itself carries only an id and a values array with no self-describing
  type of its own - the type to decode those bytes as has to come from
  the schema's own field that referenced this id in the first place.
  Per the spec, a `DictionaryBatch` may legitimately be omitted entirely
  when every value in the column is null; `decode_dictionary_field`
  matches `RecordBatchDecoder`'s own fallback for this (an unresolved
  `dict_id` degrades to an empty dictionary rather than a hard error,
  safe since every actual index lookup is already gated on the value
  being non-null first).

  **`BodyCompression`'s own 8-byte per-buffer framing** (`RecordBatch::
  VT_COMPRESSION`=10 - its mere *presence*, not any particular codec
  value, is what signals every buffer in that batch carries this prefix;
  an uncompressed batch has no `BodyCompression` table at all) was
  verified directly against `compression.rs`'s own
  `read_uncompressed_size`/`decompress_to_buffer`: `0` means the buffer
  is genuinely empty, `-1` means the bytes that follow are already-
  uncompressed raw data (compression would have made them larger, so the
  writer skipped it), and any other value is the real target size the
  compressed bytes that follow must decompress to exactly.
  `CompressionType::ZSTD` reuses this project's own already-hand-rolled
  `zstd_support::zstd_decompress` directly, no new code needed at all.
  `CompressionType::LZ4_FRAME` needed a genuinely new decoder,
  `lz4_frame_decompress`: confirmed directly in `compression.rs` that
  Arrow IPC's own LZ4 codec goes through `lz4_flex::frame::FrameDecoder`
  - the standard LZ4 *Frame* Format (magic `0x184D2204`, a frame
  descriptor byte carrying version/block-independence/block-checksum/
  content-size/content-checksum/dict-id flags, then a sequence of
  4-byte-size-prefixed blocks each either raw or a standard LZ4 block,
  ending with an all-zero size word) - a meaningfully different envelope
  from Parquet's own raw-block/Hadoop-framed LZ4 conventions this
  project already hand-rolled for that format's own `LZ4`/`LZ4_RAW`
  codecs. Only the innermost per-block decode algorithm is actually
  shared between the two: `parquet_support::lz4_block_decompress` was
  split into a new `pub(crate) lz4_block_decompress_core` (the bare
  literal/match decode loop, running until input exhaustion with no
  target-size parameter - the loop never needed one to begin with, since
  it already terminates on its own once every byte of the block has been
  consumed) plus a thin wrapper adding Parquet's own allocation-size
  sanity check and exact-length validation, letting
  `lz4_frame_decompress` call the shared core directly for each frame
  block instead of duplicating it - a real, if small, DRY exception
  compared to every *other* dual-feature helper in this document
  (`decimal_bytes_to_string`, `f16_bytes_to_f64`, both deliberately
  duplicated instead) specifically because `parquet_support` and
  `arrow_ipc_support` share the exact same `#[cfg(feature = "parquet")]`
  gate rather than being independently togglable, so there's no
  "`--features parquet`-only build must not need the other module"
  constraint standing in the way here the way there is for Avro/Parquet
  or CBOR/Parquet's own duplicated helpers.

  **A real, later-discovered bug in that original design**: decoding
  each frame block through the shared core independently (a fresh
  `Vec<u8>` per block, then `out.extend_from_slice(...)`) is only
  correct for the LZ4 Frame format's "independent blocks" mode. Its
  default - and far more common - mode is "linked blocks", where a
  block's own matches can reference up to 64KB of already-decoded bytes
  from a *previous* block in the same frame, exactly the way a single
  LZ4 block's own matches reference its own earlier output. This
  project's only committed LZ4-frame fixture at the time
  (`edge_arrow_lz4_compressed.arrow`, 200 rows) never had a chance to
  catch this - it's small enough that `pyarrow`'s own writer never
  splits it into more than one block, so there was never a second block
  whose matches could reference the first. Found via real-world-scale
  testing rather than reasoned about in advance (see the "further
  real-world/opportunistic passes" entry below): every genuinely
  multi-block LZ4-compressed `.arrow`/`.feather` file - which is to say,
  any real file past a few thousand rows, since LZ4 is `pyarrow`'s own
  *default* Feather V2 compression - failed outright with "LZ4 match
  offset out of bounds". Fixed by giving `lz4_block_decompress_core`'s
  own block-decode loop a second, `pub(crate)` entry point,
  `lz4_block_decompress_into(input, out: &mut Vec<u8>)`, that appends
  into a caller-supplied buffer instead of always starting from an empty
  one; `lz4_block_decompress_core` itself is now a one-line wrapper
  around it. `lz4_frame_decompress` decodes every block in the frame
  into one persistent, frame-wide `out` this way, rather than resetting
  to empty per block - correct for linked blocks (a later block's
  matches can now see everything decoded so far in the frame), and
  harmless for independent blocks too (a valid encoder never emits a
  backward reference past what it declared, so accepting more history
  than a strict "independent" mode requires never produces a wrong
  answer - and this project has no independent-blocks fixture to
  justify a second, narrower code path anyway). Parquet's and ORC's own
  callers of the shared LZ4 block decoder (`lz4_block_decompress_core`,
  each page/chunk genuinely self-contained with no cross-block window in
  either of those formats) are completely unaffected, since each of
  their calls still gets its own fresh buffer exactly as before.
  `tests/fixtures/edge_arrow_lz4_multi_block.arrow` (10,000 rows,
  generated with `pyarrow`'s own `compression="lz4"` - confirmed to
  reliably force multiple linked blocks, unlike anything smaller) and
  `decodes_a_multi_block_lz4_frame_with_cross_block_back_references_
  matching_the_arrow_oracle` lock the fix in as a permanent regression
  test, verified the same way every other Arrow IPC decode test in this
  project already is: byte-for-byte against the real `arrow` crate's own
  independent reader plus its JSON writer, not just "doesn't error."

  **The Streaming IPC format** (`read_arrow_ipc_stream_rows`) shares
  every message-parsing/decode function already built for the File
  format - `parse_message`, `decode_record_batch`,
  `decode_dictionary_batch` - but has no magic/footer/`Block` list to
  lean on at all: messages are read sequentially from byte 0 until either
  a genuine end-of-stream marker (a message whose own length prefix is
  `0`) or the input is exhausted, and the very first message is always
  the schema itself (there's no footer to read it from up front the way
  the File format has). Confirmed directly against `arrow-ipc`'s own
  `MessageReader::maybe_next`/`StreamReader::read_meta_len` that a
  message's own metadata-length prefix is already the *exact* byte count
  to read for its FlatBuffers `Message` table - already inclusive of
  whatever padding the writer added to keep the block 8-byte aligned, so
  a reader just reads exactly that many bytes with no further rounding,
  the identical convention the File format's own `Block::
  meta_data_length` already uses.

  **Verified against real files, not just this phase's own reasoning
  about the reference source**, all generated with `pyarrow` (matching
  this project's established fixture-generation convention) since none
  of these shapes were reachable from the fixtures Phase 1 already had:
  `edge_arrow_dictionary_encoded.arrow` (a genuine dictionary-encoded
  string column) and `edge_arrow_dictionary_with_nulls.arrow` (the same,
  but with real null values interleaved, exercising
  `decode_dictionary_field`'s own validity-bitmap check ahead of the
  index lookup - a genuinely distinct code path from a plain nullable
  column) both decode correctly; `edge_arrow_lz4_compressed.arrow` (200
  rows, large/repetitive enough that pyarrow's own writer reaches for
  genuine multi-block LZ4 frames rather than skipping compression as not
  worth it) and `edge_arrow_zstd_compressed.arrow` both decode correctly
  through `decompress_ipc_buffer`; `edge_arrow_stream.arrows` (the
  Streaming format's own entry point, with a dictionary-encoded column
  too) and `edge_arrow_stream_delta_dict.arrows` (two `write_batch` calls
  sharing one column whose dictionary genuinely grows from 2 to 3 values
  between them via `emit_dictionary_deltas=True` - confirmed independently
  via `pyarrow`'s own read of the exact same file before trusting it as a
  real, not just theoretical, `isDelta` batch) both decode correctly,
  the latter exercising the `dictionaries.entry(id).or_default().
  extend(values)` append path rather than only ever hitting the replace
  path a non-delta batch takes. Cross-verified via the same "read the
  file both ways, compare the JSON" approach the Parquet nested-
  reconstruction phase established, but with a genuinely more direct
  oracle available this time: `arrow::ipc::reader::FileReader`/
  `StreamReader` piped through `arrow::json::writer::ArrayWriter` *is*
  exactly what this reader is trying to replicate (unlike Parquet's own
  phase, which had to route around a documented upstream bug in the
  `record::Row` API for repeated fields and use the Arrow bridge as a
  substitute oracle instead), so there's no equivalent detour needed
  here. One real rendering difference from Parquet's own convention was
  found this way, not assumed in advance: Arrow's JSON writer renders a
  `Decimal128`/`Decimal256` value as a genuine JSON *number* (via an f64
  conversion - confirmed by the oracle test failing on `"100.50"` vs
  `100.5` before the fix, not reasoned out ahead of time), not the
  string Parquet's own `render_value_json` always uses for the same
  logical type - `render_arrow_scalar`'s own Decimal case matches this
  rather than carrying the string convention over unchanged. The oracle
  comparator itself needed two of the same tolerances Parquet's own
  nested-reconstruction test already established (a null struct-field or
  map-entry value silently dropped from the JSON object rather than
  rendered as `null`, handled by unioning keys from both sides and
  defaulting an absent one to `Null`; a timezone-aware timestamp string
  carrying a trailing `Z`/`+00:00`/zero-padded-fraction this reader's own
  naive rendering doesn't add) - real, independently-rediscovered quirks
  of `arrow-json`'s own writer, not anything specific to either reader.

  **Phase 3 (this session): `Union`/`RunEndEncoded`/`Interval`/`Duration`/
  the `*View` family - closing a real, audited gap, not a cosmetic
  cleanup.** These five had sat as a disclosed `ArrowDataType::Other`
  scope boundary since Phase 1, on the same "matches Parquet's own
  equivalent boundary" reasoning documented above - but that boundary
  was never actually checked against what the *live*, crate-based reader
  this project ships today already does with a column of one of these
  types. It was worth checking specifically because the planned cutover
  policy is "full parity, one deliberate step" (stated at the end of
  every phase in this section) - so before this hand-roll could
  legitimately call itself done, "is Parquet's own scope boundary
  actually the right one to copy here" needed a real answer, not an
  assumption.

  The answer, read directly out of the exact crate version this project
  depends on (`arrow-cast` 59.2.0's `display.rs`, `arrow-schema`
  59.2.0's `datatype.rs`, `arrow-array` 59.2.0's `cast.rs`) rather than
  assumed from the type names alone: **all five are already fully
  readable through `columns_from_parquet`/`columns_from_arrow_ipc`'s own
  live `arrow_type_label`/`array_value_to_string` path today.**
  `array_value_to_string`'s dispatch (`make_default_display_index`)
  explicitly handles `Union`, `RunEndEncoded`, `Utf8View`/`BinaryView`,
  and `ListView`/`LargeListView` by name; `Duration`/`Interval` aren't
  *named* in that dispatch at all, but both are among the types
  `downcast_primitive_array!` treats as genuine primitive arrays (backed
  by one native scalar per row, confirmed directly in `arrow-array`'s own
  `downcast_primitive!` macro, which lists every `Interval`/`Duration`
  unit combination explicitly), so they're already covered by the same
  generic primitive-array branch every ordinary numeric column already
  goes through. The only thing the live reader gets wrong for these five
  is cosmetic: `arrow_type_label`'s `other => format!("{other:?}")`
  fallback reports a Debug-formatted type name (e.g.
  `"Duration(Millisecond)"`) instead of a friendly `current_type` label
  like every other type gets - the *values* were never actually
  unreadable. That makes this hand-roll's old `ArrowDataType::Other(tag)
  => bail!(...)` a real regression versus what ships today, not a
  defensible parity boundary the way LZO or Arrow IPC's own still-`Other`
  scope genuinely is (nothing in the *live* reader can read an LZO-
  compressed Parquet page either) - so, unlike LZO, these five needed
  real implementation work before the eventual cutover could honestly
  claim parity.

  **Duration** slots in almost for free, since it already goes through
  the exact same node + `[validity, values]` shape (confirmed directly
  against `RecordBatchDecoder::create_array`'s own fallback branch,
  which every primitive type this reader didn't special-case already
  used) - the only new work is its own 8-byte-always native width
  (regardless of unit) and a rendering choice. Unlike Interval (below),
  Duration's own oracle rendering *is* worth matching exactly: `arrow-
  json`'s encoder routes any `DataType::is_temporal()` type (which
  includes both Duration and Interval, confirmed directly in `arrow-
  schema`) through `ArrayFormatter`, and Duration's own `DisplayIndex`
  impl (`duration_display`/`duration_option_display` in `arrow-cast`)
  renders through `chrono::TimeDelta`'s `Display` - a genuine ISO 8601
  duration string (`PT5S`, `PT1.5S`, `-PT2.5S`, `P0D` for exactly zero),
  not an ad hoc format, so `format_arrow_duration` replicates it exactly:
  decompose the raw `i64` (scaled to nanoseconds via `i128` to avoid
  overflow) into `(abs_secs, frac_ns)` and strip trailing zeros from the
  9-digit fraction the same way chrono's own significant-digit loop
  does. Two of `TimeDelta`'s own construction limits are replicated too
  (`try_seconds` rejects `|raw| > i64::MAX/1000`, `try_milliseconds`
  rejects only `i64::MIN`), rendering the same literal `"<invalid>"`
  string the oracle falls back to rather than a computed - and wrong -
  value.

  **Interval** is the one deliberate non-oracle-matched rendering in
  this batch. `arrow-cast`'s own three `DisplayIndex` impls for
  `IntervalYearMonthType`/`IntervalDayTimeType`/`IntervalMonthDayNanoType`
  are an ad hoc English-sentence format ("N years M mons", "N days N.NNN
  secs") with no real standard behind it - a genuinely different case
  from Duration's real ISO 8601 grammar, so it isn't worth chasing
  byte-for-byte the way every other oracle-matched rendering in this
  project is. `render_arrow_scalar`'s Interval arm instead emits a plain
  JSON object naming the type's own real fields (`{"months": N}` for
  YearMonth; `{"days": N, "milliseconds": N}` for DayTime; `{"months":
  N, "days": N, "nanoseconds": N}` for MonthDayNano) - at least as
  informative, and far simpler to keep correct than replicating a
  multi-branch prefix-joining sentence builder. Byte layout for all
  three (`#[repr(C)]`, confirmed directly in `arrow-buffer`'s own
  `interval.rs`) is `months: i32` for YearMonth (4 bytes); `days: i32,
  milliseconds: i32` for DayTime (8 bytes); `months: i32, days: i32,
  nanoseconds: i64` for MonthDayNano (16 bytes) - all little-endian, the
  same as every other Arrow buffer. Verified two ways: direct, hand-
  computed `render_arrow_scalar` unit tests cover all three units
  (`render_arrow_scalar_renders_every_interval_unit_as_a_structured_object`),
  since `pyarrow`'s own Python API has no constructor for YearMonth or
  DayTime intervals at all (only `month_day_nano_interval()`) - and a
  real `pyarrow`-generated MonthDayNano file is checked against a
  hardcoded, hand-verified expectation for full end-to-end pipeline
  coverage (`decodes_a_month_day_nano_interval_file_against_a_hardcoded_expectation`),
  not the oracle, for the reason above.

  **`Utf8View`/`BinaryView`** use Arrow's "German string" view layout
  (verified directly against `arrow-data`'s own `byte_view.rs`,
  `ByteView`/`MAX_INLINE_VIEW_LEN`): a fixed 16-byte view per row
  (`length: u32`, then either up to 12 inline data bytes when `length <=
  12`, or a 4-byte prefix - redundant with the real data, so this reader
  never reads it - plus a `buffer_index: u32` and `offset: u32` into one
  of the column's own trailing data buffers when it's longer). The
  buffer *count* for one of these columns isn't fixed by its type the
  way every other column's is - it genuinely varies batch to batch - so
  it comes from a side channel this reader hadn't parsed before now:
  `RecordBatch`'s own `variadicBufferCounts` field (`VT_VARIADICBUFFER
  COUNTS` = 12, a plain `Vector<i64>`, one entry per `Utf8View`/
  `BinaryView` column in schema-encounter order), popped from the front
  exactly the way `RecordBatchDecoder::create_array`'s own
  `variadic_counts.pop_front()` does. `fb_read_i64_vector` (a small new
  FlatBuffers scalar-vector reader, alongside `fb_read_i32_vector` for
  Union's own `typeIds` below) reads it the same way every other packed-
  scalar FlatBuffers vector in this project already is.

  **`ListView`/`LargeListView`** carry 3 buffers (`[validity, offsets,
  sizes]`, confirmed directly against `RecordBatchDecoder::
  create_list_view_array`) instead of plain `List`'s 2
  (`[validity, offsets]`) - each row `i` independently covers
  `child[offsets[i]..offsets[i]+sizes[i]]` rather than `List`'s
  N+1-cumulative-boundary convention, which is what actually lets a
  `ListView`'s rows reference non-contiguous or reordered spans of its
  own child array (the entire point of the view variant existing at
  all). `read_i32_n`/`read_i64_n` (new, since this is a genuinely
  different convention from `read_i32_offsets`/`read_i64_offsets`'s own
  N+1-length reads) read exactly `len` independent values for both the
  offsets and sizes buffers.

  **`RunEndEncoded`** carries no buffers of its own at all beyond its
  own `FieldNode` (for its logical row count) - its two children
  (`run_ends`, `values`, always in that fixed order per the IPC spec)
  are decoded as complete, ordinary arrays immediately after it,
  confirmed directly against `RecordBatchDecoder::create_array`'s own
  `RunEndEncoded(run_ends_field, values_field)` arm. Expanding back to
  one value per logical row means repeating `values[k]` `run_ends[k] -
  run_ends[k-1]` times (run 0 implicitly starts at 0) - `decode_run_end
  _encoded` caps every run's repeat count at however many logical rows
  are still actually needed, rather than trusting a run length read
  straight from the file, so a corrupted or adversarial `run_ends` value
  can't force an unbounded allocation the way an uncapped read would.

  **`Union`** (Sparse and Dense mode) is the structurally largest of the
  five, and the one place this phase drew a real, disclosed scope
  boundary rather than chasing full fidelity: this reader targets IPC
  format version V5 onward only (the version every modern writer,
  including this project's own `pyarrow`-based fixture generator,
  emits) - a legacy V4 file's extra leading validity buffer on a Union
  column isn't read, the same kind of version boundary this reader's
  message-framing layer already draws for pre-continuation-marker
  files. `type_ids` is one signed byte per row (read for exactly `len`
  bytes, not length-prefixed); Dense mode additionally carries one
  `i32` value-offset per row into whichever child that row's type-id
  resolves to, while Sparse mode has no offsets buffer at all - every
  child is already the same length as the parent, so a Sparse row uses
  its own row index directly into the resolved child. `Union.typeIds`
  (the FlatBuffers vector pairing each child with the runtime type-id
  byte that selects it) is genuinely arbitrary, not necessarily a dense
  `0..n` range, confirmed directly against `gen/Schema.rs`'s own
  `Union::typeIds` accessor - defaulting to the implicit `0..children
  .len()` range only when the file omits it entirely, matching
  `arrow-ipc`'s own `UnionFields` resolution. A resolved row's rendered
  value is the child's own value unwrapped directly, not `{field_name:
  value}` - Union has no single field name of its own to wrap it in.
  There's no oracle at all to verify this rendering against, a first for
  this whole campaign's Arrow IPC work: `arrow-json`'s own `encoder.rs`
  has no `DataType::Union` case anywhere in its dispatch, falling
  through to a hard `"Unsupported data type for JSON encoding"` error -
  confirmed by reading its source, not by a failed test. Both Sparse and
  Dense fixtures were instead independently checked against `pyarrow`'s
  own `to_pylist()` on the exact same file before being trusted
  (`[1, 1.5, 2, None]` for Dense, `[1, 2.5, 3, 4.5]` for Sparse) and
  locked in as hardcoded-expectation tests.

  **Two real, pre-existing bugs were found along the way - both genuine
  default-value mismatches, not anything to do with the buffer-decoding
  logic above.** `Duration`'s own oracle-comparison test failed
  immediately on a real `pyarrow`-written Millisecond-unit column: every
  value rendered 1000x too large (`"PT1500S"` instead of `"PT1.5S"`).
  Traced to `gen/Schema.rs`'s own `Duration::unit()` accessor, which
  defaults to `TimeUnit::MILLISECOND` when the field is absent - *not*
  `SECOND` (0), confirmed directly in its source
  (`Some(TimeUnit::MILLISECOND)`) rather than assumed the way `Time`/
  `Timestamp`'s own genuinely-`SECOND`-or-`MILLISECOND`-respectively
  defaults might suggest by analogy. A Millisecond-unit Duration column
  is exactly the shape any compliant FlatBuffers writer omits the
  `unit` field for at all (`TimeBuilder`/`DurationBuilder`'s own
  `push_slot(..., unit, TimeUnit::MILLISECOND)` skips writing a field
  that already equals its declared default - the standard convention,
  not a `pyarrow`-specific quirk), so this reader's old `fb_get_i16(...,
  0)` fallback silently misread every such column as Second-precision.
  Checking whether the *same* mistake existed anywhere else this project
  already shipped - rather than declaring the one instance found fixed
  and moving on - surfaced a second, independent instance in code from
  an *earlier* phase (Phase 1's own `Time` parsing, not part of this
  session's new work at all): `Time::unit()` defaults to
  `TimeUnit::MILLISECOND` too (confirmed the same way), while this
  reader's existing `Time` arm had defaulted to Second since the day it
  was written. `edge_arrow_time_units.arrow` (`pa.time32('s'/'ms')`/
  `pa.time64('us'/'ns')`, `pyarrow`-generated) locks both fixes in via
  the same oracle-comparison path every other Arrow IPC test in this
  project already uses - and fixing it surfaced one more small, genuine
  finding of its own: `arrow-cast`'s own `NaiveTime` Display drops a
  `.000`/`.000000`/`.000000000` fraction entirely when it's exactly
  zero (confirmed via the oracle rendering midnight as bare `"00:00:00"`
  where this reader's own `format_hms_frac` always pads to a fixed
  width), a formatting-only divergence the existing oracle comparator's
  own `T`-scoped tolerance didn't yet cover for a *bare* time value (as
  opposed to a full timestamp) - extended to match, scoped narrowly by
  checking the string's actual `HH:MM:SS` shape (byte offsets 2 and 5
  are `:`) rather than "contains a colon anywhere," so it can't
  accidentally paper over a genuine mismatch in an unrelated colon-
  containing string column.

  Verified with real `pyarrow`-generated fixtures throughout, each
  locked in as a permanent regression test:
  `edge_arrow_duration.arrow`/`edge_arrow_run_end_encoded.arrow`/
  `edge_arrow_view_types.arrow`/`edge_arrow_list_view.arrow`/
  `edge_arrow_time_units.arrow` (all compared against the real
  `arrow::json::writer::ArrayWriter` oracle, since all five genuinely
  have one) and `edge_arrow_interval.arrow`/`edge_arrow_union_dense
  .arrow`/`edge_arrow_union_sparse.arrow` (compared against a hardcoded,
  hand/`pyarrow`-verified expectation instead, for the two disclosed
  reasons above).

  **The cutover (a later session): wiring both readers into the live CLI,
  and moving `arrow`/`parquet` to `[dev-dependencies]`.** With every
  behavior this project documents for Parquet/Arrow IPC matched and
  verified across dozens of fixtures and several real-corpus sweeps
  (the one exception being LZO - see below), `columns_from_parquet`/
  `columns_from_arrow_ipc` were switched over in one deliberate step, the
  same policy every earlier phase in this section already promised: both
  functions now call straight into `parquet_support::profile_parquet_file`/
  `arrow_ipc_support::profile_arrow_ipc_file`, and the old crate-based
  implementation (`arrow_type_label`, `is_nested_arrow_type`,
  `arrow_batch_to_json_rows`, `profile_arrow_batches`) was deleted
  outright rather than kept dormant alongside the new path.

  **The architecture turned out simpler than the old crate-based reader's
  own two-path split** (a fast scalar path via `array_value_to_string`,
  a slower JSON-bridge path via Arrow's own JSON writer for nested
  columns only). Both hand-rolled readers already reconstruct *every*
  top-level field - flat or nested - through the identical recursive
  engine (`decode_row_group_nested` for Parquet, `read_arrow_ipc_file_rows`
  for Arrow IPC), proven correct for flat fields too by
  `nested_types.parquet`'s own mix of a flat `user_id` alongside a
  struct/list/map back when nested reconstruction was first built - so
  there was no need to keep a second, separate fast path around at all.
  `profile_parquet_file`/`profile_arrow_ipc_file` each do exactly one new
  thing per top-level field: decide whether it needs `profile_column`
  (a flat scalar, with `current_type` from a new label function -
  `parquet_leaf_type_label`/`arrow_ipc_type_label` - mirroring
  `arrow_type_label`'s old vocabulary) or `profile_json_path` (anything
  nested, which - now that every type this project supports actually
  decodes - includes `RunEndEncoded`/`Union` whenever their own child
  type happens to be nested too, not just `List`/`Struct`/`Map`
  outright). Parquet decides this statically from the schema tree itself
  (`SchemaNode::Primitive` that isn't `Repeated` - a repeated
  *primitive* with no wrapping group, `repeated_no_annotation.parquet`'s
  own real shape, is still a list from this reader's perspective even
  though its `SchemaNode` variant is the same one a genuinely flat
  column uses); Arrow IPC needs a small recursive check instead
  (`arrow_data_type_is_nested`), since a `Union`/`RunEndEncoded` can
  legally wrap an already-nested type in a way Parquet's own schema tree
  never allows a bare primitive to. Both label functions give Time/
  Duration/Interval/Union/RunEndEncoded their own clean names
  (`"Time"`/`"Duration"`/`"Interval"`/`"Union"`/`"RunEndEncoded"`)
  instead of perpetuating `arrow_type_label`'s old Debug-formatted
  fallback for exactly these types - that fallback was never a
  deliberate, documented design to begin with, just an acknowledged wart
  from before this reader could decode them, so cutting over was the
  right moment to give them a real label rather than carry the wart
  forward unchanged.

  **One real, deliberate, disclosed behavior change survived the
  cutover, caught immediately by the existing test suite rather than
  found later**: a Parquet Map column now always reconstructs as an
  array of `{"key", "value"}` pairs (this reader's own design choice
  from the nested-reconstruction phase, made specifically so a non-UTF8
  map key - illegal for a native JSON object key - has somewhere to go)
  rather than the old crate-based reader's native keyed JSON object via
  Arrow's own JSON writer. `current_type` for such a column is now
  `"Vec<object>"`, flattening into fixed `.key`/`.value` sub-columns,
  instead of the old `"object"` current_type flattening into one
  sub-column *per distinct map key*. This is a real trade-off, not free:
  the old shape was more immediately readable for the common case (a
  low-cardinality, string-keyed map, where one sub-column per key is
  genuinely informative at a glance), while the new shape is less
  immediately readable but handles every map correctly regardless of key
  type - a Map with non-UTF8 keys (`edge_map_non_string_key.parquet`,
  the exact shape that used to force the old reader's own per-column
  isolation fallback, `current_type: "Map"` plus a disclosed "could not
  be converted" note) now profiles completely normally, both its key and
  value columns fully typed. `parquet_map_and_dictionary_columns_are_handled`
  and `parquet_map_with_non_string_keys_is_profiled_normally` (renamed
  from `..._does_not_sink_the_rest_of_the_file`, since there's no longer
  anything for it to sink) lock the new, better behavior in.

  **No equivalent to the old reader's per-column failure isolation was
  built for either hand-rolled reader**, a real, disclosed narrowing
  accepted deliberately rather than chased: the old isolation trick
  (retry each nested column's JSON conversion independently so one
  Arrow-JSON-writer limitation didn't cost every other column) doesn't
  have a natural equivalent here, since both readers decode every leaf
  of a row group through one shared cursor map built up front - a single
  unsupported leaf (chiefly, Parquet's own disclosed LZO gap) now fails
  the whole row group rather than degrading just its own column. This is
  the same category of accepted, disclosed narrowing as LZO's own
  "no fixture, no trust" boundary already documented above, not a new
  kind of gap - a real file that happens to use LZO is already outside
  what this project promises to read correctly, this just changes *how*
  that shows up (a clean file-level error instead of one disclosed
  placeholder column).

  **Verified two ways before the cutover was trusted**: the full existing
  test suite (`cargo test --features full` - every fixture, every
  documented Parquet/Arrow IPC behavior from every phase above) passed
  against the new code path with only the two intentional Map-related
  assertion updates above, no other changes needed anywhere in either
  reader; and a fresh real-world corpus sweep against the same 79-file
  `apache/parquet-testing` corpus this campaign has swept repeatedly
  (crash-safety only this time, not oracle value-matching, since
  `decode_row_group_nested`'s own correctness was already exhaustively
  proven against this exact corpus in the nested-reconstruction phase
  above) - 77 of 79 files read successfully, the remaining 2 failing
  with the same two long-documented, pre-existing limitations
  (`alp_extended.zstd.parquet`'s unrecognized experimental encoding,
  `dict-page-offset-zero.parquet`'s own page-header gap) rather than
  anything new, and zero panics throughout.

  **`arrow`/`parquet` moved to `[dev-dependencies]`** in the same commit,
  the same "kept only as this project's own cross-verification oracle"
  treatment every other replaced crate in this document's history
  already got - confirmed structurally, not just assumed, via `cargo
  tree --features full -e normal` (empty - neither crate appears in the
  shipped build's dependency graph at all) versus `cargo tree --features
  full -e normal,dev` (both present). Removing the module-level
  `#[allow(dead_code)]` from `parquet_support`/`arrow_ipc_support` that
  had covered their dormant period surfaced a real, if unglamorous, tail
  of genuinely-unused code that lint alone had been masking: three
  functions (`decode_column_chunk`/`interleave_present_values_with_nulls`
  - the original flat-schema-only fast path, superseded by nested
  reconstruction handling flat fields too, but kept `#[cfg(test)]` since
  it's still a real, independent second implementation
  `decode_column_chunk_matches_the_record_api` cross-checks against; and
  `read_arrow_ipc_stream_rows`, kept `#[cfg(test)]` for the same reason
  as always - this project's CLI never reads a raw Arrow stream file,
  only the File format) and roughly a dozen individual struct/enum-
  variant fields parsed for full fidelity to the real Thrift/FlatBuffers
  schema but never actually consumed downstream (`FileMetaData.num_rows`,
  deliberately unused since it's the exact field already documented
  above as unreliable in real files; `ArrowDataType::Timestamp.timezone`,
  unused because this reader's own Timestamp rendering is always a
  naive, no-offset string; and several more of the same "parsed for
  completeness, not currently needed" shape) - each given a narrow,
  specific `#[allow(dead_code)]` with its own explanation, rather than
  reintroducing a blanket module-level suppression that would hide any
  *future* genuinely-dead code the same way the dormant-era attribute
  had been hiding this backlog.

  One disclosed cost of the move worth stating plainly, since it's
  larger than any other crate this project has ever retired to dev-only
  status: Cargo has no notion of an *optional* dev-dependency, so
  `cargo test` now always compiles `arrow`+`parquet` regardless of which
  `--features` are passed - a real addition to clean test-build time
  given their own documented ~7-9 minute cold-cache weight, unlike every
  lighter oracle crate this project has already accepted the identical
  trade-off for. `cargo build`/`cargo build --release` (the shipped
  binary, for any feature selection) are completely unaffected either
  way, which is the property that actually matters for this project's
  own stated dependency-weight concerns.

  **LZO stays permanently declined - checked properly, not just left
  aside on the original assumption.** A later session revisited it
  specifically to see whether the "no fixture, no trust" gap could
  actually be closed, and found the situation is more conclusive than
  "no fixture happens to exist yet": neither of the two reference
  implementations this whole campaign already leans on for everything
  else Parquet-related actually *implements* LZO at all. The real Rust
  `parquet` crate's own `compression.rs::create_codec` has no `LZO` arm
  whatsoever - it falls through to a generic "not supported yet" error,
  confirmed directly in its source, not assumed from the crate's own
  public `Compression::LZO` enum variant existing (that variant exists
  only so file *metadata* naming LZO round-trips and CLI tools can name
  it, not because anything can actually decode one). Arrow's C++
  implementation (via `pyarrow`) gives the identical answer even more
  bluntly on an attempted write: "LZO compression is supported by the
  Parquet format in general, [but] is currently not supported by the
  C++ implementation." And the official `apache/parquet-format` spec's
  own `Compression.md` gives LZO a single, un-detailed sentence ("a
  codec based on or interoperable with the LZO compression library"),
  with none of the framing detail the deprecated `LZ4` codec's own
  entry at least discloses (that one names its "additional undocumented
  framing scheme" outright, which is exactly what let this project's
  own `hadoop_lz4_compressed.parquet`/`non_hadoop_lz4_compressed.parquet`
  fixtures pin down and hand-roll correctly in an earlier phase). LZO
  the *algorithm* itself is entirely tractable to hand-roll in isolation
  - a small, fully published byte-stream grammar (LZO1X, the variant
  every real LZO compressor emits) with permissively-licensed pure-Rust
  reference implementations already on crates.io (`am-lzo1x`, written
  explicitly from the grammar prose published in the Linux kernel's own
  `Documentation/staging/lzo.rst`, not from any GPL source) to verify
  against - the genuinely unresolvable part is Parquet's own *framing*
  around it, which no real file, no real implementation, and no detailed
  spec text exists anywhere to confirm. Implementing it anyway would
  mean guessing at that framing with literally nothing to check the
  guess against - a real, qualitative break from the "verified against
  a real file or a real independent implementation before being
  trusted" bar this entire hand-roll campaign has held itself to
  without exception. LZO is accordingly the sole remaining, permanently
  disclosed gap in this entire multi-session hand-roll, retired to the
  same category as "No DuckDB" in the Known Limitations section below -
  not a weaker case than that one, a stronger one, since it's not
  even a dependency-weight tradeoff to reconsider
  later, just nothing real anywhere to verify against. Moot for Arrow
  IPC specifically either way, since its own `BodyCompression` union
  only ever offers `LZ4_FRAME`/`ZSTD` - there's no LZO codec value to
  ever add on that side regardless.

- **`ambers` → a hand-rolled reader (`spss_support`), unlike every other
  entry in this list.** Every prior hand-roll in this document replaced a
  crate this project already depended on at runtime; SPSS is the one
  exception - this project's own earlier "No SPSS" decision (see the
  Known limitations section's history) was declined purely over
  `ambers`'s then-unconditional `arrow` v57 dependency as a *runtime*
  cost, never a judgment that the format itself was too hard to hand-roll.
  Once Parquet/Arrow IPC's own cutover moved this project's `arrow`/
  `parquet` to `[dev-dependencies]` (see above), there was nothing left in
  the shipped build for `ambers`'s own `arrow` dependency to add weight
  to or dedupe against - so SPSS support went straight to a hand-rolled
  reader from the very start, verified against `ambers`'s own source the
  same "read the real crate's source as the spec" way every other format
  in this document was, rather than ever shipping `ambers` as a runtime
  dependency first and replacing it later.

  The on-disk format layers the same way Stata's own binary form does (a
  real, if coincidental, family resemblance between statistical-package
  formats of a similar vintage): a fixed 176-byte header (`$FL2`/`$FL3`
  magic, a layout code selecting endianness - only the little-endian
  layout this reader has real files to verify against is supported, the
  same disclosed boundary Stata's own big-endian gap already draws for an
  identical reason), then a self-describing dictionary section built from
  a handful of typed records: type-2 variable records (one per column,
  each carrying its own declared width, print/write format, and
  optionally a declared missing-value specification), type-3/4 value-label
  records (the labels are read and surfaced - see "Variable and value
  labels" below), type-6 document records, and type-7 "info"
  extension records dispatched by subtype - of which this reader only
  actually needs four (machine-integer info for a codepage fallback, long
  variable names, very-long-string segment widths, and the file's own
  declared text encoding name), with every other subtype skipped by byte
  length alone, the same "unknown fields are safe to ignore" contract this
  project's Thrift/FlatBuffers-based Parquet/Arrow IPC readers already
  rely on for the identical reason.

  Three format-specific details were worth getting right, each confirmed
  against `ambers`'s own source rather than assumed from a spec summary:
    1. **SYSMIS, SPSS's own system-missing sentinel, is a specific bit
       pattern - genuinely `-f64::MAX` (`0xFFEF_FFFF_FFFF_FFFF`), not a
       NaN** - confirmed directly against `ambers`'s own test coverage
       before trusting it, since a NaN-based check would have silently
       missed every real missing value in every fixture.
    2. **A variable's own declared missing-value specification is
       genuinely separate from SYSMIS**, and is checked independently:
       up to three discrete values, or a range (optionally plus one more
       discrete value) for a numeric variable, or up to three discrete
       string values for a string variable - the same "missing values
       never fake a type change" treatment this project's Stata reader
       already gives its own `.`-through-`.z` missing markers, just via a
       different on-disk mechanism.
    3. **"Very long string" (VLS) reconstruction.** A string variable
       wider than 255 bytes is split across multiple named 32-slot
       (256-byte) segments, each holding up to 255 *useful* bytes (not
       256 - the format's own one-byte-per-segment overhead) - confirmed
       against `ambers`'s own `push_string_from_raw_slots`, including the
       specific detail that a segment's own trailing slot-alignment
       padding has to be stripped via a running cumulative-byte-count
       truncation *after* each segment is appended, not just once at the
       very end, or a later segment's real content gets silently
       corrupted by an earlier segment's own padding bytes.

  "Bytecode" compression (SPSS's own default RLE-style scheme, distinct
  from `.zsav`'s own separate zlib-block layer - both fully supported,
  see the Architecture section's own SPSS entry) is a stateful
  decompressor whose 8-byte control
  blocks never align with a case (row) boundary, so its decode state has
  to persist across `next_slot` calls rather than resetting per row - the
  same shape this project's own gzip/zstd decoders already have for an
  analogous reason. A native date/time/datetime variable is stored as a
  plain numeric offset from SPSS's own epoch (1582-10-14, the start of
  the Gregorian calendar - not the Unix epoch), converted through this
  project's already-verified `EpochDate`/`EpochTime`/`EpochDateTime`
  formatters after a single fixed-offset subtraction, the same "reuse
  already-proven civil-calendar arithmetic rather than re-deriving a
  second implementation" choice this project's dBase reader already made
  for Julian Day Number dates.

  Verified against the real `ambers` crate (kept as a dev-only oracle, the
  same treatment every other replaced crate in this document already
  gets, in `spss_reader_matches_the_ambers_crate_output_exactly`) on a
  `type_detection.sav` fixture (the same UUID/email/IPv4/date convention
  every other format's own fixture already uses, generated via
  `pyreadstat` - itself a Python binding over the independent ReadStat C
  library, not a second Rust implementation of the same spec, the same
  "genuinely different codebase" oracle-strength property `rusqlite`'s
  own entry in this list already noted for SQLite) plus dedicated fixtures
  for declared missing values (both discrete and range), very-long-string
  reconstruction across a real segment boundary, and bytecode compression
  compared directly against an uncompressed equivalent. Cross-verification
  surfaced one genuine, if narrow, oracle-specific rendering quirk rather
  than a bug in this reader: Arrow's own `Display` for a plain `Float64`
  always keeps a trailing decimal point (`"1.0"`), unlike this project's
  own established convention (a whole-number-valued f64 renders without
  one, the same as dBase/Stata/SAS7BDAT's own readers already do) -
  normalized in the oracle's own wrapper rather than treated as a reason
  to change this reader, the same "don't trust the oracle crate's own
  formatting verbatim" treatment this project's Parquet Float16 oracle
  comparison already needed for an analogous reason. A second, real
  finding was closer to a design difference than a quirk: `ambers`'s own
  `RecordBatch` only ever nulls out SYSMIS, leaving a *user-declared*
  missing value as a genuinely present value in the batch (with the
  declaration itself surfaced separately via `SpssMetadata::
  variable_missing_values` instead) - a defensible, independent design
  choice for a general-purpose library, not a defect, but one the oracle
  wrapper has to replicate manually (by consulting that same metadata)
  to keep the comparison meaningful rather than either loosening this
  project's own reader or weakening the test's assertions.

- **`orc-rust` → a hand-rolled reader (`orc_support`), never a runtime
  dependency to begin with - the third general-purpose serialization
  framework this project has hand-rolled a reader for**, after Thrift's
  compact protocol (Parquet) and FlatBuffers (Arrow IPC). Unlike those
  two, ORC's own metadata format - Protocol Buffers (proto2) - had a
  genuine advantage the other two didn't: the Apache ORC project
  publishes its own canonical, versioned specification
  (`apache/orc-format`'s `ORCv1.md` plus the `.proto` file it's generated
  from, both Apache-2.0) as a real document, not just "read the reference
  crate's source and treat that as the spec" the way most of this
  project's other hand-rolls have had to. Both were fetched and read
  directly before writing a line of code, and `orc-rust` (Apache-2.0,
  the `datafusion-contrib` project's ORC reader, kept as a dev-only
  cross-verification oracle - `default-features = false` drops its own
  `async`/tokio machinery this project's synchronous, whole-file-at-a-
  time usage never needs) was used only to resolve the handful of
  genuine ambiguities the spec's prose alone left open, not as the
  primary source of truth.

  The wire format itself needed a from-scratch minimal Protobuf reader
  (`ProtoReader`, scoped to exactly the messages ORC's file tail uses -
  `PostScript`/`Footer`/`Type`/`StripeInformation`/`StripeFooter`/
  `Stream`/`ColumnEncoding` - never the statistics/row-index/bloom-
  filter/encryption messages this project's own full-table-scan usage
  has no need for) - genuinely simpler than Thrift's compact protocol,
  since every field is just a varint header (`(field_number << 3) |
  wire_type`) followed by a payload shaped purely by that wire type, with
  no compact-protocol-style delta-encoded field IDs or packed-boolean
  tricks to account for. An unrecognized field is always safe to skip
  once its wire type is known - the same "unknown fields are forward-
  compatible, always skippable" contract every other self-describing
  format in this project already relies on.

  File structure follows the spec's own three-part layout: a literal
  3-byte `"ORC"` header, a body of independent stripes (each with its own
  index/data/footer sections), and a tail (Metadata/Footer/PostScript/
  a 1-byte PostScript-length) read backward from the end of the file the
  same way the spec itself describes real readers working - seek to the
  last byte for the PostScript's own length, read the PostScript
  (never compressed, unlike everything else in the file), then use its
  declared `footer_length` to locate and decompress the real Footer.
  Stream byte offsets within a stripe have no explicit offset field of
  their own at all - the spec states outright that the `StripeFooter`'s
  own `streams` list, walked in order with a single running byte cursor
  starting at the stripe's own file offset, "is the single source of
  truth" for where each stream actually lives - confirmed directly
  against `orc-rust`'s own `Stripe::new`, which does exactly this same
  sequential walk rather than anything more clever.

  Compression needed no new codec work at all: ORC's own chunked framing
  (a 3-byte little-endian header per chunk, `(length << 1) |
  is_original`, mirrored almost exactly from `ORCv1.md`'s own worked
  example) wraps four codecs this project had already hand-rolled for
  other formats - ZLIB (confirmed, not assumed, to be raw DEFLATE with no
  zlib container, via `orc-rust`'s own use of `flate2::read::
  DeflateDecoder` rather than `ZlibDecoder` - reuses this project's
  `inflate` directly), Snappy and Zstd (reuse `snappy_support`/
  `zstd_support` directly, both widened to a third/fourth independent
  feature gate the same way they already serve `avro`/`parquet`), and LZ4
  (raw block format, identical to Parquet's own convention - this is what
  motivated pulling `lz4_block_decompress_core` out of `parquet_support`
  into its own `lz4_support` module shared by `any(parquet, orc)`, rather
  than a third independent copy, since the algorithm itself has zero
  format-specific behavior to diverge on). LZO is the one codec left
  unimplemented - see the Known limitations section for why, a
  genuinely different (weaker) reason than Parquet's own LZO gap: the
  framing here is fully specified and a real Rust LZO1X crate exists
  (`lzokay-native`), there's just no real ORC file left in the wild that
  still uses it to verify a hand-roll against.

  Run-length encoding is the part of this format with real algorithmic
  weight: RLEv1 (byte-oriented runs/literals, borrowed from Hive 0.11)
  and RLEv2 (four sub-encodings - short-repeat, direct, patched-base, and
  delta - each with its own bit-packed header). `ORCv1.md` is unusually
  generous here: it gives a fully-worked byte-level example for every
  single sub-encoding (byte RLE, boolean RLE, RLEv1's run and literal
  forms, and all four RLEv2 sub-encodings), which this project used
  directly as permanent unit tests (`orc_support`'s own `#[cfg(test)]`
  block) rather than only trusting a real fixture - the same
  "byte-exact worked example, not just a real file that happens to pass"
  verification rigor this project's zstd/Brotli hand-rolls already used
  for their own hardest algorithmic pieces. This discipline caught two
  real bugs before either ever reached a real file:
    1. **RLEv1's own run byte order was backwards in the first draft.**
       `ORCv1.md`'s own worked example - "100 instances of 7 ... encoding
       would start with 100 - 3, followed by a delta of 0, and a varint
       of 7... `[0x61, 0x00, 0x07]`" - states the byte order plainly
       (header, delta, *then* the base varint), confirmed independently
       against `orc-rust`'s own `EncodingType::from_header` (which reads
       the delta byte immediately after the header, before the base
       value is ever read). The first draft read the base varint first
       and the delta byte second - a plausible-looking but backwards
       ordering that happened to still compile and run without erroring
       (both fields are just bytes/varints, so there's no type-level
       tell), silently producing a completely wrong sequence. Caught
       immediately by `rle_v1_decodes_a_zero_delta_run` and
       `rle_v1_decodes_a_negative_delta_run` failing against the spec's
       own two worked numbers, not by any real-file testing - real
       `.orc` files this project could generate for testing (via
       `pyarrow.orc`) all use RLEv2, never RLEv1, so this bug would have
       shipped invisibly without the worked-example tests catching it.
    2. **The RLEv2 width field's bit position was wrong across all three
       of Direct/Patched-Base/Delta**, found the same way. Each of these
       sub-encodings packs a 2-bit encoding-type tag, a 5-bit width
       field, and 1 bit of a 9-bit run length into one header byte - the
       width field sits at bits 1-5, requiring a `(header >> 1) & 0x1f`
       extraction, but a first draft used `header & 0x1f` directly
       (bits 0-4, off by one bit position - silently absorbing the run
       length's own high bit into what should have been the width field
       instead). Verified independently against `orc-rust`'s own
       `read_direct_values`/`read_patched_base`/`read_delta_values`,
       which all use the same `(header >> 1) & 0x1f` extraction - not a
       coincidence, since the header layout is shared across all three
       sub-encodings. This one *did* eventually surface on a real
       `pyarrow`-written file too (a genuinely huge integer-overflow
       panic while decoding a Timestamp column's own SECONDARY stream,
       see below) - but the worked-example unit tests for Direct/Delta
       already had it pinned down before that real-file debugging
       session even started, since `rle_v2_direct_matches_the_spec_
       worked_example` and `rle_v2_delta_matches_the_spec_worked_example`
       exercise this exact bit-extraction path directly. The Patched
       Base worked example - by a comfortable margin the most intricate
       single encoding in this whole reader, combining a signed-MSB-
       convention base value, a bit-packed data-value list, and a
       gap-encoded sparse patch list applied via shift-and-OR - was
       traced through by hand against `ORCv1.md`'s own 20-value example
       digit-by-digit before being trusted, the same "hand-verify the
       hardest single piece against the spec's own numbers" discipline
       this project's zstd FSE-table and Brotli ring-buffer work already
       needed for their own hardest pieces.

  Real-file testing (against `pyarrow.orc`-generated fixtures, covering
  every scalar type, all five working compression codecs, dictionary and
  direct string encoding, and RLEv2's short-repeat/direct/delta sub-
  encodings through the full pipeline) surfaced two more genuine bugs the
  worked-example tests couldn't have caught on their own, since both
  needed a real multi-column, real-writer-produced file to surface:
    1. **A decimal value's zigzag decode was off by one in the negative
       direction** - `format_decimal`'s own unscaled-integer input came
       from `read_unbounded_varint`, whose first draft computed a
       negative value's magnitude as plain `raw >> 1` rather than
       `(raw >> 1) + 1`. The standard `(v >> 1) ^ -(v & 1)` XOR-based
       zigzag decode (used correctly everywhere *else* in this reader,
       via the shared `zigzag_decode` helper) folds this `+1` in
       implicitly, since XORing with an all-ones bit pattern is a
       bitwise NOT (`-(x) - 1`), not a plain negation - but decimal's own
       *unbounded* varint (needing up to 128 bits, past what a fixed-
       width XOR trick can cleanly operate on) uses a separate plain
       if/else instead, and that version's first draft simply forgot the
       `+1` term. The symptom was subtle rather than a crash: a
       genuinely-written `-67.89` decoded as `-67.88` - wrong by one part
       in the last place, exactly the kind of silent, plausible-looking
       error this project's whole design-philosophy section warns
       against trusting without real-value verification. Found by
       generating a real decimal fixture with `pyarrow` and reading the
       actual rendered value by eye rather than only checking that
       decoding didn't error - `format_decimal_inserts_the_decimal_point_
       and_preserves_sign` and `read_unbounded_varint_zigzag_decodes_
       correctly_including_the_off_by_one_case` lock the fix in.
    2. **A genuinely negative-looking encoded value in a Timestamp
       column's SECONDARY (nanosecond) stream overflowed a raw
       multiplication and panicked the process** - found on a
       deliberately-adversarial fixture pairing a sub-second timestamp
       with a date before 1970 (real, if rare: ORC's own bug tracker
       documents this exact shape under "ORC-763" as a case real writers
       have historically disagreed on how to encode). `decode_timestamp_
       nanos`'s trailing-zero-reconstruction step
       (`nanos *= 10^(zeros+1)`) assumes its input is the small,
       non-negative value the format's own spec declares the stream to
       hold - a reasonable assumption for every ordinary timestamp, but
       one a real writer's own edge-case encoding violated for this
       specific input, producing a value that (misread as an enormous
       unsigned magnitude) overflowed the multiplication outright. Fixed
       with `checked_mul` and a graceful "leave it unscaled" fallback
       instead of trusting the multiply to always succeed - the same
       "never panic on real-world input, even input that looks
       malformed" contract every other hand-rolled reader in this
       project already holds itself to, applied here to a genuinely
       new failure mode this reader hadn't needed to consider before
       real-file testing found it. `edge_orc_pre_epoch_fractional_
       timestamp.orc` and its own integration test lock in the "doesn't
       crash" guarantee without asserting a specific "correct" value the
       format itself doesn't cleanly define one for.

  Scope is deliberately narrower than Parquet's own eventual multi-phase
  campaign: at first only a flat, top-level `STRUCT`-of-scalars schema was
  decoded, with nested columns as disclosed placeholders; nested columns
  now decode too (see the Architecture section's ORC entry). Variable/value labels have no
  equivalent in ORC at all (it has no comparable metadata concept), and
  row indexes/bloom filters/column statistics/encryption are never read,
  matching the same "only ever do a full, unfiltered sequential scan, no
  index lookups" scope boundary this project's own SQLite reader already
  draws for an analogous reason.

- **`serde`/`serde_json` → a hand-rolled `Value`/`Number`/`Map`, JSON
  parser, and pretty-printer (`json_support`) - the very last two
  dependencies of any kind, direct or transitive, and the ones this file
  used to say were "meant to stay a dependency permanently."** They were
  always more central than anything else in this list: `serde_json::Value`
  is the literal bridge type seven different format readers (JSON, YAML,
  TOML, Avro, MessagePack, CBOR, XML) recurse through via
  `profile_json_path`, and the closing argument for keeping them was that
  replacing `Value` meant writing and re-verifying a whole JSON value
  type, parser, and serializer at once - not swapping one call site at a
  time - while `serde`'s own `Serializer` trait (~45 methods, 7 associated
  types) looked disproportionate to reimplement for the ~6 real calls that
  ever used it. Both turned out to be surmountable, not permanent: the
  bridge-type problem is exactly what this project's own "flip one
  crate-wide type alias, let the compiler enumerate every remaining
  reference as a literal checklist" cutover technique (already used for
  `anyhow` → hand-rolled `Error`) was built for, and the `Serializer`
  concern dissolved once it was clear only two real call sites
  (`ColumnProfile`, a local `DataDictionary` wrapper) ever implemented the
  trait - both replaced with a plain inherent `to_json(&self) -> Value`
  method instead of a second general-purpose trait implementation.

  **Float formatting - expected going in to be this rewrite's hardest
  single piece, comparable to zstd/Brotli's own algorithmic hand-rolls -
  turned out to need no custom algorithm at all.** `serde_json` renders
  floats via `zmij`, a shortest-round-trippable (Schubfach-based) decimal
  formatter - replicating that from scratch looked like real, dedicated
  algorithmic work. Verified directly rather than assumed: a probe built
  against the real `zmij` crate and cross-checked byte-for-byte against
  Rust's own `f64` `Debug` output across an adversarial set (`1.0`, `0.1`,
  `1.0/3.0`, 2^53, `f64::MIN_POSITIVE`, the smallest subnormal, `f64::MAX`,
  `-0.0`, π, e, plus the small-magnitude scientific-notation threshold)
  showed `format!("{v:?}")` already produces the identical digit sequence
  `zmij` does in every case tested - the only differences (no `+` on a
  positive exponent; a one-order-of-magnitude difference in exactly where
  scientific notation kicks in) are purely cosmetic and never affect JSON
  validity or round-trip correctness, confirmed against the fact that no
  test in this project ever pinned down exact float text to begin with
  (every JSON-mode test parses output back through a real JSON parser
  before asserting anything structural). `Number`'s `Display` for the
  float case is accordingly just `write!(f, "{v:?}")`.

  `Value`/`Number` mirror `serde_json`'s own real internal shapes exactly,
  the same "proven design, don't deviate" discipline as every other
  hand-roll in this file: `Number` is `enum N { PosInt(u64), NegInt(i64)
  /* always < 0 */, Float(f64) /* always finite, from_f64 rejects NaN/
  infinity */ }`, read directly from `serde_json`'s own `number.rs` -
  including preserving a real, deliberate quirk of its accessor API rather
  than "fixing" it: any integer `0..=i64::MAX` stored as a single `PosInt`
  answers `true` to *both* `is_i64()`/`as_i64()` *and*
  `is_u64()`/`as_u64()` simultaneously, which `profile_json_path`'s own
  existing `n.is_i64() || n.is_u64()` check already relies on being
  redundant-but-harmless in exactly that range. `PartialEq for Number` is
  same-variant-only (a `Number` parsed from `"40"` is *not* `==` one built
  via `from_f64(40.0)`, even though both convert to `40.0` via `as_f64()`)
  - matching upstream's real, if counterintuitive, behavior; `Value`'s own
  numeric `PartialEq` is what makes `assert_eq!(v, 40.0)`-style comparisons
  keep working regardless of which variant backs a given `Number`.

  **`Object`/`Map` switching from alphabetical to insertion order is a
  deliberate, disclosed behavior change, not an incidental side effect of
  the rewrite - and it was the one open design decision only the user
  could make, not something to infer from the code.** `serde_json::Map`
  in this project's build is `BTreeMap`-backed (confirmed: no
  `preserve_order`/`indexmap` anywhere in the resolved dependency graph
  for `serde_json`), meaning every JSON object's keys have always come out
  alphabetically sorted - directly contradicting a stale doc comment
  elsewhere in this project that already claimed "first-seen order." Given
  the choice between replicating that alphabetical behavior exactly (zero
  visible change) or fixing it as part of the rewrite, the user chose to
  fix it: the new `Map` is a plain `Vec<(String, Value)>` with linear-scan
  `get`/`insert` (rows/records in this tool's own domain are a handful to
  a few dozen fields, not huge flat dictionaries needing an indexed lookup
  structure - the "up to 14,703 flattened columns" scale this project's
  own real-world testing has hit comes from *accumulating* many small
  objects' worth of dot-notation column names across a deeply nested
  document, never from one single `Object` with that many direct sibling
  keys), and `insert` on an existing key overwrites the value **in place
  at its existing position** rather than moving it to the end, matching
  `indexmap::IndexMap::insert`'s own documented contract. This means
  nested JSON/YAML/TOML/Avro/MessagePack/CBOR/XML output now surfaces
  columns - both top-level and inside a stringified `sample_values` entry
  for a nested object - in their natural source order instead of always
  alphabetized, confirmed by hand against `tests/fixtures/sample.toml`'s
  own `[owner]`/`[[servers]]` field order surviving unchanged into both
  `--output-format json` and `--output-format json-schema`.

  `PartialEq for Map` is deliberately **order-independent** despite the
  type itself now tracking real insertion order for iteration/display -
  same length, and every `(k, v)` in `self` has an equal `v` in
  `other.get(k)`, not derived positional `Vec` equality. This isn't
  optional polish: dozens of existing `assert_eq!(v, json!({...}))`
  whole-tree comparisons throughout this project's own test suite compare
  a parsed document against a hand-typed literal with no guaranteed
  relationship between the source's real key order and the order the test
  author happened to type the literal in - today's `BTreeMap`-backed
  equality was *already* order-independent in exactly this sense (a
  `BTreeMap` has no concept of insertion order at all), so this preserves
  that property rather than introducing a new source of test flakiness.

  **The parser is a single recursive-descent function over `&str`** (no
  `Deserializer`/`Visitor` machinery - every real call site in this
  project targets `Value` directly, never a derived struct), verified
  field-by-field against `serde_json`'s own `de.rs`: leading-zero
  rejection, bare `.5`/trailing `5.` rejection, `-0` (no decimal point or
  exponent) parsing as `Float(-0.0)` rather than an integer (a genuine,
  replicated upstream quirk), an integer literal too large for `u64`
  falling back to `f64`, the standard eight string escapes plus `\uXXXX`
  with strict lone-surrogate rejection as a hard parse error (never silent
  `U+FFFD` substitution), duplicate-key-overwrite falling naturally out of
  `Map::insert`'s own contract with no special parser logic needed, and
  trailing non-whitespace after a complete top-level value as a hard
  error - the exact property `read_json_values`'s own single-document-vs-
  JSON-Lines fallback already depends on. A **128-level recursion limit**,
  enforced via an explicit depth counter rather than relying on the call
  stack, is a genuine safety requirement here and not just fidelity to
  upstream: two real call sites (`is_embedded_json`, `is_jwt`) run this
  parser directly on untrusted text (a CSV cell's content, a base64url-
  decoded JWT segment), so an unbounded native recursion would risk an
  uncatchable stack-overflow abort rather than a clean, disclosed error -
  the same class of gap this project's own XML/MessagePack/TOML/CBOR depth
  guards were each added to close in their own hand-rolls.

  **One genuine logic rewrite, not a drop-in swap**: `read_json_values`'s
  top-level-array branch used to deserialize directly into `Vec<JsonValue>`
  via serde's generic `Vec<T>` support - since the new parser only ever
  returns a single `Value`, this became parse-to-`Value` then
  `match Ok(Value::Array(items)) => Ok(items)`, with the same treatment
  applied to two of this project's own `#[cfg(test)]` oracle functions
  (Parquet's and Arrow IPC's own `arrow::json::writer::ArrayWriter`
  comparisons) that parsed a real JSON array of rows the identical way.

  **The `json!` macro is a direct port of the real `json_internal!`
  tt-muncher** (read in full from the vendored `serde_json-1.0.151/src/
  macros.rs` before adapting it), self-contained enough that every arm
  except the final catch-all carries over completely unchanged - the one
  substantive change is that arm going through `Value::from($other)`
  instead of upstream's `to_value(&$other).unwrap()`, since this project
  deliberately doesn't reimplement `Serialize` (covered instead by the
  `From<T>` impls for every concrete type this codebase's ~65 real
  `json!(...)` call sites actually interpolate, plus one addition upstream
  doesn't need: a blanket `impl<T: Copy> From<&T> for Value` covering a
  confirmed `k: &i64` interpolation site). Every internal recursive call
  is fully `$crate`-qualified, matching upstream's own robust convention,
  so `json!(...)` resolves correctly regardless of where in this ~52,000-
  line file it's invoked from.

  **A real, live, previously-untested bug was found and fixed along the
  way, the same "verify against real behavior before trusting it"
  discipline every hand-roll in this file follows**: `yaml_support`'s
  handling of a bare `.inf`/`-.inf` YAML scalar called
  `serde_json::Number::from_f64(f64::INFINITY).unwrap()`, which panics
  with the *real* `serde_json` crate too - `from_f64` returns `None` for
  any non-finite input, confirmed directly rather than assumed, so any
  real YAML file containing a bare `.inf`/`-.inf` scalar would have
  crashed this tool outright. Fixed by falling back to the literal source
  string, matching the adjacent `.nan` arm's own already-correct
  treatment (`Number` can't losslessly represent infinity or NaN at all -
  the same "can't losslessly represent this" treatment this project
  already gives Avro's `Duration` logical type).

  Verified two ways, the same discipline as every other hand-roll in this
  file: a dedicated `#[cfg(test)] mod oracle_tests` inside `json_support`
  itself cross-checks this parser against real `serde_json::from_str`
  (kept as a dev-only oracle, the same treatment every other replaced
  crate in this document already gets) on a representative adversarial
  corpus and every committed `.json`/`.jsonl` fixture, via a
  `structurally_equal` helper explicit that "matches exactly" means
  structurally - object key order is the one deliberate, disclosed
  divergence documented above, not a bug. And `tests/integration.rs` was
  deliberately left completely untouched, rather than rewritten against
  the new in-house type - it keeps parsing this tool's own JSON output
  through the real, unmodified `serde_json` parser, which is the
  *stronger* correctness check: a genuinely independent reference parser
  agreeing with this tool's hand-rolled output is real proof of standards
  conformance, where rewriting ~200 tests against the new type would only
  prove the new parser agrees with itself. This did surface one further,
  narrower divergence worth recording: `toml_reader_matches_the_toml_
  crate_output_exactly`'s own oracle (the real `toml` crate's `Table`,
  also plain-`BTreeMap`-backed without its own `preserve_order` feature)
  now legitimately disagrees with this project's own insertion-ordered
  output on column *order* - fixed by sorting both sides' column-name
  lists before comparing and matching columns by name rather than
  position, the same order-independent-on-objects principle applied one
  level up, plus a small helper that re-parses a stringified nested-object
  `sample_values` entry on both sides before comparing, since a plain
  string comparison would otherwise still see the two sides' key order
  diverge one level down.

  `serde`/`serde_json` remain unconditional dev-dependencies (JSON was
  never behind a `--features` flag, so there's no way to make them
  optional even in the test build) - confirmed via `cargo tree --features
  full -e normal` (empty of both) versus `-e normal,dev` (both present),
  the same structural verification every other crate in this document's
  history got before being trusted as truly moved.

- **BSON and Property List (plist), the two newest formats added to this
  project - both hand-rolled from the start**, the same "never a runtime
  dependency to begin with" shape as `ambers`(SPSS)/`orc-rust`(ORC)
  rather than a crate this project ever depended on and later replaced.
  `bson = "2"` (the official MongoDB Rust driver's own BSON crate) and
  `plist = "1"` (the most widely used pure-Rust plist reader/writer) are
  both `[dev-dependencies]` only, kept purely as cross-verification
  oracles (`bson_reader_matches_the_bson_crate_output_exactly`,
  `plist_reader_matches_the_plist_crate_output_exactly`) - confirmed via
  the same `cargo tree --features bson,plist -e normal` (empty of both)
  versus `-e normal,dev` (both present) check every other dev-only-oracle
  crate in this document already gets.

  BSON's own binary integer decimal (Decimal128) encoding produced this
  reader's one real, genuinely subtle bug, found the same way this
  project's own design philosophy insists on for every hand-rolled
  binary decoder: checked against real encoded values, not trusted from
  research alone. A first attempt derived the bit layout from reading
  (not copying - the tool used to research this refuses verbatim
  reproduction of copyrighted reference source) `libbson`'s own
  `bson_decimal128_to_string`, and every offset it produced was silently
  wrong by exactly 32 bits (`>> 26` instead of `>> 58` for the
  combination field, e.g.) - a real `"123.45"` decoded as
  `"1.2345E-6172"`, caught immediately by smoke-testing a real
  `pymongo`-generated file rather than trusting the research. Every
  offset was re-derived by hand-decoding `pymongo`'s own independently-
  encoded bytes for a battery of real values until the arithmetic
  matched exactly - see `decimal128_to_string`'s own doc comment for the
  full corrected offset list. The same investigation also disproved a
  second research-derived claim along the way ("zero always renders as
  a bare `0`" - contradicted directly by `pymongo`'s own
  `str(Decimal128("0.00"))` returning `"0.00"`, not `"0"`), fixed by
  letting zero flow through the exact same scientific/plain-notation
  formatting every other value uses rather than special-casing it.

  A third, smaller bug was found later, while writing this function's
  own dedicated edge-case tests rather than assumed correct from the
  first two fixes: the combination field's "leading digit 8 or 9"
  alternate encoding (values 24..=29) was being decoded as a real,
  bit-accurate significand - but direct calculation shows that range's
  *smallest* possible value (4 × 2^111) already exceeds decimal128's own
  maximum valid 34-digit coefficient (10^34 - 1), meaning no legitimate
  encoder can ever actually emit this combination range for an in-bounds
  value - it's reachable only via corrupted or deliberately adversarial
  bytes. Confirmed empirically before fixing it, not just derived:
  feeding a wide, random sample of raw bytes with the combination field
  forced into this exact range to `pymongo`'s own `Decimal128.from_bid`
  showed it always renders the significand as a bare `0` (sign and
  exponent still decode correctly) - never a real 8/9-leading-digit
  value - so this reader now reproduces that same observed degradation
  instead of computing a technically-bit-accurate but always-too-large,
  never-real number. All three findings are locked in permanently via
  `decimal128_to_string_matches_pymongo_across_edge_cases`, a direct
  unit test covering zero, negative zero, a typical fraction, both
  finite-magnitude extremes, a 34-digit maximum-precision significand,
  both infinities, NaN, and two raw-byte constructions of the
  always-out-of-range combination-field range (one positive, one
  negative-signed) - every expected string independently verified
  against `pymongo` before being hardcoded.

  Property List's own hand-roll needed no equivalent correctness fix -
  both variants matched the `plist` crate's own output on the first
  attempt across every fixture, including the binary variant's date
  encoding (Apple's reference epoch, 978,307,200 seconds after the Unix
  epoch) and both formats' array-vs-dict record-shape dual mode.

- **JSON5/JSONC and HAR, added in the same pass as BSON/plist above.**
  JSON5/JSONC needed a genuine new hand-roll (`json5_support`) rather
  than reusing anything already in the codebase, for the reason already
  covered in the Architecture section: the core `json_support::Parser`
  is this project's single most heavily tested function and the literal
  bridge type seven other readers recurse through, so a relaxed grammar
  only this one format wants got its own fully separate parser instead
  of being bolted onto that shared one. `json5 = "0.4.1"` (the most
  widely used pure-Rust JSON5 parser) is a `[dev-dependencies]`-only
  cross-verification oracle, never a runtime dependency, matching every
  other hand-rolled format in this project - confirmed via the same
  `cargo tree --features json5 -e normal` (empty) versus `-e normal,dev`
  (present) check every other dev-only oracle here already gets. One
  real bug was found and fixed before this shipped, caught by directly
  testing `--nrows` against a truncated top-level array rather than
  assuming a mechanical translation of the dual-mode ending was
  correct: incrementing `JsonRecordStreamProfiler`'s own `total` counter
  directly for an element skipped past the cutoff (mirroring BSON's own
  "decode always, keep conditionally" `nrows` convention) desyncs that
  profiler's `pushed_count == total` invariant - the exact check its
  `finish()` uses to decide "every value was an object" - silently
  forcing a truncated array-of-records read into the wrong (fallback
  `value`-column) shape instead. Fixed to match `stream_json_document`'s
  own established pattern instead: stop pushing, and stop touching
  `total`, the instant the cutoff is reached (`items.into_iter()
  .take(nrows...)`) - correct because a JSON5 file's whole document has
  to be parsed into memory before `--nrows` can mean anything for it
  anyway (unlike BSON's own concatenated-record stream, which never
  reads past the cutoff at all), so there's no real-I/O-bounding benefit
  a "count every element, push only the kept ones" convention would
  have earned here in the first place.

  HAR needed no new parsing code and no new dependency at all - it's
  standard JSON with a fixed top-level shape, so `har_support` is pure
  plumbing over the always-on core `json_support` parser (see the
  Architecture section above). Verified directly against a real,
  spec-shaped capture (two entries, real `request`/`response`/`timings`
  objects, a `serverIPAddress` field) rather than a minimal synthetic
  shape - `startedDateTime` resolves to a real date, `request.url` to a
  URL, `serverIPAddress` to an IPv4 address, all through the exact same
  semantic-type heuristics every other format's own nested JSON content
  already exercises. A well-formed JSON document missing `log.entries`
  is a clear, disclosed error rather than either a guess at some other
  shape or a generic JSON-parse-failure message that wouldn't actually
  describe what's wrong with an otherwise-valid file.

- **GeoJSON, vCard, iCalendar, and MBOX, added in the same pass.**
  GeoJSON needed no new dependency (`geojson_support` is plumbing over
  the always-on core JSON parser, like HAR); `geojson = "1.0.0"` (the
  established pure-Rust GeoJSON crate) is a `[dev-dependencies]`-only
  cross-verification oracle, confirmed via the same `cargo tree
  --features geojson -e normal` (empty) versus `-e normal,dev` (present)
  check every other dev-only oracle in this document already gets. The
  oracle test builds a genuinely independent second WKT-rendering
  function off the crate's own typed `GeometryValue` tree (not a second
  call into this project's own `geometry_to_wkt`), so agreement between
  the two is real cross-verification, not a tautology - it passed on the
  first attempt, including `GeometryCollection` recursion and a `null`
  geometry.

  `ical = "0.11.0"` is a second dev-only oracle, shared by both `vcard`
  and `icalendar`'s own oracle tests, for the identical reason
  `vobject_support` is shared by their real readers: both formats'
  content-line grammar is genuinely the same. Both oracle comparisons
  passed cleanly against real, hand-authored fixtures on the first
  attempt (line folding, backslash-escaped values, repeated properties,
  and - for iCalendar - a `VALARM` nested inside a `VEVENT`/`VTODO`,
  confirming the crate's own component tree already keeps nested
  components structurally separate the same way this project's own
  stack-based `ical_support` does).

  MBOX is the one format in this batch with no trustworthy Rust oracle
  crate available, found out the hard way rather than assumed: the only
  real candidate on crates.io, `mbox-reader = "0.2.0"`, was checked
  directly before being trusted (the same "verify, don't assume"
  discipline this document's own history is built on) by feeding it
  this project's own real 3-message `sample.mbox` fixture through a
  small throwaway harness - and it has two real bugs. First, its own
  boundary-scanning loop (`MboxReader::next`) never flushes the final
  pending entry once the scan reaches EOF without finding one more
  `From ` line - it silently drops the *last* message in any file,
  confirmed directly: 3 real messages in, only 2 entries out. Second,
  its `Start::new` constructor slices the envelope line as `&bytes[..pos
  - 1]` - a hardcoded assumption that the line is CRLF-terminated and
  the trailing byte before the real line-ending needs trimming - which
  silently eats the *last real character* of a plain LF-only envelope
  line instead (confirmed: a real `"...2024"` date came back as
  `"...202"`). Trusting this crate as a full oracle would have silently
  taught this project's own (already correct) reader to reproduce both
  bugs just to keep an oracle-comparison test green - the opposite of
  what an oracle is for. `mbox-reader` was dropped from the
  oracle-comparison role entirely; `mbox_reader_captures_every_message_
  including_the_last` instead asserts directly against real fixture
  content, specifically proving all three messages (not just the first
  two a buggy scanner would find) are captured correctly. `mbox-reader`
  itself was removed from Cargo.toml rather than kept as an unused
  dependency once this was found - there was nothing left for it to
  usefully verify.

**A follow-up coverage audit across the eight newly-added formats**
(prompted by an explicit "make sure there's assets and tests for
everything" request) checked every one of BSON/plist/JSON5/JSONC/HAR/
GeoJSON/vCard/iCalendar/MBOX against this project's own established
per-format fixture checklist (`sample.<ext>`, `type_detection.<ext>`,
`malformed_garbage.<ext>` or its documented alternative, `edge_*.<ext>`
structurally-valid-but-unusual shapes) - listing every committed fixture
per format and diffing against that checklist, not assumed complete.
Found and closed six real gaps, none of them functional bugs (every
decoder's underlying logic was already correct; the gap in each case was
purely a missing permanent fixture/test):
- **HAR had no `type_detection.har`** - the one new format missing this
  standard convention entirely. `type_detection.har` (three `log.entries`
  each carrying a `startedDateTime`, a `request.url`, a `serverIPAddress`,
  and underscore-prefixed `_userUuid`/`_contactEmail` fields, HAR's own
  spec having no natural top-level slot for all five semantic types at
  once) and `har_recognizes_uuid_email_ipv4_and_date_columns` close it.
- **GeoJSON had no fixture for a bare top-level `Feature`** - a real,
  RFC 7946 §3-legal shape with its own dispatch branch in the reader,
  previously exercised by zero committed fixtures even though the
  sibling bare-`Geometry` and `FeatureCollection` shapes both already
  had one. `edge_geojson_bare_feature.geojson` (added to
  `geojson_reader_matches_the_geojson_crate_output_exactly`'s own file
  list - the existing `geojson::GeoJson::Feature(f)` oracle-bridge arm
  needed no code change at all) and
  `geojson_bare_feature_profiles_as_one_record` close it.
- **BSON had zero fixture/test coverage for its rarer element types** -
  Regex (0x0B), the internal Timestamp type (0x11, not a UTC datetime),
  MinKey (0xFF), MaxKey (0x7F), JS code (0x0D), and a literal null.
  `edge_bson_rare_types.bson` (built via `pymongo`, one field of each
  type) was independently decoded both by pymongo's own `bson.decode()`
  and the compiled binary before being trusted - every rendering matched
  this reader's own already-documented conventions exactly (`"/{pattern}/
  {options}"` slash notation for Regex, a flattened `{t, i}` struct for
  Timestamp, bare `"MinKey"`/`"MaxKey"` strings, code-only text for JS
  code, 100%-missing for the null). Added to
  `bson_reader_matches_the_bson_crate_output_exactly`'s file list (the
  oracle's own `bson_value_to_json` already handled every one of these
  variants correctly) plus a dedicated
  `bson_rare_element_types_render_per_documented_conventions` test.
- **No committed regression fixture locked in JSON5's own hardest
  adversarial case** - a comment containing stray `]`/`{`/`"` characters
  inside an array element, the exact shape `json5_support::ByteWindow::
  scan_value`'s own doc comment discloses as the reason comments have to
  be recognized and copied through verbatim rather than depth-/string-
  tracked. Previously verified only ad hoc, on an uncommitted scratch
  file, during the streaming-conversion phase. `edge_json5_comment_with_
  stray_brackets.json5` and `json5_comment_containing_stray_brackets_
  and_quotes_does_not_corrupt_the_scan` make it permanent.
- **No MBOX fixture exercised genuine CRLF line endings** - the reader's
  own doc comments claim a `\r\n`-terminated boundary/header is accepted
  alongside a bare `\n`, but every existing committed `.mbox` fixture
  only ever used LF, so that claim had never actually been checked
  against real CRLF bytes. `edge_mbox_crlf_line_endings.mbox` (built with
  a Python script emitting genuine `0x0D 0x0A` throughout) and
  `mbox_accepts_genuine_crlf_line_endings` confirm two real messages
  parse cleanly with no stray `\r` leaking into any header value.
- **No fixture exercised multiple concatenated top-level `VCALENDAR`
  blocks in one `.ics` file** - `ical_support`'s own stack-based frame
  tracking has no special-casing that would prevent this, but it had
  never actually been tested; every existing fixture has exactly one
  `VCALENDAR` block. `edge_icalendar_multiple_vcalendar_blocks.ics` (two
  independent `VCALENDAR`/`VEVENT` blocks back to back) and
  `icalendar_reads_multiple_concatenated_vcalendar_blocks` confirm both
  events are read correctly as two records.

Verified the same way as every other change in this document: full test
suite (398 `--features full` / 215 default-build tests, six new) passing
unchanged, clippy/fmt clean on both builds matching established
baselines exactly (the same pre-existing `chunks_exact`/question-mark
clippy findings from a newer clippy version, confirmed identical on
unmodified `main`).

- **PDF page text (`pdf_support`), hand-rolled from the start** - the
  same "never a runtime dependency to begin with" shape as SPSS/ORC
  rather than a crate this project ever depended on and later replaced.
  No pure-Rust PDF text extractor on crates.io was judged verifiable
  enough to serve even as a dev-only oracle (the one candidate examined
  for the neighboring MBOX format turned out to have two real bugs of
  its own - see that entry above - which settled the question for this
  format too), so verification rests on hand-built fixtures plus a
  666-file real-world sweep, not a second implementation.

  The reader layers the way the format does: a byte lexer (`PdfLexer`,
  with the same nesting cap every other nested format carries) parses
  objects - indirect references resolved by a two-integer probe that
  took three attempts to get right (`12 0 R` needs whitespace skipped
  *before* `R`, the generation slice captured *before* that skip, and
  `R` accepted at any token boundary rather than only before a
  delimiter - each version caught by a unit test or the first real
  file, never by inspection); the trailer/xref resolves newest-first
  across table, stream, and `/Prev` shapes (bare-trailer files, which
  real merge tools emit with no `xref` keyword at all, fall back to a
  bounded whole-file scan for `N G obj` headers); object streams decode
  once (a double-decode of an already-decoded payload shipped briefly
  and failed the first real Flate-filtered object stream - pinned by a
  filtered-ObjStm fixture whose plaintext provably cannot re-inflate);
  streams run their `/Filter` chains (ASCIIHex/ASCII85/Flate/RunLength,
  stacked - `~>` terminates ASCII85, anything else outside `!`..`u` is
  malformed); Flate verifies Adler-32 where the DEFLATE stream actually
  ends (cursor position, tolerating real writers' trailing pad bytes)
  rather than unconditionally at input end.

  Text itself decodes per page through the `/Tf`-selected font:
  WinAnsi/cp1252 and MacRoman tables both byte-verified against `iconv`
  (which caught a real transcription error, `0xDB` = U+20AC), AGL glyph
  names in four real-file-driven waves (ASCII punctuation, Eastern
  European precomposed, Greek + tonos variants, math/technical, TeX
  delimiter families - each wave verified by re-sweeping rather than
  assumed complete), `uniXXXX`/`uXXXX` codepoint names, subset-suffix
  basenames (`Euro.069`), mechanical `X_y` ligatures, and
  single-letter smallcaps; a full ToUnicode CMap parser
  (`bfchar`/`bfrange` with range/total caps, `begincmap` consumed rather
  than skipped); a required-codes coverage rule that accepts a
  base-less Differences font exactly when every shown code is mapped
  (no WinAnsi guessing, no blanket refusal). Content streams walk an
  operand stack past the hundreds of graphics operators (ignored, since
  the vocabulary is open-ended) to the text-showing ones, joining
  `TJ` fragments without spaces and skipping inline images by byte
  search. One record per page (`page_number`, `text`); an image-only
  scanned page is a present record with missing text (verified against
  a real birth certificate), not an error.

  Real-file testing found every bug above plus three structural gaps
  closed the same way: xref-trailer windows that fit the subsections
  but not linearized files' large trailers (both now share one
  grow-and-retry loop), and `/Prev 0` treated as chain end. The 666-file
  sweep (resumes, bank statements, textbooks, government forms) runs
  with zero panics; the remaining refusals are all disclosed boundaries
  (encrypted, LZW, Standard/Symbol/custom bases and CID/composite
  fonts without ToUnicode, genuinely truncated streams Python itself
  rejects, subset-gid and fragment glyph names) - see Known limitations.

  **A follow-up pass closed the "genuinely truncated streams" gap for
  the common case, rather than leaving it a blanket refusal** - re-
  running the same 666-file real-world sweep after the `explain`/`rank`
  bridge-vs-duplicate-schema fix (see the graph section above) found 6
  of the 63 original PDF failures were exactly this shape: a content
  stream's own FlateDecode payload cut off mid-stream (an interrupted
  download or write - a real, common corpus condition, not a contrived
  edge case). Both halves of the pipeline needed the identical "salvage
  the valid prefix, don't lose it over the tail" treatment:

  - `flate_decode` no longer discards whatever was already decoded when
    the DEFLATE decode loop fails partway through - `inflate_to` already
    writes each literal/match directly into its output sink as it's
    decoded (see the Performance section's own `LzWindowSink` writeup),
    so the bytes decoded before a failure are already sitting in the
    output buffer; `inflate_salvaging` just captures them alongside the
    error instead of throwing them away. A stream that decodes
    completely but is missing its trailing 4-byte Adler-32 checksum
    (the file was cut *after* every DEFLATE block finished, just before
    the trailer) is trusted outright rather than refused - there's
    nothing left to verify a fully, validly decoded payload against, so
    a missing checksum is treated as "nothing to check," not "corrupt."
    Only a stream where *nothing* at all decoded before the failure
    (the cut lands before the first symbol) still hard-errors, since
    there's genuinely nothing to salvage.
  - `content_spans`' own operand parser propagates a hard error for a
    genuinely malformed operator argument mid-stream, per this
    function's own long-standing design (real content still follows a
    malformed token, so there's no legitimate reason to guess at it) -
    but a truncated content stream's own final operand runs off the end
    of the buffer in exactly the same "unterminated string/array/
    dictionary" shape a malformed one does. The two are now
    distinguished by checking whether the lexer's own position sits at
    true end-of-input when the error fires: an operand that fails
    because the stream simply ended is treated as "this is where the
    real text stops," salvaging every complete text-showing operation
    already collected; an operand that fails with real bytes still
    following it is still the same hard error as before, since a
    malformed token that isn't simply the stream's own natural end
    still has no legitimate interpretation.

  Verified with three new unit tests (a stream cut mid-operand
  correctly keeps every already-shown text and drops only the
  incomplete tail; a genuinely malformed operand with real content
  still following it still hard-errors, proving the fix doesn't weaken
  the existing guarantee; `flate_decode` itself salvages a real,
  `zlib`-compressed "Hello, PDF!" stream cut at several points -
  empirically probed first to confirm exactly which cut points recover
  a real prefix versus recover nothing at all, rather than assumed)
  plus a new integration test and committed fixture
  (`edge_pdf_truncated_flate_salvage.pdf` - four `Tj` operations, the
  last one deliberately truncated mid-string) proving the fix end to
  end through the real CLI. Confirmed as a pure addition, not a
  behavior change, for every already-working file: `diff` showed
  byte-identical `--output-format json` output against the pre-fix
  binary across the entire committed PDF fixture corpus. Re-run against
  the real 666-file corpus: the "corrupt/truncated FlateDecode stream"
  failure category is now empty (0 of 666, down from 6) - the remaining
  59 failures are exactly the still-disclosed boundaries (encrypted,
  no usable encoding, Identity-H without ToUnicode, an unmapped glyph),
  none of them related to this fix. Clean across default/`pdf`/`full`,
  matching each build's own established clippy baseline exactly.

**A follow-up pass closed the "encrypted" boundary for its own real
common case - the Standard Security Handler decrypted with an empty
user password - rather than leaving it a blanket refusal.** Checked
directly against the real 666-PDF corpus's own 7 encrypted files (via
`pikepdf`, kept purely as an external verification tool for this pass,
never a project dependency) before writing a line of Rust: every single
one opens with an empty user password - the overwhelming common
real-world shape for "encrypted" PDF: a real *owner* password
restricting printing/copying/editing, but no *user* password at all, so
any ordinary PDF viewer's plain "open the file" flow already reads them
with nothing a human would type in. That's a materially different,
easily-justified case from a file a real human password genuinely
guards, and one this project can responsibly decrypt without ever
needing to ask for or store a credential.

Scoped to the Standard Security Handler's classic revisions - `/V` 1/2
(RC4, `/R` 2/3) and `/V` 4 (RC4 or AES-128 "AESV2", `/R` 4) - covering
every encrypted file the real corpus actually has except one (`/V` 5,
AES-256, `/R` 6 - a disclosed, not-yet-implemented gap, see Known
limitations, since it needs a second, SHA-256/384/512-based "hardened
hash" key derivation this project doesn't hand-roll yet). Three new
hand-rolled primitives back it, verified against known reference
vectors before being trusted the same way every other hand-rolled
cipher/hash in this project already is: **MD5** (RFC 1321, checked
against the RFC's own test suite - the empty string, `"abc"`, the
classic pangram), **RC4** (checked against a standard, widely-published
`"Key"`/`"Plaintext"` vector, cross-verified against PyCryptodome's own
`ARC4`), and **AES-128 decrypt** (FIPS-197's straightforward Inverse
Cipher - not the "Equivalent Inverse Cipher" variant, since this
project never encrypts, so there's no encryption-side key-schedule
reuse to optimize for - checked against Appendix B's own worked
example, plus a real AES-128-CBC/PKCS#7 ciphertext generated
independently via PyCryptodome).

**Key derivation itself (ISO 32000-1 7.6.3.3 "Algorithm 2", the file
encryption key; "Algorithm 4"/"Algorithm 5", the `/U` password check)
was verified against a real encrypted file's own real numbers before
being trusted, not just the algorithm's prose** - a from-scratch Python
re-implementation (`hashlib.md5` + PyCryptodome's `ARC4`) computed the
exact same 16-byte file key `pikepdf` itself already reported via its
own `encryption_key` property for a real, genuinely-encrypted CTP
insurance receipt from the corpus, and the exact same `/U` prefix the
file's own trailer already stores - both cross-checks passing before
either derivation function was ported to Rust. Every object gets its
own key (Algorithm 1: the file key mixed with that object's own
number/generation, plus a fixed AES salt), so a per-object RC4
keystream or AES key never repeats across the file.

**A real, non-obvious bug was found this way, not assumed away**:
`walk_xref_chain`'s own `merge_trailer_dict` only ever copied `/Root`
and `/Encrypt` forward from each trailer it walked - `/ID` (the
document's own file-identifier pair, a direct input to Algorithm 2)
was silently dropped, since nothing had ever needed it before this
feature. The symptom was a genuinely wrong file key on every real
file tested (derived with an empty `/ID` instead of the real 16 bytes),
caught immediately by the same Python cross-check rather than shipped
silently - `merge_trailer_dict` now carries `/ID` forward the identical
"newest update wins, first-seen field kept" way `/Root`/`/Encrypt`
already do.

Wired into `load_stream` (the one place every stream's raw bytes are
read, before its own `/Filter` chain ever runs - matching the spec's
own "encryption happens beneath compression" layering): a cross-
reference stream is the one stream type the spec carves out as never
encrypted, protected here by simple bootstrap ordering (`self.
encryption` is only ever populated in `open`, strictly after
`walk_xref_chain` has already finished reading every xref stream the
file has) plus a direct `/Type /XRef` check as a second guard. String
values (a dictionary's own `/Title`, and similar) are a deliberate,
disclosed non-goal for this pass - every place this project's page-text
extraction actually reads a string, it's already inside an already-
decrypted content stream's own bytes (a `(Hello) Tj` operand is never
separately re-encrypted at the string-object level; only the *stream*
that contains it is), so decrypting dictionary-level strings would add
real complexity toward metadata fields nothing here consumes.

A genuine non-empty user password fails the `/U` check (Algorithm 4/5)
and refuses distinctly and cleanly, naming that specific case rather
than folding it into either the old generic "is encrypted" message or a
silent wrong-key decrypt into garbage text.

Verified with new unit tests (`compute_file_key`/`compute_u_r34`
reproducing the real corpus file's own numbers exactly, hardcoded as
permanent constants rather than only checked once by hand; an object-
key round-trip proving two different object numbers never derive the
same RC4 key; a wrong key provably failing to reproduce a real file's
own stored `/U`) plus four new integration tests and four new,
`pikepdf`-generated fixtures (`edge_pdf_encrypted_rc4.pdf`/`_aes128.pdf`
- real R3/R4 files with an empty user password, decrypting to the exact
original plaintext; `_aes256.pdf` - a real R6 file correctly refused
with its own specific, disclosed "not yet supported" message, naming
the actual revision; `_real_password.pdf` - a real, genuinely password-
protected file correctly refused, distinctly from every other case).
The pre-existing `edge_pdf_encrypted.pdf` fixture (a deliberately
minimal, incomplete `/Encrypt` dict with no `/R`/`/O`/`/U`/`/P` at all)
now gets a more specific, actionable error naming exactly which
required field is missing, rather than the old generic refusal -
confirmed as the fixture's *only* behavior change via `diff` against
the pre-change binary, with every other committed PDF fixture
byte-identical. Re-run against the real 666-PDF corpus: 5 of the 6
originally-disclosed "encrypted" failures now succeed (RC4/R3 and four
AES-128/R4 files, cross-checked against `pdfminer.six`'s own
independent extraction for real, meaningful text - names, dates,
addresses, VINs - not just "didn't crash"), plus one further,
previously-uncounted encrypted file (a real ~380-page book, R4/AES-128)
that also now succeeds - total PDF failures in the corpus dropped from
59 to 54, with the sole remaining encryption-related failure being the
one disclosed, out-of-scope AES-256/R6 case. One of the newly-decrypting
real files (`China Town Rental/207 Lease 2025.pdf`) surfaced a genuine,
separate, pre-existing scope boundary while verifying this fix, not a
defect in it: its own real page text lives inside Form XObjects (nested
`/Do`-invoked content streams a signature-request tool commonly uses
for e-signature caption overlays), and this reader has never recursed
into a Form XObject's own content at all - confirmed directly (this
project's own source has zero mentions of `/XObject` anywhere) rather
than assumed, and left named here as a real, disclosed, separately-
scoped future gap rather than folded into this pass. Clean across
default/`pdf`/`full`, matching each build's own established clippy
baseline exactly (two new findings this pass's own code introduced -
a `chunks_exact`-on-a-constant-size lint in the new MD5/AES code, and a
manual modulo-divisibility check clippy prefers as `.is_multiple_of()` -
were both fixed rather than added to the tolerated baseline).

**A follow-up pass closed the Form XObject gap the encryption pass had
just found and disclosed - a page's real text living inside a `/Do`-
invoked nested content stream this reader never recursed into at all -
rather than leaving it named as future work.** `/Do` was previously an
unrecognized operator, silently ignored the same as any of the hundreds
of graphics operators this reader doesn't interpret; `content_spans`
now recognizes it and emits a new `CSpan::XObjectRef(name)` event (the
operand it names still has to be resolved against `/Resources /XObject`
by the caller, since this pure syntactic walker has no access to a
reader or any resource dictionary at all).

**The real work is `render_content_text`** - `page_text`'s own
former body, generalized into a function that recurses into itself:
a Form XObject is exactly another content stream with its own operators
and its own optional `/Resources` (falling back to the invoking scope's
own resources when absent, per spec) - the identical "operators, some of
them text-showing, walked in order" shape a page's own top-level content
already is, so there's no separate rendering logic needed for it at all,
only the resolution step that gets there. An Image XObject (or anything
that isn't a Form) is silently skipped, the same treatment every other
uninterpreted operator already gets. `MAX_XOBJECT_DEPTH` (16) guards a
cyclic or adversarially deep XObject chain, the same "bounded, never
stack-permitting" contract every other recursive structure in this
reader already keeps.

**A real regression was found and fixed before this ever reached a
committed state - caught by the same real-world-corpus sweep this whole
PDF effort has leaned on throughout, not shipped and found later.** A
first version resolved every `/Do` target with a bare `?`, on the theory
that a failure there was rare enough to just propagate - but resolving
*any* stream object, Form or Image alike, eagerly runs its own `/Filter`
chain (there's no "peek at the dict only" mode anywhere in this reader -
see `load_stream`), and the overwhelming majority of real `/Do` targets
are Images using a codec this reader was only ever built to decode
inside an actual page's own content stream, not spent speculatively just
to check `/Subtype` here (a JPEG/DCT photo, an LZW-compressed scan, a
PNG-predictor image with a bit depth this reader doesn't support). Re-
running the real 666-PDF corpus with that first version produced 432
failures - a severe regression from the 54 this same corpus already had
- every one of them a previously-working file whose only new problem was
referencing an ordinary image through `/Do`. Fixed by isolating every
XObject-resolution failure per-invocation (`match`/`let-else` in place of
`?`, skipping silently on any error) rather than propagating it - the
same "one bad or simply-irrelevant part must never sink the whole file"
principle this project's own Parquet nested-column and `.npz` per-array
isolation already established, just applied here to "one page's `/Do`
reference" as the isolated unit instead of "one column" or "one array."
A Form XObject's own content genuinely failing to parse gets the
identical isolation, for the same reason - a bonus text source, not a
reason to lose a page's own otherwise-good direct text.

**Fonts needed one more real piece to stay correct under recursion**:
the same short name (`/F1`) can mean a completely different font object
depending on which resource dictionary resolved it, so the existing
`(page_idx, font_name)` cache key stopped being safe the moment a Form
XObject's own independent `/Resources` entered the picture - two
distinct real font objects sharing the name `/F1` (one on the page, a
different one inside its own invoked Form) could otherwise collide and
silently decode with the wrong table. `FontScope` (`Page(usize)` or
`XObject(u32)`) replaces the bare page index in the cache key; every
Form invocation gets its own fresh scope from a simple per-page running
counter rather than tracking the XObject's own real object identity -
simpler, at the honest, disclosed cost of never sharing a built font
across two separate invocations of the identical XObject on one page, a
minor performance tradeoff for what's already a rare, small code path
(a signature stamp's own tiny form, not a whole document).

Verified with a new unit test (`content_spans` recognizing `/Fm0 Do`
and carrying its operand through in the right position relative to
direct text on either side - the parsing half only, since this function
has no reader to resolve it against) and a new integration test plus a
hand-built fixture (`edge_pdf_form_xobject.pdf`: direct page text before
and after a `/Do` call into a real Form XObject with its own nested
`Tj`, plus a second `/Do` call into a fake Image XObject using
`/DCTDecode` - a codec this reader doesn't implement - proving that
resolution failure is swallowed silently rather than losing the page's
real text) confirming the exact expected splice: `"Direct text
before.\nText from inside the form. Direct text after."`. Confirmed as a
pure addition for every already-working file via `diff` against the
pre-change binary across the entire committed PDF fixture corpus - zero
byte differences. Re-run against the real 666-PDF corpus after the
isolation fix: total PDF failures returned to exactly 54 (matching the
pre-this-pass baseline, confirming the regression was fully closed, not
just reduced), while 62 real files that previously extracted no text at
all (or only partial text) now extract real, meaningful content - not
just the two lease-document files the encryption pass had already found,
but a much broader real-world shape: PowerPoint-to-PDF slide exports
(Deakin university lecture slides, spot-checked and confirmed to contain
genuine slide text - "Emergency Evacuation Information", real lecture
content), e-signature caption overlays, payslips, and travel documents.
Clean across default/`pdf`/`full`, matching each build's own established
clippy baseline exactly - one new finding this pass's own doc comments
introduced (a `doc_lazy_continuation` lint from a paragraph that
happened to open with a dash, misread as an unindented markdown list
continuation, the same lint class this project has hit before) was
fixed by rewording rather than added to the tolerated baseline.

**A follow-up pass closed the one remaining disclosed encryption gap -
`/V` 5 (AES-256, `/R` 5/6) - completing empty-user-password decryption
for every Standard Security Handler revision this project's own real
corpus, or the wider PDF spec, actually uses.** `/V` 5 is a genuinely
different key-derivation scheme from the classic `/V` 1/2/4 path
(ISO 32000-2 7.6.4.3.3/7.6.4.3.4 "Algorithm 2.A"/"Algorithm 2.B"), not
just a wider key: there's no `/O`/`/P`/`/ID`-mixing Algorithm 2 at all;
`/U` (48 bytes - a hash, an 8-byte validation salt, an 8-byte key salt)
and `/UE` (32 bytes of raw AES-256-CBC ciphertext, zero IV, no PKCS#7
padding) are the only fields this reader's own empty-password-only
scope needs: hash the empty password against the validation salt and
compare to `/U`'s own leading 32 bytes; hash it again against the key
salt to get an intermediate key; AES-256-CBC-decrypt `/UE` under that
key to recover the real file key directly. Every stream/string is then
encrypted straight under that file key with no further per-object
mixing at all - Algorithm 1's own MD5-based object-key derivation
(still very much in effect for classic `/V` 1/2/4) simply doesn't apply
once the file itself already carries a real, password-derived 256-bit
key.

**Three new crypto primitives needed hand-rolling to get there, each
verified against known reference vectors independently computed rather
than transcribed from memory** - the same discipline every other hand-
rolled hash/cipher in this project already follows: **SHA-256** and
**SHA-512/384** (RFC 6234/FIPS 180-4 - SHA-384 is exactly SHA-512 with a
different initial hash and its output truncated to 384 of 512 bits, so
one shared compression function backs both), each checked against
`hashlib`'s own output for the empty string and `"abc"`; their own round
constants (the first 32/64 bits of the fractional parts of the cube
roots of the first 64/80 primes) were independently computed via a small
Python script (`sympy`'s arbitrary-precision cube roots), not copied
from a reference table, the same "verify the constants, don't just copy
them" discipline this project's zstd/Brotli hand-rolls already used for
their own tables. **AES generalized to `Nk = 8`/AES-256** (`Nr = 14`,
FIPS-197 5.2's own extra mid-schedule `SubWord` step for keys wider than
AES-192) on top of the already-shipped AES-128 hand-roll, plus a
**forward `Cipher`** (FIPS-197 5.1 - every prior AES use in this reader
only ever decrypted; the `/R` 6 "hardened hash" mixing loop below needs
real AES *encryption*) verified as the true inverse of the
already-FIPS-197-Appendix-B-verified `InvCipher` by round-tripping the
same vector through both directions.

**ISO 32000-2 Algorithm 2.B, the `/R` 6 "hardened hash"** - a
deliberately slow KDF mixing `password + K` forward through 64+ rounds
of real AES-128 encryption, re-hashing the AES output with one of
SHA-256/384/512 chosen by the output's own bytes each round, until a
termination condition tied to the last output byte and the round
count - was implemented directly from the ISO text's own algorithm
description rather than a second-hand summary, and verified the same
way the classic-revision key derivation was in the earlier encryption
pass: a from-scratch Python re-implementation (`hashlib` + PyCryptodome)
reproduced `pikepdf`'s own reported file key exactly for a real,
`pikepdf`-encrypted AES-256 file, *before* either the Python reference
or the Rust port were trusted. **`/R` 5 - Adobe's own deprecated,
pre-ISO-standardization draft of AES-256 support - turned out both
real and independently verifiable, not left as a further disclosed
gap**: `pikepdf` can still generate one (with a deprecation warning),
and reading its own key derivation showed it's exactly `hardened_hash`
with the 64-round mixing loop skipped entirely - a single SHA-256 round
over `password + salt` - so one function, parameterized by revision,
correctly serves both rather than needing two independent
implementations.

Verified with new unit tests (`hardened_hash` reproducing the real,
independently-verified file key for both a real `/R` 6 and a real `/R`
5 fixture; a tampered validation salt correctly failing to reproduce
`/U`'s own stored hash; `sha256`/`sha512`/`sha384` against `hashlib`'s
own vectors; the generalized `key_expansion`/forward `Cipher` round-
tripping a 32-byte key through both cipher directions) plus a new
integration test and two real, `pikepdf`-generated fixtures
(`edge_pdf_encrypted_aes256.pdf`, `/R` 6; `edge_pdf_encrypted_r5.pdf`,
`/R` 5 - both decrypting to the exact original plaintext). Confirmed as
a pure addition for every already-working file via `diff` against the
pre-change binary across the entire committed PDF fixture corpus - the
only fixture whose behavior changed at all is `edge_pdf_encrypted_
aes256.pdf` itself, deliberately, from a disclosed refusal to a real
successful decrypt. Re-run against the real 666-PDF corpus: the real
`/R` 6 file (a scanned criminal-record certificate) now decrypts
cleanly too - confirmed genuinely, independently image-only with zero
extractable text via `pdfminer.six`, not a masked decryption bug -
and total PDF failures dropped from 54 to 53, with the "encrypted"
failure category now fully empty: every encrypted file this project's
own real-world corpus has ever found, across every Standard Security
Handler revision the PDF spec defines, now decrypts with an empty user
password. Clean across default/`pdf`/`full`, matching each build's own
established clippy baseline exactly - two new findings this pass's own
code introduced (a second `doc_lazy_continuation`, this time from a
doc-comment line wrapping onto a line starting with `+ 6\`` - CommonMark
reads a leading `+ ` exactly like a leading `-` as an unordered-list
marker; two more `chunks_exact`-on-a-constant-size lints in the new
no-padding AES-CBC helpers) were both fixed rather than added to the
tolerated baseline.

**A follow-up pass replaced the blanket "no `/Encoding`, no
`/ToUnicode`" refusal with the PDF spec's own documented fallback - for
nonsymbolic fonts only.** ISO 32000-1 9.6.6.2: a simple font with no
`/Encoding` entry uses its font program's built-in encoding, which for a
*nonsymbolic* font is Adobe StandardEncoding (Annex D.2). This had been a
disclosed gap purely for lack of a machine-checkable oracle; two things
closed it. First, the rule was confirmed to apply to real files, not
just spec prose: decompressing a real LaTeX/dvips-generated Type1 font
from the corpus (`5740-pdf.pdf`'s embedded Computer Modern Roman/Italic)
and reading the unencrypted cleartext header of its `/FontFile` (the
first `/Length1` bytes, before the `eexec` section) shows it literally
declares `/Encoding StandardEncoding def`. Second, `STANDARD_ENCODING`
(a 256-entry byte-to-glyph-name table) was generated programmatically
from `pdfminer.six`'s own independent `encodingdb` table rather than
typed from memory, and a unit test pins the classic trap positions
against it (`0x27` is `quoteright`, `0x60` is `quoteleft`, the real
apostrophe is `quotesingle` at `0xA9`, `fi`/`fl` at `0xAE`/`0xAF`,
`AE` at `0xE1`, `dotlessi` at `0xF5`, an unassigned code is U+FFFD).

**Symbolic fonts still refuse.** `font_is_symbolic` reads the
FontDescriptor's `/Flags` bit 3 (Table 123, value 4); a font with no
FontDescriptor at all (a standard-14 reference) counts as symbolic only
for `/BaseFont /Symbol`/`/ZapfDingbats`. A symbolic font's real encoding
lives only inside its own font program, which this reader doesn't
parse, and guessing StandardEncoding there produces confidently wrong
text rather than an honest gap - confirmed on a real corpus file (a
Crédit Mutuel statement's embedded CFF font, `/Flags 14`), where
`pdfminer.six`'s own StandardEncoding guess renders "Protégé" as
"ProtØgØ".

**One real bug was caught before this shipped**, by running the
compiled binary against the fixture rather than trusting a clean
compile: the first draft resolved each glyph name through `agl_lookup`,
which only knows *named* AGL entries and has no fallback for a bare
single-letter name like `a` - so `edge_pdf_standard_encoding.pdf`'s own
`(plain)` decoded as five U+FFFD characters. `fill_standard_table` now
goes through `glyph_to_string`, the layer above it that already handles
single-letter names, ligatures, and subset suffixes.

Verified: `edge_pdf_standard_encoding.pdf` (a bare `/Helvetica` font)
now decodes to `plain` instead of refusing (its integration test was
rewritten to assert that), and a new `edge_pdf_symbolic_no_encoding.pdf`
(`/BaseFont /Symbol`, no `/Encoding`, no `/ToUnicode`) locks the
symbolic refusal in. `diff` confirmed byte-identical output for every
other committed PDF fixture. **The real-corpus result is honestly
zero**: all 53 PDF failures remain, category counts unchanged. A
per-file comparison against the previous sweep found exactly one file
whose outcome moved at all - `cerfa_15725-03.pdf`'s page-1 Times-Roman
font now decodes (its page-1 text, extracted to a standalone file, has
a character multiset identical to `pdfminer.six`'s; only emission order
differs, since `pdfminer` reorders by layout), but the same file's
page-3 standard-14 `/Symbol` font, correctly symbolic, still refuses the
whole document. Every other "no usable encoding" failure likewise uses
at least one genuinely symbolic font. Clean across default/`pdf`/`full`
at each build's established clippy baseline.

**A follow-up pass made Adobe's own complete glyph list the fallback
authority behind the hand-built table, fixed three wrong entries that
cross-check found, and stopped refusing fonts over glyph names a page
never uses.** Prompted by a StandardEncoding name (`cedilla`, code
`0xCB`) that the 570-entry hand-built table couldn't resolve, so that
code quietly decoded as U+FFFD. Rather than patch names one at a time,
the whole curated table was cross-checked against Adobe's
`glyphlist.txt` (fetched from adobe-type-tools/agl-aglfn, and
entry-for-entry identical to `pdfminer.six`'s own independent copy): 411
entries agree, 133 aren't AGL names at all (control-character names, TeX
delimiter sizes, `f_f_i`), and 26 disagree. Most disagreements are
deliberate and stay: real digits for `zerooldstyle`-style names and real
©/®/™ for the `copyrightsans`-style names where Adobe maps to the Private
Use Area, Greek letters for `Delta`/`Omega`/`mu`, U+021A for
`Tcommaaccent`. Four had no defensible source and were removed so the
AGL answers: `propersubset`/`propersuperset` mapped to ⊊/⊋ (U+228A/B,
subset *with not-equal*) where Adobe's AGL and AGLFN both say ⊂/⊃
(U+2282/3), `telephone` to ☎ where the AGL says ℡ (U+2121), and
`quotedblprime` to U+2033 where the AGL says U+301E.

Behind the curated table (which is still consulted first, so its
deliberate divergences win) sit two generated tables, sorted for
`binary_search`: `AGL_GLYPHS`, all 4,089 AGL names that don't map into
the Private Use Area (the 192 that do - `bracelefttp`-style delimiter
fragments, `Asmall`-style small caps - stay unknown-glyph refusals, since
a PUA codepoint is meaningless as data), and `TEX_GLYPHS`, 264 names from
lcdf-typetools' `texglyphlist.txt` that TeX fonts use and the AGL doesn't
define (`angbracketleft`, `turnstileleft`, `ceilingleft`, ...) - minus
its PUA entries and six TeX-internal names the file marks with lone-
surrogate placeholders rather than characters (the first build of the
table caught these as compile errors, since Rust rejects a surrogate
`\u{}` escape). Computer Modern's `summationtext`/`productdisplay`/
`radicalbig`-style size variants, which neither list defines, map to the
AGL value of their base symbol in the curated table, the same principle
as its existing `parenleftbig` family.

Ligature names now follow the AGL specification itself (fetched from
adobe-type-tools/agl-specification): drop everything from the first
period, split on `_`, map each component. The old rule accepted only
exactly-three-byte letter pairs like `T_h`, so `G_tildecomb` (G + U+0303)
refused a whole real paper. One deliberate divergence from the spec,
which maps an unknown component to an empty string: here it refuses the
whole name, since silently dropping part of a glyph is quiet data loss.

**An unknown glyph name in `/Differences` now refuses only when a page
actually needs it.** The old loop refused the moment it met any
unresolvable name, including names at codes the page never shows or that
the font's own ToUnicode already covers - and a font's `/Differences`
routinely lists glyphs a given page doesn't use. Unknown names are now
recorded per code, and the refusal fires only for a shown code that no
ToUnicode entry covers, naming the lowest such code so the message is the
same on every run (the old "shows code N with no mapping" check picked
whichever code a `HashSet` yielded first; it's deterministic now too).
**Writing that change surfaced a real panic**: each `/Differences` name
advances the code by one, so `[255 /a /b]` put `/b` at code 256 and
indexed past the 256-entry table - now the same clean refusal an explicit
out-of-range code already got.

Verified with new unit tests (lookups against values read from the
source files themselves, strict sortedness of both tables, the spec's own
worked example, every StandardEncoding name resolving) and five new
hand-built fixtures (the four glyph shapes above in one font; an unknown
glyph unshown, shown, and shown-but-ToUnicode-covered; the code-256
overflow). The real 666-PDF corpus: 4 more files succeed (an Outlook
e-mail export, a one-page meeting document, a machine-learning paper,
and a 1,176-page calculus textbook), 0 new failures, and **0 bytes
changed** across every previously-succeeding file's output. The first
two files' text matches `pdfminer.six`'s character multiset exactly; the paper matches
except for four braces `pdfminer.six` couldn't map at all and emitted as
`(cid:N)` markers. The textbook's 4.6 million characters overlap
`pdfminer.six`'s at 99.98%; the largest residual is 904 NUL characters
where its MathTime math fonts name their minus glyph `/NUL` and the
curated table deliberately maps C0 control-character names to the
control characters themselves (its own documented "honor the declared
name" choice, left as is - `--output-format sql` already strips NULs).
Three more files still fail, but further in (e.g. page
90 instead of page 18), now on subset-renamed glyphs like `/H9024` that
no list defines. Clean across default/`pdf`/`full` at each build's
established clippy baseline.

**A follow-up pass reads a symbolic font's real encoding straight out
of its embedded font program - the largest remaining PDF failure
category.** After the two passes above, 38 of the corpus's PDF failures
were "no usable encoding": symbolic simple fonts with no `/Encoding` and
no `/ToUnicode`. Classifying every font each failing file actually
selects with `Tf` (Form XObjects included, via `pikepdf`) showed what
the blocker really was: 21 files used only embedded CFF (`Type1C`)
programs (bank statements), about 14 used embedded Type 1 programs
(LaTeX/pdfTeX subsets, whose cleartext declares a custom
`dup <code> /<name> put` vector), and the rest TrueType or a bare
standard-14 Symbol. ISO 32000-1 9.6.6.2 and Table 114 say exactly what to
do: a font with no `/Encoding` - or `/Differences` with no
`/BaseEncoding` - uses its built-in encoding, which for an embedded
program is the program's own.

`implicit_base_encoding` now answers that: `Program` (an embedded Type 1
or CFF program's own code-to-glyph-name vector), `Standard` (no embedded
program, or TrueType, for a nonsymbolic font - Table 114 and 9.6.6.4), or
`Unknown` (a symbolic font with no readable program - still the
disclosed refusal). `type1_builtin_encoding` reads the cleartext before
`eexec` (`/Length1`, falling back to the `eexec` keyword; a PFB segment
header is accepted too) through a minimal PostScript tokenizer that skips
comments, `(...)` strings, and hex strings, so a decoy `/Encoding` in a
copyright notice is never taken for the real one; it accepts
`StandardEncoding` or a `dup`/`put` vector. `cff_builtin_encoding`
implements just enough of Adobe Technical Note #5176 to do the same for
CFF: the header, Name/Top DICT/String INDEXes, every DICT operand form
(reals consumed, never read), charset formats 0/1/2 plus predefined
ISOAdobe, and encoding formats 0/1 plus supplements plus predefined
Standard; `CFF_STANDARD_STRINGS` (the 391 SID names) is generated from
fontTools' own table. A CID-keyed program has no vector (`ROS` in its Top
DICT); the predefined Expert encoding/charsets are refused rather than
guessed. Every table read is bounds-checked (a unit test feeds every
truncation of a test program and asserts no panic). Reading the font
file itself never propagates an error - an unsupported filter or a
malformed program just means "unreadable" and the old behavior applies,
the lesson of the Form XObject pass, where eagerly resolving streams
briefly turned 54 failures into 432. A shown code whose program-assigned
glyph name doesn't resolve, or that the program leaves unassigned, is a
clean refusal naming the code.

Table 114 now drives `/Differences` without `/BaseEncoding` too: the
differences apply on top of the program's own vector for an embedded
font, and on top of StandardEncoding for an unembedded nonsymbolic one.
That second case is a deliberate behavior change:
`edge_pdf_differences_unmapped.pdf` (an unembedded font, `[65 /A]`,
showing `AB`) used to refuse over the unlisted code 66 and now reads
`AB`; a new symbolic twin, `edge_pdf_differences_unmapped_symbolic.pdf`,
keeps the refusal covered.

**Verified at the parser level against two independent implementations,
across every embedded program in the corpus** - all 670 of them, not just
the failing files' (extracted with `pikepdf`, parsed by both sides via a
temporary, uncommitted test harness): Type 1, 214/214 identical to
`pdfminer.six`'s own `Type1FontHeaderParser`; CFF, 453/456 identical to
fontTools. The three CFF differences are all at code 0 - fontTools'
`parseEncoding0` deliberately drops code 0 (`if code != 0`, read from its
own source), while the CFF specification reserves nothing there; the
three fonts are the MathTime fonts whose minus glyph is named `/NUL`
(see the previous pass). The harness itself had a bug on the first run
(this `pdfminer.six` version's `nextobject` returns the pair directly),
caught because 171 "mismatches" all looked the same.

**Verified at the text level on the corpus**: 31 more files succeed
(failures 55 to 24; PDF failures now 18), 0 new failures. All 21 bank
statements match - character multiset, page by page - a `pdfminer.six`
patched to take each CFF font's encoding from fontTools (unpatched,
`pdfminer.six` guesses StandardEncoding for them and renders "Protégé"
as "ProtØgØ"). The TeX files match `pdfminer.six` exactly except for
glyphs it can't map at all (⟨ ⟩ ′ ∑ ⊢) and the curated table's Greek
Ω/µ over the AGL's legacy U+2126/U+00B5. Eight previously-succeeding
outputs changed, all by *adding* text: Form XObject content that the
XObject pass's per-form isolation had been dropping *silently* whenever
a font inside the form couldn't decode. Six of those now match
`pdfminer.six` 100% (from 45-90%). That exposes a real gap in that
earlier design - a Form whose content fails is skipped with no
disclosure - and two TeX practicals' newly-visible form text exposed a
second, older one (unmapped two-byte codes in a Type0 font falling back
byte by byte through a single-byte table); both are left to their own
passes rather than folded into this one. The remaining 18 PDF failures:
8 embedded TrueType CID fonts whose ToUnicode CMap is present but empty
(the error calls it "without /ToUnicode" - a misleading message too), 6
symbolic TrueType fonts or a bare standard-14 Symbol, and 4 glyph names
no list defines.

Seven new fixtures (a symbolic CFF font read through its own custom
encoding; the same font showing an unknown glyph and an unassigned code;
`/Differences` over the program's base; a symbolic Type 1 program whose
cleartext hides `/Encoding` decoys in a comment and a string; the
symbolic no-base twin) and six new unit tests (a hand-built CFF with
encoding supplements - the one shape no corpus font used - validated
with fontTools' reader; a CID-keyed variant; every truncation; every DICT
operand form; the Type 1 vector via `/Length1`, via `eexec`, and via a
PFB header; StandardEncoding and unreadable declarations). Clean across
default/`pdf`/`full` at each build's established clippy baseline (one
new `needless_range_loop` finding was fixed, not tolerated).

**A follow-up pass fixed a real text-state bug: the font selected inside
a saved graphics state leaked past its restore.** The text font is part
of the graphics state (ISO 32000-1 8.4 and 9.3) - `q` saves it and `Q`
restores it - but the content walker ignored both, so after
`q ... /F2 Tf ... Q` every later show still decoded through `/F2`. Real
files do exactly this around a single glyph (a checkbox drawn in a
dingbat font, then the form's labels in the text font), and the leaked
font turned those labels into whatever the dingbat font's table said.
It surfaced while validating a change to Type0 decoding against PDFium
(Chrome's PDF engine, via `pypdfium2` - newly installed as a verification tool, never
a dependency): PDFium attributed a label to a completely different font
than this reader did. The fix is a bounded save stack in
`content_spans` (`MAX_GSTATE_DEPTH`, 1024; an unbalanced `Q` is
ignored). Measured on its own against the committed build: exactly two
real corpus outputs changed, both from partially wrong to matching
PDFium's text character for character, and nothing else moved.
`edge_pdf_font_restored_after_q.pdf` locks it in - a font that maps every
letter of "After" to `Z`, which the old reader leaked into the text after
`Q` - along with a unit test for nested saves and an unbalanced `Q`.

**A second real text bug from the Form XObject pass: Form fonts were
cached under a key that collided across pages.** The Form XObject pass
gave every Form invocation its own `FontScope` from a running counter -
but the counter restarts on every page while the font cache lives for
the whole document, so the first Form on page 14 was served the fonts
built for the first Form on page 3. Slide decks exported with one Form
per slide, each with its own `/F1`/`/F3` naming different fonts, hit this
constantly: later slides decoded through earlier slides' fonts, which is
where most of the NUL-and-Latin-1 garbage in this corpus's lecture PDFs
came from (a Type0 font's two-byte codes pushed through a simple font's
single-byte table). `FontScope::XObject` is now keyed by page and
invocation. Measured on its own against the committed build, scored
against PDFium's text: exactly 12 real outputs changed, all 12 closer to
PDFium (three lecture decks went from 67-72% character overlap to
99.6-100%), nothing worse, nothing else moved.
`edge_pdf_form_fonts_scoped_per_page.pdf` locks it in - two pages whose
Forms each name a different `/F1`.

**A follow-up pass made composite-font decoding width-correct and made
the reader disclose what it couldn't decode.** A composite (Type0) font
with an `Identity-H`/`Identity-V` CMap - every one of the 1,740 in the
real corpus - has exactly two-byte codes, but the decoder used to try
ToUnicode and then fall back *byte by byte* to a single-byte table, so a
code its ToUnicode didn't map came out as two unrelated characters,
typically a NUL and a Latin-1 letter. `PdfFont` now carries its
`CodeWidth`: an Identity code is two bytes, and an unmapped one is one
U+FFFD; any other composite font keeps longest-match splitting but never
touches the single-byte table. `decode` also counts every code that read
as U+FFFD, and a Form XObject whose content fails to decode - which the
Form XObject pass skipped *silently*, as the embedded-program pass above
found - is now counted with its first reason (`PdfTextStats`); both are
appended to the `text` column's notes (`"12 character code(s) had no
Unicode mapping in their font and read as U+FFFD"`, `"text of 1 Form
XObject(s) skipped because it couldn't be decoded (reason: ...)"`), so a
lossy decode is never silent. A ToUnicode that's present but maps nothing
(only a codespace range - the shape behind all 8 of the corpus's
Identity-H refusals) is now named as such instead of being reported as
missing.

**This pass's first version was measured against PDFium and came out
worse, and that result is what found the two bugs fixed just above.**
Scored by character-multiset overlap with PDFium's own text (Chrome's PDF
engine, via `pypdfium2`, newly installed as a verification tool - never a
dependency), the first version lost ground on 20 real files: the old
byte-by-byte fallback had been leaking the right letter as the second
byte of each garbage pair, and plain U+FFFD recovered nothing. Tracing
why PDFium got those letters led to the `q`/`Q` font leak and then the
per-page Form font-cache collision - with both fixed (and committed
separately, each measured on its own), this change is neutral against
PDFium on every file it touches: 16 real outputs change, 15 only by
gaining a disclosure note and one by trading garbage for U+FFFD, with 0
new failures. A TrueType `cmap` fallback (code to glyph ID through
`/CIDToGIDMap`, then glyph ID to Unicode through the embedded program's
own `cmap`, PDFium's approach) was implemented alongside and removed
again: it changed no real file - of roughly 280 embedded CID TrueType
programs in the affected files, 190 are stripped subsets with neither a
`cmap` nor a `post` table, and the rest had ToUnicode coverage for
everything they showed - and its one attempted real effect, reading a
symbol font's (1,0) subtable as Mac Roman, was wrong (SymbolMT's bullet
came out as ∑). Unexercised complexity with a demonstrated way to be
wrong wasn't worth keeping. Three new fixtures (a partial ToUnicode, an
empty one, and a Form whose only font has no usable encoding) plus three
unit tests on `decode`'s widths lock it in.

**A follow-up pass measured the whole reader against PDFium, corpus-wide,
and fixed the largest systematic difference it found: presentation-form
ligatures.** With `pypdfium2` in hand, every PDF this reader decodes was
compared against PDFium's own text by character multiset (whitespace-
insensitive, pages deduplicated the same way `sample_values` is, and each
PDFium extraction run in its own subprocess, since PDFium can crash on a
hostile file). Of 643 decodable PDFs, 498 matched exactly and 143 were
above 99%. Aggregating what remained showed one pattern dwarfing the
rest: this reader emitted the ligature code points `ﬁ ﬂ ﬀ ﬃ` (about
11,000 characters across 24 files) where PDFium emits the letters. The
AGL does name the `fi` glyph U+FB01, but U+FB00-U+FB06 are Unicode
compatibility characters - UnicodeData.txt gives each a `<compat>`
decomposition - and as data `ﬁnance` defeats search, de-duplication, and
this tool's own type detection. `expand_latin_ligatures` applies exactly
Unicode's NFKC mapping for those seven code points (checked against
Python's `unicodedata`) to every decoded string; glyph resolution itself
still reports U+FB01, so the glyph tables and their tests are untouched.
Result: 21 files closer to PDFium, none worse, and exact matches up from
498 to 509. The other residuals were checked and left alone on purpose:
line-end hyphens (PDFium replaces them with its own markers), TeX's
`prime` glyph (this reader is right - PDFium reads the raw code as `0`),
the curated Greek Ω/µ, and Word's math-italic letters (faithful
ToUnicode mappings - flattening those would be full NFKC, a different
decision). The one file still below 99% is a TeX practical whose Form
XObject is skipped - and, as of the previous pass, says so in its notes.

**A follow-up pass turned every font-level refusal into disclosed
U+FFFD, reversing this reader's earlier "a font it can't map fails the
whole file" rule.** Measured before deciding: of the 24 files the corpus
sweep still failed, 18 were PDFs, and all 18 were font-level refusals - a
symbolic font with no usable mapping, an Identity-H font whose ToUnicode
maps nothing, a shown code whose glyph name resolves nowhere - in files
whose other text decoded fine. Two were textbooks with 0.9M and 3.1M
characters of readable text, lost over under 0.3% of their codes. A
refusal there discards far more real data than it protects, so the unit
of failure shrank to the thing that actually failed. A code the font
can't map (an unknown glyph name a page shows, a code a program's
encoding leaves unassigned, an Identity-H code a partial ToUnicode
misses) reads as one U+FFFD, and the first such reason is kept. A font
that can't be built at all (no usable encoding, an empty ToUnicode, a
`Tf` naming a font the resources don't define) is replaced by
`undecodable_font`, which reads every code as U+FFFD at the font's own
code width - two bytes for Identity-H/V, longest-match for any other
composite font, one byte otherwise - so a composite font's codes don't
double into twice as many replacement characters. A Form XObject whose
content fails to parse is still skipped, but its note now names the
Form, its page, and the root cause without the file-path prefix. Both
counts land in the `text` column's notes (`"3 font(s) couldn't be
decoded at all, so their text reads as U+FFFD (first: ...)"`, `"655
character code(s) had no Unicode mapping in their font and read as
U+FFFD (first known reason: ...)"`). U+FFFD rather than dropping the
code: Unicode designates it for exactly this, it can't be mistaken for
data, and a dropped code would make "no gap" look the same as "gap".
Structural failures - a broken xref, LZWDecode, a real user password, a
malformed page content stream - still refuse the file, since there the
pages themselves can't be trusted.

Verified against the corpus and PDFium: failures went from 24 to 6
(every PDF refusal now reads; the 6 left aren't PDFs), with 0 new
failures and exactly 2 previously-succeeding outputs changed - the TeX
practical above, whose skipped Form now decodes (PDFium overlap 0.863 to
0.997), and a tax receipt whose 33 checkbox widget Forms (an unencoded
ZapfDingbats) now read as 33 disclosed U+FFFD instead of being skipped
(0.9993 to 0.9991). Of the 18 newly readable files, 10 score at least
0.939 against PDFium (the two textbooks 0.991 and 0.995). The other
eight were checked rather than taken at face value. Four score 0.77-0.85
and lose exactly the text in fonts that carry no Unicode meaning: a Data
Matrix barcode font and an OCR-B font (symbolic TrueType with no
`/Encoding`, where ISO 32000-1 9.6.6.4 maps codes to glyphs and never to
text) in three tax notices, and Wingdings/SymbolMT Identity-H subsets
with empty ToUnicode in a benefits form - PDFium prints each code as a
character there. Four read entirely as U+FFFD, and that's the honest
answer: every font in them is an Identity-H TrueType subset whose
ToUnicode is empty and whose program has neither a `cmap` nor a `post`
table (checked with `fontTools`), so no Unicode information exists
anywhere in the file. PDFium's "text" for them is glyph IDs printed as
characters, a constant offset from the real letters (the standard
Macintosh glyph order, GID = code - 29) that only guessing the font's
glyph order could undo. Seven tests were rewritten from refusal to
degradation assertions; `edge_pdf_form_skipped_is_disclosed.pdf` was
rebuilt so its Form fails at content parsing (a stray `)`), since a
font it can't map no longer skips a Form. The failure-expecting
integration tests used to run the binary with no output path, so a
fixture that stopped failing wrote `<name>.dictionary.md` into
`tests/fixtures` - which this change's own first test run did. Every one
of them now passes `-`.

**A follow-up pass gave TeX's and the Symbol font's extensible-delimiter
pieces their real Unicode characters.** With every unmapped code now
counted, the largest single source of U+FFFD in a readable file was a
linear-algebra lecture set: 641 codes naming `bracketlefttp`,
`bracketleftex`, `braceex` and friends - the tall-bracket pieces TeX's
`cmex` font shares with Adobe's Symbol font. The AGL maps all of them
into Adobe's Private Use Area (`bracketlefttp` is U+F8EE), which this
reader rightly treats as meaningless, and PDFium prints those PUA
points; but Unicode 3.2 added real characters for exactly these glyphs
(U+239B-U+23AD, U+23AE, U+23AF, U+23D0). `SYMBOL_PIECE_GLYPHS` is
generated by joining Unicode's own two vendor mappings for the Symbol
font - Adobe's `symbol.txt` (glyph name to Symbol code) with Apple's
`SYMBOL.TXT` (Symbol code to Unicode, which uses the 3.2 characters) - so
no correspondence is inferred from character names. It keeps the 22
names no other table resolves: `radicalex` stays unknown (Apple keeps it
corporate-use too), and the six serif/sans-serif copyright/registered/
trademark names the join also yields were already curated with the same
values - a unit test checks both, plus that every entry is one non-PUA
character no other table claims. Full-text corpus comparison against the
committed build: exactly 2 files changed, 645 U+FFFD became the right
bracket pieces, nothing else moved. `edge_pdf_symbol_delimiter_pieces.pdf`
locks it in.

**A follow-up pass gave the two symbolic standard 14 fonts, Symbol and
ZapfDingbats, their built-in encodings.** An unembedded `/BaseFont
/Symbol` or `/ZapfDingbats` with no usable `/Encoding` was read as
entirely U+FFFD, since a symbolic font's base is its own built-in
encoding and there's no program to read it from - but for these two the
built-in encoding is fixed and published (ISO 32000-1 Annex D.5/D.6), and
ZapfDingbats is what every AcroForm checkbox is drawn in.
`SYMBOL_ENCODING`/`ZAPF_DINGBATS_ENCODING` were generated from Adobe's
Core 14 AFM files (as shipped with matplotlib) and checked identical,
code for code, to Unicode's own vendor mappings for the same encodings;
`standard_symbolic_encoding` applies them only to an unembedded `/Type1`
whose `/BaseFont` is exactly one of the two names. ZapfDingbats' glyph
names (`a1`..`a191`) resolve through Adobe's ITC Zapf Dingbats Glyph List
(`ZAPF_DINGBATS_GLYPHS`) only in a ZapfDingbats font, exactly as the AGL
specification says, so a `/Differences` name like `a20` in such a font
decodes too (the font check strips a subset tag, `base_font_name`). The
existing embedded-program path shares all of it: `ImplicitBase::Program`
now carries a label, so a shown code the encoding doesn't assign is
disclosed as missing from "the standard Symbol font's built-in encoding"
rather than an embedded program's. Verified end to end three ways: a
fixture showing all 188 non-space Symbol codes and all 201 ZapfDingbats
codes decodes to the vendor mapping's own Unicode for every one (with the
Apple join's real characters where Adobe's file has Private Use points,
and U+FFFD, disclosed, only for `radicalex`); PDFium's text for the same
fixtures matches on all 201 ZapfDingbats codes, and on Symbol differs
only where PDFium prints a Private Use point or the non-Greek
compatibility letter (U+2206 INCREMENT for `Delta`, U+2126 OHM for
`Omega`, U+00B5 MICRO for `mu`), where this reader keeps its curated
Greek. Full-text corpus comparison against the committed build: exactly
2 files changed - a tax receipt's 33 checkbox marks (✔) and a form's 5
bullets - and nothing else moved. The old `edge_pdf_symbolic_no_encoding
.pdf` was a bare `/Symbol`, which now decodes; it was rebuilt as a
symbolic TrueType font that isn't one of the standard 14, still the
disclosed U+FFFD case.

**A follow-up pass made word and line breaks come from where glyphs are
drawn, not from which operator drew them.** The content walker used to
decide separators by operator: a `Td` became a space or a line break, a
`TJ` number was ignored, a `"` operator's string was dropped outright,
and a Form XObject's `/Matrix` never applied. Measured against PDFium's
word boundaries (whitespace-split word multisets, per file) that cost a
lot: only 218 of the 607 comparable corpus PDFs matched word for word.
`TJ` word gaps glued words together (`[(Hello) -250 (world)]` read as
one word), text placed glyph by glyph with `Td` fell apart into letters,
and PowerPoint exports did both at once.

`content_spans` now emits every event that moves text - `BT`, `Tm`,
`Td`/`TD`/`T*`/`'`/`"`, `cm`, `q`/`Q`, `TJ` numbers (as `Adjust`, already
`-n/1000 * size * Tz`) - with each shown string carrying its text state
(`Tf` size, `Tc`, `Tw`, `Tz`, `TL`, `Ts`), and `render_content_text`
replays them (ISO 32000-1 9.4.2-9.4.4): text and line matrices, a
bounded `q`/`Q` stack for the CTM, and a Form's `/Matrix` concatenated
onto the CTM it's invoked under (8.10.1). Glyph advances come from the
font itself (`font_advances`): `/Widths` with `/FirstChar` and
`/MissingWidth`, a Type0 font's `/W` and `/DW` (CID = code under
Identity-H/V; any other CMap takes `/DW`), a Type3 font's `/FontMatrix`
scale, and - for an unembedded standard font with no `/Widths` - Adobe's
Core 14 AFM widths (the twelve Latin faces keyed by character, Courier a
flat 600, Symbol and ZapfDingbats by code; tables generated from the AFM
files as shipped with matplotlib). `PdfFont::layout_glyphs` walks a
string code by code, reporting each glyph's offset along the baseline
and its ink (advance times size times `Tz`, without the `Tc`/`Tw` after
it), and `TextLayout` builds the page text glyph by glyph.

Two decisions carried the result, each found by tracing real files
rather than reasoned out. **Gaps are measured from the last glyph's ink,
not from where the next glyph would go:** PowerPoint writes a negative
`Tc` (-0.15 em on one lecture deck) and wins it back with `TJ` gaps, so
the pen after a word's last letter sits well before the letter's own
edge; measured from the pen, every letter gap looked like 0.17 em and
words split mid-letter, measured from the ink the same gaps are 0.02 em
(pdf.js measures from the same point). **Space glyphs are evidence, not
text:** they're held back, and whether a break goes between two visible
glyphs is decided when the second arrives. A space glyph in the same
string as either neighbour is the producer's own separator and always
counts - OCR text layers draw each word to its scanned box, so a word
can start before the last one's ink ends, and its trailing space is the
only thing saying where one word stopped. Otherwise the geometry
decides, pdf.js's rule: along the line a gap over `WORD_GAP` (0.13 em)
or a jump back over half an em is a break, a narrow gap
(`NOT_A_SPACE` = 0.03 em up to `WORD_GAP`) is a break only if a space
glyph (shown in a string of its own) fills it, and touching glyphs are
one word even across such a space - PowerPoint's SmartArt draws tiny
spaces from another font on top of its words. Within one string only a
space glyph breaks a word, so letter-spaced text (a large `Tc`) is never
split into letters. A baseline more than half the larger font size away,
or a change of direction, is a new line. A run of space glyphs becomes
one character - its first, so a no-break space or tab survives - as in
PDFium and pdf.js; runs of spaces typed inside one string used to come
through verbatim and no longer do.

The thresholds were calibrated, not picked: `WORD_GAP` swept from 0.08
to 0.18 em against PDFium's words on a 120-file seeded sample, scored by
word F1, with 0.12-0.13 best and 0.13 best once the one TeX textbook
that dominates word-weighted totals is included; `NOT_A_SPACE` at 0.0,
0.03 (pdf.js's value), and 0.05 scored the same except that 0.0 splits
SmartArt words drawn with spaces a hair apart. Whole-corpus result
against PDFium: files matching word for word went from 218 to 446 of
607, mean per-file word overlap from 0.832 to 0.983, and word F1 over
all words from 0.648 to 0.955. The text itself didn't change: across
all 661 corpus PDFs the multiset of non-whitespace characters is
identical to the committed build's for every file, with 0 new failures.
Where this reader and PDFium still disagree on a break, the cases looked
at favour the geometry - a ligature followed by a space glyph kerned
back under it, which PDFium reads as a break inside a word; a slide's
genuinely touching words, which both read as one; math, where neither
has a right answer. `edge_pdf_glyph_positions.pdf` (eight pages, one
case each, every one matching PDFium's text; the committed build got
seven wrong) and unit tests on `measure_gap`, `TextLayout`, the `'`/`"`
operators, `TJ` scaling, `layout_glyphs`, and the width tables lock it
in; three older integration tests changed expectation where their
fixtures really do draw lines on different baselines, or two strings
back to back. Disclosed boundaries at the time: vertical writing
(`Identity-V` advancing down the page) was laid out as horizontal, and
right-to-left text kept content-stream order - both since fixed (see
the vertical and right-to-left pass below).

**A follow-up pass made marked-content `/ActualText` stand in for the
glyphs it covers (ISO 32000-1 14.9.4).** A tagged PDF can say what a
marked-content sequence's text really is (`BDC ... EMC`, 14.6), and
producers use it wherever a glyph's own Unicode is wrong or missing:
Chrome's print-to-PDF (Skia) draws a ligature glyph whose ToUnicode is
U+0000 under ActualText "fi", InDesign writes the typed text over small
caps whose glyphs decode to the wrong case and a soft hyphen over the
space glyph at an unused hyphenation point, and marks tabs, en and em
spaces, and control characters the same way (tallied by producer,
InDesign wrote over 98% of the corpus's ActualText). The reader ignored
all of it, so those spans read as NUL characters, wrong-case letters,
and words split in two.
`content_spans` now emits every `BMC`/`BDC`/`EMC`, whatever its
operands, so each `EMC` closes the sequence it belongs to, and
`render_content_text` keeps a bounded stack of open sequences: a `BDC`
whose property list - inline, or a name looked up in `/Resources
/Properties` - carries `/ActualText` starts a replacement, and every
glyph until its `EMC` is laid out as that text instead of its own. The
text is written once, at the first covered glyph's position, and the
covered glyphs' extent is kept, so the gap to what follows is still
measured from where their ink ends; whitespace in it is a word break
written as that character (a tab stays a tab), never part of a word.
The outermost ActualText wins (a nested one, or a `BMC` inside it,
changes nothing), a replacement reaches through a `Do` into a Form's
content, and a Form's unclosed `BDC` ends with the Form instead of
swallowing the page text after its `Do`. Codes that no font maps but a
replacement covers aren't counted in the U+FFFD disclosure: they aren't
in the text. A word break is also now written as a space whenever the
space glyph (or ActualText) that supplied it is a line-break character:
where lines break is decided by position, not by what a glyph decodes
to.

The string decodes as a PDF text string (7.9.2.2): UTF-16BE after
`FE FF`, UTF-16LE after `FF FE` (outside the spec, but PDFium and pdf.js
accept it), UTF-8 after `EF BB BF` (PDF 2.0), and PDFDocEncoding
otherwise, with a language escape (`ESC` code `ESC`) dropped. The
PDFDocEncoding table (Annex D.2) matches pdfminer.six's everywhere but
0x16, where pdfminer's has a typo (U+0017) and this one follows the
spec. Control characters other than tab, LF, and CR are dropped, and so
are the zero-width U+200B and U+FEFF - InDesign writes ActualText of
U+0007 and U+0003 over space glyphs - and ActualText that cleans to nothing
still stands in for what it covers: that content has no text.
**ActualText holding U+FFFD counts as absent, found by the corpus
comparison, not assumed:** this change's first version replaced 189 real
tab-leader dots in one file with U+FFFD, because its writer put U+0008
and one U+FFFD per dot over each leader - the writer saying it doesn't
know the text - so the glyphs are read there instead. Named property lists
are skipped in an encrypted file, since this reader decrypts streams and
not the strings in other objects (inline ActualText arrives inside its
already-decrypted content stream).

Verified against the corpus and PDFium: 25 of the 661 PDFs' text
changed (15 beyond whitespace), with 0 failures before or after and no
notes changed. Three research papers printed from Chrome went from
0.998-0.999 to 1.0000 on PDFium's characters, a one-page meeting
document to 1.0000 on characters and words, and a 1,176-page textbook
from 0.9951 to 0.9961 on characters and 0.9180 to 0.9251 on words (4,124
control characters and hundreds of wrong-case small caps replaced by
the typed text). Six maths lecture and tutorial files are essentially
unchanged against PDFium, which prints the same equation ActualText.
Three InDesign fill-in forms move slightly away from PDFium (at most
0.0007 on characters): InDesign writes ActualText "." over the space
glyph that opens each field's dot leader, which this reader keeps and
PDFium drops, since PDFium applies ActualText only when the covered font
can encode one of its characters - a heuristic that would also discard
Chrome's ligature text in a font with no plain `f` - and never across a
`Do`. Several files now carry the tabs their ActualText says are
there. `edge_pdf_actual_text.pdf` (eight pages, one real producer's
shape each; the committed build got seven wrong, and PDFium agrees on
two) and unit tests on the operators, text-string decoding,
PDFDocEncoding, cleaning, the U+FFFD rule, and replacement layout lock
it in. Disclosed boundaries: ActualText over a sequence that draws no
glyph (an image) has nowhere to be placed and is dropped, and named
property lists in an encrypted file are skipped.

**A follow-up pass surfaced interactive-form field values and annotation
text** - both were disclosed as "not surfaced at all". A filled-in form
is one row of data, so its terminal fields (ISO 32000-1 12.7) become a
second table, `<file>_form`, with one record and one column per fully
qualified field name (ancestor `/T` partial names joined by `.`, the
spec's own rule, so `address.city` flattens like any nested field). A
kid with no `/T` is a widget of its parent, not a field; `/V` inherits
down the tree; a field with no value is still a column, 100% missing.
Values render the way their object says: a text string through
`decode_text_string` (UTF-16BE/LE, UTF-8, PDFDocEncoding), a name
(checkbox/radio state, `Yes`/`Off`) as its text, an array (a
multi-select list) as `Vec<T>`. Annotation `/Contents` - comments,
notes, free text; widgets, links, and pop-ups skipped since they only
repeat other text - is a per-page `annotations` column, added only when
some page has one, so a PDF with neither keeps its exact old shape.

Dictionary-level strings needed decryption for the first time: an
encrypted file's stream contents were already decrypted, but `/T`, `/V`,
and `/Contents` live in dictionaries. `decrypt_strings` walks a resolved
object with the key of the indirect object it came from (Algorithm 1, or
the file key for `/V` 5); objects inside an object stream are already
decrypted with the stream, and a direct object has no number to key from
- in an encrypted file those are skipped. Both walks are best-effort: an
object that won't resolve is skipped with everything under it, never an
error - found on the real corpus, where the first version made two
previously-readable PDFs fail on a broken object only a form field or
annotation pointed at. `flate_decode` also stops treating an empty or
whitespace-only `/FlateDecode` stream as corrupt (a real, pre-existing
bug that pikepdf's blank pages hit).

Verified against pikepdf and pypdf: the two fixtures
(`edge_pdf_form_and_annotations.pdf` and an AES-128 copy with an empty
user password, pikepdf-written) match field for field; across the real
666-PDF corpus, all 51 PDFs with form fields produce the same field
names pypdf reports and all 136 text/name values compared match, 26
files gain an `annotations` column, and no existing table or column
changed byte-for-byte. `--output-format sql` staging covers the extra
table.

**PDF and Jupyter notebooks gained inline-SQL row sources, closing a
gap the campaign above had called complete.** The corpus sweep for the
form pass found `--output-format sql` on a PDF silently falling back to
staging, and `--load-into` refusing it outright - `.pdf` and `.ipynb`
were added after Phase 28 and never got a row source. Both now go
through the JSON bridge: a PDF page is `{page_number, text,
annotations}` decoded exactly as profiling does, and the `<file>_form`
table (picked by name) is the form's one record, nested by its `.`s
since the extractor walks a column name's dots as nesting; a notebook
streams `cells` with `stream_nested_array`. The duplicated format list
`--load-into` validated against is gone - it calls
`inline_supported_format`, the same predicate `render_sql` uses.

Adding notebooks exposed a real usability trap: nearly every real
notebook has an `outputs` array of objects, the one-to-many shape
`json_inline_blocking_column` refuses - so a plain `--output-format sql`
that used to fall back to staging would now fail. When inline mode is
only the default (no `--sql-mode`, no `--load-into`), a blocking column
now falls back to staging with a note, exactly as an unsupported format
does; asking for inline by name, or `--load-into` (which needs real
rows), still gets the specific error. Twelve existing "rejects an array
of objects" tests now pass `--sql-mode inline` explicitly to keep
testing the error. Verified on the real corpus: all 666 PDFs load into
SQLite with every table's row count equal to its profiled `row_count`;
22 notebooks load inline and the 186 with outputs fall back (or, under
`--load-into`, refuse with the field named).

**A follow-up pass laid out vertical and right-to-left text, the two
layout boundaries the glyph-position pass disclosed.** The corpus has
neither (checked: no RTL character in any extracted page, no
`Identity-V` font anywhere), so the fixtures come from real producers
instead - LibreOffice and headless Chrome printing the same eleven
Hebrew/Arabic/mixed paragraphs, and LibreOffice printing vertical
Japanese - plus one hand-built `Identity-V` file, since neither producer
writes a vertical font. The source text is the oracle; PDFium was
checked too and gets vertical columns right but leaves right-to-left
words in visual order.

- **Vertical.** LibreOffice sets vertical CJK with a horizontal font,
  one glyph per `Tm`, stepping down exactly one em - read by baseline,
  every glyph was its own line. `stacked_below` joins a glyph to the one
  above when both are CJK, drawn at the same position across the line
  (within 0.3 em), and 0.8-1.3 em below it; a table's stacked digits
  never qualify, not being CJK. A true `Identity-V` font now advances
  down text space y by its `/DW2` (default 1 em, ISO 32000-1 9.7.4.3)
  instead of across by its widths, so each column is one line of text
  (they used to merge into one). Per-glyph `/W2` isn't read.
- **Right to left.** Glyphs arrive in drawing order, which for RTL text
  is visual (left to right), so a line read `ןחבמ הז םלוע םולש`, and
  LibreOffice draws a mixed line's runs in reading order, so their
  positions were out of order too. `TextLayout` now records where each
  run of a line starts (a run begins wherever a glyph is drawn back
  behind the last one); when a line containing Hebrew/Arabic ends,
  `finish_line` sorts its runs by position (joining them with a space
  only where there's a gap) and `bidi_visual_to_logical` reorders it -
  the Unicode Bidirectional Algorithm's level resolution and reordering
  (UAX #9, simplified W/N rules, L2) run over the visual string, pdf.js's
  shortcut. Numbers keep their digits, Arabic-Indic too, and a
  separator between digits stays with them (`1,234.50`). The line's
  direction comes from drawing order when that tells (a first-drawn run
  that's rightmost means right to left), else from whether 30% of its
  letters are right-to-left. Chrome gives a lam-alef ligature's text as
  a multi-letter ActualText in reading order (`ريال`), so ActualText
  holding RTL letters is placed in visual order to survive the line's
  reordering. A line with no RTL letter is never touched: every corpus
  PDF's full text is byte-identical to the previous build.

The one wrong line left is a genuine ambiguity: drawn in visual order
(Chrome), a right-to-left paragraph ending in Latin text (`צרו קשר:
info@example.co.il`) looks exactly like a left-to-right one ending in
Hebrew, and reads as the latter. The fixtures are
`edge_pdf_rtl_libreoffice.pdf` (every line exactly as typed),
`edge_pdf_rtl_chrome.pdf` (every line but that one),
`edge_pdf_vertical_libreoffice.pdf`, and `edge_pdf_identity_v.pdf`.
