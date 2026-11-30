//! `code-access-vectors`: `tests/fixtures/code_access_vectors.jsonl`, and the
//! same analysis over a folder of real files.
//!
//! The file reads and writes that Python code makes, as a Python parser
//! sees them, one JSON line per program, for the `code_facts` call-engine
//! test. The old script used Python's `ast`. This port uses the Ruff parser
//! (`ruff_python_parser`) and the same analysis, written again over the
//! Ruff tree. The call tables below are the Python tables of
//! `code_facts::classify`: a name in one and not the other shows up as a
//! difference.
//!
//!   oracles code-access-vectors generate OUT.jsonl     (generated programs)
//!   oracles code-access-vectors compare FILE.jsonl     (check the file)
//!   oracles code-access-vectors files OUT.jsonl DIR... (real files)
//!
//! A line of the first two: `{"src": ..., "accesses": [[path, write], ...]}`.
//! A line of `files`: `{"path": ..., "accesses": ...}`. Run the second with
//! `SNIFF_CODE_ACCESS_VECTORS=OUT.jsonl cargo +nightly test
//! python_accesses_match_ast -- --ignored`.
//!
//! The generated programs are drawn as the old script drew them (see
//! `pyrandom`). A program that the parser cannot read is dropped.

use std::collections::BTreeSet;

use ruff_python_ast::Expr;
use ruff_python_ast::visitor::source_order::{SourceOrderVisitor, walk_expr};

use crate::pyjson::J;
use crate::pyrandom::PyRandom;

const READ: &[&str] = &[
    "read_csv",
    "read_table",
    "read_excel",
    "read_json",
    "read_parquet",
    "read_feather",
    "read_pickle",
    "read_fwf",
    "read_hdf",
    "read_stata",
    "read_sas",
    "read_spss",
    "read_orc",
    "read_xml",
    "read_html",
    "loadtxt",
    "genfromtxt",
    "load",
    "load_workbook",
    "read_file",
    "read_text",
    "read_bytes",
    "imread",
    "from_csv",
    "open_workbook",
    "fromfile",
    "read_sql_table",
    "read_gbq",
    "read_netcdf",
    "open_dataset",
    "read_raster",
];
const WRITE: &[&str] = &[
    "to_csv",
    "to_excel",
    "to_json",
    "to_parquet",
    "to_feather",
    "to_pickle",
    "to_hdf",
    "to_stata",
    "to_html",
    "to_latex",
    "to_markdown",
    "to_xml",
    "to_file",
    "to_orc",
    "savefig",
    "save",
    "savez",
    "savez_compressed",
    "savetxt",
    "dump",
    "imwrite",
    "write_text",
    "write_bytes",
    "write_table",
    "write_csv",
    "tofile",
    "to_netcdf",
    "to_zarr",
];
const NEUTRAL: &[&str] = &["path", "purepath", "posixpath", "windowspath"];
const NON_PATH_KW: &[&str] = &[
    "encoding",
    "mode",
    "errors",
    "newline",
    "sep",
    "delimiter",
    "compression",
    "engine",
    "sheet_name",
    "orient",
    "lineterminator",
    "quotechar",
    "na_rep",
    "float_format",
    "date_format",
    "decimal",
    "key",
    "dtype",
    "format",
    "index_label",
    "header",
    "comment",
    "na_values",
    "quote",
    "fileencoding",
    "enc",
    "colnames",
    "dec",
    "name",
    "label",
    "title",
    "xlabel",
    "ylabel",
    "usecols",
    "parse_dates",
    "storage_options",
    "protocol",
    "mime",
];

/// Whether a string looks like a path to a file with an extension.
pub fn path_like(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty() || t.chars().count() > 300 || t.contains("://") {
        return false;
    }
    if t.chars().any(|c| (c as u32) < 32 || "<>|\"".contains(c)) {
        return false;
    }
    if t.chars().enumerate().any(|(i, c)| c == ':' && i != 1) {
        return false;
    }
    let last = t.rsplit(['/', '\\']).next().unwrap_or("");
    let Some((stem, ext)) = last.rsplit_once('.') else {
        return false;
    };
    if ext.is_empty()
        || ext.chars().count() > 10
        || !ext.chars().all(char::is_alphanumeric)
        || !ext.chars().any(char::is_alphabetic)
    {
        return false;
    }
    if ext.chars().count() == 1 && ext.to_lowercase() != "r" {
        return false;
    }
    !stem.is_empty() || t.chars().count() > last.chars().count()
}

fn join_parts(parts: &[String]) -> Option<String> {
    let mut out = String::new();
    for p in parts {
        if p.is_empty() {
            continue;
        }
        if out.is_empty() || p.starts_with('/') {
            out = p.clone();
        } else {
            if !out.ends_with('/') {
                out.push('/');
            }
            out.push_str(p);
        }
    }
    if out.is_empty() { None } else { Some(out) }
}

#[derive(PartialEq, Clone, Copy)]
enum Kind {
    Open,
    Read,
    Write,
    Neutral,
    None,
}

fn kind_of(name: &str, chain: &str) -> Kind {
    let n = name.to_lowercase();
    let c = chain.to_lowercase();
    if n == "open" {
        Kind::Open
    } else if READ.contains(&n.as_str()) {
        Kind::Read
    } else if WRITE.contains(&n.as_str()) {
        Kind::Write
    } else if NEUTRAL.contains(&n.as_str()) || (n == "join" && c.contains("path")) {
        Kind::Neutral
    } else {
        Kind::None
    }
}

/// The dotted name of an attribute chain that ends in a name, as the old
/// `chain_of` made it.
fn chain_of(func: &Expr) -> String {
    let mut parts: Vec<&str> = Vec::new();
    let mut cur = func;
    while let Expr::Attribute(a) = cur {
        parts.push(a.attr.as_str());
        cur = &a.value;
    }
    if let Expr::Name(n) = cur {
        parts.push(n.id.as_str());
    }
    parts.reverse();
    parts.join(".")
}

fn name_of(func: &Expr) -> String {
    match func {
        Expr::Attribute(a) => a.attr.to_string(),
        Expr::Name(n) => n.id.to_string(),
        _ => String::new(),
    }
}

fn fstring_text(f: &ruff_python_ast::ExprFString) -> String {
    use ruff_python_ast::{FStringPartRef, InterpolatedStringElement};
    let mut out = String::new();
    for part in f.value.iter() {
        match part {
            FStringPartRef::Literal(l) => out.push_str(l.as_str()),
            FStringPartRef::FString(fs) => {
                for e in &fs.elements {
                    match e {
                        InterpolatedStringElement::Literal(l) => out.push_str(&l.value),
                        InterpolatedStringElement::Interpolation(_) => out.push_str("{}"),
                    }
                }
            }
        }
    }
    out
}

/// String constants that belong to the enclosing call's own frame.
fn collect(e: &Expr, out: &mut Vec<String>) {
    match e {
        Expr::StringLiteral(s) => out.push(s.value.to_str().to_string()),
        Expr::FString(f) => out.push(fstring_text(f)),
        Expr::BinOp(b) => {
            // Python's `ast.BinOp` takes every operator, `%` and `+` alike.
            collect(&b.left, out);
            collect(&b.right, out);
        }
        Expr::BoolOp(b) => b.values.iter().for_each(|v| collect(v, out)),
        Expr::If(i) => {
            collect(&i.body, out);
            collect(&i.orelse, out);
        }
        Expr::UnaryOp(u) => collect(&u.operand, out),
        Expr::Starred(s) => collect(&s.value, out),
        Expr::Call(c) => {
            if let Expr::Attribute(a) = &*c.func {
                collect(&a.value, out);
            }
        }
        Expr::Attribute(a) => collect(&a.value, out),
        _ => {}
    }
}

/// `(index, keyword, text)` of each string in a call's arguments.
type Strings = Vec<(i64, Option<String>, String)>;

struct Analyzer {
    acc: BTreeSet<(String, bool)>,
    /// Paths that the expressions below the current node hand upward.
    pending: Vec<String>,
}

impl<'a> SourceOrderVisitor<'a> for Analyzer {
    fn visit_expr(&mut self, expr: &'a Expr) {
        let Expr::Call(c) = expr else {
            walk_expr(self, expr);
            return;
        };
        let saved = std::mem::take(&mut self.pending);
        walk_expr(self, expr);
        let pending = std::mem::replace(&mut self.pending, saved);
        let handed_up = self.call(c, pending);
        self.pending.extend(handed_up);
    }
}

impl Analyzer {
    fn call(&mut self, c: &ruff_python_ast::ExprCall, pending: Vec<String>) -> Vec<String> {
        let name = name_of(&c.func);
        let kind = if name.is_empty() {
            Kind::None
        } else {
            kind_of(&name, &chain_of(&c.func))
        };
        let mut strings: Strings = Vec::new();
        for (i, a) in c.arguments.args.iter().enumerate() {
            let mut t = Vec::new();
            collect(a, &mut t);
            strings.extend(t.into_iter().map(|x| (i as i64, None, x)));
        }
        for kw in &c.arguments.keywords {
            let mut t = Vec::new();
            collect(&kw.value, &mut t);
            let arg = kw.arg.as_ref().map(|a| a.to_string());
            strings.extend(t.into_iter().map(|x| (-1, arg.clone(), x)));
        }
        let first: Option<String> = strings
            .iter()
            .find(|(_, k, t)| {
                path_like(t)
                    && k.as_ref()
                        .is_none_or(|k| !NON_PATH_KW.contains(&k.to_lowercase().as_str()))
            })
            .map(|(_, _, t)| t.clone());
        match kind {
            Kind::Read | Kind::Write | Kind::Open => {
                let mut write = kind == Kind::Write;
                if kind == Kind::Open {
                    // `Path(...).open(mode)` takes the mode first; `open(file, mode)`
                    // takes it second.
                    let on_path = match &*c.func {
                        Expr::Attribute(a) => match &*a.value {
                            Expr::Call(inner) => {
                                let f = &*inner.func;
                                kind_of(&name_of(f), &chain_of(f)) == Kind::Neutral
                            }
                            _ => false,
                        },
                        _ => false,
                    };
                    let pos = if on_path { 0 } else { 1 };
                    let mut mode: Option<&str> = strings
                        .iter()
                        .find(|(_, k, _)| k.as_deref() == Some("mode"))
                        .map(|(_, _, t)| t.as_str());
                    if mode.is_none() {
                        mode = strings
                            .iter()
                            .find(|(i, k, _)| *i == pos && k.is_none())
                            .map(|(_, _, t)| t.as_str());
                    }
                    write = mode.is_some_and(|m| m.chars().any(|ch| "waxX+".contains(ch)));
                }
                for p in pending {
                    self.acc.insert((p, write));
                }
                if let Some(f) = first {
                    self.acc.insert((f, write));
                }
                Vec::new()
            }
            Kind::Neutral => {
                let cand: Vec<String> = strings
                    .iter()
                    .filter(|(_, k, _)| {
                        k.as_ref()
                            .is_none_or(|k| !NON_PATH_KW.contains(&k.to_lowercase().as_str()))
                    })
                    .map(|(_, _, t)| t.clone())
                    .collect();
                let joined = join_parts(&cand);
                let mut out = pending;
                match joined {
                    Some(j) if cand.len() >= 2 && path_like(&j) => out.push(j),
                    _ => out.extend(first),
                }
                out
            }
            Kind::None => pending,
        }
    }
}

/// The `(path, write)` accesses of a Python source, or `None` when the
/// parser rejects it.
pub fn analyze(src: &str) -> Option<BTreeSet<(String, bool)>> {
    let parsed = ruff_python_parser::parse_module(src).ok()?;
    let mut a = Analyzer {
        acc: BTreeSet::new(),
        pending: Vec::new(),
    };
    for stmt in &parsed.syntax().body {
        a.visit_stmt(stmt);
    }
    Some(a.acc)
}

fn accesses_json(acc: &BTreeSet<(String, bool)>) -> J {
    J::Arr(
        acc.iter()
            .map(|(p, w)| J::Arr(vec![J::s(p), J::Bool(*w)]))
            .collect(),
    )
}

// ---- the program generator (a port of the old script) ----

const PATHS: [&str; 10] = [
    "sales.csv",
    "data/orders.csv",
    "../raw/events.json",
    "out/report.xlsx",
    "model.pkl",
    "my file.csv",
    "C:\\data\\x.csv",
    "cache.parquet",
    "notes.txt",
    "t\u{e9}st.html",
];
const MODES: [&str; 10] = ["r", "rb", "w", "wb", "a", "x", "r+", "rt", "w+", "ab"];
const ENC: [&str; 4] = ["utf-8", "ascii", "latin-1", "utf8"];

/// Python's `repr` of a string, for the strings in the tables above.
fn q(s: &str) -> String {
    let quote = if s.contains('\'') && !s.contains('"') {
        '"'
    } else {
        '\''
    };
    let mut out = String::new();
    out.push(quote);
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if c == quote => {
                out.push('\\');
                out.push(c);
            }
            c => out.push(c),
        }
    }
    out.push(quote);
    out
}

fn stmt(r: &mut PyRandom) -> String {
    let k = r.randbelow(34);
    let path = *r.choice(&PATHS);
    match k {
        0 => format!("df = pd.read_csv({})", q(path)),
        1 => format!("df.to_csv({}, index=False)", q(path)),
        2 => format!(
            "with open({}, {}) as f:\n    data = f.read()",
            q(path),
            q(r.choice(&MODES))
        ),
        3 => format!("f = open({}, encoding={})", q(path), q(r.choice(&ENC))),
        4 => format!("f = open(file={}, mode={})", q(path), q(r.choice(&MODES))),
        5 => format!("df = pd.read_csv(os.path.join(DIR, {}))", q(path)),
        6 => format!("text = Path({}).read_text()", q(path)),
        7 => format!("Path({}).write_text(text)", q(path)),
        8 => format!(
            "df = pd.read_excel(Path('data') / {}, sheet_name={})",
            q(path),
            q("Sheet1.x")
        ),
        9 => format!(
            "json.dump({{{}: {}}}, open({}, 'w'))",
            q("file"),
            q(path),
            q(path)
        ),
        10 => format!("np.save({}, arr)", q(path)),
        11 => format!("arr = np.load({})", q(path)),
        12 => format!("plt.savefig(f'{{OUT}}/{path}')"),
        13 => format!("# df = pd.read_csv({})", q(path)),
        14 => format!("\"\"\"doc: pd.read_csv({})\"\"\"", q(path)),
        15 => format!(
            "df = pd.read_csv(\n    {}\n    {},\n    sep={},\n)",
            q("data/"),
            q(path),
            q(";")
        ),
        16 => {
            let other = *r.choice(&PATHS);
            format!("x = [pd.read_csv(f) for f in [{}, {}]]", q(path), q(other))
        }
        17 => format!("df.to_json(path_or_buf={})", q(path)),
        18 => format!("Path({})", q(path)),
        19 => format!("out = Path({}).open({})", q(path), q(r.choice(&MODES))),
        20 => format!("data = json.load(open({}))", q(path)),
        21 => format!("pickle.dump(obj, open({}, 'wb'))", q(path)),
        22 => format!(
            "df = pd.read_csv(({} + name + {}))",
            q("prefix_"),
            q(".csv")
        ),
        23 => format!("df = pd.read_csv({}.format(i))", q(path)),
        24 => {
            let other = *r.choice(&PATHS);
            format!(
                "with open({}) as a, open({}, 'w') as b:\n    b.write(a.read())",
                q(path),
                q(other)
            )
        }
        25 => format!("x = d[{}]", q(path)),
        26 => {
            let other = *r.choice(&PATHS);
            format!("df = pd.read_csv({} if flag else {})", q(path), q(other))
        }
        27 => format!("print({})", q(path)),
        28 => format!("df = pd.read_csv({})", q("http://example.com/a.csv")),
        29 => format!("os.path.join(DIR, {})", q(path)),
        30 => format!(
            "df.to_parquet(fname={}, compression={}, engine={})",
            q(path),
            q("snappy"),
            q("pyarrow")
        ),
        31 => format!("wb = openpyxl.load_workbook({})", q(path)),
        32 => format!("f = open({}, {}, encoding={})", q(path), q("w"), q("ascii")),
        _ => format!("lines = open({}).readlines()", q(path)),
    }
}

/// The old script's default seed, and the size of the committed file.
pub const SEED: u32 = 5;
pub const PROGRAMS: usize = 700;

/// A set of `(path, write)` pairs.
pub type Accesses = BTreeSet<(String, bool)>;

/// The programs in drawing order: the text, and the oracle's accesses
/// (`None` when the parser rejects it). A repeated text is skipped.
pub fn draw(seed: u32, n: usize) -> Vec<(String, Option<Accesses>)> {
    let mut r = PyRandom::new(seed);
    let mut seen = BTreeSet::new();
    let mut out = Vec::new();
    for _ in 0..n {
        let count = r.randint(1, 5);
        let body = (0..count)
            .map(|_| stmt(&mut r))
            .collect::<Vec<_>>()
            .join("\n");
        if !seen.insert(body.clone()) {
            continue;
        }
        let acc = analyze(&body);
        out.push((body, acc));
    }
    out
}

fn to_line(src: &str, acc: &BTreeSet<(String, bool)>) -> String {
    J::Obj(vec![
        ("src".to_string(), J::s(src)),
        ("accesses".to_string(), accesses_json(acc)),
    ])
    .dumps(true)
}

/// The lines of the committed file.
pub fn lines() -> Result<Vec<String>, String> {
    Ok(draw(SEED, PROGRAMS)
        .into_iter()
        .filter_map(|(src, acc)| acc.map(|a| to_line(&src, &a)))
        .collect())
}

pub fn run(args: &[String]) -> Result<(), String> {
    match args {
        [mode, path] if mode == "generate" => crate::write_lines(path, &lines()?),
        [mode, path] if mode == "compare" => compare(path),
        [mode, out, dirs @ ..] if mode == "files" && !dirs.is_empty() => files(out, dirs),
        _ => Err(
            "usage: oracles code-access-vectors generate OUT.jsonl | compare FILE.jsonl | \
                  files OUT.jsonl DIR..."
                .into(),
        ),
    }
}

fn compare(path: &str) -> Result<(), String> {
    let committed = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let lines: Vec<&str> = committed.lines().collect();
    let drawn = draw(SEED, PROGRAMS);
    let mut j = 0;
    let (mut agree, mut differ, mut same_line) = (0, 0, 0);
    let (mut oracle_rejects, mut python_dropped_oracle_keeps) = (0, 0);
    let mut shown = 0;
    for (src, acc) in &drawn {
        let in_file = j < lines.len() && {
            let v: serde_json::Value = serde_json::from_str(lines[j]).map_err(|e| e.to_string())?;
            v["src"].as_str() == Some(src.as_str())
        };
        if !in_file {
            if acc.is_some() {
                python_dropped_oracle_keeps += 1;
                if shown < 10 {
                    shown += 1;
                    eprintln!("PYTHON DROPPED, ORACLE KEEPS {src:?}");
                }
            }
            continue;
        }
        j += 1;
        let Some(acc) = acc else {
            oracle_rejects += 1;
            eprintln!("ORACLE REJECTS {src:?}");
            continue;
        };
        let line = to_line(src, acc);
        if line == lines[j - 1] {
            agree += 1;
            same_line += 1;
        } else {
            differ += 1;
            if shown < 20 {
                shown += 1;
                eprintln!(
                    "DISAGREE {src:?}\n  committed {}\n  ruff      {line}",
                    lines[j - 1]
                );
            }
        }
    }
    if j != lines.len() {
        return Err(format!(
            "the generator drew only {j} of the {} committed programs",
            lines.len()
        ));
    }
    println!(
        "{} lines: verdicts agree on {agree} ({same_line} byte-identical), differ on {differ}, \
         the oracle rejects {oracle_rejects}; the oracle reads {python_dropped_oracle_keeps} \
         programs that Python dropped",
        lines.len()
    );
    if differ + oracle_rejects > 0 {
        return Err("the file and the oracle differ".into());
    }
    Ok(())
}

/// Every `.py` file under the folders, in order, as in the old script.
fn files(out: &str, dirs: &[String]) -> Result<(), String> {
    let mut text = String::new();
    for dir in dirs {
        for path in crate::walk::files_with_ext(std::path::Path::new(dir), &["py"]) {
            let Ok(src) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Some(acc) = analyze(&src) else { continue };
            text.push_str(
                &J::Obj(vec![
                    ("path".to_string(), J::s(&path.to_string_lossy())),
                    ("accesses".to_string(), accesses_json(&acc)),
                ])
                .dumps(true),
            );
            text.push('\n');
        }
    }
    std::fs::write(out, text).map_err(|e| format!("{out}: {e}"))
}
