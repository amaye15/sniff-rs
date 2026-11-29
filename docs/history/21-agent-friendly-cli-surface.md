## Agent-friendly CLI surface

Prompted directly by a "make this CLI as agent-friendly as possible - not
an MCP, just easy to set up and useful for an AI agent invoking it
directly" request. Investigated first, rather than guessing at what "agent-
friendly" should mean: checked `--help`'s own accuracy against this
tool's real format support, `--version`/no-args/missing-file behavior,
error-message structure, and whether there was any machine-readable way
to learn this tool's own capabilities short of parsing prose. Two real,
concrete gaps came out of that - both fixed here, everything else
(`--version`, exit codes, stdout/stderr separation) was already solid.

**`HELP_TEXT` had drifted out of sync with this tool's real format
support** - its own opening paragraph and `--format` option line never
mentioned SPSS, ORC, BSON, plist, JSON5/JSONC, HAR, GeoJSON, vCard,
iCalendar, MBOX, Delta, or Iceberg, even though every one of them is
fully supported - a real, if quiet, trust problem: an agent reading
`--help` to decide "can this tool read X" would get a wrong answer for a
dozen formats. Root cause: `HELP_TEXT`'s format list and the separate
`--format bogus` error message's own list were two independently hand-
maintained strings, already caught disagreeing once (this document's own
earlier finding) and certain to disagree again the next time a format was
added without remembering to touch both.

**`FORMAT_CATALOG`** (`src/lib.rs`, right after `impl InputFormat`) is the
fix: one `&[FormatInfo]` entry per format (name, auto-detected
extensions, required Cargo feature, whether *this build* actually has
that feature compiled in via `cfg!(feature = "...")`, and whether it's
directory-detected like Delta/Iceberg rather than `--format`-selectable
at all) - the single source both `--format`'s own error message
(`format_names_joined`/`format_names_piped`) and the new `--list-formats`
flag are built from. `HELP_TEXT` itself stays a hand-maintained literal
(generating prose from a data table read worse than writing it once), but
two `#[cfg(test)]` guards make future drift a build failure instead of a
silent gap: `format_catalog_names_match_the_format_override_parser` round
-trips every catalog entry through `detect_format`'s own real `--format`
parser (the authoritative logic, untouched by this change) and checks
the resulting `InputFormat::as_str()` matches; `help_text_mentions_every_
catalog_format` fails the instant `FORMAT_CATALOG` gains a name `HELP_
TEXT` doesn't mention anywhere.

**`--list-formats`** (with `--output-format json` for a machine-readable
version) is the actual new capability, and was judged the single
highest-leverage addition of this whole investigation: one deterministic
call - `sniff-rs --list-formats --output-format json | jq .` - tells an
agent (or any other non-interactive caller) exactly which formats this
particular binary can read right now, what extensions auto-detect each
one, and which `--features` flag would be needed for one that isn't
compiled in - instead of parsing `--help` prose or deliberately
triggering a `--format bogus` error just to read its accepted-values
list. Deliberately bypasses `Args::parse_from`'s own usual required-
`input_path` validation (`sniff-rs --list-formats` alone, no other
arguments, is a complete, valid invocation) rather than demanding a
throwaway path just to reach a flag that never touches any file.

**Structured JSON errors on request.** The default error shape (`Error`'s
own `Debug` impl - `Error: <message>` plus a `Caused by:` chain) is
unchanged for every invocation that doesn't ask for JSON output, matching
every existing stderr-content assertion in this project's own test suite
byte-for-byte. But an invocation that *did* request `--output-format
json`/`json-schema` and then fails now gets a single-line, `jq`-able JSON
object on stderr instead - `{"error": "...", "caused_by": ["...", ...]}`
(`Error::to_json_line`) - so an agent piping JSON everywhere else doesn't
have to fall back to scraping free-form prose for the one invocation that
fails. `wants_json_error_output` scans the raw argv directly (not a
parsed `Args`) for `--output-format json`/`json-schema` in either
`--flag value` or `--flag=value` form, specifically so this still works
even when the failure *is* the argument parsing itself. Deliberately does
*not* invent a stable machine-readable error "code"/"kind" taxonomy: this
project's ~150 existing error call sites were never authored with that
classification in mind, and a guessed-at code risks being wrong or
misleading more often than the plain message text already is - the
message itself, unabridged, is the honest contract this can make today.
The exit code is unchanged either way (1, matching `main`'s own default
`Result<(), Error>` `Termination` behavior) - this only ever changes how
a failure is *reported*, never whether one happens.

Verified against real invocations, not just unit tests: `--list-formats`
(both plain and `--output-format json`) run against a real `--features
full` release binary, confirming `compiled_in` genuinely tracks each
feature flag rather than claiming `true` unconditionally; a real
column-alignment bug this pass's own manual check caught before it
shipped - `"combined-log"` is exactly 12 characters, so a naive `{:<12}`
column width produced `"combined-logyes"` with zero separator once a name
reached (not just exceeded) its own column's width, fixed by making the
inter-column spacing a literal character in the format string rather
than relying on padding to provide it - confirmed fixed by re-running the
same real binary; a real failing invocation (`--output-format json` on a
nonexistent file) producing valid, parseable JSON on stderr with exit
code 1, and the identical failure *without* `--output-format json`
confirmed to still produce the unchanged human-readable chain. Also
confirmed the three existing Delta/Iceberg integration tests that already
assert specific substrings (`"deletion vector"`, `"part-dv.parquet"`,
`"equality-delete"`) inside a `--output-format json` failure's own stderr
still pass unmodified - the substring text survives verbatim inside the
new JSON wrapper's `"error"` field, so nothing needed updating there.

Full test suite (1076 `--features full` / 514 default-build tests, six
new integration tests plus a dedicated `format_catalog_tests` unit-test
module) passing unchanged, clippy/fmt clean on both builds matching each
one's own already-established baseline exactly (the same pre-existing
`chunks_exact`/question-mark clippy findings, confirmed identical on
unmodified `main` via `git stash`).

**Deliberately out of scope for this pass, disclosed rather than
silently skipped**: `sniff-rs diff`'s own `--help` (`DIFF_HELP_TEXT`) was
checked and found already accurate, needing no fix; a documented, per-
format "what Cargo feature flag do I need" story already exists via
`--list-formats` itself, so no separate installation-friction feature was
added.

**A follow-up pass closed the one gap this section had left disclosed-but-
unfixed**: `--load-into`'s own subprocess-stdio-inheritance hang risk. A
spawned `psql`/`mysql` process inherits sniff-rs's own stdout/stderr, but
its *stdin* is always the piped generated SQL, never a real terminal -
human-run or agent-driven, there's no tty for a password prompt to
actually read from. Checked per engine rather than assumed uniform:
`sqlite3`/`duckdb` have no auth concept at all (a local file), and
`mysql` only ever prompts if explicitly told to via `-p` (a flag this
project never passes, so it was never actually at risk) - but `psql` is
a real, different case, confirmed directly against its own documented
behavior: it prompts *automatically* whenever the server demands
password auth and none is available via `PGPASSWORD`/`.pgpass`/a URI's
own embedded credentials, with no equivalent "only if asked" gate.
Left alone, that prompt either reads bytes off the piped SQL stream as a
bogus password or blocks indefinitely - a genuine hang, not just an
inconvenience, for exactly the non-interactive/agent-driven invocation
this whole section is about making safe. `LoadEngine::non_interactive_
args` adds `psql`'s own documented `-w` (`--no-password`) flag, turning
a missing credential into a clean, immediate connection error instead -
`sqlite3`/`duckdb`/`mysql` get no extra flag, since none of them was
ever actually at risk. This is a strict improvement for every caller,
not merely an agent-only tradeoff: a human running `--load-into
postgres:...` by hand couldn't have typed a password into the prompt
either, since stdin was already claimed by the SQL pipe before `-w`
existed - `-w` just makes that already-unusable prompt fail cleanly
instead of hanging. Verified with a new unit test (`only_postgres_gets_
the_no_password_prompt_flag`) confirming exactly one engine gets the
flag; full test suite (1077 `--features full` / 515 default) passing,
clippy/fmt clean on both builds matching established baselines exactly.
No automated test spawns a real `psql` process to confirm the flag's own
runtime effect, matching this project's own standing `--load-into`
precedent (see that flag's own section above) - `psql` being installed
and configured against a real password-requiring server is an
environment fact this test suite can't assume holds anywhere it runs.

**A second follow-up added the last piece of this whole effort: reading
`INPUT_PATH` from stdin.** Prompted by continuing to look for what else
would make this CLI more agent-friendly - an agent that already has data
in memory (fetched from an API, generated by another tool, piped from a
shell command) previously had no way to hand it to sniff-rs without
writing it to a real file itself first, exactly the "easy to use non-
interactively" friction this whole effort exists to remove, and the same
Unix convention this tool's own `OUTPUT_PATH` already uses for stdout.

`sniff-rs -` (literally `-` as `INPUT_PATH`) now works: `resolve_stdin_
input` buffers the *entire* contents of stdin into a real, seekable
temporary file (the same `TempFile` abstraction `decompress_if_needed`
already uses) before any reader ever runs. This is deliberate, not
incidental - every reader in this project needs genuine random file
access somewhere (Parquet's own tail-anchored footer, SQLite's page-by-
page b-tree walk, the zip-based formats' central directory, `--sql-mode
inline`'s own real *second* pass over the same file once column types
are known), which a raw pipe can never give directly. Buffering once up
front is what lets every existing reader - all ~35 of them - work
completely unchanged, with zero per-format stdin-specific code, rather
than needing its own streaming special case. `--format` still works
exactly as it does for a real file (still required for a format with no
fixed magic-number/leading-character signature - CSV/TSV/TOML/YAML/INI,
same as any other extensionless input already needs), and content-based
sniffing (`sniff_format`) still works too, since it's already just a
peek at a file's own bytes and the materialized stdin content is a real
file by the time it runs.

One disclosed scope boundary, deliberate rather than an oversight: a
compressed or archived stream piped this way *is* unwrapped - by its
magic bytes (gzip, zstd, bzip2, xz, lz4, tar; see "Compression and
archive wrappers"), since a literal `-` has no extension to go by - but a
format brotli (no magic) or zip (whose magic an `.xlsx`/`.npz` shares)
needs a real file name. (This paragraph used to say the opposite, which
was true only until the magic-byte sniffing of extensionless input landed;
`edge_gzip_no_extension` and the piped-gzip test cover it.) `sniff-rs
diff` accepts `-` for one of its two inputs through the same path.

An explicit `OUTPUT_PATH` is required whenever `INPUT_PATH` is `-` (a
clear, actionable error otherwise) - the default output-naming fallback
everywhere else in this tool derives a filename from the *input* path
itself, which a literal `-` has none of. `--load-into` is the one
exception: it already forbids an output path of its own (the generated
SQL streams straight into the target engine, never a named file), so the
"needs somewhere real to go" concern this check exists for genuinely
doesn't apply there - `sniff-rs - --format csv --output-format sql
--load-into sqlite:mydb.db < data.csv` works with no `OUTPUT_PATH` at
all, verified directly against a real, installed SQLite build (the
loaded table's own row count matched the source data exactly).

**A real, non-obvious bug was caught before this shipped, not found
after**: the first working version correctly buffered stdin into a real
temp file, but that temp file's own randomly-generated name (`sniff-rs-
<pid>-<nanos>-<n>.tmp`) leaked straight into the actual output content -
`dispatch_reader`'s own default single-table name comes from `logical_
path`'s file stem, and `logical_path` was, at that point, simply the
temp file's own real path. A quick manual check (piping a real CSV
fixture through and reading the JSON output by hand, rather than trusting
it compiled and ran without erroring) caught this immediately: the
table's own key in the output was something like `"sniff-rs-3199-
1789544843929614000-0"` instead of anything meaningful. Fixed by
overriding `logical_path` to the literal string `"stdin"` specifically
when the real `input_path` is `-` - `read_path` (the path every reader
actually opens) is untouched and still correctly points at the real temp
file; only the *display*/*naming* path changes. The `"file"` field in
JSON/Markdown output still correctly reports the literal `"-"` the user
actually typed (derived from `args.input_path` directly, never touched
by this bug or its fix), so the two together give an honest, meaningful
answer: `"file": "-"`, table name `"stdin"`.

Verified against a real release binary via genuine subprocess stdin
piping (`Command::new(bin()).stdin(Stdio::piped())`, writing real bytes
to the child's stdin - the only reliable way to test this, since an
in-process unit test reading `std::io::stdin()` directly would read
whatever `cargo test`'s own stdin happens to be, shared unpredictably
across however many tests run in parallel): a real CSV fixture piped
through with `--format csv` produces a table named `"stdin"`, not the
scratch temp filename; a JSON payload piped with no `--format` at all
correctly content-sniffs; CSV piped with no `--format` correctly still
demands one, the identical rule an extensionless real file already has;
`sniff-rs -` with no `OUTPUT_PATH` fires the disclosed error; and
`--output-format sql`'s own inline mode was confirmed to survive its
real second pass over the buffered temp file - not just a correct
header/schema, but a real value from the fixture's own first data row
surviving into the generated `INSERT` statement, proving the re-read
genuinely re-reads real content rather than an already-exhausted stream.
One new unit test (`a_real_path_passes_through_unchanged_with_no_temp_
file`, covering the non-stdin passthrough - the one half of this function
safe and meaningful to test in-process) plus five new integration tests
were added. Full test suite (1083 `--features full` / 521 default, six
new tests total) passing, clippy/fmt clean on both builds matching
established baselines exactly.
