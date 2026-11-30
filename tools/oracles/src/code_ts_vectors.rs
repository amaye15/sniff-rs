//! `code-ts-vectors`: the imports and file reads and writes of JavaScript,
//! Rust, Java and Go source files, as tree-sitter parses them, one JSON line
//! per file, for the `code_facts` tests. The old script used the Python
//! binding of tree-sitter. This port uses the Rust crates (`tree-sitter` and
//! the four grammar crates) and the same analysis.
//!
//!   oracles code-ts-vectors files OUT.jsonl DIR...
//!   SNIFF_CODE_TS_VECTORS=OUT.jsonl cargo +nightly test tree_sitter -- --ignored
//!
//! Each line: `{"path", "lang", "imports": [[module, dynamic]...],
//! "accesses": [[path, write]...]}`. The call tables are those of
//! `code_facts::classify`. Files with a parse error, a file over 1.5 MB, and
//! a file with a path literal that holds a backslash are skipped. A folder
//! named `target` is not entered.

use std::collections::BTreeSet;

use tree_sitter::{Language, Node, Parser};

use crate::code_access_vectors::path_like;
use crate::pyjson::J;

#[derive(Clone, Copy, PartialEq)]
enum Lang {
    Js,
    Rust,
    Java,
    Go,
}

impl Lang {
    fn name(self) -> &'static str {
        match self {
            Lang::Js => "javascript",
            Lang::Rust => "rust",
            Lang::Java => "java",
            Lang::Go => "go",
        }
    }

    fn language(self) -> Language {
        match self {
            Lang::Js => tree_sitter_javascript::LANGUAGE.into(),
            Lang::Rust => tree_sitter_rust::LANGUAGE.into(),
            Lang::Java => tree_sitter_java::LANGUAGE.into(),
            Lang::Go => tree_sitter_go::LANGUAGE.into(),
        }
    }

    fn of_extension(ext: &str) -> Option<Lang> {
        match ext {
            "js" | "mjs" | "cjs" | "jsx" => Some(Lang::Js),
            "rs" => Some(Lang::Rust),
            "java" => Some(Lang::Java),
            "go" => Some(Lang::Go),
            _ => None,
        }
    }
}

const STRINGS: &[&str] = &[
    "string",
    "template_string",
    "string_literal",
    "raw_string_literal",
    "interpreted_string_literal",
    "text_block",
    "string_fragment",
];

fn is_string(n: Node) -> bool {
    STRINGS.contains(&n.kind())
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
    Import,
    Read,
    Write,
    Neutral,
    None,
}

fn kind_of(lang: Lang, name: &str, chain: &str) -> Kind {
    let n = name.to_lowercase();
    let mut c = chain.to_lowercase();
    if lang == Lang::Java {
        let parts: Vec<&str> = c.split('.').collect();
        c = parts[parts.len().saturating_sub(2)..].join(".");
    }
    let n = n.as_str();
    match lang {
        Lang::Js => {
            if [
                "readfile",
                "readfilesync",
                "createreadstream",
                "readjson",
                "readjsonsync",
                "readfilepromise",
                "loadjson",
                "readcsv",
            ]
            .contains(&n)
            {
                return Kind::Read;
            }
            if [
                "writefile",
                "writefilesync",
                "appendfile",
                "appendfilesync",
                "createwritestream",
                "outputfile",
                "outputfilesync",
                "writejson",
                "writejsonsync",
            ]
            .contains(&n)
            {
                return Kind::Write;
            }
            if ["csv", "tsv", "json", "text", "xml", "html", "image"].contains(&n)
                && c.starts_with("d3.")
            {
                return Kind::Read;
            }
            if n == "fetch" {
                return Kind::Read;
            }
            if n == "require" || n == "import" {
                return Kind::Import;
            }
            if (n == "join" || n == "resolve") && c.starts_with("path") {
                return Kind::Neutral;
            }
        }
        Lang::Rust => {
            if [
                "open",
                "read_to_string",
                "read",
                "include_str",
                "include_bytes",
                "read_csv",
                "from_path",
            ]
            .contains(&n)
                && !(n == "from_path" && c.contains("writer"))
            {
                return Kind::Read;
            }
            if n == "from_path" {
                return Kind::Write;
            }
            if ["create", "write", "write_csv", "to_path"].contains(&n) {
                return Kind::Write;
            }
            if (n == "new" && (c.starts_with("path::") || c.starts_with("pathbuf::")))
                || (n == "from" && c.contains("pathbuf"))
                || n == "join"
            {
                return Kind::Neutral;
            }
        }
        Lang::Go => {
            if ["open", "readfile", "openfile"].contains(&n) {
                return Kind::Read;
            }
            if ["create", "writefile"].contains(&n) {
                return Kind::Write;
            }
            if n == "join" && (c.starts_with("filepath.") || c.starts_with("path.")) {
                return Kind::Neutral;
            }
        }
        Lang::Java => {
            if [
                "filereader",
                "fileinputstream",
                "readalllines",
                "readallbytes",
                "readstring",
                "lines",
                "newbufferedreader",
                "newinputstream",
            ]
            .contains(&n)
            {
                return Kind::Read;
            }
            if [
                "filewriter",
                "fileoutputstream",
                "printwriter",
                "writestring",
                "newbufferedwriter",
                "newoutputstream",
            ]
            .contains(&n)
            {
                return Kind::Write;
            }
            if n == "write" && c.starts_with("files") {
                return Kind::Write;
            }
            if n == "file" {
                return Kind::Neutral;
            }
            if n == "get" && c.starts_with("paths") {
                return Kind::Neutral;
            }
            if n == "of" && c.starts_with("path") {
                return Kind::Neutral;
            }
        }
    }
    Kind::None
}

struct Ctx<'s> {
    lang: Lang,
    src: &'s [u8],
    acc: BTreeSet<(String, bool)>,
    imports: BTreeSet<(String, bool)>,
    /// Set when a path literal holds a backslash: the file is skipped.
    skip: bool,
}

impl<'s> Ctx<'s> {
    fn text(&self, n: Node) -> String {
        String::from_utf8_lossy(&self.src[n.byte_range()]).to_string()
    }

    fn literal(&mut self, n: Node) -> String {
        let mut t = self.text(n);
        if n.kind() == "raw_string_literal" && t.starts_with('r') {
            t = t.trim_start_matches('r').trim_matches('#').to_string();
        }
        let chars: Vec<char> = t.chars().collect();
        let t: String = if chars.len() >= 2 {
            chars[1..chars.len() - 1].iter().collect()
        } else {
            t
        };
        if t.contains('\\') {
            self.skip = true;
        }
        t
    }

    fn collect(&mut self, n: Node, out: &mut Vec<String>) {
        let kind = n.kind();
        if is_string(n) {
            let l = self.literal(n);
            out.push(l);
        } else if kind == "binary_expression" {
            let plus = n
                .child_by_field_name("operator")
                .is_some_and(|op| self.src[op.byte_range()] == *b"+");
            if plus {
                if let Some(l) = n.child_by_field_name("left") {
                    self.collect(l, out);
                }
                if let Some(r) = n.child_by_field_name("right") {
                    self.collect(r, out);
                }
            }
        } else if kind == "parenthesized_expression" || kind == "await_expression" {
            let mut cur = n.walk();
            let kids: Vec<Node> = n.named_children(&mut cur).collect();
            for ch in kids {
                self.collect(ch, out);
            }
        } else if kind == "ternary_expression" {
            for f in ["consequence", "alternative"] {
                if let Some(c) = n.child_by_field_name(f) {
                    self.collect(c, out);
                }
            }
        }
    }

    /// The dotted name of identifier and member chains.
    fn ident_chain(&self, n: Node) -> String {
        let t = n.kind();
        if [
            "identifier",
            "property_identifier",
            "field_identifier",
            "type_identifier",
            "this",
            "scoped_type_identifier",
        ]
        .contains(&t)
        {
            return self.text(n);
        }
        if [
            "member_expression",
            "field_expression",
            "selector_expression",
        ]
        .contains(&t)
        {
            let obj = n
                .child_by_field_name("object")
                .or_else(|| n.child_by_field_name("value"))
                .or_else(|| n.child_by_field_name("operand"));
            let prop = n
                .child_by_field_name("property")
                .or_else(|| n.child_by_field_name("field"));
            let base = obj.map(|o| self.ident_chain(o)).unwrap_or_default();
            let p = prop.map(|p| self.text(p)).unwrap_or_default();
            return if base.is_empty() {
                p
            } else {
                format!("{base}.{p}")
            };
        }
        if t == "scoped_identifier" {
            return self.text(n).replace(' ', "");
        }
        String::new()
    }
}

struct Parts<'t> {
    name: String,
    chain: String,
    args: Vec<Node<'t>>,
    extra: Vec<String>,
}

fn named_children<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    let mut cur = n.walk();
    n.named_children(&mut cur).collect()
}

fn children<'t>(n: Node<'t>) -> Vec<Node<'t>> {
    let mut cur = n.walk();
    n.children(&mut cur).collect()
}

fn last_dotted(chain: &str) -> String {
    chain.rsplit('.').next().unwrap_or("").to_string()
}

fn call_parts<'t>(cx: &mut Ctx, node: Node<'t>) -> Option<Parts<'t>> {
    let t = node.kind();
    match cx.lang {
        Lang::Js => {
            if t == "call_expression" {
                let f = node.child_by_field_name("function")?;
                let a = node.child_by_field_name("arguments")?;
                let (mut name, chain);
                if f.kind() == "import" {
                    name = "import".to_string();
                    chain = "import".to_string();
                } else {
                    chain = cx.ident_chain(f);
                    name = last_dotted(&chain);
                    if f.kind() == "member_expression"
                        && let Some(prop) = f.child_by_field_name("property")
                    {
                        name = cx.text(prop);
                    }
                }
                let mut extra = Vec::new();
                if f.kind() == "member_expression"
                    && let Some(o) = f.child_by_field_name("object")
                    && (is_string(o) || o.kind() == "template_string")
                {
                    cx.collect(o, &mut extra);
                }
                return Some(Parts {
                    name,
                    chain,
                    args: named_children(a),
                    extra,
                });
            }
            if t == "new_expression" {
                let c = node.child_by_field_name("constructor")?;
                let a = node.child_by_field_name("arguments")?;
                let chain = cx.ident_chain(c);
                return Some(Parts {
                    name: last_dotted(&chain),
                    chain,
                    args: named_children(a),
                    extra: Vec::new(),
                });
            }
        }
        Lang::Java => {
            if t == "method_invocation" {
                let n = node.child_by_field_name("name")?;
                let o = node.child_by_field_name("object");
                let a = node.child_by_field_name("arguments")?;
                let prefix = o.map(|o| cx.ident_chain(o)).filter(|c| !c.is_empty());
                let chain = match prefix {
                    Some(p) => format!("{p}.{}", cx.text(n)),
                    None => cx.text(n),
                };
                let mut extra = Vec::new();
                if let Some(o) = o
                    && is_string(o)
                {
                    cx.collect(o, &mut extra);
                }
                return Some(Parts {
                    name: cx.text(n),
                    chain,
                    args: named_children(a),
                    extra,
                });
            }
            if t == "object_creation_expression" {
                let ty = node.child_by_field_name("type")?;
                let a = node.child_by_field_name("arguments")?;
                let chain = cx.text(ty).replace(' ', "");
                return Some(Parts {
                    name: last_dotted(&chain),
                    chain,
                    args: named_children(a),
                    extra: Vec::new(),
                });
            }
        }
        Lang::Rust => {
            if t == "call_expression" {
                let mut f = node.child_by_field_name("function")?;
                let a = node.child_by_field_name("arguments")?;
                if f.kind() == "generic_function" {
                    f = f.child_by_field_name("function").unwrap_or(f);
                }
                let mut chain = cx.ident_chain(f);
                let name = if chain.is_empty() {
                    String::new()
                } else {
                    chain.rsplit(['.', ':']).next().unwrap_or("").to_string()
                };
                if f.kind() == "scoped_identifier" {
                    chain = cx.text(f).replace(' ', "");
                }
                return Some(Parts {
                    name,
                    chain,
                    args: named_children(a),
                    extra: Vec::new(),
                });
            }
            if t == "macro_invocation" {
                let m = node.child_by_field_name("macro")?;
                let kids = children(node);
                let tt = kids.iter().find(|c| c.kind() == "token_tree")?;
                let full = cx.text(m);
                let name = full.rsplit("::").next().unwrap_or("").to_string();
                let args = children(*tt)
                    .into_iter()
                    .filter(|c| is_string(*c))
                    .collect();
                return Some(Parts {
                    chain: name.clone(),
                    name,
                    args,
                    extra: Vec::new(),
                });
            }
        }
        Lang::Go => {
            if t == "call_expression" {
                let f = node.child_by_field_name("function")?;
                let a = node.child_by_field_name("arguments")?;
                let chain = cx.ident_chain(f);
                let name = if chain.is_empty() {
                    String::new()
                } else {
                    last_dotted(&chain)
                };
                return Some(Parts {
                    name,
                    chain,
                    args: named_children(a),
                    extra: Vec::new(),
                });
            }
        }
    }
    None
}

/// A macro called inside another macro or an attribute:
/// `#[doc = include_str!("x.md")]`.
fn nested_macro_reads(cx: &mut Ctx, node: Node) {
    let kids = children(node);
    if kids.len() < 3 {
        return;
    }
    for k in 0..kids.len() - 2 {
        if kids[k].kind() == "identifier"
            && kids[k + 1].kind() == "!"
            && kids[k + 2].kind() == "token_tree"
        {
            let name = cx.text(kids[k]);
            let kind = kind_of(cx.lang, &name, &name);
            if kind == Kind::Read || kind == Kind::Write {
                let mut strings = Vec::new();
                for c in children(kids[k + 2]) {
                    if is_string(c) {
                        let l = cx.literal(c);
                        strings.push(l);
                    }
                }
                if let Some(first) = strings.into_iter().find(|t| path_like(t)) {
                    cx.acc.insert((first, kind == Kind::Write));
                }
            }
        }
    }
}

fn pend<'t>(cx: &mut Ctx, node: Node<'t>) -> Vec<String> {
    if let Some(p) = call_parts(cx, node) {
        return call(cx, node, p);
    }
    if cx.lang == Lang::Rust && node.kind() == "token_tree" {
        nested_macro_reads(cx, node);
    }
    let mut res = Vec::new();
    for ch in named_children(node) {
        res.extend(pend(cx, ch));
    }
    res
}

fn call<'t>(cx: &mut Ctx, node: Node<'t>, p: Parts<'t>) -> Vec<String> {
    let kind = if p.name.is_empty() {
        Kind::None
    } else {
        kind_of(cx.lang, &p.name, &p.chain)
    };
    let mut pending = Vec::new();
    for ch in named_children(node) {
        pending.extend(pend(cx, ch));
    }
    let mut strings = p.extra;
    for a in p.args {
        cx.collect(a, &mut strings);
    }
    let first = strings.iter().find(|t| path_like(t)).cloned();
    match kind {
        Kind::Import => {
            if let Some(s) = strings.first()
                && !s.contains("${")
            {
                cx.imports.insert((s.clone(), true));
            }
            Vec::new()
        }
        Kind::Read | Kind::Write => {
            for p in pending {
                cx.acc.insert((p, kind == Kind::Write));
            }
            if let Some(f) = first {
                cx.acc.insert((f, kind == Kind::Write));
            }
            Vec::new()
        }
        Kind::Neutral => {
            let joined = join_parts(&strings);
            let mut out = pending;
            match joined {
                Some(j) if strings.len() >= 2 && path_like(&j) => out.push(j),
                _ => out.extend(first),
            }
            out
        }
        Kind::None => pending,
    }
}

/// The statement imports: JavaScript `import` and `export ... from`, Rust
/// `mod x;`, Java `import a.b.C;`.
fn walk(cx: &mut Ctx, node: Node) {
    let t = node.kind();
    match cx.lang {
        Lang::Js if t == "import_statement" || t == "export_statement" => {
            if let Some(s) = node.child_by_field_name("source") {
                let l = cx.literal(s);
                cx.imports.insert((l, false));
            }
        }
        Lang::Rust if t == "mod_item" => {
            if node.child_by_field_name("body").is_none()
                && let Some(n) = node.child_by_field_name("name")
            {
                let name = cx.text(n);
                cx.imports
                    .insert((name.strip_prefix("r#").unwrap_or(&name).to_string(), false));
            }
        }
        Lang::Rust if t == "token_tree" => {
            // `mod x;` written inside a macro (cfg_if!) is a module declaration too.
            let kids = children(node);
            if kids.len() >= 3 {
                for k in 0..kids.len() - 2 {
                    if kids[k].kind() == "mod"
                        && kids[k + 1].kind() == "identifier"
                        && kids[k + 2].kind() == ";"
                    {
                        let name = cx.text(kids[k + 1]);
                        cx.imports
                            .insert((name.strip_prefix("r#").unwrap_or(&name).to_string(), false));
                    }
                }
            }
        }
        Lang::Java if t == "import_declaration" => {
            let named = named_children(node);
            let kids: Vec<&Node> = named
                .iter()
                .filter(|c| c.kind() == "scoped_identifier" || c.kind() == "identifier")
                .collect();
            let wildcard = named.iter().any(|c| c.kind() == "asterisk");
            if let (Some(first), false) = (kids.first(), wildcard) {
                cx.imports
                    .insert((cx.text(**first).replace(' ', ""), false));
            }
        }
        _ => {}
    }
    for ch in children(node) {
        walk(cx, ch);
    }
}

type Facts = (BTreeSet<(String, bool)>, BTreeSet<(String, bool)>);

/// The accesses and imports of a source, or `None` when it has a parse
/// error or a path literal with a backslash.
fn analyze(lang: Lang, data: &[u8]) -> Option<Facts> {
    let mut parser = Parser::new();
    parser.set_language(&lang.language()).ok()?;
    let tree = parser.parse(data, None)?;
    if tree.root_node().has_error() {
        return None;
    }
    let mut cx = Ctx {
        lang,
        src: data,
        acc: BTreeSet::new(),
        imports: BTreeSet::new(),
        skip: false,
    };
    pend(&mut cx, tree.root_node());
    walk(&mut cx, tree.root_node());
    if cx.skip {
        return None;
    }
    Some((cx.acc, cx.imports))
}

fn pairs(set: &BTreeSet<(String, bool)>) -> J {
    J::Arr(
        set.iter()
            .map(|(p, b)| J::Arr(vec![J::s(p), J::Bool(*b)]))
            .collect(),
    )
}

pub fn run(args: &[String]) -> Result<(), String> {
    let [mode, out, dirs @ ..] = args else {
        return Err("usage: oracles code-ts-vectors files OUT.jsonl DIR...".into());
    };
    if mode != "files" || dirs.is_empty() {
        return Err("usage: oracles code-ts-vectors files OUT.jsonl DIR...".into());
    }
    let mut text = String::new();
    for dir in dirs {
        let found = crate::walk::files_with_ext_skipping(
            std::path::Path::new(dir),
            &["js", "mjs", "cjs", "jsx", "rs", "java", "go"],
            &["target"],
        );
        for path in found {
            let Some(lang) = path
                .extension()
                .and_then(|e| e.to_str())
                .and_then(Lang::of_extension)
            else {
                continue;
            };
            let Ok(data) = std::fs::read(&path) else {
                continue;
            };
            if data.len() > 1_500_000 || std::str::from_utf8(&data).is_err() {
                continue;
            }
            let Some((acc, imports)) = analyze(lang, &data) else {
                continue;
            };
            text.push_str(
                &J::Obj(vec![
                    ("path".to_string(), J::s(&path.to_string_lossy())),
                    ("lang".to_string(), J::s(lang.name())),
                    ("imports".to_string(), pairs(&imports)),
                    ("accesses".to_string(), pairs(&acc)),
                ])
                .dumps(true),
            );
            text.push('\n');
        }
    }
    std::fs::write(out, text).map_err(|e| format!("{out}: {e}"))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn facts(lang: Lang, src: &str) -> Facts {
        analyze(lang, src.as_bytes()).unwrap()
    }

    fn set(items: &[(&str, bool)]) -> BTreeSet<(String, bool)> {
        items.iter().map(|(p, b)| (p.to_string(), *b)).collect()
    }

    #[test]
    fn javascript_reads_writes_and_imports() {
        let (acc, imports) = facts(
            Lang::Js,
            "import fs from 'fs';\nconst c = require('./cfg.json');\n\
             fs.readFileSync('data/in.csv');\nfs.writeFileSync('out/res.json', x);\n",
        );
        assert_eq!(acc, set(&[("data/in.csv", false), ("out/res.json", true)]));
        assert_eq!(imports, set(&[("fs", false), ("./cfg.json", true)]));
    }

    #[test]
    fn rust_reads_writes_and_modules() {
        let (acc, imports) = facts(
            Lang::Rust,
            "mod util;\nfn main() { let s = std::fs::read_to_string(\"a/in.txt\"); \
             std::fs::write(\"b/out.txt\", s); }\n",
        );
        assert_eq!(acc, set(&[("a/in.txt", false), ("b/out.txt", true)]));
        assert_eq!(imports, set(&[("util", false)]));
    }

    #[test]
    fn java_and_go() {
        let (acc, imports) = facts(
            Lang::Java,
            "import java.io.File;\nclass A { void f() { new FileReader(\"in.csv\"); } }\n",
        );
        assert_eq!(acc, set(&[("in.csv", false)]));
        assert_eq!(imports, set(&[("java.io.File", false)]));
        let (acc, _) = facts(
            Lang::Go,
            "package p\nfunc f() { os.Create(\"out.json\"); os.Open(filepath.Join(\"d\", \"in.csv\")) }\n",
        );
        assert_eq!(acc, set(&[("out.json", true), ("d/in.csv", false)]));
    }

    #[test]
    fn a_backslash_or_a_parse_error_skips_the_file() {
        assert!(analyze(Lang::Js, b"fs.readFileSync('a\\\\b.csv');").is_none());
        assert!(analyze(Lang::Js, b"function (").is_none());
    }
}
