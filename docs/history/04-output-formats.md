## Output formats

`--output-format md` (default), `--output-format json`,
`--output-format json-schema`, or `--output-format sql`. Pass `-` as the
output path to write to stdout instead of a file — the status line (`N
tables, M columns -> ...`) always goes to stderr, so stdout stays pure
data for piping (`... | jq .`, `... > out.json`, `... | sqlite3 out.db`).

JSON shape (`json`) — every format renders through the same structure, so a
consumer never needs to special-case SQLite's/Excel's multiple tables vs.
everything else's implicit single one:

```json
{
  "file": "data.csv",
  "format": "csv",
  "tables": {
    "data": [
      {
        "name": "zip_code",
        "current_type": "String",
        "ideal_type": "String",
        "description": "",
        "missing_pct": 0.0,
        "sample_values": ["02134", "90210"],
        "notes": "leading zeros in raw values (likely an ID/code)",
        "row_count": 100,
        "numeric_stats": null,
        "references": [],
        "value_sketch": {"count": 100, "distinct": 97, "hashes": "0004a1f2..."}
      }
    ]
  }
}
```

`references` (declared foreign keys, `[{"table", "column"}]`, only ever
non-empty for SQLite today) and `value_sketch` (a bounded KMV sketch of
the column's distinct values, `null` outside key domains) feed the
relationship graph's `declared` and `discovered` tiers - see "Linking
tiers" in the relationship-graph section.

`row_count` is how many rows/records this column was profiled against (the
same total every `missing_pct` above is already derived from) — added after
every other field, deliberately, so a comparison predating this field fails
loudly on the one new key at the end rather than a reordered diff scattered
through the middle of the object. For a flat reader (CSV, Excel, SQLite, …)
every column in one table carries the same value; for a nested JSON-shaped
table, only the *first* column in a table's array (the top-level path's own
row — see "profile_json_records" below) reflects the table's real record
count, since a descendant path's own `row_count` reflects its own nesting
level's slot count instead, which can legitimately differ (e.g. an array
that pools several elements per parent record). `row_count` is deliberately
`--output-format json` only — `json-schema` has no vocabulary slot for "how
many rows," the same reason that format never carried `sample_values`/
`notes` either.

`description` is empty unless the file itself says what the column is: a
Stata, SAS7BDAT, or SPSS variable label (the author's own words) lands
there, and nothing else ever does - no heuristic guesses what a column
*means*, so for every other format it's left for a human (or an agent
downstream of this one) to fill in. A coded column's value labels
(`1 = male; 2 = female`) go in `notes` as `value labels: ...`, capped at
20 entries with a count of the rest and 60 characters per label.

`numeric_stats` is `null` for every column except one whose `ideal_type`
resolved to exactly `"i64"` or `"f64"`, in which case it's a real
`{"count", "min", "max", "mean", "median", "stddev", "percentiles"}`
object (`percentiles` itself a nested `{"p25", "p75", "p90", "p95",
"p99"}`) — a genuine, incremental, streaming computation (never a second
whole-column buffer), populated by every reader this tool has:
`profile_column` and the `ColumnAccumulatorState`-based incremental
readers (CSV/TSV, fixed-width, dBase, Stata, SAS7BDAT, SPSS, NumPy, ORC,
the whole Excel family, SQLite, the log formats, and Parquet/Arrow IPC's
own flat leaf columns) *and* the recursively-nested JSON-bridge tier
(JSON, YAML, TOML, Avro, MessagePack, CBOR, XML, and friends, including a
pooled array column's own flattened leaf values). `median` and every
`percentiles` entry are streaming *approximations* (the P² algorithm),
exact only for a column with five or fewer numeric values, a converging
approximation otherwise — see "Numeric/statistical column
summaries" further down for the full design, including exactly why an
approximation is the honest tradeoff here rather than an exact value.
`--output-format json` only, the same reasoning `row_count` above already
gives for why `json-schema` doesn't carry it.

JSON-Schema shape (`json-schema`) — a second, more interoperable JSON
rendering for consumers that want `json-schema.org` vocabulary instead of
this tool's own rich shape above. Each table becomes its own
`{"type": "object", "properties": {...}}` schema, keyed by table name under
`tables` the same way; `ideal_type` drives each property's `type`
(`i64`→`integer`, `f64`→`number`, `bool`→`boolean`,
`NaiveDate / DateTime`→`{"type": "string", "format": "date-time"}`,
`UUID`/`Email`/`IPv4`/`IPv6`/`URL`→`{"type": "string", "format": "uuid" /
"email" / "ipv4" / "ipv6" / "uri"}`,
`Vec<T>`→`{"type": "array", "items": ...}`); a column with any missing
values gets a `["type", "null"]` union instead of a bare type, and is left
out of the table's `"required"` list. Deliberately lossy wherever
`ideal_type` itself is lossy or ambiguous — `mixed(...)` current types,
flattened structs, and `enum / category` (only sample values are kept, not
the full domain) all fall back to an unconstrained `{}` schema rather than
guessing:

```json
{
  "$schema": "http://json-schema.org/draft-07/schema#",
  "file": "data.csv",
  "tables": {
    "data": {
      "type": "object",
      "properties": {
        "zip_code": { "type": "string" },
        "age": { "type": ["integer", "null"] }
      },
      "required": ["zip_code"]
    }
  }
}
```

*(Updated later: the "disclosed error" cases this section's history describes - an
array of objects, a mixed scalar/object value, a repeated INI key, a
`WITHOUT ROWID` table, a 3-D array - are all written now, as child tables
or array text; see "Normalisation pass" below. Staging mode is unchanged.)*

SQL script (`sql`) — a fourth rendering, and the only one that's meant to
be *run* rather than read. `--sql-mode` picks between two genuinely
different shapes: `inline` (the default) and `staging` (the original
shape, kept for large files - see below). `staging` mode already works
for every format (it never embeds per-row data, so there's no format-
specific row-source to build); `inline` mode covers the entire flat,
fixed-column, one-row-per-record tier - CSV, TSV, fixed-width text,
Common/Combined Log Format, syslog (RFC 3164/5424), dBase, Stata,
SAS7BDAT, SPSS, ORC, and NumPy (`.npy`) - plus the entire multi-table
tier (SQLite, `.npz`, INI, and the whole Excel family: `.xlsx`/`.xls`/
`.xlsb`/`.ods`) - plus JSON/JSON Lines, YAML, TOML, MessagePack, CBOR,
Avro, XML, BSON, Property List (plist), JSON5/JSONC, HAR, GeoJSON,
vCard, iCalendar, MBOX, Parquet, and Arrow IPC/Feather - literally every
input format this tool reads. There is no longer a format that falls
back to `staging` mode on its own; the fallback and explicit-error logic
described next remains in place only as the correct, defensive behavior
for any future new format this project might add ahead of that format's
own inline-mode row-source (`--sql-mode inline` given *explicitly* on an
unsupported format is a hard error naming the gap rather than a silent
fallback - downgrading what was explicitly asked for would be the wrong
kind of quiet).

Extending inline mode further is explicit, disclosed, staged future
work, following this project's own "one format at a time, fully verified"
precedent (see the Streaming section's own history for how every other
multi-format campaign here has always rolled out) rather than one large
unverified jump to "every format." sniff-rs's ~30 input formats split
into three structurally different shapes for this purpose, and each
needs its own real design, not just repeating the same pattern:

1. **The flat, fixed-column, one-row-per-record tier - done as of
   Phase 8.** CSV/TSV/fixed-width, Common/Combined Log Format, syslog
   (RFC 3164/5424), dBase, Stata, SAS7BDAT, SPSS, ORC, and NumPy all
   share the same `InlineRowSink`/`ColumnAccumulatorState`-based
   `accept` shape, each format contributing its own `open_<format>_for_
   records` extraction plus a `stream_<format>_rows_for_sql` reusing that
   format's own existing decode logic - six genuine binary re-parses for
   declared-type formats, ORC's own columnar-to-row transpose, and each
   format's SQL row-source deliberately matching *that format's own*
   real `nrows`-handling behavior (real-I/O-bounding vs. dBase's
   deliberate decode-always) rather than one convention applied
   uniformly regardless of what the format actually does.
2. **The multi-table tier - done as of Phase 12.** SQLite, `.npz`, INI,
   and the Excel family (`.xlsx`/`.xls`/`.xlsb`/`.ods`) all support
   `--sql-mode inline`. `dispatch_reader` already returns
   `Vec<(String, Vec<ColumnProfile>)>` for these; `render_sql`'s inline
   branch loops over every table (no longer just `tables.iter().next()`),
   each table getting its own `CREATE TABLE`/`INSERT` pair sharing one
   file-level header comment, reusing whichever row-source its own
   format tier ultimately supports (SQLite reused its own existing
   per-row-callback reader directly; `.npz` reused Phase 8's own `.npy`
   row-source per array with zero new decode logic; INI needed its own
   real design - a section's own one-record-per-table shape, with a
   repeated key disclosed as needing `--sql-mode staging` rather than
   guessing at a pooled-array serialization; Excel needed the largest
   new design of the four, given its four independent sub-readers - two
   genuinely different blank-row-reconstruction strategies for ODS's
   real trailing-ambiguity problem versus BIFF's middle-gap-only
   problem, see Phase 12's own writeup below).
3. **The recursively-nested, JSON-bridge tier - JSON, YAML, TOML,
   MessagePack, CBOR, Avro, XML, BSON, plist, JSON5/JSONC, HAR, GeoJSON,
   vCard, iCalendar, MBOX, Parquet, and Arrow IPC/Feather done as of
   Phases 13-28 - the final tier in this campaign, and with Phases 27-28
   the true end of "extend `--sql-mode inline` to every format," not
   just to this tier's own originally-scoped three tiers.** Unlike the
   two tiers above, there
   was no existing
   function that flattens a *single* record into a flat row matching the
   dot-notation column set `JsonPathAccumulator` already produces (that
   accumulator only ever absorbs values incrementally across *all*
   records at once) - `json_extract_value_for_sql` is the new one,
   walking a record's own dot path directly rather than re-deriving
   anything from the accumulator. The pooled-array design question this
   tier's own roadmap entry used to leave open is settled too: a
   `Vec<T>` column (scalar leaves only - see below) serializes as one
   JSON-array-shaped text literal per row (`["a","b"]`, via this
   project's own `Value` `Display` impl) - the same "keep it as text, no
   fabricated relational shape" choice staging mode's own `Vec<T>`/
   `mixed(...)` columns already make. YAML needed no new flattener at
   all - it already decodes straight to the shared `json_support::Value`
   shape (see the Architecture section), so `json_extract_value_for_sql`/
   `json_inline_blocking_column` carried over completely unchanged, only
   YAML's own document-stream re-parse (`yaml_support::parse_yaml_
   documents_stream`) needed writing. TOML carried both functions over
   unchanged too, needing only `toml_support::document_object` to
   re-parse its own single top-level document a second time - no loop at
   all, since a TOML file always profiles as exactly one record.
   MessagePack and CBOR carried all three shared functions over
   unchanged too - both formats already decode straight to the same
   `Value` shape, so only each format's own concatenated-records-or-
   single-array re-decode loop needed writing (a mechanical mirror of
   each format's own existing profiling decode loop). Avro carried all
   three shared functions over unchanged too (the third format in a row
   to need zero changes) - its own schema-aware block decode loop was
   the only new code, and this phase's own real-SQLite testing surfaced
   two genuine, disclosed-worthy bugs in the shared engine itself (see
   Phase 17's own writeup below). XML carried all three shared functions
   over unchanged too (the fourth format in a row) - it already has its
   own homogeneous-records streaming scanner (`stream_xml_records`, built
   during this project's own streaming-reads campaign) producing the
   shared `Value` shape directly, so the SQL row-source is a thin wrapper
   over that existing scanner plus the same whole-DOM single-record
   fallback `columns_from_xml` itself already uses. BSON carried all
   three shared functions over unchanged too (the fifth format in a
   row) - its own concatenated-documents decode loop matches dBase's own
   "decode always, keep conditionally" convention, and it needs no
   records-mode/single-value fallback at all, since BSON has no top-
   level-scalar/top-level-array shape whatsoever (every top-level value
   is a genuine object by construction). plist carried all three shared
   functions over unchanged too (the sixth format in a row) - its own
   three-shape dispatch (a streamable top-level XML `<array>`, a binary
   plist, or a bare XML `<dict>`/scalar) needed no explicit "is this
   array all-objects" check the way `profile_root_value` itself makes,
   since `records_mode` (already resolved from the real, already-
   profiled columns) already tells the shared extractor which
   interpretation applies. JSON5/JSONC carried all three shared
   functions over unchanged too (the seventh format in a row) - its own
   top-level-array streaming scanner (`stream_top_level_array`, already
   built for profiling) needed no `--nrows`-invariant bookkeeping the way
   `columns_from_json5` itself needs, since `InlineRowSink::accept`'s own
   cap is the only truncation logic this row-source ever needs. HAR
   carried all three shared functions over unchanged too (the eighth
   format in a row) - it has only the one legal top-level shape
   (`log.entries`, always an array of objects), so it always runs in
   records mode with no dual-mode dispatch to consider at all, the same
   simplicity BSON's own single-shape format already demonstrated.
   GeoJSON needed one small, genuinely new piece: a bare top-level
   `Geometry` document profiles as a single column literally named
   `"geometry"`, not `"value"` the way every other format's own single-
   column fallback is - so that one case bypasses `json_emit_row_for_sql`
   entirely (there's exactly one column, so there's no path-walking or
   records-mode question to resolve), while the far more common
   `FeatureCollection`/bare-`Feature` shapes (whose own `feature_to_record`
   already renders `geometry` to WKT text during profiling) go through
   the shared extractor completely normally. vCard carried all three
   shared functions over unchanged too (the ninth format in a row) -
   despite pooling a repeated property through a completely different
   mechanism (`vobject_support::insert_pooling`, not a JSON array
   literal), that pooling already produces the identical
   `JsonValue::Object`-with-array-values shape the shared functions
   expect, so no changes were needed. iCalendar carried all three shared
   functions over unchanged too (the tenth format in a row) - it shares
   vCard's own `vobject_support` pooling mechanism directly, needing only
   its own component-stack-scoped row-source (a property only folds into
   the innermost open `VEVENT`/`VTODO`, never a nested `VALARM`/
   `VTIMEZONE`) rather than any change to the shared extractor itself.
   MBOX carried all three shared functions over unchanged too (the
   eleventh format in a row) - its own independent, non-`vobject_support`
   repeated-header pooling still produces the identical `JsonValue::
   Object`-with-array-values shape, and the message body turned out to
   be nothing more than one more plain scalar field in that same map,
   needing no special-casing at all. Parquet and Arrow IPC/Feather
   carried all three shared functions over unchanged too (the twelfth
   and thirteenth formats in a row, added in a follow-up pass once this
   tier's originally-scoped three formats were already declared complete
   - see Phases 27-28's own writeup below) - Parquet's own row-oriented
   `decode_row_group_nested` already produces the shared `JsonValue::
   Object` shape directly, and Arrow IPC's own column-oriented decode
   only needed a small transpose back into row objects, not a redesign.
   With Parquet and Arrow IPC, this entire tier - and this entire
   campaign, in the fullest sense - is done.

**`--sql-mode inline` (default): the whole dataset embedded as literal
`INSERT` statements, so the script needs no separate load step at all.**
Prompted by the user wanting the SQL output to work "out of the box, zero
setup" - research into that goal found the real fix isn't a smarter load
command, it's removing the load step entirely: a bare `INSERT INTO t
(...) VALUES (...), (...);` runs unmodified on *any* real SQL engine with
no extension, no file I/O, no per-engine syntax at all - the exact
convention `pg_dump`/`mysqldump`/`sqlite3 .dump` already use for a
portable SQL data file, so this isn't a novel idea, just the right one.
Since sniff-rs already has a hand-rolled reader for every one of its 30
input formats, it can act as its own universal "adapter": read the data
once in Rust (reusing the exact same `stream_utf8_chunks`/`csv_feed_chunk`
primitives the real profiling pass already streams through, in a genuine
second pass over the file now that final column types are known -
`ColumnProfile` never retains raw per-row values by design, the entire
point of this project's own incremental-accumulator streaming work, so
there's no way around looking at the file twice), and re-emit it as SQL
literals the engine never has to go fetch from anywhere.

This also removes the root cause of `--sql-mode staging`'s own two bugs
(below) rather than working around them: a literal constant is coerced
by the engine using the target column's real type at `INSERT` time, and
a value already known to be missing (or already run through
`normalize_numeric_str`) is resolved once, in Rust, during generation -
there's no runtime `CAST`/`CASE` expression left in the SQL for either to
go wrong in. `render_sql_inline_csv`/`sql_literal_for_csv_value` do the
work; `InlineCsvRowSink` folds each row into batched `INSERT ... VALUES`
statements (capped at 500 rows/statement, comfortably under SQL Server's
documented 1000-row multi-row-`VALUES` limit even though SQL Server isn't
a verified target yet - cheap insurance).

Four real bugs were found - and fixed - by actually piping the generated
SQL into a real, installed SQLite build across the *entire* committed
CSV/TSV fixture corpus, not just a couple of hand-picked files - the same
"verify against real behavior, don't trust the design on paper" discipline
this file holds every heuristic to, this time applied to a new output
format instead of a new reader:

- **A base-prefixed integer literal (`"0x1A"`, `ideal_type` still just
  `"i64"`) was emitted as the raw text `0x1A`, unquoted** - not a numeric
  literal every engine accepts (`parse_prefixed_int` is the one grammar
  check that resolves to `"i64"` without the raw text already being a
  plain ANSI decimal numeral). Fixed by decoding it and re-emitting the
  decimal value (`26`) instead.
- **A genuinely duplicate or blank CSV header column** (found via two
  real fixtures, `edge_csv_duplicate_column_names.csv` and
  `edge_csv_long_preamble.csv`'s own real header once its leading
  preamble rows are skipped) **produced two identically-named columns in
  one `CREATE TABLE`** - a hard, universal SQL error
  (`duplicate column name`), since SQL requires column-name uniqueness
  in a way this project's own permissive CSV reader never has to.
  `sql_unique_column_names` assigns every column a guaranteed-unique,
  non-empty SQL identifier (a repeat gets a `_2`/`_3`/... suffix, a blank
  name becomes `"column"` first) without touching `profiles` itself -
  every other output format already tolerates a duplicate/blank name
  fine, so this is purely a SQL-identifier-space concern.
- **A non-finite float (`"Infinity"`, `"-inf"` - Rust's own
  `f64::from_str` accepts these, and this project deliberately still
  resolves such a column to `f64` rather than rejecting it) was emitted
  as a bare, unquoted token** - not valid SQL numeric-literal syntax at
  all; SQLite parses a bare `inf` as an *identifier* and fails outright
  ("no such column: inf"). Fixed by falling back to a quoted string,
  which PostgreSQL/DuckDB both recognize as a real IEEE value once
  assigned into a float column (SQLite, which has no such input parsing,
  stores it as plain text instead - a real, disclosed difference for an
  already-rare, already-disclosed-in-Rust-output edge case, not a
  silent syntax break). `"nan"` deliberately isn't part of this fix -
  it's already one of this project's own `MISSING_SENTINELS` tokens
  (matching pandas' own default), so it resolves to `NULL` before ever
  reaching this branch, consistent with the real CSV reader's own Pass 1.
- **A genuine embedded NUL byte in a value corrupted the rest of the
  script** when piped straight into the real `sqlite3` CLI (its own line
  reading treats `\0` as a terminator) - not an engine-specific SQL
  quirk at all, a property of a `.sql` script being plain text in the
  first place, the same way a raw NUL corrupts virtually any text-based
  tool's own line/string handling. Fixed by stripping it before building
  a string literal - a byte with no real data-loss story here, unlike
  every other value this project's own type-detection heuristics
  actually care about.

Two scope boundaries are disclosed directly in the script's own header:
a numeric literal assumes the same cleanup that let the column resolve
to a numeric type at all (currency symbols/thousands separators/
parenthesized negatives/a trailing `%` - see `normalize_numeric_str`),
and this mode's four-engine target list (SQLite/DuckDB/PostgreSQL/MySQL)
is exactly what's been verified, not a claim about every SQL engine that
exists - genuinely covering Oracle/SQL Server surfaces *new* correctness
traps research already found (Oracle has no native boolean or
`TRUE`/`FALSE` literal before Oracle 23ai; SQL Server's `TIMESTAMP` type
doesn't mean "date and time" at all - it's a deprecated synonym for
`ROWVERSION`, a binary change-counter), and neither engine is installed
in this environment to verify against, so widening to them is left as
explicit, disclosed future work rather than an unverified guess.

**`--sql-mode staging` (the original shape, kept for a file too large to
comfortably embed as literal SQL)**: for each table, a raw all-`TEXT`
staging table, a properly-typed real table (types from `ideal_type`,
nullability from `missing_pct` — the same two signals `json-schema`'s own
rendering already turns into a schema), and an `INSERT INTO ... SELECT
CAST(...) FROM staging` that converts the staged text into the real
types. There is deliberately no attempt to fake a single, engine-agnostic
way to load the source file's own bytes into that staging table — no such
thing exists in standard SQL. Every real engine has its own incompatible
extension for reading a file from disk (DuckDB's `read_csv_auto`/
`read_json_auto`/`read_parquet`, PostgreSQL's `COPY`/`\copy`, SQLite's
`.import` meta-command, MySQL's `LOAD DATA INFILE`), so rather than
silently pick one and call it universal, the script's own comments spell
out all four next to each staging table, naming exactly which one the
user needs for their own engine. What *is* genuinely portable: the
`CREATE TABLE`s themselves and the `INSERT ... SELECT CAST(...)` step,
built entirely from standard ANSI `CAST`/`CASE`/`NULLIF`/`TRIM` — every
identifier is double-quoted (the ANSI-standard form SQLite/DuckDB/
PostgreSQL already accept; MySQL needs `SET sql_mode='ANSI_QUOTES';`
first, disclosed in the script's own header comment).

Two real bugs were found — and fixed — in this mode too, by actually
running the generated SQL against a real SQLite build:

- **`CAST(text AS TIMESTAMP/TIME)` silently truncated a real date/time
  value to just its leading digits on SQLite** — SQLite has no native
  temporal storage class at all, so an unrecognized type name like
  `TIMESTAMP` resolves to its catch-all NUMERIC affinity, and SQLite's
  own `CAST`-to-NUMERIC algorithm extracts a *leading numeric prefix*
  rather than validating the whole string: confirmed directly,
  `CAST('2024-01-15T09:00:00' AS TIMESTAMP)` becomes the bare integer
  `2024`, not an error and not the original value. Fixed by never
  emitting an explicit `CAST` for date/time columns at all — a plain,
  uncast assignment into a column *declared* `TIMESTAMP`/`TIME` uses a
  different, safer SQLite rule instead (convert only if the *entire*
  value is a well-formed number, otherwise store the text unchanged),
  verified to leave a real ISO date/time value completely intact.
- **A missing-value sentinel (`"NA"`, `"null"`, `"-"`, ...) staged as
  plain text didn't fail a numeric `CAST` the way a human might expect** —
  confirmed directly, `CAST('NA' AS BIGINT)` silently succeeds as `0` on
  SQLite, a fabricated value indistinguishable from a genuine reading of
  zero, exactly the "missing values never fake a type change" bug class
  this project's own CSV/TSV/fixed-width readers already guard against in
  Rust (see `is_missing_sentinel`'s own entry in the design philosophy
  section above). `sql_null_if_missing` reproduces the identical guard in
  SQL — every one of `MISSING_SENTINELS`' own tokens (plus a genuine empty
  string) is turned into a real `NULL` via a `CASE`/`WHEN` before any
  numeric/date/time value is used, so a sentinel can never be
  misread as data.

Staging mode's own scope boundaries (the same numeric-formatting-noise
assumption as inline mode, plus a pooled array/`mixed(...)` column kept
as raw staged text rather than forced into a native SQL array type) are
unchanged and still disclosed in its own header comment.

Both modes verified end-to-end against a real, installed SQLite build —
inline mode across the *entire* committed CSV/TSV fixture corpus (piped
straight in with zero setup, no load step of any kind), staging mode
across a plain CSV, a multi-table SQLite source, and a YAML-sourced
boolean column (staging load via `.import`, then the generated `CREATE
TABLE`/`INSERT ... SELECT CAST(...)` run verbatim) — not just unit-tested
against the generated text either way.

**`--load-into <engine>:<target>`** collapses "generate a `.sql` file,
then separately pipe it into an engine" into one command: `sniff-rs
data.csv --output-format sql --load-into sqlite:mydb.db` spawns that
engine's own CLI (`sqlite3`/`duckdb`/`psql`/`mysql` - inferred either from
an explicit `engine:target` prefix or a full connection URI's own scheme,
e.g. `postgresql://user@host/db`) with its stdin piped, and streams the
generated SQL straight into it - no intermediate file at all. Its stdout/
stderr are inherited, so the target's own prompts, row-count messages,
and any real SQL errors show through immediately, exactly as if the user
had typed `sqlite3 mydb.db < script.sql` themselves; a non-zero exit is
surfaced as an error pointing at that already-shown output rather than
re-diagnosed. Deliberately no new Rust dependency - sniff-rs pipes into
each engine's own already-installed client rather than linking a database
driver of its own, the same "hand-roll or shell out, don't add a runtime
dependency" discipline this project holds everywhere else, at the honest
cost of requiring that CLI tool to already be on `PATH` (a clear,
actionable error if `spawn()` fails, naming the missing tool). Validated
before any real work starts: requires `--output-format sql` with the
resolved mode being `inline` (never `staging`, whose whole design assumes
a separate manual load step - piping its output would create the tables
with zero rows actually loaded, a silent, misleading "success"), requires
a format inline mode already supports (every format, as of Phase 28 - see
above), and can't combine with an explicit output path (including `-`)
since the SQL has nowhere else to go once it's streaming into the
subprocess.

**Loading into real PostgreSQL/MySQL servers surfaced a second round of
inline-SQL bugs, invisible while the only real engine in the loop was
SQLite.** Every fixture in `tests/fixtures` was piped through
`--load-into` into a throwaway PostgreSQL 17 and MySQL 8 server (a
scratch script in the session, not committed - it needs both servers).
What that found and what fixed it:

- **Date/time text was embedded as-is**, which the servers reject or
  misread for most formats this tool detects (`15/01/2024`, `Jan 15, 2024`,
  RFC 2822, `10:00 PM`; MySQL is strict, PostgreSQL only guesses by its
  `DateStyle`). `ColumnProfile::temporal_format` (internal, never
  serialized) records the `DATE_FORMATS`/`TIME_FORMATS` entry the whole
  column resolved to - set where `IdealTypeAccumulator` resolves it, via
  `finish_with_temporal` - and `normalize_temporal` rewrites each value
  as `YYYY-MM-DD`, `YYYY-MM-DD HH:MM:SS[.f]`, or `HH:MM:SS[.f]`. The
  column's own format has to be the one used: `01/02/2024` is January 2nd
  or February 1st depending on whether some other value in the column
  (`25/01/2024`) rules one reading out, and no engine can know that. A
  numeric UTC offset is dropped, matching the offset-less `TIMESTAMP` the
  value lands in; year 0 and anything that doesn't match keep the raw text.
- **Identifiers past 63 bytes** are silently truncated by PostgreSQL (two
  long names with a shared prefix become duplicate columns) and rejected
  by MySQL, and MySQL rejects trailing whitespace in a name.
  `sql_fit_identifier` trims, replaces a blank with `column`, and cuts a
  long name with an 8-hex-digit hash of the whole name (deterministic);
  `sql_unique_column_names` and the table name use it. SQL output only -
  every other output keeps the real name.
- **`--load-into` didn't stop at the first error**: `psql` runs the rest of
  the script and exits 0 unless `ON_ERROR_STOP` is set, so a half-loaded
  table reported success. `LoadEngine::fixed_args` now gives `psql`
  `-X -w -v ON_ERROR_STOP=1` and `sqlite3` `-bail`.
- **MySQL needs a configured session and its own client flags.**
  `LoadTarget::command` adds `ANSI_QUOTES,NO_BACKSLASH_ESCAPES` to the
  session's `sql_mode` (`--init-command`; the script double-quotes
  identifiers and a backslash is data), unpacks a `mysql://user:pw@host:port/db`
  URI into `--host`/`--port`/`--user`/database (the classic client can't
  read a URI; the password goes in `MYSQL_PWD`, never argv), and creates
  date/time columns as `DATETIME(6)`/`TIME(6)` - MySQL's `TIMESTAMP` is a
  1970-2038 instant, and both types round a fraction to whole seconds by
  default.
- **Still fails on MySQL, by design**: a non-finite float (`Infinity`,
  `NaN`) can't be stored in a MySQL `DOUBLE` (`Incorrect DOUBLE value`);
  PostgreSQL and DuckDB accept the quoted spelling. The error names the
  column and value, and the column is a real `f64` column, so there's no
  honest cell to write instead.

Result: every fixture that generates inline SQL loads into PostgreSQL
(377 of 377) and into MySQL apart from the two non-finite-float fixtures
(375 of 377); the rest refuse to generate for a documented reason. The
SQLite corpus output is unchanged except for date/time literals and
identifiers that needed the fixes above (38 of 1,028 fixture/mode
combinations, all in inline mode; staging is byte-identical).

**Directory mode: `--load-into` creates one fresh database per file, not
one shared target every file's tables pour into.** This shape was a
genuine, previously undecided fork - the original single-file design
explicitly punted on directory-mode `--load-into` as "a different,
unscoped feature" without settling *which* of two real shapes it should
eventually take (one target several files share, versus one target per
file), and asking the user directly settled it: `<target>` in
`--load-into <engine>:<target>` is reinterpreted for directory mode as
the *directory* those per-file databases land in (created via
`fs::create_dir_all` if it doesn't already exist), the same role
`--output-dir` already plays for every other output format - the two
flags are mutually exclusive rather than leaving it ambiguous which
directory wins if both were given. Each recognized file gets its own
fresh `sqlite3`/`duckdb` process spawned against
`<original-filename>.<sqlite|duckdb>` under that directory, mirroring
the source tree's own subdirectories exactly the way `batch_output_path`
already mirrors them for `.dictionary.*` files - a pure extension swap
on that same existing naming function, not new naming logic. Postgres/
MySQL were first rejected here (a server connection target isn't a
path, so "one database per file" needs a `CREATE DATABASE` per file) and
are now supported: `LoadTarget::create_database` runs the CLI's own
`CREATE DATABASE` (PostgreSQL through its `postgres` maintenance
database, MySQL with no database selected) and then the load goes
through `LoadTarget::for_database`, which repoints the same connection -
a URI's path, a conninfo string's `dbname=`, or a bare name (host, port
and user then come from `PGHOST`/`~/.my.cnf`/...). The target's own
database name is a *prefix*, not the database: `--load-into
postgresql://u@host/shop` loads `sub/types.csv` into `shop_sub_types_csv`,
and an empty one gives `sub_types_csv`. `server_database_names` derives
every file's name up front from the whole walk (lowercased, runs of
non-alphanumerics collapsed to `_`, the extension kept so `data.csv` and
`data.json` differ, cut with a hash past 63 bytes, `_2`/`_3` for a path
that still collides) so a name never depends on which files are
recognized or which worker gets there first. An existing database is an
error naming it, never reused - this loads into fresh databases, and
pouring rows into someone's is not something to guess at. A server
engine leaves nothing on disk, so it writes no index and `--output-dir`
is rejected. Verified by loading a mixed directory (two `sales.csv` in
different folders, a SQLite file with two tables, an unrecognized file)
into a real PostgreSQL 17 and MySQL 8 server both through a URI and
through a bare name with `PG*` variables, and the rerun refusing.
The remaining validation (requires
`--output-format sql`, requires `--sql-mode inline`) is identical to
single-file mode's own, just checked before the directory walk starts
rather than before a single file's read.

Directory mode's own pre-existing "don't re-profile my own prior output
as if it were fresh input" protection (`looks_like_own_output`, see
below) needed a real extension for this, not just reuse: a `.sqlite`/
`.duckdb` file is exactly what a genuine, unrelated database this tool
is *supposed* to profile as real input already looks like
(`warehouse.sqlite`), so blanket-matching either extension the way the
four `.dictionary.*` suffixes already are would silently stop profiling
real user data. `looks_like_own_loaded_database` instead only fires on
the specific double-extension shape this feature's own naming always
produces - a file whose *stem*, once `.sqlite`/`.duckdb` is stripped,
still carries a real extension of its own (`sample.csv.sqlite`'s stem is
`sample.csv`) - leaving a genuine single-extension database
(`warehouse.sqlite`) untouched and still profiled normally.

Verified manually against a real, installed SQLite build with no
separate load step (matching this whole campaign's own established
verification discipline, not an automated `cargo test` - see below for
why): a two-file directory, one nested under a subdirectory, produced
two correctly-named, correctly-mirrored `.sqlite` databases, each
queryable back for its own real, correct data; `--nrows` correctly
bounded each file's own load independently; every validation error
(combining with `--output-dir`, postgres/mysql, `--sql-mode staging`,
a non-`sql` `--output-format`) fired with the right message before any
file was even touched; a directory already containing a database from
an earlier `--load-into` run had that database correctly skipped as
this tool's own prior output on a second run, while a genuinely
unrelated single-extension `.sqlite` file dropped in the same directory
was still correctly recognized and loaded as real input. Directory
mode's own pre-existing output (`--output-format json/md/sql` without
`--load-into`) confirmed byte-identical via `diff` against the pre-
change binary, since this feature only touches the new `--load-into`
branch of `run_directory`, not the normal per-file write path at all.

**A later memory/performance/streaming audit pushed this feature's own
verification past "a two-file directory" to real scale, and found the
existing streaming design already holds - the only real cost is an
inherent, already-disclosed architectural one, not a bug.** 1,500 real
CSV files (5.9 MB total, 75,000 rows) each loaded into their own fresh
SQLite database peaked at 10.9 MB maxRSS / 4.1 MB peak footprint - flat
and small, confirming no per-file state leaks or accumulates across the
loop. Wall-clock time was a different story: 8.69s total, versus 0.20s
for the identical 1,500 files under plain `--output-format json` (no
`--load-into` at all) - isolating the difference showed it's ~98%
subprocess-spawn overhead (`sys` time and involuntary context switches
both dominate the `--load-into` run's own profile), not this project's
own code: spawning a real `sqlite3` process 1,500 times costs real,
unavoidable OS-level process-creation time per file, the direct
consequence of this feature's own deliberate "shell out to each engine's
already-installed CLI, don't link a database driver of its own" design
(see this section's own `--load-into` entry above for why that tradeoff
was made). Fixing it would mean reversing that architectural choice
(embedding a real SQLite/DuckDB/Postgres/MySQL driver crate, or batching
many files into fewer subprocess invocations somehow) - a materially
different feature, not a memory/streaming bug in this one, so it's
disclosed here rather than "fixed" by quietly changing the design this
project already settled on.

**Deliberately not covered by an automated `cargo test`**: the full
end-to-end happy path (an actual `--load-into sqlite:...` run spawning
a real `sqlite3` process and succeeding) - matching this project's own
standing precedent for `--load-into` overall, spelled out directly in
this section's own history: no automated test spawns a real `sqlite3`/
`duckdb`/`psql`/`mysql` process, since that CLI tool being installed and
on `PATH` is an environment fact this test suite can't assume holds on
every machine it might run on (`duckdb` in particular is commonly
absent even where `sqlite3` is nearly universal). Every `load_into_
accepts_<format>` test already follows this by using a deliberately
unparseable target (`--load-into bogus`) specifically to prove the
format-acceptance check passes without ever reaching a real spawn - the
new directory-mode validation tests follow the identical pattern (a
combination-of-flags error, or postgres/mysql's own rejection, both
fire before `LoadTarget::parse`/`spawn_load_target` are ever reached).
What *is* covered by an automated, subprocess-free unit test is
`looks_like_own_loaded_database`'s own detection logic directly (the
double-extension-recognizes vs. single-extension-left-alone distinction
above) - a pure function needing no process spawn at all to verify.

Building `--load-into` surfaced a real, pre-existing architecture gap
worth fixing at the same time: `render_sql_inline_csv` used to build the
*entire* generated script (every literal `INSERT` row included) as one
`String` in memory before it was ever written out - for a huge CSV,
exactly the unbounded-memory shape this project's whole "Streaming reads
/ memory footprint" effort exists to eliminate everywhere else, and
piping into a subprocess only works well if the SQL is genuinely streamed
to it as it's produced. Fixed by converting `render_sql`/
`render_sql_inline_csv`/`InlineCsvRowSink` to write directly to a `Write`
sink (a file, stdout, or - new - a subprocess's own stdin) instead of
returning a `String`; `render_sql_staging` is untouched (it never embeds
per-row data, so there's no genuine memory concern to fix there), and
`render_output` (md/json/json-schema) is untouched too, for the same
reason - none of those three scale with row count either. The old post-
hoc trailing-newline trim (`sql.truncate(sql.trim_end_matches('\n')...)`)
can't work against a sink already written to, so it's replaced by never
writing the separator blank line before the first `INSERT` until it's
known a real one follows (`InlineCsvRowSink::separator_written`) - a zero
-row table ends cleanly right after `CREATE TABLE ... );` with nothing
trailing. Verified as a pure refactor, not a behavior change: `diff`
confirmed byte-identical output against the pre-refactor binary across
the entire CSV/TSV fixture corpus.

**Phase 1 of "extend inline mode beyond CSV/TSV": fixed-width text.**
Prompted directly by the user wanting inline mode to "work for any
format" - a genuinely large, three-tier undertaking (see the tiered
roadmap above), so this phase deliberately covers exactly one new format,
chosen to prove the *generalized* emitter abstraction works for a second,
independently-shaped format rather than just adding one line to a list.
`InlineCsvRowSink` is generalized to `InlineRowSink`, whose `accept` now
takes `Vec<Option<String>>` instead of a raw `Vec<String>` - `None` means
"known missing" (bypasses text-based sentinel detection entirely, a
bypass no current caller needs yet but future native-null formats like
Stata/SAS7BDAT/SPSS will), and `Some(raw)` still runs through
`sql_literal_for_value` (renamed from `sql_literal_for_csv_value` - the
logic was always format-agnostic, only the name was CSV-specific) exactly
as before. `render_sql_inline_csv` is renamed `render_sql_inline_flat`
and gains a small per-format front end: everything from `CREATE TABLE`
through constructing `InlineRowSink` stays unchanged and format-agnostic;
only the "how do I get the next row" loop is now a `match` on
`InputFormat`, with a new `render_sql_inline_flat_fixed_width` function
alongside the existing `render_sql_inline_flat_csv` one, calling
`BufReader::lines()`+`slice_fixed_width` - the identical loop
`columns_from_fixed_width` already runs for Pass 1, reused as a genuine
second pass over the same file for Pass 2, deliberately replicating that
function's own subtle asymmetry (the header line is never blank-checked,
only data lines are) rather than accidentally diverging from it.
`render_sql`'s own `inline_supported` check gains `| InputFormat::
FixedWidth`.

Refactoring this surfaced a real, pre-existing bug, not introduced by
this phase but found while generalizing past it: the old code hardcoded
`let delim = if matches!(format, InputFormat::Tsv) { '\t' } else { ',' };`
for inline mode's own CSV row-source, completely ignoring a user-supplied
`--delimiter` - Pass 1 (`dispatch_reader`) correctly used `args.delimiter
.unwrap_or(...)`, but Pass 2 silently used the hardcoded default
regardless, so a `--delimiter ';'` CSV would profile correctly but emit
inline SQL parsed against the wrong separator. Fixed by moving delimiter
resolution inside `render_sql_inline_flat`'s own per-format dispatch,
matching `dispatch_reader`'s own logic exactly - confirmed directly by
generating inline SQL for a semicolon-delimited file with `--delimiter
';'` and checking the resulting `CREATE TABLE`/`INSERT` both split into
the correct number of columns.

Verified against a real, installed SQLite build with **no separate load
step**: `--format fixed-width --widths ... --output-format sql
--load-into sqlite:...` on `tests/fixtures/sample.fwf`, querying the
resulting table back out and confirming every real value - including the
fixture's one genuinely blank `age` field landing as a real `NULL`, not a
fabricated `0` - matches the source file exactly. Also verified as a pure
generalization, not a behavior change, for the already-shipped CSV/TSV
case: `diff` confirmed byte-identical inline SQL output against the
pre-refactor binary across the entire CSV/TSV fixture corpus.

**Phase 2: Common/Combined Log Format and syslog (RFC 3164/5424).**
Picked next as the closest remaining structural match to fixed-width -
both are already plain, line-oriented, one-record-per-line text formats
(`BufReader::lines()`, no binary decoding), the identical shape
`columns_from_weblog`/`columns_from_syslog` already use for Pass 1. The
one genuine design gap this phase closed: unlike CSV/fixed-width, none
of these four log grammars has a header row at all - every line is a
data record - so feeding a log line straight into `InlineRowSink::accept`
under the CSV/fixed-width assumption (`record_index == resolved_skip_rows`
means "the header row, skip it") would silently drop the very first
record. `InlineRowSink` gained a `has_header: bool` field (`true` for
CSV/fixed-width, `false` for the four log formats), gating that branch so
a headerless row-source's first record is treated as an ordinary data row
like every other.

Rather than duplicate `weblog_support`/`syslog_support`'s own hand-rolled
line-grammar parsers a second time, each module's existing per-record
parsing logic (previously inlined directly in `columns_from_weblog`'s/
`columns_from_syslog`'s own loop body) was extracted into a private
`parse_record_values(line, ..., line_no) -> Result<Vec<Option<String>>>`
helper, so the profiling reader and the new `--sql-mode inline` second
pass (`stream_weblog_rows_for_sql`/`stream_syslog_rows_for_sql`, both
`pub(crate)`) share one parsing implementation instead of risking two
independently-written copies drifting apart - a pure extraction, verified
as such by the complete existing weblog/syslog test suite passing
unchanged with zero test modifications needed. `render_sql_inline_flat`
gained two new small wrapper functions (`render_sql_inline_flat_weblog`/
`render_sql_inline_flat_syslog`), each `#[cfg(feature = "weblog"/"syslog")]`
-gated with the same "rebuild with --features" stub every other optional
format's own reader already has - safe to call unconditionally from the
otherwise-unguarded `render_sql_inline_flat`, since reaching either match
arm at all already requires the real profiling reader (itself feature-
gated identically) to have succeeded first. `render_sql`'s own
`inline_supported` check, and `--load-into`'s matching format-validation
check, both gained the four new variants.

Verified against a real, installed SQLite build with **no separate load
step**, across all four formats (`sample_combined.log`/`sample_common.log`
via `--format combined-log`/`common-log`, `sample_rfc3164.log`/
`sample_rfc5424.log` via `--format syslog`/`syslog5424`, each piped
straight into `--load-into sqlite:...`): every real value from the
fixture - including a request's split `method`/`path`/`protocol`
columns, syslog's decoded `facility`/`severity` names, and every one of
the formats' own `-`/nilvalue placeholders landing as a genuine `NULL`,
not the literal sentinel text - matched the source lines exactly when
queried back out. Also verified as a pure extraction, not a behavior
change, for the already-shipped CSV/TSV/fixed-width case: `diff`
confirmed byte-identical inline SQL output against the pre-Phase-2
binary. Clean across every individually plausible feature combination
(default, `weblog`, `syslog`, `full`), matching each one's own
established baseline exactly - the new integration tests are themselves
`#[cfg(feature = "weblog"/"syslog")]`-gated, since `--format common-log`/
`syslog`/etc. dispatch to a real reader that only exists in those builds.

**Phase 3: dBase - the first declared-type binary format in this tier,**
not just another plain-text row-source. `dbase_support`'s own header/
field-descriptor-table reading (the Visual FoxPro backlink adjustment,
the memo-field rejection, the field-table-terminator-then-seek dance, the
record-size recomputation from the field table rather than the header's
own declared size) was factored out of `columns_from_dbase` into a shared
`open_dbase_for_records`, so the profiling reader and the new
`stream_dbase_rows_for_sql` second pass can't drift apart on that setup
logic - a pure extraction, verified by the complete existing dBase test
suite passing unchanged with zero test modifications needed.

The real design decision this phase settled: whether the SQL row-source
should stop reading early once enough rows have been emitted (the same
real-I/O-bounding shape every text row-source so far uses), or replicate
`columns_from_dbase`'s own deliberate "decode every non-deleted record
regardless of `nrows`, only *accumulate* conditionally" choice (see the
Architecture section's dBase entry) instead. The latter won, for
consistency: a malformed record past the `--nrows` cutoff should surface
the identical error on both passes over the same file, not error during
profiling but silently succeed during SQL generation just because
generation stopped reading sooner. `stream_dbase_rows_for_sql` simply
calls `sink.accept` for every decoded, non-deleted record with no
cutoff-awareness of its own at all - `InlineRowSink`'s own existing
`nrows`-vs-`emitted` check already caps what actually gets emitted as
literal SQL, the identical split realized on the SQL side instead of the
accumulator side. dBase has no header row and no `--skip-rows` concept,
so this also needed `InlineRowSink::has_header` flipped from a negative
list (everything except the log formats) to a positive one (only CSV/
TSV/fixed-width) - simpler, and means the next headerless format to join
this tier needs no change to that line at all, only its own match arm.

Verified against a real, installed SQLite build with **no separate load
step**: `sample.dbf --output-format sql --load-into sqlite:...`, querying
the resulting table back out and confirming every real value (including
a `Numeric` field's declared-`f64`-but-really-integer gap surviving
intact, and the fixture's own date field) matches the source file
exactly; separately, `edge_dbase_deleted_records.dbf` confirmed a soft-
deleted record is excluded from the emitted `INSERT` data exactly as it
already is from profiling - the deleted record's own name never appears
in the generated SQL at all, while both kept records do. Also verified
as a pure extraction, not a behavior change, for the already-shipped
CSV/TSV/fixed-width/log-format case: `diff` confirmed byte-identical
inline SQL output against the pre-Phase-3 binary. Clean across default/
`dbase`/`full`, matching each one's own established baseline exactly -
the two new dBase-specific tests are `#[cfg(feature = "dbase")]`-gated,
matching the log formats' own precedent.

**Phase 4: Stata.** Followed dBase's own shape (`open_stata_for_records`
extracted out of `columns_from_stata` exactly the way `open_dbase_for_
records` was, sharing the header/schema/characteristics/`<data>`-tag
setup between the profiling reader and the new `stream_stata_rows_for_
sql` second pass), but settled its own version of the "decode always vs.
stop early" question the *opposite* way from dBase, and for a principled
reason rather than a coin flip: `columns_from_stata`'s own profiling loop
already checks `nrows` *before* reading each observation
(`if nrows.is_some_and(...) { break; }`) - unlike dBase, which decodes
every non-deleted record regardless of `nrows` to preserve consistent
error-surfacing past the cutoff (see that reader's own Architecture-
section entry for why). Since Stata's own profiling reader already
doesn't have that property, there's nothing for the SQL row-source to
preserve by decoding past the cutoff either - `stream_stata_rows_for_sql`
checks `sink.done` before reading each row and breaks early, the same
real-I/O-bounding convention CSV/fixed-width/the log formats already use.
The general rule this establishes for the remaining formats in this
tier: each new format's SQL row-source matches *that format's own*
profiling reader's real nrows-handling behavior, not a single fixed
convention applied uniformly regardless of what the format actually does.

Verified against a real, installed SQLite build with **no separate load
step**: `sample.dta --output-format sql --load-into sqlite:...`, with the
fixture's own Stata `.` missing marker on one row's `age` field
confirmed to land as a genuine `NULL` when queried back out, not a
fabricated `0`; `--nrows 1` confirmed to emit only the first row's own
data. Also verified as a pure extraction, not a behavior change, for
every already-shipped format: `diff` confirmed byte-identical inline SQL
output against the pre-Phase-4 binary. Clean across default/`stata`/
`full`, matching each one's own established baseline exactly - the three
new Stata-specific tests are `#[cfg(feature = "stata")]`-gated.

**Phase 5: SAS7BDAT - the smoothest port of this tier so far**, since its
own profiling reader (`columns_from_sas7bdat`) already decodes rows
through a per-row *callback* (`collect_rows(..., on_row: impl FnMut(&[u8])
-> Result<u64>)`, a Tier 2 streaming-memory design already in place before
this phase started - see the Architecture section's own SAS7BDAT entry).
That meant no new "read one row" loop had to be written at all: the
shared setup (`open_sas7bdat_for_records`, extracted from
`columns_from_sas7bdat` the same way as every prior format in this tier)
already resolves everything `collect_rows` needs, and the new
`stream_sas7bdat_rows_for_sql` just calls `collect_rows` a second time
with a different callback - decode each cell into the row's own
`Vec<Option<String>>` and call `sink.accept`, instead of folding into a
`ColumnAccumulatorState`. `collect_rows` already bounds real page/
subheader reads via its own `limit` parameter (breaking out of the page
loop entirely once enough rows are produced) - the same real-I/O-bounding
shape Stata's own profiling reader already has - so `nrows` threads
straight through unchanged, no `sink.done`-based early exit needed. A
genuinely zero-variable SAS7BDAT dataset (a real, if rare, shape this
reader already tolerates) is handled the same way on both passes:
`open_sas7bdat_for_records` returns `Ok(None)`, and the SQL row-source
just emits zero rows.

Verified against a real, installed SQLite build with **no separate load
step**: `sas7bdat_people_nonascii.sas7bdat --output-format sql
--load-into sqlite:...` (the one real, non-synthetic SAS7BDAT fixture
this project has, since no tool anywhere in this environment can *write*
one - see the Dependency footprint section's own SAS7BDAT entry),
querying the resulting table back out and confirming every one of its 5
real rows - including a non-ASCII `GENDER` value (`é`) - survived intact;
`--nrows 2` confirmed to emit only the first two rows. Also verified as a
pure extraction, not a behavior change, for every already-shipped format:
`diff` confirmed byte-identical inline SQL output against the
pre-Phase-5 binary. Clean across default/`sas7bdat`/`full`, matching each
one's own established baseline exactly - the three new SAS7BDAT-specific
tests are `#[cfg(feature = "sas7bdat")]`-gated.

**Phase 6: SPSS.** `read_cases`'s own per-variable value decode (numeric/
string, including the multi-segment "very long string" reconstruction)
was extracted into a shared `decode_case_value`, and its own "read one
row's worth of raw 8-byte slots, or a clean end-of-data" logic into a
shared `read_row_slots` - both reused directly by the new `stream_spss_
rows_for_sql`, the same "share the decode logic, don't duplicate it"
approach dBase/Stata/SAS7BDAT's own extractions already established.
Unlike SAS7BDAT's `collect_rows` (which already took the SQL row-source's
future needs as a plain byte-slice callback), `read_cases` builds its own
`Vec<ColumnAccumulatorState>` inline, so this phase needed a real, if
small, decomposition rather than reusing an existing callback outright.
The new row-source matches `read_cases`'s own real-I/O-bounding `nrows`
behavior (checked before each row is read) the same way Stata's and
SAS7BDAT's own row-sources already do. At the time this phase shipped,
`.zsav` (zlib-compressed) files were rejected with the identical
disclosed error the profiling reader gave, since both passes shared the
same `CaseSource` construction logic - a later pass added real `.zsav`
support to both passes at once (see the Architecture section's own SPSS
entry for the full zlib-block implementation), so this row-source now
reads a `.zsav` file's own case data exactly as it already did for a
plain, uncompressed `.sav`.

Verified against a real, installed SQLite build with **no separate load
step**: `type_detection.sav --output-format sql --load-into sqlite:...`,
confirming a real UUID value and the native SPSS date variable (stored on
disk as a plain numeric offset, resolved through `format_numeric_value`
into a real ISO date string) both survived intact; separately,
`edge_spss_bytecode_compressed.sav` (SPSS's own "bytecode" RLE
compression) and `edge_spss_very_long_string.sav` (a 300-byte value
reconstructed across multiple 32-slot segments, round-tripping as one
unbroken quoted literal rather than truncating at a segment boundary)
both loaded and queried back correctly; `--nrows 2` confirmed to emit
only the first two rows. Also verified as a pure extraction, not a
behavior change, for every already-shipped format: `diff` confirmed
byte-identical inline SQL output against the pre-Phase-6 binary. Clean
across default/`spss`/`full`, matching each one's own established
baseline exactly - the four new SPSS-specific tests are `#[cfg(feature =
"spss")]`-gated.

**Phase 7: ORC - the first genuinely columnar format in this tier**, and
the one that needed a real new piece of logic none of the prior five
formats did: every other row-source so far reads one record's bytes
directly off disk, but ORC's own on-disk layout decodes a whole stripe
*one column at a time* (`read_scalar_column` returns a `Vec<Option<
String>>` covering every row of that stripe for a single column - see
the Architecture section's own ORC entry), so producing a single row's
`Vec<Option<String>>` means transposing several already-decoded columns
back into rows. `stream_orc_rows_for_sql` decodes every top-level
column's stripe-wide values into its own `std::vec::IntoIter`, then walks
`0..num_rows` pulling one value from each column's iterator per row
(`it.next().flatten()` - `Option<Option<String>>` flattened to
`Option<String>`, so a column that somehow underflows the row count
degrades to a missing value rather than panicking). The shared setup
(`open_orc_for_records`, hoisting the previously function-local
`TopLevelColumn` struct to module scope) is extracted the same way as
every prior format's own `open_<format>_for_records`.

This phase also surfaced a genuine design question none of the other
five formats had: an ORC file can have a top-level Struct/List/Map/Union
column (or an unrecognized type), which profiles as a disclosed
placeholder with no real values at all (see `columns_from_orc`'s own
`placeholder_notes` handling) - there is no honest literal to embed for
such a column, and staying silent with a bare `NULL` would either
corrupt the row shape or violate that column's own `NOT NULL` constraint
(a placeholder column's `missing_pct` is unconditionally `0.0`). Rather
than a per-*format* gate (ORC files without any nested column are
perfectly renderable), this is a per-*file* check inside `stream_orc_
rows_for_sql` itself, run once before any stripe is touched: a file with
such a column gets a clear, actionable error naming the offending column
and its ORC type, pointing at `--sql-mode staging` instead - the same
"confident common case, disclosed gap" boundary this project draws
everywhere else (compare `GEOMETRYCOLLECTION`'s own exclusion from the
WKT check, or LZO's own permanently-declined status). `--nrows` matches
`columns_from_orc`'s own real-I/O-bounding behavior (checked before each
stripe, the same "one stripe is the streaming floor" shape already
documented) rather than dBase's "decode always" convention.

Verified against a real, installed SQLite build with **no separate load
step**: `type_detection.orc --output-format sql --load-into sqlite:...`
confirmed every row and the native ORC date column intact; every one of
the five real compression codecs (none/ZLIB/Snappy/LZ4/Zstd) confirmed to
decode identically through the new row-source; `edge_orc_missing_values
.orc` confirmed a genuinely missing value lands as a positionally-correct
`NULL` (not shifted into the wrong row/column by the columnar-to-row
transpose); `edge_orc_edge_cases.orc` (a real Struct/List pair of
columns) confirmed to produce the disclosed "can't emit real data for ORC
column" error naming the actual offending column; `--nrows 2` confirmed
to emit only the first two rows. Also verified as a pure extraction, not
a behavior change, for every already-shipped format: `diff` confirmed
byte-identical inline SQL output against the pre-Phase-7 binary. Clean
across default/`orc`/`full`, matching each one's own established baseline
exactly - the five new ORC-specific tests are `#[cfg(feature = "orc")]`-
gated.

With Phase 7, every remaining format in the flat, fixed-column,
one-row-per-record tier except NumPy is done.

**Phase 8: NumPy (`.npy` only - `.npz` stays deferred to the multi-table
tier, see below) - the final format in this tier.** Mirrors `columns_
from_npy_reader`'s own three-way dispatch exactly (structured/record
dtype; row-major or 1D; Fortran-order multi-column), sharing the
identical decode function (`npy_value_to_string`) and per-branch layout
reasoning, just folding each decoded row straight into `sink.accept`
instead of a per-column accumulator - no new decode logic needed at all,
the same shape SAS7BDAT's own port already had. NumPy has no native
missing-value concept whatsoever (every element is always present - see
this format's own Architecture-section entry), so every value is wrapped
`Some(...)`, the same CSV/fixed-width/log-format convention rather than
the `Option`-per-field convention dBase/Stata/SAS7BDAT/SPSS's own real
missing markers need.

The three branches split on `nrows` behavior exactly as `columns_from_
npy_reader` itself already does, rather than one uniform rule: the
record and row-major/1D branches match the real-I/O-bounding convention
(`rows_to_read` caps what's ever read from disk, checked per row); the
Fortran-order branch matches that same function's own disclosed
exception instead (the whole array body is read regardless of `nrows`,
since a stride-scattered column-major layout can't have its unneeded
trailing rows skipped without real seek support, which a `.npz` entry's
own decompression stream doesn't have).

Verified against a real, installed SQLite build with **no separate load
step**: `type_detection.npy --output-format sql --load-into sqlite:...`
(the structured/record dtype - NumPy's own closest equivalent to a real
table) confirmed every row intact; `edge_npy_plain_1d.npy` (a bare 1D
array, one `value` column) and `sample_matrix.npy` (a 2D row-major array,
positional `col_0..col_N` columns) both confirmed correct; a fresh,
throwaway Fortran-order 2D array (generated directly with `numpy`, since
no committed fixture uses this layout) confirmed the column-major-to-row
transpose produces the identical row values a row-major array would,
with `--nrows` correctly trimming the *kept* output rather than bounding
real I/O for this one branch, exactly as disclosed; `--nrows 2` on the
structured-dtype fixture confirmed real-I/O bounding for that branch
instead. Also verified as a pure re-use of existing decode logic, not a
behavior change, for every already-shipped format: `diff` confirmed
byte-identical inline SQL output against the pre-Phase-8 binary. Clean
across default/`npy`/`full`, matching each one's own established
baseline exactly - the four new NumPy-specific tests are `#[cfg(feature
= "npy")]`-gated.

**With Phase 8, the entire flat, fixed-column, one-row-per-record tier
is done**: CSV, TSV, fixed-width text, Common/Combined Log Format,
syslog (RFC 3164/5424), dBase, Stata, SAS7BDAT, SPSS, ORC, and NumPy
(`.npy`) all support `--sql-mode inline`.

**Phase 9: SQLite - the first format in the multi-table tier, and the
first genuine architectural change since Phase 1.** Every prior phase's
table was implicit (`dispatch_reader`'s own `std::iter::once((file_stem,
profiles))`), so `render_sql`'s own inline branch only ever grabbed
`tables.iter().next()`. SQLite can genuinely have several tables, so that
branch became a real loop over every entry in `tables`, calling
`render_sql_inline_flat` once per table - `render_sql_inline_flat`
itself gained an `is_first_table: bool` parameter so its own header
comment block (`-- Data dictionary for ...`) is written exactly once per
*file*, not once per *table* (a database with dozens of tables would
otherwise repeat that whole ~30-line comment once per table); a later
table gets a plain blank-line separator instead. `table_name` -
previously only used for the SQL identifier itself - now also tells a
multi-table row-source *which* table to actually read.

`stream_sqlite_table_rows_for_sql` reuses `read_schema`/`parse_create_
table`/`collect_table_rows`/`apply_affinity`/`value_to_string` directly,
the same pieces `profile_table` itself already builds on, resolving the
requested table by name and folding each decoded row into `sink.accept`
instead of a per-column accumulator. A `WITHOUT ROWID` table gets the
identical disclosed error `profile_table` already gives (there's no
honest literal to embed - the same "no data to emit" boundary ORC's own
compound-column check already established for a different reason).
`collect_table_rows` already bounds real page reads via its own `limit`
parameter, so `nrows` threads straight through unchanged, matching
Stata/SAS7BDAT/SPSS's own real-I/O-bounding row-sources.

**This phase also found, and fixed, a real, more far-reaching bug than
anything specific to SQLite** - the kind of finding this project's own
"verify against a real engine, don't trust the design on paper"
discipline exists to catch. Piping `sample.sqlite`'s own generated inline
SQL into a real, installed SQLite build failed outright:
`NOT NULL constraint failed: events.amount`. The cause: `sql_literal_for_
value` (shared by *every* row-source in this campaign) unconditionally
re-runs `is_missing_sentinel` against a value's own rendered text, even
for a row-source whose reader had *already* resolved missingness
precisely (`None` for genuinely absent, `Some(raw)` for a real, present
value). `events.amount` genuinely stores the literal text `"unknown"` in
one row - real, present data, not a missing value - but `"unknown"` is
also one of this project's own `MISSING_SENTINELS` (matching pandas'
convention), so the shared formatter silently turned a real value into a
fabricated `NULL`, tripping the very `NOT NULL` constraint the (correct)
`missing_pct` had declared.

Checking whether this was SQLite-specific or something broader (rather
than patching only the one fixture that happened to surface it) found it
was broader: **every row-source that already hands `InlineRowSink::
accept` a genuine `Option<String>` - not just SQLite, but dBase, Stata,
SAS7BDAT, SPSS, the log formats' own `-`/nilvalue-driven `dash_to_none`,
and ORC's own PRESENT-stream-driven nulls - had the identical latent
flaw**, just never triggered by any committed fixture's own real content
happening to match a sentinel word. NumPy's row-source had a related but
distinct version of the same problem: NumPy has *no* missing-value
concept at all (every element is always present), so wrapping every
value `Some(...)` and letting the shared sentinel check "coincidentally"
do the right thing (as this document's own Phase 8 entry previously,
incorrectly, described as an acceptable convention) was itself already
wrong - a real NumPy string field containing literal `"NA"` would have
been silently nulled too. Only CSV, TSV, and fixed-width text are
*correctly* served by the sentinel check, because they're the only three
formats with no native-null representation whatsoever - guessing from
text is the *only* signal available to them, not a redundant second
guess on top of an already-resolved answer.

Fixed with a new `sql_literal_for_resolved_value` (identical to
`sql_literal_for_value` except it never re-runs `is_missing_sentinel`/
the empty-string check at all) and a new `InlineRowSink::values_pre_
resolved: bool` flag picking between the two - a negative list mirroring
`has_header`'s own positive one (`!matches!(format, Csv | Tsv |
FixedWidth)`), so every format already shipped in this tier except those
three now correctly trusts its own reader's already-resolved answer
instead of re-litigating it from rendered text.

Verified against a real, installed SQLite build with **no separate load
step**: `sample.sqlite --output-format sql --load-into sqlite:...` now
loads both tables cleanly, with `events.amount`'s own real `"unknown"`
value surviving intact and `users.age`'s own genuine missing value (a
real `NULL`) still correctly rendering as `NULL`; `edge_sqlite_without_
rowid.sqlite` confirmed the disclosed error fires and names the table;
`edge_sqlite_overflow_pages.sqlite` confirmed a genuine 15,000-byte
overflow-page `TEXT` value round-trips at full length; `edge_sqlite_
table_level_primary_key.sqlite`/`edge_sqlite_view_excluded.sqlite`/
`edge_zero_rows.sqlite` all loaded correctly (a view is never treated as
a table, a zero-row table produces a clean `CREATE TABLE` with no
trailing `INSERT` at all); `--nrows 2` confirmed to bound each table
independently. The sentinel-value fix was verified directly, not just
inferred from the SQLite case: a fresh, throwaway Common/Combined Log
line (a real `"unknown"` user-agent alongside a genuine `"-"` referer)
and a new committed NumPy fixture
(`edge_npy_sentinel_like_values.npy`, values `"unknown"`/`"NA"`/`"real"`)
both confirmed every real value survives while a genuine placeholder
still becomes `NULL`. Also verified as behavior-preserving for CSV/TSV/
fixed-width text (the three formats where the sentinel check is still
correct): `diff` confirmed byte-identical inline SQL output against the
pre-Phase-9 binary across the entire fixture corpus for every
already-shipped format - none of the *committed* fixtures happen to
contain a real value that coincidentally matches a sentinel word, which
is exactly why this bug shipped unnoticed through eight prior phases
until a real multi-table SQLite fixture's own genuine data finally
surfaced it. Clean across default/`sqlite`/`full`, matching each one's
own established baseline exactly - the new SQLite-specific and
sentinel-regression tests are gated behind their respective features.

**Phase 10: `.npz` - the second multi-table format, and the most
tractable one, since it needed no new decode logic at all.** A `.npz`
archive is just several named `.npy` streams, so `stream_npz_array_rows_
for_sql` reuses `zip_support::ZipArchive::read_to_temp` + `read_npy_
header` (the identical setup `columns_from_npz` already uses per array)
and then hands the decompressed temp file straight to Phase 8's own
`stream_npy_reader_rows_for_sql` unchanged - a `.npz` entry's content is
byte-for-byte an ordinary `.npy` stream once decompressed, so there was
no format-specific row logic left to write, only the archive/entry-
resolution glue. The one real decision this phase made: an array that
can't be profiled at all (the same disclosed-placeholder shape
`columns_from_npz` already gives a genuinely 3-D array like MNIST's own
`x_train`/`x_test`) has no honest literal to emit, so re-attempting the
read and surfacing whatever error it hits directly is the right
response - the same "no data to emit" boundary SQLite's own `WITHOUT
ROWID` check and ORC's own nested-column check already established,
just reached here by simply not catching the error rather than a new
check of its own.

Verified against a real, installed SQLite build with **no separate load
step**: `sample.npz --output-format sql --load-into sqlite:...` loaded
both of its named arrays (`users`, `scores`) correctly under one shared
header comment; `edge_npz_fortran.npz` confirmed its Fortran-order
array's own column-major-to-row transpose (already proven correct for
plain `.npy` files in Phase 8) produces identical row values to its
row-major sibling in the same archive; `edge_npz_mixed_readable_and_
unreadable.npz` confirmed the genuinely-3-D `images` array correctly
aborts with the same disclosed "no natural row/column reading" error
rather than a guess (which - the same "fail fast, don't roll back prior
output" behavior every earlier row-source error already has - happens
before the archive's other, perfectly readable array is ever reached,
since tables are processed in name order); `--nrows 2` confirmed to
bound each array independently. Also verified as a pure re-use of
existing decode logic, not a behavior change: `diff` confirmed
byte-identical inline SQL output against the pre-Phase-10 binary across
every already-shipped format. Clean across default/`npy`/`full`,
matching each one's own established baseline exactly.

**Phase 11: INI - the third multi-table format, and the first whose
"table" has no repeating-row concept at all.** An INI section already
profiles as exactly one record (`profile_json_records(&[record], ...)`,
`total = 1`), so `stream_ini_section_row_for_sql` re-parses the file,
finds the requested section by name, and builds exactly one row - one
value per first-seen key, in the identical order `columns_from_ini`'s
own field-bucketing loop already establishes.

The real design question this phase settled: INI permits a key to repeat
within one section, which `columns_from_ini` already pools into a
`Vec<T>` column for profiling - but a pooled array has no single cell to
honestly embed as a literal, the same not-yet-settled question this
project's own nested/JSON-bridge tier still needs a real answer for.
Rather than block this phase on that harder tier's design, or guess at a
throwaway serialization now that a later, more principled decision might
have to walk back, `stream_ini_section_row_for_sql` detects a repeated
key with a single linear scan and bails with a clear, actionable error
naming the section and the key - the same "confident common case,
disclosed gap" boundary SQLite's own `WITHOUT ROWID` check and ORC's own
nested-column check already established, just reached here by a section-
level property instead of a table- or column-level one. Every section
with no repeated key - the overwhelming common case for a real INI file,
confirmed by every real fixture this project has swept in its own
real-world-corpus validation (`php.ini-production`, a real `smb.conf`) -
still works.

Verified against a real, installed SQLite build with **no separate load
step**: `type_detection.ini --output-format sql --load-into sqlite:...`
loaded its one section cleanly; `edge_ini_duplicate_key_diff_section.ini`
(two sections, the *same* key name repeated across - not within -
sections, a legal, non-pooling shape) confirmed both tables load
independently under one shared header comment; `edge_ini_quoting_and_
escapes.ini` confirmed every quoting/escaping convention (tab/newline
escapes, an escaped embedded quote, a colon-delimited pair) survives
intact, including a genuinely empty value (`Key7=`) rendering as a real
empty-string literal rather than a fabricated `NULL` - the same Phase 9
sentinel/empty-string fix applying correctly here too, confirmed
directly by checking `Key7 IS NULL` (false) and `length(Key7)` (`0`)
against the loaded database; `sample.ini`'s own real `[database]`
section (a genuinely repeated `tag` key) confirmed the disclosed error
fires and names both the section and the key. Also verified as
behavior-preserving for every already-shipped format: `diff` confirmed
byte-identical inline SQL output against the pre-Phase-11 binary. Clean
across default/`ini`/`full`, matching each one's own established
baseline exactly.

**Phase 12: the Excel family (`.xlsx`/`.xls`/`.xlsb`/`.ods`) - the last
format in the multi-table tier, and the largest single phase in this
campaign, since `InputFormat::Xlsx` covers four independent sub-readers
dispatched by real content-sniffing (`columns_from_xlsx`'s own ZIP-entry-
name/CFB-stream-name checks - see the Architecture section) rather than
one shared decode path.** Each sub-reader needed its own "read one row a
second time" row-source, mirrored exactly by a new top-level
`render_sql_inline_flat_xlsx` dispatcher matching `columns_from_xlsx`'s
own dispatch order (OOXML `xl/workbook.xml` -> BIFF12 `xl/workbook.bin`
-> ODF `content.xml`+`mimetype` -> BIFF8 CFB `Workbook`/`Book` stream ->
a disclosed error naming the four recognized structures if none match).

Two of the four sub-readers needed a genuinely new design, not just a
mechanical port of the existing pattern, because Excel's own binary/XML
layouts don't disclose a blank row's existence the same way twice:

- **ODF (`stream_ods_sheet_rows_for_sql`) has a real, structural
  trailing-blank-row ambiguity** a streaming row-source can't resolve the
  way `ods_stream_table_profiles` (the profiling reader) already does,
  since that reader gets to see the *whole* table before deciding how
  many rows it really had, while a streaming row-source can't un-emit an
  already-written `INSERT` row once it turns out to have been trailing
  padding. `pending_blank_rows: usize` defers a run of entirely-blank
  repeated `<table:table-row>` elements instead of emitting them
  immediately - flushed as genuine all-`NULL` rows only once a *later*
  real row proves the run wasn't trailing, and discarded entirely if the
  table ends first - reproducing the profiling reader's own "trailing
  blank rows invisible" property exactly rather than a plausible-looking
  approximation of it.
- **BIFF (.xls/.xlsb) has a different missing-marker problem: no
  per-row marker for a blank row at all**, only individual cell records -
  a shared `struct BiffRowBuilder` (used by both `.xls`'s and `.xlsb`'s
  own row-sources, since both formats share the identical "cell records
  only" structural shape) fills a *middle* gap immediately via
  `last_emitted_row` tracking, with no deferral needed at all - unlike
  ODS, a BIFF stream's `max_row` can never extend past the last row a
  real cell actually named, so there's no trailing-ambiguity case to
  defer for in the first place. Recognizing these as two genuinely
  different problems (not one blank-row problem in four different
  binary encodings) is what kept this phase from either over-generalizing
  a single mechanism that doesn't fit both shapes, or duplicating the
  same logic four times with no shared abstraction at all.

`.xls`'s and `.xlsb`'s own cell-walking loops (`xls_walk_sheet_cells`/
`xlsb_walk_sheet_cells`) were each extracted from their existing
`xls_parse_sheet_profiles`/`xlsb_parse_sheet_profiles` profiling readers
as pure refactors first - verified via the complete existing test suite
showing byte-identical pass counts before/after each extraction - so the
new SQL row-source and the existing profiling reader share the identical
cell-decoding logic rather than risking two independently-written copies
drifting apart, the same "extract, don't duplicate" discipline every
other phase in this campaign already established.

Verified against a real, installed SQLite build with **no separate load
step**, across all four sub-formats: `multi_sheet.xlsx`/`multi_sheet_lo
.xls --output-format sql --load-into sqlite:...` both loaded their two
real sheets (`customers`/`products`) correctly under one shared header
comment; `sample.ods`/`edge_ods_repeated_cells.ods` confirmed real values
survive intact and a genuinely blank middle cell lands as a real `NULL`
(not a fabricated empty string or a row-shifted value), directly proving
the `pending_blank_rows` design; `edge_xlsx_native_date_cells.xlsx`/
`edge_xls_native_date_cells.xls` both confirmed a native date/datetime
cell resolves to a real ISO string, not Excel's own raw day-count serial;
`edge_xls_formula_and_error.xls` confirmed a cached `#DIV/0!` formula
error survives as real text; all four `poi_*.xlsb` fixtures (Apache POI's
own real, vendored `.xlsb` files - see that fixture family's own
provenance) loaded correctly, including `poi_various.xlsb`'s own
`BrtFmlaError` cell resolving to `#NAME?` and `poi_date.xlsb`'s own
zero-data-row sheet (a date used as the header, no rows below it)
producing a clean `CREATE TABLE` with no trailing `INSERT` at all; and
`--nrows 1` on `multi_sheet.xlsx` confirmed each sheet is bounded
independently. Also verified as behavior-preserving for every
already-shipped format: `diff` confirmed byte-identical inline SQL
output against the pre-Phase-12 binary across the entire 154-file
fixture corpus for every previously-shipped format. Clean across
default/`xlsx`/`full`, matching each one's own established baseline
exactly (the same pre-existing `chunks_exact`/question-mark clippy
findings from a newer clippy version, confirmed identical on unmodified
`main`).

**With Phase 12, the entire multi-table tier is done**: SQLite, `.npz`,
INI, and now the whole Excel family (`.xlsx`/`.xls`/`.xlsb`/`.ods`) all
support `--sql-mode inline`.

**Phase 13: JSON/JSON Lines - the first format in the recursively-nested,
JSON-bridge tier, and a genuinely different problem from either tier
before it.** Every earlier format in this campaign already decoded one
row's worth of values together before folding them into
`ColumnAccumulatorState`; JSON's own profiling engine
(`JsonPathAccumulator`, see the Architecture section) never does that -
it absorbs values incrementally *across all records at once*, so there
was no existing function anywhere in this codebase that could answer
"what does *this one record's* own flat row actually look like." This
phase's real work was building that answer, `json_extract_value_for_sql`,
plus settling the one open design question this tier's own roadmap entry
used to leave unresolved: how a pooled `Vec<T>` array column serializes
into a single row's cell.

Two structural shapes genuinely can't round-trip through one scalar cell
per record, and both are detectable directly from the already-completed
`profiles` list - no need to re-walk the JSON tree a third time just to
find them:

- **An array of objects** (`ideal_type == "Vec<struct>"` -
  `JsonPathAccumulator::finish`'s own `wrap("struct")` branch) is
  genuinely one-to-many relative to its parent record - a real value
  *count* that varies per record, not a single cell with one honest
  answer.
- **A value that's sometimes a scalar and sometimes an object across
  different records** (`finish`'s own "mix of scalars and objects"
  branch, flagged by its distinctive note text) has no single SQL type
  that represents both shapes honestly.

`json_inline_blocking_column` scans the profiled column list once, up
front, for either shape - the same "no data to emit" boundary SQLite's
own `WITHOUT ROWID` check, ORC's own nested-column check, and INI's own
repeated-key check already established, just reached here by reading
already-computed `ColumnProfile` fields rather than a fresh check against
the file. A file with either shape gets a clear, actionable error naming
the offending field and pointing at `--sql-mode staging`, matching every
other tier's own precedent (`nested_typed.jsonl`'s own real `events`
array-of-objects field is exactly this case, confirmed directly). A
plain, non-array nested object (`ideal_type == "struct"`) is *not*
blocking - it's a pure flattening label with no scalar value of its own
to embed (`json_column_is_emittable` excludes it from the emitted column
list entirely, the same way it never gets a literal in the profiled
output either), transparent to walk through on the way to its own
dot-notation children.

Once a file clears that check, `json_extract_value_for_sql` resolves one
column's value for one record by walking its dot-separated path - safe
to assume every intermediate segment is a plain object, never an array,
since the upfront check has already ruled out every `Vec<struct>` column
anywhere in the table. `None` means genuinely missing (an absent key or
an explicit JSON `null` at any segment, including the whole record
itself) - real, already-resolved missingness, so `InlineRowSink::
values_pre_resolved` applies to JSON exactly the way it already does to
every other native-null format in this campaign, with zero sentinel-
guessing needed. A pooled-array column gathers every non-null leaf
reachable at its own final segment - flattening any further nesting,
matching `JsonPathAccumulator::absorb`'s own array walk - into one
JSON-array-shaped text literal; a record whose own value there is a bare
scalar rather than an array (`unwrap_arrays` already pools both shapes
into the same column) is wrapped as a one-element array first, so every
row of the column shares one consistent textual shape regardless of
which shape that particular record happened to use.

Records-mode (every top-level value a plain object, columns named
directly off object keys - `JsonRecordStreamProfiler::finish`'s own
"all_objects" shortcut) versus single-`value`-column mode (every column
name is `"value"` or `"value.*"`, and the record itself *is* the wrapped
value) only changes how the *first* path segment resolves; walking
deeper is identical either way, and which mode applies is inferred
directly from the already-profiled column names (every name sharing the
`"value"`/`"value."` prefix means single-value mode) rather than
re-deriving it from a second pass over the file.

`stream_json_rows_for_sql` re-parses `read_path` a second time through
the exact same three-way dispatch `columns_from_json` already uses (JSON
Lines / a top-level array / a single document). The JSON-Lines branch
gets the same real-I/O-bounding early stop every other line-oriented
row-source in this campaign already has; the array/single-document
branch, driven by `json_support::stream_top_level`, has no early-stop
signal of its own (the same disclosed whole-scan exception `stream_json_
document`'s own Pass 1 already has for this branch) - matching dBase's
own "decode every record regardless of `--nrows`, keep only conditionally"
convention instead, since `InlineRowSink::accept` already silently caps
what's kept once the limit is reached. `ColumnProfile` gained a plain
`#[derive(Clone)]` - a genuinely new need this phase introduced, since
`render_sql_inline_flat` now builds an owned, struct-column-filtered copy
of the profile list before the rest of its own already-shared code runs;
every field on that type is a plain owned scalar/`String`/`Vec<String>`,
so this is a cheap, safe derive, not a design change.

Verified against a real, installed SQLite build with **no separate load
step**: a hand-built fixture (`edge_json_sql_inline_flat.jsonl`, three
records mixing a plain scalar field, a genuinely null field, a pooled
scalar array of varying length including a genuinely empty array, and a
nested object) confirmed every real value survives intact, the nested
object never gets a column of its own while its `.score`/`.active`
children do, the pooled array renders as real JSON-array text
(`'["red","blue"]'`, `'[]'`), and the null email lands as a genuine SQL
`NULL` - checked directly against the loaded database, not just the
generated text. `edge_top_level_scalar_array.json` (a bare top-level
array of scalars, one already-existing fixture) confirmed the single-
`value`-column mode resolves correctly, including its own `null` element
landing as `NULL`. `nested_typed.jsonl` (a real, already-committed
fixture with a genuine array-of-objects field) confirmed the disclosed
error fires and names the actual offending column (`events`), not a
generic message. `--nrows` confirmed to bound the kept row count on both
the JSON-Lines and top-level-array paths. Also verified as
behavior-preserving for every already-shipped format: `diff` confirmed
byte-identical inline SQL output against the pre-Phase-13 binary across
the entire 177-file fixture corpus - JSON/JSONL themselves are
necessarily excluded from that comparison, since this phase is exactly
what changes their own output (from a `--sql-mode staging` fallback to
real inline `INSERT`s). Clean across the default build and `--features
full` (JSON needs no feature flag - it's one of the two always-on
default formats), matching each one's own established clippy/fmt
baseline exactly.

Three of this campaign's existing tests that used to rely on JSON being
inline-unsupported (the staging-mode-fallback test, its disclosed-
stderr-note sibling, and the explicit-inline-mode-errors test) now use a
YAML fixture instead, gated behind `--features yaml` - JSON graduating
out of "unsupported" removed the only always-on example of a format
inline mode doesn't yet handle, so these three necessarily became
feature-gated rather than running unconditionally in the bare default
build the way they used to.

**Phase 14: YAML - the second format in the recursively-nested,
JSON-bridge tier, and confirmation that Phase 13's own flattener
generalizes to a genuinely different format with zero changes.** YAML's
own reader already bridges straight to the shared `json_support::Value`
shape (`yaml_support::parse_yaml_documents_stream`, see the Architecture
section) - once a document's own `Value` tree is in hand, it needs no
format-specific handling at all, so `json_extract_value_for_sql`/
`json_inline_blocking_column`/`json_column_is_emittable` all carry over
completely unchanged. The only real work this phase did was extracting
`json_bridge_columns_and_mode` (the "which columns are pooled arrays, is
this file in records mode or single-`value`-column mode" resolution) out
of `render_sql_inline_flat_json` into its own shared function, and
writing `stream_yaml_rows_for_sql` - a mechanical mirror of
`columns_from_yaml`'s own dual-mode dispatch (a lone non-null top-level
sequence unwraps to its elements as records; a `---`-separated
multi-document stream is one record per document; anything else is a
single record), feeding each resolved document into the exact same
`json_emit_row_for_sql` JSON itself uses. `render_sql_inline_flat`'s own
upfront blocking-column check (previously JSON-only) is now gated on
`matches!(format, InputFormat::Json | InputFormat::Yaml)`, and its error
message dropped the word "JSON" (now `"can't emit real data for field
\"X\""`, not `"...for JSON field \"X\""`) since the same check now
serves two formats - the one intentional wording change in this phase's
own output, confirmed via `diff` to be the *only* difference in every
already-shipped JSON fixture's own generated SQL.

Verified against a real, installed SQLite build with **no separate load
step**: `sample.yaml --output-format sql --load-into sqlite:...` loaded
correctly, matching its own `--output-format json` values exactly;
`edge_yaml_sql_inline_flat.yaml` (a hand-built fixture, deliberately the
YAML-syntax equivalent of Phase 13's own JSON fixture - a nested mapping,
a flow-sequence array including a genuinely empty `[]`, and a `null`
field) confirmed identical behavior to JSON's own: the nested mapping
flattens with no column of its own, the array renders as JSON-array text,
and the null field lands as a genuine SQL `NULL`; `edge_yaml_explicit_doc
.yaml` (a real `---`-separated two-document stream) confirmed one row per
document and correct `--nrows` bounding; `edge_yaml_scalar_sequence.yaml`
(a bare top-level sequence of scalars) confirmed the single-`value`-
column mode resolves correctly; `edge_yaml_complex_mixed.yaml` (three
levels of nested mapping, an explicit-tag scalar, and a mixed-type flow
array) confirmed deep flattening (`nested.level1.level2.value`) and
mixed-type array serialization both work; `edge_yaml_merge.yaml` (a real
alias/merge-key file - a disclosed parse error at the time, resolved
since; see the Dependency footprint section's own YAML entry) confirmed
the identical parse error fired on both passes.
Also verified as behavior-preserving for every already-shipped format
(JSON included, modulo the one intentional wording change above): `diff`
confirmed byte-identical inline SQL output against the pre-Phase-14
binary across the entire fixture corpus. Clean across default/`yaml`/
`full`, matching each one's own established baseline exactly.

Phase 13's own three tests that used JSON as their "still genuinely
unsupported format" example (already updated once, to YAML, in that
phase's own writeup) moved to TOML instead, gated behind `--features
toml` - the same one-hop-forward shuffle repeats itself as each new
format in this tier graduates out of "unsupported."

**Phase 15: TOML - the third format in the recursively-nested, JSON-
bridge tier, and the simplest one yet - not because the flattener needed
anything new (it didn't, the same way YAML needed nothing new in Phase
14), but because a TOML file always profiles as exactly one record: the
whole document, via `profile_json_records(&[record], ...)` (see
`columns_from_toml`'s own doc comment).** `toml_support::document_object`
(a small new function, factored directly out of `columns_from_toml`'s
own existing parse-and-check logic - a pure extraction, not a behavior
change) re-parses the file into that same top-level object a second
time; `render_sql_inline_flat_toml` hands the result straight to
`json_emit_row_for_sql` exactly once, with no loop at all - the only
format in this tier so far that doesn't need one. Records mode is
trivially correct here too: `profile_json_records` never produces a
`"value"`-prefixed column the way `JsonRecordStreamProfiler`'s own
single-value fallback can, so `json_bridge_columns_and_mode`'s own mode
detection needs no TOML-specific reasoning either.

Verified against a real, installed SQLite build with **no separate load
step**: `edge_toml_sql_inline_flat.toml` (a hand-built fixture,
deliberately the TOML-syntax equivalent of Phase 13/14's own JSON/YAML
fixtures - a nested table, a pooled array, no array-of-tables) confirmed
identical behavior to both prior formats: the nested table flattens with
no column of its own, the array renders as JSON-array text; `sample.toml`
- a real, already-committed fixture whose own `[[servers]]` array-of-
tables is exactly the one-to-many shape this tier's upfront check exists
to catch - confirmed the disclosed error fires and correctly names
`"servers"`, not a generic message. Also verified as behavior-preserving
for every already-shipped format (TOML itself excluded, since this phase
is exactly what changes its own output): `diff` confirmed byte-identical
inline SQL output against the pre-Phase-15 binary across the entire
fixture corpus. Clean across default/`toml`/`full`, matching each one's
own established baseline exactly.

Phase 14's own three tests that used TOML as their "still genuinely
unsupported format" example moved to Avro instead, gated behind
`--features avro` - the same one-hop-forward shuffle repeats itself
again as each new format in this tier graduates out of "unsupported."

**Phase 16: MessagePack and CBOR, together - the fourth and fifth
formats in the recursively-nested, JSON-bridge tier, shipped as one
phase since both formats share the exact concatenated-records-or-
single-array convention verbatim (see the Architecture section for why
- it's the same reason their own profiling readers already share this
shape).** A third format in a row needed zero changes to `json_extract_
value_for_sql`/`json_inline_blocking_column`/`json_bridge_columns_
and_mode` - both formats already decode to the shared `json_support::
Value` shape via their own existing `value_to_json` conversion
functions, so the only new code per format is `msgpack_support::
stream_msgpack_rows_for_sql`/`cbor_support::stream_cbor_rows_for_sql`, a
mechanical mirror of each format's own already-existing `columns_from_
msgpack`/`columns_from_cbor` decode loop - same lookahead (peek whether
a single top-level value is the *only* one in the file, and if so and
it's an array, unwrap its elements as records), same "every value still
decoded regardless of `--nrows`, only what's kept is capped" convention,
just folding into `json_emit_row_for_sql` instead of the profiling
accumulator. Both new functions live inside their own already-existing
`_support` module (mirroring `columns_from_msgpack`/`columns_from_cbor`
placement exactly) rather than the top-level SQL section, since they
need direct access to each module's own private `read_value`/
`value_to_json`/`MAX_DEPTH` - a `use super::*` import already makes the
shared JSON-bridge functions visible there too, so no visibility changes
were needed on either side.

Verified against a real, installed SQLite build with **no separate load
step**: `sample.msgpack`/`sample.cbor --output-format sql --load-into
sqlite:...` both loaded correctly, with a genuinely missing `age` value
landing as a real `NULL`; `type_detection.msgpack` confirmed every
semantic type (UUID/email/IPv4/date) survives intact;
`edge_msgpack_scalar_array.msgpack` (a bare top-level array of floats)
confirmed the single-`value`-column mode resolves correctly; two new
hand-built fixtures (`edge_msgpack_sql_inline_flat.msgpack`/`edge_cbor_
sql_inline_flat.cbor`, generated with Python's own `msgpack`/`cbor2`
libraries, deliberately the wire-format equivalent of Phase 13-15's own
JSON/YAML/TOML fixtures - a nested map, a pooled array including a
genuinely empty one, and a `null` field) confirmed byte-identical
behavior to every prior format in this tier; a hand-built array-of-maps
fixture confirmed the disclosed blocking error fires and names the
offending field (`"orders"`) exactly as it already does for JSON/YAML/
TOML's own array-of-objects/array-of-tables cases; `--nrows` confirmed
to bound the kept row count. Also verified as behavior-preserving for
every already-shipped format: `diff` confirmed byte-identical inline SQL
output against the pre-Phase-16 binary across the entire fixture corpus.
Clean across default/`msgpack`/`cbor`/`full`, matching each one's own
established baseline exactly.

Phase 15's own three tests that used Avro as their "still genuinely
unsupported format" example needed no change this phase - Avro remains
genuinely unsupported (it's next), so this is the first phase in this
tier where that shuffle didn't need to happen.

**Phase 17: Avro - the sixth format in the recursively-nested, JSON-
bridge tier, and the third format in a row needing zero changes to
`json_extract_value_for_sql`/`json_inline_blocking_column`/`json_bridge_
columns_and_mode`.** Avro's own decode already produces the shared
`json_support::Value` shape in one pass (`decode_to_json`, schema-aware -
see the Architecture section for why Avro's own bridge is single-pass
rather than decode-then-convert the way MessagePack/CBOR's two-step
bridge is), so `avro_support::stream_avro_rows_for_sql` is a mechanical
mirror of `columns_from_avro`'s own block-decode loop, folding each
decoded record into `json_emit_row_for_sql`. Unlike MessagePack/CBOR's
own "decode every record regardless of `--nrows`" row-sources, Avro's
own profiling reader already bounds real I/O by breaking out of the
block loop early - `sink.done` (set once `InlineRowSink::accept` reaches
its own cap) reproduces that identical early exit here, matching Stata's/
SAS7BDAT's own real-I/O-bounding convention rather than dBase's
decode-always one.

**This phase's own real-SQLite testing found two genuine bugs - one in
this tier's own shared engine, one in `render_sql_inline_flat` itself,
present since Phase 1 - exactly the kind of finding this project's own
"verify against real behavior, don't trust the design on paper"
discipline exists to catch.**

- **A column nested under an optional (non-array) record has its own
  `missing_pct` computed relative to how often its *parent* was present,
  not the true top-level record count** - `JsonPathAccumulator::finish`'s
  own `child_total = self.object_count` (the parent's own presence
  count, not the file's own total record count), a real, already-
  disclosed property of this project's JSON-output docs ("a descendant
  path's own `row_count` reflects its own nesting level's slot count
  instead, which can legitimately differ"). What wasn't disclosed or
  even considered before this phase: a descendant column whose *narrow*
  missing_pct reports 0% this way can still genuinely be `NULL` at the
  real record level whenever some ancestor along its own dot path was
  itself missing - found directly via a real Avro fixture
  (`edge_avro_named_type_refs.avro`) whose own optional `backup_address`
  field (present in only 1 of 3 records) produced a `NOT NULL` column
  declaration that failed with a genuine constraint violation the moment
  the generated SQL was actually loaded into SQLite. Fixed by walking
  each emitted column's own dot-path ancestor chain (the whole way up,
  not just the immediate parent) against the *original*, unfiltered
  profile list, and forcing the column's own effective `missing_pct`
  above zero whenever any ancestor is itself optional - a small,
  JSON-bridge-tier-specific fixup applied to the filtered profile copy,
  not a change to the shared profiling engine itself.
- **A genuinely zero-column schema (no columns profiled at all, as
  opposed to a real, known column set with zero rows) produced
  `CREATE TABLE t ( );` - invalid SQL syntax on every real engine,
  confirmed directly against SQLite.** Found via `edge_zero_records.avro`
  (a real, valid Avro file with zero declared fields), but checking
  whether this was Avro-specific rather than assuming so found it
  wasn't: a genuinely zero-byte CSV hits the identical gap, and has
  since Phase 1 - invisible for six phases and 355+ committed fixtures
  because none of them happen to be both genuinely schema-less *and*
  actually piped into a real database, the exact combination this
  phase's own Avro testing finally produced. Fixed with a small, format-
  agnostic early return in `render_sql_inline_flat` itself: a table with
  zero profiled columns now emits a disclosed comment naming the empty
  schema and skips the `CREATE TABLE`/`INSERT` entirely, rather than
  emitting syntax no engine accepts. Confirmed via `diff` against the
  pre-fix binary that exactly nine committed fixtures across five
  different formats (CSV, JSON, TOML, YAML, MessagePack, CBOR) share this
  exact previously-broken shape, and every one of them now produces
  valid, loadable SQL.

Verified against a real, installed SQLite build with **no separate load
step**: `sample.avro`/`type_detection.avro --output-format sql
--load-into sqlite:...` both loaded correctly (the former exercising a
real nested `metadata` record and a real `tags` pooled array with no new
fixture needed, since this real, already-committed fixture already has
this exact shape - the first format in this tier not to need one for the
basic case); `avro_logical_types.avro` confirmed `date`/`timestamp-millis`/
`timestamp-micros`/`time-millis`/`decimal` logical types all resolve to
real values, not opaque encoded bytes; `edge_avro_snappy_codec.avro`
confirmed Snappy-compressed blocks decode correctly through the SQL row-
source; `edge_avro_named_type_refs.avro` (a real, three-level-deep self-
referential record) confirmed both the optional-nested-record fix above
and correct handling of a genuinely always-null "column is empty" field;
`edge_zero_records.avro` confirmed the zero-column fix directly; `--nrows`
confirmed to bound the kept row count via the same real-I/O-bounding path
as Stata/SAS7BDAT. Every other committed `.avro` fixture (`edge_avro_
scalar_records.avro`, `edge_avro_enum.avro`, `edge_avro_edge_cases.avro`)
also confirmed to load cleanly. Also verified as behavior-preserving for
every already-shipped format apart from the two disclosed, intentional
fixes above: `diff` confirmed byte-identical inline SQL output against
the pre-Phase-17 binary across the entire fixture corpus, with exactly
the nine zero-column fixtures (and no others) differing, each in the
expected direction. Clean across default/`avro`/`full`, matching each
one's own established baseline exactly.

Phase 15's own three tests that used Avro as their "still genuinely
unsupported format" example moved to XML instead, gated behind
`--features xml` - the same one-hop-forward shuffle repeats itself again.

**Phase 18: XML - the seventh format in the recursively-nested, JSON-
bridge tier, and the fourth format in a row needing zero changes to
`json_extract_value_for_sql`/`json_inline_blocking_column`/`json_bridge_
columns_and_mode`.** XML's own profiling reader (`columns_from_xml`)
already has a dual-mode dispatch that maps directly onto this tier's
existing machinery: a homogeneous `<root><item/>...<item/></root>`
document already streams each child element straight into the shared
`Value` shape via `stream_xml_records` (a scanner this project's own
streaming-reads campaign already built, well before this SQL campaign
existed), so `xml_support::stream_xml_rows_for_sql` is a thin wrapper
folding each streamed record into `json_emit_row_for_sql` instead of the
profiling accumulator; a non-homogeneous root falls back to the
whole-DOM parse as a single record, exactly like TOML's own
one-document-one-row shape - both branches always end up in records
mode (neither ever produces a `"value"`-prefixed column), so `json_
bridge_columns_and_mode`'s generic detection needed no XML-specific
reasoning either. `--nrows` matches `stream_xml_records`'s own "scan
every child regardless of the cutoff, keep only the first `n`"
convention (the same real behavior Pass 1 already has for this format) -
`InlineRowSink::accept`'s own cap handles truncating what's kept.

Verified against a real, installed SQLite build with **no separate load
step**: `sample.xml --output-format sql --load-into sqlite:...` loaded
its own real `@id`/`@active` attribute columns and element columns
correctly; `edge_xml_deeply_nested_10.xml` (a real, ten-level-deep
single-child chain) confirmed the non-homogeneous-root single-record
fallback flattens all the way down to one deeply-dotted column name;
`edge_xml_mixed_attrs_and_text.xml` confirmed a mixed attribute/child-
element/bare-text shape (attributes, a `<b>` child, and a `#text` bare-
text column) all resolve and load correctly together; a new hand-built
fixture (`edge_xml_sql_inline_array_of_objects.xml` - a repeated
same-tag `<order>` child appearing more than once under one `<person>`)
confirmed the disclosed blocking error fires and names the offending
field (`"order"`), the identical one-to-many boundary every other format
in this tier already enforces, just reached here via XML's own repeated-
child-element convention instead of an array literal; `--nrows` confirmed
to bound the kept row count. Also verified as behavior-preserving for
every already-shipped format: `diff` confirmed byte-identical inline SQL
output against the pre-Phase-18 binary across the entire fixture corpus
(XML itself excluded, since this phase is exactly what changes its own
output). Clean across default/`xml`/`full`, matching each one's own
established baseline exactly.

Phase 17's own three tests that used XML as their "still genuinely
unsupported format" example moved to BSON instead, gated behind
`--features bson` - the same one-hop-forward shuffle repeats itself again.

**Phase 19: BSON - the eighth format in the recursively-nested, JSON-
bridge tier, and the fifth format in a row needing zero changes to
`json_extract_value_for_sql`/`json_inline_blocking_column`/`json_bridge_
columns_and_mode`.** BSON's own decode loop (`columns_from_bson`) is the
simplest of any format so far to port: a plain, concatenated stream of
top-level documents, every one of them a genuine object by construction
(BSON has no top-level-scalar or top-level-array shape at all, unlike
JSON/YAML/TOML/MessagePack/CBOR's own dual-mode dispatch), so `bson_
support::stream_bson_rows_for_sql` needs no records-mode/single-value
fallback whatsoever - always records mode, unconditionally.
`columns_from_bson`'s own real behavior (decode every document
regardless of `--nrows`, only *counting* toward the profiler
conditionally) matches dBase's own "decode always, keep conditionally"
convention exactly, so the SQL row-source folds every decoded document
into `json_emit_row_for_sql` unconditionally too, relying on `InlineRowSink
::accept`'s own cap to bound what's kept.

Verified against a real, installed SQLite build with **no separate load
step**: `sample.bson --output-format sql --load-into sqlite:...` loaded
its own real nested `meta` document (flattened with no column of its
own) and pooled `tags` array correctly, with a genuinely missing
`meta.y` value landing as a real `NULL`; `edge_bson_rare_types.bson`
confirmed BSON's own less-common element types (Regex, the internal
Timestamp type rendered as a flattened `{t, i}` struct, MinKey/MaxKey,
JS code) all render per this project's own already-documented
conventions and load correctly; `type_detection.bson` confirmed every
semantic type survives; a new hand-built fixture (`edge_bson_sql_inline_
array_of_objects.bson`, generated with `pymongo`) confirmed the
disclosed blocking error fires and names the offending field
(`"orders"`) for a genuine array-of-documents column; `--nrows` confirmed
to bound the kept row count via the decode-always/keep-conditionally
path. Also verified as behavior-preserving for every already-shipped
format: `diff` confirmed byte-identical inline SQL output against the
pre-Phase-19 binary across the entire fixture corpus (BSON itself
excluded, since this phase is exactly what changes its own output).
Clean across default/`bson`/`full`, matching each one's own established
baseline exactly.

Phase 18's own three tests that used BSON as their "still genuinely
unsupported format" example moved to plist instead, gated behind
`--features plist` - the same one-hop-forward shuffle repeats itself again.

**Phase 20: Property List (plist) - the ninth format in the recursively-
nested, JSON-bridge tier, and the sixth format in a row needing zero
changes to `json_extract_value_for_sql`/`json_inline_blocking_column`/
`json_bridge_columns_and_mode`.** plist's own profiling reader
(`columns_from_plist`) has the most structurally varied dispatch of any
format in this tier so far - a streamable top-level XML `<array>`
(via the already-existing `stream_xml_plist_array` scanner, built during
this project's own streaming-reads campaign), a binary plist (`bplist00`,
whose own layout makes genuine streaming architecturally impossible - the
whole file has to be resident to resolve any object reference), or a bare
XML `<dict>`/scalar - all funneling into `profile_root_value`'s own
explicit "is this array all-objects" check to decide records-mode versus
a single `value` column. `plist_support::stream_plist_rows_for_sql`
mirrors the same three-shape dispatch for re-parsing, but deliberately
*doesn't* re-derive that "all-objects" check itself: since `records_mode`
is already resolved from the real, already-profiled column names (via
`json_bridge_columns_and_mode`), every element of a top-level array -
streamed or not - can be handed to `json_emit_row_for_sql` uniformly,
letting the already-correct column shape decide the interpretation
instead of re-computing it a second time.

Verified against a real, installed SQLite build with **no separate load
step**: `sample.plist --output-format sql --load-into sqlite:...`
loaded its own real nested `meta` dict (flattened with no column of its
own) and `tags` array correctly; `edge_plist_binary_type_detection.plist`
confirmed the binary-plist path resolves every semantic type correctly;
`edge_plist_array_spans_multiple_window_refills.plist` (a real, 2,000-
element top-level XML array, deliberately large enough to force several
genuine internal buffer refills) confirmed all 2,000 rows load correctly
through the streaming path; a new hand-built fixture
(`edge_plist_sql_inline_array_of_objects.plist`, generated with
`plistlib`) confirmed the disclosed blocking error fires and names the
offending field for a genuine array-of-dicts column; `--nrows` confirmed
to bound the kept row count, including the `--nrows 0` edge case
producing a real, empty `INSERT`-free table. Also verified as behavior-
preserving for every already-shipped format: `diff` confirmed byte-
identical inline SQL output against the pre-Phase-20 binary across the
entire fixture corpus (plist itself excluded, since this phase is
exactly what changes its own output). Clean across default/`plist`/
`full`, matching each one's own established baseline exactly.

Phase 19's own three tests that used plist as their "still genuinely
unsupported format" example moved to JSON5 instead, gated behind
`--features json5` - the same one-hop-forward shuffle repeats itself again.

**Phase 21: JSON5/JSONC - the tenth format in the recursively-nested,
JSON-bridge tier, and the seventh format in a row needing zero changes
to `json_extract_value_for_sql`/`json_inline_blocking_column`/`json_
bridge_columns_and_mode`.** JSON5's own profiling reader (`columns_
from_json5`) already has exactly the same dual-mode dispatch YAML/TOML/
plist already established: a top-level array streams element by element
via `stream_top_level_array` (its own separate byte-window scanner,
built during the streaming-reads campaign specifically to recognize
comments/single-quoted strings without corrupting its own depth-tracking
scan - see the Dependency footprint section's own JSON5 entry for the
adversarial "a comment containing a stray bracket" case this had to get
right); anything else (a top-level object or bare scalar) falls back to
a whole-file read as one record. `json5_support::stream_json5_rows_for_
sql` mirrors this exactly, with one real simplification over `columns_
from_json5`'s own profiling pass: that function has to stop *pushing*
values at precisely `--nrows` to protect `JsonRecordStreamProfiler`'s own
`pushed_count == total` invariant (desyncing it would silently force a
truncated read into the wrong dual-mode branch), but the SQL row-source
has no such invariant to protect at all - every element is simply
offered to `json_emit_row_for_sql` unconditionally, with `InlineRowSink::
accept`'s own cap doing all the real truncation work.

Verified against a real, installed SQLite build with **no separate load
step**: `sample.json5 --output-format sql --load-into sqlite:...` loaded
its own real nested `meta` object (flattened with no column of its own)
and `tags` array correctly, through a document exercising every one of
this reader's relaxations at once (line and block comments, unquoted
keys, single-quoted strings, trailing commas); `sample.jsonc` confirmed
the `.jsonc` extension routes to the identical reader and grammar;
`edge_json5_comment_with_stray_brackets.json5` (a real, already-committed
adversarial fixture - a top-level array whose own comments deliberately
contain stray `]`/`{`/`"` characters) confirmed the structural byte-scan
survives exactly the shape it was built to handle, with every row loading
correctly; a new hand-built fixture (`edge_json5_sql_inline_array_of_
objects.json5`) confirmed the disclosed blocking error fires and names
the offending field for a genuine array-of-objects column; `--nrows`
confirmed to bound the kept row count on the streamed-array path. Also
verified as behavior-preserving for every already-shipped format: `diff`
confirmed byte-identical inline SQL output against the pre-Phase-21
binary across the entire fixture corpus (JSON5/JSONC themselves excluded,
since this phase is exactly what changes their own output). Clean across
default/`json5`/`full`, matching each one's own established baseline
exactly.

Phase 20's own three tests that used JSON5 as their "still genuinely
unsupported format" example moved to HAR instead, gated behind
`--features har` - the same one-hop-forward shuffle repeats itself again.

**Phase 22: HAR (HTTP Archive) - the eleventh format in the recursively-
nested, JSON-bridge tier, and the eighth format in a row needing zero
changes to `json_extract_value_for_sql`/`json_inline_blocking_column`/
`json_bridge_columns_and_mode`.** HAR's own profiling reader (`columns_
from_har`) already streams `log.entries` straight off a `BufReader` via
`json_support::stream_nested_array` (a scanner built during this
project's own streaming-reads campaign, well before this SQL campaign
existed - HAR is a real spec-defined shape with only the one legal
top-level structure, so it has no dual-mode dispatch to consider at all,
the same simplicity BSON's own single-shape format already demonstrated).
`har_support::stream_har_rows_for_sql` is a mechanical mirror of that
same decode loop, folding each entry into `json_emit_row_for_sql`
instead of the profiling accumulator - always records mode,
unconditionally. `stream_nested_array`'s own callback needs a different
error type (`json_support::ParseError`, not this crate's `Error`) the
same way JSON's own `stream_top_level` does, so this row-source uses the
identical "capture the first real error, re-raise once the scan finishes"
pattern that phase already established.

Verified against a real, installed SQLite build with **no separate load
step**: `sample.har --output-format sql --load-into sqlite:...` loaded
its own real, three-levels-deep nested `request`/`response`/`timings`
objects correctly, all flattening with no column of their own;
`type_detection.har` confirmed every semantic type (UUID/email/IPv4/date)
survives intact through the nested structure; `edge_har_missing_entries
.har` confirmed the disclosed "doesn't look like a HAR file" error fires
identically on both passes (Pass 2 never runs, since Pass 1 already
fails first); a new hand-built fixture (`edge_har_sql_inline_array_of_
objects.har`) confirmed the disclosed blocking error fires and names the
offending field for a genuine array-of-objects column nested inside an
entry; `--nrows` confirmed to bound the kept row count. Also verified as
behavior-preserving for every already-shipped format: `diff` confirmed
byte-identical inline SQL output against the pre-Phase-22 binary across
the entire fixture corpus (HAR itself excluded, since this phase is
exactly what changes its own output). Clean across default/`har`/`full`,
matching each one's own established baseline exactly.

Phase 21's own three tests that used HAR as their "still genuinely
unsupported format" example moved to GeoJSON instead, gated behind
`--features geojson` - the same one-hop-forward shuffle repeats itself
again.

**Phase 23: GeoJSON - the twelfth format in the recursively-nested,
JSON-bridge tier, and the first format since JSON itself to need a
genuine, if small, new piece of logic rather than a pure mechanical
port.** GeoJSON's own profiling reader (`columns_from_geojson`) has the
same three-shape dispatch HAR's own single-shape reader didn't need to
worry about: a `FeatureCollection` streams `features` via `json_support::
stream_nested_array` (each element passed through `feature_to_record`,
which already renders `geometry` to WKT text and folds in `properties`/
`id` - exactly the transformation the SQL row-source needs to replicate,
not bypass); a bare top-level `Feature` (legal per RFC 7946 §3) is a
single record, same shape; a bare top-level `Geometry` (also legal) has
no properties at all, so it profiles as one column - but that column is
literally named `"geometry"`, not `"value"` the way every other format's
own single-column fallback already is (`profile_json_path("geometry".
to_string(), 1, ...)`, not `"value"`). This is a genuine deviation from
the convention `json_bridge_columns_and_mode`/`json_extract_value_for_
sql` were built around, and the fix is to sidestep it rather than special-
case the extractor itself: `geojson_support::stream_geojson_rows_for_sql`
handles the bare-`Geometry` case by calling `sink.accept` directly with
the rendered WKT text (there being exactly one column, there's no
path-walking or records-mode question left to resolve at all), while the
`FeatureCollection`/bare-`Feature` branches - which do produce genuine,
`"value"`-free records via `feature_to_record` - go through `json_emit_
row_for_sql` exactly like every other format in this tier. `stream_
nested_array`'s own callback needs `json_support::ParseError` (not this
crate's `Error`), so this row-source reuses the same "capture the first
real error, re-raise once the scan finishes" pattern Phase 22's own HAR
row-source already established for the identical reason.

Verified against a real, installed SQLite build with **no separate load
step**: `sample.geojson --output-format sql --load-into sqlite:...`
loaded its own real `FeatureCollection` (a Point and a LineString)
correctly, with `geometry` rendering as real WKT text and `properties`/
`id` flattening alongside it; `edge_geojson_bare_feature.geojson`
confirmed the bare-`Feature` shape resolves identically;
`edge_geojson_bare_geometry.geojson` confirmed the bare-`Geometry`
special case produces a real, single-column `"geometry"` table that
loads correctly - not `"value"`; `edge_geojson_geometry_types.geojson`
confirmed every real WKT geometry keyword (Polygon/MultiPolygon/
MultiPoint/MultiLineString/GeometryCollection) renders correctly and a
genuinely null geometry lands as a real SQL `NULL`, not an empty string;
a new hand-built fixture (`edge_geojson_sql_inline_array_of_objects.
geojson`) confirmed the disclosed blocking error fires and names the
offending field for a genuine array-of-objects property; `--nrows`
confirmed to bound the kept row count on the `FeatureCollection` path.
Also verified as behavior-preserving for every already-shipped format:
`diff` confirmed byte-identical inline SQL output against the pre-
Phase-23 binary across the entire fixture corpus (GeoJSON itself
excluded, since this phase is exactly what changes its own output).
Clean across default/`geojson`/`full`, matching each one's own
established baseline exactly.

Phase 22's own three tests that used GeoJSON as their "still genuinely
unsupported format" example moved to vCard instead, gated behind
`--features vcard` - the same one-hop-forward shuffle repeats itself
again, landing this time on the first of the three formats this tier's
own roadmap already flagged as needing genuinely new design (vCard/
iCalendar/MBOX's shared repeated-property pooling mechanism, a different
shape from JSON's array pooling).

**Phase 24: vCard - the thirteenth format in the recursively-nested,
JSON-bridge tier, and confirmation that this tier's design generalizes
even to a format using a genuinely different pooling mechanism than
every prior format's own array-literal pooling.** vCard's own profiling
reader (`columns_from_vcard`) already bridges through
`vobject_support::insert_pooling` - the same repeated-property pooling
this project's own INI reader already established for a repeated key -
building one `JsonValue::Object` per `BEGIN:VCARD`/`END:VCARD` block,
with a repeated property (multiple `EMAIL`/`TEL` lines) pooled into a
`JsonValue::Array` of scalars. That's the exact same
`JsonValue::Object`-with-`JsonValue::Array`-values shape JSON's own array
pooling already produces, so despite arriving via a structurally
different mechanism (repeated *keys* in a flat property list, not a
JSON array literal), `json_extract_value_for_sql`/
`json_inline_blocking_column`/`json_bridge_columns_and_mode` all carry
over completely unchanged - the ninth format in a row to need zero
changes to the shared functions. `vcard_support::stream_vcard_rows_for_sql`
is a thin wrapper re-parsing each vCard block via the reader's own
existing block-scanning logic and folding the result into
`json_emit_row_for_sql`, always records mode (a vCard file has no
top-level-scalar/top-level-array shape the way JSON/YAML/TOML/
MessagePack/CBOR do - every block is a genuine object by construction,
the same simplicity BSON/HAR's own single-shape formats already
demonstrated). `--nrows` uses `sink.done` to stop reading further blocks
once the limit is reached, matching vCard's own profiling reader's real-
I/O-bounding convention (checked before each block is read) rather than
dBase's decode-always convention.

vCard is also the first format in this tier confirmed to be structurally
incapable of producing the one-to-many "array of objects" shape the
upfront blocking check exists to catch: every property vCard's own
grammar defines pools to a scalar (a string value), never an object, so
`json_inline_blocking_column`'s `Vec<struct>`/mixed-scalar-and-object
check can never fire for a genuine vCard file - there is no meaningful
"vCard rejects a blocking column" test to write here, unlike every other
format in this tier so far, and this is a real, disclosed property of
the format rather than a gap in test coverage.

Verified against a real, installed SQLite build with **no separate load
step**: `sample.vcf --output-format sql --load-into sqlite:...` loaded
its own two real contacts correctly; `edge_vcard_folding_and_escapes.vcf`
(a real, already-committed fixture with a genuinely repeated `EMAIL`
property, RFC-fold-continued `NOTE` text, and comma-escaping in `ADR`)
confirmed the pooled property renders as real JSON-array text
(`'["primary@example.com","secondary@example.com"]'`), matching every
other format's own pooled-array convention in this tier exactly;
`--nrows 1` confirmed to bound the kept row count via the real-I/O-
bounding path. Also verified as behavior-preserving for every already-
shipped format: `diff` confirmed byte-identical inline SQL output
against the pre-Phase-24 binary across the entire fixture corpus (vCard
itself excluded, since this phase is exactly what changes its own
output). Clean across default/`vcard`/`full`, matching each one's own
established baseline exactly.

Phase 23's own three tests that used vCard as their "still genuinely
unsupported format" example moved to iCalendar instead, gated behind
`--features icalendar` - the same one-hop-forward shuffle repeats itself
again, landing this time on the second of the three formats this tier's
own roadmap flagged as needing genuinely new design - vCard's own
zero-shared-function-changes result is a real, positive data point for
iCalendar too, though iCalendar's own component-stack scoping (a
`VALARM`/`VTIMEZONE` property must never leak into an enclosing
`VEVENT`/`VTODO` record) is a real structural difference vCard didn't
have to consider, so it still gets its own fresh verification rather
than being assumed identical.

**Phase 25: iCalendar - the fourteenth format in the recursively-nested,
JSON-bridge tier, and confirmation that vCard's own zero-shared-function-
changes result generalizes to its sibling format too.** iCalendar's own
profiling reader (`columns_from_ical`) already bridges through the same
`vobject_support::insert_pooling` mechanism vCard's own reader uses -
one record per `BEGIN:VEVENT`/`BEGIN:VTODO`...`END:` block, each
property pooled into a plain `json_support::Map` exactly like a vCard
block is - so `json_extract_value_for_sql`/`json_inline_blocking_column`/
`json_bridge_columns_and_mode` all carry over completely unchanged, the
tenth format in a row (counting vCard) to need zero changes to the
shared functions. `ical_support::stream_ical_rows_for_sql` is a
mechanical mirror of `columns_from_ical`'s own component-stack scanning
loop, with the one real structural piece this format needed that vCard
didn't: a property only ever folds into the innermost open component's
`json_support::Map` if a `VEVENT`/`VTODO` is genuinely what's currently
open (`stack.last_mut()` resolving to `Frame::Record`) - a nested
`VALARM`/`VTIMEZONE`/any other component this reader doesn't turn into
its own records pushes a `Frame::Other` onto the same stack instead, so
its own properties are silently skipped by the row-source's identical
`match stack.last_mut()` dispatch rather than ever leaking into an
enclosing event/todo's row - the exact same isolation the profiling
reader's own stack already provides, reused unchanged rather than
re-derived. Always records mode (iCalendar has no top-level-scalar/
top-level-array shape). `--nrows` uses `sink.done` for real-I/O-bounding,
matching `columns_from_ical`'s own real-I/O-bounding behavior including
its own disclosed exception (an enclosing `VCALENDAR`/still-open
component is legitimately left on the stack once a `--nrows`-driven stop
fires, so the "is anything left unterminated" check is skipped in
exactly that case, on both passes).

Verified against a real, installed SQLite build with **no separate load
step**: `sample.ics --output-format sql --load-into sqlite:...` loaded
its own two real events correctly, with its own genuinely nested
`VALARM` (`TRIGGER`/`ACTION` properties) confirmed - by querying the
resulting table's own schema directly - to produce no `TRIGGER`/`ACTION`
columns at all, proving the component-stack scoping holds on the SQL
row-source exactly as it already does for profiling;
`edge_icalendar_vtodo_and_folding.ics` (a real, already-committed
fixture with a `VTODO` component, RFC-fold-continued `DESCRIPTION` text,
and its own nested `VALARM`) confirmed the identical isolation for the
`VTODO` case; `edge_icalendar_multiple_vcalendar_blocks.ics` (two
independent, concatenated `VCALENDAR`/`VEVENT` blocks in one file)
confirmed both events are read correctly as two records, proving the
stack-based scanner has no state that incorrectly persists across a
`VCALENDAR` boundary; `--nrows 1` confirmed to bound the kept row count
via the real-I/O-bounding path. Also verified as behavior-preserving for
every already-shipped format: `diff` confirmed byte-identical inline SQL
output against the pre-Phase-25 binary across the entire fixture corpus
(iCalendar itself excluded, since this phase is exactly what changes its
own output). Clean across default/`icalendar`/`full`, matching each
one's own established baseline exactly.

Phase 24's own three tests that used iCalendar as their "still genuinely
unsupported format" example moved to MBOX instead, gated behind
`--features mbox` - the same one-hop-forward shuffle repeats itself
again, landing this time on the last format in this entire tier.

**Phase 26: MBOX - the fifteenth and FINAL format in the recursively-
nested, JSON-bridge tier, completing this entire "extend --sql-mode
inline to every format" campaign.** MBOX's own profiling reader
(`columns_from_mbox`) doesn't bridge through `vobject_support` at all -
it's an independent, hand-rolled RFC 822 parser (`MessageBuilder`) - but
its own repeated-header pooling (a repeated `Received:` line pools into
a `JsonValue::Array` via `Map::get_mut`, matching this project's INI
reader's own repeated-key convention rather than reusing
`vobject_support::insert_pooling` directly) still produces exactly the
same `JsonValue::Object`-with-array-values shape every prior format's
own pooling mechanism already does, so `json_extract_value_for_sql`/
`json_inline_blocking_column`/`json_bridge_columns_and_mode` all carry
over completely unchanged - the eleventh format in a row (counting
vCard/iCalendar) to need zero changes to the shared functions. The one
genuinely new design question this format raised - how the message body
becomes a column, since MBOX has no vCard/iCalendar equivalent to "just
another pooled property" - resolved to the simplest possible answer once
`MessageBuilder::finish` was actually read: the body is already just one
more plain scalar string field (`"body"`) in the same map every header
lands in, with nothing structurally different about it at all -
`json_emit_row_for_sql` needed no special-casing whatsoever.
`mbox_support::stream_mbox_rows_for_sql` is a mechanical mirror of
`columns_from_mbox`'s own envelope-boundary (`"From "` after a blank
line, per RFC 4155) scanning loop, folding each completed
`MessageBuilder::finish()` map into `json_emit_row_for_sql`. Always
records mode (MBOX has no top-level-scalar/top-level-array shape).
`sink.done` reproduces `columns_from_mbox`'s own real-I/O-bounding early
stop exactly, including discarding a message that was only just started
when the cutoff fires, matching the profiling reader's identical
behavior at that boundary.

Verified against a real, installed SQLite build with **no separate load
step**: `sample.mbox --output-format sql --load-into sqlite:...` loaded
all three of its real messages correctly, `body` included as a plain
text column; `edge_mbox_repeated_and_folded_headers.mbox` (a real,
already-committed fixture with a genuinely repeated, RFC-fold-continued
`Received:` header) confirmed the pooled header renders as real
JSON-array text, matching every other format's own pooled-array
convention in this tier exactly - checked directly against the loaded
database, not just the generated text; `edge_mbox_crlf_line_endings.mbox`
confirmed genuine CRLF line endings decode identically to the LF-only
fixtures; `--nrows 2` confirmed to bound the kept message count via the
real-I/O-bounding path, discarding the third message entirely rather
than reading and decoding it first. Also verified as behavior-preserving
for every already-shipped format: `diff` confirmed byte-identical inline
SQL output against the pre-Phase-26 binary across the entire fixture
corpus (MBOX itself excluded, since this phase is exactly what changes
its own output). Clean across default/`mbox`/`full`, matching each
one's own established baseline exactly.

Phase 25's own three tests that used MBOX as their "still genuinely
unsupported format" example moved to Parquet instead, gated behind
`--features parquet` - the last hop of this particular shuffle, since
every format in this campaign's own three-tier scope is now inline-
supported. Parquet (and its Arrow IPC/Feather sibling) bridge their own
nested Struct/List/Map columns through a genuinely different mechanism
(Arrow's own JSON writer producing a `serde_json::Map` shape - see the
Architecture section's own Parquet/Arrow IPC entry) than any of the
three tiers this campaign covers, and were never named in any of the
three tiers' own format inventories from the start - extending inline
mode to them would be its own separately-scoped design effort (a fresh
row-source built on top of Arrow's `RecordBatch` type rather than
`json_support::Value`), not a natural fourth phase of this tier.

**With Phase 26, the entire recursively-nested, JSON-bridge tier as
originally scoped is done**: JSON, YAML, TOML, MessagePack, CBOR, Avro,
XML, BSON, plist, JSON5/JSONC, HAR, GeoJSON, vCard, iCalendar, and MBOX
all support `--sql-mode inline`, completing every format across the
three tiers this campaign's own roadmap originally named (the flat,
fixed-column tier from Phase 1; the multi-table tier from Phase 9; and
this recursively-nested tier from Phase 13). Parquet and Arrow IPC/
Feather were disclosed as the two remaining out-of-scope formats at that
point - not because extending inline mode to them was impossible, but
because their own nested-column bridge (Arrow's own `RecordBatch` type)
looked, at the time, like a genuinely different mechanism from
`json_support::Value`.

**Phases 27-28: Parquet and Arrow IPC/Feather - the true final two
formats, added in a follow-up pass once that "genuinely different
bridge" assumption was checked directly against this reader's own
current source rather than left as an inherited scope boundary.** By
the time this pass ran, both readers' own multi-session hand-roll
campaign (see the Dependency footprint section) had already moved well
past that original assumption: `parquet_support::decode_row_group_nested`
already produces one real `JsonValue::Object` per row - covering flat
scalars and nested Struct/List/Map columns together, in the same row -
built for this reader's own nested-column reconstruction work, entirely
unrelated to this SQL campaign. That meant Parquet's own bridge
*already was* the identical `json_support::Value` shape every other
format in this tier already uses; the "different mechanism" boundary
that excluded it from the original three-tier scope no longer reflected
the reader's own current architecture. Checking Arrow IPC found the
opposite structural detail but the identical practical answer: its own
production path is column-oriented end to end (`read_arrow_ipc_file_
columns_streaming`, built for that reader's own performance reasons),
so there was no existing per-row decoder to reuse directly - but
transposing its own already-decoded columns back into row objects
(the identical transpose `decode_record_batch`, this module's own
`#[cfg(test)]`-only sibling, already does for its own Streaming-format
test coverage) is a small, mechanical piece of new code, not a
redesign, and the result is the same `JsonValue::Object` shape too.

`parquet_support::stream_parquet_rows_for_sql` always calls
`decode_row_group_nested` regardless of whether a given file's schema
happens to be fully flat (unlike `profile_parquet_file`'s own "flat vs.
nested" fast-path split, which exists purely as a column-major decode
optimization for the *profiling* pass - a second full pass over the
file for SQL generation has no equivalent win to chase), folding each
row into `json_emit_row_for_sql`. `arrow_ipc_support::stream_arrow_ipc_
rows_for_sql` transposes each `RecordBatch`'s own decoded columns
(`decode_record_batch_columns`) into one `JsonValue::Object` per row via
the same `push_unique`-based transpose its own test-only sibling already
uses, driven by the `Seek`-based streaming reads (`resolve_dictionaries_
streaming`/`read_block_bytes`) the production profiling path already
uses rather than a whole-file-resident buffer. Both are always records
mode (neither format has a bare top-level-scalar/array shape), and both
needed **zero changes** to `json_extract_value_for_sql`/`json_inline_
blocking_column`/`json_bridge_columns_and_mode` - the fourth and fifth
structurally distinct bridge mechanisms this tier has now confirmed
generalize cleanly (after JSON's own array pooling, vCard/iCalendar's
repeated-property pooling, and MBOX's independent header pooling). A
Parquet Map column's own `Vec<{"key","value"}>` reconstruction (this
reader's own deliberate choice, since a Map key isn't always a string -
see `ReaderNode`'s own doc comment) and a genuine Arrow IPC array-of-
structs column are both exactly the `Vec<struct>` shape `json_inline_
blocking_column` already exists to catch, so either correctly triggers
the same disclosed error every other array-of-objects column in this
tier already does - the format's own real one-to-many shape surfacing
exactly where it should, not a gap. `sink.done` bounds real I/O for both
readers by checking it before reading the next row group's (Parquet) or
record batch's (Arrow IPC) own bytes from disk, matching each reader's
own existing real-I/O-bounding granularity from its profiling path.

Verified against a real, installed SQLite build with **no separate load
step**: `sample.parquet --output-format sql --load-into sqlite:...`
loaded its own real, fully-flat schema correctly, including a genuine
missing `age` value landing as `NULL`; a hand-built fixture
(`edge_parquet_sql_inline_flat.parquet`, generated with `pyarrow` -
a pooled scalar array including a genuinely empty one, and a nested
struct that's `None` for one row) confirmed the nested path flattens
and pools identically to every other format in this tier, with the
`None` struct correctly forcing both of its own children to `NULL`
(the same ancestor-missing_pct fix Avro's own Phase 17 already
established, applying unchanged here since it operates purely on
`ColumnProfile` names); `nested_types.parquet`'s own real Map column
(`attributes`) confirmed the disclosed blocking error fires and names
it correctly; a hand-built multi-row-group fixture confirmed `--nrows`
correctly spans a row-group boundary. `type_detection.arrow --output-
format sql --load-into sqlite:...` loaded correctly; `edge_arrow_
nested_types.arrow`'s own real nested struct and pooled array confirmed
the same flattening/pooling/null-propagation behavior; every one of
this reader's own already-committed edge fixtures (dictionary encoding
with and without nulls, LZ4/Zstd-compressed batches including the
genuine multi-block LZ4 cross-block-back-reference fixture, Duration/
Interval/Time-unit/View/ListView/RunEndEncoded/Union columns) rendered
correctly through the new row-source with zero decode failures; a new
hand-built fixture (`edge_arrow_sql_inline_array_of_objects.arrow`, a
`List<Struct>` column) confirmed the disclosed blocking error fires and
names the offending field; a hand-built multi-batch fixture confirmed
`--nrows` correctly spans a `RecordBatch` boundary. Also verified as
behavior-preserving for every already-shipped format: `diff` confirmed
byte-identical inline SQL output against the pre-Phase-27/28 binary
across the entire fixture corpus (Parquet/Arrow IPC fixtures excluded,
since this phase is exactly what changes their own output - including
`edge_sniff_parquet_no_ext`, a real, extensionless, content-sniffed
Parquet file whose own inline-SQL output correctly changed from a
staging-mode fallback to real inline `INSERT`s, the identical shape
every other format's own graduation out of "unsupported" already
produced). Clean across default/`parquet`/`full`, matching each one's
own established baseline exactly.

**With Phases 27-28, every `InputFormat` variant this project's CLI can
ever dispatch to now supports `--sql-mode inline`** - the "extend
`--sql-mode inline` to every format" campaign is now complete in the
fullest possible sense, not just complete relative to its own originally
scoped three tiers. The four "still genuinely unsupported format"
placeholder tests that had shuffled forward once per phase throughout
this entire campaign (`sql_output_inline_mode_falls_back_to_staging_
for_an_unsupported_format` and its three siblings) are retired rather
than shuffled again - there is no format left for them to point at.
Their own underlying fallback/validation logic in `render_sql`/
`run_single_file` stays in the code unchanged, since it remains the
correct, defensive behavior should a future new format ever be added
without also wiring up its own inline-mode row-source in the same
phase (this project's own "one format at a time, fully verified"
precedent for adding a *new* format in the first place) - there simply
isn't a fixture that can prove that path today, with every currently-
shipped format already covered.
