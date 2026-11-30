//! `regex-vectors`: `tests/fixtures/regex_vectors.jsonl`.
//!
//! Random patterns in the subset that `regex_lite` reads, random texts (some
//! built to match), and the matches that the `regex` crate finds (ASCII mode,
//! leftmost-first). The unit test `regex_lite_tests::matches_python_re`
//! requires every line to agree. The old script drew its inputs from Python's
//! `random` module and took the matches from Python's `re`. This port draws
//! the same inputs (see `pyrandom`) and asks the `regex` crate.
//!
//!   oracles regex-vectors generate OUT.jsonl
//!   oracles regex-vectors compare tests/fixtures/regex_vectors.jsonl
//!
//! Each line is `[pattern, text, [[start, end], ...]]`. The pattern is in
//! the spelling that `regex_lite` reads. The oracle reads a second spelling
//! of the same pattern (`\z` for `$`, `\ ` for a space), made with the same
//! tree, so the two cannot drift apart.

use std::rc::Rc;

use crate::pyjson::J;
use crate::pyrandom::PyRandom;

const ALPHA: &str = "abcABC012_ -.@/:";
const META: &str = r"\.^$|?*+()[]{}";

fn lit(c: char) -> String {
    if META.contains(c) || c == '-' {
        format!("\\{c}")
    } else {
        c.to_string()
    }
}

/// Python 3.7+ `re.escape` for one character.
fn re_escape(c: char) -> String {
    if "()[]{}?*+-|^$\\.&~# \t\n\r\x0b\x0c".contains(c) {
        format!("\\{c}")
    } else {
        c.to_string()
    }
}

type Sampler = Rc<dyn Fn(&mut PyRandom) -> String>;

/// A node with its spelling for `regex_lite` (`rust`), its spelling for the
/// oracle (`oracle`), a nullable flag, and a sampler of matching text.
#[derive(Clone)]
struct N {
    rust: String,
    oracle: String,
    nullable: bool,
    sample: Sampler,
    zero: bool,
}

fn node(rust: String, oracle: String, nullable: bool, sample: Sampler, zero: bool) -> N {
    N {
        rust,
        oracle,
        nullable,
        sample,
        zero,
    }
}

fn atom(rng: &mut PyRandom, depth: usize) -> N {
    let r = rng.random();
    if r < 0.35 {
        let c = rng.choice_char(ALPHA);
        let oracle = if c != '_' {
            re_escape(c)
        } else {
            "_".to_string()
        };
        return node(
            lit(c),
            oracle,
            false,
            Rc::new(move |_| c.to_string()),
            false,
        );
    }
    if r < 0.50 {
        let kind = *rng.choice(&[r"\d", r"\w", r"\s", r"\D", r"\W", r"\S"]);
        let pool: &'static str = match kind {
            r"\d" => "0123456789",
            r"\w" => "abcABC012_",
            r"\s" => " \t\n",
            r"\D" => "abc -.",
            r"\W" => " -.@/:",
            _ => "abc012_-",
        };
        return node(
            kind.to_string(),
            kind.to_string(),
            false,
            Rc::new(move |rng| rng.choice_char(pool).to_string()),
            false,
        );
    }
    if r < 0.65 {
        let neg = rng.random() < 0.3;
        let mut parts: Vec<String> = Vec::new();
        let mut samples: Vec<Option<(char, char)>> = Vec::new();
        let count = rng.randint(1, 3);
        for _ in 0..count {
            let t = rng.random();
            if t < 0.4 {
                let mut two = rng.sample(&"abcABC012".chars().collect::<Vec<_>>(), 2);
                two.sort();
                parts.push(format!("{}-{}", two[0], two[1]));
                samples.push(Some((two[0], two[1])));
            } else if t < 0.6 {
                parts.push((*rng.choice(&[r"\d", r"\w", r"\s"])).to_string());
                samples.push(None);
            } else {
                let c = rng.choice_char("abc012_.-@");
                parts.push(lit(c));
                samples.push(Some((c, c)));
            }
        }
        let body = parts.concat();
        if neg {
            let spelled = format!("[^{body}]");
            return node(
                spelled.clone(),
                spelled,
                false,
                Rc::new(|rng| rng.choice_char("xyz!#~").to_string()),
                false,
            );
        }
        let spelled = format!("[{body}]");
        return node(
            spelled.clone(),
            spelled,
            false,
            Rc::new(move |rng| match *rng.choice(&samples) {
                None => rng.choice_char("a0 _").to_string(),
                Some((a, b)) => {
                    let n = rng.randint(a as usize, b as usize);
                    char::from_u32(n as u32).unwrap().to_string()
                }
            }),
            false,
        );
    }
    if r < 0.72 {
        return node(
            ".".into(),
            ".".into(),
            false,
            Rc::new(|rng| rng.choice_char("abc-@").to_string()),
            false,
        );
    }
    if r < 0.82 && depth < 3 {
        let count = rng.randint(1, 3);
        let branches: Vec<N> = (0..count).map(|_| seq(rng, depth + 1)).collect();
        let group = *rng.choice(&["(", "(?:"]);
        let rust = format!(
            "{group}{})",
            branches
                .iter()
                .map(|b| b.rust.as_str())
                .collect::<Vec<_>>()
                .join("|")
        );
        let oracle = format!(
            "(?:{})",
            branches
                .iter()
                .map(|b| b.oracle.as_str())
                .collect::<Vec<_>>()
                .join("|")
        );
        let nullable = branches.iter().any(|b| b.nullable);
        return node(
            rust,
            oracle,
            nullable,
            Rc::new(move |rng| {
                let i = rng.randbelow(branches.len());
                let sample = branches[i].sample.clone();
                sample(rng)
            }),
            false,
        );
    }
    if r < 0.90 {
        let a = *rng.choice(&[r"\b", r"\B"]);
        return node(
            a.to_string(),
            a.to_string(),
            true,
            Rc::new(|_| String::new()),
            true,
        );
    }
    if rng.random() < 0.5 {
        node(
            "^".into(),
            "^".into(),
            true,
            Rc::new(|_| String::new()),
            true,
        )
    } else {
        // Python wrote `\Z` here; the `regex` crate spells it `\z`.
        node(
            "$".into(),
            r"\z".into(),
            true,
            Rc::new(|_| String::new()),
            true,
        )
    }
}

fn quantified(rng: &mut PyRandom, a: N) -> N {
    if a.zero || a.nullable || rng.random() < 0.45 {
        return a;
    }
    let q = *rng.choice(&["*", "+", "?", "{2}", "{1,3}", "{2,}", "{0,2}"]);
    let lazy = rng.random() < 0.3;
    let (mn, mx) = match q {
        "*" => (0, 4),
        "+" => (1, 4),
        "?" => (0, 1),
        "{2}" => (2, 2),
        "{1,3}" => (1, 3),
        "{2,}" => (2, 4),
        _ => (0, 2),
    };
    let suffix = if lazy { "?" } else { "" };
    let inner = a.sample.clone();
    node(
        format!("{}{q}{suffix}", a.rust),
        format!("{}{q}{suffix}", a.oracle),
        mn == 0,
        Rc::new(move |rng| {
            let n = rng.randint(mn, mx);
            let mut out = String::new();
            for _ in 0..n {
                out.push_str(&inner(rng));
            }
            out
        }),
        false,
    )
}

fn seq(rng: &mut PyRandom, depth: usize) -> N {
    let count = rng.randint(1, 4);
    let mut items = Vec::new();
    for _ in 0..count {
        let a = atom(rng, depth);
        items.push(quantified(rng, a));
    }
    let nullable = items.iter().all(|i| i.nullable);
    let rust = items.iter().map(|i| i.rust.as_str()).collect::<String>();
    let oracle = items.iter().map(|i| i.oracle.as_str()).collect::<String>();
    node(
        rust,
        oracle,
        nullable,
        Rc::new(move |rng| {
            let mut out = String::new();
            for i in &items {
                let sample = i.sample.clone();
                out.push_str(&sample(rng));
            }
            out
        }),
        false,
    )
}

fn random_text(rng: &mut PyRandom, n: usize) -> String {
    let mut alpha: Vec<char> = ALPHA.chars().collect();
    alpha.push('\n');
    (0..n).map(|_| *rng.choice(&alpha)).collect()
}

fn text_for(rng: &mut PyRandom, node: &N) -> String {
    let mut text = String::new();
    let pieces = rng.randint(1, 4);
    for _ in 0..pieces {
        if rng.random() < 0.6 {
            text.push_str(&(node.sample)(rng));
        } else {
            let n = rng.randint(0, 8);
            text.push_str(&random_text(rng, n));
        }
        let n = rng.randint(0, 4);
        text.push_str(&random_text(rng, n));
    }
    text
}

/// One vector: the pattern in the `regex_lite` spelling, the text, and the
/// spans of the non-empty matches.
pub struct Case {
    pub pattern: String,
    pub text: String,
    pub spans: Vec<(usize, usize)>,
}

impl Case {
    fn to_line(&self) -> String {
        J::Arr(vec![
            J::s(&self.pattern),
            J::s(&self.text),
            J::Arr(
                self.spans
                    .iter()
                    .map(|&(a, b)| J::Arr(vec![J::Int(a as i64), J::Int(b as i64)]))
                    .collect(),
            ),
        ])
        .dumps(false)
    }
}

/// The matches of the `regex` crate in ASCII mode. The texts are ASCII, so
/// byte offsets are character offsets.
fn oracle_spans(
    oracle_pattern: &str,
    fold: bool,
    text: &str,
) -> Result<Vec<(usize, usize)>, String> {
    let flags = if fold { "(?i-u)" } else { "(?-u)" };
    let re =
        regex::bytes::Regex::new(&format!("{flags}{oracle_pattern}")).map_err(|e| e.to_string())?;
    Ok(re
        .find_iter(text.as_bytes())
        .filter(|m| m.end() > m.start())
        .map(|m| (m.start(), m.end()))
        .collect())
}

/// The old script's seed and size.
pub const SEED: u32 = 20_261_010;
pub const COUNT: usize = 3000;

pub fn generate(seed: u32, count: usize) -> Result<Vec<Case>, String> {
    let mut rng = PyRandom::new(seed);
    let mut out = Vec::new();
    while out.len() < count {
        let node = seq(&mut rng, 0);
        if node.nullable {
            continue;
        }
        let fold = rng.random() < 0.15;
        let rust = format!("{}{}", if fold { "(?i)" } else { "" }, node.rust);
        // The old script skipped a pattern that Python could not compile.
        // Here a pattern that the `regex` crate cannot compile is a port
        // problem, so it stops the run.
        if let Err(e) = oracle_spans(&node.oracle, fold, "") {
            return Err(format!("the regex crate rejects {:?}: {e}", node.oracle));
        }
        for _ in 0..2 {
            let mut text = text_for(&mut rng, &node);
            if fold {
                text = text
                    .chars()
                    .map(|c| {
                        if rng.random() < 0.4 {
                            c.to_ascii_uppercase()
                        } else {
                            c
                        }
                    })
                    .collect();
            }
            let spans = oracle_spans(&node.oracle, fold, &text)?;
            out.push(Case {
                pattern: rust.clone(),
                text,
                spans,
            });
        }
    }
    Ok(out)
}

/// The lines of the committed file.
pub fn lines() -> Result<Vec<String>, String> {
    Ok(generate(SEED, COUNT)?.iter().map(Case::to_line).collect())
}

pub fn run(args: &[String]) -> Result<(), String> {
    match args {
        [mode, path] if mode == "generate" => crate::write_lines(path, &lines()?),
        [mode, path] if mode == "compare" => compare(path),
        _ => Err("usage: oracles regex-vectors generate OUT.jsonl | compare FILE.jsonl".into()),
    }
}

/// Reads a committed file and says, line by line, whether the generator
/// drew the same pattern and text (the port is exact) and whether the
/// `regex` crate finds the same spans (the two oracles agree).
fn compare(path: &str) -> Result<(), String> {
    let committed = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let lines: Vec<&str> = committed.lines().collect();
    let cases = generate(SEED, lines.len())?;
    let (mut same_input, mut other_input, mut same_line, mut agree, mut differ) = (0, 0, 0, 0, 0);
    let mut shown = 0;
    for (case, line) in cases.iter().zip(&lines) {
        let v: serde_json::Value = serde_json::from_str(line).map_err(|e| e.to_string())?;
        let a = v.as_array().ok_or("not an array")?;
        let (pattern, text) = (a[0].as_str().unwrap_or(""), a[1].as_str().unwrap_or(""));
        if pattern != case.pattern || text != case.text {
            other_input += 1;
            if other_input <= 3 {
                eprintln!(
                    "different input at line {}:\n  committed {line}\n  generated {}",
                    same_input + other_input,
                    case.to_line()
                );
            }
            continue;
        }
        same_input += 1;
        let want: Vec<(usize, usize)> = a[2]
            .as_array()
            .ok_or("no spans")?
            .iter()
            .map(|p| {
                let p = p.as_array().unwrap();
                (
                    p[0].as_u64().unwrap() as usize,
                    p[1].as_u64().unwrap() as usize,
                )
            })
            .collect();
        if want == case.spans {
            agree += 1;
            if case.to_line() == *line {
                same_line += 1;
            }
        } else {
            differ += 1;
            if shown < 20 {
                shown += 1;
                eprintln!(
                    "DISAGREE {:?} on {:?}\n  committed {want:?}\n  regex crate {:?}",
                    case.pattern, case.text, case.spans
                );
            }
        }
    }
    println!(
        "{} lines: {same_input} with the same pattern and text, {other_input} with other input; \
         spans agree on {agree}, differ on {differ}; {same_line} lines are byte-identical",
        lines.len()
    );
    if other_input + differ > 0 {
        return Err("the file and the generator differ".into());
    }
    Ok(())
}
