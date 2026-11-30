//! `sql-vectors`: `tests/fixtures/sql_table_vectors.jsonl`.
//!
//! SQL statements with the tables that `sqlparser` says they read and write,
//! one JSON line each, for the `code_facts` SQL test. The old script took
//! the tables from Python's `sqlglot` and drew its statements from Python's
//! `random` module. This port draws the same statements (see `pyrandom`).
//!
//!   oracles sql-vectors generate OUT.jsonl
//!   oracles sql-vectors compare tests/fixtures/sql_table_vectors.jsonl
//!
//! Each line: `{"sql": ..., "reads": [...], "writes": [...]}` (names
//! lower-cased, dotted, sorted). A statement that `sqlparser` cannot parse is
//! dropped, as the old script dropped statements that `sqlglot` could not.
//!
//! What counts (the rules of the old script, kept):
//! - only a query, INSERT, UPDATE, DELETE, CREATE TABLE or VIEW, DROP TABLE
//!   or VIEW, ALTER TABLE, MERGE and TRUNCATE read or write data;
//! - the target of a statement is a write, and so is `SELECT ... INTO t`;
//! - each other table is a read, unless it is the name of a CTE;
//! - a function in FROM (`generate_series(1, 10)`) is not a table.

use std::collections::BTreeSet;
use std::ops::ControlFlow;

use sqlparser::ast::{
    Expr, FromTable, ObjectName, ObjectNamePart, ObjectType, Query, SetExpr, Statement,
    TableFactor, TableObject, Visit, Visitor,
};
use sqlparser::dialect::{MySqlDialect, PostgreSqlDialect};
use sqlparser::parser::Parser;

use crate::pyjson::J;
use crate::pyrandom::PyRandom;

fn name_of(n: &ObjectName) -> String {
    n.0.iter()
        .filter_map(|p| match p {
            ObjectNamePart::Identifier(i) => Some(i.value.clone()),
            _ => None,
        })
        .collect::<Vec<_>>()
        .join(".")
        .to_lowercase()
}

/// Collects, for one statement, every relation name in order, the names of
/// the CTEs, and nothing for a table function.
#[derive(Default)]
struct Walk {
    relations: Vec<String>,
    ctes: BTreeSet<String>,
    skip_next_relation: bool,
}

impl Visitor for Walk {
    type Break = ();

    fn pre_visit_query(&mut self, q: &Query) -> ControlFlow<()> {
        if let Some(with) = &q.with {
            for cte in &with.cte_tables {
                self.ctes.insert(cte.alias.name.value.to_lowercase());
            }
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_table_factor(&mut self, tf: &TableFactor) -> ControlFlow<()> {
        if let TableFactor::Table { args: Some(_), .. } = tf {
            self.skip_next_relation = true;
        }
        ControlFlow::Continue(())
    }

    fn pre_visit_relation(&mut self, name: &ObjectName) -> ControlFlow<()> {
        if self.skip_next_relation {
            self.skip_next_relation = false;
        } else {
            self.relations.push(name_of(name));
        }
        ControlFlow::Continue(())
    }
}

fn factor_name(tf: &TableFactor) -> Option<String> {
    match tf {
        TableFactor::Table {
            name, args: None, ..
        } => Some(name_of(name)),
        _ => None,
    }
}

/// The tables that `SELECT ... INTO t` creates. They are not relations in
/// the `sqlparser` tree, so nothing is taken out of the reads for them.
fn into_target(set: &SetExpr, out: &mut Vec<String>) {
    match set {
        SetExpr::Select(s) => {
            for target in s.into.iter().flat_map(|into| &into.targets) {
                match target {
                    Expr::Identifier(i) => out.push(i.value.to_lowercase()),
                    Expr::CompoundIdentifier(parts) => out.push(
                        parts
                            .iter()
                            .map(|p| p.value.as_str())
                            .collect::<Vec<_>>()
                            .join(".")
                            .to_lowercase(),
                    ),
                    _ => {}
                }
            }
        }
        SetExpr::Query(q) => into_target(&q.body, out),
        SetExpr::SetOperation { left, right, .. } => {
            into_target(left, out);
            into_target(right, out);
        }
        _ => {}
    }
}

/// The names that a statement writes. Each one is also in `Walk::relations`
/// once, and the caller takes that occurrence out of the reads.
fn targets(stmt: &Statement) -> Vec<String> {
    let mut out = Vec::new();
    match stmt {
        Statement::Insert(i) => {
            if let TableObject::TableName(n) = &i.table {
                out.push(name_of(n));
            }
        }
        Statement::Update(u) => out.extend(factor_name(&u.table.relation)),
        Statement::Delete(d) => {
            if d.tables.is_empty() {
                let (FromTable::WithFromKeyword(from) | FromTable::WithoutKeyword(from)) = &d.from;
                if let Some(first) = from.first() {
                    out.extend(factor_name(&first.relation));
                }
            } else {
                out.extend(d.tables.iter().map(name_of));
            }
        }
        Statement::CreateTable(c) => out.push(name_of(&c.name)),
        Statement::CreateView(v) => out.push(name_of(&v.name)),
        Statement::Drop {
            object_type: ObjectType::Table | ObjectType::View,
            names,
            ..
        } => out.extend(names.iter().map(name_of)),
        Statement::AlterTable(a) => out.push(name_of(&a.name)),
        Statement::Truncate(t) => out.extend(t.table_names.iter().map(|t| name_of(&t.name))),
        Statement::Merge(m) => out.extend(factor_name(&m.table)),
        _ => {}
    }
    out
}

fn reads_data(stmt: &Statement) -> bool {
    match stmt {
        Statement::Query(_)
        | Statement::Insert(_)
        | Statement::Update(_)
        | Statement::Delete(_)
        | Statement::CreateTable(_)
        | Statement::CreateView(_)
        | Statement::AlterTable(_)
        | Statement::Merge(_)
        | Statement::Truncate(_) => true,
        Statement::Drop { object_type, .. } => {
            matches!(object_type, ObjectType::Table | ObjectType::View)
        }
        _ => false,
    }
}

/// The oracle: `(reads, writes)` of a statement, or `None` when `sqlparser`
/// cannot parse it. The dialect is MySQL when the text has a backtick.
pub fn analyze(sql: &str) -> Option<(Vec<String>, Vec<String>)> {
    let statements = if sql.contains('`') {
        Parser::parse_sql(&MySqlDialect {}, sql)
    } else {
        Parser::parse_sql(&PostgreSqlDialect {}, sql)
    }
    .ok()?;
    let (mut reads, mut writes) = (BTreeSet::new(), BTreeSet::new());
    for stmt in &statements {
        if !reads_data(stmt) {
            continue;
        }
        let mut walk = Walk::default();
        let _ = stmt.visit(&mut walk);
        let mut relations = walk.relations;
        for t in targets(stmt) {
            if let Some(i) = relations.iter().position(|r| *r == t) {
                relations.remove(i);
            }
            writes.insert(t);
        }
        if let Statement::Query(q) = stmt {
            let mut created = Vec::new();
            into_target(&q.body, &mut created);
            writes.extend(created);
        }
        for r in relations {
            if !walk.ctes.contains(&r) {
                reads.insert(r);
            }
        }
    }
    Some((reads.into_iter().collect(), writes.into_iter().collect()))
}

// ---- the statement generator (a port of the old script) ----

const TABLES: [&str; 14] = [
    "orders",
    "customers",
    "sales_2024",
    "dim_date",
    "events",
    "users",
    "stg.payments",
    "raw.web_logs",
    "a",
    "t1",
    "t2",
    "inventory",
    "public.items",
    "x_y",
];
const COLS: [&str; 8] = [
    "id",
    "name",
    "amount",
    "created_at",
    "user_id",
    "status",
    "region",
    "qty",
];

struct Gen {
    r: PyRandom,
}

impl Gen {
    fn tbl(&mut self) -> String {
        let t = *self.r.choice(&TABLES);
        let q = self.r.random();
        if q < 0.12 {
            format!("\"{}\"", t.replace('.', "\".\""))
        } else if q < 0.18 {
            format!("`{}`", t.replace('.', "`.`"))
        } else {
            t.to_string()
        }
    }

    fn alias(&mut self) -> &'static str {
        self.r.choice(&["", "", " x", " AS y", " AS \"q\""])
    }

    fn cols(&mut self, n: Option<usize>) -> String {
        let n = match n {
            Some(n) => n,
            None => self.r.randint(1, 4),
        };
        self.r.sample(&COLS, n).join(", ")
    }

    fn cond(&mut self, depth: usize) -> String {
        let mut c = (*self.r.choice(&[
            "id > 3",
            "status = 'ok'",
            "amount BETWEEN 1 AND 5",
            "name LIKE '%from t%'",
            "x IS NOT NULL",
        ]))
        .to_string();
        if depth < 2 && self.r.random() < 0.3 {
            c = format!("id IN ({})", self.select(depth + 1));
        }
        if depth < 2 && self.r.random() < 0.15 {
            c = format!("EXISTS ({})", self.select(depth + 1));
        }
        if self.r.random() < 0.3 {
            c.push_str(&format!(" AND {}", self.r.choice(&["a = 1", "b <> 2"])));
        }
        c
    }

    fn source(&mut self, depth: usize) -> String {
        let r = self.r.random();
        if r < 0.12 && depth < 2 {
            return format!("({}) AS sub{depth}", self.select(depth + 1));
        }
        if r < 0.17 {
            return "generate_series(1, 10) AS g".to_string();
        }
        if r < 0.2 {
            return "(VALUES (1, 2)) AS v(a, b)".to_string();
        }
        let t = self.tbl();
        format!("{t}{}", self.alias())
    }

    fn select(&mut self, depth: usize) -> String {
        let mut parts: Vec<String> = Vec::new();
        let pool: Vec<String> = if self.r.random() < 0.2 && depth == 0 {
            let count = self.r.randint(1, 2);
            let mut names: Vec<String> = Vec::new();
            for _ in 0..count {
                let n = (*self.r.choice(&["recent", "base", "tmp", "t1"])).to_string();
                names.push(n);
            }
            // `dict.fromkeys`: drop repeats, keep the order.
            let mut unique: Vec<String> = Vec::new();
            for n in names {
                if !unique.contains(&n) {
                    unique.push(n);
                }
            }
            let mut ctes = Vec::new();
            for n in &unique {
                ctes.push(format!("{n} AS ({})", self.select(depth + 1)));
            }
            parts.push(format!("WITH {}", ctes.join(", ")));
            unique
        } else {
            Vec::new()
        };
        // The old list literal built `cols()` before it chose.
        let cols = self.cols(None);
        let sel = (*self.r.choice(&[
            "*".to_string(),
            cols,
            "COUNT(*) AS n".to_string(),
            "EXTRACT(year FROM created_at) AS y".to_string(),
            "TRIM(BOTH ' ' FROM name) AS nm".to_string(),
            "SUBSTRING(name FROM 1 FOR 3) AS s".to_string(),
            "SUM(amount)".to_string(),
        ]))
        .clone();
        let first = if !pool.is_empty() && self.r.random() < 0.8 {
            self.r.choice(&pool).clone()
        } else {
            self.source(depth)
        };
        let distinct = if self.r.random() < 0.1 {
            "DISTINCT "
        } else {
            ""
        };
        let first_alias = if pool.contains(&first) {
            self.alias()
        } else {
            ""
        };
        let mut q = format!("SELECT {distinct}{sel} FROM {first}{first_alias}");
        let joins = *self.r.choice(&[0, 0, 1, 2]);
        for _ in 0..joins {
            let kind = *self.r.choice(&[
                "JOIN",
                "LEFT JOIN",
                "INNER JOIN",
                "RIGHT JOIN",
                "FULL OUTER JOIN",
                "CROSS JOIN",
            ]);
            q.push_str(&format!(" {kind} {}", self.source(depth)));
            if kind != "CROSS JOIN" {
                q.push_str(self.r.choice(&[" ON a.id = b.id", " USING (id)"]));
            }
        }
        if self.r.random() < 0.15 {
            let t = self.tbl();
            q.push_str(&format!(", {t}{}", self.alias()));
        }
        if self.r.random() < 0.6 {
            q.push_str(&format!(" WHERE {}", self.cond(depth)));
        }
        if self.r.random() < 0.2 {
            q.push_str(&format!(" GROUP BY {}", self.r.choice(&COLS)));
        }
        if self.r.random() < 0.2 {
            q.push_str(&format!(" ORDER BY {} DESC LIMIT 10", self.r.choice(&COLS)));
        }
        if self.r.random() < 0.15 && depth < 2 {
            let op = *self
                .r
                .choice(&["UNION", "UNION ALL", "INTERSECT", "EXCEPT"]);
            q.push_str(&format!(" {op} {}", self.select(depth + 1)));
        }
        parts.push(q);
        parts.join(" ")
    }

    fn statement(&mut self) -> String {
        let k = self.r.random();
        let mut s = if k < 0.40 {
            self.select(0)
        } else if k < 0.50 {
            let t = self.tbl();
            let c = self.cols(Some(2));
            format!("INSERT INTO {t} ({c}) {}", self.select(1))
        } else if k < 0.55 {
            format!("INSERT INTO {} VALUES (1, 'a from b', 3)", self.tbl())
        } else if k < 0.62 {
            let t = self.tbl();
            let a = self.alias();
            format!(
                "UPDATE {t}{a} SET status = 'x', qty = qty + 1 WHERE {}",
                self.cond(0)
            )
        } else if k < 0.66 {
            let t = self.tbl();
            format!(
                "UPDATE {t} SET amount = s.amount FROM {} s WHERE s.id = id",
                self.tbl()
            )
        } else if k < 0.72 {
            let t = self.tbl();
            format!("DELETE FROM {t} WHERE {}", self.cond(0))
        } else if k < 0.75 {
            let t = self.tbl();
            format!("DELETE FROM {t} USING {} u WHERE u.id = id", self.tbl())
        } else if k < 0.80 {
            let ine = *self.r.choice(&["", "IF NOT EXISTS "]);
            let t = self.tbl();
            format!("CREATE TABLE {ine}{t} AS {}", self.select(1))
        } else if k < 0.84 {
            format!(
                "CREATE TABLE {} (id INT PRIMARY KEY, name VARCHAR(20), amount DECIMAL(10, 2))",
                self.tbl()
            )
        } else if k < 0.89 {
            let or = *self.r.choice(&["", "OR REPLACE "]);
            let t = self.tbl();
            format!("CREATE {or}VIEW {t} AS {}", self.select(1))
        } else if k < 0.92 {
            let ie = *self.r.choice(&["", "IF EXISTS "]);
            format!("DROP TABLE {ie}{}", self.tbl())
        } else if k < 0.94 {
            format!("ALTER TABLE {} ADD COLUMN note TEXT", self.tbl())
        } else if k < 0.96 {
            format!("TRUNCATE TABLE {}", self.tbl())
        } else if k < 0.98 {
            let t = self.tbl();
            format!(
                "MERGE INTO {t} t USING {} s ON t.id = s.id WHEN MATCHED THEN UPDATE SET \
                 amount = s.amount WHEN NOT MATCHED THEN INSERT (id) VALUES (s.id)",
                self.tbl()
            )
        } else {
            format!(
                "SELECT 1 /* from hidden_a */ FROM {} -- join hidden_b",
                self.tbl()
            )
        };
        if self.r.random() < 0.1 {
            s = s.replacen(' ', "\n  ", 3);
        }
        if self.r.random() < 0.1 {
            s = format!("-- from not_a_table\n{s}");
        }
        s
    }
}

fn to_line(sql: &str, reads: &[String], writes: &[String]) -> String {
    let list = |v: &[String]| J::Arr(v.iter().map(|s| J::s(s)).collect());
    J::Obj(vec![
        ("sql".to_string(), J::s(sql)),
        ("reads".to_string(), list(reads)),
        ("writes".to_string(), list(writes)),
    ])
    .dumps(true)
}

/// The seed of the committed file, and its size.
pub const SEED: u32 = 11;
pub const COUNT: usize = 1500;

pub fn generate(seed: u32, count: usize) -> Vec<String> {
    let mut g = Gen {
        r: PyRandom::new(seed),
    };
    let mut seen = BTreeSet::new();
    let mut lines = Vec::new();
    while seen.len() < count {
        let s = g.statement();
        if seen.contains(&s) {
            continue;
        }
        let Some((reads, writes)) = analyze(&s) else {
            continue;
        };
        lines.push(to_line(&s, &reads, &writes));
        seen.insert(s);
    }
    lines
}

/// The lines of the committed file.
pub fn lines() -> Result<Vec<String>, String> {
    Ok(generate(SEED, COUNT))
}

pub fn run(args: &[String]) -> Result<(), String> {
    match args {
        [mode, path] if mode == "generate" => crate::write_lines(path, &lines()?),
        [mode, path] if mode == "compare" => compare(path),
        [mode, path, postgres, mysql] if mode == "unparsable" => unparsable(path, postgres, mysql),
        _ => Err("usage: oracles sql-vectors generate OUT.jsonl | compare FILE.jsonl".into()),
    }
}

fn strings(v: &serde_json::Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| x.as_str().map(str::to_string))
                .collect()
        })
        .unwrap_or_default()
}

/// Writes the committed statements that `sqlparser` cannot parse into two
/// scripts, one for PostgreSQL and one for MySQL (the statements with a
/// backtick), so that a real server can say whether it accepts them:
///
///   oracles sql-vectors unparsable FILE.jsonl pg.sql my.sql
///   psql -X -f pg.sql            (every statement must give a syntax error)
///   mysql --force < my.sql       (the same)
fn unparsable(path: &str, postgres: &str, mysql: &str) -> Result<(), String> {
    let committed = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let (mut pg, mut my) = (String::new(), String::new());
    for line in committed.lines() {
        let v: serde_json::Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
        let sql = v["sql"].as_str().unwrap_or("");
        if analyze(sql).is_some() {
            continue;
        }
        let target = if sql.contains('`') { &mut my } else { &mut pg };
        target.push_str(sql);
        target.push_str(";\n");
    }
    std::fs::write(postgres, pg).map_err(|e| format!("{postgres}: {e}"))?;
    std::fs::write(mysql, my).map_err(|e| format!("{mysql}: {e}"))
}

/// Draws the old script's statements and walks the committed file beside
/// them, as `address-vectors` does.
fn compare(path: &str) -> Result<(), String> {
    let committed = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let lines: Vec<&str> = committed.lines().collect();
    let mut g = Gen {
        r: PyRandom::new(SEED),
    };
    let mut seen = BTreeSet::new();
    let mut j = 0;
    let (mut agree, mut differ, mut same_line) = (0, 0, 0);
    let (mut oracle_dropped, mut python_dropped_oracle_keeps) = (0, 0);
    let mut shown = 0;
    let mut draws = 0;
    while j < lines.len() {
        draws += 1;
        if draws > 20 * lines.len() {
            return Err("the generator does not draw the committed statements".into());
        }
        let s = g.statement();
        if seen.contains(&s) {
            continue;
        }
        let v: serde_json::Value = serde_json::from_str(lines[j]).map_err(|e| e.to_string())?;
        let in_file = v["sql"].as_str() == Some(s.as_str());
        let verdict = analyze(&s);
        if !in_file {
            if verdict.is_some() {
                python_dropped_oracle_keeps += 1;
            }
            continue;
        }
        seen.insert(s.clone());
        j += 1;
        let Some((reads, writes)) = verdict else {
            oracle_dropped += 1;
            if shown < 25 {
                shown += 1;
                eprintln!("ORACLE CANNOT PARSE {s:?}");
            }
            continue;
        };
        let (want_r, want_w) = (strings(&v["reads"]), strings(&v["writes"]));
        if (reads.clone(), writes.clone()) == (want_r.clone(), want_w.clone()) {
            agree += 1;
            if to_line(&s, &reads, &writes) == lines[j - 1] {
                same_line += 1;
            }
        } else {
            differ += 1;
            if shown < 25 {
                shown += 1;
                eprintln!(
                    "DISAGREE {s:?}\n  sqlglot (committed) reads {want_r:?} writes {want_w:?}\n  \
                     sqlparser           reads {reads:?} writes {writes:?}"
                );
            }
        }
    }
    println!(
        "{} lines: verdicts agree on {agree}, differ on {differ}, the oracle cannot parse \
         {oracle_dropped}; {same_line} lines are byte-identical; the oracle parses \
         {python_dropped_oracle_keeps} statements that Python dropped",
        lines.len()
    );
    if differ + oracle_dropped > 0 {
        return Err("the file and the oracle differ".into());
    }
    Ok(())
}
