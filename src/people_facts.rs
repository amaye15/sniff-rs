
#[cfg(any(feature = "mbox", feature = "vcard", feature = "icalendar"))]
use std::collections::BTreeMap;

/// One person (or address) a file names, in one role.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct PersonRef {
    /// Refs with the same non-zero group within a file are one person
    /// (the addresses of one vCard card).
    pub(crate) group: u32,
    pub(crate) email: Option<String>,
    pub(crate) name: Option<String>,
    /// `from`, `to`, `cc`, `bcc`, `reply-to`, `sender`, `organizer`,
    /// `attendee` or `card`.
    pub(crate) role: String,
    /// Messages or events in that role.
    pub(crate) count: u32,
    pub(crate) org: Option<String>,
}

#[cfg(any(feature = "mbox", feature = "vcard", feature = "icalendar"))]
/// Most people kept per file (the busiest first).
pub(crate) const MAX_PEOPLE_PER_FILE: usize = 400;

/// One address in an address list.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Addr {
    pub(crate) name: Option<String>,
    pub(crate) email: String,
}

/// Splits `s` at the commas that are not inside quotes, comments or
/// angle brackets.
fn split_top_level(s: &str) -> Vec<&str> {
    let b = s.as_bytes();
    let (mut out, mut start) = (Vec::new(), 0);
    let (mut quote, mut comment, mut angle) = (false, 0usize, false);
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' if quote || comment > 0 => i += 1,
            b'"' if comment == 0 => quote = !quote,
            b'(' if !quote => comment += 1,
            b')' if !quote && comment > 0 => comment -= 1,
            b'<' if !quote && comment == 0 => angle = true,
            b'>' if !quote && comment == 0 => angle = false,
            // A group (`undisclosed-recipients:;`, `team: a@x, b@y;`)
            // is a name and a list: read the list's members alone.
            b':' if !quote && comment == 0 && !angle => {
                start = i + 1;
            }
            b';' if !quote && comment == 0 && !angle => {
                if start < i {
                    out.push(&s[start..i]);
                }
                start = i + 1;
            }
            b',' if !quote && comment == 0 && !angle => {
                out.push(&s[start..i]);
                start = i + 1;
            }
            _ => {}
        }
        i += 1;
    }
    if start < s.len() {
        out.push(&s[start..]);
    }
    out
}

/// `"Smith\, Jane"` / `Jane (the boss)` text with quotes and comment
/// parentheses removed and quoted-pairs resolved.
fn unquote_phrase(s: &str) -> String {
    let mut out = String::new();
    let mut chars = s.trim().chars().peekable();
    let (mut quote, mut comment) = (false, 0usize);
    while let Some(c) = chars.next() {
        match c {
            '\\' if quote || comment > 0 => {
                if let Some(n) = chars.next() {
                    out.push(n);
                }
            }
            '"' if comment == 0 => quote = !quote,
            '(' if !quote => comment += 1,
            ')' if !quote && comment > 0 => comment -= 1,
            _ if comment > 0 => {}
            c => out.push(c),
        }
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The text of the first parenthesized comment outside quotes.
fn first_comment(s: &str) -> Option<String> {
    let b = s.as_bytes();
    let (mut quote, mut depth, mut start) = (false, 0usize, 0);
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b'\\' if quote || depth > 0 => i += 1,
            b'"' if depth == 0 => quote = !quote,
            b'(' if !quote => {
                if depth == 0 {
                    start = i + 1;
                }
                depth += 1;
            }
            b')' if !quote && depth > 0 => {
                depth -= 1;
                if depth == 0 {
                    return Some(unquote_phrase(&s[start..i]));
                }
            }
            _ => {}
        }
        i += 1;
    }
    None
}

fn valid_email(e: &str) -> bool {
    let Some((local, domain)) = e.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && domain.contains('.')
        && !domain.contains('@')
        && !e
            .chars()
            .any(|c| c.is_whitespace() || matches!(c, '<' | '>' | ',' | ';'))
}

/// The addresses of an RFC 5322 address list: `Name <a@x>`,
/// `"Last, First" <a@x>`, `a@x (Name)`, `a@x`, groups. An item with
/// no usable address is skipped. Display names are returned as
/// written (RFC 2047 words not decoded).
pub(crate) fn address_list(raw: &str) -> Vec<Addr> {
    let mut out = Vec::new();
    for item in split_top_level(raw) {
        let item = item.trim();
        let (email, name) = match (item.rfind('<'), item.rfind('>')) {
            (Some(open), Some(close)) if open < close && !in_quotes(item, open) => {
                let inside = item[open + 1..close].trim();
                // A source route (`@a,@b:user@c`) before the address.
                let addr = inside.rsplit(':').next().unwrap_or(inside).trim();
                (addr.to_string(), unquote_phrase(&item[..open]))
            }
            _ => {
                // A bare address, with or without a comment as its name.
                let comment = first_comment(item);
                let bare = unquote_phrase_keep_at(item);
                (bare, comment.unwrap_or_default())
            }
        };
        let email = email.trim().trim_matches(|c| c == '"').to_lowercase();
        if !valid_email(&email) {
            continue;
        }
        let name = Some(name).filter(|n| !n.is_empty() && !n.eq_ignore_ascii_case(&email));
        out.push(Addr { name, email });
    }
    out
}

/// Whether byte `at` of `s` is inside a quoted string.
fn in_quotes(s: &str, at: usize) -> bool {
    let b = s.as_bytes();
    let mut quote = false;
    let mut i = 0;
    while i < at.min(b.len()) {
        match b[i] {
            b'\\' if quote => i += 1,
            b'"' => quote = !quote,
            _ => {}
        }
        i += 1;
    }
    quote
}

/// The address-looking token of a bare item, comments dropped.
fn unquote_phrase_keep_at(s: &str) -> String {
    unquote_phrase(s)
        .split_whitespace()
        .find(|t| t.contains('@'))
        .unwrap_or("")
        .to_string()
}

/// A person's name made comparable: lower case, `Last, First` turned
/// round, punctuation dropped, spaces collapsed. `None` below two
/// words (a first name alone matches too many people).
pub(crate) fn name_key(name: &str) -> Option<String> {
    let name = name.trim();
    let ordered = match name.split_once(',') {
        Some((last, first)) if !first.contains(',') && !first.trim().is_empty() => {
            format!("{} {}", first.trim(), last.trim())
        }
        _ => name.to_string(),
    };
    let cleaned: String = ordered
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
    (words.len() >= 2 && cleaned.len() >= 5).then(|| words.join(" "))
}

/// Mailboxes that belong to a function, not a person.
pub(crate) fn is_role_mailbox(email: &str) -> bool {
    let local: String = email
        .split('@')
        .next()
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .collect::<String>()
        .to_ascii_lowercase();
    matches!(
        local.as_str(),
        "noreply"
            | "donotreply"
            | "notifications"
            | "notification"
            | "newsletter"
            | "mailerdaemon"
            | "postmaster"
            | "root"
            | "admin"
            | "administrator"
            | "support"
            | "info"
            | "contact"
            | "sales"
            | "hello"
            | "team"
            | "billing"
            | "bounce"
            | "bounces"
            | "alerts"
            | "alert"
            | "news"
            | "marketing"
            | "press"
            | "help"
            | "service"
            | "orders"
            | "order"
            | "accounts"
            | "account"
            | "security"
            | "privacy"
            | "webmaster"
            | "abuse"
            | "office"
            | "enquiries"
            | "enquiry"
            | "feedback"
            | "mail"
            | "email"
            | "hr"
            | "jobs"
            | "careers"
            | "recruiting"
            | "reply"
            | "replies"
            | "updates"
            | "update"
            | "digest"
            | "system"
            | "daemon"
            | "robot"
            | "bot"
            | "automated"
            | "calendar"
            | "invites"
            | "invite"
            | "mailer"
    )
}

#[cfg(any(feature = "mbox", feature = "vcard", feature = "icalendar"))]
/// Collects refs, adding up the same person in the same role.
#[derive(Default)]
pub(crate) struct PeopleAcc {
    refs: BTreeMap<(u32, String, String, String), PersonRef>,
}

#[cfg(any(feature = "mbox", feature = "vcard", feature = "icalendar"))]
impl PeopleAcc {
    pub(crate) fn add(
        &mut self,
        group: u32,
        email: Option<&str>,
        name: Option<&str>,
        role: &str,
        org: Option<&str>,
    ) {
        if email.is_none() && name.is_none() {
            return;
        }
        let key = (
            group,
            email.unwrap_or("").to_string(),
            name.map(str::to_lowercase).unwrap_or_default(),
            role.to_string(),
        );
        let r = self.refs.entry(key).or_insert_with(|| PersonRef {
            group,
            email: email.map(str::to_string),
            name: name.map(str::to_string),
            role: role.to_string(),
            count: 0,
            org: org.map(str::to_string),
        });
        r.count += 1;
    }

    /// The busiest refs first, ties in key order.
    pub(crate) fn finish(self) -> Vec<PersonRef> {
        let mut v: Vec<PersonRef> = self.refs.into_values().collect();
        v.sort_by_key(|r| std::cmp::Reverse(r.count));
        v.truncate(MAX_PEOPLE_PER_FILE);
        v
    }
}

#[cfg(feature = "icalendar")]
/// The value of parameter `name` in a content line's parameter list
/// (`ATTENDEE;CN="Smith, Jane";ROLE=REQ:mailto:...`).
pub(crate) fn property_param(line: &str, name: &str) -> Option<String> {
    let b = line.as_bytes();
    // Parameters run from the first `;` to the first unquoted `:`.
    let mut i = 0;
    while i < b.len() && b[i] != b';' && b[i] != b':' {
        i += 1;
    }
    let mut quote = false;
    let mut end = i;
    while end < b.len() {
        match b[end] {
            b'"' => quote = !quote,
            b':' if !quote => break,
            _ => {}
        }
        end += 1;
    }
    let params = line.get(i..end)?;
    let mut rest = params;
    while let Some(stripped) = rest.strip_prefix(';') {
        let (key, after) = stripped.split_once('=')?;
        let (value, next) = if let Some(q) = after.strip_prefix('"') {
            let close = q.find('"')?;
            (&q[..close], &q[close + 1..])
        } else {
            let stop = after.find([';', ':']).unwrap_or(after.len());
            (&after[..stop], &after[stop..])
        };
        if key.eq_ignore_ascii_case(name) {
            return Some(value.to_string());
        }
        rest = next;
    }
    None
}

#[cfg(feature = "vcard")]
/// `N` property value `family;given;additional;prefix;suffix` as
/// "Given Additional Family".
pub(crate) fn name_from_n(n: &str) -> Option<String> {
    let parts: Vec<&str> = n.split(';').collect();
    let get = |i: usize| parts.get(i).map(|p| p.trim()).unwrap_or("");
    let joined = [get(1), get(2), get(0)]
        .iter()
        .filter(|p| !p.is_empty())
        .copied()
        .collect::<Vec<_>>()
        .join(" ");
    (!joined.is_empty()).then_some(joined)
}
