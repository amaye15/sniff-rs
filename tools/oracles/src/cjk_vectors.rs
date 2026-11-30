//! `cjk-vectors`: `tests/fixtures/cjk_bigram_vectors.jsonl`.
//!
//! Texts and the terms that sniff-rs must find in them.
//!
//!   oracles cjk-vectors generate OUT.jsonl
//!   oracles cjk-vectors compare tests/fixtures/cjk_bigram_vectors.jsonl
//!
//! A run of characters in a script written without spaces (Han, kana,
//! Hangul, Thai, Lao, Myanmar, Khmer) is cut into overlapping pairs.
//! Punctuation, spaces, digits and other scripts end a run. The script of
//! each character comes from its Unicode *name* (`unicode_names2`), and
//! "is a letter" from its general category (`unicode-general-category`), not
//! from the ranges that the sniff-rs code uses, so a wrong range shows up as
//! a difference. Latin text in the vectors is one or two letters, which is
//! never a term, so only the pairs are expected.
//!
//! The old script took the names from Python's `unicodedata`. Its random
//! draws came from Python's `random` module (see `pyrandom`).

use std::collections::BTreeMap;

use unicode_general_category::{GeneralCategory, get_general_category};

use crate::pyjson::J;
use crate::pyrandom::PyRandom;

const PREFIXES: [&str; 9] = [
    "CJK UNIFIED",
    "CJK COMPATIBILITY IDEOGRAPH",
    "HIRAGANA",
    "KATAKANA",
    "HANGUL",
    "THAI",
    "LAO ",
    "MYANMAR",
    "KHMER",
];

/// A letter in the sense of Python's `str.isalpha`: category L*.
fn is_letter(c: char) -> bool {
    use GeneralCategory::*;
    matches!(
        get_general_category(c),
        UppercaseLetter | LowercaseLetter | TitlecaseLetter | ModifierLetter | OtherLetter
    )
}

fn spaceless(c: char) -> bool {
    let Some(name) = unicode_names2::name(c) else {
        return false;
    };
    if !is_letter(c) {
        // Marks and punctuation of those scripts: the sniff-rs side tests
        // `is_alphabetic()` first, and so does this.
        return false;
    }
    let name = name.to_string();
    name.starts_with("HALFWIDTH KATAKANA") || PREFIXES.iter().any(|p| name.starts_with(p))
}

/// A whitespace-separated chunk that is an identifier, not prose, is never
/// read for terms.
fn identifier_chunk(chunk: &str) -> bool {
    let low = chunk.to_lowercase();
    chunk.contains('@')
        || chunk.contains("://")
        || low.starts_with("www.")
        || low.starts_with("doi:")
        || (chunk.chars().any(|c| c.is_ascii_digit())
            && chunk.chars().any(|c| c.is_ascii_alphabetic()))
}

fn expected(text: &str) -> BTreeMap<String, i64> {
    let mut out = BTreeMap::new();
    for chunk in text.split_whitespace() {
        if identifier_chunk(chunk) {
            continue;
        }
        let mut prev: Option<char> = None;
        for c in chunk.chars() {
            if spaceless(c) {
                if let Some(p) = prev {
                    *out.entry(format!("{p}{c}")).or_insert(0) += 1;
                }
                prev = Some(c);
            } else {
                prev = None;
            }
        }
    }
    out
}

fn range(lo: u32, hi: u32) -> Vec<char> {
    (lo..hi).filter_map(char::from_u32).collect()
}

/// The pools, in key order (`sorted(POOLS)`).
fn pools() -> Vec<(&'static str, Vec<char>)> {
    let mut han = range(0x4E00, 0x4E00 + 400);
    han.extend(range(0x3400, 0x3440));
    let mut far = range(0x2A6D0, 0x2A6DE);
    for r in [
        (0x2B740, 0x2B74A),
        (0x30000, 0x30010),
        (0xD7A0, 0xD7A4),
        (0xD7B0, 0xD7B8),
        (0xFAD0, 0xFAD9),
        (0x4DA0, 0x4DB5),
    ] {
        far.extend(range(r.0, r.1));
    }
    let mut v = vec![
        ("compat", range(0xF900, 0xF930)),
        ("ext_b", range(0x20000, 0x20040)),
        ("far", far),
        ("halfwidth", range(0xFF66, 0xFF9E)),
        ("han", han),
        ("hangul", range(0xAC00, 0xAC00 + 300)),
        ("hira", range(0x3041, 0x3094)),
        ("kata", range(0x30A1, 0x30FB)),
        ("khmer", range(0x1780, 0x17A3)),
        (
            "lao",
            range(0x0E81, 0x0EA0)
                .into_iter()
                .filter(|&c| is_letter(c))
                .collect(),
        ),
        ("myanmar", range(0x1000, 0x1021)),
        ("thai", range(0x0E01, 0x0E2F)),
    ];
    v.sort_by(|a, b| a.0.cmp(b.0));
    v
}

const SEPARATORS: [&str; 16] = [
    "，", "。", " ", "、", "\n", "1", "2024", "!", "-", "·", "AI", "ab", "（", "）", "\t", "ー",
];

pub const SEED: u32 = 20_261_010;
pub const COUNT: usize = 600;

pub fn generate(count: usize) -> Vec<(String, BTreeMap<String, i64>)> {
    let pools = pools();
    let mut rng = PyRandom::new(SEED);
    let mut out = Vec::new();
    for _ in 0..count {
        let mut parts: Vec<String> = Vec::new();
        let n = rng.randint(1, 8);
        for _ in 0..n {
            let mut pool: Vec<char> = pools[rng.randbelow(pools.len())].1.clone();
            if rng.random() < 0.2 {
                pool.extend(pools[rng.randbelow(pools.len())].1.iter());
            }
            let len = rng.randint(1, 9);
            parts.push((0..len).map(|_| *rng.choice(&pool)).collect());
            if rng.random() < 0.8 {
                parts.push((*rng.choice(&SEPARATORS)).to_string());
            }
        }
        let text: String = parts.concat();
        let terms = expected(&text);
        out.push((text, terms));
    }
    out
}

fn to_line(text: &str, terms: &BTreeMap<String, i64>) -> String {
    J::sorted_obj(vec![
        (
            "terms".to_string(),
            J::sorted_obj(terms.iter().map(|(k, v)| (k.clone(), J::Int(*v))).collect()),
        ),
        ("text".to_string(), J::s(text)),
    ])
    .dumps(false)
}

/// The lines of the committed file.
pub fn lines() -> Result<Vec<String>, String> {
    Ok(generate(COUNT)
        .iter()
        .map(|(t, terms)| to_line(t, terms))
        .collect())
}

pub fn run(args: &[String]) -> Result<(), String> {
    match args {
        [mode, path] if mode == "generate" => crate::write_lines(path, &lines()?),
        [mode, path] if mode == "compare" => compare(path),
        _ => Err("usage: oracles cjk-vectors generate OUT.jsonl | compare FILE.jsonl".into()),
    }
}

fn compare(path: &str) -> Result<(), String> {
    let committed = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let lines: Vec<&str> = committed.lines().collect();
    let cases = generate(lines.len());
    let (mut same_text, mut other_text, mut agree, mut differ, mut same_line) = (0, 0, 0, 0, 0);
    let mut shown = 0;
    for ((text, terms), line) in cases.iter().zip(&lines) {
        let v: serde_json::Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
        if v["text"].as_str() != Some(text.as_str()) {
            other_text += 1;
            continue;
        }
        same_text += 1;
        let want: BTreeMap<String, i64> = v["terms"]
            .as_object()
            .ok_or("no terms")?
            .iter()
            .map(|(k, n)| (k.clone(), n.as_i64().unwrap_or(0)))
            .collect();
        if &want == terms {
            agree += 1;
            if to_line(text, terms) == *line {
                same_line += 1;
            }
        } else {
            differ += 1;
            if shown < 10 {
                shown += 1;
                let missing: Vec<_> = want.keys().filter(|k| !terms.contains_key(*k)).collect();
                let extra: Vec<_> = terms.keys().filter(|k| !want.contains_key(*k)).collect();
                eprintln!(
                    "DISAGREE {text:?}\n  only in the file {missing:?}\n  only here {extra:?}"
                );
            }
        }
    }
    println!(
        "{} lines: {same_text} with the same text, {other_text} with other text; terms agree on \
         {agree}, differ on {differ}; {same_line} lines are byte-identical",
        lines.len()
    );
    if other_text + differ > 0 {
        return Err("the file and the generator differ".into());
    }
    Ok(())
}
