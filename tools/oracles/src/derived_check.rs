//! `derived-check`: the `derived_from` links that `sniff-rs graph` makes from
//! SQL and Python.
//!
//!   oracles derived-check [--bin PATH] [--folders N] [--break]
//!
//! Each folder holds CSV files and random scripts: SQL files of one to four
//! statements (CREATE TABLE ... AS SELECT with joins and CTEs, INSERT INTO ...
//! SELECT, plain SELECTs) and Python files that read some CSVs and write
//! others. What a statement writes was made from what that same statement
//! reads (`sqlparser` says which tables are which, through
//! `sql_vectors::analyze`); a Python script's outputs come from all of its
//! inputs (the Ruff parser says which calls are which). The links in the
//! graph must be exactly those pairs. The old script asked `sqlglot` and
//! Python's `ast`. The draws follow Python's `random.Random(seed)`.

use std::collections::BTreeSet;

use ruff_python_ast::Expr;
use ruff_python_ast::visitor::source_order::{SourceOrderVisitor, walk_expr};

use crate::common::{graph_json, items, parse_opts, text, verdict, write};
use crate::pyrandom::PyRandom;
use crate::sniff::Scratch;

const NAMES: [&str; 12] = [
    "orders",
    "customers",
    "sales",
    "refunds",
    "regions",
    "products",
    "stock",
    "returns",
    "visits",
    "events",
    "users",
    "tickets",
];

fn sql_script(rng: &mut PyRandom, tables: &[&str]) -> String {
    let mut stmts = Vec::new();
    for _ in 0..rng.randint(1, 4) {
        let pick = rng.sample(tables, 3);
        let (a, b, c) = (pick[0], pick[1], pick[2]);
        stmts.push(match rng.randint(0, 5) {
            0 => format!("CREATE TABLE out_{c} AS SELECT x.id, y.v FROM {a} x JOIN {b} y ON x.id = y.id;"),
            1 => format!("INSERT INTO out_{c} SELECT * FROM {a} WHERE id IN (SELECT id FROM {b});"),
            2 => format!("SELECT * FROM {a} UNION ALL SELECT * FROM {b};"),
            3 => format!("CREATE TABLE out_{c} AS WITH t AS (SELECT * FROM {a}) SELECT * FROM t JOIN {b} USING (id);"),
            4 => format!("CREATE VIEW out_{c} AS SELECT * FROM {a};"),
            _ => format!("DELETE FROM out_{c} WHERE id IN (SELECT id FROM {a});"),
        });
    }
    stmts.join("\n") + "\n"
}

/// `(written, read)` pairs: what a CREATE or INSERT writes comes from every
/// table that the same statement reads.
fn sql_truth(script: &str) -> Result<BTreeSet<(String, String)>, String> {
    let mut pairs = BTreeSet::new();
    for stmt in script.lines().filter(|l| !l.trim().is_empty()) {
        if !(stmt.starts_with("CREATE") || stmt.starts_with("INSERT")) {
            continue;
        }
        let (reads, writes) = crate::sql_vectors::analyze(stmt)
            .ok_or_else(|| format!("sqlparser cannot read {stmt:?}"))?;
        for w in &writes {
            for r in &reads {
                pairs.insert((w.to_lowercase(), r.to_lowercase()));
            }
        }
    }
    Ok(pairs)
}

fn py_script(rng: &mut PyRandom, tables: &[&str]) -> String {
    let count = rng.randint(1, 3);
    let ins = rng.sample(tables, count);
    let rest: Vec<&str> = tables
        .iter()
        .copied()
        .filter(|t| !ins.contains(t))
        .collect();
    let count = rng.randint(1, 2);
    let outs = rng.sample(&rest, count);
    let mut lines = vec!["import pandas as pd".to_string()];
    for (i, t) in ins.iter().enumerate() {
        lines.push(format!("d{i} = pd.read_csv(\"{t}.csv\")"));
    }
    for t in &outs {
        lines.push(format!("d0.to_csv(\"pyout_{t}.csv\")"));
    }
    lines.join("\n") + "\n"
}

#[derive(Default)]
struct Calls {
    reads: BTreeSet<String>,
    writes: BTreeSet<String>,
}

impl<'a> SourceOrderVisitor<'a> for Calls {
    fn visit_expr(&mut self, expr: &'a Expr) {
        if let Expr::Call(call) = expr
            && let Expr::Attribute(attr) = &*call.func
            && let Some(Expr::StringLiteral(s)) = call.arguments.args.first()
        {
            let value = s.value.to_str();
            let name = value.strip_suffix(".csv").unwrap_or(value).to_string();
            match attr.attr.as_str() {
                "read_csv" => {
                    self.reads.insert(name);
                }
                "to_csv" => {
                    self.writes.insert(name);
                }
                _ => {}
            }
        }
        walk_expr(self, expr);
    }
}

fn py_truth(script: &str) -> Result<BTreeSet<(String, String)>, String> {
    let parsed = ruff_python_parser::parse_module(script).map_err(|e| e.to_string())?;
    let mut calls = Calls::default();
    for stmt in &parsed.syntax().body {
        ruff_python_ast::visitor::source_order::walk_stmt(&mut calls, stmt);
    }
    let mut pairs = BTreeSet::new();
    for w in &calls.writes {
        for r in &calls.reads {
            pairs.insert((w.clone(), r.clone()));
        }
    }
    Ok(pairs)
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["folders"])?;
    let folders = opts.num("folders", 60)?;
    let scratch = Scratch::new("derived")?;
    let (mut bad, mut total) = (0, 0);
    for seed in 0..folders as u32 {
        let mut rng = PyRandom::new(seed);
        let d = scratch.0.join(format!("f{seed}"));
        std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
        let count = rng.randint(6, 10);
        let tables = rng.sample(&NAMES, count);
        for t in &tables {
            write(&d.join(format!("{t}.csv")), "id,v\n1,a\n2,b\n")?;
        }
        let mut want: BTreeSet<(String, String)> = BTreeSet::new();
        for i in 0..rng.randint(1, 3) {
            let s = sql_script(&mut rng, &tables);
            write(&d.join(format!("q{i}.sql")), &s)?;
            want.extend(sql_truth(&s)?);
        }
        for i in 0..rng.randint(0, 2) {
            let s = py_script(&mut rng, &tables);
            write(&d.join(format!("p{i}.py")), &s)?;
            want.extend(py_truth(&s)?);
        }
        let doc = graph_json(&opts.bin, &d, &[])?;
        let label = |id: &str| -> String {
            items(&doc, "nodes")
                .iter()
                .find(|n| text(n, "id") == id)
                .map(|n| text(n, "label").to_lowercase())
                .unwrap_or_default()
        };
        let strip = |s: String| s.strip_suffix(".csv").map(String::from).unwrap_or(s);
        let got: BTreeSet<(String, String)> = items(&doc, "links")
            .iter()
            .filter(|l| text(l, "relation") == "derived_from")
            .map(|l| {
                (
                    strip(label(text(l, "source"))),
                    strip(label(text(l, "target"))),
                )
            })
            .collect();
        // A written table nobody else names is not a node (one script alone
        // makes no phantom), so only pairs whose both ends are nodes can be
        // compared.
        let ends: BTreeSet<String> = items(&doc, "nodes")
            .iter()
            .map(|n| strip(text(n, "label").to_lowercase()))
            .collect();
        let mut want: BTreeSet<(String, String)> = want
            .into_iter()
            .filter(|(w, r)| ends.contains(w) && ends.contains(r))
            .collect();
        if opts.broken && seed == 0 {
            want.insert(("orders".to_string(), "orders_nobody_read".to_string()));
        }
        total += want.len();
        if got != want {
            bad += 1;
            println!(
                "DIFF seed {seed}: missing {:?} extra {:?}",
                want.difference(&got).collect::<Vec<_>>(),
                got.difference(&want).collect::<Vec<_>>()
            );
        }
    }
    println!(
        "{} ({folders} folders, {total} derived pairs)",
        if bad == 0 {
            "ok".to_string()
        } else {
            format!("{bad} differ")
        }
    );
    verdict(bad, "folder(s) differ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn pairs(v: &[(&str, &str)]) -> BTreeSet<(String, String)> {
        v.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    #[test]
    fn a_statement_writes_from_what_it_reads_and_a_cte_is_no_table() {
        let script = "CREATE TABLE out_c AS SELECT x.id, y.v FROM a x JOIN b y ON x.id = y.id;\n\
                      INSERT INTO out_d SELECT * FROM a WHERE id IN (SELECT id FROM b);\n\
                      CREATE TABLE out_e AS WITH t AS (SELECT * FROM a) SELECT * FROM t JOIN b USING (id);\n\
                      CREATE VIEW out_f AS SELECT * FROM a;\n\
                      SELECT * FROM a UNION ALL SELECT * FROM b;\n\
                      DELETE FROM out_g WHERE id IN (SELECT id FROM a);\n";
        let want = pairs(&[
            ("out_c", "a"),
            ("out_c", "b"),
            ("out_d", "a"),
            ("out_d", "b"),
            ("out_e", "a"),
            ("out_e", "b"),
            ("out_f", "a"),
        ]);
        assert_eq!(sql_truth(script).unwrap(), want);
    }

    #[test]
    fn a_python_script_writes_from_all_it_reads() {
        let script = "import pandas as pd\nd0 = pd.read_csv(\"orders.csv\")\nd1 = pd.read_csv(\"users.csv\")\nd0.to_csv(\"pyout_sales.csv\")\n";
        assert_eq!(
            py_truth(script).unwrap(),
            pairs(&[("pyout_sales", "orders"), ("pyout_sales", "users")])
        );
    }

    #[test]
    fn the_scripts_the_generator_writes_parse() {
        let mut rng = PyRandom::new(1);
        for _ in 0..20 {
            let tables = rng.sample(&NAMES, 8);
            assert!(sql_truth(&sql_script(&mut rng, &tables)).is_ok());
            assert!(py_truth(&py_script(&mut rng, &tables)).is_ok());
        }
    }
}
