//! `live-db-check`: `sniff-rs graph --db` against the servers' own catalogs.
//!
//!   oracles live-db-check [--bin PATH] [--seeds N] [--pg-host H] [--pg-port N]
//!                         [--my-port N] [--break]
//!
//! For each seed a random schema (tables with awkward names, composite
//! primary keys, composite and self-referencing foreign keys) is created in a
//! real PostgreSQL and a real MySQL server (the schemas of `ddl-vectors`),
//! `sniff-rs graph <empty folder> --db <server>/<database>` reads it back,
//! and the table nodes (names, column names in order) and the declared joins
//! between tables must match what the server's catalog says.
//!
//! Needs `psql` and `mysql` on `PATH` and the two throwaway servers that the
//! README describes (start them with `--pg-host 127.0.0.1`, because
//! `sniff-rs --db` connects over TCP). The draws follow Python's
//! `random.Random(seed)`.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::Value;

use crate::common::{graph_json, items, parse_opts, text, verdict};
use crate::ddl_vectors::{Dialect, PG_CATALOG, Servers, ddl, make_schema};
use crate::pyrandom::PyRandom;
use crate::sniff::Scratch;

/// Column names by table, and the declared joins (from table, to table).
type Catalog = (BTreeMap<String, Vec<String>>, BTreeSet<(String, String)>);

/// What a catalog (a list of `{name, columns, fks: [{table}]}`) says.
fn expected(tables: &[Value]) -> Catalog {
    let mut cols = BTreeMap::new();
    let mut joins = BTreeSet::new();
    for t in tables {
        let name = text(t, "name").to_string();
        cols.insert(
            name.clone(),
            items(t, "columns")
                .iter()
                .filter_map(|c| c.as_str().map(String::from))
                .collect(),
        );
        for fk in items(t, "fks") {
            if text(fk, "table") != name {
                joins.insert((name.clone(), text(fk, "table").to_string()));
            }
        }
    }
    (cols, joins)
}

/// What `sniff-rs graph --db URI` reports.
fn graph(bin: &str, folder: &std::path::Path, uri: &str) -> Result<Catalog, String> {
    let doc = graph_json(bin, folder, &["--db", uri])?;
    let mut cols = BTreeMap::new();
    for n in items(&doc, "nodes") {
        let source = text(n, "source_file");
        if text(n, "type") == "table"
            && (source.starts_with("postgres-") || source.starts_with("mysql-"))
        {
            cols.insert(
                text(n, "label").to_string(),
                items(n, "column_names")
                    .iter()
                    .filter_map(|c| c.as_str().map(String::from))
                    .collect(),
            );
        }
    }
    let mut joins = BTreeSet::new();
    for l in items(&doc, "links") {
        let declared = items(l, "evidence")
            .first()
            .and_then(|e| e.as_str())
            .is_some_and(|e| e.starts_with("declared foreign key"));
        if text(l, "relation") == "joins" && text(l, "confidence") == "EXTRACTED" && declared {
            let part = |s: &str| {
                s.split_once('#')
                    .map(|(_, b)| b.to_string())
                    .unwrap_or_default()
            };
            joins.insert((part(text(l, "source")), part(text(l, "target"))));
        }
    }
    Ok((cols, joins))
}

/// The catalog of a MySQL database, in the shape of `expected`.
fn mysql_catalog(srv: &Servers, db: &str) -> Result<Vec<Value>, String> {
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
            "select table_name, constraint_name, column_name, ifnull(referenced_table_name,'') \
             from information_schema.key_column_usage \
             where table_schema='{db}' order by table_name, constraint_name, ordinal_position"
        ),
        None,
        true,
    )?;
    let mut cat: BTreeMap<String, (Vec<Value>, Vec<Value>)> = BTreeMap::new();
    for line in cols.lines() {
        let (t, c) = line.split_once('\t').ok_or("a columns row")?;
        cat.entry(t.to_string())
            .or_default()
            .0
            .push(Value::String(c.to_string()));
    }
    let mut seen: BTreeSet<(String, String)> = BTreeSet::new();
    for line in keys.lines() {
        let f: Vec<&str> = line.split('\t').collect();
        let [t, cn, _c, rt] = f[..] else {
            return Err(format!("a key row: {line:?}"));
        };
        if cn != "PRIMARY"
            && !rt.is_empty()
            && seen.insert((t.to_string(), cn.to_string()))
            && let Some(entry) = cat.get_mut(t)
        {
            entry.1.push(serde_json::json!({ "table": rt }));
        }
    }
    Ok(cat
        .into_iter()
        .map(|(name, (columns, fks))| serde_json::json!({ "name": name, "columns": columns, "fks": fks }))
        .collect())
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["seeds", "pg-host", "pg-port", "my-port"])?;
    let seeds = opts.num("seeds", 30)?;
    let srv = Servers {
        pg_host: opts.get("pg-host").unwrap_or("127.0.0.1").to_string(),
        pg_port: opts.get("pg-port").unwrap_or("54329").to_string(),
        my_port: opts.get("my-port").unwrap_or("33069").to_string(),
    };
    let scratch = Scratch::new("live-db")?;
    let (mut bad, mut checked, mut tables_seen, mut joins_seen) = (0, 0, 0, 0);
    for seed in 0..seeds as u32 {
        for dialect in [Dialect::Postgres, Dialect::Mysql] {
            let mut rng = PyRandom::new(seed);
            let tables = make_schema(&mut rng, dialect);
            let db = format!("live{seed}");
            let (label, uri, want) = if dialect == Dialect::Postgres {
                srv.psql(
                    "postgres",
                    &format!("DROP DATABASE IF EXISTS \"{db}\"; CREATE DATABASE \"{db}\";"),
                    false,
                )?;
                srv.psql(&db, &ddl(&tables, dialect).join("\n"), false)?;
                let cat = srv.psql(&db, PG_CATALOG, true)?;
                let cat: Value = serde_json::from_str(cat.trim()).map_err(|e| e.to_string())?;
                let uri = format!("postgresql://postgres@127.0.0.1:{}/{db}", srv.pg_port);
                (
                    "postgres",
                    uri,
                    expected(cat.as_array().map(Vec::as_slice).unwrap_or(&[])),
                )
            } else {
                srv.mysql(
                    &format!("DROP DATABASE IF EXISTS `{db}`; CREATE DATABASE `{db}`;"),
                    None,
                    true,
                )?;
                srv.mysql(
                    &format!(
                        "SET FOREIGN_KEY_CHECKS=0;\n{}",
                        ddl(&tables, dialect).join("\n")
                    ),
                    Some(&db),
                    true,
                )?;
                let cat = mysql_catalog(&srv, &db)?;
                let uri = format!("mysql://root@127.0.0.1:{}/{db}", srv.my_port);
                ("mysql", uri, expected(&cat))
            };
            let mut want = want;
            if opts.broken && seed == 0 {
                want.1
                    .insert(("no_such_table".to_string(), "other".to_string()));
            }
            let got = graph(&opts.bin, &scratch.0, &uri)?;
            checked += 1;
            tables_seen += want.0.len();
            joins_seen += want.1.len();
            if got != want {
                bad += 1;
                println!("DIFF {label} seed {seed}");
                for t in got.0.keys().chain(want.0.keys()).collect::<BTreeSet<_>>() {
                    if got.0.get(t) != want.0.get(t) {
                        println!(
                            "  table {t} want {:?} got {:?}",
                            want.0.get(t),
                            got.0.get(t)
                        );
                    }
                }
                if got.1 != want.1 {
                    println!(
                        "  joins want-got {:?} got-want {:?}",
                        want.1.difference(&got.1).collect::<Vec<_>>(),
                        got.1.difference(&want.1).collect::<Vec<_>>()
                    );
                }
            }
            if dialect == Dialect::Postgres {
                srv.psql("postgres", &format!("DROP DATABASE \"{db}\";"), false)?;
            } else {
                srv.mysql(&format!("DROP DATABASE `{db}`"), None, true)?;
            }
        }
    }
    println!(
        "{} ({checked} live databases, {tables_seen} tables, {joins_seen} joins)",
        if bad == 0 {
            "ok".to_string()
        } else {
            format!("{bad} differ")
        }
    );
    verdict(bad, "database(s) differ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_catalog_gives_columns_in_order_and_joins_without_self_references() {
        let cat: Vec<Value> = serde_json::from_str(
            r#"[
                {"name": "orders", "columns": ["id", "customer", "total"], "fks": [{"table": "customers"}, {"table": "orders"}]},
                {"name": "customers", "columns": ["id", "name"], "fks": []}
            ]"#,
        )
        .unwrap();
        let (cols, joins) = expected(&cat);
        assert_eq!(cols["orders"], ["id", "customer", "total"]);
        assert_eq!(cols["customers"], ["id", "name"]);
        assert_eq!(joins.len(), 1);
        assert!(joins.contains(&("orders".to_string(), "customers".to_string())));
    }
}
