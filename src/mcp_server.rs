//! `sniff-rs mcp`: a read-only Model Context Protocol server on standard
//! input and output. The design and its verification are in
//! `docs/history/35-mcp-server.md`.
//!
//! Each line of standard input is one JSON-RPC message, and each answer is
//! one line of standard output. Nothing else goes to standard output: notes
//! and progress go to standard error. The server speaks both eras of the
//! protocol:
//!
//! - the legacy revisions (2024-11-05 to 2025-11-25), where the client opens
//!   with `initialize` and the agreed revision holds for the whole session;
//! - the modern revision (2026-07-28), where every request names its
//!   revision in `params._meta`, and `server/discover` lists what the
//!   server supports.
//!
//! A result carries only the fields that its revision defines. The tools
//! call the functions of the CLI query commands: the text of a result is
//! what the command prints in Markdown, and the structured result is what
//! it prints with `--output-format json`.

use super::*;
use knowledge_graph::{GraphFilter, KnowledgeGraph};
use std::io::{BufRead, Write};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;
use std::time::SystemTime;

/// The revisions this server speaks, oldest first: every stable revision
/// from the first one to the newest that modelcontextprotocol.io lists.
const REVISIONS: [&str; 5] = [
    "2024-11-05",
    "2025-03-26",
    "2025-06-18",
    "2025-11-25",
    "2026-07-28",
];

/// One revision this server speaks. The names are dates, so they sort in
/// time order.
#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Debug)]
pub(crate) struct Rev(&'static str);

impl Rev {
    /// The newest revision that opens with `initialize`.
    const NEWEST_LEGACY: Rev = Rev("2025-11-25");
    /// The newest revision.
    const NEWEST: Rev = Rev("2026-07-28");

    fn parse(s: &str) -> Option<Rev> {
        REVISIONS.iter().find(|r| **r == s).map(|r| Rev(r))
    }

    /// No `initialize`: each request names its revision, and each result
    /// has `resultType` and the server's identity in `_meta`.
    fn modern(self) -> bool {
        self >= Rev("2026-07-28")
    }

    /// `structuredContent`, `outputSchema`, and the `title` and `_meta` of
    /// a tool.
    fn structured(self) -> bool {
        self >= Rev("2025-06-18")
    }

    /// The `annotations` of a tool.
    fn annotations(self) -> bool {
        self >= Rev("2025-03-26")
    }

    /// JSON-RPC batches. Only 2025-03-26 has them: 2025-06-18 removed them.
    fn batches(self) -> bool {
        self == Rev("2025-03-26")
    }

    /// Arguments that break a tool's input schema give a tool error
    /// (`isError`), not the protocol error -32602 (SEP-1303, 2025-11-25).
    fn schema_errors_are_tool_errors(self) -> bool {
        self >= Rev("2025-11-25")
    }
}

/// The longest message this server reads: 4 MiB. A longer line is read to
/// its end and dropped, so one line never holds more memory than this.
pub(crate) const MAX_LINE: usize = 4 * 1024 * 1024;
/// The most characters of text in one tool result. Longer text is cut at a
/// line end, with a note that says how much was left out.
const MAX_TEXT_CHARS: usize = 400_000;
/// The most bytes of one structured result. A larger one is a tool error
/// that names the argument to narrow; it is never cut.
const MAX_STRUCTURED_BYTES: usize = 4_000_000;
/// How long a client can keep the tool list and the discovery result
/// (2026-07-28 caching), in milliseconds.
const LIST_TTL_MS: u64 = 300_000;

const PARSE_ERROR: i64 = -32700;
const INVALID_REQUEST: i64 = -32600;
const METHOD_NOT_FOUND: i64 = -32601;
const INVALID_PARAMS: i64 = -32602;
const INTERNAL_ERROR: i64 = -32603;
/// `UnsupportedProtocolVersionError` (2026-07-28).
const UNSUPPORTED_PROTOCOL_VERSION: i64 = -32022;

const META_VERSION: &str = "io.modelcontextprotocol/protocolVersion";
const META_CAPABILITIES: &str = "io.modelcontextprotocol/clientCapabilities";
const META_SERVER_INFO: &str = "io.modelcontextprotocol/serverInfo";

/// `sniff-rs mcp [INPUT] [OPTIONS]`.
pub(crate) fn run_mcp(raw: &[String]) -> Result<()> {
    let mut input: Option<PathBuf> = None;
    let mut samples: Option<usize> = None;
    let mut filter = GraphFilter::default();
    let mut no_ignore = false;
    let mut i = 0;
    while i < raw.len() {
        let arg = raw[i].as_str();
        if arg == "-h" || arg == "--help" {
            print!("{MCP_HELP_TEXT}");
            std::process::exit(0);
        }
        if arg == "--no-ignore" {
            no_ignore = true;
            i += 1;
            continue;
        }
        if let Some(rest) = arg.strip_prefix("--") {
            let (name, inline_value) = match rest.split_once('=') {
                Some((n, v)) => (n, Some(v.to_string())),
                None => (rest, None),
            };
            let value = match inline_value {
                Some(v) => v,
                None => {
                    i += 1;
                    raw.get(i)
                        .cloned()
                        .ok_or_else(|| anyhow!("--{name} requires a value"))?
                }
            };
            match name {
                "samples" => {
                    samples = Some(value.parse().ok().filter(|n: &usize| *n > 0).ok_or_else(
                        || anyhow!("--samples must be a positive integer, got {value:?}"),
                    )?);
                }
                "relation" | "confidence" | "min-score" => {
                    apply_filter_flag(&mut filter, name, &value)?;
                }
                other => bail!("unrecognized flag --{other}"),
            }
        } else if input.is_none() {
            input = Some(PathBuf::from(arg));
        } else {
            bail!("expected [INPUT] (see sniff-rs mcp --help)");
        }
        i += 1;
    }
    let input = input.unwrap_or_else(|| default_input(std::env::var_os("CLAUDE_PROJECT_DIR")));
    let mut server = Server::start(input, samples, filter, no_ignore)?;
    eprintln!(
        "sniff-rs mcp: serving {} on standard input and output (MCP {})",
        server.input.display(),
        REVISIONS.join(", ")
    );
    let stdin = std::io::stdin();
    let mut stdout = std::io::stdout();
    server.serve(stdin.lock(), &mut stdout)
}

/// `INPUT` when the command line gives none: the value of
/// `CLAUDE_PROJECT_DIR` when it is set and not empty, else `.`. Claude Code
/// sets that variable to the project root for the servers it starts, and
/// it does not promise to start them in that folder.
fn default_input(project_dir: Option<std::ffi::OsString>) -> PathBuf {
    match project_dir {
        Some(dir) if !dir.is_empty() => PathBuf::from(dir),
        _ => PathBuf::from("."),
    }
}

/// Where the graph comes from.
enum Source {
    /// A folder of data files, graphed in memory. `root` is its canonical
    /// path: `profile_file` reads only files inside it.
    DataDir { root: PathBuf },
    /// A `graph.json` that `sniff-rs graph` wrote (`watch`), named directly
    /// or by the folder it is in. It is read again when it changes.
    GraphFile { watch: PathBuf },
}

/// What `INPUT` is, decided the way `load_knowledge_graph_input` decides
/// it, without reading anything yet.
fn classify(input: &Path) -> Result<Source> {
    if input.is_dir()
        && input.join(knowledge_graph::MARKER_FILE).is_file()
        && input.join("graph.json").is_file()
    {
        return Ok(Source::GraphFile {
            watch: input.join("graph.json"),
        });
    }
    if input.is_dir() {
        let root =
            fs::canonicalize(input).with_context(|| format!("failed to resolve {input:?}"))?;
        return Ok(Source::DataDir { root });
    }
    if input.is_file() && knowledge_graph::looks_like_graph_json(input) {
        return Ok(Source::GraphFile {
            watch: input.to_path_buf(),
        });
    }
    if !input.exists() {
        bail!("{input:?} does not exist");
    }
    bail!(
        "mcp serves a knowledge graph (a directory, or a graph.json from `sniff-rs graph`); {input:?} is a table-level input"
    )
}

/// One tool result before it is put in a response.
pub(crate) struct Output {
    /// The Markdown text.
    text: String,
    /// The JSON document, when the revision has structured results and
    /// the CLI command has a JSON form.
    structured: Option<JsonValue>,
}

pub(crate) struct Server {
    /// `INPUT` as given (`rank` prints it).
    input: PathBuf,
    source: Source,
    samples: Option<usize>,
    /// `--no-ignore`: a served directory is walked without its
    /// `.gitignore` and `.sniff-rs-ignore` rules.
    no_ignore: bool,
    /// The filter of `--relation`, `--confidence` and `--min-score`.
    filter: GraphFilter,
    /// The revision that `initialize` agreed on.
    session: Option<Rev>,
    /// The first load, while it runs on its own thread.
    pending: Option<std::thread::JoinHandle<Result<KnowledgeGraph>>>,
    graph: std::result::Result<Arc<KnowledgeGraph>, String>,
    /// The modified time of a `graph.json` when it was read.
    read_at: Option<SystemTime>,
    tools: Vec<Tool>,
    /// Whether a panic in a message becomes an error response. The fuzz
    /// tests turn this off so that they see the panic.
    pub(crate) catch_panics: bool,
}

/// Starts the load of the graph on a thread with the stack of a main
/// thread, so `initialize` can answer at once.
fn spawn_load(
    input: PathBuf,
    samples: Option<usize>,
    no_ignore: bool,
) -> Result<std::thread::JoinHandle<Result<KnowledgeGraph>>> {
    std::thread::Builder::new()
        .name("sniff-rs-graph".to_string())
        .stack_size(8 * 1024 * 1024)
        .spawn(move || load_graph(&input, samples, no_ignore))
        .context("failed to start the thread that loads the graph")
}

fn load_graph(input: &Path, samples: Option<usize>, no_ignore: bool) -> Result<KnowledgeGraph> {
    load_knowledge_graph_input(input, samples, no_ignore)?
        .ok_or_else(|| anyhow!("{input:?} is no longer a directory or a graph.json"))
}

fn joined(
    outcome: std::thread::Result<Result<KnowledgeGraph>>,
) -> std::result::Result<Arc<KnowledgeGraph>, String> {
    match outcome {
        Ok(Ok(kg)) => Ok(Arc::new(kg)),
        Ok(Err(e)) => Err(format!("the graph could not be loaded: {e:?}")),
        Err(_) => {
            Err("the graph load stopped on an internal error (a panic; see stderr)".to_string())
        }
    }
}

fn modified(path: &Path) -> Option<SystemTime> {
    fs::metadata(path).and_then(|m| m.modified()).ok()
}

impl Server {
    /// Checks `input` and starts loading its graph in the background.
    pub(crate) fn start(
        input: PathBuf,
        samples: Option<usize>,
        filter: GraphFilter,
        no_ignore: bool,
    ) -> Result<Server> {
        let source = classify(&input)?;
        // The time is taken before the read, so a write that ends during
        // the read shows as a change at the next call.
        let read_at = match &source {
            Source::GraphFile { watch } => modified(watch),
            Source::DataDir { .. } => None,
        };
        let pending = Some(spawn_load(input.clone(), samples, no_ignore)?);
        let tools = tools_for(&source);
        Ok(Server {
            input,
            source,
            samples,
            no_ignore,
            filter,
            session: None,
            pending,
            graph: Err("the graph is not loaded yet".to_string()),
            read_at,
            tools,
            catch_panics: true,
        })
    }

    /// Answers messages until the end of `input`.
    pub(crate) fn serve<R: BufRead, W: Write>(&mut self, mut input: R, out: &mut W) -> Result<()> {
        let mut line = Vec::new();
        loop {
            let reply = match read_line(&mut input, &mut line, MAX_LINE)
                .context("failed to read standard input")?
            {
                Line::End => return Ok(()),
                Line::TooLong(n) => Some(error_line(
                    None,
                    INVALID_REQUEST,
                    &format!(
                        "Invalid Request: the message is {n} bytes long, more than the {MAX_LINE} bytes that this server reads; it was skipped"
                    ),
                    None,
                )),
                Line::Complete => self.handle_line(&line),
            };
            let Some(mut reply) = reply else {
                continue;
            };
            reply.push('\n');
            let written = out.write_all(reply.as_bytes()).and_then(|()| out.flush());
            match written {
                Ok(()) => {}
                // The client has gone: there is no one left to answer.
                Err(e) if e.kind() == std::io::ErrorKind::BrokenPipe => return Ok(()),
                Err(e) => return Err(Error::from(e)).context("failed to write standard output"),
            }
        }
    }

    /// The answer to one line, if it needs one.
    pub(crate) fn handle_line(&mut self, line: &[u8]) -> Option<String> {
        if !self.catch_panics {
            return self.handle_line_inner(line);
        }
        match catch_unwind(AssertUnwindSafe(|| self.handle_line_inner(line))) {
            Ok(reply) => reply,
            Err(_) => Some(error_line(
                None,
                INTERNAL_ERROR,
                "Internal error: the server stopped on this message (a panic; see stderr)",
                None,
            )),
        }
    }

    fn handle_line_inner(&mut self, line: &[u8]) -> Option<String> {
        let line = line.strip_suffix(b"\r").unwrap_or(line);
        if line
            .iter()
            .all(|b| matches!(b, b' ' | b'\t' | b'\r' | b'\n'))
        {
            return None;
        }
        let Ok(text) = std::str::from_utf8(line) else {
            return Some(error_line(
                None,
                PARSE_ERROR,
                "Parse error: the message is not valid UTF-8",
                None,
            ));
        };
        match json_support::from_str(text) {
            Err(e) => Some(error_line(
                None,
                PARSE_ERROR,
                &format!("Parse error: {e}"),
                None,
            )),
            Ok(JsonValue::Object(msg)) => self.handle_message(text, &msg, false),
            Ok(JsonValue::Array(items)) => self.handle_batch(text, &items),
            Ok(_) => Some(error_line(
                None,
                INVALID_REQUEST,
                "Invalid Request: a message is a JSON object",
                None,
            )),
        }
    }

    /// A JSON array. Only revision 2025-03-26 has batches; for the others
    /// an array is an invalid request.
    fn handle_batch(&mut self, text: &str, items: &[JsonValue]) -> Option<String> {
        if !self.session.is_some_and(Rev::batches) {
            return Some(error_line(
                None,
                INVALID_REQUEST,
                "Invalid Request: a JSON array (a batch) is not a message of this MCP revision; only 2025-03-26 has batches. Send one message per line",
                None,
            ));
        }
        if items.is_empty() {
            return Some(error_line(
                None,
                INVALID_REQUEST,
                "Invalid Request: the batch is empty",
                None,
            ));
        }
        let raws = raw_elements(text);
        let mut replies = Vec::new();
        for (i, item) in items.iter().enumerate() {
            let reply = match item {
                JsonValue::Object(msg) => {
                    self.handle_message(raws.get(i).copied().unwrap_or("{}"), msg, true)
                }
                _ => Some(error_line(
                    None,
                    INVALID_REQUEST,
                    "Invalid Request: a message is a JSON object",
                    None,
                )),
            };
            replies.extend(reply);
        }
        (!replies.is_empty()).then(|| format!("[{}]", replies.join(",")))
    }

    /// One JSON-RPC object. `text` is its own text, which holds the id as
    /// the client wrote it.
    fn handle_message(
        &mut self,
        text: &str,
        msg: &json_support::Map,
        in_batch: bool,
    ) -> Option<String> {
        let id = match msg.get("id") {
            None => None,
            Some(v @ (JsonValue::String(_) | JsonValue::Number(_))) => {
                Some(raw_member(text, "id").map_or_else(|| v.to_string(), str::to_string))
            }
            Some(_) => {
                return Some(error_line(
                    None,
                    INVALID_REQUEST,
                    "Invalid Request: id must be a string or a number",
                    None,
                ));
            }
        };
        let method = msg.get("method");
        if method.is_none() && (msg.get("result").is_some() || msg.get("error").is_some()) {
            // A response. This server sends no requests, so nothing waits
            // for it, and a response is never answered.
            return None;
        }
        if msg.get("jsonrpc").and_then(JsonValue::as_str) != Some("2.0") {
            return Some(error_line(
                id.as_deref(),
                INVALID_REQUEST,
                "Invalid Request: jsonrpc must be \"2.0\"",
                None,
            ));
        }
        let Some(method) = method.and_then(JsonValue::as_str) else {
            return Some(error_line(
                id.as_deref(),
                INVALID_REQUEST,
                "Invalid Request: method must be a string",
                None,
            ));
        };
        // A notification has no id, and it is never answered.
        let id = id?;
        let empty = json_support::Map::new();
        let params = match msg.get("params") {
            None => &empty,
            Some(JsonValue::Object(p)) => p,
            Some(_) => {
                return Some(error_line(
                    Some(&id),
                    INVALID_PARAMS,
                    "Invalid params: params must be an object",
                    None,
                ));
            }
        };
        Some(self.handle_request(&id, method, params, in_batch))
    }

    fn handle_request(
        &mut self,
        id: &str,
        method: &str,
        params: &json_support::Map,
        in_batch: bool,
    ) -> String {
        match method {
            "initialize" => return self.initialize(id, params, in_batch),
            "ping" | "server/discover" | "tools/list" | "tools/call" => {}
            _ => {
                return error_line(
                    Some(id),
                    METHOD_NOT_FOUND,
                    &format!("Method not found: {method}"),
                    None,
                );
            }
        }
        let rev = match self.revision_of(method, params) {
            Ok(rev) => rev,
            Err((code, message, data)) => return error_line(Some(id), code, &message, data),
        };
        match method {
            "ping" => result_line(id, json_support::Map::new(), rev),
            "server/discover" => self.discover(id),
            "tools/list" => self.list_tools(id, params, rev),
            _ => self.call_tool(id, params, rev),
        }
    }

    /// The revision of one request: the one its `_meta` names (modern
    /// clients), else the one `initialize` agreed on (legacy clients).
    fn revision_of(
        &self,
        method: &str,
        params: &json_support::Map,
    ) -> std::result::Result<Rev, (i64, String, Option<JsonValue>)> {
        let meta = params.get("_meta");
        match meta.and_then(|m| m.get(META_VERSION)) {
            Some(JsonValue::String(v)) => {
                let Some(rev) = Rev::parse(v) else {
                    let mut data = json_support::Map::new();
                    data.insert("supported".to_string(), supported_revisions());
                    data.insert("requested".to_string(), JsonValue::from(v.as_str()));
                    return Err((
                        UNSUPPORTED_PROTOCOL_VERSION,
                        "Unsupported protocol version".to_string(),
                        Some(JsonValue::Object(data)),
                    ));
                };
                if rev.modern()
                    && !matches!(
                        meta.and_then(|m| m.get(META_CAPABILITIES)),
                        Some(JsonValue::Object(_))
                    )
                {
                    return Err((
                        INVALID_PARAMS,
                        format!(
                            "Invalid params: in revision {} every request needs _meta \"{META_CAPABILITIES}\" (an object)",
                            rev.0
                        ),
                        None,
                    ));
                }
                Ok(rev)
            }
            Some(_) => Err((
                INVALID_PARAMS,
                format!("Invalid params: _meta \"{META_VERSION}\" must be a string"),
                None,
            )),
            None if method == "server/discover" => Err((
                INVALID_PARAMS,
                format!("Invalid params: server/discover needs _meta \"{META_VERSION}\""),
                None,
            )),
            None => match self.session {
                Some(rev) => Ok(rev),
                // A legacy client may ping before `initialize`.
                None if method == "ping" => Ok(Rev::NEWEST_LEGACY),
                None => Err((
                    INVALID_PARAMS,
                    format!(
                        "Invalid params: no protocol revision. Send initialize first (MCP 2025-11-25 and earlier), or name the revision in params._meta \"{META_VERSION}\" (MCP 2026-07-28)"
                    ),
                    None,
                )),
            },
        }
    }

    /// The legacy handshake. A legacy revision this server speaks is
    /// echoed. Any other, unknown or modern, gets 2025-11-25, the newest
    /// revision with `initialize`: in the words of 2026-07-28, "an
    /// `initialize` request selects legacy semantics ... as specified by
    /// the negotiated legacy protocol version".
    fn initialize(&mut self, id: &str, params: &json_support::Map, in_batch: bool) -> String {
        if in_batch {
            return error_line(
                Some(id),
                INVALID_REQUEST,
                "Invalid Request: initialize must not be part of a batch",
                None,
            );
        }
        let Some(requested) = params.get("protocolVersion").and_then(JsonValue::as_str) else {
            return error_line(
                Some(id),
                INVALID_PARAMS,
                "Invalid params: initialize needs params.protocolVersion (a string)",
                None,
            );
        };
        let rev = Rev::parse(requested)
            .filter(|r| !r.modern())
            .unwrap_or(Rev::NEWEST_LEGACY);
        self.session = Some(rev);
        let mut result = json_support::Map::new();
        result.insert("protocolVersion".to_string(), JsonValue::from(rev.0));
        result.insert("capabilities".to_string(), capabilities());
        result.insert("serverInfo".to_string(), server_info());
        result.insert(
            "instructions".to_string(),
            JsonValue::from(self.instructions()),
        );
        result_line(id, result, rev)
    }

    /// `server/discover` (2026-07-28).
    fn discover(&self, id: &str) -> String {
        let mut result = json_support::Map::new();
        result.insert("supportedVersions".to_string(), supported_revisions());
        result.insert("capabilities".to_string(), capabilities());
        result.insert(
            "instructions".to_string(),
            JsonValue::from(self.instructions()),
        );
        result.insert("ttlMs".to_string(), JsonValue::from(LIST_TTL_MS));
        result.insert("cacheScope".to_string(), JsonValue::from("private"));
        result_line(id, result, Rev::NEWEST)
    }

    fn list_tools(&self, id: &str, params: &json_support::Map, rev: Rev) -> String {
        if params.get("cursor").is_some_and(|c| !c.is_null()) {
            return error_line(
                Some(id),
                INVALID_PARAMS,
                "Invalid params: unknown cursor (this server lists every tool on one page)",
                None,
            );
        }
        let mut result = json_support::Map::new();
        result.insert(
            "tools".to_string(),
            JsonValue::Array(self.tools.iter().map(|t| t.to_json(rev)).collect()),
        );
        if rev.modern() {
            result.insert("ttlMs".to_string(), JsonValue::from(LIST_TTL_MS));
            result.insert("cacheScope".to_string(), JsonValue::from("private"));
        }
        result_line(id, result, rev)
    }

    fn call_tool(&mut self, id: &str, params: &json_support::Map, rev: Rev) -> String {
        let Some(name) = params.get("name").and_then(JsonValue::as_str) else {
            return error_line(
                Some(id),
                INVALID_PARAMS,
                "Invalid params: tools/call needs params.name (a string)",
                None,
            );
        };
        let empty = json_support::Map::new();
        let args = match params.get("arguments") {
            None | Some(JsonValue::Null) => &empty,
            Some(JsonValue::Object(a)) => a,
            Some(_) => {
                return error_line(
                    Some(id),
                    INVALID_PARAMS,
                    "Invalid params: params.arguments must be an object",
                    None,
                );
            }
        };
        let Some(tool) = self.tools.iter().find(|t| t.name == name) else {
            return error_line(
                Some(id),
                INVALID_PARAMS,
                &format!("Unknown tool: {name}"),
                None,
            );
        };
        let (name, narrow) = (tool.name, tool.narrow);
        if let Err(problem) = check_object(args, &tool.input_schema) {
            let message = format!("Invalid arguments for tool {name}: {problem}");
            if rev.schema_errors_are_tool_errors() {
                return tool_error(id, &message, rev);
            }
            return error_line(Some(id), INVALID_PARAMS, &message, None);
        }
        let want_json = rev.structured();
        let outcome = if self.catch_panics {
            catch_unwind(AssertUnwindSafe(|| self.run_tool(name, args, want_json)))
        } else {
            Ok(self.run_tool(name, args, want_json))
        };
        match outcome {
            Err(_) => error_line(
                Some(id),
                INTERNAL_ERROR,
                &format!("Internal error: the tool {name} stopped (a panic; see stderr)"),
                None,
            ),
            Ok(Err(message)) => tool_error(id, &message, rev),
            Ok(Ok(output)) => tool_result(id, output, narrow, rev),
        }
    }

    fn instructions(&self) -> String {
        let mut s = String::from(
            "sniff-rs answers questions about a knowledge graph of the files in one folder: the files, the tables in them, the identifiers they share (emails, IDs, DOIs, ...), and the links between them (joins, references, imports, mentions, similar wording, ...). Each link has a relation, a confidence (extracted, inferred or ambiguous), a score and its evidence.\n\
             Start with `report` for an overview, or with `search` to find nodes by words.\n\
             `explain` tells everything known about one node, `neighbors` lists the nodes around it, and `path` shows how two nodes connect.\n\
             `communities` and `rank` describe the structure of the whole graph; `subgraph` returns a piece of it as graph.json.\n\
             Name a node by an id from a result: a relative file path, file#table, kind:value (email:alice@example.com), or a unique label.\n\
             The `relation`, `confidence` and `min_score` arguments limit which links one call looks at.\n",
        );
        if matches!(self.source, Source::DataDir { .. }) {
            s.push_str(
                "`profile_file` gives the column-level data dictionary of one file in the folder, and `rebuild` reads the folder again after files change.\n",
            );
        }
        s.push_str("No tool changes a file.");
        s
    }

    /// The graph, after the first load ends. A `graph.json` is read again
    /// when its modified time changes, or when the last read failed.
    fn graph(&mut self) -> std::result::Result<Arc<KnowledgeGraph>, String> {
        if let Some(handle) = self.pending.take() {
            self.graph = joined(handle.join());
        }
        if let Source::GraphFile { watch } = &self.source {
            let now = modified(watch);
            if self.graph.is_err() || now != self.read_at {
                self.read_at = now;
                self.graph = load_graph(&self.input, self.samples, self.no_ignore)
                    .map(Arc::new)
                    .map_err(|e| format!("the graph could not be loaded: {e:?}"));
            }
        }
        self.graph.clone()
    }

    /// The graph a query looks at: the call's own filter if it names one,
    /// else the filter of the command line. A filter applies to a copy.
    fn query_graph(
        &mut self,
        args: &json_support::Map,
    ) -> std::result::Result<Arc<KnowledgeGraph>, String> {
        let base = self.graph()?;
        let filter = match call_filter(args)? {
            Some(f) => f,
            None => self.filter.clone(),
        };
        if filter.is_default() {
            return Ok(base);
        }
        let mut kg = KnowledgeGraph::clone(&base);
        filter.apply(&mut kg);
        Ok(Arc::new(kg))
    }

    fn run_tool(
        &mut self,
        name: &str,
        args: &json_support::Map,
        want_json: bool,
    ) -> std::result::Result<Output, String> {
        match name {
            "profile_file" => return self.profile_file(args, want_json),
            "rebuild" => return self.rebuild(),
            _ => {}
        }
        let kg = self.query_graph(args)?;
        let kg: &KnowledgeGraph = &kg;
        let (md, js) = (&GraphFormat::Md, &GraphFormat::Json);
        match name {
            "search" => {
                let query = text_arg(args, "query");
                let only = args
                    .get("type")
                    .and_then(JsonValue::as_str)
                    .and_then(knowledge_graph::NodeType::parse);
                let top = count_arg(args, "top").unwrap_or(20);
                let hits = knowledge_graph::search(kg, query, only, top);
                pair(
                    knowledge_graph::render_search(kg, query, &hits, md),
                    want_json.then(|| knowledge_graph::render_search(kg, query, &hits, js)),
                )
            }
            "explain" => {
                let node =
                    knowledge_graph::resolve_node(kg, text_arg(args, "node")).map_err(fail)?;
                let json = match want_json {
                    true => Some(knowledge_graph::render_explain(kg, node, js, 1).map_err(fail)?),
                    false => None,
                };
                pair(
                    knowledge_graph::render_explain(kg, node, md, 1).map_err(fail)?,
                    json,
                )
            }
            "neighbors" => {
                let node =
                    knowledge_graph::resolve_node(kg, text_arg(args, "node")).map_err(fail)?;
                let depth = count_arg(args, "depth").unwrap_or(1);
                pair(
                    knowledge_graph::render_neighbors(kg, node, depth, md),
                    want_json.then(|| knowledge_graph::render_neighbors(kg, node, depth, js)),
                )
            }
            "path" => {
                let paths = count_arg(args, "paths").unwrap_or(1);
                let (a, b, routes) =
                    knowledge_graph_routes(kg, text_arg(args, "from"), text_arg(args, "to"), paths)
                        .map_err(fail)?;
                let json = match want_json {
                    true => {
                        Some(knowledge_graph::render_paths(kg, a, b, &routes, js).map_err(fail)?)
                    }
                    false => None,
                };
                pair(
                    knowledge_graph::render_paths(kg, a, b, &routes, md).map_err(fail)?,
                    json,
                )
            }
            "subgraph" => {
                let nodes: Vec<String> = match args.get("nodes") {
                    Some(JsonValue::Array(a)) => a
                        .iter()
                        .filter_map(JsonValue::as_str)
                        .map(str::to_string)
                        .collect(),
                    _ => Vec::new(),
                };
                let communities: Vec<usize> = match args.get("communities") {
                    Some(JsonValue::Array(a)) => a.iter().filter_map(count_value).collect(),
                    _ => Vec::new(),
                };
                if nodes.is_empty() && communities.is_empty() {
                    return Err(
                        "subgraph needs at least one node or community to start from (the nodes and communities arguments)"
                            .to_string(),
                    );
                }
                let seeds = subgraph_seeds(kg, &nodes, &communities, "community").map_err(fail)?;
                let depth = count_arg(args, "depth").unwrap_or(1);
                let sub = knowledge_graph::subgraph(kg, &seeds, depth);
                Ok(Output {
                    text: knowledge_graph::render_report(&sub),
                    structured: want_json.then(|| knowledge_graph::to_json(&sub)),
                })
            }
            "communities" => {
                let top = count_arg(args, "top");
                let members = args.get("members").and_then(JsonValue::as_bool) == Some(true);
                pair(
                    knowledge_graph::render_communities(kg, top, members, md),
                    want_json.then(|| knowledge_graph::render_communities(kg, top, members, js)),
                )
            }
            "rank" => {
                let top = count_arg(args, "top");
                let by_importance =
                    args.get("sort").and_then(JsonValue::as_str) == Some("importance");
                let json = match want_json {
                    true => Some(
                        knowledge_graph::render_rank(kg, js, &self.input, top, by_importance)
                            .map_err(fail)?,
                    ),
                    false => None,
                };
                pair(
                    knowledge_graph::render_rank(kg, md, &self.input, top, by_importance)
                        .map_err(fail)?,
                    json,
                )
            }
            // GRAPH_REPORT.md has no JSON form: text only.
            "report" => Ok(Output {
                text: knowledge_graph::render_report(kg),
                structured: None,
            }),
            other => Err(format!("no tool {other}")),
        }
    }

    /// The data dictionary of one file inside the served directory, read
    /// the way `sniff-rs FILE - --output-format json` reads it.
    fn profile_file(
        &mut self,
        args: &json_support::Map,
        want_json: bool,
    ) -> std::result::Result<Output, String> {
        let Source::DataDir { root } = &self.source else {
            return Err("profile_file reads the files of a served directory".to_string());
        };
        let given = text_arg(args, "path");
        let asked = Path::new(given);
        let joined = if asked.is_absolute() {
            asked.to_path_buf()
        } else {
            self.input.join(asked)
        };
        // The canonical path has every symlink resolved, so a link that
        // points out of the directory is refused too.
        let real = fs::canonicalize(&joined).map_err(|e| format!("cannot open {given:?}: {e}"))?;
        if !real.starts_with(root) {
            return Err(format!(
                "{given:?} is outside the served directory {}; profile_file reads only files inside it",
                root.display()
            ));
        }
        if !real.is_file() {
            return Err(format!(
                "{given:?} is not a file; profile_file reads one file"
            ));
        }
        let samples = count_arg(args, "samples").or(self.samples).unwrap_or(3);
        let argv: Vec<String> = ["-", "-", "--output-format", "json", "--samples"]
            .iter()
            .map(|s| s.to_string())
            .chain(std::iter::once(samples.to_string()))
            .collect();
        let mut cli = Args::parse_from(&argv).map_err(fail)?;
        // The check above ran on the canonical path. The read takes the
        // path as given (joined to INPUT), so the names in the dictionary
        // and in an error are the ones `sniff-rs INPUT/PATH -` prints.
        cli.input_path = joined;
        match read_single_file(&cli, false).map_err(fail)? {
            SingleFile::Archive { .. } => Err(format!(
                "{given:?} is an archive of several files; profile_file reads one file (`sniff-rs FILE - --output-format json` profiles the whole archive as one dataset)"
            )),
            SingleFile::Read(read) => {
                let text = render_output(
                    &read.file_name,
                    read.format,
                    &read.tables,
                    &OutputFormat::Markdown,
                )
                .map_err(fail)?;
                let json = match want_json {
                    true => Some(
                        render_output(
                            &read.file_name,
                            read.format,
                            &read.tables,
                            &OutputFormat::Json,
                        )
                        .map_err(fail)?,
                    ),
                    false => None,
                };
                pair(text, json)
            }
        }
    }

    /// Graphs the served directory again.
    fn rebuild(&mut self) -> std::result::Result<Output, String> {
        if !matches!(self.source, Source::DataDir { .. }) {
            return Err("rebuild graphs a served directory again".to_string());
        }
        // A first load that still runs must not replace the new graph later.
        if let Some(handle) = self.pending.take() {
            self.graph = joined(handle.join());
        }
        let handle = spawn_load(self.input.clone(), self.samples, self.no_ignore).map_err(fail)?;
        match joined(handle.join()) {
            Ok(kg) => {
                let files = kg
                    .nodes
                    .iter()
                    .filter(|n| n.node_type == knowledge_graph::NodeType::File)
                    .count();
                let text = format!(
                    "graphed {} again: {files} files, {} nodes, {} links, {} communities",
                    self.input.display(),
                    kg.nodes.len(),
                    kg.edges.len(),
                    kg.communities.len()
                );
                self.graph = Ok(kg);
                Ok(Output {
                    text,
                    structured: None,
                })
            }
            Err(e) if self.graph.is_ok() => {
                Err(format!("{e}\n\nThe graph from before stays in use."))
            }
            Err(e) => Err(e),
        }
    }
}

fn fail(e: Error) -> String {
    format!("{e:?}")
}

/// An output from the Markdown text and the JSON text of a command.
fn pair(text: String, json: Option<String>) -> std::result::Result<Output, String> {
    let structured = match json {
        None => None,
        Some(j) => Some(
            json_support::from_str(&j)
                .map_err(|e| format!("internal error: the JSON result does not parse: {e}"))?,
        ),
    };
    Ok(Output { text, structured })
}

/// The filter that one call names with `relation`, `confidence` and
/// `min_score`, if it names any of them. It replaces the filter of the
/// command line for that call. The values go through the same parser as
/// the CLI flags.
fn call_filter(args: &json_support::Map) -> std::result::Result<Option<GraphFilter>, String> {
    let (relation, confidence, min_score) = (
        args.get("relation"),
        args.get("confidence"),
        args.get("min_score"),
    );
    if relation.is_none() && confidence.is_none() && min_score.is_none() {
        return Ok(None);
    }
    let mut filter = GraphFilter::default();
    if let Some(JsonValue::Array(names)) = relation {
        let list: Vec<&str> = names.iter().filter_map(JsonValue::as_str).collect();
        apply_filter_flag(&mut filter, "relation", &list.join(",")).map_err(fail)?;
        filter.relations.get_or_insert_with(Vec::new);
    }
    if let Some(level) = confidence.and_then(JsonValue::as_str) {
        apply_filter_flag(&mut filter, "confidence", level).map_err(fail)?;
    }
    filter.min_score = min_score.and_then(JsonValue::as_f64);
    Ok(Some(filter))
}

/// A string argument (the schema has checked that a required one is
/// there).
fn text_arg<'a>(args: &'a json_support::Map, key: &str) -> &'a str {
    args.get(key).and_then(JsonValue::as_str).unwrap_or("")
}

/// A whole number at least 0, from an integer or a float with no fraction
/// (JSON Schema's `integer`). A number past `usize` saturates.
fn count_value(v: &JsonValue) -> Option<usize> {
    if let Some(n) = v.as_u64() {
        return Some(usize::try_from(n).unwrap_or(usize::MAX));
    }
    let f = v.as_f64()?;
    (f.is_finite() && f >= 0.0 && f.fract() == 0.0).then_some(f as usize)
}

fn count_arg(args: &json_support::Map, key: &str) -> Option<usize> {
    args.get(key).and_then(count_value)
}

/// A successful `tools/call` result.
fn tool_result(id: &str, output: Output, narrow: &str, rev: Rev) -> String {
    let mut structured = None;
    if rev.structured()
        && let Some(v) = output.structured
    {
        // Revisions before 2026-07-28 want an object.
        let v = match v {
            JsonValue::Object(_) => v,
            other => {
                let mut wrap = json_support::Map::new();
                wrap.insert("results".to_string(), other);
                JsonValue::Object(wrap)
            }
        };
        let size = v.to_string().len();
        if size > MAX_STRUCTURED_BYTES {
            return tool_error(
                id,
                &format!(
                    "The structured result is {size} bytes, more than the {MAX_STRUCTURED_BYTES} bytes that this server sends. To get less at once, {narrow}."
                ),
                rev,
            );
        }
        structured = Some(v);
    }
    let mut result = json_support::Map::new();
    result.insert(
        "content".to_string(),
        text_content(cap_text(output.text, narrow)),
    );
    if let Some(v) = structured {
        result.insert("structuredContent".to_string(), v);
    }
    result.insert("isError".to_string(), JsonValue::Bool(false));
    result_line(id, result, rev)
}

/// A tool error: a result with `isError`, which the model can read and act
/// on.
fn tool_error(id: &str, message: &str, rev: Rev) -> String {
    let mut result = json_support::Map::new();
    result.insert(
        "content".to_string(),
        text_content(cap_text(message.to_string(), "ask for less")),
    );
    result.insert("isError".to_string(), JsonValue::Bool(true));
    result_line(id, result, rev)
}

fn text_content(text: String) -> JsonValue {
    let mut item = json_support::Map::new();
    item.insert("type".to_string(), JsonValue::from("text"));
    item.insert("text".to_string(), JsonValue::from(text));
    JsonValue::Array(vec![JsonValue::Object(item)])
}

/// `text`, cut at a line end to at most `MAX_TEXT_CHARS` characters, with a
/// last line that says how much was left out and what to narrow.
fn cap_text(text: String, narrow: &str) -> String {
    cap_text_at(text, narrow, MAX_TEXT_CHARS)
}

fn cap_text_at(text: String, narrow: &str, max: usize) -> String {
    let total = text.chars().count();
    if total <= max {
        return text;
    }
    // Room for the note.
    let budget = max.saturating_sub(400);
    let total_lines = text.split_inclusive('\n').count();
    let (mut kept_chars, mut end, mut kept_lines) = (0usize, 0usize, 0usize);
    for line in text.split_inclusive('\n') {
        let n = line.chars().count();
        if kept_chars + n > budget {
            break;
        }
        kept_chars += n;
        end += line.len();
        kept_lines += 1;
    }
    if kept_lines == 0 {
        // One line longer than the whole budget: cut inside it.
        end = text
            .char_indices()
            .nth(budget)
            .map_or(text.len(), |(i, _)| i);
        kept_chars = budget;
    }
    let mut out = String::with_capacity(end + 400);
    out.push_str(&text[..end]);
    if !out.is_empty() && !out.ends_with('\n') {
        out.push('\n');
    }
    out.push_str(&format!(
        "\n[sniff-rs: {} of {total} characters ({} of {total_lines} lines) are left out, to stay under {max} characters. To get less at once, {narrow}.]\n",
        total - kept_chars,
        total_lines - kept_lines,
    ));
    out
}

fn server_info() -> JsonValue {
    let mut m = json_support::Map::new();
    m.insert("name".to_string(), JsonValue::from("sniff-rs"));
    m.insert(
        "version".to_string(),
        JsonValue::from(env!("CARGO_PKG_VERSION")),
    );
    JsonValue::Object(m)
}

fn capabilities() -> JsonValue {
    let mut tools = json_support::Map::new();
    tools.insert("listChanged".to_string(), JsonValue::Bool(false));
    let mut m = json_support::Map::new();
    m.insert("tools".to_string(), JsonValue::Object(tools));
    JsonValue::Object(m)
}

/// Every revision this server speaks, newest first.
fn supported_revisions() -> JsonValue {
    JsonValue::Array(
        REVISIONS
            .iter()
            .rev()
            .map(|r| JsonValue::from(*r))
            .collect(),
    )
}

/// A result response. A modern revision adds `resultType` and the server's
/// identity in `_meta`.
fn result_line(id: &str, mut result: json_support::Map, rev: Rev) -> String {
    if rev.modern() {
        result.insert("resultType".to_string(), JsonValue::from("complete"));
        let mut meta = json_support::Map::new();
        meta.insert(META_SERVER_INFO.to_string(), server_info());
        result.insert("_meta".to_string(), JsonValue::Object(meta));
    }
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{id},\"result\":{}}}",
        JsonValue::Object(result)
    )
}

/// An error response. `id` is the raw text of the request's id, or `None`
/// when it could not be read (then `null`).
fn error_line(id: Option<&str>, code: i64, message: &str, data: Option<JsonValue>) -> String {
    let mut error = json_support::Map::new();
    error.insert("code".to_string(), JsonValue::from(code));
    error.insert("message".to_string(), JsonValue::from(message));
    if let Some(d) = data {
        error.insert("data".to_string(), d);
    }
    format!(
        "{{\"jsonrpc\":\"2.0\",\"id\":{},\"error\":{}}}",
        id.unwrap_or("null"),
        JsonValue::Object(error)
    )
}

// ---------------------------------------------------------------------------
// Lines and raw JSON
// ---------------------------------------------------------------------------

/// What `read_line` found.
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Line {
    /// A whole line is in the buffer, without its newline.
    Complete,
    /// The line was longer than the limit. It was read to its end and
    /// dropped. The number is its length in bytes.
    TooLong(usize),
    /// The end of the input, with nothing read.
    End,
}

/// Reads one line into `buf` (without the newline), holding at most `max`
/// bytes of it. A last line with no newline counts as a line.
pub(crate) fn read_line<R: BufRead>(
    input: &mut R,
    buf: &mut Vec<u8>,
    max: usize,
) -> std::io::Result<Line> {
    buf.clear();
    let mut seen = 0usize;
    let mut started = false;
    let mut too_long = false;
    loop {
        let chunk = match input.fill_buf() {
            Ok(c) => c,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if chunk.is_empty() {
            return Ok(match (started, too_long) {
                (false, _) => Line::End,
                (true, true) => Line::TooLong(seen),
                (true, false) => Line::Complete,
            });
        }
        started = true;
        let newline = chunk.iter().position(|&b| b == b'\n');
        let data = &chunk[..newline.unwrap_or(chunk.len())];
        seen = seen.saturating_add(data.len());
        if !too_long {
            if buf.len() + data.len() > max {
                too_long = true;
                buf.clear();
            } else {
                buf.extend_from_slice(data);
            }
        }
        let used = newline.map_or(chunk.len(), |p| p + 1);
        input.consume(used);
        if newline.is_some() {
            return Ok(if too_long {
                Line::TooLong(seen)
            } else {
                Line::Complete
            });
        }
    }
}

fn skip_ws(b: &[u8], mut i: usize) -> usize {
    while matches!(b.get(i), Some(b' ' | b'\t' | b'\n' | b'\r')) {
        i += 1;
    }
    i
}

/// One past the closing quote of the string that starts at `i`.
fn skip_string(b: &[u8], i: usize) -> Option<usize> {
    if b.get(i) != Some(&b'"') {
        return None;
    }
    let mut j = i + 1;
    loop {
        match b.get(j)? {
            b'\\' => j += 2,
            b'"' => return Some(j + 1),
            _ => j += 1,
        }
    }
}

/// One past the end of the JSON value that starts at `i`.
fn skip_value(b: &[u8], i: usize) -> Option<usize> {
    match b.get(i)? {
        b'"' => skip_string(b, i),
        b'{' | b'[' => {
            let mut depth = 0usize;
            let mut j = i;
            loop {
                match b.get(j)? {
                    b'"' => {
                        j = skip_string(b, j)?;
                        continue;
                    }
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth = depth.checked_sub(1)?;
                        if depth == 0 {
                            return Some(j + 1);
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
        }
        _ => {
            let mut j = i;
            while let Some(c) = b.get(j) {
                if matches!(c, b',' | b'}' | b']' | b' ' | b'\t' | b'\n' | b'\r') {
                    break;
                }
                j += 1;
            }
            Some(j)
        }
    }
}

/// The text of the top-level member `key` of a JSON object that already
/// parsed, as the client wrote it. A numeric id goes back exactly so (1.0
/// stays 1.0). When a key repeats, the last one wins, as in the parser.
pub(crate) fn raw_member<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let b = text.as_bytes();
    let mut i = skip_ws(b, 0);
    if b.get(i) != Some(&b'{') {
        return None;
    }
    i += 1;
    let mut found = None;
    loop {
        i = skip_ws(b, i);
        match b.get(i) {
            None | Some(b'}') => return found,
            Some(b',') => {
                i += 1;
                continue;
            }
            _ => {}
        }
        let key_end = skip_string(b, i)?;
        let name = json_support::from_str(text.get(i..key_end)?).ok()?;
        i = skip_ws(b, key_end);
        if b.get(i) != Some(&b':') {
            return found;
        }
        i = skip_ws(b, i + 1);
        let end = skip_value(b, i)?;
        if name.as_str() == Some(key) {
            found = text.get(i..end);
        }
        i = end;
    }
}

/// The text of each element of a JSON array that already parsed.
fn raw_elements(text: &str) -> Vec<&str> {
    let b = text.as_bytes();
    let mut out = Vec::new();
    let mut i = skip_ws(b, 0);
    if b.get(i) != Some(&b'[') {
        return out;
    }
    i += 1;
    loop {
        i = skip_ws(b, i);
        match b.get(i) {
            None | Some(b']') => return out,
            Some(b',') => {
                i += 1;
                continue;
            }
            _ => {}
        }
        let Some(end) = skip_value(b, i) else {
            return out;
        };
        match text.get(i..end) {
            Some(element) => out.push(element),
            None => return out,
        }
        i = end;
    }
}

// ---------------------------------------------------------------------------
// The tools and their input schemas
// ---------------------------------------------------------------------------

pub(crate) struct Tool {
    name: &'static str,
    title: &'static str,
    description: &'static str,
    input_schema: JsonValue,
    output_schema: Option<JsonValue>,
    /// What to narrow when a result is too large, as the end of a sentence
    /// that starts "To get less at once, ".
    narrow: &'static str,
}

impl Tool {
    fn to_json(&self, rev: Rev) -> JsonValue {
        let mut m = json_support::Map::new();
        m.insert("name".to_string(), JsonValue::from(self.name));
        if rev.structured() {
            m.insert("title".to_string(), JsonValue::from(self.title));
        }
        m.insert("description".to_string(), JsonValue::from(self.description));
        m.insert("inputSchema".to_string(), self.input_schema.clone());
        if rev.structured()
            && let Some(schema) = &self.output_schema
        {
            m.insert("outputSchema".to_string(), schema.clone());
        }
        if rev.annotations() {
            let mut a = json_support::Map::new();
            a.insert("title".to_string(), JsonValue::from(self.title));
            a.insert("readOnlyHint".to_string(), JsonValue::Bool(true));
            a.insert("openWorldHint".to_string(), JsonValue::Bool(false));
            m.insert("annotations".to_string(), JsonValue::Object(a));
        }
        if rev.structured() {
            // Claude Code keeps a result of up to this many characters in
            // the conversation, not in a file (its own `_meta` key).
            let mut meta = json_support::Map::new();
            meta.insert(
                "anthropic/maxResultSizeChars".to_string(),
                JsonValue::from(MAX_TEXT_CHARS),
            );
            m.insert("_meta".to_string(), JsonValue::Object(meta));
        }
        JsonValue::Object(m)
    }
}

/// A JSON object built from `(key, value)` pairs.
fn obj(pairs: Vec<(&str, JsonValue)>) -> JsonValue {
    let mut m = json_support::Map::new();
    for (k, v) in pairs {
        m.insert(k.to_string(), v);
    }
    JsonValue::Object(m)
}

fn strings(items: &[&str]) -> JsonValue {
    JsonValue::Array(items.iter().map(|s| JsonValue::from(*s)).collect())
}

fn string_prop(description: &str) -> JsonValue {
    obj(vec![
        ("type", JsonValue::from("string")),
        ("minLength", JsonValue::from(1u64)),
        ("description", JsonValue::from(description)),
    ])
}

fn int_prop(min: u64, max: Option<u64>, default: Option<u64>, description: &str) -> JsonValue {
    let mut pairs = vec![
        ("type", JsonValue::from("integer")),
        ("minimum", JsonValue::from(min)),
    ];
    if let Some(max) = max {
        pairs.push(("maximum", JsonValue::from(max)));
    }
    if let Some(d) = default {
        pairs.push(("default", JsonValue::from(d)));
    }
    pairs.push(("description", JsonValue::from(description)));
    obj(pairs)
}

fn enum_prop(values: &[&str], default: Option<&str>, description: &str) -> JsonValue {
    let mut pairs = vec![
        ("type", JsonValue::from("string")),
        ("enum", strings(values)),
    ];
    if let Some(d) = default {
        pairs.push(("default", JsonValue::from(d)));
    }
    pairs.push(("description", JsonValue::from(description)));
    obj(pairs)
}

const NODE_FORMS: &str =
    "a relative file path, file#table, kind:value (email:alice@example.com), or a unique label";

/// An object schema with `properties`, `required`, and no other argument.
/// A graph tool also takes the three filter arguments.
fn object_schema(props: Vec<(&str, JsonValue)>, required: &[&str], graph: bool) -> JsonValue {
    let mut properties = json_support::Map::new();
    for (k, v) in props {
        properties.insert(k.to_string(), v);
    }
    if graph {
        let relations = knowledge_graph::relation_names();
        properties.insert(
            "relation".to_string(),
            obj(vec![
                ("type", JsonValue::from("array")),
                (
                    "items",
                    obj(vec![
                        ("type", JsonValue::from("string")),
                        ("enum", strings(&relations)),
                    ]),
                ),
                ("minItems", JsonValue::from(1u64)),
                (
                    "description",
                    JsonValue::from(
                        "Only links of these relations. With relation, confidence or min_score, a call replaces the filter the server was started with.",
                    ),
                ),
            ]),
        );
        properties.insert(
            "confidence".to_string(),
            enum_prop(
                &["extracted", "inferred", "any"],
                None,
                "The weakest links kept: extracted keeps extracted links only, inferred keeps extracted and inferred links, any keeps every link.",
            ),
        );
        properties.insert(
            "min_score".to_string(),
            obj(vec![
                ("type", JsonValue::from("number")),
                (
                    "description",
                    JsonValue::from("Only links with a score of at least this."),
                ),
            ]),
        );
    }
    let mut pairs = vec![
        ("type", JsonValue::from("object")),
        ("properties", JsonValue::Object(properties)),
    ];
    if !required.is_empty() {
        pairs.push(("required", strings(required)));
    }
    pairs.push(("additionalProperties", JsonValue::Bool(false)));
    obj(pairs)
}

/// The tools for this input. `profile_file` and `rebuild` need a data
/// directory.
fn tools_for(source: &Source) -> Vec<Tool> {
    let node = format!("The node: {NODE_FORMS}.");
    let mut tools = vec![
        Tool {
            name: "search",
            title: "Search the graph",
            description: "Find nodes of the knowledge graph by words, ranked with BM25 (as SQLite FTS5 ranks). A word followed by * matches every word that starts with it. Each result has the id to give to explain, neighbors or path.",
            input_schema: object_schema(
                vec![
                    ("query", string_prop("The words to look for.")),
                    (
                        "type",
                        enum_prop(
                            &knowledge_graph::node_type_names(),
                            None,
                            "Only nodes of this type.",
                        ),
                    ),
                    (
                        "top",
                        int_prop(1, Some(200), Some(20), "How many nodes to return."),
                    ),
                ],
                &["query"],
                true,
            ),
            output_schema: None,
            narrow: "lower `top`",
        },
        Tool {
            name: "explain",
            title: "Explain a node",
            description: "Everything known about one node: its type, community and properties, and each link with its relation, confidence, score and evidence.",
            input_schema: object_schema(vec![("node", string_prop(&node))], &["node"], true),
            output_schema: None,
            narrow: "use `relation` or `min_score` to keep fewer links",
        },
        Tool {
            name: "neighbors",
            title: "Neighbors of a node",
            description: "The nodes within `depth` links of one node, nearest first, with the node each one was reached from and the links between them.",
            input_schema: object_schema(
                vec![
                    ("node", string_prop(&node)),
                    (
                        "depth",
                        int_prop(1, Some(6), Some(1), "How many links to follow."),
                    ),
                ],
                &["node"],
                true,
            ),
            output_schema: None,
            narrow: "lower `depth`, or use `relation` or `min_score`",
        },
        Tool {
            name: "path",
            title: "Path between two nodes",
            description: "The shortest routes between two nodes, with the evidence of each link. Of two routes that are equally short, the one with extracted links and specific identifiers comes first.",
            input_schema: object_schema(
                vec![
                    (
                        "from",
                        string_prop(&format!("The node to start from: {NODE_FORMS}.")),
                    ),
                    (
                        "to",
                        string_prop(&format!("The node to reach: {NODE_FORMS}.")),
                    ),
                    (
                        "paths",
                        int_prop(1, Some(20), Some(1), "How many routes to return."),
                    ),
                ],
                &["from", "to"],
                true,
            ),
            output_schema: None,
            narrow: "lower `paths`",
        },
        Tool {
            name: "subgraph",
            title: "Cut out a subgraph",
            description: "A piece of the graph as a graph.json object: the nodes within `depth` links of the seed nodes and of every member of the seed communities, and each link between two kept nodes. Give at least one node or community.",
            input_schema: object_schema(
                vec![
                    (
                        "nodes",
                        obj(vec![
                            ("type", JsonValue::from("array")),
                            ("items", string_prop(&node)),
                            ("description", JsonValue::from("Seed nodes.")),
                        ]),
                    ),
                    (
                        "communities",
                        obj(vec![
                            ("type", JsonValue::from("array")),
                            (
                                "items",
                                obj(vec![
                                    ("type", JsonValue::from("integer")),
                                    ("minimum", JsonValue::from(0u64)),
                                ]),
                            ),
                            (
                                "description",
                                JsonValue::from(
                                    "Seed communities, by number (from 0): every member is a seed.",
                                ),
                            ),
                        ]),
                    ),
                    (
                        "depth",
                        int_prop(1, Some(6), Some(1), "How many links to follow from a seed."),
                    ),
                ],
                &[],
                true,
            ),
            output_schema: json_support::from_str(knowledge_graph::GRAPH_JSON_SCHEMA).ok(),
            narrow: "lower `depth`, or give fewer `nodes` or `communities`",
        },
        Tool {
            name: "communities",
            title: "Communities of the graph",
            description: "Each community with its size, the types of its nodes, its best connected nodes, its most common words, the links inside it and across its edge, its cohesion, and the communities it links to most; and the modularity of the whole split.",
            input_schema: object_schema(
                vec![
                    (
                        "top",
                        int_prop(
                            1,
                            None,
                            None,
                            "List only this many of the largest communities.",
                        ),
                    ),
                    (
                        "members",
                        obj(vec![
                            ("type", JsonValue::from("boolean")),
                            ("default", JsonValue::Bool(false)),
                            (
                                "description",
                                JsonValue::from("Also list the nodes of each community."),
                            ),
                        ]),
                    ),
                ],
                &[],
                true,
            ),
            output_schema: None,
            narrow: "lower `top`, or leave out `members`",
        },
        Tool {
            name: "rank",
            title: "Rank the nodes",
            description: "The files and tables ranked by distinct neighbors (degree) or by weighted PageRank (importance), with the nodes that every path between some other pair runs through, the most shared identifiers, and the communities.",
            input_schema: object_schema(
                vec![
                    (
                        "top",
                        int_prop(
                            1,
                            None,
                            None,
                            "List only this many of the highest ranked nodes.",
                        ),
                    ),
                    (
                        "sort",
                        enum_prop(
                            &["degree", "importance"],
                            Some("degree"),
                            "Rank by distinct neighbors (degree) or by weighted PageRank (importance).",
                        ),
                    ),
                ],
                &[],
                true,
            ),
            output_schema: None,
            narrow: "lower `top`",
        },
        Tool {
            name: "report",
            title: "Graph report",
            description: "The GRAPH_REPORT.md overview of the whole graph: what it holds, its communities, its most connected nodes, and what nothing links to. Text only.",
            input_schema: object_schema(Vec::new(), &[], true),
            output_schema: None,
            narrow: "use `relation` or `min_score`, or ask `communities` or `rank` with a lower `top`",
        },
    ];
    if matches!(source, Source::DataDir { .. }) {
        tools.push(Tool {
            name: "profile_file",
            title: "Profile one file",
            description: "The data dictionary of one file in the served directory: for each column, the type it is, the type it should be, the missing %, sample values and why. It reads the file as `sniff-rs FILE - --output-format json` does.",
            input_schema: object_schema(
                vec![
                    (
                        "path",
                        string_prop(
                            "The file, relative to the served directory. A path that leads outside the directory is refused.",
                        ),
                    ),
                    (
                        "samples",
                        int_prop(1, None, None, "Sample values per column (default: 3, or the --samples of the server)."),
                    ),
                ],
                &["path"],
                false,
            ),
            output_schema: None,
            narrow: "lower `samples`",
        });
        tools.push(Tool {
            name: "rebuild",
            title: "Rebuild the graph",
            description: "Read the served directory again and rebuild the graph, after files change. Returns the new counts. Text only.",
            input_schema: object_schema(Vec::new(), &[], false),
            output_schema: None,
            narrow: "ask for less",
        });
    }
    tools
}

// ---------------------------------------------------------------------------
// Checking arguments against a tool's input schema
// ---------------------------------------------------------------------------

/// Checks a call's arguments against the input schema. The schemas above
/// use only these keywords: type, enum, minimum, maximum, minLength,
/// minItems, items, properties, required and additionalProperties.
fn check_object(args: &json_support::Map, schema: &JsonValue) -> std::result::Result<(), String> {
    let properties = schema.get("properties");
    if let Some(JsonValue::Array(required)) = schema.get("required") {
        for r in required.iter().filter_map(JsonValue::as_str) {
            if args.get(r).is_none() {
                return Err(format!("`{r}` is required"));
            }
        }
    }
    for (k, v) in args.iter() {
        match properties.and_then(|p| p.get(k)) {
            Some(s) => check_value(v, s, &format!("`{k}`"))?,
            None if matches!(
                schema.get("additionalProperties"),
                Some(JsonValue::Bool(false))
            ) =>
            {
                let known: Vec<String> = match properties {
                    Some(JsonValue::Object(p)) => p.keys().map(|k| format!("`{k}`")).collect(),
                    _ => Vec::new(),
                };
                return Err(if known.is_empty() {
                    format!("unknown argument `{k}` (this tool takes no arguments)")
                } else {
                    format!(
                        "unknown argument `{k}` (the arguments are {})",
                        known.join(", ")
                    )
                });
            }
            None => {}
        }
    }
    Ok(())
}

fn is_integer(v: &JsonValue) -> bool {
    match v {
        JsonValue::Number(n) => {
            n.is_i64()
                || n.is_u64()
                || n.as_f64()
                    .is_some_and(|f| f.is_finite() && f.fract() == 0.0)
        }
        _ => false,
    }
}

fn kind_of(v: &JsonValue) -> &'static str {
    match v {
        JsonValue::Null => "null",
        JsonValue::Bool(_) => "a boolean",
        JsonValue::Number(_) if is_integer(v) => "an integer",
        JsonValue::Number(_) => "a number",
        JsonValue::String(_) => "a string",
        JsonValue::Array(_) => "an array",
        JsonValue::Object(_) => "an object",
    }
}

fn check_value(v: &JsonValue, schema: &JsonValue, at: &str) -> std::result::Result<(), String> {
    if let Some(t) = schema.get("type").and_then(JsonValue::as_str) {
        let (ok, want) = match t {
            "object" => (matches!(v, JsonValue::Object(_)), "an object"),
            "array" => (matches!(v, JsonValue::Array(_)), "an array"),
            "string" => (matches!(v, JsonValue::String(_)), "a string"),
            "boolean" => (matches!(v, JsonValue::Bool(_)), "a boolean"),
            "number" => (matches!(v, JsonValue::Number(_)), "a number"),
            "integer" => (is_integer(v), "an integer"),
            _ => (true, ""),
        };
        if !ok {
            return Err(format!("{at} must be {want}, not {}", kind_of(v)));
        }
    }
    if let Some(JsonValue::Array(allowed)) = schema.get("enum")
        && !allowed.iter().any(|a| a == v)
    {
        let names: Vec<String> = allowed.iter().map(|a| a.to_string()).collect();
        return Err(format!("{at} must be one of {}, not {v}", names.join(", ")));
    }
    if let JsonValue::Number(_) = v {
        let n = v.as_f64().unwrap_or(0.0);
        if let Some(min) = schema.get("minimum").and_then(JsonValue::as_f64)
            && n < min
        {
            return Err(format!("{at} must be at least {min}, not {v}"));
        }
        if let Some(max) = schema.get("maximum").and_then(JsonValue::as_f64)
            && n > max
        {
            return Err(format!("{at} must be at most {max}, not {v}"));
        }
    }
    if let JsonValue::String(s) = v
        && let Some(min) = schema.get("minLength").and_then(JsonValue::as_f64)
        && (s.chars().count() as f64) < min
    {
        return Err(format!("{at} must not be empty"));
    }
    if let JsonValue::Array(items) = v {
        if let Some(min) = schema.get("minItems").and_then(JsonValue::as_f64)
            && (items.len() as f64) < min
        {
            return Err(format!("{at} must have at least {min} item(s)"));
        }
        if let Some(item_schema) = schema.get("items") {
            for (i, x) in items.iter().enumerate() {
                check_value(x, item_schema, &format!("{at}[{i}]"))?;
            }
        }
    }
    if let JsonValue::Object(m) = v {
        check_object(m, schema).map_err(|e| format!("{at}: {e}"))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_line_is_read_whole_and_a_long_one_is_dropped_within_the_bound() {
        let data = b"{\"a\":1}\r\n\nabcdefghij\nxyz".to_vec();
        let mut r = std::io::BufReader::with_capacity(3, data.as_slice());
        let mut buf = Vec::new();
        assert_eq!(read_line(&mut r, &mut buf, 8).unwrap(), Line::Complete);
        assert_eq!(buf, b"{\"a\":1}\r");
        assert_eq!(read_line(&mut r, &mut buf, 8).unwrap(), Line::Complete);
        assert!(buf.is_empty());
        assert_eq!(read_line(&mut r, &mut buf, 8).unwrap(), Line::TooLong(10));
        assert!(buf.capacity() <= 8 + 3, "held {} bytes", buf.capacity());
        assert_eq!(read_line(&mut r, &mut buf, 8).unwrap(), Line::Complete);
        assert_eq!(buf, b"xyz");
        assert_eq!(read_line(&mut r, &mut buf, 8).unwrap(), Line::End);
    }

    #[test]
    fn the_raw_id_is_the_text_the_client_wrote() {
        let text = r#"{"jsonrpc":"2.0", "id" : 1.0e0 ,"method":"ping","params":{"id":5}}"#;
        assert_eq!(raw_member(text, "id"), Some("1.0e0"));
        let text = r#"{"x":[1,{"id":2}],"id":"a\"}b","y":"}"}"#;
        assert_eq!(raw_member(text, "id"), Some(r#""a\"}b""#));
        // The last of two ids wins, as in the parser.
        assert_eq!(raw_member(r#"{"id":1,"id":-7}"#, "id"), Some("-7"));
        assert_eq!(raw_member(r#"{"id":12}"#, "id"), Some("12"));
        assert_eq!(raw_member("[1]", "id"), None);
        assert_eq!(
            raw_elements(r#"[ {"id":1} , 2,"x" ,[3]]"#),
            vec![r#"{"id":1}"#, "2", r#""x""#, "[3]"]
        );
    }

    #[test]
    fn the_default_input_is_the_claude_project_dir_else_the_current_folder() {
        use std::ffi::OsString;
        assert_eq!(
            default_input(Some(OsString::from("/work/project"))),
            PathBuf::from("/work/project")
        );
        assert_eq!(default_input(Some(OsString::new())), PathBuf::from("."));
        assert_eq!(default_input(None), PathBuf::from("."));
    }

    #[test]
    fn revisions_sort_by_date_and_name_their_features() {
        assert!(Rev::parse("2024-11-05").unwrap() < Rev::parse("2026-07-28").unwrap());
        assert!(Rev::parse("2026-07-28").unwrap().modern());
        assert!(!Rev::NEWEST_LEGACY.modern());
        assert!(Rev::parse("2025-03-26").unwrap().batches());
        assert!(!Rev::parse("2025-06-18").unwrap().batches());
        assert!(Rev::parse("2025-06-18").unwrap().structured());
        assert!(!Rev::parse("2025-03-26").unwrap().structured());
        assert!(
            Rev::parse("2025-11-25")
                .unwrap()
                .schema_errors_are_tool_errors()
        );
        assert!(Rev::parse("1999-01-01").is_none());
    }

    #[test]
    fn text_is_cut_at_a_line_end_with_a_note() {
        let text: String = (0..100).map(|i| format!("line {i:03}\n")).collect();
        let out = cap_text_at(text.clone(), "lower `top`", 500);
        assert!(out.chars().count() <= 500, "{}", out.chars().count());
        assert!(out.starts_with("line 000\n"));
        assert!(out.contains("lower `top`"));
        assert!(out.contains("of 900 characters"));
        // Each kept line is whole.
        let body = out.split("\n\n[sniff-rs").next().unwrap();
        assert!(body.lines().all(|l| l.len() == 8), "{body}");
        assert_eq!(cap_text_at(text.clone(), "x", 10_000), text);
        let one = "é".repeat(2000);
        let cut = cap_text_at(one, "x", 1000);
        assert!(cut.chars().count() <= 1000);
    }

    #[test]
    fn arguments_are_checked_against_the_schema() {
        let tools = tools_for(&Source::GraphFile {
            watch: PathBuf::from("graph.json"),
        });
        let schema = |name: &str| {
            tools
                .iter()
                .find(|t| t.name == name)
                .unwrap()
                .input_schema
                .clone()
        };
        let args = |text: &str| match json_support::from_str(text).unwrap() {
            JsonValue::Object(m) => m,
            _ => unreachable!(),
        };
        let search = schema("search");
        assert!(check_object(&args(r#"{"query":"x"}"#), &search).is_ok());
        assert!(check_object(&args(r#"{"query":"x","top":200,"type":"file"}"#), &search).is_ok());
        assert!(check_object(&args(r#"{"query":"x","top":5.0}"#), &search).is_ok());
        for bad in [
            r#"{}"#,
            r#"{"query":""}"#,
            r#"{"query":1}"#,
            r#"{"query":"x","top":0}"#,
            r#"{"query":"x","top":201}"#,
            r#"{"query":"x","top":2.5}"#,
            r#"{"query":"x","type":"nope"}"#,
            r#"{"query":"x","extra":1}"#,
            r#"{"query":"x","relation":[]}"#,
            r#"{"query":"x","relation":["nope"]}"#,
            r#"{"query":"x","confidence":"sure"}"#,
            r#"{"query":"x","min_score":"1"}"#,
        ] {
            assert!(check_object(&args(bad), &search).is_err(), "{bad}");
        }
        let sub = schema("subgraph");
        assert!(check_object(&args(r#"{"communities":[0,1],"depth":6}"#), &sub).is_ok());
        assert!(check_object(&args(r#"{"communities":[-1]}"#), &sub).is_err());
        assert!(check_object(&args(r#"{"nodes":[""]}"#), &sub).is_err());
        let report = schema("report");
        assert!(check_object(&args(r#"{}"#), &report).is_ok());
        assert!(check_object(&args(r#"{"top":1}"#), &report).is_err());
        assert!(
            !tools
                .iter()
                .any(|t| t.name == "profile_file" || t.name == "rebuild")
        );
    }

    #[test]
    fn a_call_filter_replaces_the_default_one() {
        let args = |text: &str| match json_support::from_str(text).unwrap() {
            JsonValue::Object(m) => m,
            _ => unreachable!(),
        };
        assert!(call_filter(&args(r#"{"node":"x"}"#)).unwrap().is_none());
        let any = call_filter(&args(r#"{"confidence":"any"}"#))
            .unwrap()
            .unwrap();
        assert!(any.is_default());
        let f = call_filter(&args(
            r#"{"relation":["joins","joins","mentions"],"min_score":0.5}"#,
        ))
        .unwrap()
        .unwrap();
        assert_eq!(f.relations.unwrap().len(), 2);
        assert_eq!(f.min_score, Some(0.5));
    }
}
