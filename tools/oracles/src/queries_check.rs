//! `queries-check`: `sniff-rs search`, `neighbors`, `subgraph` and
//! `communities`.
//!
//!   oracles queries-check [--bin PATH] [--queries N] [--seed N] [--break]
//!
//! Each query command is compared with an independent implementation on the
//! graph.json of every graph under `tests/fixtures` (`edge_graph_*`,
//! `edge_knowledge_graph`). Run it from the repository root.
//!
//! * search: SQLite FTS5's own `bm25()` (real SQLite, bundled in `rusqlite`)
//!   over a table with the same five fields (weights 4, 3, 2, 1, 0.5;
//!   `unicode61 remove_diacritics 0`). The ranked nodes and every score must
//!   agree.
//! * neighbors: `petgraph` shortest-path lengths (nodes and distances), and
//!   the `via` of each node must be one step nearer and adjacent.
//! * subgraph: `petgraph` distances from the seeds and the induced multigraph;
//!   the output must also validate against `src/graph.schema.json`
//!   (the `jsonschema` crate).
//! * communities: sizes, internal and boundary link counts from the link
//!   list, and the modularity from the definition that networkx uses
//!   (`sum over communities of L_c/m - (D_c/2m)^2`, written here by hand: no
//!   Rust crate computes it).
//!
//! The old script used networkx, `jsonschema` and `sqlite3`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use petgraph::algo::dijkstra;
use petgraph::graph::{NodeIndex, UnGraph};
use petgraph::visit::EdgeRef;
use serde_json::Value;

use crate::common::{items, parse_opts, read_json, text, verdict};
use crate::pyrandom::PyRandom;
use crate::sniff::{Scratch, run as run_bin};

const WEIGHTS: &str = "4, 3, 2, 1, 0.5";

fn fields(doc: &Value, n: &Value) -> [String; 5] {
    let mut terms: Vec<&str> = Vec::new();
    for k in ["top_terms", "column_names", "columns"] {
        terms.extend(items(n, k).iter().filter_map(|v| v.as_str()));
    }
    let kind = [
        text(n, "type"),
        text(n, "file_type"),
        text(n, "entity_kind"),
    ]
    .join(" ");
    let community = n["community"].as_u64().unwrap_or(0) as usize;
    let comm = doc["graph"]["communities"][community]["label"]
        .as_str()
        .unwrap_or("");
    [
        text(n, "label").to_string(),
        text(n, "id").to_string(),
        terms.join(" "),
        kind,
        comm.to_string(),
    ]
}

/// Runs of letters and digits, in lower case (`[^\W_]+`).
fn tokens(s: &str) -> Vec<String> {
    s.split(|c: char| !c.is_alphanumeric())
        .filter(|t| !t.is_empty())
        .map(|t| t.to_lowercase())
        .collect()
}

fn check_search(
    name: &str,
    path: &Path,
    doc: &Value,
    bin: &str,
    nqueries: usize,
    rng: &mut PyRandom,
    broken: bool,
) -> Result<usize, String> {
    let db = rusqlite::Connection::open_in_memory().map_err(|e| e.to_string())?;
    db.execute_batch(
        "create virtual table t using fts5(label,id,terms,kind,community, tokenize='unicode61 remove_diacritics 0')",
    )
    .map_err(|e| format!("FTS5: {e}"))?;
    let nodes = items(doc, "nodes");
    for (i, n) in nodes.iter().enumerate() {
        let f = fields(doc, n);
        db.execute(
            "insert into t(rowid,label,id,terms,kind,community) values (?,?,?,?,?,?)",
            rusqlite::params![i as i64 + 1, f[0], f[1], f[2], f[3], f[4]],
        )
        .map_err(|e| e.to_string())?;
    }
    let vocab: Vec<String> = nodes
        .iter()
        .flat_map(|n| fields(doc, n))
        .flat_map(|f| tokens(&f))
        .filter(|w| w.is_ascii())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let mut bad = 0;
    for _ in 0..nqueries {
        let k = vocab.len().min(rng.randint(1, 3));
        let words = rng.sample(&vocab, k);
        let prefix: Vec<bool> = words.iter().map(|_| rng.random() < 0.3).collect();
        let cut = |w: &str| {
            w.chars()
                .take(1.max(w.chars().count() - 2))
                .collect::<String>()
        };
        let query_cli = words
            .iter()
            .zip(&prefix)
            .map(|(w, p)| {
                if *p && w.len() > 2 {
                    cut(w) + "*"
                } else {
                    w.clone()
                }
            })
            .collect::<Vec<_>>()
            .join(" ");
        let mut used: Vec<(String, bool)> = Vec::new();
        for (w, p) in words.iter().zip(&prefix) {
            let u = if *p && w.len() > 2 {
                (cut(w), true)
            } else {
                (w.clone(), false)
            };
            if !used.contains(&u) {
                used.push(u);
            }
        }
        let matcher = used
            .iter()
            .map(|(w, pre)| format!("\"{w}\"{}", if *pre { "*" } else { "" }))
            .collect::<Vec<_>>()
            .join(" OR ");
        let sql = format!(
            "select rowid, -bm25(t, {WEIGHTS}) from t where t match ? order by bm25(t,{WEIGHTS}), rowid"
        );
        let mut stmt = db.prepare(&sql).map_err(|e| e.to_string())?;
        let want: Vec<(i64, f64)> = stmt
            .query_map([&matcher], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| e.to_string())?
            .collect::<Result<_, _>>()
            .map_err(|e| e.to_string())?;
        let p = path.to_string_lossy();
        let out = run_bin(
            bin,
            &[
                "search",
                p.as_ref(),
                &query_cli,
                "--output-format",
                "json",
                "--top",
                "100000",
            ],
        )?;
        let got_doc: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
        let got = items(&got_doc, "results");
        let want_scores: BTreeMap<String, f64> = want
            .iter()
            .map(|(r, s)| (text(&nodes[*r as usize - 1], "id").to_string(), *s))
            .collect();
        let got_scores: BTreeMap<String, f64> = got
            .iter()
            .map(|h| {
                (
                    text(h, "id").to_string(),
                    h["score"].as_f64().unwrap_or(f64::NAN),
                )
            })
            .collect();
        let mut ok = want_scores.keys().eq(got_scores.keys())
            && want_scores.iter().all(|(k, w)| {
                let tolerance = if broken { 1e-18 } else { 1e-9 };
                (w - got_scores[k]).abs() <= tolerance * 1f64.max(w.abs())
            });
        // Ranked order must be non-increasing by score.
        ok = ok
            && got.windows(2).all(|p| {
                p[0]["score"].as_f64().unwrap_or(0.0)
                    >= p[1]["score"].as_f64().unwrap_or(0.0) - 1e-12
            });
        if !ok {
            bad += 1;
            println!(
                "DIFF search {name} {query_cli:?}: only-fts {:?} only-mine {:?}",
                want_scores
                    .keys()
                    .filter(|k| !got_scores.contains_key(*k))
                    .take(3)
                    .collect::<Vec<_>>(),
                got_scores
                    .keys()
                    .filter(|k| !want_scores.contains_key(*k))
                    .take(3)
                    .collect::<Vec<_>>()
            );
        }
    }
    Ok(bad)
}

/// The graph of a graph.json: self links left out, parallel links kept.
struct Net {
    graph: UnGraph<String, (String, f64)>,
    index: BTreeMap<String, NodeIndex>,
}

fn net(doc: &Value) -> Net {
    let mut graph = UnGraph::new_undirected();
    let mut index = BTreeMap::new();
    for n in items(doc, "nodes") {
        let id = text(n, "id").to_string();
        index.insert(id.clone(), graph.add_node(id));
    }
    for l in items(doc, "links") {
        let (s, t) = (text(l, "source"), text(l, "target"));
        if s != t
            && let (Some(a), Some(b)) = (index.get(s), index.get(t))
        {
            let weight = l.get("weight").and_then(|w| w.as_f64()).unwrap_or(1.0);
            graph.add_edge(*a, *b, (text(l, "relation").to_string(), weight));
        }
    }
    Net { graph, index }
}

impl Net {
    /// Distances from `start`, at most `cutoff` (the start itself included).
    fn within(&self, start: &str, cutoff: i32) -> BTreeMap<String, i32> {
        let from = self.index[start];
        dijkstra(&self.graph, from, None, |_| 1)
            .into_iter()
            .filter(|(_, d)| *d <= cutoff)
            .map(|(i, d)| (self.graph[i].clone(), d))
            .collect()
    }

    fn relations_between(&self, a: &str, b: &str) -> Vec<String> {
        let (a, b) = (self.index[a], self.index[b]);
        let mut rels: Vec<String> = self
            .graph
            .edges_connecting(a, b)
            .map(|e| e.weight().0.clone())
            .collect();
        rels.sort();
        rels
    }
}

fn check_neighbors(
    name: &str,
    path: &Path,
    doc: &Value,
    bin: &str,
    rng: &mut PyRandom,
    broken: bool,
) -> Result<usize, String> {
    let g = net(doc);
    let nodes = items(doc, "nodes").to_vec();
    let mut bad = 0;
    let k = nodes.len().min(8);
    for n in rng.sample(&nodes, k) {
        let id = text(&n, "id").to_string();
        let depth = rng.randint(1, 3) as i32;
        let p = path.to_string_lossy();
        let out = run_bin(
            bin,
            &[
                "neighbors",
                p.as_ref(),
                &id,
                "--depth",
                &depth.to_string(),
                "--output-format",
                "json",
            ],
        )?;
        let got: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
        let mut want = g.within(&id, depth);
        want.remove(&id);
        if broken {
            // A distance one too far.
            if let Some(v) = want.values_mut().next() {
                *v += 1;
            }
        }
        let mine: BTreeMap<String, i32> = items(&got, "neighbors")
            .iter()
            .map(|x| {
                (
                    text(x, "id").to_string(),
                    x["distance"].as_i64().unwrap_or(-1) as i32,
                )
            })
            .collect();
        let mut ok = mine == want && got["count"].as_u64() == Some(want.len() as u64);
        for x in items(&got, "neighbors") {
            let via = text(x, "via");
            let xid = text(x, "id");
            let distance = x["distance"].as_i64().unwrap_or(-1) as i32;
            let via_distance = if via == id {
                0
            } else {
                want.get(via).copied().unwrap_or(0)
            };
            if via_distance != distance - 1 || !g.index.contains_key(via) {
                ok = false;
                continue;
            }
            let rels = g.relations_between(via, xid);
            if rels.is_empty() {
                ok = false;
            }
            let mut theirs: Vec<String> = items(x, "links")
                .iter()
                .map(|l| text(l, "relation").to_string())
                .collect();
            theirs.sort();
            if theirs != rels {
                ok = false;
            }
        }
        if !ok {
            bad += 1;
            println!("DIFF neighbors {name} {id} depth {depth}");
        }
    }
    Ok(bad)
}

/// What a `subgraph` check needs besides the graph: the schema that the
/// result must satisfy, and a folder to write it to for `rank`.
struct Schema<'a> {
    validator: &'a jsonschema::Validator,
    tmp: &'a Path,
}

fn check_subgraph(
    name: &str,
    path: &Path,
    doc: &Value,
    bin: &str,
    rng: &mut PyRandom,
    schema: &Schema,
    broken: bool,
) -> Result<usize, String> {
    let (validator, tmp) = (schema.validator, schema.tmp);
    let g = net(doc);
    let nodes = items(doc, "nodes").to_vec();
    let ncomm = items(&doc["graph"], "communities").len();
    let mut bad = 0;
    for _ in 0..6 {
        let k = rng.randint(0, nodes.len().min(2));
        let mut seeds_nodes: Vec<String> = rng
            .sample(&nodes, k)
            .iter()
            .map(|n| text(n, "id").to_string())
            .collect();
        let comm_pool: Vec<usize> = (0..ncomm).collect();
        let k = rng.randint(0, ncomm.min(1));
        let comms = rng.sample(&comm_pool, k);
        if seeds_nodes.is_empty() && comms.is_empty() {
            seeds_nodes = vec![text(&nodes[0], "id").to_string()];
        }
        let depth = rng.randint(1, 2);
        let p = path.to_string_lossy();
        let mut args: Vec<String> = vec![
            "subgraph".into(),
            p.to_string(),
            "--depth".into(),
            depth.to_string(),
        ];
        for n in &seeds_nodes {
            args.extend(["--node".to_string(), n.clone()]);
        }
        for c in &comms {
            args.extend(["--community".to_string(), c.to_string()]);
        }
        let arg_refs: Vec<&str> = args.iter().map(String::as_str).collect();
        let sub: Value =
            serde_json::from_str(&run_bin(bin, &arg_refs)?).map_err(|e| e.to_string())?;
        let mut seeds: BTreeSet<String> = seeds_nodes.iter().cloned().collect();
        for n in &nodes {
            if comms.contains(&(n["community"].as_u64().unwrap_or(u64::MAX) as usize)) {
                seeds.insert(text(n, "id").to_string());
            }
        }
        let mut keep: BTreeSet<String> = BTreeSet::new();
        for s in &seeds {
            keep.extend(g.within(s, depth as i32).into_keys());
        }
        // The induced multigraph: every link whose two ends are kept.
        let mut want_edges: Vec<(String, String, String)> = Vec::new();
        for e in g.graph.edge_references() {
            let (a, b) = (&g.graph[e.source()], &g.graph[e.target()]);
            if keep.contains(a) && keep.contains(b) {
                want_edges.push((a.min(b).clone(), a.max(b).clone(), e.weight().0.clone()));
            }
        }
        want_edges.sort();
        if broken {
            want_edges.pop();
        }
        let mut got_edges: Vec<(String, String, String)> = items(&sub, "links")
            .iter()
            .filter(|l| text(l, "source") != text(l, "target"))
            .map(|l| {
                let (a, b) = (text(l, "source"), text(l, "target"));
                (
                    a.min(b).to_string(),
                    a.max(b).to_string(),
                    text(l, "relation").to_string(),
                )
            })
            .collect();
        got_edges.sort();
        let errs: Vec<String> = validator
            .iter_errors(&sub)
            .take(2)
            .map(|e| e.to_string())
            .collect();
        let sub_nodes = items(&sub, "nodes");
        let comm_ids: Vec<u64> = sub_nodes
            .iter()
            .filter_map(|n| n["community"].as_u64())
            .collect::<BTreeSet<_>>()
            .into_iter()
            .collect();
        let ok = sub_nodes
            .iter()
            .map(|n| text(n, "id").to_string())
            .collect::<BTreeSet<_>>()
            == keep
            && want_edges == got_edges
            && errs.is_empty()
            && comm_ids.iter().enumerate().all(|(i, c)| *c == i as u64)
            && items(&sub["graph"], "communities").len() == comm_ids.len();
        // Every other command reads the result.
        let out = tmp.join("sub.json");
        std::fs::write(&out, sub.to_string()).map_err(|e| e.to_string())?;
        run_bin(bin, &["rank", &out.to_string_lossy()])?;
        if !ok {
            bad += 1;
            println!(
                "DIFF subgraph {name} nodes={seeds_nodes:?} comms={comms:?} depth={depth} {errs:?}"
            );
        }
    }
    Ok(bad)
}

/// The modularity of a partition of a weighted simple graph, by the
/// definition that networkx uses: the sum over the communities `c` of
/// `L_c / m - (D_c / 2m)^2`, where `m` is the total weight of the links,
/// `L_c` the weight of the links inside `c` and `D_c` the sum of the weighted
/// degrees of its nodes. A graph with no links has modularity 0.
fn modularity(weight: &BTreeMap<(String, String), f64>, communities: &[&BTreeSet<String>]) -> f64 {
    let total: f64 = weight.values().sum();
    if weight.is_empty() {
        return 0.0;
    }
    let mut degree: BTreeMap<&String, f64> = BTreeMap::new();
    for ((a, b), w) in weight {
        *degree.entry(a).or_default() += w;
        *degree.entry(b).or_default() += w;
    }
    communities
        .iter()
        .map(|members| {
            let l_c: f64 = weight
                .iter()
                .filter(|((a, b), _)| members.contains(a) && members.contains(b))
                .map(|(_, w)| w)
                .sum();
            let d_c: f64 = members
                .iter()
                .map(|m| degree.get(m).copied().unwrap_or(0.0))
                .sum();
            l_c / total - (d_c * d_c) / (4.0 * total * total)
        })
        .sum()
}

fn check_communities(
    name: &str,
    path: &Path,
    doc: &Value,
    bin: &str,
    broken: bool,
) -> Result<usize, String> {
    let g = net(doc);
    let p = path.to_string_lossy();
    let out = run_bin(
        bin,
        &[
            "communities",
            p.as_ref(),
            "--output-format",
            "json",
            "--members",
        ],
    )?;
    let got: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    let mut by: BTreeMap<u64, BTreeSet<String>> = BTreeMap::new();
    for n in items(doc, "nodes") {
        by.entry(n["community"].as_u64().unwrap_or(0))
            .or_default()
            .insert(text(n, "id").to_string());
    }
    // The weighted simple graph: parallel links add up.
    let mut weight: BTreeMap<(String, String), f64> = BTreeMap::new();
    for e in g.graph.edge_references() {
        let (a, b) = (g.graph[e.source()].clone(), g.graph[e.target()].clone());
        let key = if a <= b { (a, b) } else { (b, a) };
        *weight.entry(key).or_default() += e.weight().1;
    }
    let q = modularity(&weight, &by.values().collect::<Vec<_>>());
    let got_q = got["modularity"].as_f64().unwrap_or(f64::NAN);
    let tolerance = if broken { 1e-18 } else { 1e-9 };
    let mut ok =
        (q - got_q).abs() < tolerance && got["communities"].as_u64() == Some(by.len() as u64);
    let edges: Vec<(&String, &String)> = g
        .graph
        .edge_references()
        .map(|e| (&g.graph[e.source()], &g.graph[e.target()]))
        .collect();
    for c in items(&got, "list") {
        let id = c["id"].as_u64().unwrap_or(u64::MAX);
        let Some(members) = by.get(&id) else {
            ok = false;
            continue;
        };
        let internal = edges
            .iter()
            .filter(|(a, b)| members.contains(*a) && members.contains(*b))
            .count();
        let boundary = edges
            .iter()
            .filter(|(a, b)| members.contains(*a) != members.contains(*b))
            .count();
        let listed: BTreeSet<String> = items(c, "members")
            .iter()
            .filter_map(|m| m.as_str().map(String::from))
            .collect();
        if listed != *members
            || c["size"].as_u64() != Some(members.len() as u64)
            || c["internal_links"].as_u64() != Some(internal as u64)
            || c["boundary_links"].as_u64() != Some(boundary as u64)
        {
            ok = false;
        }
    }
    let sizes: Vec<u64> = items(&got, "list")
        .iter()
        .filter_map(|c| c["size"].as_u64())
        .collect();
    ok = ok && sizes.windows(2).all(|w| w[0] >= w[1]);
    if !ok {
        println!("DIFF communities {name}: q {q} vs {got_q}");
    }
    Ok(usize::from(!ok))
}

/// The graph folders of the repository: `edge_graph_*` and `edge_knowledge_graph`.
fn graph_folders() -> Vec<PathBuf> {
    let root = Path::new("tests/fixtures");
    let mut dirs: Vec<PathBuf> = std::fs::read_dir(root)
        .map(|r| r.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    dirs.retain(|d| {
        d.is_dir()
            && d.file_name()
                .and_then(|n| n.to_str())
                .is_some_and(|n| n.starts_with("edge_graph_"))
    });
    dirs.sort();
    dirs.push(root.join("edge_knowledge_graph"));
    dirs.retain(|d| d.is_dir());
    dirs
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["queries", "seed"])?;
    let nqueries = opts.num("queries", 40)?;
    let schema = read_json(Path::new("src/graph.schema.json"))?;
    let validator =
        jsonschema::draft7::new(&schema).map_err(|e| format!("graph.schema.json: {e}"))?;
    let scratch = Scratch::new("queries")?;
    let mut rng = PyRandom::new(opts.num("seed", 1)? as u32);
    let (mut bad, mut total) = (0, 0);
    for d in graph_folders() {
        let name = d
            .file_name()
            .map(|n| n.to_string_lossy().to_string())
            .unwrap_or_default();
        let target = scratch.0.join(format!("{name}.json"));
        let folder = d.to_string_lossy();
        let json = run_bin(
            &opts.bin,
            &[
                "graph",
                folder.as_ref(),
                "-",
                "--no-cache",
                "--output-format",
                "json",
            ],
        )?;
        std::fs::write(&target, &json).map_err(|e| e.to_string())?;
        let doc: Value = serde_json::from_str(&json).map_err(|e| e.to_string())?;
        let b = opts.broken;
        bad += check_search(&name, &target, &doc, &opts.bin, nqueries, &mut rng, b)?;
        bad += check_neighbors(&name, &target, &doc, &opts.bin, &mut rng, b)?;
        let schema = Schema {
            validator: &validator,
            tmp: &scratch.0,
        };
        bad += check_subgraph(&name, &target, &doc, &opts.bin, &mut rng, &schema, b)?;
        bad += check_communities(&name, &target, &doc, &opts.bin, b)?;
        total += 1;
    }
    println!(
        "{} ({total} graphs)",
        if bad == 0 {
            "ok".to_string()
        } else {
            format!("{bad} differ")
        }
    );
    verdict(bad, "difference(s)")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn set(ids: &[&str]) -> BTreeSet<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    /// Two triangles joined by one link: m = 7, each triangle has L = 3 and
    /// D = 7, so Q = 2 * (3/7 - (7/14)^2) = 5/14.
    #[test]
    fn modularity_of_two_triangles_is_five_fourteenths() {
        let mut weight = BTreeMap::new();
        for (a, b) in [
            ("a", "b"),
            ("a", "c"),
            ("b", "c"),
            ("d", "e"),
            ("d", "f"),
            ("e", "f"),
            ("c", "d"),
        ] {
            weight.insert((a.to_string(), b.to_string()), 1.0);
        }
        let (left, right) = (set(&["a", "b", "c"]), set(&["d", "e", "f"]));
        let q = modularity(&weight, &[&left, &right]);
        assert!((q - 5.0 / 14.0).abs() < 1e-12, "{q}");
        // All nodes in one community: Q = 0.
        let all = set(&["a", "b", "c", "d", "e", "f"]);
        assert!(modularity(&weight, &[&all]).abs() < 1e-12);
        assert_eq!(modularity(&BTreeMap::new(), &[&all]), 0.0);
    }

    #[test]
    fn tokens_are_runs_of_letters_and_digits_in_lower_case() {
        assert_eq!(tokens("Order_ID: 42, Café"), ["order", "id", "42", "café"]);
    }

    #[test]
    fn distances_count_parallel_links_once() {
        let doc: Value = serde_json::json!({
            "nodes": [{"id": "a"}, {"id": "b"}, {"id": "c"}, {"id": "d"}],
            "links": [
                {"source": "a", "target": "b", "relation": "x"},
                {"source": "a", "target": "b", "relation": "y"},
                {"source": "b", "target": "c", "relation": "x"},
                {"source": "c", "target": "c", "relation": "self"},
            ],
        });
        let g = net(&doc);
        let near = g.within("a", 2);
        assert_eq!(near.get("a"), Some(&0));
        assert_eq!(near.get("b"), Some(&1));
        assert_eq!(near.get("c"), Some(&2));
        assert_eq!(near.get("d"), None);
        assert_eq!(g.relations_between("a", "b"), ["x", "y"]);
        assert!(g.relations_between("a", "c").is_empty());
    }

    /// FTS5 is part of the bundled SQLite: its `bm25()` ranks a document
    /// with the word more often above one with the word once.
    #[test]
    fn the_bundled_sqlite_has_fts5_bm25() {
        let db = rusqlite::Connection::open_in_memory().unwrap();
        db.execute_batch(
            "create virtual table t using fts5(label,id,terms,kind,community, tokenize='unicode61 remove_diacritics 0');
             insert into t(rowid,label,id,terms,kind,community) values (1,'sales sales','a','','','');
             insert into t(rowid,label,id,terms,kind,community) values (2,'sales','b','','','');",
        )
        .unwrap();
        let ranked: Vec<i64> = db
            .prepare(
                "select rowid from t where t match '\"sales\"' order by bm25(t,4,3,2,1,0.5), rowid",
            )
            .unwrap()
            .query_map([], |r| r.get(0))
            .unwrap()
            .collect::<Result<_, _>>()
            .unwrap();
        assert_eq!(ranked, [1, 2]);
    }
}
