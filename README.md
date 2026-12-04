# sniff-rs

Profile a data file and produce a data dictionary — one row per column:
what type the data actually is, what type it *should* be, missing %,
sample values, and why.

Reads about 50 formats. [Supported formats](#supported-formats) lists each
one with its file extensions and its Cargo feature, and
`sniff-rs --list-formats` prints the same list for your build. The groups
are:

- **Tables and text:** CSV, TSV, JSON, JSON Lines, JSON5/JSONC, GeoJSON,
  fixed-width text, TOML, YAML, INI, XML (and RSS, Atom, GPX, KML and other
  XML types), Markdown tables and HTML tables.
- **Columnar and binary:** Parquet, Arrow IPC/Feather, ORC, Avro,
  MessagePack, CBOR, BSON, NumPy (`.npy`, `.npz`) and plist.
- **Databases and spreadsheets:** SQLite (also GeoPackage and MBTiles),
  Excel and OpenDocument workbooks, dBase, and Delta Lake and Iceberg
  tables.
- **Statistics and science:** Stata, SAS7BDAT, SAS Transport (`.xpt`),
  SPSS, R data (`.rds`, `.rda`), Weka ARFF, NetCDF, HDF5 and MATLAB v7.3.
- **Genomics:** VCF, BED, GFF/GTF, FASTA, FASTQ and SAM.
- **Logs and web:** Common and Combined access logs, RFC 3164/5424 syslog
  (both with `--format`), and HAR.
- **Documents and messages:** PDF page text, Jupyter notebooks, mail
  (MBOX, `.eml`, `.msg`), vCard and iCalendar.

Any of them can sit inside a gzip, zstd, bzip2, xz, brotli, LZ4, zip or tar
wrapper (`data.tar.gz` works). Text can be in UTF-8, UTF-16/32, a
single-byte code page, or Shift-JIS/EUC/GBK/Big5 (`--encoding`).
Writes Markdown, rich JSON, JSON-Schema, or a runnable SQL script; nested
data (arrays of objects, maps) becomes child tables keyed to the parent row.
`sniff-rs diff` compares two dictionaries (or two raw files) and flags
schema drift. `sniff-rs graph` builds a knowledge graph across every file
in a folder, and `sniff-rs mcp` lets an AI assistant query it
([MCP](#use-it-from-an-ai-assistant-mcp)).

Zero runtime dependencies: every reader is hand-rolled pure `std`.

## Relationships and graph queries

Rich JSON output carries a top-level `relationships` array: join
candidates detected across tables (SQLite, Excel, INI, multi-table
formats, or `--combine` directories), each in one of three tiers:
`declared` (the schema states it - SQLite `REFERENCES`/`FOREIGN KEY`),
`discovered` (the values show it: one column's values sit inside
another's unique values), or `probable` (names and types make it more
likely than not). Every edge carries a calibrated `probability` and its
evidence; weaker candidates are dropped. Three subcommands query the graph
without re-reading any file - each takes a dictionary, a raw file, a
directory, or a `graph.json` (see below):

```bash
sniff-rs explain warehouse.db users.id     # one column: profile + edges
sniff-rs path warehouse.db orders users    # shortest join chain
sniff-rs rank warehouse.db                 # god tables + communities
```

`diff` additionally reports relationship drift: joins that appeared,
vanished, or changed tier or probability between snapshots (a lost join is
breaking, like a removed column).

## Knowledge graph

`sniff-rs graph <DIR>` links every file in a folder, of every data type.
Each link carries a confidence (extracted / inferred / ambiguous), a score
and its evidence, and Louvain communities group what belongs together.

```bash
sniff-rs graph ./data/                    # ./data.graph/graph.json + GRAPH_REPORT.md
sniff-rs graph ./data/ --obsidian         # plus an Obsidian vault
sniff-rs graph ./data/ --export graphml,sqlite,html
```

**What it links**

| Link | What it says |
|---|---|
| `joins`, `shares_key`, `has_schema` | tables whose columns line up by name or by value; declared foreign keys (SQLite, SQL dumps, `--db`) |
| `mentions`, `references`, `similar_to`, `same_name`, `duplicate_of` | identifiers (emails, DOIs, ISBNs, IBANs, UUIDs, ...) found in content, one file naming another, similar wording, one document saved twice |
| `imports`, `reads`, `writes`, `derived_from` | code to data: Python, JS/TS, R, Rust, Go, Java, SQL, dbt and notebook cells; which script reads which file or table, and what a query builds from what |
| `version_of`, `exported_from` | `report_v2` after `report_v1`; a CSV that is an export of a database table |
| `metadata`, `looks_like` | the same author, camera or artist in the files' own properties (EXIF, XMP, ID3, Office); near-identical pictures |
| `has_column`, `same_column`, `type_drift`, `uses_column` | with `--columns`: a node per column that tables share |
| `involves`, `authored_by`, `same_person`, `member_of` | with `--people`: mail, contacts, calendars and document authors |
| `changes_with` | with `--git`: files that change in the same commits |
| `near` | with `--geo` / `--timeline`: files from the same place or day |

Reads mail (`.mbox`, `.eml`, `.msg`), contact cards and calendars, Word,
PowerPoint, OpenDocument, RTF and EPUB text, PDFs, workbooks (formulas
that read other sheets), SQL dumps and live PostgreSQL/MySQL schemas
(`--db`). `--geo` and `--timeline` keep a place as a grid cell (about
11 km) and a time as a day, never an exact position or time, and are off
by default; so are `--people`, `--git` and `--columns`.

**Ignore files.** The graph skips what `.gitignore` files ignore, as git
does (gitignore(5)): build output, virtual environments, `node_modules`.
It reads each `.gitignore` in the folder. When the folder is in a git work
tree, it also reads each `.gitignore` above the folder up to the root of
the work tree, and `.git/info/exclude`. A `.sniff-rs-ignore` file in the
folder has the same syntax, and in one folder its lines win over those of
`.gitignore`. An ignored folder is not walked, but the folder that you
name is always walked. `--no-ignore` (or `ignore = false` under `[graph]`
in `.sniff-rs.toml`) reads every file. The queries below and `sniff-rs
mcp` do the same when they graph a folder. Directory profiling
(`sniff-rs DIR`, `--combine`) and `sniff-rs diff DIR` do not read ignore
files. The global git excludes file (`core.excludesFile`) is not read, and
names must match in case (`core.ignorecase` is not read).

```bash
printf 'build/\n*.log\n' > ./data/.sniff-rs-ignore
sniff-rs graph ./data/ --no-ignore        # every file, ignore files or not
```

**Keep it up to date.** A second run reads only what changed. Each file's
result is kept in `OUTPUT_DIR/.sniff-rs-cache`, with the words of its text
that could name a file. A run reads a file again when its size or modified
time changed. It scans a file again for references only when a new file
has a name that the text holds, and a removed file needs no scan. The run
prints `cache: R reused, S re-scanned for new names, N read`. The links,
the communities and the report are made again from the whole graph each
time. Each output file is written to a temporary name and then renamed,
so a reader (`sniff-rs mcp`, an editor) never sees half of `graph.json`.

```bash
sniff-rs graph ./data/ --watch           # build again after each change; Ctrl-C stops
sniff-rs graph hook install ./data/      # build again after each git commit, merge, checkout
sniff-rs graph hook uninstall ./data/
```

`--watch` looks at the folder every 2 seconds (`--interval SECS`), with
the walk and ignore rules of the build. It builds again when a file is
added, changed or removed, once the listing holds still for one interval.
The output folder is not watched, and a failed build does not stop the
watch. `graph hook install` adds a marked block to the `post-commit`,
`post-merge` and `post-checkout` hooks of the repository (found with `git
rev-parse --git-path hooks`, so `core.hooksPath` applies). The block runs
`sniff-rs graph DIR OUT` in the background with `nohup`, so git does not
wait, and writes its output to `OUT/hook.log`. `sniff-rs` must be on the
PATH of git. `--dry-run` shows what would change.

**Add what you know.** Write links as JSON and hand them in, or put rules
in `.sniff-rs.toml` (custom identifier patterns, aliases, links to add or
reject, entities to ignore):

```bash
sniff-rs graph ./data/ --links extra-links.json
sniff-rs graph merge a/graph.json b/graph.json -o merged/
sniff-rs graph ./data/ --unlinked-report   # unlinked.json: what nothing links to, and why
```

**Ask it.** Every query takes a directory or a `graph.json`:

```bash
sniff-rs search ./data.graph "invoice 2024"      # BM25, like SQLite FTS5
sniff-rs neighbors ./data.graph crm/customers.csv --depth 2
sniff-rs subgraph ./data.graph --node crm/customers.csv --depth 2 -
sniff-rs communities ./data.graph --members
sniff-rs explain ./data.graph crm/customers.csv
sniff-rs path ./data.graph crm/customers.csv crm/orders.json
sniff-rs rank ./data.graph --sort importance
sniff-rs diff old.graph/graph.json new.graph/graph.json
```

`graph.json` is networkx node-link JSON (the shape graphify writes) and
has a published JSON Schema: `sniff-rs graph --schema`. Exports:
GraphML, GEXF, DOT, Cypher, JSON-LD, Mermaid, a self-contained HTML
viewer, and a SQLite database.

The graph and vault contain the identifiers found in your files (card
numbers only as their last four digits), so keep them as private as the
input. `sniff-rs graph --help` lists every option.

**Scale.** Measured on a laptop (10 cores), default build:

| Input | Cold | Warm cache | Peak memory |
|---|---|---|---|
| 50,000 files, 1 million links | 18 s | 12 s | 1.0 GB |
| 100,000 tables in 1,000 SQLite files | 11 s | 10 s | 0.9 GB |
| A question on the 50,000-file `graph.json` (317 MB) | | 2-3 s | 0.5 GB |

After one file is added to the 50,000, a run reads that file only: the
reading takes as long as in a warm run (3.6 s on a busy machine, against
27.7 s when every file was read again). The links, the communities and
the report are made again over the whole graph, and that is most of the
time of such a run.

A table-level input (one database with 10,000 tables) answers `explain`,
`path` and `rank` in 1.5 s. A column name held by more than 512 tables is
a convention, not a join: it pairs only with the table that owns it, and
a note says so.

## Use it from an AI assistant (MCP)

`sniff-rs mcp` is a Model Context Protocol server on standard input and
output. An AI assistant starts it and asks the knowledge graph questions
through its tools. The server only reads: no tool changes a file.

```bash
sniff-rs mcp                  # serve $CLAUDE_PROJECT_DIR, else the current folder
sniff-rs mcp ./data.graph     # serve a graph that `sniff-rs graph` wrote
```

| Tool | What it returns |
|---|---|
| `search` | the nodes that match some words (BM25) |
| `explain` | everything known about one node |
| `neighbors` | the nodes within `depth` links of one node |
| `path` | the shortest routes between two nodes |
| `subgraph` | a piece of the graph, as a `graph.json` object |
| `communities` | the communities, and how well they split |
| `rank` | the most connected or the most important nodes |
| `report` | the `GRAPH_REPORT.md` overview |
| `profile_file` | the data dictionary of one file in the folder (folder input only) |
| `rebuild` | the folder graphed again, after files change (folder input only) |

Each result holds the Markdown that the CLI command of the same name
prints. A client of MCP 2025-06-18 or later also gets the command's
`--output-format json` document as structured content (`report` and
`rebuild` are text only). The graph tools take `relation`, `confidence`
and `min_score`, which replace the `--relation`, `--confidence` and
`--min-score` that the server was started with. A `graph.json` is read
again when it changes. The server speaks MCP 2024-11-05, 2025-03-26,
2025-06-18, 2025-11-25 and 2026-07-28.

**Register it.** With no folder named, the server serves the folder in
the `CLAUDE_PROJECT_DIR` environment variable when it is set and not
empty (Claude Code sets it to the project root), else the folder where
the assistant starts it. To serve another folder, add its path after
`mcp` (for example `"args": ["mcp", "/path/to/data"]`): a path given this
way always wins.

- Claude Code: `claude mcp add sniff-rs -- sniff-rs mcp`. Add
  `--scope project` to write it to `.mcp.json` for everyone on the
  project.
- Cursor: put this in `.cursor/mcp.json` in the project, or in
  `~/.cursor/mcp.json` for every project:

  ```json
  {"mcpServers": {"sniff-rs": {"type": "stdio", "command": "sniff-rs", "args": ["mcp"]}}}
  ```

- Codex: `codex mcp add sniff-rs -- sniff-rs mcp`, or put this in
  `~/.codex/config.toml` (or `.codex/config.toml` in a trusted project):

  ```toml
  [mcp_servers.sniff-rs]
  command = "sniff-rs"
  args = ["mcp"]
  ```

- Gemini CLI: `gemini mcp add sniff-rs sniff-rs mcp`, or put this in
  `.gemini/settings.json` in the project (or `~/.gemini/settings.json`):

  ```json
  {"mcpServers": {"sniff-rs": {"command": "sniff-rs", "args": ["mcp"]}}}
  ```

What a tool returns goes to the assistant's model. Serve only a folder
whose contents you would show it. `sniff-rs mcp --help` lists every
option.

**Let sniff-rs write the configuration.** `sniff-rs agent` writes the
server entry and a short instruction text (what sniff-rs is, when to use
it, its tools, the CLI commands, and why to read the `evidence` of a
link) for each assistant. It writes nothing unless you run it.

```bash
sniff-rs agent init                # into this project (or: init DIR)
sniff-rs agent install             # into your own configuration in the home directory
sniff-rs agent install --dry-run   # show the changes, and write nothing
sniff-rs agent init --uninstall    # remove what init wrote
sniff-rs agent print               # show the instruction text
```

| Assistant | `init` (project) | `install` (home) |
|---|---|---|
| `claude` | `.mcp.json`, `.claude/skills/sniff-rs/SKILL.md` | `~/.claude/skills/sniff-rs/SKILL.md`, and it runs `claude mcp add --scope user sniff-rs -- sniff-rs mcp` (when `claude` is not on `PATH`, it prints the command) |
| `cursor` | `.cursor/mcp.json`, `.cursor/rules/sniff-rs.mdc` | `~/.cursor/mcp.json` |
| `codex` | a block in `AGENTS.md` | a `[mcp_servers.sniff-rs]` block in `~/.codex/config.toml` |
| `gemini` | `.gemini/settings.json`, a block in `GEMINI.md` | `~/.gemini/settings.json` |
| `vscode` | `.vscode/mcp.json`, a block in `.github/copilot-instructions.md` | nothing: it prints a `code --add-mcp` command |
| `windsurf` | nothing | `~/.config/devin/mcp_config.json` (Windows: `%APPDATA%\devin\mcp_config.json`) |

- `--assistant claude,codex` limits a command to some assistants. `install`
  changes only an assistant whose configuration directory exists.
- Each command prints one line for each file: `created`, `updated`,
  `unchanged`, `removed`, `kept` (a file of ours that you edited) or
  `skipped` with the reason. A second run prints `unchanged`. The exit
  status is 1 when a problem stopped a change.
- A JSON file gets only the `"sniff-rs"` key, written with 2-space
  indentation. The other keys stay in their order. Before the first
  rewrite of a file, sniff-rs keeps a copy as `FILE.sniff-rs-backup`.
  When nothing else in the file changed after that, `--uninstall` gives
  the old bytes back and removes the copy. A JSON file with comments or a
  trailing comma is not changed: the line shows the entry to add by hand.
- Markdown and TOML text goes between `sniff-rs:begin` and `sniff-rs:end`
  marker lines. `--uninstall` removes the block, and our own files
  (`SKILL.md`, `sniff-rs.mdc`) when you did not edit them.
- Before `init` or `install` replaces a `SKILL.md` or `sniff-rs.mdc` that
  does not hold the current text (your edit, or the text of an older
  version), it keeps a copy as `FILE.sniff-rs-backup` and says so in the
  line. It makes this copy once: an older copy is not replaced.
  `--uninstall` leaves the copy where it is.
- `CLAUDE_CONFIG_DIR`, `CODEX_HOME`, `GEMINI_CLI_HOME` and
  `XDG_CONFIG_HOME` move these places, as the documentation of each
  assistant says. The Windsurf path is the one that its current
  documentation names for Cascade. sniff-rs does not write
  `~/.codeium/windsurf/mcp_config.json`: that documentation names it as
  the file of the editor's MCP discovery, a different feature.
- `init` does not follow a symbolic link.

The entry runs `sniff-rs` by name. An editor that you start from a
desktop menu, not from a shell, may not see the `PATH` of your shell, and
then it cannot find `sniff-rs`. In that case, change
`"command": "sniff-rs"` (or `command = "sniff-rs"`) to the absolute path
that `command -v sniff-rs` prints (`where sniff-rs` on Windows). A later
`agent init` or `agent install` keeps an entry whose command is a path to
`sniff-rs` and whose first argument is `mcp`.

## Install

Pick one row. All binaries are the full build (every format, SIMD on).

| Method | Command | Platforms |
|---|---|---|
| Prebuilt binary (macOS/Linux) | `curl -fsSL https://raw.githubusercontent.com/amaye15/sniff-rs/main/install.sh \| bash` | macOS arm64/x86_64, Linux x86_64/arm64 |
| Prebuilt binary (Windows) | `powershell -c "irm https://raw.githubusercontent.com/amaye15/sniff-rs/main/install.ps1 \| iex"` | Windows x86_64 (native PowerShell, no git-bash needed) |
| Homebrew | `brew tap amaye15/sniff-rs && brew trust --formula amaye15/sniff-rs/sniff-rs && brew install sniff-rs` (on Homebrew older than 7, leave out the `brew trust` step) | macOS, Linux |
| cargo-binstall | `cargo binstall sniff-rs` | macOS, Linux, Windows |
| From source (nightly required) | `cargo +nightly install --locked --git https://github.com/amaye15/sniff-rs` | anywhere Rust runs |
| Minimal stable build | `cargo install --locked --no-default-features --git https://github.com/amaye15/sniff-rs` | anywhere stable Rust runs |

The default build needs a **nightly toolchain** (`std::simd`, still
unstable). If you only have stable Rust, use the minimal-build row above
(CSV/TSV/JSON/JSONL, fixed-width, gzip) or any prebuilt binary.

Verify any install:

```bash
sniff-rs --version
sniff-rs --list-formats          # every format this binary can read
```

**Shell completions** (bash, zsh, fish, PowerShell) are built from the
help texts, so they follow every flag. The release archives hold them in
`completions/`; or print them:

```bash
source <(sniff-rs completions bash)                    # ~/.bashrc
sniff-rs completions zsh > "${fpath[1]}/_sniff-rs"     # then restart zsh
sniff-rs completions fish > ~/.config/fish/completions/sniff-rs.fish
sniff-rs completions powershell | Out-String | Invoke-Expression
```

## Quick start

```bash
sniff-rs data.csv
sniff-rs events.jsonl out.md --samples 5
sniff-rs warehouse.db - --output-format json | jq .
sniff-rs data.csv.gz                  # or .tar.gz, .zip, .xz, .bz2, ...
sniff-rs bundle.zip                   # an archive of several files: one combined dictionary
sniff-rs legacy.csv --encoding windows-1252   # or shift_jis, gbk, euc-kr, big5, ... (unnamed non-UTF-8 reads as windows-1252, with a note)
sniff-rs ./data/ --output-dir ./dictionaries/
sniff-rs diff old.json new.json
```

`sniff-rs --help` documents every flag. `CHANGELOG.md` tracks releases.

## Supported formats

Each row is one format. The first column is the `--format` name. Delta Lake
and Iceberg have no `--format` name: they are directories. "Feature" is the
Cargo feature that the format needs. "always" means every build has it. The
default build has every feature. `sniff-rs --list-formats` prints this
table for the binary you run, and `--output-format json` makes it
machine-readable.

| Format | Detected from | Feature |
|---|---|---|
| `csv` | `.csv`, `.psv`, `.tab` | always |
| `tsv` | `.tsv` | always |
| `json` | `.json`, `.jsonl`, `.ndjson`, `.ldjson`, `.jsonlines` | always |
| `parquet` | `.parquet`, `.pqt`, `.parq` | `parquet` |
| `arrow` | `.arrow`, `.feather`, `.arrows` | `parquet` |
| `avro` | `.avro` | `avro` |
| `xlsx` | `.xlsx`, `.xlsm`, `.xltx`, `.xltm`, `.xlam`, `.xls`, `.xlsb`, `.ods` | `xlsx` |
| `sqlite` | `.db`, `.sqlite`, `.sqlite3`, `.db3`, `.s3db`, `.sl3`, `.gpkg`, `.mbtiles` | `sqlite` |
| `msgpack` | `.msgpack`, `.mp` | `msgpack` |
| `toml` | `.toml` | `toml` |
| `yaml` | `.yaml`, `.yml` | `yaml` |
| `cbor` | `.cbor` | `cbor` |
| `ini` | `.ini` | `ini` |
| `xml` | `.xml`, `.rss`, `.atom`, `.gpx`, `.kml`, `.tcx`, `.xsd`, `.xslt`, `.wsdl`, `.rdf`, `.opml`, `.xliff` | `xml` |
| `fixed-width` | `--format` only | always |
| `npy` | `.npy` | `npy` |
| `npz` | `.npz` | `npy` |
| `common-log` | `--format` only | `weblog` |
| `combined-log` | `--format` only | `weblog` |
| `syslog` | `--format` only | `syslog` |
| `syslog5424` | `--format` only | `syslog` |
| `dbase` | `.dbf` | `dbase` |
| `stata` | `.dta` | `stata` |
| `sas7bdat` | `.sas7bdat` | `sas7bdat` |
| `xport` | `.xpt`, `.xport` | `xport` |
| `spss` | `.sav`, `.zsav` | `spss` |
| `orc` | `.orc` | `orc` |
| `bson` | `.bson` | `bson` |
| `plist` | `.plist` | `plist` |
| `json5` | `.json5`, `.jsonc` | `json5` |
| `har` | `.har` | `har` |
| `geojson` | `.geojson` | `geojson` |
| `mbox` | `.mbox`, `.eml`, `.msg` | `mbox` |
| `vcard` | `.vcf` | `vcard` |
| `vcf-variants` | by content (a `.vcf` file that starts with `##fileformat=VCF`), or `--format` | always |
| `bed` | `.bed` | always |
| `gff` | `.gff`, `.gff3`, `.gtf` | always |
| `fasta` | `.fa`, `.fasta`, `.fna`, `.faa`, `.ffn`, `.frn`, `.fas`, `.fsa` | always |
| `fastq` | `.fq`, `.fastq` | always |
| `rdata` | `.rds`, `.rda`, `.rdata` | `rdata` |
| `html` | `.html`, `.htm`, `.xhtml` | `html` |
| `markdown` | `.md`, `.markdown`, `.mdown`, `.mkd` | `markdown` |
| `netcdf` | `.nc`, `.cdf`, `.netcdf` | `netcdf` |
| `hdf5` | `.h5`, `.hdf5`, `.hdf`, `.he5`, `.mat` | `hdf5` |
| `arff` | `.arff` | always |
| `sam` | `.sam` | always |
| `icalendar` | `.ics` | `icalendar` |
| `ipynb` | `.ipynb` | `ipynb` |
| `pdf` | `.pdf` | `pdf` |
| `delta` | directory | `delta` |
| `iceberg` | directory | `iceberg` |

### Containers

A container wraps one file or an archive of files. A container can sit
inside another container, so `data.csv.gz` and `data.tar.gz` both work.

| Container | Detected from | Feature |
|---|---|---|
| `gzip` | `.gz`, `.gzip`, `.tgz` | always |
| `zstd` | `.zst`, `.zstd` | `zstd` |
| `zip` | `.zip` | always |
| `tar` | `.tar`, `.tgz`, `.tbz2`, `.tbz`, `.txz` | always |
| `brotli` | `.br` | `parquet` |
| `lz4` | `.lz4` | `parquet` |
| `bzip2` | `.bz2`, `.tbz2`, `.tbz` | always |
| `xz` | `.xz`, `.txz` | always |
