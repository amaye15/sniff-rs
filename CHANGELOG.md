# Changelog

All notable changes to sniff-rs are documented here. Format follows
[Keep a Changelog](https://keepachangelog.com/en/1.0.0/); versions follow
[SemVer](https://semver.org/).

## [Unreleased]

### Added
- `sniff-rs graph` reads again only what changed. Before, every cache key
  held a hash of every file name in the input, so one added, removed or
  renamed file read every file again. Now each cache entry keeps the
  hashes of the words that its text could use to name a file (at most
  8,192), and the names that those words found. A run reads a file again
  when its path, size or modified time changed. It scans a file again only
  when a new file has a name whose last word is one of its words (or the
  entry has too many words to keep, and the names changed). A removed
  file needs no scan: its references are dropped. A content hash for
  `duplicate_of` is added to an entry without a read of the content.
  - A run with the cache prints one more line to stderr:
    `cache: R reused, S re-scanned for new names, N read`.
  - A file that a reader looks for beside its input (the `-wal` log of a
    SQLite database, the `.dbt` or `.fpt` memo file of a dBASE table) and
    every file in a Delta Lake or Iceberg table folder are part of the
    cache entry now. Before, a change to them (other than a new or removed
    name) did not read the input again, so a cached run could keep an old
    result.
  - The cache format is 8. An older cache is read again, never misread. An
    entry starts with a checksum line, so a damaged entry is read again.
  - The links, the communities and the report are made from the whole
    graph each time, as before.
- `sniff-rs graph DIR OUT --watch [--interval SECS]`: build, then look at
  the input every 2 seconds (0.5 to 3600), with the walk and ignore rules
  of the build, and build again with the cache when a file was added,
  changed or removed and the listing then held still for one interval.
  Each build prints one line (the time, the files changed, the cache line,
  the node and link counts, the time it took). A failed build prints its
  error, and the watch goes on. The output folder is not watched. Ctrl-C
  stops it. Not with OUTPUT_DIR `-`.
- `sniff-rs graph hook install|uninstall [DIR] [OUT] [--dry-run]`: a marked
  block (`# sniff-rs:begin` ... `# sniff-rs:end`) in the `post-commit`,
  `post-merge` and `post-checkout` hooks that runs `sniff-rs graph DIR OUT`
  in the background with `nohup` (output in `OUT/hook.log`). The hooks
  folder comes from `git rev-parse --git-path hooks`, so `core.hooksPath`
  and linked worktrees apply. A missing hook is made; an existing shell
  hook gets the block at its end; a hook that is not a shell script is
  refused. `post-checkout` runs only after a branch checkout. The block
  runs `sniff-rs` by name; when it is not on the PATH, it writes one line
  to `OUT/hook.log`. It never makes git fail. `uninstall` removes the block
  and deletes a hook that held nothing else. A folder named `hook` is
  graphed as `./hook`. The block makes OUT before the first build, so
  `sniff-rs graph` (and `graph merge`) now also write into a folder that
  holds only a file named `hook.log`.
- `sniff-rs graph` and `graph merge` write each output file (`graph.json`,
  `GRAPH_REPORT.md`, `unlinked.json`, the exports, the notes of the
  Obsidian vault, the marker file) to a temporary name in the same folder
  (`.sniff-rs-tmp-<process id>-<name>`) and rename it. A reader never sees
  half a file. A run removes such temporary files that a stopped run left
  (those of its own process, and those that nothing wrote for 10 minutes).
- `sniff-rs graph` skips the files that `.gitignore` files ignore, as git
  does (gitignore(5)). It reads each `.gitignore` in the input. When the
  input is in a git work tree, it also reads each `.gitignore` above the
  input up to the root of the work tree, and `.git/info/exclude`. The root
  is the nearest folder above the input that holds `.git`; git itself is
  not run. A `.sniff-rs-ignore` file in the input has the same syntax, and
  in one folder its lines come after those of `.gitignore`, so they win.
  An ignored folder is not walked, but the input folder itself always is.
  A folder below the input that holds its own `.git` starts its own rules,
  as a nested repository does in git. The rules are on by default;
  `--no-ignore` or `ignore = false` under `[graph]` in the config file
  turns them off, and the flag wins. The query commands (`explain`,
  `path`, `rank`, `search`, `neighbors`, `subgraph`, `communities`) and
  `sniff-rs mcp` (and its `rebuild` tool) apply the rules when they graph
  a directory, and take `--no-ignore` too. When every file is ignored, the
  "no files found" error says so and names `--no-ignore`. The matcher is
  hand-rolled in `src/ignore_rules.rs`, with no new dependency.
  - Output change: a graph of a folder that holds a `.gitignore` (or sits
    under one) that ignores some of its files has fewer nodes. A graph
    with no such rules is unchanged.
  - Not changed: directory profiling (`sniff-rs DIR`, `--combine`),
    `diff DIR` and `graph merge`, which reads `graph.json` files and walks
    no folder.
  - Not read: the global excludes file (`core.excludesFile`) and
    `core.ignorecase`; names must match in case.
- `sniff-rs agent init [DIR]`, `sniff-rs agent install` and
  `sniff-rs agent print`: write the `sniff-rs mcp` server entry and a short
  instruction text into the configuration of Claude Code, Cursor, Codex,
  Gemini CLI, VS Code and Windsurf. `init` writes into a project
  (`.mcp.json`, `.claude/skills/sniff-rs/SKILL.md`, `.cursor/mcp.json`,
  `.cursor/rules/sniff-rs.mdc`, a block in `AGENTS.md`,
  `.gemini/settings.json`, a block in `GEMINI.md`, `.vscode/mcp.json`, a
  block in `.github/copilot-instructions.md`). `install` writes into the
  home directory, only for an assistant whose configuration directory
  exists: the Claude Code skill and `claude mcp add --scope user` (run
  when `claude` is on `PATH`, else printed), `~/.cursor/mcp.json`, a block
  in `~/.codex/config.toml`, `~/.gemini/settings.json`, and the Windsurf
  file that its documentation now names (`~/.config/devin/mcp_config.json`).
  For VS Code it prints a `code --add-mcp` command. `--assistant`,
  `--dry-run` and `--uninstall` work with both. Each file gets one output
  line (`created`, `updated`, `unchanged`, `removed`, `kept`, `skipped`),
  and a second run changes nothing. A JSON file keeps its other keys in
  their order, gets a `.sniff-rs-backup` copy before its first rewrite,
  and gets its old bytes back from `--uninstall` when nothing else in it
  changed; a JSON file with comments is refused, not changed. A
  `SKILL.md` or Cursor rule that does not hold the current text gets a
  `.sniff-rs-backup` copy (once) before it is replaced, and
  `--uninstall` keeps an edited one and leaves the copy. `--help`, the usage text and the shell
  completions name the new command. The output of every other command is
  unchanged.
- `sniff-rs mcp [INPUT]`: a read-only Model Context Protocol server on
  standard input and output, so that an AI assistant (Claude Code, Cursor,
  Codex, Gemini CLI and others) can query the knowledge graph. Its tools
  are `search`, `explain`, `neighbors`, `path`, `subgraph`,
  `communities`, `rank` and `report`, and, over a folder, `profile_file`
  and `rebuild`. Each result holds the Markdown of the CLI command of the
  same name, and from MCP 2025-06-18 on also the command's
  `--output-format json` document as structured content. `INPUT` is a
  folder (graphed in memory on a background thread, so the server answers
  at once) or a `graph.json` (read again when it changes); the default is
  the folder in `CLAUDE_PROJECT_DIR` when that is set and not empty, else
  the current folder. The server speaks MCP 2024-11-05, 2025-03-26,
  2025-06-18 and 2025-11-25 (with the `initialize` handshake) and
  2026-07-28 (with `server/discover` and the revision in each request).
  It is hand-rolled on the crate's own JSON code, with no new dependency.
  `profile_file` refuses a path that leads out of the folder, symlinks
  included. The README section "Use it from an AI assistant (MCP)" has the
  registration for each assistant. `--help`, the usage text and the shell
  completions name the new command. The output of every other command is
  unchanged.

### Changed
- The Homebrew formula is published by `.github/workflows/homebrew.yml`,
  which the release workflow calls and which can also run by hand for an
  existing release. It pushes to the tap with an SSH deploy key that can
  write only to the tap repository.
- The build, test, CI and release tooling no longer uses Python. The
  Homebrew formula is rendered by `xtask homebrew` (a Rust subcommand of
  `tools/xtask`). The benchmark data files and the scale inputs come from
  two Rust crates, `tools/gen_bench_fixtures` and `tools/gen_scale`. Six
  integration tests build their fixtures in Rust, with dev-dependencies
  only (the new one is `flate2`). CI installs no Python. The shipped binary
  and its output are unchanged: `xtask compare` reports no difference on
  any fixture.
- The vector files and the fixture folders that Python scripts made now
  come from a new Rust crate, `tools/oracles`. Each generator draws the
  inputs that the Python script drew and takes the answers from an
  independent Rust library (`regex`, `mail-parser`, `sqlparser`, the Ruff
  parser, `tree-sitter` and others, or real PostgreSQL and MySQL servers).
  Thirteen Python scripts are deleted. Four vector files are byte for byte
  what they were. `sql_table_vectors.jsonl` has 48 other statements (the
  48 that `sqlparser`, PostgreSQL and MySQL all reject), and
  `people_vectors.jsonl` and `ddl_vectors.jsonl` are drawn again. The CI
  `tools` job runs `fmt`, `clippy` and the tests of the crate. The shipped
  binary and its output are unchanged.
- The twenty `tools/check_*.py` oracles of the graph features are now
  checks in `tools/oracles` (`renames-check`, `versions-check`,
  `unlinked-check`, `cjk-check`, `columns-check`, `uses-column-check`,
  `derived-check`, `git-check`, `exports-check`, `eml-check`,
  `msg-check`, `people-check`, `formula-refs-check`, `queries-check`,
  `export-formats-check`, `geotime-check`, `images-check`, `audio-check`,
  `doc-text-check` and `live-db-check`). Each check draws the inputs of
  its script, and takes the expected answer from an independent Rust
  library (`csv`, `sqlparser`, the Ruff parser, `mail-parser`, `ical`,
  `rusqlite` with FTS5, `petgraph`, `jsonschema`, `calamine`, `lofty`,
  `png`, `zune-jpeg`, `image_hasher` and others) or from a real program
  (`git`, LibreOffice, PostgreSQL and MySQL servers). The twenty Python
  scripts are deleted. At the end the only `.py` files in the repository
  are the test inputs of the Python code reader. The shipped binary and
  its output are unchanged. Only comments in `src/` and `examples/` name
  the new checks.

### Fixed
- `brew install` works. The tap repository did not exist, and the formula
  installed from a path that the archive does not have ("Empty
  installation"). The formula now also installs the bash, zsh and fish
  completions. Homebrew 7 and later need `brew trust --formula
  amaye15/sniff-rs/sniff-rs` before the install; the README says so.
- README lists every format. A new "Supported formats" section has one row
  for each format and each container, and the opening paragraph names the
  formats that were missing. Two unit tests
  (`readme_lists_every_catalog_format` and
  `readme_lists_every_catalog_container`) fail when a row is missing or
  has no matching catalog entry.
- The `parquet`, `cjk`, `sas7bdat` and `markdown` features each build alone
  with no dead-code warning. An item that only other features use is now
  compiled only with those features.
- Hostile-input fuzzing of the graph parsers (phase 0c,
  `docs/history/34-graph-parser-fuzzing.md`) found these problems. Each
  fix has a regression test with the input that failed:
  - An Outlook `.msg` file with a directory entry whose name length is over
    64 bytes, or odd, made sniff-rs panic. Such an entry is now an unused
    slot.
  - A compound file (`.msg`, `.xls`) whose sector chain comes back
    to a sector was read again for each entry of the FAT, up to 256 GiB from
    a 2 MiB file. A chain that loops is now an error.
  - A compound file whose DIFAT chain points to itself, with a count of 4
    billion, was read 4 billion times. A loop is now an error.
  - A compound file that lists one FAT sector many times built a FAT of
    that sector times the count. A FAT sector listed twice is now an error.
  - A string literal with a long run of `\u{` took time that grew with the
    square of its length, in every code language that the graph reads.
  - A long run of adjacent string literals (`"a" "b" "c" ...`) took time
    that grew with the square of the run.
  - SQL text with many `{{` and no `}}`, or many `{%` and no `{{`, took time
    that grew with the square of the text.
  - A `.sniff-rs.toml` identifier pattern with nested repeats of an empty
    group (`((?:){100}){100}` and deeper) did not finish compiling.
  - An identifier pattern such as `a*b|a` made the search of a long text
    take time that grew with the square of the text. A search now stops
    after 16 passes of the pattern over the text, and keeps the matches it
    found.
  - A spreadsheet formula that holds `#[` made the graph loop for ever.
  - Code with many open brackets before a long string, nested bare
    parentheses that hold strings (`("a" ("a" ...`), nested `Path(...)`
    calls, a long dotted call (`a.a.a...a(`), or many `Path(x].open(` with
    no `)` after them took time that grew with the square of the input
    (for example 46 s for 200,000 dotted parts, now 1 s). The results are
    the same.
  - A JPEG whose header asks for far more blocks than its data holds, or
    that holds many empty scans, was decoded from zero bits to the end:
    seconds to minutes for a file of a few KB. The image hash now stops
    after a number of such blocks that grows with the data, and the
    picture has no hash. A JPEG whose DC values overflow no longer panics
    in a debug build.
  - A PNG whose zlib stream goes on after the picture was inflated to the
    end, up to about 1,000 bytes for each byte of the file. The image hash
    now stops at the last row, and keeps the picture.
  - A large identifier pattern made each search allocate buffers of the
    size of the pattern, once for each match. A search of a text now
    allocates them once.
  - An EPUB whose spine names one chapter many times read and kept that
    chapter each time. Each chapter is now read once (a valid spine names
    an item once), and the spine finds its items through a map.
- Outlook `.msg`: a person whose display name is an email address, and who
  has no SMTP address in the file, keeps that address in `To`, `Cc`, `Bcc`
  and `From`. Before, the header held the address as a quoted name, and the
  mail reader dropped it. The sender is now the first of the sender and the
  represented sender that has an address. An empty SMTP address stream no
  longer hides the next address property. A recipient with no other address
  takes the address in its display text (0x5FF6).

## [0.1.0] - 2026-10-11

First release. The sections below are everything in it: CSV/TSV/JSON/JSONL
plus 45+ optional formats, Markdown / rich JSON / JSON-Schema / SQL output,
`diff`, directory batch mode, Delta Lake and Iceberg tables, and the
knowledge graph with its query commands.

### Added
- `sniff-rs completions <bash|zsh|fish|powershell>` prints a shell
  completion script. The flags come from each command's own help text, so
  a completion offers exactly what `--help` shows; the values of
  `--output-format`, `--format`, `--encoding`, `--relation` and a few more
  are completed too. The release archives carry the four scripts in
  `completions/`, and the release smoke test now also runs `graph`,
  `search` and `completions` on every shipped binary.
- `search`, `neighbors`, `subgraph`, `communities` and `rank` accept the
  folder `sniff-rs graph` wrote (the one with `graph.json` in it), not only
  the `graph.json`; before, that folder was graphed again, outputs included.
- The main `--help` lists the `search`, `neighbors`, `subgraph`,
  `communities` and `completions` commands.
- `sniff-rs search`, `neighbors`, `subgraph` and `communities` query a
  knowledge graph (a directory or a `graph.json`). `search` ranks nodes by
  words with BM25 as SQLite FTS5 computes it (weighted fields, `word*`
  prefixes, character pairs for Chinese, Japanese and other scripts written
  without spaces); `neighbors` lists the nodes within 1 to 6 links with the
  links that reach them; `subgraph` cuts the part around chosen nodes and
  communities out as a graph of its own (`graph.json`, a report, or any
  export); `communities` reports size, composition, hubs, words, cohesion,
  linked communities and the modularity of the split. Checked against FTS5,
  networkx and the graph JSON Schema.
- `sniff-rs graph --export` also writes `graph.sqlite` (a database written
  without a library: nodes, links, evidence, communities and a `link_names`
  view), `graph.gexf` (Gephi), `graph.jsonld` (RDF) and `graph.mmd` (a Mermaid
  diagram of the 120 most connected nodes). Checked by SQLite's own integrity
  check, networkx, rdflib and the Mermaid parser.
- `sniff-rs graph --geo` and `--timeline` (off by default; also `geo`, `geo_cell`
  and `timeline` in the config file): files about the same coarse place or the
  same day are linked through a `place:` or `day:` node (`near`). A position is
  kept only as the centre of a grid cell (`--geo-cell`, default 0.1 degree, about
  11 km) and a time only as a day, so no exact place or moment is ever in the
  graph or its cache. Places come from the GPS in photos (EXIF and XMP), the
  points of GPX, TCX, KML and GeoJSON files, latitude and longitude columns that
  stay within a degree, and `lat,lon` columns; days from when a photo was taken,
  the `Date` of mail, calendar events, and when a PDF or an office document
  was created. Checked against Pillow, `mailbox`/`email`, pikepdf, openpyxl and
  the XML and JSON parsers, with exact decimal arithmetic.
- `sniff-rs graph` reads more of what files are: `looks_like` links two
  PNG or JPEG pictures that are the same picture resized, recompressed or saved
  again (a 64-bit perceptual hash; a PNG is decoded in full in any colour type
  and bit depth, interlaced or not, a JPEG only as far as its DC coefficients,
  baseline or progressive), the artist, composer and album in the tags of MP3
  (ID3v1, v2.2, v2.3, v2.4), M4A, FLAC, Ogg Vorbis and Opus files become
  `metadata` links, and Chinese, Japanese, Korean, Thai and other scripts
  written without spaces now count in `similar_to` (character pairs; a long
  paragraph with no spaces is text, not a blob). `--unlinked-report` writes
  `unlinked.json` for the files nothing links to: why, what is in them, the
  files that come close, and a link to fill in for `--links` or `graph merge`.
  Checked against Pillow, pypng, mutagen, `imagehash` and ffmpeg-made files.
- `sniff-rs graph` lineage: `derived_from` (what a script or SQL statement
  writes, to what it reads; per statement for SQL, per script for Python and
  the other languages; a dbt model to the models and sources it names),
  `version_of` (a file to the older one of its series, from `v2`/`version 5`,
  dates in three shapes, and `draft`/`final` marks; newer to older) and
  `exported_from` (a flat file to the database table it came from: the same
  columns and the values found in the table, or, for a schema with no values,
  a file named for the table). Checked against `sqlglot` and `ast`
  (153 derived pairs), scripted version series (1,100 links) and scripted
  SQLite exports (119 links).
- `sniff-rs graph` reads more: `.eml` and Outlook `.msg` messages (as
  one-message mailboxes, with `--people` too), the tables and declared keys
  of a `.sql` script (`CREATE TABLE`, `pg_dump`'s `ALTER TABLE ... ADD
  CONSTRAINT`; data is skipped and a dump of any size reads in constant
  memory), the text of RTF, OpenDocument and EPUB documents (with their
  authors), and the sheets of an `.xlsx` workbook that read each other
  (`references` between sheets, and into other workbooks).
- `sniff-rs graph --git` (implies `--people`): each file's git authors as
  people ("author of N commits") and a `changes_with` link between files that
  change in the same commits. `--db <target>` reads the tables, columns and
  keys of a running PostgreSQL or MySQL database (catalog only) as a file of
  tables. Checked against `pg_dump`/`mysqldump` and the servers' catalogs,
  LibreOffice, openpyxl, `extract_msg` and scripted repositories.
- The mailbox reader takes back mboxrd quoting (`>From ` in a body).
- `sniff-rs graph --people` (or `people = true` in the config file): a
  `person` node for each address that two or more files name, or that a
  contact card holds, with `involves` (a mailbox, address book or calendar
  to the person, with role counts), `authored_by` (a document's author,
  matched by name: INFERRED for one match, AMBIGUOUS for several),
  `same_person` (AMBIGUOUS, one name behind several addresses) and
  `member_of` (a person to the organization of their address; never a
  webmail provider). Reads mbox, vCard and iCalendar. Off by default.
  Checked against Python's `email`, `mailbox`, `vobject` and `icalendar`.
- `sniff-rs graph --columns` (or `columns = true` in the config file): a node
  for each column that tables share, that a join matches under two names, or
  that a query uses, with `has_column` (a table, or the schema of identical
  tables, to the column), `type_drift` (a table whose type for it differs
  from the other tables'), `same_column` (the same thing under two names, from
  a join) and `uses_column` (a SQL file to the columns it names). Generic
  names (`id`, `name`, `date`, ...) get none. Off by default; checked against
  pandas, sqlglot and planted renames.
- Code to data links in `sniff-rs graph`: `imports` (Python, JavaScript/
  TypeScript, Rust, Java, R), `reads` and `writes` (the files and tables a
  script, notebook or SQL query reads or writes - `pd.read_csv`, `open`,
  `fs.readFile`, `File::open`, `read.csv`, `SELECT ... FROM`, `INSERT INTO`,
  dbt `ref()`), directed, with the call as evidence. A file or table no
  input file has, but two or more programs name, becomes a `path:` or
  `table:` node between them. Replaces the plain `references` link between
  the same two files. Checked against `ast`, `sqlglot` and tree-sitter on
  tens of thousands of real files.
- Graph foundations: `graph.json` carries a `version` and has a JSON Schema
  (`sniff-rs graph --schema`); every link says where it came from
  (`provenance`: absent for the tool's own, `external`, `manual`; optional
  `by`); a `related_to` relation carries links under any other name.
  `--links FILE` and `sniff-rs graph merge` add links from outside (an
  agent's, a person's) and recluster. A `.sniff-rs.toml` / `.sniff-rs.json`
  in the graphed folder holds settings, project identifier patterns
  (`[[identifier]]`, matched by a small built-in regular-expression
  engine), manual links, rejected links, aliases and ignored identifiers.
- Knowledge graph (`sniff-rs graph`), faster and richer. Files are read on a
  worker pool (`--jobs`), and each file's result is cached in
  `OUTPUT_DIR/.sniff-rs-cache` (`--no-cache`, `--cache-dir`), so a re-run
  reads only changed files; the graph is byte-identical at any job count
  and cold or warm. Candidate join pairs come from value and name indexes,
  not all pairs (2,000 tables: 52 s to 0.6 s). New relations: `duplicate_of`
  (byte-identical files), `shares_key` (two tables pointing at one owner),
  `metadata` (a shared author or organization) and, with `--folders`,
  `in_folder`. A SQLite database's declared foreign keys become joins.
  Communities get distinctive labels (folder plus the words that set them
  apart) and `--resolution` sets how fine they are.
- Graph `metadata` links also come from photos: the photographer (EXIF
  `Artist` and `XPAuthor`, XMP `dc:creator`, a PNG `Author` text) and the
  camera (`Make` and `Model`) of a JPEG, PNG, WebP or TIFF-based file, read
  from the file's own EXIF and XMP. GPS position and capture time are not
  read.
- Graph exports (`--export graphml,dot,cypher,html`, or `--output-format`
  with output `-`): GraphML, Graphviz DOT, Neo4j Cypher and a
  self-contained HTML viewer.
- `sniff-rs diff` compares two `graph.json` files: nodes and links added,
  removed or changed, link counts per relation, files that changed group.
- Graph queries take `--relation`, `--confidence`, `--min-score`;
  `explain` takes `--depth`, `path` takes `--paths` (the N best routes),
  and `rank` takes `--top` and `--sort degree|importance` and reports
  PageRank importance and cut nodes.
- NetCDF (`--features netcdf` for classic CDF-1/2/5; `--features hdf5` for
  NetCDF-4, and HDF5 and MATLAB v7.3 `.mat` files): variables become tidy
  tables, one row per grid cell, with fill values missing, packed values
  unpacked and CF times as dates (standard, `noleap`, `all_leap` and
  `360_day` calendars); NetCDF-4 reads exactly like its classic twin. HDF5 is a hand-rolled reader (both object-header and group
  styles, every chunk index, deflate/shuffle/Fletcher-32, compounds, enums,
  variable-length data); checked against xarray, netCDF4 and h5py.
- Weka ARFF (`.arff`): dense, sparse and weighted rows, quoted values and
  `?` missing, read through a streamed TSV conversion; checked against
  liac-arff and scipy. Relational attributes are refused.
- R data (`.rds`, `.rda`, `.RData`; `--features rdata`): R's XDR, native and
  text serializations (versions 2 and 3, ALTREP), as one table per saved
  object: data frames, matrices, tables, vectors and lists; factors, Dates
  and POSIXct, `integer64`, and haven/Hmisc labels read as what they are.
  Checked against pyreadr's R-written files and real package datasets.
- HTML and Markdown tables (`--features html`, `markdown`): one table per
  data `<table>` (spans expanded, entities decoded, layout tables skipped)
  or GFM pipe table; only a file that holds a table is claimed. Checked
  against lxml on Wikipedia pages and the GFM spec.
- `--encoding <name>` and byte-order-mark handling for every text format:
  UTF-8/UTF-16/UTF-32 BOMs are honored, and UTF-16/32 or any single-byte
  code page (windows-125x, ISO-8859-x, cp437/cp866, koi8, macintosh;
  `latin1` means windows-1252) can be named. Files are transcoded once, in
  front of every reader, through a temporary UTF-8 copy.
- Archive and compression wrappers beyond gzip/zstd: `.bz2`, `.xz`,
  `.zip`, `.tar`, `.tgz`/`.tar.gz`/`.tbz2`/`.txz`, `.br`, `.lz4`, peeled
  off in any nesting. An archive holding one file reads as that file (a
  directory walk skips one that holds several). bzip2 and xz/LZMA2 are hand-rolled
  and checked against CPython and the `xz` command. `--list-formats` lists
  the wrappers.
- Arrow IPC streams (`.arrows`), profiled and loadable like Feather files.
- Inline SQL (and `--load-into`) for one-to-many data: an array of
  objects - including a Parquet/ORC/Arrow map or list of structs and a
  notebook's `outputs` - becomes a child table with `_parent_row_id` and
  `_index` keys and a foreign key to the parent's `_row_id`. Values that
  mix scalars and objects, and repeated INI keys, are written too.
- SQLite `WITHOUT ROWID` tables are read (profile and SQL).
- NumPy arrays of three or more axes: one row per slice of the first axis.
- Variable and value labels appear in JSON-Schema (`description`), as SQL
  column comments, and in `diff` (`labels changed`).
- East Asian encodings behind `--features cjk` (on in `full`): Shift_JIS,
  EUC-JP, ISO-2022-JP, EUC-KR, GBK/GB18030 and Big5, as the WHATWG standard
  defines them (tables generated from `encoding_rs`, which also checks the
  decoder exhaustively in the test suite). Usable with `--encoding`, and
  read automatically from dBase code pages 932/936/949/950, SAS7BDAT,
  MBOX charsets and BIFF3-5 workbooks.
- A zip or tar archive holding several files is profiled as one combined
  dictionary (extracted to a scratch directory, tables named
  `<path>__<table>`), written next to the archive.
- `sniff-rs diff` accepts directories, naming tables the way `--combine`
  does, so a live folder diffs against a saved `--combine` dictionary.
- SQLite databases with an uncheckpointed write-ahead log are read
  (committed frames only, checksum-verified; a torn tail is ignored).
- PDF `LZWDecode` streams (both `/EarlyChange` settings) are decoded.
- Avro `duration` values render as ISO 8601 durations.
- YAML: an anchor alone on its line names the block below it.
- SAS Transport (`.xpt`, `--features xport`): versions 5 and 8/9 (long
  names, labels and formats), IBM floating point, `.`/`.A`-`.Z`/`._`
  missing values, SAS date/datetime/time formats, one table per member, and
  inline SQL. Read through a bounded buffer, so a 150 MB file profiles in
  under 4 MB of memory. Checked cell by cell against ReadStat/pyreadstat
  (and pandas, which turns a stored zero into 5.4e-79) on real NHANES files
  and 400 generated ones.
- FASTA, FASTQ and text SAM: one row per record (`id`, `description`,
  `sequence`, `length`; FASTQ adds `quality` and reads wrapped records; SAM
  has the eleven fields plus `tags`, `*` is missing). Streamed through a
  temporary TSV, recognized by extension or content, and checked against
  Biopython and pysam on their own test files.
- Genomics text formats: VCF variant calls (`vcf-variants`), BED and
  GFF3/GTF/GFF2 (`bed`, `gff`). The `#CHROM` line is the VCF header, BED and
  GFF get their standard column names, `.` is missing in VCF and GFF while a
  BED `-` strand stays a value, GFF3 `###` lines and the `##FASTA` trailer
  are skipped, and `.vcf` is told from vCard by its `##fileformat=VCF` line.
  Checked against pysam on its own test files.
- Any CSV/TSV that starts with `#` lines: the block is skipped, and a last
  `#` line shaped like the header (`# chr pos pval`) becomes the header.
  Dialect detection ignores the block.
- Text that isn't valid UTF-8 and names no encoding is no longer a hard
  error: it is read as windows-1252 with a note on stderr saying so (`--encoding`
  still wins; UTF-16/32 without a BOM and binary files still refuse).
- XML's own `<?xml encoding="...">` declaration is honored, so a
  `windows-1251` or `iso-8859-1` file reads without a flag. `.rss`,
  `.atom`, `.gpx`, `.kml`, `.tcx`, `.xsd`, `.xslt`, `.wsdl`, `.rdf`,
  `.opml` and `.xliff` are recognized as XML.
- CSV and TSV dialects are detected from the data (the data-consistency
  measure of van den Burg et al., "Wrangling Messy CSV Files by Detecting
  Row and Type Patterns", 2019): delimiter, quote and escape character, so a
  semicolon, pipe, colon or caret file, a `'`-quoted file or a
  backslash-escaped one reads without flags. `.psv` and `.tab` are CSV
  extensions now, `.txt`, `.dat` and extensionless tables are recognized by
  content, and prose in a `.txt` file still isn't taken for a table. 99.6% delimiter
  accuracy on the paper's development corpus and 98.7% on its held-out test
  set (the files that are valid UTF-8).
- Checksum-validated identifier types (the check digit is what makes them
  evidence, not shape): ISIN, CUSIP, SEDOL, FIGI, LEI, ORCID/ISNI, ISSN, CAS
  Registry Number, IMO ship number, ISO 6346 container number, US NPI, ABA
  routing number, EAN-8 and GTIN-14, plus the Crossref DOI pattern. Digit-only
  compact forms (which look like any integer) count only in a column of five
  or more values. Each gets a sized `VARCHAR` in SQL and `string` in
  JSON-Schema. Verified against python-stdnum on 6,000 valid, tampered and
  random values.
- Geometry: the WKT check is now a real grammar (collections, `Z`/`M`/`ZM`,
  `EMPTY`, exponents, `SRID=` EWKT), and hex WKB/EWKB (PostGIS exports,
  GeoParquet geometry columns) and GeoPackage geometry blobs are recognized
  by parsing the whole value. SQLite blob columns are typed from their
  bytes (GeoPackage/WKB geometry, PNG/JPEG/GIF/WebP, else `Binary`) instead
  of reading as a "constant column" of `<blob: N bytes>`. Checked against
  GEOS and GDAL on 8,500 values.

### Changed
- `explain`, `path`, `rank` and `--combine` on a dictionary propose only the
  column pairs that could join instead of comparing every pair, with
  byte-identical output: 2,000 tables 37 s to 3.2 s, a 1,476-table real
  dictionary 16 s to 1.6 s.
- A column name (or identifier kind) held by more than 512 tables pairs
  only with the table that owns it in `explain`, `path`, `rank` and
  `--combine`, as it already did in `graph`, and a note says so. Before, a
  database of 5,000 tables sharing a few key names made 3.7 million
  sibling links: 24 s, 5 GB and a 2.8 GB JSON. Now 0.8 s and 65 MB; 10,000
  tables take 1.5 s and 112 MB (were 75 s and 6.5 GB). Output for inputs
  under the bound is unchanged.
- `graph.json` is written one node and one link at a time, and read back
  in two passes that skip what they don't need, instead of through one
  value tree. Same bytes; a 1,000,000-link graph takes 1.0 GB to build
  (was 1.65 GB) and a question about its 317 MB file 0.5 GB (was 1.35 GB).
- A Delta Lake or Iceberg table inside a directory is one table in
  directory mode, `--combine` and `graph`, instead of a pile of its data
  files.

### Fixed
- `sniff-rs communities` could print a different modularity in the last
  digits on each run (a hash-order sum); communities are summed in order.
- A short source file with commas (`.js`, `.py`, `.rs`, ...) was read as a CSV table and lost its text; files with a source extension are never sniffed as tables.
- Two runs of `sniff-rs graph` on one input could write different
  `shares_key` evidence (a hash-order walk named an arbitrary owner); the
  lowest owner is named now.
- A column with a few missing values (under 0.05%) reported `missing_pct`
  `0.0`, lost its "has missing values" note, and was declared `NOT NULL` in
  SQL, so the first NULL failed the load. It now reports the real share.
- A UTF-8 byte-order mark no longer ends up inside the first YAML key or
  makes JSON, JSONL, XML, INI and vCard files fail.
- `--help` and the docs disagreed on `explain`/`path` argument order and on
  whether piped compressed input is unwrapped.
- Inline SQL loaded into a real PostgreSQL or MySQL server (found by
  loading every fixture into both): dates and times are written as ISO
  literals using the column's own detected format (`15/01/2024`,
  `Jan 15, 2024`, RFC 2822, `10:00 PM` used to be embedded as-is and were
  rejected or misread); identifiers past 63 bytes are shortened with a
  hash suffix instead of being silently truncated into duplicate columns
  (PostgreSQL) or rejected (MySQL), and trailing whitespace in a name is
  trimmed; `--load-into mysql` sets `ANSI_QUOTES`/`NO_BACKSLASH_ESCAPES`,
  uses `DATETIME(6)`/`TIME(6)`, and accepts a `mysql://` URI (the classic
  client can't read one); `--load-into` stops at the first failing
  statement (`psql` used to run on and exit 0). A non-finite float
  (`Infinity`, `NaN`) still can't be stored in a MySQL `DOUBLE` and
  fails that load.
- dBase files with a backlink after the field descriptors but not marked
  Visual FoxPro (FoxPro 2 writes these) no longer fail on phantom fields.
- Near-identical tables (same column names) now link as a star on the
  first copy instead of every copy to every other: 1,000 same-schema
  tables wrote 499,500 `duplicate_schema` relationships and JSON output
  grew quadratically (81 s at 4,000 tables, now under half a second).
- ZIP-based inputs (`.xlsx`, `.ods`, `.xlsb`, `.npz`) read Zip64
  archives, e.g. an `.npz` with more than 65,535 arrays.
- gzip/zstd input with no telling extension (an extensionless file, or
  data piped to `-`) is recognized by its magic bytes and decompressed,
  instead of reaching the readers still compressed.
- An empty `/FlateDecode` stream in a PDF no longer fails the file.

### Added
- Stata, SAS7BDAT, and SPSS variable labels become each column's
  `description`, and Stata and SPSS value labels a `value labels: 1 =
  male; 2 = female` note (SAS keeps value labels in a separate catalog
  file, which isn't read).
- Directory mode `--load-into postgres:...`/`mysql:...` (or a connection
  URI) creates one database per file, named from its path
  (`sub/types.csv` becomes `<prefix>_sub_types_csv`); an existing
  database is an error, never reused.
- PDF right-to-left (Hebrew/Arabic) lines read in logical order, and
  vertical text reads down its columns (stacked glyphs and `Identity-V`
  fonts).
- `.xls` reads Excel 5.0/95 (BIFF5/7) workbooks and bare BIFF3/BIFF4
  worksheets, not just BIFF8.
- Directory mode profiles files in parallel (`--jobs N`, default: CPU
  cores); output and progress lines stay in walk order, identical to a
  sequential run.
- PDF: filled-in AcroForm field values become a `<file>_form` table and
  comment/note annotation text an `annotations` column, including in
  encrypted files.
- `--output-format sql --sql-mode inline` and `--load-into` work on PDF
  (pages and form) and Jupyter notebooks.
- ORC Struct/List/Map/Union columns are decoded and flattened into
  sub-columns instead of placeholder notes, in profiling and inline SQL.
- `--output-format sql` (inline and staging) and `--load-into` work on
  Delta Lake and Iceberg tables.
- Delta deletion vectors (inline and file-backed) are applied instead of
  refusing the table.
- Delta and Iceberg flatten nested struct/list/map columns into
  sub-columns; Iceberg applies equality deletes and follows renamed
  columns by field id.
- MBOX decodes MIME: RFC 2047 header words, base64/quoted-printable
  bodies in their declared charset, the plain-text part of multipart
  messages, and an `attachments` column of file names.
- Stata `strL` long strings resolve to their text (releases 117-119)
  instead of a placeholder.
- dBase memo fields read from their `.dbt`/`.fpt` file (dBase III/IV,
  FoxPro, Visual FoxPro) instead of refusing the file.
- dBase and SAS7BDAT decode legacy single-byte code pages (DOS, Windows,
  ISO-8859, KOI8, Mac) instead of refusing them; double-byte East Asian
  encodings still refuse.
- JSON5 reads the full 1.0.0 grammar: hex, signed, and leading/trailing-dot
  numbers, `Infinity`/`NaN`, `\x`/`\v`/`\0` escapes, Unicode identifier
  keys, and Unicode whitespace.
- YAML aliases (`*name`) and merge keys (`<<`) resolve, with an
  expansion cap against alias bombs; they used to be a parse error.
- `sniff-rs diff` accepts `-` for one side (stdin), with `--format` for
  that side when its format can't be sniffed.
- `rank` gains three graph measures per table: `reference_rank`
  (weighted PageRank along references, 1.0 = average - high for the
  tables everything ultimately points at), `area` (a Louvain modularity
  subject area inside a community, with a new top-level `areas` array
  and a "Subject areas" Markdown section when a community splits), and
  `articulation` (every join path between some other pair of tables runs
  through it). `rank` also computes components once instead of per row.
- A reference that runs to both a hub and a table that itself references
  that hub (`trip.station_id` to `station` and to `status.station_id`)
  now reads `shared_reference` for the derived hop.
- Relationship tiers: `declared` (SQLite `REFERENCES`/`FOREIGN KEY`
  constraints, surfaced per column as `references` and turned into edges
  with probability 1), `discovered` (inclusion dependencies measured on a
  new bounded per-column `value_sketch`), and `probable` (a
  Fellegi-Sunter model over name, type and value comparisons, fitted on
  834 declared foreign keys). Edges gain a `probability` field; bridges
  below 0.5 are dropped.
- Composite foreign keys stay whole: each column of a multi-column
  `FOREIGN KEY` carries the full key in its `references` entry
  (`"composite": [["o", "order_id"], ["l", "line_no"]]`), and its edge's
  evidence says to join on every pair. `explain` also lists a column's
  declared self-references (`staff.manager -> staff.id`), which have no
  edge since the graph links tables; its JSON gains `self_references`.
- PDF page-text reader (`--features pdf`, in `full`): one record per page
  (`page_number`, `text`). Hand-rolled, pure `std` - xref tables/streams
  with `/Prev` chains (plus bare-trailer files via index rebuild), object
  streams, FlateDecode (+ASCII85/ASCIIHex/RunLength, stacked),
  WinAnsi/MacRoman/Differences/ToUnicode font decoding, `%PDF-` content
  sniffing. LZWDecode is a clean refusal; text no font mapping covers
  reads as U+FFFD, disclosed in the column's notes, never guessed.
- PDF decryption with an empty user password, across every Standard
  Security Handler revision (RC4, AES-128, AES-256 `/R` 5 and 6);
  a real user password is a clean refusal.
- PDF text from Form XObjects (`/Do`), and from a FlateDecode stream
  truncated mid-block (everything before the cut is kept).
- PDF fonts: each font's implicit built-in encoding - an embedded Type 1
  or CFF program's own encoding vector, or StandardEncoding for a
  nonsymbolic font - so symbolic embedded fonts decode instead of
  refusing; glyph names resolve through Adobe's full Glyph List plus
  lcdf-typetools' TeX extensions and the AGL spec's `_` ligature rule.
- PDF `text` column notes disclose lossy decoding: fonts and codes that
  read as U+FFFD (with the first reason), and Form XObjects skipped
  because their content couldn't be parsed.
- PDF marked-content `/ActualText` (inline or from `/Resources
  /Properties`) replaces the text of the glyphs it covers: Chrome's
  ligatures; InDesign's small caps, soft hyphens, and tabs. ActualText
  holding U+FFFD is ignored, so the tab-leader dots it covers stay.

- `sniff-rs graph <DIR>`: a knowledge graph across every file and data
  type. Files (and tables, and identifiers two or more files share) are
  nodes; links are joins measured by value overlap, shared schemas,
  shared identifiers (emails, domains, URLs, DOIs, ISBNs, UUIDs, IPs,
  VINs, IBANs, course codes, reference numbers, masked card numbers),
  file references, TF-IDF-similar wording, and shared name stems - each
  EXTRACTED / INFERRED / AMBIGUOUS with evidence. Louvain communities.
  Writes graphify-style `graph.json` and `GRAPH_REPORT.md`, and with
  `--obsidian` an Obsidian vault. Word and PowerPoint text, plain text,
  HTML, and source files are read for links; images and other binaries
  are nodes too.
- `explain`/`path`/`rank` accept a directory or a `graph.json` and then
  query the knowledge graph's nodes.

### Fixed
- Directory walks skip folders `sniff-rs graph` generated, so a graph
  or vault inside its own input is never profiled as data.
- PDF: a font selected inside `q ... Q` no longer leaks past `Q`; Form
  XObject fonts no longer collide across pages; Identity-H codes decode at
  their real two-byte width; `/Differences [255 /a /b]` degrades that
  font instead of panicking; an unknown glyph name only costs the codes a
  page actually shows; `propersubset`/`propersuperset` map to U+2282/3.
- PDF text expands `ﬁ`-style presentation-form ligatures to letters
  (Unicode's own NFKC mapping).
- PDF: TeX/Symbol extensible-delimiter pieces (`bracketlefttp`, ...) read
  as their Unicode 3.2 characters (U+239B-U+23AD and kin) instead of
  U+FFFD.
- PDF: the `"` operator's string is no longer dropped.
- PDF: unembedded standard Symbol and ZapfDingbats fonts use their
  published built-in encodings (AcroForm checkboxes read as ✔), and
  ZapfDingbats glyph names (`a20`) resolve in a ZapfDingbats font.

### Changed
- Plain `--output-format sql` (inline by default) falls back to staging
  when a column is an array of objects, instead of failing; an explicit
  `--sql-mode inline` or `--load-into` still errors.
- Relationship probabilities refitted after correcting the benchmark:
  Spider leaves 15 of its `baseball_1` (Lahman) keys undeclared, which had
  pushed an exact key name owned by a table named for it, outside that
  table's first column (`category.business_id -> business.business_id`),
  down to 0.46 - under the threshold. Those links now score about 0.81
  and are kept (Spider F1 0.811 -> 0.815 on its own labels, 0.813 ->
  0.828 with baseball corrected; the three real databases unchanged).
- Relationship `confidence` is now `declared`/`discovered`/`probable`,
  replacing `extracted`/`inferred`. Column JSON gains `references` and
  `value_sketch` (appended last).
- PDF: word and line breaks come from where glyphs are drawn - text,
  line and transformation matrices, Form `/Matrix`, `TJ` offsets, and
  glyph widths (`/Widths`, `/W`, or Core 14 metrics) - instead of which
  operator drew them. Files matching PDFium word for word: 218 to 446 of
  607. Runs of space glyphs collapse to one; text is otherwise unchanged.
- PDF: a font or code with no Unicode mapping now reads as U+FFFD with a
  disclosure note instead of failing the whole file (18 real files that
  used to be refused now read; structural errors still refuse).
- Default build is now every format plus SIMD (`default = ["full"]`).
  A plain build requires a nightly toolchain; `--no-default-features`
  gives a minimal stable-compatible build (CSV/TSV/JSON/JSONL,
  fixed-width, gzip, no SIMD).
- Zero runtime dependencies: every format reader is hand-rolled pure
  `std`. Former third-party crates remain only as dev-only
  cross-verification oracles.
