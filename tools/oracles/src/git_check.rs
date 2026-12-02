//! `git-check`: what `sniff-rs graph --git` reads from a repository's
//! history.
//!
//!   oracles git-check [--bin PATH] [--repos N] [--break]
//!
//! Each run builds a repository with a scripted history, using the real `git`
//! program (the script is the answer, not git): people committing under
//! several names and addresses (one mapped by .mailmap), files that always
//! change together, one-off commits, a commit touching many files, files
//! outside the graphed folder, files that are later deleted. `sniff-rs graph
//! proj --git` must report, for every file that still exists, the same
//! authors with the same number of commits, and the same pairs of files that
//! change together (at least 3 commits, and at least half of the
//! less-changed file's commits) with the same counts.
//!
//! The expected results are written by hand from the script. The draws
//! follow Python's `random.Random(seed)`.

use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::process::Command;

use regex::Regex;

use crate::common::{graph_json, items, parse_opts, text, verdict};
use crate::pyrandom::PyRandom;
use crate::sniff::Scratch;

const PEOPLE: [(&str, &str); 4] = [
    ("Ann Ng", "ann@example.org"),
    ("Bo Li", "bo@example.org"),
    ("Cy Roe", "cy@example.com"),
    ("Dee Fox", "dee@example.net"),
];

fn git(repo: &Path, args: &[&str], env: &[(&str, &str)]) -> Result<String, String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .envs(env.iter().copied())
        .output()
        .map_err(|e| format!("git: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

fn commit(
    repo: &Path,
    files: &[String],
    who: (&str, &str),
    message: &str,
    day: usize,
) -> Result<(), String> {
    for f in files {
        let p = repo.join(f);
        if let Some(parent) = p.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        let mut old = std::fs::read(&p).unwrap_or_default();
        old.extend(format!("{message}\n").bytes());
        std::fs::write(&p, old).map_err(|e| e.to_string())?;
    }
    git(repo, &["add", "-A"], &[])?;
    let when = format!("2024-01-{day:02}T12:00:00+00:00");
    git(
        repo,
        &[
            "-c",
            &format!("user.name={}", who.0),
            "-c",
            &format!("user.email={}", who.1),
            "commit",
            "-q",
            "-m",
            message,
        ],
        &[("GIT_AUTHOR_DATE", &when), ("GIT_COMMITTER_DATE", &when)],
    )?;
    Ok(())
}

/// A commit of the script: the files it touched and its canonical author.
type Commit = (Vec<String>, (&'static str, &'static str));

fn build(rng: &mut PyRandom, repo: &Path) -> Result<Vec<Commit>, String> {
    git(repo, &["init", "-q", "-b", "main"], &[])?;
    std::fs::write(
        repo.join(".mailmap"),
        "Ann Ng <ann@example.org> <ann.old@example.org>\n",
    )
    .map_err(|e| e.to_string())?;
    let mut inside: Vec<String> = "abcdefgh"
        .chars()
        .map(|n| format!("proj/{n}.txt"))
        .collect();
    inside.push("proj/sub/x.txt".into());
    inside.push("proj/sub/y.txt".into());
    let outside = vec!["other/z.txt".to_string(), "README.md".to_string()];
    let groups: [Vec<String>; 2] = [
        vec!["proj/a.txt".into(), "proj/b.txt".into()],
        vec![
            "proj/c.txt".into(),
            "proj/d.txt".into(),
            "proj/sub/x.txt".into(),
        ],
    ];
    let mut commits: Vec<Commit> = Vec::new();
    let mut n = 0;
    for k in 0..rng.randint(25, 45) {
        n += 1;
        let r = rng.random();
        let files: Vec<String> = if r < 0.45 {
            rng.choice(&groups).clone()
        } else if r < 0.85 {
            let count = rng.randint(1, 3);
            rng.sample(&inside, count)
        } else if r < 0.92 {
            let both: Vec<String> = inside.iter().chain(&outside).cloned().collect();
            let count = rng.randint(2, 5);
            rng.sample(&both, count)
        } else {
            // Too many to say anything.
            (0..70).map(|j| format!("proj/mass{j}.txt")).collect()
        };
        let who = *rng.choice(&PEOPLE);
        let mut committed_as = who;
        if who.1 == "ann@example.org" && rng.random() < 0.4 {
            committed_as = ("Ann N.", "ann.old@example.org");
        }
        commit(repo, &files, committed_as, &format!("c{n}"), 1 + k % 28)?;
        commits.push((files, who));
    }
    // A deletion: that file's history no longer matters.
    if repo.join("proj/h.txt").exists() {
        git(repo, &["rm", "-q", "proj/h.txt"], &[])?;
        git(
            repo,
            &[
                "-c",
                "user.name=Bo Li",
                "-c",
                "user.email=bo@example.org",
                "commit",
                "-q",
                "-m",
                "drop",
            ],
            &[],
        )?;
    }
    Ok(commits)
}

fn files_below(dir: &Path, root: &Path, out: &mut BTreeSet<String>) {
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    for e in read.flatten() {
        let p = e.path();
        if p.is_dir() {
            files_below(&p, root, out);
        } else if let Ok(rel) = p.strip_prefix(root) {
            out.insert(rel.to_string_lossy().to_string());
        }
    }
}

type Authors = BTreeMap<String, BTreeMap<String, usize>>;
type Together = BTreeMap<(String, String), usize>;

fn expected(repo: &Path, commits: &[Commit]) -> (Authors, Together) {
    let mut present = BTreeSet::new();
    files_below(&repo.join("proj"), repo, &mut present);
    let mut authors: Authors = BTreeMap::new();
    let mut own: BTreeMap<String, usize> = BTreeMap::new();
    let mut pair: BTreeMap<(String, String), usize> = BTreeMap::new();
    for (files, who) in commits {
        let files: BTreeSet<&String> = files.iter().filter(|f| present.contains(*f)).collect();
        for f in &files {
            *own.entry((*f).clone()).or_default() += 1;
            *authors
                .entry((*f).clone())
                .or_default()
                .entry(who.1.to_string())
                .or_default() += 1;
        }
        if (2..=60).contains(&files.len()) {
            let v: Vec<&&String> = files.iter().collect();
            for i in 0..v.len() {
                for j in i + 1..v.len() {
                    *pair.entry(((*v[i]).clone(), (*v[j]).clone())).or_default() += 1;
                }
            }
        }
    }
    let mut together = Together::new();
    for ((a, b), t) in pair {
        let least = own[&a].min(own[&b]);
        if t >= 3 && t as f64 / least as f64 >= 0.5 {
            together.insert((a, b), t);
        }
    }
    (authors, together)
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["repos"])?;
    let repos = opts.num("repos", 25)?;
    let scratch = Scratch::new("git")?;
    let by_re = Regex::new(r"author of (\d+) commit").map_err(|e| e.to_string())?;
    let together_re =
        Regex::new(r"changed together in (\d+) commits").map_err(|e| e.to_string())?;
    let (mut bad, mut pairs_seen, mut author_facts) = (0, 0, 0);
    for seed in 0..repos as u32 {
        let repo = scratch.0.join(format!("r{seed}"));
        std::fs::create_dir_all(&repo).map_err(|e| e.to_string())?;
        let commits = build(&mut PyRandom::new(seed), &repo)?;
        let (authors, together) = expected(&repo, &commits);
        let folder = repo.join("proj");
        let doc = graph_json(&opts.bin, &folder, &["--git"])?;
        let mut got_authors: Authors = BTreeMap::new();
        let mut got_together: Together = BTreeMap::new();
        for l in items(&doc, "links") {
            let (source, target) = (text(l, "source"), text(l, "target"));
            if text(l, "relation") == "involves"
                && target.starts_with("person:")
                && source != target
            {
                let evidence = items(l, "evidence")
                    .iter()
                    .filter_map(|e| e.as_str())
                    .collect::<Vec<_>>()
                    .join(" ");
                if let Some(m) = by_re.captures(&evidence) {
                    got_authors.entry(source.to_string()).or_default().insert(
                        target["person:".len()..].to_string(),
                        m[1].parse().unwrap_or(0),
                    );
                }
            }
            if text(l, "relation") == "changes_with" {
                let first = items(l, "evidence")
                    .first()
                    .and_then(|e| e.as_str())
                    .unwrap_or("");
                if let Some(m) = together_re.captures(first) {
                    let (a, b) = if source <= target {
                        (source, target)
                    } else {
                        (target, source)
                    };
                    got_together.insert((a.to_string(), b.to_string()), m[1].parse().unwrap_or(0));
                }
            }
        }
        // Graph ids are relative to the graphed folder.
        let strip = |f: &String| f["proj/".len()..].to_string();
        let mut want_authors: Authors =
            authors.iter().map(|(f, c)| (strip(f), c.clone())).collect();
        let mut want_together: Together = together
            .iter()
            .map(|((a, b), t)| ((strip(a), strip(b)), *t))
            .collect();
        // A person needs two files to be a node; leave the rest out of both
        // sides.
        let nodes: BTreeSet<String> = items(&doc, "nodes")
            .iter()
            .filter(|n| text(n, "type") == "person")
            .map(|n| text(n, "id")["person:".len()..].to_string())
            .collect();
        for c in want_authors.values_mut() {
            c.retain(|e, _| nodes.contains(e));
        }
        want_authors.retain(|_, c| !c.is_empty());
        if opts.broken
            && seed == 0
            && let Some(k) = want_together.keys().next().cloned()
        {
            *want_together.entry(k).or_default() += 1;
        }
        pairs_seen += want_together.len();
        author_facts += want_authors.values().map(|c| c.len()).sum::<usize>();
        if want_authors != got_authors || want_together != got_together {
            bad += 1;
            println!("DIFF seed {seed}:");
            if want_authors != got_authors {
                for f in want_authors
                    .keys()
                    .chain(got_authors.keys())
                    .collect::<BTreeSet<_>>()
                {
                    if want_authors.get(f) != got_authors.get(f) {
                        println!(
                            "  authors {f} want {:?} got {:?}",
                            want_authors.get(f),
                            got_authors.get(f)
                        );
                    }
                }
            }
            if want_together != got_together {
                println!("  together want {want_together:?} got {got_together:?}");
            }
        }
    }
    println!(
        "{} ({repos} repositories, {pairs_seen} co-change pairs, {author_facts} author counts)",
        if bad == 0 {
            "ok".to_string()
        } else {
            format!("{bad} differ")
        }
    );
    verdict(bad, "repositor(ies) differ")
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The expected authors and pairs, worked out by hand for a short
    /// history: two files that change together in three commits, a file
    /// that was deleted, and a commit that touches files outside `proj`.
    #[test]
    fn expected_counts_authors_and_pairs_by_the_rules() {
        let scratch = Scratch::new("repo-test").unwrap();
        for f in ["proj/a.txt", "proj/b.txt", "proj/c.txt"] {
            crate::common::write(&scratch.0.join(f), "x").unwrap();
        }
        let ann = PEOPLE[0];
        let bo = PEOPLE[1];
        let strings = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let commits: Vec<Commit> = vec![
            (strings(&["proj/a.txt", "proj/b.txt"]), ann),
            (strings(&["proj/a.txt", "proj/b.txt"]), bo),
            (strings(&["proj/a.txt", "proj/b.txt", "other/z.txt"]), ann),
            (strings(&["proj/c.txt", "proj/gone.txt"]), bo),
            (strings(&["proj/a.txt"]), bo),
        ];
        let (authors, together) = expected(&scratch.0, &commits);
        assert_eq!(authors["proj/a.txt"]["ann@example.org"], 2);
        assert_eq!(authors["proj/a.txt"]["bo@example.org"], 2);
        assert_eq!(authors["proj/c.txt"]["bo@example.org"], 1);
        assert!(!authors.contains_key("proj/gone.txt"));
        // a and b: 3 commits together, 3 of the 3 of the less-changed file.
        assert_eq!(together.len(), 1);
        assert_eq!(
            together[&("proj/a.txt".to_string(), "proj/b.txt".to_string())],
            3
        );
    }
}
