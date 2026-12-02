//! `exports-check`: the `exported_from` links that `sniff-rs graph` finds
//! between flat files and database tables.
//!
//!   oracles exports-check [--bin PATH] [--folders N] [--break]
//!
//! Each folder holds a SQLite database made with `rusqlite` (the real SQLite
//! library). Some of its tables are exported to CSV (all rows, or a sample),
//! some under the table's name and some under another name. Decoys: a CSV
//! with the same column names and unrelated values, a CSV with only some of
//! the columns, and a CSV of another table. The graph must link each true
//! export, and nothing else.
//!
//! The generator plants the answer, and the check reads each CSV back with
//! the `csv` crate to confirm that every exported row is a row of its table.
//! The old script wrote the database with Python's `sqlite3` and the CSV
//! files with pandas. The draws follow Python's `random.Random(seed)`.

use std::collections::BTreeSet;
use std::path::Path;

use crate::common::{graph_json, items, parse_opts, text, verdict, write};
use crate::pyrandom::PyRandom;
use crate::sniff::Scratch;

const TABLES: [(&str, [&str; 5]); 4] = [
    (
        "invoices",
        ["invoice_no", "client_code", "total", "issued", "paid"],
    ),
    (
        "orders",
        ["order_id", "customer_id", "amount", "placed_on", "status"],
    ),
    (
        "shipments",
        ["shipment_id", "carrier", "weight", "sent_on", "destination"],
    ),
    (
        "tickets",
        ["ticket_id", "reporter", "severity", "opened", "summary"],
    ),
];

type Row = [String; 5];

/// Python's `str(round(x, 2))`.
fn two_digits(x: f64) -> String {
    let rounded: f64 = format!("{x:.2}").parse().unwrap_or(x);
    format!("{rounded:?}")
}

fn make_rows(rng: &mut PyRandom, name: &str, n: usize) -> Vec<Row> {
    let mut rows = Vec::new();
    for i in 0..n {
        let first = format!(
            "{}-{}-{i}",
            name[..3].to_uppercase(),
            rng.randint(100000, 999999)
        );
        let second = format!("C{}", rng.randint(10000, 99999));
        let third = two_digits(rng.uniform(1.0, 9000.0));
        let month = rng.randint(1, 12);
        let day = rng.randint(1, 28);
        let fourth = format!("2024-{month:02}-{day:02}");
        let fifth = rng.choice(&["open", "closed", "late", "new"]).to_string();
        rows.push([first, second, third, fourth, fifth]);
    }
    rows
}

fn csv_text(cols: &[&str], rows: &[Vec<String>]) -> String {
    let mut out = cols.join(",");
    out.push('\n');
    for r in rows {
        out.push_str(&r.join(","));
        out.push('\n');
    }
    out
}

/// Reads a CSV file with the `csv` crate: its header and rows.
fn read_csv(path: &Path) -> Result<(Vec<String>, Vec<Vec<String>>), String> {
    let mut reader =
        csv::Reader::from_path(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let header = reader
        .headers()
        .map_err(|e| e.to_string())?
        .iter()
        .map(String::from)
        .collect();
    let mut rows = Vec::new();
    for r in reader.records() {
        rows.push(
            r.map_err(|e| e.to_string())?
                .iter()
                .map(String::from)
                .collect(),
        );
    }
    Ok((header, rows))
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["folders"])?;
    let folders = opts.num("folders", 40)?;
    let scratch = Scratch::new("exports")?;
    let (mut bad, mut total) = (0, 0);
    for seed in 0..folders as u32 {
        let mut rng = PyRandom::new(seed);
        let d = scratch.0.join(format!("f{seed}"));
        std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
        let db = rusqlite::Connection::open(d.join("shop.db")).map_err(|e| e.to_string())?;
        let all: Vec<&(&str, [&str; 5])> = TABLES.iter().collect();
        let count = rng.randint(2, 4);
        let chosen: Vec<&(&str, [&str; 5])> = rng.sample(&all, count);
        let mut data: Vec<(&str, [&str; 5], Vec<Row>)> = Vec::new();
        for (name, cols) in chosen {
            let n = rng.randint(60, 200);
            let rows = make_rows(&mut rng, name, n);
            let defs: Vec<String> = cols.iter().map(|c| format!("{c} text")).collect();
            db.execute_batch(&format!("create table {name} ({})", defs.join(", ")))
                .map_err(|e| e.to_string())?;
            let mut insert = db
                .prepare(&format!("insert into {name} values (?,?,?,?,?)"))
                .map_err(|e| e.to_string())?;
            for r in &rows {
                insert
                    .execute(rusqlite::params![r[0], r[1], r[2], r[3], r[4]])
                    .map_err(|e| e.to_string())?;
            }
            data.push((name, *cols, rows));
        }
        let mut want: BTreeSet<(String, String)> = BTreeSet::new();
        for (k, (name, cols, rows)) in data.iter().enumerate() {
            if k == 0 {
                continue; // one table is never exported
            }
            let part: Vec<Row> = if rng.random() < 0.5 {
                rows.clone()
            } else {
                let size = 30.max(rows.len() / 2);
                rng.sample(rows, size)
            };
            let fname = rng
                .choice(&[
                    format!("{name}.csv"),
                    format!("{name}_2024.csv"),
                    format!("export_{name}.csv"),
                    format!("dump{k}.csv"),
                ])
                .clone();
            let lines: Vec<Vec<String>> = part.iter().map(|r| r.to_vec()).collect();
            write(&d.join(&fname), csv_text(cols, &lines))?;
            // The generator's own check: each exported row is a row of the table.
            let (_, back) = read_csv(&d.join(&fname))?;
            let known: BTreeSet<&[String]> = rows.iter().map(|r| r.as_slice()).collect();
            if back.iter().any(|r| !known.contains(r.as_slice())) {
                return Err(format!(
                    "seed {seed}: {fname} holds a row that {name} lacks"
                ));
            }
            want.insert((fname, name.to_string()));
        }
        let (first_name, cols, rows) = &data[0];
        // Decoys.
        let other: Vec<Vec<String>> = (0..80)
            .map(|_| {
                vec![
                    format!("X{}", rng.randint(1, 1_000_000_000)),
                    format!("Z{}", rng.randint(1, 1_000_000_000)),
                    two_digits(rng.uniform(1.0, 9.0)),
                    "2020-01-01".to_string(),
                    "n/a".to_string(),
                ]
            })
            .collect();
        write(
            &d.join("same_columns_other_values.csv"),
            csv_text(cols, &other),
        )?;
        let two: Vec<Vec<String>> = rows.iter().map(|r| r[..2].to_vec()).collect();
        write(&d.join("two_columns_only.csv"), csv_text(&cols[..2], &two))?;
        drop(db);
        let _ = first_name;
        let doc = graph_json(&opts.bin, &d, &[])?;
        let node = |id: &str| {
            items(&doc, "nodes")
                .iter()
                .find(|n| text(n, "id") == id)
                .cloned()
        };
        let mut got: BTreeSet<(String, String)> = BTreeSet::new();
        for l in items(&doc, "links") {
            if text(l, "relation") != "exported_from" {
                continue;
            }
            let (Some(s), Some(t)) = (node(text(l, "source")), node(text(l, "target"))) else {
                continue;
            };
            let file = Path::new(text(&s, "source_file"))
                .file_name()
                .map(|f| f.to_string_lossy().to_string())
                .unwrap_or_default();
            let label = text(&t, "label");
            let table = label
                .rsplit('#')
                .next()
                .unwrap_or("")
                .rsplit('/')
                .next()
                .unwrap_or("");
            got.insert((file, table.to_string()));
        }
        if opts.broken && seed == 0 {
            want.insert((
                "same_columns_other_values.csv".to_string(),
                first_name.to_string(),
            ));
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
        "{} ({folders} folders, {total} export links)",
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

    #[test]
    fn floats_print_as_python_prints_them() {
        assert_eq!(two_digits(5.0), "5.0");
        assert_eq!(two_digits(1234.5), "1234.5");
        assert_eq!(two_digits(8999.994), "8999.99");
    }

    #[test]
    fn rows_have_an_id_a_client_a_number_a_date_and_a_status() {
        let mut rng = PyRandom::new(5);
        let rows = make_rows(&mut rng, "orders", 25);
        assert_eq!(rows.len(), 25);
        for (i, r) in rows.iter().enumerate() {
            assert!(r[0].starts_with("ORD-") && r[0].ends_with(&format!("-{i}")));
            assert!(r[1].starts_with('C'));
            assert!(r[2].parse::<f64>().is_ok());
            assert!(r[3].starts_with("2024-"));
            assert!(["open", "closed", "late", "new"].contains(&r[4].as_str()));
        }
    }

    #[test]
    fn a_csv_is_written_and_read_back_with_the_csv_crate() {
        let scratch = Scratch::new("exports-test").unwrap();
        let rows = vec![
            vec!["a".to_string(), "b c".to_string()],
            vec!["1".to_string(), "2".to_string()],
        ];
        let p = scratch.0.join("t.csv");
        write(&p, csv_text(&["x", "y"], &rows)).unwrap();
        let (header, back) = read_csv(&p).unwrap();
        assert_eq!(header, ["x", "y"]);
        assert_eq!(back, rows);
    }
}
