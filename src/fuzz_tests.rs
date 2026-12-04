//! Hostile-input fuzzing of the parsers that the knowledge graph added.
//!
//! The method is in `docs/history/34-graph-parser-fuzzing.md`. Each target
//! starts from real seed inputs (committed fixtures and short hand-written
//! texts) and applies random mutations: bit flips, truncation, insertion,
//! deletion, duplication of a span, interesting integer values, grammar
//! tokens, long runs and deep nesting. Each mutated input runs under
//! `catch_unwind`. A panic, or a call that takes longer than the time
//! budget, fails the test. The failure message holds the base seed, the
//! iteration, the per-input seed and the mutations. It also names a file
//! that holds the exact input.
//!
//! Environment variables:
//! - `SNIFF_FUZZ_ITERS`: inputs per target (default 300).
//! - `SNIFF_FUZZ_SEED`: base seed (default: a fixed seed per target).
//! - `SNIFF_FUZZ_MAX_INPUT`: the most bytes of one input (default 256 KiB).
//! - `SNIFF_FUZZ_REPLAY`: run only the input in this file, three times.
//! - `SNIFF_FUZZ_BUDGET_MS`: the time budget of one call (default 2000).
//! - `SNIFF_FUZZ_TRACE`: print each input before it runs, and save it to
//!   `sniff-fuzz-<target>-last.bin` in the temporary folder. After a hang,
//!   that file holds the input that caused it.
//!
//! A stack overflow is not a panic. It aborts the test process, so it shows
//! as a crash of the whole run.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// A small seeded generator (splitmix64). It has no dependency.
pub(crate) struct Rng(pub(crate) u64);

impl Rng {
    pub(crate) fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// A number in `0..n` (0 when `n` is 0).
    pub(crate) fn below(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next() % n as u64) as usize
        }
    }

    fn chance(&mut self, one_in: usize) -> bool {
        self.below(one_in) == 0
    }
}

/// The most bytes of one fuzz input: `SNIFF_FUZZ_MAX_INPUT`, else 256 KiB.
/// The runs of 20,000 inputs used 1 MiB. The default is smaller because
/// CI runs the default suite in a debug build, with every test in
/// parallel, and some parsers take about 1 s for a 1 MiB input there.
fn max_input() -> usize {
    static MAX: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *MAX.get_or_init(|| {
        std::env::var("SNIFF_FUZZ_MAX_INPUT")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(256 * 1024)
    })
}

/// The longest that one call may take. A call that takes longer fails the
/// test. A call that never ends shows as a timeout of the whole run.
fn time_budget() -> Duration {
    let ms = std::env::var("SNIFF_FUZZ_BUDGET_MS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(2000);
    Duration::from_millis(ms)
}

fn iterations() -> usize {
    std::env::var("SNIFF_FUZZ_ITERS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(300)
}

fn base_seed(name: &str) -> u64 {
    if let Some(s) = std::env::var("SNIFF_FUZZ_SEED")
        .ok()
        .and_then(|v| v.parse().ok())
    {
        return s;
    }
    // A fixed seed for each target, so a default run is the same run.
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in name.bytes() {
        h = (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3);
    }
    h
}

/// Integers that break length and count arithmetic.
const INTERESTING: &[u64] = &[
    0,
    1,
    0x7f,
    0x80,
    0xff,
    0x7fff,
    0x8000,
    0xffff,
    0x1_0000,
    0x7fff_ffff,
    0x8000_0000,
    0xffff_ffff,
    0xffff_fff0,
    0x0100_0000,
    u64::MAX,
    0x7fff_ffff_ffff_ffff,
];

fn splice(v: &mut Vec<u8>, at: usize, insert: &[u8]) {
    let at = at.min(v.len());
    let room = max_input().saturating_sub(v.len());
    let take = insert.len().min(room);
    v.splice(at..at, insert[..take].iter().copied());
}

/// Applies one to four random mutations to `seed`. `log` gets one line for
/// each mutation. `tokens` are grammar pieces for text targets. A binary
/// target passes `text` as false and skips the nesting mutation.
pub(crate) fn mutate(
    rng: &mut Rng,
    seed: &[u8],
    tokens: &[&[u8]],
    text: bool,
    log: &mut Vec<String>,
) -> Vec<u8> {
    let mut v = seed.to_vec();
    let rounds = 1 + rng.below(4);
    for _ in 0..rounds {
        let ops = if text { 9 } else { 7 };
        match rng.below(ops) {
            0 => {
                let flips = 1 + rng.below(8);
                for _ in 0..flips {
                    if v.is_empty() {
                        break;
                    }
                    let at = rng.below(v.len());
                    let bit = rng.below(8);
                    v[at] ^= 1 << bit;
                    log.push(format!("flip bit {bit} of byte {at}"));
                }
            }
            1 => {
                let at = rng.below(v.len() + 1);
                v.truncate(at);
                log.push(format!("truncate to {at}"));
            }
            2 => {
                let at = rng.below(v.len() + 1);
                let n = 1 + rng.below(16);
                let bytes: Vec<u8> = (0..n).map(|_| rng.next() as u8).collect();
                splice(&mut v, at, &bytes);
                log.push(format!("insert {n} random bytes at {at}"));
            }
            3 => {
                if !v.is_empty() {
                    let at = rng.below(v.len());
                    let n = (1 + rng.below(64)).min(v.len() - at);
                    v.drain(at..at + n);
                    log.push(format!("delete {n} bytes at {at}"));
                }
            }
            4 => {
                if !v.is_empty() {
                    let at = rng.below(v.len());
                    let n = (1 + rng.below(4096)).min(v.len() - at);
                    let span = v[at..at + n].to_vec();
                    let most = if rng.chance(8) { 400 } else { 4 };
                    let times = 1 + rng.below(most);
                    let mut more = Vec::new();
                    for _ in 0..times {
                        more.extend_from_slice(&span);
                        if more.len() > max_input() {
                            break;
                        }
                    }
                    splice(&mut v, at, &more);
                    log.push(format!("duplicate {n} bytes at {at} {times} times"));
                }
            }
            5 => {
                if !v.is_empty() {
                    let width = [1usize, 2, 4, 8][rng.below(4)];
                    let at = rng.below(v.len());
                    let val = INTERESTING[rng.below(INTERESTING.len())];
                    let big = rng.chance(2);
                    for k in 0..width {
                        if at + k < v.len() {
                            let shift = if big { 8 * (width - 1 - k) } else { 8 * k };
                            v[at + k] = (val >> shift) as u8;
                        }
                    }
                    log.push(format!(
                        "overwrite {width} bytes at {at} with {val:#x} ({})",
                        if big { "big endian" } else { "little endian" }
                    ));
                }
            }
            6 => {
                // A long run of one byte.
                let at = rng.below(v.len() + 1);
                let byte = [0u8, 0xff, b'a', b' ', b'0'][rng.below(5)];
                let n = [100usize, 1000, 10_000, 100_000][rng.below(4)];
                splice(&mut v, at, &vec![byte; n]);
                log.push(format!("insert {n} bytes {byte:#x} at {at}"));
            }
            7 if text && !tokens.is_empty() => {
                let at = rng.below(v.len() + 1);
                let t = tokens[rng.below(tokens.len())];
                let times = if rng.chance(6) {
                    [10usize, 1000, 10_000][rng.below(3)]
                } else {
                    1 + rng.below(3)
                };
                let mut run = Vec::new();
                for _ in 0..times {
                    run.extend_from_slice(t);
                    if run.len() > max_input() {
                        break;
                    }
                }
                splice(&mut v, at, &run);
                log.push(format!(
                    "insert token {:?} {times} times at {at}",
                    String::from_utf8_lossy(t)
                ));
            }
            _ => {
                // Deep nesting: 10,000 openers, then often the closers.
                let at = rng.below(v.len() + 1);
                let (open, close) =
                    [("(", ")"), ("[", "]"), ("{", "}"), ("<a>", "</a>")][rng.below(4)];
                let depth = [100usize, 1000, 10_000][rng.below(3)];
                let mut nest = open.repeat(depth).into_bytes();
                if rng.chance(2) {
                    nest.extend(close.repeat(depth).into_bytes());
                }
                splice(&mut v, at, &nest);
                log.push(format!("insert {depth} levels of {open:?} at {at}"));
            }
        }
    }
    v
}

/// One distinct failure of a target.
struct Finding {
    kind: String,
    detail: String,
    iteration: usize,
    seed: u64,
    source: usize,
    mutations: Vec<String>,
    input: Vec<u8>,
}

fn panic_text(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "a panic with no text".to_string()
    }
}

/// Runs `run` over mutated copies of `seeds`. Each seed also runs once with
/// no mutation. Fails the test when any call panics or takes longer than
/// the time budget, and reports every distinct failure.
pub(crate) fn fuzz<F: Fn(&[u8])>(
    name: &str,
    seeds: &[Vec<u8>],
    tokens: &[&[u8]],
    text: bool,
    run: F,
) {
    assert!(!seeds.is_empty(), "{name}: no seed inputs");
    if let Some(path) = std::env::var_os("SNIFF_FUZZ_REPLAY") {
        // Run one saved input (a file that a failure names) three times,
        // and print each time.
        let input = std::fs::read(&path).expect("cannot read SNIFF_FUZZ_REPLAY");
        for round in 1..=3 {
            let start = Instant::now();
            let result = catch_unwind(AssertUnwindSafe(|| run(&input)));
            eprintln!(
                "replay {name}: {} bytes, round {round}: {:.3} s{}",
                input.len(),
                start.elapsed().as_secs_f64(),
                if result.is_err() { ", panic" } else { "" }
            );
        }
        return;
    }
    let iters = iterations();
    let base = base_seed(name);
    let mut found: Vec<Finding> = Vec::new();
    let mut seen: Vec<String> = Vec::new();
    let total = seeds.len() + iters;
    let trace = std::env::var_os("SNIFF_FUZZ_TRACE").is_some();
    let started = Instant::now();
    let mut slowest = Duration::ZERO;
    let budget = time_budget();
    for i in 0..total {
        let (input, seed, source, mutations) = if i < seeds.len() {
            (seeds[i].clone(), 0, i, vec!["no mutation".to_string()])
        } else {
            let seed = base
                .wrapping_add(i as u64)
                .wrapping_mul(0x2545_F491_4F6C_DD1D);
            let mut rng = Rng(seed);
            let source = rng.below(seeds.len());
            let mut log = Vec::new();
            let input = mutate(&mut rng, &seeds[source], tokens, text, &mut log);
            (input, seed, source, log)
        };
        if trace {
            // With a hang, the last line names the input that caused it.
            let _ = std::fs::write(
                std::env::temp_dir().join(format!("sniff-fuzz-{name}-last.bin")),
                &input,
            );
            eprintln!(
                "fuzz {name}: iteration {i}, input seed {seed}, {} bytes",
                input.len()
            );
        }
        let start = Instant::now();
        let result = catch_unwind(AssertUnwindSafe(|| run(&input)));
        let mut took = start.elapsed();
        // The tests of a suite run in parallel, so one slow call can be a
        // busy machine. Time the same input up to three more times and keep
        // the lowest time.
        for _ in 0..3 {
            if result.is_err() || took <= budget {
                break;
            }
            let again = Instant::now();
            let _ = catch_unwind(AssertUnwindSafe(|| run(&input)));
            took = took.min(again.elapsed());
        }
        slowest = slowest.max(took);
        let (kind, detail) = match result {
            Err(p) => ("panic".to_string(), panic_text(&*p)),
            Ok(()) if took > budget => (
                "slow".to_string(),
                format!("one call took {:.1} s", took.as_secs_f64()),
            ),
            Ok(()) => continue,
        };
        // One finding for each distinct panic text (and one for "slow").
        let key = if kind == "panic" {
            detail.clone()
        } else {
            kind.clone()
        };
        if seen.contains(&key) {
            continue;
        }
        seen.push(key);
        found.push(Finding {
            kind,
            detail,
            iteration: i,
            seed,
            source,
            mutations,
            input,
        });
    }
    if found.is_empty() {
        eprintln!(
            "fuzz target {name}: {total} inputs ({} seeds, {iters} mutated), no failure, {:.1} s, slowest call {:.2} s",
            seeds.len(),
            started.elapsed().as_secs_f64(),
            slowest.as_secs_f64()
        );
        return;
    }
    let mut report = format!(
        "fuzz target {name}: {} distinct failure(s) in {total} inputs (base seed {base}, SNIFF_FUZZ_ITERS={iters})\n",
        found.len()
    );
    for f in &found {
        let file = save_failure(name, f);
        let shown: Vec<&String> = f.mutations.iter().take(12).collect();
        report.push_str(&format!(
            "- {}: {}\n  iteration {}, input seed {}, seed input {}, {} bytes, saved to {}\n  mutations: {:?}\n",
            f.kind,
            f.detail,
            f.iteration,
            f.seed,
            f.source,
            f.input.len(),
            file.display(),
            shown
        ));
    }
    panic!("{report}");
}

fn save_failure(name: &str, f: &Finding) -> PathBuf {
    let path = std::env::temp_dir().join(format!("sniff-fuzz-{name}-{}-{}.bin", f.seed, f.kind));
    let _ = std::fs::write(&path, &f.input);
    path
}

// ---------------------------------------------------------------------------
// Seed inputs
// ---------------------------------------------------------------------------

pub(crate) fn fixtures_dir() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures")
}

/// The bytes of one committed fixture.
pub(crate) fn fixture(rel: &str) -> Vec<u8> {
    let path = fixtures_dir().join(rel);
    std::fs::read(&path).unwrap_or_else(|e| panic!("cannot read fixture {path:?}: {e}"))
}

/// Every file under `dir` (below `tests/fixtures`) whose extension is in
/// `exts`, in path order.
pub(crate) fn fixtures_with(dir: &str, exts: &[&str]) -> Vec<Vec<u8>> {
    fn walk(dir: &Path, exts: &[&str], out: &mut Vec<PathBuf>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, exts, out);
            } else if p
                .extension()
                .and_then(|x| x.to_str())
                .is_some_and(|x| exts.contains(&x))
            {
                out.push(p);
            }
        }
    }
    let mut paths = Vec::new();
    walk(&fixtures_dir().join(dir), exts, &mut paths);
    paths.sort();
    paths
        .iter()
        .filter_map(|p| std::fs::read(p).ok())
        .filter(|b| b.len() <= 200_000)
        .collect()
}

/// A scratch folder that is removed when it drops.
pub(crate) struct Scratch(pub(crate) PathBuf);

impl Scratch {
    pub(crate) fn new(tag: &str) -> Scratch {
        let dir = std::env::temp_dir().join(format!("sniff-fuzz-run-{}-{tag}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("cannot make the scratch folder");
        Scratch(dir)
    }

    /// Writes `bytes` to a file `name` in the folder and returns its path.
    pub(crate) fn file(&self, name: &str, bytes: &[u8]) -> PathBuf {
        let p = self.0.join(name);
        std::fs::write(&p, bytes).expect("cannot write the scratch file");
        p
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Grammar pieces that text targets insert: brackets, quotes, comment
/// openers and escapes of the languages the graph reads.
pub(crate) const TEXT_TOKENS: &[&[u8]] = &[
    b"(",
    b")",
    b"\"",
    b"'",
    b"{",
    b"}",
    b"[",
    b"]",
    b"/*",
    b"*/",
    b"//",
    b"\\",
    b"`",
    b"\"\"\"",
    b"'''",
    b"$$",
    b"--",
    b"#",
    b"<",
    b">",
    b";",
    b",",
    b".",
    b"\n",
    b"\r\n",
    b"\0",
    b"r#\"",
    b"\"#",
    b"{{",
    b"}}",
    b"\\u{",
    b"\\x",
    b"@",
    b"%",
    b"=",
    b":",
    "\u{feff}".as_bytes(),
    "\u{200f}".as_bytes(),
    "\u{1F600}".as_bytes(),
];

/// A seed made of a `&str`.
pub(crate) fn s(text: &str) -> Vec<u8> {
    text.as_bytes().to_vec()
}

fn lossy(bytes: &[u8]) -> String {
    String::from_utf8_lossy(bytes).into_owned()
}

// ---------------------------------------------------------------------------
// The harness itself
// ---------------------------------------------------------------------------

#[test]
fn the_generator_is_deterministic_and_mutations_stay_bounded() {
    let mut a = Rng(7);
    let mut b = Rng(7);
    assert_eq!(a.next(), b.next());
    let seed = vec![1u8; 100];
    let mut rng = Rng(1);
    for _ in 0..500 {
        let mut log = Vec::new();
        let out = mutate(&mut rng, &seed, TEXT_TOKENS, true, &mut log);
        assert!(out.len() <= max_input() + 4096);
        assert!(!log.is_empty() || out == seed);
    }
}

#[test]
fn a_panic_in_the_target_is_reported_with_its_seed() {
    let result = catch_unwind(|| {
        // Only the seed itself fails, so the test prints one panic.
        fuzz("harness-self-test", &[s("abc")], &[], true, |b| {
            if b == b"abc" {
                panic!("too short");
            }
        });
    });
    let err = result.expect_err("the harness must report the panic");
    let text = panic_text(&*err);
    assert!(text.contains("too short"), "{text}");
    assert!(text.contains("input seed"), "{text}");
    assert!(text.contains("base seed"), "{text}");
}

// ---------------------------------------------------------------------------
// regex_lite
// ---------------------------------------------------------------------------

/// The patterns and the texts of the committed regex vectors.
fn regex_vector_seeds(limit: usize) -> (Vec<Vec<u8>>, Vec<Vec<u8>>) {
    let data = String::from_utf8(fixture("regex_vectors.jsonl")).unwrap();
    let mut patterns = Vec::new();
    let mut texts = Vec::new();
    for line in data.lines().take(limit) {
        let v = crate::json_support::from_str(line).unwrap();
        let a = v.as_array().unwrap();
        patterns.push(s(a[0].as_str().unwrap()));
        texts.push(s(a[1].as_str().unwrap()));
    }
    (patterns, texts)
}

const REGEX_TOKENS: &[&[u8]] = &[
    b"(", b")", b"(?:", b"(?i)", b"[", b"]", b"[^", b"{", b"}", b"{2,}", b"{0,100}", b"{1000}",
    b"*", b"+", b"?", b"*?", b"|", b"\\", b"\\d", b"\\b", b"^", b"$", b".", b"-", b"a",
];

#[test]
fn fuzz_regex_lite_patterns() {
    use crate::regex_lite::Regex;
    let (mut seeds, texts) = regex_vector_seeds(150);
    for p in [
        r"[A-Z]{2}\d{6}",
        r"(?i)inv-\d+",
        r"(a|b)*c",
        r"\b\w+@\w+\.com\b",
        r"x{3,5}?",
        r"((a*)*)*",
        r"a{100}{100}",
    ] {
        seeds.push(s(p));
    }
    let samples: Vec<String> = texts
        .iter()
        .take(6)
        .map(|t| lossy(t))
        .chain([
            String::new(),
            "ab12 cd_34.5\nxyz INV-7 AB123456".to_string(),
            "a".repeat(3000),
        ])
        .collect();
    fuzz("regex_lite_patterns", &seeds, REGEX_TOKENS, true, |b| {
        let pattern = lossy(b);
        if let Ok(re) = Regex::new(&pattern) {
            let _ = re.matches_empty();
            for t in &samples {
                let _ = re.find_all(t);
            }
        }
    });
}

#[test]
fn fuzz_regex_lite_text() {
    use crate::regex_lite::Regex;
    let (patterns, texts) = regex_vector_seeds(150);
    let compiled: Vec<Regex> = patterns
        .iter()
        .step_by(12)
        .filter_map(|p| Regex::new(&lossy(p)).ok())
        .chain(
            [
                r"[A-Z]{2}\d{6}",
                r"(?i)inv-\d+",
                r"(a|b)*c",
                r"\b\w+@\w+\.com\b",
                r"x{3,5}?",
                r"((a*)*)*b",
            ]
            .iter()
            .filter_map(|p| Regex::new(p).ok()),
        )
        .collect();
    assert!(compiled.len() >= 8, "{} patterns compiled", compiled.len());
    let mut seeds = texts;
    seeds.push(s("INV-12 AB123456 mail jo@example.com xxxxx aaab"));
    fuzz("regex_lite_text", &seeds, TEXT_TOKENS, true, |b| {
        // One pattern for each input, chosen by the input, so that a call is
        // one search (every pattern is used over a run of many inputs).
        let pick = b.iter().fold(0usize, |h, x| {
            h.wrapping_mul(31).wrapping_add(usize::from(*x))
        });
        let text = lossy(&b[..b.len().min(200_000)]);
        let _ = compiled[pick % compiled.len()].find_all(&text);
    });
}

// ---------------------------------------------------------------------------
// code_facts: the lexers of every language, and the SQL scanner
// ---------------------------------------------------------------------------

fn code_seeds(lang: crate::code_facts::Lang) -> Vec<Vec<u8>> {
    use crate::code_facts::Lang;
    let (exts, hand): (&[&str], &[&str]) = match lang {
        Lang::Python => (
            &["py"],
            &[
                "import os, sys\nfrom .lib import util as u\nfrom a.b import (c, d as e)\nimport pandas as pd\nDIR = \"data\"\ndf = pd.read_csv(os.path.join(DIR, \"sales.csv\"))\ndf.to_csv(\"out.csv\", index=False)\nwith open(\"x.txt\", \"w\") as f:\n    f.write(\"\"\"SELECT a FROM t JOIN u ON t.id = u.id\"\"\")\nimportlib.import_module(\"pkg.mod\")\ncur.execute(\"INSERT INTO sink SELECT * FROM src\")\nx = r'raw\\string' + b\"bytes\" + f\"{x}\"\n",
                "def f(a, b=(1, [2, {3: 4}])):\n    '''doc\n    string'''\n    return a  # c \\\n    continued\n",
            ],
        ),
        Lang::Js => (
            &["js", "ts"],
            &[
                "import x from './x.js'; import {a, b as c} from \"lib\";\nconst fs = require('fs');\nfs.readFileSync(\"data.csv\"); fs.writeFileSync(`out.txt`, d);\n/* c */ // c\nconst re = /ab+c[/]/g; const t = `tpl ${a + `nested ${b}`}`;\nexport * from './y';\n",
                "const q = `SELECT * FROM users WHERE id = ${id}`; d3.csv(\"a.csv\").then(x => x / 2 / 3);\n",
            ],
        ),
        Lang::Java => (
            &["java"],
            &[
                "package a.b;\nimport java.nio.file.*;\nimport static java.lang.Math.max;\nclass A { void f() throws Exception { Files.readAllLines(Paths.get(\"in.txt\")); new FileWriter(\"out.txt\"); String s = \"\"\"\n  text block\"\"\"; char c = '\\''; } }\n",
            ],
        ),
        Lang::Go => (
            &[],
            &[
                "package main\nimport (\n\t\"os\"\n\t\"encoding/csv\"\n\t_ \"embed\"\n)\n//go:embed data/in.csv\nvar d string\nfunc main() {\n\tf, _ := os.Open(\"data.csv\")\n\tos.WriteFile(\"out.txt\", []byte(`raw \"string\"`), 0644)\n\tr := 'x'\n}\n",
            ],
        ),
        Lang::Rust => (
            &["rs"],
            &[
                "use std::fs;\nuse crate::util::{x, y as z};\nmod m;\nfn main() { let s = fs::read_to_string(\"in.txt\"); fs::write(\"out.txt\", r#\"raw \"quoted\"\"#); let c = 'a'; let l: &'static str = \"\\u{1F600}\"; } // c /* nested /* c */ */\n",
            ],
        ),
        Lang::R => (
            &["R", "r"],
            &[
                "library(readr)\ndf <- read_csv(\"sales.csv\")\nwrite.csv(df, 'out.csv')\nsource(\"helper.R\")\nx <- r\"(raw)\" # c\n`odd name` <- 1\n",
            ],
        ),
        Lang::Sql => (
            &["sql"],
            &[
                "CREATE TABLE a AS SELECT * FROM b JOIN c USING (id); INSERT INTO d SELECT x FROM e; -- c\n/* c */ UPDATE f SET x=1; {{ ref('model') }} {{ source('s','t') }} SELECT $$x$$ FROM \"q\".\"r\";\nWITH t AS (SELECT 1) SELECT a, b FROM t, u WHERE EXTRACT(year FROM d) > 1;\n",
                "{% set x = 1 %}\nselect * from {{ ref('stg_orders') }} where a in (select b from `proj.ds.tbl`)\n",
            ],
        ),
    };
    let mut seeds: Vec<Vec<u8>> = hand.iter().map(|h| s(h)).collect();
    seeds.extend(fixtures_with("edge_graph_code", exts));
    if lang == Lang::Sql {
        seeds.extend(fixtures_with("edge_graph_lineage", &["sql"]));
        seeds.extend(fixtures_with("edge_graph_sources", &["sql"]));
        seeds.extend(fixtures_with("edge_graph_columns", &["sql"]));
    }
    seeds
}

fn fuzz_code(name: &str, lang: crate::code_facts::Lang) {
    let seeds = code_seeds(lang);
    fuzz(name, &seeds, TEXT_TOKENS, true, |b| {
        let facts = crate::code_facts::analyze(lang, &lossy(b));
        let _ = facts.accesses.len() + facts.imports.len() + facts.sql.len();
    });
}

#[test]
fn fuzz_code_python() {
    fuzz_code("code_python", crate::code_facts::Lang::Python);
}

#[test]
fn fuzz_code_js() {
    fuzz_code("code_js", crate::code_facts::Lang::Js);
}

#[test]
fn fuzz_code_java() {
    fuzz_code("code_java", crate::code_facts::Lang::Java);
}

#[test]
fn fuzz_code_go() {
    fuzz_code("code_go", crate::code_facts::Lang::Go);
}

#[test]
fn fuzz_code_rust() {
    fuzz_code("code_rust", crate::code_facts::Lang::Rust);
}

#[test]
fn fuzz_code_r() {
    fuzz_code("code_r", crate::code_facts::Lang::R);
}

#[test]
fn fuzz_code_sql() {
    fuzz_code("code_sql", crate::code_facts::Lang::Sql);
}

#[test]
fn fuzz_sql_scanner_entry_points() {
    // `looks_like_sql`, `sql_refs` and `sql_columns` run on every string
    // literal of a program, so they get raw hostile text too.
    let seeds = code_seeds(crate::code_facts::Lang::Sql);
    fuzz("sql_scanner", &seeds, TEXT_TOKENS, true, |b| {
        let text = lossy(b);
        let _ = crate::code_facts::looks_like_sql(&text);
        let refs = crate::code_facts::sql_refs(&text);
        let _ = crate::code_facts::sql_columns(&text, &refs);
    });
}

// ---------------------------------------------------------------------------
// people_facts
// ---------------------------------------------------------------------------

#[test]
fn fuzz_people_facts() {
    let mut seeds: Vec<Vec<u8>> = [
        "Jane Smith <jane@example.com>, \"Last, First\" <lf@example.org>, bob@example.net (Bob B)",
        "undisclosed-recipients:;",
        "team: a@x.com, b@y.org;",
        "\"Quoted \\\" name\" <q@example.com>, <@a.com,@b.com:user@c.com>",
        "a@b.c (comment (nested (deeper)))",
        "ATTENDEE;CN=\"Smith, Jane\";ROLE=REQ-PARTICIPANT:mailto:jane@example.com",
        "ORGANIZER;CN=Boss:mailto:boss@example.com",
        "Smith;Jane;Q;Dr.;Jr.",
        "\"Smith, Jane\"",
    ]
    .iter()
    .map(|t| s(t))
    .collect();
    for rel in [
        "edge_graph_people/team.mbox",
        "edge_graph_people/contacts.vcf",
        "edge_graph_people/meeting.ics",
    ] {
        let text = lossy(&fixture(rel));
        seeds.extend(text.lines().take(80).map(s));
    }
    fuzz("people_facts", &seeds, TEXT_TOKENS, true, |b| {
        let text = lossy(b);
        let _ = crate::people_facts::address_list(&text);
        let _ = crate::people_facts::name_key(&text);
        let _ = crate::people_facts::is_role_mailbox(&text);
        #[cfg(feature = "icalendar")]
        {
            for name in ["CN", "ROLE", "cn", ""] {
                let _ = crate::people_facts::property_param(&text, name);
            }
        }
        #[cfg(feature = "vcard")]
        {
            let _ = crate::people_facts::name_from_n(&text);
        }
    });
}

// ---------------------------------------------------------------------------
// sql_ddl
// ---------------------------------------------------------------------------

#[test]
fn fuzz_sql_ddl() {
    let mut seeds: Vec<Vec<u8>> = [
        "CREATE TABLE t (id INT PRIMARY KEY, name VARCHAR(20) NOT NULL, FOREIGN KEY (id) REFERENCES u(id));\nINSERT INTO t VALUES (1,'a;b');\n",
        "CREATE TABLE `a`.`b` (`x` int(11) DEFAULT NULL COMMENT 'it''s', KEY `k` (`x`)) ENGINE=InnoDB;\n/*!40101 SET x=1 */;\n",
        "CREATE TABLE \"s\".\"t\" (c numeric(10,2) DEFAULT (1+(2*3)), d text[]);\nCOPY t (c) FROM stdin;\n1\n\\.\nALTER TABLE ONLY t ADD CONSTRAINT p PRIMARY KEY (c);\n$$ body $$;\n",
        "CREATE TABLE x (a int, CONSTRAINT fk FOREIGN KEY (a) REFERENCES y (b) ON DELETE CASCADE);\nCREATE INDEX i ON x (a);\n",
        "-- comment\nCREATE TABLE IF NOT EXISTS [dbo].[t] ([a] [int] IDENTITY(1,1) NOT NULL);\n",
    ]
    .iter()
    .map(|t| s(t))
    .collect();
    seeds.extend(fixtures_with("edge_graph_lineage", &["sql"]));
    seeds.extend(fixtures_with("edge_graph_sources", &["sql"]));
    let scratch = Scratch::new("sql_ddl");
    fuzz("sql_ddl", &seeds, TEXT_TOKENS, true, |b| {
        // The text at once, and the file through the streaming reader.
        let _ = crate::sql_ddl::parse_str(&lossy(b));
        let path = scratch.file("dump.sql", b);
        let _ = crate::sql_ddl::parse_file(&path);
    });
}

// ---------------------------------------------------------------------------
// git_history
// ---------------------------------------------------------------------------

#[test]
fn fuzz_git_log_parser() {
    let seeds = vec![
        s(
            "\u{1}Jane Smith\u{1f}jane@example.com\nsrc/a.rs\nsrc/b.rs\n\n\u{1}Bob\u{1f}bob@example.org\nREADME.md\n",
        ),
        s("\u{1}Only Name\n\"quoted\\tname\"\nfile with spaces.txt\n\n\u{1}\u{1f}\u{1f}\n"),
        s("\u{1}A\u{1f}a@x.com\n\u{1}B\u{1f}b@x.com\n"),
    ];
    let tokens: &[&[u8]] = &[b"\x01", b"\x1f", b"\n", b"\r\n", b"\"", b"@", b"/"];
    fuzz("git_log", &seeds, tokens, true, |b| {
        let commits = crate::git_history::parse_log(&lossy(b));
        let known: std::collections::HashSet<String> = commits
            .iter()
            .flat_map(|c| c.files.iter().take(50).cloned())
            .collect();
        let _ = crate::git_history::analyze(&commits, &known);
    });
}

// ---------------------------------------------------------------------------
// content_scan
// ---------------------------------------------------------------------------

#[test]
fn fuzz_content_scan() {
    use crate::content_scan::{
        ContentAccumulator, CustomPattern, KnownFiles, Normalize, ScanGuard, register_custom_kind,
    };
    let kind = register_custom_kind("fuzz_ticket").unwrap();
    let patterns = vec![
        CustomPattern {
            kind,
            regex: crate::regex_lite::Regex::new(r"(?i)tk-\d{3,}").unwrap(),
            normalize: Normalize::Upper,
        },
        CustomPattern {
            kind,
            regex: crate::regex_lite::Regex::new(r"\b[A-Z]{2}\d{4}\b").unwrap(),
            normalize: Normalize::Lower,
        },
    ];
    let known = std::sync::Arc::new(
        KnownFiles::new([
            "sales.csv",
            "data/report.pdf",
            "lecture 1.pdf",
            "notes.txt",
            "a.b",
        ])
        .with_patterns(patterns),
    );
    let _guard = ScanGuard::new(Some(known));
    let seeds: Vec<Vec<u8>> = [
        "Contact Alice.Smith@Example.edu.au or bob@gmail.com. See https://doi.org/10.1000/XYZ123 and https://www.Example.com/data/x.csv (sales.csv).",
        "ISBN 978-0-306-40615-7, IBAN GB82 WEST 1234 5698 7654 32, card 4111 1111 1111 1111, uuid 123e4567-e89b-12d3-a456-426614174000, ip 192.168.0.1 and ::1, VIN 1M8GDM9AXKP042788.",
        "SIT720 and ABC123456789 TK-0042 AB1234 read data/report.pdf and lecture 1.pdf then notes.txt",
        "数据分析 数据库 网络 神经网络 ニューラルネットワーク 한국어 데이터",
        "the network of neural weights; the network learns weights.",
        "<a href=\"app.js\">link</a><img src='sales.csv'><script src=a.b></script>",
    ]
    .iter()
    .map(|t| s(t))
    .collect();
    fuzz("content_scan", &seeds, TEXT_TOKENS, true, |b| {
        let text = lossy(b);
        let mut acc = ContentAccumulator::new(true);
        acc.push(&text);
        acc.scan(&text, &text);
        let _ = acc.finish("string");
    });
}

// ---------------------------------------------------------------------------
// Files: documents, images, audio, mail, the graph's own JSON and config
// ---------------------------------------------------------------------------

/// The CRC-32 of `data` (the zip checksum).
fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

/// A zip archive that stores each entry as it is (no compression), so a
/// fuzzer can change the text of one part and the reader still sees it.
fn stored_zip(entries: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in entries {
        let offset = out.len() as u32;
        let crc = crc32(data);
        let len = data.len() as u32;
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0]);
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&len.to_le_bytes());
        out.extend_from_slice(&(name.len() as u16).to_le_bytes());
        out.extend_from_slice(&[0, 0]);
        out.extend_from_slice(name.as_bytes());
        out.extend_from_slice(data);
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0x21, 0]);
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&len.to_le_bytes());
        central.extend_from_slice(&(name.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0; 12]);
        central.extend_from_slice(&offset.to_le_bytes());
        central.extend_from_slice(name.as_bytes());
    }
    let cd_offset = out.len() as u32;
    let cd_len = central.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&(entries.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_len.to_le_bytes());
    out.extend_from_slice(&cd_offset.to_le_bytes());
    out.extend_from_slice(&[0, 0]);
    out
}

/// Every entry of a zip fixture.
fn zip_entries(rel: &str) -> Vec<(String, Vec<u8>)> {
    let path = fixtures_dir().join(rel);
    let mut zip = crate::zip_support::ZipArchive::open(&path)
        .unwrap_or_else(|e| panic!("cannot open {path:?}: {e}"));
    let names: Vec<String> = zip.names().map(str::to_string).collect();
    names
        .into_iter()
        .filter_map(|n| zip.read(&n).ok().map(|d| (n, d)))
        .collect()
}

fn entry(name: &str, text: &str) -> (String, Vec<u8>) {
    (name.to_string(), s(text))
}

/// What the graph reads of a document file, by its extension.
fn read_document(path: &Path) {
    let _ = crate::graph_document_text(path);
    let _ = crate::graph_file_metadata(path);
}

/// Fuzzes one part of a zip-based document. The part's seeds are its text
/// in the fixture and `extra`; every other entry stays as it is.
fn fuzz_zip_part(
    name: &str,
    ext: &str,
    entries: Vec<(String, Vec<u8>)>,
    part: &str,
    extra: &[&str],
) {
    let at = entries
        .iter()
        .position(|(n, _)| n == part)
        .unwrap_or_else(|| panic!("{name}: no part {part}"));
    let mut seeds = vec![entries[at].1.clone()];
    seeds.extend(extra.iter().map(|t| s(t)));
    let scratch = Scratch::new(name);
    let file = format!("doc.{ext}");
    fuzz(name, &seeds, TEXT_TOKENS, true, |b| {
        let mut parts = entries.clone();
        parts[at].1 = b.to_vec();
        let path = scratch.file(&file, &stored_zip(&parts));
        read_document(&path);
    });
}

/// Fuzzes the bytes of one whole file.
fn fuzz_file(name: &str, ext: &str, seeds: Vec<Vec<u8>>, text: bool, run: impl Fn(&Path)) {
    fuzz_file_tokens(name, ext, seeds, TEXT_TOKENS, text, run);
}

fn fuzz_file_tokens(
    name: &str,
    ext: &str,
    seeds: Vec<Vec<u8>>,
    tokens: &[&[u8]],
    text: bool,
    run: impl Fn(&Path),
) {
    let scratch = Scratch::new(name);
    let file = format!("input.{ext}");
    fuzz(name, &seeds, tokens, text, |b| {
        let path = scratch.file(&file, b);
        run(&path);
    });
}

const DOCX_PARA: &str = r#"<?xml version="1.0"?><w:document xmlns:w="w"><w:body><w:p><w:r><w:t>Hello</w:t></w:r><w:r><w:tab/><w:t xml:space="preserve"> world</w:t></w:r></w:p><mc:AlternateContent><mc:Choice><w:p><w:r><w:t>choice</w:t></w:r></w:p></mc:Choice><mc:Fallback><w:p><w:r><w:t>fallback</w:t></w:r></w:p></mc:Fallback></mc:AlternateContent></w:body></w:document>"#;

#[test]
fn fuzz_docx_text() {
    fuzz_zip_part(
        "docx_text",
        "docx",
        zip_entries("edge_graph_sources/report.docx"),
        "word/document.xml",
        &[DOCX_PARA],
    );
}

#[test]
fn fuzz_docx_properties() {
    fuzz_zip_part(
        "docx_properties",
        "docx",
        zip_entries("edge_graph_people/minutes.docx"),
        "docProps/core.xml",
        &[
            r#"<cp:coreProperties><dc:creator>Jane Smith</dc:creator><cp:lastModifiedBy>Tom</cp:lastModifiedBy></cp:coreProperties>"#,
        ],
    );
}

fn pptx_entries() -> Vec<(String, Vec<u8>)> {
    vec![
        entry(
            "[Content_Types].xml",
            "<Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"/>",
        ),
        entry(
            "ppt/slides/slide1.xml",
            r#"<p:sld><p:cSld><p:spTree><p:sp><p:txBody><a:p><a:r><a:t>Title</a:t></a:r></a:p></p:txBody></p:sp></p:spTree></p:cSld></p:sld>"#,
        ),
        entry(
            "ppt/slides/_rels/slide1.xml.rels",
            r#"<Relationships><Relationship Id="rId1" Type="x/hyperlink" Target="https://example.com/a" TargetMode="External"/></Relationships>"#,
        ),
        entry(
            "ppt/notesSlides/notesSlide1.xml",
            r#"<p:notes><a:p><a:r><a:t>Speaker notes</a:t></a:r></a:p></p:notes>"#,
        ),
    ]
}

#[test]
fn fuzz_pptx_text() {
    fuzz_zip_part(
        "pptx_text",
        "pptx",
        pptx_entries(),
        "ppt/slides/slide1.xml",
        &[DOCX_PARA],
    );
}

#[test]
fn fuzz_pptx_relationships() {
    fuzz_zip_part(
        "pptx_relationships",
        "pptx",
        pptx_entries(),
        "ppt/slides/_rels/slide1.xml.rels",
        &[
            r#"<Relationships><Relationship Target="file:///a%20b.csv" TargetMode="External"/></Relationships>"#,
        ],
    );
}

#[test]
fn fuzz_odf_content() {
    fuzz_zip_part(
        "odf_content",
        "odt",
        zip_entries("edge_graph_sources/report.odt"),
        "content.xml",
        &[
            r#"<office:document-content><office:body><office:text><text:p>One <text:span>two</text:span><text:tab/><text:line-break/>three<text:s text:c="3"/></text:p><text:h>Head</text:h><text:a xlink:href="https://example.com">link</text:a></office:text></office:body></office:document-content>"#,
        ],
    );
}

#[test]
fn fuzz_odf_meta() {
    fuzz_zip_part(
        "odf_meta",
        "odt",
        zip_entries("edge_graph_sources/report.odt"),
        "meta.xml",
        &[
            r#"<office:document-meta><office:meta><meta:initial-creator>Jane</meta:initial-creator><dc:creator>Tom</dc:creator></office:meta></office:document-meta>"#,
        ],
    );
}

fn epub_part(suffixes: &[&str]) -> (Vec<(String, Vec<u8>)>, String) {
    let entries = zip_entries("edge_graph_sources/report.epub");
    let part = entries
        .iter()
        .find(|(n, _)| suffixes.iter().any(|x| n.ends_with(x)))
        .map(|(n, _)| n.clone())
        .expect("the epub fixture has the part");
    (entries, part)
}

#[test]
fn fuzz_epub_chapter() {
    let (entries, chapter) = epub_part(&[".xhtml", ".html"]);
    fuzz_zip_part(
        "epub_chapter",
        "epub",
        entries,
        &chapter,
        &[
            "<html><body><h1>T</h1><p>One &amp; two &#233; &nbsp;<a href=\"x.html\">l</a><br/><script>a<b</script><style>p{}</style></p></body></html>",
        ],
    );
}

#[test]
fn fuzz_epub_package() {
    let (entries, opf) = epub_part(&[".opf"]);
    fuzz_zip_part("epub_package", "epub", entries, &opf, &[]);
}

#[test]
fn fuzz_epub_container() {
    let entries = zip_entries("edge_graph_sources/report.epub");
    fuzz_zip_part(
        "epub_container",
        "epub",
        entries,
        "META-INF/container.xml",
        &[],
    );
}

/// A stored EPUB with the package `opf` and the chapters `chapters`.
#[cfg(any(feature = "xlsx", feature = "npy"))]
fn epub_with(opf: &str, chapters: &[(&str, String)]) -> Vec<u8> {
    let mut entries = vec![
        entry("mimetype", "application/epub+zip"),
        entry(
            "META-INF/container.xml",
            r#"<container><rootfiles><rootfile full-path="OEBPS/content.opf"/></rootfiles></container>"#,
        ),
        entry("OEBPS/content.opf", opf),
    ];
    for (name, text) in chapters {
        entries.push(entry(&format!("OEBPS/{name}"), text));
    }
    stored_zip(&entries)
}

/// A spine that names one chapter many times read and kept the chapter
/// each time. The input that the fuzz target `epub_package` found (input
/// seed 10594067974401670367, 318,149 bytes) names `section0001` in 1,035
/// spine entries. A valid spine names an item once (EPUBCheck OPF-034), so
/// the reader now reads each chapter once, at its first place.
#[cfg(any(feature = "xlsx", feature = "npy"))]
#[test]
fn an_epub_spine_that_repeats_a_chapter_reads_it_once() {
    let item = |id: &str| {
        format!(r#"<item id="{id}" href="{id}.xhtml" media-type="application/xhtml+xml"/>"#)
    };
    let opf = |refs: &[&str]| {
        let spine: String = refs
            .iter()
            .map(|r| format!(r#"<itemref idref="{r}"/>"#))
            .collect();
        format!(
            "<package><manifest>{}{}</manifest><spine>{spine}</spine></package>",
            item("c1"),
            item("c2")
        )
    };
    let chapters = [
        (
            "c1.xhtml",
            "<html><body><p>Alpha beta</p><p>Gamma</p></body></html>".to_string(),
        ),
        (
            "c2.xhtml",
            "<html><body><p>Delta</p></body></html>".to_string(),
        ),
    ];
    let scratch = Scratch::new("epub-repeat");
    let once = scratch.file("once.epub", &epub_with(&opf(&["c1", "c2"]), &chapters));
    let again = scratch.file(
        "again.epub",
        &epub_with(&opf(&["c1", "c2", "c1", "c2"]), &chapters),
    );
    let lines = crate::graph_document_text(&once).expect("text");
    assert_eq!(lines, ["Alpha beta", "Gamma", "Delta"]);
    assert_eq!(crate::graph_document_text(&again).expect("text"), lines);
    // One chapter of 200 KB named 2,000 times: 400 MB of reading before.
    let big = format!(
        "<html><body>{}</body></html>",
        "<p>word word word</p>".repeat(10_000)
    );
    let many = vec!["c1"; 2000];
    let path = scratch.file(
        "many.epub",
        &epub_with(&opf(&many), &[("c1.xhtml", big), chapters[1].clone()]),
    );
    let start = Instant::now();
    let lines = crate::graph_document_text(&path).expect("text");
    let took = start.elapsed();
    assert_eq!(lines.len(), 10_000);
    assert!(took < Duration::from_secs(10), "{took:?}");
}

/// 40,000 manifest items and a spine of 40,000 entries: the reader looked
/// for each entry in the whole manifest (found while fixing the test
/// above). The first item of each id is now kept in a map.
#[cfg(any(feature = "xlsx", feature = "npy"))]
#[test]
fn a_long_epub_manifest_is_read_in_linear_time() {
    let n = 40_000;
    let mut opf = String::from("<package><manifest>");
    for i in 0..n {
        opf.push_str(&format!(
            r#"<item id="i{i}" href="missing{i}.xhtml" media-type="application/xhtml+xml"/>"#
        ));
    }
    opf.push_str(r#"<item id="c1" href="c1.xhtml" media-type="application/xhtml+xml"/>"#);
    opf.push_str("</manifest><spine>");
    for i in (0..n).rev() {
        opf.push_str(&format!(r#"<itemref idref="i{i}"/>"#));
    }
    opf.push_str(r#"<itemref idref="c1"/></spine></package>"#);
    let chapter = "<html><body><p>Only this</p></body></html>".to_string();
    let scratch = Scratch::new("epub-manifest");
    let path = scratch.file("long.epub", &epub_with(&opf, &[("c1.xhtml", chapter)]));
    let start = Instant::now();
    let lines = crate::graph_document_text(&path).expect("text");
    let took = start.elapsed();
    assert_eq!(lines, ["Only this"]);
    assert!(took < Duration::from_secs(10), "{took:?}");
}

#[test]
fn fuzz_document_archives_whole() {
    // The archive bytes themselves: a changed length, offset or name.
    for (name, ext, rel) in [
        ("zip_docx", "docx", "edge_graph_sources/report.docx"),
        ("zip_odt", "odt", "edge_graph_sources/report.odt"),
        ("zip_epub", "epub", "edge_graph_sources/report.epub"),
    ] {
        fuzz_file(name, ext, vec![fixture(rel)], false, read_document);
    }
}

#[test]
fn fuzz_rtf() {
    let mut seeds = vec![
        fixture("edge_rtf_word_style.rtf"),
        fixture("edge_graph_sources/report.rtf"),
        s(
            r#"{\rtf1\ansi\ansicpg1252\deff0{\fonttbl{\f0 Arial;}}{\info{\author Jane Smith}{\company Acme}}\pard Hello \b world\b0\par {\field{\*\fldinst HYPERLINK "https://example.com"}{\fldrslt link}} 荤? \'e9 {\*\unknown skipped}\par}"#,
        ),
        s(r"{\rtf1{\pict\wmetafile8 0102}\uc2⌺b {\bin5 abcde}}"),
    ];
    seeds.retain(|b| b.len() < 100_000);
    let tokens: &[&[u8]] = &[
        b"{",
        b"}",
        b"\\",
        b"\\'",
        b"\\u",
        b"\\bin",
        b"\\*",
        b"\\uc",
        b"\\par",
        b"\\ansicpg",
        b"\\field",
        b"\\info",
        b"\\pict",
        b"-",
        b"99999999999",
    ];
    fuzz_file_tokens("rtf", "rtf", seeds, tokens, true, read_document);
}

fn image_seeds(exts: &[&str]) -> Vec<Vec<u8>> {
    let mut seeds = Vec::new();
    for dir in [
        "edge_graph_image_metadata",
        "edge_graph_images",
        "edge_graph_geotime",
    ] {
        seeds.extend(fixtures_with(dir, exts));
    }
    seeds.retain(|b| b.len() < 60_000);
    seeds
}

fn fuzz_image_metadata(name: &str, ext: &str, exts: &[&str]) {
    fuzz_file(name, ext, image_seeds(exts), false, |path| {
        let _ = crate::graph_file_metadata(path);
        let _ = crate::graph_places_and_days(path, Some(0.5), true);
    });
}

#[test]
fn fuzz_image_metadata_jpeg() {
    fuzz_image_metadata("image_meta_jpeg", "jpg", &["jpg", "jpeg"]);
}

#[test]
fn fuzz_image_metadata_png() {
    fuzz_image_metadata("image_meta_png", "png", &["png"]);
}

#[test]
fn fuzz_image_metadata_webp() {
    fuzz_image_metadata("image_meta_webp", "webp", &["webp"]);
}

#[test]
fn fuzz_image_metadata_tiff() {
    fuzz_image_metadata("image_meta_tiff", "tif", &["tif", "tiff"]);
}

#[test]
fn fuzz_image_hash_png() {
    fuzz_file(
        "image_hash_png",
        "png",
        image_seeds(&["png"]),
        false,
        |path| {
            let _ = crate::graph_image_hash(path, true);
        },
    );
}

#[test]
fn fuzz_image_hash_jpeg() {
    fuzz_file(
        "image_hash_jpeg",
        "jpg",
        image_seeds(&["jpg", "jpeg"]),
        false,
        |path| {
            let _ = crate::graph_image_hash(path, true);
        },
    );
}

fn fuzz_audio(name: &str, ext: &str, exts: &[&str]) {
    let mut seeds = fixtures_with("edge_graph_audio", exts);
    seeds.retain(|b| b.len() < 200_000);
    fuzz_file(name, ext, seeds, false, |path| {
        let _ = crate::graph_file_metadata(path);
    });
}

#[test]
fn fuzz_audio_mp3() {
    fuzz_audio("audio_mp3", "mp3", &["mp3"]);
}

#[test]
fn fuzz_audio_mp4() {
    fuzz_audio("audio_mp4", "m4a", &["m4a"]);
}

#[test]
fn fuzz_audio_flac() {
    fuzz_audio("audio_flac", "flac", &["flac"]);
}

#[test]
fn fuzz_audio_ogg() {
    fuzz_audio("audio_ogg", "ogg", &["ogg"]);
}

#[test]
fn fuzz_audio_opus() {
    fuzz_audio("audio_opus", "opus", &["opus"]);
}

#[cfg(feature = "xlsx")]
#[test]
fn fuzz_outlook_msg() {
    let mut seeds = fixtures_with("", &["msg"]);
    seeds.retain(|b| b.len() < 300_000);
    assert!(seeds.len() >= 3, "{} .msg seeds", seeds.len());
    fuzz_file("outlook_msg", "msg", seeds, false, |path| {
        if let Ok(bytes) = crate::xlsx_support::msg_to_rfc822(path) {
            let text = String::from_utf8_lossy(&bytes).into_owned();
            for line in text.lines().take(8) {
                let _ = crate::people_facts::address_list(line);
            }
        }
    });
}

#[test]
fn fuzz_graph_json() {
    let scratch = Scratch::new("graph_json_seed");
    let mut seeds: Vec<Vec<u8>> = [
        r#"{"directed":false,"multigraph":false,"graph":{"version":1,"input":"x","unresolved_references":0,"communities":[{"label":"a","members":[0,1]}]},"nodes":[{"id":"a.csv","label":"a","type":"file","file_type":"csv","source_file":"a.csv","community":0},{"id":"b.csv","label":"b","type":"table","file_type":"csv","community":0}],"links":[{"source":"a.csv","target":"b.csv","relation":"joins","confidence":"EXTRACTED","confidence_score":1.0,"weight":1.0,"evidence":["a = b"]}]}"#,
        r#"{"links":[{"source":"a","target":"b"}],"nodes":[{"id":"a"},{"id":"b"}]}"#,
        r#"[1, 2]"#,
        r#"{"nodes":[{"id":"a","attrs":{"k":[1,2,{"x":null}]}}],"links":[],"graph":{"version":99}}"#,
    ]
    .iter()
    .map(|t| s(t))
    .collect();
    // A real graph.json, written by the graph command.
    for (dir, flags) in [
        ("edge_graph_code", vec![]),
        ("edge_graph_people", vec!["--people"]),
    ] {
        let out = scratch.0.join(format!("out-{dir}"));
        let mut args = vec![
            fixtures_dir().join(dir).to_string_lossy().into_owned(),
            out.to_string_lossy().into_owned(),
            "--no-cache".to_string(),
        ];
        args.extend(flags.iter().map(|f| f.to_string()));
        if crate::run_graph(&args).is_ok()
            && let Ok(bytes) = std::fs::read(out.join("graph.json"))
            && bytes.len() < 400_000
        {
            seeds.push(bytes);
        }
    }
    assert!(seeds.len() >= 5, "no real graph.json seed");
    let tokens: &[&[u8]] = &[
        b"{",
        b"}",
        b"[",
        b"]",
        b"\"",
        b",",
        b":",
        b"\\u",
        b"\\",
        b"null",
        b"-",
        b"1e999",
        b"\"nodes\"",
        b"\"links\"",
        b"\"graph\"",
    ];
    fuzz("graph_json", &seeds, tokens, true, |b| {
        let path = scratch.file("graph.json", b);
        let _ = crate::knowledge_graph::from_json(&path);
        let _ = crate::json_support::from_str(&lossy(b));
    });
}

#[test]
fn fuzz_graph_json_streaming() {
    use crate::json_support::{MemberMode, stream_object_members};
    let seeds: Vec<Vec<u8>> = [
        r#"{"a":[1,2,3],"nodes":[{"id":"x"},{"id":"y"}],"graph":{"k":"v"},"links":[]}"#,
        r#"{"nodes":[[1,[2,[3]]],"s",null,true,-1.5e3],"x":{"y":{"z":{}}}}"#,
    ]
    .iter()
    .map(|t| s(t))
    .collect();
    let tokens: &[&[u8]] = &[b"{", b"}", b"[", b"]", b"\"", b",", b":", b"\\u", b"\\"];
    fuzz("json_stream", &seeds, tokens, true, |b| {
        let _ = stream_object_members(
            std::io::Cursor::new(b.to_vec()),
            |k| match k {
                "graph" => MemberMode::Whole,
                "nodes" | "links" => MemberMode::Elements,
                _ => MemberMode::Skip,
            },
            |_, _| Ok(()),
        );
    });
}

const CONFIG_TOKENS: &[&[u8]] = &[
    b"[", b"]", b"[[", b"]]", b"{", b"}", b"\"", b"'", b"=", b":", b",", b"\\", b"\n", b"0x",
    b"1e999", b"-", b"\"\"\"", b"#", b".",
];

// `load` registers the names of the identifier rules in a registry that
// holds 256 kinds for the whole process. These two targets stay far below
// that count at the default number of inputs. A very long run can fill
// the registry, which gives a clean error and nothing else.
fn config_fuzz(name: &str, ext: &str, hand: &[&str]) {
    let seeds: Vec<Vec<u8>> = hand.iter().map(|t| s(t)).collect();
    fuzz_file_tokens(name, ext, seeds, CONFIG_TOKENS, true, |path| {
        let _ = crate::knowledge_graph::config::load(path);
    });
}

#[test]
fn fuzz_graph_config_toml() {
    config_fuzz(
        "config_toml",
        "toml",
        &[
            "[graph]\ninclude = [\"*.csv\"]\nexclude = [\"tmp/*\"]\nfolders = true\nsamples = 5\ngeo_cell = 0.5\nresolution = 1.0\n\n[[identifier]]\nname = \"ticket\"\npattern = \"TK-\\\\d{4}\"\nnormalize = \"upper\"\n\n[[link]]\nsource = \"file:a.csv\"\ntarget = \"file:b.csv\"\nrelation = \"related_to\"\nconfidence = \"EXTRACTED\"\n\n[[reject]]\nrelation = \"similar_to\"\n\n[[alias]]\nfrom = \"email:a@x.com\"\nto = \"email:b@x.com\"\n\n[ignore]\nentities = [\"domain:*\"]\n",
        ],
    );
}

#[test]
fn fuzz_graph_config_json() {
    config_fuzz(
        "config_json",
        "json",
        &[
            r#"{"graph":{"include":["*.csv"],"samples":3,"jobs":2},"identifier":[{"name":"ticket","pattern":"TK-\\d{4}","normalize":"lower"}],"link":[{"source":"a","target":"b","relation":"joins","weight":2}],"reject":[{"source":"x"}],"alias":[{"from":"email:a@x.com","to":"email:b@x.com"}],"ignore":{"entities":["x*"]}}"#,
        ],
    );
}

#[test]
fn fuzz_links_file() {
    let seeds: Vec<Vec<u8>> = [
        r#"{"nodes":[{"id":"person:jane","label":"Jane","type":"entity","kind":"person"}],"links":[{"source":"a.csv","target":"b.csv","relation":"joins","label":"x","confidence":"INFERRED","score":0.5,"weight":2,"evidence":["e1","e2"],"by":"me","directed":true}]}"#,
        r#"[{"source":"a","target":"b"},{"source":"b","target":"c","relation":"made_up"}]"#,
        r#"{"links":[{"source":"a","target":"b","evidence":7}]}"#,
        r#"{"nodes":[{"type":"file"}]}"#,
    ]
    .iter()
    .map(|t| s(t))
    .collect();
    fuzz_file("links_file", "json", seeds, true, |path| {
        let mut overrides = crate::knowledge_graph::Overrides::default();
        let _ = crate::read_link_files(&[path.to_path_buf()], &mut overrides);
    });
}

#[cfg(any(feature = "xlsx", feature = "npy"))]
#[test]
fn fuzz_formula_references() {
    let seeds: Vec<Vec<u8>> = [
        "SUM(Data!A1:B2)+'My Sheet'!C3+[1]Other!A1-'Jan:Mar'!A1+\"Data!A1\"+#REF!+'it''s'!A1",
        "IF(A1>0,\"a\"\"b\",'Sheet 2'!$B$2:$C$3)",
        "[2]Sheet1!A1+[10]'Q 1'!B2",
    ]
    .iter()
    .map(|t| s(t))
    .collect();
    let tokens: &[&[u8]] = &[
        b"'", b"\"", b"[", b"]", b"!", b":", b"#REF", b"''", b"\"\"", b"$",
    ];
    fuzz("formula_references", &seeds, tokens, true, |b| {
        let _ = crate::knowledge_graph::fuzz_formula_sheets(&lossy(b));
    });
}

// ---------------------------------------------------------------------------
// Scaling probe: does the time grow faster than the input?
// ---------------------------------------------------------------------------

/// Hostile shapes of about `n` bytes. Each one is a long run of one
/// grammar token, which is what turns a linear scan into a quadratic one.
fn shapes(n: usize) -> Vec<(&'static str, String)> {
    let rep = |piece: &str| piece.repeat(n / piece.len().max(1));
    vec![
        ("open-paren", rep("(")),
        ("open-bracket", rep("[")),
        ("open-brace", rep("{")),
        ("open-tag", rep("<a>")),
        ("close-paren", rep(")")),
        ("double-quote", rep("\"")),
        ("apostrophe", rep("'")),
        ("backslash", rep("\\")),
        ("backtick", rep("`")),
        ("spaces", rep(" ")),
        ("newlines", rep("\n")),
        ("digits", rep("0")),
        ("letters", rep("a")),
        ("dotted", rep("a.")),
        ("call-chain", rep("a.b(")),
        ("nested-call", rep("f(\"x.csv\", ")),
        ("string-args", rep("f(\"a\") ")),
        ("commas", rep("a@b.co,")),
        ("semicolons", rep(";")),
        ("comment-open", rep("/*")),
        ("line-comment", rep("//x\n")),
        ("dollar", rep("$$")),
        ("union", rep("SELECT a FROM t UNION ")),
        ("create", rep("CREATE TABLE t (a int, ")),
        ("words", rep("word ")),
        ("emails", rep("a@b.com ")),
        ("angle", rep("<")),
        ("at-sign", rep("@")),
        ("colon", rep(":")),
        ("equals", rep("=")),
        ("semi-eq", rep(";a=b")),
        ("percent", rep("%")),
        ("star", rep("*")),
        ("pipe", rep("|")),
        ("hash", rep("#")),
        ("dash", rep("-")),
        ("start-of-record", rep("\u{1}a\u{1f}b\nf\n")),
        ("cjk", rep("数据")),
        ("quote-pair", rep("\"a\"")),
        ("brace-pair", rep("{}")),
        ("paren-pair", rep("()")),
        ("unicode-escape", rep("\"\\u{")),
        (
            "unicode-escape-in-string",
            format!("\"{}", "\\u{".repeat(n / 3)),
        ),
        ("hex-escape", rep("\\x")),
        ("jinja-block", rep("{% x %}")),
        ("jinja-expr", rep("{{ ref('a') }}")),
        ("jinja-open", rep("{%")),
        ("markup-comment", rep("<!--")),
        ("markup-end", rep("-->")),
        ("cdata", rep("<![CDATA[")),
        ("entity", rep("&#")),
        ("entity-named", rep("&amp;")),
        ("close-tag", rep("</")),
        ("tag-attribute", rep("<a href=\"")),
        ("text-paragraph", rep("<text:p>x")),
        ("rtf-group", rep("{\\*\\x")),
        ("rtf-control", rep("\\par ")),
        ("rtf-escape", rep("\\'e9")),
        ("rtf-unicode", rep("\\u1234?")),
        ("at-quote", rep("a@b.co\"")),
        ("angle-address", rep("<a@b.co>")),
        ("sheet-ref", rep("'a'!")),
        ("sheet-bracket", rep("[1]")),
        (
            "copy-block",
            format!("COPY t FROM stdin;\n{}", "1\t2\n".repeat(n / 4)),
        ),
        ("heredoc", rep("<<EOF\n")),
        ("raw-string", rep("r#\"")),
        ("triple-quote", rep("\"\"\"")),
        ("dotted-call", format!("{}f(", "a.".repeat(n / 2))),
        ("path-chain", format!("{}f(", "a::".repeat(n / 3))),
        ("chained-open", rep("Path(].open(")),
        ("nested-strings", rep("(\"a\" ")),
        ("nested-calls", rep("f(\"a.csv\", ")),
    ]
}

/// The smallest of two timings of `run`.
fn time_min(run: &dyn Fn(&str), text: &str) -> Duration {
    (0..2)
        .map(|_| {
            let t = Instant::now();
            run(text);
            t.elapsed()
        })
        .min()
        .unwrap_or_default()
}

/// Times `run` on every hostile shape at two sizes, one four times the
/// other. Linear code takes about four times as long on the larger one. A
/// shape whose time grows by more than seven times, and takes longer than
/// 150 ms, is superlinear: the line is printed at once and returned.
fn probe(label: &str, run: &dyn Fn(&str)) -> Vec<String> {
    let (small, big) = (10_000usize, 40_000usize);
    let small_shapes = shapes(small);
    let big_shapes = shapes(big);
    let mut flagged = Vec::new();
    for ((name, a), (_, b)) in small_shapes.iter().zip(&big_shapes) {
        let t1 = time_min(run, a);
        if t1 > Duration::from_millis(1500) {
            let line = format!(
                "{label} / {name}: {:.3}s at {small} (too slow to scale)",
                t1.as_secs_f64()
            );
            println!("{line}");
            flagged.push(line);
            continue;
        }
        let t2 = time_min(run, b);
        let ratio = t2.as_secs_f64() / t1.as_secs_f64().max(1e-4);
        if ratio > 7.0 && t2 > Duration::from_millis(150) {
            let line = format!(
                "{label} / {name}: {:.3}s at {small}, {:.3}s at {big} (x{ratio:.1})",
                t1.as_secs_f64(),
                t2.as_secs_f64()
            );
            println!("{line}");
            flagged.push(line);
        }
    }
    println!("probe done: {label}");
    flagged
}

fn finish_probe(flagged: Vec<String>) {
    assert!(flagged.is_empty(), "superlinear:\n{}", flagged.join("\n"));
}

/// Openers for `pair_probe`: grammar tokens, and calls and bare
/// parentheses that hold a string.
const PAIR_OPENERS: &[&str] = &[
    "(",
    "[",
    "{",
    "<a>",
    "\"",
    "'",
    "`",
    "/*",
    "\\u{",
    "{{",
    "{%",
    "$$",
    "<",
    "\\",
    "(\"a\" ",
    "(\"a.csv\" ",
    "f(",
    "f(\"a\", ",
    "[\"a\", ",
    "{\"a\": ",
];

/// Fillers of about 40,000 bytes for `pair_probe`: runs of one token, one
/// long string literal, and many short ones.
fn pair_fillers() -> Vec<(&'static str, String)> {
    let n = 40_000;
    let rep = |piece: &str| piece.repeat(n / piece.len());
    vec![
        ("spaces", rep(" ")),
        ("letters", rep("a")),
        ("newlines", rep("\n")),
        ("digits", rep("0")),
        ("commas", rep(",")),
        ("dots", rep(".")),
        ("words", rep("a b ")),
        ("long string", format!("\"{}x.csv\"", " ".repeat(n))),
        ("long backtick string", format!("`{}x.csv`", " ".repeat(n))),
        ("long raw string", format!("r\"{}x.csv\"", " ".repeat(n))),
        ("many strings", rep("\"a\" ")),
    ]
}

/// Times `run` on a run of openers before a filler, for each opener and
/// filler: 2,000 openers and 8,000 openers before the same 40,000 bytes.
/// The input grows by at most 1.6 times, so linear code takes at most
/// about 1.6 times as long. Code that reads the filler again for each
/// opener, or each opener again for each opener, takes about four or
/// sixteen times as long. A pair whose time grows by more than 2.5 times,
/// and takes longer than 150 ms, is flagged.
fn pair_probe(label: &str, run: &dyn Fn(&str)) -> Vec<String> {
    let mut flagged = Vec::new();
    for open in PAIR_OPENERS {
        for (fill, filler) in pair_fillers() {
            let a = format!("x = {}{filler}", open.repeat(2000));
            let b = format!("x = {}{filler}", open.repeat(8000));
            let t1 = time_min(run, &a);
            if t1 > Duration::from_millis(1500) {
                let line = format!(
                    "{label} / {open:?} + {fill}: {:.3}s with 2,000 openers (too slow to scale)",
                    t1.as_secs_f64()
                );
                println!("{line}");
                flagged.push(line);
                continue;
            }
            let t2 = time_min(run, &b);
            let ratio = t2.as_secs_f64() / t1.as_secs_f64().max(1e-4);
            if ratio > 2.5 && t2 > Duration::from_millis(150) {
                let line = format!(
                    "{label} / {open:?} + {fill}: {:.3}s, {:.3}s with 4 times the openers (x{ratio:.1})",
                    t1.as_secs_f64(),
                    t2.as_secs_f64()
                );
                println!("{line}");
                flagged.push(line);
            }
        }
    }
    println!("pair probe done: {label}");
    flagged
}

#[test]
#[ignore = "a timing probe for a quiet machine; run it by hand"]
fn scaling_probe_pairs() {
    use crate::code_facts::{Lang, analyze};
    let mut flagged: Vec<String> = Vec::new();
    for (name, lang) in [
        ("python", Lang::Python),
        ("js", Lang::Js),
        ("java", Lang::Java),
        ("go", Lang::Go),
        ("rust", Lang::Rust),
        ("r", Lang::R),
        ("sql", Lang::Sql),
    ] {
        flagged.extend(pair_probe(&format!("analyze {name}"), &|t| {
            let _ = analyze(lang, t);
        }));
    }
    flagged.extend(pair_probe("sql_refs", &|t| {
        let _ = crate::code_facts::sql_refs(t);
    }));
    flagged.extend(pair_probe("address_list", &|t| {
        let _ = crate::people_facts::address_list(t);
    }));
    flagged.extend(pair_probe("sql_ddl", &|t| {
        let _ = crate::sql_ddl::parse_str(t);
    }));
    flagged.extend(pair_probe("content_scan", &|t| {
        let mut acc = crate::content_scan::ContentAccumulator::new(true);
        acc.scan(t, t);
        let _ = acc.finish("string");
    }));
    flagged.extend(pair_probe("json", &|t| {
        let _ = crate::json_support::from_str(t);
    }));
    finish_probe(flagged);
}

#[test]
#[ignore = "a timing probe for a quiet machine; run it by hand"]
fn scaling_probe_code() {
    use crate::code_facts::{Lang, analyze};
    let mut flagged: Vec<String> = Vec::new();
    for (name, lang) in [
        ("python", Lang::Python),
        ("js", Lang::Js),
        ("java", Lang::Java),
        ("go", Lang::Go),
        ("rust", Lang::Rust),
        ("r", Lang::R),
        ("sql", Lang::Sql),
    ] {
        flagged.extend(probe(&format!("analyze {name}"), &|t| {
            let _ = analyze(lang, t);
        }));
    }
    flagged.extend(probe("sql_refs", &|t| {
        let _ = crate::code_facts::sql_refs(t);
    }));
    finish_probe(flagged);
}

#[test]
#[ignore = "a timing probe for a quiet machine; run it by hand"]
fn scaling_probe_people_sql_git() {
    let mut flagged: Vec<String> = Vec::new();
    flagged.extend(probe("address_list", &|t| {
        let _ = crate::people_facts::address_list(t);
    }));
    flagged.extend(probe("name_key", &|t| {
        let _ = crate::people_facts::name_key(t);
    }));
    #[cfg(feature = "icalendar")]
    flagged.extend(probe("property_param", &|t| {
        let _ = crate::people_facts::property_param(t, "CN");
    }));
    flagged.extend(probe("sql_ddl", &|t| {
        let _ = crate::sql_ddl::parse_str(t);
    }));
    flagged.extend(probe("git_log", &|t| {
        let _ = crate::git_history::parse_log(t);
    }));
    finish_probe(flagged);
}

#[test]
#[ignore = "a timing probe for a quiet machine; run it by hand"]
fn scaling_probe_scan_regex_json() {
    let mut flagged: Vec<String> = Vec::new();
    flagged.extend(probe("content_scan", &|t| {
        let mut acc = crate::content_scan::ContentAccumulator::new(true);
        acc.scan(t, t);
        let _ = acc.finish("string");
    }));
    flagged.extend(probe("json", &|t| {
        let _ = crate::json_support::from_str(t);
    }));
    #[cfg(any(feature = "xlsx", feature = "npy"))]
    flagged.extend(probe("formula_sheets", &|t| {
        let _ = crate::knowledge_graph::fuzz_formula_sheets(t);
    }));
    let regexes: Vec<crate::regex_lite::Regex> = [
        r"[A-Z]{2}\d{6}",
        r"(?i)inv-\d+",
        r"(a|b)*c",
        r"\b\w+@\w+\.com\b",
        r"((a*)*)*b",
    ]
    .iter()
    .map(|p| crate::regex_lite::Regex::new(p).unwrap())
    .collect();
    flagged.extend(probe("regex find_all", &|t| {
        for re in &regexes {
            let _ = re.find_all(t);
        }
    }));
    finish_probe(flagged);
}

#[test]
#[ignore = "a timing probe for a quiet machine; run it by hand"]
fn scaling_probe_regex_matches_many() {
    // Patterns that match at many places, which is where a find-all loop can
    // read the same text again and again.
    let regexes: Vec<crate::regex_lite::Regex> = [r"a*b|a", r"a+?", r"(a?){30}a{30}", r"\w*x|\w"]
        .iter()
        .map(|p| crate::regex_lite::Regex::new(p).unwrap())
        .collect();
    let mut flagged = Vec::new();
    for (i, re) in regexes.iter().enumerate() {
        flagged.extend(probe(&format!("regex many {i}"), &|t| {
            let _ = re.find_all(t);
        }));
    }
    finish_probe(flagged);
}

#[test]
#[ignore = "a timing probe for a quiet machine; run it by hand"]
fn scaling_probe_documents() {
    let scratch = Scratch::new("probe");
    let docx = zip_entries("edge_graph_sources/report.docx");
    let odt = zip_entries("edge_graph_sources/report.odt");
    let (epub, chapter) = epub_part(&[".xhtml", ".html"]);
    let mut flagged = Vec::new();
    for (label, ext, entries, part) in [
        ("docx", "docx", &docx, "word/document.xml"),
        ("odt", "odt", &odt, "content.xml"),
        ("epub", "epub", &epub, chapter.as_str()),
    ] {
        let at = entries.iter().position(|(n, _)| n == part).unwrap();
        flagged.extend(probe(&format!("document {label}"), &|t| {
            let mut parts = entries.clone();
            parts[at].1 = t.as_bytes().to_vec();
            let path = scratch.file(&format!("doc.{ext}"), &stored_zip(&parts));
            read_document(&path);
        }));
    }
    flagged.extend(probe("rtf", &|t| {
        let path = scratch.file("doc.rtf", format!("{{\\rtf1 {t}}}").as_bytes());
        read_document(&path);
    }));
    finish_probe(flagged);
}

// ---------------------------------------------------------------------------
// sniff-rs mcp: the JSON-RPC messages and the line reader
// ---------------------------------------------------------------------------

/// A server over a scratch folder of three small files, with panics left
/// to the harness. The folder must live as long as the server.
fn mcp_server(tag: &str) -> (Scratch, crate::mcp_server::Server) {
    let dir = Scratch::new(tag);
    dir.file(
        "customers.csv",
        b"id,email\n1,a@example.com\n2,b@example.com\n",
    );
    dir.file(
        "orders.csv",
        b"order_id,customer_id,email\n10,1,a@example.com\n11,2,b@example.com\n",
    );
    dir.file(
        "notes.md",
        b"# Notes\nAsk a@example.com about orders.csv.\n",
    );
    let mut server =
        crate::mcp_server::Server::start(dir.0.clone(), None, Default::default(), false).unwrap();
    server.catch_panics = false;
    (dir, server)
}

const MCP_META: &str = r#""_meta":{"io.modelcontextprotocol/protocolVersion":"2026-07-28","io.modelcontextprotocol/clientCapabilities":{}}"#;

/// One valid line of each kind the server reads.
fn mcp_lines() -> Vec<String> {
    let call = |id: u32, tool: &str, args: &str| {
        format!(
            r#"{{"jsonrpc":"2.0","id":{id},"method":"tools/call","params":{{"name":"{tool}","arguments":{args}}}}}"#
        )
    };
    let mut v = vec![
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-03-26","capabilities":{},"clientInfo":{"name":"f","version":"1"}}}"#.to_string(),
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":"p","method":"ping"}"#.to_string(),
        r#"{"jsonrpc":"2.0","id":2,"method":"tools/list"}"#.to_string(),
        format!(r#"{{"jsonrpc":"2.0","id":3,"method":"server/discover","params":{{{MCP_META}}}}}"#),
        format!(r#"{{"jsonrpc":"2.0","id":4,"method":"tools/list","params":{{{MCP_META}}}}}"#),
        r#"[{"jsonrpc":"2.0","id":5,"method":"ping"},{"jsonrpc":"2.0","method":"notifications/cancelled","params":{"requestId":5}}]"#.to_string(),
        r#"{"jsonrpc":"2.0","id":6,"result":{}}"#.to_string(),
        call(7, "search", r#"{"query":"email orders*","type":"file","top":5}"#),
        call(8, "explain", r#"{"node":"customers.csv"}"#),
        call(9, "neighbors", r#"{"node":"orders.csv","depth":2,"relation":["joins","mentions"]}"#),
        call(10, "path", r#"{"from":"customers.csv","to":"notes.md","paths":3}"#),
        call(11, "subgraph", r#"{"nodes":["customers.csv"],"communities":[0],"depth":2}"#),
        call(12, "communities", r#"{"top":2,"members":true,"confidence":"inferred"}"#),
        call(13, "rank", r#"{"top":3,"sort":"importance","min_score":0.1}"#),
        call(14, "report", "{}"),
        call(15, "profile_file", r#"{"path":"customers.csv","samples":2}"#),
        call(16, "profile_file", r#"{"path":"../../etc/passwd"}"#),
        call(17, "search", r#"{"query":"x","top":0}"#),
    ];
    v.push(format!(
        r#"{{"jsonrpc":"2.0","id":18,"method":"tools/call","params":{{"name":"search","arguments":{{"query":"a"}},{MCP_META}}}}}"#
    ));
    v
}

const MCP_TOKENS: &[&[u8]] = &[
    b"{",
    b"}",
    b"[",
    b"]",
    b"\"",
    b":",
    b",",
    b"\\",
    b"\\u0000",
    b"\\ud800",
    b"null",
    b"true",
    b"-0",
    b"1e999",
    b"1.0",
    b"18446744073709551616",
    b"\"id\":",
    b"\"method\":",
    b"\"params\":",
    b"\"arguments\":",
    b"\"_meta\":",
    b"\"jsonrpc\":\"2.0\"",
    b"\"tools/call\"",
    b"\"initialize\"",
    b"\"2025-03-26\"",
    b"\"2026-07-28\"",
    b"\"io.modelcontextprotocol/protocolVersion\"",
    b"\"depth\":6",
    b"\"top\":200",
    b"\r",
    b"\n",
    b"\xff",
    b"\xc3",
];

/// A reply is one line of JSON.
fn check_mcp_reply(reply: &str) {
    assert!(!reply.contains('\n'), "a reply with a newline: {reply}");
    assert!(
        crate::json_support::from_str(reply).is_ok(),
        "a reply that is not JSON: {reply}"
    );
}

#[test]
fn fuzz_mcp_messages() {
    let (_dir, server) = mcp_server("mcp-messages");
    let server = std::cell::RefCell::new(server);
    let seeds: Vec<Vec<u8>> = mcp_lines().into_iter().map(String::into_bytes).collect();
    let ping = br#"{"jsonrpc":"2.0","id":"alive","method":"ping"}"#;
    fuzz("mcp_messages", &seeds, MCP_TOKENS, true, |input| {
        let mut s = server.borrow_mut();
        // A session in 2025-03-26, so that batches run too.
        s.handle_line(mcp_lines()[0].as_bytes());
        // A mutation can copy a span many times; each line is one tool
        // call, so the first 8 lines keep one input within the time budget.
        for line in input.split(|&b| b == b'\n').take(8) {
            if let Some(reply) = s.handle_line(line) {
                check_mcp_reply(&reply);
            }
        }
        // The server still answers after the input.
        let reply = s.handle_line(ping).expect("no answer to a ping");
        assert!(reply.contains("\"alive\""), "{reply}");
    });
}

#[test]
fn fuzz_mcp_stream() {
    let (_dir, server) = mcp_server("mcp-stream");
    let server = std::cell::RefCell::new(server);
    // This target is about the framing (line ends, long lines, bytes that
    // are not UTF-8), so its seeds hold no tool call: a mutation that
    // copies a span 100 times would make 100 tool calls in one input.
    // `fuzz_mcp_messages` fuzzes the tool calls.
    let lines: Vec<String> = mcp_lines().into_iter().take(8).collect();
    let seeds = vec![
        lines.join("\n").into_bytes(),
        lines[..4].join("\r\n").into_bytes(),
        format!("{}\n\n  \n{{bad\n[]\n{}", lines[0], lines[6]).into_bytes(),
    ];
    fuzz("mcp_stream", &seeds, MCP_TOKENS, true, |input| {
        // The first 32 lines: a debug build takes about 19 ms for one
        // `tools/list`, and a copied span can make hundreds of them. A
        // line keeps its full length, so long lines are still read.
        let end = input
            .iter()
            .enumerate()
            .filter(|(_, b)| **b == b'\n')
            .nth(31)
            .map_or(input.len(), |(i, _)| i + 1);
        let mut out = Vec::new();
        server
            .borrow_mut()
            .serve(std::io::Cursor::new(&input[..end]), &mut out)
            .expect("serve failed on an in-memory stream");
        let text = std::str::from_utf8(&out).expect("output that is not UTF-8");
        for line in text.lines() {
            check_mcp_reply(line);
        }
    });
}

#[test]
fn mcp_survives_long_lines_deep_nesting_and_bad_utf8() {
    let (_dir, mut server) = mcp_server("mcp-hostile");
    let mut input = Vec::new();
    // One line longer than the bound, then deep nesting, invalid UTF-8, a
    // lone surrogate, and a truncated message; a ping after each.
    let ping = |id: u32| format!("{{\"jsonrpc\":\"2.0\",\"id\":{id},\"method\":\"ping\"}}\n");
    input.extend(b"{\"x\":\"");
    input.extend(std::iter::repeat_n(b'a', crate::mcp_server::MAX_LINE + 10));
    input.extend(b"\"}\n");
    input.extend(ping(1).bytes());
    input.extend(std::iter::repeat_n(b'[', 1_000_000));
    input.push(b'\n');
    input.extend(ping(2).bytes());
    input.extend(b"{\"jsonrpc\":\"2.0\",\"id\":3,\"method\":\"\xff\xfe\"}\n");
    input.extend(ping(3).bytes());
    input.extend(br#"{"jsonrpc":"2.0","id":"\ud800","method":"ping"}"#);
    input.push(b'\n');
    input.extend(ping(4).bytes());
    input.extend(br#"{"jsonrpc":"2.0","id":5,"method":"tools/li"#);
    let mut out = Vec::new();
    server.serve(std::io::Cursor::new(input), &mut out).unwrap();
    let replies: Vec<&str> = std::str::from_utf8(&out).unwrap().lines().collect();
    for r in &replies {
        check_mcp_reply(r);
    }
    let codes: Vec<String> = replies
        .iter()
        .map(|r| {
            let v = crate::json_support::from_str(r).unwrap();
            match v.get("error").and_then(|e| e.get("code")) {
                Some(c) => c.to_string(),
                None => format!("ok {}", v.get("id").unwrap()),
            }
        })
        .collect();
    assert_eq!(
        codes,
        [
            "-32600", "ok 1", "-32700", "ok 2", "-32700", "ok 3", "-32700", "ok 4", "-32700"
        ],
        "{replies:?}"
    );
}

// ---------------------------------------------------------------------------
// sniff-rs agent: the JSON, Markdown-block and TOML-block editors
// ---------------------------------------------------------------------------
//
// Each editor reads a file that the user controls. Besides "no panic", each
// target checks what the editor promises for every input that it accepts:
// a second install changes nothing, and an uninstall gives the old bytes
// back (for Markdown and TOML, plus one line end when the old text did not
// end with one). A refused input is fine: the file is then not changed.

use crate::agent_files::{self as agent, Change};

/// The line end that the block editors add to `text`.
fn eol_of(text: &[u8]) -> &'static [u8] {
    if text.windows(2).any(|w| w == b"\r\n") {
        b"\r\n"
    } else {
        b"\n"
    }
}

/// What an uninstall of an appended block gives back: the old text, with a
/// line end when it did not end with one. An empty file is removed.
fn expected_after_block_round_trip(old: &[u8]) -> Change {
    if old.is_empty() {
        return Change::Remove;
    }
    let mut want = old.to_vec();
    if !old.ends_with(b"\n") {
        want.extend_from_slice(eol_of(old));
    }
    Change::Write(want)
}

const AGENT_JSON_TOKENS: &[&[u8]] = &[
    b"{",
    b"}",
    b"[",
    b"]",
    b",",
    b":",
    b"\"mcpServers\"",
    b"\"servers\"",
    b"\"sniff-rs\"",
    b"{\"command\":\"sniff-rs\",\"args\":[\"mcp\"]}",
    b"// note\n",
    b"/* c */",
    b"\\ud800",
    b"1e999",
    b"12345678901234567890123",
    b"\xef\xbb\xbf",
    b"\r\n",
    b"\xff",
];

#[test]
fn fuzz_agent_json() {
    let seeds = vec![
        s(
            "{\"mcpServers\": {\"db\": {\"command\": \"pg\", \"args\": [\"--ro\"]}}, \"theme\": \"Dark\"}\n",
        ),
        s(
            "{\n    \"servers\": {\"x\": {\"type\": \"stdio\", \"command\": \"x\"}},\n    \"inputs\": []\n}",
        ),
        s(
            "{\r\n\t\"a\": [1, 2.5, -0, 1e3, true, null, \"\\u00e9\"],\r\n\t\"b\": {\"c\": {}}\r\n}\r\n",
        ),
        s(
            "\u{feff}{\"mcpServers\": {\"sniff-rs\": {\"command\": \"/opt/sniff-rs\", \"args\": [\"mcp\"]}}}",
        ),
        s("{\"mcpServers\": {\"sniff-rs\": {\"command\": \"other\"}}, \"x\": 1}"),
        s("{\n  // a comment\n  \"mcpServers\": {},\n}\n"),
        s("  \n"),
        s("[1, 2, 3]"),
    ];
    let entry = agent::server_entry(false);
    fuzz("agent_json", &seeds, AGENT_JSON_TOKENS, true, |input| {
        let _ = agent::json_uninstall(Some(input), None, "mcpServers");
        let _ = agent::json_uninstall(Some(input), Some(input), "mcpServers");
        let Ok(change) = agent::json_install(Some(input), "mcpServers", &entry) else {
            return;
        };
        let Change::Write(new) = change else {
            return;
        };
        // The new file is plain JSON with our current entry.
        let doc = crate::json_support::from_slice(
            new.strip_prefix("\u{feff}".as_bytes()).unwrap_or(&new),
        )
        .expect("the editor wrote JSON that does not parse");
        let ours = doc
            .get("mcpServers")
            .and_then(|c| c.get("sniff-rs"))
            .expect("no mcpServers.sniff-rs after install");
        assert!(agent::entry_is_current(ours, &entry));
        assert_eq!(
            agent::json_install(Some(&new), "mcpServers", &entry).unwrap(),
            Change::Unchanged,
            "a second install changed the file"
        );
        // When the old file had no entry of ours, the uninstall gives its
        // bytes back from the backup.
        let had_ours = std::str::from_utf8(input)
            .ok()
            .map(|t| t.strip_prefix('\u{feff}').unwrap_or(t))
            .filter(|t| !t.trim().is_empty())
            .and_then(|t| crate::json_support::from_str(t).ok())
            .is_some_and(|d| {
                d.get("mcpServers")
                    .and_then(|c| c.get("sniff-rs"))
                    .is_some()
            });
        let back = agent::json_uninstall(Some(&new), Some(input), "mcpServers").unwrap();
        if !had_ours {
            assert_eq!(
                back.change,
                Change::Write(input.to_vec()),
                "the uninstall did not give the old bytes back"
            );
            assert!(back.restored_backup);
        }
    });
}

const AGENT_MD_TOKENS: &[&[u8]] = &[
    b"<!-- sniff-rs:begin -->\n",
    b"<!-- sniff-rs:end -->\n",
    b"<!-- sniff-rs:begin -->",
    b"```\n",
    b"```rust\n",
    b"~~~~\n",
    b"    ",
    b"\n",
    b"\r\n",
    b"\r",
    b"# heading\n",
    b"\xef\xbb\xbf",
    b"\xff",
];

#[test]
fn fuzz_agent_markdown_block() {
    let block = agent::md_block_lines().join("\n");
    let seeds = vec![
        s("# Agents\n\nUse cargo.\n"),
        s("# Gemini\r\n\r\nText\r\n"),
        s("no final newline"),
        format!("top\n\n{block}\nafter\n").into_bytes(),
        format!("```md\n{}\n```\n", agent::MD_BEGIN).into_bytes(),
        format!("{}\n{}\n", agent::MD_END, agent::MD_BEGIN).into_bytes(),
        s("```\nan open fence\n"),
        s(""),
    ];
    fuzz(
        "agent_markdown_block",
        &seeds,
        AGENT_MD_TOKENS,
        true,
        |input| {
            let _ = agent::md_uninstall(Some(input));
            let Ok(Change::Write(new)) = agent::md_install(Some(input)) else {
                return;
            };
            assert_eq!(
                agent::md_install(Some(&new)).unwrap(),
                Change::Unchanged,
                "a second install changed the file"
            );
            let back = agent::md_uninstall(Some(&new)).expect("the uninstall refused our own file");
            let had_block = std::str::from_utf8(input).unwrap().contains("sniff-rs:");
            if !had_block {
                assert_eq!(back, expected_after_block_round_trip(input));
            }
        },
    );
}

const AGENT_TOML_TOKENS: &[&[u8]] = &[
    b"# sniff-rs:begin\n",
    b"# sniff-rs:end\n",
    b"[mcp_servers.sniff-rs]\n",
    b"[mcp_servers]\n",
    b"[[mcp_servers]]\n",
    b"mcp_servers = 1\n",
    b"\"\"\"",
    b"'''",
    b"\"",
    b"'",
    b"\\",
    b"\\u00e9",
    b"[",
    b"]",
    b"{",
    b"}",
    b"=",
    b".",
    b",",
    b"#",
    b"\n",
    b"\r\n",
    b"\xff",
];

#[test]
fn fuzz_agent_toml_block() {
    let seeds = vec![
        s(
            "model = \"o3\"  # mine\n\n[mcp_servers.docs]\ncommand = \"docs\"\nargs = [\n  \"a\", # one\n]\n",
        ),
        s(
            "a.b = \"x\\\"y\"\n'c d' = 'lit'\ne = \"\"\"\ntwo \"\" quotes\"\"\"\nf = '''x''''\n[t.\"u.v\"]\nw = 1979-05-27 07:32:00Z\n[[arr]]\ng = { h = [1, {i = 2}] }\n",
        ),
        s(
            "# sniff-rs:begin\n[mcp_servers.sniff-rs]\ncommand = \"/opt/sniff-rs\"\nargs = [\"mcp\"]\n# sniff-rs:end\n",
        ),
        s("x = \"\"\"\n# sniff-rs:begin\n\"\"\"\r\n"),
        s("[mcp_servers]\n\"sniff-rs\" = { command = \"x\" }\n"),
        s("no_newline = true"),
        s(""),
    ];
    fuzz(
        "agent_toml_block",
        &seeds,
        AGENT_TOML_TOKENS,
        true,
        |input| {
            let _ = agent::toml_uninstall(Some(input));
            let Ok(Change::Write(new)) = agent::toml_install(Some(input)) else {
                return;
            };
            let text = std::str::from_utf8(&new).unwrap();
            let scan = agent::toml_scan(text).expect("the editor wrote TOML that does not scan");
            assert!(
                scan.statements.iter().any(|st| st.kind
                    == agent::TomlStmtKind::Table(vec![
                        "mcp_servers".to_string(),
                        "sniff-rs".to_string()
                    ])),
                "no [mcp_servers.sniff-rs] after install"
            );
            assert_eq!(
                agent::toml_install(Some(&new)).unwrap(),
                Change::Unchanged,
                "a second install changed the file"
            );
            let back =
                agent::toml_uninstall(Some(&new)).expect("the uninstall refused our own file");
            let had_block = !agent::toml_scan(std::str::from_utf8(input).unwrap())
                .unwrap()
                .markers
                .is_empty();
            if !had_block {
                assert_eq!(back, expected_after_block_round_trip(input));
            }
        },
    );
}

#[test]
fn agent_editors_survive_huge_and_deep_inputs() {
    let entry = agent::server_entry(true);
    let mut deep = "[".repeat(1_000_000).into_bytes();
    deep.extend(b"\n");
    let long_line = vec![b'a'; 4 << 20];
    for input in [&deep, &long_line] {
        assert!(agent::json_install(Some(input), "servers", &entry).is_err());
        assert!(agent::toml_install(Some(input)).is_err());
        let _ = agent::md_install(Some(input)).unwrap();
    }
    // 100,000 markers: a refusal, not a slow scan.
    let many = format!("{}\n", agent::MD_BEGIN).repeat(100_000);
    assert!(agent::md_install(Some(many.as_bytes())).is_err());
    let many = format!("{}\n", agent::TOML_BEGIN).repeat(100_000);
    assert!(agent::toml_install(Some(many.as_bytes())).is_err());
}

// ---------------------------------------------------------------------------
// ignore_rules: the .gitignore parser and the glob matcher
// (docs/history/37-graph-ignore-files.md)
// ---------------------------------------------------------------------------

const IGNORE_TOKENS: &[&[u8]] = &[
    b"*",
    b"**",
    b"**/",
    b"/**",
    b"/",
    b"?",
    b"[",
    b"]",
    b"[!",
    b"[^",
    b"[[:alpha:]]",
    b"[:",
    b":]",
    b"a-z",
    b"\\",
    b"!",
    b"#",
    b" ",
    b"\\ ",
    b"\t",
    b"\r\n",
    b"\n",
    b"\0",
    b"{a,b}",
    "\u{feff}".as_bytes(),
    "é".as_bytes(),
];

/// Seed ignore files: the fixture's, the examples of gitignore(5), and
/// patterns of every shape.
fn ignore_seeds() -> Vec<Vec<u8>> {
    let mut seeds = vec![
        fixture("edge_graph_ignore/_gitignore"),
        fixture("edge_graph_ignore/_sniff-rs-ignore"),
        fixture("edge_graph_ignore/docs/_gitignore"),
        s("*.[oa]\n*.html\n!foo.html\n/*\n!/foo\n/foo/*\n!/foo/bar\n"),
        s("**/foo\nabc/**\na/**/b\nx**y\nq/x**/y\n**\\/z\n"),
        s("\\#a\n\\!b\nc\\ \nd  \n[a-z]?\n[!x]*\n[[:digit:]]\n"),
        s("a[b\n[[:bogus:]]\nz\\\n[]a]\n[a-]\n//\n/\n!\n"),
        s("\u{feff}crlf\r\nline\r\n"),
    ];
    seeds.push(format!("{}b\n", "*a".repeat(300)).into_bytes());
    seeds.push(format!("{}x\n", "**/".repeat(300)).into_bytes());
    seeds.push(format!("{}]\n", "[".repeat(300)).into_bytes());
    seeds
}

/// Paths to match: short ones of every shape and one long one.
fn ignore_paths() -> Vec<Vec<u8>> {
    let mut paths: Vec<Vec<u8>> = [
        "a",
        "a/b",
        "foo/bar",
        "x/y/z.csv",
        "déjà/#f !",
        "[x]/**/y?",
        "a/aaaa/aaaab",
    ]
    .iter()
    .map(|p| p.as_bytes().to_vec())
    .collect();
    paths.push(format!("{}b", "a/".repeat(100)).into_bytes());
    paths
}

/// The last component of a `/`-separated path.
fn last_name(path: &[u8]) -> &[u8] {
    match path.iter().rposition(|&b| b == b'/') {
        Some(i) => &path[i + 1..],
        None => path,
    }
}

#[test]
fn fuzz_ignore_file() {
    let paths = ignore_paths();
    fuzz(
        "ignore_file",
        &ignore_seeds(),
        IGNORE_TOKENS,
        true,
        |input| {
            let rules = crate::ignore_rules::RuleList::parse(input);
            for (i, p) in paths.iter().enumerate() {
                let _ = rules.decide(p, last_name(p), i % 2 == 0);
            }
        },
    );
}

#[test]
fn fuzz_ignore_paths() {
    // The path is the input, cut at 16 KiB (a path of the walk is shorter:
    // each name is at most 255 bytes); the rules are fixed.
    let text: Vec<u8> = ignore_seeds()
        .into_iter()
        .filter(|s| s.len() < 400)
        .flatten()
        .chain(b"\n*.csv\n!keep*\nbuild/\n/src/**/gen/\n".iter().copied())
        .collect();
    let rules = crate::ignore_rules::RuleList::parse(&text);
    let seeds = ignore_paths();
    fuzz("ignore_paths", &seeds, IGNORE_TOKENS, true, |input| {
        let path = &input[..input.len().min(16 * 1024)];
        let _ = rules.decide(path, last_name(path), false);
        let _ = rules.decide(path, last_name(path), true);
    });
}

#[test]
fn ignore_rules_take_linear_time_on_hostile_patterns() {
    // Many stars, many `**`, deep brackets and long lines, against a long
    // path: each finishes well inside the time budget.
    let path = format!("{}b", "a/".repeat(2000));
    for rules in [
        format!("/{}c\n", "*a".repeat(20_000)),
        format!("{}c\n", "**/a/".repeat(20_000)),
        format!("/{}c\n", "*a/".repeat(20_000)),
        format!("{}\n", "[".repeat(100_000)),
        // Each `[:` inside a class looks for a `]`: one table, not a scan.
        format!("[{}]\n", "[:".repeat(100_000)),
        format!("{}{}\n", "[".repeat(1000), "[:".repeat(100_000)),
        format!("{}]\n", "[[:alpha:]".repeat(10_000)),
        format!("{}\n", "a".repeat(1 << 20)),
        "*\n".repeat(50_000),
    ] {
        let start = Instant::now();
        let _ = crate::ignore_rules::fuzz_decide(rules.as_bytes(), path.as_bytes(), false);
        assert!(
            start.elapsed() < time_budget() * 4,
            "{} bytes of rules took {:?}",
            rules.len(),
            start.elapsed()
        );
    }
}

const CACHE_TOKENS: &[&[u8]] = &[
    b"{",
    b"}",
    b"[",
    b"]",
    b"\"",
    b",",
    b":",
    b"null",
    b"true",
    b"\"format\":",
    b"\"words\":",
    b"\"names\":",
    b"\"side\":",
    b"\"file\":",
    b"\"key\":",
    b"18446744073709551616",
    b"-1",
    b"1e309",
    b"0000000000000000\n",
];

#[test]
fn fuzz_graph_cache_entry() {
    // A cache entry is a file that a crash, a disk or a person can damage.
    // Each input is written as the entry of one CSV file, and the file is
    // read through the cache: no panic, and the file must come out as a
    // run with no cache reads it. Only an input with a good checksum that
    // is not a seed may differ, and a mutation does not make one.
    use crate::knowledge_graph::cache_tests::{FuzzTarget, checksum_ok};
    let t = FuzzTarget::new();
    let seeds = t.seeds.clone();
    fuzz("graph_cache_entry", &seeds, CACHE_TOKENS, true, |b| {
        let same = t.run(b);
        assert!(
            same || (checksum_ok(b) && !seeds.iter().any(|s| s == b)),
            "a damaged cache entry was trusted"
        );
    });
}
