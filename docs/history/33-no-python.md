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
