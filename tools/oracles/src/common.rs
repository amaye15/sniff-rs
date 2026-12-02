//! Helpers that the graph checks (`*_check.rs`) share: argument parsing, a
//! run of `sniff-rs graph`, and small readers for its JSON.

use std::collections::BTreeMap;
use std::path::Path;

use serde_json::Value;

/// The command line of a check: `--bin PATH`, other `--name VALUE` pairs, and
/// the arguments that are left.
pub struct Opts {
    pub bin: String,
    /// `--break`: change one expectation on purpose, to show that the check
    /// can fail. Every check has this flag.
    pub broken: bool,
    named: BTreeMap<String, String>,
    pub rest: Vec<String>,
}

/// Reads `args`. `value_flags` lists the flags (without the dashes) that take
/// a value. `--bin` is always one of them, and `--break` is a flag with no
/// value.
pub fn parse_opts(args: &[String], value_flags: &[&str]) -> Result<Opts, String> {
    let mut opts = Opts {
        bin: "target/release/sniff-rs".to_string(),
        broken: false,
        named: BTreeMap::new(),
        rest: Vec::new(),
    };
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if a == "--break" {
            opts.broken = true;
            continue;
        }
        if let Some(name) = a.strip_prefix("--") {
            if name != "bin" && !value_flags.contains(&name) {
                return Err(format!("unknown flag {a}"));
            }
            let value = it.next().ok_or(format!("{a} needs a value"))?;
            if name == "bin" {
                opts.bin = value.clone();
            } else {
                opts.named.insert(name.to_string(), value.clone());
            }
        } else {
            opts.rest.push(a.clone());
        }
    }
    Ok(opts)
}

impl Opts {
    pub fn get(&self, name: &str) -> Option<&str> {
        self.named.get(name).map(String::as_str)
    }

    pub fn num(&self, name: &str, default: usize) -> Result<usize, String> {
        match self.get(name) {
            None => Ok(default),
            Some(v) => v
                .parse()
                .map_err(|_| format!("--{name}: {v:?} is no number")),
        }
    }
}

/// `sniff-rs graph FOLDER - --no-cache FLAGS`, parsed.
pub fn graph_json(bin: &str, folder: &Path, flags: &[&str]) -> Result<Value, String> {
    let folder = folder.to_string_lossy();
    let mut args = vec!["graph", folder.as_ref(), "-", "--no-cache"];
    args.extend_from_slice(flags);
    let text = crate::sniff::run(bin, &args)?;
    serde_json::from_str(&text).map_err(|e| format!("graph output: {e}"))
}

/// `sniff-rs graph FOLDER OUT --no-cache FLAGS`, then `OUT/graph.json`.
pub fn graph_to_dir(bin: &str, folder: &Path, out: &Path, flags: &[&str]) -> Result<Value, String> {
    let folder = folder.to_string_lossy();
    let out_text = out.to_string_lossy();
    let mut args = vec!["graph", folder.as_ref(), out_text.as_ref(), "--no-cache"];
    args.extend_from_slice(flags);
    crate::sniff::run(bin, &args)?;
    read_json(&out.join("graph.json"))
}

pub fn read_json(path: &Path) -> Result<Value, String> {
    let text = std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// The items of a JSON array under `key` (empty when it is missing).
pub fn items<'a>(v: &'a Value, key: &str) -> &'a [Value] {
    v[key].as_array().map(Vec::as_slice).unwrap_or(&[])
}

/// A string field, or the empty string.
pub fn text<'a>(v: &'a Value, key: &str) -> &'a str {
    v[key].as_str().unwrap_or("")
}

pub fn write(path: &Path, bytes: impl AsRef<[u8]>) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    std::fs::write(path, bytes).map_err(|e| format!("{}: {e}", path.display()))
}

/// Sets the modified time of a file to `secs` seconds after the epoch.
pub fn set_mtime(path: &Path, secs: u64) -> Result<(), String> {
    let when = std::time::UNIX_EPOCH + std::time::Duration::from_secs(secs);
    let file = std::fs::File::options()
        .write(true)
        .open(path)
        .map_err(|e| format!("{}: {e}", path.display()))?;
    file.set_modified(when)
        .map_err(|e| format!("{}: {e}", path.display()))
}

/// The first sample value of each column of a one-table file: `sniff-rs FILE
/// - --output-format json --samples 1`.
pub fn first_samples(bin: &str, path: &Path) -> Result<BTreeMap<String, Option<String>>, String> {
    let p = path.to_string_lossy();
    let out = crate::sniff::run(
        bin,
        &[p.as_ref(), "-", "--output-format", "json", "--samples", "1"],
    )?;
    let doc: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    let tables = doc["tables"].as_object().ok_or("no tables")?;
    if tables.len() != 1 {
        return Err(format!(
            "{}: {} tables, expected 1",
            path.display(),
            tables.len()
        ));
    }
    let cols = tables
        .values()
        .next()
        .and_then(|v| v.as_array())
        .ok_or("the table is no list")?;
    Ok(cols
        .iter()
        .map(|c| {
            let first = items(c, "sample_values").first().map(|v| match v {
                Value::String(s) => s.clone(),
                other => other.to_string(),
            });
            (text(c, "name").to_string(), first)
        })
        .collect())
}

/// What a check returns at the end: success, or an error that names how many
/// parts differ.
pub fn verdict(bad: usize, what: &str) -> Result<(), String> {
    if bad == 0 {
        Ok(())
    } else {
        Err(format!("{bad} {what}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(a: &[&str]) -> Vec<String> {
        a.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn options_have_a_bin_a_break_flag_and_named_values() {
        let o = parse_opts(
            &args(&["--seeds", "7", "--bin", "x/sniff", "--break", "FILE"]),
            &["seeds"],
        )
        .unwrap();
        assert_eq!(o.bin, "x/sniff");
        assert!(o.broken);
        assert_eq!(o.num("seeds", 20).unwrap(), 7);
        assert_eq!(o.num("folders", 60).unwrap(), 60);
        assert_eq!(o.rest, ["FILE"]);
        let d = parse_opts(&[], &[]).unwrap();
        assert_eq!(d.bin, "target/release/sniff-rs");
        assert!(!d.broken);
    }

    #[test]
    fn an_unknown_flag_or_a_missing_value_is_an_error() {
        assert!(parse_opts(&args(&["--nope", "1"]), &["seeds"]).is_err());
        assert!(parse_opts(&args(&["--seeds"]), &["seeds"]).is_err());
        let o = parse_opts(&args(&["--seeds", "x"]), &["seeds"]).unwrap();
        assert!(o.num("seeds", 1).is_err());
    }

    #[test]
    fn the_modified_time_of_a_file_can_be_set() {
        let scratch = crate::sniff::Scratch::new("common-test").unwrap();
        let p = scratch.0.join("a.txt");
        write(&p, "x").unwrap();
        set_mtime(&p, 1_650_000_000).unwrap();
        let t = std::fs::metadata(&p).unwrap().modified().unwrap();
        let secs = t.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        assert_eq!(secs, 1_650_000_000);
    }
}
