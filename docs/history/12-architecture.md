## Architecture

Two shared building blocks carry almost the entire tool:

**`ColumnInput` → `profile_column`** — for formats that are naturally flat
(CSV, TSV, Excel, fixed-width text) or already fully typed with no nesting
concept (Parquet's scalar columns). A reader collects each column's
non-null raw string values plus a `current_type` label, and `profile_column`
runs the shared heuristic engine (`suggest_ideal_type`) over the raw
strings to produce a `ColumnProfile`. NumPy also lands here, but is the one
reader that decodes a binary layout entirely by hand (`npy_support` - see
the Dependency footprint section for why, and for the npyz-crate history):
an arbitrary user's `.npy` file has a dtype only known at runtime, not at
compile time, so `npy_scalar_to_string`/`npy_value_to_string` interpret
each field's raw bytes directly from its own hand-parsed `TypeStr`
(`TypeChar` + byte width + endianness) - int/uint/float by width, fixed-
width byte/unicode strings trimmed of right-zero-padding, and anything not
representable as a simple value (a sub-array field, `f16`/`f128`, the
pickled `object` dtype) falling back to a hex dump rather than fabricating
a value or failing the whole file. A structured (record) dtype gives one
`ColumnInput` per named field - the genuinely tabular case; a plain dtype
has no field names at all (numpy doesn't carry them), so it's treated like
a headerless CSV: 1D is a single `value` column, 2D gets positional
`col_0..col_N` columns (row-major/`C` or column-major/`Fortran` order both
handled), and anything higher-dimensional is a clear error rather than a
guessed flattening.

dBase is a more conventional flat reader (`columns_from_dbase`, via
`dbase_support` - a hand-rolled reader now, see the Dependency footprint
section), but with one thing worth calling out: column order comes from
the file's own field descriptor table (in file order) rather than a
HashMap's iteration order, which isn't guaranteed stable. Soft-deleted
records (dBase's own "marked for deletion" flag) are skipped before this
project's own heuristics ever see them - that's the format's own
convention, not something this tool is choosing to hide. Its `Numeric`
field type doesn't distinguish int from float at the storage level, so
`current_type` reports the same `f64` for every numeric field regardless -
exactly the kind of gap `ideal_type`'s independent re-derivation from the
actual values exists to surface, the same way CSV's leading-zero check
does for a different reason.

Stata (`columns_from_stata`, via `stata_support` - a hand-rolled reader
now, see the Dependency footprint section) is architecturally the same
shape again, with its own version of the same lesson: a DTA file marks
each individual value present-or-missing explicitly (`.` through `.z`),
so a `Missing` value is simply omitted
from `raw_values` - the same treatment every other reader here already
gives an absent value - while a genuinely present value keeps going
through the normal `current_type`/`ideal_type` split (a Stata `double`
column pandas wrote to hold one `NaN` alongside otherwise-integer data is
exactly this tool's "missing values never fake a type change" principle
in someone else's file format). A `strL` long-string cell holds a
`(v, o)` reference into the `<strls>` section that follows the data; the
reader locates that section through the XML `<map>` (its eleventh
offset), reads every `GSO` record into a table first, then resolves each
reference (`(0, 0)` is an empty strL, so missing). Release 117 stores the
reference as two u32s; 118 and 119 split 8 bytes into a 2- or 3-byte `v`
and the rest `o`, little-endian - the split pandas uses; a big-endian
118/119 strL is refused, since nothing available writes one to verify
against. Verified with pandas-written files at all three releases
(`edge_stata_strl_{117,118,119}.dta`: a short strL, a 3,000-byte one, an
empty one, and a non-ASCII one), matching pandas' own read back - including
the release-117 file, where pandas writes UTF-8 bytes that both readers
decode as Windows-1252.
Variable and value labels - Stata's own human-authored variable
descriptions and coded-value names (`1`/`2`/`3` meaning
`"male"`/`"female"`/`"other"`) - are surfaced (see "Variable and value
labels" below): the variable label becomes the column's `description`
and the value labels a `value labels: ...` note.

SAS7BDAT (`columns_from_sas7bdat`, via `sas7bdat_support` - a hand-rolled
reader now, see the Dependency footprint section) follows the same shape,
but its `current_type` comes straight from the file's own column-format
metadata (a numeric type code plus an optional format name, resolved to
a logical type) rather than being inferred from row values, the same as
`arrow_type_label` does for Parquet/Arrow. That declared type is
genuinely worth cross-checking: SAS stores nearly all numeric data as
8-byte doubles internally regardless of the value's real precision, so
`current_type: "f64"` with `ideal_type` correctly narrowing to `"i64"`
for a whole-number column isn't a bug in either the reader or this tool -
it's the same "declared type is a hint, not the truth" lesson Parquet/
Avro/dBase/Stata all already demonstrate, in one more format's own way of
losing that distinction. SAS also has per-column labels, read from the
column-format subheader's own label reference and surfaced as the
column's `description`.

SPSS (`columns_from_spss`, via `spss_support` - a hand-rolled reader from
the start, see the Dependency footprint section) is architecturally the
same flat `ColumnInput` -> `profile_column` shape again, with its own
version of the same declared-type-vs-real-value gap: a native SPSS date/
time/datetime variable is stored as a plain numeric offset from the
format's own 1582-10-14 epoch, so `current_type` stays `"f64"` (SPSS's
own dictionary never distinguishes "a number" from "a number formatted as
a date" at the storage level) while `ideal_type` correctly narrows to a
real date once the variable's own print format is used to render it as an
ISO string - the same lesson dBase's Numeric-vs-integer gap and SAS7BDAT's
declared-double-vs-real-integer gap already demonstrate, in this format's
own way of losing the distinction. Missing-value handling has two layers,
both genuinely checked rather than just the more obvious one: SYSMIS
(SPSS's own system-missing sentinel, a specific bit pattern) and a
variable's own separately-declared user-missing specification (discrete
values, or a range, e.g. "900-999 means not administered") - both are
treated as absent, the same "missing values never fake a type change"
principle Stata's own `.`-through-`.z` missing markers already get.
Variable labels and value labels are surfaced (see "Variable and value
labels" below).

**A `.zsav` file's own zlib-block compression layer is fully supported**,
closed in a later pass prompted by a direct "what else can be improved"
request rather than a specific `.zsav` file the user needed to read - a
real, if smaller-scope, feature addition on top of this reader's own
already-complete dictionary/case-data understanding, not a from-scratch
format effort. Before implementing anything, the exact on-disk block
layout was fetched and read directly from the `ambers` crate's own source
(`compression/zlib.rs`, via `WebFetch` against its real GitHub
repository) - the same "read the reference implementation's own source,
don't reconstruct from memory" discipline every other hand-roll in this
project already follows, applied here with extra care given how easy a
misremembered binary-format detail is to get subtly, silently wrong
rather than cleanly failing. That reading surfaced one detail worth
double-checking against `flate2`'s own documentation before trusting it:
`ambers` calls `Decompress::new(true)`, and `flate2`'s own `zlib_header`
parameter meaning "yes, parse a real zlib header/trailer" when `true`
(not "raw DEFLATE" - the opposite of what a first, LLM-summarized fetch
of the source claimed) confirmed each `.zsav` block is a genuine zlib
(RFC 1950) stream, not raw DEFLATE - a real distinction, since this
project's own existing `inflate` function only ever decoded raw DEFLATE
before this (built for gzip/zip, which wrap DEFLATE differently).

The verified layout: a 24-byte ZHEADER (three `i64` fields - `zheader_
offset`/`ztrailer_offset`/`ztrailer_length`) sits exactly where case data
would otherwise begin, read sequentially right after `read_dictionary`'s
own type-999 terminator; `ztrailer_offset` names an absolute file
position (typically near, but not necessarily exactly at, EOF) holding a
ZTRAILER - a redundant restatement of the file header's own `bias` (never
consulted, since the already-parsed `bias: f64` the plain bytecode case
already uses is the one this project trusts), a `block_size` (also never
consulted - each block already states its own real size), an `n_blocks`
count, and exactly `n_blocks` 24-byte block descriptors (`compressed_
offset`/`uncompressed_size`/`compressed_size` - `uncompressed_offset` is
parsed for structural fidelity but never consulted either, since blocks
are always read in the file's own declared order). Each block's own zlib
stream, once decompressed, still holds this format's own "bytecode"
(RLE-style) compressed bytes - the identical stream a plain bytecode-
compressed (non-zlib) `.sav` file already has - which is what lets the
new `ZlibBlockReader` feed straight into the existing, completely
unmodified `BytecodeDecompressor` rather than needing a second,
zlib-specific case-data decoder of its own. `zlib_decompress` handles the
zlib-specific framing on top of `inflate` (a 2-byte header with its own
checksum, and a trailing 4-byte big-endian Adler-32 verified against the
decompressed output via a small, hand-rolled `adler32` - the same
"verified independently, no new dependency" treatment CRC32/FxHash/
civil-calendar arithmetic already get elsewhere in this project).
`ZlibBlockReader` is the one place in this project that implements the
standard `std::io::Read` trait on a custom type (every other streaming
abstraction here uses its own custom, `Result`-returning methods
instead) - deliberately, so it can be dropped straight into `Bytecode
Decompressor<R: Read>` unchanged rather than duplicating that type's own
control-byte decode logic a second time; `CaseSource<R>`'s own generic
bound widened from `Read` to `Read + Seek` to accommodate it (locating
the ZTRAILER needs one real, one-time seek - the sole exception to this
reader's own "never look backward" streaming discipline, confined
entirely to that one setup step before any case data is actually read).

Verified two ways: `spss_reader_matches_the_ambers_crate_output_exactly`
(the existing oracle-comparison test, already cross-checking this
project's hand-rolled reader against the real `ambers` crate for every
other `.sav` fixture) now includes the real, already-committed
`edge_spss_zlib_compressed.zsav` fixture too, matching column names/
current_type/missing_pct/sample_values exactly against `ambers`'s own
independent decode - not just "doesn't crash," genuine agreement with a
second, real implementation on the actual decoded values. Separately,
`--output-format sql --load-into sqlite:...` against that same real
`.zsav` file was verified manually against a real, installed SQLite
build (matching this project's own standing `--load-into` precedent):
the resulting table's real rows matched the source file exactly. The two
integration tests that used to assert `.zsav` gives a clean, actionable
*error* were rewritten to assert its new, correct *success* instead.

ORC (`columns_from_orc`, via `orc_support` - a hand-rolled reader from the
start, see the Dependency footprint section) is architecturally different
from every reader above it: rather than `ColumnInput` -> `profile_column`,
it builds one `Vec<Option<String>>` accumulator per top-level column and
fills it stripe by stripe, since a real ORC file's rows are split across
many independent stripes (each with its own compressed byte ranges) rather
than being available as one flat pass over the whole file the way CSV/
Excel/fixed-width text are. Every top-level column that's a plain scalar
type (Boolean/Byte/Short/Int/Long/Float/Double/String/Varchar/Char/Binary/
Decimal/Date/Timestamp/TimestampInstant) is decoded fully. A Struct/List/
Map/Union column started as a disclosed placeholder; a later pass decodes
it (`decode_column_json`) recursively into the shared JSON value shape and
profiles it through `JsonPathAccumulator`, so it flattens into dotted
sub-columns like every other nested format. The child-slot rule is taken
from `orc-rust`'s array decoders: a struct's children hold one slot per
non-null struct row, a list's element (and a map's key and value) one
per entry summed over non-null rows (`LENGTH` stream), a union's variant
`i` one per row tagged `i` (byte-RLE `DATA` stream). A Map becomes a list
of `{"key", "value"}` entries (the Parquet reader's shape - a key needn't
be a string), and a union row is its variant's value, unwrapped. The
column's own `current_type` names the ORC kind (`Struct`, `List`, ...).
Inline SQL routes a nested file through the JSON bridge (a Struct
flattens, a List of scalars is JSON-array text, a Map or list of structs
is the usual disclosed blocking error); a flat file keeps the flat
row-source, byte-identical. Verified against pyarrow's read of
`edge_orc_nested{,_zlib}.orc` (null structs, null fields, null lists and
elements, list of lists, an int-keyed map, a list of structs) and
`edge_orc_union.orc`. A native
ORC date/timestamp column has the identical declared-type-vs-real-value
gap SPSS/dBase/SAS7BDAT already demonstrate in their own formats: stored
as a plain numeric offset (days since the Unix epoch for `DATE`, a
seconds-plus-nanoseconds pair since ORC's own 2015-01-01 epoch for
`TIMESTAMP`), rendered into a real ISO string via this project's existing
`EpochDate`/`EpochDateTime` machinery. Missing values are tracked by a
per-column, optional PRESENT stream (a Boolean-RLE-encoded null bitmap) -
absent entirely when a stripe has no nulls in that column at all, the
same "the common case costs nothing" convention RLE encoding schemes
generally favor.

Common/Combined Log Format also land here (`columns_from_weblog`, via
`weblog_support` - a hand-rolled parser now, see the Dependency footprint
section; each grammar's exact field layout used to be matched with a fixed
`regex`, and still is, mechanically, just without the crate). The
quoted `"METHOD path PROTOCOL"` request is split into its own
`method`/`path`/`protocol` columns rather than kept as one opaque field -
a line whose request doesn't cleanly split into three tokens just gets
missing values there for that row, not a guessed split. `-` is each
format's own documented placeholder for "field not present", so it's
converted to a missing value rather than kept as a literal string. A line
that doesn't match the chosen format's grammar at all (e.g. a Combined
line read as `--format common-log`, which has two extra trailing quoted
fields the Common grammar doesn't expect) is a hard error naming the line
number, not a silent skip or a truncated parse.

Syslog (RFC 3164 and RFC 5424, `columns_from_syslog`, via `syslog_support`)
follows the exact same shape as the web access logs - same hand-rolled-
parser-over-a-fixed-grammar approach, same "hard error naming the line"
behavior for a mismatched line, same `-`-as-nilvalue-so-missing
convention for RFC 5424's optional fields. Its one extra step is decoding
the leading `<PRI>`: `facility = PRI / 8`, `severity = PRI % 8` are the
RFC's own fixed numeric-to-name tables (`SYSLOG_FACILITIES`,
`SYSLOG_SEVERITIES`), not a guess, so both get mapped to their standard
names as separate columns rather than left as one opaque number. RFC
3164's timestamp has no year field at all - a real, well-known limitation
of that specific RFC, not something worth working around - so it's left
as a plain string instead of being forced through `matching_date_format`
(which needs a full date and would only ever fail on it).

**`profile_json_path` / `profile_json_records`** — for anything that can
nest (JSON, Avro, MessagePack, TOML, YAML, CBOR, XML, Parquet's Struct/List/Map columns). This recurses: objects
flatten into dot-notation sub-columns (`metadata.risk_score`), arrays get
unwrapped and pooled (nested arrays flatten transparently), and the result
is *this path's own row followed by every descendant row*, so nesting is
never force-fit into one opaque cell.

Recursion never trades away typing precision: a pooled array of scalars
(`unwrap_arrays`, which walks arbitrarily-nested arrays down to their
non-array, non-null leaves) is run through the exact same `suggest_ideal_type`
engine a top-level scalar column gets, wrapped as `Vec<T>` (a column of UUID
strings resolves to `Vec<UUID>`, not a generic `Vec<String>`), and every
dot-notation sub-column produced by flattening an object - at any nesting
depth - is itself profiled from scratch the same way, so a value three
levels deep (`object -> object -> array of objects -> leaf`) gets exactly
as precise a type as a flat top-level column would. Verified directly via
`profile_json_path_types_a_plain_array_of_scalars_precisely`,
`profile_json_path_types_every_field_of_an_array_of_objects`, and
`profile_json_path_resolves_a_leaf_three_levels_deep` in `lib.rs`'s
`#[cfg(test)]` module, and end-to-end via
`nested_arrays_and_objects_are_recursively_typed_at_every_leaf` in
`tests/integration.rs`. The one deliberate exception: an array that mixes
raw scalars and objects together (`[1, 2, {"x": 1}]`) can't honestly claim
one precise scalar type for the column as a whole - some elements are
structurally objects, not near-misses of the same scalar type - so the
scalar portion falls back to `String`/`Vec<String>` with a note explaining
why, the same "no partial credit" rule `suggest_ideal_type`'s `.all(...)`
checks already enforce everywhere else in this file (e.g. a "mostly UUID"
column isn't a trustworthy UUID column). The object portion of a mixed
array is still recursed into and typed normally regardless -
`profile_json_path_does_not_overclaim_a_precise_type_for_a_scalar_and_object_mix`
locks this exact tradeoff in.

The load-bearing design decision is that **non-native nested formats are
bridged into `serde_json::Value` and handed to the exact same recursive
flattener**, rather than reimplementing recursion per format:

- Avro decodes each record straight to `serde_json::Value`
  (`avro_support::decode_to_json` - a hand-rolled reader now, see the
  Dependency footprint section) and calls `profile_json_records` —
  identical code path to a `.json` file — or, if not every decoded value
  is an object (a real, valid shape: an Avro RPC response file, for
  instance, decodes to a bare scalar), the same top-level-scalar fallback
  the JSON/YAML readers use, profiling the whole set as one `value` column
  instead. Unlike every other bridge in this list, decoding and JSON
  conversion happen in a *single* pass rather than two: since the
  `Schema` is already in hand at every step of decoding (unlike the
  dynamic-value-tree bridges below, which decode first and only then walk
  the result alongside a schema), there's no separate co-recursion step
  needed to resolve a logical type like `decimal` - Avro stores only the
  unscaled two's-complement integer in the value, and the scale that says
  where the decimal point goes comes directly from the schema node already
  being decoded against, converted to a string via hand-rolled schoolbook
  long division (not a bignum library - see that reader's own dependency-
  footprint entry for why plain digit-shifting arithmetic is enough here).
  `timestamp-millis`/`-micros`/`-nanos`, their `local-*` counterparts, and
  `time-millis`/`-micros` all get resolved to real date-time/time-of-day
  strings the same way `date` already was, rather than being left as
  opaque epoch integers - see the design philosophy section for how this
  was found (cloud-platform Avro producers like Kinesis Firehose, Event
  Hubs Capture, and Pub/Sub lean heavily on exactly these logical types).
- MessagePack does the same (`msgpack_value_to_json`), reading a stream of
  concatenated top-level values (records are self-delimiting, so they don't
  need a separator the way JSON Lines needs newlines) - or, if the file
  holds exactly one top-level value and it's an array, that array's
  elements instead, mirroring how the JSON reader treats a single top-level
  `[...]`.
- TOML also bridges to `serde_json::Value` (`toml_value_to_json`), but with
  a twist: a TOML file is one document, not a table of many rows, so
  there's no natural row count to iterate. Rather than invent one, the
  whole document is profiled as a single record
  (`profile_json_records(&[record], ...)`, `total = 1`) - an array-of-tables
  section (`[[servers]]`) still becomes a `Vec<object>` column and flattens
  exactly like any other JSON array of objects would, since that part of
  the pipeline doesn't care how many top-level records it started with.
- YAML (via `serde_norway`, a maintained fork of the archived `serde_yaml`
  with the same API shape) bridges the same way (`yaml_value_to_json`), but
  `columns_from_yaml` picks its record list based on what's actually in the
  file rather than assuming one shape: a single top-level sequence is an
  array of records (JSON's `[...]` mode); a single top-level mapping is one
  record (TOML's whole-document-as-one-row choice); a `---`-separated
  multi-document stream is one record per document (YAML's own equivalent
  of JSON Lines, but self-delimiting rather than newline-delimited). Not
  every document/sequence-element has to be a mapping either - the same
  "no field names, but still a genuine single column" fallback the JSON
  reader uses for a top-level array of scalars applies here too (see the
  design philosophy section below).
- CBOR does exactly what MessagePack does (`cbor_value_to_json`, via the
  `ciborium` crate): a stream of concatenated self-delimiting top-level
  values, or a single top-level array's elements. Same convention, same
  ~15 lines beyond the value-conversion helper.
- BSON is the one nested format with no top-level-scalar/top-level-array
  fallback to consider at all - every BSON value at the wire level is
  either a scalar *inside* a document or a full document, never a bare
  top-level scalar the way a JSON/MessagePack/CBOR file's own reader has
  to account for - so `bson_support::columns_from_bson` is the simplest
  of this family: read one concatenated top-level document at a time
  (`read_one_document`, mirroring MessagePack/CBOR's own one-value-at-
  a-time stream read) straight into `json_support::Value` via
  `decode_document`/`decode_element_value` in a single pass (no
  intermediate BSON-specific value type, the same one-pass-bridge
  precedent Avro's own decimal/logical-type resolution already
  established, since the tag byte already tells the decoder everything
  it needs as it reads). ObjectId and Binary both render as their raw
  bytes' lowercase hex encoding (the same "disclose the real bytes
  rather than guess at structure" fallback this project's NumPy reader
  already uses for an unrepresentable field); UTC datetime reuses the
  same `EpochDateTime` machinery Avro/Parquet's own millisecond
  timestamps already render through; Decimal128 is hand-decoded per
  IEEE 754-2008's binary integer decimal (BID) encoding rather than
  pulled in as a bignum dependency, the same "just enough arithmetic,
  not a general-purpose library" scope Avro's own decimal-to-string
  conversion already keeps (see the Dependency footprint section's own
  writeup of the real bit-layout bug this decoder shipped with and the
  fix that followed, found and corrected via genuine `pymongo` byte-
  level verification rather than research alone); a Timestamp (the
  internal replication/sharding type, not a UTC datetime) is genuinely
  compound, so it renders as a small `{"t", "i"}` object instead of
  being forced into one scalar, the same choice Arrow IPC's own
  Interval type already makes for a comparably compound value.
- Property List (plist) is the other exception to "bridge via a ready-
  made dynamic Value type," for the identical structural reason XML
  is: Apple's own format has two genuinely different on-disk
  encodings - an XML variant (a fixed, small element vocabulary:
  `plist`/`dict`/`key`/`array`/`string`/`integer`/`real`/`true`/
  `false`/`date`/`data`) and a binary variant (`bplist00` magic, an
  object table plus an offset table plus a 32-byte trailer, every
  object marker-byte-tagged) - so `plist_support` hand-rolls both
  parsers independently rather than reusing the `xml` feature's own
  general-purpose XML reader (which would create a cross-feature
  dependency this project avoids elsewhere too, e.g. the OOXML/ODF
  parser inside `xlsx_support` staying separate from the general-
  purpose `xml_support`). Both variants bridge straight to
  `json_support::Value`; `profile_root_value` then picks the record
  shape the exact same way YAML's own dual-mode reader already does -
  a top-level dict is one record, a top-level array is an array of
  records, anything else falls back to the same "no field names, but
  still a genuine single column" `value`-column convention every other
  format in this list already uses for its own top-level-scalar case.
  A binary plist's own date type (an `f64` offset from Apple's
  reference epoch, 2001-01-01 - 978,307,200 seconds after the Unix
  epoch) reuses the same `EpochDateTime` machinery BSON's own UTC
  datetime already renders through, once that one fixed-offset
  subtraction is applied - the same "reuse already-verified civil-
  calendar arithmetic rather than re-derive it a second time" choice
  this project's dBase/Stata readers already made for their own
  Julian-day-based dates. An XML plist's `<data>` element is base64-
  decoded (RFC 4648 §4 - a real, independent hand-roll from the
  already-existing `base64url_decode`, since JWT's own alphabet is a
  genuinely different table) and then hex-encoded for display, the
  same "disclose the real bytes" treatment BSON's own Binary/ObjectId
  fields already get.
- JSON5/JSONC is the one format in this list whose bridge target is this
  project's own core `json_support::Value` type, not a second, format-
  specific one - but it's deliberately still a second, fully independent
  *parser* (`json5_support`) rather than a relaxed mode bolted onto the
  core `json_support::Parser` that seven other readers already recurse
  through. That parser is this project's single most heavily tested,
  adversarially-fuzzed function (see the design philosophy section
  below); loosening its grammar in place to accept comments/trailing
  commas/unquoted keys would risk every one of its other callers
  silently accepting input they were never meant to, for a relaxation
  only this one format ever asked for. `json5_support` started scoped to
  four relaxations - comments, trailing commas, unquoted keys, and
  single-quoted strings - and a later pass completed the JSON5 1.0.0
  grammar: signed/hex/leading-dot/trailing-dot numbers, `Infinity`/`NaN`
  (kept as their literal text, the YAML `.inf` fallback, since a JSON
  number can't hold them; a hex literal past `u64` errors rather than
  rounding), `\x`/`\v`/`\0`/surrogate-pair `\u` escapes, any other
  escaped character standing for itself, line continuations over
  LF/CR/CRLF/LS/PS, ECMAScript identifier keys (Unicode letters and
  `\uXXXX` escapes), and Unicode whitespace. Leading zeros (`01`) and
  `\1`-`\9` escapes are rejected, as the spec says.
  `edge_json5_full_grammar.json5` is cross-checked against the `json5`
  crate (which itself can't parse a negative hex literal, so that case
  is a unit test instead).
  `.jsonc` shares this exact same relaxed grammar rather than a second,
  narrower parser of its own - VS Code's own "JSON with comments"
  definition (comments and trailing commas, but not unquoted keys or
  single-quoted strings) is already a strict subset of what this reader
  accepts, so there's nothing a real `.jsonc` file could need that this
  grammar doesn't already cover. A JSON5/JSONC file is always a single
  document (there's no JSON-Lines-style concatenated-records convention
  for either), so `columns_from_json5` parses the whole file once and
  applies the identical dual-mode ending plain JSON's own reader uses -
  a top-level array becomes array-of-records (or a `value` column, if
  not every element is an object), a top-level object is one record.
- HAR (HTTP Archive) needs no bridge type or new parser at all - it's
  standard JSON with a fixed, spec-defined top-level shape
  (`{"log": {"version", "creator", "entries": [...]}}`, HAR 1.2 §2.1),
  so `har_support::columns_from_har` reuses the always-on core
  `json_support` parser directly (never `json5_support`'s relaxed
  sibling - a real HAR file is never anything but standard JSON) and
  just extracts `log.entries` - the format's own natural records array -
  moving it out of the parsed document rather than cloning it, since
  nothing else needs the rest of the document once that one field is
  found. Each entry's own nested `request`/`response`/`timings` objects
  flatten into dot-notation sub-columns exactly like any other nested
  JSON object would, through the identical `profile_json_records` path
  every other array-of-objects JSON-shaped format already uses. A
  top-level document with no `log.entries` array is a clear, disclosed
  error naming exactly what's missing, not a guess at some other shape.
- GeoJSON is HAR's own sibling in shape - standard JSON with a fixed,
  spec-defined top-level shape (RFC 7946), so `geojson_support` needs no
  new parser either, only format-specific plumbing built on the always-on
  core `json_support` parser. The one real piece of work is rendering
  each Feature's own `geometry` as WKT text (`geometry_to_wkt`, built
  directly off the raw parsed JSON shape rather than a second, GeoJSON-
  specific value type) - Point/LineString/Polygon/MultiPoint/
  MultiLineString/MultiPolygon all map onto their own WKT keyword
  directly, and GeoJSON's own `[longitude, latitude]` coordinate order is
  already WKT's own `(x y)` order, so no reordering is ever needed.
  Rendering geometry as text this way is what lets this project's own
  existing coordinate/WKT heuristics (see the design philosophy section
  below) recognize a geometry column as `WKT Geometry` automatically,
  with zero GeoJSON-specific type-detection code needed at all - the
  same "bridge into the existing engine, don't reimplement it" principle
  behind every other nested-format reader in this list.
  `GeometryCollection` is rendered too (recursing depth-guarded, `MAX_
  GEOMETRY_DEPTH`), even though this project's own `is_wkt_geometry`
  deliberately never recognizes it as WKT (its body legitimately nests
  other geometry keywords, not just coordinate characters - see that
  check's own entry in the design philosophy section) - the rendered
  text is still correct, it just falls back to a plain `String`
  ideal_type, the same disclosed boundary that heuristic already
  documents for hand-authored WKT text. `FeatureCollection.features` is
  the natural records array (each Feature's own `properties` become its
  columns, `geometry`/`id` are added alongside them); a bare `Feature` or
  a bare `Geometry` at the top level (both legal per RFC 7946 §3) profile
  as a single record/single `geometry` column respectively, the same
  three-way dispatch HAR's own reader doesn't need only because HAR has
  just the one legal top-level shape.
- vCard and iCalendar share one low-level grammar module
  (`vobject_support`, gated on *either* feature needing it) rather than
  being duplicated - RFC 5545 (iCalendar) §3.1 states the same folded
  "content line" syntax RFC 6350 (vCard) §3.2 already defines, almost
  verbatim, since iCalendar's own format is explicitly derived from
  vCard's. This is the "zero divergence, so share" case, not the "real
  divergence, so duplicate" case the two independently-scoped XML
  parsers already are elsewhere in this list (see that pair's own
  Dependency footprint writeup for the distinction) - `unfold_lines`/
  `parse_property_line`/`unescape_value`/`insert_pooling` behave
  identically for both formats, with nothing that needs to diverge.
  `vcard_support` itself is almost all plumbing on top of that shared
  module: one record per `BEGIN:VCARD`/`END:VCARD` block, a repeated
  property (multiple `EMAIL`/`TEL` lines) pooling into an array the same
  way this project's own INI reader already pools a repeated key.
  `ical_support` needs one more real piece - a stack tracking which
  component is currently open, so a property only ever attaches to the
  innermost `VEVENT`/`VTODO` frame if that's genuinely what's open right
  now, and never to an enclosing event when the actual current frame is
  a nested `VALARM` (or any other component this reader doesn't turn
  into its own records) - the same "isolate what's out of scope, don't
  let it corrupt what is" treatment this project already gives an
  unsupported nested Parquet column or a `.npz` array that can't be
  read. Individual property *parameters* (`;TYPE=work`, `;TZID=...`) are
  parsed only far enough to be skipped correctly - never surfaced as
  their own columns, a deliberate, disclosed scope boundary rather than
  an oversight.
- MBOX (`mbox_support`) is architecturally the simplest hand-roll in
  this list - a message boundary is found with a byte-level scan (a
  `From ` line at the very start of the file, or immediately after a
  blank line - never merely because some line happens to start with
  those five characters, which is what actually distinguishes a genuine
  boundary from a `From ` line occurring naturally inside a message's
  own body: every correctly-writing mbox tool is required to quote/
  escape a body line like that, which is the entire reason the mboxo/
  mboxrd/mboxcl2 quoting conventions exist), then each message's own
  RFC 822 headers (with header folding, and a repeated header like
  `Received:` pooling into an array the same way vCard/iCalendar's
  shared module already does) become that message's own record. A later
  pass added MIME (the `mime` submodule): header values have RFC 2047
  encoded words decoded; the body is read as bytes (a message may be in
  any charset, which `BufRead::lines` would reject) and decoded by its
  transfer encoding (base64, quoted-printable) and charset (UTF-8,
  ISO-8859-1 read as Windows-1252 per WHATWG, other single-byte charsets
  through `codepage_support`, anything else lossy UTF-8); a multipart
  message's `body` is its first `text/plain` part (else `text/html`),
  found by recursing through nested multiparts and `message/rfc822`
  parts (16 levels), and every attachment's file name (RFC 2231
  `filename*` included) lands in an `attachments` column. A message with
  no `Content-Type` or `Content-Transfer-Encoding` reads exactly as
  before, and every pre-existing MBOX fixture's output is byte-identical.
  `edge_mbox_mime.mbox` was built with Python's `email` package and its
  subjects, bodies, and attachment names match that package's own
  `get_body`/`iter_attachments` read of the same file.
- XML is the one exception to "bridge via a ready-made dynamic Value type" -
  an XML element can carry attributes, text, and child elements all at
  once, which doesn't map onto a single generic enum the way
  toml::Value/serde_norway::Value/rmpv::Value/ciborium::Value do, so
  `xml_element_to_json` builds the bridge by hand from `xmltree`'s DOM tree:
  attributes become `@name` keys, text becomes a `#text` key (or, for a
  leaf element with only text and no attributes, the bare string, so
  `<name>Alice</name>` becomes `"Alice"` rather than `{"#text": "Alice"}`),
  and repeated same-name child elements pool into an array. Record
  detection then mirrors the other formats' own dual-mode choices: if the
  root's children are all the same tag (`<root><item/><item/></root>`),
  each is a record; otherwise the whole document is one record, TOML's and
  an INI section's choice for their own single-document shapes. XML is also
  the one nested format whose crate has no recursion guard of its own -
  `xmltree`'s own tree-building recurses once per nesting level with
  nothing capping it, confirmed to genuinely stack-overflow the compiled
  binary on a 50,000-level-deep adversarial document (a real SIGABRT, not
  a catchable error) before `xml_nesting_too_deep` was added. That function
  runs a conservative pre-parse scan of the raw text - not a full
  tokenizer, just enough state to walk past comments/CDATA/processing
  instructions/DOCTYPE (whose content must never affect the depth count)
  and tell an opening tag from a closing or self-closing one - and refuses
  to hand `xmltree` anything nested past `MAX_XML_DEPTH` (512), the same
  clean-error-instead-of-a-crash contract every other nested format already
  gets from its own parsing crate (serde_json's built-in limit,
  toml_edit's `#![recursion_limit = "256"]`, serde_norway's, rmpv's,
  ciborium's - each verified directly against that crate's own source, not
  assumed, before trusting it as already-safe).
- Parquet/Arrow IPC's Struct/List/Map columns get bridged through Arrow's
  own JSON writer (`arrow::json::writer::ArrayWriter`) into the same
  `serde_json::Map` shape, then call `profile_json_path` directly (a Map
  column becomes a JSON object per row and flattens by key exactly like a
  Struct does). Scalar columns skip this entirely and take the fast
  direct-stringify path (`array_value_to_string`) — the bridge only runs
  for files that actually have nested columns. Dictionary-encoded columns
  (Parquet's compact encoding for low-cardinality values, e.g. strings)
  aren't nested at all — `arrow_type_label` resolves them to their
  underlying value type recursively, so a dictionary-encoded string column
  reports as `String`, not as the encoding wrapping it.
  `arrow_batch_to_json_rows` tries the whole batch through `ArrayWriter` in
  one call first (the fast, common path), but falls back to converting
  each nested column separately if that fails - a real, encountered case
  being a Map column with non-UTF8 keys (`Map<Int32, T>` is legal Parquet/
  Arrow, e.g. a numeric-code lookup table), which the JSON writer refuses
  outright for the whole batch regardless of what every other column looks
  like. A column that still fails even in isolation gets a disclosed
  "nested content could not be converted for typing" note rather than
  silently losing the column or failing the whole file over one
  unsupported column - see the design philosophy section below.

Parquet and Arrow IPC additionally share one function,
`profile_arrow_batches`, since they both decode to the same `RecordBatch`
type — adding Arrow IPC support was a new file-opening call wired into
existing logic, not new logic.

SQLite, Excel, INI, and `.npz` are architecturally different from the rest
(one file, many tables — SQLite's tables, Excel's sheets, INI's sections,
`.npz`'s named arrays), so `run()` normalizes *everything* — single-table
formats and these four alike — into `BTreeMap<String, Vec<ColumnProfile>>`
before rendering, so the Markdown/JSON renderers never know or care how
many tables a source had. `columns_from_xlsx`, `columns_from_ini`, and
`columns_from_npz` all follow the exact shape `columns_from_sqlite` already
established (`Vec<(String, Vec<ColumnProfile>)>`, one entry per table) —
Excel skips empty sheets and INI skips an absent default section the same
way SQLite skips its own internal `sqlite_%` tables, and none of the four
needed any new rendering logic (`.npz` and plain `.npy` share the exact
same per-array reading core, `columns_from_npy_reader` — a `.npz` is just a
zip of named `.npy` streams). INI additionally has no repeating-row concept
within a section (it's a flat set of `key=value` pairs), so each section is
profiled as a single record via `profile_json_records`, the same choice
TOML/YAML make for their own single-document shapes — and a key repeated
within one section (which INI permits) pools into an array value rather
than the second occurrence silently overwriting the first.
