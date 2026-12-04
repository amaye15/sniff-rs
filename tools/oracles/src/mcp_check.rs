//! `mcp-check`: `sniff-rs mcp` against an independent MCP client.
//!
//! The client is `rmcp`, the official Rust SDK of the Model Context Protocol
//! (github.com/modelcontextprotocol/rust-sdk). It starts `sniff-rs mcp
//! INPUT` as a child process and speaks to it over stdio, once in each
//! protocol revision: the `initialize` handshake of 2024-11-05, 2025-03-26,
//! 2025-06-18 and 2025-11-25, and the `server/discover` start of 2026-07-28.
//! For each input and each revision the check:
//!
//! 1. reads the server's revision, name and instructions;
//! 2. lists the tools: the names for the input, the fields the revision
//!    defines, and each `inputSchema` (and the `outputSchema` of `subgraph`)
//!    is a valid JSON Schema (the `jsonschema` crate, against its
//!    meta-schema);
//! 3. calls each tool with valid arguments. The text must be what the CLI
//!    command prints in Markdown. The structured result must be what the CLI
//!    prints with `--output-format json`, compared as parsed JSON, and only
//!    revisions from 2025-06-18 have one. When the CLI refuses the query,
//!    the call must be a tool error (`isError`) whose text the CLI also
//!    prints;
//! 4. calls each tool with bad arguments. `jsonschema` decides which of them
//!    break the tool's input schema: those must give the protocol error
//!    -32602 before 2025-11-25 and a tool error from 2025-11-25 on (SEP-1303).
//!    The others (an unknown node, a path out of the folder) must give a tool
//!    error. An unknown tool is -32602 in every revision.
//!
//! The inputs: the folder `tests/fixtures/edge_knowledge_graph`, a
//! `graph.json` that `sniff-rs graph` writes for this check, and the folder
//! `tests/fixtures/edge_graph_code`; and a server started with
//! `--confidence extracted`, whose calls must equal the CLI with the same
//! flag unless a call names its own filter.
//!
//! Then a raw-line test writes lines straight to the child's stdin, with no
//! SDK in between: version negotiation, malformed JSON, invalid UTF-8, an
//! overlong line, batches, an unknown method, notifications (no reply),
//! responses (no reply), ids echoed exactly, the modern `_meta` rules, and
//! the exit status 0 at the end of stdin.
//!
//! More folders can follow on the command line (`mcp-check DIR...`); each is
//! served and checked as a data folder.
//!
//! `--break` runs the CLI side of `communities` with `--top 1`, so its
//! structured results differ and the check fails.

use std::collections::{BTreeMap, HashMap};
use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant};

use rmcp::model::{
    CallToolRequestParams, CallToolResult, ClientCapabilities, ClientConfig, Implementation,
    ProtocolVersion,
};
use rmcp::service::RunningService;
use rmcp::transport::TokioChildProcess;
use rmcp::{ClientLifecycleMode, ClientServiceExt, RoleClient, ServiceError, ServiceExt};
use serde_json::{Value, json};

use crate::common::{Opts, parse_opts};
use crate::sniff::Scratch;

/// The revisions the server must speak, oldest first.
const REVISIONS: [&str; 5] = [
    "2024-11-05",
    "2025-03-26",
    "2025-06-18",
    "2025-11-25",
    "2026-07-28",
];

const GRAPH_TOOLS: [&str; 8] = [
    "search",
    "explain",
    "neighbors",
    "path",
    "subgraph",
    "communities",
    "rank",
    "report",
];

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &[])?;
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio: {e}"))?;
    let mut tally = Tally::default();
    let scratch = Scratch::new("mcp")?;
    let graph_dir = scratch.0.join("kg.graph");
    crate::sniff::run(
        &opts.bin,
        &[
            "graph",
            "tests/fixtures/edge_knowledge_graph",
            graph_dir.to_str().ok_or("scratch path")?,
            "--no-cache",
        ],
    )?;
    let graph_json = graph_dir.join("graph.json");
    let mut inputs: Vec<Input> = vec![
        Input::data("tests/fixtures/edge_knowledge_graph"),
        Input {
            path: graph_json.to_string_lossy().to_string(),
            data_dir: false,
            report_file: Some(graph_dir.join("GRAPH_REPORT.md")),
            server_flags: Vec::new(),
        },
        Input::data("tests/fixtures/edge_graph_code"),
    ];
    // More folders from the command line, such as real data folders.
    inputs.extend(opts.rest.iter().map(|p| Input::data(p)));
    let outside = scratch.0.join("outside.csv");
    std::fs::write(&outside, "a,b\n1,2\n").map_err(|e| e.to_string())?;
    let outside_file = std::fs::canonicalize(&outside)
        .map_err(|e| e.to_string())?
        .to_string_lossy()
        .to_string();
    let mut cli = Cli::new(&opts.bin);
    for (i, input) in inputs.iter().enumerate() {
        let queries = match queries_for(input, &mut cli, &opts, &outside_file) {
            Ok(q) => q,
            // A folder from the command line that is too small to ask
            // about is skipped; the committed inputs must work.
            Err(e) if i >= 3 => {
                println!("{}: skipped: {e}", short(&input.path));
                continue;
            }
            Err(e) => return Err(e),
        };
        for rev in REVISIONS {
            let label = format!("{} @ {rev}", short(&input.path));
            let r = runtime.block_on(check_session(input, rev, &queries, &mut cli, &opts));
            tally.add(&label, r);
        }
    }
    // A server with a default filter: a call without its own filter must
    // equal the CLI with the same flag; a call with one replaces it.
    let filtered = Input {
        server_flags: vec!["--confidence".to_string(), "extracted".to_string()],
        ..Input::data("tests/fixtures/edge_knowledge_graph")
    };
    let queries = default_filter_queries(&filtered, &mut cli)?;
    for rev in ["2025-06-18", "2026-07-28"] {
        let label = format!("--confidence extracted @ {rev}");
        let r = runtime.block_on(check_session(&filtered, rev, &queries, &mut cli, &opts));
        tally.add(&label, r);
    }
    let r = raw_lines(&opts.bin, &inputs[0].path);
    tally.add("raw lines", r);
    println!(
        "mcp-check: {} sessions, {} checks, {} problems",
        tally.sessions, tally.checks, tally.problems
    );
    if tally.problems == 0 {
        Ok(())
    } else {
        Err(format!("{} problems", tally.problems))
    }
}

#[derive(Default)]
struct Tally {
    sessions: usize,
    checks: usize,
    problems: usize,
}

impl Tally {
    fn add(&mut self, label: &str, r: Result<Report, String>) {
        self.sessions += 1;
        match r {
            Ok(rep) => {
                self.checks += rep.checks;
                self.problems += rep.problems.len();
                if rep.problems.is_empty() {
                    println!("{label}: {} checks agree", rep.checks);
                } else {
                    println!(
                        "{label}: {} of {} checks DIFFER",
                        rep.problems.len(),
                        rep.checks
                    );
                    for p in rep.problems.iter().take(12) {
                        println!("  {p}");
                    }
                }
            }
            Err(e) => {
                self.problems += 1;
                println!("{label}: FAILED: {e}");
            }
        }
    }
}

#[derive(Default)]
struct Report {
    checks: usize,
    problems: Vec<String>,
}

impl Report {
    fn expect(&mut self, ok: bool, what: impl FnOnce() -> String) {
        self.checks += 1;
        if !ok {
            self.problems.push(what());
        }
    }
}

fn short(path: &str) -> String {
    Path::new(path)
        .file_name()
        .map(|n| n.to_string_lossy().to_string())
        .unwrap_or_else(|| path.to_string())
}

struct Input {
    /// The path the server and the CLI are given.
    path: String,
    data_dir: bool,
    /// The GRAPH_REPORT.md that `sniff-rs graph` wrote beside a graph.json.
    report_file: Option<PathBuf>,
    /// Flags of `sniff-rs mcp` (a default filter).
    server_flags: Vec<String>,
}

impl Input {
    fn data(path: &str) -> Input {
        Input {
            path: path.to_string(),
            data_dir: true,
            report_file: None,
            server_flags: Vec::new(),
        }
    }
}

/// What the CLI printed for one command line.
#[derive(Clone)]
struct CliRun {
    ok: bool,
    stdout: String,
    stderr: String,
}

/// Runs the CLI once per command line.
struct Cli {
    bin: String,
    cache: HashMap<Vec<String>, CliRun>,
}

impl Cli {
    fn new(bin: &str) -> Cli {
        Cli {
            bin: bin.to_string(),
            cache: HashMap::new(),
        }
    }

    fn run(&mut self, args: &[String]) -> Result<CliRun, String> {
        if let Some(r) = self.cache.get(args) {
            return Ok(r.clone());
        }
        let out = Command::new(&self.bin)
            .args(args)
            .output()
            .map_err(|e| format!("{}: {e}", self.bin))?;
        let r = CliRun {
            ok: out.status.success(),
            stdout: String::from_utf8_lossy(&out.stdout).to_string(),
            stderr: String::from_utf8_lossy(&out.stderr).to_string(),
        };
        self.cache.insert(args.to_vec(), r.clone());
        Ok(r)
    }
}

fn strs(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| s.to_string()).collect()
}

/// What the CLI must agree with, for one call.
enum Want {
    /// The CLI command in Markdown (and in JSON, when it has that form).
    Cli {
        md: Vec<String>,
        json: Option<Vec<String>>,
    },
    /// The text of a file (GRAPH_REPORT.md).
    File(PathBuf),
    /// Only that the call is no error, and the text holds this.
    Holds(String),
    /// A tool error (`isError`) whose text holds this.
    ToolError(String),
}

struct Query {
    tool: String,
    args: Value,
    want: Want,
}

fn q(tool: &str, args: Value, want: Want) -> Query {
    Query {
        tool: tool.to_string(),
        args,
        want,
    }
}

/// `md` and `json` command lines of one graph query.
fn cli_pair(mut args: Vec<String>, has_json: bool) -> Want {
    let md = {
        let mut a = args.clone();
        a.push("--output-format".to_string());
        a.push("md".to_string());
        a
    };
    let json = has_json.then(|| {
        args.push("--output-format".to_string());
        args.push("json".to_string());
        args
    });
    Want::Cli { md, json }
}

/// The node ids to ask about: the best connected files and tables.
fn top_nodes(input: &Input, cli: &mut Cli) -> Result<Vec<String>, String> {
    let r = cli.run(&strs(&["rank", &input.path, "--output-format", "json"]))?;
    if !r.ok {
        return Err(format!("rank {}: {}", input.path, r.stderr));
    }
    let doc: Value = serde_json::from_str(&r.stdout).map_err(|e| e.to_string())?;
    Ok(doc["nodes"]
        .as_array()
        .ok_or("rank without nodes")?
        .iter()
        .filter_map(|n| n["id"].as_str().map(str::to_string))
        .take(3)
        .collect())
}

/// The first word of a node's label, to search for.
fn word_of(id: &str) -> String {
    id.rsplit('/')
        .next()
        .unwrap_or(id)
        .split(|c: char| !c.is_alphanumeric())
        .find(|w| w.len() > 2)
        .unwrap_or("data")
        .to_lowercase()
}

/// Every regular file below `dir`.
fn files_under(dir: &Path, out: &mut Vec<PathBuf>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in read.flatten() {
        let path = entry.path();
        match entry.file_type() {
            Ok(k) if k.is_dir() => files_under(&path, out),
            Ok(k) if k.is_file() => out.push(path),
            _ => {}
        }
    }
}

/// Up to `n` files of a data folder, relative to it, spread over the sorted
/// list.
fn some_files(dir: &Path, n: usize) -> Vec<String> {
    let mut all = Vec::new();
    files_under(dir, &mut all);
    all.sort();
    let step = (all.len() / n.max(1)).max(1);
    all.iter()
        .step_by(step)
        .take(n)
        .filter_map(|p| p.strip_prefix(dir).ok())
        .map(|p| p.to_string_lossy().replace('\\', "/"))
        .collect()
}

/// The calls to make on `input`. `outside_file` is an absolute path to a file
/// outside every served folder.
fn queries_for(
    input: &Input,
    cli: &mut Cli,
    opts: &Opts,
    outside_file: &str,
) -> Result<Vec<Query>, String> {
    let nodes = top_nodes(input, cli)?;
    if nodes.len() < 3 {
        return Err(format!("{}: fewer than 3 nodes", input.path));
    }
    let p = input.path.as_str();
    let (a, b, c) = (nodes[0].as_str(), nodes[1].as_str(), nodes[2].as_str());
    let word = word_of(a);
    let mut out = vec![
        q(
            "search",
            json!({"query": word}),
            cli_pair(strs(&["search", p, &word]), true),
        ),
        q(
            "search",
            json!({"query": "a*", "type": "file", "top": 5}),
            cli_pair(
                strs(&["search", p, "a*", "--type", "file", "--top", "5"]),
                true,
            ),
        ),
        q(
            "search",
            json!({"query": "zzqqxxnomatch"}),
            cli_pair(strs(&["search", p, "zzqqxxnomatch"]), true),
        ),
        q(
            "search",
            json!({"query": word, "confidence": "extracted"}),
            cli_pair(
                strs(&["search", p, &word, "--confidence", "extracted"]),
                true,
            ),
        ),
    ];
    for n in [a, b, c] {
        out.push(q(
            "explain",
            json!({"node": n}),
            cli_pair(strs(&["explain", p, n]), true),
        ));
    }
    out.push(q(
        "neighbors",
        json!({"node": a}),
        cli_pair(strs(&["neighbors", p, a]), true),
    ));
    out.push(q(
        "neighbors",
        json!({"node": b, "depth": 2}),
        cli_pair(strs(&["neighbors", p, b, "--depth", "2"]), true),
    ));
    out.push(q(
        "neighbors",
        json!({"node": a, "relation": ["mentions", "joins"]}),
        cli_pair(
            strs(&["neighbors", p, a, "--relation", "mentions,joins"]),
            true,
        ),
    ));
    out.push(q(
        "path",
        json!({"from": a, "to": b}),
        cli_pair(strs(&["path", p, a, b]), true),
    ));
    out.push(q(
        "path",
        json!({"from": a, "to": c, "paths": 3}),
        cli_pair(strs(&["path", p, a, c, "--paths", "3"]), true),
    ));
    // Refused by the CLI: the same node twice.
    out.push(q(
        "path",
        json!({"from": a, "to": a}),
        cli_pair(strs(&["path", p, a, a]), true),
    ));
    out.push(q(
        "subgraph",
        json!({"nodes": [a]}),
        cli_pair(strs(&["subgraph", p, "--node", a]), true),
    ));
    out.push(q(
        "subgraph",
        json!({"communities": [0], "depth": 2}),
        cli_pair(
            strs(&["subgraph", p, "--community", "0", "--depth", "2"]),
            true,
        ),
    ));
    out.push(q(
        "subgraph",
        json!({"nodes": [b], "communities": [1], "min_score": 0.5}),
        cli_pair(
            strs(&[
                "subgraph",
                p,
                "--node",
                b,
                "--community",
                "1",
                "--min-score",
                "0.5",
            ]),
            true,
        ),
    ));
    out.push(q(
        "subgraph",
        json!({"communities": [999]}),
        cli_pair(strs(&["subgraph", p, "--community", "999"]), true),
    ));
    // The broken expectation: the CLI side lists one community only.
    let top1: &[&str] = if opts.broken { &["--top", "1"] } else { &[] };
    let mut communities = strs(&["communities", p]);
    communities.extend(strs(top1));
    out.push(q("communities", json!({}), cli_pair(communities, true)));
    out.push(q(
        "communities",
        json!({"top": 2, "members": true}),
        cli_pair(strs(&["communities", p, "--top", "2", "--members"]), true),
    ));
    out.push(q(
        "communities",
        json!({"relation": ["mentions"]}),
        cli_pair(strs(&["communities", p, "--relation", "mentions"]), true),
    ));
    out.push(q("rank", json!({}), cli_pair(strs(&["rank", p]), true)));
    out.push(q(
        "rank",
        json!({"top": 3, "sort": "importance"}),
        cli_pair(
            strs(&["rank", p, "--top", "3", "--sort", "importance"]),
            true,
        ),
    ));
    out.push(q(
        "rank",
        json!({"min_score": 0.5, "confidence": "inferred"}),
        cli_pair(
            strs(&["rank", p, "--min-score", "0.5", "--confidence", "inferred"]),
            true,
        ),
    ));
    let report = match &input.report_file {
        Some(f) => Want::File(f.clone()),
        None => Want::Cli {
            md: strs(&["graph", p, "-", "--output-format", "md", "--no-cache"]),
            json: None,
        },
    };
    out.push(q("report", json!({}), report));
    // Schema-valid calls that fail.
    out.push(q(
        "explain",
        json!({"node": "no/such/node.csv"}),
        Want::ToolError("no/such/node.csv".to_string()),
    ));
    out.push(q(
        "subgraph",
        json!({}),
        Want::ToolError("at least one node or community".to_string()),
    ));
    if input.data_dir {
        let dir = Path::new(p);
        for (i, rel) in some_files(dir, 6).iter().enumerate() {
            let full = dir.join(rel).to_string_lossy().to_string();
            let samples = if i % 2 == 0 { 3 } else { 1 };
            let mut md = strs(&[&full, "-", "--samples", &samples.to_string()]);
            let mut js = md.clone();
            js.extend(strs(&["--output-format", "json"]));
            md.extend(strs(&["--output-format", "md"]));
            let args = if samples == 3 {
                json!({"path": rel})
            } else {
                json!({"path": rel, "samples": samples})
            };
            out.push(q("profile_file", args, Want::Cli { md, json: Some(js) }));
        }
        // A folder above, and a file that exists outside the folder.
        for outside in ["..", outside_file] {
            out.push(q(
                "profile_file",
                json!({"path": outside}),
                Want::ToolError("outside the served directory".to_string()),
            ));
        }
        out.push(q(
            "profile_file",
            json!({"path": "no-such-file.csv"}),
            Want::ToolError("no-such-file.csv".to_string()),
        ));
        out.push(q("rebuild", json!({}), Want::Holds("graphed".to_string())));
        // The same search after the rebuild.
        out.push(q(
            "search",
            json!({"query": word}),
            cli_pair(strs(&["search", p, &word]), true),
        ));
    }
    Ok(out)
}

/// Calls on a server started with `--confidence extracted`.
fn default_filter_queries(input: &Input, cli: &mut Cli) -> Result<Vec<Query>, String> {
    let nodes = top_nodes(input, cli)?;
    let p = input.path.as_str();
    let a = nodes[0].as_str();
    Ok(vec![
        q(
            "neighbors",
            json!({"node": a}),
            cli_pair(
                strs(&["neighbors", p, a, "--confidence", "extracted"]),
                true,
            ),
        ),
        q(
            "rank",
            json!({}),
            cli_pair(strs(&["rank", p, "--confidence", "extracted"]), true),
        ),
        // A call's own filter replaces the default one.
        q(
            "neighbors",
            json!({"node": a, "confidence": "any"}),
            cli_pair(strs(&["neighbors", p, a]), true),
        ),
        q(
            "communities",
            json!({"relation": ["mentions"]}),
            cli_pair(strs(&["communities", p, "--relation", "mentions"]), true),
        ),
    ])
}

/// Calls whose arguments may break the schema. `jsonschema` decides.
fn bad_calls(data_dir: bool) -> Vec<(&'static str, Value)> {
    let mut v = vec![
        ("search", json!({})),
        ("search", json!({"query": 1})),
        ("search", json!({"query": ""})),
        ("search", json!({"query": "x", "top": 0})),
        ("search", json!({"query": "x", "top": 201})),
        ("search", json!({"query": "x", "top": 2.5})),
        ("search", json!({"query": "x", "type": "nope"})),
        ("search", json!({"query": "x", "extra": true})),
        ("search", json!({"query": "x", "relation": []})),
        ("search", json!({"query": "x", "relation": ["nope"]})),
        ("search", json!({"query": "x", "confidence": "sure"})),
        ("search", json!({"query": "x", "min_score": "0.5"})),
        ("explain", json!({"node": ""})),
        ("explain", json!({"node": ["a"]})),
        ("neighbors", json!({"node": "x", "depth": 7})),
        ("neighbors", json!({"node": "x", "depth": 0})),
        ("path", json!({"from": "a"})),
        ("path", json!({"from": "a", "to": "b", "paths": 21})),
        ("subgraph", json!({"communities": [-1]})),
        ("subgraph", json!({"nodes": "x"})),
        ("subgraph", json!({"nodes": ["x"], "depth": 9})),
        ("communities", json!({"top": "2"})),
        ("communities", json!({"members": "yes"})),
        ("rank", json!({"sort": "size"})),
        ("rank", json!({"top": 0})),
        ("report", json!({"top": 1})),
        // Schema-valid, but the node does not exist.
        ("neighbors", json!({"node": "no/such/node", "depth": 2})),
        ("path", json!({"from": "no/such/a", "to": "no/such/b"})),
    ];
    if data_dir {
        v.extend([
            ("profile_file", json!({})),
            ("profile_file", json!({"path": "x", "samples": 0})),
            ("profile_file", json!({"path": "/"})),
            ("rebuild", json!({"x": 1})),
        ]);
    }
    v
}

type Client = RunningService<RoleClient, ClientConfig>;

fn protocol(rev: &str) -> ProtocolVersion {
    match rev {
        "2024-11-05" => ProtocolVersion::V_2024_11_05,
        "2025-03-26" => ProtocolVersion::V_2025_03_26,
        "2025-06-18" => ProtocolVersion::V_2025_06_18,
        "2025-11-25" => ProtocolVersion::V_2025_11_25,
        _ => ProtocolVersion::V_2026_07_28,
    }
}

async fn connect(bin: &str, input: &Input, rev: &str) -> Result<Client, String> {
    let mut cmd = tokio::process::Command::new(bin);
    cmd.arg("mcp").args(&input.server_flags).arg(&input.path);
    let (transport, _) = TokioChildProcess::builder(cmd)
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn {bin} mcp: {e}"))?;
    let info = ClientConfig::new(
        ClientCapabilities::default(),
        Implementation::new("mcp-check", "0.1.0"),
    );
    if rev == "2026-07-28" {
        info.serve_with_lifecycle(
            transport,
            ClientLifecycleMode::Discover {
                preferred_versions: vec![ProtocolVersion::V_2026_07_28],
            },
        )
        .await
        .map_err(|e| format!("discover: {e}"))
    } else {
        info.with_protocol_version(protocol(rev))
            .serve(transport)
            .await
            .map_err(|e| format!("initialize: {e}"))
    }
}

async fn call(client: &Client, tool: &str, args: &Value) -> Result<CallToolResult, ServiceError> {
    let mut params = CallToolRequestParams::new(tool.to_string());
    if let Value::Object(m) = args {
        params = params.with_arguments(m.clone());
    }
    client.call_tool(params).await
}

/// The text of the first content block.
fn text_of(r: &CallToolResult) -> String {
    let content = serde_json::to_value(&r.content).unwrap_or(Value::Null);
    content[0]["text"].as_str().unwrap_or("").to_string()
}

async fn check_session(
    input: &Input,
    rev: &str,
    queries: &[Query],
    cli: &mut Cli,
    opts: &Opts,
) -> Result<Report, String> {
    let mut rep = Report::default();
    let client = connect(&opts.bin, input, rev).await?;
    let structured = rev >= "2025-06-18";

    // 1. The server.
    let info = client.peer_info().ok_or("no server info")?;
    let agreed = serde_json::to_value(&info.protocol_version).unwrap_or(Value::Null);
    rep.expect(agreed == json!(rev), || {
        format!("revision {agreed}, not {rev}")
    });
    let name = info.server_info.as_ref().map(|s| s.name.clone());
    rep.expect(name.as_deref() == Some("sniff-rs"), || {
        format!("server name {name:?}")
    });
    let lines = info.instructions.as_deref().unwrap_or("").lines().count();
    rep.expect((5..=10).contains(&lines), || {
        format!("{lines} lines of instructions")
    });

    // 2. The tools.
    let listed = client
        .list_tools(None)
        .await
        .map_err(|e| format!("tools/list: {e}"))?;
    rep.expect(listed.next_cursor.is_none(), || "a second page".to_string());
    let mut want_names: Vec<&str> = GRAPH_TOOLS.to_vec();
    if input.data_dir {
        want_names.extend(["profile_file", "rebuild"]);
    }
    let names: Vec<String> = listed.tools.iter().map(|t| t.name.to_string()).collect();
    rep.expect(names == want_names, || format!("tools {names:?}"));
    let mut validators: BTreeMap<String, jsonschema::Validator> = BTreeMap::new();
    let mut output_validators: BTreeMap<String, jsonschema::Validator> = BTreeMap::new();
    for tool in &listed.tools {
        let t = serde_json::to_value(tool).map_err(|e| e.to_string())?;
        let name = tool.name.to_string();
        let schema = t["inputSchema"].clone();
        let meta = jsonschema::meta::validate(&schema);
        rep.expect(meta.is_ok(), || {
            format!("{name}: inputSchema is no valid JSON Schema: {meta:?}")
        });
        rep.expect(schema["additionalProperties"] == json!(false), || {
            format!("{name}: inputSchema allows other arguments")
        });
        match jsonschema::validator_for(&schema) {
            Ok(v) => {
                validators.insert(name.clone(), v);
            }
            Err(e) => rep.expect(false, || format!("{name}: inputSchema: {e}")),
        }
        rep.expect(t.get("title").is_some() == structured, || {
            format!("{name}: title present is not {structured} in {rev}")
        });
        let annotated = rev >= "2025-03-26";
        rep.expect(t.get("annotations").is_some() == annotated, || {
            format!("{name}: annotations present is not {annotated} in {rev}")
        });
        if annotated {
            rep.expect(t["annotations"]["readOnlyHint"] == json!(true), || {
                format!("{name}: not read-only")
            });
        }
        let has_output = structured && name == "subgraph";
        rep.expect(t.get("outputSchema").is_some() == has_output, || {
            format!("{name}: outputSchema present is not {has_output}")
        });
        if let Some(out) = t.get("outputSchema") {
            let meta = jsonschema::meta::validate(out);
            rep.expect(meta.is_ok(), || {
                format!("{name}: outputSchema is no valid JSON Schema: {meta:?}")
            });
            if let Ok(v) = jsonschema::validator_for(out) {
                output_validators.insert(name.clone(), v);
            }
        }
    }

    // 3. Valid calls.
    for query in queries {
        let label = format!("{} {}", query.tool, query.args);
        if let Some(v) = validators.get(&query.tool) {
            rep.expect(v.is_valid(&query.args), || {
                format!("{label}: the schema refuses a call the CLI takes")
            });
        }
        let got = call(&client, &query.tool, &query.args).await;
        let r = match got {
            Ok(r) => r,
            Err(e) => {
                rep.expect(false, || format!("{label}: {e}"));
                continue;
            }
        };
        let is_error = r.is_error == Some(true);
        let text = text_of(&r);
        match &query.want {
            Want::Cli { md, json: js } => {
                let md_run = cli.run(md)?;
                if !md_run.ok {
                    rep.expect(is_error, || {
                        format!("{label}: the CLI fails, the call does not")
                    });
                    let first = text.lines().next().unwrap_or("");
                    rep.expect(!first.is_empty() && md_run.stderr.contains(first), || {
                        format!(
                            "{label}: error {first:?} is not the CLI's {:?}",
                            md_run.stderr
                        )
                    });
                    rep.expect(r.structured_content.is_none(), || {
                        format!("{label}: an error with structured content")
                    });
                    continue;
                }
                rep.expect(!is_error, || format!("{label}: tool error {text:?}"));
                rep.expect(text.trim_end() == md_run.stdout.trim_end(), || {
                    format!("{label}: the text differs from the CLI's Markdown")
                });
                match (js, structured) {
                    (Some(js), true) => {
                        let js_run = cli.run(js)?;
                        let want: Value = serde_json::from_str(&js_run.stdout)
                            .map_err(|e| format!("{label}: CLI JSON: {e}"))?;
                        let same = r.structured_content.as_ref() == Some(&want);
                        rep.expect(same, || {
                            format!("{label}: the structured result differs from the CLI's JSON")
                        });
                        if let (Some(v), Some(sc)) =
                            (output_validators.get(&query.tool), &r.structured_content)
                        {
                            rep.expect(v.is_valid(sc), || {
                                format!("{label}: the result breaks the outputSchema")
                            });
                        }
                    }
                    _ => rep.expect(r.structured_content.is_none(), || {
                        format!("{label}: structured content in {rev}")
                    }),
                }
            }
            Want::File(path) => {
                let want = std::fs::read_to_string(path).map_err(|e| e.to_string())?;
                rep.expect(!is_error && text.trim_end() == want.trim_end(), || {
                    format!("{label}: the text differs from {}", path.display())
                });
                rep.expect(r.structured_content.is_none(), || {
                    format!("{label}: structured content for a text-only tool")
                });
            }
            Want::Holds(part) => {
                rep.expect(!is_error && text.contains(part.as_str()), || {
                    format!("{label}: {text:?} lacks {part:?}")
                });
            }
            Want::ToolError(part) => {
                rep.expect(is_error && text.contains(part.as_str()), || {
                    format!("{label}: want a tool error with {part:?}, got {is_error} {text:?}")
                });
            }
        }
    }

    // 4. Bad calls.
    for (tool, args) in bad_calls(input.data_dir) {
        let label = format!("{tool} {args}");
        let schema_ok = validators.get(tool).is_some_and(|v| v.is_valid(&args));
        let got = call(&client, tool, &args).await;
        match (schema_ok, rev >= "2025-11-25", got) {
            (true, _, Ok(r)) | (false, true, Ok(r)) => {
                rep.expect(r.is_error == Some(true), || {
                    format!("{label}: want a tool error, got {:?}", text_of(&r))
                });
            }
            (false, false, Err(ServiceError::McpError(e))) => {
                rep.expect(e.code.0 == -32602, || format!("{label}: code {}", e.code.0));
            }
            (_, _, other) => {
                rep.expect(false, || {
                    format!(
                        "{label}: schema valid {schema_ok}, got {:?}",
                        other.map(|r| text_of(&r))
                    )
                });
            }
        }
    }
    let unknown = if input.data_dir {
        "nope"
    } else {
        "profile_file"
    };
    match call(&client, unknown, &json!({})).await {
        Err(ServiceError::McpError(e)) => {
            rep.expect(e.code.0 == -32602, || {
                format!("unknown tool: code {}", e.code.0)
            });
        }
        other => rep.expect(false, || {
            format!("unknown tool {unknown}: {:?}", other.map(|r| text_of(&r)))
        }),
    }
    let _ = client.cancel().await;
    Ok(rep)
}

// ---------------------------------------------------------------------------
// The raw-line test
// ---------------------------------------------------------------------------

/// A child `sniff-rs mcp` fed lines by hand.
struct Raw {
    child: std::process::Child,
    stdin: Option<std::process::ChildStdin>,
    lines: Receiver<String>,
}

impl Raw {
    fn start(bin: &str, input: &str) -> Result<Raw, String> {
        let mut child = Command::new(bin)
            .args(["mcp", input])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("{bin}: {e}"))?;
        let stdin = child.stdin.take();
        let stdout = child.stdout.take().ok_or("no stdout")?;
        let (tx, lines) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            for line in std::io::BufReader::new(stdout).lines() {
                let Ok(line) = line else { break };
                if tx.send(line).is_err() {
                    break;
                }
            }
        });
        Ok(Raw {
            child,
            stdin,
            lines,
        })
    }

    fn send_bytes(&mut self, bytes: &[u8]) -> Result<(), String> {
        let stdin = self.stdin.as_mut().ok_or("stdin closed")?;
        stdin
            .write_all(bytes)
            .and_then(|()| stdin.write_all(b"\n"))
            .and_then(|()| stdin.flush())
            .map_err(|e| e.to_string())
    }

    fn send(&mut self, line: &str) -> Result<(), String> {
        self.send_bytes(line.as_bytes())
    }

    /// The next line, as text.
    fn reply_text(&mut self) -> Result<String, String> {
        self.lines
            .recv_timeout(Duration::from_secs(120))
            .map_err(|_| "no reply within 120 s".to_string())
    }

    fn ask(&mut self, line: &str) -> Result<Value, String> {
        self.send(line)?;
        let text = self.reply_text()?;
        serde_json::from_str(&text).map_err(|e| format!("reply is not JSON ({e}): {text}"))
    }

    fn finish(mut self) -> Result<std::process::ExitStatus, String> {
        drop(self.stdin.take());
        let start = Instant::now();
        loop {
            if let Some(status) = self.child.try_wait().map_err(|e| e.to_string())? {
                return Ok(status);
            }
            if start.elapsed() > Duration::from_secs(60) {
                let _ = self.child.kill();
                return Err("no exit within 60 s of the end of stdin".to_string());
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }
}

impl Drop for Raw {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

fn init_line(id: u64, rev: &str) -> String {
    json!({
        "jsonrpc": "2.0",
        "id": id,
        "method": "initialize",
        "params": {"protocolVersion": rev, "capabilities": {}, "clientInfo": {"name": "raw", "version": "1"}},
    })
    .to_string()
}

const MODERN_META: &str = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}"#;

fn raw_lines(bin: &str, input: &str) -> Result<Report, String> {
    let mut rep = Report::default();
    let mut s = Raw::start(bin, input)?;

    // Before initialize: a request with no revision, then a ping.
    let r = s.ask(r#"{"jsonrpc":"2.0","id":1,"method":"tools/list"}"#)?;
    rep.expect(r["error"]["code"] == json!(-32602), || {
        format!("no revision: {r}")
    });
    let r = s.ask(r#"{"jsonrpc":"2.0","id":2,"method":"ping"}"#)?;
    rep.expect(r["result"] == json!({}), || format!("early ping: {r}"));

    // Version negotiation: `initialize` selects legacy semantics (2026-07-28,
    // "Backward Compatibility"), so a legacy revision is echoed, and the
    // modern one or an unknown one gets 2025-11-25, the newest revision with
    // the handshake. No answer to `initialize` has modern fields.
    for asked in REVISIONS
        .iter()
        .copied()
        .chain(["1999-01-01", "2099-01-01"])
    {
        let want = if asked < "2026-07-28" && REVISIONS.contains(&asked) {
            asked
        } else {
            "2025-11-25"
        };
        let r = s.ask(&init_line(3, asked))?;
        rep.expect(r["result"]["protocolVersion"] == json!(want), || {
            format!("initialize {asked}: want {want}, got {r}")
        });
        rep.expect(r["result"].get("resultType").is_none(), || {
            format!("initialize {asked}: a resultType")
        });
    }

    // The rest runs in a 2025-11-25 session.
    s.ask(&init_line(5, "2025-11-25"))?;
    s.send(r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#)?;

    // Malformed JSON, then the server goes on.
    let r = s.ask(r#"{"jsonrpc":"2.0","id":6,"#)?;
    rep.expect(
        r["error"]["code"] == json!(-32700) && r["id"].is_null(),
        || format!("malformed JSON: {r}"),
    );
    s.send_bytes(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"p\xffing\"}")?;
    let text = s.reply_text()?;
    let r: Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    rep.expect(r["error"]["code"] == json!(-32700), || {
        format!("invalid UTF-8: {r}")
    });
    // A line of 5 MiB is skipped whole.
    let long = format!(
        r#"{{"jsonrpc":"2.0","id":8,"method":"ping","params":{{"pad":"{}"}}}}"#,
        "x".repeat(5 * 1024 * 1024)
    );
    let r = s.ask(&long)?;
    rep.expect(
        r["error"]["code"] == json!(-32600) && r["id"].is_null(),
        || format!("long line: {r}"),
    );
    // Deep nesting is a parse error, not a crash.
    let deep = format!("{}{}", "[".repeat(100_000), "]".repeat(100_000));
    let r = s.ask(&deep)?;
    rep.expect(r["error"]["code"] == json!(-32700), || {
        format!("deep nesting: {r}")
    });

    // A batch is no message of 2025-11-25.
    let r = s.ask(r#"[{"jsonrpc":"2.0","id":9,"method":"ping"}]"#)?;
    rep.expect(
        r["error"]["code"] == json!(-32600) && r["id"].is_null(),
        || format!("batch: {r}"),
    );
    // An unknown method.
    let r = s.ask(r#"{"jsonrpc":"2.0","id":10,"method":"resources/list"}"#)?;
    rep.expect(
        r["error"]["code"] == json!(-32601) && r["id"] == json!(10),
        || format!("unknown method: {r}"),
    );
    // Notifications and responses get no reply: the next line answers the
    // ping after them.
    s.send(r#"{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":3}}"#)?;
    s.send(r#"{"jsonrpc":"2.0","method":"tools/call","params":{"name":"report"}}"#)?;
    s.send(r#"{"jsonrpc":"2.0","id":99,"result":{}}"#)?;
    let r = s.ask(r#"{"jsonrpc":"2.0","id":11,"method":"ping"}"#)?;
    rep.expect(r["id"] == json!(11), || format!("after notifications: {r}"));
    // Ids go back as written.
    for id in ["1.0", "-0", "1e3", r#""xA""#, "12345678901234567890", "-7"] {
        s.send(&format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"ping"}}"#))?;
        let text = s.reply_text()?;
        let want = format!(r#""id":{id},"#);
        rep.expect(text.contains(&want), || format!("id {id}: {text}"));
    }
    for (id, what) in [
        ("null", "null id"),
        ("true", "boolean id"),
        ("[1]", "array id"),
    ] {
        let r = s.ask(&format!(r#"{{"jsonrpc":"2.0","id":{id},"method":"ping"}}"#))?;
        rep.expect(
            r["error"]["code"] == json!(-32600) && r["id"].is_null(),
            || format!("{what}: {r}"),
        );
    }
    let r = s.ask(r#"{"jsonrpc":"1.0","id":12,"method":"ping"}"#)?;
    rep.expect(
        r["error"]["code"] == json!(-32600) && r["id"] == json!(12),
        || format!("jsonrpc 1.0: {r}"),
    );
    let r = s.ask(r#"{"jsonrpc":"2.0","id":13,"method":"ping","params":[1]}"#)?;
    rep.expect(r["error"]["code"] == json!(-32602), || {
        format!("array params: {r}")
    });
    let r = s.ask(r#"{"jsonrpc":"2.0","id":14,"method":"tools/list","params":{"cursor":"x"}}"#)?;
    rep.expect(r["error"]["code"] == json!(-32602), || {
        format!("cursor: {r}")
    });

    // The modern revision, in the same process.
    let r = s.ask(&format!(
        r#"{{"jsonrpc":"2.0","id":15,"method":"server/discover","params":{{{MODERN_META}}}}}"#
    ))?;
    let res = &r["result"];
    rep.expect(
        res["resultType"] == json!("complete")
            && res["supportedVersions"] == json!(REVISIONS.iter().rev().collect::<Vec<_>>())
            && res["ttlMs"].is_u64()
            && res["cacheScope"].is_string()
            && res["_meta"]["io.modelcontextprotocol/serverInfo"]["name"] == json!("sniff-rs"),
        || format!("discover: {r}"),
    );
    let r = s.ask(
        r#"{"jsonrpc":"2.0","id":16,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2099-01-01","io.modelcontextprotocol/clientCapabilities":{}}}}"#,
    )?;
    rep.expect(
        r["error"]["code"] == json!(-32022)
            && r["error"]["data"]["requested"] == json!("2099-01-01")
            && r["error"]["data"]["supported"][0] == json!("2026-07-28"),
        || format!("unsupported revision: {r}"),
    );
    let r = s.ask(
        r#"{"jsonrpc":"2.0","id":17,"method":"tools/list","params":{"_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28"}}}"#,
    )?;
    rep.expect(r["error"]["code"] == json!(-32602), || {
        format!("no clientCapabilities: {r}")
    });
    let r = s.ask(&format!(
        r#"{{"jsonrpc":"2.0","id":18,"method":"tools/list","params":{{{MODERN_META}}}}}"#
    ))?;
    rep.expect(
        r["result"]["resultType"] == json!("complete") && r["result"]["ttlMs"].is_u64(),
        || format!("modern tools/list: {r}"),
    );
    // The session is still 2025-11-25: no modern fields without _meta.
    let r = s.ask(r#"{"jsonrpc":"2.0","id":19,"method":"tools/list"}"#)?;
    rep.expect(
        r["result"].get("resultType").is_none() && r["result"].get("ttlMs").is_none(),
        || {
            format!(
                "legacy tools/list: {}",
                r["result"].get("resultType").is_some()
            )
        },
    );
    let status = s.finish()?;
    rep.expect(status.success(), || format!("exit status {status}"));

    // Batches in a 2025-03-26 session.
    let mut s = Raw::start(bin, input)?;
    s.ask(&init_line(1, "2025-03-26"))?;
    let r = s.ask(
        r#"[{"jsonrpc":"2.0","id":1,"method":"ping"},{"jsonrpc":"2.0","method":"notifications/initialized"},{"jsonrpc":"2.0","id":"b","method":"nope"},7]"#,
    )?;
    let ok = r.as_array().is_some_and(|a| {
        a.len() == 3
            && a[0]["id"] == json!(1)
            && a[0]["result"] == json!({})
            && a[1]["id"] == json!("b")
            && a[1]["error"]["code"] == json!(-32601)
            && a[2]["error"]["code"] == json!(-32600)
    });
    rep.expect(ok, || format!("batch: {r}"));
    let r = s.ask("[]")?;
    rep.expect(r["error"]["code"] == json!(-32600), || {
        format!("empty batch: {r}")
    });
    let r = s.ask(&format!("[{}]", init_line(2, "2025-03-26")))?;
    rep.expect(r[0]["error"]["code"] == json!(-32600), || {
        format!("initialize in a batch: {r}")
    });
    s.send(r#"[{"jsonrpc":"2.0","method":"notifications/initialized"}]"#)?;
    let r = s.ask(r#"{"jsonrpc":"2.0","id":3,"method":"ping"}"#)?;
    rep.expect(r["id"] == json!(3), || {
        format!("after a batch of notifications: {r}")
    });
    let status = s.finish()?;
    rep.expect(status.success(), || format!("exit status {status}"));

    // End of input before any message.
    let s = Raw::start(bin, input)?;
    let status = s.finish()?;
    rep.expect(status.success(), || format!("exit status {status} at once"));
    Ok(rep)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_search_word_comes_from_the_label() {
        assert_eq!(word_of("crm/customers.csv"), "customers");
        assert_eq!(word_of("a/b#t1"), "data");
        assert_eq!(word_of("docs/Report_2024.pdf"), "report");
    }

    #[test]
    fn a_query_has_a_markdown_and_a_json_command_line() {
        match cli_pair(strs(&["rank", "x"]), true) {
            Want::Cli { md, json } => {
                assert_eq!(md, strs(&["rank", "x", "--output-format", "md"]));
                assert_eq!(
                    json.unwrap(),
                    strs(&["rank", "x", "--output-format", "json"])
                );
            }
            _ => panic!("not a CLI want"),
        }
    }

    #[test]
    fn jsonschema_tells_schema_errors_from_other_errors() {
        let schema = json!({
            "type": "object",
            "properties": {"top": {"type": "integer", "minimum": 1, "maximum": 200}},
            "required": ["top"],
            "additionalProperties": false
        });
        assert!(jsonschema::meta::validate(&schema).is_ok());
        let v = jsonschema::validator_for(&schema).unwrap();
        assert!(v.is_valid(&json!({"top": 5})));
        assert!(v.is_valid(&json!({"top": 5.0})));
        assert!(!v.is_valid(&json!({"top": 0})));
        assert!(!v.is_valid(&json!({"top": 5, "x": 1})));
        assert!(!v.is_valid(&json!({})));
    }
}
