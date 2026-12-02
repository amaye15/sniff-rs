//! `uses-column-check`: the `uses_column` links of `sniff-rs graph --columns`
//! against `sqlparser`.
//!
//!   oracles uses-column-check [--bin PATH] [--seeds N] [--break]
//!
//! Writes CSV tables and `.sql` files of random queries over them;
//! `sqlparser` (PostgreSQL dialect) says which column names each file's
//! statements reference, and the graph must link the file to exactly those
//! that are columns of the tables it reads or writes (generic names like `id`
//! and `name` have no node). The tables are the ones of `columns-check`. The
//! old script asked `sqlglot`. The draws follow Python's `random.Random(seed)`.

use std::collections::{BTreeMap, BTreeSet};
use std::ops::ControlFlow;

use sqlparser::ast::{Expr, ObjectName, ObjectNamePart, Visit, Visitor};
use sqlparser::dialect::PostgreSqlDialect;
use sqlparser::parser::Parser;

use crate::columns_check::{canon, generic, make};
use crate::common::{graph_to_dir, items, parse_opts, text, verdict, write};
use crate::pyrandom::PyRandom;
use crate::sniff::Scratch;

/// Random queries over `tables` (a table name and the columns it may use).
fn queries(tables: &BTreeMap<String, BTreeSet<String>>, rng: &mut PyRandom) -> Vec<String> {
    let mut out = Vec::new();
    let all: Vec<&String> = tables.keys().collect();
    for _ in 0..rng.randint(1, 3) {
        let k = rng.randint(1, all.len().min(3));
        let names: Vec<String> = rng.sample(&all, k).into_iter().cloned().collect();
        let mut cols: Vec<(String, String)> = Vec::new();
        for t in &names {
            let sorted: Vec<&String> = tables[t].iter().collect();
            let k = sorted.len().min(rng.randint(1, 3));
            for c in rng.sample(&sorted, k) {
                cols.push((t.clone(), c.clone()));
            }
        }
        let sel: Vec<String> = cols
            .iter()
            .map(|(t, c)| {
                if rng.random() < 0.5 {
                    format!("{t}.{c}")
                } else {
                    c.clone()
                }
            })
            .collect();
        let first_col = |t: &String| tables[t].iter().next().cloned().unwrap_or_default();
        let mut sql = format!("SELECT {} FROM {}", sel.join(", "), names[0]);
        for t in &names[1..] {
            let kind = rng.choice(&["JOIN", "LEFT JOIN"]);
            sql.push_str(&format!(
                " {kind} {t} ON {}.{} = {t}.{}",
                names[0],
                first_col(&names[0]),
                first_col(t)
            ));
        }
        if rng.random() < 0.5 {
            let (_, c) = rng.choice(&cols);
            sql.push_str(&format!(" WHERE {c} IS NOT NULL"));
        }
        if rng.random() < 0.3 {
            let sorted: Vec<&String> = tables[&names[0]].iter().collect();
            let c = rng.choice(&sorted);
            sql = format!("-- note: {c} is not used here\n{sql}");
        }
        out.push(format!("{sql};"));
    }
    out
}

#[derive(Default)]
struct Used {
    columns: BTreeSet<String>,
    tables: BTreeSet<String>,
}

impl Visitor for Used {
    type Break = ();

    fn pre_visit_expr(&mut self, expr: &Expr) -> ControlFlow<()> {
        match expr {
            Expr::Identifier(i) => {
                self.columns.insert(canon(&i.value));
            }
            Expr::CompoundIdentifier(parts) => {
                if let Some(last) = parts.last() {
                    self.columns.insert(canon(&last.value));
                }
            }
            _ => {}
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_relation(&mut self, name: &ObjectName) -> ControlFlow<()> {
        if let Some(ObjectNamePart::Identifier(i)) = name.0.last() {
            self.tables.insert(i.value.clone());
        }
        ControlFlow::Continue(())
    }
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["seeds"])?;
    let seeds = opts.num("seeds", 15)?;
    let scratch = Scratch::new("uses-column")?;
    let (mut bad, mut total) = (0, 0);
    for seed in 1..=seeds as u32 {
        let mut rng = PyRandom::new(seed);
        let folder = scratch.0.join(format!("in{seed}"));
        std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        make(&folder, &mut rng)?;
        let mut names: Vec<String> = std::fs::read_dir(&folder)
            .map_err(|e| e.to_string())?
            .flatten()
            .filter_map(|e| {
                e.file_name()
                    .to_str()?
                    .strip_suffix(".csv")
                    .map(String::from)
            })
            .collect();
        names.sort();
        // Canonical column names of each table, with the way the table spells them.
        let mut spelled: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
        for n in &names {
            let header = std::fs::read_to_string(folder.join(format!("{n}.csv")))
                .map_err(|e| e.to_string())?;
            let first = header.lines().next().unwrap_or("").trim();
            spelled.insert(n.clone(), first.split(',').map(canon).collect());
        }
        // SQL can only use plain identifiers: keep tables whose names are.
        let is_identifier = |c: &str| {
            let mut cs = c.chars();
            cs.next().is_some_and(|f| f.is_alphabetic() || f == '_')
                && cs.all(|ch| ch.is_alphanumeric() || ch == '_')
        };
        let simple: BTreeMap<String, BTreeSet<String>> = spelled
            .iter()
            .map(|(n, cs)| {
                (
                    n.clone(),
                    cs.iter()
                        .filter(|c| is_identifier(c) && !generic(c))
                        .cloned()
                        .collect(),
                )
            })
            .filter(|(_, cs): &(String, BTreeSet<String>)| !cs.is_empty())
            .collect();
        let simple_names: Vec<&String> = simple.keys().collect();
        for i in 0..rng.randint(2, 5) {
            let k = simple_names.len().min(rng.randint(1, 4));
            let chosen: BTreeMap<String, BTreeSet<String>> = rng
                .sample(&simple_names, k)
                .into_iter()
                .map(|n| (n.clone(), simple[n].clone()))
                .collect();
            write(
                &folder.join(format!("q{i}.sql")),
                queries(&chosen, &mut rng).join("\n") + "\n",
            )?;
        }
        let out = scratch.0.join(format!("out{seed}"));
        let g = match graph_to_dir(&opts.bin, &folder, &out, &["--columns"]) {
            Ok(g) => g,
            Err(e) => {
                println!("{seed} failed: {e}");
                bad += 1;
                continue;
            }
        };
        let got: BTreeSet<(String, String)> = items(&g, "links")
            .iter()
            .filter(|l| text(l, "relation") == "uses_column")
            .map(|l| {
                (
                    text(l, "source").to_string(),
                    text(l, "target").trim_start_matches("column:").to_string(),
                )
            })
            .collect();
        let mut want: BTreeSet<(String, String)> = BTreeSet::new();
        for i in 0..10 {
            let file = format!("q{i}.sql");
            let Ok(sql) = std::fs::read_to_string(folder.join(&file)) else {
                continue;
            };
            let statements = Parser::parse_sql(&PostgreSqlDialect {}, &sql)
                .map_err(|e| format!("seed {seed} {file}: sqlparser: {e}"))?;
            let mut used = Used::default();
            for s in &statements {
                let _ = s.visit(&mut used);
            }
            let mut have: BTreeSet<&String> = BTreeSet::new();
            for t in &used.tables {
                if let Some(cols) = spelled.get(t) {
                    have.extend(cols);
                }
            }
            for c in used.columns.iter().filter(|c| have.contains(c)) {
                if !generic(c) {
                    want.insert((file.clone(), c.clone()));
                }
            }
        }
        if opts.broken {
            want.insert(("q0.sql".to_string(), "no_such_column".to_string()));
        }
        total += want.len();
        if got != want {
            bad += 1;
            println!(
                "seed {seed}: missing {:?} extra {:?}",
                want.difference(&got).take(4).collect::<Vec<_>>(),
                got.difference(&want).take(4).collect::<Vec<_>>()
            );
        } else {
            println!("seed {seed}: ok ({} uses_column links)", want.len());
        }
    }
    println!("total expected links {total}");
    verdict(bad, "seed(s) differ")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn used(sql: &str) -> Used {
        let mut u = Used::default();
        for s in Parser::parse_sql(&PostgreSqlDialect {}, sql).unwrap() {
            let _ = s.visit(&mut u);
        }
        u
    }

    #[test]
    fn columns_and_tables_of_a_query_are_found() {
        let u = used(
            "-- note: hidden_col is not used here\n\
             SELECT t00.customer_id, orderTotal FROM t00 LEFT JOIN t01 ON t00.sku_code = t01.sku_code WHERE ship_date IS NOT NULL;",
        );
        let cols: Vec<&str> = u.columns.iter().map(String::as_str).collect();
        assert_eq!(
            cols,
            ["customer_id", "order_total", "ship_date", "sku_code"]
        );
        let tables: Vec<&str> = u.tables.iter().map(String::as_str).collect();
        assert_eq!(tables, ["t00", "t01"]);
    }
}
