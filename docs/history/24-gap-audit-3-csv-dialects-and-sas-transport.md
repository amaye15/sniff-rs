## Gap audit 3: CSV dialects and SAS Transport

A third "no gaps" pass, this time searching outside the codebase for
techniques with a published, checkable answer.

- **CSV dialect detection (`csv_dialect_support`).** The reader used to
  assume a comma (a tab for `.tsv`), a `"` quote and no escape character,
  so a semicolon, pipe or colon file, a `'`-quoted file, or a
  backslash-escaped one needed `--delimiter` or failed. The detector is the
  *data consistency measure* of van den Burg, Nazabal and Sutton,
  "Wrangling Messy CSV Files by Detecting Row and Type Patterns" (2019,
  MIT-licensed reference implementation CleverCSV). For each candidate
  dialect it reduces every row to a pattern (`CDCDC`: cell, delimiter,
  cell...), scores how much the rows agree on a shape - `P = (1/K) Σ
  N_k * max(eps, L_k-1) / L_k` over the K distinct row patterns, N_k rows
  of length L_k - multiplies that by the share of cells that parse as a
  known type (number, date, URL, e-mail, ...), and takes the best product.
  Candidates are delimiter in the characters that occur (plus none) x quote
  in `"`, `'`, none x escape in none, `\`; a normal-form check
  decides the obvious files without scoring, and ties go to the simpler
  dialect. The sample is the first 192 KiB.

  Two additions to the paper's method, found by measuring it rather than
  assumed: a delimiter outside `, ; \t |` has to beat the usual ones by a
  factor of ten (prior 0.1) - a space or a letter can "explain" a text
  table, and the paper's own data shows it - and a file whose most common
  row pattern covers under 90% of its rows reads as a single column, since
  ragged rows are a sign the delimiter is wrong, not that the file has no
  structure. Both were tuned on the paper's 7,266-file development corpus
  and checked once on its held-out 8,000-file test corpus: delimiter
  accuracy 99.6% on the development set and 98.7% on the test set (counting
  only files that are valid UTF-8; the rest need `--encoding`, which is a
  different gap).

  The CSV reader became dialect-aware: `CsvDialect` (delimiter, quote,
  escape; NUL means none) drives `csv_feed_chunk`, which keeps the existing
  ASCII byte-scan fast path unless the dialect needs an escape character or
  a non-ASCII delimiter, where `csv_feed_chunk_generic` takes over (two
  extra states for an escape inside and outside a quoted field). The same
  dialect feeds `--sql-mode inline`'s second pass, so the two passes can't
  disagree, and `--delimiter` still wins. Content detection extends to
  files with no usable extension: after the magic-number sniffing fails,
  `looks_like_delimited_table` reads the first rows and accepts a file only
  when the detected dialect gives at least two columns, at least three rows
  of the same width, and mostly typed or short cells - an essay in a
  `.txt` file doesn't pass. `.psv` and `.tab` are CSV extensions;
  `.txt`/`.dat` and no extension go through content detection.

- **SAS Transport (`xport_support`, `--features xport`).** FDA
  submissions and the NHANES public-use files are published as `.xpt`.
  The format is a stream of 80-byte records: a library header, then per
  member (data set) a descriptor, one 140-byte `NAMESTR` per variable
  (big-endian: type, width, 8-byte name, 40-byte label, format name and
  width) and fixed-width observations, numbers as IBM System/360 hex
  floats. Version 8/9 (`LIBV8`) keeps long names in the `NAMESTR`, adds a
  `LABELV8`/`LABELV9` record for long labels and formats, and states the
  observation count in its `OBSV8` header. The reader is a bounded buffer
  (`Bytes`) that reads one row at a time, so a 147 MB file with 1.5 million
  rows profiles in 3.7 MB of memory in 1.9 s; a v8 file with a stated count
  skips straight over rows `--nrows` doesn't need.

  *Missing values.* A numeric is missing when its first byte is `.`, `_` or
  `A`-`Z` and every other byte is zero (shorter fields count only the bytes
  they have); blank text is missing, as everywhere else in SAS. *IBM
  floats.* sign, 7-bit excess-64 base-16 exponent, 56 fraction bits (a short
  field is the leading bytes of the 8-byte form): `mantissa as f64 *
  2^(4e - 56)`, whose only rounding is the integer-to-double conversion.
  *Dates.* SAS7BDAT and XPORT share `sas_value_support`: the format name
  decides whether a double is a number, date, datetime or time (exact name
  match - `MONTH2` is not a date - with the width digits stripped only from
  a `LABELV9` format *specification* like `MMDDYY10.`), then the 1960 epoch
  is converted. *Members.* Each member is a table named for it; a v5
  member doesn't say how many observations it holds, so its rows end at the
  next member header (detected at 80-byte boundaries, also inside a row's
  span when padding is shorter than a row) or the end of the file, and a
  trailing run of blank rows is padding (a v8 count, when stated, is
  trusted instead and keeps genuinely blank trailing rows). A file cut in
  the middle of a row is refused; one cut exactly at a row boundary can't
  be told from a shorter data set.

  *Verification.* ReadStat is the reference; pyreadstat (which wraps it)
  and pandas were both run on real NHANES files and agree on every
  non-zero number across 380,000 cells. They disagree on zeros: pandas'
  `read_sas` returns 5.4e-79 for a stored zero (its bit-shift conversion
  never special-cases a zero mantissa), ReadStat and the format give 0.0,
  and this reader follows ReadStat (`xport_reads_a_real_nhanes_file_and_
  reads_zero_as_zero` pins it). Every generated and real file was loaded
  through `--output-format sql --load-into sqlite:` and compared cell by
  cell with pyreadstat: DEMO_G (468,288 cells), DRXFCD_G, SSHSV1_A,
  paxraw, and 400 random v5/v8 files (strings of 1-50 bytes including
  non-ASCII, numbers incl. 1e15 and 1e-5, dates, datetimes, all-missing
  columns, 1-250 rows so padding falls on and off row boundaries), plus
  multi-member files assembled from the random files and compared member by
  member - zero mismatches. A bit-flip/truncation fuzz (3,000 runs) found
  no panic. `LABELV9`, which no writer produces, was hand-built from
  ReadStat's reader and read back by pyreadstat; short numerics and tagged
  missing values were hand-built the same way. Details and fixtures:
  `tests/fixtures/xport_PROVENANCE.md`.

  *Disclosed gaps.* Text decodes as UTF-8 when it is valid, else as
  Windows-1252 per cell - the format declares no encoding, and `--encoding`
  (which transcodes a whole text file) can't apply to binary floats. The
  VAX/VMS 136-byte `NAMESTR` layout and `PROC CPORT` files (a different
  format) are refused with a message saying so. Each variable's offset in
  the row is the running sum of widths, as in ReadStat, not the `npos`
  field.

- **Checksum-validated identifiers (`id_checksum_support`).** Fourteen more
  standards whose last character is a check digit, so a column of them is
  typed by evidence rather than shape: ISIN (ISO 6166: a country prefix from
  the ISO/ANNA list, letters expanded to two digits, Luhn), CUSIP
  (every second character doubled, digits of each product summed), SEDOL
  (weights 1,3,1,7,3,9; no vowels), FIGI (CUSIP-style over full alphanumeric
  values, `G` third, reserved prefixes refused), LEI (ISO 17442, mod 97-10),
  ORCID iD / ISNI (ISO 7064 mod 11-2, `X` for ten), ISSN (mod 11), CAS
  Registry Number (weights counting up from the check digit), IMO ship
  number, ISO 6346 container number (letter values skip 11/22/33), US NPI
  (Luhn with the 80840 prefix), ABA routing number (3-7-1), EAN-8 and
  GTIN-14, and the Crossref DOI pattern (shape only - a DOI has no check
  digit, and `10.NNNN/` is distinctive). They are a table
  (`CHECKSUM_IDS`: name, note, check function, `min_values`, SQL type), one
  `id_ok` flag per entry in `IdealTypeAccumulator`, so another standard is
  one function and one row. Most specific first; the first entry every
  value passes names the column, and it sits ahead of the credit-card check
  but behind IBAN/ISBN/EAN-13/IMEI/VIN.

  The false-positive guard is `min_values`. A column takes a type only if
  every value passes, so ordinary numbers pass an `n`-value column with
  probability `10^-n` - negligible for a real column, not for a three-row
  one. Forms with letters or hyphens (`IMO 9074729`, `0378-5955`, an ISIN)
  count from one or two values; digit-only compact forms (IMO, ISSN without
  its hyphen, ABA, NPI, EAN-8, GTIN-14, ORCID without hyphens, CUSIP,
  SEDOL) need five, which makes a coincidence about one in a hundred
  thousand. Forms are canonical (upper case, standard separators): python-
  stdnum's `compact()` also accepts lower case and stray separators, which
  would make a column of ordinary text look like an ID, and its own
  `casrn`/`iso6346` regexes are looser than the standards (a CAS number
  without hyphens, a digit in a container's owner code) - found by the
  first run of the vector test and not copied.

  *Verification.* `tests/fixtures/id_checksum_vectors.tsv` holds 6,100
  `type<TAB>value<TAB>verdict` lines: for each standard, valid values built
  from stdnum's own `calc_check_digit`, single-character tampers of them
  (which stdnum must and does reject), random strings of the right shape and
  wrong lengths, plus published examples (Apple's ISIN `US0378331005`, the
  LEI `HWUPKR0MPOU8FGXBT394`, water's CAS `7732-18-5`, Josiah Carberry's
  ORCID `0000-0002-1825-0097`). The unit test
  `id_checksum_tests::verdicts_match_python_stdnum` requires every verdict
  to match, and a second test feeds hostile input (multi-byte characters
  at every slice point, empty and 200-character strings) to every check.
  `type_detection_identifiers.csv` runs the whole pipeline, with a near-miss
  column per type and the three-value rule. A sweep of every other fixture
  against the previous build changed nothing.

- **Geometry in text, hex and blobs (`geometry_support`).** The old WKT
  check was a character filter that couldn't see a `GEOMETRYCOLLECTION`.
  It is now a grammar: the seven OGC keywords, an optional `Z`/`M`/`ZM`
  marker (spaced `POINT Z (...)` or fused `POINTM(...)`), `EMPTY`, 2-4
  numbers per coordinate (exponents and `.5`/`5.` accepted; `1.5.2` and
  `-6.391-130.541` are not two numbers), `MULTIPOINT` in both its
  `((1 2), (3 4))` and `(1 2, 3 4)` spellings, collections to a depth of
  eight, and PostGIS's `SRID=4326;` prefix. Grammar only: an unclosed ring
  is still WKT. Two new types come from *parsing* binary geometry: **WKB
  Geometry** (hex text of WKB or PostGIS EWKB, optionally `\x`- or
  `0x`-prefixed - the form a Parquet `BYTE_ARRAY`, a GeoParquet
  `geometry` column, a PostGIS `bytea` export or any reader here renders a
  binary column in) and **GeoPackage Geometry** (`GP` header, flags,
  envelope sized by the flags, then WKB). The WKB walker reads both byte
  orders, EWKB's SRID/Z/M flag bits and ISO's 1000/2000/3000 offsets for
  point through geometry collection, and a count that promises more bytes
  than remain is refused before anything is walked, so a value counts only
  if the whole of it is exactly one geometry - random hex essentially
  never is. Curve and surface types are left alone (no reference files).
  A member's dimension flags are its own, because GEOS writes an empty
  member of a 3D collection without the Z flag.

  A SQLite `BLOB` prints as `<blob: N bytes>`, so geometry there can only
  be found in the bytes. The reader decodes each blob's kind while the
  bytes are in hand (it keeps only the length): GeoPackage geometry and WKB
  by parsing, and PNG/JPEG/GIF/WebP by magic number. A column is typed only
  if *every* non-null value is the same kind; any other all-blob column is
  `Binary`. The old behavior called equal-length blobs "a constant column
  (1 unique value)" - the printed text was all the heuristics saw - so
  blob-only columns no longer reach the category check.

  *Verification.* `tests/fixtures/geometry_vectors.tsv` has 8,525 verdicts
  from GEOS (shapely 2.1) and GDAL: for WKT, GEOS writes and re-reads
  geometries in every form (precision, trimmed, `Z`, empty, collections,
  `SRID=`, lower case, padding) and single-edit tampers, where a GEOS
  failure on *geometry validity* (an unclosed ring, which can pre-empt a
  later syntax error) drops the vector and a mangled keyword is left out
  (GEOS reads `MULTIPOINT4(...)` leniently; the standard doesn't); for WKB
  the same geometries in both byte orders, EWKB and ISO, with SRIDs, with
  `\x`/`0x`/upper-case forms, truncated, extended and edited, judged by
  "GEOS reads it and writes back the same bytes" (and refused when GEOS
  reads it but leaves bytes over - the one thing it ignores); for
  GeoPackage, blobs built to the spec over every envelope indicator and
  byte order plus six that GDAL wrote. `geometry_tests::verdicts_match_geos_
  and_gdal` requires every verdict to match. Running it found four real
  things: numbers fused without a separator (`1.5.2`) were read as two
  numbers; GEOS writes `GEOMETRYCOLLECTION Z (POLYGON EMPTY, POINT Z ...)`
  and then can't read it back (so a GEOS failure on its own output proves
  nothing); empty and NaN geometries don't round-trip byte for byte
  (payload bits, the Z flag), so a byte comparison there is skipped; and a
  nested-dimension rule I added to be stricter turned out to reject GEOS's
  own output, so it was removed. Whole-pipeline fixtures:
  `type_detection_geometry.csv`, `edge_geopackage_geometry.gpkg` and
  `edge_geoparquet_geometry.parquet` (both written by GDAL/pyarrow via
  geopandas), and `edge_sqlite_blob_kinds.sqlite` (Pillow images, shapely
  WKB, random bytes).
