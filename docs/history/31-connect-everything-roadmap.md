## Connect-everything roadmap (the graph as something you add to)

A ten-phase plan (kept in project memory as `graph_roadmap_plan`) to make
`sniff-rs graph` connect everything and let outside knowledge in. Each
phase is its own branch, checked against an independent oracle, and
disclosed where it stops. Decisions taken without being asked, with the
reason: the default build stays nightly (a recorded project decision,
`af7abbe`; prebuilt binaries are the answer for users, phase 10); phase 5
shells out to `git`/`psql`/`mysql` like `--load-into` already does; names in
prose are found only behind a flag, as AMBIGUOUS; GPS is opt-in and coarse;
the external-links shape is `{source, target, relation, confidence,
evidence, by}`.

### Phase 1: foundations - versioned output, config file, links from outside, merge

- **`graph.json` has a `graph.version`** (1) and a JSON Schema
  (`src/graph.schema.json`, printed by `sniff-rs graph --schema`). A file
  with no version reads as 1; a newer version is refused with the version
  named. Fields may be added within a version. Checked three ways: a
  Rust-side checker (`graph_json_follows_its_json_schema`, which also fails
  on a deliberately broken graph), a test that every `Relation` is in the
  schema's enum, and Python `jsonschema` (Draft7) on graphs from fixtures,
  a config run and a merge.
- **Provenance.** Every link says where it came from: absent means this
  tool read it out of the files; `external` (`--links`, `graph merge`) and
  `manual` (a `[[link]]` in the config file) are named, with an optional
  `by` (who asserted it). A new relation, `related_to`, carries a link
  under a name this tool has no relation for (the name is its `label`; a
  link named for a known relation keeps that relation). An outside link that
  duplicates one the tool found strengthens it (strongest confidence, all
  the evidence) instead of doubling it.
- **`--links FILE`** (repeatable) adds `{"nodes": [...], "links": [...]}`
  (or a bare array of links) before communities are found, so an outside
  link can pull its ends into one community. A node is named by relative
  path, `file#table`, `kind:value`, a unique label, or a unique file name;
  a `kind:value` that names nothing becomes an entity node (`concept:churn`),
  any other unknown endpoint is an error naming all of them.
- **`sniff-rs graph merge <GRAPH>... -o DIR`** combines graph.json files
  (or directories holding one) and links files: nodes by id, links by their
  two ends, relation and label (the first graph's orientation kept, so
  merging a graph with itself is a no-op), then reclusters. `--by NAME`
  credits unattributed links. This is the way an agent adds what it knows
  without a model inside the tool: write links, merge, query.
- **`.sniff-rs.toml` / `.sniff-rs.json`** in a graphed directory (or
  `--config FILE`), read by `graph` and by `explain`/`path`/`rank` over a
  directory, so every command sees the same graph. Keys: `[graph]` (the
  flags; a flag wins), `[[identifier]]` (a project's own identifier kind
  from a pattern), `[[link]]`, `[[reject]]` (rule out an extracted link, by
  glob and relation), `[[alias]]` (two identifiers are one), `[ignore]`
  entities. An unknown key, a bad value or a bad pattern is an error that
  names the file and the entry. The file is never read as data. TOML needs
  `--features toml`; JSON always works.
- **Custom identifiers need a regex engine and this project has none, so
  `regex_lite` is one** (a Pike VM, leftmost-first like Perl and Python,
  linear time whatever the pattern - 50,000 `a`s against `(a*)*b` is
  instant; classes, groups, alternation, `* + ? {n,m}` and lazy forms,
  `\d \w \s \b`, `^ $`, `(?i)`; no backreferences or lookaround; ASCII
  classes). Verified against Python's `re` on 3,000 generated pattern/text
  pairs (`tests/fixtures/regex_vectors.jsonl`, made by
  `tools/gen_regex_vectors.py`; 1,938 with matches), which found one real
  bug (a failed assertion at the first position ended the search). A match
  is an `EntityKind::Custom` entity (a registry of names; EXTRACTED, since
  a rule matched it) and goes through the same `mentions` linking as any
  built-in. The per-file cache key now includes the identifier rules.
- **Found on the way:** `shares_key` evidence named an arbitrary hub when
  two owners qualified (a `HashMap` walk), so two runs could write
  different `graph.json`; it is ordered now, with a test that fails under a
  `HashMap`. Checked on the real corpus (aggregate): the graph is identical
  to the previous build apart from that and the new `version` field.

### Phase 2: code to data - imports, reads, writes (`code_facts`)

A script that reads `sales.csv`, a query that selects from `sales`, and a
module that imports another are connected to that data, and none of it is
in the data. Three directed relations carry it: `imports` (a source file to
the file it imports), `reads` and `writes` (a program, notebook or query to
the file or table it reads or writes). They replace the plain `references`
link between the same two files (`link_references` takes the pairs
`link_code` already typed), so nothing is said twice.

**How it reads.** `mod code_facts` is a lexer per language family plus a
small call engine, not a parser. The lexer skips comments and finds string
literals (Python prefixes, triple quotes, line continuations and implicit
concatenation; JS template literals and regex literals; Rust raw strings,
nested block comments and `r#ident`; Java text blocks; Go raw strings; R
backticks). The engine keeps a stack of the calls and brackets a literal
sits in, with each string's argument index and `name=` keyword: a string is
a path when it is a direct argument of a call in a per-language table
(`pd.read_csv`, `df.to_csv`, `open` - its mode is the second positional or
`mode=` - `fs.readFile`, `File::open`, `include_str!`, `os.Open`,
`new FileReader`, `read.csv`, `ggsave`, ...) and looks like a path. A
string inside a list, dict or object literal is not. `os.path.join`,
`Path(...)`, `path.join`, `Paths.get`, `file.path`, `filepath.Join` join
their string arguments (`data/raw/x.csv`); a path nothing consumes
(`p = Path("x.csv")`) is left to the plain references; keyword options
(`encoding`, `sep`, `mode`, ...) never name files. `.ipynb` files read their
code cells (IPython `%magic` and `!shell` lines dropped; R kernels too).
Imports: Python statements resolved against the importer's directory, its
ancestors (a source root) and relative dots, submodules of `from x import y`
included; JS/TS relative specifiers with extensions, `index`, and TypeScript's
`.js` naming a `.ts` file; Rust `mod x;` (also inside `cfg_if!`); Java
`import a.b.C` by path suffix; R `source()`. Facts are cached per file
(`CACHE_FORMAT` 2).

**SQL** (`.sql` files and SQL-looking strings in other code, dbt's
`{{ ref() }}` and `{{ source() }}`): `FROM`/`JOIN`/comma lists (including
parenthesized join lists and `USING`) read; `INSERT INTO`, `UPDATE`,
`DELETE FROM`, `CREATE TABLE|VIEW`, `DROP`, `ALTER`, `TRUNCATE`,
`SELECT ... INTO` write. CTE names, `EXTRACT/TRIM/SUBSTRING ... FROM`,
table functions, `GRANT`/`REVOKE` and comments are not tables. A name
resolves to a data table (a CSV's stem, a SQLite or Excel table) first;
a dbt `ref` to the model file; otherwise it is a node.

**What links, and how sure.** A path resolves next to the program, then from
the input root, then by the end of the path or the bare name (several
candidates: AMBIGUOUS, up to five; a wildcard or a `{placeholder}` keeps only
the clean tail). A relative import is EXTRACTED; a Python import found only
at an ancestor directory is INFERRED. A path or table that no input file has
but two or more code files name becomes a `path:` or `table:` node (INFERRED)
between them, so the script that writes `clean.csv` and the one that reads
it connect though the file is not there; one file alone makes no node.

**Also changed.** A file with a source extension (`is_source_extension`) is
never sniffed as a table by its commas (a short `.js` file used to profile as
a two-column CSV and lose its text). An import specifier is not matched as a
file name by the generic reference scanner (`./lib/math.js` no longer links
the TypeScript importer to an unrelated `web/lib/math.js`).

**Verified** against independent parsers, each with its generator in `tools/`:
Python imports against `ast` on 22,209 standard-library and site-packages
files (0 differences); Python reads and writes against `ast` on the same
files (22,210, 0 differences) and on 5,180 generated programs (nesting,
keywords, f-strings, comments, docstrings, adjacent literals) plus 668
committed; SQL tables against `sqlglot` on 1,500 committed and 6,000 more
generated statements and 2,003 real PostgreSQL statements (0 differences);
JavaScript, Rust, Java and Go imports and accesses against tree-sitter on
31,526 files (`mod` declarations, `import`/`require`, `include_str!`,
`File::open`, `fs.readFile`, ...; 0 differences, after reading by hand the
11 calls inside Rust macro arguments that tree-sitter does not parse and
this reads). Running them found real bugs: `from . import x` read `import`
as a module name; `open("a", encoding="ascii")` counted as a write (any
second string was taken for the mode); a `(` grouping hid its strings;
adjacent literals were two paths; `\u00e9` escapes; comma-joined and
parenthesized table lists; `r#gen` raw identifiers; a `Path.open("w")` mode.
Graph output on the fixture tree and on the 1,340-file real corpus differs
from before only by the new relations and the `references` links they
replaced (corpus: +23 `reads`, +7 `writes`, 4 `path:` and 4 `table:` nodes,
no change in run time or memory). Test: `graph_links_code_to_the_data_it_imports_reads_and_writes`
on `tests/fixtures/edge_graph_code`.

**Disclosed.** R has no independent parser oracle here (its tables are
checked by hand-written cases only); the oracle for Rust accesses cannot see
inside macro arguments. A path built in a variable first (`p = DIR + name;
read_csv(p)`), `import *`, packages outside the input, `require` of a
computed name, a Go package import, C/C++ includes and Java classpath
resources are not followed. A path joined across a `/` operator
(`Path("data") / "x.csv"`) or a method on a path variable (`d.join("x")`)
names only its last part. Table names resolve by their last part, so
`schema.orders` and `other.orders` both mean a table `orders`. A program that
reads a name through a wrapper (`load(name)`) is not a read.

### Phase 3: column nodes (`--columns`)

Joins link tables; they do not say which *column* ties them, which tables
hold `customer_id`, or that one of them holds it as text. `sniff-rs graph
--columns` (or `columns = true` under `[graph]` in the config file) adds a
node per column that two or more tables share, that a join matches under
two names, or that a query uses. Off by default: it adds a few hundred
nodes and a few thousand links to a large input, and without the flag the
graph is byte-identical to before (checked on the fixture tree and the
1,340-file corpus).

A column is named by `canon_name` (`CustomerID`, `customer id` and
`customer_id` are one node `column:customer_id`; its label is the most used
spelling). Generic names get no node: surrogate ids (`id`, `index`, `pk`),
positional names (`col_3`, `unnamed_0`), and the attributes nearly every
table has (`name`, `date`, `status`, `created_at`, `description`, ...,
`generic_column`). A name in more than 200 tables is dropped as noise.

- **`has_column`** (directed, structural, weight 0.5): a table to the column.
  Tables of a near-duplicate schema group (`has_schema`) that all have the
  column link once, from the schema node, so twelve monthly exports are one
  holder, not twelve.
- **`type_drift`** (directed, derived: left out of degree counts): a table
  whose type for the column differs from the one most other tables have
  ("`customer_id` is String here, i64 in 5 other tables"). A category column
  and a `mixed(...)` one vote for nothing; a tie makes no link (the node
  carries `drift: true` and a `types` count either way).
- **`same_column`**: two column nodes a join matched under different names -
  a value-overlap or foreign-key-naming join (`customers.email` and
  `shipments.contact_email`) or a declared SQLite foreign key between
  differently named columns. Evidence is the join's.
- **`uses_column`** (directed, INFERRED): a SQL file, or code holding SQL
  strings, to a column of a table it reads or writes that its SQL names
  (`code_facts` keeps the SQL's possible column words; the linker keeps those
  that are columns of the tables `link_code` resolved).

Louvain sees the new links at low weight (`has_column` 0.5, `type_drift`
0.1, `same_column` 2.0, `uses_column` 1.0): on the corpus, 260 of 283
file/table communities came out unchanged and a few merged.

**Verified** with three independent oracles (each a script in `tools/`, none
run by `cargo test` because they need pandas or sqlglot):
`check_columns.py` writes 40 random folders of CSV tables (three spellings of
a shared vocabulary, mostly consistent types, identical twins) and recomputes
from what *pandas* reads which names are shared, which tables hold them and
where the types differ - node set, `tables` counts, every `has_column` link
(schema-collapsed) and every pandas-visible type difference as `type_drift`
all agree, and a deliberately wrong generic list makes it fail;
`check_uses_column.py` writes tables and random SQL files and compares the
`uses_column` links with the columns *sqlglot* finds in each statement (60
seeds, 1,106 links, exact); `check_renames.py` plants 49 foreign keys under
other names and finds exactly those `same_column` pairs and no others. The
committed test is `graph_columns_adds_column_nodes_for_what_tables_share_and_queries_use`
on `tests/fixtures/edge_graph_columns`.

**Disclosed.** `uses_column` reads SQL only (files, SQL strings, dbt); a
pandas `df["amount"]` or an R `$amount` is not followed. It is per file, not
per statement: a word that is a column of any table the file reads counts. A
rename needs a join the existing detector finds (integer columns with
ordinary names, such as `cust_id` beside `customer_id`, are not joined, so
they are not paired); `same_column` is only as good as `joins`. A
column is matched by name, so two unrelated tables' `amount` columns share a
node - the node says "tables have this", the `joins` links say which tables
relate. Type drift uses this tool's value-derived types, so an integer column
with a text value in one table is drift because it is.

### Phase 4: people (`--people`)

People are the thing a mailbox, an address book, a calendar and a
document's author line have in common, and they are in no table. `sniff-rs
graph --people` (or `people = true` under `[graph]` in the config file; the
setting is part of the cache key) adds a `person` node per identity and four
relations. Off by default: without it the graph is byte-identical to before
(checked on the fixture tree, with and without `--columns`, and on the
1,340-file corpus).

**Identity is the address.** A person is the lower-cased e-mail. A contact
card with no address is `name:<name_key>`. The addresses of one vCard card
are one person (the card says so). `address_list` parses `To`/`Cc`/`From`
the way Python's `email.utils.getaddresses` does (quoted names, comments,
groups, RFC 2047 words in mbox); `name_key` needs two words and five
characters, so a first name alone never names anyone. Role mailboxes
(`noreply`, `info`, `support`, ...) are not people. A person needs two files
or a contact card; one file that merely mentions an address makes no node.
The display name is the first non-empty one seen for the address in a
message; `tidy_name` turns "Last, First" round, except for Jr./Sr./II.

- **`involves`** (a file to a person, EXTRACTED): the file names the
  address. The evidence is the role count (`sender of 2 messages,
  recipient of 4 messages`, `organizer of 1 event`, `has a contact card`).
- **`authored_by`** (a document to a person, directed): a document's
  author is a name, not an address, so it is matched by `name_key`.
  EXTRACTED when the author property holds an address; INFERRED when the
  name matches one person; AMBIGUOUS (up to five links) when it matches
  several. An author nobody else is named like links to no one.
- **`same_person`** (AMBIGUOUS): two to five identities with one
  `name_key`. This is a suggestion, never a merge.
- **`member_of`** (a person to an existing `domain:` entity, INFERRED).
  Webmail providers are never an organization.

**Sources.** mbox (`From`, `To`, `Cc`, `Bcc`), vCard (`FN`, `N`, `EMAIL`,
`ORG`), iCalendar (`ORGANIZER`, `ATTENDEE`) and the author/last-modified-by
metadata the graph already reads from documents. Each reader gives a
`PersonRef` per (address, role) with a count; the list is capped at 400 per
file (the busiest first) and cached with the file (`CACHE_FORMAT` 4).

**Verified** with three independent oracles (generators and checker in
`tools/`, committed vectors in `tests/fixtures/`):
`gen_address_vectors.py` makes address lists and Python's own parser gives
the answer (1,500 committed, 11,000 in the ignored corpus run, 0
differences); `gen_people_vectors.py` writes mailboxes, cards and calendars
and compares each reader with Python's `mailbox`/`email`, `vobject` and
`icalendar` (240 committed, 1,740 in the stress run, 0 differences);
`check_people.py` builds 100 random folders and recomputes the people,
roles, `same_person` pairs and ambiguity classes with a union-find over the
same libraries (100 seeds, all agree). The first run of `check_people.py`
found that a message naming one address first bare and then with a display
name must keep the later name; the mbox reader and the generator now use the
same "first non-empty name" rule. The committed test is
`graph_people_links_mail_contacts_calendars_and_authors` on
`tests/fixtures/edge_graph_people`. The real corpus has no mail, contact or
calendar file, so it adds no people (the run is identical to before, 23 s).

**Disclosed.** Names in prose are not read (no entity recognition; a later
phase may add it behind a flag, as AMBIGUOUS). `.eml`, `.msg` and git
authors come with the new sources of phase 5. RFC 2047 display names are
decoded for mbox only. The role-mailbox list is a heuristic list of local
parts. A document author is matched by name only, so two people with one
name give AMBIGUOUS links, not a guess. A card with no address and a
common name can join a stranger's `same_person` group; it stays AMBIGUOUS.

### Phase 5: new sources (mail, SQL schemas, documents, workbooks, git, live databases)

Six things the graph could not see, each on its own oracle. The first four
are read by default; `--git` and `--db` are opt-in because they run another
program.

- **`.eml` and Outlook `.msg` are one-message mailboxes.** `.eml` is wrapped
  as an mbox of one (`convert_message_to_mbox`: an envelope line, every line
  that is `From ` after any number of `>` quoted with one more `>` (mboxrd), a
  trailing blank line like any mailbox). The mailbox reader now takes one `>`
  back from a `>From ` body line. A `.msg` is an OLE2 file: `msg_to_rfc822`
  reads `__properties_version1.0` and the `__substg1.0_<id><type>` streams of
  the message and of each `__recip_version1.0_#N` storage (the CFB reader
  gained `children_of`, `entry_info` and `read_entry`, since recipient
  storages repeat stream names), and writes an RFC 5322 message: `From`, `To`,
  `Cc`, `Bcc` (by recipient type), `Subject`, `Date` (from the FILETIME),
  `Message-ID`, `In-Reply-To`, and the text body (the HTML body, marked so,
  when that is all there is). Columns, `--people` and `--sql-mode inline`
  then work as for any mailbox; the graph node's type is `eml` or `msg`.
  Not read: attachments of a `.msg` (an `.eml`'s attachment names are), the
  compressed-RTF body, an Exchange DN with no SMTP address (the recipient's
  name is kept, no person is made from it).
- **A `.sql` script that declares tables is a schema.** `sql_ddl` scans a
  script of any size in constant memory (statement splitting that knows
  quotes, `''`/backslash rules per dialect, `E''`, comments, `$tag$` quotes,
  `COPY ... FROM stdin` data blocks, psql `\` meta-lines, MySQL conditional
  comments) and keeps only `CREATE TABLE` and `ALTER TABLE ... ADD`. Table
  bodies are read for columns and declared types, `NOT NULL`, inline and
  table-level `PRIMARY KEY`, inline and table-level `FOREIGN KEY ...
  REFERENCES` (composite keys stay whole), and `ADD CONSTRAINT` / `ADD COLUMN`
  from `pg_dump`. The tables become table nodes of the script, declared keys
  become `joins`, and queries that read those tables link to them. The
  existing `reads`/`writes` of code are unchanged. Data is not read: the
  columns carry no values, row counts or sketches.
- **RTF, OpenDocument and EPUB text.** `doc_text::rtf` reads groups,
  destinations to skip (fonts, styles, pictures, `\*` ones, `\listtext`),
  code pages (`\ansicpg`, `\'hh`), `\uN` with the `\ucN` fallback skipped
  and surrogate pairs joined, `\bin`, hyperlink fields (`\fldinst`, the URL
  becomes a line) and the `\info` author/operator/company. `odf` reads
  `content.xml`'s paragraphs, headings, tabs, spaces and links (a footnote's
  number is not text); `epub` follows `container.xml` and the OPF spine,
  strips XHTML (`html_lines`) and reads `dc:creator`/`dc:publisher`. They feed
  the same identifier, link, wording and author machinery as Word and
  PowerPoint. A `{\rtf` file is no longer sniffed as JSON.
- **Workbook formulas and links.** An `.xlsx` family workbook's formulas are
  scanned for the sheets they read (`formula_sheets`: quoted and unquoted
  names, ranges, 3-D `Jan:Mar!A1` (both ends), `[1]Book!A1` and `'[1]Sheet'!A1`
  external references, string literals skipped, `#REF!` skipped). Each pair of
  sheets that are tables gets a directed `references` link ("N formula cells in
  sheet X read sheet Y"); an external reference links to that workbook's sheet
  (or the workbook) when its file name is among the inputs, and the external
  link targets are scanned as text like a Word document's. A shared formula
  counts once. Cached with the file (`CACHE_FORMAT` 5).
- **`--git`** (or `git = true` in the config file; implies `--people`) runs
  `git log --no-merges --relative --name-only` over the graphed folder (the
  newest 20,000 commits; `%aN`/`%aE`, so `.mailmap` applies). Each file's
  authors become people with role `git-author` ("author of N commits"), and
  files that change in the same commits get an undirected, INFERRED
  `changes_with` link: at least 3 commits together and at least half of the
  less-changed file's commits, commits touching more than 60 files left out,
  at most 8 partners per file (a pair is kept while either file has room).
  The history is not cached per file (it belongs to the repository). A folder
  that is not inside a repository, or no `git` program, is an error.
- **`--db <target>`** (repeatable; flag only, because a config file inside the
  graphed folder is a bad place for a password) runs `psql` or `mysql` through
  the same `LoadTarget` as `--load-into` (so `postgresql://`, `mysql://`,
  `postgres:name`, `-w`, `MYSQL_PWD`) and reads only the catalog: tables,
  columns with types, primary keys, foreign keys. The database is a file of
  tables (named `postgres-<db>` / `mysql-<db>`, never a host or password)
  that goes through the same code as a dump. A PostgreSQL table outside
  `public` is `schema.table`. SQLite and DuckDB files are graphed as files
  already, so `--db sqlite:...` is an error saying so.

**Verified** with independent oracles for each (tools in `tools/`):
`check_eml.py` writes 200 random messages with Python's `email` package (plain,
multipart, RFC 2047, QP/base64/8-bit, CRLF/LF, body lines that read as
envelopes) both as `.eml` and through `mailbox.mbox`, and the columns must
agree; `check_msg.py` compares `.msg` files with `extract_msg` (5 real files
from its test set, fetched transiently, and 3 written by `make_msg.py`, a
small OLE2 writer whose output olefile and extract_msg read); `gen_ddl_vectors.py` loads random
schemas into real PostgreSQL 17 and MySQL 8 servers, takes `pg_dump` /
`mysqldump` output (with data, functions, triggers, `COPY` blocks and
fake-statement traps) and the servers' own catalogs, and the Rust test
(`dumps_match_the_servers_catalogs`, 40 committed; 400 in the ignored run
with `SNIFF_DDL_VECTORS`) requires the same tables, columns in order, primary
keys and foreign keys; `check_doc_text.py` converts 150 random flat-ODF
documents with LibreOffice to ODT, RTF, DOCX and EPUB and requires each
artifact's words to equal LibreOffice's own text export of the original (the
random text has accents, CJK, Hebrew, emoji, tabs, runs of spaces, lists,
tables and links); `check_formula_refs.py` writes 120 workbooks with openpyxl
(2,321 sheet references) and compares the links with openpyxl's formula
tokenizer; `check_git.py` builds 40 scripted repositories and compares the
authors and 165 co-change pairs with the script; `check_live_db.py` creates 40
random live databases and compares `--db` with the catalogs. Each checker was
shown to fail when its expectation is broken. Bugs the oracles found: a
`COPY ... FROM stdin;` state that the main loop overwrote (so the data block
was read as statements); a closing-tag name parsed as empty (a footnote
number leaked into the text); a creator tag with no attributes skipped; the
`>From ` quoting that an `.eml` needs to round-trip; and `{\rtf1` sniffed as
JSON.

**Disclosed.** Attachments of `.msg`/`.eml`; compressed-RTF bodies; RTF
`\fcharset` per-font code pages and double-byte code pages (a `\'hh` pair in
Shift-JIS reads as two Latin-1 characters); EPUB 3 navigation documents are
read as text like any spine item; ODF flat XML (`.fodt`) is plain XML and not
read as a document; formulas of `.xls`, `.xlsb` and `.ods` workbooks and
defined names; SQL: only `CREATE TABLE` and `ALTER TABLE ... ADD`
(no views, `CREATE INDEX`, MSSQL bracket identifiers, Oracle syntax), partitions
and inheritance, and a script that is not UTF-8; git: renames are not followed,
only the newest 20,000 commits are read, and a bot with an address is a
person; `--db`: PostgreSQL and MySQL only, tables only (not views), row counts
are not read, and a MySQL target has to name a database. Not covered by an
automated test: the live servers (as for `--load-into`; `check_live_db.py`
needs them running).

### Phase 6: lineage (`derived_from`, `version_of`, `exported_from`)

Three directed relations that say where a file came from. All are INFERRED
unless the name or the values settle it.

- **`derived_from`** (output to input). `code_facts` now numbers the
  statements of a SQL script and marks, per statement, the tables it fills
  (`CREATE TABLE ... AS`, `INSERT`, `MERGE`, `REPLACE`, `SELECT ... INTO`;
  `DELETE` and `UPDATE` write but fill nothing). A filled table is derived
  from the tables that same statement reads, and only from those. Other
  languages have no statement, so a script's outputs are derived from all
  its inputs. A dbt model (`{{ ref() }}`, `{{ source() }}`) is derived from
  the models and sources it names. One statement or script contributes at most
  `MAX_DERIVED_PER_GROUP` (12) pairs. A path or table that only one code file
  names has no node, so it has no link.
- **`version_of`** (newer to older). `version_name` reads marks out of the
  name without its extension: `v2`, `ver2`, `rev3`, `version 5`, `v1.10`
  (compared part by part, so 10 is after 2), dates (`2024-03-09`,
  `20240309`, `2024_03_09`, `2024-03`), and the marks `draft`/`wip`/`old`/
  `backup` (below the plain name) and `final`/`latest`/`new` (above). A
  series is the files of one folder with the same base name and extension;
  it needs two files, at most 1,000, and one mark. Order: number, then date,
  then mark, then modified time, then path. Numbered and dated names of one
  base are two series (nothing says where `log_v2` falls among `log_2024-02-10`);
  an unmarked name goes with the numbered ones, else the dated ones. Number
  and date differences are EXTRACTED; a mark or a modified time is INFERRED.
  `part_1`, `chapter2` and `data_2` are not versions (no `v`, no date).
- **`exported_from`** (file to table). A flat file (CSV, sheet, JSON lines,
  Parquet; never a fixed-schema file) and a table of a SQLite file, a SQL
  script or a `--db` database are candidates when they share at least 3
  column names (after `canon_name`) and the Jaccard of the name sets is at
  least 0.8. The values decide: for a column with at least 5 distinct values
  on both sides, `containment_estimates` of the two sketches says how much of
  the file's values are in the table; 0.9 or more links (EXTRACTED when the
  file is also named for the table and the names match at 0.95), and a key
  column (20 or more distinct values) with under 0.2 rules the pair out. A
  table with no values to compare (a dump's schema, a live catalog) links only
  when the file is named for it (`orders.csv`, `orders_2024.csv`,
  `export_orders.csv`) and the names match at 0.9. A table of one table
  file is the file's node.

**Verified** with `tools/check_derived.py` (random SQL and Python scripts
against `sqlglot` and `ast`: 153 pairs, exact), `tools/check_versions.py`
(150 folders of scripted series with scrambled modified times, mixed schemes
and look-alike names: 1,100 links, exact) and `tools/check_exports.py` (60
folders of SQLite databases exported by pandas, whole or sampled, under the
table's name or not, with decoys of the same columns and other values: 119
links, exact). The version oracle found nothing wrong; the fixture found the
mixed-scheme link. Integration tests on `tests/fixtures/edge_graph_lineage`.

**Disclosed.** `derived_from` ignores a column list (every input of a
statement feeds every output), views, stored procedures and a table built
through a variable name; Python is per script, so an output may be linked to
an input it does not use. `version_of` reads names only (not a document's own
"v2" in its text) and a series never crosses folders. `exported_from` needs the
sketches (a graph run) and 3 or more shared columns; a sheet or JSON export
with renamed columns is not found.

### Phase 7: reading more of what a file is (words in CJK, audio tags, look-alike pictures, the unlinked report)

- **Scripts written without spaces.** `scan_chunk_terms` cuts a run of Han,
  kana, Hangul, Thai, Lao, Myanmar or Khmer into overlapping pairs of
  characters (`spaceless_script`), which are the terms of `similar_to`; a lone
  character is no term, punctuation and other scripts end a run, and a Latin
  word next to a run is still a word. The 256-byte "no whitespace means blob"
  rule no longer applies to text in these scripts (a Chinese paragraph is one
  run). Checked by `tools/gen_cjk_vectors.py` (600 texts, the script of each
  character taken from its Unicode *name*, not from the ranges the code uses;
  each range edge was mutated and the test fails) and by `tools/check_cjk.py`:
  four topics in four languages, related documents found by `similar_to`,
  none across topics. Chinese and Japanese were 0 of 40 linked before; now 37
  and 40. Korean and Thai went from 19 and 0 of 40 to 40 and 40.
- **Audio tags** (`audio_meta`): ID3v1, and v2.2, v2.3, v2.4 (unsynchronised
  tags and frames, extended headers, the four text encodings, several
  NUL-separated values), MP4 `moov/udta/meta/ilst`, Vorbis comments in FLAC,
  Ogg Vorbis and Ogg Opus (packets across pages), an ID3 tag in front of a
  FLAC. Read: artist and album artist (both `artist`), composer, album (as
  `Album - Artist`, so two records called "Greatest Hits" are two albums).
  ID3v1 fills only what v2 left empty, as mutagen does. These become `metadata`
  links; the cap on how many files may share a fact is 500 for music (12 for
  authors), since an album holds many tracks. Checked against mutagen on 400
  files in five containers with random Unicode tags, written by mutagen and by
  hand (`tools/check_audio.py`: every fact equal); fuzzed truncations and bit
  flips in a debug build.
- **Look-alike pictures** (`image_hash`, relation `looks_like`). A 64-bit
  difference hash of nine by eight cells of average brightness. PNG: every colour
  type and bit depth, Adam7, streamed row by row through the DEFLATE decoder
  already used for gzip. JPEG: baseline, extended and progressive, any
  subsampling, restart intervals, grey; only the DC coefficient of each luma
  block is used (an eighth-size picture), so the AC symbols are read to be
  skipped and never transformed; progressive DC refinement scans are applied.
  Not hashed: under 32 pixels (PNG) or 72x64 (JPEG), flat pictures (cells
  differing by less than 8 levels, or fewer than 8 or more than 56 bits set),
  over 400 megapixels, arithmetic-coded, 12-bit, lossless, CMYK and RGB JPEG,
  and anything that is not PNG or JPEG. Pairs within 5 bits are linked
  (INFERRED), each picture to its five closest, found through nine 7-bit bands
  (a pair within eight bits shares a band). Byte-identical copies are left to
  `duplicate_of`. The threshold came from the distances of 120 synthetic
  pictures and their copies: 4 bits gave no false pair, 6 gave 33, 8 gave 257;
  `imagehash.dhash` at 5 bits gives 50 wrong pairs where this gives 8 on the
  same 480 images. Rotated, mirrored and cropped copies are not found, and an
  EXIF orientation is not applied. Checked by `tools/check_images.py`: PNG
  planes from pypng equal exactly (150 files in every mode), JPEG block means
  within 0.75 of Pillow's luma (150 files), and the linking rule checked pair
  by pair against the hashes.
- **`--unlinked-report`** writes `unlinked.json` next to `graph.json` (or
  `--output-format unlinked` with output `-`): each file that nothing links to
  but structure, with why (could not be read; binary; no text layer; text that
  did not decode; nothing shared), its top words, identifiers and columns,
  up to five other files that share at least two words below the similarity
  bar, and an empty `link_template` shaped as `--links` reads it. The loop is
  report, an agent or a person fills in `target`, `label`, `evidence` and
  `by`, then `--links FILE` or `graph merge` adds the links, and the file is
  no longer unlinked. `tools/check_unlinked.py` checks the set against the
  graph, the candidates against the bar, and closes the loop (161 files, 81
  with candidates, all linked after the second run).

**Fixtures.** `tests/fixtures/edge_graph_audio` (9 tracks, made by
`tools/make_audio_fixtures.py`) and `edge_graph_images` (made by
`tools/make_image_fixtures.py`: a picture, its JPEG, progressive, half-size,
interlaced and byte-identical copies, a different picture, an icon and a flat
one), `cjk_bigram_vectors.jsonl`. Graph cache format 7. Corpus run: 57 PNG/JPEG
files, 4 links, 0.8 s slower of 24 s, same memory; no other link changed.

**Disclosed.** CJK pairs are not words (no dictionary segmentation, so a pair
across a word boundary is also a term, which IDF weighs down); Thai and the
others share the rule. Audio: WMA, AIFF and WAV tags, APE, and chapter or
lyrics frames are not read; track, year and genre are left out on purpose.
Pictures: see above. `--unlinked-report` is a flag only (not in the config
file).

### Phase 8: where and when (`--geo`, `--timeline`)

Opt-in, because even a coarse place or a day can be something a person does
not want in a file they share. With neither flag nothing is read and the graph
is byte-identical to before (checked on every fixture tree and the 1,340-file
corpus).

- **What is kept.** A position becomes the centre of its grid cell (`place:48.85,2.35`;
  `--geo-cell <DEGREES>` from 0.001 to 10, default 0.1, about 11 km), a time
  becomes a day (`day:2024-06-01`). The exact values never leave the reader:
  the per-file cache holds cells and days only, and its key includes the cell
  size and the flags, so a run without them never sees a stale place. A
  cell edge is a cell edge (`cell` adds 1e-9 before flooring so 0.3 is in the
  cell above 0.2, not the one below by rounding); two points a metre apart on
  either side are two cells.
- **Places.** EXIF GPS (latitude and longitude as degrees, minutes, seconds
  rationals, N/S/E/W), also XMP `exif:GPSLatitude`; the points of GPX
  (`lat=`/`lon=` attributes, either order), TCX, KML (`lon,lat[,alt]`) and
  GeoJSON (the first `coordinates` onward, arrays of two or three numbers);
  a table's latitude and longitude columns (`lat`, `latitude`, `lng`, `lon`,
  `long`, `longitude` and a few more) when both stay within one degree, as the
  cell of their medians (a wider table spans too much to be one place); a
  column of `lat,lon` values (from its samples). 16 cells at most per file,
  the most-visited first; (0, 0), NaN and out-of-range values are no place.
- **Days.** `DateTimeOriginal` (else `DateTimeDigitized`, else `DateTime`) of a
  photo; the `Date:` header of each message of an mbox or `.eml` (as written,
  in the message's own time zone; headers only, never a `Date:` line in a
  body); each `DTSTART` of an iCalendar file (date, date-time, UTC and
  `TZID` forms); the PDF `CreationDate`; `dcterms:created` of an OOXML
  package and `meta:creation-date` of an ODF one. 40 days at most per file.
  A file's modified time is not used: copying resets it.
- **Linking.** A `place:` or `day:` node exists when two or more files name it
  and at most a quarter of all files (and at least 200) do; each file links to
  it with `near` (INFERRED). Louvain weight falls with the node's size, so one
  busy day does not pull its files into one community.

**Verified** by `tools/check_geotime.py` (148 files: JPEGs written by Pillow
with GPS in all four hemispheres and capture dates, tracks in four formats
parsed back with the standard XML and JSON parsers, tables, mailboxes written by
`mailbox` and messages by `email` with dates in six time zones, calendars in
every `DTSTART` form, PDFs by pikepdf, workbooks by openpyxl; expected cells
by exact decimal arithmetic; every place and day equal, nothing read without
the flags, and the graph links exactly the files that share one). A sign bug
planted in the southern hemisphere made it fail 16 files. Unit tests cover the
cell edge cases, mail date forms, creation dates; integration tests cover the
fixture folder `tests/fixtures/edge_graph_geotime` (made by
`tools/make_geotime_fixtures.py`: a route as GPX, KML and GeoJSON, a table of
fixes, three photos, a mailbox, a calendar, a PDF), that no exact position is in
the output, `--geo-cell` needing `--geo`, and the config keys.

**Disclosed.** A cell is not a distance: points near an edge fall in different
cells, and a person who wants "within 5 km" should use a larger cell and
accept the blur. Only the first EXIF directory and the Exif and GPS directories
it points at are read (no maker notes, no HEIC). KMZ, FIT, Google Takeout JSON
and positions written in prose are not read. A table's place needs both
columns to be `f64`/`i64` with `numeric_stats` (a text column of numbers is
not one). Mail dates are the days as written, so a message sent at 23:30 in
one zone and read at 04:30 UTC is on the earlier day. Time zones are never
converted.

### Phase 9: more exports and four ways to ask the graph

**Exports.** `--export` (and `--output-format` with output `-`) now also writes
`graph.sqlite`, `graph.gexf`, `graph.jsonld` and `graph.mmd`.

- **SQLite.** `mod sqlite_writer` writes a database file with no library: page
  1 holds the header and `sqlite_master`, each table is a b-tree (leaf pages
  0x0D, interior 0x05 with at most 200 children), a value too long for a page
  goes to an overflow chain (local payload 4061 bytes at most, 489 at least),
  integers use the smallest serial type, varints run to nine bytes. Tables:
  `meta`, `nodes`, `links`, `evidence`, `communities`, and a view `link_names`
  that joins the link ends back to node ids. To a terminal the binary is
  refused (redirect it or give a path).
- **GEXF 1.2draft** (networkx reads only 1.1draft and 1.2draft, and rejects a
  graph that mixes directed and undirected links, so the file is directed only
  when every link is). **JSON-LD** with `urn:sniff-rs:` IRIs; a node and a link
  are both resources. **Mermaid** draws the 120 most connected nodes and 400
  links; text is escaped with `#NNN;` entities.

**Queries**, each reading a directory or a `graph.json` and each honouring
`--relation`, `--confidence` and `--min-score`:

- `search <INPUT> <QUERY>`: BM25 exactly as SQLite FTS5 computes it
  (`k1 = 1.2`, `b = 0.75`, idf `ln((N - n + 0.5) / (n + 0.5))` floored at 1e-6,
  the frequency of a word the sum of its counts times the weight of its field,
  length all words of the node). Fields: label 4, id 3, top words and column
  names 2, kind 1, community label 0.5. A word ending in `*` is a prefix; words
  are runs of letters and digits in lower case (`order_id` is two words); text
  in a script written without spaces is cut into pairs of characters, as
  `similar_to` does. `--type` limits to one node type, `--top` caps (20).
- `neighbors <INPUT> <NODE>`: every node within `--depth` links (1 to 6),
  nearest first, with the neighbor each was reached from and the links between
  them (relation, direction, confidence, score).
- `subgraph <INPUT>`: the nodes within `--depth` of `--node` and `--community`
  seeds (both repeatable) and every link between two kept nodes, as a graph of
  its own: `graph.json` by default (valid against the schema, communities
  renumbered from 0, degrees recounted), `md`, or any export format.
- `communities <INPUT>`: per community the size, composition, three best
  connected nodes, top words, internal and boundary links, cohesion (internal
  share of its links) and the communities it is linked to most; and the
  modularity of the whole split (parallel links add up, self links ignored).
  `--top N` limits, `--members` lists the nodes.

**Verified** by `tools/check_export_formats.py` (SQLite `PRAGMA integrity_check` and read-back
of a 30-database fuzz with up to 100 KB values, 9-byte varints and 60,000-row
trees; networkx reads the GEXF; rdflib parses the JSON-LD; the Mermaid parser
of the `mermaid` package accepts every diagram) and `tools/check_queries.py`
(on every graph fixture: search against FTS5's own `bm25()` over a table of the
same five fields, 400 random queries, every score equal to 1e-9; neighbors and
subgraph against networkx shortest-path lengths and induced multigraphs, the
subgraph also against `src/graph.schema.json`; communities against networkx
`modularity` and counts from the link list). A mutation in each (BM25 `b`, a
field weight, the neighbor depth, the subgraph depth, the modularity weights)
made the checker fail. Unit tests cover tokens (case, punctuation, prefix,
character pairs), subgraph re-indexing, hand-computed modularity and search
ranking; integration tests cover the four exports and the four commands.

**Disclosed.** Search is over the node's own text (label, id, top words, column
names, kind, community label), not the files' contents. FTS5 oracle covers
ASCII and Latin text; script-without-spaces tokens are checked by unit test
only, since FTS5 keeps such a run as one word. Duplicate words in a query count
once (FTS5 would count them twice). Modularity uses the link weights the
communities were found with. A `subgraph` drops the `unlinked` report.

### Phase 10: scale, memory, completions, README

Measured first, then fixed where the numbers were bad. Synthetic inputs, made
by scripts in the session scratchpad (50,000 small CSV/JSONL/Markdown/text
files that share 20,000 customer e-mails; 1,000 SQLite files of 100 tables;
one SQLite file of 5,000 and of 10,000 tables), default build, 10 cores.

- **Memory of `graph`.** `to_json` built a value tree of every link and then a
  second string of the whole document: 1.65 GB at 1 million links.
  `write_graph_json` now writes the header, then each node and each link
  alone, through `json_support::write_pretty_at` (pretty-print at a given
  indent), so the text is exactly what `to_pretty_string(&to_json(kg))` gives
  (a test pins that, including a graph with no links and one with no nodes;
  the 50,000-file graph.json is byte-identical to the old one). Used by the
  file write, `graph -`, and `graph merge`. 1.65 GB to 1.0 GB, same speed.
- **Memory of reading `graph.json`.** `from_json` parsed the whole file into
  one tree: 1.35 GB for a 317 MB file. `json_support::stream_object_members`
  walks the top-level object and, per member, skips it (a byte scan, no
  parse), parses it whole, or parses it element by element
  (`MemberMode`). `from_json` reads the file twice: the header and nodes,
  then the links (which need the node index), so member order in the file
  does not matter. A semantic error (`a link names unknown node`) keeps its
  message. 1.35 GB to 0.45 GB; 2.65 s instead of 1.9 s because of the second
  pass.
- **Dictionary mode had no bound.** `explain`/`path`/`rank`/`--combine` on a
  table-level input (one database; a saved dictionary) passed `usize::MAX` as
  the name-group bound that `graph` sets at `MAX_NAME_GROUP` (512). 5,000
  tables sharing a few key names made 3.7 million sibling links (99.5%
  `shared_reference`): 24 s, 5 GB, a 2.8 GB JSON. The bound is now the same
  512: past it, a name pairs only with the table that owns it (the rule
  `name_candidates` already had), an identifier kind past it is skipped, and
  `relationship_candidates` returns the count so `detect_relationships_with`
  prints a note on stderr. 5,000 tables 0.8 s and 65 MB; 10,000 tables 1.5 s
  and 112 MB (were 75 s, 6.5 GB). Output is unchanged under the bound
  (`relationship_candidates_miss_no_edge_a_scan_of_every_pair_finds`, 600
  random table sets, still equal to a scan of every pair); a test builds 600
  tables on one key name and checks the pairs stay linear.
- **Numbers.** 50,000 files and 1 million `mentions` links: 18 s cold, 12 s
  warm (Louvain and the join engine, as expected), 1.0 GB. 100,000 tables in
  1,000 SQLite files: 11 s, 0.9 GB, 200,000 links. A question on the
  317 MB graph.json: 2.3-2.8 s, 0.4-0.5 GB; on the 99 MB one: 0.9-1.2 s, 0.2-0.4 GB.
- **A bug the scale runs found in phase 9.** `modularity` summed over a
  `HashMap`, so its last digits changed from run to run; it uses `BTreeMap`
  now (`modularity_is_the_same_on_every_call` fails with a `HashMap`). Every
  query command was checked for the same output on three runs on both graphs.
- **A query on the folder `graph` wrote** (it holds `.sniff-rs-graph` and
  `graph.json`) reads the graph.json. Before, `search ./data.graph ...`
  graphed the folder again with its own outputs in it.
- **Shell completions.** `sniff-rs completions <bash|zsh|fish|powershell>`.
  `completions::flags_in` reads the lines of each help text's `OPTIONS:`
  section (indent up to eight, starting with a dash), so a completion offers
  what `--help` shows and a new flag needs no second edit; the values of
  `--output-format`, `--format` (from `FORMAT_CATALOG`), `--encoding`,
  `--relation`, `--export`, `--type`, `--sort`, `--sql-mode` and
  `--confidence` are a small table, tested against the parsers they feed.
  Checked: bash by calling the function with `COMP_WORDS` for 12 cases; fish
  4.9 by `fish -n` and `complete -C` for 10 cases; zsh by `zsh -n` and by
  `compinit` registering `_sniff-rs` both sourced and from `fpath`. **Not
  tested by running:** zsh's `_arguments` menu and PowerShell (no
  PowerShell here; a `zpty` harness was too flaky to trust).
  `completions` is a reserved first word, like `diff`.
- **Release.** The archives hold `completions/` (written by the binary just
  built); the smoke test runs `graph`, `search` and `completions`.
  `.github/workflows/ci.yml` already ran the whole suite on three systems
  and the minimal build on stable; the Homebrew formula and `install.sh` are
  unchanged.
- **README.** The graph section lists every relation and the opt-in flags,
  how to add links, the query commands, the exports, the schema flag, and the
  measured scale above; completions are in the install section.

**Disclosed.** The scale inputs are synthetic: real corpora have more varied
files, and a name shared by a few hundred tables still makes tens of
thousands of sibling links. `from_json` reads the file twice.
`tools/gen_scale` (a Rust crate; it was a Python script when this phase
ran) makes the inputs; there is no oracle (the point is time
and memory), only byte equality with the old output and the unit tests above.

## The oracles of phases 3 to 9 are Rust checks now (phase 0d-3)

The sections above name the oracle scripts `tools/check_*.py`. They were
Python scripts when those phases ran. They are deleted. Each one is now a
check of the crate `tools/oracles` (`oracles <name>-check`, see its
README). Each check uses the seeds and the sizes of its script. The Python
numbers stay in the sections above. The Rust numbers are below. Every
difference is explained in `33-no-python.md` (part 0d-3).

| Phase | Old script | Rust check | Python numbers | Rust numbers |
|---|---|---|---|---|
| 3 | `check_columns.py` | `columns-check` | 40 folders, all agree | 40 seeds, all agree (767 column nodes, 837 tables) |
| 3 | `check_uses_column.py` | `uses-column-check` | 60 seeds, 1,106 links | 60 seeds, 1,106 links |
| 3 | `check_renames.py` | `renames-check` | 49 planted renames | 25 seeds, 49 planted, all found |
| 4 | `check_people.py` | `people-check` | 100 seeds, all agree | 100 seeds, all agree (710 people, 270 `same_person`) |
| 5 | `check_eml.py` | `eml-check` | 200 messages | 200 messages, all agree |
| 5 | `check_msg.py` | `msg-check` | 5 real and 3 written files | 3 committed files agree; 5 of 8 real files agree, 3 differ in `To` |
| 5 | `check_doc_text.py` | `doc-text-check` | 150 documents, 4 formats | 150 documents, 4 formats, all agree |
| 5 | `check_formula_refs.py` | `formula-refs-check` | 120 workbooks, 2,321 references | 120 workbooks, 2,321 references |
| 5 | `check_git.py` | `git-check` | 40 repositories, 165 pairs | 40 repositories, 165 pairs |
| 5 | `check_live_db.py` | `live-db-check` | 40 live databases | 40 live databases, all agree (60: 238 tables, 164 joins) |
| 6 | `check_derived.py` | `derived-check` | 153 pairs | 80 folders: 153 pairs |
| 6 | `check_versions.py` | `versions-check` | 150 folders, 1,100 links | 150 folders, 1,100 links |
| 6 | `check_exports.py` | `exports-check` | 60 folders, 119 links | 60 folders, 119 links |
| 7 | `check_cjk.py` | `cjk-check` | zh 37, ja 40, ko 40, th 40 of 40 | the same four numbers |
| 7 | `check_audio.py` | `audio-check` | 400 files, every fact equal | 400 files, 1,227 facts, all equal |
| 7 | `check_images.py` | `images-check` | 150 PNG exact, 150 JPEG within 0.75 | 150 PNG exact; 135 JPEG within 0.75 (15 corrupt encoder files left out) |
| 7 | `check_unlinked.py` | `unlinked-check` | 161 unlinked files, 81 with candidates | the same two numbers (40 folders) |
| 8 | `check_geotime.py` | `geotime-check` | 148 files | 148 files, all equal |
| 9 | `check_export_formats.py` | `export-formats-check` | SQLite fuzz and 11 graph folders | 40 databases and 11 graph folders, all agree (Mermaid by `merman-core`) |
| 9 | `check_queries.py` | `queries-check` | 400 queries, 10 graphs | 400 queries, 10 graphs, all agree |

The file `30-graph-improvements.md` names none of these scripts.
