## Directory-input batch mode

Pointing `sniff-rs` at a directory instead of a file switches to batch
mode: every file under it (recursively) that this tool can identify on
its own - by extension or content-sniffing, exactly `detect_format`'s
existing single-file logic - gets its own output, written next to its
own source file by default, alongside one top-level index summarizing
the whole run.

```bash
sniff-rs ./data/                              # recurse, one output per recognized file
sniff-rs ./data/ --output-dir ./dictionaries/ # outputs mirrored under a separate directory
```

**The top-level index** is written once per run wherever the per-file
outputs themselves land - alongside them if co-located, or at the top of
`--output-dir` if given, never mirrored into a subdirectory the way a
per-file output is, since it describes the whole run rather than one
file. It's deliberately a lightweight manifest, not a second copy of
every file's real column tables: a `File | Tables | Columns | Output`
listing (one row/entry per successfully-profiled file, linking to that
file's own real output) plus a record of every file that couldn't be
identified at all. Both settled after asking the user directly rather
than guessing at scope - a full merged document inlining every file's
actual tables into one file was the more feature-complete-sounding
alternative, but was explicitly declined in favor of staying small and
readable even across a directory with hundreds of files.

**Its format follows `--output-format`, exactly like a per-file
output's own extension does** - `directory_index_file_name` maps
`md` -> `_index.dictionary.md` (`render_directory_index`, a `File |
Tables | Columns | Output` Markdown table capped at `MAX_TOC_ENTRIES`,
the same cap this project already uses for a single file's own
Table-of-Contents, for the identical reason - a directory can hold far
more files than a *rendered* listing can usefully show) and
`json`/`json-schema` both -> `_index.dictionary.json`
(`render_directory_index_json`, this tool's own rich JSON shape -
`{"directory", "files", "tables", "columns", "skipped", "entries": [...],
"unrecognized": [...]}`). Both JSON-flavored output formats share the one
JSON manifest rather than needing a third rendering, since a file
manifest has no natural json-schema.org shape of its own - a schema
describes typed columns, not a list of files. This was also settled by
asking rather than assumed: the alternative of always writing the
Markdown index regardless of `--output-format` (with an optional
*additional* JSON one) was considered and explicitly turned down in
favor of the index following the same format-selection convention
every other output in this tool already uses. The JSON manifest is
deliberately **not** capped at `MAX_TOC_ENTRIES` the way the Markdown
table is - that cap exists to keep a *rendered* table readable, a
concern that doesn't apply to a JSON array a consumer is going to parse
programmatically, so truncating it would be real, silent data loss for
exactly the audience reaching for JSON over Markdown in the first place.

Either filename ends in one of `OWN_OUTPUT_SUFFIXES` (below,
`.dictionary.md` or `.dictionary.json`) - the exact suffixes those
already recognize - so a later run's `looks_like_own_output` check
protects the index for free, with zero new guard code: it's found,
skipped, and never reprocessed as if it were input data, the identical
protection every per-file output already had. One thing that check does
*not* automatically give it: a file skipped for looking like this tool's
own prior output (the index included) is deliberately never listed
under the fresh index's own skipped-files record either, since that
outcome isn't a data-quality signal worth repeating on every re-run -
unlike a genuinely unrecognized file, which is. `unrecognized:
Vec<String>` (fed only from the `detect_format`-failure branch, never
the own-output-skip branch) is what keeps these two skip categories from
bleeding into each other in the persisted document, confirmed directly
by running the exact same directory twice in a row (in both output
formats) and checking the second run's index carries no stale "skipped"
entries for its own first run's output.

Every design choice here was made deliberately, not assumed, several
after real testing surfaced a concrete problem with the obvious first
guess:

- **Auto-detected from the input path being a directory**, not a new
  required flag - `Path::is_dir()` is a plain filesystem fact, not a
  content-sniffing guess, so it carries none of the ambiguity this
  project is normally careful about (see "Content-based format
  auto-detection" above for the cases where a guess genuinely would be
  ambiguous).
- **`--output-dir`, not the existing `[OUTPUT_PATH]` positional argument,
  says where batch outputs go.** Reusing the positional argument (a file
  path or `-` in single-file mode) to mean "an output directory" when the
  input happens to be a directory was the first design, and was rejected
  specifically because it makes one argument's *type* depend on another
  argument's runtime value - confusing on its own, and doubly so sitting
  next to a flag already named `--output-format`. `[OUTPUT_PATH]` is
  therefore a hard error in directory mode (`"<dir> is a directory - use
  --output-dir <PATH> instead of a positional output path"`), not a
  silently-reinterpreted argument.
- **Recurses fully**, walking every subdirectory. A symlink is resolved
  and included only if it points at a regular file - a symlink pointing
  at a directory is never followed, the same "don't risk a cycle"
  caution `fd`/`ripgrep` apply by default, and confirmed directly (not
  just reasoned about) with a hand-built symlink cycle pointing back at
  the walk's own root. Walk order is sorted by name at each directory
  level, so a re-run touches files in the identical order - meaningful
  given the fail-fast policy below, since it's what makes "which files
  got processed before an abort" reproducible.
- **The first failure of any kind aborts the whole run immediately** -
  deliberately with no special-casing between a corrupt file, a format
  whose reader isn't compiled into this build (e.g. a `.parquet` file in
  a default, non-`--features full` build), or any other error a single
  file could produce. Whatever was already written before that point
  stays on disk; directory mode never rolls back prior successes. The
  one outcome that is *not* treated as a failure: a file `detect_format`
  can't identify at all (no recognized extension, no sniffable content
  signature) is skipped and noted, not fatal - this is the one case this
  tool considers "nothing went wrong, this just isn't a file sniff-rs can
  read," the same distinction the four `--format`-only formats (fixed-
  width, the log formats) already make for single-file mode. A concrete
  side effect worth knowing: `--format` and `--widths` are therefore hard
  errors in directory mode too - `--format`'s whole purpose is forcing a
  format detection would otherwise reject, which has no meaning applied
  uniformly across a heterogeneous directory, and `--widths` only ever
  matters for `--format fixed-width`, which (like the log formats) is
  never auto-detected in the first place, so it can never be reached this
  way either.
- **Output filenames use the *full* original filename, not just the stem**
  (`data.csv` -> `data.csv.dictionary.md`), unlike single-file mode's own
  default naming (`data.csv` -> `data.dictionary.md`, via
  `Path::with_extension`, which *replaces* the existing extension rather
  than appending to it). This is a deliberate divergence, not an
  oversight: single-file mode only ever names one output, so there's
  nothing for `with_extension`'s behavior to collide with - but a
  directory can easily hold `data.csv` and `data.json` side by side, and
  both would want to write the identical `data.dictionary.md` if
  co-located under the stem-only scheme. The full-filename scheme makes
  that collision structurally impossible instead of just unlikely.
- **A second run over the same directory doesn't reprocess its own prior
  output** - found empirically, not reasoned out in advance, by actually
  running this feature against its own output a second time:
  `--output-format json`'s default naming produces a `.json`-extensioned
  file, which this tool's own extension-based detection then matched
  without hesitation on the next run, producing a genuine
  `data.csv.dictionary.json.dictionary.json` - a data dictionary
  describing another data dictionary's own JSON structure. Every default
  output filename this tool ever produces (single-file mode included)
  ends in exactly one of three fixed suffixes
  (`.dictionary.md`/`.dictionary.json`/`.dictionary.schema.json`), so
  `looks_like_own_output` recognizes and skips any file ending in one of
  them before ever trying to read it - reported distinctly from a
  genuine "unrecognized format" skip, so it's never silently conflated
  with one. A custom output name a single-file run was given explicitly
  is untouched by this - directory mode only ever produces default-named
  output itself, so this only needs to recognize the shape *this
  feature* can create.
- **Zero files ultimately processed is an error, not a quiet success** -
  whether that's a genuinely empty directory or one whose files all fail
  to resolve to a known format, `"no recognized files found in <dir> (N
  file(s) skipped as unrecognized)"` surfaces what's very likely a
  mistake (the wrong path, or a directory that doesn't hold what was
  expected) rather than silently doing nothing and exiting 0.
- **Parallel, with sequential output.** Each file's own work
  (decompress, detect, read, render, write) runs on a pool of worker
  threads - `--jobs N`, default the machine's available parallelism -
  via `run_batch_jobs`, which hands results back to the main thread in
  walk order the moment each is next in line. Everything with an order
  - stderr progress lines, counters, the index, which error fail-fast
  reports - is handled there, so a run's output is byte-identical at any
  job count. Without `--continue-on-error`, a failure stops workers from
  starting any file past it; every file before it was already claimed
  and still finishes, so the error reported is always the earliest
  failing file in walk order, and files already written stay written
  (the same "never roll back" rule the sequential loop had). Workers get
  an 8 MiB stack, the main thread's own, since every reader's recursion
  guard was sized against it. Measured on the real 1,400-file corpus
  (10 cores): 54 s -> 19 s, every output and every stderr line identical
  to the sequential build, peak RSS 1.67 GB -> 1.79 GB (the peak is one
  large PDF either way). Disclosed: a reader's own stderr notes (e.g. a
  staging fallback) can interleave out of walk order, and `--combine`
  and `graph` still walk sequentially. Measuring this found a real
  regression in the first version before it shipped: collecting every
  result before reporting any meant no progress lines until the whole
  run finished; results now stream in order instead.

Architecturally, `run()` now only decides which of two modes to enter;
every per-format reader dispatch (`dispatch_reader`) and every rendering
path (`render_output`) is shared, unchanged code between single-file and
directory-batch mode - the batch orchestration in `run_directory` is
genuinely new, but it adds no new format-specific logic of its own
anywhere.

**Testing** mostly follows this project's usual per-throwaway-`TempDir`
pattern (recursion, the naming-collision fix, `--output-dir` mirroring,
fail-fast naming the offending file with prior successes intact, the
zero-match error, the self-output regression, every validation error, and
the symlink-cycle/no-follow behavior each get their own small, focused
tree). One test is different: `tests/fixtures/edge_batch_directory/` is a
small, permanent, *committed* fixture tree - the same "reviewable without
reading test code" reasoning every other format's own fixture already
gets in this project - covering several real shapes at once: a plain
top-level file, a dotfile (proving the "include hidden files" decision
actually holds), a genuinely unrecognized file, a gzip-compressed file
(proving decompression runs before detection in batch mode too), an
extensionless-but-content-sniffable file that's *also* multi-table
(SQLite - proving `dispatch_reader`'s multi-table branch works
identically inside batch orchestration), a `--format`-only format
(syslog) with no extension convention at all (proving it's correctly
never auto-detected rather than silently mishandled), and two levels of
subdirectory nesting. Every test against it passes `--output-dir` so the
fixture directory itself is never written into and stays pristine across
runs - the same read-only-fixture discipline this project already
applies everywhere else, just newly relevant here since batch mode is
the first feature in this project that could otherwise mutate its own
committed fixtures by running against them. The identical fixture also
locks in the not-compiled-in case from the opposite direction: a
`#[cfg(not(feature = "sqlite"))]`-gated test proves the same extensionless
SQLite file is still *identified* correctly (content-sniffing doesn't
care what's compiled in) but fails fast with the same actionable
"rebuild with --features" error single-file mode already gives, rather
than either a silent skip or a wrong success.

The top-level index gets its own layer of coverage on top of this: unit
tests directly on `render_directory_index`/`render_directory_index_json`/
`md_link_dest`/`relative_display_path` (the Markdown files-table cap, the
`## Skipped` section's presence/absence, angle-bracket link-destination
escaping), plus integration tests proving the index is written co-located
by default, that its format follows `--output-format` correctly for all
three values (`md`/`json`/`json-schema`, the latter two sharing the one
JSON manifest rather than either getting its own Markdown copy), that its
links correctly point at whatever extension that run actually produced,
that the Markdown table is capped the same way a single file's own
Table-of-Contents already is while the JSON array deliberately is *not*,
and - the one genuinely easy-to-get-wrong interaction, checked in both
output formats - that running the same directory twice in a row never
leaves stale "skipped" entries for the index's own prior output in the
second run's fresh copy.

**`--load-into` works in directory mode too** (prompted directly by the
user asking for it after `--sql-mode inline`/`--load-into` had just been
extended to every single format - see the "SQL script output" section
above for the full design, verification, and the "one database per file"
shape settled directly with the user rather than assumed). In short:
`<target>` in `--load-into <engine>:<target>` becomes the directory
every recognized file's own fresh database lands in, mirroring the
source tree's own subdirectory structure the same way `--output-dir`
already does, mutually exclusive with `--output-dir` itself (both would
otherwise claim the same "where do outputs go" role with no clear
winner); sqlite/duckdb only, since postgres/mysql are server connection
targets a per-file database would need this tool to `CREATE DATABASE`
for first, a real, disclosed, unimplemented gap rather than a file-path
detail. `looks_like_own_loaded_database` extends the existing "don't
re-profile my own prior output" protection to this feature's own
`<original-filename>.sqlite`/`.duckdb` naming, without the false-positive
risk a blanket suffix match would have against a genuine, unrelated
database file sitting in the same directory (see that function's own
doc comment for the exact double-extension shape it looks for).

**`--combine`: one combined artifact for the whole directory, instead of
the default one-artifact-per-file behavior above.** Prompted directly by
the user, right after directory-mode `--load-into` shipped, asking for
an "aggregator" mode - Markdown/JSON/JSON-Schema/SQL output (and
`--load-into`) all support it. Two real design forks here were settled
directly with the user rather than assumed, since guessing wrong on
either would have meant a real, backward-incompatible reshaping of
already-generated combined output later:

- **Table naming.** Two different source files can genuinely want the
  same table name (`2024/sales.csv` and `2025/sales.csv` both default to
  a table called `sales`; two multi-table files can each have a table
  called `orders`). The user chose to *always* prefix every table's own
  combined name with a qualifier derived from its source file's own
  relative path (`combine_qualifier_from_path` - every non-alphanumeric
  character becomes `_`, consecutive `_`s collapse, the file's own
  extension is dropped), never only once an actual collision happens -
  predictable, stable names that never depend on what else is in the
  directory that run, over the alternative (shorter names in the common
  case, but a table's own combined name could then silently change shape
  depending on what else happened to be in the directory). `2024/
  sales.csv`'s own `sales` table becomes `2024_sales__sales`;
  `warehouse.sqlite`'s own `customers`/`orders` tables become `warehouse
  __customers`/`warehouse__orders`. `CombinedTableNamer` layers a
  numbered-suffix safety net on top (the same precedent `sql_unique_
  column_names` already established for the analogous duplicate-column
  problem), since two genuinely different paths can still sanitize to
  the identical qualifier (`"a/b.csv"` and `"a_b.csv"` both become
  `"a_b"`).
- **`--combine` + `--load-into`: one shared database, not one per file.**
  The plain (non-combined) directory `--load-into` just shipped creates
  one database *per file* - genuinely the opposite shape from what
  `--combine` needs. Asked directly, and confirmed: `--combine --load-into
  <engine>:<target>` reuses `<target>` as one shared database every
  file's own table(s) load into sequentially - structurally identical to
  single-file mode's own `--load-into`, just looping over multiple
  files' worth of tables into the same spawned process instead of one
  file's. This is also why postgres/mysql - rejected outright by the
  plain per-file directory `--load-into` (a per-file database would need
  this tool to issue its own `CREATE DATABASE` per file first, real,
  disclosed, unimplemented scope) - work perfectly fine here: there's
  only ever one database being loaded into at all, so every engine
  single-file mode already supports works unchanged.

Implementation-wise, `run_directory_combined` is a fully separate
function from `run_directory`'s own per-file loop, rather than a
`combine` branch threaded through every one of that function's own
existing per-format cases - the same "keep two genuinely different
shapes in two genuinely separate functions" choice this project already
makes elsewhere (e.g. the two independently-scoped XML parsers). SQL
output (both plain and `--load-into`) streams straight to its real
destination as each file's own tables are read - the only way a spawned
engine's own stdin can work at all, and the same "don't buffer the whole
output in memory" discipline every other inline-mode SQL row-source
already follows - reusing `render_sql_inline_flat` completely unchanged
per (file, table) pair (that function's own `file_name` parameter turned
out, on inspection, to be used *only* inside its own `is_first_table`-
gated header comment, so passing the directory's own name uniformly on
every call - never one particular file's name - needed no change to that
function at all). Markdown/JSON/JSON-Schema output, needing every table
in hand at once to build a shared table-of-contents, merges every file's
own tables into one `BTreeMap` (still keyed by the same qualified names)
and calls one of three new/adapted renderers once at the end:
`render_combined_markdown` (a thin wrapper reusing `render_markdown_
tables`, extracted from `render_markdown`'s own body in a pure, byte-
identical-output refactor, dropping only the single `**Format:**` line a
combined run genuinely can't give one honest answer for) and
`render_combined_json` (the identical rich `"tables"` shape `render_json`
itself produces, via a similarly-shared `tables_to_json` helper, minus
that same `"format"` field, with `"file"` renamed `"directory"`);
`render_json_schema` is reused completely unchanged, since it was already
format-agnostic before this feature existed - just given the directory's
own name instead of one file's (its own JSON key stays `"file"`, a small,
disclosed inconsistency with the richer JSON shape's own `"directory"`
key, accepted for the real simplicity of touching zero existing code
there).

**`--sql-mode staging` works under `--combine` too, added in a follow-up
pass right after `--combine` itself shipped** (prompted directly by the
user asking for staging support specifically, plus "make sure everything
is streamed, lightweight as much as possible"). The real blocker this
closed: `render_sql_staging`'s own per-table "Load" comment needs to name
that table's own *distinct* source file - a whole-script rendering that
assumes one shared `file_name`/`format` for every table (the shape it
had when this was first written, well before `--combine` existed) can't
do that once several files' tables are merged into one script the way
`--sql-mode inline`'s own literal `INSERT` statements already tolerate
cleanly (each table's own row-source re-reads its own real source file
directly, with no shared "the whole script has one source" assumption at
all). The fix was to stop assuming that in the first place:
`write_staging_table_body` - a new function, one table's own complete
staging-mode block (the `-- === name ===` comment, the raw staging
table, its own "Load" hint, the real typed table, the `CAST`-based
`INSERT ... SELECT`) - already took `file_name`/`format` as plain
per-call parameters rather than closing over one shared value, so
`--combine`'s own per-file loop just passes *that file's* own values on
every call. Each table's own "Load" comment names its source file's
*relative path*, not just its bare filename - `2024/sales.csv` and
`2025/sales.csv` genuinely share a bare name, and the per-engine load
commands the comment embeds (DuckDB's `read_csv_auto(...)`, SQLite's
`.import`, ...) need to point at a real, distinguishable path a user
could actually run, not an ambiguous one two different tables would
otherwise both claim. `render_sql_staging_combined_header` is `--combine`'s
own version of the shared preamble every staging script already carries
(the portability/scope-boundary prose), naming the directory instead of
one file and dropping the single `(format: {fmt})` a combined run can't
give one honest answer for - pointing at each table's own "Load" comment
for its real source file instead of implying the whole script has one.

**This same pass also converted `render_sql_staging` itself to stream
directly to a `sink: &mut dyn Write`, rather than building the whole
multi-table document as one `String` first** - a real, if long-standing,
inconsistency with `--sql-mode inline`'s own already-streaming
`render_sql_inline_flat`, prompted by the same "make everything streamed"
request. This was always a smaller memory concern than inline mode's own
motivating one (a staging table's own text is proportional to *schema*
size - column and table count - never *row* count, the actual cost this
project's whole "Streaming reads" campaign exists to eliminate), but
fixing the inconsistency was still the right call, and it's what made
`write_staging_table_body`'s own per-table extraction possible in the
first place - a function that writes one table's own block straight to a
sink, reusable identically by both the single-file `render_sql_staging`
(looping over its own `tables` map) and `--combine`'s own per-file loop
(one file's own tables at a time, interleaved with every other file's).
The old post-hoc `sql.truncate(sql.trim_end_matches('\n')...)` trailing-
newline cleanup - impossible to replicate against a sink already written
to, the identical problem `--sql-mode inline`'s own `separator_written`
mechanism was already built to solve - is replaced the same way: the
header now ends in exactly one trailing newline (not two), and every
table's own block unconditionally writes its *leading* blank-line
separator first, whether that's right after the shared header or right
after the previous table's own `INSERT` statement - so the document
always ends cleanly with no trailing blank line, with nothing to trim
after the fact.

`[OUTPUT_PATH]` (previously always rejected in directory mode) becomes
meaningful again under `--combine` - there's exactly one output artifact
now, so it names that artifact directly (including `-` for stdout,
matching every other single-output convention this tool already has).
Left unset, the default name is `<directory-basename>.dictionary.<ext>`,
written under `--output-dir` if given or the directory itself otherwise
(protected the same way the existing top-level index already is - see
`OWN_OUTPUT_SUFFIXES`).

Verified manually against a real, installed SQLite build (matching this
project's own standing `--load-into` precedent - no automated `cargo
test` spawns a real engine process): a two-file directory with a genuine
naming collision (`2024/sales.csv`/`2025/sales.csv`, both implicitly
named `sales`) produced correctly-qualified, non-colliding tables in
every one of Markdown/JSON/JSON-Schema/SQL output, each carrying that
table's own real, correct data (not bled together from the other file);
a multi-table SQLite file combined alongside a plain CSV correctly
qualified all three resulting tables; `--combine --load-into sqlite:...`
loaded both files' tables into one real, queryable shared database;
`--nrows` correctly bounded each file's own row count within the
combined output; every validation error (combining `--load-into` with
`--output-dir` or an output path) fired with the right message;
`--combine --load-into postgres:mydb` correctly reached the real
`psql`-spawn attempt (failing only because `psql` isn't installed here)
rather than the plain per-file case's own postgres/mysql rejection,
confirming the "one shared target" shape genuinely reuses single-file
mode's own unrestricted engine support. `diff` confirmed both single-file
mode and directory mode's own default (non-`--combine`) output completely
byte-identical against the pre-change binary across the entire fixture
corpus, in every output format - `render_markdown`/`render_json`'s own
refactor is a pure extraction, not a behavior change. The naming/
collision logic itself (`combine_qualifier_from_path`, `CombinedTableNamer`)
has its own portable, subprocess-free unit tests, matching how `looks_
like_own_loaded_database`'s own detection logic was tested for the same
reason in the plain directory `--load-into` phase just before this one.

`--sql-mode staging`'s own combine support was verified the same way:
two files sharing an identical bare filename (`2024/sales.csv`,
`2025/sales.csv`) produced two correctly-distinguished "Load" comments,
each naming its own real relative path, never the ambiguous shared
basename; the generated staging script's own `.import`/`CREATE TABLE`/
`INSERT ... SELECT CAST` sequence was piped into a real, installed
SQLite build with no separate load step skipped, confirming a genuinely
missing value (`age`) still correctly lands as `NULL` through the
combined script's own cast expressions, exactly as single-file mode's
own staging output already does. The streaming refactor (`render_sql_
staging`/`write_staging_table_body` writing directly to a sink instead
of building a whole-document `String`) was confirmed as pure, behavior-
preserving extraction via `diff` against the pre-change binary across
the entire fixture corpus in `--sql-mode staging`, alongside the
already-established `--sql-mode inline` sweep - zero differences in
either mode, including every already-degenerate edge fixture (a
zero-column schema, a zero-row table) this project's corpus already
carries. Clean across default/`full`, matching each build's own
established clippy baseline (full=6, default=2) exactly.
