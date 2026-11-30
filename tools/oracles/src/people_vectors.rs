//! `people-vectors`: `tests/fixtures/people_vectors.jsonl`.
//!
//! Mailboxes, address books and calendars, and the people that independent
//! Rust libraries read from them, one JSON line each, for the `people_facts`
//! tests. The old script wrote them with Python's `email`, `vobject` and
//! `icalendar` libraries and read them with `mailbox`, `email` and
//! `icalendar`.
//!
//!   oracles people-vectors generate OUT.jsonl
//!   oracles people-vectors compare tests/fixtures/people_vectors.jsonl
//!
//! Each line: `{"format": "mbox"|"vcard"|"ical", "text": ..., "people":
//! [[email, name|null, role, count, group|0], ...]}`, sorted.
//!
//! - mbox: written with `mail-builder`, read with `mail-parser` (its mbox
//!   reader and its address parser, which decodes RFC 2047 names).
//! - vcard: written as text by this tool (RFC 2426 and 6350 content lines),
//!   read with the `ical` crate's vCard parser.
//! - ical: written with the `icalendar` crate, read with the `ical` crate's
//!   iCalendar parser.
//!
//! The old script drew its pool of 14 people from an unseeded generator, so
//! the committed texts cannot be drawn again. `compare` therefore reads the
//! committed *texts* with the Rust oracles and compares the people. `generate`
//! draws a new pool from the seed, so the file can be made again.

use std::collections::BTreeMap;

use icalendar::{Calendar, Component, Event, Property};
use mail_builder::MessageBuilder;
use mail_builder::headers::address::Address;

use crate::pyjson::J;
use crate::pyrandom::PyRandom;

const FIRST: [&str; 10] = [
    "Jane", "Jürgen", "María", "Wei", "Aoife", "Dmitri", "Priya", "Tom", "Élodie", "Søren",
];
const LAST: [&str; 9] = [
    "Smith",
    "Müller",
    "García",
    "Zhang",
    "Ní Bhriain",
    "Petrov",
    "Patel",
    "Brown",
    "Dubois",
];
const DOMAINS: [&str; 4] = [
    "example.org",
    "acme-corp.com",
    "uni.edu.au",
    "mail.example.co.uk",
];

type Person = (String, String); // (name, address)

fn person(r: &mut PyRandom) -> Person {
    let first = *r.choice(&FIRST);
    let last = *r.choice(&LAST);
    let initial = first.chars().next().unwrap();
    let surname = last.split_whitespace().last().unwrap();
    let local: String = format!("{initial}{surname}")
        .to_lowercase()
        .replace('é', "e")
        .replace('ü', "u")
        .replace('ø', "o")
        .chars()
        .filter(|c| c.is_ascii() && c.is_alphanumeric())
        .collect();
    let local = if local.is_empty() {
        "user".to_string()
    } else {
        local
    };
    let n = r.randbelow(30);
    (
        format!("{first} {last}"),
        format!("{local}{n}@{}", r.choice(&DOMAINS)),
    )
}

/// One expected person: address, name, role, count, group.
type Row = (String, Option<String>, String, i64, i64);

fn row_json(r: &Row) -> J {
    J::Arr(vec![
        J::s(&r.0),
        J::opt(r.1.as_deref()),
        J::s(&r.2),
        J::Int(r.3),
        J::Int(r.4),
    ])
}

// ---- mbox ----

const MBOX_FROM_LINE: &str = "From MAILER-DAEMON Thu Jan  1 00:00:00 2026\n";

fn mbox_text(r: &mut PyRandom, pool: &[Person], index: usize) -> String {
    let mut text = String::new();
    let messages = r.randint(1, 5);
    for m in 0..messages {
        let fields = [
            ("From", 1),
            ("To", r.randint(0, 3)),
            ("Cc", r.randint(0, 2)),
            ("Bcc", r.randint(0, 1)),
            ("Reply-To", r.randint(0, 1)),
            ("Sender", r.randint(0, 1)),
        ];
        let mut b = MessageBuilder::new()
            .subject("hello")
            .message_id(format!("m{index}-{m}@example.org"))
            .date(1_767_225_600_i64);
        for (header, n) in fields {
            if n == 0 {
                continue;
            }
            let mut list = Vec::new();
            for _ in 0..n {
                let (name, addr) = r.choice(pool).clone();
                let shown = r.random() < 0.85;
                list.push(Address::new_address(
                    if shown { Some(name) } else { None },
                    addr,
                ));
            }
            let value = if list.len() == 1 {
                list.pop().unwrap()
            } else {
                Address::new_list(list)
            };
            b = match header {
                "From" => b.from(value),
                "To" => b.to(value),
                "Cc" => b.cc(value),
                "Bcc" => b.bcc(value),
                "Reply-To" => b.reply_to(value),
                _ => b.sender(value),
            };
        }
        let raw = b
            .text_body("body")
            .write_to_string()
            .expect("a message writes to a string");
        text.push_str(MBOX_FROM_LINE);
        text.push_str(&raw.replace("\r\n", "\n"));
        if !text.ends_with('\n') {
            text.push('\n');
        }
        text.push('\n');
    }
    text
}

/// The people of an mbox, as `mail-parser` reads it. Each address and role
/// counts once for each message, and the first display name wins.
fn mbox_people(text: &str) -> Vec<Row> {
    let mut counts: BTreeMap<(String, String, String), Row> = BTreeMap::new();
    for message in mail_parser::mailbox::mbox::MessageIterator::new(text.as_bytes()).flatten() {
        let Some(parsed) = mail_parser::MessageParser::new().parse(message.contents()) else {
            continue;
        };
        let lists = [
            ("from", parsed.from()),
            ("sender", parsed.sender()),
            ("to", parsed.to()),
            ("cc", parsed.cc()),
            ("bcc", parsed.bcc()),
            ("reply-to", parsed.reply_to()),
        ];
        let mut seen: Vec<((String, &str), Option<String>)> = Vec::new();
        for (role, list) in lists {
            let Some(list) = list else { continue };
            for mailbox in list.mailboxes() {
                let Some(addr) = mailbox.address().filter(|a| !a.is_empty()) else {
                    continue;
                };
                let name = mailbox
                    .name()
                    .map(str::trim)
                    .filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case(addr))
                    .map(str::to_string);
                let key = (addr.to_lowercase(), role);
                match seen.iter_mut().find(|(k, _)| *k == key) {
                    None => seen.push((key, name)),
                    Some((_, existing)) => {
                        if existing.is_none() && name.is_some() {
                            *existing = name;
                        }
                    }
                }
            }
        }
        for ((addr, role), name) in seen {
            let key = (
                addr.clone(),
                name.as_deref().unwrap_or("").to_lowercase(),
                role.to_string(),
            );
            counts
                .entry(key)
                .or_insert((addr, name, role.to_string(), 0, 0))
                .3 += 1;
        }
    }
    let mut rows: Vec<Row> = counts.into_values().collect();
    rows.sort_by(|a, b| {
        (&a.0, a.1.as_deref().unwrap_or(""), &a.2).cmp(&(&b.0, b.1.as_deref().unwrap_or(""), &b.2))
    });
    rows
}

// ---- vCard ----

/// A vCard text with the people it should hold, by the generator's intent.
fn vcard_text(r: &mut PyRandom, pool: &[Person]) -> (String, Vec<Row>) {
    let mut out = String::new();
    let mut intent: BTreeMap<(i64, String), Row> = BTreeMap::new();
    let cards = r.randint(2, 5);
    for gi in 1..cards as i64 {
        let (nm, addr) = r.choice(pool).clone();
        let (first, last) = nm.split_once(' ').unwrap();
        let use_fn = r.random() < 0.8;
        let mut emails = vec![addr];
        if r.random() < 0.4 {
            emails.push(r.choice(pool).1.clone());
        }
        let grouped = r.random() < 0.3;
        out.push_str("BEGIN:VCARD\r\nVERSION:3.0\r\n");
        out.push_str(&format!("N:{last};{first};;;\r\n"));
        out.push_str(&format!("FN:{}\r\n", if use_fn { nm.as_str() } else { "" }));
        let mut email_lines = String::new();
        for e in &emails {
            let ty = *r.choice(&["WORK", "HOME", "INTERNET"]);
            let group = if grouped { "item1." } else { "" };
            email_lines.push_str(&format!("{group}EMAIL;TYPE={ty}:{e}\r\n"));
        }
        if let Some(org) = *r.choice(&[Some("Acme"), Some("Globex Ltd"), None]) {
            out.push_str(&format!("ORG:{org}\r\n"));
        }
        out.push_str(&email_lines);
        out.push_str("END:VCARD\r\n");
        for e in emails {
            intent.insert(
                (gi, e.clone()),
                (e.to_lowercase(), Some(nm.clone()), "card".into(), 1, gi),
            );
        }
    }
    (out, intent.into_values().collect())
}

/// The people of a vCard file, as the `ical` crate's vCard parser reads it.
fn vcard_people(text: &str) -> Vec<Row> {
    let mut out: BTreeMap<(i64, String), Row> = BTreeMap::new();
    let parser = ical::VcardParser::new(std::io::BufReader::new(text.as_bytes()));
    for (i, card) in parser.flatten().enumerate() {
        let gi = i as i64 + 1;
        let prop = |name: &str| {
            card.properties
                .iter()
                .filter(|p| {
                    let n = p.name.rsplit('.').next().unwrap_or(&p.name);
                    n.eq_ignore_ascii_case(name)
                })
                .collect::<Vec<_>>()
        };
        let fn_value = prop("FN")
            .first()
            .and_then(|p| p.value.clone())
            .unwrap_or_default();
        let name = if !fn_value.trim().is_empty() {
            fn_value.trim().to_string()
        } else {
            // The structured name: family;given;additional;prefix;suffix.
            let n = prop("N")
                .first()
                .and_then(|p| p.value.clone())
                .unwrap_or_default();
            let parts: Vec<&str> = n.split(';').collect();
            let given = parts.get(1).copied().unwrap_or("");
            let family = parts.first().copied().unwrap_or("");
            format!("{given} {family}").trim().to_string()
        };
        for email in prop("EMAIL") {
            let Some(value) = email.value.as_deref().map(str::trim) else {
                continue;
            };
            if value.is_empty() {
                continue;
            }
            out.insert(
                (gi, value.to_string()),
                (
                    value.to_lowercase(),
                    if name.is_empty() {
                        None
                    } else {
                        Some(name.clone())
                    },
                    "card".to_string(),
                    1,
                    gi,
                ),
            );
        }
    }
    let mut rows: Vec<Row> = out.into_values().collect();
    rows.sort_by(|a, b| (a.4, &a.0).cmp(&(b.4, &b.0)));
    rows
}

// ---- iCalendar ----

fn ical_text(r: &mut PyRandom, pool: &[Person]) -> String {
    let mut cal = Calendar::new();
    let events = r.randint(1, 4);
    for _ in 0..events {
        let mut ev = Event::new();
        ev.summary("meeting");
        // The crate stamps an event with the current time unless told.
        ev.add_property("DTSTAMP", "20260101T000000Z");
        ev.add_property("DTSTART", "20240101T090000");
        ev.uid(&format!("{}@x", r.randbelow(1_000_000_000)));
        let (nm, addr) = r.choice(pool).clone();
        let mut organizer = Property::new("ORGANIZER", format!("mailto:{addr}"));
        if r.random() < 0.7 {
            organizer.add_parameter("CN", &nm);
        }
        ev.append_property(organizer.done());
        let attendees = r.randint(0, 3);
        for _ in 0..attendees {
            let (nm2, a2) = r.choice(pool).clone();
            let mut attendee = Property::new("ATTENDEE", format!("MAILTO:{a2}"));
            if r.random() < 0.7 {
                let words: Vec<&str> = nm2.split_whitespace().collect();
                let cn = format!("{}, {}", words[words.len() - 1], words[0]);
                attendee.add_parameter("CN", &cn);
            }
            ev.append_multi_property(attendee.done());
        }
        cal.push(ev.done());
    }
    cal.done().to_string()
}

/// The people of a calendar file, as the `ical` crate's parser reads it:
/// the organizer and the attendees of each event, once for each address
/// and role in an event.
fn ical_people(text: &str) -> Vec<Row> {
    let mut rows: Vec<Row> = Vec::new();
    let parser = ical::IcalParser::new(std::io::BufReader::new(text.as_bytes()));
    for cal in parser.flatten() {
        for event in &cal.events {
            let mut seen: Vec<(String, &str)> = Vec::new();
            for (prop_name, role) in [("ORGANIZER", "organizer"), ("ATTENDEE", "attendee")] {
                for p in event
                    .properties
                    .iter()
                    .filter(|p| p.name.eq_ignore_ascii_case(prop_name))
                {
                    let Some(value) = p.value.as_deref() else {
                        continue;
                    };
                    let Some((_, address)) = value.split_once(':') else {
                        continue;
                    };
                    let email = address.to_lowercase();
                    if seen.iter().any(|(e, r)| *e == email && *r == role) {
                        continue;
                    }
                    seen.push((email.clone(), role));
                    let cn = p
                        .params
                        .as_ref()
                        .and_then(|ps| {
                            ps.iter()
                                .find(|(k, _)| k.eq_ignore_ascii_case("CN"))
                                .and_then(|(_, v)| v.first().cloned())
                        })
                        .filter(|c| !c.is_empty());
                    match rows
                        .iter_mut()
                        .find(|r| r.0 == email && r.1 == cn && r.2 == role)
                    {
                        Some(row) => row.3 += 1,
                        None => rows.push((email, cn, role.to_string(), 1, 0)),
                    }
                }
            }
        }
    }
    // A stable sort by address and role, as the old script's.
    rows.sort_by(|a, b| (&a.0, &a.2).cmp(&(&b.0, &b.2)));
    rows
}

// ---- the vectors ----

pub const SEED: u32 = 8;
pub const COUNT: usize = 240;

fn oracle(format: &str, text: &str) -> Vec<Row> {
    match format {
        "mbox" => mbox_people(text),
        "vcard" => vcard_people(text),
        _ => ical_people(text),
    }
}

fn line(format: &str, text: &str, people: &[Row]) -> String {
    J::Obj(vec![
        ("format".to_string(), J::s(format)),
        ("text".to_string(), J::s(text)),
        (
            "people".to_string(),
            J::Arr(people.iter().map(row_json).collect()),
        ),
    ])
    .dumps(false)
}

/// The vectors as lines of text. A vCard whose oracle reading differs from
/// the generator's intent is an error: the oracle would be wrong.
pub fn generate(count: usize) -> Result<Vec<String>, String> {
    let mut r = PyRandom::new(SEED);
    let pool: Vec<Person> = (0..14).map(|_| person(&mut r)).collect();
    let mut lines = Vec::new();
    for i in 0..count {
        let (format, text, intent) = match i % 3 {
            0 => ("mbox", mbox_text(&mut r, &pool, i), None),
            1 => {
                let (t, intent) = vcard_text(&mut r, &pool);
                ("vcard", t, Some(intent))
            }
            _ => ("ical", ical_text(&mut r, &pool), None),
        };
        let people = oracle(format, &text);
        if let Some(intent) = intent
            && intent != people
        {
            return Err(format!(
                "the vCard parser reads {people:?} from {text:?}, and the generator meant {intent:?}"
            ));
        }
        lines.push(line(format, &text, &people));
    }
    Ok(lines)
}

/// The lines of the committed file.
pub fn lines() -> Result<Vec<String>, String> {
    generate(COUNT)
}

pub fn run(args: &[String]) -> Result<(), String> {
    match args {
        [mode, path] if mode == "generate" => crate::write_lines(path, &lines()?),
        [mode, path] if mode == "compare" => compare(path),
        _ => Err("usage: oracles people-vectors generate OUT.jsonl | compare FILE.jsonl".into()),
    }
}

fn compare(path: &str) -> Result<(), String> {
    let committed = std::fs::read_to_string(path).map_err(|e| format!("{path}: {e}"))?;
    let mut per_format: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    let mut shown = 0;
    for l in committed.lines() {
        let v: serde_json::Value = serde_json::from_str(l).map_err(|e| e.to_string())?;
        let format = v["format"].as_str().unwrap_or("").to_string();
        let text = v["text"].as_str().unwrap_or("");
        let want: Vec<Row> = v["people"]
            .as_array()
            .ok_or("no people")?
            .iter()
            .map(|p| {
                (
                    p[0].as_str().unwrap_or("").to_string(),
                    p[1].as_str().map(str::to_string),
                    p[2].as_str().unwrap_or("").to_string(),
                    p[3].as_i64().unwrap_or(0),
                    p[4].as_i64().unwrap_or(0),
                )
            })
            .collect();
        let got = oracle(&format, text);
        let e = per_format.entry(format.clone()).or_default();
        // The test sorts both sides by address, role, group and name.
        let key = |r: &Row| (r.0.clone(), r.2.clone(), r.4, r.1.clone());
        let mut a = got.clone();
        let mut b = want.clone();
        a.sort_by_key(key);
        b.sort_by_key(key);
        if a == b {
            e.0 += 1;
        } else {
            e.1 += 1;
            if shown < 12 {
                shown += 1;
                eprintln!(
                    "DISAGREE ({format}) {text:?}\n  committed {want:?}\n  oracle    {got:?}"
                );
            }
        }
    }
    let mut differ = 0;
    for (f, (agree, bad)) in &per_format {
        println!("{f}: oracle agrees on {agree}, differs on {bad}");
        differ += bad;
    }
    if differ > 0 {
        return Err("the file and the oracles differ".into());
    }
    Ok(())
}
