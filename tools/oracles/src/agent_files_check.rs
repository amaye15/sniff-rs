//! `agent-files`: `sniff-rs agent init` and `sniff-rs agent install`
//! against independent parsers.
//!
//! Every run of the binary has a cleared environment with only HOME,
//! USERPROFILE and PATH set (and, on Windows, the variables a process needs
//! to start). HOME is a scratch folder, and PATH is a scratch folder that
//! holds no real `claude`, `codex` or `gemini`. So no run can touch the real
//! home directory or start a real assistant. On Unix the PATH holds a stand-in
//! `claude` that records its arguments.
//!
//! The independent judges:
//! - `serde_json` (`preserve_order`): the server entry, and that every other
//!   key stays, in its order; also which JSON files must be accepted;
//! - `toml`: the `[mcp_servers.sniff-rs]` table, and that the rest of the
//!   document stays the same; also which TOML files must be accepted;
//! - `serde_yaml_ng` (a maintained fork of `serde_yaml`): the front matter of
//!   SKILL.md and of the Cursor rule;
//! - `pulldown-cmark`: that the markers of the block are HTML outside every
//!   code block, and so which Markdown files must be refused.
//!
//! The expected text of a marked block, and the expected bytes after an
//! uninstall, come from the spec (docs/plans/01b-agent-files.md), written
//! again here: the block goes after a blank line, and an uninstall gives the
//! old bytes back.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

use serde_json::Value;

use crate::common::{parse_opts, verdict};
use crate::sniff::Scratch;

const MD_BEGIN: &str = "<!-- sniff-rs:begin -->";
const MD_END: &str = "<!-- sniff-rs:end -->";

/// A small seeded generator (splitmix64).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }

    fn chance(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }

    fn pick<'a, T>(&mut self, items: &'a [T]) -> &'a T {
        &items[self.below(items.len())]
    }
}

/// The count of checks and the problems found.
#[derive(Default)]
struct Tally {
    checks: usize,
    problems: Vec<String>,
}

impl Tally {
    fn check(&mut self, ok: bool, what: impl FnOnce() -> String) {
        self.checks += 1;
        if !ok {
            let w = what();
            if self.problems.len() < 40 {
                println!("  problem: {w}");
            }
            self.problems.push(w);
        }
    }
}

/// How one file is checked.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Kind {
    Json {
        container: &'static str,
        typed: bool,
    },
    Markdown,
    Toml,
    Skill,
    Rule,
}

/// One file that a command writes: where (under the project or the home
/// folder) and how it is checked.
#[derive(Clone, Debug)]
struct Spec {
    rel: String,
    home: bool,
    kind: Kind,
}

fn spec(rel: &str, home: bool, kind: Kind) -> Spec {
    Spec {
        rel: rel.to_string(),
        home,
        kind,
    }
}

/// The files of `init` for each assistant, in the order of the lines.
fn init_specs(assistant: &str) -> Vec<Spec> {
    let json = |container, typed| Kind::Json { container, typed };
    match assistant {
        "claude" => vec![
            spec(".mcp.json", false, json("mcpServers", false)),
            spec(".claude/skills/sniff-rs/SKILL.md", false, Kind::Skill),
        ],
        "cursor" => vec![
            spec(".cursor/mcp.json", false, json("mcpServers", true)),
            spec(".cursor/rules/sniff-rs.mdc", false, Kind::Rule),
        ],
        "codex" => vec![spec("AGENTS.md", false, Kind::Markdown)],
        "gemini" => vec![
            spec(".gemini/settings.json", false, json("mcpServers", false)),
            spec("GEMINI.md", false, Kind::Markdown),
        ],
        "vscode" => vec![
            spec(".vscode/mcp.json", false, json("servers", true)),
            spec(".github/copilot-instructions.md", false, Kind::Markdown),
        ],
        _ => Vec::new(),
    }
}

fn windsurf_rel() -> &'static str {
    if cfg!(windows) {
        "AppData/Roaming/devin/mcp_config.json"
    } else {
        ".config/devin/mcp_config.json"
    }
}

/// The files of `install` for each assistant (the configuration folder of
/// each must exist).
fn install_specs(assistant: &str) -> Vec<Spec> {
    let json = |container, typed| Kind::Json { container, typed };
    match assistant {
        "claude" => vec![spec(".claude/skills/sniff-rs/SKILL.md", true, Kind::Skill)],
        "cursor" => vec![spec(".cursor/mcp.json", true, json("mcpServers", true))],
        "codex" => vec![spec(".codex/config.toml", true, Kind::Toml)],
        "gemini" => vec![spec(
            ".gemini/settings.json",
            true,
            json("mcpServers", false),
        )],
        "windsurf" => vec![spec(windsurf_rel(), true, json("mcpServers", false))],
        _ => Vec::new(),
    }
}

/// A scratch home, project and PATH.
struct Env {
    bin: String,
    root: PathBuf,
}

type Tree = BTreeMap<String, Option<Vec<u8>>>;

impl Env {
    fn new(bin: &str, root: PathBuf) -> Result<Env, String> {
        let _ = std::fs::remove_dir_all(&root);
        for d in ["home", "project", "bin"] {
            std::fs::create_dir_all(root.join(d)).map_err(|e| e.to_string())?;
        }
        Ok(Env {
            bin: bin.to_string(),
            root,
        })
    }

    fn home(&self) -> PathBuf {
        self.root.join("home")
    }

    fn project(&self) -> PathBuf {
        self.root.join("project")
    }

    fn path_of(&self, s: &Spec) -> PathBuf {
        let mut p = if s.home { self.home() } else { self.project() };
        for part in s.rel.split('/') {
            p.push(part);
        }
        p
    }

    fn agent(&self, args: &[&str]) -> Result<Output, String> {
        let mut c = Command::new(&self.bin);
        c.env_clear();
        for k in ["SYSTEMROOT", "SystemRoot", "WINDIR"] {
            if let Some(v) = std::env::var_os(k) {
                c.env(k, v);
            }
        }
        c.env("HOME", self.home())
            .env("USERPROFILE", self.home())
            .env("PATH", self.root.join("bin"))
            .current_dir(self.project())
            .arg("agent")
            .args(args);
        c.output().map_err(|e| format!("{}: {e}", self.bin))
    }

    /// Every file and folder under home and project, with the bytes of
    /// each file.
    fn tree(&self) -> Tree {
        fn walk(dir: &Path, base: &Path, out: &mut Tree) {
            let Ok(rd) = std::fs::read_dir(dir) else {
                return;
            };
            for e in rd.flatten() {
                let p = e.path();
                let rel = p
                    .strip_prefix(base)
                    .unwrap_or(&p)
                    .to_string_lossy()
                    .replace('\\', "/");
                if p.is_dir() {
                    out.insert(rel, None);
                    walk(&p, base, out);
                } else {
                    out.insert(rel, std::fs::read(&p).ok());
                }
            }
        }
        let mut out = Tree::new();
        walk(&self.home(), &self.root, &mut out);
        walk(&self.project(), &self.root, &mut out);
        out
    }
}

fn lines(o: &Output) -> Vec<String> {
    String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(str::to_string)
        .collect()
}

fn status(line: &str) -> &str {
    line.split_whitespace().next().unwrap_or("")
}

fn strip_bom(b: &[u8]) -> &[u8] {
    b.strip_prefix("\u{feff}".as_bytes()).unwrap_or(b)
}

/// The server entry that a JSON file must hold.
fn entry(typed: bool, broken: bool) -> Value {
    let args = if broken {
        serde_json::json!(["mcp", "--break"])
    } else {
        serde_json::json!(["mcp"])
    };
    if typed {
        serde_json::json!({"type": "stdio", "command": "sniff-rs", "args": args})
    } else {
        serde_json::json!({"command": "sniff-rs", "args": args})
    }
}

/// Deep equality that also compares the order of object keys.
fn same_ordered(a: &Value, b: &Value) -> bool {
    match (a, b) {
        (Value::Object(x), Value::Object(y)) => {
            x.len() == y.len()
                && x.iter()
                    .zip(y.iter())
                    .all(|((ka, va), (kb, vb))| ka == kb && same_ordered(va, vb))
        }
        (Value::Array(x), Value::Array(y)) => {
            x.len() == y.len() && x.iter().zip(y).all(|(p, q)| same_ordered(p, q))
        }
        (Value::Number(x), Value::Number(y)) => x.as_f64() == y.as_f64(),
        _ => a == b,
    }
}

/// A seed as serde_json reads it: an empty (blank) file is an empty object.
/// `None` when serde_json refuses it or it is not an object.
fn json_seed(seed: &[u8]) -> Option<serde_json::Map<String, Value>> {
    let body = strip_bom(seed);
    if std::str::from_utf8(body).ok()?.trim().is_empty() {
        return Some(serde_json::Map::new());
    }
    match serde_json::from_slice::<Value>(body).ok()? {
        Value::Object(m) => Some(m),
        _ => None,
    }
}

/// Whether the text is pretty JSON with 2 spaces for each level: the
/// indent of each line is twice the count of brackets open before it.
fn two_space_indent(text: &str) -> bool {
    let mut depth: i64 = 0;
    for line in text.lines() {
        let t = line.trim_start_matches(' ');
        let indent = (line.len() - t.len()) as i64;
        let closes = t.starts_with('}') || t.starts_with(']');
        let want = 2 * (depth - i64::from(closes));
        if indent != want || t.starts_with('\t') {
            return false;
        }
        let mut in_str = false;
        let mut esc = false;
        for c in t.chars() {
            if in_str {
                match (esc, c) {
                    (true, _) => esc = false,
                    (false, '\\') => esc = true,
                    (false, '"') => in_str = false,
                    _ => {}
                }
            } else {
                match c {
                    '"' => in_str = true,
                    '{' | '[' => depth += 1,
                    '}' | ']' => depth -= 1,
                    _ => {}
                }
            }
        }
    }
    depth == 0
}

fn check_json(
    t: &mut Tally,
    label: &str,
    text: &[u8],
    seed: Option<&[u8]>,
    container: &str,
    typed: bool,
    broken: bool,
) {
    let crlf = seed.is_some_and(|s| s.windows(2).any(|w| w == b"\r\n"));
    let Ok(v) = serde_json::from_slice::<Value>(strip_bom(text)) else {
        t.check(false, || format!("{label}: the written file is not JSON"));
        return;
    };
    let want = entry(typed, broken);
    let got = &v[container]["sniff-rs"];
    t.check(same_ordered(got, &want), || {
        format!("{label}: {container}.sniff-rs is {got}, expected {want}")
    });
    let body = String::from_utf8_lossy(strip_bom(text)).replace("\r\n", "\n");
    t.check(two_space_indent(&body) && body.ends_with("}\n"), || {
        format!("{label}: not 2-space pretty JSON with a final newline")
    });
    let text_crlf = text.windows(2).any(|w| w == b"\r\n");
    t.check(text_crlf == crlf, || {
        format!("{label}: the line ends changed (CRLF before: {crlf})")
    });
    t.check(
        seed.is_some_and(|s| s.starts_with("\u{feff}".as_bytes()))
            == text.starts_with("\u{feff}".as_bytes()),
        || format!("{label}: the byte order mark changed"),
    );
    // Every other key stays, with its value, in its order.
    let Some(seed) = seed.and_then(json_seed) else {
        return;
    };
    let Some(obj) = v.as_object() else {
        t.check(false, || format!("{label}: the top level is no object"));
        return;
    };
    let mut want_keys: Vec<&String> = seed.keys().collect();
    let container_key = container.to_string();
    if !seed.contains_key(container) {
        want_keys.push(&container_key);
    }
    let keys: Vec<&String> = obj.keys().collect();
    t.check(keys == want_keys, || {
        format!("{label}: the keys are {keys:?}, expected {want_keys:?}")
    });
    for (k, sv) in &seed {
        if k == container {
            let mut want = sv.as_object().cloned().unwrap_or_default();
            want.insert("sniff-rs".to_string(), entry(typed, broken));
            t.check(same_ordered(&v[k], &Value::Object(want)), || {
                format!("{label}: {k} lost a server or its order")
            });
        } else {
            t.check(same_ordered(&v[k], sv), || {
                format!("{label}: the value of {k} changed")
            });
        }
    }
}

/// The text of the marked block that `sniff-rs agent print` shows.
fn block_text(env: &Env) -> Result<String, String> {
    let o = env.agent(&["print", "--assistant", "codex"])?;
    Ok(String::from_utf8_lossy(&o.stdout).into_owned())
}

/// The text a block file must hold after an install: the seed, a line end
/// when it lacks one, a blank line, then the block (with CRLF when the seed
/// has one).
fn appended(seed: Option<&[u8]>, block: &str) -> Vec<u8> {
    let seed = seed.unwrap_or_default();
    let crlf = seed.windows(2).any(|w| w == b"\r\n");
    let eol: &[u8] = if crlf { b"\r\n" } else { b"\n" };
    let mut out = seed.to_vec();
    if !seed.is_empty() {
        if !seed.ends_with(b"\n") {
            out.extend_from_slice(eol);
        }
        out.extend_from_slice(eol);
    }
    if crlf {
        out.extend_from_slice(block.replace('\n', "\r\n").as_bytes());
    } else {
        out.extend_from_slice(block.as_bytes());
    }
    out
}

/// The bytes a block file must hold after the uninstall: the seed, with a
/// line end added when it had none; no file when there was no seed or it
/// was empty.
fn after_block_uninstall(seed: Option<&[u8]>) -> Option<Vec<u8>> {
    let seed = seed?;
    if seed.is_empty() {
        return None;
    }
    let mut out = seed.to_vec();
    if !seed.ends_with(b"\n") {
        let crlf = seed.windows(2).any(|w| w == b"\r\n");
        out.extend_from_slice(if crlf { b"\r\n" } else { b"\n" });
    }
    Some(out)
}

/// The block markers that CommonMark reads as HTML blocks (outside code):
/// (begins, ends).
fn cmark_markers(text: &str) -> (usize, usize) {
    use pulldown_cmark::{Event, Parser};
    let mut begins = 0;
    let mut ends = 0;
    for ev in Parser::new(text) {
        if let Event::Html(h) = ev {
            for l in h.lines() {
                match l.trim() {
                    MD_BEGIN => begins += 1,
                    MD_END => ends += 1,
                    _ => {}
                }
            }
        }
    }
    (begins, ends)
}

fn check_markdown(t: &mut Tally, label: &str, text: &[u8], seed: Option<&[u8]>, block: &str) {
    let want = appended(seed, block);
    t.check(text == want.as_slice(), || {
        format!("{label}: the file is not the old text, a blank line and the block")
    });
    let s = String::from_utf8_lossy(text);
    t.check(cmark_markers(&s) == (1, 1), || {
        format!(
            "{label}: CommonMark reads {:?} block markers as HTML, not one of each",
            cmark_markers(&s)
        )
    });
}

/// The `[mcp_servers.sniff-rs]` lines, between the markers.
fn toml_block(broken: bool) -> String {
    format!(
        "# sniff-rs:begin\n[mcp_servers.sniff-rs]\ncommand = \"sniff-rs\"\nargs = [{}]\n# sniff-rs:end\n",
        if broken {
            "\"mcp\", \"--break\""
        } else {
            "\"mcp\""
        }
    )
}

fn check_toml(t: &mut Tally, label: &str, text: &[u8], seed: Option<&[u8]>, broken: bool) {
    let Ok(after) = std::str::from_utf8(text)
        .map_err(|e| e.to_string())
        .and_then(|s| s.parse::<toml::Table>().map_err(|e| e.to_string()))
    else {
        t.check(false, || format!("{label}: the written file is not TOML"));
        return;
    };
    let server = after
        .get("mcp_servers")
        .and_then(|m| m.get("sniff-rs"))
        .cloned();
    let mut want_server = toml::Table::new();
    want_server.insert("command".into(), "sniff-rs".into());
    let mut args = vec![toml::Value::from("mcp")];
    if broken {
        args.push("--break".into());
    }
    want_server.insert("args".into(), toml::Value::Array(args));
    t.check(
        server == Some(toml::Value::Table(want_server.clone())),
        || format!("{label}: mcp_servers.sniff-rs is {server:?}"),
    );
    let before: toml::Table = match seed {
        None => toml::Table::new(),
        Some(s) => match std::str::from_utf8(s).ok().and_then(|s| s.parse().ok()) {
            Some(tb) => tb,
            None => return,
        },
    };
    let mut want = before.clone();
    match want.get_mut("mcp_servers") {
        Some(toml::Value::Table(m)) => {
            m.insert("sniff-rs".into(), toml::Value::Table(want_server));
        }
        _ => {
            let mut m = toml::Table::new();
            m.insert("sniff-rs".into(), toml::Value::Table(want_server));
            want.insert("mcp_servers".into(), toml::Value::Table(m));
        }
    }
    t.check(after == want, || {
        format!("{label}: the rest of the TOML document changed")
    });
    let block = toml_block(broken);
    t.check(text == appended(seed, &block).as_slice(), || {
        format!("{label}: the file is not the old text, a blank line and the block")
    });
}

/// The YAML front matter of a file: `---`, the YAML, `---`.
fn front_matter(text: &str) -> Option<serde_yaml_ng::Mapping> {
    let rest = text.strip_prefix("---\n")?;
    let end = rest.find("\n---\n")?;
    match serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&rest[..end]).ok()? {
        serde_yaml_ng::Value::Mapping(m) => Some(m),
        _ => None,
    }
}

fn check_front_matter(t: &mut Tally, label: &str, text: &[u8], kind: Kind) {
    let s = String::from_utf8_lossy(text);
    let Some(m) = front_matter(&s) else {
        t.check(false, || format!("{label}: no YAML front matter"));
        return;
    };
    let keys: Vec<String> = m
        .keys()
        .map(|k| k.as_str().unwrap_or("?").to_string())
        .collect();
    let desc = m.get("description").and_then(|d| d.as_str()).unwrap_or("");
    t.check(
        !desc.is_empty() && desc.len() <= 1024 && !desc.contains(['<', '>']),
        || format!("{label}: the description is {desc:?}"),
    );
    match kind {
        Kind::Skill => {
            t.check(keys == ["name", "description"], || {
                format!("{label}: front matter keys {keys:?}")
            });
            let name = m.get("name").and_then(|n| n.as_str()).unwrap_or("");
            t.check(name == "sniff-rs", || format!("{label}: name {name:?}"));
        }
        _ => {
            t.check(keys == ["description", "alwaysApply"], || {
                format!("{label}: front matter keys {keys:?}")
            });
            let always = m.get("alwaysApply").and_then(|a| a.as_bool());
            t.check(always == Some(false), || {
                format!("{label}: alwaysApply is {always:?}")
            });
        }
    }
    let body = s.split_once("\n---\n").map_or("", |(_, b)| b);
    t.check(body.lines().count() < 62, || {
        format!(
            "{label}: the instruction text has {} lines",
            body.lines().count()
        )
    });
}

/// One full cycle: seed the files, run the command, check each file, run it
/// again (nothing changes), a dry-run uninstall (nothing changes, the same
/// lines), the uninstall (the seeds come back).
struct Case<'a> {
    label: String,
    /// The command after `agent`, such as `["init"]`.
    args: Vec<&'a str>,
    specs: Vec<Spec>,
    /// Seed bytes for some of the specs, by `rel` and home flag.
    seeds: Vec<(Spec, Vec<u8>)>,
    /// Folders to make before the run (configuration folders).
    dirs: Vec<String>,
    /// The other files to seed (not checked, but restored).
    extra: Vec<(String, Vec<u8>)>,
}

fn run_case(
    env: &Env,
    t: &mut Tally,
    case: &Case,
    block: &str,
    broken: bool,
) -> Result<(), String> {
    for d in &case.dirs {
        std::fs::create_dir_all(env.root.join(d)).map_err(|e| e.to_string())?;
    }
    for (s, b) in &case.seeds {
        crate::common::write(&env.path_of(s), b)?;
    }
    for (rel, b) in &case.extra {
        crate::common::write(&env.root.join(rel), b)?;
    }
    let before = env.tree();
    let label = &case.label;
    let seed_of = |s: &Spec| {
        case.seeds
            .iter()
            .find(|(x, _)| x.rel == s.rel && x.home == s.home)
            .map(|(_, b)| b.as_slice())
    };
    let first = env.agent(&case.args)?;
    t.check(first.status.success(), || {
        format!(
            "{label}: {:?} failed: {}{}",
            case.args,
            String::from_utf8_lossy(&first.stdout),
            String::from_utf8_lossy(&first.stderr)
        )
    });
    let first_lines = lines(&first);
    for s in &case.specs {
        let path = env.path_of(s);
        let flabel = format!("{label}: {}", s.rel);
        let seed = seed_of(s);
        let Ok(text) = std::fs::read(&path) else {
            t.check(false, || format!("{flabel}: not written"));
            continue;
        };
        // The line of the file says created or updated.
        let shown = if s.home {
            format!("~/{}", s.rel)
        } else {
            s.rel.clone()
        };
        let want_status = if seed.is_some() { "updated" } else { "created" };
        let line = first_lines
            .iter()
            .find(|l| l.split_whitespace().nth(1) == Some(shown.as_str()));
        t.check(line.is_some_and(|l| status(l) == want_status), || {
            format!("{flabel}: the line is {line:?}, expected {want_status}")
        });
        if let (Kind::Json { .. }, Some(_)) = (s.kind, seed) {
            let backup = format!("created   {shown}.sniff-rs-backup");
            t.check(first_lines.contains(&backup), || {
                format!("{flabel}: no backup line")
            });
        }
        // Our own file that held other text: copied once before the
        // replacement, and an older copy stays as it was.
        if let (Kind::Skill | Kind::Rule, Some(seed)) = (s.kind, seed) {
            let backup = backup_of(&path);
            let older = before.get(&key_of(env, &backup)).cloned().flatten();
            let name = backup_name(&backup);
            let want_note = if older.is_some() {
                format!("(an older copy stays in {name}; the replaced text has no copy)")
            } else {
                format!("(old copy in {name})")
            };
            t.check(line.is_some_and(|l| l.ends_with(&want_note)), || {
                format!("{flabel}: the line is {line:?}, expected the note {want_note}")
            });
            let want_backup = older.unwrap_or_else(|| seed.to_vec());
            t.check(std::fs::read(&backup).ok() == Some(want_backup), || {
                format!("{flabel}: the backup does not hold the old text")
            });
        }
        match s.kind {
            Kind::Json { container, typed } => {
                check_json(t, &flabel, &text, seed, container, typed, broken)
            }
            Kind::Markdown => check_markdown(t, &flabel, &text, seed, block),
            Kind::Toml => check_toml(t, &flabel, &text, seed, broken),
            Kind::Skill | Kind::Rule => check_front_matter(t, &flabel, &text, s.kind),
        }
    }
    // Again: nothing changes.
    let installed = env.tree();
    let second = env.agent(&case.args)?;
    for l in lines(&second) {
        t.check(matches!(status(&l), "unchanged" | "skipped"), || {
            format!("{label}: a second run says {l:?}")
        });
    }
    t.check(env.tree() == installed, || {
        format!("{label}: a second run changed a file")
    });
    // The dry run of the uninstall changes nothing and says what the real
    // one does.
    let mut un: Vec<&str> = case.args.clone();
    un.push("--uninstall");
    let mut dry = un.clone();
    dry.push("--dry-run");
    let d = env.agent(&dry)?;
    t.check(env.tree() == installed, || {
        format!("{label}: --dry-run changed a file")
    });
    let u = env.agent(&un)?;
    t.check(u.status.success(), || {
        format!(
            "{label}: the uninstall failed: {}",
            String::from_utf8_lossy(&u.stderr)
        )
    });
    t.check(lines(&d) == lines(&u), || {
        format!(
            "{label}: the dry run said {:?}, the uninstall {:?}",
            lines(&d),
            lines(&u)
        )
    });
    // The seeds come back byte for byte (a block file gets a final line
    // end when it had none). Our own file goes, and its backup stays,
    // which the line says.
    let u_lines = lines(&u);
    let mut want = before.clone();
    for s in &case.specs {
        let key = key_of(env, &env.path_of(s));
        if matches!(s.kind, Kind::Skill | Kind::Rule) {
            let backup = backup_of(&env.path_of(s));
            let bkey = key_of(env, &backup);
            let shown = if s.home {
                format!("~/{}", s.rel)
            } else {
                s.rel.clone()
            };
            if let Some(Some(b)) = installed.get(&bkey) {
                let want_line = format!(
                    "removed   {shown} (old copy kept in {})",
                    backup_name(&backup)
                );
                t.check(u_lines.contains(&want_line), || {
                    format!("{label}: no line {want_line:?} in {u_lines:?}")
                });
                want.insert(bkey, Some(b.clone()));
            }
            want.remove(&key);
            continue;
        }
        if !matches!(s.kind, Kind::Markdown | Kind::Toml) {
            continue;
        }
        match after_block_uninstall(seed_of(s)) {
            Some(b) => {
                want.insert(key, Some(b));
            }
            None => {
                want.remove(&key);
            }
        }
    }
    let after = env.tree();
    if after != want {
        let diff: Vec<&String> = after
            .keys()
            .chain(want.keys())
            .filter(|k| after.get(*k) != want.get(*k))
            .collect();
        t.check(false, || {
            format!("{label}: after the uninstall these differ from the seeds: {diff:?}")
        });
    } else {
        t.check(true, String::new);
    }
    let again = env.agent(&un)?;
    for l in lines(&again) {
        t.check(matches!(status(&l), "unchanged" | "skipped"), || {
            format!("{label}: a second uninstall says {l:?}")
        });
    }
    Ok(())
}

/// A path as a key of `Env::tree`.
fn key_of(env: &Env, p: &Path) -> String {
    p.strip_prefix(&env.root)
        .unwrap_or(p)
        .to_string_lossy()
        .replace('\\', "/")
}

/// `<file>.sniff-rs-backup` next to `path`.
fn backup_of(path: &Path) -> PathBuf {
    let mut name = path.file_name().unwrap_or_default().to_os_string();
    name.push(".sniff-rs-backup");
    path.with_file_name(name)
}

fn backup_name(backup: &Path) -> String {
    backup
        .file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// A file that sniff-rs must refuse: it exits 1, says skipped for the
/// file, and leaves it byte for byte, with no backup.
fn run_refusal(
    env: &Env,
    t: &mut Tally,
    label: &str,
    args: &[&str],
    s: &Spec,
    bytes: &[u8],
    dirs: &[&str],
) -> Result<(), String> {
    for d in dirs {
        std::fs::create_dir_all(env.root.join(d)).map_err(|e| e.to_string())?;
    }
    let path = env.path_of(s);
    crate::common::write(&path, bytes)?;
    let o = env.agent(args)?;
    t.check(o.status.code() == Some(1), || {
        format!("{label}: exit status {:?}, expected 1", o.status.code())
    });
    let shown = if s.home {
        format!("~/{}", s.rel)
    } else {
        s.rel.clone()
    };
    let ls = lines(&o);
    t.check(
        ls.iter()
            .any(|l| status(l) == "skipped" && l.split_whitespace().nth(1) == Some(shown.as_str())),
        || format!("{label}: no skipped line for {shown}: {ls:?}"),
    );
    t.check(std::fs::read(&path).ok().as_deref() == Some(bytes), || {
        format!("{label}: the refused file changed")
    });
    let mut backup = path.as_os_str().to_owned();
    backup.push(".sniff-rs-backup");
    t.check(!Path::new(&backup).exists(), || {
        format!("{label}: a backup was written for a refused file")
    });
    Ok(())
}

// --- Generated seeds --------------------------------------------------------

const KEY_PIECES: &[&str] = &[
    "a",
    "theme",
    "model",
    "zeta",
    "é",
    "x y",
    "q\"t",
    "back\\slash",
    "1",
    "-",
    "_",
    "日本",
];
const STR_PIECES: &[&str] = &[
    "plain",
    "with \"quotes\"",
    "back\\slash",
    "line\nbreak",
    "tab\t",
    "é",
    "😀",
    "",
    "<!-- sniff-rs:begin -->",
    "# sniff-rs:end",
    "\u{7f}",
];

fn gen_json(rng: &mut Rng, depth: usize) -> Value {
    let kinds = if depth >= 4 { 5 } else { 7 };
    match rng.below(kinds) {
        0 => Value::Null,
        1 => Value::Bool(rng.chance(2)),
        2 => {
            let n: i64 = *rng.pick(&[0, 1, -1, 42, i64::MAX, i64::MIN, 1 << 53]);
            Value::from(n)
        }
        3 => {
            let f: f64 = *rng.pick(&[0.5, 1.5, -2.25, 1e-7, 1.5e300, 123.456, 1e21, 0.1]);
            Value::from(f)
        }
        4 => Value::String(
            (0..rng.below(3) + 1)
                .map(|_| *rng.pick(STR_PIECES))
                .collect(),
        ),
        5 => Value::Array(
            (0..rng.below(4))
                .map(|_| gen_json(rng, depth + 1))
                .collect(),
        ),
        _ => {
            let mut m = serde_json::Map::new();
            for _ in 0..rng.below(4) {
                let k: String = (0..rng.below(2) + 1)
                    .map(|_| *rng.pick(KEY_PIECES))
                    .collect();
                m.insert(k, gen_json(rng, depth + 1));
            }
            Value::Object(m)
        }
    }
}

/// A random settings file: other keys, and sometimes the container with
/// other servers. Returns the bytes and whether a plain JSON reader must
/// accept them.
fn gen_json_seed(rng: &mut Rng, container: &str) -> Vec<u8> {
    let mut m = serde_json::Map::new();
    let n = rng.below(5);
    let at = rng.below(n + 1);
    for i in 0..=n {
        if i == at && rng.chance(2) {
            let mut servers = serde_json::Map::new();
            for j in 0..rng.below(3) {
                servers.insert(
                    format!("server{j}"),
                    serde_json::json!({"command": format!("cmd{j}"), "args": ["--x"]}),
                );
            }
            m.insert(container.to_string(), Value::Object(servers));
        } else if i < n {
            let k: String = (0..rng.below(2) + 1)
                .map(|_| *rng.pick(KEY_PIECES))
                .collect();
            if k != container {
                m.insert(k, gen_json(rng, 1));
            }
        }
    }
    let v = Value::Object(m);
    let mut text = match rng.below(4) {
        0 => serde_json::to_string(&v).unwrap(),
        1 => serde_json::to_string_pretty(&v).unwrap(),
        n => {
            let indent: &[u8] = if n == 2 { b"    " } else { b"\t" };
            let mut out = Vec::new();
            let fmt = serde_json::ser::PrettyFormatter::with_indent(indent);
            let mut ser = serde_json::Serializer::with_formatter(&mut out, fmt);
            serde::Serialize::serialize(&v, &mut ser).unwrap();
            String::from_utf8(out).unwrap()
        }
    };
    if rng.chance(2) {
        text.push('\n');
    }
    if rng.chance(6) {
        text = text.replace('\n', "\r\n");
    }
    if rng.chance(10) {
        text.insert(0, '\u{feff}');
    }
    match rng.below(12) {
        // JSONC: a comment, or a trailing comma.
        0 => text = text.replacen('{', "{ // mine\n", 1),
        1 => {
            if let Some(i) = text.rfind('}') {
                text.insert(i, ',');
            }
        }
        _ => {}
    }
    text.into_bytes()
}

fn gen_toml_value(rng: &mut Rng, depth: usize) -> toml::Value {
    match rng.below(if depth >= 3 { 5 } else { 7 }) {
        0 => toml::Value::String(
            (0..rng.below(3) + 1)
                .map(|_| *rng.pick(STR_PIECES))
                .collect(),
        ),
        1 => toml::Value::Integer(*rng.pick(&[0, -1, 42, i64::MAX, i64::MIN])),
        2 => toml::Value::Float(*rng.pick(&[0.5, -2.25, 1e-7, 1.5e300])),
        3 => toml::Value::Boolean(rng.chance(2)),
        4 => toml::Value::Datetime("1979-05-27T07:32:00Z".parse().unwrap()),
        5 => toml::Value::Array(
            (0..rng.below(3))
                .map(|_| gen_toml_value(rng, depth + 1))
                .collect(),
        ),
        _ => {
            let mut t = toml::Table::new();
            for _ in 0..rng.below(3) {
                let k: String = (0..rng.below(2) + 1)
                    .map(|_| *rng.pick(KEY_PIECES))
                    .collect();
                t.insert(k, gen_toml_value(rng, depth + 1));
            }
            toml::Value::Table(t)
        }
    }
}

/// A random Codex config, and whether sniff-rs must accept it.
fn gen_toml_seed(rng: &mut Rng) -> Option<(Vec<u8>, bool)> {
    let mut t = toml::Table::new();
    for _ in 0..rng.below(5) {
        let k: String = (0..rng.below(2) + 1)
            .map(|_| *rng.pick(KEY_PIECES))
            .collect();
        t.insert(k, gen_toml_value(rng, 0));
    }
    let mut accept = true;
    if rng.chance(3) {
        let mut servers = toml::Table::new();
        for j in 0..rng.below(3) + 1 {
            let mut s = toml::Table::new();
            s.insert("command".into(), format!("cmd{j}").into());
            s.insert("args".into(), toml::Value::Array(vec!["--x".into()]));
            servers.insert(format!("server{j}"), toml::Value::Table(s));
        }
        if rng.chance(8) {
            // A foreign sniff-rs table: refused.
            let mut s = toml::Table::new();
            s.insert("command".into(), "/old/sniff".into());
            servers.insert("sniff-rs".into(), toml::Value::Table(s));
            accept = false;
        }
        t.insert("mcp_servers".into(), toml::Value::Table(servers));
    }
    let mut text = if rng.chance(2) {
        toml::to_string(&t).ok()?
    } else {
        toml::to_string_pretty(&t).ok()?
    };
    if rng.chance(8) && !t.contains_key("mcp_servers") {
        // mcp_servers as an inline table at the top: refused.
        text = format!("mcp_servers = {{ other = {{ command = \"x\" }} }}\n{text}");
        accept = false;
    }
    // Comment lines between the lines (some fall inside a multi-line
    // string or array; the seed is read again below).
    let mut out = String::new();
    for line in text.split_inclusive('\n') {
        if rng.chance(6) {
            out.push_str(rng.pick(&["# a note\n", "#\n", "   # indented\n", "# sniff-rs:other\n"]));
        }
        out.push_str(line);
    }
    if rng.chance(8) {
        out = out.replace('\n', "\r\n");
    }
    if rng.chance(8) {
        while out.ends_with('\n') || out.ends_with('\r') {
            out.pop();
        }
    }
    // Only a seed that the toml crate reads is a test of sniff-rs.
    out.parse::<toml::Table>().ok()?;
    Some((out.into_bytes(), accept))
}

/// A random Markdown file. Marker text appears only inside fences.
fn gen_markdown_seed(rng: &mut Rng) -> Vec<u8> {
    let mut out = String::new();
    for _ in 0..rng.below(12) + 1 {
        match rng.below(10) {
            0 => out.push_str("# Title\n"),
            1 => out.push_str("## Part\n\n"),
            2 => out.push_str("Text with `code` and *words*.\n"),
            3 => out.push_str("- item\n- item two\n"),
            4 => out.push('\n'),
            5 => out.push_str("<!-- a comment -->\n"),
            6 => out.push_str("    indented code\n"),
            7 => out.push_str("> quote\n"),
            _ => {
                let ch = if rng.chance(3) { '~' } else { '`' };
                let n = 3 + rng.below(3);
                let fence: String = std::iter::repeat_n(ch, n).collect();
                let info = rng.pick(&["", "md", "text", "rust"]);
                out.push_str(&format!("{fence}{info}\n"));
                for _ in 0..rng.below(4) {
                    out.push_str(rng.pick(&[
                        "code\n",
                        "<!-- sniff-rs:begin -->\n",
                        "<!-- sniff-rs:end -->\n",
                        "```\n",
                        "\n",
                    ]));
                }
                if !rng.chance(12) {
                    let close: String = std::iter::repeat_n(ch, n + rng.below(2)).collect();
                    out.push_str(&format!("{close}\n"));
                }
            }
        }
    }
    if rng.chance(8) {
        out = out.replace('\n', "\r\n");
    }
    if rng.chance(8) {
        while out.ends_with('\n') || out.ends_with('\r') {
            out.pop();
        }
    }
    out.into_bytes()
}

/// Whether sniff-rs must accept a Markdown seed: CommonMark reads no marker
/// in it as HTML, and reads the markers of an appended block as HTML.
/// `None` when the seed itself has markers (no simple expectation).
fn markdown_must_accept(seed: &[u8], block: &str) -> Option<bool> {
    let Ok(s) = std::str::from_utf8(seed) else {
        return Some(false);
    };
    if cmark_markers(s) != (0, 0) {
        return None;
    }
    let all = appended(Some(seed), block);
    Some(cmark_markers(&String::from_utf8_lossy(&all)) == (1, 1))
}

// --- The parts of the check -------------------------------------------------

/// The fixed scenario: every assistant, seeds with other servers and keys
/// in several formats.
fn fixed_scenario(env: &Env, t: &mut Tally, block: &str, broken: bool) -> Result<(), String> {
    let mut specs: Vec<Spec> = ["claude", "cursor", "codex", "gemini", "vscode"]
        .iter()
        .flat_map(|a| init_specs(a))
        .collect();
    let seeds = vec![
        (
            specs[0].clone(),
            b"{\n    \"mcpServers\": {\n        \"db\": {\"command\": \"pg\", \"args\": [\"--ro\"]}\n    },\n    \"zeta\": 1.50\n}\n".to_vec(),
        ),
        (
            specs[2].clone(),
            b"{\"mcpServers\":{\"a\":{\"type\":\"stdio\",\"command\":\"a\"},\"b\":{\"url\":\"https://x\"}},\"other\":[1,2,{\"z\":null}]}".to_vec(),
        ),
        (specs[4].clone(), b"# Agents\n\nUse cargo.\n\n```md\n<!-- sniff-rs:begin -->\n```\n".to_vec()),
        (specs[5].clone(), b"\xef\xbb\xbf{\r\n\t\"theme\": \"Dark\",\r\n\t\"mcpServers\": {}\r\n}\r\n".to_vec()),
        (specs[6].clone(), b"# Gemini\r\n\r\nText\r\n".to_vec()),
        (specs[7].clone(), b"{\n  \"inputs\": [],\n  \"servers\": {\n    \"x\": {\n      \"type\": \"stdio\",\n      \"command\": \"x\"\n    }\n  }\n}\n".to_vec()),
        // Our own files with other text: an edited skill, and a rule with
        // an older backup next to it.
        (specs[1].clone(), b"---\nname: sniff-rs\n---\nmy own words\n".to_vec()),
        (specs[3].clone(), b"---\ndescription: old\n---\nold rule\n".to_vec()),
    ];
    let case = Case {
        label: "init, every assistant".to_string(),
        args: vec!["init"],
        specs: specs.clone(),
        seeds,
        dirs: vec![],
        extra: vec![(
            "project/.cursor/rules/sniff-rs.mdc.sniff-rs-backup".into(),
            b"an older rule\n".to_vec(),
        )],
    };
    run_case(env, t, &case, block, broken)?;
    specs = ["claude", "cursor", "codex", "gemini", "windsurf"]
        .iter()
        .flat_map(|a| install_specs(a))
        .collect();
    let windsurf_dir = windsurf_rel().rsplit_once('/').unwrap().0;
    let seeds = vec![
        (specs[1].clone(), b"{\"mcpServers\": {\"git\": {\"command\": \"git-mcp\"}}, \"z\": true}\n".to_vec()),
        (
            specs[2].clone(),
            b"model = \"o3\"  # mine\n\n[mcp_servers.docs]\ncommand = \"docs\"\nargs = [\n  \"a\", # one\n]\n\n[profiles.x]\nmodel = \"\"\"\n# sniff-rs:begin\n\"\"\"\n".to_vec(),
        ),
        (specs[3].clone(), b"{\"general\": {\"vimMode\": true}}".to_vec()),
        // The skill of an older version.
        (specs[0].clone(), b"---\nname: sniff-rs\ndescription: old\n---\nolder text\n".to_vec()),
    ];
    let case = Case {
        label: "install, every assistant".to_string(),
        args: vec!["install"],
        specs,
        seeds,
        dirs: vec![
            "home/.claude".into(),
            "home/.cursor".into(),
            "home/.codex".into(),
            "home/.gemini".into(),
            format!("home/{windsurf_dir}"),
        ],
        extra: vec![
            (
                "home/.claude/skills/other/SKILL.md".into(),
                b"---\nname: other\n---\n".to_vec(),
            ),
            (
                "home/.claude.json".into(),
                b"{\"mcpServers\":{}}\n".to_vec(),
            ),
        ],
    };
    run_case(env, t, &case, block, broken)?;
    Ok(())
}

fn refusals(env: &Env, t: &mut Tally) -> Result<(), String> {
    let vscode = spec(
        ".vscode/mcp.json",
        false,
        Kind::Json {
            container: "servers",
            typed: true,
        },
    );
    run_refusal(
        env,
        t,
        "JSONC (a comment)",
        &["init", "--assistant", "vscode"],
        &vscode,
        b"{\n  // my servers\n  \"servers\": {}\n}\n",
        &[],
    )?;
    run_refusal(
        env,
        t,
        "JSONC (a trailing comma)",
        &["init", "--assistant", "vscode"],
        &vscode,
        b"{\"servers\": {\"a\": {\"command\": \"a\"},},}",
        &[],
    )?;
    let gemini = spec(
        ".gemini/settings.json",
        true,
        Kind::Json {
            container: "mcpServers",
            typed: false,
        },
    );
    run_refusal(
        env,
        t,
        "mcpServers is a list",
        &["install", "--assistant", "gemini"],
        &gemini,
        b"{\"mcpServers\": []}\n",
        &["home/.gemini"],
    )?;
    let codex = spec(".codex/config.toml", true, Kind::Toml);
    for (label, text) in [
        (
            "a foreign [mcp_servers.sniff-rs]",
            &b"[mcp_servers.sniff-rs]\ncommand = \"/old/sniff\"\n"[..],
        ),
        (
            "a quoted foreign table",
            b"[mcp_servers.\"sniff-rs\".env]\nA = \"1\"\n",
        ),
        (
            "a dotted foreign key",
            b"[mcp_servers]\nsniff-rs.command = \"x\"\n",
        ),
        (
            "an inline mcp_servers",
            b"mcp_servers = { a = { command = \"x\" } }\n",
        ),
        ("an unclosed multi-line string", b"x = \"\"\"\nopen\n"),
        (
            "two begin markers",
            b"# sniff-rs:begin\n# sniff-rs:begin\n# sniff-rs:end\n",
        ),
    ] {
        run_refusal(
            env,
            t,
            label,
            &["install", "--assistant", "codex"],
            &codex,
            text,
            &[],
        )?;
    }
    let agents = spec("AGENTS.md", false, Kind::Markdown);
    for (label, text) in [
        (
            "an end marker before the begin marker",
            &b"<!-- sniff-rs:end -->\n<!-- sniff-rs:begin -->\n"[..],
        ),
        ("an open code fence", b"# A\n\n```\ncode\n"),
        ("Latin-1 text", b"caf\xe9\n"),
    ] {
        run_refusal(
            env,
            t,
            label,
            &["init", "--assistant", "codex"],
            &agents,
            text,
            &[],
        )?;
    }
    Ok(())
}

/// The stand-in `claude`: it records its arguments next to the home folder
/// and writes the `.claude.json` that the real one would.
#[cfg(unix)]
fn claude_stub(env: &Env, t: &mut Tally) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt as _;
    let script = r#"#!/bin/sh
printf '%s ' "$@" >> "$HOME/../claude-calls.txt"
printf '\n' >> "$HOME/../claude-calls.txt"
if [ "$2" = add ]; then
  printf '{"mcpServers":{"sniff-rs":{"type":"stdio","command":"sniff-rs","args":["mcp"],"env":{}}}}\n' > "$HOME/.claude.json"
elif [ "$2" = remove ]; then
  printf '{"mcpServers":{}}\n' > "$HOME/.claude.json"
fi
"#;
    let stub = env.root.join("bin/claude");
    std::fs::write(&stub, script).map_err(|e| e.to_string())?;
    std::fs::set_permissions(&stub, std::fs::Permissions::from_mode(0o755))
        .map_err(|e| e.to_string())?;
    std::fs::create_dir_all(env.home().join(".claude")).map_err(|e| e.to_string())?;
    let calls = env.root.join("claude-calls.txt");
    let read = || std::fs::read_to_string(&calls).unwrap_or_default();
    env.agent(&["install", "--assistant", "claude", "--dry-run"])?;
    t.check(read().is_empty(), || {
        "claude: a dry run started claude".into()
    });
    env.agent(&["install", "--assistant", "claude"])?;
    t.check(
        read() == "mcp add --scope user sniff-rs -- sniff-rs mcp \n",
        || format!("claude: the calls are {:?}", read()),
    );
    let again = env.agent(&["install", "--assistant", "claude"])?;
    t.check(
        lines(&again).iter().all(|l| status(l) == "unchanged"),
        || format!("claude: a second install says {:?}", lines(&again)),
    );
    t.check(read().lines().count() == 1, || {
        "claude: started twice".into()
    });
    env.agent(&["install", "--assistant", "claude", "--uninstall"])?;
    t.check(
        read().lines().nth(1) == Some("mcp remove sniff-rs --scope user "),
        || format!("claude: the calls are {:?}", read()),
    );
    std::fs::remove_file(&stub).map_err(|e| e.to_string())?;
    Ok(())
}

#[cfg(not(unix))]
fn claude_stub(_env: &Env, _t: &mut Tally) -> Result<(), String> {
    println!("claude: the stand-in is a shell script, so this part runs on Unix only");
    Ok(())
}

/// A program on the real PATH, without running it.
fn on_path(name: &str) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|d| d.join(name))
        .find(|p| p.is_file())
}

/// `codex mcp list` and `gemini mcp list` against the scratch home, when
/// they are installed. They are never installed by this check.
fn assistant_lists(env: &Env, t: &mut Tally) -> Result<(), String> {
    for (name, assistant, var) in [("codex", "codex", "CODEX_HOME"), ("gemini", "gemini", "")] {
        let Some(program) = on_path(name) else {
            println!("{name}: not installed, so `{name} mcp list` did not run");
            continue;
        };
        let dir = if name == "codex" { ".codex" } else { ".gemini" };
        std::fs::create_dir_all(env.home().join(dir)).map_err(|e| e.to_string())?;
        env.agent(&["install", "--assistant", assistant])?;
        let mut c = Command::new(&program);
        c.env_clear()
            .env("HOME", env.home())
            .env("USERPROFILE", env.home())
            .env("PATH", program.parent().unwrap_or(Path::new(".")))
            .current_dir(env.project())
            .args(["mcp", "list"]);
        if !var.is_empty() {
            c.env(var, env.home().join(dir));
        }
        let o = c.output().map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&o.stdout);
        t.check(text.contains("sniff-rs"), || {
            format!("{name} mcp list does not list sniff-rs: {text}")
        });
        env.agent(&["install", "--assistant", assistant, "--uninstall"])?;
    }
    Ok(())
}

/// Accepted and refused seeds of each kind.
type Counts = BTreeMap<&'static str, (usize, usize)>;

/// One seed: a full cycle when sniff-rs must accept it, else a refusal.
/// The caller gives a label, the command, the files it writes, the seeded
/// file and the expectation.
struct Seeded<'a> {
    kind: &'static str,
    label: String,
    args: Vec<&'a str>,
    specs: Vec<Spec>,
    seeded: Spec,
    bytes: Vec<u8>,
    must: bool,
}

fn run_seeded(
    env: &Env,
    t: &mut Tally,
    counts: &mut Counts,
    s: Seeded,
    (block, broken): (&str, bool),
) -> Result<(), String> {
    let c = counts.entry(s.kind).or_default();
    if s.must {
        c.0 += 1;
        let case = Case {
            label: s.label,
            args: s.args,
            specs: s.specs,
            seeds: vec![(s.seeded, s.bytes)],
            dirs: vec![],
            extra: vec![],
        };
        run_case(env, t, &case, block, broken)
    } else {
        c.1 += 1;
        let label = format!("{} (refused)", s.label);
        run_refusal(env, t, &label, &s.args, &s.seeded, &s.bytes, &[])
    }
}

/// The generated cases: `n` seeds, a third each JSON, TOML and Markdown.
/// A seed with no simple expectation is left out.
fn generated(
    env_root: &Path,
    bin: &str,
    t: &mut Tally,
    (block, broken): (&str, bool),
    n: usize,
    seed: u64,
) -> Result<Counts, String> {
    let mut rng = Rng(seed);
    let mut counts = Counts::new();
    for i in 0..n {
        let env = Env::new(bin, env_root.join(format!("gen{}", i % 4)))?;
        let s = match i % 3 {
            0 => {
                let assistant = *rng.pick(&["claude", "cursor", "gemini", "vscode"]);
                let specs = init_specs(assistant);
                let seeded = specs[0].clone();
                let Kind::Json { container, .. } = seeded.kind else {
                    unreachable!()
                };
                let bytes = gen_json_seed(&mut rng, container);
                let must = json_seed(&bytes)
                    .is_some_and(|m| m.get(container).is_none_or(Value::is_object));
                Seeded {
                    kind: "JSON",
                    label: format!("generated JSON #{i} ({assistant})"),
                    args: vec!["init", "--assistant", assistant],
                    specs,
                    seeded,
                    bytes,
                    must,
                }
            }
            1 => {
                let Some((bytes, must)) = gen_toml_seed(&mut rng) else {
                    continue;
                };
                let seeded = install_specs("codex").remove(0);
                Seeded {
                    kind: "TOML",
                    label: format!("generated TOML #{i}"),
                    args: vec!["install", "--assistant", "codex"],
                    specs: vec![seeded.clone()],
                    seeded,
                    bytes,
                    must,
                }
            }
            _ => {
                let bytes = gen_markdown_seed(&mut rng);
                let Some(must) = markdown_must_accept(&bytes, block) else {
                    continue;
                };
                let seeded = init_specs("codex").remove(0);
                Seeded {
                    kind: "Markdown",
                    label: format!("generated Markdown #{i}"),
                    args: vec!["init", "--assistant", "codex"],
                    specs: vec![seeded.clone()],
                    seeded,
                    bytes,
                    must,
                }
            }
        };
        run_seeded(&env, t, &mut counts, s, (block, broken))?;
    }
    Ok(counts)
}

/// Real files of the repository as seeds: Markdown as AGENTS.md, JSON
/// objects as `.gemini/settings.json`, TOML as the Codex config.
fn real_files(roots: &[String]) -> Vec<PathBuf> {
    fn walk(p: &Path, out: &mut Vec<PathBuf>) {
        if p.is_dir() {
            if p.file_name().is_some_and(|n| n == "target" || n == ".git") {
                return;
            }
            let Ok(rd) = std::fs::read_dir(p) else { return };
            let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
            entries.sort();
            for e in entries {
                walk(&e, out);
            }
        } else if let Some(ext) = p.extension().and_then(|e| e.to_str())
            && matches!(ext, "md" | "json" | "toml")
            && std::fs::metadata(p).is_ok_and(|m| m.len() <= 1 << 20)
        {
            out.push(p.to_path_buf());
        }
    }
    let mut out = Vec::new();
    for r in roots {
        walk(Path::new(r), &mut out);
    }
    out
}

fn real(
    env_root: &Path,
    bin: &str,
    t: &mut Tally,
    block: &str,
    broken: bool,
    roots: &[String],
) -> Result<BTreeMap<&'static str, (usize, usize)>, String> {
    let mut counts: BTreeMap<&'static str, (usize, usize)> = BTreeMap::new();
    for (i, path) in real_files(roots).iter().enumerate() {
        let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
        let env = Env::new(bin, env_root.join(format!("real{}", i % 4)))?;
        let label = format!("real {}", path.display());
        let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");
        let (kind, s, args, must): (&'static str, Spec, [&str; 3], Option<bool>) = match ext {
            "md" => (
                "md",
                init_specs("codex").remove(0),
                ["init", "--assistant", "codex"],
                markdown_must_accept(&bytes, block),
            ),
            "json" => {
                let s = install_specs("gemini").remove(0);
                std::fs::create_dir_all(env.home().join(".gemini")).map_err(|e| e.to_string())?;
                // A file that already names our server has no simple
                // expectation, so it is left out.
                let must = match json_seed(&bytes) {
                    None => Some(false),
                    Some(m) => match m.get("mcpServers") {
                        None => Some(true),
                        Some(Value::Object(c)) if c.contains_key("sniff-rs") => None,
                        Some(c) => Some(c.is_object()),
                    },
                };
                ("json", s, ["install", "--assistant", "gemini"], must)
            }
            _ => {
                let s = install_specs("codex").remove(0);
                std::fs::create_dir_all(env.home().join(".codex")).map_err(|e| e.to_string())?;
                // Only files that the toml crate reads, and that have no
                // mcp_servers of their own.
                let parsed = std::str::from_utf8(&bytes)
                    .ok()
                    .and_then(|x| x.parse::<toml::Table>().ok());
                let must = parsed
                    .filter(|tb| !tb.contains_key("mcp_servers"))
                    .map(|_| true);
                ("toml", s, ["install", "--assistant", "codex"], must)
            }
        };
        let Some(must) = must else {
            continue;
        };
        let c = counts.entry(kind).or_default();
        if must {
            c.0 += 1;
            let case = Case {
                label,
                args: args.to_vec(),
                specs: vec![s.clone()],
                seeds: vec![(s, bytes)],
                dirs: vec![],
                extra: vec![],
            };
            run_case(&env, t, &case, block, broken)?;
        } else {
            c.1 += 1;
            run_refusal(&env, t, &label, &args, &s, &bytes, &[])?;
        }
    }
    Ok(counts)
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["seeds", "seed"])?;
    let bin = std::fs::canonicalize(&opts.bin)
        .map_err(|e| format!("{}: {e}", opts.bin))?
        .to_string_lossy()
        .into_owned();
    let n = opts.num("seeds", 300)?;
    let seed = opts.num("seed", 1)? as u64;
    let scratch = Scratch::new("agent-files")?;
    let mut t = Tally::default();
    let env = Env::new(&bin, scratch.0.join("fixed"))?;
    let block = block_text(&env)?;
    // --break: expect `args = ["mcp", "--break"]` in every server entry.
    let broken = opts.broken;

    fixed_scenario(&env, &mut t, &block, broken)?;
    println!(
        "fixed scenario: {} checks, {} problems",
        t.checks,
        t.problems.len()
    );

    let before = (t.checks, t.problems.len());
    let env = Env::new(&bin, scratch.0.join("refusals"))?;
    refusals(&env, &mut t)?;
    println!(
        "refusals: {} checks, {} problems",
        t.checks - before.0,
        t.problems.len() - before.1
    );

    let before = (t.checks, t.problems.len());
    let env = Env::new(&bin, scratch.0.join("claude"))?;
    claude_stub(&env, &mut t)?;
    let env = Env::new(&bin, scratch.0.join("lists"))?;
    assistant_lists(&env, &mut t)?;
    println!(
        "claude stand-in and assistant lists: {} checks, {} problems",
        t.checks - before.0,
        t.problems.len() - before.1
    );

    let before = (t.checks, t.problems.len());
    let counts = generated(&scratch.0, &bin, &mut t, (&block, broken), n, seed)?;
    for (k, (acc, refused)) in &counts {
        println!("generated {k} seeds: {acc} accepted, {refused} to be refused");
    }
    println!(
        "generated: {} checks, {} problems",
        t.checks - before.0,
        t.problems.len() - before.1
    );

    let roots: Vec<String> = if opts.rest.is_empty() {
        [
            "README.md",
            "CHANGELOG.md",
            "CLAUDE.md",
            "docs",
            "Cargo.toml",
            "tools",
            "tests/fixtures",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect()
    } else {
        opts.rest.clone()
    };
    let before = (t.checks, t.problems.len());
    let counts = real(&scratch.0, &bin, &mut t, &block, broken, &roots)?;
    for (k, (acc, refused)) in &counts {
        println!("real {k} files: {acc} accepted, {refused} to be refused");
    }
    println!(
        "real files: {} checks, {} problems",
        t.checks - before.0,
        t.problems.len() - before.1
    );
    println!("total: {} checks, {} problems", t.checks, t.problems.len());
    verdict(t.problems.len(), "problems")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_indent_check_reads_pretty_json() {
        assert!(two_space_indent(
            "{\n  \"a\": [\n    1\n  ],\n  \"b\": \"}{\"\n}\n"
        ));
        assert!(!two_space_indent("{\n    \"a\": 1\n}\n"));
        assert!(!two_space_indent("{\n\t\"a\": 1\n}\n"));
    }

    #[test]
    fn appended_follows_the_spec() {
        assert_eq!(appended(None, "B\n"), b"B\n");
        assert_eq!(appended(Some(b"a\n"), "B\n"), b"a\n\nB\n");
        assert_eq!(appended(Some(b"a"), "B\n"), b"a\n\nB\n");
        assert_eq!(appended(Some(b"a\r\n"), "B\n"), b"a\r\n\r\nB\r\n");
        assert_eq!(after_block_uninstall(Some(b"a")), Some(b"a\n".to_vec()));
        assert_eq!(after_block_uninstall(Some(b"")), None);
    }

    #[test]
    fn commonmark_sees_markers_outside_code_only() {
        let block = format!("{MD_BEGIN}\n## x\n{MD_END}\n");
        assert_eq!(cmark_markers(&block), (1, 1));
        assert_eq!(cmark_markers(&format!("```\n{block}```\n")), (0, 0));
        assert_eq!(markdown_must_accept(b"```\nopen\n", &block), Some(false));
        assert_eq!(markdown_must_accept(b"# A\n", &block), Some(true));
    }
}
