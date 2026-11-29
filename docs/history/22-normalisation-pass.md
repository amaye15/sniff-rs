## Normalisation pass: encodings, wrappers, child tables, labels

An audit of the whole CLI against a sweep of every committed fixture in
every output mode (`md`, `json`, `json-schema`, `sql` inline and staging)
found seven places where one part of the tool did not line up with the
others. Each is fixed here; the Output formats and Lakehouse sections
above describe their own histories and, where they say "a disclosed
error" for something below, this section supersedes them.

### Text encodings and byte-order marks

Every text reader wants plain, BOM-less UTF-8, and they used to disagree
about a byte-order mark: CSV, TSV, TOML and JSON5 skipped a UTF-8 BOM,
YAML kept U+FEFF inside its first key, and JSON, JSONL, XML, INI and vCard
refused the file. There is now one policy, applied once in front of every
reader the way `decompress_if_needed` handles compression.

`try_detect_and_normalize` (`detect_and_normalize` for a caller where
"unrecognized" is just an error) runs between decompression and the
reader in every entry point - a single file, a directory walk,
`--combine`, `diff`, `graph` and stdin. A text format (`is_text_format`;
a property list is excluded because its binary variant must never be
transcoded) whose file starts with a UTF-8/UTF-16/UTF-32 byte-order mark,
or that is named by `--encoding`, is streamed through `normalize_text_bytes`
into a temporary UTF-8 copy in 64 KiB chunks, and every reader - including
inline SQL's own second pass - opens that copy instead. A file that is
already plain UTF-8 is never copied, and neither is one carrying only a
UTF-8 BOM for a reader that already skips it (`reader_skips_utf8_bom`).

`--encoding <name>` takes utf-8, utf-16/-le/-be, utf-32/-le/-be, or any
single-byte code page `codepage_support` has a table for (windows-125x,
cp437/cp866/..., ISO-8859-x, koi8-r/u, macintosh; `latin1`, `iso-8859-1`
and `ascii` mean windows-1252, per the WHATWG standard, like the MBOX and
Stata readers already did). The 50 tables were already there for dBase and
SAS7BDAT; the module is simply no longer feature-gated. The East Asian
encodings (Shift_JIS, EUC-JP, ISO-2022-JP, EUC-KR, GBK/GB18030, Big5) came
later, behind `--features cjk` - see "Gap audit 2" below. A name that isn't
recognized says so and lists what is. UTF-16/32 are transcoded with `char::decode_utf16` (a
lone surrogate becomes U+FFFD, a trailing high surrogate is held back
until its partner arrives in the next chunk); a file cut in the middle of
a code unit is an error. A byte-order mark that contradicts `--encoding`
is refused rather than resolved by guessing; `--encoding utf-16` with no
BOM is refused too (it can't tell the byte order). `--encoding` on a
binary format is an error naming the format it was read as.

A text reader's own "contains invalid UTF-8" failure used to be a hard
error with a hint; it is now retried as windows-1252 (see "Gap audit 5"),
and only a failure the retry can't fix keeps the hint - `if the file isn't
UTF-8, pass --encoding <name> (for example windows-1252, latin1,
utf-16le)` - through `with_encoding_hint`. A BOM also
comes before content sniffing: an extensionless UTF-16 JSON file is
transcoded first and then sniffed.

Verified by `text_encoding_tests` (UTF-16/32 transcoding is independent of
read boundaries, swept over every chunk size 1-9 and both byte orders,
including surrogate pairs), fourteen fixtures (`edge_encoding_*`,
`edge_bom_*`) and integration tests through a single file, stdin, inline
SQL, and a directory walk.

### Compression and archive wrappers

`decompress_if_needed` peels any number of wrappers (`MAX_CONTAINER_LAYERS`
= 8) until what is left is a data file, so `data.tar.gz`, a zip inside a
gzip, and an extensionless `tar.gz` all resolve the same way a plain file
does. The wrapper is named by the last extension of the (already
unwrapped) name, or - only when that name has no data-format extension -
by the file's own leading bytes.

| Wrapper | Extensions | Sniffed by | Notes |
|---|---|---|---|
| gzip | `.gz`, `.gzip`, `.tgz` | `1F 8B 08` | streamed; `.tgz` is gzip around a tar |
| zstd | `.zst`, `.zstd` | `28 B5 2F FD` | `--features zstd` |
| bzip2 | `.bz2`, `.tbz2`, `.tbz` | `BZh1-9` + a block/end magic | hand-rolled; every block CRC and the stream CRC verified; multi-stream; the obsolete randomised mode is refused |
| xz | `.xz`, `.txz` | `FD 37 7A 58 5A 00` | hand-rolled LZMA2; container CRC-32/CRC-64 checks verified, a SHA-256 check skipped; blocks, streams and padding; a filter other than LZMA2 refused |
| zip | `.zip` | not sniffed (an `.xlsx` shares the magic) | exactly one file inside |
| tar | `.tar` | `ustar` at 257 + a valid header checksum | ustar, pax (`x`/`g`), GNU long names; exactly one regular file |
| brotli | `.br` | no magic | `--features parquet` (where the decoder lives); the whole file is held in memory |
| LZ4 | `.lz4` | `04 22 4D 18` | `--features parquet` or `orc`; frame format, linked blocks, concatenated and skippable frames; held in memory |

An empty archive is refused. An archive holding several files is a
dataset: a single-file run extracts it and profiles it like `--combine`
on a directory (see "Gap audit 2" below), while a directory walk,
`--combine` and `graph` skip it like any unrecognized file
(`decompress_for_walk`).
macOS litter (`__MACOSX/`, `._name`, `.DS_Store`, `Thumbs.db`) doesn't
count as a file. The archive member's name becomes the logical name, so
the table is named for it (`people`, not `data.tar`). Not wrapped, by
choice: snappy (no standard extension or framing convention).

The bzip2 and xz decoders were checked byte for byte against CPython's
`bz2`/`lzma` and the `xz` command: 12 bzip2 inputs (empty, one byte, every
run length, incompressible, 2.5 MB of zeros, multi-block at level 1,
concatenated streams) and 82 xz inputs (every preset 0-9, all four check
types, `lc/lp/pb` combinations, a 4 KiB dictionary that forces the window
to slide, incompressible data that uses uncompressed LZMA2 chunks, multiple
blocks via `xz --block-size`, stream padding). 7,500 (bzip2) and 9,600 (xz)
randomly bit-flipped or truncated inputs, run in a debug build with
overflow checks, produced no panic. `--list-formats` (and its JSON) now
carries a `containers` list with each wrapper's extensions, feature and
whether it is compiled in.

### Arrow IPC streams

`.arrows` (the Streaming format: no `ARROW1` magic, no footer) was a
test-only decoder. `read_arrow_ipc_stream_batches` now walks the messages
straight off the file - the schema first, dictionary batches folded in as
they arrive, a record batch decoded column-major and dropped, a
zero-length message or end of file ending the stream - so memory is one
batch. Profiling (`profile_arrow_ipc_stream`), inline SQL and `--nrows`
all use it; `profile_arrow_ipc_file` and the SQL row source check the
first four bytes (`0xFFFFFFFF` means a stream) rather than adding an
`InputFormat` variant. Content sniffing recognizes a stream by the
continuation marker, a metadata length that is a multiple of eight, and a
FlatBuffers root offset inside that metadata.

### One-to-many data becomes child tables

`--sql-mode inline` used to refuse any file with an array of objects, a
Parquet/ORC/Arrow map, a notebook's `outputs`, a value that mixes scalars
and objects, a repeated INI key, a `WITHOUT ROWID` table, or a 3-D array -
35 of 536 fixtures - and `--load-into` with it. It now writes all of them.

An array of objects (`ideal_type == "Vec<struct>"` - anything that
profiles as `events[]`, including a map's `{key, value}` entries and a
list of structs) becomes a child table, one row per element
(`json_sql_table_plan`). The columns beneath the array (by dotted path,
the nearest enclosing array winning) move to the child with names
relative to the element, so `events.items.sku` is the `sku` column of a
grandchild table inside `events`. The tables are written by separate
passes over the source (`JsonPass`, carried by `InlineRowSink::json_pass`
and applied in `json_emit_row_for_sql`, so none of the twenty-odd row
sources needed a change), which keeps memory at one record however many
tables there are.

Rows are keyed by ordinal, never by anything in the data: `_row_id` (the
1-based position in the table's own rows, written only when the table has
children, and its primary key), `_parent_row_id`, and `_index` (the
element's 1-based position among its array's objects). A foreign key
names the parent explicitly (`CONSTRAINT "<table>_fk"`) because MySQL
names an anonymous one `<table>_ibfk_N` and refuses it past 64 characters,
which a long child-table name makes easy (found by the MySQL sweep). Child
tables are named `<table>__<path with . as _>`, fitted and de-duplicated
like every other identifier. `--nrows` bounds the records read, not the
child rows, in every pass. A file with no array of objects produces
exactly the script it always did.

A value that is sometimes a scalar and sometimes an object keeps a text
column (the scalar, or the object as JSON) and its object fields stay
columns, forced nullable since they are NULL wherever the value was a
scalar; an array mixing the two keeps a JSON-text column holding the
whole array and gets a child table for its objects. The default inline
mode no longer falls back to staging for any of these, and
`json_inline_blocking_column` is gone.

A repeated INI key in SQL is one JSON-array text cell, the convention
vCard, iCalendar and MBOX already used; it used to bail.

Checked against real engines with the `--load-into` sweep: PostgreSQL 17
loads all 451 fixtures that generate inline SQL (377 before), MySQL 8 all
but the two non-finite-float fixtures (449 of 451), and joins across the
foreign keys return the right rows in PostgreSQL and SQLite.

### SQLite `WITHOUT ROWID`

A `WITHOUT ROWID` table is stored as an index b-tree keyed by its primary
key, and used to profile as a disclosed placeholder and refuse SQL.
`collect_index_entries` walks it in key order (an index b-tree's interior
cells hold real entries, so the walk is in-order, not leaf-only) with the
index payload limit `((U - 12) * 64 / 255) - 23` in place of a table
leaf's `U - 35` (`assemble_payload` is the shared overflow logic). Each
entry's record leads with the primary-key columns in key order and then
the rest in declared order, so `ParsedTable::record_position` maps each
declared column back; `table_row_values` does that for both table kinds.
Verified against `sqlite3` on a composite `PRIMARY KEY (c DESC, a)`, a
1,200-row table (several index levels, one 5,000-byte value that spills
into overflow pages), a quoted table and column name, and `--nrows`.

### Arrays of three or more axes

`npy_support` refused a plain `.npy` (or `.npz` entry) of 3+ dimensions.
Each slice along the first axis is now one row: `index` and `value`, the
slice's values as a pooled array (`Vec<f64>`, `Vec<i64>`, ...) flattened in
row-major order - a JSON-bridge format, so SQL writes the values as array
text. The `value` column's description carries the shape (`NumPy array of
shape (60000, 28, 28): one row per index along the first axis...`), which
also rides into json-schema and the SQL column comment. Row-major data
streams a slice at a time; column-major data is read whole (the same
exception 2D Fortran order already has) and gathered by stride. A
structured dtype with several axes is unchanged.

### Labels in every output

A Stata/SAS/SPSS variable label (`description`) and value labels
(`notes`) used to stop at `md` and `json`. `column_label_text` joins them
(`Respondent sex (value labels: 1 = male; 2 = female)`), and that text is
the JSON-Schema `description` keyword, a `--` comment after each column
in `CREATE TABLE` (the one form every target accepts - `COMMENT ON COLUMN`
is PostgreSQL/DuckDB-only, MySQL's `COMMENT` is its own syntax, SQLite has
neither), and - in `diff` - part of what is compared: a `labels changed`
entry (always safe, since a label never changes what's stored, but a
recoded value-label set is exactly the drift worth seeing) also folded
into the table fingerprint.

### Lakehouse tables inside a directory

A Delta or Iceberg table found while walking a directory was profiled as a
pile of Parquet data files and log JSON. `collect_files_sorted` now treats
such a directory (`lakehouse_dir_format`) as one entry and never descends
into it; `detect_format` resolves it, `decompress_if_needed` passes it
through, and `dispatch_reader` profiles it (`profile_lakehouse_table`,
with the usual "rebuild with --features delta/iceberg" error when that
feature is off) and names the table for the directory. Directory mode,
`--combine` (including `--load-into` and SQL), and `graph` all get one
table or node per lakehouse table.

### Documentation drift

`--help` and CLAUDE.md disagreed about `explain`/`path` argument order
(the code and `--help` are right: `explain <INPUT> <COLUMN>`, `path
<INPUT> <FROM_TABLE> <TO_TABLE>`) and about whether piped compressed input
is unwrapped (it is). Both are corrected, `--encoding` and the wrappers
are in `--help` and `--list-formats`, and the format tables here match
the code.
