//! `gitignore-check`: the files that `sniff-rs graph` walks, under the rules
//! of `.gitignore`, `.git/info/exclude` and `.sniff-rs-ignore` files.
//!
//!   oracles gitignore-check [--bin PATH] [--trees N] [--patterns N] [--seed S] [--break] [DIR...]
//!
//! The actual set is `sniff-rs graph DIR --list-files`. There are two
//! references:
//!
//! - the real `git` program: `git ls-files --others --exclude-standard`, with
//!   `core.excludesFile=/dev/null` and `core.ignorecase=false`, and no global
//!   or system configuration;
//! - the `ignore` crate (ripgrep's walker), with the global git configuration
//!   off.
//!
//! sniff-rs must agree with git. Where the `ignore` crate disagrees with git,
//! git is right: the check counts those cases and prints the first ones.
//!
//! Without DIR the check generates its inputs:
//!
//! 1. `--trees` random trees (default 300): up to 12 folders 5 deep and up to
//!    60 files, with names that hold dots, spaces, `#`, `!`, brackets, braces,
//!    `*`, `?`, backslashes and non-ASCII letters; `.gitignore` files at random
//!    levels, `.sniff-rs-ignore` files, a `.git/info/exclude`, and in some trees
//!    a nested repository. The whole tree is compared, and a subfolder of it
//!    (then the `.gitignore` files above it and `info/exclude` apply).
//! 2. `--patterns` ignore files of hard patterns (default 1000) over one tree
//!    of odd names: `**` in every position, classes, escapes, invalid
//!    patterns, trailing spaces and tabs, CRLF, a byte order mark, NUL.
//!
//! git does not read `.sniff-rs-ignore`. The references run on a copy of the
//! tree in which each folder's `.gitignore` holds its own lines and then the
//! lines of its `.sniff-rs-ignore`: that is the precedence that sniff-rs
//! gives them. A subfolder input is only chosen where no `.sniff-rs-ignore`
//! sits above it, because sniff-rs reads that file only inside its input.
//!
//! A subfolder that git ignores (itself, or by a folder above it): git lists
//! nothing in it, but sniff-rs walks the folder it is given and applies the
//! rules below it. For those inputs the git reference runs on one more copy,
//! in which a `!/NAME/` line at the end of the parent's `.gitignore`
//! re-includes each folder on the path to the input. The line matches that
//! folder only, so the rules of every path inside the input stay the same.
//!
//! With DIR the check reads real trees. The git set is every file that git
//! tracks or would list as untracked, less the tracked files that the rules
//! ignore (git does not ignore a tracked file, sniff-rs has no index).
//!
//! On both sides the check leaves out what the graph walk skips for its own
//! reasons (`.git`, `node_modules`, `.DS_Store`, its own output files, a
//! folder that `sniff-rs graph` wrote) and counts a Delta or Iceberg table
//! folder as one entry, as the walk does.
//!
//! `--break` removes the trailing `/` of every pattern that git sees, so that
//! a pattern for a folder also matches files: the check must fail. With DIR,
//! it drops one file from the git set.

use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::common::{parse_opts, verdict};
use crate::pyrandom::PyRandom;
use crate::sniff::Scratch;

/// The folders and files the graph walk skips by name (`SKIP_DIRS`,
/// `SKIP_FILES` and `MARKER_FILE` in `src/knowledge_graph.rs`).
const SKIP_DIRS: [&str; 7] = [
    ".git",
    ".hg",
    ".ipynb_checkpoints",
    ".obsidian",
    ".svn",
    "__pycache__",
    "node_modules",
];
const SKIP_FILES: [&str; 5] = [
    ".DS_Store",
    "Thumbs.db",
    "desktop.ini",
    ".sniff-rs.toml",
    ".sniff-rs.json",
];
const MARKER: &str = ".sniff-rs-graph";
const OWN_OUTPUT: [&str; 4] = [
    ".dictionary.md",
    ".dictionary.json",
    ".dictionary.schema.json",
    ".dictionary.sql",
];

const STEMS: &[&str] = &[
    "a", "b", "c", "x", "data", "log", "src", "out", "doc", "lib", "k9", "Tmp", "build", "keep",
    "zz", "foo", "bar",
];
const EXTS: &[&str] = &[
    ".csv", ".log", ".txt", ".md", ".json", ".tmp", ".o", ".a", ".bak", ".html", "", "",
];
const ODD: &[&str] = &[
    " ", "#", "!", "[", "]", "{", "}", "-", "_", ".", "é", "ü", "日本", "🙂", "*", "?", "\\", "~",
    "(", ")", "+", ",", "=", "@", "'", "$", "%", "&", "^", "Ä",
];
const CLASSES: &[&str] = &[
    "[[:alpha:]]",
    "[[:digit:]]",
    "[[:alnum:]]",
    "[[:punct:]]",
    "[[:space:]]",
    "[[:upper:]]",
    "[[:lower:]]",
    "[[:print:]]",
    "[[:graph:]]",
    "[[:xdigit:]]",
    "[[:cntrl:]]",
    "[[:blank:]]",
];

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["trees", "patterns", "seed"])?;
    if !opts.rest.is_empty() {
        return real_trees(&opts.bin, &opts.rest, opts.broken);
    }
    let trees = opts.num("trees", 300)?;
    let patterns = opts.num("patterns", 1000)?;
    let seed = opts.num("seed", 2026)? as u32;
    let scratch = Scratch::new("gitignore")?;
    let mut stats = Stats::default();
    for i in 0..trees {
        generated_tree(
            &opts.bin,
            &scratch.0,
            seed.wrapping_add(i as u32),
            opts.broken,
            &mut stats,
        )?;
    }
    if patterns > 0 {
        pattern_phase(&opts.bin, &scratch.0, seed, patterns, &mut stats)?;
    }
    stats.print();
    verdict(
        stats.failures,
        "case(s) where sniff-rs differs from its reference",
    )
}

#[derive(Default)]
struct Stats {
    trees: usize,
    /// Comparisons of sniff-rs with git.
    cases: usize,
    /// Files in the git sets of those comparisons.
    files: usize,
    ignored: usize,
    failures: usize,
    nested: usize,
    subfolders: usize,
    /// Subfolder inputs that git ignores, compared with the `ignore` crate.
    ignored_inputs: usize,
    patterns: usize,
    /// Comparisons where the `ignore` crate differs from git.
    crate_disagreements: usize,
    crate_examples: Vec<String>,
    crate_errors: usize,
}

impl Stats {
    fn print(&self) {
        println!(
            "summary: {} trees ({} with a nested repository, {} subfolder inputs, {} of them ignored by git), {} pattern files",
            self.trees, self.nested, self.subfolders, self.ignored_inputs, self.patterns
        );
        println!(
            "summary: {} comparisons with git, {} files kept by git, {} files ignored by git, {} differ from sniff-rs",
            self.cases, self.files, self.ignored, self.failures
        );
        println!(
            "summary: the ignore crate differs from git in {} comparisons ({} errors it reported)",
            self.crate_disagreements, self.crate_errors
        );
        for e in &self.crate_examples {
            println!("{e}");
        }
    }

    /// Records a comparison of the `ignore` crate with git.
    fn crate_vs_git(
        &mut self,
        label: &str,
        git: &BTreeSet<String>,
        krate: &BTreeSet<String>,
        files: &str,
    ) {
        if git == krate {
            return;
        }
        self.crate_disagreements += 1;
        if self.crate_examples.len() < 200 {
            let only_git: Vec<&String> = git.difference(krate).take(4).collect();
            let only_crate: Vec<&String> = krate.difference(git).take(4).collect();
            self.crate_examples.push(format!(
                "ignore crate vs git, {label}: only git keeps {only_git:?}; only the crate keeps {only_crate:?}\n{files}"
            ));
        }
    }
}

// ---------------------------------------------------------------------------
// Running the three sides
// ---------------------------------------------------------------------------

fn git(dir: &Path, args: &[&str]) -> Result<(i32, Vec<u8>), String> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args([
            "-c",
            "core.excludesFile=/dev/null",
            "-c",
            "core.ignorecase=false",
            "-c",
            "core.quotePath=false",
        ])
        .args(args)
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_CONFIG_SYSTEM", "/dev/null")
        .env_remove("GIT_DIR")
        .env_remove("GIT_WORK_TREE")
        .env_remove("GIT_INDEX_FILE")
        .output()
        .map_err(|e| format!("git: {e}"))?;
    let code = out.status.code().unwrap_or(-1);
    if code != 0 && code != 1 {
        return Err(format!(
            "git {args:?} in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok((code, out.stdout))
}

fn git_ok(dir: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    match git(dir, args)? {
        (0, out) => Ok(out),
        (_, _) => Err(format!("git {args:?} in {} failed", dir.display())),
    }
}

/// NUL-separated paths.
fn split_z(bytes: &[u8]) -> Vec<String> {
    bytes
        .split(|&b| b == 0)
        .filter(|s| !s.is_empty())
        .map(|s| String::from_utf8_lossy(s).into_owned())
        .collect()
}

/// git's untracked, not ignored files under `root` (a repository root). An
/// untracked nested repository is listed as `dir/`; its own listing takes
/// its place, as the files that a walk into it finds.
fn git_untracked(root: &Path) -> Result<BTreeSet<String>, String> {
    let mut out = BTreeSet::new();
    for p in split_z(&git_ok(
        root,
        &["ls-files", "-z", "--others", "--exclude-standard"],
    )?) {
        if let Some(dir) = p.strip_suffix('/') {
            for q in git_untracked(&root.join(dir))? {
                out.insert(format!("{dir}/{q}"));
            }
        } else {
            out.insert(p);
        }
    }
    Ok(out)
}

/// The files of the `ignore` crate's walk of `root`, and how many errors it
/// reported (an invalid glob in an ignore file is one).
fn crate_walk(root: &Path) -> (BTreeSet<String>, usize) {
    let mut out = BTreeSet::new();
    let mut errors = 0;
    let walker = ignore::WalkBuilder::new(root)
        .hidden(false)
        .ignore(false)
        .parents(true)
        .git_ignore(true)
        .git_exclude(true)
        .git_global(false)
        // Every tree is a git repository. With `require_git` on, the crate
        // also stops the rules above a nested repository at its root.
        .require_git(true)
        .follow_links(false)
        .filter_entry(|e| e.file_name() != ".git")
        .build();
    for entry in walker {
        let Ok(entry) = entry else {
            errors += 1;
            continue;
        };
        if entry.depth() == 0 || entry.file_type().is_some_and(|t| t.is_dir()) {
            continue;
        }
        if let Ok(rel) = entry.path().strip_prefix(root) {
            out.insert(slash_path(rel));
        }
    }
    (out, errors)
}

fn slash_path(rel: &Path) -> String {
    rel.components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect::<Vec<_>>()
        .join("/")
}

/// `sniff-rs graph DIR --list-files`.
fn sniff_walk(bin: &str, dir: &Path) -> Result<Vec<String>, String> {
    let out = Command::new(bin)
        .arg("graph")
        .arg(dir)
        .arg("--list-files")
        .output()
        .map_err(|e| format!("{bin}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "sniff-rs graph {} --list-files: {}",
            dir.display(),
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .split('\n')
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .collect())
}

/// What the graph walk leaves out for its own reasons.
fn skipped_by_walk(root: &Path, rel: &str) -> bool {
    let parts: Vec<&str> = rel.split('/').collect();
    let name = parts.last().copied().unwrap_or("");
    if parts.iter().any(|p| SKIP_DIRS.contains(p)) || SKIP_FILES.contains(&name) {
        return true;
    }
    if OWN_OUTPUT.iter().any(|s| name.ends_with(s)) {
        return true;
    }
    // `x.csv.sqlite`: a database that directory mode's --load-into wrote.
    for ext in [".sqlite", ".duckdb"] {
        if let Some(stem) = name.strip_suffix(ext)
            && Path::new(stem).extension().is_some()
        {
            return true;
        }
    }
    // A folder that `sniff-rs graph` wrote.
    let mut dir = root.to_path_buf();
    for p in &parts[..parts.len().saturating_sub(1)] {
        dir.push(p);
        if dir.join(MARKER).exists() {
            return true;
        }
    }
    // The walk keeps a symbolic link only when it leads to a file.
    !fs::metadata(root.join(rel)).is_ok_and(|m| m.is_file())
}

fn walk_filter(root: &Path, set: BTreeSet<String>) -> BTreeSet<String> {
    set.into_iter()
        .filter(|p| !skipped_by_walk(root, p))
        .collect()
}

/// The walk lists a Delta or Iceberg table folder as one entry: so does the
/// reference set.
fn collapse_tables(root: &Path, sniff: &BTreeSet<String>, set: &mut BTreeSet<String>) {
    for entry in sniff {
        if !root.join(entry).is_dir() {
            continue;
        }
        let prefix = format!("{entry}/");
        let inside: Vec<String> = set
            .iter()
            .filter(|p| p.starts_with(&prefix))
            .cloned()
            .collect();
        if !inside.is_empty() {
            for p in inside {
                set.remove(&p);
            }
            set.insert(entry.clone());
        }
    }
}

/// Prints the difference of two sets and says whether they are equal.
fn same(label: &str, want_name: &str, want: &BTreeSet<String>, got: &BTreeSet<String>) -> bool {
    if want == got {
        return true;
    }
    println!("{label}: DIFFERENT");
    for p in want.difference(got).take(20) {
        println!("  only {want_name} keeps {p:?}");
    }
    for p in got.difference(want).take(20) {
        println!("  only sniff-rs keeps {p:?}");
    }
    false
}

// ---------------------------------------------------------------------------
// Generated trees
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Tree {
    /// Folders, relative to the root: "" first.
    dirs: Vec<String>,
    files: Vec<String>,
    /// Roots of nested repositories.
    nested: Vec<String>,
    gitignore: BTreeMap<String, Vec<u8>>,
    sniff: BTreeMap<String, Vec<u8>>,
    /// `.git/info/exclude` of the root ("") or of a nested repository.
    exclude: BTreeMap<String, Vec<u8>>,
}

fn join(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

fn depth(dir: &str) -> usize {
    if dir.is_empty() {
        0
    } else {
        dir.split('/').count()
    }
}

/// `a` is a folder strictly above `b`.
fn strictly_above(a: &str, b: &str) -> bool {
    a != b && (a.is_empty() || b.starts_with(&format!("{a}/")))
}

/// `a` is `b` or a folder above it.
fn at_or_above(a: &str, b: &str) -> bool {
    a == b || strictly_above(a, b)
}

fn denied(name: &str) -> bool {
    name.is_empty()
        || name == "."
        || name == ".."
        || name.starts_with("._")
        || SKIP_DIRS.contains(&name)
        || SKIP_FILES.contains(&name)
        || [
            ".gitignore",
            ".sniff-rs-ignore",
            MARKER,
            ".sniff-rs-cache",
            "_delta_log",
            "metadata",
        ]
        .contains(&name)
        || OWN_OUTPUT.iter().any(|s| name.ends_with(s))
        || name.ends_with(".sqlite")
        || name.ends_with(".duckdb")
}

fn gen_name(rng: &mut PyRandom, file: bool) -> String {
    let stem = *rng.choice(STEMS);
    let ext = if file { *rng.choice(EXTS) } else { "" };
    let r = rng.random();
    if r < 0.5 {
        format!("{stem}{ext}")
    } else if r < 0.66 {
        format!("{}{stem}{ext}", rng.choice(ODD))
    } else if r < 0.82 {
        format!("{stem}{}{}{ext}", rng.choice(ODD), rng.choice(STEMS))
    } else if r < 0.92 {
        format!("{stem}{ext}{}", rng.choice(ODD))
    } else {
        format!("{}{}{ext}", rng.choice(ODD), rng.choice(ODD))
    }
}

/// A name that is new in `dir`, also with case ignored (the file system of
/// a Mac ignores case).
fn fresh_name(
    rng: &mut PyRandom,
    taken: &mut BTreeMap<String, BTreeSet<String>>,
    dir: &str,
    file: bool,
) -> String {
    loop {
        let name = gen_name(rng, file);
        let key = name.to_lowercase();
        let used = taken.entry(dir.to_string()).or_default();
        if !denied(&name) && !used.contains(&key) {
            used.insert(key);
            return name;
        }
    }
}

/// Escapes a name for a pattern that means it literally.
fn esc(s: &str, first: bool) -> String {
    let chars: Vec<char> = s.chars().collect();
    let trail = chars.len() - chars.iter().rev().take_while(|c| **c == ' ').count();
    let mut out = String::new();
    for (i, c) in chars.iter().enumerate() {
        if matches!(c, '*' | '?' | '[' | '\\')
            || (i == 0 && first && matches!(c, '#' | '!'))
            || (i >= trail && *c == ' ')
        {
            out.push('\\');
        }
        out.push(*c);
    }
    out
}

/// One piece of a pattern built from a name: a character meant literally,
/// or glob syntax.
enum Piece {
    Lit(char),
    Glob(String),
}

fn render(pieces: &[Piece], raw: bool) -> String {
    let mut out = String::new();
    for (i, p) in pieces.iter().enumerate() {
        match p {
            Piece::Glob(g) => out.push_str(g),
            Piece::Lit(c) => {
                let trailing_space =
                    *c == ' ' && pieces[i..].iter().all(|q| matches!(q, Piece::Lit(' ')));
                if !raw
                    && (matches!(c, '*' | '?' | '[' | '\\')
                        || (i == 0 && matches!(c, '#' | '!'))
                        || trailing_space)
                {
                    out.push('\\');
                }
                out.push(*c);
            }
        }
    }
    out
}

/// A name with one wildcard in it.
fn wild_name(rng: &mut PyRandom, name: &str, raw: bool) -> String {
    let chars: Vec<char> = name.chars().collect();
    let n = chars.len();
    let mut pieces: Vec<Piece> = Vec::new();
    match rng.randbelow(4) {
        0 => {
            let k = rng.randbelow(n);
            for (i, c) in chars.iter().enumerate() {
                pieces.push(if i == k {
                    Piece::Glob("?".into())
                } else {
                    Piece::Lit(*c)
                });
            }
        }
        1 => {
            let k = rng.randbelow(n + 1);
            pieces.extend(chars[..k].iter().map(|c| Piece::Lit(*c)));
            pieces.push(Piece::Glob("*".into()));
        }
        2 => {
            let k = rng.randbelow(n + 1);
            pieces.push(Piece::Glob("*".into()));
            pieces.extend(chars[k..].iter().map(|c| Piece::Lit(*c)));
        }
        _ => {
            let a = rng.randbelow(n + 1);
            let b = a + rng.randbelow(n - a + 1);
            pieces.extend(chars[..a].iter().map(|c| Piece::Lit(*c)));
            pieces.push(Piece::Glob(if rng.chance(0.3) { "**" } else { "*" }.into()));
            pieces.extend(chars[b..].iter().map(|c| Piece::Lit(*c)));
        }
    }
    render(&pieces, raw)
}

/// A name with one character replaced by a bracket expression.
fn class_name(rng: &mut PyRandom, name: &str, raw: bool) -> String {
    let chars: Vec<char> = name.chars().collect();
    let k = rng.randbelow(chars.len());
    let c = chars[k];
    let other = *rng.choice(&['x', 'b', '0', '9', '-', ']', '!', '^', 'é', ' ']);
    let class = match rng.randbelow(8) {
        0 => format!("[{c}{other}]"),
        1 => format!("[!{other}]"),
        2 => format!("[^{c}]"),
        3 => {
            let lo = *rng.choice(&['a', 'A', '0', ' ', '!', 'c']);
            let hi = *rng.choice(&['z', 'Z', '9', '~', 'b', 'c']);
            format!("[{lo}-{hi}]")
        }
        4 => rng.choice(CLASSES).to_string(),
        5 => format!("[\\{c}]"),
        6 => format!("[{other}-]"),
        _ => format!("[]{c}]"),
    };
    let mut pieces: Vec<Piece> = Vec::new();
    for (i, ch) in chars.iter().enumerate() {
        pieces.push(if i == k {
            Piece::Glob(class.clone())
        } else {
            Piece::Lit(*ch)
        });
    }
    render(&pieces, raw)
}

/// A pattern of the odd shapes: `**` not next to `/`, a `**` after a
/// literal start, stars in a row, an escaped slash, braces, ...
fn weird(rng: &mut PyRandom, a: &str, b: &str, rel: &str) -> String {
    let forms: Vec<String> = vec![
        format!("{a}**{b}"),
        format!("{a}**/{b}"),
        format!("{a}**"),
        format!("**{a}"),
        format!("**/{a}/**"),
        format!("{a}/**/"),
        "**".into(),
        "***".into(),
        "*".into(),
        "?*".into(),
        "/*".into(),
        "/**".into(),
        "**/".into(),
        format!("{a}/***/{b}"),
        format!("**\\/{b}"),
        format!("{a}\\/**"),
        format!("**/**/{b}"),
        format!("/**/{b}"),
        format!("{a}/*"),
        format!("*/{b}"),
        "*/*".into(),
        format!("{a}/*/{b}"),
        format!("{{{a},{b}}}"),
        "*ignore".into(),
        ".gitignore".into(),
        ".sniff-rs-ignore".into(),
        "*.*".into(),
        ".*".into(),
        format!("\\{a}"),
        format!("#{a}"),
        format!("\\#{a}"),
        format!("\\!{a}"),
        format!("{a}//"),
        "//".into(),
        "/".into(),
        "!".into(),
        "!/".into(),
        format!("{rel}*"),
        format!("/{rel}/"),
        format!("{rel}/**/*"),
        format!("{rel}/**"),
        format!("x{a}**/{b}"),
        format!("{a}?**"),
    ];
    rng.choice(&forms).clone()
}

/// A pattern that git treats as invalid.
fn invalid(rng: &mut PyRandom, a: &str) -> String {
    let forms: Vec<String> = vec![
        format!("{a}["),
        format!("[{a}"),
        format!("{a}[!]"),
        format!("{a}\\"),
        format!("[[:bogus:]]{a}"),
        format!("[[:alpha:]{a}"),
        "[".into(),
        "[]".into(),
        "[!]".into(),
        format!("[[:{a}:]]"),
        format!("*[{a}"),
        format!("{a}*["),
        format!("[[::]]{a}"),
    ];
    rng.choice(&forms).clone()
}

fn garbage(rng: &mut PyRandom) -> String {
    let alphabet: Vec<char> = "ab*?[]!/\\-^:.# {}xé".chars().collect();
    let n = rng.randint(1, 8);
    (0..n).map(|_| *rng.choice(&alphabet)).collect()
}

/// One or two pattern lines for an ignore file in `dir`. `under` holds the
/// entries below `dir` (path relative to `dir`, is a folder), `all` every
/// entry of the tree.
fn gen_pattern(
    rng: &mut PyRandom,
    under: &[(String, bool)],
    all: &[(String, bool)],
) -> Vec<String> {
    let pool = if !under.is_empty() && rng.random() < 0.85 {
        under
    } else {
        all
    };
    let rel = rng.choice(pool).0.clone();
    let comps: Vec<&str> = rel.split('/').collect();
    let base = *comps.last().unwrap_or(&"x");
    let raw = rng.random() < 0.12;
    let e = |s: &str, first: bool| -> String { if raw { s.to_string() } else { esc(s, first) } };
    let other = rng.choice(pool).0.clone();
    let other_base = other.rsplit('/').next().unwrap_or("y").to_string();
    let mut p = match rng.randbelow(15) {
        0 | 1 => e(base, true),
        2 => format!("/{}", e(&rel, false)),
        3 => e(&rel, true),
        4 => format!("**/{}", e(base, false)),
        5 => {
            if comps.len() > 1 {
                format!("{}/**", e(&comps[..comps.len() - 1].join("/"), true))
            } else {
                format!("{}/**", e(base, true))
            }
        }
        6 => {
            if comps.len() > 1 {
                format!("{}/**/{}", e(comps[0], true), e(base, false))
            } else {
                format!("**/{}/**", e(base, false))
            }
        }
        7 => wild_name(rng, base, raw),
        8 => class_name(rng, base, raw),
        9 => {
            if comps.len() > 1 {
                let k = rng.randbelow(comps.len() - 1);
                comps
                    .iter()
                    .enumerate()
                    .map(|(i, c)| {
                        if i == k {
                            "*".to_string()
                        } else {
                            e(c, i == 0)
                        }
                    })
                    .collect::<Vec<_>>()
                    .join("/")
            } else {
                format!("*/{}", e(base, false))
            }
        }
        10 | 11 => weird(rng, &e(base, true), &e(&other_base, false), &e(&rel, true)),
        12 => invalid(rng, &e(base, true)),
        13 => garbage(rng),
        _ => {
            // A folder, then a file under it re-included: git cannot
            // re-include a file whose folder is excluded.
            let dirs: Vec<&(String, bool)> = pool.iter().filter(|(_, d)| *d).collect();
            if !dirs.is_empty() {
                let pick = rng.choice(&dirs).0.clone();
                let inside: Vec<&(String, bool)> = pool
                    .iter()
                    .filter(|(p, _)| p.starts_with(&format!("{pick}/")))
                    .collect();
                if let Some(child) = (!inside.is_empty()).then(|| rng.choice(&inside).0.clone()) {
                    let first = if rng.chance(0.5) {
                        format!("{}/", e(&pick, true))
                    } else {
                        format!("/{}", e(&pick, false))
                    };
                    return vec![first, format!("!{}", e(&child, false))];
                }
            }
            e(base, true)
        }
    };
    if rng.chance(0.25) {
        p.push('/');
    }
    if rng.chance(0.25) {
        p.insert(0, '!');
    }
    if rng.chance(0.06) {
        p.push_str("  ");
    }
    if rng.chance(0.04) {
        p.push_str("\\ ");
    }
    if rng.chance(0.03) {
        p.push('\t');
    }
    vec![p]
}

/// The bytes of one ignore file: pattern lines, comments, blank lines; at
/// times CRLF line ends, a byte order mark, a NUL, no last line end.
fn ignore_text(
    rng: &mut PyRandom,
    lines: usize,
    under: &[(String, bool)],
    all: &[(String, bool)],
) -> Vec<u8> {
    let mut out: Vec<String> = Vec::new();
    for _ in 0..lines {
        let r = rng.random();
        if r < 0.06 {
            out.push("# a comment".into());
        } else if r < 0.1 {
            out.push(String::new());
        } else if r < 0.12 {
            out.push("   ".into());
        } else {
            out.extend(gen_pattern(rng, under, all));
        }
    }
    let crlf = rng.chance(0.1);
    let mut text = out.join(if crlf { "\r\n" } else { "\n" });
    if !rng.chance(0.3) {
        text.push_str(if crlf { "\r\n" } else { "\n" });
    }
    let mut bytes = Vec::new();
    if rng.chance(0.05) {
        bytes.extend_from_slice(b"\xEF\xBB\xBF");
    }
    bytes.extend_from_slice(text.as_bytes());
    if rng.chance(0.02) && !bytes.is_empty() {
        let at = rng.randbelow(bytes.len());
        bytes.insert(at, 0);
    }
    bytes
}

fn entries_under(t: &Tree, dir: &str) -> Vec<(String, bool)> {
    let prefix = if dir.is_empty() {
        String::new()
    } else {
        format!("{dir}/")
    };
    let mut out = Vec::new();
    for d in t.dirs.iter().filter(|d| !d.is_empty()) {
        if let Some(r) = d.strip_prefix(&prefix) {
            out.push((r.to_string(), true));
        }
    }
    for f in &t.files {
        if let Some(r) = f.strip_prefix(&prefix) {
            out.push((r.to_string(), false));
        }
    }
    out
}

fn gen_tree(rng: &mut PyRandom) -> Tree {
    let mut t = Tree {
        dirs: vec![String::new()],
        ..Tree::default()
    };
    let mut taken: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for _ in 0..rng.randint(0, 12) {
        let open: Vec<String> = t.dirs.iter().filter(|d| depth(d) < 5).cloned().collect();
        let parent = rng.choice(&open).clone();
        let name = fresh_name(rng, &mut taken, &parent, false);
        t.dirs.push(join(&parent, &name));
    }
    for _ in 0..rng.randint(1, 60) {
        let parent = rng.choice(&t.dirs).clone();
        let name = fresh_name(rng, &mut taken, &parent, true);
        t.files.push(join(&parent, &name));
    }
    if t.dirs.len() > 1 && rng.chance(1.0 / 6.0) {
        let n = rng.choice(&t.dirs[1..]).clone();
        t.nested.push(n);
    }
    let all = entries_under(&t, "");
    for d in t.dirs.clone() {
        let p = if d.is_empty() { 0.8 } else { 0.45 };
        if rng.chance(p) {
            let k = rng.randint(1, 8);
            let text = ignore_text(rng, k, &entries_under(&t, &d), &all);
            t.gitignore.insert(d, text);
        }
    }
    for d in t.dirs.clone() {
        // The references fold a .sniff-rs-ignore into the .gitignore of its
        // folder; git stops the rules above a nested repository at its root.
        if t.nested.iter().any(|n| strictly_above(&d, n)) {
            continue;
        }
        let p = if d.is_empty() { 0.15 } else { 0.25 };
        if rng.chance(p) {
            let k = rng.randint(1, 4);
            let text = ignore_text(rng, k, &entries_under(&t, &d), &all);
            t.sniff.insert(d, text);
        }
    }
    if rng.chance(0.3) {
        let k = rng.randint(1, 3);
        let text = ignore_text(rng, k, &all, &all);
        t.exclude.insert(String::new(), text);
    }
    for n in t.nested.clone() {
        if rng.chance(0.5) {
            let k = rng.randint(1, 3);
            let text = ignore_text(rng, k, &entries_under(&t, &n), &all);
            t.exclude.insert(n, text);
        }
    }
    t
}

/// `--break`: every pattern line loses its trailing `/`.
fn break_dir_only(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    for (i, line) in bytes.split(|&b| b == b'\n').enumerate() {
        if i > 0 {
            out.push(b'\n');
        }
        let mut l = line.strip_suffix(b"\r").unwrap_or(line);
        while let Some(s) = l.strip_suffix(b" ") {
            l = s;
        }
        out.extend_from_slice(l.strip_suffix(b"/").unwrap_or(l));
    }
    out
}

fn write(path: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// Writes the tree. `reference`: each `.gitignore` also holds the lines of
/// the `.sniff-rs-ignore` beside it.
fn write_tree(t: &Tree, root: &Path, reference: bool, broken: bool) -> Result<(), String> {
    fs::create_dir_all(root).map_err(|e| format!("{}: {e}", root.display()))?;
    git_ok(root, &["init", "-q", "-b", "main"])?;
    for d in &t.dirs {
        fs::create_dir_all(root.join(d)).map_err(|e| format!("{d}: {e}"))?;
    }
    for n in &t.nested {
        git_ok(&root.join(n), &["init", "-q", "-b", "main"])?;
    }
    for f in &t.files {
        write(&root.join(f), b"x\n")?;
    }
    let fix = |b: Vec<u8>| {
        if reference && broken {
            break_dir_only(&b)
        } else {
            b
        }
    };
    let mut folders: BTreeSet<&String> = t.gitignore.keys().collect();
    folders.extend(t.sniff.keys());
    for d in folders {
        let mut text = t.gitignore.get(d).cloned();
        if reference && let Some(s) = t.sniff.get(d) {
            text = Some(match text {
                None => s.clone(),
                Some(mut g) => {
                    g.push(b'\n');
                    g.extend_from_slice(s.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(s));
                    g
                }
            });
        }
        if let Some(text) = text {
            write(&root.join(d).join(".gitignore"), &fix(text))?;
        }
        if let Some(s) = t.sniff.get(d) {
            write(&root.join(d).join(".sniff-rs-ignore"), s)?;
        }
    }
    for (r, text) in &t.exclude {
        write(
            &root.join(r).join(".git").join("info").join("exclude"),
            &fix(text.clone()),
        )?;
    }
    Ok(())
}

/// Appends `!/NAME/` to the `.gitignore` of the parent of each folder on
/// the path to `sub`: the parent's file is the deepest one that can match
/// the folder, and its last line wins, so git walks the folder again. The
/// line is anchored and matches that folder only, so no path inside `sub`
/// changes.
fn reinclude(root: &Path, sub: &str) -> Result<(), String> {
    let parts: Vec<&str> = sub.split('/').collect();
    for k in 0..parts.len() {
        let file = root.join(parts[..k].join("/")).join(".gitignore");
        let mut bytes = fs::read(&file).unwrap_or_default();
        bytes.extend_from_slice(format!("\n!/{}/\n", esc(parts[k], false)).as_bytes());
        write(&file, &bytes)?;
    }
    Ok(())
}

/// The ignore files of a tree, for a report.
fn show_files(t: &Tree) -> String {
    let mut s = String::new();
    for n in &t.nested {
        s.push_str(&format!("    nested repository: {n:?}\n"));
    }
    for (kind, map) in [
        (".gitignore", &t.gitignore),
        (".sniff-rs-ignore", &t.sniff),
        (".git/info/exclude", &t.exclude),
    ] {
        for (d, text) in map {
            s.push_str(&format!(
                "    {}: {:?}\n",
                join(d, kind),
                String::from_utf8_lossy(text)
            ));
        }
    }
    s
}

fn generated_tree(
    bin: &str,
    scratch: &Path,
    seed: u32,
    broken: bool,
    stats: &mut Stats,
) -> Result<(), String> {
    let mut rng = PyRandom::new(seed);
    let t = gen_tree(&mut rng);
    let base = scratch.join(format!("t{seed}"));
    let orig = base.join("orig");
    let refd = base.join("ref");
    write_tree(&t, &orig, false, false)?;
    write_tree(&t, &refd, true, broken)?;
    stats.trees += 1;
    stats.nested += t.nested.len();
    // A .gitignore that only the reference copy has.
    let extra: BTreeSet<String> = t
        .sniff
        .keys()
        .filter(|d| !t.gitignore.contains_key(*d))
        .map(|d| join(d, ".gitignore"))
        .collect();
    let all_files = t.files.len() + t.gitignore.len() + t.sniff.len();
    let git_set: BTreeSet<String> = walk_filter(&refd, git_untracked(&refd)?)
        .into_iter()
        .filter(|p| !extra.contains(p))
        .collect();
    let (crate_set, errors) = crate_walk(&refd);
    stats.crate_errors += errors;
    let crate_set: BTreeSet<String> = walk_filter(&refd, crate_set)
        .into_iter()
        .filter(|p| !extra.contains(p))
        .collect();
    let sniff_list = sniff_walk(bin, &orig)?;
    let sniff_set: BTreeSet<String> = sniff_list.iter().cloned().collect();
    let label = format!("tree {seed}");
    stats.cases += 1;
    stats.files += git_set.len();
    stats.ignored += all_files.saturating_sub(git_set.len());
    let mut ok = sniff_list.len() == sniff_set.len();
    if !ok {
        println!("{label}: sniff-rs lists a path twice");
    }
    if !same(&label, "git", &git_set, &sniff_set) {
        ok = false;
    }
    stats.crate_vs_git(&label, &git_set, &crate_set, &show_files(&t));
    // A subfolder input: no .sniff-rs-ignore above it, not in a nested
    // repository.
    let subs: Vec<&String> = t
        .dirs
        .iter()
        .filter(|d| !d.is_empty())
        .filter(|d| !t.sniff.keys().any(|s| strictly_above(s, d)))
        .filter(|d| !t.nested.iter().any(|n| at_or_above(n, d)))
        .collect();
    let mut sub_note = String::new();
    if !subs.is_empty() {
        let s = rng.choice(&subs).to_string();
        stats.subfolders += 1;
        let prefix = format!("{s}/");
        let sniff_sub: BTreeSet<String> = sniff_walk(bin, &orig.join(&s))?.into_iter().collect();
        let (crate_sub, errors) = crate_walk(&refd.join(&s));
        stats.crate_errors += errors;
        let crate_sub: BTreeSet<String> = walk_filter(&refd.join(&s), crate_sub)
            .into_iter()
            .filter(|p| !extra.contains(&join(&s, p)))
            .collect();
        let ignored_input = git(&refd, &["check-ignore", "-q", "--", &s])?.0 == 0;
        let sub_label = format!("tree {seed} subfolder {s:?}");
        if ignored_input {
            // git lists nothing in an ignored folder. The git reference
            // for "walk the input, apply the rules below it" is a copy in
            // which each folder on the path to the input is re-included.
            stats.ignored_inputs += 1;
            let refb = base.join("refb");
            write_tree(&t, &refb, true, broken)?;
            reinclude(&refb, &s)?;
            let git_sub: BTreeSet<String> = walk_filter(&refb, git_untracked(&refb)?)
                .into_iter()
                .filter(|p| !extra.contains(p))
                .filter_map(|p| p.strip_prefix(&prefix).map(str::to_string))
                .collect();
            stats.cases += 1;
            stats.files += git_sub.len();
            sub_note = format!(
                ", subfolder ignored by git: {} files once re-included",
                git_sub.len()
            );
            if !same(&sub_label, "git", &git_sub, &sniff_sub) {
                ok = false;
            }
            stats.crate_vs_git(&sub_label, &git_sub, &crate_sub, &show_files(&t));
        } else {
            let git_sub: BTreeSet<String> = git_set
                .iter()
                .filter_map(|p| p.strip_prefix(&prefix).map(str::to_string))
                .collect();
            stats.cases += 1;
            stats.files += git_sub.len();
            sub_note = format!(", subfolder: {} files", git_sub.len());
            if !same(&sub_label, "git", &git_sub, &sniff_sub) {
                ok = false;
            }
            stats.crate_vs_git(&sub_label, &git_sub, &crate_sub, &show_files(&t));
        }
    }
    if !ok {
        stats.failures += 1;
        print!("{}", show_files(&t));
    }
    println!(
        "{label}: {} files, git keeps {}{sub_note}: {}",
        all_files,
        git_set.len(),
        if ok { "same" } else { "DIFFERENT" }
    );
    let _ = fs::remove_dir_all(&base);
    Ok(())
}

// ---------------------------------------------------------------------------
// The pattern phase
// ---------------------------------------------------------------------------

/// The files of the probe folder of the pattern phase.
const PROBE_FILES: &[&str] = &[
    "t\tab",
    "v\x0bv",
    "f\x0cf",
    "r\rr",
    "é.txt",
    "ab.txt",
    "trail ",
    "tab\t",
    "#hash",
    "!bang",
    "star*",
    "brack[x]",
    "brackx",
    "back\\slash",
    "{a,b}",
    "q/xa/b/y",
    "q/xa/b2",
    "q/xy",
    "q/y",
];

/// Fixed root `.gitignore` files, one for each rule that the history doc
/// states (docs/history/37-graph-ignore-files.md).
fn probes() -> Vec<Vec<u8>> {
    let mut out: Vec<Vec<u8>> = [
        // [:space:] is tab, line feed, carriage return and space.
        "probe/v[[:space:]]v\nprobe/f[[:space:]]f\nprobe/r[[:space:]]r\nprobe/t[[:space:]]ab\n",
        "[[:cntrl:]]*\n",
        // A `**` right after the literal start of a path pattern.
        "probe/q/x**/y\n",
        "probe/q/x**\n",
        "probe/q/x**\n!probe/q/xa/\n",
        "probe/q/x**y\n",
        // `**/` in the middle: zero or more folders, then a `/`.
        "probe/q/**/y\n",
        "probe/q/**\\/y\n",
        "probe/**/b2\n",
        "**/xa/**/y\n",
        // `?` is one byte.
        "?.txt\n",
        "??.txt\n",
        "???.txt\n",
        // Trailing spaces, a trailing tab, an escaped space.
        "tab\t\ntrail  \n",
        "trail\\ \n",
        "trail\\  \n",
        // Escapes.
        "\\#hash\n\\!bang\n",
        "#hash\n!bang\n",
        "star\\*\nbrack\\[x]\nback\\\\slash\n",
        "brack[x]\n",
        "{a,b}\n",
        // Invalid lines never match; the lines after them still count.
        "probe/*\n!probe/ab.txt\nprobe/a[b\n[[:bogus:]]\nprobe/ab.tx\\\n",
        "probe/[]\nprobe/[!]\nprobe/[!]ab.txt\n!probe/é.txt\n",
        // A directory pattern, and a file under it cannot come back.
        "probe/q/\n!probe/q/y\n",
        "probe/q/**\n!probe/q/y\n",
        "probe/q/*\n!probe/q/xa\n",
    ]
    .iter()
    .map(|s| s.as_bytes().to_vec())
    .collect();
    // A byte order mark and CRLF; a NUL ends a pattern.
    out.push(b"\xEF\xBB\xBFprobe/ab.txt\r\nprobe/\xC3\xA9.txt\r\n".to_vec());
    out.push(b"probe/ab.txt\0junk\nprobe/brackx\0\n".to_vec());
    // A file over 100 MiB is not read.
    let mut big = b"probe/ab.txt\n".to_vec();
    while big.len() <= 100 * 1024 * 1024 {
        big.extend_from_slice(&[b'#'; 1023]);
        big.push(b'\n');
    }
    out.push(big);
    out
}

fn pattern_phase(
    bin: &str,
    scratch: &Path,
    seed: u32,
    n: usize,
    stats: &mut Stats,
) -> Result<(), String> {
    let mut rng = PyRandom::new(seed ^ 0x5a5a);
    let mut t = Tree {
        dirs: vec![String::new()],
        ..Tree::default()
    };
    let mut taken: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for _ in 0..24 {
        let open: Vec<String> = t.dirs.iter().filter(|d| depth(d) < 3).cloned().collect();
        let parent = rng.choice(&open).clone();
        let name = fresh_name(&mut rng, &mut taken, &parent, false);
        t.dirs.push(join(&parent, &name));
    }
    for _ in 0..150 {
        let parent = rng.choice(&t.dirs).clone();
        let name = fresh_name(&mut rng, &mut taken, &parent, true);
        t.files.push(join(&parent, &name));
    }
    // Fixed names for the probes: control characters for the classes,
    // non-ASCII, trailing white space, escapes.
    t.dirs
        .extend(["probe", "probe/q", "probe/q/xa", "probe/q/xa/b"].map(String::from));
    for name in PROBE_FILES {
        t.files.push(format!("probe/{name}"));
    }
    let root = scratch.join("patterns");
    write_tree(&t, &root, false, false)?;
    let all = entries_under(&t, "");
    let probes = probes();
    let mut bad = 0;
    for k in 0..probes.len() + n {
        let files: Vec<(String, Vec<u8>)> = if k < probes.len() {
            vec![(String::new(), probes[k].clone())]
        } else {
            let mut r = PyRandom::new(seed.wrapping_add(100_000).wrapping_add(k as u32));
            let lines = r.randint(1, 3);
            let mut files = vec![(String::new(), ignore_text(&mut r, lines, &all, &all))];
            if r.chance(0.3) {
                let d = r.choice(&t.dirs[1..]).clone();
                let lines = r.randint(1, 3);
                let text = ignore_text(&mut r, lines, &entries_under(&t, &d), &all);
                files.push((d, text));
            }
            files
        };
        for (d, text) in &files {
            write(&root.join(d).join(".gitignore"), text)?;
        }
        let git_set = walk_filter(&root, git_untracked(&root)?);
        let (crate_set, errors) = crate_walk(&root);
        stats.crate_errors += errors;
        let crate_set = walk_filter(&root, crate_set);
        let sniff_set: BTreeSet<String> = sniff_walk(bin, &root)?.into_iter().collect();
        let label = if k < probes.len() {
            format!("probe {k}")
        } else {
            format!("pattern file {}", k - probes.len())
        };
        let shown: String = files
            .iter()
            .map(|(d, text)| {
                let text = String::from_utf8_lossy(text);
                let cut: String = text.chars().take(300).collect();
                format!("    {}: {cut:?}\n", join(d, ".gitignore"))
            })
            .collect();
        stats.patterns += 1;
        stats.cases += 1;
        stats.files += git_set.len();
        stats.ignored += (t.files.len() + files.len()).saturating_sub(git_set.len());
        if !same(&label, "git", &git_set, &sniff_set) {
            stats.failures += 1;
            bad += 1;
            print!("{shown}");
        }
        stats.crate_vs_git(&label, &git_set, &crate_set, &shown);
        for (d, _) in &files {
            let _ = fs::remove_file(root.join(d).join(".gitignore"));
        }
    }
    println!(
        "pattern phase: {} probes and {n} random ignore files over {} files: {}",
        probes.len(),
        t.files.len(),
        if bad == 0 {
            "same".to_string()
        } else {
            format!("{bad} DIFFERENT")
        }
    );
    let _ = fs::remove_dir_all(&root);
    Ok(())
}

// ---------------------------------------------------------------------------
// Real trees
// ---------------------------------------------------------------------------

/// git's view of a real folder: every tracked file and every untracked,
/// not ignored file, less the tracked files that the rules ignore.
fn git_real(dir: &Path) -> Result<BTreeSet<String>, String> {
    let mut out = BTreeSet::new();
    for p in split_z(&git_ok(
        dir,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--others",
            "--exclude-standard",
        ],
    )?) {
        if let Some(sub) = p.strip_suffix('/') {
            for q in git_real(&dir.join(sub))? {
                out.insert(format!("{sub}/{q}"));
            }
        } else {
            out.insert(p);
        }
    }
    for p in split_z(&git_ok(
        dir,
        &[
            "ls-files",
            "-z",
            "--cached",
            "--ignored",
            "--exclude-standard",
        ],
    )?) {
        out.remove(&p);
    }
    Ok(out)
}

fn real_trees(bin: &str, dirs: &[String], broken: bool) -> Result<(), String> {
    let mut bad = 0;
    let mut disagreements = 0;
    for d in dirs {
        let dir = PathBuf::from(d);
        for config in [".sniff-rs.toml", ".sniff-rs.json"] {
            if dir.join(config).exists() {
                println!(
                    "{d}: note: {config} is there; its include and exclude globs apply to sniff-rs only"
                );
            }
        }
        let sniff_list = sniff_walk(bin, &dir)?;
        let sniff_set: BTreeSet<String> = sniff_list.iter().cloned().collect();
        let mut git_set = walk_filter(&dir, git_real(&dir)?);
        collapse_tables(&dir, &sniff_set, &mut git_set);
        let (crate_set, errors) = crate_walk(&dir);
        let mut crate_set = walk_filter(&dir, crate_set);
        collapse_tables(&dir, &sniff_set, &mut crate_set);
        if broken && let Some(first) = git_set.iter().next().cloned() {
            git_set.remove(&first);
        }
        let ok = sniff_list.len() == sniff_set.len() && same(d, "git", &git_set, &sniff_set);
        if !ok {
            bad += 1;
        }
        let crate_note = if crate_set == git_set {
            "the ignore crate agrees".to_string()
        } else {
            disagreements += 1;
            let only_git: Vec<&String> = git_set.difference(&crate_set).take(5).collect();
            let only_crate: Vec<&String> = crate_set.difference(&git_set).take(5).collect();
            format!(
                "the ignore crate differs: only git keeps {only_git:?}, only the crate keeps {only_crate:?}"
            )
        };
        println!(
            "{d}: git keeps {} files, sniff-rs {}: {}; {crate_note} ({errors} crate errors)",
            git_set.len(),
            sniff_set.len(),
            if ok { "same" } else { "DIFFERENT" }
        );
    }
    println!(
        "summary: {} real trees, {bad} differ from git, the ignore crate differs in {disagreements}",
        dirs.len()
    );
    verdict(bad, "real tree(s) where sniff-rs differs from git")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escaping_keeps_a_name_literal() {
        assert_eq!(esc("a*b", true), "a\\*b");
        assert_eq!(esc("#x", true), "\\#x");
        assert_eq!(esc("!x", false), "!x");
        assert_eq!(esc("a  ", true), "a\\ \\ ");
        assert_eq!(esc("a b", true), "a b");
    }

    #[test]
    fn break_drops_the_trailing_slash() {
        assert_eq!(break_dir_only(b"a/\nb/  \r\nc"), b"a\nb\nc".to_vec());
    }

    #[test]
    fn folders_above() {
        assert!(strictly_above("", "a"));
        assert!(strictly_above("a", "a/b"));
        assert!(!strictly_above("a", "ab"));
        assert!(!strictly_above("a", "a"));
        assert!(at_or_above("a", "a"));
    }
}
