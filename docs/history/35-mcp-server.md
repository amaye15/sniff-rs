# 35: `sniff-rs mcp`, a read-only MCP server (phase 1a)

An AI assistant (Claude Code, Cursor, Codex, Gemini CLI and others) starts
`sniff-rs mcp` and asks the knowledge graph questions through Model
Context Protocol (MCP) tools. This is how graphify connects to assistants
(its `query_graph` tool). The spec is `docs/plans/01a-mcp-server.md`.

## What changed

- `src/mcp_server.rs` is a new module (no feature gate: the graph code it
  calls has none). It holds the line reader, the JSON-RPC handling, the
  tools, their input schemas, and a checker for those schemas.
- `lib.rs` dispatches `sniff-rs mcp` and holds `MCP_HELP_TEXT`. `HELP_TEXT`
  has a USAGE line for it, and the shell completions list it.
- Code that the CLI and the server share moved into functions, with no
  change to the CLI's output:
  - `read_single_file` is the read part of `run_single_file` (wrappers,
    format detection, the reader). `profile_file` reads a file through it,
    as `sniff-rs FILE - --output-format json` does.
  - `knowledge_graph_routes` holds the checks of `path` over a knowledge
    graph (an unknown node, the same node twice, no route).
  - `subgraph_seeds` holds the seeds of `subgraph`.
  - `apply_filter_flag` parses `--relation`, `--confidence` and
    `--min-score`.
  - `KnowledgeGraph` and its parts derive `Clone`, for the filtered copy.
- No `run_*` function needed a split into "render" and "print": every
  graph query already renders to a string through `knowledge_graph`
  (`render_search`, `render_explain`, `render_neighbors`, `render_paths`,
  `render_communities`, `render_rank`, `render_report`, `to_json`), and
  the server calls those functions.
- No new dependency. `rmcp`, `tokio` and `jsonschema` are in
  `tools/oracles` only.

## The protocol

The current revision on modelcontextprotocol.io (read in December 2026)
is **2026-07-28**. It changed the protocol more than the spec summary
says: it has no `initialize` handshake. The server implements what the
specification says, and these pages are its source:

- 2026-07-28: `basic/index` (messages, `resultType`, `_meta`, error
  codes), `basic/versioning` (negotiation, `UnsupportedProtocolVersionError`
  -32022, the dual-era rules), `basic/transports/stdio`,
  `server/discover`, `server/tools`, `server/utilities/caching`, and the
  changelog.
- 2025-11-25: the changelog (SEP-1303: input validation errors are tool
  errors).
- 2025-06-18: `server/tools` (structured content, output schemas; invalid
  arguments are protocol errors).
- 2025-03-26: `basic` (a server MUST receive JSON-RPC batches).
- 2024-11-05: `basic/lifecycle` and the schema (`instructions` is in
  `InitializeResult`).

The server is "dual-era" in the words of 2026-07-28: it serves legacy
clients (with `initialize`) and modern clients (with the revision in each
request) in the same process.

| Revision | Start | What the server adds or changes |
|---|---|---|
| 2024-11-05 | `initialize` | tools with `name`, `description`, `inputSchema`; results with `content` and `isError` |
| 2025-03-26 | `initialize` | tool `annotations` (`readOnlyHint: true`, `openWorldHint: false`); JSON-RPC batches are answered |
| 2025-06-18 | `initialize` | `structuredContent`, the `outputSchema` of `subgraph`, a tool's `title` and `_meta`; batches are refused again |
| 2025-11-25 | `initialize` | an argument that breaks the input schema is a tool error (`isError`), not -32602 |
| 2026-07-28 | `server/discover`, or any request | `resultType: "complete"` and `_meta["io.modelcontextprotocol/serverInfo"]` in every result; `ttlMs` and `cacheScope` on `server/discover` and `tools/list` |

### Lifecycle and negotiation

- `initialize`: a legacy revision the server speaks (2024-11-05 to
  2025-11-25) is echoed. Any other revision gets 2025-11-25, the newest
  revision with the handshake: an unknown one (the planner's decision: a
  client that sends `initialize` is a handshake-era client), and also
  2026-07-28. The 2026-07-28 page `basic/versioning`, section "Backward
  Compatibility with Initialization-Based Versions", says:

  > A dual-era **server** selects its behavior from how the client opens:
  >
  > * A request carrying modern per-request `_meta` is served statelessly
  >   according to this revision.
  > * An `initialize` request selects legacy semantics, scoped to the stdio
  >   process (stdio) or the session (HTTP), as specified by the negotiated
  >   legacy protocol version.

  and its compatibility matrix says, for a legacy client and a dual-era
  server: "Works. The server answers `initialize` and serves the client
  according to the negotiated legacy revision." The page has no sentence
  on which revision answers an `initialize` that names one the server does
  not speak; both passages say that the answer is a legacy revision. So
  no answer to `initialize` carries the modern fields. (Before this
  change, an unknown revision got 2026-07-28 and 2026-07-28 was echoed.)
  The agreed revision holds for the requests that name none. A second
  `initialize` agrees again.
- A request whose `params._meta` names
  `io.modelcontextprotocol/protocolVersion` is served in that revision,
  whatever `initialize` agreed. An unknown revision gives -32022 with
  `data.supported` (newest first) and `data.requested`. In 2026-07-28 a
  request also needs `io.modelcontextprotocol/clientCapabilities` (an
  object), else -32602.
- A request with no revision before `initialize` gets -32602, which names
  both ways to give one. `ping` is the exception: a legacy client may ping
  before `initialize`, so it gets `{}`.
- `server/discover` lists the five revisions, the `tools` capability
  (`listChanged: false`), the instructions, `ttlMs` 300,000 and
  `cacheScope` "private".
- Notifications are never answered (`notifications/initialized`,
  `notifications/cancelled` and any other). A request without an id is a
  notification, so it is not run. A response (an object with `result` or
  `error` and no `method`) is dropped: the server sends no requests.
- `ping` gives `{}` in every revision. 2026-07-28 removed `ping`; the
  server still answers it.

### Messages and errors

- One JSON-RPC message per line on stdin, one reply per line on stdout,
  serialized compactly (a string never holds a raw newline). A trailing
  `\r` is dropped. A blank line is skipped. A last line with no newline is
  read.
- stdout carries only replies. The start line, "graphed N files", and any
  note go to stderr. The source has no `print!` outside the CLI front ends
  and the help texts, and the only child process the graph build can
  start (`git`, when a config asks for it) runs with captured output.
- -32700: invalid UTF-8, or JSON that does not parse (deep nesting stops
  at 128 levels in `json_support`). The id is `null`.
- -32600: a message that is not an object, an id that is not a string or a
  number, `jsonrpc` other than `"2.0"`, a `method` that is not a string, a
  line longer than 4 MiB, and an array (a batch) outside 2025-03-26. In a
  2025-03-26 session a batch gets an array of replies (none for
  notifications), an empty batch gets one -32600, and `initialize` inside
  a batch gets -32600.
- -32601: an unknown method.
- -32602: `params` that is not an object, an unknown tool, a missing tool
  name, `arguments` that is not an object, a `cursor` (every tool is on one
  page), no revision (see above), and, before 2025-11-25, arguments that
  break the input schema.
- -32603: a panic inside a message (the panic text goes to stderr). The
  server goes on with the next line.
- An id that is a string or a number goes back as the client wrote it:
  the server copies its raw text out of the line, so `1.0`, `1e3`, `-0`
  and `12345678901234567890` come back unchanged.

## The tools

| Tool | Arguments | Text | Structured (from 2025-06-18) |
|---|---|---|---|
| `search` | `query` (required), `type`, `top` 1-200 (20) | `sniff-rs search` md | `sniff-rs search --output-format json` |
| `explain` | `node` (required) | `explain` md | `explain` json |
| `neighbors` | `node` (required), `depth` 1-6 (1) | `neighbors` md | `neighbors` json |
| `path` | `from`, `to` (required), `paths` 1-20 (1) | `path` md | `path` json |
| `subgraph` | `nodes`, `communities`, `depth` 1-6 (1) | `subgraph --output-format md` | the `graph.json` object (`subgraph` json) |
| `communities` | `top`, `members` | `communities` md | `communities` json |
| `rank` | `top`, `sort` (`degree` or `importance`) | `rank` md | `rank` json |
| `report` | none | `GRAPH_REPORT.md` | none (no JSON form) |
| `profile_file` | `path` (required), `samples` | `sniff-rs FILE -` | `sniff-rs FILE - --output-format json` |
| `rebuild` | none | the new counts | none (no JSON form) |

- Every graph tool also takes `relation` (an array of relation names, at
  least one), `confidence` (`extracted`, `inferred` or `any`) and
  `min_score` (a number). When a call gives any of the three, its filter
  replaces the filter of `--relation`, `--confidence` and `--min-score` for
  that call (`confidence: "any"` alone clears a default). The values go
  through the CLI's own parser. A filter applies to a copy of the graph,
  and only when one is set.
- `profile_file` and `rebuild` are listed only when `INPUT` is a data
  folder. `profile_file` joins a relative `path` to `INPUT`, resolves it
  with `canonicalize` (every symlink followed), and refuses a result
  outside the canonical folder, or a path that is no file, with a tool
  error. It then reads the path as given (joined to `INPUT`), so the file
  name in the dictionary and in an error is the one that
  `sniff-rs INPUT/PATH -` prints. A process that can replace a file in the
  folder between the check and the read could make it read another file;
  such a process can already read that file itself. An archive of several
  files is refused too: the CLI profiles it as one combined dataset, which
  is not one file.
- An input schema states the types, `required`, the enums (`type`, `sort`,
  `confidence`, the relation names), `minimum`/`maximum` for `top`,
  `depth`, `paths` and `samples`, `minLength` 1 for node names, and
  `additionalProperties: false`. The server checks arguments against the
  same schema objects it lists, with a checker for the keywords it uses.
- `outputSchema`: only `subgraph` has one, the published `graph.json`
  schema (`sniff-rs graph --schema`, draft-07). The other JSON forms have
  no published schema that states them exactly, so they have none.
- Each tool has `_meta["anthropic/maxResultSizeChars"]: 400000`, from
  2025-06-18 on. Claude Code then keeps a result of up to 400,000
  characters in the conversation instead of in a file (its default is
  50,000).
- A structured result that is not an object is wrapped as
  `{"results": ...}`. Every JSON form of the CLI is an object today.
- Size: the text is cut at a line end to at most 400,000 characters, with
  a last line that says how many characters and lines were left out and
  which argument to narrow. A structured result is never cut: one over
  4,000,000 bytes is a tool error that names the argument to narrow.
- A tool error is a result with `isError: true` and the error text: an
  unknown node, the same node twice, no route, no seed, an unknown
  community, a path out of the folder, a file that does not read, a failed
  load. Its text is the error that the CLI prints after `Error: `.

## Loading

- With no `INPUT`, the server serves the folder in the environment
  variable `CLAUDE_PROJECT_DIR` when it is set and not empty, else `.`
  (the planner's decision). Claude Code sets that variable to the project
  root for the servers it starts, and its docs say a server should not
  depend on its working directory. A given `INPUT` always wins. `INPUT` is
  sorted the way
  `load_knowledge_graph_input` sorts it: a folder that `sniff-rs graph`
  wrote, or a `graph.json`, is read; another folder is graphed. A single
  data file or a dictionary is refused at the start (exit 1, nothing on
  stdout).
- The load runs on a thread with an 8 MiB stack (the main thread's), so
  `initialize` answers at once. The first tool call waits for it. A failed
  load makes every graph tool a tool error with the load error.
- For a `graph.json` (or the folder that holds it), each tool call checks
  the modified time of the file. When it changed, or when the last read
  failed, the file is read again. The time is taken before the read, so a
  write that ends during the read shows at the next call.
- `rebuild` graphs the folder again on the same kind of thread and keeps
  the old graph if that fails.
- At the end of stdin the server exits 0, also while a load still runs.
- One message is at most 4 MiB (`MAX_LINE`). A longer line is read to its
  end and dropped, with -32600, so a line never holds more than 4 MiB plus
  the 8 KiB of the stdin buffer.
- Messages run one at a time, in order. That is also the server's rate
  limit.

## Verification

### The oracle: `mcp-check`

`tools/oracles/src/mcp_check.rs` (see the oracle README). The client is
`rmcp` 3.12.1, the official Rust SDK of MCP, with its child-process stdio
transport. `rmcp` knows all five revisions, so the check runs a session in
each: the legacy `initialize` of 2024-11-05, 2025-03-26, 2025-06-18 and
2025-11-25, and `server/discover` (`ClientLifecycleMode::Discover`) of
2026-07-28. `jsonschema` 0.64 checks each `inputSchema` and the
`outputSchema` against their meta-schemas, and is the independent judge of
which bad arguments break a schema. The CLI's own output is the expected
result: the Markdown text, and the `--output-format json` document as
parsed JSON.

The inputs: `tests/fixtures/edge_knowledge_graph`, a `graph.json` that
`sniff-rs graph` writes for the run (its report must equal the
`GRAPH_REPORT.md` beside it), `tests/fixtures/edge_graph_code`, and a
server started with `--confidence extracted` (in 2025-06-18 and
2026-07-28). Each session calls every tool: about 30 valid calls (node ids
come from `rank`; `search` words from their labels; filters; six
`profile_file` files spread over each folder), the schema-valid calls that
must fail (an unknown node, the same node twice, no seed, an unknown
community, two paths out of the folder, a missing file), 28 to 32 bad
calls, and an unknown tool. A raw-line part makes 47 checks on lines it
writes straight to the child's stdin (`initialize` with each revision and
two unknown ones, malformed JSON, invalid UTF-8, a 5 MiB line, 100,000
nested brackets, batches in 2025-11-25 and in 2025-03-26, an unknown
method, notifications and a response with no reply, six ids echoed byte
for byte, three invalid ids, `jsonrpc` 1.0, array params, a cursor,
`server/discover`, an unknown modern revision, a modern request with no
`clientCapabilities`, and exit status 0 at the end of stdin three times).

Results:

- The first run had 10 problems, all in the oracle: its "outside the
  folder" path (`../../Cargo.toml` from `tests/fixtures/X`) named a file
  that does not exist. The check now uses `..` and a file it writes in its
  scratch folder.
- Then: **18 sessions, 3,527 checks, 0 problems** (7 s; the count
  includes two "outside the folder" calls per data session). See "After
  the planner's two decisions" for the count of the final binary.
- `--break` (the CLI side of `communities` runs with `--top 1`): **24
  problems in 15 sessions, exit status 1**. The text differs in every
  revision; the structured result differs from 2025-06-18 on.
- Real files: `mcp-check DIR...` also serves folders given on its command
  line. On `docs/history` (36 Markdown files) and `tools/oracles/src` (40
  Rust files) it first found one real difference, in 6 calls of each
  `docs/history` session: a `profile_file` error named the absolute
  canonical path, where the CLI names the path as given. `profile_file`
  now reads the path as given after the check (see "The tools"). Then all
  10 sessions of the two folders agree (2,344 checks; 28 sessions and
  5,871 checks, 0 problems, in that run). A third folder,
  `tools/xtask/src`, has fewer than 3 nodes and is skipped.

### Tests

- `src/mcp_server.rs`: 7 unit tests (the bounded line reader, raw ids,
  revisions, the text cap, the schema checker, the call filter, the
  default `INPUT`).
- `tests/integration.rs`: 12 tests that drive the binary over stdin and
  stdout (the list of the spec, plus the 2024-11-05 tool fields, the
  2025-11-25 schema errors, a symlink out of the folder on Unix, a modern
  session, `CLAUDE_PROJECT_DIR` as the default `INPUT` (set, and empty),
  and an explicit `INPUT` that wins over it). They need only the sniff-rs binary.
- `src/fuzz_tests.rs`: `fuzz_mcp_messages`, `fuzz_mcp_stream`, and
  `mcp_survives_long_lines_deep_nesting_and_bad_utf8` (see below).

### Hostile input

The JSON-RPC line reader and the message handling are a new parser, so
they joined the fuzz harness of `34-graph-parser-fuzzing.md`. A server over
a scratch folder of three files runs with `catch_panics` off, so the
harness sees a panic. `fuzz_mcp_messages` mutates single messages of every
kind (and runs up to 8 lines of one input); after each input a `ping` must
still get its answer. `fuzz_mcp_stream` mutates whole streams (initialize,
notifications, lists, batches, garbage; up to 32 lines, each of any
length) through `serve`. Every reply must be one line of valid JSON. The
mutations include bit flips, truncation, long runs (up to 100,000 bytes),
deep nesting (up to 10,000 levels), and tokens such as `\ud800`, `1e999`,
`\xff` and a bare `\r`.

- The first default run (300 inputs) failed `fuzz_mcp_stream` twice on
  time, not on a panic: one input held 1,164 tool calls (6.0 s), another
  318 `tools/list` calls (6.1 s). A debug build takes about 5 ms for a small
  tool call and 19 ms for a `tools/list` (17 KB of JSON); the release build
  takes 0.44 ms for a `tools/list`. The cost is linear in the number of
  messages, so the targets now bound the lines of one input.
- Default run (300 inputs per target, debug): pass.
- **20,000 inputs per target, inputs up to 1 MiB, debug build: pass, no
  panic, no call over the 2 s budget** (329 s).
- The fixed test sends one line over 4 MiB (-32600), 1,000,000 open
  brackets (-32700), invalid UTF-8 (-32700), a lone surrogate in an id
  (-32700) and a cut last message (-32700), with a `ping` after each that
  is answered.

The memory of one line is bounded by `MAX_LINE` (4 MiB) plus the stdin
buffer; the unit test checks that a dropped line leaves at most the limit
plus one chunk in the buffer. A reply is bounded by the text cap (400,000
characters) and the structured cap (4,000,000 bytes), well under the 16 MiB
line limit of the `rmcp` reader.

### Output of the existing commands

`xtask compare` does not run the graph queries, so a script ran both
binaries on 237 command lines: `search`, `explain`, `neighbors`, `path`,
`subgraph`, `communities` and `rank` over two folders, a `graph.json` and
a graph folder, in md and json, with filters, bad filter values and every
error of `path` and `subgraph`; the table-level `rank`, `explain` and `path`
on an INI file and a CSV file; single-file profiles in md, json and sql;
`--help`; `mcp --help`; and two completion scripts. Exit code, stdout and
stderr agree on 233. The 4 that differ are intended: `--help` (the new
USAGE line), `mcp --help` (before, `mcp` was an input path and `--help`
printed the main help), and the bash and zsh completions (the new
command).

`xtask compare` of the `main` binary and the final binary on
`tests/fixtures`: **3,715 runs, 0 differ**. (The same count, 0 differ,
for the binary with only the refactor, before the server existed.)

### The rest of the list

- `cargo +nightly test --release`: 938 unit tests pass (16 ignored), 910
  integration tests pass. A first run had one failure: the older target
  `fuzz_image_metadata_jpeg` took 2.4 s for one input, over its 2 s budget,
  while the machine had a load average near 100. The same input alone
  takes 0.7 to 1.0 s, and the rerun passed. This is the timing risk that
  the backlog of `docs/plans/README.md` already names.
- `cargo test --release --no-default-features`: 347 integration tests
  pass (the MCP tests included); 615 unit tests pass and one fails on time
  only: the same `fuzz_image_metadata_jpeg` input took 2.1 s at a load
  average near 200. Alone, that target passes in the minimal build, and
  the 9 MCP unit and fuzz tests pass there too.
- `cargo +nightly fmt --check`: clean. The CI lint (clippy with the
  allowed lints of `CLAUDE.md`): clean after one fix (six needless
  borrows in the new `run_single_file` code).
- `tools/oracles`: `cargo fmt --check` and `cargo clippy --all-targets --
  -D warnings` are clean; its 87 tests pass.
- `xtask features`: 39 features checked, 0 with problems.
- `xtask sweep` of the final binary: 3,774 runs, 0 problems.

### After the planner's two decisions

Two changes came after the review: `initialize` answers 2025-11-25 for a
revision that is not a legacy one it speaks, and `CLAUDE_PROJECT_DIR` is
the default `INPUT`. The checks they touch ran again:

- `cargo +nightly test --release --no-fail-fast`: 939 unit tests pass (16
  ignored), 912 integration tests pass; no timing failure.
- `cargo test --release --no-default-features --no-fail-fast`: 617 unit
  tests pass (13 ignored), 349 integration tests pass; no timing failure.
- `cargo +nightly fmt --check` and the CI lint: clean. `tools/oracles`:
  `fmt`, `clippy` clean; 87 tests pass.
- `mcp-check` on the fixtures: **18 sessions, 3,530 checks, 0 problems**
  (the raw-line part now has 47 checks: `initialize` with each of the
  five revisions and two unknown ones, each with its expected revision and
  no `resultType`). `--break`: 24 problems in 15 sessions, exit status 1.
- `xtask compare` of the `main` binary and the new binary: 3,715 runs,
  0 differ.

## Registration (README)

The README section "Use it from an AI assistant (MCP)" gives one
registration for each assistant. Each was checked against the
assistant's own documentation in December 2026:

- Claude Code (code.claude.com/docs/en/mcp): `claude mcp add [options]
  <name> -- <command> [args...]`; the `--` comes before the server's
  command; `--scope project` writes `.mcp.json`. The same page documents
  `_meta["anthropic/maxResultSizeChars"]` (up to 500,000) and the 50,000
  character default.
- Cursor (cursor.com/docs/context/mcp): the address now redirects to
  docs.grok.com/build/agents-window/mcp, a page for "Grok Build" that
  still documents `.cursor/mcp.json` (project) and `~/.cursor/mcp.json`
  (global) with `{"mcpServers": {NAME: {"command", "args", "env"}}}`.
- Codex (developers.openai.com/codex/mcp, which redirects to
  learn.chatgpt.com/docs/extend/mcp): `[mcp_servers.NAME]` with `command`
  and `args` in `~/.codex/config.toml`, or `.codex/config.toml` in a
  trusted project; `codex mcp add NAME -- COMMAND`.
- Gemini CLI (geminicli.com/docs/tools/mcp-server): `mcpServers` with
  `command` and `args` in `~/.gemini/settings.json` or
  `.gemini/settings.json`; `gemini mcp add NAME COMMAND [args...]`. The
  page asks for no underscore in a server name; `sniff-rs` has none.

## Not covered

- No resources, no prompts, no completions, no logging, no subscriptions
  (`subscriptions/listen` is an unknown method), no multi round-trip
  requests, no tasks extension.
- No HTTP transport: stdio only.
- `listChanged` is false: the tool list is fixed when the server starts.
- `notifications/cancelled` cannot stop a call that runs: messages run one
  at a time, so a cancel is read after the call ends.
- `profile_file` does not profile an archive of several files, a Delta or
  Iceberg table folder, or stdin.
- `explain` has no `depth` argument (the spec lists only `node`); the CLI's
  `explain --depth` is not reachable through the server.
- The text of a result is the Markdown, not the serialized JSON that the
  2025-06-18 specification recommends ("SHOULD") beside structured
  content. The spec of this phase chose Markdown, which reads better for a
  model; the JSON is in `structuredContent`.
- No project variable of another assistant is read. For Cursor, Codex and
  Gemini CLI the user gives `INPUT`, or (Codex and Gemini CLI, whose docs
  list it) a `cwd` setting.
