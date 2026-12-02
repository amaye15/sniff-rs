//! `doc-text-check`: the text the knowledge graph reads from RTF, ODT, DOCX
//! and EPUB documents.
//!
//!   oracles doc-text-check [--docs N] [--soffice PATH] [--example PATH] [--break]
//!
//! Random flat-ODF documents (headings, paragraphs with accents, CJK, Hebrew,
//! emoji, tabs, runs of spaces, lists, tables, hyperlinks) are written, then
//! LibreOffice (`soffice`, run as a program) converts each to ODT, RTF, DOCX
//! and EPUB, and to plain text (that text is the truth).
//! `target/release/examples/doc_text` reads each artifact; its words must be
//! exactly the truth's words (plus hyperlink targets, which the graph keeps
//! as lines of their own).
//!
//! Needs LibreOffice and `cargo +nightly build --release --example doc_text`.
//! Run it from the repository root. The draws follow Python's
//! `random.Random(n)` for document n.

use std::collections::BTreeMap;
use std::path::Path;
use std::process::Command;

use crate::common::{parse_opts, verdict, write};
use crate::pyrandom::PyRandom;
use crate::sniff::Scratch;

const POOL: &str = concat!(
    "alpha beta gamma budget invoice café naïve Müller Söhne données 会議 日本語 שלום עולם ",
    "مرحبا 😀 🚀 résumé Ångström ñandú Zoë O'Brien “quoted” ‘single’ — – … € £ ¥ © ® ™ ",
    "x² H₂O 50% 3.14 INV-2024-00123 jane@acme-corp.com",
);

const NS: &str = "xmlns:office=\"urn:oasis:names:tc:opendocument:xmlns:office:1.0\" \
xmlns:text=\"urn:oasis:names:tc:opendocument:xmlns:text:1.0\" \
xmlns:table=\"urn:oasis:names:tc:opendocument:xmlns:table:1.0\" \
xmlns:xlink=\"http://www.w3.org/1999/xlink\"";

fn esc(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

fn words(rng: &mut PyRandom, pool: &[&str], n: usize) -> String {
    (0..n)
        .map(|_| *rng.choice(pool))
        .collect::<Vec<_>>()
        .join(" ")
}

fn inline(rng: &mut PyRandom, pool: &[&str]) -> String {
    let n = rng.randint(2, 8);
    let mut out = esc(&words(rng, pool, n));
    if rng.random() < 0.3 {
        out.push_str("<text:tab/>");
        out.push_str(&esc(&words(rng, pool, 2)));
    }
    if rng.random() < 0.2 {
        let c = rng.randint(2, 6);
        out.push_str(&format!("<text:s text:c=\"{c}\"/>"));
        out.push_str(&esc(&words(rng, pool, 1)));
    }
    if rng.random() < 0.2 {
        out.push_str("<text:line-break/>");
        out.push_str(&esc(&words(rng, pool, 2)));
    }
    if rng.random() < 0.25 {
        let id = rng.randint(1, 999);
        let w = esc(&words(rng, pool, 2));
        out.push_str(&format!(
            " <text:a xlink:href=\"https://example.org/{id}\">{w}</text:a>"
        ));
    }
    out
}

fn fodt(rng: &mut PyRandom, pool: &[&str]) -> String {
    let mut body = String::new();
    for _ in 0..rng.randint(3, 10) {
        let kind = rng.random();
        if kind < 0.15 {
            let level = rng.randint(1, 3);
            let w = esc(&words(rng, pool, 3));
            body.push_str(&format!(
                "<text:h text:outline-level=\"{level}\">{w}</text:h>"
            ));
        } else if kind < 0.3 {
            let mut list = String::new();
            for _ in 0..rng.randint(1, 4) {
                list.push_str(&format!(
                    "<text:list-item><text:p>{}</text:p></text:list-item>",
                    inline(rng, pool)
                ));
            }
            body.push_str(&format!("<text:list>{list}</text:list>"));
        } else if kind < 0.45 {
            let cols = rng.randint(2, 3);
            let mut rows = String::new();
            for _ in 0..rng.randint(1, 3) {
                rows.push_str("<table:table-row>");
                for _ in 0..cols {
                    let w = esc(&words(rng, pool, 2));
                    rows.push_str(&format!(
                        "<table:table-cell><text:p>{w}</text:p></table:table-cell>"
                    ));
                }
                rows.push_str("</table:table-row>");
            }
            let id = rng.randint(1, 9999);
            body.push_str(&format!(
                "<table:table table:name=\"T{id}\"><table:table-column table:number-columns-repeated=\"{cols}\"/>{rows}</table:table>"
            ));
        } else {
            body.push_str(&format!("<text:p>{}</text:p>", inline(rng, pool)));
        }
    }
    format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?><office:document {NS} office:version=\"1.3\" \
office:mimetype=\"application/vnd.oasis.opendocument.text\"><office:body><office:text>{body}\
</office:text></office:body></office:document>"
    )
}

/// The words of a text: runs of letters, digits and `_`, with the
/// non-breaking space counted as a space. Each word with its count.
fn tokens(text: &str) -> BTreeMap<String, usize> {
    let mut out = BTreeMap::new();
    for w in text
        .replace('\u{a0}', " ")
        .split(|c: char| !(c.is_alphanumeric() || c == '_'))
        .filter(|w| !w.is_empty())
    {
        *out.entry(w.to_string()).or_default() += 1;
    }
    out
}

fn diff(want: &BTreeMap<String, usize>, got: &BTreeMap<String, usize>) -> BTreeMap<String, usize> {
    want.iter()
        .filter(|(k, v)| got.get(*k).copied().unwrap_or(0) < **v)
        .map(|(k, v)| (k.clone(), v - got.get(k).copied().unwrap_or(0)))
        .collect()
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["docs", "soffice", "example"])?;
    let docs = opts.num("docs", 40)?;
    let soffice = opts
        .get("soffice")
        .unwrap_or("/Applications/LibreOffice.app/Contents/MacOS/soffice");
    let example = opts
        .get("example")
        .unwrap_or("target/release/examples/doc_text");
    let pool: Vec<&str> = POOL.split_whitespace().collect();
    let scratch = Scratch::new("doc-text")?;
    let tmp = &scratch.0;
    for n in 0..docs {
        write(
            &tmp.join(format!("d{n}.fodt")),
            fodt(&mut PyRandom::new(n as u32), &pool),
        )?;
    }
    let sources: Vec<String> = (0..docs)
        .map(|n| tmp.join(format!("d{n}.fodt")).to_string_lossy().to_string())
        .collect();
    // A private profile folder, so that no running LibreOffice is in the way.
    let profile = format!(
        "-env:UserInstallation=file://{}",
        tmp.join("profile").display()
    );
    for fmt in ["odt", "rtf", "docx", "epub", "txt:Text"] {
        let status = Command::new(soffice)
            .args([&profile, "--headless", "--convert-to", fmt, "--outdir"])
            .arg(tmp)
            .args(&sources)
            .output()
            .map_err(|e| format!("{soffice}: {e}"))?;
        if !status.status.success() {
            return Err(format!(
                "soffice --convert-to {fmt}: {}",
                String::from_utf8_lossy(&status.stderr)
            ));
        }
    }
    let mut bad = 0;
    for ext in ["odt", "rtf", "docx", "epub"] {
        let files: Vec<String> = (0..docs)
            .map(|n| {
                tmp.join(format!("d{n}.{ext}"))
                    .to_string_lossy()
                    .to_string()
            })
            .collect();
        let out = Command::new(example)
            .args(&files)
            .output()
            .map_err(|e| format!("{example}: {e}"))?;
        if !out.status.success() {
            return Err(format!(
                "{example}: {}",
                String::from_utf8_lossy(&out.stderr)
            ));
        }
        let all = String::from_utf8_lossy(&out.stdout).to_string();
        let chunks: Vec<&str> = all.split("\u{1}END\n").collect();
        let chunks = &chunks[..chunks.len() - 1];
        if chunks.len() != files.len() {
            return Err(format!(
                "{ext}: {} chunks for {} files",
                chunks.len(),
                files.len()
            ));
        }
        for (n, chunk) in chunks.iter().enumerate() {
            let truth = read_txt(&tmp.join(format!("d{n}.txt")))?;
            let lines: Vec<&str> = chunk
                .lines()
                .filter(|l| !l.starts_with("https://example.org/"))
                .collect();
            let (got, want) = (tokens(&lines.join("\n")), tokens(&truth));
            let broken = opts.broken && n == 0 && ext == "odt";
            if got != want || broken {
                bad += 1;
                println!(
                    "DIFF d{n}.{ext}: missing {:?} extra {:?}",
                    diff(&want, &got),
                    diff(&got, &want)
                );
            }
        }
    }
    println!(
        "{} ({docs} documents x 4 formats)",
        if bad == 0 {
            "ok".to_string()
        } else {
            format!("{bad} differ")
        }
    );
    verdict(bad, "document(s) differ")
}

/// A text file that LibreOffice wrote: UTF-8, with a byte-order mark.
fn read_txt(path: &Path) -> Result<String, String> {
    let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let bytes = bytes.strip_prefix(&[0xEF, 0xBB, 0xBF]).unwrap_or(&bytes);
    Ok(String::from_utf8_lossy(bytes).to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_flat_odf_documents_are_well_formed_xml() {
        let pool: Vec<&str> = POOL.split_whitespace().collect();
        let mut kinds = BTreeMap::new();
        for n in 0..40 {
            let xml = fodt(&mut PyRandom::new(n), &pool);
            let doc = roxmltree::Document::parse(&xml).unwrap_or_else(|e| panic!("d{n}: {e}"));
            for node in doc.descendants().filter(|d| d.is_element()) {
                *kinds
                    .entry(node.tag_name().name().to_string())
                    .or_insert(0usize) += 1;
            }
        }
        for tag in ["h", "list", "table", "p", "tab", "s", "line-break", "a"] {
            assert!(kinds.contains_key(tag), "no <{tag}> in 40 documents");
        }
    }

    #[test]
    fn words_are_runs_of_letters_digits_and_underscores_and_a_no_break_space_splits() {
        let t = tokens("alpha\u{a0}beta, alpha_2 \u{4f1a}\u{8b70} H\u{2082}O \u{1f600}");
        assert_eq!(t["alpha"], 1);
        assert_eq!(t["beta"], 1);
        assert_eq!(t["alpha_2"], 1);
        assert!(t.contains_key("\u{4f1a}\u{8b70}"));
        assert!(!t.contains_key("\u{1f600}"));
        let want = tokens("a a b");
        let got = tokens("a b b");
        assert_eq!(diff(&want, &got).get("a"), Some(&1));
        assert_eq!(diff(&got, &want).get("b"), Some(&1));
    }
}
