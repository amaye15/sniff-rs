## Lakehouse table formats (`sniff-rs` on a Delta Lake or Apache Iceberg table)

`--features delta` teaches this tool to recognize a Delta Lake table -
auto-detected directly from the *input path being a directory* that
contains a `_delta_log/` subdirectory with at least one real commit file
(`is_delta_table_dir`, checked structurally: a 20-zero-padded-digit
filename followed by `.json`, so a directory that merely happens to have
an unrelated `_delta_log` subfolder is never misdetected) - never from an
extension or `--format`, since a Delta table has no file extension of its
own at all. This check itself is always compiled, regardless of whether
`--features delta` is enabled, specifically so a build without the
feature still recognizes a real Delta table and gives the same
actionable "rebuild with --features delta" error every other optional
format already gives, rather than silently falling through to ordinary
directory-batch mode and profiling the log's own JSON commit files and
the table's Parquet data files as a pile of unrelated documents.

**No new binary format needed at all - this is pure orchestration on top
of two readers this project already hand-rolled.** A Delta table's
transaction log (`_delta_log/*.json`) is plain, newline-delimited JSON -
this project's always-on core `json_support` parser already reads it -
and its data files are exactly the Parquet this tool already reads.
Resolving "what does this table actually look like right now" means
replaying every commit in version order: the *latest* `metaData` action
names the table's current schema (an embedded Spark-JSON schema string,
`{"type":"struct","fields":[{"name":...,"type":...},...]}`, parsed with
the same core JSON parser a second time) and which of its columns are
partition columns; every `add` action names a data file that's part of
the table as of that commit (plus that file's own fixed `partitionValues`
- Delta's Hive-style partitioning convention means a partition column's
value is never physically stored inside the Parquet file's own content,
only in the log/directory name); every `remove` names one that no longer
is. The live file set is exactly "every `add`ed path that hasn't since
been `remove`d" - `resolve_delta_log` folds this down to one final
`DeltaTableState` (a schema plus a live-files map) with a single pass
over every commit file, in order.

Once the live set is known, every live Parquet file's own rows are
folded into **one shared set of per-column accumulators** - the same
`ColumnAccumulatorState` engine every other flat reader (CSV, SQLite,
the Excel family, ...) already trusts, driven here by a genuine multi-
file row stream instead of one file's own sequential records, via a new,
small `parquet_support::stream_parquet_rows` primitive (a plain-callback
row-decode loop, added specifically for this feature rather than
refactoring the already-shipped, already-verified SQL-generation row-
source it sits next to - the same "controlled duplication, zero risk to
an already-trusted path" tradeoff this project already accepts elsewhere,
e.g. the two independently-scoped XML parsers). A partition column's own
fixed value is resolved once per file (not once per row - it's the same
value for every row in that file, the entire point of Hive-style
partitioning) and fed into that column's own accumulator for every row;
every other column's value comes from the row's own decoded Parquet
content, looked up by name. A Delta table with 5+ numeric values in a
column gets the identical min/max/mean/median/percentile suite the rest
of this project's `numeric_stats` work already established - this
feature needed zero new code for that, since it reuses the exact same
accumulator.

**`--nrows` bounds the whole table's row count across every live file
combined**, not each file independently - stopping (and skipping any
further live files entirely) the instant enough rows have been folded
in. `--output-format md/json/json-schema` all work normally, rendering
the merged result as one table named after the directory's own basename,
the same "one file, one table" convention a single CSV file's own
default naming already has. `--output-format sql` started as a disclosed
error and now works for both Delta and Iceberg, in both modes: inline
mode re-resolves the table (`stream_delta_rows_for_sql`/
`stream_iceberg_rows_for_sql`) and replays every live file's rows -
partition values, column mapping, deletion vectors, position and
equality deletes, field-id projection, and `--nrows` across files all
applied exactly as in profiling - through the same JSON-bridge
extractor Parquet uses, so a nested column flattens into its dotted
sub-columns and an array of structs is the usual disclosed blocking
error. `--load-into` works too (verified by loading all six committed
Delta/Iceberg fixtures into a real SQLite and reading them back).
Staging mode's load hint names DuckDB's `delta_scan`/`iceberg_scan`.
`--combine`/`--output-dir`/`--format`/`--widths`/`--delimiter`/
`--skip-rows` are all rejected too, each with its own specific reason
(a Delta table is already exactly one logical table, has no delimiter or
column widths to override, and its format can't be overridden since it's
never guessed at from content in the first place).

**Disclosed scope, not silently assumed complete** - the same "confident
common case, disclosed gap" boundary this project draws everywhere else
(LZO compression, old-style BIFF2-5 `.xls`, SAS7BDAT's non-Latin-1/
Windows-1252 encodings):

- **A schema field whose own type is a nested struct/array/map** used to
  fold through the scalar-stringification fallback as one opaque string.
  A later pass flattens it: `LakehouseColumn` (shared by Delta and
  Iceberg) sends a flat column to `ColumnAccumulatorState` and a nested
  one to `JsonPathAccumulator`, the recursive engine every nested format
  uses, so `address` gets `address.city`/`address.zip` sub-columns and a
  list pools into `Vec<T>`; the column itself keeps its declared type
  (`struct`/`array`/`map`) as `current_type`. Verified with a `deltalake`-
  written table (`edge_delta_nested`) against `deltalake`'s own read.
- **Apache Iceberg is now supported too, as its own follow-up phase** -
  see this section's own dedicated Iceberg write-up further down for
  the full design (its own genuinely different, multi-hop metadata
  chain) and disclosed scope boundary.

**A follow-up pass closed the three gaps originally disclosed here**
(checkpoint files, column mapping, deletion vectors), prompted by a
direct "handle any sort of gaps, this should be 100% rock solid" request
rather than a specific table that needed one of them:

- **Checkpoint files are now read.** `resolve_delta_log` looks for a
  usable checkpoint before replaying any JSON commit at all -
  `_last_checkpoint` (the sidecar JSON a real writer maintains,
  `{"version": N, "parts": P}`) first, falling back to a plain directory
  scan for the highest-versioned checkpoint file(s) actually present if
  that sidecar is missing, unreadable, or names files that don't exist.
  Single-part (`<20-digit version>.checkpoint.parquet`) is resolved
  robustly (verified present before being trusted); multi-part
  (`<version>.checkpoint.<part>.<total>.parquet`) is best-effort -
  whatever parts of that version are actually found, in part order, even
  if the set turns out incomplete. A checkpoint's own rows are read via
  the same `parquet_support::stream_parquet_rows` primitive every live
  data file already goes through - a checkpoint file is, after all,
  just another Parquet file - with exactly one of its own `add`/`remove`/
  `metaData`/`protocol`/`txn`/`domainMetadata`/`sidecar` nested-struct
  columns non-null per row (confirmed directly against a real
  `deltalake`-generated checkpoint file's own schema, not assumed from
  the spec's prose). A new shared `apply_action` function is the single
  place both a JSON commit line's own action (a native JSON object) and
  a checkpoint row's own action (the same actions, just physically
  encoded as sibling Parquet struct columns instead) fold through, so
  the two encodings can never drift into two independently-maintained
  interpretations of what an action means. After a checkpoint's own rows
  are replayed, only `_delta_log/*.json` commits strictly *newer* than
  that checkpoint's version are replayed on top - exactly matching the
  real production shape where older commits have since been log-cleaned
  away and only the checkpoint plus a handful of recent commits remain
  on disk.

  **A genuine structural subtlety was found and handled, not assumed
  away**: `add.partitionValues`/`metaData.configuration` (Parquet
  `map<string,string>` fields) decode as a native JSON *object* from a
  JSON commit line, but as a JSON *array* of `{"key":..., "value":...}`
  objects when the identical logical field is read out of a checkpoint
  Parquet row instead - this project's own hand-rolled Parquet reader
  reconstructs a Map column this way (see `ReaderNode`'s own doc
  comment), confirmed directly against a real checkpoint file's own
  decoded shape via `pyarrow`, not assumed. A new `normalize_string_map`
  helper handles both shapes in the one place that needs to, so nothing
  downstream of it ever has to know which shape it actually got.

- **`delta.columnMapping.mode` is now resolved.** Each schema field's own
  `metadata."delta.columnMapping.physicalName"` (always a plain, native
  JSON object regardless of source - `schemaString` is always literal
  embedded JSON text, whether it came from a JSON commit or a checkpoint
  Parquet row's own string column, so this one field never has the dual-
  shape problem above) is resolved once, at schema-parse time, into a new
  `DeltaField::physical_name` - the name actually looked up in a live
  data file's own decoded Parquet row - while `DeltaField::name` (the
  logical name) is still what's reported in the output. A table that's
  never gone through column mapping has `physical_name == name`
  automatically (the field simply isn't present), so this closes the gap
  with zero behavior change for the overwhelmingly common case.

- **Deletion vectors started as a loud refusal and are now applied.**
  `deletion_vector_rows` decodes an `add` action's `deletionVector`: an
  inline one (`storageType` `i`, Z85 text) or a file-backed one (`u`: a
  prefix plus a Z85-encoded UUID naming `<prefix>/deletion_vector_<uuid>
  .bin`; `p`: a path), whose record at `offset` is a big-endian size, the
  bitmap, and a big-endian CRC-32 that's checked. The bitmap is a
  `RoaringBitmapArray` (magic 1681511377, a u64 count, then a u32 key and
  a portable 32-bit Roaring bitmap per bucket - array, bitmap, and run
  containers all read), and its members are row positions skipped as the
  file streams; `--nrows` counts rows left after deletion. No available
  tool writes deletion vectors (delta-rs rewrites files instead), so
  `edge_delta_deletion_vectors` is hand-built to the protocol with
  pyroaring bitmaps - two vectors in one file under a prefix directory
  and one inline - and checked against delta-rs's own
  `DeltaTable.deletion_vectors()`, which reads the same rows as deleted.
  Z85 is checked against ZeroMQ RFC 32's own test vector, and a Roaring
  unit test covers run and bitmap containers. A corrupt vector fails its
  CRC check with an error naming the data file.

Verified against real, `deltalake`-generated tables throughout, not just
reasoned about: a real 6-commit table with a real checkpoint created at
version 4 (`DeltaTable.create_checkpoint()`), with every commit *older*
than the checkpoint then deleted from disk (simulating real log
retention) - the reader still resolves all 6 rows correctly, matching
`deltalake`'s own read exactly, while the pre-checkpoint-support binary
fails outright on the identical table with "no metaData action found",
confirming the checkpoint path is genuinely exercised, not just present
and unused. `tests/fixtures/edge_delta_table_with_checkpoint` commits
this exact scenario as a permanent fixture. Column mapping was verified
against a hand-built table (real Parquet columns physically named
`col-<uuid>-...`, resolved back to their real logical names purely from
schema metadata - `tests/fixtures/edge_delta_table_column_mapping`), and
deletion-vector rejection against a hand-built `add` action carrying a
real `deletionVector` struct, both locked in as committed integration
tests. Clean across default/`parquet`/`delta`/`full`, matching each
build's own established clippy baseline exactly, with zero new findings -
confirmed identical to unmodified `main` via `git stash`. `diff` confirmed
byte-identical output against the pre-change binary on `edge_delta_table`
(the no-checkpoint case), proving this was a pure addition, not a
behavior change for every table that doesn't need any of these three.

**A follow-up pass added six more real, committed edge-case fixtures**,
prompted directly by a "make sure this works 100%" request rather than
any specific gap found in the closure above - each targets one real
production shape or boundary condition the original verification hadn't
exercised yet, not just a restatement of the happy path:

- **`edge_delta_checkpoint_with_remove_tombstones`** - a real `deltalake`
  `overwrite` write (which emits `remove` tombstones for the replaced
  files in the *same* commit as the replacement's own `add`) followed by
  a real checkpoint. Inspecting the checkpoint's own decoded rows
  directly (not assumed) confirmed `deltalake`'s own checkpoint writer
  genuinely retains those `remove` rows as real rows in the checkpoint
  Parquet file, rather than only ever emitting `add` rows for what's
  still live - proving `apply_checkpoint_row` correctly folds a
  checkpoint's own `remove` rows the same way a JSON commit's `remove`
  action already does, not just its `add` rows.
- **`edge_delta_checkpoint_stale_last_checkpoint`** - a real checkpoint
  with its own `_last_checkpoint` sidecar hand-corrupted to name a
  nonexistent version (99), proving `find_checkpoint`'s own directory-
  scan fallback genuinely fires and resolves the real checkpoint rather
  than either erroring or silently reading zero rows.
- **`edge_delta_multipart_checkpoint`** - a real 4-row `deltalake` table
  whose single-part checkpoint was split by hand (via `pyarrow`, since no
  tool available in this environment can force `deltalake` itself to
  write a genuine multi-part checkpoint at test scale) into two real
  `<version>.checkpoint.<part>.<total>.parquet` files, with
  `_last_checkpoint` updated to declare `"parts": 2` - proving every part
  is actually read, not just the first.
- **`edge_delta_column_mapping_with_partition`** - column mapping and
  Hive-style partitioning in the *same* table, proving the two features
  compose correctly rather than one silently overriding the other's own
  lookup path.
- **`edge_delta_deletion_vector_among_multiple_files`** - two live files,
  only one carrying a `deletionVector`, proving the refusal names the
  *actual* offending file rather than just the first live file the reader
  happens to walk.
- **Iceberg's `edge_iceberg_position_delete_multi_file`** and
  **`edge_iceberg_v1_table`** - see the Iceberg section's own write-up
  further down.

Every one of the five Delta fixtures above is a committed integration
test (`delta_table_checkpoint_correctly_excludes_files_named_in_remove_
tombstones`, `delta_table_falls_back_to_a_directory_scan_when_last_
checkpoint_names_a_missing_version`, `delta_table_reads_every_part_of_a_
multi_part_checkpoint`, `delta_table_resolves_column_mapping_and_
partitioning_together`, `delta_table_names_the_correct_file_among_
several_when_only_one_carries_a_deletion_vector`), each independently
verified against real values before being hardcoded. `src/lib.rs` itself
was untouched by this pass - every one of these is new test coverage
locking in behavior the prior pass's own implementation already had,
confirmed by every test passing on the first run against the unmodified
reader.

**Verified against a real, independent implementation, not just self-
consistency**: `deltalake` (the official delta-rs Python package, a
genuinely separate Rust/Python codebase from this project's own reader)
was used to both generate the committed test fixture
(`tests/fixtures/edge_delta_table` - two Hive-style partitions, a
genuinely missing value in two different columns) and to independently
read it back (`DeltaTable(...).to_pandas()`) for cross-checking every
expected value before it was hardcoded into a test - not assumed correct
from this reader's own output. A second, manually-exercised scenario (not
committed, since it needs the `deltalake` package to construct) confirmed
multi-commit `add`/`remove` folding against a real table: overwriting a
table's data (a real `deltalake` `mode="overwrite"` write, which emits a
`remove` for every old file and `add` for every new one in the *same*
commit) correctly excluded the old, now-`remove`d files - still
physically present on disk, exactly like a real un-VACUUMed table - from
the profiled result, with every resulting value (row count, per-column
min/max/mean) matching `deltalake`'s own read of the same post-overwrite
table exactly. Also verified: a directory whose only relationship to
Delta is an incidentally-named `_delta_log` subfolder with no real commit
files in it falls through cleanly to ordinary directory-batch mode
(a committed regression test, unconditional - `is_delta_table_dir`'s own
structural check is always compiled); every rejected-flag combination
(`--output-format sql`, `--combine`, `--load-into`) fires its own
specific, actionable error; and the "not compiled in" error fires
correctly on a build without `--features delta`. Clean across
default/`parquet`/`delta`/`full`, matching each build's own established
clippy baseline exactly (`delta` requiring `parquet` transitively, the
same way `orc`'s own LZ4 codec reuse already does, per Cargo.toml's own
`delta = ["parquet"]`).

### Apache Iceberg (`--features iceberg`)

Auto-detected the same way Delta is - directory *structure*, not an
extension or `--format` - via `is_iceberg_table_dir`: a `metadata/`
subdirectory containing at least one file ending in `.metadata.json`.
Deliberately a weaker structural check than Delta's own 20-digit-
filename requirement, because Iceberg's own metadata-file naming is
genuinely implementation-defined and this project found two real,
different conventions in active use - confirmed directly against a
real table written by `pyiceberg` (Apache Iceberg's own Python
implementation), not assumed from the spec's prose, which leaves this
detail open on purpose: Spark/Hive-catalog writers use `v<N>.metadata
.json` (usually paired with a `version-hint.text` sidecar naming the
current version); `pyiceberg` uses `<N>-<uuid>.metadata.json` with no
version hint at all. `find_latest_metadata_file` handles both with one
rule - extract the leading run of decimal digits (after an optional
leading `v`) from each candidate filename and take the one with the
highest number - so this reader never needs `version-hint.text` even
when a real table happens to have one.

**A genuinely different, multi-hop resolution chain from Delta's single
flat JSON commit log, but converging on the identical end goal**: the
current `metadata.json` is already a complete, self-contained snapshot
of the table's own state (no replay needed, unlike Delta) - it directly
names the table's current schema (`format-version` 2's own `"schemas"`
array, resolved by `"current-schema-id"`; `format-version` 1's single
top-level `"schema"` object otherwise) and a `"current-snapshot-id"`.
That snapshot's own entry in the same file's `"snapshots"` array names a
**manifest-list** file (Avro) - each of *its* entries names a **manifest**
file (also Avro) - each of *its* entries names one live (or no-longer-
live) data file. No new binary format needed anywhere in this chain:
the metadata file is plain JSON (this project's always-on core
`json_support` parser), the manifest-list/manifest files are plain,
self-describing Avro (`avro_support`'s own existing generic per-record
decoder - a new, small `stream_avro_rows` primitive, mirroring `parquet_
support::stream_parquet_rows`'s own "controlled duplication, zero risk
to the already-shipped SQL row-source it sits next to" reasoning), and
the data files are exactly the Parquet this project already reads. Once
the live file set is resolved, every live file's own rows fold into the
identical `ColumnAccumulatorState` engine `delta_support` already
established - the genuinely new work in this feature is the resolution
chain itself, not a new way of reading rows.

**A real simplification versus Delta, confirmed against a real table
rather than assumed**: Iceberg's own "hidden partitioning" computes a
partition value from a *source column that's still physically present
in the data file* (via a transform like `identity`/`bucket`/`day`),
unlike Delta's Hive-style external partitioning, which never repeats a
partition column's value inside the Parquet content at all. Verified
directly with a real, identity-partitioned `pyiceberg` table
(partitioned on a `category` column, laid out on disk as `data/
category=a/...`/`data/category=b/...` - visually identical to Delta's
own directory convention) - `category` is still a genuine column in
each data file's own Parquet schema, confirmed by reading the raw file
with `pyarrow.parquet.ParquetFile` directly (bypassing `pyarrow`'s own
higher-level dataset API, which would otherwise silently re-derive the
column from the directory path itself and mask this exact question).
This means `iceberg_support`, unlike `delta_support`, needs **no
partition-column special-casing at all** - every column's value always
comes from the row's own decoded Parquet content, looked up by name.

**Disclosed scope, not silently assumed complete**, the same
"confident common case, disclosed gap" boundary `delta_support`'s own
write-up above already draws:

- **Equality-delete files started as a loud refusal and are now
  applied.** A manifest entry with `data_file.content == 2` names a
  Parquet file holding, for its `equality_ids` columns, the value
  combinations whose rows are deleted. Each is read into a set of key
  tuples (columns found by field id in the delete file's footer; every
  value rendered the way data rows are, so null matches null, as the
  spec says), and a data row is dropped when its values for those ids
  match - but only for data files whose data sequence number is lower
  than the delete's (spec, "Scan Planning"; an entry with no sequence
  number inherits its manifest's from the manifest list). pyiceberg 0.12
  can't write equality deletes, so the fixtures are hand-built on a real
  pyiceberg table: `edge_iceberg_equality_delete_applied` (delete at
  sequence 2 removes `id = 2`) and `_same_seq` (the same delete at the
  data file's own sequence 1 removes nothing); the original
  `edge_iceberg_equality_delete`, whose delete file doesn't exist, is now
  an error naming that file.
- **Only Parquet data files are read** - a live entry naming an ORC or
  Avro data file (both legal per the Iceberg spec, both formats this
  project can otherwise read on their own) is a clear, disclosed error
  naming the actual format, not a silent skip or a guess.
- **Schema evolution is followed by field id.** The current schema is
  still the only one reported, but each data file's columns are matched
  to it by the field id in the file's Parquet footer (Thrift
  `SchemaElement` field 9, now parsed; `parquet_support::
  top_level_field_ids`), the spec's "Column Projection" rule - so a file
  written before a rename feeds the renamed column, and a column whose
  id is no longer in the schema (dropped) is ignored. A file column with
  no id falls back to its name. Verified with a `pyiceberg` table renamed
  between two appends (`edge_iceberg_nested_renamed`): the renamed column
  reads all three rows, matching pyiceberg's own scan. Type widening
  needs nothing extra - `ideal_type` is re-derived from values anyway.
- **No catalog integration of any kind** - this only ever reads a table
  directly off the local filesystem by its own on-disk layout, the
  identical "no network, no catalog service" scope `delta_support`
  already has. A manifest naming a remote-storage path (`s3://`,
  `hdfs://`, ...) is a clear, disclosed error rather than an attempted,
  and inevitably failing, network read.
- **A nested struct/list/map schema field** flattens into sub-columns
  through the same `LakehouseColumn` Delta uses (it used to be one
  stringified value).

**A real, non-obvious fixture-portability problem was found and fixed
while building this feature's own committed test fixture, not assumed
away.** Unlike Delta's own `add.path` (already relative to the table
root), a real Iceberg writer's metadata/manifest-list/manifest files all
bake in *absolute* `file://` URIs at write time - genuinely non-portable
the moment the fixture is committed to a repository someone else checks
out to a different absolute path. Every absolute path was rewritten to a
path relative to the table's own root directory before committing
`tests/fixtures/edge_iceberg_table`: the metadata.json's own JSON text
via a plain string replace (safe - it's just text), but the manifest-
list/manifest Avro files needed a real re-encode via `fastavro` (reading
each with its own real, self-describing schema and rewriting with that
same schema) rather than a raw byte-level string replace, which would
have corrupted Avro's own length-prefixed string encoding the moment the
replacement path wasn't byte-identical in length to the original.
`resolve_file_uri`'s own relative-path fallback (join with the table's
root directory) - already needed for defensive handling of a
theoretical relative manifest reference, not originally written with
this in mind - turned out to be exactly what makes a relocated fixture
like this resolve correctly with no special-casing at all.

**A follow-up pass closed the position-delete half of this section's own
originally-disclosed "delete files and delete manifests aren't read" gap**
(the other half, equality deletes, stays a permanent, disclosed refusal -
see above), prompted by the same "handle any sort of gaps" request that
closed Delta's own checkpoint/column-mapping/deletion-vector gaps.
Position-delete files turned out to be exactly as tractable as that
section's own original scope note already predicted: a position-delete
file is itself an ordinary Parquet file with `file_path`/`pos` columns
naming which row offsets within a specific data file are deleted, so it
reads through the identical `parquet_support::stream_parquet_rows`
primitive every live data file already goes through - no new binary
format needed at all. `resolve_live_data_files` no longer skips a
manifest based on the manifest-*list* entry's own `content` field at all
(that field only distinguishes a v2 delete manifest from a data manifest
at the list level, but the real distinction - is *this specific entry*
live data, a position delete, or an equality delete - lives one level
deeper, on each manifest *entry's* own `data_file.content` field,
confirmed directly against a real `pyiceberg`-written table carrying
both a data manifest and a delete manifest in the same manifest list) -
every manifest is read regardless, and each entry is dispatched by its
own `content` value instead. A `content == 1` entry's own file is read
into a `PathBuf -> BTreeSet<i64>` map of deleted row positions per data
file; `resolve_iceberg_table_profiles` tracks each row's own 0-based
ordinal position as it streams a data file and simply never accumulates
one whose position is in that file's own deleted set - the row is
excluded exactly as if it had never existed in the table at all, neither
counted toward that column's own row total nor included in any sample.

**A real, non-obvious tooling gap was found while building this
feature's own test fixture, not assumed away**: `pyiceberg` 0.12 (the
version available in this environment) can *read* a table with position
deletes correctly at the manifest-planning level, but its own write path
can't actually *produce* a real position-delete file yet - confirmed
directly, not assumed: `table.delete()` prints "Merge on read is not yet
supported, falling back to copy-on-write" even with `write.delete.mode`
explicitly set to `merge-on-read`, and simply rewrites the whole data
file instead. With no real tool available to generate a position-delete
fixture directly, `tests/fixtures/edge_iceberg_position_delete` was
instead hand-assembled by re-encoding `pyiceberg`'s own *real* manifest/
manifest-list schema (read via `fastavro`, not guessed) with one added
entry naming a real, hand-written position-delete Parquet file - the
same "verify against a real schema/implementation, don't invent one"
discipline this project's every other hand-rolled reader already holds
itself to, just applied here to fixture construction instead of decode
logic. The result was cross-checked against `pyiceberg`'s own
`table.scan().plan_files()`, which correctly recognized the hand-built
delete manifest as structurally valid Iceberg and associated it with the
right data file (proving the fixture's own structure is genuinely spec-
correct, independent of this project's own reader) - though `pyiceberg`
0.12 doesn't yet *apply* a position delete when materializing rows
either (`to_pandas()`/`to_arrow()` both still returned every row), so the
actual excluded-row values were instead verified directly against the
real data file's own on-disk row order via `pyarrow.parquet.read_table`.

**One real mistake was made and caught before it shipped**, worth
recording since it's exactly the kind of thing this project's own
verification discipline exists to catch: an early draft of the fixture-
portability rewrite accidentally ran `python3 -m json.tool a.json
b.json` (that command's second positional argument is an *output* file,
not a second input) against two of `edge_iceberg_table`'s own already-
committed metadata.json files, silently overwriting one real snapshot's
worth of committed fixture data with a pretty-printed copy of the other.
Caught immediately by re-running the existing test suite (rather than
trusting the new work in isolation) and noticing `edge_iceberg_table`
itself had gone from 5 real profiled rows to 0 - `git status`/`git diff`
confirmed the exact accidental overwrite, and `git checkout --` restored
the file before anything was committed.

Verified against a real, independent implementation, not just self-
consistency, the same discipline `delta_support`'s own verification
already establishes: `pyiceberg` (Apache Iceberg's own Python
implementation, a genuinely separate codebase from this project's own
reader) was used to create the committed fixture, verify every expected
test value against its own `table.scan().to_pandas()` read before
hardcoding, and - manually, not committed, since it needs the real
package - exercise a real multi-snapshot append (confirming the second
snapshot's own manifest-list correctly references *both* the original
manifest and the new one, and that this reader's own row count/min/max/
mean match `pyiceberg`'s own post-append read exactly across 7 total
rows spanning two manifests) and a real identity-partitioned, multi-file
table (confirming the partition column resolves correctly with zero
special-casing, and that row/column stats match `pyiceberg`'s own read
exactly). Also verified: a table created but never written to (no
`current-snapshot-id` at all) correctly profiles as zero rows per column
rather than erroring; `--nrows` bounds the total row count across every
live file combined; a directory whose only relationship to Iceberg is an
incidentally-named `metadata` subfolder with no real `*.metadata.json`
file in it falls through cleanly to ordinary directory-batch mode (a
committed regression test, unconditional); every rejected-flag
combination (`--output-format sql`, `--combine`) fires its own specific,
actionable error; and the "not compiled in" error fires correctly on a
build without `--features iceberg`. The position-delete/equality-delete
closure above is verified the same way, with its own two committed
fixtures: `tests/fixtures/edge_iceberg_position_delete` confirms a real
deleted row (`id: 3`) is excluded from both the row count and every
sample, with the remaining 4 rows' own min/max/mean matching a direct
hand-check against the source data exactly; `tests/fixtures/
edge_iceberg_equality_delete` confirms the refusal fires and names the
real offending file rather than a generic message. `diff` confirmed
byte-identical output against the pre-change binary on `edge_iceberg_
table` (the no-deletes case), proving this was a pure addition. Clean
across default/`parquet`/`avro`/`delta`/`iceberg`/`full`, matching each
build's own established clippy baseline exactly, with zero new findings
(`iceberg` requiring both `avro` and `parquet` transitively, per
Cargo.toml's own `iceberg = ["avro", "parquet"]`).

**A follow-up pass added two more real, committed edge-case fixtures**,
the same "make sure this works 100%" request that also prompted Delta's
own five new fixtures above - `src/lib.rs` was untouched by this pass,
every one of these is new test coverage on the existing reader, not a
new fix:

- **`edge_iceberg_position_delete_multi_file`** - a real, two-append
  `pyiceberg` table (two independent data files, 3 rows each) with two
  hand-assembled position-delete files: one deleting one row from *each*
  data file together, and a second, separate delete file redundantly
  re-deleting the exact same row the first one already deleted - proving
  a delete spanning multiple data files resolves correctly, and that a
  genuinely redundant delete recorded twice across two different delete
  files doesn't double-count, error, or otherwise misbehave; it simply
  has no further effect the second time.
- **`edge_iceberg_v1_table`** - a real Iceberg format-version 1 table
  (`pyiceberg`, `properties={"format-version": "1"}`), whose manifest
  schema is genuinely different from every other committed Iceberg
  fixture: a v1 manifest's own `data_file` struct has no `content` field
  at all (confirmed directly by inspecting the real file's own Avro
  schema, not assumed), so this is the first fixture to actually exercise
  `resolve_live_data_files`'s `.unwrap_or(0)` default for a genuinely
  missing field rather than just a v2 field that happens to be `0`. It
  also exercises `parse_iceberg_schema`'s v1 fallback (a v1 metadata.json
  has no `"schemas"`/`"current-schema-id"` at all, only a single
  top-level `"schema"` object) against a real file rather than only the
  hand-built unit test that already covered this shape.

  **A real `pyiceberg` 0.12 write-path limitation was found while
  building this fixture, not assumed away**: `properties={"format-
  version": "1"}` at `create_table` time does make `table.format_version`
  correctly report `1`, and a subsequent `table.append(...)` does write a
  real manifest/manifest-list/data-file - but the commit never actually
  updates the table's own `metadata.json` with the new snapshot at all
  (confirmed directly: a *fresh* catalog/table reload in a separate
  process shows `snapshots: []` and `current-snapshot-id: None`, even
  though `table.scan().to_pandas()` returns real rows within the *same*
  script that just wrote them - an artifact of `pyiceberg`'s own
  in-process object state never having been correctly persisted, not a
  gap in this project's own reader). Since the manifest/manifest-list/
  data files `pyiceberg` itself already wrote are otherwise completely
  real, the fixture's own metadata.json has just the one missing
  snapshot pointer restored by hand (the snapshot id and manifest-list
  path both taken directly from the real files sitting right next to
  it, not invented) - verified correct by loading the patched metadata.
  json through `pyiceberg`'s own independent `StaticTable.from_
  metadata(...)` and confirming it reads the same 3 real rows, before
  ever trusting this project's own reader's output against it.
