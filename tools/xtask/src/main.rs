//! Verification helpers for sniff-rs. See README.md.
//!
//!   xtask compare OLD NEW FIXTURES [--jobs N]   old vs new binary on every fixture
//!   xtask sweep BINARY FIXTURES [--jobs N]      panics, crashes and timeouts
//!   xtask features [NAME...]                   each Cargo feature builds alone
//!   xtask homebrew VERSION SUMS_FILE           render the Homebrew formula for a release

mod homebrew;

use std::env;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::thread;
use std::time::{Duration, Instant};

/// The five output modes every fixture runs in.
const MODES: &[&[&str]] = &[
    &["--output-format", "md"],
    &["--output-format", "json"],
    &["--output-format", "json-schema"],
    &["--output-format", "sql", "--sql-mode", "inline"],
    &["--output-format", "sql", "--sql-mode", "staging"],
];

/// Graph runs on a graph fixture folder: default flags, then every opt-in.
const GRAPH_FLAGS: &[&[&str]] = &[&[], &["--columns", "--people", "--geo", "--timeline"]];

const TIMEOUT: Duration = Duration::from_secs(300);

/// `println!` that ignores a closed stdout (for example `xtask ... | head`).
macro_rules! say {
    ($($t:tt)*) => {{
        use std::io::Write as _;
        let _ = writeln!(std::io::stdout(), $($t)*);
    }};
}

fn main() -> ExitCode {
    let args: Vec<String> = env::args().skip(1).collect();
    let result = match args.first().map(String::as_str) {
        Some("compare") => compare(&args[1..]),
        Some("sweep") => sweep(&args[1..]),
        Some("features") => features(&args[1..]),
        Some("homebrew") => homebrew::run(&args[1..]),
        _ => {
            eprintln!(
                "usage:\n  xtask compare OLD NEW FIXTURES [--jobs N]\n  xtask sweep BINARY FIXTURES [--jobs N]\n  xtask features [NAME...]\n  xtask homebrew VERSION SUMS_FILE"
            );
            return ExitCode::from(2);
        }
    };
    match result {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(e) => {
            eprintln!("xtask: {e}");
            ExitCode::from(2)
        }
    }
}

// ---- running a binary ----

#[derive(PartialEq, Eq, Clone)]
enum End {
    Code(i32),
    /// Killed by a signal (a crash, an abort, a stack overflow).
    Signal,
    TimedOut,
}

impl std::fmt::Display for End {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            End::Code(c) => write!(f, "{c}"),
            End::Signal => write!(f, "signal"),
            End::TimedOut => write!(f, "timeout"),
        }
    }
}

#[derive(PartialEq, Eq, Clone)]
struct Outcome {
    end: End,
    stdout: Vec<u8>,
    stderr: Vec<u8>,
}

fn run(binary: &Path, args: &[String]) -> Outcome {
    let mut child = match Command::new(binary)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
    {
        Ok(c) => c,
        Err(e) => {
            return Outcome {
                end: End::Code(-1),
                stdout: Vec::new(),
                stderr: format!("spawn failed: {e}").into_bytes(),
            };
        }
    };
    let mut out = child.stdout.take().expect("piped");
    let mut err = child.stderr.take().expect("piped");
    let t_out = thread::spawn(move || {
        let mut v = Vec::new();
        let _ = out.read_to_end(&mut v);
        v
    });
    let t_err = thread::spawn(move || {
        let mut v = Vec::new();
        let _ = err.read_to_end(&mut v);
        v
    });
    let start = Instant::now();
    let end = loop {
        match child.try_wait() {
            Ok(Some(status)) => break status.code().map_or(End::Signal, End::Code),
            Ok(None) if start.elapsed() > TIMEOUT => {
                let _ = child.kill();
                let _ = child.wait();
                break End::TimedOut;
            }
            Ok(None) => thread::sleep(Duration::from_millis(5)),
            Err(_) => break End::Signal,
        }
    };
    Outcome {
        end,
        stdout: t_out.join().unwrap_or_default(),
        stderr: mask_scratch(&t_err.join().unwrap_or_default()),
    }
}

/// Scratch file and folder names change between runs of one binary, so
/// they are masked before two stderr streams are compared:
/// `sniff-rs-<pid>-<nanos>-<n>[.tmp]`, and any path under a temporary
/// folder (`/var/folders/`, `/tmp/`, `\Temp\`), up to the next space,
/// quote or line end.
fn mask_scratch(s: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while i < s.len() {
        if let Some(n) = scratch_name_len(&s[i..]) {
            out.extend_from_slice(b"TMP");
            i += n;
            continue;
        }
        if [&b"/var/folders/"[..], b"/tmp/", b"\\Temp\\"]
            .iter()
            .any(|p| s[i..].starts_with(p))
        {
            out.extend_from_slice(b"TMP");
            while i < s.len() && !matches!(s[i], b' ' | b'\n' | b'\r' | b'"' | b'\'' | b'\t') {
                i += 1;
            }
            continue;
        }
        out.push(s[i]);
        i += 1;
    }
    out
}

fn scratch_name_len(s: &[u8]) -> Option<usize> {
    let mut i = b"sniff-rs-".len();
    if !s.starts_with(b"sniff-rs-") {
        return None;
    }
    for group in 0..3 {
        let start = i;
        while i < s.len() && s[i].is_ascii_digit() {
            i += 1;
        }
        if i == start {
            return None;
        }
        if group < 2 {
            if s.get(i) != Some(&b'-') {
                return None;
            }
            i += 1;
        }
    }
    if s[i..].starts_with(b".tmp") {
        i += 4;
    }
    Some(i)
}

// ---- the job list ----

struct Job {
    label: String,
    args: Vec<String>,
}

fn sorted_entries(fixtures: &Path) -> Result<Vec<PathBuf>, String> {
    let mut entries: Vec<PathBuf> = fs::read_dir(fixtures)
        .map_err(|e| format!("can't read {}: {e}", fixtures.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .collect();
    entries.sort();
    Ok(entries)
}

fn name_of(p: &Path) -> String {
    p.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

fn is_graph_fixture(name: &str) -> bool {
    name.starts_with("edge_graph") || name == "edge_knowledge_graph"
}

fn mode_jobs(path: &Path, out: &mut Vec<Job>) {
    for mode in MODES {
        let mut args = vec![path.display().to_string(), "-".to_string()];
        args.extend(mode.iter().map(|s| s.to_string()));
        out.push(Job {
            label: format!("{}\t{}", name_of(path), mode[1..].join(" ")),
            args,
        });
    }
}

fn graph_jobs(path: &Path, flag_sets: &[&[&str]], out: &mut Vec<Job>) {
    for flags in flag_sets {
        let mut args = vec![
            "graph".to_string(),
            path.display().to_string(),
            "-".to_string(),
            "--no-cache".to_string(),
        ];
        args.extend(flags.iter().map(|s| s.to_string()));
        out.push(Job {
            label: format!("{}\tgraph {}", name_of(path), flags.join(" ")),
            args,
        });
    }
}

/// Runs `work` on every job on `jobs` threads; results come back in job
/// order.
fn run_parallel<T: Send>(jobs: &[Job], threads: usize, work: impl Fn(&Job) -> T + Sync) -> Vec<T> {
    let next = AtomicUsize::new(0);
    let results: Mutex<Vec<Option<T>>> = Mutex::new((0..jobs.len()).map(|_| None).collect());
    thread::scope(|scope| {
        for _ in 0..threads.max(1) {
            scope.spawn(|| {
                loop {
                    let i = next.fetch_add(1, Ordering::Relaxed);
                    if i >= jobs.len() {
                        break;
                    }
                    let r = work(&jobs[i]);
                    results.lock().unwrap()[i] = Some(r);
                }
            });
        }
    });
    results
        .into_inner()
        .unwrap()
        .into_iter()
        .map(|r| r.expect("every job ran"))
        .collect()
}

/// Splits `--jobs N` out of the arguments.
fn take_jobs(args: &[String]) -> Result<(Vec<String>, usize), String> {
    let mut rest = Vec::new();
    let mut jobs = thread::available_parallelism().map_or(4, |n| n.get());
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--jobs" {
            jobs = it
                .next()
                .and_then(|v| v.parse().ok())
                .filter(|&n: &usize| n > 0)
                .ok_or("--jobs needs a positive number")?;
        } else {
            rest.push(a.clone());
        }
    }
    Ok((rest, jobs))
}

// ---- compare ----

fn compare(args: &[String]) -> Result<bool, String> {
    let (args, threads) = take_jobs(args)?;
    let [old, new, fixtures] = args.as_slice() else {
        return Err("usage: xtask compare OLD NEW FIXTURES [--jobs N]".into());
    };
    let (old, new) = (PathBuf::from(old), PathBuf::from(new));
    let mut jobs = Vec::new();
    for path in sorted_entries(Path::new(fixtures))? {
        if path.is_dir() && is_graph_fixture(&name_of(&path)) {
            graph_jobs(&path, GRAPH_FLAGS, &mut jobs);
        } else {
            mode_jobs(&path, &mut jobs);
        }
    }
    let results = run_parallel(&jobs, threads, |job| {
        let a = run(&old, &job.args);
        let b = run(&new, &job.args);
        (a != b).then(|| describe_difference(&a, &b))
    });
    let diffs: Vec<(&Job, String)> = jobs
        .iter()
        .zip(results)
        .filter_map(|(j, d)| d.map(|d| (j, d)))
        .collect();
    say!("{} runs, {} differ", jobs.len(), diffs.len());
    for (job, d) in &diffs {
        say!("{}\t{d}", job.label);
    }
    Ok(diffs.is_empty())
}

fn describe_difference(a: &Outcome, b: &Outcome) -> String {
    let mut parts = Vec::new();
    if a.end != b.end {
        parts.push(format!("exit {} -> {}", a.end, b.end));
    }
    for (name, x, y) in [
        ("stdout", &a.stdout, &b.stdout),
        ("stderr", &a.stderr, &b.stderr),
    ] {
        if x != y {
            parts.push(format!("{name}: {}", first_line_difference(x, y)));
        }
    }
    parts.join("\t")
}

/// The first line on which two outputs differ, both versions cut to 160
/// characters.
fn first_line_difference(x: &[u8], y: &[u8]) -> String {
    let xs: Vec<&[u8]> = x.split(|&b| b == b'\n').collect();
    let ys: Vec<&[u8]> = y.split(|&b| b == b'\n').collect();
    let n = xs.len().max(ys.len());
    for i in 0..n {
        let (l, r) = (xs.get(i).copied(), ys.get(i).copied());
        if l != r {
            let cut = |s: Option<&[u8]>| -> String {
                let t = String::from_utf8_lossy(s.unwrap_or(b"<none>"));
                t.chars().take(160).collect()
            };
            return format!("line {}: old {:?} new {:?}", i + 1, cut(l), cut(r));
        }
    }
    "differ".to_string()
}

// ---- sweep ----

fn sweep(args: &[String]) -> Result<bool, String> {
    let (args, threads) = take_jobs(args)?;
    let [binary, fixtures] = args.as_slice() else {
        return Err("usage: xtask sweep BINARY FIXTURES [--jobs N]".into());
    };
    let binary = PathBuf::from(binary);
    let mut jobs = Vec::new();
    for path in sorted_entries(Path::new(fixtures))? {
        mode_jobs(&path, &mut jobs);
        if path.is_dir() {
            graph_jobs(&path, &[GRAPH_FLAGS[1]], &mut jobs);
        }
    }
    let results = run_parallel(&jobs, threads, |job| run(&binary, &job.args));
    let mut codes: std::collections::BTreeMap<String, usize> = Default::default();
    let mut problems = Vec::new();
    for (job, r) in jobs.iter().zip(&results) {
        *codes.entry(r.end.to_string()).or_default() += 1;
        let err = String::from_utf8_lossy(&r.stderr);
        let problem = match r.end {
            End::TimedOut => Some("TIMEOUT"),
            End::Signal => Some("CRASH (signal)"),
            End::Code(101) => Some("PANIC"),
            _ if err.contains("panicked") => Some("PANIC"),
            _ => None,
        };
        if let Some(p) = problem {
            let tail: String = err
                .chars()
                .rev()
                .take(400)
                .collect::<Vec<_>>()
                .into_iter()
                .rev()
                .collect();
            problems.push(format!("{p}\t{}\t{}", job.label, tail.replace('\n', " | ")));
        }
    }
    let codes: Vec<String> = codes.iter().map(|(k, v)| format!("{k}: {v}")).collect();
    say!(
        "{} runs; exit codes: {{{}}}; problems: {}",
        jobs.len(),
        codes.join(", "),
        problems.len()
    );
    for p in &problems {
        say!("{p}");
    }
    Ok(problems.is_empty())
}

// ---- features ----

fn feature_names() -> Result<Vec<String>, String> {
    let text = fs::read_to_string("Cargo.toml")
        .map_err(|e| format!("run from the repository root (Cargo.toml: {e})"))?;
    let mut names = Vec::new();
    let mut inside = false;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            inside = t == "[features]";
            continue;
        }
        if !inside {
            continue;
        }
        if let Some((name, _)) = t.split_once('=') {
            let name = name.trim();
            if !name.is_empty()
                && name
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-')
                && name != "default"
                && name != "full"
            {
                names.push(name.to_string());
            }
        }
    }
    Ok(names)
}

/// A compiler diagnostic line in `--message-format short`:
/// `path:line:col: warning: ...` or `... error: ...`.
fn is_diagnostic(line: &str) -> bool {
    for kind in [": warning", ": error"] {
        if let Some(pos) = line.find(kind) {
            let head = &line[..pos];
            let mut parts = head.rsplitn(3, ':');
            let col = parts.next().unwrap_or("");
            let row = parts.next().unwrap_or("");
            let path = parts.next().unwrap_or("");
            if !path.is_empty()
                && !path.contains(' ')
                && !col.is_empty()
                && col.chars().all(|c| c.is_ascii_digit())
                && !row.is_empty()
                && row.chars().all(|c| c.is_ascii_digit())
            {
                return true;
            }
        }
    }
    false
}

fn features(args: &[String]) -> Result<bool, String> {
    let names = if args.is_empty() {
        feature_names()?
    } else {
        args.to_vec()
    };
    let toolchain = env::var("XTASK_TOOLCHAIN").unwrap_or_else(|_| "nightly".to_string());
    let mut bad = 0;
    for f in &names {
        let out = Command::new("cargo")
            .arg(format!("+{toolchain}"))
            .args([
                "check",
                "--all-targets",
                "--no-default-features",
                "--features",
                f,
            ])
            .args(["--message-format", "short"])
            .output()
            .map_err(|e| format!("can't run cargo: {e}"))?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        let lines: Vec<&str> = stderr.lines().filter(|l| is_diagnostic(l)).collect();
        if !out.status.success() || !lines.is_empty() {
            bad += 1;
            let what = if out.status.success() {
                format!("{} warnings", lines.len())
            } else {
                "build failed".to_string()
            };
            say!("FEATURE {f}: {what}");
            for l in lines.iter().take(10) {
                say!("    {l}");
            }
        }
    }
    say!("{} features checked, {bad} with problems", names.len());
    Ok(bad == 0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scratch_names_and_temp_paths_are_masked() {
        let s = b"wrote /var/folders/ab/T/sniff-rs-1-2-3.tmp ok sniff-rs-12-345-6.tmp sniff-rs-x";
        assert_eq!(mask_scratch(s), b"wrote TMP ok TMP sniff-rs-x".to_vec());
        assert_eq!(mask_scratch(b"sniff-rs-1-2-3"), b"TMP".to_vec());
        assert_eq!(mask_scratch(b"sniff-rs-1-2"), b"sniff-rs-1-2".to_vec());
    }

    #[test]
    fn diagnostics_are_recognized() {
        assert!(is_diagnostic("src/lib.rs:12:5: warning: unused variable"));
        assert!(!is_diagnostic("src/a b.rs:1:1: error: x"));
        assert!(is_diagnostic("C:\\x\\src\\lib.rs:3:9: warning: y"));
        assert!(!is_diagnostic(
            "warning: `sniff-rs` (lib) generated 1 warning"
        ));
        assert!(!is_diagnostic("    Checking sniff-rs v0.1.0"));
    }

    #[test]
    fn first_line_difference_names_the_line() {
        let d = first_line_difference(b"a\nb\nc", b"a\nB\nc");
        assert!(d.starts_with("line 2:"), "{d}");
    }
}
