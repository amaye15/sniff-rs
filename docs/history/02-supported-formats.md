## Supported formats

| Format | Extensions | Needs | Notes |
|---|---|---|---|
| CSV / TSV | `.csv`, `.tsv`, `.psv`, `.tab` (and `.txt`/`.dat`/no extension, by content) | *(default)* | the delimiter, quote and escape character are detected from the data (see "Gap audit 3"); `--delimiter` overrides the delimiter; `--skip-rows` skips N leading rows before the header (auto-detected when not given - see below) |
| JSON | `.json` | *(default)* | array-of-objects, a single (optionally pretty-printed) object, or JSON Lines, auto-detected by content; a top-level array/stream of non-object values profiles as one `value` column |
| JSON Lines / NDJSON | `.jsonl`, `.ndjson` | *(default)* | same reader as JSON |
| Parquet | `.parquet`, `.pqt` | `--features parquet` | full schema, recurses into Struct/List/Map |
| Arrow IPC / Feather | `.arrow`, `.feather`, `.arrows` | `--features parquet` | shares Parquet's Arrow infrastructure; `.arrows` is the Streaming format (no footer - read message by message, also recognized by content) |
| Avro | `.avro` | `--features avro` | recurses into records/arrays/unions |
| Excel | `.xlsx`, `.xls`, `.xlsb`, `.ods` | `--features xlsx` | one section per sheet, like SQLite (see below); `.xls` covers BIFF8 (97-2003), BIFF5/7 (5.0/95), and bare BIFF3/BIFF4 worksheets |
| SQLite | `.db`, `.sqlite`, `.sqlite3` | `--features sqlite` | one section per table (see below); `WITHOUT ROWID` tables (index b-tree storage, key-first records) read like any other |
| MessagePack | `.msgpack`, `.mp` | `--features msgpack` | stream of concatenated records, or a single top-level array |
| TOML | `.toml` | `--features toml` | whole document = one row; array-of-tables flattens like a nested JSON array |
| YAML | `.yaml`, `.yml` | `--features yaml` | single mapping = one row, single sequence = array-of-records, `---`-multi-doc = one row per document; a non-mapping document/sequence-of-scalars profiles as one `value` column |
| CBOR | `.cbor` | `--features cbor` | same convention as MessagePack: concatenated records, or a single top-level array |
| INI | `.ini` | `--features ini` | one section per table, like SQLite (see below); a repeated key pools into an array (JSON-array text in SQL) |
| XML | `.xml` | `--features xml` | homogeneous same-tag children of the root = records; otherwise the root = one row; attributes become `@name` columns |
| Fixed-width text | *(none — `--format fixed-width` only)* | *(default)* | needs `--widths 10,5,20`; no delimiter, so boundaries are never guessed |
| Wrappers | any of the above + `.gz`/`.gzip`, `.zst`/`.zstd`, `.bz2`, `.xz`, `.zip`, `.tar`, `.tgz`/`.tar.gz`/`.tbz2`/`.txz`, `.br`, `.lz4` | gzip, bz2, xz, zip, tar: *(default)*; zstd: `--features zstd`; br, lz4: `--features parquet` | peeled off (repeatedly - `data.tar.gz`) into a temporary file before the inner format's own reader runs; an archive must hold exactly one file; `--list-formats` lists them with what each needs - see "Compression and archive wrappers" below |
| NumPy | `.npy` | `--features npy` | structured (record) dtype = one column per field; plain dtype = positional `col_0..col_N` (2D) or one `value` column (1D); 3+ axes = one row per slice of the first axis (`index`, `value`) |
| NumPy archive | `.npz` | `--features npy` | zip of named `.npy` arrays; one table per array, like SQLite (see below) |
| Common Log Format | *(none — `--format common-log` only)* | `--features weblog` | `host ident authuser [ts] "req" status bytes`; request splits into method/path/protocol |
| Combined Log Format | *(none — `--format combined-log` only)* | `--features weblog` | Common Log plus `"referer" "user-agent"` |
| Syslog (RFC 3164) | *(none — `--format syslog` only)* | `--features syslog` | `<PRI>Mmm dd hh:mm:ss host tag[pid]: msg`; PRI decodes to facility/severity names |
| Syslog (RFC 5424) | *(none — `--format syslog5424` only)* | `--features syslog` | structured variant: adds version/app-name/procid/msgid/structured-data |
| dBase | `.dbf` | `--features dbase` | soft-deleted records skipped (dBase's own convention); `current_type` can reveal a Numeric field that's really an integer |
| Stata | `.dta` | `--features stata` | every DTA release (102-119); Stata's own missing markers become missing values, not literal strings |
| SAS7BDAT | `.sas7bdat` | `--features sas7bdat` | `current_type` from the file's own declared type; SAS stores nearly all numerics as doubles, so `ideal_type` often narrows further |
| SAS Transport | `.xpt`, `.xport` | `--features xport` | versions 5 and 8/9; one table per member; numerics are IBM floats and `.`/`.A`-`.Z`/`._` are missing; a format name makes a column a date/datetime/time, as in SAS7BDAT; a v5 member doesn't state its row count, so it ends at the next member header or end of file - see "Gap audit 3" |
| SPSS | `.sav`, `.zsav` | `--features spss` | a native SPSS date/time/datetime variable is stored as a plain numeric offset, so `current_type` stays `f64` while `ideal_type` narrows to a real date once it's rendered; `.zsav` (zlib-block-compressed) is fully supported - see below |
| ORC | `.orc` | `--features orc` | one section per top-level column; Struct/List/Map/Union columns flatten into dotted sub-columns like any nested format (see below); NONE/ZLIB/SNAPPY/ZSTD/LZ4 compression all supported, LZO is a disclosed gap - see below |
| BSON | `.bson` | `--features bson` | stream of concatenated top-level documents (MongoDB's own on-disk/dump convention); always object-at-top-level, so there's no scalar/array top-level fallback the way MessagePack/CBOR need |
| Property List (plist) | `.plist` | `--features plist` | both the XML and binary (`bplist00`) variants; a top-level `<dict>`/binary-plist root dict = one row, a top-level `<array>`/binary-plist root array = array-of-records, same dual-mode convention as YAML/TOML |
| JSON5 / JSONC | `.json5`, `.jsonc` | `--features json5` | a deliberately independent relaxed-JSON parser implementing the full JSON5 1.0.0 grammar; a whole document, same dual-mode convention as plain JSON |
| HAR (HTTP Archive) | `.har` | `--features har` | plain JSON with a fixed top-level shape (HAR 1.2); `log.entries` is the natural records array, each entry's own nested `request`/`response`/`timings` objects flatten like any other nested JSON object |
| GeoJSON | `.geojson` | `--features geojson` | plain JSON with a fixed top-level shape (RFC 7946); a `FeatureCollection`'s `features` array is the natural records array, one `Feature` or a bare `Geometry` profiles as a single record; each feature's own geometry renders as WKT text, which this tool's own coordinate/WKT heuristics then recognize automatically |
| vCard | `.vcf` | `--features vcard` | one record per `BEGIN:VCARD`/`END:VCARD` block (RFC 6350); a repeated property (multiple `EMAIL`/`TEL` lines) pools into an array column, the same convention this tool's INI reader already uses for a repeated key |
| iCalendar | `.ics` | `--features icalendar` | one record per `VEVENT`/`VTODO` component (RFC 5545); every other component type (`VALARM`, `VTIMEZONE`, ...) is structurally recognized but not itself surfaced, so its own properties never leak into an enclosing event/todo's record |
| MBOX | `.mbox`, `.eml`, `.msg` | `--features mbox` (`.msg` also `xlsx`, for the OLE2 reader) | one record per message (RFC 4155); a message boundary is a `From ` envelope line at the very start of the file or immediately after a blank line - never merely because some line happens to start with those five characters; RFC 822 headers become columns, a repeated header (multiple `Received:` lines) pools into an array |
| Jupyter notebooks (.ipynb) | `.ipynb` | `--features ipynb` | standard JSON with a fixed top-level shape (nbformat v4); the top-level `cells` array is the natural records array, one record per object in it; a cell's own `source` line-list pools into a `Vec<String>` column by the existing array convention |
| PDF page text | `.pdf` | `--features pdf` | one record per page (`page_number`, `text`); resolves the trailer/xref (table or stream, `/Prev` chains, bare-trailer files via index rebuild) and decodes each page's content streams through its `/Tf`-selected font (WinAnsi/MacRoman/Differences/ToUnicode), breaking words and lines where the glyphs are drawn and letting marked-content `/ActualText` stand in for the glyphs it covers; comment/note annotation text lands in an `annotations` column, and a filled-in AcroForm becomes a second `<file>_form` table (one record, one column per field) - see the Dependency footprint section |
| Delta Lake | *(directory)* | `--features delta` | the one format detected from directory *structure* (a `_delta_log/` subdirectory with real commit files), not an extension or `--format` at all; resolves the transaction log's own JSON commits to the table's live schema and file set, then profiles every live Parquet data file as one merged table - see "Lakehouse table formats" below |
| Apache Iceberg | *(directory)* | `--features iceberg` | also detected from directory structure (a `metadata/` subdirectory with a real `*.metadata.json` file); resolves the current metadata.json's own snapshot to a manifest-list (Avro) naming manifest files (Avro) naming live Parquet data files, then profiles them the same "one merged table" way - see "Lakehouse table formats" below |
| Weka ARFF | `.arff` (or an `@relation` first line) | *(default)* | `@attribute` names are the header; dense, sparse (`{0 1, 3 b}`) and weighted (`, {0.5}`) rows; `?` is missing and a quoted `'?'` stays data; a value left out of a sparse row is `0` (numeric) or the first label (nominal); relational attributes are refused - see "Gap audit 8" |
| R data | `.rds`, `.rda`, `.RData` (gzip/bzip2/xz-compressed or not; or an `RDX`/`X\n` header) | `--features rdata` | one table per `save()` object (a `saveRDS` file's one object takes the file name); data frames, matrices, 1-D tables, vectors and lists; factors/Date/POSIXct/`integer64` read as what they are, `label`/`labels` attributes become description and value labels; XDR, native and text serializations, versions 2 and 3, ALTREP - see "Gap audit 8" |
| HTML | `.html`, `.htm`, `.xhtml` (or a doctype/`<html>`) | `--features html` | one table per data `<table>` (named for its `<caption>`/`id`, else `table_N`); `colspan`/`rowspan` expanded, `<thead>`/`<th>` header, entities decoded; an outer layout table is skipped; only a file that holds a table is claimed - see "Gap audit 8" |
| Markdown | `.md`, `.markdown` | `--features markdown` | one table per GFM pipe table (named for the heading above it, else `table_N`); `\|` escapes, short rows padded, fenced code skipped; cell text kept as written |
| NetCDF classic | `.nc`, `.cdf`, `.netcdf` (CDF-1/2/5, by the `CDF` magic) | `--features netcdf` | variables grouped by their dimensions into tidy tables, one row per grid cell, a column per dimension (its coordinate variable) and per variable; `_FillValue`/`missing_value`/NaN are missing, `scale_factor`/`add_offset` and CF time units are applied, `long_name` is the description, `flag_values` the value labels; record variables interleaved, `char` arrays are strings - see "Gap audit 9" |
| HDF5 | `.h5`, `.hdf5`, `.hdf`, `.he5`, `.mat`; also NetCDF-4 `.nc` (by the `\x89HDF` signature) | `--features hdf5` | one table per dataset, named for its path (a 1-D dataset is `value`, a 2-D one `col_j`, three or more axes `dim_k` + `value`, a compound its fields); a NetCDF-4 file reads exactly like classic NetCDF through its dimension scales; a MATLAB v7.3 `.mat` is turned the right way round, its char arrays are strings - see "Gap audit 9" |

`--features full` enables all of the above. `--format <name>` overrides
extension-based detection when a file is misnamed or ambiguous — fixed-width
text and all four log formats (web access + syslog) have no extension
convention reliable enough to infer from at all (logs are commonly
`.log`/`.txt`/no extension), so all five are reachable only via `--format`,
never auto-detected. A missing or unrecognized extension on any *other*
format first falls back to content-based sniffing before giving up and
asking for `--format` — see "Content-based format auto-detection" below.

Every optional format has a matching Cargo feature that gates both the
dependency (`dep:x` in `[features]`) and the reader function itself
(`#[cfg(feature = "x")]` with a `#[cfg(not(...))]` stub that gives a clear
"rebuild with --features x" error rather than "unrecognized format"). Adding
a format should follow the same shape — see the cookbook below. Fixed-width
text is the one exception: it needs no new dependency (pure `std` string
slicing), so it's always compiled in, gated by nothing but the required
`--widths` flag.

Compression and archive wrappers (`decompress_if_needed` - gzip, zstd, bzip2,
xz, zip, tar, brotli, lz4; see "Compression and archive wrappers" below for
the full set) aren't formats of their own —
they're a preprocessing step in front of every reader above, not a new
`InputFormat` variant. A `.gz`/`.zst` (or any other wrapper) input gets peeled into a real
temporary file (via the hand-rolled `TempFile` guard - see the Dependency
footprint section below), cleaned up on drop) *before* format detection
ever runs, so every reader keeps opening a plain file path exactly as
before, with zero per-format changes — including formats that need actual
random file access rather than a stream (Parquet, SQLite, Excel).
Detection and default output naming use the compression-stripped logical
name (`data.csv.gz` behaves like `data.csv`); the JSON/Markdown `file`
field still reports the real, original filename for traceability. gzip is
via a hand-rolled DEFLATE/gzip decoder (pure `std`, no dependency at all -
see the Dependency footprint section); zstd is likewise a hand-rolled RFC
8878 decoder (`zstd_support`, pure `std` too) behind `--features zstd` -
the feature flag now gates the module's own code rather than a real
dependency, since the `zstd` crate itself moved to a dev-only
cross-verification role (see the Dependency footprint section).

NumPy (`.npy`/`.npz`) is via a hand-rolled reader (`npy_support`, pure
`std` too) behind `--features npy` - the `npyz` crate it used to depend on
moved to a dev-only cross-verification role (see the Dependency footprint
section).
