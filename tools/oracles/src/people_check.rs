//! `people-check`: `sniff-rs graph --people` against an independent
//! computation.
//!
//!   oracles people-check [--bin PATH] [--seeds N] [--break]
//!
//! Each seed writes mailboxes, address books, calendars and Word files for a
//! random roster (people with one or two addresses, names written both ways,
//! two people sharing a name, role mailboxes, authors nobody knows). The
//! people in each file are read back with independent Rust libraries
//! (`mail-parser` for the mailboxes, `ical` for the calendars), and the
//! people nodes, `involves`, `authored_by` and `same_person` links are worked
//! out again with a separate union-find. The graph must agree exactly.
//!
//! Writers: `mail-builder` (mailboxes), `icalendar` (calendars), the tool
//! itself (vCards, which are a few content lines, and the zip of a Word
//! file, through the `zip` crate). The old script used Python's `mailbox`,
//! `email`, `vobject` and `icalendar`. The draws follow Python's
//! `random.Random(seed)`.

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write as _;
use std::path::Path;

use icalendar::{Calendar, Component, Event, Property};
use mail_builder::MessageBuilder;
use mail_builder::headers::address::Address;

use crate::common::{graph_to_dir, items, parse_opts, text, verdict, write};
use crate::pyrandom::PyRandom;
use crate::sniff::Scratch;

const FIRST: [&str; 12] = [
    "Jane", "Jürgen", "María", "Wei", "Aoife", "Dmitri", "Priya", "Tom", "Élodie", "Søren", "Hana",
    "Luca",
];
const LAST: [&str; 10] = [
    "Smith", "Müller", "García", "Zhang", "Petrov", "Patel", "Brown", "Dubois", "Jensen", "Rossi",
];
const ROLE: [&str; 4] = ["noreply", "info", "support", "billing"];
const MBOX_FROM_LINE: &str = "From MAILER-DAEMON Thu Jan  1 00:00:00 2026\n";

#[derive(Clone)]
struct Person {
    first: String,
    last: String,
    name: String,
    emails: Vec<String>,
}

/// `(email, display name)` of each address that a file names.
type Refs = BTreeMap<String, Vec<(String, Option<String>)>>;

fn name_key(name: &str) -> Option<String> {
    let mut name = name.trim().to_string();
    if let Some((last, first)) = name.split_once(',')
        && !first.contains(',')
        && !first.trim().is_empty()
    {
        name = format!("{} {}", first.trim(), last.trim());
    }
    let cleaned: String = name
        .chars()
        .map(|c| {
            if c.is_alphanumeric() || c == '\'' {
                c.to_lowercase().collect::<String>()
            } else {
                " ".to_string()
            }
        })
        .collect();
    let words: Vec<&str> = cleaned.split_whitespace().collect();
    (words.len() >= 2 && cleaned.chars().count() >= 5).then(|| words.join(" "))
}

fn tidy(name: &str) -> String {
    let name = name.split_whitespace().collect::<Vec<_>>().join(" ");
    if let Some((last, first)) = name.split_once(',') {
        let f = first.trim().trim_end_matches('.').to_lowercase();
        if !last.trim().is_empty()
            && !first.trim().is_empty()
            && !first.contains(',')
            && !["jr", "sr", "ii", "iii", "iv", "phd", "md", "esq"].contains(&f.as_str())
        {
            return format!("{} {}", first.trim(), last.trim());
        }
    }
    name
}

/// Everything one seed writes: what each file names, the cards, the authors.
struct Folder {
    refs: Refs,
    cards: BTreeMap<String, Vec<(Vec<String>, String)>>,
    authors: BTreeMap<String, String>,
}

fn addr(rng: &mut PyRandom, p: &Person) -> Address<'static> {
    let name = if rng.random() < 0.7 {
        p.name.clone()
    } else if rng.random() < 0.5 {
        format!("{}, {}", p.last, p.first)
    } else {
        String::new()
    };
    let email = rng.choice(&p.emails).clone();
    Address::new_address(if name.is_empty() { None } else { Some(name) }, email)
}

fn list_of(mut v: Vec<Address<'static>>) -> Address<'static> {
    if v.len() == 1 {
        v.remove(0)
    } else {
        Address::new_list(v)
    }
}

/// The addresses of an mbox, as `mail-parser` reads each header of each
/// message.
fn mbox_refs(text: &str) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    for message in mail_parser::mailbox::mbox::MessageIterator::new(text.as_bytes()).flatten() {
        let Some(parsed) = mail_parser::MessageParser::new().parse(message.contents()) else {
            continue;
        };
        for list in [
            parsed.from(),
            parsed.sender(),
            parsed.to(),
            parsed.cc(),
            parsed.bcc(),
            parsed.reply_to(),
        ]
        .into_iter()
        .flatten()
        {
            for mailbox in list.mailboxes() {
                let Some(a) = mailbox.address().filter(|a| !a.is_empty()) else {
                    continue;
                };
                let name = mailbox
                    .name()
                    .map(str::trim)
                    .filter(|n| !n.is_empty())
                    .map(String::from);
                out.push((a.to_lowercase(), name));
            }
        }
    }
    out
}

/// The organizer and attendees of an iCalendar text, as the `ical` crate
/// reads them: address and `CN` parameter.
fn ical_refs(text: &str) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    for cal in ical::IcalParser::new(std::io::BufReader::new(text.as_bytes())).flatten() {
        for event in &cal.events {
            for prop in event.properties.iter().filter(|p| {
                p.name.eq_ignore_ascii_case("ORGANIZER") || p.name.eq_ignore_ascii_case("ATTENDEE")
            }) {
                let Some((_, address)) = prop.value.as_deref().and_then(|v| v.split_once(':'))
                else {
                    continue;
                };
                let cn = prop
                    .params
                    .as_ref()
                    .and_then(|ps| ps.iter().find(|(k, _)| k.eq_ignore_ascii_case("CN")))
                    .and_then(|(_, v)| v.first().cloned())
                    .filter(|c| !c.is_empty());
                out.push((address.to_lowercase(), cn));
            }
        }
    }
    out
}

fn docx(path: &Path, creator: &str, d: usize) -> Result<(), String> {
    let file = std::fs::File::create(path).map_err(|e| e.to_string())?;
    let mut z = zip::ZipWriter::new(file);
    let opts = zip::write::SimpleFileOptions::default();
    let esc = |s: &str| s.replace('&', "&amp;").replace('<', "&lt;");
    let parts = [
        (
            "[Content_Types].xml",
            "<?xml version=\"1.0\"?><Types xmlns=\"http://schemas.openxmlformats.org/package/2006/content-types\"><Default Extension=\"xml\" ContentType=\"application/xml\"/></Types>".to_string(),
        ),
        (
            "word/document.xml",
            format!("<?xml version=\"1.0\"?><w:document xmlns:w=\"http://schemas.openxmlformats.org/wordprocessingml/2006/main\"><w:body><w:p><w:r><w:t>document {d}</w:t></w:r></w:p></w:body></w:document>"),
        ),
        (
            "docProps/core.xml",
            format!("<?xml version=\"1.0\"?><cp:coreProperties xmlns:cp=\"http://schemas.openxmlformats.org/package/2006/metadata/core-properties\" xmlns:dc=\"http://purl.org/dc/elements/1.1/\"><dc:creator>{}</dc:creator></cp:coreProperties>", esc(creator)),
        ),
    ];
    for (name, body) in parts {
        z.start_file(name, opts).map_err(|e| e.to_string())?;
        z.write_all(body.as_bytes()).map_err(|e| e.to_string())?;
    }
    z.finish().map_err(|e| e.to_string())?;
    Ok(())
}

fn make(folder: &Path, rng: &mut PyRandom) -> Result<Folder, String> {
    let mut roster: Vec<Person> = Vec::new();
    for i in 0..rng.randint(5, 12) {
        let mut first = rng.choice(&FIRST).to_string();
        let mut last = rng.choice(&LAST).to_string();
        if rng.random() < 0.2 && !roster.is_empty() {
            // A namesake with other addresses.
            first = roster[0].first.clone();
            last = roster[0].last.clone();
        }
        let local = format!("p{i}x");
        let domain = *rng.choice(&["acme-corp.com", "uni.edu.au", "example.org"]);
        let mut emails = vec![format!("{local}@{domain}")];
        if rng.random() < 0.3 {
            emails.push(format!("{local}.alt@gmail.com"));
        }
        roster.push(Person {
            name: format!("{first} {last}"),
            first,
            last,
            emails,
        });
    }
    let mut out = Folder {
        refs: Refs::new(),
        cards: BTreeMap::new(),
        authors: BTreeMap::new(),
    };
    // Mailboxes.
    for m in 0..rng.randint(1, 3) {
        let mut text = String::new();
        for _ in 0..rng.randint(2, 6) {
            let frm = rng.choice(&roster).clone();
            let from = addr(rng, &frm);
            let mut to: Vec<Address<'static>> = Vec::new();
            for _ in 0..rng.randint(1, 3) {
                let p = rng.choice(&roster).clone();
                to.push(addr(rng, &p));
            }
            if rng.random() < 0.2 {
                let role = *rng.choice(&ROLE);
                to.push(Address::new_address(
                    None::<String>,
                    format!("{role}@acme-corp.com"),
                ));
            }
            let mut b = MessageBuilder::new()
                .subject("s")
                .from(from)
                .to(list_of(to));
            if rng.random() < 0.3 {
                let p = rng.choice(&roster).clone();
                b = b.cc(addr(rng, &p));
            }
            let raw = b
                .text_body("x")
                .write_to_string()
                .map_err(|e| e.to_string())?;
            text.push_str(MBOX_FROM_LINE);
            text.push_str(&raw.replace("\r\n", "\n"));
            if !text.ends_with('\n') {
                text.push('\n');
            }
            text.push('\n');
        }
        let name = format!("box{m}.mbox");
        write(&folder.join(&name), &text)?;
        out.refs.insert(name, mbox_refs(&text));
    }
    // Address books.
    for v in 0..rng.randint(0, 2) {
        let (mut body, mut list) = (String::new(), Vec::new());
        let k = rng.randint(1, 5.min(roster.len()));
        for p in rng.sample(&roster, k) {
            body.push_str("BEGIN:VCARD\r\nVERSION:3.0\r\n");
            body.push_str(&format!("N:{};{};;;\r\nFN:{}\r\n", p.last, p.first, p.name));
            for e in &p.emails {
                body.push_str(&format!("EMAIL:{e}\r\n"));
            }
            body.push_str("END:VCARD\r\n");
            list.push((p.emails.clone(), p.name.clone()));
        }
        // The `ical` crate must read every card as written.
        let read = ical::VcardParser::new(std::io::BufReader::new(body.as_bytes()))
            .flatten()
            .count();
        if read != list.len() {
            return Err(format!(
                "book{v}.vcf: {read} cards read, {} written",
                list.len()
            ));
        }
        write(&folder.join(format!("book{v}.vcf")), &body)?;
        out.cards.insert(format!("book{v}.vcf"), list);
    }
    // Calendars.
    for k in 0..rng.randint(0, 2) {
        let mut cal = Calendar::new();
        for e in 0..rng.randint(1, 3) {
            let mut ev = Event::new();
            ev.summary("m");
            ev.add_property("DTSTAMP", "20260101T000000Z");
            ev.add_property("DTSTART", format!("2024010{}T090000", 1 + e));
            ev.uid(&format!("{k}{e}@x"));
            let o = rng.choice(&roster).clone();
            let email = rng.choice(&o.emails).clone();
            let mut organizer = Property::new("ORGANIZER", format!("mailto:{email}"));
            if rng.random() < 0.7 {
                organizer.add_parameter("CN", &o.name);
            }
            ev.append_property(organizer.done());
            for _ in 0..rng.randint(0, 3) {
                let p = rng.choice(&roster).clone();
                let email = rng.choice(&p.emails).clone();
                let mut attendee = Property::new("ATTENDEE", format!("mailto:{email}"));
                if rng.random() < 0.7 {
                    attendee.add_parameter("CN", &format!("{}, {}", p.last, p.first));
                }
                ev.append_multi_property(attendee.done());
            }
            cal.push(ev.done());
        }
        let body = cal.done().to_string();
        let name = format!("cal{k}.ics");
        write(&folder.join(&name), &body)?;
        out.refs.insert(name, ical_refs(&body));
    }
    // Word files with an author.
    for d in 0..rng.randint(1, 4) {
        let p = rng.choice(&roster).clone();
        let options = [
            p.name.clone(),
            format!("{}, {}", p.last, p.first),
            "Nobody Known".to_string(),
            p.first.clone(),
        ];
        let a = rng.choice(&options).clone();
        docx(&folder.join(format!("doc{d}.docx")), &a, d)?;
        out.authors.insert(format!("doc{d}.docx"), a);
    }
    Ok(out)
}

struct Union(BTreeMap<String, String>);

impl Union {
    fn find(&mut self, x: &str) -> String {
        self.0.entry(x.to_string()).or_insert_with(|| x.to_string());
        let mut root = x.to_string();
        while self.0[&root] != root {
            root = self.0[&root].clone();
        }
        // Path compression.
        let mut cur = x.to_string();
        while self.0[&cur] != root {
            let next = self.0[&cur].clone();
            self.0.insert(cur, root.clone());
            cur = next;
        }
        root
    }

    fn union(&mut self, a: &str, b: &str) {
        let (ra, rb) = (self.find(a), self.find(b));
        self.0.insert(ra, rb);
    }
}

type Expected = (
    BTreeSet<String>,
    BTreeSet<(String, String)>,
    BTreeSet<(String, String, String)>,
    BTreeSet<(String, String)>,
);

fn expected(f: &Folder) -> Expected {
    let mut uf = Union(BTreeMap::new());
    let is_role = |e: &str| {
        let local: String = e
            .split('@')
            .next()
            .unwrap_or("")
            .to_lowercase()
            .chars()
            .filter(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
            .collect();
        ROLE.contains(&local.as_str())
    };
    let mut files: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut names: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut card_keys: BTreeSet<String> = BTreeSet::new();
    let mut see = |uf: &mut Union, file: &str, email: &str, name: Option<&str>| {
        if is_role(email) {
            return;
        }
        uf.find(email);
        files
            .entry(email.to_string())
            .or_default()
            .insert(file.to_string());
        if let Some(n) = name.filter(|n| !n.is_empty()) {
            names.entry(email.to_string()).or_default().insert(tidy(n));
        }
    };
    for (file, list) in &f.refs {
        for (email, name) in list {
            see(&mut uf, file, email, name.as_deref());
        }
    }
    for (file, list) in &f.cards {
        for (emails, name) in list {
            for e in emails {
                see(&mut uf, file, e, Some(name));
            }
            for e in &emails[1..] {
                uf.union(&emails[0], e);
            }
            card_keys.insert(emails[0].clone());
        }
    }
    #[derive(Default)]
    struct Ident {
        emails: BTreeSet<String>,
        files: BTreeSet<String>,
        names: BTreeSet<String>,
        card: bool,
    }
    let mut ident: BTreeMap<String, Ident> = BTreeMap::new();
    let all: Vec<String> = uf.0.keys().cloned().collect();
    for email in all {
        let r = uf.find(&email);
        let d = ident.entry(r).or_default();
        d.emails.insert(email.clone());
        d.files
            .extend(files.get(&email).cloned().unwrap_or_default());
        d.names
            .extend(names.get(&email).cloned().unwrap_or_default());
    }
    for c in &card_keys {
        let r = uf.find(c);
        if let Some(d) = ident.get_mut(&r) {
            d.card = true;
        }
    }
    let mut by_name: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    for (r, d) in &ident {
        for n in &d.names {
            if let Some(k) = name_key(n) {
                by_name.entry(k).or_default().insert(r.clone());
            }
        }
    }
    let mut authored: BTreeMap<(String, String), &str> = BTreeMap::new();
    for (file, a) in &f.authors {
        let roots = name_key(a)
            .and_then(|k| by_name.get(&k).cloned())
            .unwrap_or_default();
        if !roots.is_empty() && roots.len() <= 5 {
            for r in &roots {
                authored.insert(
                    (file.clone(), r.clone()),
                    if roots.len() == 1 {
                        "INFERRED"
                    } else {
                        "AMBIGUOUS"
                    },
                );
            }
        }
    }
    let mut nodes: BTreeMap<String, String> = BTreeMap::new(); // primary -> root
    for (r, d) in &ident {
        let mut all_files = d.files.clone();
        all_files.extend(
            authored
                .keys()
                .filter(|(_, rr)| rr == r)
                .map(|(file, _)| file.clone()),
        );
        if (all_files.len() >= 2 || d.card)
            && let Some(primary) = d.emails.iter().next()
        {
            nodes.insert(primary.clone(), r.clone());
        }
    }
    let root_to_primary: BTreeMap<&String, &String> = nodes.iter().map(|(p, r)| (r, p)).collect();
    let mut involves = BTreeSet::new();
    for (r, d) in &ident {
        if let Some(p) = root_to_primary.get(r) {
            for file in &d.files {
                involves.insert((file.clone(), (*p).clone()));
            }
        }
    }
    let auth = authored
        .iter()
        .filter_map(|((file, r), c)| {
            root_to_primary
                .get(r)
                .map(|p| (file.clone(), (*p).clone(), c.to_string()))
        })
        .collect();
    let mut key_roots: BTreeMap<String, BTreeSet<&String>> = BTreeMap::new();
    for (r, d) in &ident {
        if !root_to_primary.contains_key(r) {
            continue;
        }
        for n in &d.names {
            if let Some(k) = name_key(n) {
                key_roots.entry(k).or_default().insert(r);
            }
        }
    }
    let mut same = BTreeSet::new();
    for rs in key_roots.values() {
        if (2..=5).contains(&rs.len()) {
            let mut ps: Vec<&String> = rs.iter().map(|r| root_to_primary[r]).collect();
            ps.sort();
            for i in 0..ps.len() {
                for j in i + 1..ps.len() {
                    same.insert((ps[i].clone(), ps[j].clone()));
                }
            }
        }
    }
    (nodes.keys().cloned().collect(), involves, auth, same)
}

pub fn run(args: &[String]) -> Result<(), String> {
    let opts = parse_opts(args, &["seeds"])?;
    let seeds = opts.num("seeds", 20)?;
    let scratch = Scratch::new("people")?;
    let mut bad = 0;
    let (mut people, mut involves, mut authored, mut same) = (0, 0, 0, 0);
    for seed in 1..=seeds as u32 {
        let mut rng = PyRandom::new(seed);
        let folder = scratch.0.join(format!("in{seed}"));
        std::fs::create_dir_all(&folder).map_err(|e| e.to_string())?;
        let made = make(&folder, &mut rng)?;
        let out = scratch.0.join(format!("out{seed}"));
        let g = match graph_to_dir(&opts.bin, &folder, &out, &["--people"]) {
            Ok(g) => g,
            Err(e) => {
                println!("{seed} failed {e}");
                bad += 1;
                continue;
            }
        };
        let (want_nodes, want_inv, mut want_auth, want_same) = expected(&made);
        if opts.broken && seed == 1 {
            want_auth.insert((
                "doc0.docx".into(),
                "nobody@example.org".into(),
                "INFERRED".into(),
            ));
        }
        let strip = |s: &str| s.trim_start_matches("person:").to_string();
        let links = items(&g, "links");
        let got_nodes: BTreeSet<String> = items(&g, "nodes")
            .iter()
            .filter(|n| text(n, "type") == "person")
            .map(|n| strip(text(n, "id")))
            .collect();
        let got_inv: BTreeSet<(String, String)> = links
            .iter()
            .filter(|l| text(l, "relation") == "involves")
            .map(|l| (text(l, "source").to_string(), strip(text(l, "target"))))
            .collect();
        let got_auth: BTreeSet<(String, String, String)> = links
            .iter()
            .filter(|l| text(l, "relation") == "authored_by")
            .map(|l| {
                (
                    text(l, "source").to_string(),
                    strip(text(l, "target")),
                    text(l, "confidence").to_string(),
                )
            })
            .collect();
        let got_same: BTreeSet<(String, String)> = links
            .iter()
            .filter(|l| text(l, "relation") == "same_person")
            .map(|l| {
                let (a, b) = (strip(text(l, "source")), strip(text(l, "target")));
                if a <= b { (a, b) } else { (b, a) }
            })
            .collect();
        let mut problems: Vec<String> = Vec::new();
        let mut diff = |what: &str, w: String, g: String| {
            problems.push(format!("{what}: missing {w} extra {g}"));
        };
        if want_nodes != got_nodes {
            diff(
                "nodes",
                format!(
                    "{:?}",
                    want_nodes
                        .difference(&got_nodes)
                        .take(3)
                        .collect::<Vec<_>>()
                ),
                format!(
                    "{:?}",
                    got_nodes
                        .difference(&want_nodes)
                        .take(3)
                        .collect::<Vec<_>>()
                ),
            );
        }
        if want_inv != got_inv {
            diff(
                "involves",
                format!(
                    "{:?}",
                    want_inv.difference(&got_inv).take(3).collect::<Vec<_>>()
                ),
                format!(
                    "{:?}",
                    got_inv.difference(&want_inv).take(3).collect::<Vec<_>>()
                ),
            );
        }
        if want_auth != got_auth {
            diff(
                "authored_by",
                format!(
                    "{:?}",
                    want_auth.difference(&got_auth).take(3).collect::<Vec<_>>()
                ),
                format!(
                    "{:?}",
                    got_auth.difference(&want_auth).take(3).collect::<Vec<_>>()
                ),
            );
        }
        if want_same != got_same {
            diff(
                "same_person",
                format!(
                    "{:?}",
                    want_same.difference(&got_same).take(3).collect::<Vec<_>>()
                ),
                format!(
                    "{:?}",
                    got_same.difference(&want_same).take(3).collect::<Vec<_>>()
                ),
            );
        }
        if problems.is_empty() {
            println!(
                "seed {seed}: ok ({} people, {} involves, {} authored_by, {} same_person)",
                want_nodes.len(),
                want_inv.len(),
                want_auth.len(),
                want_same.len()
            );
            people += want_nodes.len();
            involves += want_inv.len();
            authored += want_auth.len();
            same += want_same.len();
        } else {
            bad += 1;
            println!("seed {seed}:");
            for p in &problems {
                println!("    {p}");
            }
        }
    }
    println!(
        "totals: {people} people, {involves} involves, {authored} authored_by, {same} same_person"
    );
    verdict(bad, "seed(s) differ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn name_keys_put_the_given_name_first() {
        assert_eq!(name_key("Smith, Jane").as_deref(), Some("jane smith"));
        assert_eq!(name_key("  Jane   Smith ").as_deref(), Some("jane smith"));
        assert_eq!(name_key("O'Lee, Pat").as_deref(), Some("pat o'lee"));
        // One word, or too short: no key.
        assert_eq!(name_key("Jane"), None);
        assert_eq!(name_key("A B"), None);
        // More than one comma: the order is not known, so the words keep theirs.
        assert_eq!(
            name_key("Smith, Jane, Jr").as_deref(),
            Some("smith jane jr")
        );
    }

    #[test]
    fn tidy_keeps_a_suffix_after_the_comma() {
        assert_eq!(tidy("Smith,   Jane"), "Jane Smith");
        assert_eq!(tidy("Smith, Jr."), "Smith, Jr.");
        assert_eq!(tidy("Jane Smith"), "Jane Smith");
    }

    /// An address with the display name that a file gives it.
    type Named<'a> = (&'a str, Option<&'a str>);
    /// A file and the addresses that it names.
    type Listed<'a> = (&'a str, &'a [Named<'a>]);

    fn folder(refs: &[Listed], authors: &[(&str, &str)]) -> Folder {
        Folder {
            refs: refs
                .iter()
                .map(|(f, l)| {
                    (
                        f.to_string(),
                        l.iter()
                            .map(|(e, n)| (e.to_string(), n.map(String::from)))
                            .collect(),
                    )
                })
                .collect(),
            cards: BTreeMap::new(),
            authors: authors
                .iter()
                .map(|(f, a)| (f.to_string(), a.to_string()))
                .collect(),
        }
    }

    /// A person named in two files is a node; one named in one file is not;
    /// a role mailbox is nobody; an author that matches one person is linked
    /// as INFERRED, and two people with one name are `same_person`.
    #[test]
    fn expected_follows_the_rules_by_hand() {
        let f = folder(
            &[
                (
                    "a.mbox",
                    &[
                        ("jane@x.org", Some("Jane Smith")),
                        ("noreply@x.org", None),
                        ("tom@x.org", Some("Tom Brown")),
                    ],
                ),
                (
                    "b.mbox",
                    &[
                        ("jane@x.org", None),
                        ("jane.alt@y.org", Some("Smith, Jane")),
                    ],
                ),
            ],
            &[("d.docx", "Tom Brown"), ("e.docx", "Nobody Known")],
        );
        let (nodes, involves, authored, same) = expected(&f);
        let nodes: Vec<&str> = nodes.iter().map(String::as_str).collect();
        // jane@ has two files; jane.alt@ has one; tom@ has one file and one
        // authored document; noreply@ is a role.
        assert_eq!(nodes, ["jane@x.org", "tom@x.org"]);
        assert!(involves.contains(&("a.mbox".to_string(), "jane@x.org".to_string())));
        assert!(involves.contains(&("b.mbox".to_string(), "jane@x.org".to_string())));
        assert_eq!(authored.len(), 1);
        assert!(authored.contains(&(
            "d.docx".to_string(),
            "tom@x.org".to_string(),
            "INFERRED".to_string()
        )));
        // jane.alt@ is not a node, so no pair with it.
        assert!(same.is_empty());
    }

    #[test]
    fn two_nodes_with_one_name_are_the_same_person() {
        let f = folder(
            &[
                (
                    "a.mbox",
                    &[
                        ("p1x@a.org", Some("Jane Smith")),
                        ("p2x@b.org", Some("Jane Smith")),
                    ],
                ),
                ("b.mbox", &[("p1x@a.org", None), ("p2x@b.org", None)]),
            ],
            &[],
        );
        let (nodes, _, _, same) = expected(&f);
        assert_eq!(nodes.len(), 2);
        assert!(same.contains(&("p1x@a.org".to_string(), "p2x@b.org".to_string())));
    }

    #[test]
    fn the_folder_of_a_seed_is_read_back_by_the_independent_readers() {
        let scratch = Scratch::new("people-test").unwrap();
        for seed in 1..=3 {
            let dir = scratch.0.join(format!("s{seed}"));
            std::fs::create_dir_all(&dir).unwrap();
            let made = make(&dir, &mut PyRandom::new(seed)).unwrap();
            // Every mailbox and calendar file has addresses in it.
            for (name, list) in &made.refs {
                assert!(!list.is_empty(), "{name} has no address");
            }
            assert!(!made.authors.is_empty());
        }
    }
}
