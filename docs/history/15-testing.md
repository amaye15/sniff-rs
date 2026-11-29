## Testing

```bash
cargo +nightly test                       # the default build: every format (nightly required)
cargo test --no-default-features          # the minimal stable build: csv/tsv/json/jsonl
```

`tests/integration.rs` runs the *compiled binary* against fixtures in
`tests/fixtures/` (via `std::process::Command`, deliberately no
`assert_cmd`/`predicates` dependency — keeping test deps as lean as the tool
itself) and asserts on parsed JSON output. Coverage includes: the
leading-zero and date-format heuristics on CSV, nested object + array-of-
objects flattening with the local missing-% calculation, mixed-type count
reporting, Parquet's no-data-loss-on-strings case, Parquet's Map-column
flattening and dictionary-encoding resolution, Avro's logical-type
resolution (`date`/`timestamp-millis`/`timestamp-micros`/decimal,
including decimal nested inside a record/array/nullable union - see the
Cloud-platform file compatibility section), Excel's does-lose-data case
(the same value, opposite outcome, by design), Excel's one-table-per-sheet
output, SQLite's multi-table output and type-affinity detection, the
`json-schema` output's type mapping and nullability handling, MessagePack's
and CBOR's concatenated-records reading and their no-data-loss-on-strings
case, TOML's whole-document-as-one-row profiling and array-of-tables
flattening, YAML's multi-document-stream reading, INI's one-table-per-
section output and duplicate-key pooling, XML's homogeneous-children-as-
records detection and `@`-prefixed attribute columns, fixed-width text's
character-based column slicing and its actionable error when `--widths`
is missing, gzip/zstd transparently decompressing to their inner format
(plus an actionable error on a corrupt/mislabeled `.gz` and on `.zst`
without `--features zstd`), NumPy's structured-dtype-to-columns decoding
(including that `current_type` reflects the real declared dtype, not a
guess), its row-major positional-column reading of a plain 2D array,
`.npz`'s one-table-per-array output, Combined Log's request-splitting and
dash-as-missing conversion, Common Log's narrower column set, a
format-mismatched log line's actionable error, syslog RFC 3164's
PRI-to-facility/severity decoding and PID extraction, RFC 5424's
nilvalue-as-missing handling, dBase's current-vs-ideal-type gap on a
Numeric field that's really an integer, Stata's missing-marker-as-absent
handling and its own current-vs-ideal-type gap (a double column holding
one `NaN` alongside otherwise-integer data), SAS7BDAT being wired up
(see Known limitations for why it has no dedicated fixture), SPSS's own
current-vs-ideal-type gap on a native date variable (numeric storage,
resolved to a real date), its declared-missing-value exclusion (both
discrete and range, on top of SYSMIS), its "very long string"
reconstruction across a real segment boundary, its bytecode compression
reading identically to an uncompressed equivalent, and its `.zsav`
(zlib-block-compressed) files reading correctly (verified byte-for-byte
against the real `ambers` crate's own decode - see the Architecture
section's own SPSS entry), ORC's own current-vs-ideal-type gap on a native date column,
its RLEv2 short-repeat/direct/delta sub-encodings all reading correctly
through the full pipeline (not just their own unit-level worked
examples), its declared-missing-value exclusion via the PRESENT stream,
its dictionary-encoded strings resolving to their real values, its
decimal and nanosecond-precision timestamp decoding, every one of its
five real compression codecs (none/ZLIB/Snappy/Zstd/LZ4) reading
identically to each other, and a genuinely adversarial-shaped pre-1970
fractional timestamp failing to crash (even though this project can't
assert one particular "correct" rendered value for it - see that
fixture's own test for why), and that Markdown output never has a
trailing blank line.

**Every format also has at least one test proving a precise-grammar
semantic type (UUID/Email/IPv4/date, not just a bare scalar shape) survives
that format's own reader.** `suggest_ideal_type` itself only needs proving
once (CSV's `type_detection.csv`/`adversarial.csv` and JSON's
`nested_typed.jsonl` already do this exhaustively, since the function is
format-agnostic - it only ever sees raw strings), so the risk this layer
actually covers is narrower and more concrete: does *this specific format's
reader* hand a value to that engine unmangled? That's a real, format-
specific failure mode this project has hit before (Excel silently turning
a leading-zero zip code into a number is exactly this class of bug, for a
different heuristic) - and before this layer existed, roughly half the
format readers (Parquet, Arrow IPC, Avro, SQLite, MessagePack, TOML, INI,
CBOR, NumPy, dBase, Stata, fixed-width text, and the log formats) had never
had a single assertion checking anything beyond `current_type`/column shape.
`tests/fixtures/type_detection.<ext>` (one per format, generated with
pandas/pyarrow/fastavro/openpyxl/dbf/etc. and each verified by hand against
the compiled binary before being trusted) carries the same five columns -
`id`/`user_uuid`/`contact_email`/`ip_address`/`signup_date` - so expectations
line up across formats; dBase's copy alone renames the three longest to fit
its own 10-character field-name limit. Common/Combined Log's `host` and
`referer` columns needed no new fixture at all - the existing sample logs
already carry real IPv4/URL data, just previously unasserted. This layer
also caught a genuine, previously-unverified interaction between two
already-documented design decisions: RFC 5424 permits either a literal `Z`
suffix or an explicit numeric offset on its timestamp, and `DATE_FORMATS`
requires one single candidate format to match every value in a column - so
`sample_rfc5424.log`'s existing fixture (which mixes both forms across its
3 lines, per the RFC's own canonical example) correctly leaves `timestamp`
as a plain `String` rather than forcing a guess, verified directly against
chrono rather than assumed; a second, uniformly-`Z`-formatted fixture
(`edge_rfc5424_uniform_timestamps.log`) proves the positive case still
resolves correctly when a real sender's format is actually consistent.
Arrow IPC/Feather additionally went from zero real read coverage (only
feature-wiring was checked, since Parquet already proved the shared
`profile_arrow_batches` path) to a genuine `.arrow` fixture.

The `#[cfg(test)] mod tests` block in `lib.rs` additionally has an
adversarial/robustness section (see the design-philosophy note above) that
every validator must survive without panicking - hostile unicode, control
characters, injection-style payloads, extreme length - plus proof that
every checksum genuinely discriminates near-miss values rather than just
checking shape.

`tests/integration.rs` mirrors this at the full-pipeline level (reader +
heuristics + renderer together, via the compiled binary) with its own
adversarial section, backed by two kinds of dedicated fixtures:
`tests/fixtures/adversarial.csv` packs one column per semantic type with
values deliberately corrupted away from it (a UUID one character short, a
credit card with its Luhn digit tampered, an IPv4 octet of 256, a "mostly
UUID" column with one non-UUID value mixed in, SQL/shell/template-
injection-style payloads, heavy unicode/emoji/CJK/zero-width-space
content) plus the two silent-data-loss cases described above (a literal
"infinity"/"NaN" value, a digit string beyond i64's range) - every single
column is asserted to *not* resolve to the type it was corrupted away
from, and the two loss cases are asserted to carry their explicit notes.
A family of `tests/fixtures/malformed_*` files (an empty file, a header
with zero data rows, an all-whitespace file, a UTF-8 BOM-prefixed file, a
file with a ragged/inconsistent column count, a file with genuinely
invalid UTF-8 bytes, and a 200-levels-deep nested JSON document) each get
a test asserting the tool either produces sane output or fails with a
clean, actionable error naming the actual problem - never a panic, and
for the deeply-nested JSON case specifically, never a stack overflow
(serde_json's own built-in recursion limit is what actually protects
`profile_json_path`'s own recursive flattening here, confirmed rather
than assumed). A matching `malformed_deeply_nested.xml` fixture covers the
same adversarial shape for XML - the one nested format that needed an
actual code fix (`xml_nesting_too_deep`) rather than just a test locking in
already-correct behavior, since `xmltree` has no recursion guard of its own
(see the design philosophy section above for how this was found).

Every other format also has its own malformed-input test now (CSV/JSON's
own dedicated fixtures above predate this and are more varied; every other
format gets one `tests/fixtures/malformed_garbage.<ext>` fixture -
readable text with the right extension but none of the real format's
structure - and one `#[cfg(feature = "...")]`-gated test asserting a
clean, actionable error rather than a panic, via the shared
`assert_fails_without_panicking` helper). This was verified empirically
against every format *before* being written up as a test, not assumed:
feeding each reader random garbage, and separately a truncated-halfway
copy of a real fixture, confirmed every one of them already propagates
the underlying crate's own error through `?`/`with_context` rather than
unwrapping - so none of this needed a code fix, only the coverage locking
it in. One genuinely interesting, non-obvious finding from that
verification: TOML/YAML/INI can *fail to error at all* on a truncated
file if the cut happens to land at a syntactically valid boundary (e.g.
right after a complete `key = value` line) - not a bug, just how lenient
plain-text formats degrade, the same way a CSV truncated after a complete
row also "just works" with fewer rows.

A third `tests/fixtures/edge_*` family covers structurally *valid* but
degenerate input, as opposed to malformed/garbage: a zero-row Parquet
file (schema present, no data), a zero-record Avro file, a SQLite table
with no rows, an Excel workbook with a header-only sheet plus a separate
sheet with unicode content (café/日本語) in the same file, an XML document
whose root element has no children (a clean "nothing to profile" error,
not a crash) alongside a separate unicode-content XML document that does
work, a zero-length NumPy array, a JSON `[]`/`{}` top-level value, a JSON
field that's `null` in every record, and a genuinely zero-byte file for
every format lenient enough to treat that as "zero records" (MessagePack/
CBOR/TOML/YAML) versus INI, whose own reader treats zero sections as an
error instead - a real, documented difference between formats' own
conventions, not an inconsistency in this tool. Rounding out the same
family: a zero-byte fixed-width file (a hard, correct error - there's no
header to derive column meaning from even with `--widths` given, unlike
every other empty-file case here which at least has a schema or fixed
column set to fall back on), a gzip file whose *decompressed* content is
itself zero bytes (transparent decompression still applies before the
empty-CSV case is reached), and empty Common Log/syslog files (both fall
back to their own fixed, format-defined column set, same shape as the
header-only-CSV case). Every case here was verified empirically first,
the same as the malformed-input family: none of it needed a code fix, all
of it was already handled correctly and simply lacked a test locking the
behavior in.

**Real-world corpus validation** is a distinct exercise from the fixture-
based testing above: rather than synthetic or hand-crafted files, this ran
the compiled binary against large *external* corpora of real, messy data no
one on this project authored, specifically to check for crashes and
correctness gaps that only show up at real-world scale and variety. Two
corpora, neither committed to the repo (both are large, externally-hosted,
and not this project's to redistribute - the fixtures the findings produced
*are* committed, see below): the HPI Pollock data-loading benchmark's
`survey/csv` directory (3,712 real CSVs crawled from government/open-data
portals as part of their own published study of 245,000+ files' RFC-4180
violations) and the public, 35,000-row "Ask A Manager" salary survey (real
human-entered free text - job titles, locations, currencies, salaries with
thousands separators).

The first pass through Pollock only sampled part of its second corpus -
`polluted_files/csv`, 2,290 synthetic structural-pollution files - testing
just the 21 unique whole-*file*-level pollution variants (delimiter/quote/
escape character changed, multi-row headers, a preamble, a multi-table
file, no header, an empty file, CRLF/CR/LF-only line endings, no trailing
newline) plus the unmodified `source.csv`, on the mistaken assumption that
the remaining 2,268 files were near-duplicate variants of one already-
covered shape. They weren't: that remainder is actually three more
pollution families entirely (`row_more_sep_row*`/`row_less_sep_row*`/
`row_field_delimiter_*`, each injecting a ragged row at every possible
row/column position in the base file), never sampled or even enumerated in
the first pass. A corrected, genuinely exhaustive run covers all 2,290
files: zero panics, 260 parse successfully, and 2,030 fail with a clean,
actionable `found record with N fields, but the header has M fields`
error. That high error rate is the *correct* outcome, not a gap - these
three families are Pollock's own adversarial fuzzing, deliberately
injecting a single ragged row at a random position in an otherwise-clean
84-row file specifically to test whether a system correctly *rejects*
genuinely inconsistent data. Silently tolerating them would mean guessing
which of two shapes is right with no structural basis for the guess -
exactly what this project refuses to do everywhere else in this file.

The `survey/csv` corpus (all 3,712 files, run exhaustively both times) is a
better test of legitimate real-world messiness rather than deliberate
fuzzing: every one of the 3,712 now resolves successfully - zero errors,
zero panics. That wasn't true on the first pass (3,709 succeeded, 3 failed
with a clean ragged-row error) - going back and asking whether that
error was actually the right answer, rather than treating "clean error,
no panic" as good enough, is what led to the second preamble-detection
signal documented above. Pollock's 21 unique whole-file pollution variants
also produced zero crashes on every pass - delimiter/quote/escape
mismatches correctly surface as a clean ragged-row error rather than a
silent misparse, exactly as documented above (this was written before
CSV dialect detection existed - see "Gap audit 3"; `--delimiter` is still the
explicit override).

This pass is what found all three real bugs described in the preamble-
detection entries above (the previously-undetected header-swallowed-by-
banner-row behavior, the seek-poisoning ragged-row panic introduced while
fixing it, and the row-count-line-misread-as-ragged-data gap found by
going back and re-examining what "clean error" was actually hiding) - real-
world testing here served the same role adversarial fixture testing
already serves elsewhere in this file: surfacing failures no one would
have thought to write a synthetic test for in advance, and - just as
importantly - surfacing the gap in the *validation methodology itself*
(an unverified assumption about which files a large external corpus
contains) the same way this file's adversarial-testing discipline exists
to surface gaps in the *product*. `tests/fixtures/preamble.csv`,
`tests/fixtures/row_count_preamble.csv`, and their five integration tests
distill both findings into small, permanent, committed regression tests,
so the external corpora themselves don't need to be present for `cargo
test` to keep proving the fixes hold.

The same exercise was repeated for the JSON reader, against two more
external corpora, neither committed for the same redistribution reason as
above: `nst/JSONTestSuite` (318 files - 95 valid-JSON files that a
compliant parser must accept, 188 invalid-JSON files it must reject, 35
implementation-defined edge cases where either outcome is acceptable but a
crash never is) and 43 real nested JSON/JSONL tables from the RealNest
benchmark's 1024-row sample data (GitHub Archive events, AWS public
blockchain and genomics data, OpenStreetMap, cord-19 research-paper
parses). Before the two fixes described in the design philosophy section
above, only 13/95 valid files were accepted; after, 95/95, with the
invalid/edge-case buckets unaffected (186/188 rejected, 35/35 survive) and
zero panics throughout. The RealNest sweep found zero failures on any of
the 43 real tables, up to 14,703 flattened columns on the deepest one
(`cord-19-document_parses`), confirming the recursive flattening engine
holds up on real production-scale nested payloads rather than just
synthetic fixtures - spot-checking one output by hand
(`gharchive-PushEvent`) also showed the semantic-type heuristics firing
correctly on genuine production API data for the first time in testing
(`commits.sha` correctly flagged as matching SHA-1 hex-digest length,
`commits.url` resolved to `URL`). `tests/fixtures/
edge_pretty_printed_single_object.json`,
`tests/fixtures/edge_top_level_scalar_array.json`, and their own
integration tests (plus five `#[cfg(test)]` unit tests directly on
`read_json_values`/`columns_from_json`) lock both JSON fixes in
permanently, the same pattern as the CSV findings above.

The same exercise, a third time, for the YAML reader: `yaml/yaml-test-suite`
(406 test cases extracted from its own meta-YAML format via a small
one-off Python script, not committed - see the design philosophy section
above for the exact before/after numbers) played the role JSONTestSuite
played for JSON, and found the identical class of gap. Separately, 128
real Kubernetes manifests from the `ContainerSolutions/kubernetes-examples`
collection - zero failures, zero panics. One genuinely interesting
methodology wrinkle surfaced along the way, worth recording since it's a
trap any future real-world-corpus pass could fall into again: a plain
sweep script built around `while IFS= read -r f; do ...; done < file_list`
(or the equivalent with a bash array populated via process substitution)
intermittently hung indefinitely partway through the k8s manifest sweep in
this environment, with zero panics, zero errors, and zero progress output
- not a sniff-rs bug (confirmed by then re-running the same 128 files
through a small Python `subprocess.run(..., timeout=10)` wrapper instead,
which completed cleanly with zero failures - the per-call timeout alone
is proof no individual invocation ever actually hung). The likely cause
was an interaction between this session's shell-command hook tooling and
a long-running loop construct, not anything YAML- or sniff-rs-specific,
but the lesson generalizes: prefer a subprocess-based sweep script with an
explicit per-file timeout over a raw shell loop for any future exhaustive
corpus pass, since it's both more reliable *and* gives a genuine hang a
way to be caught and reported instead of silently stalling the whole
sweep. Fixing the YAML gap also surfaced a stale test assumption, not a
product bug: `tests/fixtures/malformed_garbage.yaml` (a hand-written
sentence of plain prose, meant to simulate "readable text, no real
structure") was quietly valid YAML all along - any single unquoted line
is a legal YAML plain scalar - so it only ever passed
`malformed_yaml_fails_cleanly` as a side effect of the mapping-only gate
this pass removed. Replaced with genuinely invalid YAML (an unterminated
quoted scalar), verified directly against `serde_norway` before trusting
it, rather than loosening the test's own intent.
`tests/fixtures/edge_yaml_scalar_sequence.yaml` and its own integration
test, plus three `#[cfg(test)]` unit tests on `columns_from_yaml`, lock
the YAML fix in the same way.

A fourth pass, for Parquet/Arrow: the official `apache/parquet-testing`
corpus (79 files in `data/` that should all read cleanly, 22 deliberately
adversarial files in `bad_data/` named after real `apache/arrow-rs`
GitHub issues). Before any fix: 72/79 good files read successfully, zero
panics on either directory. After the two fixes described in the design
philosophy section above (per-column JSON-conversion isolation, and
enabling `chrono-tz`): 75/79, with the remaining 4 (plus 7 of the 22
adversarial files still being accepted rather than rejected) confirmed to
be limits of the underlying `parquet`/`arrow` crate's own metadata/batch
decoding, not this project's code - the same "delegate real parsing to
the crate" boundary the YAML pass drew. `tests/fixtures/
edge_map_non_string_key.parquet` and `tests/fixtures/edge_named_timezone.parquet`
(both generated with `pyarrow`, matching this project's own established
fixture-generation convention rather than vendoring a third-party file
even though `parquet-testing` is Apache-2.0 licensed and permits it) and
their integration tests lock both fixes in - the named-timezone fixture's
test was added in a follow-up coverage audit after the original pass
verified the fix manually but hadn't yet turned it into a committed
regression test; its own comment records that the fix was re-confirmed by
temporarily reverting `chrono-tz` and rebuilding before the test was
trusted, not just assumed correct from the earlier manual check.

A fifth pass, for Avro: the Apache Avro project's own interop test data
(`share/test/` in the `apache/avro` repo - weather data in several
compression codecs, RPC request/response fixtures) combined with the
`userdata1-5.avro` files from Teradata/kylo's sample-data collection - a
widely-reused, real-shaped synthetic dataset (names, emails, IPs, credit
cards, timestamps) rather than something built for this project. Before
any fix: 10/19 files read successfully, zero panics. After the two fixes
described in the design philosophy section above (Snappy/zstd codec
support, non-record top-level schemas): 19/19, and the same real-userdata
sweep is also what surfaced the `is_email` non-finding documented there -
checking a heuristic's output against real data and confirming it's
already correct is as much a part of this validation pass as finding
things that are actually broken. `tests/fixtures/edge_avro_snappy_codec.avro`
and `tests/fixtures/edge_avro_scalar_records.avro` (both generated with
`fastavro`, matching this project's fixture-generation convention) plus
two integration tests lock both fixes in.

A follow-up coverage audit across all five passes above (prompted by an
explicit request to double-check every finding actually got a committed
regression test, not just a fix and a manual verification) closed two
more real gaps it found: the Parquet named-timezone fix (see above) had
been verified by hand but never turned into a test, and the JSON reader's
zero-byte-file behavior (`n_structure_no_data.json`/`n_single_space.json`
from the JSONTestSuite sweep both being treated as zero records, matching
every other lenient format) had been confirmed correct during that sweep
but was the one format in that family without a committed
`edge_empty_doc.<ext>` test locking it in - `json_zero_byte_file_produces_an_empty_table_not_a_crash`
closes that gap alongside `msgpack`/`cbor`/`toml`/`yaml`'s existing
equivalents. A third addition, `is_email_accepts_real_domains_with_digits_and_hyphens`,
turns the Avro pass's `is_email` non-finding from a claim in this document
into something a future change to that function would actually have to
break a test to get wrong.

A sixth pass covered two more formats with clean results. **SQLite**:
two well-known real sample databases, Chinook (a ~1MB digital-media-store
schema, 11 tables) and a SQLite port of Northwind (~25MB, 13 tables).
Both read correctly on the first try - real email/date/URL columns
resolved to their semantic types, a genuine SQLite type-affinity mix
(Northwind's `Order Details.UnitPrice` storing both integer and float
values interchangeably) was correctly reported as `mixed(...)`, and a
real table name containing a space (`"Order Details"`) round-tripped
without incident. The one thing worth locking in rather than just
confirming by hand: Northwind ships 18 real SQL Server-style VIEWs
(several also space-named) alongside its 13 real tables, and none of
them leaked into the output - `columns_from_sqlite`'s own
`WHERE type='table'` query already excludes them structurally, but
nothing had ever tested that a real database with real views actually
exercises this correctly. `tests/fixtures/edge_sqlite_view_excluded.sqlite`
(a table plus a view built from it, both space-named) and
`sqlite_excludes_views_and_handles_table_names_with_spaces` now do.

**TOML**: the official `toml-lang/toml-test` conformance suite (268
files that must be accepted, 509 that must be rejected) plus 41 real
`Cargo.toml` files pulled from this machine's own crates.io registry
cache (including this project's own). Result: 268/268 valid files
accepted, 41/41 real files accepted, zero panics anywhere. 500 of the
509 invalid files were correctly rejected; the remaining 9 (a datetime
missing seconds, a trailing comma in an inline table, an invalid `\x`
string escape) were checked individually and confirmed to be the
underlying `toml`/`toml_edit` crate's own parsing leniency - the exact
same "delegate real parsing to the crate, don't second-guess it" boundary
already drawn for YAML above, not a gap in this project's code. No fix
was needed for TOML at all - the cleanest result of any format pass in
this document, and worth recording as such rather than only writing up
passes that found something broken.

A seventh pass, for XML: six genuinely real files rather than a
synthetic or crawled corpus - live RSS feeds from BBC News, NASA, and
Hacker News, a real, large Maven `pom.xml` (Apache Maven's own, 244
flattened columns, nesting seven levels deep through real plugin
configuration), a real sitemap.xml, and a real SVG icon. All six read
correctly with zero panics - deeply nested real configuration, mixed
scalar/object arrays (BBC's RSS mixes a plain-text `<link>` with an
Atom-namespaced `<link href="..."/>` under the same flattened name,
correctly triggering the documented "no partial credit" mixed-array
fallback), and genuine multi-dot attribute names (Maven's own
`combine.children` inheritance directive) all handled without incident.
One real, valuable gap this pass did find: see
`matching_date_format_recognizes_rfc2822_with_literal_gmt_zone` in the
design philosophy section below.

An eighth pass, for Excel: three genuinely real `.xlsx` files (a
cyclone-tracking dataset, Microsoft's own "Financial Sample" demo
workbook, and Kaggle's `MessyData.xlsx`). All three read successfully
with zero panics - but every single one of them exposed the same real,
high-impact bug: a native Excel date/datetime column silently rendered
as a meaningless raw day-count serial (`44652`) instead of a date. See
the `xlsx_cell_to_string`/`ExcelDateTime` entry in the design philosophy
section above for the full root-cause and fix writeup - it's flagged
there as the single most impactful finding of this entire real-world
validation effort, since date columns are close to ubiquitous in real
spreadsheets and every one of them was affected before the fix.
`tests/fixtures/edge_xlsx_native_date_cells.xlsx` (written with real
Python `datetime` values via `openpyxl`, deliberately not the
date-shaped-string approach `type_detection.xlsx`'s existing
`signup_date` column already used, which is exactly why that fixture
never caught this) and its integration test lock the fix in.

A ninth pass, for NumPy: TensorFlow's own real MNIST `.npz` (the exact
file `tf.keras.datasets.mnist.load_data()` downloads) alongside four
more real files generated directly from scikit-learn's bundled real-
world datasets (Iris as a structured/record-dtype `.npy`, Diabetes as a
plain 2-D `.npy`, Wine as an `.npz`, California Housing as a larger
~20,000-row `.npy`). All five reads succeed with zero panics - and one
real gap this pass found: see the `.npz`-per-array-isolation entry in
the design philosophy section above. MNIST's own two label arrays
(`y_train`/`y_test`) went from "never profiled at all, because the
archive's other two arrays are 3-D images" to profiling normally
alongside a clear, disclosed explanation for the two that still
correctly can't be.

A tenth pass covered the log formats: `loghub`'s real `Linux_2k.log` (a
genuine excerpt of an actual production `/var/log/messages`) for
`--format syslog`, and a real 10,000-line Apache access log (Elastic's
own published example dataset) for `--format combined-log`. The access
log needed no fix at all - every field resolved correctly, and its one
parse failure was confirmed to be genuine corruption already present in
the source file. The syslog file found two real gaps; see the `<PRI>`-
optional and tag-grammar entries in the design philosophy section above
for the full writeup, including the empirical check (reading every
resulting `tag` value from the *entire* real file by hand, not just
confirming it didn't error) behind trusting the loosened grammar.
`tests/fixtures/sample_rfc3164_no_pri.log` (three lines lifted directly
from the real file's own shapes: a PRI-less line with `[pid]`, the
recurring `"syslogd 1.4.1: restart."` space-containing-tag line, and a
kernel-style message with embedded brackets/colons that must not be
mistaken for tag/pid structure of its own) and its integration test lock
both fixes in together.

An eleventh pass covered three more formats. **Stata**: three real,
official Stata-press example datasets (`auto.dta`, the canonical
teaching dataset; `census.dta`, real US state-level demographic data;
`nlswork.dta`, a genuinely large ~28,000-row longitudinal survey with
missing-value rates up to 32.6% on some columns) - all three read
correctly with zero panics and zero fixes needed. **dBase**: a real US
Census Bureau TIGER/Line shapefile's `.dbf` component (56 US states/
territories, extracted from the actual ZIP the Census Bureau publishes)
- also zero panics, zero fixes needed; FIPS codes correctly flagged for
leading zeros, land/water area columns correctly showing the
declared-`f64`-but-really-`i64` gap this project's dBase reader is
specifically built to surface. **INI**: `php.ini-production` (the real,
1,878-line file PHP ships and countless servers deploy verbatim) and a
real Samba `smb.conf` - one real gap found; see the `on`/`off` boolean
entry in the design philosophy section above.

A twelfth pass covered MessagePack and CBOR, found via the same reasoning
that motivated every other bridge-format check in this project: both
formats decode into a `serde_json::Value`-shaped tree the same way JSON,
YAML, and Avro do, so a structural bug found in one of those readers'
"must decode to an object" dispatch logic was worth checking for in the
other two directly, rather than assuming it was JSON/YAML/Avro-specific.
It was there. Confirmed with genuine, real-shaped data rather than a
synthetic edge case: a bare top-level array of five sensor-reading floats
(`[23.5, 24.1, 23.8, 22.9, 24.4]`, generated with Python's `msgpack` and
`cbor2` libraries, modeling the IoT/telemetry payloads both formats are
commonly chosen for specifically because they're compact binary
encodings) failed outright on both readers with `"expected each
MessagePack/CBOR record to decode to a map"`, even though the exact same
shape - a top-level array of scalars - had already been fixed for JSON
and YAML. Both `columns_from_msgpack` and `columns_from_cbor` now apply
the identical fallback: if every top-level value is a JSON object, profile
as records as before; otherwise profile the whole set as a single
`"value"` column via `profile_json_path`, with top-level nulls filtered
out first (the same precondition `profile_json_path` already requires of
every other caller). Locked in with `tests/fixtures/
edge_msgpack_scalar_array.msgpack` / `edge_cbor_scalar_array.cbor`
(the same five-float sensor-reading data used to find the bug, generated
directly into the fixtures directory rather than left as a scratch file).

This pass also surfaced a genuine, format-specific quirk in the existing
adversarial coverage, not a new bug: `malformed_garbage.msgpack` (the
same "readable text, wrong structure" convention every other format's
`malformed_garbage.<ext>` fixture uses) turns out to *not* be invalid
MessagePack at all. MessagePack's positive-fixint encoding defines the
single-byte range `0x00`-`0x7f` as meaning the integer of that same
value - which is byte-for-byte identical to the 7-bit ASCII range, so any
plain ASCII text is, by construction, already a legal MessagePack value
stream: a sequence of small non-negative integers (`'t'` = 116, `'h'` =
104, `'i'` = 105, ...). Before this pass's fix, the fixture's test only
passed by accident, via the unrelated "must decode to a map" bail this
pass just removed - not because the bytes were actually malformed. Now
that a non-map top-level stream correctly falls back to a `"value"`
column instead of erroring, the fixture decodes successfully and
correctly, so `malformed_msgpack_fails_cleanly` was repointed at a new
`tests/fixtures/malformed_truncated.msgpack` (a `str8` header declaring a
200-byte string with only 3 bytes actually supplied - a genuine,
verified-to-error truncation), and the previous fixture's real, surprising
behavior is now its own locked-in test,
`msgpack_ascii_garbage_text_decodes_as_a_stream_of_small_integers`, rather
than an accidental pass. CBOR's own `malformed_garbage.cbor` needed no
equivalent fix - CBOR's major-type encoding (top 3 bits of each byte) does
not have the same overlap with printable ASCII, confirmed by checking that
fixture still fails cleanly after this pass's fix, not assumed from the
MessagePack finding.

The crate is a lib (`src/lib.rs`) plus a thin binary (`src/main.rs` that
just calls `sniff_rs::run()`), so besides the black-box integration tests
there's also a `#[cfg(test)] mod tests` at the bottom of `lib.rs`
unit-testing the heuristic functions directly (`suggest_ideal_type`,
`has_leading_zero`, `matching_date_format`, `describe_kinds`) — they're
the part most likely to grow subtle bugs under a small direct test. Most
of these stay private, reachable from `#[cfg(test)]` without needing
`pub`; `suggest_ideal_type` itself is the one exception, made `pub` for
`benches/heuristic_engine.rs` to call directly - see "Benchmarking" below.
`run()` remains the crate's only *supported* entry point; the rest of the
public surface (currently just that one function) exists for benchmarking
access, not as a general-purpose library API for other crates to build on.
