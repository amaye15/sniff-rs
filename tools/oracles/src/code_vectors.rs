//! `code-vectors`: the imports of Python files, as the Ruff parser reads
//! them, one JSON line per file, for the `code_facts` differential test.
//! The old script used Python's `ast`.
//!
//!   oracles code-vectors files OUT.jsonl DIR...
//!   SNIFF_CODE_VECTORS=OUT.jsonl cargo +nightly test python_imports_match_ast -- --ignored
//!
//! Each line: `{"path": ..., "imports": [[module, [names], level], ...]}`.
//! A file that the parser rejects, or that is not UTF-8, is skipped. The
//! imports come in source order, with nested ones in place (the test sorts
//! them).

use ruff_python_ast::Stmt;
use ruff_python_ast::visitor::source_order::{SourceOrderVisitor, walk_stmt};

use crate::pyjson::J;

struct Imports(Vec<(String, Vec<String>, u32)>);

impl<'a> SourceOrderVisitor<'a> for Imports {
    fn visit_stmt(&mut self, stmt: &'a Stmt) {
        match stmt {
            Stmt::Import(i) => {
                for a in &i.names {
                    self.0.push((a.name.to_string(), Vec::new(), 0));
                }
            }
            Stmt::ImportFrom(f) => {
                let module = f.module.as_ref().map(|m| m.to_string()).unwrap_or_default();
                let names = f.names.iter().map(|a| a.name.to_string()).collect();
                self.0.push((module, names, f.level));
            }
            _ => {}
        }
        walk_stmt(self, stmt);
    }
}

/// The imports of a Python source, or `None` when the parser rejects it.
pub fn imports(src: &str) -> Option<Vec<(String, Vec<String>, u32)>> {
    let parsed = ruff_python_parser::parse_module(src).ok()?;
    let mut v = Imports(Vec::new());
    for stmt in &parsed.syntax().body {
        v.visit_stmt(stmt);
    }
    Some(v.0)
}

pub fn run(args: &[String]) -> Result<(), String> {
    let [mode, out, dirs @ ..] = args else {
        return Err("usage: oracles code-vectors files OUT.jsonl DIR...".into());
    };
    if mode != "files" || dirs.is_empty() {
        return Err("usage: oracles code-vectors files OUT.jsonl DIR...".into());
    }
    let mut text = String::new();
    for dir in dirs {
        for path in crate::walk::files_with_ext(std::path::Path::new(dir), &["py"]) {
            let Ok(src) = std::fs::read_to_string(&path) else {
                continue;
            };
            let Some(list) = imports(&src) else { continue };
            let items = list
                .iter()
                .map(|(m, names, level)| {
                    J::Arr(vec![
                        J::s(m),
                        J::Arr(names.iter().map(|n| J::s(n)).collect()),
                        J::Int(i64::from(*level)),
                    ])
                })
                .collect();
            text.push_str(
                &J::Obj(vec![
                    ("path".to_string(), J::s(&path.to_string_lossy())),
                    ("imports".to_string(), J::Arr(items)),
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

    #[test]
    fn reads_every_import_shape() {
        let src = "import os, a.b as c\nfrom . import x\nfrom ..pkg.mod import (y, z)\n\
                   def f():\n    import json\nfrom m import *\n";
        let got = imports(src).unwrap();
        assert_eq!(
            got,
            vec![
                ("os".to_string(), vec![], 0),
                ("a.b".to_string(), vec![], 0),
                (String::new(), vec!["x".to_string()], 1),
                (
                    "pkg.mod".to_string(),
                    vec!["y".to_string(), "z".to_string()],
                    2
                ),
                ("json".to_string(), vec![], 0),
                ("m".to_string(), vec!["*".to_string()], 0),
            ]
        );
    }

    #[test]
    fn rejects_a_syntax_error() {
        assert!(imports("import (\n").is_none());
    }
}
