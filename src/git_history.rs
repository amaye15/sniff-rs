
use super::*;
use std::process::Command;

/// Most commits read, newest first.
pub(crate) const MAX_COMMITS: usize = 20_000;
/// A commit that touches more files than this (a mass rename, a
/// reformat) says nothing about which of them belong together.
const MAX_FILES_PER_COMMIT: usize = 60;
/// Fewest commits two files must share to be linked.
const MIN_TOGETHER: u32 = 3;
/// Smallest share of the less-changed file's commits that the other
/// file is in.
const MIN_RATIO: f64 = 0.5;
/// Partners kept for each file.
const MAX_PARTNERS: usize = 8;
/// Authors kept for each file (the busiest).
const MAX_AUTHORS: usize = 20;

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Commit {
    pub name: String,
    pub email: String,
    pub files: Vec<String>,
}

/// One author of one file.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Author {
    pub name: String,
    pub email: String,
    pub commits: u32,
}

#[derive(Debug, Default, PartialEq)]
pub(crate) struct Facts {
    /// File -> its authors, the busiest first.
    pub authors: BTreeMap<String, Vec<Author>>,
    /// (file, other file, commits both are in, the file's own commits,
    /// the other's), with the file the one that sorts first.
    pub together: Vec<(String, String, u32, u32, u32)>,
}

/// The history of the files under `dir`: names relative to `dir`,
/// newest commit first, merges left out.
pub(crate) fn read(dir: &Path, max_commits: usize) -> Result<Vec<Commit>> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "core.quotepath=off",
            "log",
            "--no-merges",
            "--relative",
            "--name-only",
            "--format=%x01%aN%x1f%aE",
        ])
        .arg(format!("--max-count={max_commits}"))
        .args(["--", "."])
        .output()
        .map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                anyhow!("--git needs the `git` program, which isn't on PATH")
            } else {
                anyhow!("failed to run git: {e}")
            }
        })?;
    if !output.status.success() {
        let why = String::from_utf8_lossy(&output.stderr);
        bail!(
            "--git needs {dir:?} to be inside a git repository with commits: {}",
            why.trim()
        );
    }
    Ok(parse_log(&String::from_utf8_lossy(&output.stdout)))
}

/// `git log --name-only --format=%x01%aN%x1f%aE` output.
pub(crate) fn parse_log(text: &str) -> Vec<Commit> {
    let mut out: Vec<Commit> = Vec::new();
    for line in text.lines() {
        if let Some(header) = line.strip_prefix('\u{1}') {
            let (name, email) = header.split_once('\u{1f}').unwrap_or((header, ""));
            out.push(Commit {
                name: name.trim().to_string(),
                email: email.trim().to_string(),
                files: Vec::new(),
            });
        } else if !line.is_empty()
                // A name git had to quote (a quote or a newline in it).
                && !line.starts_with('"')
                && let Some(c) = out.last_mut()
        {
            c.files.push(line.to_string());
        }
    }
    out
}

/// Authors and files that change together, for the files in `known`.
pub(crate) fn analyze(commits: &[Commit], known: &HashSet<String>) -> Facts {
    let mut own: HashMap<&str, u32> = HashMap::new();
    let mut authors: BTreeMap<&str, HashMap<String, (String, u32)>> = BTreeMap::new();
    let mut pairs: HashMap<(&str, &str), u32> = HashMap::new();
    for c in commits {
        let mut files: Vec<&str> = c
            .files
            .iter()
            .map(String::as_str)
            .filter(|f| known.contains(*f))
            .collect();
        files.sort_unstable();
        files.dedup();
        let email = c.email.to_lowercase();
        for f in &files {
            *own.entry(f).or_insert(0) += 1;
            if email.contains('@') {
                let e = authors
                    .entry(f)
                    .or_default()
                    .entry(email.clone())
                    .or_insert_with(|| (c.name.clone(), 0));
                e.1 += 1;
                // The newest name an address was used with is first
                // seen, as the log runs newest first.
            }
        }
        if (2..=MAX_FILES_PER_COMMIT).contains(&files.len()) {
            for (i, a) in files.iter().enumerate() {
                for b in &files[i + 1..] {
                    *pairs.entry((a, b)).or_insert(0) += 1;
                }
            }
        }
    }
    let mut facts = Facts::default();
    for (file, by_email) in authors {
        let mut list: Vec<Author> = by_email
            .into_iter()
            .map(|(email, (name, commits))| Author {
                name,
                email,
                commits,
            })
            .collect();
        list.sort_by(|a, b| {
            b.commits
                .cmp(&a.commits)
                .then_with(|| a.email.cmp(&b.email))
        });
        list.truncate(MAX_AUTHORS);
        facts.authors.insert(file.to_string(), list);
    }
    // Pairs that clear the bar, then each file's best partners.
    let mut kept: Vec<(&str, &str, u32, u32, u32)> = pairs
        .into_iter()
        .filter_map(|((a, b), together)| {
            let (oa, ob) = (own[a], own[b]);
            (together >= MIN_TOGETHER && f64::from(together) / f64::from(oa.min(ob)) >= MIN_RATIO)
                .then_some((a, b, together, oa, ob))
        })
        .collect();
    kept.sort_by(|x, y| y.2.cmp(&x.2).then(x.0.cmp(y.0)).then(x.1.cmp(y.1)));
    let mut taken: HashMap<&str, usize> = HashMap::new();
    for (a, b, together, oa, ob) in kept {
        let (ca, cb) = (
            taken.get(a).copied().unwrap_or(0),
            taken.get(b).copied().unwrap_or(0),
        );
        // A pair is kept while either file still has room for a partner.
        if ca >= MAX_PARTNERS && cb >= MAX_PARTNERS {
            continue;
        }
        *taken.entry(a).or_insert(0) += 1;
        *taken.entry(b).or_insert(0) += 1;
        facts
            .together
            .push((a.to_string(), b.to_string(), together, oa, ob));
    }
    facts.together.sort();
    facts
}

#[cfg(test)]
mod tests {
    use super::*;

    fn commit(who: &str, files: &[&str]) -> Commit {
        Commit {
            name: who.to_string(),
            email: format!("{who}@example.org"),
            files: files.iter().map(|f| f.to_string()).collect(),
        }
    }

    fn known(files: &[&str]) -> HashSet<String> {
        files.iter().map(|f| f.to_string()).collect()
    }

    #[test]
    fn the_log_is_split_into_commits_and_files() {
        let log = "\u{1}Ann Ng\u{1f}ann@example.org\na.txt\nsub/b.txt\n\n\
                       \u{1}Bo\u{1f}bo@example.org\n\"quoted\\tname.txt\"\nc.txt\n";
        let commits = parse_log(log);
        assert_eq!(commits.len(), 2);
        assert_eq!(commits[0].name, "Ann Ng");
        assert_eq!(commits[0].files, ["a.txt", "sub/b.txt"]);
        // A name git had to quote is left out.
        assert_eq!(commits[1].files, ["c.txt"]);
    }

    #[test]
    fn files_link_after_three_commits_and_half_of_the_smaller_history() {
        let mut commits = Vec::new();
        // a and b change together 3 times; a also changes alone 3 times
        // (3 of its 6, and all 3 of b's: ratio 1.0).
        for _ in 0..3 {
            commits.push(commit("ann", &["a", "b"]));
            commits.push(commit("bo", &["a"]));
        }
        // c and d: 2 times only.
        commits.push(commit("ann", &["c", "d"]));
        commits.push(commit("ann", &["c", "d"]));
        // e and f: 3 times together, but e changes alone 7 more times
        // and f too: 3 of 10 each is under half.
        for _ in 0..3 {
            commits.push(commit("ann", &["e", "f"]));
        }
        for _ in 0..7 {
            commits.push(commit("ann", &["e"]));
            commits.push(commit("ann", &["f"]));
        }
        // A mass commit says nothing.
        let many: Vec<String> = (0..80).map(|i| format!("m{i}")).collect();
        for _ in 0..3 {
            commits.push(Commit {
                name: "x".into(),
                email: "x@example.org".into(),
                files: many.clone(),
            });
        }
        let all: Vec<&str> = ["a", "b", "c", "d", "e", "f"].to_vec();
        let mut names: HashSet<String> = known(&all);
        names.extend(many.iter().cloned());
        let facts = analyze(&commits, &names);
        assert_eq!(
            facts.together,
            [("a".to_string(), "b".to_string(), 3, 6, 3)]
        );
        // Authors are counted per file, busiest first.
        let a = &facts.authors["a"];
        assert_eq!((a[0].email.as_str(), a[0].commits), ("ann@example.org", 3));
        assert_eq!((a[1].email.as_str(), a[1].commits), ("bo@example.org", 3));
    }

    #[test]
    fn a_file_the_graph_does_not_hold_is_ignored() {
        let commits = vec![
            commit("ann", &["a", "gone"]),
            commit("ann", &["a", "gone"]),
            commit("ann", &["a", "gone"]),
        ];
        let facts = analyze(&commits, &known(&["a"]));
        assert!(facts.together.is_empty());
        assert!(facts.authors.contains_key("a") && !facts.authors.contains_key("gone"));
    }
}
