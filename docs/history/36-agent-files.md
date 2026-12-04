# 36: `sniff-rs agent init`, `install` and `print` (phase 1b)

graphify installs itself into about 20 assistants. This phase does the
same for the main ones: `sniff-rs agent` writes the `sniff-rs mcp` server
entry (phase 1a, `35-mcp-server.md`) and a short instruction text into the
files that each assistant reads. The user approved edits of the global
configuration, but only through an explicit `install` command. The spec is
`docs/plans/01b-agent-files.md`.

## What changed

- `src/agent_files.rs` is a new module with no feature gate. `lib.rs`
  dispatches `sniff-rs agent` and holds `AGENT_HELP_TEXT`. `HELP_TEXT` has
  a USAGE line for it. The completions name `agent`, its actions (`init`,
  `install`, `print`) and the values of `--assistant`.
- No new dependency. JSON goes through `json_support`. The TOML and
  Markdown edits are text edits inside the marked blocks. `serde_json`,
  `toml`, `serde_yaml_ng` and `pulldown-cmark` are in `tools/oracles`
  only.

```
sniff-rs agent init [DIR] [--assistant LIST] [--dry-run] [--uninstall]
sniff-rs agent install    [--assistant LIST] [--dry-run] [--uninstall]
sniff-rs agent print      [--assistant NAME]
```

## What each assistant gets

| Assistant | `init` (project) | `install` (home) |
|---|---|---|
| claude | `.mcp.json` (`mcpServers`), `.claude/skills/sniff-rs/SKILL.md` | `<config>/skills/sniff-rs/SKILL.md`; runs `claude mcp add --scope user sniff-rs -- sniff-rs mcp`, or prints it |
| cursor | `.cursor/mcp.json` (`mcpServers`, `type: stdio`), `.cursor/rules/sniff-rs.mdc` | `~/.cursor/mcp.json` |
| codex | a block in `AGENTS.md` | a `[mcp_servers.sniff-rs]` block in `<CODEX_HOME>/config.toml` |
| gemini | `.gemini/settings.json` (`mcpServers`), a block in `GEMINI.md` | `<GEMINI_CLI_HOME or ~>/.gemini/settings.json` |
| vscode | `.vscode/mcp.json` (`servers`, `type: stdio`), a block in `.github/copilot-instructions.md` | nothing; prints `code --add-mcp '{...}'` |
| windsurf | nothing | `<XDG_CONFIG_HOME or ~/.config>/devin/mcp_config.json`; Windows `%APPDATA%\devin\mcp_config.json` |

The server entry is `{"command": "sniff-rs", "args": ["mcp"]}`. VS Code
and Cursor get `"type": "stdio"` first, because their documentation lists
`type` as required. The Codex table is:

```toml
# sniff-rs:begin
[mcp_servers.sniff-rs]
command = "sniff-rs"
args = ["mcp"]
# sniff-rs:end
```

### The documentation of each assistant (checked 2026-12-04)

Each path, key and schema comes from the pages below, read on 4 December
2026. Where the documentation and the table of the spec disagree, the
documentation wins.

- **Claude Code.**
  - `https://code.claude.com/docs/en/mcp`: `claude mcp add [options]
    <name> -- <command> [args...]`; the `--` separates Claude's options
    from the server command; scopes `local`, `project` (`.mcp.json` with
    `mcpServers`), `user` (stored in `~/.claude.json`). "running `claude
    mcp add` again with the same server name at the same scope fails".
    Removal with a scope is written `claude mcp remove <name> --scope
    <scope>`, so the command is `claude mcp remove sniff-rs --scope user`
    (the spec wrote the options before the name). An entry with no `type`
    is a stdio server, so `.mcp.json` gets no `type`.
  - `https://code.claude.com/docs/en/claude-directory`: "If you set
    `CLAUDE_CONFIG_DIR`, every `~/.claude` path on this page lives under
    that directory instead. The same applies to `.claude.json`." So the
    skill goes to `$CLAUDE_CONFIG_DIR/skills/sniff-rs/SKILL.md`, and the
    file that is read is `$CLAUDE_CONFIG_DIR/.claude.json`.
  - `https://code.claude.com/docs/en/env-vars`: the `CLAUDE_CONFIG_DIR`
    row ("Override the configuration directory (default: `~/.claude`)").
  - `https://code.claude.com/docs/en/skills`: personal skills in
    `~/.claude/skills/<skill-name>/SKILL.md`, project skills in
    `.claude/skills/<skill-name>/SKILL.md`; front matter `name` (optional)
    and `description` (recommended; the listing cuts `description` and
    `when_to_use` together at 1,536 characters); `!` before a backtick
    runs a command, so the text has no such pair.
  - **Unverified:** no page states the key that holds user-scope servers
    in `~/.claude.json`. The module reads the top-level `mcpServers`, the
    key that the local-scope example nests under `projects`. If that is
    wrong, a second `install` runs `claude mcp add` again, which fails
    with "already exists" and is reported (exit status 1); nothing is
    damaged, because the module never writes that file.
- **Cursor.** `https://cursor.com/docs/context/mcp` now answers 308 and
  leads to `https://docs.grok.com/build/agents-window/mcp` (a page for
  "Grok Build" that still names the `.cursor/` paths):
  `.cursor/mcp.json` in the project, `~/.cursor/mcp.json` for every
  project, `mcpServers` with `command`, `args`, `env`. Its field table
  lists `type` (`"stdio"`) as required, though its example leaves it out;
  the entry has it. `https://cursor.com/docs/context/rules` leads to
  `https://docs.grok.com/build/agents-window/rules`: rules are `.mdc`
  files in `.cursor/rules`; `description`, `globs` and `alwaysApply`
  select the type. The rule has a `description` and `alwaysApply: false`
  ("Apply Intelligently"). No variable moves `~/.cursor`.
- **Codex.** `https://developers.openai.com/codex/mcp` leads to
  `https://learn.chatgpt.com/docs/extend/mcp?surface=cli`: servers in
  `~/.codex/config.toml` (or `.codex/config.toml` in a trusted project),
  `[mcp_servers.<server-name>]` with `command`, `args`, `env`, `cwd`.
  `https://learn.chatgpt.com/docs/config-file/environment-variables`: the
  `CODEX_HOME` row ("Sets the root for Codex state, including config ...
  Its default is `~/.codex`"; "If you set it, the directory must already
  exist"). `https://learn.chatgpt.com/docs/agent-configuration/agents-md`:
  Codex reads `AGENTS.md` from the project root down to the working
  directory.
- **Gemini CLI.** `https://geminicli.com/docs/tools/mcp-server`:
  `mcpServers` in `~/.gemini/settings.json` or `.gemini/settings.json`;
  `command` (required for stdio), `args`, `env`, `cwd`; no `type` key; no
  underscore in a server name. `https://geminicli.com/docs/reference/configuration`:
  `GEMINI_CLI_HOME` "Specifies the root directory for Gemini CLI's
  user-level configuration and storage", and the CLI makes a `.gemini`
  folder inside it. That the user `settings.json` moves with it is
  implied, not stated: **unverified**. `https://geminicli.com/docs/cli/gemini-md`:
  `GEMINI.md` in the workspace and its parents. The page notes that
  Antigravity CLI replaced Gemini CLI for some users on 18 June 2026.
- **VS Code.** `https://code.visualstudio.com/docs/copilot/reference/mcp-configuration`:
  `.vscode/mcp.json` with a top-level `servers` object; `type` and
  `command` are required for stdio; `cwd` "Defaults to the workspace
  folder"; the user file is per profile ("MCP: Open User Configuration");
  `code --add-mcp '{"name":...,"type":"stdio",...}'` adds a server to the
  user profile. `https://code.visualstudio.com/docs/copilot/customization/custom-instructions`:
  `.github/copilot-instructions.md` or `AGENTS.md`.
- **Windsurf.** `https://docs.windsurf.com/windsurf/cascade/mcp` now
  answers 307 and leads to a Devin Desktop page. The Windsurf page
  `https://docs.devin.ai/windsurf/plugins/cascade/mcp.md` says that
  Cascade's "Open MCP config file" opens "`~/.config/devin/mcp_config.json`,
  or `$XDG_CONFIG_HOME/devin/mcp_config.json` when `XDG_CONFIG_HOME` is
  set", and "`%AppData%/devin/mcp_config.json`" on Windows. It names
  `~/.codeium/windsurf/mcp_config.json` only as the file of "the editor's
  MCP discovery", a separate feature. **This disagrees with the spec**,
  which names `~/.codeium/windsurf/mcp_config.json`; the module writes the
  Devin file, and `install` changes it only when the `devin` folder
  exists. The format is `mcpServers` with `command`, `args`, `env`.
  The planner decided not to write `~/.codeium/windsurf/mcp_config.json`
  as well: the documentation says that this file serves a different
  feature (the editor's MCP discovery), not Cascade.

## Editing rules

The module computes each edit with a pure function of the old bytes, and
only then writes. The fuzz targets call these functions.

- **Lines.** One line per file, in a fixed order (the assistants in the
  order claude, cursor, codex, gemini, vscode, windsurf, whatever the order
  of `--assistant`): `created`, `updated`, `unchanged`, `removed`, `kept`
  (our own file that the user edited) or `skipped (reason)`. A backup
  that is made or removed has its own line. An assistant with no file
  (Windsurf for `init`, VS Code for `install`) gets one `skipped` line
  that says why, or what to run. `--dry-run` prints the same lines,
  writes nothing, starts no program, and says "dry run: nothing was
  written" on stderr. When a problem stops a change (a refusal, a failed
  write, a failed `claude` command), the line says `skipped` with the
  reason, the other files are still done, and the exit status is 1.
  "Not installed" and "`claude` is not on PATH" are not problems.
- **Home.** `HOME`; on Windows `USERPROFILE` (then `HOME`). `install`
  changes an assistant only when its configuration folder exists.
- **JSON.** The file is read with `json_support`. Text that is not UTF-8,
  that is not plain JSON (comments, a trailing comma), whose top level is
  not an object, or whose container (`mcpServers` or `servers`) is not an
  object is refused, and the line shows the entry to add by hand. An
  empty or blank file counts as `{}`. A UTF-8 byte order mark and CRLF
  line ends are kept. Only our key changes, and every other key keeps its
  place (`Map::insert` replaces in place). The file is written with 2
  spaces and a final newline. Before the first rewrite of a file that
  exists, a copy goes to `<file>.sniff-rs-backup` (an older backup is never
  replaced).
- **A current entry stays.** An entry already counts as ours when its
  command's file name is `sniff-rs` (or `sniff-rs.exe`), its first argument
  is `mcp`, and it has every other key of our entry (such as `"type":
  "stdio"`). Then the line says `unchanged` and the user's other keys
  (`env`, `cwd`, more arguments, an absolute path) stay. This is what lets
  a user point the entry at an absolute path (see the README) without a
  later run putting `sniff-rs` back. The same rule reads the TOML block and
  the Claude Code entry. A `sniff-rs` entry that runs another program is
  replaced in a JSON file (the spec's rule); for Claude Code it is
  refused with the two commands to run, because the module runs only the
  `add` that the spec names.
- **JSON uninstall.** Our key goes, and the container too when that
  leaves it empty. When the result has the content of the backup (both
  are compared as pretty-printed `json_support` text, so key order counts),
  the backup's own bytes come back and the backup is removed: a file that
  `install` reformatted gets its old bytes back. Otherwise the result is
  written in the 2-space form. A file that then holds nothing is removed.
  The numbers of a rewritten file are `json_support`'s numbers: a float
  keeps its `f64` value in its shortest form (`1.50` becomes `1.5`), and an
  integer past 64 bits becomes a float. Every assistant here reads its JSON
  with JavaScript, which reads each number as the same `f64`, so the
  meaning does not change; the backup keeps the old text.
- **Markdown.** The block is the text between `<!-- sniff-rs:begin -->`
  and `<!-- sniff-rs:end -->` lines (at most three spaces before a marker,
  nothing after it). Marker lines inside a fenced code block do not count.
  One begin and one end, in that order, make the block; any other count
  is refused. An existing block is replaced in place, with the line end of
  its begin marker. Otherwise the block goes after a blank line, with
  CRLF when the file has one. A file that ends inside an open fence is
  refused, because the block would be code. `--uninstall` removes the
  block and the blank line before it, and removes a file that then holds
  nothing.
- **TOML.** The block is between `# sniff-rs:begin` and `# sniff-rs:end`
  comment lines. A scanner of TOML 1.1 structure (tables, keys, every
  string form, arrays and inline tables over several lines, comments) finds
  the statements and the marker lines outside every string and array. A
  file that it cannot read is refused. Outside the block, a table or key
  under `mcp_servers.sniff-rs` (in any quoting or spacing), a value for
  `mcp_servers` (an inline table), or `[[mcp_servers]]` is refused, with
  its line number. The rest follows the Markdown rules.
- **Our own files** (`SKILL.md`, `sniff-rs.mdc`) are written whole.
  - `init` and `install` (the same rule): when the file exists and its
    bytes are not the current text (an edit, or the text of an older
    version), a copy goes to `<file>.sniff-rs-backup` before the file is
    replaced, and the line says `updated <file> (old copy in
    <name>.sniff-rs-backup)`. The copy is made once, as for JSON: when a
    backup is already there, it is not replaced, and the line says
    `(an older copy stays in <name>.sniff-rs-backup; the replaced text has
    no copy)`. `--dry-run` prints the same line and writes nothing. (The
    planner's decision, after the first report.)
  - `--uninstall` removes one only when its bytes are still ours, else
    the line says `kept (edited by you)`. When it removes our file and a
    backup is next to it, the backup stays, and the line says `removed
    <file> (old copy kept in <name>.sniff-rs-backup)`.
- **Directories.** A removal also removes the folders that it leaves
  empty, up to the project folder or the assistant's configuration
  folder.
- **Symbolic links.** `init` refuses a target, or a folder on the way to
  it, that is a symbolic link. `install` follows a link at the target
  (a dotfiles manager often links these files): it writes the file that
  the link points to, so the link stays, and the backup goes next to that
  file.
- **Writes.** A new file in the same folder, then a rename, so a running
  assistant never reads half a file. The new file gets the permissions of
  the old one.
- **Claude Code.** `install` reads `.claude.json` (never writes it). With
  our entry there, the line says `unchanged` and `claude` does not run.
  With no entry, it runs `claude mcp add --scope user sniff-rs -- sniff-rs
  mcp` when `claude` is in an absolute folder of `PATH`, else prints the
  command. `--uninstall` runs `claude mcp remove sniff-rs --scope user` when
  the entry is there.

## The instruction text

One template (`BODY`, 52 lines) renders every form: `SKILL.md` with `name`
and `description` front matter, the `.mdc` rule with `description` and
`alwaysApply: false`, and the marked block, where each heading moves down
one level. It says what sniff-rs is, when to use it, the ten MCP tools in
one line each, the CLI fallbacks (`sniff-rs graph .`, `sniff-rs search .`,
`sniff-rs explain .`, `sniff-rs FILE - --output-format json`), and that a
link with INFERRED or AMBIGUOUS confidence needs its `evidence` read first.
`sniff-rs agent print` shows it; `--assistant NAME` shows the form of that
assistant.

## Verification

All runs below use scratch folders. Every run of `sniff-rs agent` (tests,
oracle, manual runs) had a cleared environment with `HOME` and
`USERPROFILE` set to a scratch folder and `PATH` set to a scratch folder
with no real `claude`, `codex` or `gemini`. No run touched the real home
directory or a real assistant configuration.

### The oracle: `agent-files`

`tools/oracles/src/agent_files_check.rs` (see the oracle README). It
runs the binary as a subprocess and judges what it writes with
independent parsers:

- `serde_json` with `preserve_order`: the server entry of each JSON file
  (its keys in order), that each seeded key keeps its value and its place,
  that the container keeps its other servers in order, 2-space
  indentation and a final newline, and that the byte order mark and the
  CRLF line ends stay;
- `toml` 1.2: the `[mcp_servers.sniff-rs]` table, and that the document
  without it is the seeded document;
- `serde_yaml_ng` 0.10 (a maintained fork of `serde_yaml`): the front
  matter of `SKILL.md` (exactly `name` and `description`) and of the
  rule (exactly `description` and `alwaysApply: false`);
- `pulldown-cmark` 0.13: that CommonMark reads one begin and one end
  marker as HTML outside every code block.

The expected text of a block file (the old text, a blank line, the
block) and of each file after `--uninstall` is written again from the
spec. Each case runs a full cycle: the command, a check of each file and
of its output line (`created`, `updated`, and the `created` line of the
backup), a second run (every line `unchanged` or `skipped`, no byte
changed), `--uninstall --dry-run` (no byte changed, and the same lines as
the real uninstall), `--uninstall` (every seeded file back byte for
byte, every other file and folder gone), and a second uninstall
(`unchanged`).

The parts:

- **A fixed scenario.** `init` for every assistant, with seeds: `.mcp.json`
  in 4-space form with another server and a `1.50`; a one-line
  `.cursor/mcp.json` with two servers; an `AGENTS.md` with a begin marker
  inside a code fence; a `.gemini/settings.json` with a byte order mark,
  tabs and CRLF; a CRLF `GEMINI.md`; a `.vscode/mcp.json` with `inputs`;
  an edited `SKILL.md`; a Cursor rule with other text and an older
  backup next to it. Then `install` for every assistant, with a seeded
  `~/.cursor/mcp.json`, a Codex config with comments, an array over
  several lines and a begin marker inside a multi-line string, a one-line
  `~/.gemini/settings.json`, the `SKILL.md` text of an older version,
  another skill in `~/.claude/skills`, and a `.claude.json`. For our own
  files, the check expects the note of the line (`old copy in ...`, or
  `an older copy stays in ...`), the backup bytes (the seed, or the older
  backup as it was), the `removed ... (old copy kept in ...)` line of the
  uninstall, and the backup still there after it.
- **Refusals** (exit status 1, a `skipped` line, the file byte for byte,
  no backup): JSONC with a comment, JSONC with trailing commas, a
  `mcpServers` that is a list; a Codex config with `[mcp_servers.sniff-rs]`,
  `[mcp_servers."sniff-rs".env]`, `sniff-rs.command` under `[mcp_servers]`,
  an inline `mcp_servers`, an unclosed multi-line string, two begin
  markers; an `AGENTS.md` with the end marker first, one that ends in an
  open code fence, and one in Latin-1.
- **The stand-in `claude`** (Unix): a dry run starts nothing; `install`
  runs `mcp add --scope user sniff-rs -- sniff-rs mcp`; a second install
  says `unchanged` and starts nothing; `--uninstall` runs `mcp remove
  sniff-rs --scope user`.
- **`codex mcp list` and `gemini mcp list`.** Neither program is
  installed on this machine, so this part did not run. It runs them with
  the scratch `HOME` (and `CODEX_HOME`) when they are on `PATH`.
- **Generated seeds** (`--seeds N`, a third each): JSON objects with random
  keys and values (nesting, escapes, `i64` limits, `1.5e300`, emoji), and
  sometimes the container with other servers, written compact, pretty, with
  4 spaces or tabs, with or without a final newline, with CRLF or a byte
  order mark, and as JSONC one time in six; TOML documents from the `toml`
  serializer (plain and pretty) with comment lines put between lines,
  `[mcp_servers.*]` tables, a foreign `sniff-rs` table or an inline
  `mcp_servers` sometimes, CRLF, no final newline; Markdown with headings,
  lists, quotes, HTML comments, indented code, and fences of backticks or
  tildes of 3 to 5 characters (marker lines and short fences inside them,
  one fence in twelve left open), CRLF, no final newline. The parsers
  decide what sniff-rs must accept: a JSON object that `serde_json` reads,
  with an object (or nothing) as the container; a TOML document that
  `toml` reads, with no foreign table and no inline `mcp_servers`; a
  Markdown text in which CommonMark reads no marker, and reads the markers
  of the appended block as HTML. A seed that CommonMark reads with a
  marker in it has no simple expectation and is left out.
- **Real files** (positional paths; default: the repository's `README.md`,
  `CHANGELOG.md`, `CLAUDE.md`, `docs/`, `Cargo.toml`, `tools/`,
  `tests/fixtures/`, each file up to 1 MiB): Markdown as `AGENTS.md`, JSON
  as `~/.gemini/settings.json`, TOML as the Codex config.

Results:

- First run (60 generated seeds, on the binary of the first commit):
  3,015 checks, 0 problems.
- **Final binary, `--seeds 300`: 6,210 checks, 0 problems (27 s).** The
  fixed scenario 132 checks; the refusals 48; the stand-in `claude` 5;
  the generated seeds 4,011 (JSON 83 accepted and 17 to refuse; TOML 86
  and 14; Markdown 81 and 16, with 3 left out); the real files 2,014 (JSON
  32 accepted and 39 to refuse, the fixtures that are arrays, JSON Lines
  or not JSON; Markdown 67; TOML 20).
- **`--break`** (every entry expected with `args = ["mcp", "--break"]`):
  **484 problems, exit status 1.**
- After the backup of our own files (the planner's decision): **6,219
  checks, 0 problems** (the fixed scenario now 141 checks).
  `--break`: 484 problems, exit status 1. The binary from before this
  change fails 8 of the new checks (no note, no backup, and folders left
  behind by the uninstall), so the new part of the check can fail too.

One bug showed while the property of the Markdown fuzz target was being
written, before any run: a replaced block took CRLF whenever the file held
a CRLF anywhere, so a text that ended in a lone CR got its block with LF,
and the next run replaced it with CRLF. That broke "a second run changes
nothing". A replaced block now takes the line end of its own begin
marker.

### Tests

- `src/agent_files.rs`: 11 unit tests (the instruction text, JSON order and
  idempotence, refusals, an absolute path that stays, a file of ours only,
  byte order mark and CRLF, Markdown append and replace and round trip,
  unbalanced and fenced markers, an open fence, the TOML block and its 9
  refusals, the TOML scanner on every string form, the option parser).
- `tests/integration.rs`: 15 tests that run the binary with a cleared
  environment (`HOME`, `USERPROFILE` and `PATH` are scratch folders):
  `init` for every assistant and a second run; `init DIR` for one
  assistant; `install` with only some configuration folders; the
  documented variables `CODEX_HOME` and `GEMINI_CLI_HOME`; `--dry-run` of
  `init`, `install` and both uninstalls (no byte changed, the lines of the
  real run); the uninstall round trip with seeds in other formats (byte for
  byte); an edited skill kept and an edited block removed; JSONC refused;
  a foreign `[mcp_servers.sniff-rs]` refused; `claude` not on `PATH`; on
  Unix, the stand-in `claude` (a dry run starts nothing, add, a second run,
  remove, a foreign entry refused, `CLAUDE_CONFIG_DIR` with an absolute
  path); on Unix, symbolic links refused by `init`; `print`; an edited
  `SKILL.md` backed up and then replaced, a second run `unchanged`, an
  older backup not replaced, the dry run with the same line, and the
  backup left by the uninstall; the same rule for `install` and for the
  Cursor rule.
- `src/fuzz_tests.rs`: `fuzz_agent_json`, `fuzz_agent_markdown_block`,
  `fuzz_agent_toml_block` and `agent_editors_survive_huge_and_deep_inputs`.

### Hostile input

The three editors read files that the user controls, so they joined the
fuzz harness of `34-graph-parser-fuzzing.md`. The mutations are the
harness's own (bit flips, truncation, random bytes, deletion, a span
copied up to 400 times, runs of 100,000 bytes, deep nesting) plus tokens
for each grammar: the markers (alone, repeated, inside fences), fences of
both kinds, `//` and `/* */` comments, `\ud800`, `1e999`, a 23-digit
integer, a byte order mark, `\r` alone, `\xff`, `"""`, `'''`, `[[`,
`mcp_servers` forms. Besides "no panic", each target checks every input
that its editor accepts: the result parses (JSON with `json_support`,
TOML with the scanner) and holds our entry, a second install gives
`Unchanged`, and the uninstall gives the old bytes back (Markdown and TOML:
plus one line end when the old text had none). A refused input is the
other outcome: the file is then not written. The fixed test feeds a
million `[`, a 4 MiB line, and 100,000 marker lines.

- Default run (300 inputs per target), in the release suite: pass.
- 20,000 inputs per target, inputs up to 1 MiB, debug build, first run:
  **no panic**, but each target reported one "slow" call over the 2 s
  budget. That run had the three targets, the CI lint and the release test
  suite at the same time, at a load average of 70 to 150. Alone, the three
  saved inputs take 0.42 to 0.68 s (JSON, 604 KB), 0.56 to 0.80 s
  (Markdown, 511 KB) and 0.22 to 0.48 s (TOML, 1.0 MB).
- **The same 20,000 inputs per target again, one target at a time: pass,
  no panic, no call over the budget** (JSON 20.3 s, slowest call 0.60 s;
  Markdown 50.5 s, 0.53 s; TOML 15.2 s, 0.41 s).

The memory of an edit is a small multiple of the file: the text, its line
offsets, the parsed JSON, and the new text. Nesting is bounded by
`json_support` (128 levels) and by the TOML scanner (128 levels of arrays
and inline tables). The output line of a refusal names at most 10 marker
lines.

### The rest of the list

- `cargo +nightly test --release --no-fail-fast`: 954 unit tests pass (16
  ignored), 925 integration tests pass (15 and 13 new).
- `cargo test --release --no-default-features --no-fail-fast`: 632 unit
  tests pass (13 ignored), 362 integration tests pass. No warning.
- `cargo +nightly fmt --check`: clean (after one `cargo fmt`). The CI lint
  (clippy with the allowed lints of `CLAUDE.md`): no finding.
- `tools/oracles`: `cargo fmt --check` and `cargo clippy --all-targets --
  -D warnings` are clean; its 90 tests pass (3 new).
- `xtask features`: 39 features checked, 0 with problems.
- `xtask sweep` of the final binary: 3,774 runs, 0 problems.
- After the backup of our own files: `cargo +nightly test --release
  --no-fail-fast` gives 954 unit tests (16 ignored) and 927 integration
  tests, all passing; `cargo test --release --no-default-features
  --no-fail-fast` gives 632 unit tests (13 ignored) and 364 integration
  tests, all passing, with no warning; `cargo +nightly fmt --check` and
  the CI lint are clean; `tools/oracles` fmt and clippy are clean and its
  90 tests pass;
  `xtask compare` of the `main` binary and the rebuilt full binary: 3,715
  runs, 0 differ. The completion scripts are the same as before this
  change (the help text changed only outside its `OPTIONS:` section).

## Output of the existing commands

`xtask compare` of the `main` binary and the new binary on
`tests/fixtures`: **3,715 runs, 0 differ.** `xtask sweep` of the new
binary: **3,774 runs, 0 problems.** By hand, the help texts of `mcp`,
`graph`, `diff`, `completions` and `search` are the same; two outputs
differ, as intended:

- `--help`: two new USAGE lines for `sniff-rs agent`.
- `sniff-rs completions bash|zsh|fish|powershell`: `agent` in the list of
  subcommands, its flags (`--assistant` with the six names, `--dry-run`,
  `--uninstall`, `-h`, `--help`) and its actions (`init`, `install`,
  `print`). `bash -n`, `zsh -n` and `fish --no-config -n` read the new
  scripts; in bash and fish, `sniff-rs agent <TAB>` offers the actions and
  `--assistant <TAB>` the names.
- `sniff-rs agent ...` itself: before, `agent` was an input path. A file or
  directory named `agent` now needs `./agent`, as for the other
  subcommands.

## Not covered

- The user-scope key in `~/.claude.json` (top-level `mcpServers`) and the
  move of the Gemini user settings with `GEMINI_CLI_HOME` are not stated
  in the documentation (see above).
- Windsurf: only the file that the current documentation names for
  Cascade. `~/.codeium/windsurf/mcp_config.json` is not written (the
  documentation gives it to another feature), and its folder does not
  count as "installed".
- Codex in a project: the spec gives `init` only the `AGENTS.md` block,
  not `.codex/config.toml` (which Codex reads only in a trusted project).
- VS Code `install` writes nothing: the user `mcp.json` is per profile.
- Cursor and Gemini CLI start a global server in a folder that their
  documentation does not state, so `sniff-rs mcp` with no `INPUT` may
  serve another folder than the project. VS Code documents the workspace
  folder; Claude Code sets `CLAUDE_PROJECT_DIR`.
- A Markdown or TOML file with no final newline gets one line end back
  after an install and an uninstall. An empty Markdown or TOML file that
  existed before is removed by the uninstall.
- A JSON file that `install` rewrote and that the user then changed is
  not restored byte for byte by `--uninstall`: it is written in the
  2-space form, and its backup stays.
- A `SKILL.md` or rule that the user edits a second time, after a backup
  exists, is replaced with no new copy (the line says so). Only the
  first backup is kept, as for JSON.
- A marker inside a block quote or a list item, or behind a tab, is not a
  marker for sniff-rs; CommonMark could read it as HTML.
- The TOML scanner checks structure, not every rule of TOML (numbers,
  dates, a table defined twice). It does not make a file valid; it refuses
  what it cannot read and never changes text outside its block.
