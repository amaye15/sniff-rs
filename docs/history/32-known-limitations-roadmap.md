## Known limitations / roadmap

- **No LZO support for Parquet's own `LZO` compression codec.** Unlike
  every other gap in this list, this isn't a dependency-weight tradeoff -
  it's genuinely unverifiable. Neither the real Rust `parquet` crate nor
  Arrow's C++ implementation (`pyarrow`) actually implements LZO
  decoding at all (both recognize the enum value for metadata/CLI
  purposes only), the official `parquet-format` spec gives it one
  undetailed sentence with none of the framing detail even the
  deprecated `LZ4` codec's own entry discloses, and no real LZO-
  compressed Parquet file exists in the official `apache/parquet-
  testing` corpus or anywhere else this project could find. See the
  Dependency footprint section's own Parquet/Arrow IPC entry for the
  full research trail - the LZO1X algorithm itself is well-published and
  tractable, but Parquet's own framing around it has nothing real
  anywhere to verify a guess against.
- **ORC's own LZO compression codec isn't supported.** Unlike every other
  real ORC compression codec (NONE/ZLIB/SNAPPY/ZSTD/LZ4, all hand-rolled -
  see the Dependency footprint section), LZO is a disclosed, not-yet-
  implemented gap: ORC's own chunked compression framing is fully
  specified (unlike Parquet's own undocumented LZO framing, a genuinely
  unverifiable gap - see that entry above) and a real Rust LZO1X
  implementation exists (`lzokay-native`, used by the `orc-rust` crate
  this project's own reader is cross-verified against), but no current
  ORC writer this project could find (Hive, Trino, `pyarrow`) actually
  still produces LZO-compressed files - it was Hive's original codec
  before Snappy/Zstd effectively replaced it - so there was no real file
  to verify a hand-rolled decoder against. Would reconsider given a
  concrete `.orc` file that actually needs it.
- **No DuckDB.** Considered and deliberately skipped for dependency
  weight. `duckdb`'s `bundled` feature compiles its C++
  engine from a tarball shipped in the crate (no network fetch, same trust
  model as `rusqlite`'s own `bundled` feature) - that part is fine. But
  `libduckdb-sys` also carries an HTTP+TLS client (`ureq`, `rustls`, ...)
  plus `tar`/`zip`/`xattr` as *unconditional* build-dependencies purely to
  support a download fallback the bundled path never uses, and `duckdb`
  itself would pull in a full `arrow` stack as a plain runtime dependency
  of its own - a real cost regardless of the fact that this project's own
  `arrow`/`parquet` moved to `[dev-dependencies]` once Parquet/Arrow IPC
  got their own hand-rolled readers (see the Dependency footprint section)
  - there'd be nothing left in this project's own shipped build for
  `duckdb`'s copy to dedupe against any more, making it a clean net
  addition rather than a shared cost. ~40 extra crates plus a full Arrow
  stack for one format was judged not worth it here; would reconsider if
  the crate trims that footprint, or if there's a concrete need for
  `.duckdb` files.
- **Stata/SAS7BDAT/SPSS labels: only the file's own words, and not every
  kind.** Variable labels (all three formats) and value labels (Stata,
  SPSS) are surfaced; SAS value labels live in a separate `.sas7bcat`
  catalog file that isn't read, and Stata releases 102-107 (an older
  value-label layout) get variable labels only. Stata's value-label
  tables are read after the data, so a label section that won't parse
  costs the notes but never the profile. A label is also the JSON-Schema
  `description` and a SQL column comment, and `diff` compares it (see the
  normalisation pass above).
- **East Asian encodings: the WHATWG set only.** Shift_JIS (CP932),
  EUC-JP, ISO-2022-JP, EUC-KR (CP949), GBK/GB18030 and Big5 decode with
  `--features cjk` (on in `full`) everywhere an encoding applies: `--encoding`,
  dBase code pages 932/936/949/950, SAS7BDAT, MBOX charsets, BIFF3-5
  CODEPAGE. Not decoded, and a clear error where they're named: ISO-2022-KR/CN,
  EUC-TW, Shift_JISX0213, CP942, CP1381, SAS's CP921/CP922/CP1129/
  MACHEBREW/MACTHAI, dBase's 895/620, and BIFF's Johab (1361). Big5 means
  the WHATWG Big5 (HKSCS included), which differs from Python's `big5`
  codec on a few hundred rows. Without the feature each of these is an
  error naming `--features cjk`.
- **PDF text decoding covers WinAnsi/MacRoman/Differences/ToUnicode
  fonts plus each font's implicit built-in encoding** - an embedded Type 1
  or CFF program's own vector, the published encoding of an unembedded
  standard Symbol or ZapfDingbats font, or StandardEncoding for a
  nonsymbolic font with no such program. What no mapping covers reads as
  U+FFFD and is disclosed in the `text` column's notes (count plus first
  reason) - never a whole-file refusal, and never a guessed character. Any
  other *symbolic* font with no `/Encoding`, no `/ToUnicode`, and no
  readable Type 1/CFF program - a symbolic TrueType font, or a program
  using CFF's predefined Expert encoding - reads entirely as U+FFFD, as
  does a composite/CID font with
  no usable `/ToUnicode`: CID codes without a CMap are unmappable here
  (reading an embedded TrueType program's own `cmap`, and Adobe's public
  ROS CMaps, are not implemented). A *shown* code whose glyph name no list
  resolves - subset-gid (`/g0`) and subset-renamed (`/H9024`) names, and
  the few Private Use Area names with no real Unicode counterpart
  (`radicalex`, the `Asmall` small caps) - reads as U+FFFD unless
  ToUnicode covers it. (LZWDecode streams are decoded now - see "Gap audit 2"
  below.) Image-only scanned pages (present record,
  missing text - OCR is out of scope) round out the same
  disclosed-boundary set. Annotation `/Contents` (not widget, link, or
  pop-up annotations) and AcroForm field values are surfaced
  best-effort; appearance streams, XFA forms, and strings stored as
  direct objects in an encrypted file are not. Encryption is decrypted with an empty user password
  across every Standard Security Handler revision the PDF spec defines -
  classic `/V` 1/2/4 (RC4 and AES-128) and `/V` 5 (AES-256, `/R` 5's
  deprecated single-round SHA-256 KDF and `/R` 6's own "hardened hash")
  alike; only a genuine non-empty user password refuses cleanly, rather
  than guess at it. A Form XObject's
  own nested content (a `/Do`-invoked form) is recursed into for its own
  text-showing operators; an Image XObject, or an XObject that can't
  even be resolved (an unsupported codec, a bad predictor - which of the
  two it was can't be known), is silently skipped rather than costing the
  rest of the page. A Form whose own content fails to parse is skipped
  too, but *disclosed*: the `text` column's notes count skipped Forms and
  name the first one, its page, and the root cause. A
  content stream's FlateDecode payload that's genuinely truncated
  mid-DEFLATE-block (a real, common corpus shape - an interrupted
  download or write) is no longer an automatic refusal: every complete
  text-showing operation before the cut is salvaged and kept, with only
  the one incomplete trailing operation dropped - see this section's own
  `flate_decode`/`content_spans` writeup above for the fix. A file with
  *nothing* recoverable before the cut (the truncation lands before even
  the first symbol decodes) still refuses cleanly, the same as before.
  Word and line breaks come from glyph positions; vertical text reads
  down its columns and right-to-left lines read in logical order, except
  that a visual-order producer's right-to-left line ending in Latin text
  is indistinguishable from a left-to-right line ending in Hebrew, and
  reads as the latter; mirrored brackets aren't swapped and per-glyph
  `/W2` vertical metrics aren't read. Marked-content `/ActualText` stands in for
  the glyphs it covers unless it holds U+FFFD; ActualText over a
  sequence that draws no glyph (an image) is dropped, and named property
  lists in an encrypted file are skipped. See the Dependency footprint
  section's own PDF entry for the full verification trail.
- **A dotted-quad value valid as IPv4 is always reported as IPv4**, even if
  it's semantically something else - a version string like `"1.2.3.4"` is
  indistinguishable from an address at the string level, and there's no
  column-name-based guessing here (see the design philosophy above) to
  break the tie. Same story, smaller stakes, for `"12:30"` legitimately
  being a ratio/score rather than a time.
- **`is_email`/`is_url` are intentionally not standards-complete.** They
  catch the overwhelmingly common shapes (one `@` and a dotted alphabetic
  TLD; an `http(s)://`/`ftp://` prefix with a non-empty rest) and reject
  anything with a real ambiguity, rather than implementing RFC 5322 or a
  full URL grammar by hand - a false negative just falls back to `String`
  (still correct, only less specific), which is the safer failure mode.
- **Category-detection threshold is fixed**, not configurable: ≤50 unique
  values *and* a uniqueness ratio under 5% of total rows. Works fine at
  hundreds-plus rows; on very small files it under-triggers (nothing to do
  about that mathematically — 3 unique values in a 5-row file is 60%
  cardinality no matter how you slice it). The one exception is a
  genuinely constant column (exactly 1 unique value) — that's flagged
  unconditionally regardless of row count, since "constant" doesn't need a
  ratio to be true no matter how few rows there are.
- **`missing_pct` is rounded to 1 decimal place** at construction time
  (`round1`), in both Markdown and JSON. This is a display choice, not a
  precision bug — full float precision was never meaningful here.
- **Date/time-format detection is a fixed candidate list** (`DATE_FORMATS`,
  `TIME_FORMATS`), not a fuzzy parser. Deliberate: a fuzzy parser can
  silently misparse a numeric ID as a date; a fixed list either matches
  every value in a column or reports nothing, which is a safer failure
  mode. Extend the list if a reasonable format is missing one - but if the
  new entry is a `%Y`-anchored format that also has a real-world 2-digit-
  year convention (like `%m/%d/%Y`'s `%m/%d/%y`), add the `%y` form
  *immediately before* it, not anywhere else in the list. `%Y` accepts
  variable-width numeric input while parsing (confirmed directly against
  chrono, not assumed) and will silently misparse a 2-digit year as a
  literal single/double/triple-digit year rather than rejecting it, so
  ordering is the only thing standing between a 2-digit year value and a
  wrong, misleading answer - see the design philosophy section above for
  the worked example.
- **Content-based format sniffing doesn't cover TOML, YAML, or INI** - see
  "Content-based format auto-detection" above for why that is deliberate:
  the same irreducible-ambiguity tradeoff as IPv4-vs-version-string.
  Delimited tables are recognized by content (see "Gap audit 3"). (Compression, by contrast, is sniffed by magic
  bytes for extensionless input - see the wrappers section.) Zip and
  brotli are the two wrappers with no usable magic, so they need their
  extension.
- **Preamble-row auto-detection (`detect_preamble_rows`) is capped at
  `MAX_PREAMBLE_SCAN` (5) leading rows for both of its signals**, and only
  ever fires on the two specific structural patterns described in the
  design philosophy section above: a padded, mostly-empty banner row (a
  leading run of at-most-one-field-populated rows immediately followed by
  a fully-populated row), or a metadata/row-count line ahead of a *stable*
  multi-row data body (requiring at least 3 corroborating body rows that
  all agree on one field count). A banner that spans more than 5 rows, a
  header that legitimately has an empty/unlabeled column right after the
  banner, or a metadata line ahead of a body with fewer than 3 rows or
  that isn't internally consistent all fall back to `skip_rows = 0` - the
  same old behavior, disclosed nowhere further since nothing auto-fired -
  rather than a wrong guess. `--skip-rows N` is the explicit,
  always-correct escape hatch for any of these.
