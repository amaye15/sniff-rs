//! Helpers for the fixture checks: run the `sniff-rs` binary and compare
//! what it reports for a folder of generated files with what it reports for
//! the committed folder.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::process::Command;

/// Reads `--bin PATH` from the arguments (default `target/release/sniff-rs`)
/// and returns it with the arguments that are left.
pub fn take_bin(args: &[String]) -> (String, Vec<String>) {
    let mut bin = "target/release/sniff-rs".to_string();
    let mut rest = Vec::new();
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--bin" {
            if let Some(v) = it.next() {
                bin = v.clone();
            }
        } else {
            rest.push(a.clone());
        }
    }
    (bin, rest)
}

/// Runs the binary and returns its standard output.
pub fn run(bin: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(bin)
        .args(args)
        .output()
        .map_err(|e| format!("{bin}: {e}"))?;
    if !out.status.success() {
        return Err(format!(
            "{bin} {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

/// The links of `sniff-rs graph DIR` with one of `relations`, as one text
/// line each: `relation source target`, and the evidence when asked.
pub fn graph_links(
    bin: &str,
    dir: &Path,
    flags: &[&str],
    relations: &[&str],
    with_evidence: bool,
) -> Result<BTreeSet<String>, String> {
    let dir_text = dir.to_string_lossy().to_string();
    let mut args = vec!["graph", dir_text.as_str(), "-", "--no-cache"];
    args.extend_from_slice(flags);
    let text = run(bin, &args)?;
    let doc: serde_json::Value = serde_json::from_str(&text).map_err(|e| e.to_string())?;
    let mut out = BTreeSet::new();
    for l in doc["links"].as_array().ok_or("a graph without links")? {
        let relation = l["relation"].as_str().unwrap_or("");
        if !relations.contains(&relation) {
            continue;
        }
        let mut line = format!(
            "{relation} {} {}",
            l["source"].as_str().unwrap_or(""),
            l["target"].as_str().unwrap_or("")
        );
        if with_evidence {
            line.push_str(&format!(" {}", l["evidence"]));
        }
        out.insert(line);
    }
    Ok(out)
}

/// A scratch folder that is removed when it goes out of scope.
pub struct Scratch(pub PathBuf);

impl Scratch {
    pub fn new(name: &str) -> Result<Scratch, String> {
        let dir = std::env::temp_dir().join(format!("oracles-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(Scratch(dir))
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Prints the difference between two sets of lines, and says whether they
/// are equal.
pub fn report_sets(
    label: &str,
    committed: &BTreeSet<String>,
    generated: &BTreeSet<String>,
) -> bool {
    if committed == generated {
        println!("{label}: the same {} lines", committed.len());
        return true;
    }
    println!("{label}: DIFFERENT");
    for l in committed.difference(generated) {
        println!("  only in the committed folder: {l}");
    }
    for l in generated.difference(committed) {
        println!("  only in the generated folder: {l}");
    }
    false
}
