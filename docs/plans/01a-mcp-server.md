# Phase 1a: `sniff-rs mcp`, a stdio MCP server

## Goal

An AI assistant (Claude Code, Cursor, Codex, Gemini CLI, and others)
starts `sniff-rs mcp` and asks the knowledge graph questions through Model
Context Protocol tools. This is how graphify integrates with assistants
(its `query_graph` MCP tool). This server is read-only and hand-rolled,
with no new dependency, on the existing `json_support`.

## Protocol

Read the current MCP specification at https://modelcontextprotocol.io
(the "Base Protocol", "Lifecycle", "Transports: stdio" and "Server
Features: Tools" pages). Record the spec revision you implemented in the
history doc. What the spec says wins over this summary.

- **Transport:**
  - JSON-RPC 2.0 messages, one per line, on stdin and stdout, UTF-8.
  - A message must not contain an embedded newline, so serialize
    compactly.
  - stdout carries only protocol messages. Every log, progress line and
    note goes to stderr. Check that nothing the graph build prints
    reaches stdout.
  - At end of stdin, exit 0.
- **Lifecycle:**
  - `initialize` → reply `{protocolVersion, capabilities: {tools:
    {listChanged: false}}, serverInfo: {name: "sniff-rs", version},
    instructions}`.
  - Version negotiation: if the client's `protocolVersion` is one you
    support, echo it. Otherwise reply with the newest you support.
  - Support every revision from `2024-11-05` up to the newest stable one
    on the site, provided the tool features you use exist in it. Only
    send fields a revision defines; `structuredContent` arrived in
    `2025-06-18`.
  - `instructions` is 5-10 lines that tell the assistant what the tools
    are and when to use them.
  - Ignore `notifications/initialized`, `notifications/cancelled` and any
    other notification. Never answer a notification.
  - `ping` → `{}`.
- **Tools:** `tools/list` and `tools/call`. A tool failure, such as an
  unknown node or bad arguments that the schema allows, is a *result*
  with `isError: true` and a text message. It is not a JSON-RPC error.
- **JSON-RPC errors:**
  - -32700 parse error, with `id: null`;
  - -32600 invalid request, which includes a JSON array, since batches
    were removed from the protocol;
  - -32601 unknown method;
  - -32602 invalid params, such as an unknown tool name or a required
    argument missing.
- **Robustness:**
  - A malformed line never ends the server.
  - A request whose `id` is a string or a number is echoed back exactly.

## CLI

```
sniff-rs mcp [INPUT] [OPTIONS]
```

- `INPUT` defaults to `.`. Assistants start MCP servers in the project
  directory, so `sniff-rs mcp` with no argument serves the current
  project.
- `INPUT` resolves the way the query commands resolve it
  (`load_knowledge_graph_input`): a data directory is graphed in memory;
  a folder `sniff-rs graph` wrote, or a `graph.json`, is read.
- A table-level input (one data file or a dictionary) is an error at
  startup.
- Options: `--samples <N>`, and `--relation`, `--confidence`,
  `--min-score`, which set the default filter for every call. Also
  `-h/--help`.
- Add `MCP_HELP_TEXT`, dispatch `Some("mcp")` in `run()` like the other
  subcommands, add `mcp` to the completions command list, and add a USAGE
  line to `HELP_TEXT`.

## Loading

- Start loading the graph on a background thread at startup, so that
  `initialize` answers at once. A tool call waits for the load. If the
  load fails, every tool call returns `isError: true` with the load error.
- If `INPUT` is a `graph.json` or a graph folder, check the file's
  modified time on each call. Reload when it changes, so a running
  `sniff-rs graph` (or, later, `--watch`) keeps the server fresh.

## Tools

Every graph tool takes these optional filter arguments: `relation`
(array of relation names), `confidence` (`extracted` | `inferred` |
`any`) and `min_score` (number). A filter given in a call replaces the
default filter for that call only. Apply it to a clone of the graph, and
only when a filter is set.

| Tool | Arguments | Returns (text = Markdown, structured = JSON) |
|---|---|---|
| `search` | `query` (string, required), `type` (node type enum), `top` (1-200, default 20) | the `sniff-rs search` result |
| `explain` | `node` (string, required) | the `sniff-rs explain` result for that node |
| `neighbors` | `node` (required), `depth` (1-6, default 1) | the `sniff-rs neighbors` result |
| `path` | `from`, `to` (required), `paths` (1-20, default 1) | the `sniff-rs path` result |
| `subgraph` | `nodes` (array), `communities` (array of int), `depth` (1-6) | a `graph.json` object |
| `communities` | `top`, `members` (bool) | the `sniff-rs communities` result |
| `rank` | `top`, `sort` (`degree` \| `importance`) | the `sniff-rs rank` result |
| `report` | none | the `GRAPH_REPORT.md` text |
| `profile_file` | `path` (required), `samples` | the rich `--output-format json` dictionary of one file |
| `rebuild` | none | re-graph a data directory; only listed when `INPUT` is one |

- **Reuse, don't duplicate.** Call the same functions the CLI commands
  use (`knowledge_graph::search`, `render_search`, `render_neighbors`,
  ...). Where a `run_*` function both computes and prints, split it into
  a function that returns the rendered string and a thin wrapper that
  prints. The CLI output must stay byte-identical; `xtask compare`
  checks that.
- **Text and structure.** Each result has `content: [{type: "text", text:
  <md rendering>}]`. For revisions that support it, it also has
  `structuredContent: <json rendering>`. If the JSON rendering is not an
  object, wrap it: `{"results": [...]}`. Give each tool an `outputSchema`
  only if you can state it exactly; otherwise leave it out.
- **Input schemas.** Write a precise JSON Schema per tool: types,
  `required`, enums for `type`/`sort`/`confidence`, min/max for
  `depth`/`top`/`paths`, and `additionalProperties: false`. Reject
  arguments that break it with -32602.
- **Size cap.** Cap a result's text at 400,000 characters. Truncate at a
  line boundary and append a line that says how much was left out and
  which argument (`top`, `depth`) to narrow.
- **`profile_file` safety.** Only offered when `INPUT` is a data
  directory. Canonicalize the path, and refuse any path that resolves
  outside that directory, symlinks included (`isError`). Use the same
  code path a bare `sniff-rs <file> - --output-format json` uses.

## Oracle

1. The `mcp` check in `tools/oracles` (see the executor protocol, step 4). It uses the official Rust MCP SDK, `rmcp`
   (github.com/modelcontextprotocol/rust-sdk), as the client: it spawns
   `sniff-rs mcp <input>` as a child process over stdio. Check the
   current `rmcp` version and its client and child-process transport API
   in its docs. Run it against
   `sniff-rs mcp tests/fixtures/edge_knowledge_graph`, against a
   `graph.json` written for it by `sniff-rs graph`, and against
   `edge_graph_code`. For each:
   - `initialize`;
   - `list_tools`: every name is present, and every `inputSchema` is a
     valid JSON Schema (check with the `jsonschema` crate);
   - every tool with valid arguments: the structured result must equal
     the CLI's `--output-format json` output for the same query, compared
     as parsed JSON;
   - each tool with invalid arguments: `isError` or -32602 as the table
     above says.
2. A raw-line test in the same crate, which writes lines straight to the
   child's stdin: unknown protocol version,
   malformed JSON, a batch array, an unknown method, a notification
   (no reply), and stdin EOF (exit 0).
3. Break one expectation and show that the check fails.

## Tests

In `tests/integration.rs`, spawn the binary, write JSON-RPC lines to its
stdin, and read its stdout lines:
- initialize with version negotiation;
- `tools/list`;
- one `search` and one `explain` call on `edge_knowledge_graph`;
- an unknown node (`isError`);
- a path outside the root (`isError`);
- malformed JSON (-32700), with the server still answering afterwards;
- an unknown method (-32601);
- EOF exit.

These tests must not need the oracle crate or any program other than the
sniff-rs binary.

## Docs

- `README.md`: a section "Use it from an AI assistant (MCP)". Include
  the one-line registration commands for Claude Code
  (`claude mcp add sniff-rs -- sniff-rs mcp`), Cursor (`.cursor/mcp.json`),
  Codex (`~/.codex/config.toml`) and Gemini CLI (`settings.json`).
  Check each against that assistant's official docs and cite them in the
  history doc.
- `CHANGELOG.md`, under `[Unreleased]` / Added.
- `docs/history/35-mcp-server.md`: the protocol revisions supported, the
  tools, the oracle results, and what is not covered (no resources, no
  prompts, no HTTP transport).
