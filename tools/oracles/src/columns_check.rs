//! `columns-check`: `sniff-rs graph --columns` on generated CSV folders.
//!
//!   oracles columns-check [--bin PATH] [--seeds N] [--break]
//!
//! For each seed the check writes a folder of CSV tables whose column names
//! are one of a few spellings of a shared vocabulary (snake_case, camelCase,
//! Title Case) and whose types are mostly consistent per name, runs the
//! graph, and recomputes from what the `csv` crate reads and an independent
//! type inference: which column names are shared by two or more tables
//! (identical schemas count once), which tables have them, and where a name
//! has two types. The graph must agree on the column nodes, their
//! has_column links (a table, or the schema node of identical tables), and
//! every type difference must be a type_drift link.
//!
//! The old script used pandas to read the tables. The type inference here is
//! the one pandas applies to a column without empty cells: all integers is
//! `int`, else all numbers is `float`, else `str`. The draws follow Python's
//! `random.Random(seed)`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use crate::common::{graph_to_dir, items, parse_opts, text, verdict, write};
use crate::pyrandom::PyRandom;
use crate::sniff::Scratch;

const GENERIC: &str = "name names date time datetime timestamp type value values status description notes note comment
comments title label year month day week count total created created_at created_on updated updated_at updated_on
modified modified_at deleted_at text data flag active is_active order rank level size version source";
const SURROGATE: [&str; 14] = [
    "id",
    "uuid",
    "guid",
    "pk",
    "key",
    "oid",
    "rowid",
    "row_id",
    "row",
    "row_num",
    "row_number",
    "index",
    "idx",
    "level_0",
];

/// The name of a column as the graph spells it: lower case, words joined by
/// `_`, only ASCII letters and digits.
pub fn canon(name: &str) -> String {
    let mut out = String::new();
    let (mut need_sep, mut prev_lower) = (false, false);
    for c in name.chars() {
        if c.is_ascii_alphanumeric() {
            if c.is_ascii_uppercase() && prev_lower && need_sep {
                out.push('_');
            }
            out.push(c.to_ascii_lowercase());
            need_sep = true;
            prev_lower = c.is_ascii_lowercase() || c.is_ascii_digit();
        } else if need_sep {
            out.push('_');
            need_sep = false;
            prev_lower = false;
        }
    }
    if out.ends_with('_') {
        out.pop();
    }
    out
}

/// Names that the graph does not turn into column nodes.
pub fn generic(c: &str) -> bool {
    if c.len() < 2 || SURROGATE.contains(&c) || GENERIC.split_whitespace().any(|g| g == c) {
        return true;
    }
    let stem = c.trim_end_matches(|ch: char| ch.is_ascii_digit());
    stem != c
        && [
            "", "col", "column", "field", "unnamed", "var", "v", "x", "c",
        ]
        .contains(&stem.trim_end_matches('_'))
}

const VOCAB: [&str; 20] = [
    "customer_id",
    "order_total",
    "ship_date",
    "warehouse_code",
    "unit_price",
    "discount_rate",
    "region_code",
    "supplier_ref",
    "invoice_no",
    "sku_code",
    "carrier_name",
    "weight_kg",
    "tax_amount",
    "currency_code",
    "payment_method",
    "channel_code",
    "campaign_ref",
    "store_code",
    "latitude_deg",
    "longitude_deg",
];

const KINDS: [&str; 3] = ["int", "float", "str"];

fn spell(base: &str, rng: &mut PyRandom) -> String {
    let parts: Vec<&str> = base.split('_').collect();
    let title = |p: &str| {
        let mut cs = p.chars();
        cs.next()
            .map(|f| f.to_uppercase().collect::<String>() + cs.as_str())
            .unwrap_or_default()
    };
    let camel = parts[0].to_string() + &parts[1..].iter().map(|p| title(p)).collect::<String>();
    let spaced = parts.iter().map(|p| title(p)).collect::<Vec<_>>().join(" ");
    let options = [parts.join("_"), camel, spaced, parts.join("-")];
    rng.choice(&options).clone()
}

fn value(kind: &str, rng: &mut PyRandom, i: usize) -> String {
    match kind {
        "int" => rng.randint(1000, 90000).to_string(),
        "float" => {
            let x = rng.uniform(1.0, 500.0);
            // Python's round(x, 2): the correctly rounded two-digit decimal.
            let rounded: f64 = format!("{x:.2}").parse().unwrap_or(x);
            format!("{:?}", rounded + 0.5)
        }
        _ => {
            let w = rng.choice(&[
                "alpha", "bravo", "delta", "echo", "kilo", "lima", "oscar", "tango",
            ]);
            format!("{w}{}", i % 5)
        }
    }
}

/// A canonical column name to the tables that hold it: the files of one
/// schema, their count and the class of the column.
type Holders = BTreeMap<String, Vec<(Vec<String>, usize, &'static str)>>;

/// A table: its name and its columns as `(spelled name, kind)`.
pub type Tables = Vec<(String, Vec<(String, &'static str)>)>;

/// Writes the tables of one seed into `folder`.
pub fn make(folder: &Path, rng: &mut PyRandom) -> Result<Tables, String> {
    let base_kind: BTreeMap<&str, &'static str> =
        VOCAB.iter().map(|v| (*v, *rng.choice(&KINDS))).collect();
    let mut tables: Tables = Vec::new();
    let mut sets: Vec<BTreeSet<&str>> = Vec::new();
    for t in 0..rng.randint(10, 24) {
        let mut cols: Vec<&str> = Vec::new();
        let mut cs: BTreeSet<&str> = BTreeSet::new();
        for _ in 0..20 {
            let k = rng.randint(3, 8);
            cols = rng.sample(&VOCAB, k);
            cs = cols.iter().copied().collect();
            // No near-duplicates (the schema grouping has its own tests).
            if sets.iter().all(|s| {
                cs == *s || (cs.intersection(s).count() as f64 / cs.union(s).count() as f64) < 0.6
            }) {
                break;
            }
        }
        sets.push(cs);
        let kinds: BTreeMap<&str, &'static str> = cols
            .iter()
            .map(|c| {
                let kind: &'static str = if rng.random() > 0.15 {
                    base_kind[c]
                } else {
                    rng.choice(&KINDS)
                };
                (*c, kind)
            })
            .collect();
        let table: Vec<(String, &'static str)> =
            cols.iter().map(|c| (spell(c, rng), kinds[c])).collect();
        tables.push((format!("t{t:02}"), table.clone()));
        if rng.random() < 0.25 {
            // An identical twin.
            tables.push((format!("t{t:02}_copy"), table));
        }
    }
    for (name, cols) in &tables {
        let mut body = cols
            .iter()
            .map(|(n, _)| n.as_str())
            .collect::<Vec<_>>()
            .join(",");
        body.push('\n');
        for i in 0..rng.randint(12, 20) {
            let row: Vec<String> = cols.iter().map(|(_, k)| value(k, rng, i)).collect();
            body.push_str(&row.join(","));
            body.push('\n');
        }
        write(&folder.join(format!("{name}.csv")), body)?;
    }
    Ok(tables)
}

/// What an independent reader makes of a column of text cells.
fn class_of(cells: &[String]) -> &'static str {
    if cells.iter().all(|c| c.parse::<i64>().is_ok()) {
        "int"
    } else if cells.iter().all(|c| c.parse::<f64>().is_ok()) {
        "float"
    } else {
        "str"
    }
}

/// The canonical column names of a CSV file, each with its class.
fn read_classes(path: &Path) -> Result<BTreeMap<String, &'static str>, String> {
    let mut reader =
        csv::Reader::from_path(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let headers: Vec<String> = reader
        .headers()
        .map_err(|e| e.to_string())?
        .iter()
        .map(String::from)
        .collect();
    let mut cells: Vec<Vec<String>> = vec![Vec::new(); headers.len()];
    for record in reader.records() {
        let record = record.map_err(|e| e.to_string())?;
        for (i, cell) in record.iter().enumerate() {
            cells[i].push(cell.to_string());
        }
    }
    Ok(headers
        .iter()
        .zip(&cells)
        .map(|(h, c)| (canon(h), class_of(c)))
        .collect())
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["seeds"])?;
    let seeds = opts.num("seeds", 20)?;
    let scratch = Scratch::new("columns")?;
    let mut bad = 0;
    for seed in 1..=seeds as u32 {
        let mut rng = PyRandom::new(seed);
        let folder = scratch.0.join(format!("in{seed}"));
        std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        make(&folder, &mut rng)?;
        let out = scratch.0.join(format!("out{seed}"));
        let g = match graph_to_dir(&opts.bin, &folder, &out, &["--columns"]) {
            Ok(g) => g,
            Err(e) => {
                println!("{seed} graph failed: {e}");
                bad += 1;
                continue;
            }
        };
        // What the independent reader finds, per file (sorted by name).
        let mut files: Vec<String> = std::fs::read_dir(&folder)
            .map_err(|e| e.to_string())?
            .flatten()
            .map(|e| e.file_name().to_string_lossy().to_string())
            .collect();
        files.sort();
        let mut info: BTreeMap<String, BTreeMap<String, &'static str>> = BTreeMap::new();
        for f in &files {
            info.insert(f.clone(), read_classes(&folder.join(f))?);
        }
        let mut twins: BTreeMap<Vec<String>, Vec<String>> = BTreeMap::new();
        for (f, cols) in &info {
            twins
                .entry(cols.keys().cloned().collect())
                .or_default()
                .push(f.clone());
        }
        // canon name -> (the files of one schema, their count, the class)
        let mut holders: Holders = BTreeMap::new();
        for (key, fs) in &twins {
            for c in key {
                if generic(c) {
                    continue;
                }
                holders
                    .entry(c.clone())
                    .or_default()
                    .push((fs.clone(), fs.len(), info[&fs[0]][c]));
            }
        }
        let want_nodes: BTreeMap<&String, usize> = holders
            .iter()
            .filter(|(_, hs)| hs.len() >= 2)
            .map(|(c, hs)| (c, hs.iter().map(|h| h.1).sum()))
            .collect();
        let got_nodes: BTreeMap<String, &serde_json::Value> = items(&g, "nodes")
            .iter()
            .filter(|n| text(n, "type") == "column")
            .map(|n| (text(n, "id").trim_start_matches("column:").to_string(), n))
            .collect();
        let mut problems: Vec<String> = Vec::new();
        for (c, n) in &want_nodes {
            match got_nodes.get(*c) {
                None => problems.push(format!("missing node {c}")),
                Some(node) => {
                    let tables = node["tables"].as_u64().unwrap_or(0) as usize;
                    if tables != *n {
                        problems.push(format!("{c}: tables {tables} != {n}"));
                    }
                }
            }
        }
        for c in got_nodes.keys() {
            if !want_nodes.contains_key(c) {
                problems.push(format!("unexpected node {c}"));
            }
        }
        let has: BTreeSet<(String, String)> = items(&g, "links")
            .iter()
            .filter(|l| text(l, "relation") == "has_column")
            .map(|l| (text(l, "source").to_string(), text(l, "target").to_string()))
            .collect();
        for (c, hs) in &holders {
            if !want_nodes.contains_key(c) {
                continue;
            }
            let target = format!("column:{c}");
            for (fs, cnt, _) in hs {
                if *cnt == 1 {
                    if !has.contains(&(fs[0].clone(), target.clone())) {
                        problems.push(format!("missing has_column {} -> {c}", fs[0]));
                    }
                } else if !has
                    .iter()
                    .any(|(s, t)| *t == target && s.starts_with("schema:"))
                {
                    problems.push(format!("missing schema has_column for {fs:?} -> {c}"));
                }
            }
        }
        let mut expected_links: usize = holders
            .iter()
            .filter(|(c, _)| want_nodes.contains_key(c))
            .map(|(_, hs)| hs.len())
            .sum();
        if opts.broken {
            // A wrong expectation: one link more than the graph has.
            expected_links += 1;
        }
        let actual_links = has
            .iter()
            .filter(|(_, t)| want_nodes.contains_key(&t.trim_start_matches("column:").to_string()))
            .count();
        if expected_links != actual_links {
            problems.push(format!(
                "has_column links {actual_links} != {expected_links}"
            ));
        }
        // Type drift: classes that differ must be drift links.
        let drift: BTreeSet<(String, String)> = items(&g, "links")
            .iter()
            .filter(|l| text(l, "relation") == "type_drift")
            .map(|l| (text(l, "source").to_string(), text(l, "target").to_string()))
            .collect();
        for (c, hs) in &holders {
            if !want_nodes.contains_key(c) {
                continue;
            }
            let mut classes: BTreeMap<&str, usize> = BTreeMap::new();
            for (_, cnt, k) in hs {
                *classes.entry(k).or_default() += cnt;
            }
            if classes.len() > 1 {
                let top = classes.values().copied().max().unwrap_or(0);
                if classes.values().filter(|v| **v == top).count() == 1 {
                    let majority = *classes
                        .iter()
                        .find(|(_, v)| **v == top)
                        .map(|(k, _)| k)
                        .unwrap_or(&"");
                    let target = format!("column:{c}");
                    for (fs, _, k) in hs {
                        let seen = drift.iter().any(|(s, t)| {
                            *t == target && (*s == fs[0] || s.starts_with("schema:"))
                        });
                        if *k != majority && !seen {
                            problems.push(format!(
                                "missing type_drift {} -> {c} ({k} vs {majority})",
                                fs[0]
                            ));
                        }
                    }
                }
            }
        }
        if problems.is_empty() {
            println!(
                "seed {seed}: ok ({} column nodes, {} tables)",
                want_nodes.len(),
                info.len()
            );
        } else {
            bad += 1;
            println!("seed {seed}: {} problems", problems.len());
            for p in problems.iter().take(6) {
                println!("    {p}");
            }
        }
    }
    verdict(bad, "seed(s) differ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canon_joins_the_words_of_each_spelling_with_underscores() {
        for spelling in ["customer_id", "customerId", "Customer Id", "customer-id"] {
            assert_eq!(canon(spelling), "customer_id", "{spelling}");
        }
        assert_eq!(canon("Latitude Deg"), "latitude_deg");
        assert_eq!(canon("  odd__name--"), "odd_name");
    }

    #[test]
    fn generic_names_have_no_column_node() {
        for g in ["id", "name", "created_at", "col1", "field_2", "x", "a"] {
            assert!(generic(g), "{g}");
        }
        for s in ["customer_id", "sku_code", "order_total"] {
            assert!(!generic(s), "{s}");
        }
    }

    #[test]
    fn the_type_inference_reads_what_pandas_reads() {
        let v = |xs: &[&str]| xs.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(class_of(&v(&["1", "20", "-3"])), "int");
        assert_eq!(class_of(&v(&["1", "2.5"])), "float");
        assert_eq!(class_of(&v(&["3.0", "4.0"])), "float");
        assert_eq!(class_of(&v(&["1", "alpha"])), "str");
    }

    /// The generated tables are what the generator says: each file has its
    /// header and 12 to 20 rows, and the folder is the same for the same seed.
    #[test]
    fn make_writes_the_same_folder_for_the_same_seed() {
        let scratch = Scratch::new("columns-test").unwrap();
        let (a, b) = (scratch.0.join("a"), scratch.0.join("b"));
        for dir in [&a, &b] {
            std::fs::create_dir_all(dir).unwrap();
            make(dir, &mut PyRandom::new(3)).unwrap();
        }
        let mut names: Vec<_> = std::fs::read_dir(&a)
            .unwrap()
            .flatten()
            .map(|e| e.file_name())
            .collect();
        names.sort();
        assert!(names.len() >= 10);
        for n in names {
            let (x, y) = (
                std::fs::read_to_string(a.join(&n)).unwrap(),
                std::fs::read_to_string(b.join(&n)).unwrap(),
            );
            assert_eq!(x, y);
            let rows = x.lines().count() - 1;
            assert!((12..=20).contains(&rows), "{n:?} has {rows} rows");
        }
    }
}
