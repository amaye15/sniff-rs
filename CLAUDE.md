# sniff-rs

A Rust CLI that profiles data files. For each column it reports the type
the data actually is, the type it should be, missing %, sample values, and
why. It reads about 50 formats (`sniff-rs --list-formats`), inside gzip,
zstd, bzip2, xz, brotli, LZ4, zip or tar wrappers, in UTF-8, UTF-16/32,
single-byte code pages and East Asian encodings. It writes Markdown, rich
JSON, JSON Schema, or a runnable SQL script.

Subcommands:

| Command | What it does |
|---|---|
| `sniff-rs <FILE|DIR>` | Profile a file, a directory (one output per file, or `--combine`), a Delta/Iceberg table, or stdin (`-`) |
| `sniff-rs diff <OLD> <NEW>` | Schema drift between two dictionaries, data files, directories, or two `graph.json` files |
| `sniff-rs explain/path/rank` | Query the join graph of a dictionary, or the knowledge graph of a folder |
| `sniff-rs graph <DIR>` | Knowledge graph of a folder: `graph.json`, `GRAPH_REPORT.md`, exports, Obsidian vault; `graph merge`; `--watch` rebuilds on change |
| `sniff-rs graph hook install/uninstall` | Git hooks that rebuild the graph in the background after a commit, merge or branch checkout |
| `sniff-rs search/neighbors/subgraph/communities` | Query a knowledge graph |
| `sniff-rs mcp [INPUT]` | A read-only MCP server on stdin and stdout: the graph queries as tools for AI assistants (MCP 2024-11-05 to 2026-07-28) |
| `sniff-rs agent init/install/print` | Write the MCP server entry and the instruction text into a project, the home configuration, or stdout |
| `sniff-rs completions <shell>` | Shell completion scripts |

The design rule behind most of the code: trust the values, not what a file
or a format declares. See `docs/history/13-design-philosophy.md`.

## Build, test, lint

The default build needs nightly (`std::simd` in the `simd` feature, which
`full` includes). CI pins `nightly-2026-09-15`.

```bash
cargo +nightly build --release                     # default = every format
cargo +nightly test --release                      # unit + integration (~900 integration tests)
cargo test --release --no-default-features         # minimal stable build (CSV/TSV/JSON/fixed-width/gzip)
cargo +nightly fmt --check
cargo +nightly clippy --all-targets -- -D warnings \
  -A clippy::chunks_exact_to_as_chunks -A clippy::len_zero -A clippy::question_mark   # the CI lint
cargo run -q --release --manifest-path tools/xtask/Cargo.toml -- features   # every feature builds alone, no warnings
```

Pitfalls:

- `target/release/sniff-rs` is the binary of whichever build ran last. The
  minimal test build replaces the full one. Rebuild the full binary before
  you run a sweep.
- A tool crate under `tools/` has its own `Cargo.lock` and `target/`.
  The first build of an oracle crate with heavy dependencies takes
  minutes.
- The full build compiles in about 10 s. A clean `cargo test` also
  compiles the dev-dependency oracles (`arrow`, `parquet`, and others),
  which takes several minutes.
- Graph runs honour the `.gitignore` files and `.git/info/exclude` of
  this repository, because `tests/fixtures` is inside its work tree. A
  local `info/exclude` rule that matches a fixture changes graph test
  and compare results on that machine.
- A reader that opens a file beside its input (a SQLite `-wal` file, a
  dBASE memo file) must call `note_side_file`. If it does not, the graph
  cache can keep a stale result when only that file changes.

## Source layout

- `src/lib.rs` is the crate root (about 28,000 lines). It holds:
  - the error type (`Error`, `Context`, `bail!`, `anyhow!`) and `FxHasher`;
  - date and time parsing;
  - `ColumnProfile`, `ColumnAccumulatorState`, `IdealTypeAccumulator`, and
    `suggest_ideal_type`, which are the heuristic engine;
  - the CSV and fixed-width readers;
  - the CLI (`Args`, `HELP_TEXT`, `run`), `detect_format`, `sniff_format`,
    `decompress_if_needed`, and `dispatch_reader`;
  - the Markdown, JSON, JSON Schema and SQL renderers, `--load-into`, and
    directory and `--combine` mode;
  - `diff`, the join graph (`explain`, `path`, `rank`), and the CLI front
    ends of the graph commands.
- Each other module is its own file, `src/<module>.rs`. The file is
  declared in `lib.rs` with its feature gate, for example
  `#[cfg(feature = "pdf")] mod pdf_support;`. Groups:
  - **Readers:** `*_support` files (`parquet_support`, `pdf_support`,
    `xlsx_support`, `sqlite_support`, `hdf5_support`, ...).
  - **Codecs and containers:** `zip_support`, `zstd_support`,
    `bzip2_support`, `xz_support`, `snappy_support`, `lz4_support`,
    `brotli_support`.
  - **Text:** `codepage_support`, `cjk_support`, `csv_dialect_support`,
    `simd_support`.
  - **Value types:** `geometry_support`, `id_checksum_support`,
    `sas_value_support`, `scidata_support`.
  - **Knowledge graph:**
    - `knowledge_graph` holds graph build, Louvain, the report, exports,
      queries and the cache.
    - `content_scan` finds the identifiers, words and file references in
      text.
    - `code_facts` finds imports, reads and writes in code.
    - `people_facts`, `git_history`, `live_db` (`--db`), `sql_ddl`,
      `sqlite_writer` and `regex_lite` read the other graph sources.
    - `ignore_rules` reads the `.gitignore`, `info/exclude` and
      `.sniff-rs-ignore` rules for the graph walk.
    - `graph_hook` holds `sniff-rs graph hook`. The graph cache tests are
      in `graph_cache_tests.rs`, which `knowledge_graph.rs` declares with
      `#[path]`.
  - **Assistants:** `mcp_server` holds `sniff-rs mcp`: the line reader,
    the MCP revisions, the tools and their schemas.
    `agent_files` holds `sniff-rs agent`: the paths of each assistant
    and the JSON, Markdown-block and TOML-block editors.
  - **Shared:** `json_support` holds `Value`, the parser and `json!`.
    `completions` holds the shell completions.
  - **Unit tests:** `tests.rs` and `*_tests.rs`. Many modules also keep a
    `#[cfg(test)] mod tests` block inside their own file.
  - **Fuzz harness:** `fuzz_tests.rs` mutates seed inputs for each
    graph-era parser in a debug build. `SNIFF_FUZZ_ITERS`,
    `SNIFF_FUZZ_SEED`, `SNIFF_FUZZ_REPLAY` and the other variables in
    `docs/history/34-graph-parser-fuzzing.md` control a run.
- `tests/integration.rs` runs the compiled binary against
  `tests/fixtures/` (750 entries).
- `tools/` holds standalone Rust crates that are not part of the sniff-rs
  build, each with its own `Cargo.toml` and `[workspace]`:
  - `tools/xtask` holds the verification helpers `compare`, `sweep` and
    `features`, and `homebrew`, which renders the Homebrew formula in the
    release workflow (see its README). It is `std` only.
  - `tools/oracles` holds the vector and fixture generators, and the
    independent checks of each feature (`<name>-check`), one subcommand
    each
    (`cargo run --release --manifest-path tools/oracles/Cargo.toml -- <name> generate|compare`;
    see its README). Its tests check that every committed vector file is
    its generator's output. `ddl-vectors` needs throwaway PostgreSQL and
    MySQL servers (Homebrew has both here).
  - `tools/gen_*` crates generate tables and fixtures: `gen_cjk_tables`,
    `gen_bench_fixtures` (the benchmark data) and `gen_scale` (the scale
    inputs).
- `docs/history/` holds the full design and verification record, one file
  per topic (index below). `docs/plans/` holds specs for work in progress.

## Rules

1. **Zero runtime dependencies.** Every reader is hand-rolled pure `std`.
   You can add a crate only as a dev-dependency, as an oracle.
2. **No `unsafe`.**
3. **No network and no model.** The only outside programs are the ones a
   flag names: `--load-into` (sqlite3/duckdb/psql/mysql), `--db`
   (psql/mysql) and `--git` (git). The two exceptions:
   `sniff-rs agent install` runs `claude mcp add` and `claude mcp
   remove`, and `sniff-rs graph hook` runs `git rev-parse`. The user runs
   each one to change their own configuration or repository.
4. **Every optional format is a Cargo feature:**
   - Gate the reader with `#[cfg(feature = "x")]`.
   - Add a `#[cfg(not(feature = "x"))]` stub that says "rebuild with
     --features x".
   - Add the feature to `full`.
   - Add an entry to `FORMAT_CATALOG`, and a row to `## Supported formats`
     in `README.md`. Tests fail when `--help` or the README table leaves
     out a format.
   - See `docs/history/14-adding-a-new-format.md`.
5. **Trust observed values.** A type claim needs a confident signal (a
   grammar, a checksum, a magic number). Every value in a column must pass
   (no partial credit). Ambiguity stays disclosed; do not guess.
6. **Hostile input gives a clean error.** It never gives a panic, a hang,
   a stack overflow, or an allocation that the input size does not bound.
   Check nesting depth, and check counts and lengths against the bytes
   that remain before you allocate.
7. **Deterministic output.** No `HashMap` iteration order may reach any
   output (use `BTreeMap` or sort). The same input gives byte-identical
   output at any `--jobs`.
8. **Stream when the format allows it.** Keep memory to about one record,
   one page or one row group, not the whole file.
9. **Existing output stays byte-identical** unless the change means to
   alter it. Every intended difference is named in the docs.
10. **Privacy.** The real test corpus at `~/Downloads/test-case` is
    personal. Report only aggregates. Never print, log, commit or quote
    its paths or contents.
11. **No Python. Everything is Rust:** the product, the tests, the tools,
    the oracles, the fixture generators, and the CI and release scripts.
    - An oracle is a Rust crate under `tools/` that uses an independent
      Rust crate (for example `rmcp`, `ignore` or `tree-sitter`), or that
      runs a real program that is not Python (`git`, `sqlite3`, a
      database server).
    - Where no independent implementation exists in Rust, check against
      expected results written by hand from the specification.
    - The only `.py` files allowed are test inputs that the Python code
      reader parses (`tests/fixtures/edge_graph_code`).

## How to verify a change

All of these are required before a branch merges:

1. **Oracle.** Use an independent implementation (see rule 11). It must
   agree with the change on generated inputs and on real files.
   - Add it as a check (a subcommand and a module) in the `tools/oracles`
     crate. It runs the sniff-rs binary as a subprocess, so it is not a
     dependency of sniff-rs.
   - Show that the oracle can fail: break one expectation and watch it
     fail.
2. **Baseline.** Before you change code, build the binary from `main` and
   copy it out of `target/`. After the change, run:
   `cargo run -q --release --manifest-path tools/xtask/Cargo.toml -- compare OLD NEW tests/fixtures`.
   Every difference it reports must be intended.
3. **Tests.**
   - Put unit tests next to the code.
   - Put an integration test in `tests/integration.rs`, which runs the
     binary.
   - Commit a small fixture in `tests/fixtures/`. If the fixture comes
     from outside, add a `*_PROVENANCE.md` for it.
4. **Hostile input.** For a new parser, run bit-flip and truncation fuzzing
   in a debug build, which has overflow checks on. Zero panics allowed.
5. **Builds.** Both test builds pass. `fmt` passes. The CI lint passes.
   `xtask features` reports zero problems, and so does
   `xtask sweep target/release/sniff-rs tests/fixtures`.
6. **Clippy.** Allow no new findings. Fix them; do not add `allow`s.

## Docs for a change

- Add an entry to `CHANGELOG.md` under `## [Unreleased]`.
- Write a record in `docs/history/`, as a new `NN-topic.md` file or a new
  section in the topic's file. It says what changed, why, how it was
  verified (the oracle and its numbers), and what is not covered.
- Update `README.md` for anything a user sees. Update `--help` too: shell
  completions read the flags from the `OPTIONS:` sections of the help
  texts.
- Change `CLAUDE.md` only when a rule, a command or the source layout
  changes. Do not add history here.
- Write prose in ASD-STE100 Simplified Technical English: short sentences,
  active voice, one idea per sentence.

## Git and CI

- Use one branch per piece of work. A verified branch with green CI is
  fast-forward merged to `main` and pushed, and then the branch is deleted.
- `.github/workflows/ci.yml` runs the lint, the full test suite on Ubuntu,
  macOS and Windows (release profile on Windows), and the minimal stable
  build. Its `tools` job lints and tests the generator crates. Windows
  has a 1 MB main-thread stack in debug builds, and paths
  use `\`. Test with that in mind.
- A `v*` tag runs `.github/workflows/release.yml`. It builds 5 targets,
  smoke-tests them, publishes to crates.io and updates the Homebrew tap.

## Known limitations (summary)

The full list is in `docs/history/32-known-limitations-roadmap.md`.

- No LZO codec for Parquet or ORC. Parquet's LZO framing has no reference
  implementation to check against. No DuckDB files.
- SAS value labels (`.sas7bcat` catalogs), SPSS portable (`.por`) and
  MATLAB v5 `.mat` files are not read.
- PDF:
  - No OCR.
  - A symbolic font with no usable mapping reads as U+FFFD, disclosed in
    the notes.
  - A right-to-left line drawn in visual order that ends in Latin text can
    read as left to right.
- Some East Asian encodings are not supported: ISO-2022-KR/CN, EUC-TW and
  Shift_JISX0213.
- Ambiguity that is left disclosed: a dotted quad is always IPv4. Date
  detection uses a fixed list of formats.

## docs/history index

| File | Topic |
|---|---|
| `00-overview.md` | The old CLAUDE.md introduction |
| `01-quick-start.md` | Build and run basics, nightly decision |
| `02-supported-formats.md` | Format table, features, extensions |
| `03-content-based-format-auto-detection.md` | `sniff_format`, magic numbers |
| `04-output-formats.md` | JSON shape, json-schema, SQL inline/staging, `--load-into`, all inline-SQL phases |
| `05-directory-input-batch-mode.md` | Directory mode, index, `--combine`, `--jobs` |
| `06-schema-diff-drift-detection.md` | `sniff-rs diff` |
| `07-cross-table-relationship-graph.md` | Join detection, tiers, Fellegi-Sunter model, explain/path/rank |
| `08-knowledge-graph.md` | `sniff-rs graph` base design |
| `09-variable-and-value-labels.md` | Stata/SAS/SPSS labels |
| `10-numeric-statistical-column-summaries.md` | `numeric_stats`, P² quantiles |
| `11-lakehouse-table-formats.md` | Delta Lake, Iceberg |
| `12-architecture.md` | Reader shapes, the JSON bridge, multi-table formats |
| `13-design-philosophy.md` | Every heuristic and the real loss each one catches |
| `14-adding-a-new-format.md` | Cookbook for a new reader |
| `15-testing.md` | Test layers, real-world corpus validation |
| `16-benchmarking.md` | Criterion benches |
| `17-performance.md` | Optimization passes and their numbers |
| `18-streaming-reads-memory-footprint.md` | Streaming per format, memory numbers |
| `19-cloud-platform-file-compatibility.md` | Files from cloud data services |
| `20-dependency-footprint.md` | Every hand-rolled replacement and how it was verified |
| `21-agent-friendly-cli-surface.md` | `--list-formats`, JSON errors, stdin |
| `22-normalisation-pass.md` | Encodings/BOM, wrappers, child tables, labels |
| `23`-`29` `gap-audit-*.md` | Gap audits 2-9 (WAL, LZW, CJK, CSV dialects, XPORT, encodings, genomics, ARFF, R, HTML tables, NetCDF, HDF5) |
| `30-graph-improvements.md` | Graph cache, join engine, exports, diff |
| `31-connect-everything-roadmap.md` | Graph phases 1-10 |
| `32-known-limitations-roadmap.md` | Full known-limitations list |
| `33-no-python.md` | Replacing every Python script with Rust (phase 0d) |
| `34-graph-parser-fuzzing.md` | The fuzz harness of the graph-era parsers, findings and fixes (phase 0c) |
| `35-mcp-server.md` | `sniff-rs mcp`: protocol revisions, tools, the `mcp-check` oracle (phase 1a) |
| `36-agent-files.md` | `sniff-rs agent`: the files of each assistant, the docs checked, the `agent-files` oracle (phase 1b) |
| `37-graph-ignore-files.md` | The graph walk honours `.gitignore` and `.sniff-rs-ignore`; the `gitignore-check` oracle (phase 2) |
| `38-incremental-graph.md` | The graph cache re-reads only what changed; `--watch`; `graph hook`; the `incremental-check` oracle (phase 3) |
