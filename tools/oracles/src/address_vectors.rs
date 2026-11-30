//! `address-vectors`: `tests/fixtures/address_vectors.jsonl`.
//!
//! Address-list header values and the addresses that `mail-parser` reads
//! from them, one JSON line each, for the `people_facts` test. The old
//! script took the addresses from Python's `email.utils.getaddresses`. It
//! drew its values from Python's `random` module. This port draws the same
//! values (see `pyrandom`).
//!
//!   oracles address-vectors generate OUT.jsonl
//!   oracles address-vectors compare tests/fixtures/address_vectors.jsonl
//!
//! Each line: `{"raw": ..., "addrs": [[name, address], ...]}`. The address
//! is lower-case. The name is null when it is empty or the address itself.
//! A non-empty value that the oracle reads as no address at all is dropped,
//! as the old script dropped values that Python rejected.

use std::collections::BTreeSet;

use crate::pyjson::J;
use crate::pyrandom::PyRandom;

const FIRST: [&str; 12] = [
    "Jane",
    "Jürgen",
    "María",
    "Wei",
    "Aoife",
    "Dmitri",
    "Priya",
    "Tom",
    "Élodie",
    "Søren",
    "Anne-Marie",
    "O'Neil",
];
const LAST: [&str; 11] = [
    "Smith",
    "Müller",
    "García",
    "Zhang",
    "Ní Bhriain",
    "Petrov",
    "Patel",
    "Brown",
    "Dubois",
    "Jensen",
    "van der Berg",
];
const DOMAINS: [&str; 5] = [
    "example.org",
    "acme-corp.com",
    "mail.example.co.uk",
    "uni.edu.au",
    "Example.COM",
];
const LOCALS: [&str; 7] = [
    "jane",
    "j.smith",
    "info",
    "tom+tag",
    "a_b",
    "Wei.Zhang",
    "x",
];

fn addr(r: &mut PyRandom) -> String {
    let local = format!("{}{}", r.choice(&LOCALS), r.randbelow(100));
    format!("{local}@{}", r.choice(&DOMAINS))
}

fn name(r: &mut PyRandom) -> String {
    format!("{} {}", r.choice(&FIRST), r.choice(&LAST))
}

fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

fn one(r: &mut PyRandom) -> String {
    let a = addr(r);
    let n = name(r);
    let words: Vec<&str> = n.split_whitespace().collect();
    match r.randbelow(10) {
        0 => a,
        1 => format!("{n} <{a}>"),
        2 => {
            let swapped = format!("{}, {}", words[words.len() - 1], words[0]);
            format!("{} <{a}>", quote(&swapped))
        }
        3 => format!("<{a}>"),
        4 => format!("{a} ({n})"),
        5 => format!("{} <{a}>", quote(&n)),
        6 => {
            let boss = format!("{n} \"the boss\"");
            format!("{} <{a}>", quote(&boss))
        }
        7 => format!("{n}  <{a}>"),
        8 => {
            if r.random() < 0.3 {
                format!("{n} <{a}>").to_uppercase()
            } else {
                format!("{n} <{a}>")
            }
        }
        _ => format!("{} <{a}>", words[0]),
    }
}

fn value(r: &mut PyRandom) -> String {
    let k = r.randbelow(10);
    let count = r.randint(1, 4);
    let items: Vec<String> = (0..count).map(|_| one(r)).collect();
    if k == 0 {
        return "undisclosed-recipients:;".to_string();
    }
    if k == 1 {
        return format!("Team {}: {};", r.randbelow(9), items.join(", "));
    }
    let sep = *r.choice(&[", ", ",", " , ", ",\n\t"]);
    items.join(sep)
}

/// The oracle: `(name, address)` pairs for a header value, with the address
/// in lower case and no name when it is empty or equals the address.
fn oracle(raw: &str) -> Vec<(Option<String>, String)> {
    let bytes = format!(" {raw}\r\n");
    let parsed = mail_parser::HeaderForm::Addresses.parse(bytes.as_bytes());
    let Some(list) = parsed.value().as_address() else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for mailbox in list.mailboxes() {
        let Some(address) = mailbox.address().filter(|a| !a.is_empty()) else {
            continue;
        };
        let name = mailbox
            .name()
            .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case(address))
            .map(str::to_string);
        out.push((name, address.to_lowercase()));
    }
    out
}

fn to_line(raw: &str, addrs: &[(Option<String>, String)]) -> String {
    J::Obj(vec![
        ("raw".to_string(), J::s(raw)),
        (
            "addrs".to_string(),
            J::Arr(
                addrs
                    .iter()
                    .map(|(n, a)| J::Arr(vec![J::opt(n.as_deref()), J::s(a)]))
                    .collect(),
            ),
        ),
    ])
    .dumps(true)
}

/// The old script's default seed was 3. The committed file was drawn with
/// seed 17 (found by trying seeds until the first value matched; the 1,500
/// values then match one by one).
pub const SEED: u32 = 17;
pub const COUNT: usize = 1500;

/// Whether the old script dropped a value: it is not empty, it holds no
/// address, and it is not an undisclosed-recipients group.
fn dropped(raw: &str, addrs: &[(Option<String>, String)]) -> bool {
    !raw.trim().is_empty() && addrs.is_empty() && !raw.contains("undisclosed")
}

/// The lines of the committed file.
pub fn lines() -> Result<Vec<String>, String> {
    let mut r = PyRandom::new(SEED);
    let mut seen = BTreeSet::new();
    let mut lines = Vec::new();
    while seen.len() < COUNT {
        let raw = value(&mut r);
        if seen.contains(&raw) {
            continue;
        }
        let addrs = oracle(&raw);
        if dropped(&raw, &addrs) {
            continue;
        }
        lines.push(to_line(&raw, &addrs));
        seen.insert(raw);
    }
    Ok(lines)
}

pub fn run(args: &[String]) -> Result<(), String> {
    match args {
        [mode, path] if mode == "generate" => crate::write_lines(path, &lines()?),
        [mode, path] if mode == "compare" => compare(path),
        _ => Err("usage: oracles address-vectors generate OUT.jsonl | compare FILE.jsonl".into()),
    }
}

/// Draws the old script's values and walks the committed file beside them.
/// A drawn value that the file holds is compared with the file's addresses.
/// A drawn value that the file lacks is one that Python dropped.
fn compare(path: &str) -> Result<(), String> {
    let committed = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let lines: Vec<&str> = committed.lines().collect();
    let mut r = PyRandom::new(SEED);
    let mut seen = BTreeSet::new();
    let mut j = 0;
    let (mut agree, mut differ, mut same_line) = (0, 0, 0);
    let (mut python_dropped, mut oracle_keeps_dropped) = (0, 0);
    let mut shown = 0;
    let mut draws = 0;
    while j < lines.len() {
        draws += 1;
        if draws > 20 * lines.len() {
            return Err("the generator does not draw the committed values".into());
        }
        let raw = value(&mut r);
        if seen.contains(&raw) {
            continue;
        }
        let addrs = oracle(&raw);
        let v: serde_json::Value = serde_json::from_str(lines[j]).map_err(|e| e.to_string())?;
        if v["raw"].as_str() != Some(raw.as_str()) {
            // The file does not hold this value: Python dropped it.
            python_dropped += 1;
            if !dropped(&raw, &addrs) {
                oracle_keeps_dropped += 1;
                if shown < 20 {
                    shown += 1;
                    eprintln!("PYTHON DROPPED, ORACLE KEEPS {raw:?}\n  oracle {addrs:?}");
                }
            }
            continue;
        }
        seen.insert(raw.clone());
        let line = to_line(&raw, &addrs);
        if line == lines[j] {
            same_line += 1;
        }
        let want: Vec<(Option<String>, String)> = v["addrs"]
            .as_array()
            .ok_or("no addrs")?
            .iter()
            .map(|a| {
                (
                    a[0].as_str().map(str::to_string),
                    a[1].as_str().unwrap_or("").to_string(),
                )
            })
            .collect();
        if want == addrs {
            agree += 1;
        } else {
            differ += 1;
            if shown < 20 {
                shown += 1;
                eprintln!("DISAGREE {raw:?}\n  committed {want:?}\n  mail-parser {addrs:?}");
            }
        }
        j += 1;
    }
    println!(
        "{} lines: verdicts agree on {agree}, differ on {differ}; {same_line} lines are \
         byte-identical; Python dropped {python_dropped} drawn values and the oracle would keep \
         {oracle_keeps_dropped} of them",
        lines.len()
    );
    if differ + oracle_keeps_dropped > 0 {
        return Err("the file and the oracle differ".into());
    }
    Ok(())
}
