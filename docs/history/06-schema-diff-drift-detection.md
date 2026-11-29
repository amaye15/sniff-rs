## Schema diff / drift detection (`sniff-rs diff`)

`sniff-rs diff <OLD> <NEW> [OUTPUT_PATH] [OPTIONS]` - this project's
**first CLI subcommand ever**, rather than a new flag on the existing
`<INPUT_PATH> [OUTPUT_PATH] [OPTIONS]` grammar. Detected as the literal
first positional argument being `diff`, before `Args::parse` (which
assumes the older grammar) ever runs. A real, if small, design fork - a
new flag could theoretically have worked too - resolved by proceeding
with the most natural shape rather than pausing to ask, unlike the three
genuine forks this project's own `--combine`/directory-`--load-into` work
*did* stop and ask the user about (no plausible alternative here produces
a materially different, hard-to-undo result). The one real, disclosed
cost: a file or directory literally named `diff` now needs a `./diff`
prefix to be profiled unambiguously - the same tradeoff every
subcommand-based CLI (git, cargo, npm) already accepts.

`<OLD>`/`<NEW>` may each independently be an already-generated
`--output-format json` dictionary (this tool's own rich JSON shape, or
the `--combine` directory shape - both share the identical `"tables":
{name: [...]}}` structure) **or a raw data file**, profiled fresh with
default settings - see `load_diff_input`'s own writeup further down for
the full design of this later addition. A `--output-format json-schema`
document (no per-column array, just a `properties` object) is a clear,
disclosed error naming the shape mismatch rather than a guess, since
it's neither a real dictionary nor a format sniff-rs would ever profile
as raw data on its own terms.

**Scope was settled after researching how real schema-evolution/
compatibility systems actually work** - Confluent Schema Registry's
BACKWARD/FORWARD/FULL/NONE compatibility modes, Delta Lake's additive-only
`mergeSchema` (vs. its separate, explicit Column Mapping for a real
rename/drop), Apache Iceberg's column-ID-based schema evolution, and
Atlas's own rename-detection heuristic (same type + adjacent position,
always surfaced for human confirmation, never auto-applied). The one
consistent finding across every one of them: none fully automates schema-
drift *resolution* - each splits a diff into a deterministic safe/additive
bucket (auto-appliable) versus a destructive bucket (never auto-applied),
and every one treats a column rename as fundamentally ambiguous
(indistinguishable from a drop+add) rather than ever silently inferring
it. This feature follows the identical shape: automatic *detection*
(`diff_dictionaries`/`diff_table_columns`), automatic *compatibility
classification* (`Compatibility`, `classify_type_change`/
`classify_missing_pct_change`), *surfaced-but-never-silent* rename
detection (`DiffChange::ColumnRenamed`, always emitted as a suggestion,
never merged into a plain add+remove pair without saying so), and a
*generated-but-never-applied* resolution artifact
(`render_diff_resolution_sql`) - never a system that silently resolves
anything against a live database or file, matching this project's own
`--load-into` boundary (it only ever `CREATE`s fresh tables, never
`ALTER`s or drops one). A fifth phase in the original research plan - CI/
automation glue, a GitHub Action, an MCP wrapper - was explicitly dropped
from scope by the user; `--fail-on-breaking`'s own exit code (`2`, distinct
from a genuine error's `1`) is as far as this feature goes toward CI
integration.

**Table matching has a real, deliberately asymmetric rule.** A single-
file dictionary's own "table" name is just the source file's own stem
(see `run_single_file`'s default output naming) - almost never identical
between two independently-named snapshots of the same data (`old.csv` vs.
`new.csv`), so matching tables by name in that case would treat every
single-table comparison as "the whole table was dropped and a different
one added" instead of actually diffing its columns - confirmed directly
by running this feature against its own first real fixture pair before
trusting it, the same "verify against real behavior" discipline this
project holds every other heuristic to. `diff_dictionaries` therefore
always compares the two tables directly, regardless of name, whenever
both dictionaries have exactly one table (the label shown is `name` when
they match, `old_name -> new_name` when they don't); a multi-table
dictionary (SQLite, Excel, INI, `--combine`'s own qualified names, ...)
keeps real by-name matching, since a table name there is stable,
meaningful data a user would genuinely want compared by identity, not
silently paired off by position. `DiffEntry::sql_table` carries the
distinction forward into resolution-SQL generation (see below): `Some`
when there's an honest, unambiguous table name to write `ALTER TABLE`
against, `None` when the two dictionaries disagree on what to call their
one table - `render_diff_resolution_sql` never guesses a name in the
latter case, disclosing the ambiguity in a comment instead.

**Column matching, within one table, happens in three passes**
(`diff_table_columns`): (1) a removed name and an added name are paired
as a rename candidate wherever they share a type and a strong sample-
value overlap (Jaccard similarity over `sample_values`, `>= 0.6`,
`sample_value_overlap`) - matched off greedily by descending similarity
so no name is claimed by more than one candidate, and a column's own
normalized position (adjacent within ~a third of the table's width) is
folded into the reported reason as a soft corroborating signal, never a
hard requirement (real column reordering is common enough that gating on
position would miss genuine renames); (2) whatever's left in either
bucket after that is a genuine add or remove; (3) every name present
under the same spelling in both schemas is checked for a type or
missing-% change. A rename candidate is **always** a suggestion -
`Compatibility::Safe`, but never silently merged into a plain add+remove
pair without saying so, matching this whole feature's Atlas-derived
design principle above.

**Compatibility classification is deliberately binary** (`Compatibility::
Safe`/`Breaking`), not Confluent's own four-way BACKWARD/FORWARD/FULL/
NONE split - those four names describe which direction of producer/
consumer compatibility a *wire-format* schema registry is checking, a
distinction that doesn't map cleanly onto two already-generated data
dictionaries with no separate "reader"/"writer" role. Simplified to the
one question this feature actually needs an answer to: can a resolution
script for this change ever be generated without guessing at destructive
intent?

- **Column added**: `Safe` iff the new column is nullable
  (`missing_pct > 0.0`) - a `NOT NULL` column with no prior existence has
  no honest default to backfill existing rows with, mirroring Confluent
  Avro's own "a new field must carry a default to be backward-compatible"
  rule and Delta Lake's additive-only merge. A non-nullable added column
  is `Breaking`.
- **Column removed**: always `Breaking` - any consumer reading it by name
  will break, and there's no "maybe it was unused" signal available from
  a data dictionary alone.
- **Type changed** (`classify_type_change`): deliberately conservative,
  matching this project's own "no partial credit" heuristic philosophy -
  an unrecognized type change defaults to `Breaking` rather than guessed
  as safe. A numeric widening (`i64 -> f64`) or "became a plain string"
  (anything `-> String`) is the only kind of `Safe` type change; every
  narrowing (`f64 -> i64`, `String -> i64`) and every unrelated-category
  swap (`UUID -> Email`) is `Breaking`.
- **Missing-% changed** (`classify_missing_pct_change`): the only two
  transitions treated as a schema-level compatibility signal are the ones
  that cross the `0.0` boundary - exactly what `sql_column_type`'s own
  `NOT NULL iff missing_pct == 0.0` rule already keys on, so it's the one
  place a missing-% change actually changes what a generated schema would
  enforce. `0.0 -> >0.0` (became nullable) is `Safe`; `>0.0 -> 0.0`
  (became fully populated, so a `NOT NULL` constraint could now be added)
  is `Breaking`, since that can reject an existing pipeline that still
  occasionally produces nulls. Anything else past a 10-percentage-point
  threshold with neither side at exactly `0.0` is still surfaced, but as
  a `Safe`, informational data-quality note, not a compatibility break.
- **Table added**: `Safe` (a new table doesn't affect an existing
  consumer reading the old schema). **Table removed**: `Breaking`.

**`--fail-on-breaking`** exits with status `2` (distinct from a genuine
error's `1`) once the report has already been written, if any entry
classified `Breaking` exists - for CI use, checked after output so a
pipeline can still capture the report even on a failing run.

**`--resolution-sql <PATH>`** generates a review-first SQL script
covering exactly the changes classified `Safe`: an `ALTER TABLE ... ADD
COLUMN` per safely-added column (reusing the same `sql_quote_ident`/
`sql_column_type` this tool's own `--output-format sql` already renders
through), and a *commented-out* `ALTER TABLE ... RENAME COLUMN` suggestion
per rename candidate - never a live statement, matching the "surfaced,
never silently applied" rule above. Every `Breaking` change is named in a
leading comment instead, explicitly excluded rather than guessed at; an
entry whose `sql_table` is `None` (the two dictionaries disagree on their
one table's name) gets a disclosed note instead of a guessed identifier.
Nothing this script generates is ever run automatically - the same
"generate, never auto-apply" boundary `--load-into` already draws by only
ever `CREATE`ing fresh tables, never `ALTER`ing or dropping one. Verified
directly against a real, installed SQLite build: a generated `ALTER
TABLE ... ADD COLUMN` statement for a safely-added nullable column was
piped straight into a real table and confirmed to apply cleanly.

**`--output-format md` (default) or `json`** - the Markdown report groups
entries by table with a `SAFE`/`BREAKING` tag per row; the JSON report
(`{"old", "new", "has_breaking_changes", "changes": [...]}`) carries every
change's own extra fields (`old_ideal_type`/`new_ideal_type` for a type
change, `from`/`to`/`similarity` for a rename, `old_missing_pct`/
`new_missing_pct` for a missing-% shift) for a machine consumer, not just
the shared `table`/`column`/`kind`/`compatibility`/`reason` fields every
entry carries regardless of kind.

Verified with a dedicated `diff_tests` unit-test module (rename detection,
type/missing-% classification at every real boundary, single- vs. multi-
table matching, resolution-SQL generation) plus end-to-end integration
tests covering the full CLI path - a real rename+remove+add scenario, an
unchanged-schema no-op, `--output-format json`'s structured shape,
`--fail-on-breaking`'s exit code in both directions, `--resolution-sql`'s
real `ALTER TABLE` output (checked against a real SQLite build manually,
and value-asserted in the automated suite), the ambiguous-table-name
fallback, a rejected `json-schema` input, a missing positional argument,
and multi-table by-name matching - the last one built from a pair of
hand-written `.ini` files rather than spawning a real database engine CLI,
matching this project's own standing rule that no automated `cargo test`
depends on an external database tool being installed.

**A follow-up pass added a committed fixture-pair corpus and a real
edge-case sweep**, the same "reviewable without reading test code"
discipline every other format's own fixture corpus already gets in this
project, rather than leaving every scenario built on the fly under a
`TempDir`. `tests/fixtures/diff_old.json`/`diff_new.json` is one
hand-crafted single-table dictionary pair (both named `"customers"`)
deliberately exercising all eight `DiffChange` shapes and both
`Compatibility` outcomes at once - a rename, a removed column, a safe
numeric widening, a breaking narrowing (`String -> i64`), a column
crossing the missing-% `0.0` boundary in each direction, and a nullable
vs. non-nullable added column - so `render_diff_resolution_sql`'s real
`ALTER TABLE` output for it could be checked directly against a real,
installed SQLite build (a generated `ADD COLUMN` statement applied
cleanly) as well as asserted in the automated suite.
`diff_old_multitable.json`/`diff_new_multitable.json` locks in real
by-name multi-table matching (a table removed, a table added, a column
added to a table present in both) as a permanent asset alongside the
`.ini`-built dynamic version above. Five more small fixtures cover
`DiffColumn::from_json`'s own edge cases directly - a document with no
top-level `"tables"` key at all, a table whose value isn't an array
(the same shape a `json-schema` document's `tables.<name>` object
produces, previously only reachable indirectly through a real
`--output-format json-schema` run), a column entry that isn't a JSON
object, a column entry missing its required `"name"` field, and a
genuinely invalid (non-JSON) document - each with its own test asserting
the specific, actionable error message rather than just "it failed."
A `diff_sparse_columns.json`/`diff_sparse_columns_new.json` pair (columns
omitting every optional field, plus a `sample_values` array deliberately
mixing numbers/booleans/`null` in with real strings) proves
`DiffColumn::from_json`'s own defaulting and non-string-filtering logic
doesn't itself manufacture a spurious diff entry - the shared "label"
column, identical once its non-string samples are filtered out on both
sides, must produce zero entries. Rounded out with direct unit tests on
the greedy rename-matching algorithm (three candidates, only one truly
matching pair, proving the other two don't get cross-wired into a wrong
rename), the exact inclusive/exclusive edges of the missing-%
`MISSING_PCT_NOTE_THRESHOLD` boundary, `render_diff_markdown`'s own
`escape_md` reuse for a table/column name containing a literal `|`, and
`render_diff_json`'s per-kind extra fields for `TypeChanged`/
`MissingPctChanged` (the earlier pass had only checked this for
`ColumnRemoved`) - plus CLI-parsing edge cases (`--flag=value` inline
form, an unrecognized flag, a missing `--resolution-sql` value, an extra
positional argument, `--help`, writing the report to an explicit output
path instead of stdout, and comparing a dictionary against itself).

**A memory-optimization pass, prompted by an explicit "focus on memory,
performance, and streaming" request, found `load_dictionary_tables`
(the very first thing `sniff-rs diff` does to each input) hadn't been
profiled at all yet - the newest, least-audited code path in the whole
project.** Measured, not assumed, the same discipline this project's own
Performance/Streaming sections apply everywhere else: a real 36 MB,
6,000-table/25-column synthetic dictionary pair (generated the same way
every other large-file measurement in this project's history is) had
`sniff-rs diff` peaking at maxRSS 340 MB / peak footprint 301 MB - a real
multiplication of the combined ~72 MB input, caused by the exact "read
the whole file into a `String`, parse into one whole `Value` tree, then
`.clone()` every string field out of it into a second, `DiffColumn`-
shaped copy" double-buffering pattern this project's own streaming-reads
campaign already eliminated from every other reader.

Fixed in two steps, each measured independently before moving to the
next:

1. **Stop cloning.** `DiffColumn::from_json_owned` consumes one column's
   own parsed JSON object *by value*, moving each field's `String` out
   of it via `Map`'s existing `IntoIterator` rather than
   `.as_str()...to_string()`-cloning it, and `load_dictionary_tables`
   itself drops the raw file text the instant parsing finishes (it's
   never touched again). Alone, this took peak footprint from 301 MB to
   258 MB - real, but modest, since the parsed `Value` tree itself (one
   heap-allocated `String` per JSON string in the document) was still
   fully resident for the whole file at once regardless.
2. **Stop double-buffering the whole `tables` object, not just each
   column.** `json_support::stream_object_of_arrays` - a new primitive,
   the sibling of the existing `stream_top_level`/`stream_nested_array`
   byte-window scanners this project's own streaming-reads campaign
   already built - locates a top-level object's `target_key` value (here,
   `"tables"`) via the identical "track string/bracket state, skip a
   sibling key's value as an opaque byte span, never parse its meaning"
   technique those two already use, then streams *that* object's own
   key/array-value pairs one at a time: each table's array is parsed via
   `from_str` on just its own byte span, handed to a callback, and
   dropped before the next table is even read. `load_dictionary_tables`
   now streams straight off the open `File` through this primitive
   instead of ever building one `Value` tree for the whole `tables`
   object - peak memory during the walk is one table's own array plus
   whatever's already been converted into `DiffColumn`s, never the whole
   file's parsed tree at once. Measured against the same synthetic pair:
   maxRSS dropped to 159 MB (~53% off the original) and peak footprint to
   158 MB (~47% off the original), with `diff` confirming byte-identical
   `--output-format json` output against the pre-change binary throughout
   both steps.

`first_error` - a sidecar `Option<Error>` captured by the streaming
callback - is what lets a *semantic* failure (a table's value isn't an
array, a column fails to parse) surface with its own full, specific
message and error chain intact, rather than being flattened through
`ParseError`'s bare-string channel and re-wrapped in a misleading "is not
valid JSON" (the document *is* syntactically valid; it's just the wrong
shape) - only a genuine JSON-syntax error from the scanner itself gets
that wrapping. `scan_string`/`ParseError::custom` - previously reachable
only from the feature-gated GeoJSON/HAR readers - lost their `#[allow(
dead_code)]` attributes once `stream_object_of_arrays` (part of the
always-on `diff` subcommand) started using them unconditionally.

Verified the same way as every other change in this document: the full
existing `diff`-feature test suite (all malformed/edge-case fixtures,
which exercise every one of `load_dictionary_tables`'s own error paths)
passed unchanged with zero test modifications needed, six new direct
unit tests on `stream_object_of_arrays` itself lock in its own
correctness (entry order, skipping a sibling key whose own value
contains tricky structural characters inside a string, a missing target
key, a genuinely empty target object, a non-object top-level value, and
callback-error propagation), and a real `--resolution-sql` run against
`diff_old.json`/`diff_new.json` was re-verified byte-identical against
the version already checked against a real, installed SQLite build
before this pass began. Clean across default/`full`, matching each
build's own established clippy baseline (full=6, default=2) exactly.

**A follow-up pass, in the same "memory, performance, streaming" audit,
found a real CPU-time complexity problem in rename-candidate detection
itself - the newest, previously-unmeasured code in the diff engine's own
hot path, not the loading step above.** `diff_table_columns`'s own
candidate-generation loop was a full `removed x added` cartesian
product - fine at the small scale every existing test exercised, but a
real, severe cost at real scale: a synthetic 5,000-column-vs-5,000-column
single table with every column renamed (generated the same way every
other large-scale measurement in this project's history is) took **3.21
seconds and ~65 billion instructions retired** before this fix - for a
table width well within what a genuinely wide real-world schema (survey
data, a wide feature table) can reach.

The fix is a genuine complexity-class change, not a constant-factor
tweak, and it's provably lossless: two columns with *zero* sample values
in common always have a Jaccard similarity of `0.0` (`sample_value_
overlap`'s own definition), which can never clear `RENAME_SIMILARITY_
THRESHOLD` (`0.6`) - so a removed column only ever needs to be checked
against the added columns it shares at least one literal sample value
with; every other pair was always going to be rejected anyway, so
skipping it changes zero output, only how many pairs pay for the
expensive per-pair check. `diff_table_columns` now builds a `HashMap<&str,
Vec<&str>, FxBuildHasher>` inverted index (sample value -> the added
columns that have it - the identical "hot, non-adversarial internal key"
`FxHasher` tradeoff this project's own Performance section already makes
for `bucket_object_fields`/`suggest_ideal_type`'s own unique-value count)
once per table, then for each removed column gathers only its own
already-seen-once candidate set by walking its own sample values through
that index, before running the same type check and `sample_value_
overlap` computation as before. Measured on the identical 5,000-vs-5,000
fixture: **0.06s user time, ~748 million instructions retired** - roughly
a 53x wall-clock and 87x instruction-count reduction, confirmed byte-
identical `--output-format json` output against the pre-fix binary.

**The true worst case - every single column across an entire wide table
sharing byte-identical sample values - is disclosed, not silently
assumed away**: a deliberately pathological 2,000-vs-2,000-column table
where every column's `sample_values` are the exact same three strings
still costs ~26.5 billion instructions, since the inverted index provides
zero pruning when every value maps to every column. This is the honest,
inherent floor of any overlap-based approach (the naive cartesian product
would have cost the same in this exact case, since every pair genuinely
has nonzero overlap needing the full check) - and it's a shape no real
schema actually produces, since it would mean every column holds
identical data, not just a rename. Left as a disclosed boundary rather
than chased further with a candidate-list size cap or similar, the same
"confident common case, disclosed gap" tradeoff this project already
accepts throughout its own design-philosophy section.

Verified with four new unit tests (a cross-type sample-value collision
that must not shadow the real, correctly-typed match; a column with no
sample values at all correctly never becoming a rename candidate; a
400-column-per-side wide-disjoint-tables case pairing every rename
correctly; the existing greedy-matching test unchanged) plus byte-
identical output confirmed via `diff` against the pre-fix binary across
every committed `diff_*.json` fixture pair. Clean across default/`full`,
matching each build's own established clippy baseline exactly.

**A final round in the same audit swept the remaining plausible
candidate - `--combine --load-into` (streaming SQL for a whole
directory's worth of tables straight into a real, spawned engine's own
stdin) - and found it already clean, not a fix.** Verified manually
against a real, installed SQLite build (matching this project's own
standing rule that no *automated* test spawns a real database engine
CLI): 1,000 real CSV files (3.9 MB total, 100 rows each) combined and
loaded in one run peaked at 14.9 MB maxRSS / 4.5 MB peak footprint;
pushed to 5,000 files (20 MB total, 250,000 rows) peaked at 19.2 MB
maxRSS / 11.5 MB peak footprint - essentially flat as file count grew
5x, confirming the streaming design CLAUDE.md's own `--combine` writeup
already describes ("SQL output streams straight to its real destination
as each file's own tables are read") holds up at real scale, not just on
paper. Both runs independently verified correct, not just fast: querying
a real table back out of each resulting database (`file_500__file_500`,
`file_2500__file_2500`) confirmed the exact row count and real values
from the source CSV, and `sqlite_master` confirmed every one of the
1,000/5,000 source files landed as its own real, distinctly-qualified
table.

With `load_dictionary_tables`'s double-buffering fixed, the rename-
candidate cartesian product fixed, and `--combine`/`--combine --load-
into`/directory-mode index rendering/`CombinedTableNamer` all swept and
confirmed clean at real scale, this pass's own memory/performance/
streaming audit of `sniff-rs diff` and its surrounding `--combine`
machinery is complete - every code path this feature touches has now
been measured against a real or realistic large input at least once, not
just left un-profiled the way it was at the start of this audit.

**`sniff-rs diff` accepts a raw data file directly, not just an already-
generated dictionary - the biggest real usability gap the feature
shipped with, closed in a follow-up pass.** Before this, comparing two
data files meant running `sniff-rs` twice by hand first just to get two
`--output-format json` dictionaries to hand to `diff` - real, avoidable
friction for the single most common real use case (comparing two
snapshots of the same data). `load_diff_input` is the new per-side
entry point `run_diff` calls for both `<OLD>` and `<NEW>` independently:

- Decompresses (`.gz`/`.zst`) and detects the file's format exactly once,
  reusing this project's own existing `decompress_if_needed`/
  `detect_format` - the same pipeline `run_single_file` already runs for
  a plain `sniff-rs <path>` invocation.
- Only a file whose *detected format is JSON* is ever even considered as
  a possible dictionary - every other format can never be one, since a
  dictionary is always JSON by construction. For those, `try_load_
  dictionary_tables` (the renamed, `Option`-returning core of the
  original streaming loader) is tried first; a well-formed JSON document
  with no `"tables"` key at all returns `Ok(None)` rather than an
  error - it's ordinary JSON data, not a broken dictionary, so it falls
  through to being profiled fresh exactly like any other format.
- `profile_raw_file_as_diff_columns` profiles a real data file with the
  same defaults a bare `sniff-rs <path>` (no extra flags) would use -
  `--samples 3`, no `--nrows` limit, auto-detected format - by calling
  `dispatch_reader` directly and converting its `ColumnProfile`s straight
  into `DiffColumn`s, with **no JSON round-trip at all**: the whole point
  of accepting a raw file is skipping the "write a dictionary, then read
  it back" detour entirely. A caller needing `--nrows`/`--delimiter`/
  `--format` control on one side can still pre-generate an explicit
  `--output-format json` dictionary with those flags and hand that to
  `diff` instead - this addition is strictly additive, no existing
  workflow changed.

**A real bug was caught before this shipped, not found in production**:
the first draft called `try_load_dictionary_tables` with the *original*
input path rather than the already-decompressed one `load_diff_input`
had just resolved for format detection - meaning a genuine `.json.gz`
dictionary would fail outright, since its own raw bytes on disk are
still gzip-compressed binary, not JSON text. Caught by reading the two
functions' own parameter lists side by side before trusting the wiring,
the same "verify the plumbing, don't assume it's right because it
compiles" discipline this project applies to every hand-rolled reader -
fixed by threading the already-resolved `read_path` through explicitly,
confirmed via a manual test against a real `.json.gz` dictionary
(a compressed dictionary input has no automated test, deliberately - see
below).

A directory is accepted too (see "Gap audit 2" below): it is profiled
file by file and named the way `--combine` names it.

Verified with new integration tests: two raw CSV files diffed directly
with zero pre-generated JSON, a real dictionary mixed with a raw file on
the other side, a directory input's own actionable error, and the
existing "no tables key" malformed-dictionary test rewritten to assert
its new, correct behavior (profiled as data, not rejected) rather than
the old, now-superseded "always an error" expectation - every other
existing malformed-dictionary test (invalid JSON, `"tables"` present but
the wrong shape, a bad column entry) still fires the identical error
unchanged, since those are all genuine `Err` cases this design never
reinterprets as "just try profiling it instead." A compressed (`.json.gz`)
dictionary input has no automated test - this project has no gzip
*encoder* anywhere (only the hand-rolled decoder), and spawning a real
`gzip` CLI to build one on the fly would add an external-tool dependency
this test suite doesn't otherwise carry - verified manually instead, the
same standing precedent `--load-into`'s own real-subprocess behavior
already follows. Clean across default/`full`, matching each build's own
established clippy baseline exactly.

**Table-level rename detection, one level up from the existing column-
level heuristic - the natural next extension once multi-table diffing
was already exercised at real scale.** Before this, a whole table
renamed across two snapshots (`orders` -> `purchases`, a real shape a
`--combine` run's own file-driven table naming makes easy to hit) showed
up as an unrelated "table removed" + "table added" pair with no signal
connecting them, even when the two tables were otherwise identical.
`diff_dictionaries`'s own multi-table branch now runs the same greedy,
inverted-index-based candidate matching the column-level rename fix
already established (see this document's own writeup of that
optimization), just keyed on **column-name overlap** instead of sample-
value overlap - two tables have no shared "sample values" of their own,
but their column *names* are exactly the signal a genuine rename
preserves. `table_column_name_overlap` mirrors `sample_value_overlap`'s
own Jaccard-similarity shape one level up; `TABLE_RENAME_SIMILARITY_
THRESHOLD` (`0.5`) is deliberately more lenient than the column-level
`0.6`, since a real table rename can plausibly happen alongside a few
ordinary column adds/removes at the same time, where a column rename's
own single sample-value-overlap signal has no equivalent slack built in.

A `DiffChange::TableRenamed { from, to, similarity }` entry is always
`Safe` and always a suggestion - the identical "surfaced, never silently
merged" rule this whole feature already applies to column renames, per
this section's own header comment. Once two tables are matched as a
rename, their **columns are still diffed against each other** under the
new `"orders -> purchases"` label (reusing `diff_table_columns`
unchanged) - a renamed table can genuinely have real column-level drift
of its own, and reporting only the rename while staying silent about
everything else that changed inside it would be a real, if quieter, gap.
`sql_table` is `None` for both the rename entry and its own nested
column-diff entries, matching the existing single-table cross-name
precedent - there's no single "real" live table name to write a column-
level `ALTER TABLE` against once the two sides disagree on what to call
it. The rename suggestion itself needs no such ambiguity, though: unlike
a column-level op, `ALTER TABLE "from" RENAME TO "to";` is fully
specified by the rename itself, so `render_diff_resolution_sql` emits it
as a commented-out suggestion (never a live statement) even though the
entry's own `sql_table` is `None` - verified directly against a real,
installed SQLite build: the commented line was correctly skipped as a
comment, and a real `ADD COLUMN` change elsewhere in the same script
still applied normally in the same run.

Verified with two new unit tests (a genuine rename detected via full
column-name overlap even when the table itself gains no other changes,
and a weak-overlap pair - sharing only one column out of four each -
correctly staying a plain remove/add rather than a forced-looking
rename) plus the two existing multi-table tests (one committed-fixture-
based, one built from hand-written `.ini` files) updated: the fixture
pair's own `orders`/`payments` tables turned out to already share
identical columns, so that test now asserts the *correct*, improved
rename-detected behavior instead of the old drop+add pair it happened to
exercise by coincidence; the `.ini`-built test's own `orders`/`payments`
sections were given genuinely disjoint columns so it keeps testing plain
add/remove, with the rename case now covered by its own dedicated test
instead. Every other existing diff test (the single-table path, every
malformed-input fixture) confirmed unaffected via a byte-identical
`--output-format json` `diff` against the pre-change binary. Clean
across default/`full`, matching each build's own established clippy
baseline exactly.

**Dataset fingerprinting - a cheap "did this table actually change"
pre-check, added as a follow-up once the diff engine itself was already
in real use.** `diff_dictionaries` now computes a fingerprint (see
`table_fingerprint`, below) for every matched pair of tables - the
single-table path, the by-name multi-table path, and even a detected
table-rename's own column diff - before ever calling `diff_table_columns`
against it; two tables whose fingerprints match are provably guaranteed
to produce zero diff entries (the fingerprint hashes a strict superset of
what a real diff compares - name/current_type/ideal_type/missing_pct/
sample_values, in order), so the whole three-pass column-matching/
rename-candidate algorithm is skipped outright for a table that hasn't
moved. This is purely an internal optimization already - the safe kind,
since a fingerprint mismatch never claims anything, it just means the
real diff has to run - but it's also surfaced directly: `DiffReport`
gained a new `unchanged_tables: Vec<String>` field, rendered in both
Markdown (`"N table(s) unchanged (fingerprint matched, full diff
skipped): ..."`) and JSON (a plain `"unchanged_tables"` array alongside
the existing `"changes"` one) - useful on its own for a wide, mostly-
static multi-table dictionary (a `--combine` run over a directory with
hundreds of tables, most of which never change between two snapshots),
not just as a performance detail.

The hash itself (`fnv1a64`) is a freshly hand-rolled FNV-1a 64-bit,
chosen over the two hashes already in this file for the same reason
neither actually fits: `FxHasher` is already used elsewhere for hot,
non-adversarial map keys, but its own design intent explicitly disclaims
collision-resistance - not the property a content fingerprint needs -
and the existing `Xxh64Incremental` (a real, verified hash) lives behind
`#[cfg(feature = "zstd")]`, unavailable in the always-on default build
`sniff-rs diff` has to work in with no extra feature flags. FNV-1a's
constants and algorithm were verified independently (a standalone Python
script) against three well-known public test vectors - the empty string,
`"a"`, `"foobar"` - before being ported to Rust, the same "verify before
relying on it" discipline every other hand-rolled hash in this project
already follows. `table_fingerprint` builds a length-prefixed byte
buffer of every field a real diff can ever compare (so `"ab"` followed
by `"c"` can never hash the same as `"a"` followed by `"bc"`) and hashes
it once - deliberately order-sensitive (a column list that's merely been
reordered, with nothing else changed, hashes differently and just costs
a skipped optimization, not a wrong answer, since the fingerprint's whole
correctness property is one-directional: equal fingerprints guarantee no
diff, not the reverse).

Verified with three new unit tests (`table_fingerprint` distinguishes a
missing-% change and an added column from an identical pair; a
multi-table dictionary with one genuinely unchanged table and one
genuinely modified table correctly lands the unchanged one in
`unchanged_tables` and still fully diffs the other; `render_diff_json`
carries the new field) plus the existing "two identical tables" test
extended to assert the new field directly, and manual verification
against the real fixture corpus (`diff_old.json` vs. itself correctly
reports one unchanged table with zero diff entries; the multitable
fixture pair - which has no genuinely unchanged table - is unaffected).
Clean across default/`full`, matching each build's own established
clippy baseline exactly.
