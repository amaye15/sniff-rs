//! `versions-check`: the `version_of` links that `sniff-rs graph` reads from
//! file names.
//!
//!   oracles versions-check [--bin PATH] [--folders N]
//!
//! Each folder holds file series made by a generator that knows the true
//! order: numbered (`_v2`, `-V3`, ` v1.2`, `_ver4`, `version 5`), dated
//! (`2024-01-31`, `20240131`, `2024_02`) and marked (`draft`, plain,
//! `final`), plus names that only look like versions (`part_1`, `chapter2`,
//! `data_2`) and a series split over two folders. Modified times are
//! scrambled, so the order has to come from the names. The graph must link
//! each file to the one before it in its series, newer to older, and nothing
//! else.
//!
//! The generator plants the answer, so the expected links are written by hand
//! from the plan. The draws follow Python's `random.Random(seed)`.

use std::collections::BTreeSet;

use crate::common::{graph_json, items, parse_opts, set_mtime, text, verdict, write};
use crate::pyrandom::PyRandom;
use crate::sniff::Scratch;

const BASES: [&str; 8] = [
    "budget",
    "report",
    "survey results",
    "inventory",
    "roadmap",
    "minutes",
    "pricing",
    "forecast",
];
const EXTS: [&str; 6] = ["docx", "csv", "xlsx", "txt", "md", "json"];

type Scheme = fn(&mut PyRandom, &str) -> Vec<String>;

fn numbered(rng: &mut PyRandom, base: &str) -> Vec<String> {
    let n = rng.randint(2, 6);
    let style = *rng.choice(&[
        "_v{}",
        "-V{}",
        " v{}",
        "_ver{}",
        " version {}",
        "_rev{}",
        ".v{}",
    ]);
    (1..=n)
        .map(|i| format!("{base}{}", style.replace("{}", &i.to_string())))
        .collect()
}

fn dotted(rng: &mut PyRandom, base: &str) -> Vec<String> {
    let count = rng.randint(2, 5);
    let mut out: Vec<String> = (0..count).map(|i| format!("{base}_v1.{i}")).collect();
    out.push(format!("{base}_v1.10"));
    out
}

fn dated(rng: &mut PyRandom, base: &str) -> Vec<String> {
    let y = rng.randint(2019, 2025);
    let days: Vec<usize> = (1..28).collect();
    let count = rng.randint(2, 5);
    let mut days = rng.sample(&days, count);
    days.sort();
    let style = rng.randint(0, 2);
    // The old script wrote `rng.randint(1, 12) if False else 3`: the month is
    // always 3 and nothing is drawn for it.
    days.iter()
        .map(|d| match style {
            0 => format!("{base}_{y}-03-{d:02}"),
            1 => format!("{base}_{y}03{d:02}"),
            _ => format!("{base}_{y}_03_{d:02}"),
        })
        .collect()
}

fn monthly(rng: &mut PyRandom, base: &str) -> Vec<String> {
    let y = rng.randint(2019, 2025);
    let months: Vec<usize> = (1..13).collect();
    let count = rng.randint(2, 6);
    let mut months = rng.sample(&months, count);
    months.sort();
    let sep = *rng.choice(&["-", "_"]);
    months
        .iter()
        .map(|m| format!("{base}_{y}{sep}{m:02}"))
        .collect()
}

fn marked(_rng: &mut PyRandom, base: &str) -> Vec<String> {
    vec![
        format!("{base}_draft"),
        base.to_string(),
        format!("{base}_final"),
    ]
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["folders"])?;
    let folders = opts.num("folders", 60)?;
    let schemes: [Scheme; 5] = [numbered, dotted, dated, monthly, marked];
    let scratch = Scratch::new("versions")?;
    let (mut bad, mut total) = (0, 0);
    for seed in 0..folders as u32 {
        let mut rng = PyRandom::new(seed);
        let d = scratch.0.join(format!("f{seed}"));
        std::fs::create_dir_all(d.join("archive")).map_err(|e| e.to_string())?;
        let mut want: BTreeSet<(String, String)> = BTreeSet::new();
        let count = rng.randint(2, 4);
        let bases = rng.sample(&BASES, count);
        let mut files: Vec<String> = Vec::new();
        for base in bases {
            let ext = *rng.choice(&EXTS);
            let scheme = *rng.choice(&schemes);
            let names = scheme(&mut rng, base);
            let mut paths: Vec<String> = names.iter().map(|n| format!("{n}.{ext}")).collect();
            let groups: Vec<Vec<String>> = if rng.chance(0.3) && paths.len() > 2 {
                // A second folder holds its own series; versions across
                // folders are not linked.
                paths = paths
                    .iter()
                    .enumerate()
                    .map(|(i, p)| {
                        if i % 2 == 1 {
                            format!("archive/{p}")
                        } else {
                            p.clone()
                        }
                    })
                    .collect();
                vec![
                    paths
                        .iter()
                        .filter(|p| p.starts_with("archive/"))
                        .cloned()
                        .collect(),
                    paths
                        .iter()
                        .filter(|p| !p.starts_with("archive/"))
                        .cloned()
                        .collect(),
                ]
            } else {
                vec![paths.clone()]
            };
            for g in &groups {
                for w in g.windows(2) {
                    want.insert((w[1].clone(), w[0].clone())); // newer -> older
                }
            }
            files.extend(paths);
        }
        // Names that look like versions but are not.
        for f in [
            "part_1.csv",
            "part_2.csv",
            "chapter2.txt",
            "data_2.csv",
            "data_3.csv",
            "figure 4.png",
        ] {
            files.push(f.to_string());
        }
        for f in &files {
            let p = d.join(f);
            let content = if f.ends_with(".csv") {
                "id,v\n1,a\n"
            } else {
                "text\n"
            };
            write(&p, content)?;
            set_mtime(&p, rng.randint(1_600_000_000, 1_700_000_000) as u64)?;
        }
        if opts.broken && seed == 0 {
            // A link in the wrong direction: the check must report it.
            if let Some((newer, older)) = want.iter().next().cloned() {
                want.remove(&(newer.clone(), older.clone()));
                want.insert((older, newer));
            }
        }
        let doc = graph_json(&opts.bin, &d, &[])?;
        let got: BTreeSet<(String, String)> = items(&doc, "links")
            .iter()
            .filter(|l| text(l, "relation") == "version_of")
            .map(|l| (text(l, "source").to_string(), text(l, "target").to_string()))
            .collect();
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
        "{} ({folders} folders, {total} version links)",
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
    fn the_scheme_generators_name_series_in_order() {
        let mut rng = PyRandom::new(3);
        let numbered = numbered(&mut rng, "budget");
        assert!(numbered.len() >= 2 && numbered[0].starts_with("budget"));
        assert_eq!(
            dotted(&mut rng, "report").last().map(String::as_str),
            Some("report_v1.10")
        );
        assert_eq!(
            marked(&mut rng, "roadmap"),
            ["roadmap_draft", "roadmap", "roadmap_final"]
        );
        let dated = dated(&mut rng, "pricing");
        let mut sorted = dated.clone();
        sorted.sort();
        assert_eq!(
            dated, sorted,
            "dates written the same way sort in time order"
        );
        let monthly = monthly(&mut rng, "forecast");
        assert!(monthly.len() >= 2);
    }
}
