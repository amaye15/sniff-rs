//! `msg-fixtures`: `tests/fixtures/edge_msg_*.msg`.
//!
//! Small Outlook `.msg` files: an OLE2 compound file of MAPI properties.
//!
//!   oracles msg-fixtures generate OUT_DIR
//!   oracles msg-fixtures compare COMMITTED_DIR [--bin target/release/sniff-rs]
//!
//! The old script wrote the OLE2 container by hand. This port writes it with
//! the `cfb` crate (version 3, 512-byte sectors). `compare` does not expect
//! the same bytes. It generates the files into a scratch folder and checks:
//! - `msg_parser`, an independent MAPI reader, reads from each generated file
//!   the fields that the table below puts in it;
//! - `msg_parser` reads the same fields from the committed file of the same
//!   name;
//! - `sniff-rs` reports the same profile for both files.
//!
//! The committed files are not replaced: the tests that read them state
//! values that depend on their bytes.

use std::io::{Cursor, Write};
use std::path::Path;

use cfb::{CompoundFile, Version};

/// One message to write.
struct Msg {
    file: &'static str,
    subject: &'static str,
    body: &'static str,
    from_name: &'static str,
    from_addr: Option<&'static str>,
    from_addr_ex: Option<&'static str>,
    to: &'static [(&'static str, Option<&'static str>)],
    cc: &'static [(&'static str, Option<&'static str>)],
    bcc: &'static [(&'static str, Option<&'static str>)],
    date: Option<i64>,
    message_id: Option<&'static str>,
    ansi: bool,
}

const MESSAGES: &[Msg] = &[
    Msg {
        file: "edge_msg_basic.msg",
        subject: "Quarterly numbers",
        body: "Hi Tom,\r\nThe figures are attached.\r\n\r\nFrom Jane",
        from_name: "Jane Smith",
        from_addr: Some("jane.smith@acme-corp.com"),
        from_addr_ex: None,
        to: &[
            ("Tom Brown", Some("tom@acme-corp.com")),
            ("Pat Lee", Some("pat@example.org")),
        ],
        cc: &[("Ann Ng", Some("ann@example.org"))],
        bcc: &[("Audit", Some("audit@acme-corp.com"))],
        date: Some(1_767_268_800),
        message_id: Some("<q3-numbers@acme-corp.com>"),
        ansi: false,
    },
    Msg {
        file: "edge_msg_unicode.msg",
        subject: "Réunion — 会議 ✓",
        body: "Bonjour Jürgen,\r\nété 会議\r\n",
        from_name: "Müller, Jürgen",
        from_addr: Some("jmuller@uni.edu.au"),
        from_addr_ex: None,
        to: &[
            ("Zoë O'Brien", Some("zoe@example.org")),
            ("No Address", None),
        ],
        cc: &[],
        bcc: &[],
        date: Some(1_700_000_000),
        message_id: None,
        ansi: false,
    },
    Msg {
        file: "edge_msg_ansi_exchange.msg",
        subject: "Legacy ANSI message",
        body: "café at noon\r\n",
        from_name: "Old Sender",
        from_addr: None,
        from_addr_ex: Some("/O=ORG/OU=EX/CN=RECIPIENTS/CN=OLDSENDER"),
        to: &[("Reader One", Some("reader1@example.org"))],
        cc: &[],
        bcc: &[],
        date: Some(1_262_304_000),
        message_id: None,
        ansi: true,
    },
    // The people of this message have no SMTP address in the file. The
    // display name of the first recipient is its address.
    Msg {
        file: "edge_msg_name_is_address.msg",
        subject: "Names that are addresses",
        body: "No recipient has an SMTP address.\r\n",
        from_name: "Old Sender",
        from_addr: None,
        from_addr_ex: Some("/O=ORG/OU=EX/CN=RECIPIENTS/CN=OLDSENDER"),
        to: &[("reader@example.org", None), ("Pat Lee", None)],
        cc: &[("copy@example.org", None)],
        bcc: &[],
        date: Some(1_262_304_000),
        message_id: None,
        ansi: false,
    },
];

fn utf16(s: &str) -> Vec<u8> {
    s.encode_utf16().flat_map(u16::to_le_bytes).collect()
}

/// `__properties_version1.0`: a fixed head, then 16-byte records of tag,
/// flags (readable and writable) and an 8-byte value.
fn prop_stream(entries: &[(u16, u16, Vec<u8>)], head: usize) -> Vec<u8> {
    let mut out = vec![0u8; head];
    for (pid, ty, value) in entries {
        out.extend(((u32::from(*pid) << 16) | u32::from(*ty)).to_le_bytes());
        out.extend(6u32.to_le_bytes());
        let mut v = value.clone();
        v.resize(8, 0);
        out.extend(v);
    }
    out
}

fn filetime(unix: i64) -> Vec<u8> {
    (((unix + 11_644_473_600) * 10_000_000) as u64)
        .to_le_bytes()
        .to_vec()
}

/// A string stream: ANSI text (code page 1252) ends in one zero byte, and
/// Unicode text (UTF-16) in two.
fn string_stream(pid: u16, text: &str, ansi: bool) -> (String, Vec<u8>) {
    if ansi {
        let (bytes, _, _) = encoding_rs::WINDOWS_1252.encode(text);
        let mut data = bytes.into_owned();
        data.push(0);
        (format!("__substg1.0_{pid:04X}001E"), data)
    } else {
        let mut data = utf16(text);
        data.extend([0, 0]);
        (format!("__substg1.0_{pid:04X}001F"), data)
    }
}

fn write_stream(
    cf: &mut CompoundFile<Cursor<Vec<u8>>>,
    path: &str,
    data: &[u8],
) -> Result<(), String> {
    let mut s = cf.create_stream(path).map_err(|e| format!("{path}: {e}"))?;
    s.write_all(data).map_err(|e| format!("{path}: {e}"))
}

fn make_msg(m: &Msg) -> Result<Vec<u8>, String> {
    let mut cf = CompoundFile::create_with_version(Version::V3, Cursor::new(Vec::new()))
        .map_err(|e| e.to_string())?;
    let mut props = Vec::new();
    if let Some(d) = m.date {
        props.push((0x0039, 0x0040, filetime(d)));
    }
    write_stream(
        &mut cf,
        "/__properties_version1.0",
        &prop_stream(&props, 32),
    )?;
    let strings = [
        (0x0037, Some(m.subject)),
        (0x1000, Some(m.body)),
        (0x0C1A, Some(m.from_name)),
        (0x5D01, m.from_addr),
        (0x1035, m.message_id),
    ];
    for (pid, text) in strings {
        if let Some(t) = text {
            let (name, data) = string_stream(pid, t, m.ansi);
            write_stream(&mut cf, &format!("/{name}"), &data)?;
        }
    }
    if let Some(ex) = m.from_addr_ex {
        let (n1, d1) = string_stream(0x0C1E, "EX", m.ansi);
        write_stream(&mut cf, &format!("/{n1}"), &d1)?;
        let (n2, d2) = string_stream(0x0C1F, ex, m.ansi);
        write_stream(&mut cf, &format!("/{n2}"), &d2)?;
    }
    let mut index = 0;
    for (code, list) in [(1i32, m.to), (2, m.cc), (3, m.bcc)] {
        for (name, addr) in list {
            let dir = format!("/__recip_version1.0_#{index:08X}");
            cf.create_storage(&dir).map_err(|e| format!("{dir}: {e}"))?;
            let recipient_type = vec![(0x0C15, 0x0003, code.to_le_bytes().to_vec())];
            write_stream(
                &mut cf,
                &format!("{dir}/__properties_version1.0"),
                &prop_stream(&recipient_type, 8),
            )?;
            let (n, d) = string_stream(0x3001, name, m.ansi);
            write_stream(&mut cf, &format!("{dir}/{n}"), &d)?;
            if let Some(a) = addr {
                let (n, d) = string_stream(0x39FE, a, m.ansi);
                write_stream(&mut cf, &format!("{dir}/{n}"), &d)?;
            }
            index += 1;
        }
    }
    cf.flush().map_err(|e| e.to_string())?;
    Ok(cf.into_inner().into_inner())
}

pub fn run(args: &[String]) -> Result<(), String> {
    match args {
        [mode, out] if mode == "generate" => {
            std::fs::create_dir_all(out).map_err(|e| format!("{out}: {e}"))?;
            for m in MESSAGES {
                let path = Path::new(out).join(m.file);
                std::fs::write(&path, make_msg(m)?).map_err(|e| format!("{path:?}: {e}"))?;
                println!("wrote {}", path.display());
            }
            Ok(())
        }
        [mode, file] if mode == "read" => {
            println!("{}", read_back(Path::new(file))?);
            Ok(())
        }
        [mode, rest @ ..] if mode == "compare" => {
            let (bin, rest) = crate::sniff::take_bin(rest);
            let [committed] = &rest[..] else {
                return Err(
                    "usage: oracles msg-fixtures compare COMMITTED_DIR [--bin PATH]".into(),
                );
            };
            compare(committed, &bin)
        }
        _ => Err(
            "usage: oracles msg-fixtures generate OUT_DIR | compare COMMITTED_DIR \
                  [--bin PATH]"
                .into(),
        ),
    }
}

/// What `msg_parser` reads from a file: subject, body, sender, recipients.
fn read_back(path: &Path) -> Result<String, String> {
    let o = msg_parser::Outlook::from_path(path).map_err(|e| format!("{path:?}: {e}"))?;
    let people = |l: &[msg_parser::Person]| {
        l.iter()
            .map(|p| format!("{} <{}>", p.name, p.email))
            .collect::<Vec<_>>()
            .join("; ")
    };
    Ok(format!(
        "subject={:?} body={:?} from={} to=[{}] cc=[{}] bcc=[{}]",
        o.subject,
        o.body,
        people(std::slice::from_ref(&o.sender)),
        people(&o.to),
        people(&o.cc),
        people(&o.bcc)
    ))
}

fn compare(committed: &str, bin: &str) -> Result<(), String> {
    let scratch = crate::sniff::Scratch::new("msg")?;
    let mut bad = 0;
    for m in MESSAGES {
        let made = scratch.0.join(m.file);
        std::fs::write(&made, make_msg(m)?).map_err(|e| e.to_string())?;
        let old = Path::new(committed).join(m.file);
        let (read_new, read_old) = (read_back(&made)?, read_back(&old)?);
        // What the table puts in the file, as msg_parser reads it.
        let o = msg_parser::Outlook::from_path(&made).map_err(|e| e.to_string())?;
        let nul = |s: &str| s.trim_end_matches(char::from(0)).to_string();
        let table_ok = nul(&o.subject) == m.subject
            && (m.ansi || nul(&o.body) == m.body)
            && nul(&o.sender.name).trim() == m.from_name
            && m.from_addr.is_none_or(|a| nul(&o.sender.email).trim() == a)
            && o.to.len() == m.to.len()
            && o.cc.len() == m.cc.len()
            && o.bcc.len() == m.bcc.len();
        let json = |p: &Path| {
            crate::sniff::run(bin, &[&p.to_string_lossy(), "-", "--output-format", "json"])
        };
        let (json_new, json_old) = (json(&made)?, json(&old)?);
        let masked = |s: &str, p: &Path| s.replace(&*p.to_string_lossy(), "FILE");
        let same_profile = masked(&json_new, &made) == masked(&json_old, &old);
        let same_read = read_new == read_old;
        println!(
            "{}: msg_parser matches the table {}; msg_parser reads the same from both {}; \
             sniff-rs reports the same profile {}",
            m.file, table_ok, same_read, same_profile
        );
        if !(table_ok && same_read && same_profile) {
            bad += 1;
            if !same_read {
                println!("  generated: {read_new}\n  committed: {read_old}");
            }
        }
    }
    // The people that `sniff-rs graph --people` finds in the three messages.
    let (old_dir, new_dir) = (scratch.0.join("old"), scratch.0.join("new"));
    for d in [&old_dir, &new_dir] {
        std::fs::create_dir_all(d).map_err(|e| e.to_string())?;
    }
    for m in MESSAGES {
        // Each message twice, so that its people are shared by two files.
        for (dir, from) in [
            (&old_dir, Path::new(committed).join(m.file)),
            (&new_dir, scratch.0.join(m.file)),
        ] {
            for prefix in ["a_", "b_"] {
                std::fs::copy(&from, dir.join(format!("{prefix}{}", m.file)))
                    .map_err(|e| e.to_string())?;
            }
        }
    }
    let links = |d: &Path| crate::sniff::graph_links(bin, d, &["--people"], &["involves"], true);
    if !crate::sniff::report_sets(
        "graph --people (involves links)",
        &links(&old_dir)?,
        &links(&new_dir)?,
    ) {
        bad += 1;
    }
    if bad > 0 {
        return Err(format!("{bad} checks differ"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The container opens with the `cfb` reader, and each stream holds
    /// what was written.
    #[test]
    fn a_message_reads_back_from_its_container() {
        let bytes = make_msg(&MESSAGES[0]).unwrap();
        let mut cf = CompoundFile::open(Cursor::new(bytes)).unwrap();
        let mut data = Vec::new();
        std::io::Read::read_to_end(
            &mut cf.open_stream("/__substg1.0_0037001F").unwrap(),
            &mut data,
        )
        .unwrap();
        assert_eq!(data, [utf16("Quarterly numbers"), vec![0, 0]].concat());
        assert!(cf.exists("/__recip_version1.0_#00000003"));
        assert!(!cf.exists("/__recip_version1.0_#00000004"));
    }

    #[test]
    fn msg_parser_reads_the_ansi_message() {
        let bytes = make_msg(&MESSAGES[2]).unwrap();
        let o = msg_parser::Outlook::from_slice(&bytes).unwrap();
        assert_eq!(
            o.subject.trim_end_matches(char::from(0)),
            "Legacy ANSI message"
        );
    }
}
