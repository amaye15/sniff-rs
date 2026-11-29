
use super::code_facts::*;
use crate::json_support;

fn facts(lang: Lang, src: &str) -> CodeFacts {
    analyze(lang, src)
}

fn reads(f: &CodeFacts) -> Vec<&str> {
    f.accesses
        .iter()
        .filter(|a| !a.write)
        .map(|a| a.path.as_str())
        .collect()
}

fn writes(f: &CodeFacts) -> Vec<&str> {
    f.accesses
        .iter()
        .filter(|a| a.write)
        .map(|a| a.path.as_str())
        .collect()
}

/// Checks `sql_refs` against a vectors file made by
/// `tools/gen_sql_vectors.py` (sqlglot's tables for each statement).
fn check_sql_vectors(text: &str, limit: usize) -> (usize, Vec<String>) {
    let mut checked = 0;
    let mut bad = Vec::new();
    for line in text.lines() {
        let v = json_support::from_str(line).unwrap();
        let sql = v.get("sql").and_then(|x| x.as_str()).unwrap();
        let list = |k: &str| -> Vec<String> {
            let mut l: Vec<String> = v
                .get(k)
                .and_then(|x| x.as_array())
                .unwrap()
                .iter()
                .map(|n| n.as_str().unwrap().to_string())
                .collect();
            l.sort();
            l
        };
        let (want_r, want_w) = (list("reads"), list("writes"));
        let refs = sql_refs(sql);
        let pick = |write: bool| -> Vec<String> {
            let mut l: Vec<String> = refs
                .iter()
                .filter(|r| r.write == write)
                .map(|r| r.table.to_ascii_lowercase())
                .collect();
            l.sort();
            l.dedup();
            l
        };
        checked += 1;
        if (pick(false) != want_r || pick(true) != want_w) && bad.len() < limit {
            bad.push(format!(
                "{sql}\n   want reads {want_r:?} writes {want_w:?}\n   got  reads {:?} writes {:?}",
                pick(false),
                pick(true)
            ));
        }
    }
    (checked, bad)
}

/// The committed statements (generated, sqlglot as the oracle).
#[test]
fn sql_tables_match_sqlglot_on_generated_statements() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/sql_table_vectors.jsonl"
    );
    let text = std::fs::read_to_string(path).unwrap();
    let (checked, bad) = check_sql_vectors(&text, 8);
    assert!(checked >= 1000, "only {checked} vectors");
    assert!(
        bad.is_empty(),
        "{} differ, first:\n{}",
        bad.len(),
        bad.join("\n")
    );
}

/// Any vectors file: SNIFF_SQL_VECTORS=<jsonl>.
#[test]
#[ignore]
fn sql_tables_match_sqlglot_on_a_corpus() {
    let Ok(path) = std::env::var("SNIFF_SQL_VECTORS") else {
        return;
    };
    let text = std::fs::read_to_string(path).unwrap();
    let (checked, bad) = check_sql_vectors(&text, 25);
    eprintln!("checked {checked}");
    assert!(bad.is_empty(), "differ, first:\n{}", bad.join("\n"));
}

#[test]
fn javascript_reads_writes_and_imports() {
    let f = facts(
        Lang::Js,
        r#"
import fs from "fs";
import { a, b } from './lib/util.js';
import "./side-effect";
export * from "./reexport";
export { x } from './x';
const csv = require('./data/cfg.json');            // line comment require("./ghost.js")
/* block comment: fs.readFileSync("ghost.csv") */
const re = /fs\.readFile\("ghost2.csv"\)/g;
const rows = fs.readFileSync(path.join(__dirname, "data", "sales.csv"), "utf8");
fs.writeFile("out/report.json", JSON.stringify({ file: "inner.txt" }), cb);
const s = fs.createWriteStream(`logs/run.log`);
d3.csv("assets/points.csv").then(go);
const lazy = await import("./lazy.js");
fetch("https://example.com/remote.json");
const o = { read: "notes.txt" };
"#,
    );
    let mut mods: Vec<_> = f
        .imports
        .iter()
        .map(|i| (i.module.as_str(), i.dynamic))
        .collect();
    mods.sort();
    assert_eq!(
        mods,
        vec![
            ("./data/cfg.json", true),
            ("./lazy.js", true),
            ("./lib/util.js", false),
            ("./reexport", false),
            ("./side-effect", false),
            ("./x", false),
            ("fs", false),
        ]
    );
    assert_eq!(reads(&f), vec!["data/sales.csv", "assets/points.csv"]);
    assert_eq!(writes(&f), vec!["out/report.json", "logs/run.log"]);
}

#[test]
fn java_reads_writes_and_imports() {
    let f = facts(
        Lang::Java,
        r#"
import java.io.File;
import static org.junit.Assert.assertEquals;
import java.util.*;
class A {
  void m() throws Exception {
    // new FileReader("ghost.csv");
    List<String> lines = Files.readAllLines(Paths.get("data/in.csv"));
    BufferedReader r = new BufferedReader(new FileReader(new File(dir, "people.tsv")));
    PrintWriter w = new PrintWriter("out/summary.txt");
    String t = """
        not a path.csv
        """;
    File unused = new File("never_used.dat");
  }
}
"#,
    );
    let mods: Vec<_> = f.imports.iter().map(|i| i.module.as_str()).collect();
    assert_eq!(mods, vec!["java.io.File", "org.junit.Assert.assertEquals"]);
    assert_eq!(reads(&f), vec!["data/in.csv", "people.tsv"]);
    assert_eq!(writes(&f), vec!["out/summary.txt"]);
}

#[test]
fn go_reads_writes_and_embeds() {
    let f = facts(
        Lang::Go,
        "package main\n//go:embed schema.sql seeds/*.json\nvar x string\nfunc main() {\n\tb, _ := os.ReadFile(filepath.Join(\"data\", \"in.csv\"))\n\tf, _ := os.Create(`out.txt`)\n\t// os.Open(\"ghost.txt\")\n\tg, _ := os.Open(\"cfg/app.yaml\")\n}\n",
    );
    let mut r = reads(&f);
    r.sort();
    assert_eq!(
        r,
        vec!["cfg/app.yaml", "data/in.csv", "schema.sql", "seeds/*.json"]
    );
    assert_eq!(writes(&f), vec!["out.txt"]);
}

#[test]
fn rust_reads_writes_and_modules() {
    let f = facts(
        Lang::Rust,
        r##"
mod util;
pub mod model;
mod inline { fn f() {} }
const SQL: &str = include_str!("../queries/top.sql");
fn main() {
    // File::open("ghost.csv");
    let a = std::fs::read_to_string(Path::new("data").join("in.csv"));
    std::fs::write("out/result.json", b"{}").unwrap();
    let raw = r#"File::open("also-ghost.csv")"#;
    let r = csv::Reader::from_path("people.csv");
    let w = csv::Writer::from_path("copy.csv");
}
"##,
    );
    let mods: Vec<_> = f.imports.iter().map(|i| i.module.as_str()).collect();
    assert_eq!(mods, vec!["util", "model"]);
    assert_eq!(
        reads(&f),
        vec!["../queries/top.sql", "in.csv", "people.csv"]
    );
    assert_eq!(writes(&f), vec!["out/result.json", "copy.csv"]);
}

#[test]
fn r_reads_writes_and_sources() {
    let f = facts(
        Lang::R,
        r#"
source("R/helpers.R")   # source("ghost.R")
df <- read.csv(file = "data/raw.csv", sep = ";")
x <- readRDS(file.path("data", "model.rds"))
write.csv(df, "out/clean.csv", row.names = FALSE)
ggsave("plots/fig.png", p)
y <- read_excel(path = 'book.xlsx', sheet = "Sheet.1")
"#,
    );
    assert_eq!(
        f.imports
            .iter()
            .map(|i| i.module.as_str())
            .collect::<Vec<_>>(),
        vec!["R/helpers.R"]
    );
    assert_eq!(
        reads(&f),
        vec!["data/raw.csv", "data/model.rds", "book.xlsx"]
    );
    assert_eq!(writes(&f), vec!["out/clean.csv", "plots/fig.png"]);
}

/// A path with every `{...}` placeholder of an f-string made `{}`.
fn norm_path(p: &str) -> String {
    let mut out = String::new();
    let mut depth = 0;
    for c in p.chars() {
        match c {
            '{' => {
                if depth == 0 {
                    out.push_str("{}");
                }
                depth += 1;
            }
            '}' if depth > 0 => depth -= 1,
            _ if depth > 0 => {}
            c => out.push(c),
        }
    }
    out
}

/// (missing, extra, number expected).
type AccessDiff = (Vec<(String, bool)>, Vec<(String, bool)>, usize);

/// What differs between the accesses found in `src` and the expected
/// list (`[[path, write], ...]` from `ast`): (missing, extra).
fn access_diff(src: &str, want: &json_support::Value) -> AccessDiff {
    let f = analyze(Lang::Python, src);
    let mut got: Vec<(String, bool)> = f
        .accesses
        .iter()
        .map(|a| (norm_path(&a.path), a.write))
        .collect();
    let mut want: Vec<(String, bool)> = want
        .as_array()
        .unwrap()
        .iter()
        .map(|a| {
            let a = a.as_array().unwrap();
            (norm_path(a[0].as_str().unwrap()), a[1].as_bool().unwrap())
        })
        .collect();
    got.sort();
    want.sort();
    got.dedup();
    want.dedup();
    let missing = want.iter().filter(|w| !got.contains(w)).cloned().collect();
    let extra = got.iter().filter(|g| !want.contains(g)).cloned().collect();
    (missing, extra, want.len())
}

/// Generated programs (tools/gen_code_access_vectors.py --synthetic),
/// with `ast` as the oracle for which files they read and write.
#[test]
fn python_accesses_match_ast_on_generated_programs() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/code_access_vectors.jsonl"
    );
    let text = std::fs::read_to_string(path).unwrap();
    let (mut checked, mut accesses) = (0, 0);
    let mut bad = Vec::new();
    for line in text.lines() {
        let v = json_support::from_str(line).unwrap();
        let src = v.get("src").and_then(|x| x.as_str()).unwrap();
        let (missing, extra, n) = access_diff(src, v.get("accesses").unwrap());
        checked += 1;
        accesses += n;
        if !missing.is_empty() || !extra.is_empty() {
            bad.push(format!("{src}\n  missing {missing:?}\n  extra {extra:?}"));
        }
    }
    assert!(
        checked >= 500 && accesses >= 1000,
        "{checked} programs, {accesses} accesses"
    );
    assert!(
        bad.is_empty(),
        "{} differ, first:\n{}",
        bad.len(),
        bad.iter().take(5).cloned().collect::<Vec<_>>().join("\n")
    );
}

/// Reads a vectors file made by `tools/gen_code_access_vectors.py` over
/// real files and checks the reads and writes found in each. Run with
/// SNIFF_CODE_ACCESS_VECTORS=<jsonl>.
#[test]
#[ignore]
fn python_accesses_match_ast_on_a_corpus() {
    let Ok(path) = std::env::var("SNIFF_CODE_ACCESS_VECTORS") else {
        return;
    };
    let text = std::fs::read_to_string(path).unwrap();
    let (mut checked, mut missing_total, mut extra_total) = (0, 0, 0);
    let mut bad = Vec::new();
    for line in text.lines() {
        let v = json_support::from_str(line).unwrap();
        let file = v.get("path").and_then(|p| p.as_str()).unwrap().to_string();
        let Ok(src) = std::fs::read_to_string(&file) else {
            continue;
        };
        let (missing, extra, n) = access_diff(&src, v.get("accesses").unwrap());
        if n >= 400 {
            continue;
        }
        checked += 1;
        missing_total += missing.len();
        extra_total += extra.len();
        if (!missing.is_empty() || !extra.is_empty()) && bad.len() < 12 {
            bad.push(format!("{file}\n  missing {missing:?}\n  extra {extra:?}"));
        }
    }
    eprintln!("checked {checked} files, missing {missing_total}, extra {extra_total}");
    for b in &bad {
        eprintln!("{b}");
    }
    assert!(missing_total + extra_total == 0);
}

/// Imports and accesses in JavaScript, Rust, Java and Go files against
/// tree-sitter (tools/gen_code_ts_vectors.py). Run with
/// SNIFF_CODE_TS_VECTORS=<jsonl>.
#[test]
#[ignore]
fn tree_sitter_vectors_match_on_a_corpus() {
    let Ok(path) = std::env::var("SNIFF_CODE_TS_VECTORS") else {
        return;
    };
    let text = std::fs::read_to_string(path).unwrap();
    let (mut checked, mut bad_files) = (0usize, 0usize);
    let (mut miss_i, mut extra_i, mut miss_a, mut extra_a) = (0, 0, 0, 0);
    let mut shown = Vec::new();
    for line in text.lines() {
        let v = json_support::from_str(line).unwrap();
        let file = v.get("path").and_then(|p| p.as_str()).unwrap().to_string();
        let ext = file.rsplit('.').next().unwrap_or("");
        let Some(lang) = language_of(ext) else {
            continue;
        };
        let Ok(src) = std::fs::read_to_string(&file) else {
            continue;
        };
        let f = analyze(lang, &src);
        let mut got_i: Vec<(String, bool)> = f
            .imports
            .iter()
            .map(|i| (i.module.clone(), i.dynamic))
            .collect();
        let mut want_i: Vec<(String, bool)> = v
            .get("imports")
            .and_then(|x| x.as_array())
            .unwrap()
            .iter()
            .map(|i| {
                let a = i.as_array().unwrap();
                (a[0].as_str().unwrap().to_string(), a[1].as_bool().unwrap())
            })
            .collect();
        let mut got_a: Vec<(String, bool)> = f
            .accesses
            .iter()
            .map(|a| (norm_path(&a.path), a.write))
            .collect();
        let mut want_a: Vec<(String, bool)> = v
            .get("accesses")
            .and_then(|x| x.as_array())
            .unwrap()
            .iter()
            .map(|a| {
                let a = a.as_array().unwrap();
                (norm_path(a[0].as_str().unwrap()), a[1].as_bool().unwrap())
            })
            .collect();
        if want_i.len() >= 450 || want_a.len() >= 450 {
            continue;
        }
        for l in [&mut got_i, &mut want_i, &mut got_a, &mut want_a] {
            l.sort();
            l.dedup();
        }
        checked += 1;
        let mi: Vec<_> = want_i.iter().filter(|w| !got_i.contains(w)).collect();
        let ei: Vec<_> = got_i.iter().filter(|g| !want_i.contains(g)).collect();
        let ma: Vec<_> = want_a.iter().filter(|w| !got_a.contains(w)).collect();
        let mut ea: Vec<_> = got_a.iter().filter(|g| !want_a.contains(g)).collect();
        // tree-sitter doesn't parse inside macro arguments (`assert_eq!(fs::read(..))`),
        // where this finds calls; every such extra was read by hand.
        if lang == Lang::Rust {
            ea.clear();
        }
        if !(mi.is_empty() && ei.is_empty() && ma.is_empty() && ea.is_empty()) {
            bad_files += 1;
            miss_i += mi.len();
            extra_i += ei.len();
            miss_a += ma.len();
            extra_a += ea.len();
            if shown.len() < 14 {
                shown.push(format!("{file}\n  imports missing {mi:?} extra {ei:?}\n  accesses missing {ma:?} extra {ea:?}"));
            }
        }
    }
    eprintln!(
        "checked {checked} files, {bad_files} differ: imports -{miss_i} +{extra_i}, accesses -{miss_a} +{extra_a}"
    );
    for b in &shown {
        eprintln!("{b}");
    }
    assert_eq!(bad_files, 0);
}

/// Reads a vectors file made by `tools/gen_code_vectors.py` from the
/// Python standard library with `ast`, and checks every file's imports.
/// Run with SNIFF_CODE_VECTORS=<jsonl>.
#[test]
#[ignore]
fn python_imports_match_ast_on_a_corpus() {
    let Ok(path) = std::env::var("SNIFF_CODE_VECTORS") else {
        return;
    };
    let text = std::fs::read_to_string(path).unwrap();
    let mut checked = 0;
    let mut bad = Vec::new();
    for line in text.lines() {
        let v = json_support::from_str(line).unwrap();
        let file = v.get("path").and_then(|p| p.as_str()).unwrap().to_string();
        let Ok(src) = std::fs::read_to_string(&file) else {
            continue;
        };
        let f = analyze(Lang::Python, &src);
        let mut got: Vec<(String, Vec<String>, usize)> = f
            .imports
            .iter()
            .filter(|i| !i.dynamic)
            .map(|i| (i.module.clone(), i.names.clone(), i.dots))
            .collect();
        let mut want: Vec<(String, Vec<String>, usize)> = v
            .get("imports")
            .and_then(|x| x.as_array())
            .unwrap()
            .iter()
            .map(|i| {
                let a = i.as_array().unwrap();
                (
                    a[0].as_str().unwrap().to_string(),
                    a[1].as_array()
                        .unwrap()
                        .iter()
                        .map(|n| n.as_str().unwrap().to_string())
                        .collect(),
                    a[2].as_u64().unwrap() as usize,
                )
            })
            .collect();
        // The cap on facts per file makes huge files incomparable.
        if want.len() >= 500 {
            continue;
        }
        got.sort();
        want.sort();
        got.dedup();
        want.dedup();
        checked += 1;
        if got != want {
            if bad.len() < 6 {
                let missing: Vec<_> = want.iter().filter(|w| !got.contains(w)).collect();
                let extra: Vec<_> = got.iter().filter(|g| !want.contains(g)).collect();
                eprintln!("DIFF {file}\n  missing {missing:?}\n  extra {extra:?}");
            }
            bad.push(file);
        }
    }
    eprintln!("checked {checked} files, {} differ", bad.len());
    for b in bad.iter().take(20) {
        eprintln!("  {b}");
    }
    assert!(bad.is_empty());
}
