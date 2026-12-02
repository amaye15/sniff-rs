//! `eml-check`: `sniff-rs` reads a `.eml` file the way it reads the same
//! message in an mbox.
//!
//!   oracles eml-check [--bin PATH] [--seeds N] [--break]
//!
//! Random messages are written (plain, multipart with attachments, RFC 2047
//! subjects, 8-bit, base64 and quoted-printable bodies, CRLF or LF line ends,
//! body lines that read as an envelope) both as `.eml` and as an mbox, which
//! quotes such lines with `>`. The columns must agree, apart from the
//! envelope ones.
//!
//! The old script built the messages with Python's `email` package and
//! `mailbox`. This check writes the messages itself (an encoded-word writer,
//! a quoted-printable and a base64 body writer, the mboxrd quoting of `From `
//! lines), and the independent reader `mail-parser` must read each message
//! back as written: the subject, the sender and the body. The draws follow
//! Python's `random.Random(seed)`.

use std::collections::BTreeMap;
use std::path::Path;

use base64::Engine;
use base64::engine::general_purpose::STANDARD;

use crate::common::{parse_opts, verdict, write};
use crate::pyrandom::PyRandom;
use crate::sniff::Scratch;

const WORDS: [&str; 12] = [
    "alpha", "beta", "gamma", "delta", "münchen", "café", "会議", "données", "report", "budget",
    "Q3", "invoice",
];
const PEOPLE: [(&str, &str); 5] = [
    ("Jane Smith", "jane@acme-corp.com"),
    ("Tom Brown", "tom@acme-corp.com"),
    ("Müller, Jürgen", "jm@uni.edu.au"),
    ("", "bare@example.org"),
    ("Pat O'Lee", "pat@example.net"),
];

fn sentence(rng: &mut PyRandom, n: usize) -> String {
    (0..n)
        .map(|_| *rng.choice(&WORDS))
        .collect::<Vec<_>>()
        .join(" ")
}

/// A header value in RFC 2047 form when it is not ASCII.
fn encoded_word(s: &str) -> String {
    if s.is_ascii() {
        s.to_string()
    } else {
        format!("=?utf-8?b?{}?=", STANDARD.encode(s))
    }
}

fn address(name: &str, addr: &str) -> String {
    if name.is_empty() {
        addr.to_string()
    } else if name.is_ascii() {
        format!("\"{name}\" <{addr}>")
    } else {
        format!("{} <{addr}>", encoded_word(name))
    }
}

/// Quoted-printable with soft line breaks at 76 columns. Lines end in `\n`.
fn quoted_printable(body: &str) -> String {
    let mut out = String::new();
    for line in body.split('\n') {
        let mut cur = String::new();
        let bytes = line.as_bytes();
        for (i, &b) in bytes.iter().enumerate() {
            let last = i + 1 == bytes.len();
            // A space or tab at the end of a line, an equals sign, a control
            // character and every byte above 126 are written as `=XX`.
            let piece = if ((b == b' ' || b == b'\t') && last)
                || b == b'='
                || (b < 32 && b != b'\t')
                || b > 126
            {
                format!("={b:02X}")
            } else {
                (b as char).to_string()
            };
            if cur.len() + piece.len() > 75 {
                out.push_str(&cur);
                out.push_str("=\n");
                cur.clear();
            }
            cur.push_str(&piece);
        }
        out.push_str(&cur);
        out.push('\n');
    }
    out.pop();
    out
}

fn base64_wrapped(bytes: &[u8]) -> String {
    let all = STANDARD.encode(bytes);
    all.as_bytes()
        .chunks(76)
        .map(|c| String::from_utf8_lossy(c).to_string())
        .collect::<Vec<_>>()
        .join("\n")
}

/// What one message holds, as drawn.
struct Spec {
    from: String,
    to: String,
    cc: Option<String>,
    subject: String,
    message_id: String,
    body: String,
    cte: &'static str,
    attachment: Option<String>,
}

fn build(rng: &mut PyRandom) -> Spec {
    let count = rng.randint(2, 4);
    let people = rng.sample(&PEOPLE, count);
    let from = address(people[0].0, people[0].1);
    let to = people[1..]
        .iter()
        .map(|(n, a)| address(n, a))
        .collect::<Vec<_>>()
        .join(", ");
    let cc = rng.chance(0.4).then(|| people[0].1.to_string());
    let n = rng.randint(2, 6);
    let subject = sentence(rng, n);
    let message_id = format!("<{}@example.org>", rng.randint(1, 1_000_000_000));
    let lines: Vec<String> = (0..rng.randint(1, 5))
        .map(|_| {
            let n = rng.randint(3, 9);
            sentence(rng, n)
        })
        .collect();
    let mut body = lines.join("\n");
    if rng.chance(0.5) {
        body.push_str("\n\nFrom the desk of someone\n");
    }
    let cte = *rng.choice(&["quoted-printable", "base64", "8bit"]);
    let attachment = rng
        .chance(0.4)
        .then(|| format!("{}.bin", rng.choice(&WORDS)).replace('é', "e"));
    Spec {
        from,
        to,
        cc,
        subject,
        message_id,
        body,
        cte,
        attachment,
    }
}

/// The message as bytes, with `eol` at the end of each line.
fn message(spec: &Spec, eol: &str) -> String {
    let mut headers = vec![format!("From: {}", spec.from), format!("To: {}", spec.to)];
    if let Some(cc) = &spec.cc {
        headers.push(format!("Cc: {cc}"));
    }
    headers.push(format!("Subject: {}", encoded_word(&spec.subject)));
    headers.push("Date: Tue, 05 Mar 2024 10:00:00 +0000".to_string());
    headers.push(format!("Message-ID: {}", spec.message_id));
    headers.push("MIME-Version: 1.0".to_string());
    let encoded_body = match spec.cte {
        "quoted-printable" => quoted_printable(&spec.body),
        "base64" => base64_wrapped(spec.body.as_bytes()),
        _ => spec.body.clone(),
    };
    let text_headers = [
        "Content-Type: text/plain; charset=\"utf-8\"".to_string(),
        format!("Content-Transfer-Encoding: {}", spec.cte),
    ];
    let mut out = String::new();
    match &spec.attachment {
        None => {
            headers.extend(text_headers);
            out.push_str(&headers.join("\n"));
            out.push_str("\n\n");
            out.push_str(&encoded_body);
            out.push('\n');
        }
        Some(name) => {
            let boundary = "===============1234567890==";
            headers.push(format!(
                "Content-Type: multipart/mixed; boundary=\"{boundary}\""
            ));
            out.push_str(&headers.join("\n"));
            out.push_str("\n\n--");
            out.push_str(boundary);
            out.push('\n');
            out.push_str(&text_headers.join("\n"));
            out.push_str("\n\n");
            out.push_str(&encoded_body);
            out.push_str("\n\n--");
            out.push_str(boundary);
            out.push_str("\nContent-Type: application/octet-stream\n");
            out.push_str("Content-Transfer-Encoding: base64\n");
            out.push_str(&format!(
                "Content-Disposition: attachment; filename=\"{name}\"\n\n"
            ));
            out.push_str(&base64_wrapped(&b"data".repeat(10)));
            out.push_str("\n\n--");
            out.push_str(boundary);
            out.push_str("--\n");
        }
    }
    if eol == "\n" {
        out
    } else {
        out.replace('\n', eol)
    }
}

/// The message as one mbox entry: an envelope line, the body lines that
/// start with `From ` quoted, and a blank line.
fn mbox_entry(msg_lf: &str) -> String {
    let mut out = String::from("From MAILER-DAEMON Tue Mar  5 10:00:00 2024\n");
    for line in msg_lf.split_inclusive('\n') {
        if line.starts_with("From ") {
            out.push('>');
        }
        out.push_str(line);
    }
    out.push('\n');
    out
}

/// The first sample of each column that is not an envelope column.
fn profile(bin: &str, path: &Path) -> Result<BTreeMap<String, Option<String>>, String> {
    let mut samples = crate::common::first_samples(bin, path)?;
    samples.retain(|name, _| !name.starts_with("envelope_"));
    Ok(samples)
}

/// `mail-parser` must read the written message as drawn.
fn writer_problems(spec: &Spec, raw: &str) -> Vec<String> {
    let mut problems = Vec::new();
    let Some(parsed) = mail_parser::MessageParser::default().parse(raw.as_bytes()) else {
        return vec!["mail-parser cannot read the message".to_string()];
    };
    if parsed.subject() != Some(spec.subject.as_str()) {
        problems.push(format!(
            "subject {:?} != {:?}",
            parsed.subject(),
            spec.subject
        ));
    }
    let from = parsed
        .from()
        .and_then(|a| a.first())
        .and_then(|a| a.address());
    let want_from = spec
        .from
        .rsplit('<')
        .next()
        .unwrap_or("")
        .trim_end_matches('>');
    if from != Some(want_from) {
        problems.push(format!("from {from:?} != {want_from:?}"));
    }
    let body = parsed
        .body_text(0)
        .map(|b| b.replace("\r\n", "\n"))
        .unwrap_or_default();
    if body.trim_end() != spec.body.trim_end() {
        problems.push(format!("body {:?} != {:?}", body, spec.body));
    }
    problems
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["seeds"])?;
    let seeds = opts.num("seeds", 60)?;
    let scratch = Scratch::new("eml")?;
    let (mut bad, mut writer_bad) = (0, 0);
    for seed in 0..seeds as u32 {
        let mut rng = PyRandom::new(seed);
        let spec = build(&mut rng);
        // CRLF on odd seeds.
        let eol = if seed % 2 == 1 { "\r\n" } else { "\n" };
        let raw = message(&spec, eol);
        let eml = scratch.0.join(format!("m{seed}.eml"));
        write(&eml, &raw)?;
        let mbox = scratch.0.join(format!("m{seed}.mbox"));
        write(&mbox, mbox_entry(&message(&spec, "\n")))?;
        let problems = writer_problems(&spec, &raw);
        if !problems.is_empty() {
            writer_bad += 1;
            println!("WRITER seed {seed}: {problems:?}");
        }
        let want = profile(&opts.bin, &mbox)?;
        let mut got = profile(&opts.bin, &eml)?;
        if opts.broken && seed == 0 {
            got.insert("Subject".to_string(), Some("changed".to_string()));
        }
        if want != got {
            bad += 1;
            let mut diff = Vec::new();
            for k in want
                .keys()
                .chain(got.keys())
                .collect::<std::collections::BTreeSet<_>>()
            {
                if want.get(k) != got.get(k) {
                    diff.push(format!("{k}: {:?} vs {:?}", want.get(k), got.get(k)));
                }
            }
            println!("DIFF seed {seed}: {diff:?}");
        }
    }
    println!(
        "{} ({seeds} messages; mail-parser disagrees with the writer on {writer_bad})",
        if bad == 0 {
            "ok".to_string()
        } else {
            format!("{bad} seed(s) differ")
        }
    );
    verdict(bad + writer_bad, "problem(s)")
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    /// The independent reader finds each message as the writer meant it, in
    /// every body encoding, with CRLF or LF line ends, and an mbox entry
    /// quotes the `From ` lines of a body.
    #[test]
    fn the_message_writer_reads_back_through_mail_parser() {
        let mut encodings = BTreeSet::new();
        for seed in 0..30 {
            let spec = build(&mut PyRandom::new(seed));
            encodings.insert(spec.cte);
            for eol in ["\n", "\r\n"] {
                let raw = message(&spec, eol);
                assert!(
                    writer_problems(&spec, &raw).is_empty(),
                    "seed {seed}: {:?}",
                    writer_problems(&spec, &raw)
                );
            }
            let entry = mbox_entry(&message(&spec, "\n"));
            assert!(!entry.lines().skip(1).any(|l| l.starts_with("From ")));
        }
        assert_eq!(encodings.len(), 3);
    }

    #[test]
    fn quoted_printable_and_base64_decode_back() {
        let qp = quoted_printable("caf\u{e9} = ok\n\u{4f1a}\u{8b70} line with trailing space ");
        assert!(qp.contains("=C3=A9") && qp.contains("=3D") && qp.ends_with("=20"));
        assert!(qp.lines().all(|l| l.len() <= 76));
        assert_eq!(
            base64_wrapped(&[7u8; 100]).lines().next().map(str::len),
            Some(76)
        );
    }
}
