//! `formula-refs-check`: which sheets of a workbook `sniff-rs` says its
//! formulas read.
//!
//!   oracles formula-refs-check [--bin PATH] [--books N] [--break]
//!
//! Random workbooks are written with `rust_xlsxwriter`: sheets with awkward
//! names (spaces, quotes, hyphens, accents, CJK), and formulas that read
//! other sheets plainly, quoted, as ranges, in function arguments, as 3-D
//! ranges, next to string literals that only look like references. Two
//! answers are worked out and must agree with each other:
//!
//! * the plan: the generator knows which sheets each formula reads;
//! * a reader and a tokenizer that are independent of the generator and of
//!   sniff-rs: `calamine` reads the formulas back from the file, and the
//!   `formualizer-parse` tokenizer (as openpyxl's tokenizer did for the old
//!   script) finds the sheet that each range operand names.
//!
//! `sniff-rs graph` must report the same sheet-to-sheet links, with the same
//! number of formula cells. The draws follow Python's `random.Random(seed)`.

use std::collections::BTreeMap;
use std::path::Path;

use calamine::{Reader, Xlsx, open_workbook};
use formualizer_parse::tokenizer::{TokenSubType, TokenType, Tokenizer};
use regex::Regex;
use rust_xlsxwriter::Workbook;

use crate::common::{graph_json, items, parse_opts, text, verdict};
use crate::pyrandom::PyRandom;
use crate::sniff::Scratch;

const NAMES: [&str; 15] = [
    "Data",
    "Summary Sheet",
    "It's here",
    "Q1-2024",
    "naïve",
    "会議",
    "a.b",
    "Sheet (1)",
    "Ünï cödé",
    "O'Brien's",
    "Totals",
    "x_y",
    "2024",
    "R1C1",
    "Sheet-2",
];

type Counts = BTreeMap<(String, String), usize>;

fn ref_name(name: &str, plain: &Regex, cell: &Regex, rc: &Regex) -> String {
    // Excel quotes a name unless it is a plain identifier (and is not a cell
    // reference).
    if plain.is_match(name) && !cell.is_match(name) && !rc.is_match(name) {
        name.to_string()
    } else {
        format!("'{}'", name.replace('\'', "''"))
    }
}

/// The formulas of one sheet, and the sheets that each one reads by the plan.
fn formulas_for(
    rng: &mut PyRandom,
    sheets: &[&str],
    me: &str,
    r: &dyn Fn(&str) -> String,
) -> Vec<(String, Vec<String>)> {
    let others: Vec<&str> = sheets.iter().copied().filter(|s| *s != me).collect();
    let mut out = Vec::new();
    for _ in 0..rng.randint(1, 6) {
        let a = *rng.choice(&others);
        let b = *rng.choice(&others);
        let (f, reads): (String, Vec<&str>) = match rng.randint(0, 9) {
            0 => (format!("=SUM({}!B2:B5)", r(a)), vec![a]),
            1 => (format!("={}!A1", r(a)), vec![a]),
            2 => (format!("=IF(A1>1,{}!B1,{}!C3)", r(a), r(b)), vec![a, b]),
            3 => (format!("=VLOOKUP(A1,{}!$A$1:$B$5,2,0)", r(a)), vec![a]),
            4 => (format!("=\"{a}!A1 is text\"&{}!A2", r(b)), vec![b]),
            5 => ("=A1+B1".to_string(), vec![]),
            6 => (format!("={}!A1+{}!A2", r(me), r(a)), vec![me, a]),
            7 => (
                format!("=SUM({}!A1,{}!A2,{}!A3)", r(a), r(a), r(b)),
                vec![a, b],
            ),
            8 => (format!("=IF(1,\"it\"\"s {b}!A1\",{}!A4)", r(a)), vec![a]),
            _ => (format!("=IFERROR({}!B2/{}!B3,0)", r(a), r(b)), vec![a, b]),
        };
        out.push((f, reads.into_iter().map(String::from).collect()));
    }
    out
}

/// `(from, to)` to the number of formula cells that read `to`, by the
/// tokenizer: each formula counts once for each other sheet that it names.
fn tokenizer_counts(path: &Path) -> Result<Counts, String> {
    let mut book: Xlsx<_> = open_workbook(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut counts = Counts::new();
    for title in book.sheet_names() {
        let formulas = book.worksheet_formula(&title).map_err(|e| e.to_string())?;
        for (_, _, formula) in formulas.used_cells() {
            let source = if formula.starts_with('=') {
                formula.clone()
            } else {
                format!("={formula}")
            };
            let tokens = Tokenizer::new(&source).map_err(|e| format!("{source}: {}", e.message))?;
            let mut seen: Vec<String> = Vec::new();
            for t in &tokens.items {
                if t.token_type == TokenType::Operand
                    && t.subtype == TokenSubType::Range
                    && t.value.contains('!')
                {
                    let sheet = t.value.rsplit_once('!').map(|(s, _)| s).unwrap_or("");
                    if sheet.ends_with("#REF") {
                        continue;
                    }
                    let parts: Vec<&str> = if sheet.starts_with('\'') {
                        vec![sheet]
                    } else {
                        sheet.split(':').collect()
                    };
                    for part in parts {
                        let part =
                            if part.starts_with('\'') && part.ends_with('\'') && part.len() >= 2 {
                                part[1..part.len() - 1].replace("''", "'")
                            } else {
                                part.to_string()
                            };
                        if !part.is_empty() && part != title && !seen.contains(&part) {
                            seen.push(part);
                        }
                    }
                }
            }
            for part in seen {
                *counts.entry((title.clone(), part)).or_default() += 1;
            }
        }
    }
    Ok(counts)
}

/// Writes the workbook of one seed to `file`. Returns the number of formula
/// cells and the sheet references that the plan says they hold.
fn write_book(seed: u32, file: &Path) -> Result<(usize, Counts), String> {
    let plain = Regex::new(r"^[A-Za-z_][A-Za-z0-9_.]*$").map_err(|e| e.to_string())?;
    let cell = Regex::new(r"^[A-Za-z]{1,3}[0-9]+$").map_err(|e| e.to_string())?;
    let rc = Regex::new(r"(?i)^R[0-9]*C[0-9]*$").map_err(|e| e.to_string())?;
    let mut rng = PyRandom::new(seed);
    let count = rng.randint(3, 7);
    let names = rng.sample(&NAMES, count);
    let mut book = Workbook::new();
    let r = |n: &str| ref_name(n, &plain, &cell, &rc);
    let mut by_plan = Counts::new();
    let mut formulas = 0;
    for name in &names {
        let ws = book.add_worksheet();
        ws.set_name(*name).map_err(|e| format!("{name}: {e}"))?;
        for row in 1..=5u32 {
            ws.write_number(row - 1, 0, f64::from(row))
                .map_err(|e| e.to_string())?;
            ws.write_number(row - 1, 1, f64::from(row * 10))
                .map_err(|e| e.to_string())?;
            ws.write_string(row - 1, 2, format!("v{row}"))
                .map_err(|e| e.to_string())?;
        }
        for (k, (f, reads)) in formulas_for(&mut rng, &names, name, &r).iter().enumerate() {
            ws.write_formula(6 + k as u32, 0, f.as_str())
                .map_err(|e| e.to_string())?;
            formulas += 1;
            let mut seen: Vec<&String> = Vec::new();
            for s in reads {
                if s != name && !seen.contains(&s) {
                    seen.push(s);
                }
            }
            for s in seen {
                *by_plan.entry((name.to_string(), s.clone())).or_default() += 1;
            }
        }
    }
    book.save(file).map_err(|e| e.to_string())?;
    Ok((formulas, by_plan))
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["books"])?;
    let books = opts.num("books", 60)?;
    let evidence = Regex::new(r#"(?s)^(\d+) formula cells? in sheet "(.*)" read sheet "(.*)"$"#)
        .map_err(|e| e.to_string())?;
    let scratch = Scratch::new("formula-refs")?;
    let (mut bad, mut total, mut formulas_total) = (0, 0, 0);
    for seed in 0..books as u32 {
        let d = scratch.0.join(format!("b{seed}"));
        std::fs::create_dir_all(&d).map_err(|e| e.to_string())?;
        let file = d.join("book.xlsx");
        let (formulas, by_plan) = write_book(seed, &file)?;
        formulas_total += formulas;
        let want = tokenizer_counts(&file)?;
        let doc = graph_json(&opts.bin, &d, &[])?;
        let mut got = Counts::new();
        for l in items(&doc, "links") {
            if text(l, "relation") != "references" {
                continue;
            }
            let first = items(l, "evidence")
                .first()
                .and_then(|e| e.as_str())
                .unwrap_or("");
            if let Some(m) = evidence.captures(first) {
                *got.entry((m[2].to_string(), m[3].to_string())).or_default() +=
                    m[1].parse::<usize>().unwrap_or(0);
            }
        }
        let mut want = want;
        if opts.broken && seed == 0 {
            *want
                .entry(("Data".to_string(), "no such sheet".to_string()))
                .or_default() += 1;
        }
        total += want.values().sum::<usize>();
        if want != by_plan && !opts.broken {
            bad += 1;
            println!("PLAN DIFF seed {seed}: tokenizer {want:?} plan {by_plan:?}");
        }
        if got != want {
            bad += 1;
            let missing: Vec<_> = want
                .iter()
                .filter(|(k, v)| got.get(*k) != Some(*v))
                .collect();
            let extra: Vec<_> = got
                .iter()
                .filter(|(k, v)| want.get(*k) != Some(*v))
                .collect();
            println!("DIFF seed {seed}: missing {missing:?} extra {extra:?}");
        }
    }
    println!(
        "{} ({books} workbooks, {formulas_total} formula cells, {total} sheet references)",
        if bad == 0 {
            "ok".to_string()
        } else {
            format!("{bad} differ")
        }
    );
    verdict(bad, "workbook(s) differ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_name_is_quoted_unless_it_is_a_plain_identifier() {
        let plain = Regex::new(r"^[A-Za-z_][A-Za-z0-9_.]*$").unwrap();
        let cell = Regex::new(r"^[A-Za-z]{1,3}[0-9]+$").unwrap();
        let rc = Regex::new(r"(?i)^R[0-9]*C[0-9]*$").unwrap();
        let q = |n: &str| ref_name(n, &plain, &cell, &rc);
        assert_eq!(q("Data"), "Data");
        assert_eq!(q("x_y"), "x_y");
        assert_eq!(q("a.b"), "a.b");
        assert_eq!(q("Summary Sheet"), "'Summary Sheet'");
        assert_eq!(q("It's here"), "'It''s here'");
        assert_eq!(q("2024"), "'2024'");
        assert_eq!(q("R1C1"), "'R1C1'");
        assert_eq!(q("AB12"), "'AB12'");
        assert_eq!(q("会議"), "'会議'");
    }

    /// The tokenizer reads the written formulas to the sheets that the plan
    /// says they read, in ten workbooks.
    #[test]
    fn the_tokenizer_agrees_with_the_plan() {
        let scratch = Scratch::new("formula-test").unwrap();
        let mut references = 0;
        for seed in 0..10 {
            let file = scratch.0.join(format!("b{seed}.xlsx"));
            let (formulas, plan) = write_book(seed, &file).unwrap();
            assert!(formulas >= 3);
            let read = tokenizer_counts(&file).unwrap();
            assert_eq!(read, plan, "seed {seed}");
            references += plan.values().sum::<usize>();
        }
        assert!(references > 30, "{references}");
    }
}
