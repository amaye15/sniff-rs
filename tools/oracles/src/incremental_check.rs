//! `incremental-check`: the per-file cache of `sniff-rs graph` against a run
//! with no cache.
//!
//!   oracles incremental-check [--bin PATH] [--trees N] [--steps N] [--seed S] [--break] [DIR...]
//!
//! The invariant: after any sequence of file changes, a run with the cache
//! writes a `graph.json` and a `GRAPH_REPORT.md` that are byte-identical to
//! those of a run with `--no-cache` on the same files.
//!
//! Generated trees (the default: 40 trees of 30 steps, seed 2026). A seeded
//! generator writes text, Markdown, CSV, JSON, JavaScript, Go, Rust and SQL
//! files that name each other (by name, by path, in another case, with
//! trailing punctuation, multi-word names such as `plan 3.md` beside a
//! file named `3.md`), names that do not exist yet, byte-identical copies
//! and files of the same size. Each step is one of: add a file, add a file
//! whose name a text already holds, modify (with a new modified time),
//! touch, delete, rename, copy, and make two files the same size. After
//! each step the check runs `sniff-rs graph IN A` (with the cache) and
//! `sniff-rs graph IN B --no-cache`, and compares the two folders.
//!
//! It also computes, with its own model of the cache, which files the
//! cached run must read, scan again for new names, and reuse, and compares
//! that with the line `cache: R reused, S re-scanned for new names, N
//! read`. The model:
//! - a file is read when the cache has no entry for its path with its size
//!   and modified time (new, renamed, copied, modified, touched);
//! - else it is scanned again when a name was added since its last scan
//!   whose lookup word (the last whitespace-separated word of the
//!   lowercase name) is one of the words of the file;
//! - else it is reused.
//!
//! The words of a file are found from the text by the rule that sniff-rs
//! documents for a reference: split at whitespace and at `" ' ` ( ) [ ]
//! { } < > , ; = | ! ? *`, keep a token of 3 to 512 bytes with a `.` in it,
//! cut `. : , ; ! ?` from its end and `.` and `/` from its start, take the
//! part after the last `/` or `\`, lowercase it, and keep it when it has at
//! least 3 bytes. The generator writes no header with a `.`, so the words
//! of the whole text are the words of the values that sniff-rs scans.
//!
//! `--break` makes the model expect no scan for new names, so the counts
//! differ as soon as one file must be scanned again.
//!
//! Real folders (`DIR...`): each is copied, then changed by steps that do
//! not need a model of what its files say (delete, rename, copy, touch, add
//! a Markdown file that names a file, add the file it names). The outputs
//! must be byte-identical, the number of files read must be the number of
//! new and changed files, and the reused and re-scanned files must be the
//! rest.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

use crate::common::{parse_opts, set_mtime, write};
use crate::sniff::Scratch;

/// A small seeded generator (splitmix64).
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }

    /// True with `percent` in 100.
    fn chance(&mut self, percent: usize) -> bool {
        self.below(100) < percent
    }

    fn pick<'a, T>(&mut self, xs: &'a [T]) -> &'a T {
        &xs[self.below(xs.len())]
    }
}

const WORDS: [&str; 16] = [
    "alpha", "budget", "customer", "report", "sales", "notes", "plan", "draft", "review", "region",
    "north", "south", "invoice", "order", "summary", "team",
];
const NOISE: [&str; 7] = ["v1.2", "e.g.", "3.14", "i.e.", "os.path", "x.y.z", "2.0"];
const EXTS: [&str; 8] = ["txt", "md", "csv", "json", "js", "go", "rs", "sql"];
const DIRS: [&str; 4] = ["", "sub/", "docs/", "data/deep/"];

fn is_delim(c: char) -> bool {
    c.is_whitespace() || "\"'`()[]{}<>,;=|!?*".contains(c)
}

/// The lowercase words that a scan of `text` looks up as file names.
fn lookup_words(text: &str) -> BTreeSet<String> {
    let mut out = BTreeSet::new();
    for raw in text.split(is_delim) {
        if raw.len() < 3 || raw.len() > 512 || !raw.contains('.') {
            continue;
        }
        let trimmed = raw.trim_end_matches(['.', ':', ',', ';', '!', '?']);
        let tok = trimmed.trim_start_matches(['.', '/']);
        let base = tok.rsplit(['/', '\\']).next().unwrap_or(tok);
        if base.len() >= 3 {
            out.insert(base.to_lowercase());
        }
    }
    out
}

/// A file name as a scan can find it: `(lookup word, lowercase name)`.
/// `None` for a name that a scan never finds (under 3 characters, no `.`,
/// or a last word with no `.`).
fn known_name(name: &str) -> Option<(String, String)> {
    let lower = name.to_lowercase();
    if lower.chars().count() < 3 || !lower.contains('.') {
        return None;
    }
    let last = lower.split_whitespace().last()?.to_string();
    last.contains('.').then_some((last, lower))
}

fn base_name(rel: &str) -> &str {
    rel.rsplit('/').next().unwrap_or(rel)
}

/// What the model keeps for one file: what the cache entry was made from.
struct Entry {
    size: u64,
    mtime: u128,
    words: BTreeSet<String>,
    /// The known names at the last read or scan.
    names: BTreeSet<String>,
}

#[derive(Default)]
struct Model {
    entries: BTreeMap<String, Entry>,
    broken: bool,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
struct Counts {
    reused: usize,
    rescanned: usize,
    read: usize,
}

/// The size and modified time of a file, as the cache key has them.
fn stat(path: &Path) -> Result<(u64, u128), String> {
    let m = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let t = m
        .modified()
        .ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Ok((if m.is_dir() { 0 } else { m.len() }, t))
}

impl Model {
    /// The expected counts of a run with the cache over `files` (relative
    /// path -> text; `None` when the model does not know the text).
    fn run(
        &mut self,
        root: &Path,
        files: &BTreeMap<String, Option<String>>,
    ) -> Result<Counts, String> {
        let names: BTreeMap<String, String> = files
            .keys()
            .filter_map(|rel| known_name(base_name(rel)))
            .map(|(word, name)| (name, word))
            .collect();
        self.entries.retain(|rel, _| files.contains_key(rel));
        let mut c = Counts::default();
        for (rel, text) in files {
            let (size, mtime) = stat(&root.join(rel))?;
            match self.entries.get_mut(rel) {
                Some(e) if e.size == size && e.mtime == mtime => {
                    let added = names
                        .iter()
                        .any(|(n, w)| !e.names.contains(n) && e.words.contains(w));
                    if added && !self.broken {
                        c.rescanned += 1;
                        e.names = names.keys().cloned().collect();
                    } else {
                        c.reused += 1;
                    }
                }
                _ => {
                    c.read += 1;
                    self.entries.insert(
                        rel.clone(),
                        Entry {
                            size,
                            mtime,
                            words: text.as_deref().map(lookup_words).unwrap_or_default(),
                            names: names.keys().cloned().collect(),
                        },
                    );
                }
            }
        }
        Ok(c)
    }
}

/// The counts from the line that a run with the cache prints.
fn parse_counts(stderr: &str) -> Option<Counts> {
    let line = stderr.lines().find(|l| l.starts_with("cache: "))?;
    let nums: Vec<usize> = line
        .split(|c: char| !c.is_ascii_digit())
        .filter(|s| !s.is_empty())
        .filter_map(|s| s.parse().ok())
        .collect();
    let rest = line.strip_prefix("cache: ")?;
    let shape_ok = rest.contains(" reused, ") && rest.contains(" re-scanned for new names, ");
    (shape_ok && rest.ends_with(" read") && nums.len() == 3).then(|| Counts {
        reused: nums[0],
        rescanned: nums[1],
        read: nums[2],
    })
}

/// One tree of files and its generator.
struct Tree {
    root: PathBuf,
    /// Relative path -> text, for the files that exist.
    files: BTreeMap<String, String>,
    /// Relative paths a file may get; some exist, some are only named.
    pool: Vec<String>,
    /// The next modified time, in seconds: each write gets a new one.
    clock: u64,
}

impl Tree {
    fn write_file(&mut self, rel: &str, text: String) -> Result<(), String> {
        let path = self.root.join(rel);
        write(&path, &text)?;
        set_mtime(&path, self.clock)?;
        self.clock += 1;
        self.files.insert(rel.to_string(), text);
        Ok(())
    }

    fn existing(&self) -> Vec<String> {
        self.files.keys().cloned().collect()
    }

    fn missing(&self) -> Vec<String> {
        self.pool
            .iter()
            .filter(|r| !self.files.contains_key(*r))
            .cloned()
            .collect()
    }

    /// A path no file has: from the pool, else a new one.
    fn free_path(&mut self, rng: &mut Rng) -> String {
        let missing = self.missing();
        if !missing.is_empty() && rng.chance(80) {
            return rng.pick(&missing).clone();
        }
        loop {
            let rel = new_name(rng, self.pool.len());
            if !self.files.contains_key(&rel) {
                self.pool.push(rel.clone());
                return rel;
            }
        }
    }

    /// A path no file has, with the extension of `like`: a copy or a
    /// rename keeps the format, so the text is read the same way (Markdown
    /// in a `.json` file fails to parse and is not scanned at all).
    fn free_path_like(&mut self, rng: &mut Rng, like: &str) -> String {
        let ext = ext_of(like).to_lowercase();
        let missing: Vec<String> = self
            .missing()
            .into_iter()
            .filter(|r| ext_of(r).to_lowercase() == ext)
            .collect();
        if !missing.is_empty() && rng.chance(80) {
            return rng.pick(&missing).clone();
        }
        loop {
            let rel = new_name(rng, self.pool.len());
            let rel = match rel.rsplit_once('.') {
                Some((stem, _)) => format!("{stem}.{}", ext_of(like)),
                None => rel,
            };
            if !self.files.contains_key(&rel) {
                self.pool.push(rel.clone());
                return rel;
            }
        }
    }
}

/// A relative path for the pool: a folder, then a name of one of the
/// shapes that the scan treats differently.
fn new_name(rng: &mut Rng, i: usize) -> String {
    let dir = *rng.pick(&DIRS);
    let word = *rng.pick(&WORDS);
    let ext = *rng.pick(&EXTS);
    let name = match rng.below(10) {
        // Multi-word: found by its last word, `3.md`.
        0 | 1 => format!("{word} {}.{}", i % 7, rng.pick(&["txt", "md"])),
        // The bare last word of a multi-word name, as a file of its own.
        2 => format!("{}.{}", i % 7, rng.pick(&["txt", "md"])),
        // Upper case: the scan matches in lower case.
        3 => format!("{}_{i}.{}", word.to_uppercase(), ext.to_uppercase()),
        _ => format!("{word}_{i}.{ext}"),
    };
    format!("{dir}{name}")
}

/// How a text names `rel`: the name, the path, another case, `./`, with
/// or without trailing punctuation.
fn mention(rng: &mut Rng, rel: &str, plain: bool) -> String {
    let name = base_name(rel);
    let mut m = match rng.below(6) {
        0 => rel.to_string(),
        1 => name.to_lowercase(),
        2 => name.to_uppercase(),
        3 if !name.contains(' ') => format!("./{name}"),
        _ => name.to_string(),
    };
    if !plain && rng.chance(30) {
        m.push(*rng.pick(&['.', ',', ';', '!', '?', ':']));
    } else if rng.chance(15) {
        m.push('.');
    }
    m
}

/// Words, names of files (that exist or not) and dotted noise.
fn phrase(rng: &mut Rng, pool: &[String], plain: bool) -> String {
    let n = 3 + rng.below(8);
    let mut parts = Vec::new();
    for _ in 0..n {
        let r = rng.below(100);
        parts.push(if r < 55 {
            rng.pick(&WORDS).to_string()
        } else if r < 85 && !pool.is_empty() {
            let rel = rng.pick(pool).clone();
            mention(rng, &rel, plain)
        } else {
            rng.pick(&NOISE).to_string()
        });
    }
    parts.join(" ")
}

/// A name with no space, for code.
fn code_mention(rng: &mut Rng, pool: &[String]) -> String {
    let single: Vec<&String> = pool.iter().filter(|r| !r.contains(' ')).collect();
    if single.is_empty() {
        return "missing.csv".to_string();
    }
    let rel = *rng.pick(&single);
    if rng.chance(50) {
        rel.clone()
    } else {
        base_name(rel).to_string()
    }
}

/// The text of a file with extension `ext`.
fn content(rng: &mut Rng, ext: &str, pool: &[String]) -> String {
    let ext = ext.to_lowercase();
    let lines = 1 + rng.below(5);
    match ext.as_str() {
        "csv" => {
            let mut s = String::from("id,ref,note\n");
            for i in 0..lines {
                let reference = if pool.is_empty() || rng.chance(30) {
                    rng.pick(&WORDS).to_string()
                } else {
                    let rel = rng.pick(pool).clone();
                    mention(rng, &rel, true)
                };
                s.push_str(&format!(
                    "{},{reference},{}\n",
                    i + 1,
                    phrase(rng, pool, true)
                ));
            }
            s
        }
        "json" => {
            let rows: Vec<String> = (0..lines)
                .map(|i| {
                    let reference = code_mention(rng, pool);
                    format!(
                        "  {{\"id\": {}, \"ref\": \"{reference}\", \"note\": \"{}\"}}",
                        i + 1,
                        phrase(rng, pool, true)
                    )
                })
                .collect();
            format!("[\n{}\n]\n", rows.join(",\n"))
        }
        "js" => format!(
            "// {}\nconst a = require(\"./{}\");\nconst b = fs.readFileSync(\"{}\");\n",
            phrase(rng, pool, false),
            code_mention(rng, pool),
            code_mention(rng, pool)
        ),
        "go" => format!(
            "package main\n\n// {}\nfunc main() {{\n\tos.Open(\"{}\")\n}}\n",
            phrase(rng, pool, false),
            code_mention(rng, pool)
        ),
        "rs" => format!(
            "// {}\nfn main() {{\n    let _ = std::fs::read_to_string(\"{}\");\n}}\n",
            phrase(rng, pool, false),
            code_mention(rng, pool)
        ),
        "sql" => {
            let a = rng.below(5);
            let b = rng.below(5);
            format!(
                "-- {}\nCREATE TABLE t{a} (id INT, name TEXT);\nINSERT INTO t{a} SELECT id, name FROM t{b};\n",
                phrase(rng, pool, false)
            )
        }
        "md" => {
            let mut s = format!("# {}\n\n", rng.pick(&WORDS));
            for _ in 0..lines {
                s.push_str(&phrase(rng, pool, false));
                s.push('\n');
            }
            if !pool.is_empty() && rng.chance(50) {
                let rel = rng.pick(pool).clone();
                s.push_str(&format!("See [{}]({rel}).\n", rng.pick(&WORDS)));
            }
            s
        }
        _ => {
            let mut s = String::new();
            for _ in 0..lines {
                s.push_str(&phrase(rng, pool, false));
                s.push('\n');
            }
            s
        }
    }
}

fn ext_of(rel: &str) -> String {
    base_name(rel)
        .rsplit_once('.')
        .map(|(_, e)| e.to_string())
        .unwrap_or_default()
}

/// One step on a generated tree. Returns what it did.
fn step(rng: &mut Rng, tree: &mut Tree) -> Result<String, String> {
    let existing = tree.existing();
    let kind = rng.below(100);
    if kind < 14 || existing.len() < 3 {
        let rel = tree.free_path(rng);
        let text = content(rng, &ext_of(&rel), &tree.pool);
        tree.write_file(&rel, text)?;
        return Ok(format!("add {rel}"));
    }
    if kind < 34 {
        // A file whose name a text already holds.
        let words: BTreeSet<String> = tree.files.values().flat_map(|t| lookup_words(t)).collect();
        let named: Vec<String> = tree
            .missing()
            .into_iter()
            .filter(|r| known_name(base_name(r)).is_some_and(|(w, _)| words.contains(&w)))
            .collect();
        if !named.is_empty() {
            let rel = rng.pick(&named).clone();
            let text = content(rng, &ext_of(&rel), &tree.pool);
            tree.write_file(&rel, text)?;
            return Ok(format!("add named {rel}"));
        }
    }
    if kind < 50 {
        let rel = rng.pick(&existing).clone();
        let text = content(rng, &ext_of(&rel), &tree.pool);
        tree.write_file(&rel, text)?;
        return Ok(format!("modify {rel}"));
    }
    if kind < 55 {
        let rel = rng.pick(&existing).clone();
        set_mtime(&tree.root.join(&rel), tree.clock)?;
        tree.clock += 1;
        return Ok(format!("touch {rel}"));
    }
    if kind < 67 {
        let rel = rng.pick(&existing).clone();
        std::fs::remove_file(tree.root.join(&rel)).map_err(|e| e.to_string())?;
        tree.files.remove(&rel);
        return Ok(format!("delete {rel}"));
    }
    if kind < 79 {
        let from = rng.pick(&existing).clone();
        let to = tree.free_path_like(rng, &from);
        let target = tree.root.join(&to);
        if let Some(parent) = target.parent() {
            std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        std::fs::rename(tree.root.join(&from), &target).map_err(|e| e.to_string())?;
        let text = tree.files.remove(&from).unwrap_or_default();
        tree.files.insert(to.clone(), text);
        return Ok(format!("rename {from} -> {to}"));
    }
    if kind < 89 {
        // A byte-identical copy.
        let from = rng.pick(&existing).clone();
        let to = tree.free_path_like(rng, &from);
        let text = tree.files[&from].clone();
        tree.write_file(&to, text)?;
        return Ok(format!("copy {from} -> {to}"));
    }
    // Two files of the same size: new content for one, and blank lines at
    // the end of the shorter one.
    let a = rng.pick(&existing).clone();
    let b = loop {
        let b = rng.pick(&existing).clone();
        if b != a {
            break b;
        }
    };
    let mut text_b = content(rng, &ext_of(&b), &tree.pool);
    let mut text_a = tree.files[&a].clone();
    let target = text_a.len().max(text_b.len());
    while text_b.len() < target {
        text_b.push('\n');
    }
    if text_a.len() < target {
        while text_a.len() < target {
            text_a.push('\n');
        }
        tree.write_file(&a, text_a)?;
    }
    tree.write_file(&b, text_b)?;
    Ok(format!("same size {a} {b}"))
}

/// Runs `sniff-rs graph IN OUT [--no-cache]`: the exit status and stderr.
fn graph(bin: &str, input: &Path, out: &Path, cached: bool) -> Result<(bool, String), String> {
    let mut cmd = Command::new(bin);
    cmd.arg("graph").arg(input).arg(out);
    if !cached {
        cmd.arg("--no-cache");
    }
    let o = cmd.output().map_err(|e| format!("{bin}: {e}"))?;
    Ok((
        o.status.success(),
        String::from_utf8_lossy(&o.stderr).into_owned(),
    ))
}

/// The first difference between two outputs, or `None`.
fn compare_outputs(a: &Path, b: &Path) -> Option<String> {
    for name in ["graph.json", "GRAPH_REPORT.md"] {
        let x = std::fs::read(a.join(name)).ok();
        let y = std::fs::read(b.join(name)).ok();
        if x != y {
            let (x, y) = (x.unwrap_or_default(), y.unwrap_or_default());
            let xs = String::from_utf8_lossy(&x);
            let ys = String::from_utf8_lossy(&y);
            let line = xs
                .lines()
                .zip(ys.lines())
                .position(|(p, q)| p != q)
                .unwrap_or(xs.lines().count().min(ys.lines().count()));
            return Some(format!(
                "{name} differs at line {}: cached {:?} / no cache {:?}",
                line + 1,
                xs.lines().nth(line).unwrap_or(""),
                ys.lines().nth(line).unwrap_or("")
            ));
        }
    }
    None
}

#[derive(Default)]
struct Totals {
    runs: usize,
    same: usize,
    counted: usize,
    got: Counts,
    expected_rescans: usize,
    failures: Vec<String>,
}

/// Both runs after one change, and every comparison.
fn check_state(
    bin: &str,
    root: &Path,
    out: &Path,
    expected: Option<Counts>,
    unchanged: Option<usize>,
    what: &str,
    t: &mut Totals,
) -> Result<bool, String> {
    let (a, b) = (out.join("a"), out.join("b"));
    let (ok_a, err_a) = graph(bin, root, &a, true)?;
    let (ok_b, err_b) = graph(bin, root, &b, false)?;
    t.runs += 2;
    if !ok_a || !ok_b {
        t.failures.push(format!(
            "{what}: a run failed (cached: {ok_a}, no cache: {ok_b}): {}{}",
            err_a.lines().last().unwrap_or(""),
            err_b.lines().last().unwrap_or("")
        ));
        return Ok(false);
    }
    if let Some(d) = compare_outputs(&a, &b) {
        t.failures.push(format!("{what}: {d}"));
        return Ok(false);
    }
    t.same += 1;
    let Some(got) = parse_counts(&err_a) else {
        t.failures
            .push(format!("{what}: no cache line in the cached run's stderr"));
        return Ok(false);
    };
    t.got.reused += got.reused;
    t.got.rescanned += got.rescanned;
    t.got.read += got.read;
    if let Some(want) = expected {
        t.expected_rescans += want.rescanned;
        if got != want {
            t.failures
                .push(format!("{what}: cache line {got:?}, expected {want:?}"));
            return Ok(false);
        }
        t.counted += 1;
    }
    if let Some(n) = unchanged {
        // Real files: only the read count is known.
        if got.reused + got.rescanned != n {
            t.failures.push(format!(
                "{what}: {} reused and re-scanned, expected {n} unchanged files",
                got.reused + got.rescanned
            ));
            return Ok(false);
        }
        t.counted += 1;
    }
    Ok(true)
}

fn generated_tree(
    bin: &str,
    seed: u64,
    index: usize,
    steps: usize,
    broken: bool,
    scratch: &Path,
    t: &mut Totals,
) -> Result<(), String> {
    let mut rng = Rng(seed ^ (index as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15));
    let base = scratch.join(format!("tree{index:02}"));
    let root = base.join("in");
    std::fs::create_dir_all(&root).map_err(|e| e.to_string())?;
    let mut tree = Tree {
        root: root.clone(),
        files: BTreeMap::new(),
        pool: Vec::new(),
        clock: 1_600_000_000 + index as u64 * 100_000,
    };
    for i in 0..(16 + rng.below(16)) {
        let rel = new_name(&mut rng, i);
        if !tree.pool.contains(&rel) {
            tree.pool.push(rel);
        }
    }
    let first = 6 + rng.below(8);
    for _ in 0..first {
        let rel = tree.free_path(&mut rng);
        let text = content(&mut rng, &ext_of(&rel), &tree.pool);
        tree.write_file(&rel, text)?;
    }
    let mut model = Model {
        broken,
        ..Model::default()
    };
    let mut log: Vec<String> = vec![format!("{first} files")];
    for s in 0..=steps {
        if s > 0 {
            log.push(step(&mut rng, &mut tree)?);
        }
        let files: BTreeMap<String, Option<String>> = tree
            .files
            .iter()
            .map(|(k, v)| (k.clone(), Some(v.clone())))
            .collect();
        let want = model.run(&root, &files)?;
        let what = format!("tree {index} step {s} ({})", log.last().unwrap());
        if !check_state(bin, &root, &base, Some(want), None, &what, t)? {
            println!(
                "tree {index}: FAILED at step {s}; steps: {}",
                log.join("; ")
            );
            return Ok(());
        }
    }
    println!(
        "tree {index}: {} steps, {} files at the end, the same output each time",
        steps,
        tree.files.len()
    );
    Ok(())
}

/// Copies `from` into `to`, file by file.
fn copy_tree(from: &Path, to: &Path) -> Result<(), String> {
    std::fs::create_dir_all(to).map_err(|e| e.to_string())?;
    let mut entries: Vec<_> = std::fs::read_dir(from)
        .map_err(|e| format!("{}: {e}", from.display()))?
        .flatten()
        .collect();
    entries.sort_by_key(|e| e.file_name());
    for e in entries {
        let ft = e.file_type().map_err(|e| e.to_string())?;
        let dest = to.join(e.file_name());
        if ft.is_dir() {
            copy_tree(&e.path(), &dest)?;
        } else if ft.is_file() {
            std::fs::copy(e.path(), &dest).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

/// The files the graph reads, by `sniff-rs graph DIR --list-files`.
fn listed(bin: &str, root: &Path) -> Result<Vec<String>, String> {
    let o = Command::new(bin)
        .arg("graph")
        .arg(root)
        .arg("--list-files")
        .output()
        .map_err(|e| e.to_string())?;
    Ok(String::from_utf8_lossy(&o.stdout)
        .lines()
        .map(str::to_string)
        .collect())
}

fn real_tree(
    bin: &str,
    dir: &Path,
    index: usize,
    steps: usize,
    seed: u64,
    scratch: &Path,
    t: &mut Totals,
) -> Result<(), String> {
    let mut rng = Rng(seed ^ 0x5EED ^ index as u64);
    let base = scratch.join(format!("real{index:02}"));
    let root = base.join("in");
    copy_tree(dir, &root)?;
    let mut clock = 1_700_000_000u64;
    let mut before: BTreeMap<String, (u64, u128)> = BTreeMap::new();
    let mut log = vec!["copy".to_string()];
    for s in 0..=steps {
        if s > 0 {
            let files: Vec<String> = listed(bin, &root)?
                .into_iter()
                .filter(|r| root.join(r).is_file())
                .collect();
            if files.len() < 2 {
                break;
            }
            let pick = rng.pick(&files).clone();
            let fresh = format!("planned_{index}_{s}.md");
            let what = match rng.below(6) {
                0 => {
                    std::fs::remove_file(root.join(&pick)).map_err(|e| e.to_string())?;
                    format!("delete {pick}")
                }
                1 => {
                    let to = format!("renamed_{s}_{}", base_name(&pick));
                    std::fs::rename(root.join(&pick), root.join(&to)).map_err(|e| e.to_string())?;
                    format!("rename {pick} -> {to}")
                }
                2 => {
                    let to = format!("copy_{s}_{}", base_name(&pick));
                    std::fs::copy(root.join(&pick), root.join(&to)).map_err(|e| e.to_string())?;
                    set_mtime(&root.join(&to), clock)?;
                    clock += 1;
                    format!("copy {pick} -> {to}")
                }
                3 => {
                    set_mtime(&root.join(&pick), clock)?;
                    clock += 1;
                    format!("touch {pick}")
                }
                4 => {
                    // Names a file that exists and one that comes later.
                    let rel = format!("mentions_{s}.md");
                    write(
                        &root.join(&rel),
                        format!(
                            "See {} and planned_{index}_{}.md.\n",
                            base_name(&pick),
                            s + 1
                        ),
                    )?;
                    set_mtime(&root.join(&rel), clock)?;
                    clock += 1;
                    format!("add {rel}")
                }
                _ => {
                    write(&root.join(&fresh), format!("# planned {s}\n"))?;
                    set_mtime(&root.join(&fresh), clock)?;
                    clock += 1;
                    format!("add {fresh}")
                }
            };
            log.push(what);
        }
        let now: BTreeMap<String, (u64, u128)> = listed(bin, &root)?
            .into_iter()
            .map(|r| {
                let st = stat(&root.join(&r)).unwrap_or((u64::MAX, 0));
                (r, st)
            })
            .collect();
        let unchanged = now
            .iter()
            .filter(|(k, v)| before.get(*k) == Some(*v))
            .count();
        let what = format!("{} step {s} ({})", dir.display(), log.last().unwrap());
        if !check_state(bin, &root, &base, None, Some(unchanged), &what, t)? {
            println!(
                "{}: FAILED at step {s}; steps: {}",
                dir.display(),
                log.join("; ")
            );
            return Ok(());
        }
        before = now;
    }
    println!(
        "{}: {steps} steps, the same output each time",
        dir.display()
    );
    Ok(())
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["trees", "steps", "seed"])?;
    let trees = opts.num("trees", 40)?;
    let steps = opts.num("steps", 30)?;
    let seed = opts.num("seed", 2026)? as u64;
    let scratch = Scratch::new("incremental")?;
    let mut t = Totals::default();
    if opts.rest.is_empty() {
        for i in 0..trees {
            generated_tree(&opts.bin, seed, i, steps, opts.broken, &scratch.0, &mut t)?;
        }
    } else {
        for (i, dir) in opts.rest.iter().enumerate() {
            real_tree(
                &opts.bin,
                Path::new(dir),
                i,
                steps,
                seed,
                &scratch.0,
                &mut t,
            )?;
        }
    }
    println!(
        "{} runs; {} states with byte-identical outputs; {} cache lines checked; \
         files reused {}, re-scanned {}, read {}; re-scans the model expected {}; {} failure(s)",
        t.runs,
        t.same,
        t.counted,
        t.got.reused,
        t.got.rescanned,
        t.got.read,
        t.expected_rescans,
        t.failures.len()
    );
    for f in t.failures.iter().take(20) {
        println!("  {f}");
    }
    if t.failures.is_empty() {
        Ok(())
    } else {
        Err(format!("{} state(s) differ", t.failures.len()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_words_follow_the_reference_rule() {
        let w = lookup_words(
            "See ./Orders.CSV, data/x/plan.md. and \"q.json\" (a.b) v1.2 e.g. ab.c ..x.y: os.path",
        );
        let want: BTreeSet<String> = [
            "orders.csv",
            "plan.md",
            "q.json",
            "a.b",
            "v1.2",
            "e.g",
            "ab.c",
            "x.y",
            "os.path",
        ]
        .iter()
        .map(|s| s.to_string())
        .collect();
        assert_eq!(w, want);
    }

    #[test]
    fn a_name_is_found_by_its_last_word() {
        assert_eq!(
            known_name("Plan 3.md"),
            Some(("3.md".to_string(), "plan 3.md".to_string()))
        );
        assert_eq!(
            known_name("A.CSV"),
            Some(("a.csv".to_string(), "a.csv".to_string()))
        );
        assert_eq!(known_name("ab"), None);
        assert_eq!(known_name("README"), None);
        assert_eq!(known_name("v1.2 final"), None);
    }

    #[test]
    fn the_cache_line_is_read() {
        let c = parse_counts("x\ncache: 3 reused, 1 re-scanned for new names, 2 read\ny\n");
        assert_eq!(
            c,
            Some(Counts {
                reused: 3,
                rescanned: 1,
                read: 2
            })
        );
        assert_eq!(parse_counts("cache: 3 reused\n"), None);
    }

    #[test]
    fn the_model_scans_again_only_for_a_new_name_with_a_known_word() {
        let dir = std::env::temp_dir().join(format!("oracles-incr-model-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let put = |rel: &str, text: &str, secs: u64| {
            write(&dir.join(rel), text).unwrap();
            set_mtime(&dir.join(rel), secs).unwrap();
        };
        put("a.txt", "see later.csv and Plan 3.md", 1000);
        let mut files: BTreeMap<String, Option<String>> = BTreeMap::new();
        files.insert("a.txt".into(), Some("see later.csv and Plan 3.md".into()));
        let mut m = Model::default();
        let c = m.run(&dir, &files).unwrap();
        assert_eq!((c.reused, c.rescanned, c.read), (0, 0, 1));
        put("other.csv", "x\n", 1001);
        files.insert("other.csv".into(), Some("x\n".into()));
        let c = m.run(&dir, &files).unwrap();
        assert_eq!((c.reused, c.rescanned, c.read), (1, 0, 1));
        put("later.csv", "x\n", 1002);
        files.insert("later.csv".into(), Some("x\n".into()));
        let c = m.run(&dir, &files).unwrap();
        assert_eq!((c.reused, c.rescanned, c.read), (1, 1, 1));
        put("week 3.md", "x\n", 1003);
        files.insert("week 3.md".into(), Some("x\n".into()));
        let c = m.run(&dir, &files).unwrap();
        assert_eq!((c.reused, c.rescanned, c.read), (2, 1, 1));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
