//! `export-formats-check`: the graph exports `sniff-rs graph --export
//! gexf,jsonld,mermaid,sqlite`.
//!
//!   oracles export-formats-check [--bin PATH] [--writer PATH] [--fuzz N] [--break]
//!
//! Run from the repository root, after `cargo +nightly build --release
//! --example sqlite_write`.
//!
//! 1. The SQLite writer: random tables (every integer width from one byte to
//!    eight, floats, empty / short / page-sized / huge text, nulls, rowids
//!    that need nine-byte varints, up to 60,000 rows so the b-tree has
//!    interior levels, rows of 100 KB so they spill into overflow pages).
//!    Each database must pass SQLite's own `PRAGMA integrity_check` and read
//!    back, through `rusqlite` (the real SQLite library), to exactly what was
//!    written.
//! 2. The exports of real graphs, each read by an independent program and
//!    compared with graph.json: SQLite by `rusqlite`; GEXF by `roxmltree`;
//!    JSON-LD by `oxjsonld` (the statements and the `Link` resources);
//!    Mermaid by `merman-core`, a Rust port of the Mermaid parser, plus the
//!    node and edge counts of the text. Folders whose file names hold quotes,
//!    brackets, `|`, `#`, `<`, `;` and backslashes are included.
//!
//! The old script used Python's `sqlite3`, NetworkX, rdflib and the Mermaid
//! parser run under Node. The NetworkX read of a GEXF file (which refuses a
//! graph that mixes directed and undirected links) is not repeated: no Rust
//! crate reads GEXF. The draws follow Python's `random.Random(77)`.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::{Command, Stdio};

use rusqlite::types::Value as Sql;
use serde_json::{Value, json};

use crate::common::{graph_to_dir, items, parse_opts, read_json, text, verdict, write};
use crate::pyrandom::PyRandom;
use crate::sniff::Scratch;

const INTS: [i64; 25] = [
    0,
    1,
    -1,
    2,
    -2,
    127,
    -128,
    128,
    -129,
    32767,
    -32768,
    32768,
    8388607,
    -8388608,
    8388608,
    2147483647,
    -2147483648,
    2147483648,
    140737488355327,
    -140737488355328,
    140737488355328,
    1 << 62,
    -(1 << 62),
    i64::MAX,
    i64::MIN,
];

fn texts() -> Vec<String> {
    vec![
        String::new(),
        "a".into(),
        "hello world".into(),
        "héllo wörld ✓ 日本語 🙂".into(),
        "x".repeat(100),
        "y".repeat(4060),
        "z".repeat(4061),
        "w".repeat(4062),
        "v".repeat(5000),
        "u".repeat(12000),
    ]
}

/// A cell: what the writer is given and what a reader must give back.
fn value(rng: &mut PyRandom, big: bool, texts: &[String]) -> Sql {
    let r = rng.random();
    if r < 0.12 {
        return Sql::Null;
    }
    if r < 0.40 {
        return Sql::Integer(if rng.random() < 0.5 {
            *rng.choice(&INTS)
        } else {
            rng.randint_i(-1_000_000, 1_000_000)
        });
    }
    if r < 0.55 {
        let list = [
            0.0,
            1.5,
            -2.25,
            3.141592653589793,
            1e-300,
            1e300,
            rng.uniform(-1e6, 1e6),
        ];
        return Sql::Real(*rng.choice(&list));
    }
    if big && rng.random() < 0.05 {
        let n = *rng.choice(&[100_000, 70_000, 9000]);
        let s: String = (0..n).map(|_| rng.choice_char("abcdefghij é日")).collect();
        return Sql::Text(s);
    }
    let t = rng.choice(texts).clone();
    if rng.random() < 0.4 {
        Sql::Text(format!("{t}{}", rng.randint(0, 99)))
    } else {
        Sql::Text(t)
    }
}

fn json_of(v: &Sql) -> Value {
    match v {
        Sql::Null => Value::Null,
        Sql::Integer(i) => json!(i),
        Sql::Real(f) => json!(f),
        Sql::Text(s) => json!(s),
        Sql::Blob(_) => Value::Null,
    }
}

struct Table {
    name: String,
    alias: bool,
    rows: Vec<(i64, Vec<Sql>)>,
    sql: String,
}

fn writer_case(
    rng: &mut PyRandom,
    writer: &str,
    tmp: &Path,
    idx: usize,
    broken: bool,
) -> Result<(bool, usize, u64), String> {
    let texts = texts();
    let mut tables: Vec<Table> = Vec::new();
    for t in 0..rng.randint(1, 4) {
        let ncols = rng.randint(1, 6);
        let alias = rng.random() < 0.5;
        let nrows = if idx % 7 == 0 {
            *rng.choice(&[0, 1, 5, 40, 200, 3000, 20000, 60000])
        } else {
            *rng.choice(&[0, 1, 5, 40, 200, 1500])
        };
        let mut rows = Vec::new();
        let mut rid: i64 = *rng.choice(&[1, 1, 1, 1i64 << 40, 1i64 << 56]);
        for _ in 0..nrows {
            rid += *rng.choice(&[1, 1, 1, 2, 300, 70000]);
            let mut vals: Vec<Sql> = (0..ncols).map(|_| value(rng, nrows < 50, &texts)).collect();
            if alias {
                vals[0] = Sql::Null;
            }
            rows.push((rid, vals));
        }
        let defs: Vec<String> = (0..ncols)
            .map(|i| {
                if alias && i == 0 {
                    "c0 INTEGER PRIMARY KEY".to_string()
                } else {
                    format!("c{i}")
                }
            })
            .collect();
        tables.push(Table {
            name: format!("t{t}"),
            alias,
            rows,
            sql: format!("CREATE TABLE t{t} ({})", defs.join(", ")),
        });
    }
    let spec = json!({
        "tables": tables.iter().map(|t| json!({
            "name": t.name,
            "sql": t.sql,
            "rows": t.rows.iter().map(|(rid, vals)| json!([rid, vals.iter().map(json_of).collect::<Vec<_>>()])).collect::<Vec<_>>(),
        })).collect::<Vec<_>>(),
        "views": [["v0", "CREATE VIEW v0 AS SELECT * FROM t0"]],
    });
    let path = tmp.join(format!("w{idx}.sqlite"));
    let mut child = Command::new(writer)
        .arg(&path)
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("{writer}: {e}"))?;
    {
        use std::io::Write;
        let stdin = child.stdin.as_mut().ok_or("no stdin")?;
        stdin
            .write_all(spec.to_string().as_bytes())
            .map_err(|e| e.to_string())?;
    }
    let out = child.wait_with_output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(format!(
            "{writer}: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    let con = rusqlite::Connection::open(&path).map_err(|e| e.to_string())?;
    let integrity: String = con
        .query_row("pragma integrity_check", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let mut ok = integrity == "ok";
    for t in &tables {
        let mut stmt = con
            .prepare(&format!("select rowid, * from {} order by rowid", t.name))
            .map_err(|e| e.to_string())?;
        let width = stmt.column_count();
        let got: Vec<Vec<Sql>> = stmt
            .query_map([], |r| (0..width).map(|i| r.get::<_, Sql>(i)).collect())
            .map_err(|e| e.to_string())?
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        let want: Vec<Vec<Sql>> = t
            .rows
            .iter()
            .map(|(rid, vals)| {
                let mut v = vals.clone();
                if t.alias {
                    v[0] = Sql::Integer(*rid);
                }
                let mut row = vec![Sql::Integer(*rid)];
                row.extend(v);
                row
            })
            .collect();
        if got != want {
            ok = false;
        }
    }
    let view_rows: i64 = con
        .query_row("select count(*) from v0", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    ok = ok && view_rows as usize == tables[0].rows.len();
    if broken {
        ok = false;
    }
    let rows = tables.iter().map(|t| t.rows.len()).sum();
    let size = std::fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
    Ok((ok, rows, size))
}

fn graph_with_exports(
    bin: &str,
    folder: &Path,
    tmp: &Path,
    name: &str,
) -> Result<(std::path::PathBuf, Value), String> {
    let out = tmp.join(name);
    let flags = [
        "--export",
        "gexf,jsonld,mermaid,sqlite",
        "--columns",
        "--people",
        "--folders",
    ];
    let g = graph_to_dir(bin, folder, &out, &flags)?;
    Ok((out, g))
}

fn opt_str(v: &Value, key: &str) -> Option<String> {
    v.get(key).and_then(|x| x.as_str()).map(String::from)
}

fn check_sqlite(out: &Path, g: &Value) -> Result<bool, String> {
    let con = rusqlite::Connection::open(out.join("graph.sqlite")).map_err(|e| e.to_string())?;
    let integrity: String = con
        .query_row("pragma integrity_check", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    let mut ok = integrity == "ok";
    type NodeRow = (
        i64,
        String,
        String,
        String,
        String,
        Option<String>,
        i64,
        i64,
    );
    let mut stmt = con
        .prepare("select id, node_id, label, type, file_type, source_file, community, degree from nodes order by id")
        .map_err(|e| e.to_string())?;
    let nodes: Vec<NodeRow> = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    let gn = items(g, "nodes");
    ok &= nodes.len() == gn.len();
    let mut index: BTreeMap<String, i64> = BTreeMap::new();
    for (row, n) in nodes.iter().zip(gn) {
        index.insert(text(n, "id").to_string(), row.0);
        ok &= row.1 == text(n, "id")
            && row.2 == text(n, "label")
            && row.3 == text(n, "type")
            && row.4 == text(n, "file_type")
            && row.5 == opt_str(n, "source_file")
            && Some(row.6 as u64) == n["community"].as_u64()
            && Some(row.7 as u64) == n["degree"].as_u64();
    }
    let mut stmt = con
        .prepare(
            "select id, source, target, relation, confidence, score, weight, directed, provenance, by_who, label from links order by id",
        )
        .map_err(|e| e.to_string())?;
    type LinkRow = (
        i64,
        i64,
        i64,
        String,
        String,
        f64,
        f64,
        i64,
        String,
        Option<String>,
        Option<String>,
    );
    let links: Vec<LinkRow> = stmt
        .query_map([], |r| {
            Ok((
                r.get(0)?,
                r.get(1)?,
                r.get(2)?,
                r.get(3)?,
                r.get(4)?,
                r.get(5)?,
                r.get(6)?,
                r.get(7)?,
                r.get(8)?,
                r.get(9)?,
                r.get(10)?,
            ))
        })
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    let gl = items(g, "links");
    ok &= links.len() == gl.len();
    let mut ev = con
        .prepare("select text from evidence where link = ? order by seq")
        .map_err(|e| e.to_string())?;
    for (row, l) in links.iter().zip(gl) {
        ok &= Some(row.1) == index.get(text(l, "source")).copied()
            && Some(row.2) == index.get(text(l, "target")).copied();
        ok &= row.3 == text(l, "relation")
            && row.4 == text(l, "confidence")
            && Some(row.5) == l["confidence_score"].as_f64()
            && Some(row.6) == l["weight"].as_f64();
        ok &= (row.7 != 0) == l.get("directed").and_then(|d| d.as_bool()).unwrap_or(false);
        ok &= row.8
            == l.get("provenance")
                .and_then(|p| p.as_str())
                .unwrap_or("extracted");
        ok &= row.9 == opt_str(l, "by") && row.10 == opt_str(l, "label");
        let evidence: Vec<String> = ev
            .query_map([row.0], |r| r.get(0))
            .map_err(|e| e.to_string())?
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        let want: Vec<String> = items(l, "evidence")
            .iter()
            .filter_map(|e| e.as_str().map(String::from))
            .collect();
        ok &= evidence == want;
    }
    let mut stmt = con
        .prepare("select label, size from communities order by id")
        .map_err(|e| e.to_string())?;
    let comms: Vec<(String, i64)> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    let want_comms: Vec<(String, i64)> = items(&g["graph"], "communities")
        .iter()
        .map(|c| {
            (
                text(c, "label").to_string(),
                c["size"].as_i64().unwrap_or(-1),
            )
        })
        .collect();
    ok &= comms == want_comms;
    let names: i64 = con
        .query_row("select count(*) from link_names", [], |r| r.get(0))
        .map_err(|e| e.to_string())?;
    ok &= names as usize == gl.len();
    let mut stmt = con
        .prepare("select key, value from meta")
        .map_err(|e| e.to_string())?;
    let meta: BTreeMap<String, String> = stmt
        .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
        .map_err(|e| e.to_string())?
        .collect::<Result<_, _>>()
        .map_err(|e| e.to_string())?;
    ok &= meta.get("nodes") == Some(&gn.len().to_string())
        && meta.get("links") == Some(&gl.len().to_string());
    Ok(ok)
}

fn check_gexf(out: &Path, g: &Value) -> Result<bool, String> {
    let xml = std::fs::read_to_string(out.join("graph.gexf")).map_err(|e| e.to_string())?;
    let doc = roxmltree::Document::parse(&xml).map_err(|e| format!("graph.gexf: {e}"))?;
    let ns = "http://www.gexf.net/1.2draft";
    let root = doc.root_element();
    let mut ok = root.attribute("version") == Some("1.2");
    let named = |n: &roxmltree::Node, tag: &str| {
        n.is_element() && n.tag_name().name() == tag && n.tag_name().namespace() == Some(ns)
    };
    let mut titles: BTreeMap<String, String> = BTreeMap::new();
    for attrs in root
        .descendants()
        .filter(|n| named(n, "attributes") && n.attribute("class") == Some("node"))
    {
        for a in attrs.children().filter(|c| c.is_element()) {
            titles.insert(
                a.attribute("id").unwrap_or("").to_string(),
                a.attribute("title").unwrap_or("").to_string(),
            );
        }
    }
    let nodes_el = root.descendants().find(|n| named(n, "nodes"));
    let xml_nodes: Vec<_> = nodes_el
        .map(|n| n.children().filter(|c| named(c, "node")).collect())
        .unwrap_or_default();
    let gn = items(g, "nodes");
    ok &= xml_nodes.len() == gn.len();
    let mut by_xml: BTreeMap<String, String> = BTreeMap::new();
    for (x, n) in xml_nodes.iter().zip(gn) {
        let vals: BTreeMap<String, String> = x
            .descendants()
            .filter(|d| named(d, "attvalue"))
            .map(|v| {
                (
                    titles
                        .get(v.attribute("for").unwrap_or(""))
                        .cloned()
                        .unwrap_or_default(),
                    v.attribute("value").unwrap_or("").to_string(),
                )
            })
            .collect();
        ok &= x.attribute("label") == Some(text(n, "label"))
            && vals.get("node_id").map(String::as_str) == Some(text(n, "id"))
            && vals.get("type").map(String::as_str) == Some(text(n, "type"))
            && vals.get("community").and_then(|c| c.parse::<u64>().ok()) == n["community"].as_u64()
            && vals.get("file_type").map(String::as_str) == Some(text(n, "file_type"));
        by_xml.insert(
            x.attribute("id").unwrap_or("").to_string(),
            text(n, "id").to_string(),
        );
    }
    let edges_el = root.descendants().find(|n| named(n, "edges"));
    let xml_edges: Vec<_> = edges_el
        .map(|n| n.children().filter(|c| named(c, "edge")).collect())
        .unwrap_or_default();
    let gl = items(g, "links");
    ok &= xml_edges.len() == gl.len();
    for (x, l) in xml_edges.iter().zip(gl) {
        let s = by_xml
            .get(x.attribute("source").unwrap_or(""))
            .map(String::as_str);
        let t = by_xml
            .get(x.attribute("target").unwrap_or(""))
            .map(String::as_str);
        ok &= s == Some(text(l, "source")) && t == Some(text(l, "target"));
        let directed = l.get("directed").and_then(|d| d.as_bool()).unwrap_or(false);
        ok &= x.attribute("type") == Some(if directed { "directed" } else { "undirected" });
        ok &= x.attribute("label") == Some(text(l, "relation"));
        let weight: f64 = x
            .attribute("weight")
            .and_then(|w| w.parse().ok())
            .unwrap_or(f64::NAN);
        ok &= (weight - l["weight"].as_f64().unwrap_or(f64::NAN)).abs() < 1e-9;
        let vals: BTreeMap<String, String> = x
            .descendants()
            .filter(|d| named(d, "attvalue"))
            .map(|v| {
                (
                    v.attribute("for").unwrap_or("").to_string(),
                    v.attribute("value").unwrap_or("").to_string(),
                )
            })
            .collect();
        let evidence: Vec<&str> = items(l, "evidence")
            .iter()
            .filter_map(|e| e.as_str())
            .collect();
        ok &= vals.get("3").map(String::as_str) == Some(evidence.join("; ").as_str());
    }
    Ok(ok)
}

fn check_jsonld(out: &Path, g: &Value) -> Result<bool, String> {
    use oxrdf::{NamedOrBlankNode, Term};
    let bytes = std::fs::read(out.join("graph.jsonld")).map_err(|e| e.to_string())?;
    let subject = |s: &NamedOrBlankNode| match s {
        NamedOrBlankNode::NamedNode(n) => n.as_str().to_string(),
        NamedOrBlankNode::BlankNode(b) => format!("_:{}", b.as_str()),
    };
    let object = |o: &Term| match o {
        Term::NamedNode(n) => n.as_str().to_string(),
        Term::BlankNode(b) => format!("_:{}", b.as_str()),
        Term::Literal(l) => l.value().to_string(),
    };
    let mut triples: Vec<(String, String, String, bool)> = Vec::new();
    for q in oxjsonld::JsonLdParser::new().for_reader(bytes.as_slice()) {
        let q = q.map_err(|e| format!("graph.jsonld: {e}"))?;
        let is_literal = matches!(q.object, Term::Literal(_));
        triples.push((
            subject(&q.subject),
            q.predicate.as_str().to_string(),
            object(&q.object),
            is_literal,
        ));
    }
    let v = "urn:sniff-rs:vocab:";
    let rdf_type = "http://www.w3.org/1999/02/22-rdf-syntax-ns#type";
    let rdfs_label = "http://www.w3.org/2000/01/rdf-schema#label";
    let mut ok = true;
    let mut node_iris: BTreeMap<String, String> = BTreeMap::new();
    for n in items(g, "nodes") {
        let iri = triples
            .iter()
            .filter(|(_, p, o, lit)| *p == format!("{v}nodeId") && *lit && o == text(n, "id"))
            .map(|(s, _, _, _)| s.clone())
            .next_back();
        let Some(iri) = iri else {
            ok = false;
            continue;
        };
        let label = triples
            .iter()
            .find(|(s, p, _, _)| *s == iri && p == rdfs_label)
            .map(|(_, _, o, _)| o.as_str());
        ok &= label == Some(text(n, "label"));
        node_iris.insert(text(n, "id").to_string(), iri);
    }
    let link_class = format!("{v}Link");
    let link_nodes: Vec<&String> = triples
        .iter()
        .filter(|(_, p, o, _)| p == rdf_type && *o == link_class)
        .map(|(s, _, _, _)| s)
        .collect();
    ok &= link_nodes.len() == items(g, "links").len();
    let mut links: BTreeMap<(String, String, String), Vec<Vec<String>>> = BTreeMap::new();
    for s in link_nodes {
        let get = |pred: &str| {
            triples
                .iter()
                .find(|(x, p, _, _)| x == s && *p == format!("{v}{pred}"))
                .map(|(_, _, o, _)| o.clone())
        };
        let (src, tgt, rel) = (get("linkSource"), get("linkTarget"), get("relation"));
        let mut ev: Vec<String> = triples
            .iter()
            .filter(|(x, p, _, _)| x == s && *p == format!("{v}evidence"))
            .map(|(_, _, o, _)| o.clone())
            .collect();
        ev.sort();
        if let (Some(src), Some(tgt), Some(rel)) = (src, tgt, rel) {
            // The plain statement exists too.
            ok &= triples.iter().any(|(a, p, o, _)| {
                *a == src && *p == format!("urn:sniff-rs:rel:{rel}") && *o == tgt
            });
            links.entry((src, tgt, rel)).or_default().push(ev);
        } else {
            ok = false;
        }
    }
    for l in items(g, "links") {
        let (Some(s), Some(t)) = (
            node_iris.get(text(l, "source")),
            node_iris.get(text(l, "target")),
        ) else {
            ok = false;
            continue;
        };
        let key = (s.clone(), t.clone(), text(l, "relation").to_string());
        let mut want: Vec<String> = items(l, "evidence")
            .iter()
            .filter_map(|e| e.as_str().map(String::from))
            .collect();
        want.sort();
        want.dedup();
        ok &= links
            .get(&key)
            .is_some_and(|all| all.iter().any(|e| *e == want));
    }
    Ok(ok)
}

fn check_mermaid(out: &Path, g: &Value) -> Result<bool, String> {
    let body = std::fs::read_to_string(out.join("graph.mmd")).map_err(|e| e.to_string())?;
    let mut ok = true;
    match merman_core::SemanticParser::new().parse_diagram_sync(&body) {
        Ok(_) => {}
        Err(e) => {
            println!("  mermaid: {e}");
            ok = false;
        }
    }
    let nodes = body
        .lines()
        .filter(|l| l.starts_with("  n") && l.contains("[\""))
        .count();
    let edges = body
        .lines()
        .filter(|l| l.contains("|\"") && l.starts_with("  n"))
        .count();
    let gn = items(g, "nodes").len();
    if gn <= 120 {
        let non_self = items(g, "links")
            .iter()
            .filter(|l| text(l, "source") != text(l, "target"))
            .count();
        ok &= nodes == gn && edges == non_self;
    } else {
        ok &= nodes == 120;
    }
    Ok(ok)
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["writer", "fuzz"])?;
    let writer = opts
        .get("writer")
        .unwrap_or("target/release/examples/sqlite_write")
        .to_string();
    let fuzz = opts.num("fuzz", 40)?;
    let scratch = Scratch::new("export-formats")?;
    let tmp = &scratch.0;
    let mut rng = PyRandom::new(77);
    let mut bad = 0;
    let (mut rows, mut size) = (0, 0);
    for i in 0..fuzz {
        let (ok, n, sz) = writer_case(&mut rng, &writer, tmp, i, opts.broken && i == 0)?;
        rows += n;
        size = size.max(sz);
        if !ok {
            bad += 1;
            println!("WRITER DIFF case {i}");
        }
    }
    println!(
        "sqlite writer: {fuzz} databases, {rows} rows, largest {} KiB, integrity_check and read-back {}",
        size / 1024,
        if bad == 0 { "ok" } else { "FAILED" }
    );
    let fixtures = Path::new("tests/fixtures");
    let mut folders: Vec<std::path::PathBuf> = [
        "edge_graph_lineage",
        "edge_graph_sources",
        "edge_graph_people",
        "edge_knowledge_graph",
        "edge_graph_code",
        "edge_graph_columns",
        "edge_graph_audio",
        "edge_graph_images",
        "edge_graph_geotime",
    ]
    .iter()
    .map(|n| fixtures.join(n))
    .collect();
    // Hostile names, and a bigger folder that needs interior b-tree pages.
    let hostile = tmp.join("hostile");
    let long_name = format!("{}.txt", "x".repeat(150));
    let names = [
        "we\"ird.txt",
        "br[ack]ets (and) {braces}.txt",
        "pipe|bar#hash.txt",
        "less<than>greater.txt",
        "semi;colon&amp.txt",
        "back\\slash`tick`.txt",
        "%% comment.txt",
        "emoji 🙂 日本語.txt",
        long_name.as_str(),
        "classDef.txt",
        "end.txt",
        "graph TD.txt",
    ];
    for n in names {
        write(
            &hostile.join(n),
            "alpha bravo charlie delta echo foxtrot golf hotel india juliet kilo lima\n".repeat(3),
        )?;
    }
    let big = tmp.join("big");
    for i in 0..1500 {
        let line = format!(
            "contact user{}@example.org about project{} and ticket{}\n",
            i % 40,
            i % 25,
            i % 300
        );
        write(&big.join(format!("doc_{i:04}.txt")), line.repeat(2))?;
    }
    folders.push(hostile);
    folders.push(big);
    for (k, folder) in folders.iter().enumerate() {
        if !folder.exists() {
            continue;
        }
        let (out, g) = graph_with_exports(&opts.bin, folder, tmp, &format!("o{k}"))?;
        let _ = read_json(&out.join("graph.json"))?;
        let mut res: Vec<(&str, bool)> = vec![
            ("sqlite", check_sqlite(&out, &g)?),
            ("gexf", check_gexf(&out, &g)?),
            ("jsonld", check_jsonld(&out, &g)?),
            ("mermaid", check_mermaid(&out, &g)?),
        ];
        if opts.broken && k == 0 {
            res[1].1 = false;
        }
        let fails: Vec<&str> = res.iter().filter(|(_, v)| !v).map(|(n, _)| *n).collect();
        if !fails.is_empty() {
            bad += 1;
        }
        println!(
            "{}: {} nodes, {} links: {}",
            folder
                .file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            items(&g, "nodes").len(),
            items(&g, "links").len(),
            if fails.is_empty() {
                "ok".to_string()
            } else {
                format!("FAILED {}", fails.join(","))
            }
        );
    }
    println!(
        "{}",
        if bad == 0 {
            "ok".to_string()
        } else {
            format!("{bad} problem(s)")
        }
    );
    verdict(bad, "problem(s)")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The Mermaid parser accepts a flowchart as `sniff-rs` writes it, and it
    /// does reject text that is no diagram.
    #[test]
    fn merman_accepts_a_flowchart_and_rejects_nonsense() {
        let parser = merman_core::SemanticParser::new();
        let good = "flowchart LR\n  n0[\"a\"] -->|\"x\"| n1[\"b\"]\n";
        assert!(parser.parse_diagram_sync(good).is_ok());
        assert!(
            parser
                .parse_diagram_sync("this is not a diagram\n")
                .is_err()
        );
    }

    /// The cell generator makes every kind of value, and the page-sized and
    /// huge texts appear for the small tables.
    #[test]
    fn values_cover_every_kind() {
        let mut rng = PyRandom::new(77);
        let texts = texts();
        let (mut null, mut int, mut real, mut text, mut long) = (0, 0, 0, 0, 0);
        for _ in 0..4000 {
            match value(&mut rng, true, &texts) {
                Sql::Null => null += 1,
                Sql::Integer(_) => int += 1,
                Sql::Real(_) => real += 1,
                Sql::Text(t) if t.len() > 8000 => long += 1,
                Sql::Text(_) => text += 1,
                Sql::Blob(_) => unreachable!(),
            }
        }
        assert!(
            null > 200 && int > 800 && real > 300 && text > 1000 && long > 0,
            "{null} {int} {real} {text} {long}"
        );
    }

    /// The real SQLite library reads back a database that it wrote, with the
    /// same checks that the writer's output must pass.
    #[test]
    fn rusqlite_reads_integers_of_every_width() {
        let con = rusqlite::Connection::open_in_memory().unwrap();
        con.execute_batch("create table t (a)").unwrap();
        for v in INTS {
            con.execute("insert into t values (?)", [v]).unwrap();
        }
        let back: Vec<Sql> = con
            .prepare("select a from t order by rowid")
            .unwrap()
            .query_map([], |r| r.get::<_, Sql>(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(
            back,
            INTS.iter().map(|v| Sql::Integer(*v)).collect::<Vec<_>>()
        );
        let integrity: String = con
            .query_row("pragma integrity_check", [], |r| r.get(0))
            .unwrap();
        assert_eq!(integrity, "ok");
    }
}
