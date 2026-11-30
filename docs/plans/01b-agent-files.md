# Phase 1b: `sniff-rs agent init` and `sniff-rs agent install`

## Goal

graphify installs itself into about 20 assistants: a skill or rules file,
instructions in the files each assistant reads, and its MCP server
registered. This phase does the same for the main assistants. The user
has approved editing global assistant config, but only through an
explicit `install` command, never as a side effect of anything else.

Depends on 1a (`sniff-rs mcp`).

## Commands

```
sniff-rs agent init [DIR] [--assistant LIST] [--dry-run] [--uninstall]
sniff-rs agent install    [--assistant LIST] [--dry-run] [--uninstall]
sniff-rs agent print      [--assistant NAME]   # the instruction text, to stdout
```

- `init` writes into a project (`DIR`, default `.`).
- `install` writes into the user's home config.
- `--assistant` takes a comma list from `claude`, `cursor`, `codex`,
  `gemini`, `vscode`, `windsurf`, and defaults to all. For `install`,
  only assistants whose config directory already exists are changed;
  the others are reported as "not installed, skipped".
- Every command prints one line per file: `created`, `updated`,
  `unchanged`, `removed`, or `skipped (reason)`. `--dry-run` prints the
  same lines and writes nothing.
- Running a command twice changes nothing the second time; every line
  says `unchanged`.
- Home is `HOME`, or `USERPROFILE` on Windows. Tests point it at a
  temporary directory.

## What each assistant gets

Check every path and schema against the assistant's official
documentation before you write code. Record the URL and the date you
checked in the history doc. If the docs disagree with this table, the
docs win: say so in your report.

| Assistant | `init` (project) | `install` (global) |
|---|---|---|
| claude | `.mcp.json`, `mcpServers."sniff-rs"`; `.claude/skills/sniff-rs/SKILL.md` | `~/.claude/skills/sniff-rs/SKILL.md`; register the server by running `claude mcp add --scope user sniff-rs -- sniff-rs mcp` if `claude` is on `PATH`, else print that command. Never edit `~/.claude.json` directly. |
| cursor | `.cursor/mcp.json`; `.cursor/rules/sniff-rs.mdc` | `~/.cursor/mcp.json` |
| codex | a marked block in `AGENTS.md` | `[mcp_servers.sniff-rs]` in `~/.codex/config.toml`, as a marked block |
| gemini | `.gemini/settings.json`; a marked block in `GEMINI.md` | `~/.gemini/settings.json` |
| vscode | `.vscode/mcp.json` (note: its key is `servers`, with `"type": "stdio"`); a marked block in `.github/copilot-instructions.md` | none: the user `mcp.json` location varies by OS and profile. Print how to add it instead. |
| windsurf | none | `~/.codeium/windsurf/mcp_config.json` |

The server entry is `{"command": "sniff-rs", "args": ["mcp"]}`, plus
whatever each schema requires. An MCP server runs in the project
directory, so `mcp` with no `INPUT` serves the project.

## Editing rules

- **JSON files.**
  - Read the file with `json_support`. If it does not parse as plain
    JSON (for example JSONC with comments), refuse to change that file.
    Print the entry for the user to add by hand.
  - Add or replace only our key (`sniff-rs`) and keep every other key in
    its order.
  - Write with 2-space indentation and a final newline. Before you
    rewrite a file that exists, save a copy as `<file>.sniff-rs-backup`
    once (do not overwrite an older backup).
- **Markdown files.**
  - Our text goes between `<!-- sniff-rs:begin -->` and
    `<!-- sniff-rs:end -->`.
  - Replace an existing block. Otherwise append the block after a blank
    line.
  - Create the file if it is missing.
- **TOML** (`~/.codex/config.toml`): our block goes between
  `# sniff-rs:begin` and `# sniff-rs:end` lines. Before you write, check
  that no other `[mcp_servers.sniff-rs]` table exists outside our block.
  If one does, refuse and say so.
- **Our own files** (`SKILL.md`, `sniff-rs.mdc`): write them whole. On
  `--uninstall`, remove them only if their content is still exactly what
  we wrote. Otherwise keep them and say "kept: edited by you".
- **`--uninstall`** removes our JSON key, our marked blocks and our
  unedited files. It removes a file only if it holds nothing but our
  content. It prints the same per-file lines. It never touches anything
  else.
- **Never follow a symlink out of the project for `init`.** Refuse a
  target that is a symlink.

## The instruction text

One template renders all the variants (SKILL.md with front matter `name`
and `description`, the `.mdc` rule with its front matter, and the
markdown block). The text is under 60 lines:

- what sniff-rs is;
- when to use it: questions about data files, schemas, how files relate,
  or what a folder holds;
- the MCP tools, one line each;
- the CLI fallbacks: `sniff-rs graph .`, `sniff-rs search`,
  `sniff-rs explain`, `sniff-rs <file> - --output-format json`;
- that a graph is a set of claims with confidence, so check `evidence`
  before relying on an INFERRED or AMBIGUOUS link.

`sniff-rs agent print` shows it.

## Oracle

The `agent-files` check in `tools/oracles` (see the executor protocol, step 4). Run every command against a temporary project and a temporary
`HOME`, then parse each written file with an independent parser crate:
- `serde_json` for JSON (with `preserve_order`, so that key order can be
  checked);
- `toml` for TOML;
- `serde_yaml` (or a maintained fork) for front matter.

Check that:
- the server entry has the documented shape;
- other keys survive in order (seed the files with existing servers);
- running twice reports `unchanged`;
- `--uninstall` restores every seeded file byte for byte;
- JSONC input is refused, not damaged.

If the `codex` or `gemini` CLIs are installed, also run their
`mcp list` against the temporary home (`CODEX_HOME`, `HOME`) and check
that `sniff-rs` is listed. If they are not installed, say so; do not
install them. Break one expectation and show that the check fails.

## Tests

Integration tests with `HOME` set to a temporary directory:
- `init` for each assistant;
- `install` with only some config directories present;
- idempotence;
- `--dry-run` writes nothing;
- `--uninstall` round trip;
- a JSONC file refused;
- a foreign `[mcp_servers.sniff-rs]` table refused.

## Docs

- `README.md`, the MCP section: `sniff-rs agent init` / `install`.
- `CHANGELOG.md`.
- `docs/history/36-agent-files.md`: the doc URLs per assistant, with
  the date checked.
