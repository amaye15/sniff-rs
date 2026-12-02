# No Python anywhere

CLAUDE.md rule 11 says that all code in this repository is Rust: the
product, the tests, the tools, the oracles, the fixture generators, and the
CI and release scripts. The work has three parts. This file records each
part as it lands. The spec is `docs/plans/00d-no-python.md`.

## Part 0d-1: CI, tests, release and benches

### What changed

- **Tests.** Six integration tests made a fixture with a program on the
  fly. Each test now builds its bytes in Rust. The `python()` helper is
  gone. No test starts a program other than the `sniff-rs` binary, `git`,
  and the database programs that the load tests already used.
- **CI.** `.github/workflows/ci.yml` no longer installs Python or pip
  packages. A new `tools` job runs `fmt`, `clippy` and the tests of the two
  generator crates.
- **Release.** `xtask homebrew VERSION SUMS_FILE` replaces
  `dist/homebrew/render.py`. The `homebrew` job in `release.yml` builds
  and runs it.
- **Bench files.** The crate `tools/gen_bench_fixtures` replaces
  `benches/fixtures/generate.py`.
- **Scale inputs.** The crate `tools/gen_scale` replaces
  `tools/gen_scale.py`.
- The three Python files are deleted.

The `sniff-rs` binary did not change. `xtask compare` reports no
difference on any fixture (numbers below).

### The six tests

| Test | What the Python did | What the test does now |
|---|---|---|
| `csv_with_bom_and_gzip_both_handled` | `gzip.compress` of `malformed_bom.csv` | `flate2::write::GzEncoder` (new dev-dependency). The test also asserts that the fixture starts with a UTF-8 BOM. |
| `zstd_decompresses_trailing_comma_fixture_transparently` | Ran the `zstd` program. The test skipped that half when the program was missing. | `zstd::encode_all` from the `zstd` dev-dependency. The half no longer skips. |
| `npy_nrows_stops_reading_before_a_truncated_tail` | `numpy.save` of a 1000 x 4 float64 array | `npyz` (dev-dependency) writes the same array to memory. The test truncates it as before. |
| `spss_nrows_stops_reading_before_a_truncated_tail` | `pyreadstat.write_sav` of 1000 rows (`id`, `name`) | `ambers::write_sav` (dev-dependency, uncompressed) with an `arrow57` batch of the same rows. The test truncates it as before. |
| `graph_samples_deepens_overlap_evidence_on_raw_files` | `sqlite3` module built two tables | `rusqlite` (dev-dependency) builds the same two tables and the same rows. |
| `fastq_gz_reads_through_the_wrapper` | (not Python) ran the `gzip` program and skipped the test when it was missing | `flate2` gzip. The test no longer skips. |

The spec named `orc_all_types_schema_maps_correctly` as a sixth test that
calls `python()`. It does not. It only reads the committed
`type_detection.orc`, so it needed no change. The sixth test that needed a
change was `fastq_gz_reads_through_the_wrapper`, which ran an outside
program.

Every assertion of every test is kept. The `zstd` and `fastq.gz` tests now
assert where they used to skip.

### The Homebrew formula

`xtask homebrew` is `std` only. It compiles the template
`dist/homebrew/sniff-rs.rb` into the binary and prints the formula on
stdout. It does what `render.py` did:

- it replaces `version "0.1.0"` and each `/v0.1.0/` in a URL;
- it replaces each `UPDATE_ME_FROM_SHA256SUMS_TXT` with the checksum of the
  archive on the `url` line above it;
- it fails with `no checksum for <archive>` when the sums file lacks one.

**The planned oracle could not run.** The spec asked for a byte comparison
with the formula that the v0.1.0 release pushed to the tap. That formula
does not exist:

- The `homebrew` job of the v0.1.0 run (`release` workflow, run
  38081569726) ended as `success`, but its `Render and push formula` step
  was `skipped`. The step runs only when the `HOMEBREW_TAP_TOKEN` secret is
  set.
- The tap repository `amaye15/homebrew-sniff-rs` does not exist. The
  `homebrew-tap` repository of the same account holds one other formula,
  `dtk.rb`.

**The oracle used instead:**

1. `gh release download v0.1.0` gave `SHA256SUMS.txt` (four `.tar.gz`
   lines and one `.zip` line).
2. A separate `awk` program (`awk` is not Python; it implements the same
   rules from the `render.py` text) rendered the template for `0.1.0`.
   `cmp` found the output byte-identical to the output of `xtask
   homebrew 0.1.0`. This is the check that renders the same text as the
   Python did.
3. The same comparison for a made-up version `12.34.5` with made-up
   checksums: byte-identical.
4. The comparison can fail. One digit changed in the sums file made `cmp`
   report a difference at the matching `sha256` line.
5. The release `.tar.gz` archives were downloaded. `shasum -a 256` of
   each archive equals the checksum in `SHA256SUMS.txt`, and the
   rendered formula holds exactly those four values, each on the `url`
   line of its own archive.
6. `ruby -c` accepts the rendered formula (`Syntax OK`).
7. The error case (a sums file with three lines) fails in both programs
   with `no checksum for sniff-rs-x86_64-unknown-linux-gnu.tar.gz`.

The template comment now names `xtask homebrew` and not `render.py`. That
comment is the only difference between the formula of the old template and
the formula of the new template (a `diff` of the two renderings for 0.1.0
shows only the comment lines).

**Not covered.** No formula was installed with `brew`. The release
workflow step is not run by CI. The workflow change (a stable toolchain
step and `cargo run -q --release --manifest-path tools/xtask/Cargo.toml --
homebrew ...`) was checked by reading and by running the same command line
locally, not by a tag push.

### Bench fixtures: `tools/gen_bench_fixtures`

The spec allowed an `xtask` subcommand or a separate crate. It is a
separate crate, because it needs `arrow`, `parquet`, `rusqlite` and
`rust_xlsxwriter`, and `xtask` stays `std` only.

- The pandas script seeded NumPy's legacy `RandomState` with 42. The crate
  reproduces that generator: MT19937 from the `rand_mt` crate, then
  `random_sample` (two 32-bit draws), `uniform`, the masked `randint` that
  `choice` uses, and `np.round(x, 2)` as `rint(x * 100) / 100`.
- Unit tests pin the generator to the known NumPy values for seed 42:
  `rand()` gives `0.3745401188473625, 0.9507143064099162, ...`, and
  `randint(0, 100, 10)` gives `51, 92, 14, 71, 60, 20, 82, 86, 74, 74`.

**Check against the committed files** (`benches/fixtures`, written by pandas
2.3.3 and pyarrow 24):

| File | Result |
|---|---|
| `comparison_data.csv` | Byte-identical (789,684 bytes). |
| `comparison_data.json` | Byte-identical (1,509,635 bytes). |
| `comparison_data.sqlite` | The `.dump` of both files is identical (10,012 lines). The file bytes differ. |
| `comparison_data.parquet` | `sniff-rs` gives identical output (see below). The bytes differ: another writer, another file size. |
| `comparison_data.xlsx` | `sniff-rs` gives identical output (see below). The bytes differ. |

`sniff-rs` (the baseline binary) ran on each committed file and on the new
file, in all five output modes (md, json, json-schema, sql inline, sql
staging). All 25 pairs of outputs are identical. So the columns, types,
statistics, sample values and value sketches are the same. The committed
files were not replaced. The unit test `csv_and_json_match_the_committed_fixtures`
keeps the CSV and JSON equal to the committed bytes.

The check can fail: with the seed changed from 42 to 43, the test fails.

**Not covered.** The Parquet and Excel files were compared through
`sniff-rs`, not through an independent reader. The Parquet row-group
layout and the Excel styles differ from the pandas files. The benchmark
times were not re-measured.

### Scale inputs: `tools/gen_scale`

The spec named an `xtask gen-scale` subcommand. It is a separate crate for
the same reason as above (`rusqlite` for the SQLite files). The path is
`tools/gen_scale`.

The Python script used `random.Random(7)` (files) and `random.Random(11)`
(tables). The crate reproduces that generator, so the same arguments give
the same files: MT19937 from `rand_mt` with the seeding of the `random`
module (`init_by_array`), then the algorithm of `random()`, `randrange()`,
`sample()` (both the pool path and the set path) and `choices()`.

The unit tests pin the generator to known values of the `random` module:
the first five `random()` values of seed 42, the first value of seeds 0 and
1, `randint(1, 100)` ten times for seed 42, `sample(range(100), 3)` (set
path, `81, 14, 3`), `sample(range(10), 3)` (pool path, `1, 0, 4`) and
`choices`.

The Python script could not run, so there is no Python output to compare
with. The spec says to compare with the numbers of Phase 10 in
`31-connect-everything-roadmap.md` in that case. Those numbers are
rounded, so this check shows the same size and shape, not byte equality.
`sniff-rs graph` and `sniff-rs rank` ran on the new inputs, with the
baseline binary, on a machine that was busy with other builds (so the
times are higher than in the Phase 10 record and only memory and counts
are compared):

| Input | Phase 10 record | This run |
|---|---|---|
| 50,000 files, `graph` | 1 million `mentions` links; 1.0 GB; a 317 MB `graph.json` | 50,000 files, 70,303 nodes, 1,029,466 links, 999,466 of them `mentions`; 0.98 GB (982,695,936 bytes); `graph.json` of 333,030,874 bytes (317.6 MiB) |
| 1,000 SQLite files of 100 tables, `graph` | 200,000 links; 0.9 GB | 101,220 nodes, exactly 200,000 links (100,000 `contains`, 100,000 `has_schema`); 0.92 GB (919,814,144 bytes) |
| one SQLite file of 10,000 tables, `rank` | 112 MB; the note about names held by more than 512 tables | 110.7 MB (110,739,456 bytes); the same note about 5 names |

The counts and sizes agree with the record. The exact link count of
200,000 and the size of the `graph.json` match.

**Not covered.** The files were not compared byte for byte with the Python
output. The old script is deleted. Timings were not compared.

### Verification of the whole change

All of these ran on the branch, after the last code change:

| Step | Result |
|---|---|
| `cargo +nightly test --release` | Pass: 849 unit tests (10 ignored) and 898 integration tests. |
| `cargo test --release --no-default-features` | Pass: 542 unit tests (7 ignored) and 337 integration tests. |
| `cargo +nightly fmt --check` | Pass. `cargo +nightly fmt --check` also passes in `tools/xtask`, `tools/gen_bench_fixtures` and `tools/gen_scale`. |
| The CI lint (`cargo +nightly clippy --all-targets -- -D warnings -A ...`) | No warnings. `clippy --all-targets -D warnings` is also clean in the three tool crates. |
| Tests of the tool crates | `xtask` 7, `gen_bench_fixtures` 4, `gen_scale` 6: all pass. |
| `xtask compare` (baseline built from the base commit 8fcfe01, against the branch) | 3,695 runs, 0 differ. The two release binaries are byte-identical (`cmp`), because no file in `src/` changed. |
| `xtask sweep target/release/sniff-rs tests/fixtures` | 3,754 runs, 0 problems (exit codes: 0 in 3,127 runs, 1 in 627 runs). |
| `xtask features` | 39 features checked. 4 have a warning, and all 4 warnings are dead-code warnings that exist at the base commit and that phase 0b removes: `parquet` (1), `cjk` (1), `sas7bdat` (2), `markdown` (6). This change touches no file in `src/`. |

**The oracles can fail.** Each new check was broken once and failed:

- The five test fixtures: a gzip file cut to 10 bytes, a zstd file cut to
  8 bytes, an `.npy` and a `.sav` file with no truncation, and a `jobs`
  table with no shared values. All five tests failed. The mutations were
  then removed, and the five tests passed again.
- `gen_bench_fixtures`: with seed 43, the byte comparison with the
  committed CSV and JSON failed.
- `gen_scale`: with the seed of the generator changed, five of the six
  tests failed.
- `xtask homebrew`: one changed digit in the sums file made `cmp` report a
  difference.

### Differences from the spec

- `xtask bench-fixtures` and `xtask gen-scale` are the crates
  `tools/gen_bench_fixtures` and `tools/gen_scale`, so `xtask` stays `std`
  only (it builds in seconds).
- The Homebrew byte comparison with the tap could not run. See above.
- The sixth test in the spec list was not a `python()` user. A different
  test (`fastq_gz_reads_through_the_wrapper`, which ran `gzip`) took its
  place.

## Part 0d-2: vector and fixture generators

### What changed

- A new crate, `tools/oracles`, holds thirteen ports. Its README lists each
  check, how to run it and what it needs. The crate is separate from the
  sniff-rs build and has its own `Cargo.lock`.
- Nine ports write **vector files** (files that a unit test reads). Three of
  them write the vectors of a folder of real files. Two of the three
  (`code-vectors` and `code-ts-vectors`) write only that.
- Four ports write **fixture folders**: `edge_graph_audio`,
  `edge_graph_images`, `edge_graph_geotime` and the `edge_msg_*.msg` files.
- Thirteen Python scripts are deleted: `gen_regex_vectors.py`,
  `gen_address_vectors.py`, `gen_people_vectors.py`, `gen_cjk_vectors.py`,
  `gen_code_vectors.py`, `gen_code_access_vectors.py`,
  `gen_code_ts_vectors.py`, `gen_sql_vectors.py`, `gen_ddl_vectors.py`,
  `make_audio_fixtures.py`, `make_image_fixtures.py`,
  `make_geotime_fixtures.py` and `make_msg.py`. The compiled file
  `tools/__pycache__/gen_ddl_vectors.cpython-310.pyc` is deleted with them.
- The CI `tools` job runs `cargo fmt --check`, `cargo clippy --all-targets
  -D warnings` and `cargo test` for the crate. The tests need no server and
  no network beyond crates.io.
- Comments in the unit tests name the new generators. No test is renamed,
  weakened or removed. The `sniff-rs` binary did not change: `xtask
  compare` reports no difference on any fixture (numbers below).

### How the vector ports work

The old scripts drew their inputs from Python's `random` module. The file
`tools/oracles/src/pyrandom.rs` reproduces that generator (MT19937 with
`init_by_array`, `random`, `randint`, `choice` and `sample`). Unit tests pin
it to known values. So each port draws the inputs that its script drew. For
a committed file the check is then exact: the port draws the same patterns,
texts, statements or programs, asks the independent library, and compares
its answer with the answer in the file. Each check has a `compare`
subcommand that does this. The unit test
`committed_vector_files_are_the_generators_output` checks that each
committed file equals its generator's output byte for byte.

Two seeds were not the defaults of the old scripts. The address file was
drawn with seed 17 (the script default was 3), and the SQL file with seed 11
(the script default was 7). The port found each one by trying seeds until
the first value matched. After that, every value of the file matched.

### Results for the vector files

| Script | Rust source of truth | Vectors | Result of the comparison |
|---|---|---|---|
| `gen_regex_vectors.py` | `regex` crate, ASCII mode (`regex::bytes`, `(?-u)`) | 3,000 | The port draws the same pattern and text for all 3,000. The spans agree on 3,000. The file is byte for byte the same. |
| `gen_address_vectors.py` | `mail-parser` | 1,500 | The verdicts agree on 1,500 of 1,500. The file is byte for byte the same. Python dropped no value that the port keeps. |
| `gen_cjk_vectors.py` | `unicode_names2` (names) and `unicode-general-category` (letters) | 600 | The terms agree on 600 of 600. The file is byte for byte the same. |
| `gen_code_access_vectors.py` (generated programs) | `ruff_python_parser`, with the analysis written again over its tree | 668 programs | The accesses agree on 668 of 668. The file is byte for byte the same. The parser rejects no program that Python accepted, and reads none that Python rejected. |
| `gen_sql_vectors.py` | `sqlparser` | 1,500 | The tables agree on 1,452. `sqlparser` cannot parse the other 48. See below. |
| `gen_people_vectors.py` | `mail-builder` and `icalendar` write; `mail-parser` and the `ical` crate read | 240 | The texts cannot be drawn again (see below). The oracles read the 240 committed texts and agree on all: mbox 80, vcard 80, ical 80. |
| `gen_ddl_vectors.py` | real PostgreSQL 17.11 and MySQL 26.7.0 servers, run with `psql`, `pg_dump`, `mysql` and `mysqldump` | 40 (20 seeds, 2 dialects) | The schemas drawn are the committed ones. The catalogs are equal on 40 of 40. The dumps are equal on 40 of 40 after the masks below. |
| `gen_code_vectors.py` (Python imports) | `ruff_python_parser` | no committed file | See the corpus runs below. |
| `gen_code_ts_vectors.py` | `tree-sitter` 0.27 and the JavaScript, Rust, Java and Go grammar crates | no committed file | See the corpus runs below. |

**The 48 SQL statements.** In all 48, `ORDER BY` or `LIMIT` comes before
`UNION`, `INTERSECT` or `EXCEPT`. `sqlglot` accepted them. `sqlparser` does
not. A real server does not either. The 48 statements were sent to real
servers (`oracles sql-vectors unparsable` writes them as two scripts):
PostgreSQL 17.11 returned a syntax error for 37 of 37, and MySQL 26.7.0
returned error 1064 for 11 of 11 (one `CREATE VIEW` stopped with "No database
selected" until a database was selected). So these are real differences
between the libraries, and `sqlglot` was the lenient one. The statements are
not valid SQL, so the committed file does not keep them. The generator drops
a statement that the oracle cannot parse, as the old script did. The new file
has the 1,452 old statements and the 48 that follow them in the same draw.
The test `sql_tables_match_sqlglot_on_generated_statements` passes on the new
file without a change.

**The people vectors.** The old script drew its pool of 14 people before it
seeded its generator, so the pool came from the operating system and cannot
be drawn again. The port compares in another way: the Rust oracles read the
committed texts, and the people that they find are the people in the file.
For the file to be made again, the port draws its pool from the seed. The new
file has 240 vectors (80 of each kind), and the mbox, vCard and iCalendar
texts are written by Rust libraries. The test
`people_in_mail_contacts_and_calendars_match_python` passes on it. The writer
of the vCards is the port itself, because a vCard is a few content lines. The
port checks that the `ical` parser reads each vCard as the generator meant.
Two port faults were found and fixed on the way: `mail-builder` leaves the
last line of a message without a line break, and `icalendar` stamps an event
with the current time unless the port sets `DTSTAMP`.

**The DDL vectors.** The old script named a MySQL foreign key with Python's
`hash()`, which changes from one run to the next, and `pg_dump` and
`mysqldump` write tokens that change from one run to the next. So the file
cannot be made again byte for byte, and `compare` masks these: the
`\restrict` and `\unrestrict` tokens of `pg_dump`, the `GTID_PURGED` line and
the date line of `mysqldump`, and the number in the name of a MySQL
constraint (the port uses a fixed hash). The servers were throwaway servers
in a temporary folder. The file is made again from them. A larger run (100
seeds, 200 vectors) also passes the ignored test
`dumps_match_the_servers_catalogs_on_a_corpus`.

### Corpus runs (the vectors that have no committed file)

These ports write a vector file for a folder of real files. The ignored unit
tests read them.

| Port | Corpus | Result |
|---|---|---|
| `code-vectors files` | the Python 3.9 standard library, 1,446 files | The parser reads 1,440 and rejects 6. `python_imports_match_ast_on_a_corpus`: 1,440 files checked, 0 differ. |
| `code-access-vectors files` | the same 1,446 files | 1,440 written. `python_accesses_match_ast_on_a_corpus`: 1,440 files checked, missing 0, extra 0. |
| `code-ts-vectors files` | the npm folder of Homebrew (853 JavaScript files), the protobuf examples (2 Java, 1 Go) and this repository (41 Rust files) | 897 written. `tree_sitter_vectors_match_on_a_corpus`: 856 files checked, 0 differ. |

The old scripts' numbers for these runs are not in the history, so there is
no Python number to put beside these.

### Fixture folders

The committed folders are not replaced, because the tests state values that
depend on their bytes. Each `compare` generates into a scratch folder and
checks the content.

| Folder | Writer | Result |
|---|---|---|
| `edge_msg_*.msg` (3 files) | `cfb` (compound file, 512-byte sectors) | `msg_parser`, an independent MAPI reader, reads from each generated file the subject, body, sender and recipients of the table. It reads the same from the committed file. `sniff-rs` gives the same JSON profile for both files, and the same 16 `involves` links for `graph --people`. |
| `edge_graph_geotime/` (11 files) | text written by the tool; `little_exif`, `lopdf`, `mail-builder` | The GPX, KML, GeoJSON, CSV, calendar and note are byte for byte the committed files. `gpx`, `geojson`, `kamadak-exif`, `mail-parser` and `lopdf` read the generated files with no problem: 12 points, the GPS positions within 0.0001 degree, the dates of the photos, the three mail dates (06-01, 06-01, 06-02) and the PDF date. `sniff-rs graph --geo --timeline` gives the same 13 `near` links, with the same evidence. |
| `edge_graph_images/` (9 files) | `image` (PNG, JPEG), `jpeg-encoder` (progressive JPEG), a hand-written Adam7 writer | Every file has the committed name, format and size. `flat.png` has the same pixels. The `png` crate reads the Adam7 file back to exactly the pixels of the scene. The JPEG at quality 75 has a mean error of 1.09 of 255 against the scene, and the progressive JPEG 1.75 (it has an SOF2 marker). The half-size PNG equals a Lanczos resize of the scene. `sniff-rs graph` gives the same 16 links (14 `looks_like`, 1 `duplicate_of`, 1 `same_name`). |
| `edge_graph_audio/` (9 files) | hand-written MP3, FLAC, Opus and AAC frames; `lofty` for the tags | `lofty` reads the artist and album of the table from each file, and reads the same from the committed file. `symphonia` decodes the MP3, FLAC, Vorbis and AAC clips to silence (peak 0.000000). The `ogg` crate reads the 17 packets of the Opus clip and checks each CRC. `sniff-rs graph` gives the same 16 `metadata` links, with the same evidence. |

Two things differ from the committed folders, and the tests do not depend on
either:

- The pictures. The old script drew the scene with NumPy's random generator.
  The port draws a scene of the same kind with its own generator, and it
  chooses the scene as the old script did (a hash with 24 to 40 of its 64
  bits set, and a second picture at a distance of at least 20). So the
  pixels of `scene.png`, `other.png`, `icon.png` and the copies of the scene
  are not the committed pixels. The relations that the tests state are the
  same.
- The Vorbis clip. A Vorbis setup header cannot be written by hand in a few
  lines. The file `tools/oracles/data/silence_vorbis.ogg` is the silent
  Vorbis stream of the old `sigur_05.ogg` (it was made with `ffmpeg`). The
  port replaces its comment header with the tags of the table.

### The oracles can fail

Each check was broken once and failed. For the vector files, one value of
the committed file was changed in a copy: a span in the regex file, a name in
the address file, a count in the CJK file, a table name in the SQL file, a
write flag in the code file, and a count in the people file. `compare` named
the line each time and exited with status 1. For the fixture folders, a copy
of the committed folder was changed: `radiohead_01.m4a` copied over
`sigur_04.flac` (audio), `edge_msg_basic.msg` copied over
`edge_msg_unicode.msg` (msg), `eiffel_1.jpg` copied over `rome.jpg` and a
changed note (geotime), and `other.png` copied over `flat.png` (images). Each
`compare` failed.

### Verification of the whole change

All of these ran on the branch, after the rebase onto the current `main`
(which has the Homebrew workflow changes) and after the last code change:

| Step | Result |
|---|---|
| `cargo +nightly test --release` | Pass: 851 unit tests (10 ignored) and 898 integration tests. |
| `cargo test --release --no-default-features` | Pass: 881 passed, 7 ignored. |
| `cargo +nightly fmt --check` | Pass in the root crate and in `tools/xtask`, `tools/gen_bench_fixtures`, `tools/gen_scale` and `tools/oracles`. |
| The CI lint (`cargo +nightly clippy --all-targets -- -D warnings -A ...`) | No warnings. `cargo +nightly clippy --all-targets -- -D warnings` is also clean in the four tool crates. |
| `cargo test` of `tools/oracles` | Pass: 22 tests, in the release profile and in the debug profile that CI uses (10.6 s). It includes `committed_vector_files_are_the_generators_output`. |
| The tests that read the vector files | Pass on the files that this change writes: `sql_tables_match_sqlglot_on_generated_statements`, `people_in_mail_contacts_and_calendars_match_python`, `dumps_match_the_servers_catalogs`, `python_accesses_match_ast_on_generated_programs`, `address_lists_match_python_on_committed_vectors`, `matches_python_re` and `pairs_match_the_unicode_name_vectors`. |
| `xtask compare` (baseline built from `main`, against the branch) | 3,695 runs, 0 differ. The two release binaries are byte for byte equal (`cmp`), because the only change in `src/` is the text of comments. |
| `xtask sweep target/release/sniff-rs tests/fixtures` | 3,754 runs, 0 problems (exit codes: 0 in 3,127 runs, 1 in 627 runs). |
| `xtask features` | 39 features checked, 0 with problems. |

### Not covered

- No Python output was compared with Rust output. The rule says not to run
  Python, even to compare. The comparisons use the committed files, which
  hold what Python wrote.
- The vector files for the people were not drawn from the old pool.
- The pictures are not the committed pictures.
- The Vorbis clip is not written by hand.
- The corpus runs for `code-vectors` and `code-ts-vectors` have no earlier
  numbers to compare with.
- The `ddl-vectors` check ran on this machine only, with Homebrew
  PostgreSQL 17.11 and MySQL 26.7.0. The CI job does not start servers.

### Differences from the spec

- The ports are one crate, `tools/oracles`, and not one crate for each
  generator. The heavy dependencies compile once.
- `ruff_python_parser` is used from crates.io (version 0.0.23), not as a git
  dependency, so CI needs only crates.io.
- The vCard writer is the port itself, not a vCard crate. The `ical` crate
  reads the cards.
- The people vectors are drawn again from a seeded pool, as explained above.
- The Vorbis clip is a data file, as explained above.

## Part 0d-3: the graph oracles

### What changed

- Twenty checks in `tools/oracles` replace the twenty `tools/check_*.py`
  scripts. Each check is a module (`src/<name>_check.rs`) and a subcommand
  (`oracles <name>-check`). The README of the crate lists each check, what
  it needs and how to run it.
- Every check draws its inputs from the seed of its old script. The module
  `src/pyrandom.rs` (from part 0d-2) gained `shuffle`, `randrange`,
  `getrandbits`, `uniform` and a signed `randint`. Unit tests pin the new
  methods to known values of Python's `random` module. For the checks whose
  generator draws only numbers, the same seed gives the same folder as the
  old script gave. The proof is in the numbers below: 49 renames, 1,100
  version links, 161 unlinked files and 2,321 sheet references come out
  equal to the numbers that the old scripts printed.
- The shared module `src/common.rs` parses the arguments. Every check takes
  `--bin PATH` and `--break`. The flag `--break` changes one expectation on
  purpose, so that the check can show that it fails.
- Twenty Python scripts are deleted. `git ls-files '*.py'` now lists only
  `tests/fixtures/edge_graph_code/**`, the test inputs of the Python code
  reader.
- The comments of `src/lib.rs`, `src/knowledge_graph.rs` and the five
  example programs name the new checks. No code changed. The release binary
  is byte for byte the baseline binary (`cmp`), and `xtask compare` reports
  no difference.
- The crate has 82 unit tests. They need no server, no LibreOffice and no
  network, and they run in the CI `tools` job. They test the writers (PNG,
  ID3, mail, workbook, SQLite cells), the expected-result code (the
  union-find of `people-check`, the modularity formula, the cell arithmetic
  of `geotime-check`), and the reading of each written file by its
  independent reader.

### The checks, with the Python numbers and the Rust numbers

"The plan" means that the generator plants the answer, and the check writes
the expected result by hand from the plan. The old scripts did the same.

| Script | Rust check | Oracle | Python numbers | Rust numbers |
|---|---|---|---|---|
| `check_renames.py` | `renames-check` | the plan | 49 planted renames, all found, no extra | 25 seeds: 49 planted, all found, no extra. The default of 20 seeds gives 41. |
| `check_versions.py` | `versions-check` | the plan | 150 folders, 1,100 links, exact | 150 folders, 1,100 links, exact |
| `check_unlinked.py` | `unlinked-check` | the links of `graph.json` | 161 unlinked files, 81 with candidates, the loop closes | 40 folders: 161 files, 81 with candidates, the loop closes |
| `check_cjk.py` | `cjk-check` | the plan | zh 37/40, ja 40/40, ko 40/40, th 40/40 linked | the same four numbers, 0 links across topics (48, 70, 116 and 120 `similar_to` links) |
| `check_columns.py` (pandas) | `columns-check` | `csv` crate and a type inference | 40 folders, all agree | 40 seeds, all agree: 767 column nodes in 837 tables |
| `check_uses_column.py` (sqlglot) | `uses-column-check` | `sqlparser` | 60 seeds, 1,106 links, exact | 60 seeds, 1,106 links, exact |
| `check_derived.py` (ast, sqlglot) | `derived-check` | `sqlparser`, the Ruff parser | 153 pairs, exact | 80 folders: 153 pairs, exact. The script default of 60 folders gives 111. |
| `check_exports.py` (pandas, sqlite3) | `exports-check` | `rusqlite`, `csv` | 60 folders, 119 links, exact | 60 folders, 119 links, exact |
| `check_git.py` | `git-check` | the plan, with real `git` repositories | 40 repositories, 165 co-change pairs | 40 repositories, 165 co-change pairs, 6,835 author counts, all equal |
| `check_eml.py` (email, mailbox) | `eml-check` | `mail-parser` reads each written message | 200 messages, the columns agree | 200 messages, the columns agree. `mail-parser` reads all 200 as written. |
| `check_msg.py` (extract_msg) | `msg-check` | `cfb` (recipient table) and `msg_parser` | 5 real files and 3 written files agree | The 3 committed files agree. Of the 8 real files in the `msg_parser` crate, 5 agree and 3 differ (finding 2). |
| `check_people.py` (email, icalendar) | `people-check` | union-find over `mail-parser` and `ical` | 100 seeds, all agree | 100 seeds, all agree: 710 people, 1,844 `involves`, 212 `authored_by`, 270 `same_person` |
| `check_formula_refs.py` (openpyxl) | `formula-refs-check` | `calamine`, `formualizer-parse` and the plan | 120 workbooks, 2,321 sheet references | 120 workbooks, 2,081 formula cells, 2,321 sheet references. The plan, the tokenizer and sniff-rs agree. |
| `check_queries.py` (networkx, FTS5) | `queries-check` | `rusqlite` FTS5 `bm25()`, `petgraph`, `jsonschema`, the modularity formula by hand | 400 random queries, every score equal to 1e-9; every other command equal | 10 graphs: 400 search queries, 80 `neighbors`, 60 `subgraph` and 10 `communities` runs, all equal |
| `check_export_formats.py` (networkx, rdflib, sqlite3) | `export-formats-check` | `rusqlite`, `roxmltree`, `oxjsonld`, `merman-core` | a 30-database SQLite fuzz (the script default is 40) and 11 graph folders agree | 40 databases (55,404 rows, the largest 110 MiB) pass `integrity_check` and read back exactly. 11 graph folders agree in the four formats. |
| `check_geotime.py` (Pillow, pikepdf, openpyxl) | `geotime-check` | `kamadak-exif`, `roxmltree`, `mail-parser`, exact decimals | 148 files, all places and days equal | 148 files (220 places, 156 days, 61 shared facts), all equal |
| `check_images.py` (Pillow, pypng, imagehash) | `images-check` | `png`, `zune-jpeg`, `image_hasher` | 150 of 150 PNG planes exact; 150 of 150 JPEG planes within 0.75 | 150 of 150 PNG planes exact (29 modes); 135 of 135 JPEG planes within 0.75 (15 files left out, finding 1); copies: 254 links, 0 wrong |
| `check_audio.py` (mutagen, ffmpeg) | `audio-check` | `lofty` | 400 files in 5 containers, every fact equal | 400 files, 1,227 facts, all equal (60 files: 177 facts) |
| `check_doc_text.py` (LibreOffice) | `doc-text-check` | the text export of `soffice` | 150 documents in 4 formats agree | 150 documents in 4 formats agree |
| `check_live_db.py` | `live-db-check` | the catalogs of real PostgreSQL 17 and MySQL 26.7 servers | 40 live databases agree | 40 live databases (160 tables, 117 joins) agree. The default of 30 seeds gives 60 databases, 238 tables and 164 joins, all equal. |

The Python numbers are the ones that the history docs record
(`31-connect-everything-roadmap.md`). The file `30-graph-improvements.md`
names none of the scripts. No Python ran to make these numbers.

### Why the numbers agree, and the two that need a word

The Rust numbers equal the Python numbers in every row where the old script
drew numbers only. This shows that `pyrandom.rs` reproduces the old draws.
Where the old script wrote its files with a Python library, the check writes
the same kind of file with a Rust library, so the bytes differ. The numbers
still agree where the plan decides them.

- `check_derived.py`. The history says 153 pairs. The script default of 60
  folders gives 111 pairs in Rust. A run of 80 to 84 folders gives 153. So
  the old run used more folders than the default. The pairs are not a
  difference.
- `check_images.py`. The old script drew the pictures with the PCG64
  generator of NumPy, which the port does not reproduce. The check draws
  pictures of the same kind with `image_fixtures::smooth_image`. The PNG
  and JPEG parts are exact checks and give the same result. The "copies"
  part gives other counts than the old run, because the pictures differ. The
  rule that it checks is the same: no link beyond 5 bits, no missing link,
  and no link between two pictures.

### Findings

1. **`jpeg-encoder` 0.7.1 writes corrupt files with optimised Huffman
   tables.** 15 of the 150 JPEG files of `images-check` failed the
   comparison at the first run. All 15 were written with
   `set_optimized_huffman_tables(true)`. A `debug_assert!` in the encoder
   (`huffman.rs`, "Got zero size code for value") shows the cause: the
   encoder asks for a code of a symbol that its table has no code for. A
   debug build panics. A release build writes a bad code. `zune-jpeg` reads
   such a file as noise. So the file is no test of sniff-rs, and the check
   leaves it out. The check decides that a file is corrupt when a full 8x8
   block mean of the decoded plane is more than 20 levels from the source.
   It prints how many files it left out and how many of them were written
   with optimised tables (15 of 15). The 135 other files agree with
   sniff-rs to 0.75 level, as the Pillow files did.
2. **Real `.msg` files: three differences in the `To` column.** In three of
   the eight real files of the `msg_parser` crate (`test_email.msg`,
   `test_email_1.msg` and `test_email_2.msg`) the recipient table (read with
   `cfb`) holds a `To` recipient that the profile of sniff-rs does not show.
   In `test_email.msg` the table has two recipients of type To
   (`marirs@outlook.com` and `marirs@gmail.com`), and the `To` column shows
   only the second one. In `test_email_1.msg` the dropped recipient is
   `application-testing@outlook.com`. In these two files the dropped recipient
   is the sender of the message, and its display name is its address. A
   `.eml` file with the same headers keeps both addresses, so the loss
   happens in the `.msg` path and not in the mail reader. `msg_parser`
   reads even fewer recipients (one `To` address in each of these files), so
   it does not help to decide. This phase must not change the output of
   sniff-rs, so the cause is not found and nothing is changed. It is an open
   question (see the report).

   **Correction (phase 0c).** The cause was in `msg-check`, not in
   sniff-rs. The check read every `__recip_version1.0_#N` storage of the
   file, and those include the recipients of an embedded message (an
   attachment) deeper in the file. The recipient that seemed to be dropped
   belongs to the embedded message. `msg-check` now reads the recipient
   storages in the root only, and all eight real files agree. See
   `docs/history/34-graph-parser-fuzzing.md`.
3. **`msg_parser` does not read an ANSI body.** For
   `edge_msg_ansi_exchange.msg` the crate gives an empty body. The check
   reads the ANSI stream (`__substg1.0_1000001E`, code page 1252) itself
   with `cfb`.
4. **An ID3v1 tag fills only what ID3v2 left empty.** This is the rule that
   `mutagen` applied and that the history records. `lofty` does not merge
   the two tags, so `audio-check` applies the rule on top of what `lofty`
   reads. This rule comes from the old oracle. It is not an independent
   result.

### The oracles can fail

Each check ran once with `--break`. The flag changes one expectation. Each
run exited with status 1 and named the difference:

| Check | What `--break` changes | First line of the failure |
|---|---|---|
| `renames-check` | adds a pair that nobody planted | `seed 1: missing [("no_such_column", "sku_code")]` |
| `versions-check` | turns one expected link around | `DIFF seed 0: missing [...] extra [...]` |
| `unlinked-check` | calls a linked file unlinked | `DIFF seed 0: report lacks [] and has extra ["photo.png"]` |
| `cjk-check` | names the wrong topic for two documents | `zh: 35/40 documents linked ..., 4 links across topics` |
| `columns-check` | expects one `has_column` link more | `has_column links 75 != 76` |
| `uses-column-check` | expects a link that is not there | `missing [("q0.sql", "no_such_column")]` |
| `derived-check` | expects a pair that is not there | `DIFF seed 0: missing [("orders", "orders_nobody_read")]` |
| `git-check` | adds one commit to a co-change count | `DIFF seed 0:` and the two counts |
| `exports-check` | expects a decoy to be an export | `DIFF seed 0: missing [("same_columns_other_values.csv", "tickets")]` |
| `eml-check` | changes one column of the `.eml` reading | `DIFF seed 0: ["Subject: ..."]` |
| `msg-check` | changes the expected subject | `DIFF edge_msg_basic.msg ["subject ..."]` |
| `people-check` | expects an author link that is not there | `authored_by: missing [("doc0.docx", "nobody@example.org", "INFERRED")]` |
| `formula-refs-check` | expects a reference to a sheet that is not there | `DIFF seed 0: missing [(("Data", "no such sheet"), 1)]` |
| `queries-check` | tightens the score tolerance and moves one distance | `DIFF neighbors ...` |
| `export-formats-check` | fails the first writer case and the first GEXF | `WRITER DIFF case 0`, `FAILED gexf` |
| `geotime-check` | expects a wrong cell for one photo | `DIFF photo0.jpg: want ["0.05,0.05"] ...` |
| `images-check` | changes one PNG plane and one JPEG | `PNG DIFF rgba/16/plain/79x54`, `JPEG DIFF j0.jpg ...` |
| `audio-check` | expects an artist that is not there | `DIFF t0.mp3: lofty {... "Nobody At All" ...}` |
| `doc-text-check` | calls one document different | `DIFF d0.odt: ...` |
| `live-db-check` | expects a join that is not there | `DIFF postgres seed 0 ... joins want-got [("no_such_table", "other")]` |

### Verification of the whole change

All of these ran on the branch, after the last code change:

| Step | Result |
|---|---|
| `cargo +nightly test --release` | Pass: 851 unit tests (10 ignored) and 898 integration tests. |
| `cargo test --release --no-default-features` | Pass: 544 unit tests (7 ignored) and 337 integration tests. |
| `cargo +nightly fmt --check` | Pass. `cargo fmt --check` also passes in `tools/oracles`. |
| The CI lint (`cargo +nightly clippy --all-targets -- -D warnings -A ...`) | No warnings. `cargo clippy --all-targets -- -D warnings` is also clean in `tools/oracles`. |
| `cargo test` of `tools/oracles` | Pass: 82 tests, in 15 s (debug profile). |
| `xtask features` | 39 features checked, 0 with problems. |
| `xtask sweep target/release/sniff-rs tests/fixtures` | 3,754 runs, 0 problems (exit codes: 0 in 3,127 runs, 1 in 627 runs). |
| `xtask compare` (baseline built from `main`, against the branch) | 3,695 runs, 0 differ. The two release binaries are byte for byte equal (`cmp`), because the only change in `src/` is the text of comments. |
| `git ls-files '*.py'` | Only the four files of `tests/fixtures/edge_graph_code`. |

### Not covered

- No Python output was compared with Rust output. The rule says not to run
  Python. The comparison uses the numbers that the history docs record.
- `export-formats-check` does not repeat the NetworkX read of the GEXF file,
  because no Rust crate reads GEXF. It reads the XML with `roxmltree`. It
  does not run the real Mermaid parser either: `mmdc` is not installed here,
  and it needs a browser. `merman-core` is a Rust port of the Mermaid
  parser. The check also counts the nodes and edges of the text.
- `queries-check` has no Rust library for the modularity of a partition. It
  computes the definition by hand. A unit test pins it to a graph whose
  answer is 5/14.
- The default run of `msg-check` reads only the three committed files. The
  real files come from the cargo registry copy of `msg_parser`, and the
  check takes them as arguments.
- `live-db-check` ran on this machine only, with Homebrew PostgreSQL 17 and
  MySQL 26.7 as throwaway servers. CI does not start servers.
- `doc-text-check` ran with LibreOffice from `/Applications`. CI does not
  have it.
- The pictures of `images-check` are not the pictures of the old script.

### Differences from the spec

- `check_msg.py`: the spec suggests `cfb` and an independent MAPI reader
  crate. The check uses both (`cfb` for the recipient table, `msg_parser`
  for the rest), because `msg_parser` loses recipients.
- `check_export_formats.py`: the spec suggests the Mermaid CLI `mmdc`. It is
  not installed here, so the check uses `merman-core`.
- `check_formula_refs.py`: a formula tokenizer exists in Rust
  (`formualizer-parse`), so the check does not need hand-written expected
  results for the tokenizer part. It also keeps the plan as a second answer.
- `check_live_db.py`: the check runs `psql` and `mysql` as programs, as
  `ddl-vectors` does, and not the `postgres` and `mysql` crates.
