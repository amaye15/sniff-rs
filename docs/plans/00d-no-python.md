# Phase 0d: no Python anywhere

The user's rule (CLAUDE.md rule 11): no Python at all. Everything is
Rust. The only `.py` files allowed at the end are the test inputs in
`tests/fixtures/edge_graph_code/` that the Python code reader parses.

Three parts, run in order, each on its own branch.

## 0d-1: CI, tests, release and benches (do this first)

1. **Integration tests.** Six tests in `tests/integration.rs` call
   `python()` to make a fixture on the fly:
   - `orc_all_types_schema_maps_correctly`
   - `csv_with_bom_and_gzip_both_handled`
   - `zstd_decompresses_trailing_comma_fixture_transparently`
   - `npy_nrows_stops_reading_before_a_truncated_tail`
   - `spss_nrows_stops_reading_before_a_truncated_tail`
   - `graph_samples_deepens_overlap_evidence_on_raw_files`

   Replace each one. Either build the bytes in Rust inside the test (a
   `.npy` header is a few lines; gzip and zstd can use the existing
   dev-dependency crates; truncation is slicing a committed fixture), or
   use a committed fixture. Keep every assertion the test makes. Then
   remove the `python()` helper. No test may start any program except the
   sniff-rs binary, and the database and `git` programs that tests
   already use.
2. **CI.** Remove the Python setup and `pip install` steps from
   `.github/workflows/ci.yml`. CI must pass on all three operating
   systems with no Python installed.
3. **Release.** `dist/homebrew/render.py` renders the Homebrew formula in
   `release.yml`.
   - Replace it with an `xtask homebrew <version> <sums-file>`
     subcommand.
   - Oracle: render the formula for `0.1.0` from the `SHA256SUMS.txt` of
     the published v0.1.0 release (`gh release download v0.1.0`). It must
     be byte-identical to the formula the release workflow pushed to the
     tap: find the tap repository in `release.yml` and read the file with
     `gh api`.
   - Update `release.yml` to use the new subcommand.
4. **Benches.** Port `benches/fixtures/generate.py` to Rust: an `xtask
   bench-fixtures` subcommand, or a `tools/gen_bench_fixtures` crate.
   - It writes the same logical data (the same rows and values) to CSV,
     JSON, Parquet, SQLite and Excel. Use crates in the tool crate:
     `parquet`/`arrow`, `rusqlite` (bundled), `rust_xlsxwriter`.
   - Check that `sniff-rs` profiles the new files and the committed ones
     to the same columns, types and statistics. Do not replace the
     committed files unless they differ in content.
5. **Scale inputs.** Port `tools/gen_scale.py` (modes `files OUT N` and
   `tables OUT NFILES PER`) to an `xtask gen-scale` subcommand. Check
   that a graph of the Rust output and a graph of the Python output have
   the same counts: run the Python version one last time only if it was
   committed output you can compare against; otherwise compare against
   the numbers in `docs/history/31-connect-everything-roadmap.md` (phase
   10).
6. Delete `dist/homebrew/render.py`, `benches/fixtures/generate.py` and
   `tools/gen_scale.py`.

History doc: `docs/history/33-no-python.md` (0d-2 and 0d-3 add to it).

## 0d-2: vector and fixture generators

These scripts wrote files that are committed and that Rust tests read.
Port each one to Rust:
- either a subcommand of `tools/oracles`,
- or a `tools/gen_*` crate, as `tools/gen_cjk_tables` already is.

Each port uses an independent Rust implementation as its source of
truth.

| Script | Writes | Rust source of truth (suggested; choose the best maintained) |
|---|---|---|
| `gen_regex_vectors.py` | `tests/fixtures/regex_vectors.jsonl` | the `regex` crate (or `fancy-regex`), in ASCII mode for the classes `regex_lite` supports |
| `gen_address_vectors.py` | address-list vectors | `mail-parser` or `mailparse` address parsing |
| `gen_people_vectors.py` | people vectors (mail, vCard, iCalendar) | `mail-builder`, a vCard crate, `icalendar` |
| `gen_cjk_vectors.py` | `cjk_bigram_vectors.jsonl` | `unicode_names2` (script from the character name, as the Python script did) |
| `gen_code_vectors.py`, `gen_code_access_vectors.py` | Python import and access vectors | `ruff_python_parser` (git dependency) or `rustpython-parser` |
| `gen_code_ts_vectors.py` | JS/Rust/Java/Go vectors | `tree-sitter` and the grammar crates |
| `gen_sql_vectors.py` | SQL table vectors | `sqlparser` |
| `gen_ddl_vectors.py` | DDL vectors from PostgreSQL and MySQL | the `postgres` and `mysql` crates, or `psql`/`pg_dump`/`mysql`/`mysqldump` run as programs |
| `make_audio_fixtures.py` | `edge_graph_audio/` | `lofty` (tags); write the silent frames by hand |
| `make_image_fixtures.py` | `edge_graph_images/` | `image`, `png` |
| `make_geotime_fixtures.py` | `edge_graph_geotime/` | `image` + an EXIF writer, `gpx`, `geojson`, `lopdf`, `mail-builder`, `icalendar` |
| `make_msg.py` | `.msg` fixtures | the `cfb` crate (writes OLE2 compound files) |

Rules:
- **Committed vectors.** Run the Rust generator with the same seed and
  sizes. Then compare its *verdicts* with the committed vector file.
  - Where the two oracles agree, keep the committed vector.
  - Where they disagree, read the case. Either it is a real difference
    between the libraries (record it, and keep the case only if the
    sniff-rs behaviour is defensible on the specification), or it is a
    bug in the port (fix it).
  - Then make the committed file the Rust generator's output, so that it
    can be regenerated. Every Rust test that reads the file must still
    pass. Do not weaken a test.
- **Committed fixtures** (`make_*`): don't regenerate them, because the
  tests' expected values depend on their bytes. Make the Rust generator
  write into a temporary folder. Check that its output has the same
  content: the same tags, the same pixels within tolerance, the same
  places and days, and the same message fields, as sniff-rs reports
  them. Record this in the history doc.
- Delete each Python script once its Rust port is checked.

## 0d-3: the graph oracles

The `check_*.py` scripts each verified one merged graph feature. Port
each one to a check in `tools/oracles`. Use the same generated inputs
(same sizes) and the same assertions. Run each check, and record its
numbers next to the Python numbers in the feature's history doc, from
`docs/history/30-graph-improvements.md` and `31-connect-everything-roadmap.md`.

| Script | Rust replacement (suggested) |
|---|---|
| `check_audio.py` (mutagen) | `lofty` |
| `check_cjk.py` | pure Rust |
| `check_columns.py` (pandas) | `csv` and an independent type inference, or `polars` |
| `check_derived.py` (ast, sqlglot) | `ruff_python_parser`, `sqlparser` |
| `check_doc_text.py` (LibreOffice) | LibreOffice's `soffice` run as a program; documents built in Rust |
| `check_eml.py` (email, mailbox) | `mail-parser`, `mail-builder` |
| `check_export_formats.py` (networkx, rdflib, sqlite3) | `rusqlite`, `roxmltree`, an RDF crate (`oxigraph` or `sophia`) for JSON-LD, the Mermaid CLI (`mmdc`) as a program |
| `check_exports.py` (pandas, sqlite3) | `rusqlite`, `csv` |
| `check_formula_refs.py` (openpyxl) | `rust_xlsxwriter` to write; an independent formula tokenizer crate if one exists, else expected results written by hand |
| `check_geotime.py` | the crates from 0d-2 |
| `check_git.py` | `git` as a program |
| `check_images.py` (PIL, imagehash) | `image`, `image_hasher` |
| `check_live_db.py` | `postgres`, `mysql` crates, or the CLIs |
| `check_msg.py` (extract_msg) | `cfb` and an independent MAPI reader crate if one exists |
| `check_people.py` (email, icalendar) | `mail-parser`, `icalendar`, a vCard crate |
| `check_queries.py` (networkx, sqlite FTS5) | `rusqlite` with FTS5 for BM25, `petgraph` for paths |
| `check_renames.py`, `check_unlinked.py`, `check_versions.py` | pure Rust |
| `check_uses_column.py` (sqlglot) | `sqlparser` |

- A check whose Python oracle has no Rust equivalent at all uses expected
  results written by hand from the specification. Say which checks those
  are.
- A check that needs a server or a program that is not installed: run it
  if you can start the program (Homebrew PostgreSQL and MySQL are
  installed here; see `docs/history`). If you can't, say so.
- Delete each Python script once its Rust check passes.

## Acceptance (end of 0d-3)

- `git ls-files '*.py'` lists only `tests/fixtures/edge_graph_code/**`.
- No file outside `tests/fixtures/edge_graph_code` runs or holds Python
  code: no `python`/`python3` command, no `pip`, no `.py` script. Text that
  names Python (a comment that a fixture first came from a Python library,
  or code that reproduces a Python random generator) is allowed.
- CI is green on all three operating systems with no Python installed.
- `tools/oracles/README.md` lists every check, with how to run it and
  what it needs.
- Each Python oracle's numbers have Rust numbers next to them in the
  history docs, with every difference explained.
