//! `msg-check`: `sniff-rs` reads Outlook `.msg` files the way an independent
//! reader does.
//!
//!   oracles msg-check [--bin PATH] [--break] [FILE.msg...]
//!   oracles msg-check dump FILE.msg...
//!
//! For each file the profile's single row (subject, date, recipients by type,
//! body) is compared with two independent readers of the same file:
//!
//! * the recipient table, read straight from the compound file with `cfb`
//!   (the recipient type `0x0C15`, the SMTP address `0x39FE`, else the plain
//!   address `0x3003`) from the storages in the root of the file, and the
//!   ANSI body stream when the other reader has no body;
//! * `msg_parser`, a MAPI reader. It gives the subject, the date and the
//!   Unicode body. Where its recipients differ from the table, the check
//!   prints a note (it loses a recipient when two recipients share a name,
//!   and it mixes in the recipients of an embedded message).
//!
//! Without arguments the check reads the committed
//! `tests/fixtures/edge_msg_*.msg`. The old script used Python's
//! `extract_msg` and 5 real files from its test set. The `msg_parser` crate
//! ships real Outlook files in its `data` folder (`ascii.msg`,
//! `test_email*.msg`, `unicode.msg`, `attachment.msg`): pass them as
//! arguments. `dump` prints what the two readers find, for a file.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use crate::common::{first_samples, parse_opts, verdict};

fn clean(s: &str) -> &str {
    s.split('\0').next().unwrap_or("")
}

/// The lower-case addresses of an address-list header value.
fn addresses(value: Option<&str>) -> BTreeSet<String> {
    let Some(value) = value else {
        return BTreeSet::new();
    };
    let raw = format!("To: {value}\r\n\r\n");
    let mut out = BTreeSet::new();
    if let Some(parsed) = mail_parser::MessageParser::default().parse(raw.as_bytes())
        && let Some(list) = parsed.to()
    {
        for m in list.mailboxes() {
            if let Some(a) = m.address().filter(|a| a.contains('@')) {
                out.insert(a.to_lowercase());
            }
        }
    }
    out
}

/// Seconds since the epoch of a date that is RFC 2822 or ISO 8601.
fn epoch(s: &str) -> Option<i64> {
    chrono::DateTime::parse_from_rfc2822(s.trim())
        .or_else(|_| chrono::DateTime::parse_from_rfc3339(s.trim()))
        .ok()
        .map(|d| d.timestamp())
}

/// A recipient as the recipient table of the file holds it.
#[derive(Debug, Clone)]
struct Recipient {
    /// 1 to, 2 cc, 3 bcc.
    kind: u32,
    name: String,
    /// `PR_EMAIL_ADDRESS`.
    email: String,
    /// `PR_SMTP_ADDRESS`.
    smtp: String,
}

/// A string property of a storage: the Unicode stream, or else the ANSI one
/// (code page 1252), without the final zero.
fn string_property(cf: &mut cfb::CompoundFile<std::fs::File>, dir: &str, pid: u16) -> String {
    use std::io::Read;
    let mut data = Vec::new();
    if let Ok(mut s) = cf.open_stream(format!("{dir}/__substg1.0_{pid:04X}001F")) {
        let _ = s.read_to_end(&mut data);
        let units: Vec<u16> = data
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes(*c))
            .collect();
        return String::from_utf16_lossy(&units)
            .trim_end_matches('\0')
            .to_string();
    }
    if let Ok(mut s) = cf.open_stream(format!("{dir}/__substg1.0_{pid:04X}001E")) {
        let _ = s.read_to_end(&mut data);
        let (text, _, _) = encoding_rs::WINDOWS_1252.decode(&data);
        return text.trim_end_matches('\0').to_string();
    }
    String::new()
}

/// The recipient table, read straight from the compound file with `cfb`.
fn recipients(path: &Path) -> Result<Vec<Recipient>, String> {
    use std::io::Read;
    let mut cf = cfb::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    // Only the recipients of the message itself: its storages sit in the
    // root. A message that has an embedded message as an attachment holds
    // that message's recipients too, deeper down
    // (`/__attach_version1.0_#0/__substg1.0_3701000D/__recip_version1.0_#0`),
    // and `walk()` finds those as well. They are not recipients of this
    // message.
    let mut dirs: Vec<String> = cf
        .walk()
        .filter(|e| {
            e.is_storage()
                && e.name().starts_with("__recip_version1.0_#")
                && e.path().parent() == Some(Path::new("/"))
        })
        .map(|e| e.path().to_string_lossy().to_string())
        .collect();
    dirs.sort();
    let mut out = Vec::new();
    for dir in dirs {
        let mut kind = 0;
        if let Ok(mut s) = cf.open_stream(format!("{dir}/__properties_version1.0")) {
            let mut props = Vec::new();
            let _ = s.read_to_end(&mut props);
            for entry in props.get(8..).unwrap_or(&[]).as_chunks::<16>().0 {
                let tag = u32::from_le_bytes([entry[0], entry[1], entry[2], entry[3]]);
                if tag == 0x0C15_0003 {
                    kind = u32::from_le_bytes([entry[8], entry[9], entry[10], entry[11]]);
                }
            }
        }
        out.push(Recipient {
            kind,
            name: string_property(&mut cf, &dir, 0x3001),
            email: string_property(&mut cf, &dir, 0x3003),
            smtp: string_property(&mut cf, &dir, 0x39FE),
        });
    }
    Ok(out)
}

/// The lower-case addresses that the root of the file holds for the sender
/// and for the person the message is sent for: the SMTP addresses
/// (0x5D01, 0x5D02), the plain addresses (0x0C1F, 0x0065) and the display
/// names (0x0C1A, 0x0042), each one only when it is an address.
fn sender_addresses(path: &Path) -> Result<BTreeSet<String>, String> {
    let mut cf = cfb::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = BTreeSet::new();
    for pid in [0x5D01, 0x0C1F, 0x0C1A, 0x5D02, 0x0065, 0x0042] {
        let value = string_property(&mut cf, "", pid).trim().to_lowercase();
        let at = value.find('@');
        if at.is_some_and(|i| i > 0 && i + 1 < value.len()) && !value.contains(char::is_whitespace)
        {
            out.insert(value);
        }
    }
    Ok(out)
}

/// Whether the `From` addresses of sniff-rs agree with the addresses that
/// the file holds for the sender: none when the file holds none, else one
/// of them.
fn from_agrees(held: &BTreeSet<String>, from: &BTreeSet<String>) -> bool {
    if held.is_empty() {
        from.is_empty()
    } else {
        from.len() == 1 && from.is_subset(held)
    }
}

/// The message body, from the ANSI stream, for a file whose body `msg_parser`
/// does not read.
fn ansi_body(path: &Path) -> String {
    string_property(
        &mut match cfb::open(path) {
            Ok(cf) => cf,
            Err(_) => return String::new(),
        },
        "",
        0x1000,
    )
}

/// The problems found in one file, and notes on where the second reader
/// (`msg_parser`) differs from the first (the table read with `cfb`).
fn problems(bin: &str, path: &Path, broken: bool) -> Result<(Vec<String>, Vec<String>), String> {
    let ours = first_samples(bin, path)?;
    let get = |k: &str| ours.get(k).cloned().flatten();
    let msg =
        msg_parser::Outlook::from_path(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut out = Vec::new();
    let mut notes = Vec::new();
    let subject = clean(&msg.subject);
    if subject != get("Subject").unwrap_or_default()
        || (broken && path.ends_with("edge_msg_basic.msg"))
    {
        out.push(format!("subject {:?} vs {:?}", subject, get("Subject")));
    }
    // The recipients: the table of the file, read straight with `cfb` (the
    // SMTP address, or else the plain address when it has an at sign). The
    // `msg_parser` reading is kept beside it, as a second opinion.
    let table = recipients(path)?;
    for (code, kind, people, key) in [
        (1, "to", &msg.to, "To"),
        (2, "cc", &msg.cc, "Cc"),
        (3, "bcc", &msg.bcc, "Bcc"),
    ] {
        let want: BTreeSet<String> = table
            .iter()
            .filter(|r| r.kind == code)
            .map(|r| {
                // The SMTP address, else the plain address, else a display
                // name that is itself an address.
                if r.smtp.contains('@') {
                    r.smtp.clone()
                } else if r.email.contains('@') {
                    r.email.clone()
                } else {
                    r.name.clone()
                }
            })
            .map(|a| a.to_lowercase())
            .filter(|a| a.contains('@') && !a.contains(char::is_whitespace))
            .collect();
        let have = addresses(get(key).as_deref());
        if want != have {
            out.push(format!("{kind}: table {want:?} vs sniff-rs {have:?}"));
        }
        let parsed: BTreeSet<String> = people
            .iter()
            .map(|p| clean(&p.email).to_lowercase())
            .filter(|a| a.contains('@'))
            .collect();
        if parsed != want {
            notes.push(format!(
                "msg_parser {kind} {parsed:?} differs from the table {want:?}"
            ));
        }
    }
    // The sender. The file can hold an address for the sender (0x5D01, 0x0C1F)
    // and for the person the message is sent for (0x5D02, 0x0065), and a
    // display name (0x0C1A, 0x0042) can itself be an address. The `From`
    // address of sniff-rs must be one of these, and `From` must have an
    // address when the file holds one.
    let held = sender_addresses(path)?;
    let from = addresses(get("From").as_deref());
    if !from_agrees(&held, &from) {
        out.push(format!("from: file {held:?} vs sniff-rs {from:?}"));
    }
    // The date: the transport header, or the time that the client submitted
    // the message.
    let want_date = epoch(&msg.headers.date).or_else(|| epoch(&msg.client_submit_time));
    if let Some(want) = want_date {
        match get("Date").as_deref().and_then(epoch) {
            None => out.push(format!("date {want} vs {:?}", get("Date"))),
            Some(have) if have != want => out.push(format!("date {want} vs {have}")),
            _ => {}
        }
    }
    // The body. `msg_parser` reads only the Unicode body stream; for a file
    // that has an ANSI body (code page 1252) the `cfb` reading takes over.
    let norm = |s: &str| s.replace("\r\n", "\n").trim().to_string();
    let mut body = norm(clean(&msg.body));
    if body.is_empty() {
        body = norm(clean(&ansi_body(path)));
        if !body.is_empty() {
            notes.push("msg_parser reads no body; the ANSI stream was read with cfb".to_string());
        }
    }
    let have = norm(&get("body").unwrap_or_default());
    if body != have {
        let short = |s: &str| s.chars().take(60).collect::<String>();
        out.push(format!("body {:?} vs {:?}", short(&body), short(&have)));
    }
    Ok((out, notes))
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &[])?;
    if let Some((first, rest)) = opts.rest.split_first()
        && first == "dump"
    {
        // `msg-check dump FILE...`: what the two readers find in the files.
        for p in rest {
            let path = Path::new(p);
            let msg = msg_parser::Outlook::from_path(path).map_err(|e| format!("{p}: {e}"))?;
            println!("{p}");
            for (kind, list) in [("to", &msg.to), ("cc", &msg.cc), ("bcc", &msg.bcc)] {
                for r in list {
                    println!("  msg_parser {kind}: {:?} <{}>", r.name, r.email);
                }
            }
            if let Ok(mut cf) = cfb::open(path) {
                for (pid, what) in [
                    (0x0C1A, "sender name"),
                    (0x5D01, "sender SMTP"),
                    (0x0C1F, "sender address"),
                    (0x0042, "represented name"),
                    (0x5D02, "represented SMTP"),
                ] {
                    println!(
                        "  cfb {what} ({pid:#06X}): {:?}",
                        string_property(&mut cf, "", pid)
                    );
                }
            }
            for r in recipients(path)? {
                println!(
                    "  cfb recipient type {}: {:?} email={:?} smtp={:?}",
                    r.kind, r.name, r.email, r.smtp
                );
            }
        }
        return Ok(());
    }
    let mut files: Vec<PathBuf> = opts.rest.iter().map(PathBuf::from).collect();
    if files.is_empty() {
        for name in [
            "edge_msg_ansi_exchange.msg",
            "edge_msg_basic.msg",
            "edge_msg_name_is_address.msg",
            "edge_msg_unicode.msg",
        ] {
            files.push(Path::new("tests/fixtures").join(name));
        }
    }
    let mut bad = 0;
    for path in &files {
        let (found, notes) = problems(&opts.bin, path, opts.broken)?;
        println!(
            "{} {} {}",
            if found.is_empty() { "ok  " } else { "DIFF" },
            path.file_name()
                .map(|n| n.to_string_lossy().to_string())
                .unwrap_or_default(),
            if found.is_empty() {
                String::new()
            } else {
                format!("{found:?}")
            }
        );
        for n in notes {
            println!("     note: {n}");
        }
        bad += usize::from(!found.is_empty());
    }
    println!("{} files, {bad} differ", files.len());
    verdict(bad, "file(s) differ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn addresses_are_read_from_a_header_and_dates_from_two_forms() {
        let got = addresses(Some(
            "\"Smith, Jane\" <Jane@Acme.com>, tom@acme.com, not-an-address",
        ));
        let want: BTreeSet<String> = ["jane@acme.com", "tom@acme.com"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert_eq!(got, want);
        assert!(addresses(None).is_empty());
        let a = epoch("Tue, 05 Mar 2024 10:00:00 +0000").unwrap();
        let b = epoch("2024-03-05T11:00:00+01:00").unwrap();
        assert_eq!(a, b);
        assert_eq!(epoch("not a date"), None);
    }

    fn set(items: &[&str]) -> BTreeSet<String> {
        items.iter().map(|s| s.to_string()).collect()
    }

    /// The sender check fails when sniff-rs loses an address that the file
    /// holds, gives one that the file does not hold, or gives one where
    /// the file holds none.
    #[test]
    fn the_from_check_can_fail() {
        let held = set(&["a@x.org", "b@x.org"]);
        assert!(from_agrees(&held, &set(&["b@x.org"])));
        assert!(!from_agrees(&held, &set(&[])));
        assert!(!from_agrees(&held, &set(&["c@x.org"])));
        assert!(!from_agrees(&held, &set(&["a@x.org", "b@x.org"])));
        assert!(from_agrees(&set(&[]), &set(&[])));
        assert!(!from_agrees(&set(&[]), &set(&["a@x.org"])));
    }

    /// The sender addresses of the committed files: an SMTP address, an
    /// Exchange address only (none), and a Unicode name.
    #[test]
    fn the_sender_addresses_of_the_committed_files() {
        let dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../tests/fixtures");
        let read = |name: &str| sender_addresses(&dir.join(name)).unwrap();
        assert_eq!(
            read("edge_msg_basic.msg"),
            set(&["jane.smith@acme-corp.com"])
        );
        assert_eq!(read("edge_msg_ansi_exchange.msg"), set(&[]));
        assert_eq!(read("edge_msg_name_is_address.msg"), set(&[]));
        assert_eq!(read("edge_msg_unicode.msg"), set(&["jmuller@uni.edu.au"]));
    }

    /// The committed `.msg` files are read by `msg_parser` to what the
    /// fixture table says; their subjects come out with no NUL left.
    #[test]
    fn the_committed_msg_files_open_with_msg_parser() {
        for name in [
            "edge_msg_ansi_exchange.msg",
            "edge_msg_basic.msg",
            "edge_msg_name_is_address.msg",
            "edge_msg_unicode.msg",
        ] {
            let path = Path::new(env!("CARGO_MANIFEST_DIR"))
                .join("../../tests/fixtures")
                .join(name);
            let msg = msg_parser::Outlook::from_path(&path).unwrap();
            assert!(!clean(&msg.subject).is_empty(), "{name}");
        }
    }
}
