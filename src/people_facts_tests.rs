use super::json_support;
use super::people_facts::*;

/// Address lists against `mail-parser` and Python's `getaddresses`, which
/// agree (`oracles address-vectors`, tools/oracles).
fn check_address_vectors(text: &str, limit: usize) -> (usize, Vec<String>) {
    let (mut checked, mut bad) = (0, Vec::new());
    for line in text.lines() {
        let v = json_support::from_str(line).unwrap();
        let raw = v.get("raw").and_then(|x| x.as_str()).unwrap();
        let want: Vec<(Option<String>, String)> = v
            .get("addrs")
            .and_then(|x| x.as_array())
            .unwrap()
            .iter()
            .map(|a| {
                let a = a.as_array().unwrap();
                (
                    a[0].as_str().map(str::to_string),
                    a[1].as_str().unwrap().to_string(),
                )
            })
            .collect();
        let got: Vec<(Option<String>, String)> = address_list(raw)
            .into_iter()
            .map(|a| (a.name, a.email))
            .collect();
        checked += 1;
        if got != want && bad.len() < limit {
            bad.push(format!("{raw:?}\n   want {want:?}\n   got  {got:?}"));
        }
    }
    (checked, bad)
}

/// Mailboxes, address books and calendars against mail-parser and the
/// ical crate (`oracles people-vectors`, tools/oracles).
#[cfg(any(feature = "mbox", feature = "vcard", feature = "icalendar"))]
#[test]
fn people_in_mail_contacts_and_calendars_match_python() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/people_vectors.jsonl"
    );
    let text = std::fs::read_to_string(path).unwrap();
    let dir = std::env::temp_dir().join(format!("sniff-people-{}", std::process::id()));
    std::fs::create_dir_all(&dir).unwrap();
    let (mut checked, mut bad) = (
        std::collections::BTreeMap::<String, usize>::new(),
        Vec::new(),
    );
    for (n, line) in text.lines().enumerate() {
        let v = json_support::from_str(line).unwrap();
        let format = v
            .get("format")
            .and_then(|x| x.as_str())
            .unwrap()
            .to_string();
        let body = v.get("text").and_then(|x| x.as_str()).unwrap();
        let file = dir.join(format!("{n}.{format}"));
        std::fs::write(&file, body).unwrap();
        let got = match format.as_str() {
            #[cfg(feature = "mbox")]
            "mbox" => super::mbox_support::people(&file),
            #[cfg(feature = "vcard")]
            "vcard" => super::vcard_support::people(&file),
            #[cfg(feature = "icalendar")]
            "ical" => super::ical_support::people(&file),
            _ => continue,
        };
        let mut got: Vec<(String, Option<String>, String, u32, u32)> = got
            .unwrap()
            .into_iter()
            .map(|r| {
                (
                    r.email.unwrap_or_default(),
                    r.name,
                    r.role,
                    r.count,
                    r.group,
                )
            })
            .collect();
        got.sort_by(|a, b| (&a.0, &a.2, &a.4, &a.1).cmp(&(&b.0, &b.2, &b.4, &b.1)));
        let mut want: Vec<(String, Option<String>, String, u32, u32)> = v
            .get("people")
            .and_then(|x| x.as_array())
            .unwrap()
            .iter()
            .map(|p| {
                let p = p.as_array().unwrap();
                (
                    p[0].as_str().unwrap().to_string(),
                    p[1].as_str().map(str::to_string),
                    p[2].as_str().unwrap().to_string(),
                    p[3].as_u64().unwrap() as u32,
                    p[4].as_u64().unwrap() as u32,
                )
            })
            .collect();
        want.sort_by(|a, b| (&a.0, &a.2, &a.4, &a.1).cmp(&(&b.0, &b.2, &b.4, &b.1)));
        *checked.entry(format).or_default() += 1;
        if got != want && bad.len() < 4 {
            bad.push(format!("{body}\n   want {want:?}\n   got  {got:?}"));
        }
    }
    std::fs::remove_dir_all(&dir).ok();
    assert!(bad.is_empty(), "differ:\n{}", bad.join("\n\n"));
    #[cfg(feature = "mbox")]
    assert!(
        checked.get("mbox").copied().unwrap_or(0) >= 50,
        "{checked:?}"
    );
    #[cfg(feature = "vcard")]
    assert!(
        checked.get("vcard").copied().unwrap_or(0) >= 50,
        "{checked:?}"
    );
    #[cfg(feature = "icalendar")]
    assert!(
        checked.get("ical").copied().unwrap_or(0) >= 50,
        "{checked:?}"
    );
}

#[test]
fn address_lists_match_python_on_committed_vectors() {
    let path = concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/tests/fixtures/address_vectors.jsonl"
    );
    let text = std::fs::read_to_string(path).unwrap();
    let (checked, bad) = check_address_vectors(&text, 6);
    assert!(checked >= 1000, "{checked}");
    assert!(bad.is_empty(), "{} shown:\n{}", bad.len(), bad.join("\n"));
}

/// SNIFF_ADDRESS_VECTORS=<jsonl>: any vectors file.
#[test]
#[ignore]
fn address_lists_match_python_on_a_corpus() {
    let Ok(path) = std::env::var("SNIFF_ADDRESS_VECTORS") else {
        return;
    };
    let text = std::fs::read_to_string(path).unwrap();
    let (checked, bad) = check_address_vectors(&text, 15);
    eprintln!("checked {checked}");
    assert!(bad.is_empty(), "differ:\n{}", bad.join("\n"));
}
