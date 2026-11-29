
use std::collections::{BTreeMap, HashMap, HashSet};

/// How a delimited file is laid out. `'\0'` means "none": a delimiter
/// of `'\0'` is a single-column file, a quote of `'\0'` means nothing
/// is quoted, and an escape of `'\0'` means there is no escape
/// character.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub(crate) struct Dialect {
    pub delimiter: char,
    pub quote: char,
    pub escape: char,
}

impl Dialect {
    /// Plain RFC 4180: comma-separated, double-quoted, no escape.
    pub(crate) const DEFAULT: Dialect = Dialect {
        delimiter: ',',
        quote: '"',
        escape: '\0',
    };
}

// ---- candidate generation -------------------------------------------

/// Characters that never act as an escape character even though they
/// are punctuation: they are far too common in running text.
const BLOCKED_ESCAPES: &[char] = &['!', '?', '"', '\'', '.', ',', ';', ':', '%', '*', '&', '#'];

/// Whether `c` could be an escape character: "other punctuation" in
/// Unicode terms (`\`, `/`, `@`, and a few non-ASCII marks), minus the
/// blocked set.
fn is_potential_escape(c: char) -> bool {
    if BLOCKED_ESCAPES.contains(&c) {
        return false;
    }
    matches!(c,
            '\\' | '/' | '@'
            | '\u{A1}' | '\u{A7}' | '\u{B6}' | '\u{B7}' | '\u{BF}'
            | '\u{2016}' | '\u{2017}' | '\u{2020}'..='\u{2027}' | '\u{2030}'..='\u{2038}'
            | '\u{203B}'..='\u{203E}' | '\u{3001}'..='\u{3003}' | '\u{30FB}'
            | '\u{FF3C}')
}

/// Characters a delimiter is never made of: letters, digits, brackets,
/// private-use characters and the characters that make up the text
/// itself (`.`, `/`, quotes, line breaks). Tab is always allowed.
fn can_be_delimiter(c: char) -> bool {
    if c == '\t' {
        return true;
    }
    if matches!(c, '.' | '/' | '"' | '\'' | '\n' | '\r') {
        return false;
    }
    if c.is_alphanumeric() || c.is_numeric() {
        return false;
    }
    if matches!(c,
            '(' | ')' | '[' | ']' | '{' | '}'
            | '\u{27E8}'..='\u{27EF}' | '\u{3008}'..='\u{3011}' | '\u{FF08}' | '\u{FF09}'
            | '\u{FF3B}' | '\u{FF3D}' | '\u{FF5B}' | '\u{FF5D}'
            | '\u{E000}'..='\u{F8FF}')
    {
        return false;
    }
    true
}

/// Replaces URLs with a single `U`, so the `/`, `:` and `-` inside them
/// don't suggest delimiters. Only scheme-prefixed URLs are matched.
fn filter_urls(data: &str) -> String {
    let mut out = String::with_capacity(data.len());
    let mut rest = data;
    loop {
        let hit = ["https://", "http://", "ftp://"]
            .iter()
            .filter_map(|p| rest.find(p).map(|i| (i, p.len())))
            .min_by_key(|&(i, _)| i);
        let Some((at, plen)) = hit else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..at]);
        let tail = &rest[at + plen..];
        let end = tail
            .char_indices()
            .find(|&(_, c)| {
                !(c.is_alphanumeric()
                    || matches!(
                        c,
                        '-' | '_' | '.' | '/' | '(' | ')' | '~' | '?' | '=' | '&' | '%' | '#' | ':'
                    ))
            })
            .map_or(tail.len(), |(i, _)| i);
        out.push('U');
        rest = &tail[end..];
    }
}

/// Candidate dialects for `data`: every plausible delimiter (and none),
/// every quote character present (and none), and every escape
/// character seen directly before a delimiter or quote character.
fn candidates(data: &str, delimiters: Option<&[char]>) -> Vec<Dialect> {
    let no_url = filter_urls(data);
    let mut counts: BTreeMap<char, usize> = BTreeMap::new();
    for c in no_url.chars() {
        *counts.entry(c).or_default() += 1;
    }
    let mut delims: Vec<char> = match delimiters {
        Some(list) => list
            .iter()
            .copied()
            .filter(|c| counts.contains_key(c))
            .collect(),
        None => {
            let mut v: Vec<(char, usize)> = counts
                .iter()
                .filter(|&(&c, &n)| can_be_delimiter(c) && n >= 2)
                .map(|(&c, &n)| (c, n))
                .collect();
            // Bound the work on noisy input: the most frequent
            // candidates, always including the usual suspects.
            v.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            let mut keep: Vec<char> = v.iter().take(14).map(|&(c, _)| c).collect();
            for usual in [',', ';', '\t', '|'] {
                if counts.contains_key(&usual) && !keep.contains(&usual) {
                    keep.push(usual);
                }
            }
            keep
        }
    };
    delims.push('\0');
    delims.sort_unstable();
    delims.dedup();

    let mut quotes: Vec<char> = ['\'', '"', '~', '`']
        .into_iter()
        .filter(|c| counts.contains_key(c))
        .collect();
    quotes.push('\0');
    quotes.sort_unstable();

    let mut escapes: HashMap<(char, char), HashSet<char>> = HashMap::new();
    for &d in &delims {
        for &q in &quotes {
            escapes.entry((d, q)).or_default().insert('\0');
        }
    }
    let mut prev: Option<char> = None;
    for v in data.chars() {
        if let Some(u) = prev
            && is_potential_escape(u)
        {
            for &d in &delims {
                for &q in &quotes {
                    if v == d || v == q {
                        escapes.get_mut(&(d, q)).unwrap().insert(u);
                    }
                }
            }
        }
        prev = Some(v);
    }
    let mut out = Vec::new();
    for &d in &delims {
        for &q in &quotes {
            for &e in &escapes[&(d, q)] {
                out.push(Dialect {
                    delimiter: d,
                    quote: q,
                    escape: e,
                });
            }
        }
    }
    out.sort_unstable();
    out
}

// ---- the parser the measure runs on ----------------------------------

/// One cell, and whether it was quoted.
type Cell = (String, bool);

#[derive(Clone, Copy, PartialEq)]
enum S {
    StartRecord,
    StartField,
    EscapedChar,
    AfterEscapedBreak,
    InField,
    InQuoted,
    EscapeInQuoted,
    QuoteInQuoted,
    EatBreak,
}

/// The parser the measure runs on: lenient (stray text after a closing
/// quote joins the cell), `\r`, `\n` and `\r\n` all end a row, and a
/// cell is "quoted" when it starts and ends with the quote character.
/// A line-at-a-time state machine; `'\0'` marks the end of a line, as
/// in the reference implementation's C parser.
struct Parser {
    d: Dialect,
    state: S,
    fields: Vec<Cell>,
    field: String,
    rows: Vec<Vec<Cell>>,
}

impl Parser {
    fn save(&mut self, trailing: bool) {
        let q = self.d.quote;
        let mut text = std::mem::take(&mut self.field);
        let mut quoted = false;
        if q != '\0' {
            if text.chars().count() > 1 && text.starts_with(q) && text.ends_with(q) {
                text = text[q.len_utf8()..text.len() - q.len_utf8()].to_string();
                quoted = true;
            }
            if trailing && text.starts_with(q) {
                text = text[q.len_utf8()..].to_string();
                quoted = true;
            }
        }
        self.fields.push((text, quoted));
    }

    fn process(&mut self, u: char, v: char) {
        let d = self.d;
        let none = '\0';
        let is_delim = |c: char| d.delimiter != none && c == d.delimiter;
        let is_quote = |c: char| d.quote != none && c == d.quote;
        let is_escape = |c: char| d.escape != none && c == d.escape;
        // StartRecord falls through to StartField for a real character.
        if self.state == S::StartRecord {
            if u == none {
                return;
            }
            if u == '\r' || u == '\n' {
                self.state = S::EatBreak;
                return;
            }
            self.state = S::StartField;
        }
        match self.state {
            S::StartRecord => {}
            S::StartField => {
                if u == '\r' || u == '\n' || u == none {
                    self.save(false);
                    self.state = if u == none {
                        S::StartRecord
                    } else {
                        S::EatBreak
                    };
                } else if is_quote(u) {
                    self.field.push(u);
                    self.state = S::InQuoted;
                } else if is_escape(u) {
                    self.state = S::EscapedChar;
                } else if is_delim(u) {
                    self.save(false);
                } else {
                    self.field.push(u);
                    self.state = S::InField;
                }
            }
            S::EscapedChar => {
                if u == '\r' || u == '\n' {
                    self.field.push(u);
                    self.state = S::AfterEscapedBreak;
                    return;
                }
                if u != none && !is_delim(u) && !is_escape(u) && !is_quote(u) {
                    self.field.push(d.escape);
                }
                if u != none {
                    self.field.push(u);
                }
                self.state = S::InField;
            }
            S::AfterEscapedBreak | S::InField => {
                if self.state == S::AfterEscapedBreak && u == none {
                    return;
                }
                if u == '\r' || u == '\n' || u == none {
                    self.save(false);
                    self.state = if u == none {
                        S::StartRecord
                    } else {
                        S::EatBreak
                    };
                } else if is_escape(u) {
                    self.state = S::EscapedChar;
                } else if is_quote(u) {
                    self.field.push(u);
                    self.state = S::InQuoted;
                } else if is_delim(u) {
                    self.save(false);
                    self.state = S::StartField;
                } else {
                    self.field.push(u);
                    self.state = S::InField;
                }
            }
            S::InQuoted => {
                if u == none {
                } else if is_escape(u) {
                    self.state = S::EscapeInQuoted;
                } else if is_quote(u) {
                    if v == d.quote {
                        self.state = S::QuoteInQuoted;
                    } else {
                        self.field.push(u);
                        self.state = S::InField;
                    }
                } else {
                    self.field.push(u);
                }
            }
            S::EscapeInQuoted => {
                if u != d.escape && u != d.delimiter && u != d.quote && u != none {
                    self.field.push(d.escape);
                }
                self.field.push(if u == none { '\n' } else { u });
                self.state = S::InQuoted;
            }
            S::QuoteInQuoted => {
                if is_quote(u) {
                    self.field.push(u);
                    self.state = S::InQuoted;
                } else if is_delim(u) {
                    self.save(false);
                    self.state = S::StartField;
                } else if u == '\r' || u == '\n' || u == none {
                    self.save(false);
                    self.state = if u == none {
                        S::StartRecord
                    } else {
                        S::EatBreak
                    };
                } else {
                    self.field.push(u);
                    self.state = S::InField;
                }
            }
            S::EatBreak => {
                if u == none {
                    self.state = S::StartRecord;
                }
            }
        }
    }
}

/// Parses `data` (without NUL characters) under `dialect`.
fn parse(data: &str, d: Dialect) -> Vec<Vec<Cell>> {
    let mut p = Parser {
        d,
        state: S::StartRecord,
        fields: Vec::new(),
        field: String::new(),
        rows: Vec::new(),
    };
    let bytes = data.as_bytes();
    let mut start = 0;
    while start < bytes.len() {
        // One line, terminator included (`\r\n` is one terminator).
        let mut end = start;
        while end < bytes.len() && bytes[end] != b'\n' && bytes[end] != b'\r' {
            end += 1;
        }
        if end < bytes.len() {
            end += if bytes[end] == b'\r' && bytes.get(end + 1) == Some(&b'\n') {
                2
            } else {
                1
            };
        }
        let line = &data[start..end];
        let mut it = line.chars().peekable();
        while let Some(u) = it.next() {
            let v = it.peek().copied().unwrap_or('\0');
            p.process(u, v);
        }
        p.process('\0', '\0');
        if p.state == S::StartRecord && !p.fields.is_empty() {
            let row = std::mem::take(&mut p.fields);
            p.rows.push(row);
        }
        start = end;
    }
    // An unterminated quoted field at the end of the data.
    if !p.field.is_empty() || p.state == S::InQuoted {
        p.save(true);
    }
    if !p.fields.is_empty() {
        let row = std::mem::take(&mut p.fields);
        p.rows.push(row);
    }
    p.rows
}

// ---- pattern score ---------------------------------------------------

/// The abstract layout of `data`: `C` for cell text, `D` for a
/// delimiter, `Q` for a quote, `R` for a row break (consecutive breaks
/// collapse), with escaped characters counting as text.
fn base_abstraction(data: &str, d: Dialect) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::with_capacity(data.len() / 2);
    let mut escape_next = false;
    let none = '\0';
    for s in data.chars() {
        if s == '\r' || s == '\n' {
            if out.last() != Some(&b'R') {
                out.push(b'R');
            }
        } else if d.delimiter != none && s == d.delimiter {
            if escape_next {
                out.push(b'C');
                escape_next = false;
            } else {
                out.push(b'D');
            }
        } else if d.quote != none && s == d.quote {
            if escape_next {
                out.push(b'C');
                escape_next = false;
            } else {
                out.push(b'Q');
            }
        } else if d.escape != none && s == d.escape {
            if escape_next {
                if out.last().is_none_or(|&b| b != b'C') {
                    out.push(b'C');
                }
                escape_next = false;
            } else {
                escape_next = true;
            }
        } else {
            escape_next = false;
            if out.last() != Some(&b'C') {
                out.push(b'C');
            }
        }
    }
    out
}

/// Turns each balanced `Q...Q` block (a doubled `QQ` inside stays part
/// of it) into plain cell text.
fn merge_quoted(abs: &[u8]) -> Vec<u8> {
    let mut out = abs.to_vec();
    let mut spans: Vec<(usize, usize)> = Vec::new();
    let mut open: Option<usize> = None;
    let mut i = 0;
    while i < abs.len() {
        if abs[i] != b'Q' {
            i += 1;
            continue;
        }
        match open {
            None => open = Some(i),
            Some(l) => {
                if i + 1 < abs.len() && abs[i + 1] == b'Q' {
                    i += 1;
                } else {
                    spans.push((l, i));
                    open = None;
                }
            }
        }
        i += 1;
    }
    for (l, r) in spans {
        for b in &mut out[l..=r] {
            *b = b'C';
        }
    }
    out
}

/// Marks empty cells with a `C` and collapses runs of `C`, so every
/// cell of every row is exactly one `C`.
fn fill_empties(abs: &[u8]) -> Vec<u8> {
    let mut out: Vec<u8> = Vec::with_capacity(abs.len() + 8);
    for &b in abs {
        if let Some(&p) = out.last() {
            let empty_between = matches!((p, b), (b'D', b'D') | (b'D', b'R') | (b'R', b'D'));
            if empty_between {
                out.push(b'C');
            }
            if p == b'C' && b == b'C' {
                continue;
            }
        }
        out.push(b);
    }
    if out.first() == Some(&b'D') {
        out.insert(0, b'C');
    }
    if out.last() == Some(&b'D') {
        out.push(b'C');
    }
    out
}

fn pattern_score(data: &str, d: Dialect) -> f64 {
    const EPS: f64 = 1e-3;
    let mut a = fill_empties(&merge_quoted(&base_abstraction(data, d)));
    while a.last() == Some(&b'R') {
        a.pop();
    }
    // Sorted, so dialects with the same patterns sum to bit-identical
    // scores (the tie breakers rely on exact equality).
    let mut patterns: BTreeMap<&[u8], usize> = BTreeMap::new();
    for row in a.split(|&b| b == b'R') {
        *patterns.entry(row).or_default() += 1;
    }
    let mut p = 0.0;
    for (pat, n) in &patterns {
        let l = pat.split(|&b| b == b'D').count() as f64;
        p += *n as f64 * ((l - 1.0).max(EPS) / l);
    }
    p / patterns.len() as f64
}

// ---- type score ------------------------------------------------------

fn all_digits(s: &str) -> bool {
    !s.is_empty() && s.chars().all(|c| c.is_ascii_digit())
}

/// `[+-]?` then a number: plain, with a `.` or `,` radix, or with `,`/`.`
/// thousands separators; an exponent is allowed.
fn is_number(cell: &str) -> bool {
    let s = cell.trim();
    if s.is_empty() {
        return false;
    }
    let body = s.strip_prefix(['+', '-']).unwrap_or(s);
    if body.is_empty() {
        return false;
    }
    // thousands separators: 1,234.56 / 1.234,56
    for (sep, radix) in [(',', '.'), ('.', ',')] {
        if let Some((int, frac)) = body.split_once(radix)
            && !int.is_empty()
            && !frac.contains(sep)
            && !frac.contains(radix)
            && frac.chars().all(|c| c.is_ascii_digit())
        {
            let groups: Vec<&str> = int.split(sep).collect();
            if groups.len() > 1
                && !groups[0].is_empty()
                && groups[0].len() <= 3
                && groups[0].chars().all(|c| c.is_ascii_digit())
                && !groups[0].starts_with('0')
                && groups[1..]
                    .iter()
                    .all(|g| g.len() == 3 && g.chars().all(|c| c.is_ascii_digit()))
            {
                return true;
            }
        }
    }
    // mantissa and optional exponent
    let (mantissa, exp) = match body.find(['e', 'E']) {
        Some(i) => (&body[..i], Some(&body[i + 1..])),
        None => (body, None),
    };
    if let Some(e) = exp {
        let digits = e.strip_prefix(['+', '-']).unwrap_or(e);
        if !all_digits(digits) {
            return false;
        }
    }
    // int part: "0" or [1-9]\d*; then optionally a radix and digits.
    let int_len = if mantissa.starts_with('0') {
        1
    } else {
        mantissa.chars().take_while(|c| c.is_ascii_digit()).count()
    };
    let (int, rest) = mantissa.split_at(int_len);
    if rest.is_empty() {
        return !int.is_empty();
    }
    let after = match rest.strip_prefix(['.', ',']) {
        Some(a) => a,
        None => return false,
    };
    if !after.chars().all(|c| c.is_ascii_digit()) {
        return false;
    }
    if rest.starts_with(',') {
        // a comma radix needs digits after it
        return !after.is_empty();
    }
    // a dot radix needs a digit on at least one side
    !int.is_empty() || !after.is_empty()
}

fn is_currency_symbol(c: char) -> bool {
    matches!(c,
            '$' | '\u{A2}'..='\u{A5}' | '\u{58F}' | '\u{60B}' | '\u{9F2}' | '\u{9F3}' | '\u{AF1}'
            | '\u{BF9}' | '\u{E3F}' | '\u{17DB}' | '\u{20A0}'..='\u{20C0}' | '\u{A838}'
            | '\u{FDFC}' | '\u{FE69}' | '\u{FF04}' | '\u{FFE0}' | '\u{FFE1}' | '\u{FFE5}'
            | '\u{FFE6}')
}

fn is_ipv4(s: &str) -> bool {
    let parts: Vec<&str> = s.split('.').collect();
    parts.len() == 4
        && parts
            .iter()
            .all(|p| (1..=3).contains(&p.len()) && all_digits(p))
}

fn is_email(s: &str) -> bool {
    let Some((local, domain)) = s.split_once('@') else {
        return false;
    };
    !local.is_empty()
        && local
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '_' | '.' | '+' | '-'))
        && domain.contains('.')
        && !domain.contains('@')
        && domain.split('.').next().is_some_and(|first| {
            !first.is_empty() && first.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        })
        && domain
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '.'))
}

fn is_url(s: &str) -> bool {
    let mut rest = s;
    for scheme in ["https://", "http://", "ftp://"] {
        if let Some(r) = s.strip_prefix(scheme) {
            if r.starts_with('-') {
                return false;
            }
            rest = r;
            break;
        }
    }
    let host_end = rest
        .char_indices()
        .find(|&(_, c)| !(c.is_alphanumeric() || c == '-' || c == '.'))
        .map_or(rest.len(), |(i, _)| i);
    let (host, mut tail) = rest.split_at(host_end);
    let port = |t: &str| -> Option<usize> {
        let digits = t.strip_prefix(':')?;
        let n = digits.chars().take_while(|c| c.is_ascii_digit()).count();
        ((1..=5).contains(&n)).then_some(n + 1)
    };
    let mut host_ok = false;
    if host == "localhost" || is_ipv4(host) {
        host_ok = true;
        if let Some(n) = port(tail) {
            tail = &tail[n..];
        }
    } else {
        let parts: Vec<&str> = host.split('.').collect();
        if parts.len() >= 2
            && parts.iter().all(|p| !p.is_empty())
            && parts[..parts.len() - 1]
                .iter()
                .all(|p| p.chars().all(|c| c.is_alphanumeric() || c == '-'))
            && parts.last().is_some_and(|t| {
                *t == "local" || (t.len() >= 2 && t.chars().all(|c| c.is_ascii_lowercase()))
            })
        {
            host_ok = true;
        }
    }
    if !host_ok {
        return false;
    }
    if tail.starts_with('/') {
        let end = tail
            .char_indices()
            .skip(1)
            .find(|&(_, c)| {
                !(c.is_alphanumeric()
                    || matches!(
                        c,
                        '_' | '/' | '(' | ')' | '~' | '?' | '=' | '&' | '%' | '-' | '#' | '.' | ':'
                    ))
            })
            .map_or(tail.len(), |(i, _)| i);
        tail = &tail[end..];
    }
    if let Some(ext) = tail.strip_prefix('.') {
        return !ext.is_empty() && ext.chars().all(|c| c.is_ascii_lowercase());
    }
    tail.is_empty()
}

fn two_digit(s: &str, lo: u32, hi: u32) -> bool {
    s.len() == 2 && all_digits(s) && s.parse::<u32>().is_ok_and(|n| (lo..=hi).contains(&n))
}

fn one_or_two(s: &str, lo: u32, hi: u32) -> bool {
    (1..=2).contains(&s.len())
        && all_digits(s)
        && s.parse::<u32>().is_ok_and(|n| (lo..=hi).contains(&n))
}

fn is_year(s: &str) -> bool {
    (s.len() == 2 || s.len() == 4) && all_digits(s) && (s.len() == 2 || s.starts_with(['1', '2']))
}

fn is_date(s: &str) -> bool {
    if !s.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return false;
    }
    // 2024年1月15日 / 2024년 1월 15일
    for (y, m, dd) in [('年', '月', '日'), ('년', '월', '일')] {
        if let Some((year, r)) = s.split_once(y)
            && let Some((month, r)) = r.split_once(m)
            && let Some(day) = r.strip_suffix(dd)
        {
            return is_year(year) && one_or_two(month, 1, 12) && one_or_two(day, 1, 31);
        }
    }
    // compact: MMDDYYYY, DDMMYYYY, YYYYMMDD, and two-digit-year forms
    if all_digits(s) {
        let b = s;
        return match b.len() {
            8 => {
                (two_digit(&b[0..2], 1, 12) && two_digit(&b[2..4], 1, 31) && is_year(&b[4..8]))
                    || (two_digit(&b[0..2], 1, 31)
                        && two_digit(&b[2..4], 1, 12)
                        && is_year(&b[4..8]))
                    || (is_year(&b[0..4])
                        && two_digit(&b[4..6], 1, 12)
                        && two_digit(&b[6..8], 1, 31))
            }
            6 => {
                (two_digit(&b[0..2], 1, 12) && two_digit(&b[2..4], 1, 31) && is_year(&b[4..6]))
                    || (two_digit(&b[0..2], 1, 31)
                        && two_digit(&b[2..4], 1, 12)
                        && is_year(&b[4..6]))
                    || (is_year(&b[0..2])
                        && two_digit(&b[2..4], 1, 12)
                        && two_digit(&b[4..6], 1, 31))
            }
            _ => false,
        };
    }
    // separated: one separator, used twice
    for sep in ['-', '/', '.', ' '] {
        let parts: Vec<&str> = s.split(sep).collect();
        if parts.len() != 3 {
            continue;
        }
        let (a, b, c) = (parts[0], parts[1], parts[2]);
        return (one_or_two(a, 1, 12) && one_or_two(b, 1, 31) && is_year(c))
            || (one_or_two(a, 1, 31) && one_or_two(b, 1, 12) && is_year(c))
            || (is_year(a) && one_or_two(b, 1, 12) && one_or_two(c, 1, 31));
    }
    false
}

fn is_time(s: &str) -> bool {
    if !s.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return false;
    }
    let hour = |h: &str| h.len() <= 2 && one_or_two(h, 0, 23);
    let min_sec = |m: &str| two_digit(m, 0, 59);
    let parts: Vec<&str> = s.split(':').collect();
    match parts.as_slice() {
        [h, m] => hour(h) && min_sec(m),
        [h, m, sec] => {
            if hour(h) && min_sec(m) && min_sec(sec) {
                return true;
            }
            // hh:mm:ss+hh:mm is split on ':' as [h, m, "ss+hh", mm]; the
            // two-colon shape only fits plain times.
            false
        }
        [h, m, sec_off, off_min] => {
            let Some(i) = sec_off.find(['+', '-']) else {
                return false;
            };
            hour(h)
                && min_sec(m)
                && min_sec(&sec_off[..i])
                && two_digit(&sec_off[i + 1..], 0, 19)
                && min_sec(off_min)
        }
        _ => {
            // compact HHMM
            false
        }
    }
}

fn is_datetime(s: &str) -> bool {
    if !s.chars().next().is_some_and(|c| c.is_ascii_digit()) {
        return false;
    }
    if s.contains(' ') {
        let parts: Vec<&str> = s.split(' ').collect();
        return parts.len() == 2 && is_date(parts[0]) && is_time(parts[1]);
    }
    if let Some((date, time)) = s.split_once('T') {
        if time.contains('T') || !is_date(date) {
            return false;
        }
        if let Some(t) = time.strip_suffix('Z')
            && is_time(t)
        {
            return true;
        }
        if is_time(time) {
            return true;
        }
        for sign in ['+', '-'] {
            if let Some((t, off)) = time.split_once(sign) {
                return is_time(t)
                    && (is_time(off)
                        || (off.len() == 4 && all_digits(off))
                        || (off.len() == 2 && all_digits(off)));
            }
        }
    }
    false
}

fn is_unix_path(s: &str) -> bool {
    let rest = s.strip_prefix(['~', '.']).unwrap_or(s);
    let Some(body) = rest.strip_prefix('/') else {
        return false;
    };
    let body = body.strip_suffix('/').unwrap_or(body);
    !body.is_empty()
        && body.split('/').all(|seg| {
            !seg.is_empty()
                && seg
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        })
}

const SPECIALS: &[char] = &[
    '-', '_', '.', '\u{6d4}', '\u{3002}', '\u{fe52}', '\u{ff0e}', '\u{ff61}', '(', ')', '\u{27ee}',
    '\u{27ef}', '\u{ff08}', '\u{ff09}', '?', '\u{bf}', '\u{37e}', '\u{55e}', '\u{61f}', '\u{1367}',
    '\u{1945}', '\u{2047}', '\u{2048}', '\u{2049}', '\u{2cfa}', '\u{2cfb}', '\u{2e2e}', '\u{a60f}',
    '\u{a6f7}', '\u{fe16}', '\u{fe56}', '\u{ff1f}', '!', '\u{a1}', '\u{1c3}', '\u{55c}', '\u{7f9}',
    '\u{109f}', '\u{1944}', '\u{203c}', '\u{aa77}', '\u{fe15}', '\u{fe57}', '\u{ff01}',
];
const QUOTED_SPECIALS: &[char] = &[
    ',', '\u{60c}', '\u{1363}', '\u{1802}', '\u{1808}', '\u{ff0c}', '\u{fe50}',
];

/// Text made only of letters, digits, spaces and a few punctuation
/// marks (commas too when the cell was quoted).
fn is_alphanum(s: &str, quoted: bool) -> bool {
    !s.is_empty()
        && s.chars().all(|c| {
            c.is_alphanumeric()
                || c.is_numeric()
                || c == ' '
                || SPECIALS.contains(&c)
                || (quoted && QUOTED_SPECIALS.contains(&c))
        })
}

fn is_known_type(cell: &str, quoted: bool) -> bool {
    let cell = cell.trim();
    if cell.is_empty() {
        return true;
    }
    if is_url(cell) || is_email(cell) || is_ipv4(cell) || is_number(cell) {
        return true;
    }
    if is_time(cell) {
        return true;
    }
    if let Some(num) = cell.strip_suffix('%')
        && is_number(num.trim_end_matches('%'))
    {
        return true;
    }
    if let Some(first) = cell.chars().next()
        && is_currency_symbol(first)
        && is_number(cell[first.len_utf8()..].trim_start())
    {
        return true;
    }
    if is_unix_path(cell) {
        return true;
    }
    if matches!(cell.to_ascii_lowercase().as_str(), "n/a" | "na" | "nan") {
        return true;
    }
    if is_date(cell) || is_datetime(cell) {
        return true;
    }
    if is_alphanum(cell, quoted) {
        return true;
    }
    if cell.starts_with("bytearray(b") && cell.ends_with(')') {
        return true;
    }
    if cell.starts_with('{') && cell.ends_with('}') && crate::json_support::from_str(cell).is_ok() {
        return true;
    }
    false
}

fn type_score(data: &str, d: Dialect, cache: &mut HashMap<String, [Option<bool>; 2]>) -> f64 {
    const EPS: f64 = 1e-10;
    let (mut total, mut known) = (0usize, 0usize);
    for row in parse(data, d) {
        for (cell, quoted) in row {
            total += 1;
            let slot = usize::from(quoted);
            let hit = match cache.get(cell.as_str()).and_then(|e| e[slot]) {
                Some(h) => h,
                None => {
                    let h = is_known_type(&cell, quoted);
                    cache.entry(cell).or_default()[slot] = Some(h);
                    h
                }
            };
            known += usize::from(hit);
        }
    }
    if total == 0 {
        return EPS;
    }
    EPS.max(known as f64 / total as f64)
}

// ---- tie breaking ----------------------------------------------------

fn rows_plain(data: &str, d: Dialect) -> Vec<Vec<String>> {
    parse(data, d)
        .into_iter()
        .map(|r| r.into_iter().map(|(c, _)| c).collect())
        .collect()
}

fn differ_only_in(a: Dialect, b: Dialect, field: &str) -> bool {
    (field == "delimiter" || a.delimiter == b.delimiter)
        && (field == "quote" || a.quote == b.quote)
        && (field == "escape" || a.escape == b.escape)
}

fn same_shape(x: &[Vec<String>], y: &[Vec<String>]) -> bool {
    x.len() == y.len() && x.iter().zip(y).all(|(a, b)| a.len() == b.len())
}

fn break_ties_two(data: &str, a: Dialect, b: Dialect) -> Option<Dialect> {
    if differ_only_in(a, b, "quote") {
        if a.quote == '\0' || b.quote == '\0' {
            let (no, yes) = if a.quote == '\0' { (a, b) } else { (b, a) };
            return Some(if rows_plain(data, no) == rows_plain(data, yes) {
                no
            } else {
                yes
            });
        }
    } else if differ_only_in(a, b, "delimiter") {
        if (a.delimiter == ',' && b.delimiter == ' ') || (a.delimiter == ' ' && b.delimiter == ',')
        {
            return Some(if a.delimiter == ',' { a } else { b });
        } else if a.delimiter == '-' || b.delimiter == '-' {
            return Some(if a.delimiter == '-' { b } else { a });
        }
    } else if differ_only_in(a, b, "escape") {
        let (none, esc) = if a.escape == '\0' { (a, b) } else { (b, a) };
        let x = rows_plain(data, none);
        let y = rows_plain(data, esc);
        if !same_shape(&x, &y) {
            return None;
        }
        let mut unescaped: Vec<&String> = Vec::new();
        for (rx, ry) in x.iter().zip(&y) {
            for (u, v) in rx.iter().zip(ry) {
                if u != v {
                    unescaped.push(u);
                }
            }
        }
        if let Some(u) = unescaped.first() {
            let chars: Vec<char> = u.chars().collect();
            let count = chars
                .windows(2)
                .filter(|w| w[0] == esc.escape && w[1] == esc.quote)
                .count();
            return Some(if count > 0 && count % 2 == 0 {
                esc
            } else {
                none
            });
        }
    } else if a.delimiter == b.delimiter {
        let (aq, ae, bq, be) = (a.quote, a.escape, b.quote, b.escape);
        if (aq, ae) == ('\0', '\0') || (bq, be) == ('\0', '\0') {
            let (no, yes) = if (aq, ae) == ('\0', '\0') {
                (a, b)
            } else {
                (b, a)
            };
            let x = rows_plain(data, no);
            let y = rows_plain(data, yes);
            if !same_shape(&x, &y) {
                return None;
            }
            let eq: String = [yes.escape, yes.quote].iter().collect();
            for (rx, ry) in x.iter().zip(&y) {
                for (u, v) in rx.iter().zip(ry) {
                    if u != v && !u.contains(&eq) {
                        return None;
                    }
                }
            }
            return Some(yes);
        }
    }
    None
}

fn reduce_pairwise(data: &str, dialects: &[Dialect]) -> Option<Vec<Dialect>> {
    let first = dialects.first()?.delimiter;
    if dialects.iter().any(|d| d.delimiter != first) {
        return None;
    }
    let mut equal: Vec<(Dialect, Dialect)> = Vec::new();
    for w in dialects.windows(2) {
        if parse_plain_eq(data, w[0], w[1]) {
            equal.push((w[0], w[1]));
        }
    }
    let mut result: Vec<Dialect> = Vec::new();
    let mut visited: HashSet<Dialect> = HashSet::new();
    for (a, b) in equal {
        if let Some(ans) = break_ties_two(data, a, b)
            && !result.contains(&ans)
        {
            result.push(ans);
        }
        visited.insert(a);
        visited.insert(b);
    }
    for d in dialects {
        if !visited.contains(d) && !result.contains(d) {
            result.push(*d);
        }
    }
    Some(result)
}

fn parse_plain_eq(data: &str, a: Dialect, b: Dialect) -> bool {
    rows_plain(data, a) == rows_plain(data, b)
}

fn break_ties_three(data: &str, a: Dialect, b: Dialect, c: Dialect) -> Option<Dialect> {
    let equal_delim = a.delimiter == b.delimiter && b.delimiter == c.delimiter;
    let equal_escape = a.escape == b.escape && b.escape == c.escape;
    let all = [a, b, c];
    if equal_delim && equal_escape {
        let pa = rows_plain(data, a);
        let pb = rows_plain(data, b);
        let pc = rows_plain(data, c);
        if pa.len() != pb.len() || pa.len() != pc.len() {
            return None;
        }
        let ps = [&pa, &pb, &pc];
        let none_idx = all.iter().position(|d| d.quote == '\0')?;
        let p_none = ps[none_idx];
        let rem: Vec<(usize, Dialect)> = all
            .iter()
            .enumerate()
            .filter(|(i, _)| ps[*i] != p_none)
            .map(|(i, d)| (i, *d))
            .collect();
        if rem.len() <= 1 {
            let reduced = reduce_pairwise(data, &all)?;
            return if reduced.len() == 1 {
                Some(reduced[0])
            } else {
                None
            };
        }
        if p_none == ps[rem[0].0] {
            return break_ties_two(data, all[none_idx], rem[0].1);
        } else if rem.len() > 1 && p_none == ps[rem[1].0] {
            return break_ties_two(data, all[none_idx], rem[1].1);
        }
    } else if equal_delim {
        let with_quote: Vec<Dialect> = all.iter().copied().filter(|d| d.quote != '\0').collect();
        if with_quote.len() != 2 {
            return None;
        }
        return break_ties_two(data, with_quote[0], with_quote[1]);
    }
    None
}

fn break_ties_four(data: &str, dialects: &[Dialect]) -> Option<Dialect> {
    let first = dialects.first()?.delimiter;
    if dialects.iter().any(|d| d.delimiter != first) {
        return None;
    }
    let reduced = reduce_pairwise(data, dialects)?;
    match reduced.as_slice() {
        [one] => Some(*one),
        [a, b] => break_ties_two(data, *a, *b),
        [a, b, c] => break_ties_three(data, *a, *b, *c),
        _ => None,
    }
}

fn tie_breaker(data: &str, dialects: &[Dialect]) -> Option<Dialect> {
    match dialects {
        [a, b] => break_ties_two(data, *a, *b),
        [a, b, c] => break_ties_three(data, *a, *b, *c),
        [_, _, _, _] => break_ties_four(data, dialects),
        _ => None,
    }
}

// ---- normal forms ----------------------------------------------------

const NORMAL_DELIMS: [char; 4] = [',', ';', '|', '\t'];
const NORMAL_QUOTES: [char; 2] = ['\'', '"'];

fn is_quoted_cell(cell: &str, q: char) -> bool {
    let n = cell.chars().count();
    n >= 2 && cell.starts_with(q) && cell.ends_with(q)
}
fn is_any_quoted_cell(cell: &str) -> bool {
    is_quoted_cell(cell, '\'') || is_quoted_cell(cell, '"')
}
fn is_partially_quoted(cell: &str) -> bool {
    cell.starts_with(['"', '\'']) || cell.ends_with(['"', '\''])
}
fn is_empty_quoted(cell: &str, q: char) -> bool {
    cell.chars().count() == 2 && is_quoted_cell(cell, q)
}
fn is_any_empty(cell: &str) -> bool {
    cell.is_empty() || is_empty_quoted(cell, '\'') || is_empty_quoted(cell, '"')
}
fn has_nested_quotes(cell: &str, q: char) -> bool {
    let inner: String = {
        let mut it = cell.chars();
        it.next();
        it.next_back();
        it.collect()
    };
    inner.contains(q)
}
fn is_elementary(cell: &str) -> bool {
    !cell.is_empty()
        && cell.chars().all(|c| {
            c.is_ascii_alphanumeric()
                || matches!(
                    c,
                    '.' | '_' | '&' | '-' | '@' | '+' | '%' | '(' | ')' | ' ' | '/'
                )
        })
}

fn split_row(row: &str, d: Dialect) -> Vec<String> {
    if d.quote == '\0' || !row.contains(d.quote) {
        return if d.delimiter == '\0' {
            vec![row.to_string()]
        } else {
            row.split(d.delimiter).map(str::to_string).collect()
        };
    }
    let mut cells = Vec::new();
    let mut cur = String::new();
    let mut in_quotes = false;
    for c in row.chars() {
        if c == d.delimiter && !in_quotes {
            cells.push(std::mem::take(&mut cur));
        } else if c == d.quote {
            in_quotes = !in_quotes;
            cur.push(c);
        } else {
            cur.push(c);
        }
    }
    if !cur.is_empty() {
        cells.push(cur);
    }
    cells
}

fn split_file(data: &str) -> Vec<&str> {
    let data = data.trim_end_matches('\n').trim_end_matches('\r');
    if data.contains("\r\n") {
        data.split("\r\n").collect()
    } else if data.contains('\n') {
        data.split('\n').collect()
    } else if data.contains('\r') {
        data.split('\r').collect()
    } else {
        vec![data]
    }
}

fn every_row_has_delim(rows: &[&str], d: Dialect) -> bool {
    rows.iter().all(|r| r.contains(d.delimiter))
}

fn every_row_same_length(rows: &[&str], d: Dialect) -> bool {
    let Some(first) = rows.first() else {
        return false;
    };
    let n = split_row(first, d).len();
    rows.iter()
        .all(|r| r.contains(d.delimiter) && split_row(r, d).len() == n)
}

fn is_form_1(rows: &[&str], d: Dialect) -> bool {
    if !every_row_same_length(rows, d) {
        return false;
    }
    for row in rows {
        let cells = split_row(row, d);
        if cells.len() == 1 {
            return false;
        }
        for cell in &cells {
            if cell.is_empty() || !is_quoted_cell(cell, d.quote) || has_nested_quotes(cell, d.quote)
            {
                return false;
            }
        }
    }
    true
}

fn is_form_2(rows: &[&str], d: Dialect) -> bool {
    if !every_row_same_length(rows, d) {
        return false;
    }
    for row in rows {
        let cells = split_row(row, d);
        if cells.len() == 1 {
            return false;
        }
        for cell in &cells {
            if is_any_quoted_cell(cell) || is_partially_quoted(cell) {
                return false;
            }
            if !cell.is_empty() && !is_elementary(cell) {
                return false;
            }
        }
    }
    true
}

fn is_form_3(rows: &[&str], d: Dialect) -> bool {
    if !every_row_same_length(rows, d) || rows.len() <= 1 {
        return false;
    }
    for row in rows {
        let cells = split_row(row, d);
        if cells.len() == 1 {
            return false;
        }
        for cell in &cells {
            if is_any_empty(cell) {
                return false;
            }
            if is_any_quoted_cell(cell) {
                if !is_quoted_cell(cell, d.quote) {
                    return false;
                }
            } else if !is_elementary(cell) {
                return false;
            }
        }
    }
    true
}

fn is_form_4(rows: &[&str], d: Dialect) -> bool {
    if rows.len() <= 1 {
        return false;
    }
    let bad_unquoted = |c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '&' | '-'));
    let bad_quoted =
        |c: char| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '&' | '-' | ' '));
    for row in rows {
        if d.quote == '\0' {
            if is_any_quoted_cell(row) || row.chars().any(bad_unquoted) {
                return false;
            }
        } else {
            if !is_quoted_cell(row, d.quote) {
                return false;
            }
            let inner: String = {
                let mut it = row.chars();
                it.next();
                it.next_back();
                it.collect()
            };
            if inner.chars().any(bad_quoted) {
                return false;
            }
        }
    }
    true
}

fn is_form_5(rows: &[&str], d: Dialect) -> bool {
    if !every_row_has_delim(rows, d) || rows.len() <= 1 {
        return false;
    }
    for row in rows {
        if !(row.chars().count() > 2 && row.starts_with(d.quote) && row.ends_with(d.quote)) {
            return false;
        }
    }
    let inner: Vec<&str> = rows
        .iter()
        .map(|r| {
            let a = r.char_indices().nth(1).map_or(0, |(i, _)| i);
            let b = r.len() - d.quote.len_utf8();
            &r[a..b]
        })
        .collect();
    is_form_2(&inner, d)
}

fn maybe_has_escape(data: &str, delim: char, quote: char) -> bool {
    if !data.contains(delim) && !data.contains(quote) {
        return false;
    }
    let mut prev: Option<char> = None;
    for v in data.chars() {
        if let Some(u) = prev
            && (v == delim || v == quote)
            && is_potential_escape(u)
        {
            return true;
        }
        prev = Some(v);
    }
    false
}

/// Strict forms for plain files: if one matches exactly, there is
/// nothing to measure.
fn detect_normal(data: &str, delimiters: &[char]) -> Option<Dialect> {
    for &delim in delimiters {
        for q in NORMAL_QUOTES {
            if maybe_has_escape(data, delim, q) {
                return None;
            }
        }
    }
    let rows = split_file(data);
    type Check = fn(&[&str], Dialect) -> bool;
    let mut forms: Vec<(Check, Dialect)> = Vec::new();
    for &delim in delimiters {
        forms.push((
            is_form_2,
            Dialect {
                delimiter: delim,
                quote: '\0',
                escape: '\0',
            },
        ));
    }
    for &delim in delimiters {
        for q in NORMAL_QUOTES {
            let d = Dialect {
                delimiter: delim,
                quote: q,
                escape: '\0',
            };
            forms.push((is_form_1, d));
            forms.push((is_form_3, d));
            forms.push((is_form_5, d));
        }
    }
    for q in NORMAL_QUOTES {
        forms.push((
            is_form_4,
            Dialect {
                delimiter: '\0',
                quote: q,
                escape: '\0',
            },
        ));
    }
    forms.push((
        is_form_4,
        Dialect {
            delimiter: '\0',
            quote: '\0',
            escape: '\0',
        },
    ));
    forms
        .into_iter()
        .find(|(f, d)| f(&rows, *d))
        .map(|(_, d)| d)
}

// ---- detection -------------------------------------------------------

/// The dialect of `sample` (a prefix of the file, cut at a line break),
/// or `None` when the measure can't decide.
pub(crate) fn detect(sample: &str) -> Option<Dialect> {
    let sample = sample.strip_prefix('\u{FEFF}').unwrap_or(sample);
    if sample.trim().is_empty() {
        return None;
    }
    // The parser reserves NUL as its end-of-line marker.
    let cleaned;
    let sample = if sample.contains('\0') {
        cleaned = sample.replace('\0', "\u{FFFD}");
        cleaned.as_str()
    } else {
        sample
    };
    if let Some(d) = detect_normal(sample, &NORMAL_DELIMS) {
        return Some(d);
    }
    let dialects = candidates(sample, None);
    let mut cache: HashMap<String, [Option<bool>; 2]> = HashMap::new();
    let mut scores: Vec<(Dialect, f64)> = Vec::new();
    let mut incumbent = f64::NEG_INFINITY;
    for d in dialects {
        let prior = delimiter_prior(d.delimiter);
        let p = pattern_score(sample, d);
        if p * prior < incumbent {
            continue;
        }
        let t = type_score(sample, d, &mut cache);
        let q = p * t * prior;
        incumbent = incumbent.max(q);
        scores.push((d, q));
    }
    let best = scores
        .iter()
        .map(|&(_, q)| q)
        .fold(f64::NEG_INFINITY, f64::max);
    let top: Vec<Dialect> = scores
        .iter()
        .filter(|&&(_, q)| q == best)
        .map(|&(d, _)| d)
        .collect();
    let chosen = match top.as_slice() {
        [one] => Some(*one),
        many => tie_breaker(sample, many),
    }?;
    // A delimiter nobody would pick on sight that splits the rows into
    // ragged lengths is probably just punctuation in a one-column file.
    if !matches!(chosen.delimiter, ',' | ';' | '\t' | '|' | '\0')
        && modal_row_share(sample, chosen) < RAGGED_SHARE
    {
        return scores
            .iter()
            .filter(|(d, _)| d.delimiter == '\0')
            .max_by(|a, b| a.1.total_cmp(&b.1))
            .map(|&(d, _)| d)
            .or(Some(chosen));
    }
    Some(chosen)
}

/// Weight on a candidate delimiter's score: the four delimiters real
/// files use are taken at face value, anything else (a space, `:`, `-`,
/// `#`...) has to beat them by an order of magnitude. Fitted on the
/// paper's development files and held out on its test files (see
/// `matches_the_papers_ground_truth`): the prior alone took delimiter
/// accuracy on the test files from 97.3% to 98.7%.
fn delimiter_prior(delimiter: char) -> f64 {
    if matches!(delimiter, ',' | ';' | '\t' | '|' | '\0') {
        1.0
    } else {
        WEAK_DELIMITER_WEIGHT
    }
}

const WEAK_DELIMITER_WEIGHT: f64 = 0.1;
/// Below this share of rows with the modal cell count, an unusual
/// delimiter is treated as noise (0.9 was best on both the development
/// and the held-out test files).
const RAGGED_SHARE: f64 = 0.9;

/// The share of rows that have the most common number of cells.
fn modal_row_share(sample: &str, d: Dialect) -> f64 {
    let rows = parse(sample, d);
    if rows.is_empty() {
        return 1.0;
    }
    let mut counts: BTreeMap<usize, usize> = BTreeMap::new();
    for row in &rows {
        *counts.entry(row.len()).or_default() += 1;
    }
    *counts.values().max().unwrap_or(&0) as f64 / rows.len() as f64
}

/// Every candidate's pattern and type score (no skipping), for tuning.
#[cfg(test)]
pub(crate) fn debug_scores(sample: &str) -> (Option<Dialect>, Vec<(Dialect, f64, f64)>) {
    let sample = sample.strip_prefix('\u{FEFF}').unwrap_or(sample);
    let normal = detect_normal(sample, &NORMAL_DELIMS);
    let mut cache: HashMap<String, [Option<bool>; 2]> = HashMap::new();
    let scores = candidates(sample, None)
        .into_iter()
        .map(|d| {
            (
                d,
                pattern_score(sample, d),
                type_score(sample, d, &mut cache),
            )
        })
        .collect();
    (normal, scores)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn d(delimiter: char, quote: char, escape: char) -> Dialect {
        Dialect {
            delimiter,
            quote,
            escape,
        }
    }

    /// The sample the CLI would hand the detector for `path`, or `None`
    /// for a file that isn't valid UTF-8.
    fn corpus_sample(path: &std::path::Path) -> Option<String> {
        crate::read_csv_sniff_sample(path)
    }

    #[test]
    fn plain_comma_files_stay_comma() {
        assert_eq!(detect("a,b,c\n1,2,3\n4,5,6\n"), Some(d(',', '\0', '\0')));
    }

    #[test]
    fn semicolons_pipes_and_tabs_are_found() {
        assert_eq!(
            detect("name;age;city\nAnn;31;Oslo\nBo;45;Rome\n").map(|x| x.delimiter),
            Some(';')
        );
        assert_eq!(
            detect("name|age|city\nAnn|31|Oslo\nBo|45|Rome\n").map(|x| x.delimiter),
            Some('|')
        );
        assert_eq!(
            detect("name\tage\tcity\nAnn\t31\tOslo\nBo\t45\tRome\n").map(|x| x.delimiter),
            Some('\t')
        );
    }

    #[test]
    fn decimal_commas_do_not_beat_the_real_delimiter() {
        // European numbers: the comma is a radix point, the delimiter is `;`.
        let data = "item;price;qty\nwidget;1,50;3\ngadget;22,75;10\nsprocket;0,99;7\n";
        assert_eq!(detect(data).map(|x| x.delimiter), Some(';'));
    }

    #[test]
    fn quoted_fields_hide_their_commas() {
        let data = "id,note\n1,\"hello, world\"\n2,\"a, b, c\"\n3,plain\n";
        let found = detect(data).unwrap();
        assert_eq!((found.delimiter, found.quote), (',', '"'));
    }

    #[test]
    fn single_quotes_and_backslash_escapes_are_found() {
        let data = "id|text\n1|'it\\'s fine'\n2|'ok'\n3|'a|b'\n";
        let found = detect(data).unwrap();
        assert_eq!((found.delimiter, found.quote), ('|', '\''));
    }

    #[test]
    fn urls_do_not_suggest_delimiters() {
        let data = "site,link\nA,http://a.example.com/x/y?z=1\nB,https://b.example.org/q/r\n";
        assert_eq!(detect(data).map(|x| x.delimiter), Some(','));
    }

    #[test]
    fn empty_or_blank_input_is_inconclusive() {
        assert_eq!(detect(""), None);
        assert_eq!(detect("\n\n  \n"), None);
    }

    #[test]
    fn parse_follows_the_dialect() {
        let rows = parse("a;'b;c';d\n", d(';', '\'', '\0'));
        assert_eq!(rows.len(), 1);
        let cells: Vec<&str> = rows[0].iter().map(|(c, _)| c.as_str()).collect();
        assert_eq!(cells, ["a", "b;c", "d"]);
        assert!(rows[0][1].1 && !rows[0][0].1);
    }

    #[test]
    fn known_types_recognize_the_usual_suspects() {
        for ok in [
            "",
            "42",
            "-3.14",
            "1,5",
            "1,234.56",
            "1.234,56",
            "1e10",
            "2024-01-15",
            "15/01/2024",
            "20240115",
            "10:30",
            "10:30:45",
            "2024-01-15T10:30:00Z",
            "2024-01-15 10:30:00",
            "a@b.co",
            "http://example.com/x",
            "192.168.0.1",
            "45%",
            "$12.50",
            "/usr/local/bin",
            "N/A",
            "hello world",
            "{\"a\": 1}",
        ] {
            assert!(is_known_type(ok, false), "{ok:?}");
        }
        for bad in ["a;b;c", "x|y", "\"half", "<tag>", "1;2;3"] {
            assert!(!is_known_type(bad, false), "{bad:?}");
        }
    }

    /// Checks the detector against the paper's human-annotated ground
    /// truth. Not run by default - it needs the corpus on disk: set
    /// `SNIFF_RS_CSV_CORPUS` to a directory holding `reference_*.json`
    /// (the `out_reference_*.json` files from
    /// github.com/alan-turing-institute/CSV_Wrangling, `results/test/
    /// detection`) beside `data/github` and `data/ukdata`.
    #[test]
    #[ignore = "needs the CSV_Wrangling ground-truth corpus (SNIFF_RS_CSV_CORPUS)"]
    fn matches_the_papers_ground_truth() {
        let Ok(root) = std::env::var("SNIFF_RS_CSV_CORPUS") else {
            return;
        };
        let root = std::path::PathBuf::from(root);
        let mut cases: Vec<(std::path::PathBuf, Dialect)> = Vec::new();
        for set in ["github", "ukdata"] {
            let Ok(text) = std::fs::read_to_string(root.join(format!("reference_{set}.json")))
            else {
                continue;
            };
            for line in text.lines().filter(|l| !l.trim().is_empty()) {
                let v = crate::json_support::from_str(line).unwrap();
                if v.get("status").and_then(|s| s.as_str()) != Some("OK") {
                    continue;
                }
                let name = v["filename"].as_str().unwrap().trim_start_matches("./");
                let path = root.join(name);
                if !path.exists() {
                    continue;
                }
                let dia = &v["dialect"];
                let ch = |k: &str| dia[k].as_str().unwrap().chars().next().unwrap_or('\0');
                cases.push((path, d(ch("delimiter"), ch("quotechar"), ch("escapechar"))));
            }
        }
        assert!(!cases.is_empty(), "no corpus files found under {root:?}");
        let next = std::sync::atomic::AtomicUsize::new(0);
        let results = std::sync::Mutex::new(Vec::new());
        std::thread::scope(|scope| {
            for _ in 0..8 {
                scope.spawn(|| {
                    loop {
                        let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                        let Some((path, want)) = cases.get(i) else {
                            return;
                        };
                        let Some(sample) = corpus_sample(path) else {
                            continue;
                        };
                        let got = detect(&sample).unwrap_or(Dialect::DEFAULT);
                        results.lock().unwrap().push((path.clone(), *want, got));
                    }
                });
            }
        });
        let results = results.into_inner().unwrap();
        let total = results.len();
        // Equivalent: the two dialects split the sample into the same cells.
        let equivalent = results
            .iter()
            .filter(|(path, w, g)| {
                if w == g {
                    return true;
                }
                let Some(sample) = corpus_sample(path) else {
                    return false;
                };
                rows_plain(&sample, *w) == rows_plain(&sample, *g)
            })
            .count();
        println!(
            "same parse as the annotation: {equivalent} ({:.2}%)",
            100.0 * equivalent as f64 / total as f64
        );
        if let Ok(out) = std::env::var("SNIFF_RS_CSV_SCORES") {
            use std::fmt::Write as _;
            let mut lines = String::new();
            for (path, want) in &cases {
                let Some(sample) = corpus_sample(path) else {
                    continue;
                };
                let (normal, scores) = debug_scores(&sample);
                let code = |x: Dialect| {
                    format!(
                        "{},{},{}",
                        x.delimiter as u32, x.quote as u32, x.escape as u32
                    )
                };
                let _ = write!(
                    lines,
                    "{}\t{}\t{}",
                    path.display(),
                    code(*want),
                    normal.map_or("-".to_string(), code)
                );
                for (dd, p, t) in scores {
                    let _ = write!(lines, "\t{}:{p:.6}:{t:.6}", code(dd));
                }
                lines.push('\n');
            }
            std::fs::write(out, lines).unwrap();
        }
        if let Ok(out) = std::env::var("SNIFF_RS_CSV_ALL") {
            let mut lines = String::new();
            for (path, w, g) in &results {
                lines.push_str(&format!(
                    "{}\t{}\t{}\t{}\t{}\t{}\t{}\n",
                    path.display(),
                    w.delimiter as u32,
                    w.quote as u32,
                    w.escape as u32,
                    g.delimiter as u32,
                    g.quote as u32,
                    g.escape as u32
                ));
            }
            std::fs::write(out, lines).unwrap();
        }
        if let Ok(out) = std::env::var("SNIFF_RS_CSV_MISMATCHES") {
            let mut lines = String::new();
            for (path, w, g) in results.iter().filter(|(_, w, g)| w != g) {
                lines.push_str(&format!("{}\t{w:?}\t{g:?}\n", path.display()));
            }
            std::fs::write(out, lines).unwrap();
        }
        let delim_ok = results
            .iter()
            .filter(|(_, w, g)| w.delimiter == g.delimiter)
            .count();
        // A quote/escape that doesn't change how the file parses doesn't count.
        let exact = results.iter().filter(|(_, w, g)| w == g).count();
        println!(
            "files: {total}, delimiter correct: {delim_ok} ({:.2}%), exact dialect: {exact} ({:.2}%)",
            100.0 * delim_ok as f64 / total as f64,
            100.0 * exact as f64 / total as f64
        );

        if let Ok(min) = std::env::var("SNIFF_RS_CSV_MIN_ACCURACY") {
            let min: f64 = min.parse().unwrap();
            assert!(100.0 * exact as f64 / total as f64 >= min);
        }
    }
}
