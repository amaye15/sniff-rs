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

## Tests

```bash
cargo test --manifest-path tools/oracles/Cargo.toml
```

The tests need no server and no sniff-rs binary. CI runs them in the `tools`
job, with `cargo fmt --check` and `cargo clippy --all-targets -- -D warnings`.

## Adding a check

Add `src/<check>.rs` with a `pub fn run(args: &[String]) -> Result<(), String>`,
declare the module and add a line to `CHECKS` in `src/main.rs`, and add a
row to the table above. Phase 0d-3 adds one check for each of the old
`tools/check_*.py` scripts.
