# oracles: independent checks, vector generators and fixture generators

A Rust crate, separate from the sniff-rs build. Each check uses an
independent Rust library (or a real program) as the source of truth. A check
never links sniff-rs. It writes a file that a sniff-rs test reads, or it runs
the `sniff-rs` binary as a subprocess. No Python is involved.

Run from the repository root:

```bash
O="cargo run -q --release --manifest-path tools/oracles/Cargo.toml --"
$O                              # lists the checks
$O regex-vectors compare tests/fixtures/regex_vectors.jsonl
$O regex-vectors generate /tmp/regex_vectors.jsonl
```

Build once with `cargo build --release --manifest-path tools/oracles/Cargo.toml`.
The first build compiles `tree-sitter`, the Ruff parser, `lofty`, `image`
and others, and takes minutes. The crate has its own `Cargo.lock` and
`target/`.

## The checks

### Vector generators

A vector file is a file in `tests/fixtures/` that a unit test of sniff-rs
reads. The generator draws random inputs, asks an independent library for
the right answer, and writes both. `generate OUT` writes the file. `compare
FILE` draws the inputs again and says, for each vector, whether the library
gives the answer that FILE holds.

The old Python generators drew their inputs from Python's `random` module.
`src/pyrandom.rs` reproduces that generator (MT19937 with `init_by_array`,
`random`, `randint`, `choice`, `sample`), so `compare` draws the inputs that
the old script drew. The seeds are in the source of each module. The unit
test `committed_vector_files_are_the_generators_output` checks that each
committed file is exactly what its generator writes.

| Check | File | Source of truth | Needs |
|---|---|---|---|
| `regex-vectors` | `regex_vectors.jsonl` | the `regex` crate, ASCII mode | nothing |
| `address-vectors` | `address_vectors.jsonl` | `mail-parser` | nothing |
| `cjk-vectors` | `cjk_bigram_vectors.jsonl` | `unicode_names2` and `unicode-general-category` | nothing |
| `sql-vectors` | `sql_table_vectors.jsonl` | `sqlparser` | nothing |
| `code-access-vectors` | `code_access_vectors.jsonl` | `ruff_python_parser` | nothing |
| `people-vectors` | `people_vectors.jsonl` | `mail-builder` and `icalendar` write, `mail-parser` and `ical` read | nothing |
| `ddl-vectors` | `ddl_vectors.jsonl` | the catalogs of real PostgreSQL and MySQL servers | the two servers, and `psql`, `pg_dump`, `mysql`, `mysqldump` on `PATH` |
| `code-vectors` | none (`files OUT DIR...`) | `ruff_python_parser` | nothing |
| `code-ts-vectors` | none (`files OUT DIR...`) | `tree-sitter` and four grammar crates | nothing |

`code-access-vectors files OUT DIR...`, `code-vectors files OUT DIR...` and
`code-ts-vectors files OUT DIR...` write the vectors of a folder of real
files. The ignored unit tests of `src/code_facts_tests.rs` read them:

```bash
$O code-vectors files /tmp/py_imports.jsonl /path/to/python/lib
SNIFF_CODE_VECTORS=/tmp/py_imports.jsonl \
  cargo +nightly test --release --lib -- --ignored python_imports_match_ast_on_a_corpus
```

(`SNIFF_CODE_ACCESS_VECTORS` and `SNIFF_CODE_TS_VECTORS` are the variables
for the other two.)

`sql-vectors unparsable FILE pg.sql my.sql` writes the statements of FILE that
`sqlparser` rejects as two scripts. Run them against a real server to see
that it rejects them too.

#### The servers for `ddl-vectors`

Start throwaway servers in a temporary folder. Do not use a server that
holds data you want to keep.

```bash
export PATH=/opt/homebrew/opt/postgresql@17/bin:/opt/homebrew/opt/mysql/bin:$PATH
export LC_ALL=en_US.UTF-8
D=$(mktemp -d)
initdb -D $D/pg -U postgres -A trust -E UTF8
pg_ctl -D $D/pg -l $D/pg.log -o "-p 54329 -c listen_addresses=127.0.0.1 -c unix_socket_directories=''" -w start
mysqld --no-defaults --initialize-insecure --datadir=$D/my --basedir=/opt/homebrew/opt/mysql
mysqld --no-defaults --datadir=$D/my --basedir=/opt/homebrew/opt/mysql --port=33069 \
  --bind-address=127.0.0.1 --mysqlx=OFF --socket=$D/my.sock &
$O ddl-vectors compare tests/fixtures/ddl_vectors.jsonl --seeds 20 --pg-host 127.0.0.1
```

`compare` checks the catalogs exactly. It checks the dumps after it masks
the `\restrict` tokens of `pg_dump`, the GTID and date lines of `mysqldump`,
and the number in a MySQL constraint name, which change on each run. Stop
the servers when you are done: `pg_ctl -D $D/pg stop`, `mysqladmin
--protocol=TCP -P33069 -uroot shutdown`.

### Fixture generators

A fixture folder is committed in `tests/fixtures/`, and the tests state
values that depend on its bytes. These generators do not replace it. `generate
OUT_DIR` writes the folder. `compare COMMITTED_DIR [--bin PATH]` generates
into a scratch folder and checks its content. `--bin` names the sniff-rs
binary (default `target/release/sniff-rs`).

| Check | Folder | Writer | Independent readers | sniff-rs result compared |
|---|---|---|---|---|
| `msg-fixtures` | `edge_msg_*.msg` | `cfb` | `msg_parser` | profile of each file; `graph --people` links |
| `geotime-fixtures` | `edge_graph_geotime/` | text, `little_exif`, `lopdf`, `mail-builder` | `gpx`, `geojson`, `kamadak-exif`, `mail-parser`, `lopdf` | `graph --geo --timeline` `near` links |
| `image-fixtures` | `edge_graph_images/` | `image`, `jpeg-encoder`, a hand-written Adam7 writer | `png`, `image`, `image_hasher` | `looks_like`, `duplicate_of`, `same_name` links |
| `audio-fixtures` | `edge_graph_audio/` | hand-written MP3, FLAC, Opus and AAC frames; `lofty` for tags | `symphonia`, `ogg`, `lofty` | `metadata` links |

`image-fixtures` draws a picture with its own generator, so the pixels of
the scene differ from the committed ones. Everything that the tests state
(which files are linked) is the same.

### Graph checks

A graph check verifies one feature of `sniff-rs graph` (or of a command that
reads a graph). It generates inputs, runs the `sniff-rs` binary on them, and
compares what the binary reports with what an independent library, a real
program or the generator's own plan says. A check prints one line for each
seed, folder or file, and a summary line. It exits with status 1 when
anything differs.

Run a check from the repository root, after `cargo +nightly build --release`.
Every check takes `--bin PATH` (default `target/release/sniff-rs`) and
`--break`. The flag `--break` changes one expectation on purpose, so that you
can see that the check fails. The size flag of each check has the default of
the old script (`--seeds`, `--folders`, `--books`, `--docs` and so on).

```bash
$O columns-check --seeds 40
$O queries-check --queries 40
$O git-check --repos 25 --break      # exit status 1: the check can fail
$O mcp-check                         # sniff-rs mcp, in every MCP revision
$O agent-files --seeds 300           # sniff-rs agent init|install, scratch home only
$O gitignore-check                   # 300 trees and 1000 ignore files (needs git)
$O gitignore-check tests/fixtures .  # real trees
$O incremental-check                 # 40 trees of 30 steps: the cache against --no-cache
$O incremental-check tests/fixtures/edge_knowledge_graph   # a real folder
```

Some checks run a helper program from the sniff-rs crate. Build the examples
first: `cargo +nightly build --release --examples`.

| Check | Verifies | Source of truth | Needs |
|---|---|---|---|
| `renames-check` | `same_column` links on planted renames (`--columns`) | the plan (the generator plants the answer) | nothing |
| `versions-check` | `version_of` links from file names | the plan | nothing |
| `unlinked-check` | `--unlinked-report` and `--links` | the links of `graph.json` | nothing |
| `cjk-check` | `similar_to` in Chinese, Japanese, Korean and Thai | the plan (the topic of each document) | nothing |
| `columns-check` | `--columns` nodes, `has_column`, `type_drift` | `csv` crate and a type inference | nothing |
| `uses-column-check` | `uses_column` links | `sqlparser` | nothing |
| `derived-check` | `derived_from` links from SQL and Python | `sqlparser`, `ruff_python_parser` | nothing |
| `git-check` | `--git` authors and `changes_with` | the plan, with real `git` repositories | `git` |
| `exports-check` | `exported_from` links (CSV files and a SQLite database) | the plan, `rusqlite`, `csv` | nothing |
| `eml-check` | a `.eml` file reads as the same message in an mbox | `mail-parser` reads each written message | nothing |
| `people-check` | `--people` nodes, `involves`, `authored_by`, `same_person` | a union-find over `mail-parser` and `ical` | nothing |
| `msg-check` | Outlook `.msg` files | `msg_parser` | `.msg` files (the committed ones by default) |
| `formula-refs-check` | sheet references of workbook formulas | `calamine` and the `formualizer-parse` tokenizer, and the plan | nothing |
| `queries-check` | `search`, `neighbors`, `subgraph`, `communities` | SQLite FTS5 `bm25()` (`rusqlite`), `petgraph`, `jsonschema`, the modularity formula by hand | nothing |
| `export-formats-check` | the SQLite writer, and the SQLite, GEXF, JSON-LD and Mermaid exports | `rusqlite` (real SQLite), `roxmltree`, `oxjsonld`, `merman-core` | `--example sqlite_write` |
| `geotime-check` | `--geo` places and `--timeline` days, and the `near` links | `kamadak-exif`, `roxmltree`, `serde_json`, `mail-parser`, `rust_decimal` arithmetic | `--example place_time` |
| `images-check` | PNG brightness planes, JPEG block means, `looks_like` links | `png` crate, `zune-jpeg`, `image_hasher` | `--example image_hash` |
| `audio-check` | the artist, composer and album read from tags | `lofty` | `--example file_meta` |
| `doc-text-check` | the text read from RTF, ODT, DOCX and EPUB | LibreOffice's own text export | LibreOffice (`soffice`), `--example doc_text` |
| `live-db-check` | `--db` tables and declared joins | the catalogs of real PostgreSQL and MySQL servers | the two servers (see above), `psql`, `mysql` |
| `mcp-check` | `sniff-rs mcp` in each MCP revision: tools, schemas, results, errors, raw lines | `rmcp` (the official MCP SDK) as the client, `jsonschema`, the CLI's own output | nothing |
| `agent-files` | `sniff-rs agent init` and `install`: each written file, key order, a second run, `--dry-run`, `--uninstall` byte for byte, refusals | `serde_json` (`preserve_order`), `toml`, `serde_yaml_ng`, `pulldown-cmark`, the editing rules of the spec | nothing (`codex` and `gemini` when installed) |
| `gitignore-check` | the files that `sniff-rs graph --list-files` walks under `.gitignore`, `.git/info/exclude` and `.sniff-rs-ignore` rules | the real `git` program (`ls-files --others --exclude-standard`); the `ignore` crate (ripgrep's walker) as a second reference | `git` |
| `incremental-check` | the cache of `sniff-rs graph`: after each of 30 random changes to 40 generated trees (and to real folders), a cached run writes the `graph.json` and `GRAPH_REPORT.md` of a `--no-cache` run, and its `cache: R reused, S re-scanned for new names, N read` line has the counts of the check's own model of the cache | a run with `--no-cache`; the model, written from the spec (which files are new or changed, which hold the last word of a new name) | nothing |

Notes:

- The draws of every check follow Python's `random.Random(seed)` (see
  `src/pyrandom.rs`), so each seed makes the inputs that the old script made
  from the same seed. Where the old script used NumPy, Pillow or a Python
  library to write the files, the Rust check writes the same kind of file
  with a Rust library, so the bytes differ.
- `renames-check`, `versions-check`, `unlinked-check`, `cjk-check` and
  `git-check` have no independent implementation in Rust that could replace
  the old oracle, because the old oracle was the generator's own plan. Their
  expected results are written by hand from the plan.
- `queries-check` has no library for the modularity of a partition. It
  computes the sum `L_c / m - (D_c / 2m)^2` from the definition that networkx
  uses, and a unit test pins it to a graph where the answer is `5/14`.
- `export-formats-check` does not repeat the networkx read of the GEXF file,
  because no Rust crate reads GEXF. It reads the XML with `roxmltree`.
- `msg-check` reads the four committed `.msg` files by default. It takes
  other files as arguments, and `msg-check dump FILE...` prints what its two
  readers find. The `data` folder of the `msg_parser` crate (in the cargo
  registry) holds eight real Outlook files, and all eight agree with
  sniff-rs. The check reads only the recipient storages in the root of the
  file. Three of the files hold an embedded message as an attachment, and
  its recipients sit deeper in the file. They are not recipients of the
  outer message (`docs/history/34-graph-parser-fuzzing.md`, section "The
  `.msg` recipients").
- `gitignore-check` runs `git` with no global or system configuration,
  `core.excludesFile=/dev/null` and `core.ignorecase=false`. git does not
  read `.sniff-rs-ignore`, so the references run on a copy of each tree in
  which a folder's `.gitignore` holds its own lines and then those of its
  `.sniff-rs-ignore`. sniff-rs must agree with git; where the `ignore`
  crate disagrees with git, git is right, and the check prints the first
  such cases. For a subfolder input that git ignores (git lists nothing in
  it, sniff-rs walks the folder it is given), git runs on one more copy, in
  which a `!/NAME/` line at the end of the parent's `.gitignore`
  re-includes each folder on the path to the input. With real trees
  (`DIR...`), the git set is every tracked or
  untracked file, less the tracked files that the rules ignore.
- `incremental-check` finds the words of a file in its whole text, by the
  reference rule that sniff-rs documents. The generator writes no CSV
  header or JSON key with a `.`, and a copy or a rename keeps the
  extension, so each file is read as its extension says and the words of
  the whole text are those that sniff-rs scans. In a real folder the words
  are not known: the check compares the outputs, and the number of files
  read with the number of new and changed files. `--break` makes the model
  expect no scan for new names.
  `--break` removes the trailing `/` of every pattern that git sees.
- `images-check` leaves out the JPEG files that `jpeg-encoder` writes with a
  corrupt optimised Huffman table, and prints how many (finding 1 of the same
  doc).
- `mcp-check` starts `sniff-rs mcp` with `rmcp` over a child-process stdio
  transport, once in each revision (the `initialize` handshake of
  2024-11-05 to 2025-11-25, and `server/discover` of 2026-07-28), on
  `edge_knowledge_graph`, on a `graph.json` that `sniff-rs graph` writes
  for it, on `edge_graph_code`, and on a server with `--confidence
  extracted`. Each result must equal the CLI command's Markdown, and its
  structured content the command's `--output-format json`, as parsed JSON.
  `jsonschema` checks each input schema against its meta-schema, and
  decides which bad arguments break a schema (then -32602, or a tool error
  from 2025-11-25 on). A raw-line part writes lines to the child's stdin
  with no SDK between. `--break` runs the CLI side of `communities` with
  `--top 1`.
- `agent-files` runs every command with a cleared environment: `HOME` and
  `USERPROFILE` are a scratch folder, and `PATH` is a scratch folder with
  no real `claude`, `codex` or `gemini` (on Unix it holds a stand-in
  `claude` that records its arguments). It never touches the real home
  directory. Its parts: a scenario with every assistant and seeded files
  (other servers and keys; 4-space, one-line, tab, CRLF and BOM JSON;
  a Codex config with comments and a marker inside a multi-line string;
  a marker inside a Markdown code fence; an edited `SKILL.md`, a rule with
  an older backup next to it, and a skill of an older version, which must
  get a backup once and keep it after `--uninstall`), the refusals (JSONC, foreign or
  inline `mcp_servers` tables, unbalanced markers, an open fence, Latin-1),
  `--seeds N` generated JSON, TOML and Markdown seeds, and real files
  (positional paths, default: the repository's own Markdown, JSON and TOML
  files). For each case it checks the written files, that a second run
  changes nothing, that `--dry-run` changes nothing and prints the lines of
  the real run, and that `--uninstall` gives each seed back byte for byte.
  The parsers also decide which files sniff-rs must accept: a JSON object
  that `serde_json` reads, a TOML file that `toml` reads (with no
  `mcp_servers` of its own), and a Markdown file whose appended block
  CommonMark reads as HTML outside code. When `codex` or `gemini` is
  installed, it runs `codex mcp list` or `gemini mcp list` with the
  scratch home. `--break` expects `args = ["mcp", "--break"]`.
- `images-check` writes its pictures with `image_fixtures::smooth_image`, a
  picture generator of the same kind as the old NumPy one, so the numbers of
  the `copies` part differ in detail from the old numbers.

## Tests

```bash
cargo test --manifest-path tools/oracles/Cargo.toml
```

The tests need no server, no LibreOffice, no network and no sniff-rs binary.
CI runs them in the `tools` job, with `cargo fmt --check` and `cargo clippy
--all-targets -- -D warnings`. They cover the helpers of the graph checks:
the writers (PNG, ID3, mail, workbook), the expected-result code (the
union-find of `people-check`, the modularity formula, the cell arithmetic of
`geotime-check`), and the reading of each written file by its independent
reader.

## Adding a check

Add `src/<check>.rs` with a `pub fn run(args: &[String]) -> Result<(), String>`,
declare the module and add a line to `CHECKS` in `src/main.rs`, and add a
row to the table above. Parse the arguments with `common::parse_opts`, which
gives every check the `--bin` and `--break` flags.
