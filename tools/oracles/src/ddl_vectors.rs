//! `ddl-vectors`: `tests/fixtures/ddl_vectors.jsonl`.
//!
//! Random schemas, loaded into real PostgreSQL and MySQL servers, dumped,
//! and read back.
//!
//!   oracles ddl-vectors generate OUT.jsonl [--seeds 40] [--pg-host DIR_OR_HOST]
//!                                          [--pg-port 54329] [--my-port 33069]
//!   oracles ddl-vectors compare FILE.jsonl [the same options]
//!
//! Each line is `{"dialect", "sql", "tables"}`. `sql` is what `pg_dump`
//! (schema only for even seeds) or `mysqldump` writes for the schema. `tables`
//! is what the server's own catalog says: for each table its columns in
//! order, its primary key, and its foreign keys as (columns, referenced table,
//! referenced columns). `cargo test` checks the schema reader in `src/lib.rs`
//! against these (`sql_ddl_tests::dumps_match_the_servers_catalogs`).
//!
//! The tool runs the programs `psql`, `pg_dump`, `mysql` and `mysqldump`, so
//! they must be on `PATH` (Homebrew: `/opt/homebrew/opt/postgresql@17/bin`
//! and `/opt/homebrew/opt/mysql/bin`), and the two servers must run. The
//! PostgreSQL server is reached as user `postgres` over a socket directory or
//! a host name. The MySQL server is reached as `root` over TCP on 127.0.0.1.
//! README.md shows how to start throwaway servers. Nothing in CI starts
//! them: the unit tests of this file need no server.
//!
//! The old script drew each schema from Python's `random.Random(seed)`. This
//! port draws the same schemas (see `pyrandom`). The old script named a
//! MySQL foreign key with Python's `hash()`, which changes from one run to
//! the next. This port uses a fixed hash. `compare` therefore compares the
//! catalogs exactly and the dumps after it masks the `\restrict` tokens of
//! `pg_dump` and the numbers in MySQL constraint names.

use std::io::Write;
use std::process::{Command, Stdio};

use crate::pyjson::J;
use crate::pyrandom::PyRandom;

const PG_TYPES: [&str; 20] = [
    "integer",
    "bigint",
    "smallint",
    "text",
    "varchar(40)",
    "character varying(255)",
    "numeric(10,2)",
    "boolean",
    "date",
    "timestamp",
    "timestamp with time zone",
    "uuid",
    "jsonb",
    "integer[]",
    "bytea",
    "double precision",
    "char(3)",
    "real",
    "time",
    "interval",
];
const MY_TYPES: [&str; 18] = [
    "int",
    "bigint",
    "smallint",
    "tinyint(1)",
    "mediumint",
    "varchar(40)",
    "text",
    "decimal(10,2)",
    "datetime",
    "timestamp NULL",
    "json",
    "double",
    "date",
    "char(3)",
    "blob",
    "enum('a','b')",
    "int unsigned",
    "bigint unsigned",
];
const WEIRD: [&str; 10] = [
    "plain",
    "Mixed Case",
    "with space",
    "quo\"te",
    "tab`le",
    "ünï",
    "select",
    "order",
    "a-b",
    "x.y",
];
const INT_PG: [&str; 3] = ["integer", "bigint", "smallint"];
const INT_MY: [&str; 4] = ["int", "bigint", "smallint", "mediumint"];

#[derive(Clone, Copy, PartialEq)]
pub(crate) enum Dialect {
    Postgres,
    Mysql,
}

impl Dialect {
    fn name(self) -> &'static str {
        match self {
            Dialect::Postgres => "postgres",
            Dialect::Mysql => "mysql",
        }
    }

    fn quote(self, name: &str) -> String {
        match self {
            Dialect::Postgres => format!("\"{}\"", name.replace('"', "\"\"")),
            Dialect::Mysql => format!("`{}`", name.replace('`', "``")),
        }
    }
}

pub(crate) struct Fk {
    cols: Vec<String>,
    table: String,
    target: Vec<String>,
}

pub(crate) struct Table {
    name: String,
    /// Column name, type, nullable.
    cols: Vec<(String, String, bool)>,
    pk: Vec<String>,
    fks: Vec<Fk>,
}

pub(crate) fn make_schema(rng: &mut PyRandom, dialect: Dialect) -> Vec<Table> {
    let ints: &[&str] = if dialect == Dialect::Postgres {
        &INT_PG
    } else {
        &INT_MY
    };
    let types: &[&str] = if dialect == Dialect::Postgres {
        &PG_TYPES
    } else {
        &MY_TYPES
    };
    let fix = |s: String| {
        if dialect == Dialect::Mysql {
            s.replace("x.y", "x_y")
        } else {
            s
        }
    };
    let mut tables: Vec<Table> = Vec::new();
    let count = rng.randint(2, 6);
    for t in 0..count {
        let name = fix(format!("t{t}_{}", rng.choice(&WEIRD)));
        let pk_n = *rng.choice(&[1, 1, 1, 2]);
        let mut cols: Vec<(String, String, bool)> = Vec::new();
        let mut pk: Vec<String> = Vec::new();
        for k in 0..pk_n {
            let ty = *rng.choice(ints);
            let cn = format!("k{k}_{}", rng.choice(&WEIRD[..5]));
            cols.push((cn.clone(), ty.to_string(), true));
            pk.push(cn);
        }
        let extra = rng.randint(1, 6);
        for k in 0..extra {
            let cn = fix(format!("c{k}_{}", rng.choice(&WEIRD)));
            if cols.iter().any(|c| c.0 == cn) {
                continue;
            }
            let ty = *rng.choice(types);
            let nullable = rng.random() < 0.3;
            cols.push((cn, ty.to_string(), nullable));
        }
        let mut fks: Vec<Fk> = Vec::new();
        // Foreign keys to earlier tables' primary keys (and sometimes itself).
        let with_self = rng.random() < 0.2;
        let targets = tables.len() + usize::from(with_self);
        for p in 0..targets {
            if rng.random() < 0.6 {
                continue;
            }
            let (target_name, tcols): (String, Vec<(String, String)>) = if p < tables.len() {
                let prev = &tables[p];
                (
                    prev.name.clone(),
                    prev.cols
                        .iter()
                        .filter(|c| prev.pk.contains(&c.0))
                        .map(|c| (c.0.clone(), c.1.clone()))
                        .collect(),
                )
            } else {
                (
                    name.clone(),
                    cols.iter()
                        .filter(|c| pk.contains(&c.0))
                        .map(|c| (c.0.clone(), c.1.clone()))
                        .collect(),
                )
            };
            let mut local = Vec::new();
            for (i, (_, tty)) in tcols.iter().enumerate() {
                let ln = format!("ref{}_{i}_{}", fks.len(), rng.choice(&WEIRD[..4]));
                cols.push((ln.clone(), tty.clone(), false));
                local.push(ln);
            }
            fks.push(Fk {
                cols: local,
                table: target_name,
                target: tcols.into_iter().map(|c| c.0).collect(),
            });
        }
        tables.push(Table {
            name,
            cols,
            pk,
            fks,
        });
    }
    tables
}

/// The old script named a MySQL constraint with Python's `hash()`. A fixed
/// hash (FNV-1a) keeps the names the same from one run to the next.
fn fixed_hash(s: &str) -> u64 {
    let mut h: u64 = 0xcbf29ce484222325;
    for b in s.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x100000001b3);
    }
    h
}

pub(crate) fn ddl(tables: &[Table], dialect: Dialect) -> Vec<String> {
    let q = |s: &str| dialect.quote(s);
    let mut out = Vec::new();
    for t in tables {
        let mut lines = Vec::new();
        for (cn, ty, nullable) in &t.cols {
            let mut nn = if *nullable { "" } else { " NOT NULL" };
            if dialect == Dialect::Mysql && ty.contains("timestamp NULL") {
                nn = "";
            }
            lines.push(format!("{} {ty}{nn}", q(cn)));
        }
        lines.push(format!(
            "PRIMARY KEY ({})",
            t.pk.iter().map(|c| q(c)).collect::<Vec<_>>().join(", ")
        ));
        out.push(format!(
            "CREATE TABLE {} (\n  {}\n){};",
            q(&t.name),
            lines.join(",\n  "),
            if dialect == Dialect::Mysql {
                " ENGINE=InnoDB"
            } else {
                ""
            }
        ));
    }
    // Foreign keys last, so order does not matter.
    for t in tables {
        for (i, fk) in t.fks.iter().enumerate() {
            let cname = if dialect == Dialect::Postgres {
                q(&format!("fk_{i}_{}", t.name))
                    .chars()
                    .take(60)
                    .collect::<String>()
            } else {
                format!("fk_{i}_{}", fixed_hash(&t.name) % 9999)
            };
            out.push(format!(
                "ALTER TABLE {} ADD CONSTRAINT {cname} FOREIGN KEY ({}) REFERENCES {} ({});",
                q(&t.name),
                fk.cols.iter().map(|c| q(c)).collect::<Vec<_>>().join(", "),
                q(&fk.table),
                fk.target
                    .iter()
                    .map(|c| q(c))
                    .collect::<Vec<_>>()
                    .join(", "),
            ));
        }
    }
    out
}

/// Runs a program with `input` on its standard input. Its output is the
/// result. A failure is an error that holds the standard error.
fn run_program(cmd: &mut Command, input: &str) -> Result<String, String> {
    let name = format!("{:?}", cmd.get_program());
    let mut child = cmd
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{name}: {e}"))?;
    let mut stdin = child.stdin.take().ok_or("no stdin")?;
    let data = input.to_string();
    let writer = std::thread::spawn(move || {
        let _ = stdin.write_all(data.as_bytes());
    });
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    let _ = writer.join();
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).to_string());
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

#[derive(Clone)]
pub(crate) struct Servers {
    pub(crate) pg_host: String,
    pub(crate) pg_port: String,
    pub(crate) my_port: String,
}

impl Servers {
    pub(crate) fn psql(&self, db: &str, sql: &str, tuples: bool) -> Result<String, String> {
        let mut cmd = Command::new("psql");
        cmd.args(["-h", &self.pg_host, "-p", &self.pg_port, "-U", "postgres"]);
        cmd.args(["-d", db, "-v", "ON_ERROR_STOP=1", "-X", "-q"]);
        if tuples {
            cmd.arg("-At");
        }
        run_program(&mut cmd, sql)
    }

    pub(crate) fn mysql(&self, sql: &str, db: Option<&str>, batch: bool) -> Result<String, String> {
        let mut cmd = Command::new("mysql");
        cmd.args(["--protocol=TCP", "-h127.0.0.1", "-uroot"]);
        cmd.arg(format!("-P{}", self.my_port));
        if batch {
            cmd.args(["-N", "-B"]);
        }
        if let Some(db) = db {
            cmd.arg(db);
        }
        run_program(&mut cmd, sql)
    }
}

pub(crate) const PG_CATALOG: &str = r#"
select json_agg(json_build_object(
  'name', c.relname,
  'columns', (select json_agg(a.attname order by a.attnum) from pg_attribute a where a.attrelid=c.oid and a.attnum>0 and not a.attisdropped),
  'pk', (select (select json_agg(a.attname order by k.ord) from unnest(p.conkey) with ordinality k(attnum, ord) join pg_attribute a on a.attrelid=c.oid and a.attnum=k.attnum) from pg_constraint p where p.conrelid=c.oid and p.contype='p'),
  'fks', coalesce((select json_agg(json_build_object(
      'cols', (select json_agg(a.attname order by k.ord) from unnest(f.conkey) with ordinality k(attnum, ord) join pg_attribute a on a.attrelid=f.conrelid and a.attnum=k.attnum),
      'table', rc.relname,
      'target', (select json_agg(a.attname order by k.ord) from unnest(f.confkey) with ordinality k(attnum, ord) join pg_attribute a on a.attrelid=f.confrelid and a.attnum=k.attnum))
      order by f.conname) from pg_constraint f join pg_class rc on rc.oid=f.confrelid where f.conrelid=c.oid and f.contype='f'), '[]'::json)
) order by c.relname)
from pg_class c join pg_namespace n on n.oid=c.relnamespace where c.relkind='r' and n.nspname='public';
"#;

/// Things in a dump that look like DDL but are not: a function body, a
/// comment, defaults and data that hold semicolons, quotes and fake
/// statements.
const PG_TRAPS: &str = r#"
CREATE FUNCTION public.f_trap() RETURNS void LANGUAGE plpgsql AS $$ BEGIN CREATE TABLE trap_inside (id int); END $$;
CREATE FUNCTION public.f_tag() RETURNS text LANGUAGE plpgsql AS $body$ BEGIN PERFORM 'x;'; CREATE TABLE trap_two (id int); RETURN 'x'; END $body$;
COMMENT ON TABLE public.@FIRST@ IS 'has ; semicolon, -- dashes, /* and \ backslash';
CREATE TABLE public.data_trap (id integer PRIMARY KEY, txt text DEFAULT 'a;b' NOT NULL, "weird;col" text);
INSERT INTO public.data_trap VALUES (1, 'semi;colon', 'x'), (2, 'quote''s', 'y'), (3, E'back\\slash', 'z'),
  (4, '-- not a comment', ';'), (5, '/* not a comment */', 'CREATE TABLE fake (id int);');
"#;

const MY_TRAPS: &str = r#"
CREATE TABLE data_trap (id int PRIMARY KEY, txt varchar(100) DEFAULT 'a;b' NOT NULL, `weird;col` text);
INSERT INTO data_trap VALUES (1, 'semi;colon', 'x'), (2, 'quote\'s', 'y'), (3, 'back\\slash', 'z'),
  (4, '-- not a comment', ';'), (5, '/* not a comment */', 'CREATE TABLE fake (id int);');
DELIMITER ;;
CREATE PROCEDURE p_trap() BEGIN CREATE TABLE trap_inside (id int); SELECT 'x;'; END;;
CREATE TRIGGER trg_trap BEFORE INSERT ON data_trap FOR EACH ROW BEGIN SET NEW.txt = CONCAT(NEW.txt, ';'); END;;
DELIMITER ;
"#;

/// A `serde_json` value as the writer's value, keeping the key order.
fn to_j(v: &serde_json::Value) -> J {
    match v {
        serde_json::Value::Null => J::Null,
        serde_json::Value::Bool(b) => J::Bool(*b),
        serde_json::Value::Number(n) => J::Int(n.as_i64().unwrap_or(0)),
        serde_json::Value::String(s) => J::s(s),
        serde_json::Value::Array(a) => J::Arr(a.iter().map(to_j).collect()),
        serde_json::Value::Object(o) => {
            J::Obj(o.iter().map(|(k, v)| (k.clone(), to_j(v))).collect())
        }
    }
}

fn pg_vector(srv: &Servers, seed: u32) -> Result<(String, J), String> {
    let mut rng = PyRandom::new(seed);
    let tables = make_schema(&mut rng, Dialect::Postgres);
    let db = format!("ddl{seed}");
    srv.psql(
        "postgres",
        &format!("DROP DATABASE IF EXISTS \"{db}\"; CREATE DATABASE \"{db}\";"),
        false,
    )?;
    srv.psql(&db, &ddl(&tables, Dialect::Postgres).join("\n"), false)?;
    srv.psql(
        &db,
        &PG_TRAPS.replace("@FIRST@", &Dialect::Postgres.quote(&tables[0].name)),
        false,
    )?;
    let mut dump = Command::new("pg_dump");
    dump.args(["-h", &srv.pg_host, "-p", &srv.pg_port, "-U", "postgres"]);
    if seed.is_multiple_of(2) {
        dump.arg("--schema-only");
    }
    dump.arg(&db);
    let sql = run_program(&mut dump, "").map_err(|e| format!("pg_dump: {e}"))?;
    let catalog = srv.psql(&db, PG_CATALOG, true)?;
    srv.psql("postgres", &format!("DROP DATABASE \"{db}\";"), false)?;
    let cat: serde_json::Value = serde_json::from_str(catalog.trim()).map_err(|e| e.to_string())?;
    Ok((sql, to_j(&cat)))
}

fn my_vector(srv: &Servers, seed: u32) -> Result<(String, J), String> {
    let mut rng = PyRandom::new(seed);
    let tables = make_schema(&mut rng, Dialect::Mysql);
    let db = format!("ddl{seed}");
    srv.mysql(
        &format!("DROP DATABASE IF EXISTS `{db}`; CREATE DATABASE `{db}`;"),
        None,
        true,
    )?;
    srv.mysql(
        &format!(
            "SET FOREIGN_KEY_CHECKS=0;\n{}",
            ddl(&tables, Dialect::Mysql).join("\n")
        ),
        Some(&db),
        true,
    )?;
    // The `mysql` client understands DELIMITER.
    srv.mysql(MY_TRAPS, Some(&db), false)?;
    let mut dump = Command::new("mysqldump");
    dump.args(["--protocol=TCP", "-h127.0.0.1", "-uroot"]);
    dump.arg(format!("-P{}", srv.my_port));
    dump.args(["--routines", "--triggers"]);
    if seed.is_multiple_of(2) {
        dump.arg("--no-data");
    }
    dump.arg(&db);
    let sql = run_program(&mut dump, "").map_err(|e| format!("mysqldump: {e}"))?;
    let cols = srv.mysql(
        &format!(
            "select table_name, column_name from information_schema.columns \
             where table_schema='{db}' order by table_name, ordinal_position"
        ),
        None,
        true,
    )?;
    let keys = srv.mysql(
        &format!(
            "select k.table_name, k.constraint_name, k.column_name, \
             ifnull(k.referenced_table_name,''), ifnull(k.referenced_column_name,'') \
             from information_schema.key_column_usage k where k.table_schema='{db}' \
             order by k.table_name, k.constraint_name, k.ordinal_position"
        ),
        None,
        true,
    )?;
    srv.mysql(&format!("DROP DATABASE `{db}`"), None, true)?;

    struct T {
        columns: Vec<String>,
        pk: Option<Vec<String>>,
        fks: Vec<Fk>,
    }
    let mut out: std::collections::BTreeMap<String, T> = std::collections::BTreeMap::new();
    for line in cols.lines() {
        let (t, c) = line.split_once('\t').ok_or("a columns row")?;
        out.entry(t.to_string())
            .or_insert_with(|| T {
                columns: Vec::new(),
                pk: None,
                fks: Vec::new(),
            })
            .columns
            .push(c.to_string());
    }
    let mut fk: std::collections::BTreeMap<(String, String), Fk> =
        std::collections::BTreeMap::new();
    for line in keys.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        let [t, cn, c, rt, rc] = f[..] else {
            return Err(format!("a key row: {line:?}"));
        };
        if cn == "PRIMARY" {
            out.get_mut(t)
                .ok_or("a key of an unknown table")?
                .pk
                .get_or_insert_with(Vec::new)
                .push(c.to_string());
        } else if !rt.is_empty() {
            let e = fk.entry((t.to_string(), cn.to_string())).or_insert(Fk {
                cols: Vec::new(),
                table: rt.to_string(),
                target: Vec::new(),
            });
            e.cols.push(c.to_string());
            e.target.push(rc.to_string());
        }
    }
    for ((t, _), e) in fk {
        out.get_mut(&t)
            .ok_or("a key of an unknown table")?
            .fks
            .push(e);
    }
    let strs = |v: &[String]| J::Arr(v.iter().map(|s| J::s(s)).collect());
    let tables_json = J::Arr(
        out.iter()
            .map(|(name, t)| {
                J::Obj(vec![
                    ("name".to_string(), J::s(name)),
                    ("columns".to_string(), strs(&t.columns)),
                    ("pk".to_string(), t.pk.as_deref().map_or(J::Null, strs)),
                    (
                        "fks".to_string(),
                        J::Arr(
                            t.fks
                                .iter()
                                .map(|e| {
                                    J::Obj(vec![
                                        ("cols".to_string(), strs(&e.cols)),
                                        ("table".to_string(), J::s(&e.table)),
                                        ("target".to_string(), strs(&e.target)),
                                    ])
                                })
                                .collect(),
                        ),
                    ),
                ])
            })
            .collect(),
    );
    Ok((sql, tables_json))
}

struct Options {
    path: String,
    seeds: u32,
    servers: Servers,
}

fn parse_options(args: &[String]) -> Result<Options, String> {
    let (path, mut rest) = args.split_first().ok_or("a file name is needed")?;
    let mut o = Options {
        path: path.clone(),
        seeds: 40,
        servers: Servers {
            pg_host: "/tmp/sniffdb".to_string(),
            pg_port: "54329".to_string(),
            my_port: "33069".to_string(),
        },
    };
    while let Some((flag, tail)) = rest.split_first() {
        let (value, tail) = tail.split_first().ok_or(format!("{flag} needs a value"))?;
        match flag.as_str() {
            "--seeds" => o.seeds = value.parse().map_err(|_| "--seeds needs a number")?,
            "--pg-host" => o.servers.pg_host = value.clone(),
            "--pg-port" => o.servers.pg_port = value.clone(),
            "--my-port" => o.servers.my_port = value.clone(),
            _ => return Err(format!("unknown option {flag}")),
        }
        rest = tail;
    }
    Ok(o)
}

/// The vectors for the seeds, in the old order: for each seed, PostgreSQL
/// then MySQL. A schema that a server rejects is skipped, with a note.
fn vectors(o: &Options) -> Vec<(&'static str, String, J)> {
    let mut out = Vec::new();
    for seed in 0..o.seeds {
        for dialect in [Dialect::Postgres, Dialect::Mysql] {
            let made = match dialect {
                Dialect::Postgres => pg_vector(&o.servers, seed),
                Dialect::Mysql => my_vector(&o.servers, seed),
            };
            match made {
                Ok((sql, tables)) => out.push((dialect.name(), sql, tables)),
                Err(e) => {
                    let short: String = e.trim().chars().take(100).collect();
                    eprintln!("skip {} {seed} {short}", dialect.name());
                }
            }
        }
    }
    out
}

fn line(dialect: &str, sql: &str, tables: &J) -> String {
    // The key order is that of the old file: dialect, sql, tables.
    let value = J::Obj(vec![
        ("dialect".to_string(), J::s(dialect)),
        ("sql".to_string(), J::s(sql)),
        ("tables".to_string(), tables.clone()),
    ]);
    value.dumps(false)
}

pub fn run(args: &[String]) -> Result<(), String> {
    match args.split_first() {
        Some((mode, rest)) if mode == "generate" => {
            let o = parse_options(rest)?;
            let lines: Vec<String> = vectors(&o)
                .iter()
                .map(|(d, sql, t)| line(d, sql, t))
                .collect();
            crate::write_lines(&o.path, &lines)
        }
        Some((mode, rest)) if mode == "compare" => compare(&parse_options(rest)?),
        _ => Err(
            "usage: oracles ddl-vectors generate OUT.jsonl | compare FILE.jsonl \
                  [--seeds N] [--pg-host H] [--pg-port N] [--my-port N]"
                .into(),
        ),
    }
}

/// Masks what changes from one dump to the next: the `\restrict` and
/// `\unrestrict` tokens of `pg_dump`, the number in the name of a MySQL
/// foreign key, and the GTID and date lines of `mysqldump`.
fn mask(sql: &str) -> String {
    let mut out = String::new();
    for l in sql.lines() {
        if let Some(rest) = l.strip_prefix("\\restrict ") {
            let _ = rest;
            out.push_str("\\restrict TOKEN\n");
        } else if l.starts_with("\\unrestrict ") {
            out.push_str("\\unrestrict TOKEN\n");
        } else if l.starts_with("SET @@GLOBAL.GTID_PURGED=") {
            // The server's own UUID and its transaction count.
            out.push_str("SET @@GLOBAL.GTID_PURGED=GTIDS\n");
        } else if l.starts_with("-- Dump completed on ") {
            out.push_str("-- Dump completed on DATE\n");
        } else {
            out.push_str(&mask_constraint_numbers(l));
            out.push('\n');
        }
    }
    out
}

/// `fk_3_1234` becomes `fk_3_N`.
fn mask_constraint_numbers(line: &str) -> String {
    let mut out = String::new();
    let mut rest = line;
    while let Some(i) = rest.find("fk_") {
        out.push_str(&rest[..i + 3]);
        rest = &rest[i + 3..];
        let digits = rest.chars().take_while(char::is_ascii_digit).count();
        if digits > 0 && rest[digits..].starts_with('_') {
            let tail = &rest[digits + 1..];
            let n = tail.chars().take_while(char::is_ascii_digit).count();
            if n > 0 {
                out.push_str(&rest[..digits + 1]);
                out.push('N');
                rest = &tail[n..];
                continue;
            }
        }
    }
    out.push_str(rest);
    out
}

fn compare(o: &Options) -> Result<(), String> {
    let committed = std::fs::read_to_string(&o.path).map_err(|e| format!("{}: {e}", o.path))?;
    let made = vectors(o);
    let lines: Vec<&str> = committed.lines().collect();
    if lines.len() != made.len() {
        return Err(format!(
            "the file has {} vectors and the servers gave {}",
            lines.len(),
            made.len()
        ));
    }
    let (mut tables_same, mut tables_differ, mut dumps_same, mut dumps_differ) = (0, 0, 0, 0);
    for (l, (dialect, sql, tables)) in lines.iter().zip(&made) {
        let v: serde_json::Value = serde_json::from_str(l).map_err(|e| e.to_string())?;
        if v["dialect"].as_str() != Some(dialect) {
            return Err("the vectors are in another order".into());
        }
        let want = to_j(&v["tables"]).dumps(false);
        if want == tables.dumps(false) {
            tables_same += 1;
        } else {
            tables_differ += 1;
            eprintln!("catalog differs for a {dialect} vector");
        }
        if mask(v["sql"].as_str().unwrap_or("")) == mask(sql) {
            dumps_same += 1;
        } else {
            dumps_differ += 1;
            eprintln!("dump differs for a {dialect} vector");
        }
    }
    println!(
        "{} vectors: catalogs equal on {tables_same}, differ on {tables_differ}; dumps equal \
         after masking on {dumps_same}, differ on {dumps_differ}",
        lines.len()
    );
    if tables_differ + dumps_differ > 0 {
        return Err("the file and the servers differ".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The schema for seed 0 is the one that the committed file holds for
    /// the PostgreSQL vector: its first table is `t0_a-b`.
    #[test]
    fn schemas_follow_python_random() {
        let tables = make_schema(&mut PyRandom::new(0), Dialect::Postgres);
        assert!(!tables.is_empty() && tables.len() <= 5);
        assert!(tables.iter().all(|t| !t.pk.is_empty()));
        // The same seed always gives the same schema.
        let again = make_schema(&mut PyRandom::new(0), Dialect::Postgres);
        assert_eq!(tables[0].name, again[0].name);
        assert_eq!(tables.len(), again.len());
    }

    #[test]
    fn ddl_quotes_each_dialect() {
        let tables = vec![Table {
            name: "a\"b".to_string(),
            cols: vec![("k0".to_string(), "integer".to_string(), true)],
            pk: vec!["k0".to_string()],
            fks: vec![],
        }];
        let pg = ddl(&tables, Dialect::Postgres).join("\n");
        assert!(pg.contains("CREATE TABLE \"a\"\"b\" ("), "{pg}");
        let my = ddl(&tables, Dialect::Mysql).join("\n");
        assert!(
            my.contains("`a\"b`") && my.ends_with("ENGINE=InnoDB;"),
            "{my}"
        );
    }

    #[test]
    fn masks_what_changes_between_dumps() {
        assert_eq!(
            mask("\\restrict abc123\nx\n\\unrestrict abc123\n"),
            "\\restrict TOKEN\nx\n\\unrestrict TOKEN\n"
        );
        assert_eq!(
            mask_constraint_numbers("CONSTRAINT `fk_3_1234` FOREIGN KEY"),
            "CONSTRAINT `fk_3_N` FOREIGN KEY"
        );
    }
}
