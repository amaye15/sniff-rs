//! `unlinked-check`: `sniff-rs graph --unlinked-report`.
//!
//!   oracles unlinked-check [--bin PATH] [--folders N]
//!
//! Each folder holds text documents on a few topics (so most are linked by
//! shared words), documents that mix a topic with unrelated words (they share
//! a few words with their topic but not enough for a link), a document in no
//! topic, and binary files. The report must list exactly the files that have
//! no link but structural ones in graph.json (worked out here, from the
//! graph); every candidate must be a real file below the similarity bar; and
//! the loop the report is for must close: a links file made by taking each
//! file's best candidate, passed back with `--links`, leaves no such file
//! unlinked.
//!
//! No independent library is involved: the check recomputes the set of
//! unlinked files from the links of graph.json. The draws follow Python's
//! `random.Random(seed)`.

use std::collections::BTreeSet;

use serde_json::{Value, json};

use crate::common::{items, parse_opts, read_json, text, verdict, write};
use crate::pyrandom::PyRandom;
use crate::sniff::{Scratch, run as run_bin};

const KITCHEN: &str =
    "flour butter sugar oven bake whisk batter dough recipe simmer sauce roast season";
const GARDEN: &str =
    "soil seeds compost prune blossom harvest orchard greenhouse trellis mulch seedling watering";
const HARBOR: &str =
    "vessel anchor cargo tide dock pier lighthouse captain voyage mooring ferry shipping";
const ORCHESTRA: &str =
    "violin cello conductor symphony rehearsal concerto melody tempo baton score ensemble overture";
const FILLER: &str = "report meeting notes project budget review schedule update summary draft plan status team week";
const NOISE: &str =
    "zephyr quartz lantern marble velvet cobalt saffron tundra glacier ember willow falcon";
const STRUCTURAL: [&str; 5] = [
    "contains",
    "in_folder",
    "has_column",
    "shares_key",
    "type_drift",
];

/// The topics in sorted order of their names (`sorted(TOPICS)`).
fn topic_words(name: &str) -> Vec<&'static str> {
    let list = match name {
        "garden" => GARDEN,
        "harbor" => HARBOR,
        "kitchen" => KITCHEN,
        _ => ORCHESTRA,
    };
    list.split_whitespace().collect()
}

const TOPIC_NAMES: [&str; 4] = ["garden", "harbor", "kitchen", "orchestra"];

/// A made-up word with vowels, so it counts as a word but nobody else has it.
fn pseudo(rng: &mut PyRandom) -> String {
    (0..4)
        .map(|_| {
            let c = rng.choice_char("bcdfghklmnprstvz");
            let v = rng.choice_char("aeiou");
            format!("{c}{v}")
        })
        .collect()
}

fn doc(rng: &mut PyRandom, words: &[&str]) -> String {
    let parts: Vec<&str> = (0..120).map(|_| *rng.choice(words)).collect();
    format!("{}\n", parts.join(" "))
}

/// The ids of the file nodes that no link but a structural one reaches.
fn lonely_ids(g: &Value) -> BTreeSet<String> {
    let files: BTreeSet<String> = items(g, "nodes")
        .iter()
        .filter(|n| text(n, "type") == "file")
        .map(|n| text(n, "id").to_string())
        .collect();
    let mut linked = BTreeSet::new();
    for l in items(g, "links") {
        let rel = text(l, "relation");
        if STRUCTURAL.contains(&rel) || text(l, "source") == text(l, "target") {
            continue;
        }
        linked.insert(text(l, "source").to_string());
        linked.insert(text(l, "target").to_string());
    }
    files.difference(&linked).cloned().collect()
}

/// Runs the graph with the report; returns graph.json and unlinked.json.
fn graph(
    bin: &str,
    folder: &std::path::Path,
    out: &std::path::Path,
    extra: &[&str],
) -> Result<(Value, Value), String> {
    let (f, o) = (folder.to_string_lossy(), out.to_string_lossy());
    let mut args = vec![
        "graph",
        f.as_ref(),
        o.as_ref(),
        "--no-cache",
        "--unlinked-report",
    ];
    args.extend_from_slice(extra);
    run_bin(bin, &args)?;
    Ok((
        read_json(&out.join("graph.json"))?,
        read_json(&out.join("unlinked.json"))?,
    ))
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["folders"])?;
    let folders = opts.num("folders", 30)?;
    let scratch = Scratch::new("unlinked")?;
    let (mut bad, mut total_lonely, mut with_candidates) = (0, 0, 0);
    for seed in 0..folders as u32 {
        let mut rng = PyRandom::new(seed);
        let root = scratch.0.join(format!("in{seed}"));
        std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
        let count = rng.randint(2, 3);
        let topics: Vec<&str> = rng.sample(&TOPIC_NAMES, count);
        let filler: Vec<&str> = FILLER.split_whitespace().take(3).collect();
        for t in &topics {
            let mut words = topic_words(t);
            words.extend(&filler);
            for k in 0..rng.randint(3, 5) {
                write(&root.join(format!("{t}_{k}.txt")), doc(&mut rng, &words))?;
            }
        }
        for k in 0..rng.randint(1, 3) {
            // Two words of one topic, said often, among words nobody else uses.
            let t = *rng.choice(&topics);
            let own: Vec<String> = (0..60).map(|_| pseudo(&mut rng)).collect();
            let two = rng.sample(&topic_words(t), 2);
            let repeated: Vec<&str> = (0..30).flat_map(|_| two.iter().copied()).collect();
            let body = format!("{} {}\n", own.join(" "), repeated.join(" "));
            write(&root.join(format!("mixed_{k}.txt")), body)?;
        }
        let noise: Vec<&str> = NOISE.split_whitespace().collect();
        write(&root.join("outsider.txt"), doc(&mut rng, &noise))?;
        let photo: Vec<u8> = (0..300).map(|_| rng.getrandbits(8) as u8).collect();
        write(&root.join("photo.png"), photo)?;

        let out = scratch.0.join(format!("out{seed}"));
        let (g, u) = graph(&opts.bin, &root, &out, &[])?;
        let mut want = lonely_ids(&g);
        if opts.broken && seed == 0 {
            // A file that is linked is said to be unlinked.
            want.insert("outsider.txt".to_string());
            want.remove("photo.png");
        }
        let report = items(&u, "files");
        let have: BTreeSet<String> = report.iter().map(|f| text(f, "id").to_string()).collect();
        total_lonely += want.len();
        if want != have {
            bad += 1;
            println!(
                "DIFF seed {seed}: report lacks {:?} and has extra {:?}",
                want.difference(&have).collect::<Vec<_>>(),
                have.difference(&want).collect::<Vec<_>>()
            );
            continue;
        }
        let files: BTreeSet<String> = items(&g, "nodes")
            .iter()
            .filter(|n| text(n, "type") == "file")
            .map(|n| text(n, "id").to_string())
            .collect();
        let mut links: Vec<Value> = Vec::new();
        let mut problems: Vec<String> = Vec::new();
        for f in report {
            let id = text(f, "id");
            let candidates = items(f, "candidates");
            for c in candidates {
                let cid = text(c, "id");
                let cosine = c["cosine"].as_f64().unwrap_or(-1.0);
                if !files.contains(cid) || cid == id {
                    problems.push(format!("{id}: candidate {cid} is no other file"));
                }
                if !(0.05..0.3).contains(&cosine) {
                    problems.push(format!("{id}: candidate {cid} has cosine {cosine}"));
                }
                if items(c, "shared_terms").is_empty() {
                    problems.push(format!("{id}: candidate {cid} shares no term"));
                }
            }
            if let Some(first) = candidates.first() {
                with_candidates += 1;
                let mut t = f["link_template"].clone();
                let obj = t.as_object_mut().ok_or("link_template is no object")?;
                obj.insert("target".into(), json!(text(first, "id")));
                obj.insert("label".into(), json!("shares vocabulary"));
                obj.insert("evidence".into(), json!("agent: shared words"));
                obj.insert("by".into(), json!("unlinked-check"));
                links.push(t);
            }
        }
        if !problems.is_empty() {
            bad += 1;
            println!("DIFF seed {seed}: {problems:?}");
            continue;
        }
        let lf = scratch.0.join(format!("links{seed}.json"));
        write(&lf, json!({ "links": links }).to_string())?;
        let lf_text = lf.to_string_lossy().to_string();
        let out2 = scratch.0.join(format!("out2_{seed}"));
        let (_, u2) = graph(&opts.bin, &root, &out2, &["--links", &lf_text])?;
        let left: BTreeSet<String> = items(&u2, "files")
            .iter()
            .map(|f| text(f, "id").to_string())
            .collect();
        let linked_sources: BTreeSet<String> = links
            .iter()
            .map(|l| text(l, "source").to_string())
            .collect();
        let expect_left: BTreeSet<String> = have.difference(&linked_sources).cloned().collect();
        if left != expect_left {
            bad += 1;
            println!(
                "DIFF seed {seed}: after --links still unlinked {left:?}, expected {expect_left:?}"
            );
        }
    }
    println!(
        "{} ({folders} folders, {total_lonely} unlinked files, {with_candidates} with candidates)",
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
    fn a_made_up_word_has_eight_letters_with_vowels_in_every_other_place() {
        let mut rng = PyRandom::new(3);
        for _ in 0..50 {
            let w = pseudo(&mut rng);
            assert_eq!(w.len(), 8);
            assert!(
                w.chars()
                    .enumerate()
                    .all(|(i, c)| (i % 2 == 1) == "aeiou".contains(c)),
                "{w}"
            );
        }
    }

    #[test]
    fn only_files_with_no_link_but_structural_ones_are_lonely() {
        let g = serde_json::json!({
            "nodes": [
                {"id": "a.txt", "type": "file"}, {"id": "b.txt", "type": "file"},
                {"id": "c.txt", "type": "file"}, {"id": "d.txt", "type": "file"},
                {"id": "column:x", "type": "column"}
            ],
            "links": [
                {"source": "a.txt", "target": "b.txt", "relation": "similar_to"},
                {"source": "c.txt", "target": "column:x", "relation": "has_column"},
                {"source": "d.txt", "target": "d.txt", "relation": "mentions"}
            ]
        });
        let lonely: Vec<String> = lonely_ids(&g).into_iter().collect();
        assert_eq!(lonely, ["c.txt", "d.txt"]);
    }

    #[test]
    fn the_topics_are_sorted_as_the_old_script_sorted_them() {
        let mut sorted = TOPIC_NAMES;
        sorted.sort();
        assert_eq!(sorted, TOPIC_NAMES);
        for t in TOPIC_NAMES {
            assert!(topic_words(t).len() >= 12);
        }
    }
}
