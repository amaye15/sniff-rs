use std::collections::VecDeque;

#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct CodeFacts {
    pub(crate) language: String,
    pub(crate) imports: Vec<Import>,
    pub(crate) accesses: Vec<Access>,
    pub(crate) sql: Vec<SqlRef>,
    /// Words in its SQL that could be column names (lower-cased, no
    /// keywords, functions, qualifiers or the tables it names): matched
    /// against the columns of the tables it reads.
    pub(crate) columns: Vec<String>,
}

/// A module a file imports. Python: `module` is dotted, `dots` its
/// leading dots (relative), `names` what a `from` import takes from it.
/// Elsewhere `module` is the path or package as written.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Import {
    pub(crate) module: String,
    pub(crate) names: Vec<String>,
    pub(crate) dots: usize,
    /// Named by a call (`importlib.import_module("m")`, `require("m")`)
    /// and not by an import statement.
    pub(crate) dynamic: bool,
}

/// A file path a call reads or writes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct Access {
    pub(crate) path: String,
    pub(crate) write: bool,
    /// The call, as written (`pd.read_csv`).
    pub(crate) call: String,
}

/// A table a SQL statement reads or writes.
#[derive(Clone, Debug, PartialEq)]
pub(crate) struct SqlRef {
    pub(crate) table: String,
    pub(crate) write: bool,
    /// `sql`, `dbt ref` or `dbt source`.
    pub(crate) origin: String,
    /// Which statement of the script (counting `;`), so what one
    /// statement reads and writes can be told from the next one's.
    pub(crate) statement: u32,
    /// Whether the statement creates or fills the table it writes
    /// (CREATE, INSERT, MERGE, SELECT INTO), which makes it derived
    /// from what the statement reads; an UPDATE, DELETE or DROP does
    /// not.
    pub(crate) fills: bool,
}

const MAX_FILE_BYTES: usize = 2 * 1024 * 1024;
const MAX_FACTS: usize = 500;
const MAX_COLUMN_WORDS: usize = 600;

/// Extensions of programs and scripts, whatever their language: a file
/// with one is source, never a table, however many commas it has.
pub(crate) fn is_source_extension(ext: &str) -> bool {
    language_of(ext).is_some()
        || matches!(
            ext,
            "c" | "h"
                | "cc"
                | "cpp"
                | "cxx"
                | "hpp"
                | "cs"
                | "rb"
                | "php"
                | "swift"
                | "kt"
                | "kts"
                | "scala"
                | "sh"
                | "bash"
                | "zsh"
                | "ps1"
                | "lua"
                | "pl"
                | "pm"
                | "jl"
                | "m"
                | "dart"
                | "ex"
                | "exs"
                | "erl"
                | "hs"
                | "clj"
                | "vue"
                | "svelte"
                | "css"
                | "scss"
                | "less"
                | "bat"
                | "cmd"
                | "vb"
                | "fs"
                | "groovy"
                | "gradle"
        )
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Lang {
    Python,
    Js,
    Java,
    Go,
    Rust,
    R,
    Sql,
}

impl Lang {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Lang::Python => "python",
            Lang::Js => "javascript",
            Lang::Java => "java",
            Lang::Go => "go",
            Lang::Rust => "rust",
            Lang::R => "r",
            Lang::Sql => "sql",
        }
    }
}

/// The language of a file extension, when this reads it.
pub(crate) fn language_of(ext: &str) -> Option<Lang> {
    Some(match ext {
        "py" | "pyw" => Lang::Python,
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" | "mts" | "cts" => Lang::Js,
        "java" => Lang::Java,
        "go" => Lang::Go,
        "rs" => Lang::Rust,
        "r" | "rmd" => Lang::R,
        "sql" => Lang::Sql,
        _ => return None,
    })
}

#[derive(Clone, Debug, PartialEq)]
enum Tok {
    Ident(String),
    Str(String),
    Punct(u8),
    Newline,
    Other,
}

fn ident_byte(b: u8, lang: Lang) -> bool {
    b.is_ascii_alphanumeric()
        || b == b'_'
        || b >= 0x80
        || (b == b'$' && lang == Lang::Js)
        || (b == b'.' && lang == Lang::R)
}

/// The text of a string literal as the program sees it, closely enough
/// for a path: `\\`, `\"` and `\'` unescaped, any other escape kept.
fn unescape(raw: &[u8], raw_string: bool) -> String {
    if raw_string || !raw.contains(&b'\\') {
        return String::from_utf8_lossy(raw).into_owned();
    }
    let hex = |s: &[u8]| -> Option<u32> {
        // Check the digits first, and stop at the first byte that is not
        // one. The text of a `\u{` runs to the next `}`, so a check that
        // reads all of it (as `from_utf8` does) makes a text of `\u{` runs
        // take quadratic time. The check accepts what `from_str_radix`
        // accepts: an optional `+` and one or more hex digits.
        let digits = s.strip_prefix(b"+").unwrap_or(s);
        if digits.is_empty() || !digits.iter().all(u8::is_ascii_hexdigit) {
            return None;
        }
        std::str::from_utf8(s)
            .ok()
            .and_then(|h| u32::from_str_radix(h, 16).ok())
    };
    let mut out: Vec<u8> = Vec::with_capacity(raw.len());
    // The `}` that the last `\u{` found, so a run of `\u{` with no `}` costs
    // one scan and not one scan for each `\u{`.
    let mut next_close: Option<usize> = None;
    let mut no_close_left = false;
    let mut i = 0;
    while i < raw.len() {
        if raw[i] != b'\\' || i + 1 >= raw.len() {
            out.push(raw[i]);
            i += 1;
            continue;
        }
        let c = raw[i + 1];
        let (ch, used): (Option<char>, usize) = match c {
            b'\\' | b'"' | b'\'' => (Some(c as char), 2),
            b'n' => (Some('\n'), 2),
            b't' => (Some('\t'), 2),
            b'r' => (Some('\r'), 2),
            b'0' => (Some('\0'), 2),
            b'x' => match raw.get(i + 2..i + 4).and_then(hex) {
                Some(v) => (char::from_u32(v), 4),
                None => (None, 0),
            },
            b'u' if raw.get(i + 2) == Some(&b'{') => {
                let from = i + 3;
                let close = if no_close_left {
                    None
                } else if let Some(p) = next_close.filter(|&p| p >= from) {
                    Some(p)
                } else {
                    let found = raw[from..]
                        .iter()
                        .position(|&x| x == b'}')
                        .map(|e| from + e);
                    match found {
                        Some(p) => next_close = Some(p),
                        None => no_close_left = true,
                    }
                    found
                };
                match close {
                    Some(p) => (hex(&raw[from..p]).and_then(char::from_u32), p - from + 4),
                    None => (None, 0),
                }
            }
            b'u' => match raw.get(i + 2..i + 6).and_then(hex) {
                Some(v) => (char::from_u32(v), 6),
                None => (None, 0),
            },
            b'U' => match raw.get(i + 2..i + 10).and_then(hex) {
                Some(v) => (char::from_u32(v), 10),
                None => (None, 0),
            },
            _ => (None, 0),
        };
        match ch {
            Some(ch) => {
                let mut buf = [0u8; 4];
                out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                i += used;
            }
            // Any other escape stays as written.
            None => {
                out.push(b'\\');
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Scans a string body from `i` (just past the opening quote) to the
/// closing `quote` (or `triple`), returning the raw bytes and the
/// index after it. `escapes` makes a backslash protect the next byte;
/// a plain string ends at a newline.
fn scan_string(
    b: &[u8],
    mut i: usize,
    quote: u8,
    triple: bool,
    escapes: bool,
    multiline: bool,
) -> (usize, usize, usize) {
    let start = i;
    while i < b.len() {
        let c = b[i];
        if escapes && c == b'\\' {
            i += 2;
            continue;
        }
        if c == quote {
            if !triple {
                return (start, i, i + 1);
            }
            if b.get(i + 1) == Some(&quote) && b.get(i + 2) == Some(&quote) {
                return (start, i, i + 3);
            }
        }
        if c == b'\n' && !triple && !multiline {
            return (start, i, i);
        }
        i += 1;
    }
    (start, b.len(), b.len())
}

fn lex(lang: Lang, src: &str) -> Vec<Tok> {
    let b = src.as_bytes();
    let n = b.len();
    let mut i = 0;
    let mut out: Vec<Tok> = Vec::new();
    let hash = matches!(lang, Lang::Python | Lang::R);
    let slash = matches!(lang, Lang::Js | Lang::Java | Lang::Go | Lang::Rust);
    while i < n {
        let c = b[i];
        match c {
            b'\n' => {
                out.push(Tok::Newline);
                i += 1;
            }
            b' ' | b'\t' | b'\r' | 0x0c => i += 1,
            // A Python line continuation joins two lines.
            b'\\' if lang == Lang::Python && matches!(b.get(i + 1), Some(b'\n' | b'\r')) => {
                i += 1;
                while i < n && matches!(b[i], b'\r') {
                    i += 1;
                }
                i += 1;
            }
            b'#' if hash => {
                while i < n && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if slash && b.get(i + 1) == Some(&b'/') => {
                while i < n && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if slash && b.get(i + 1) == Some(&b'*') => {
                i += 2;
                let mut depth = 1;
                while i < n && depth > 0 {
                    if b[i] == b'/' && b.get(i + 1) == Some(&b'*') && lang == Lang::Rust {
                        depth += 1;
                        i += 2;
                    } else if b[i] == b'*' && b.get(i + 1) == Some(&b'/') {
                        depth -= 1;
                        i += 2;
                    } else {
                        i += 1;
                    }
                }
            }
            b'/' if lang == Lang::Js && regex_allowed(&out) => {
                // A regular expression literal, skipped.
                i += 1;
                let mut in_class = false;
                while i < n && b[i] != b'\n' {
                    match b[i] {
                        b'\\' => i += 1,
                        b'[' => in_class = true,
                        b']' => in_class = false,
                        b'/' if !in_class => {
                            i += 1;
                            break;
                        }
                        _ => {}
                    }
                    i += 1;
                }
                while i < n && b[i].is_ascii_alphabetic() {
                    i += 1;
                }
                out.push(Tok::Other);
            }
            b'"' | b'\'' | b'`' => {
                i = lex_quoted(lang, b, i, &mut out);
            }
            c if c.is_ascii_digit() => {
                while i < n && (b[i].is_ascii_alphanumeric() || b[i] == b'_' || b[i] == b'.') {
                    i += 1;
                }
                out.push(Tok::Other);
            }
            c if ident_byte(c, lang) => {
                let start = i;
                while i < n && ident_byte(b[i], lang) {
                    i += 1;
                }
                let word = &src[start..i];
                // A string prefix: Python r/b/u/f, Rust r/b/br/c.
                let quote_next = matches!(b.get(i), Some(b'"' | b'\''));
                let prefix = match lang {
                    Lang::Python => {
                        word.len() <= 2 && word.bytes().all(|x| b"rRbBuUfF".contains(&x))
                    }
                    Lang::Rust => matches!(word, "r" | "b" | "br" | "rb" | "c" | "cr"),
                    _ => false,
                };
                if prefix && quote_next {
                    let raw = word.bytes().any(|x| x == b'r' || x == b'R');
                    i = lex_prefixed(lang, b, i, raw, &mut out);
                } else if lang == Lang::Rust
                    && word == "r"
                    && b.get(i) == Some(&b'#')
                    && b.get(i + 1)
                        .is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
                {
                    // A raw identifier, `r#gen`.
                    let start = i + 1;
                    i = start;
                    while i < n && ident_byte(b[i], lang) {
                        i += 1;
                    }
                    out.push(Tok::Ident(src[start..i].to_string()));
                } else if lang == Lang::Rust
                    && matches!(word, "r" | "br" | "cr")
                    && b.get(i) == Some(&b'#')
                {
                    // r#"..."#
                    let mut hashes = 0;
                    let mut j = i;
                    while b.get(j) == Some(&b'#') {
                        hashes += 1;
                        j += 1;
                    }
                    if b.get(j) == Some(&b'"') {
                        j += 1;
                        let body = j;
                        let mut end = n;
                        let mut k = j;
                        while k < n {
                            if b[k] == b'"' && (0..hashes).all(|h| b.get(k + 1 + h) == Some(&b'#'))
                            {
                                end = k;
                                k += 1 + hashes;
                                break;
                            }
                            k += 1;
                        }
                        out.push(Tok::Str(
                            String::from_utf8_lossy(&b[body..end]).into_owned(),
                        ));
                        i = k.min(n);
                    } else {
                        out.push(Tok::Ident(word.to_string()));
                    }
                } else {
                    out.push(Tok::Ident(word.to_string()));
                }
            }
            c if c.is_ascii_punctuation() => {
                out.push(Tok::Punct(c));
                i += 1;
            }
            _ => i += 1,
        }
    }
    if lang == Lang::Python {
        merge_adjacent_strings(&mut out);
    }
    out
}

/// Python joins `"a" "b"` into one string, across lines inside brackets.
fn merge_adjacent_strings(toks: &mut Vec<Tok>) {
    let mut out: Vec<Tok> = Vec::with_capacity(toks.len());
    let mut depth = 0i32;
    let mut pending_nl = 0;
    for t in toks.drain(..) {
        match &t {
            Tok::Punct(b'(' | b'[' | b'{') => depth += 1,
            Tok::Punct(b')' | b']' | b'}') => depth = (depth - 1).max(0),
            _ => {}
        }
        if let Tok::Str(next) = &t {
            // Newlines inside brackets between two strings don't end the expression.
            let mut k = out.len();
            while depth > 0 && k > 0 && out[k - 1] == Tok::Newline {
                k -= 1;
            }
            if k > 0 && matches!(out[k - 1], Tok::Str(_)) {
                // Join in place: copying the whole string for each piece
                // made a run of adjacent literals take quadratic time.
                out.truncate(k);
                if let Some(Tok::Str(prev)) = out.last_mut() {
                    prev.push_str(next);
                }
                pending_nl = 0;
                continue;
            }
        }
        pending_nl = 0;
        out.push(t);
    }
    let _ = pending_nl;
    *toks = out;
}

fn regex_allowed(out: &[Tok]) -> bool {
    match out.iter().rev().find(|t| **t != Tok::Newline) {
        None => true,
        Some(Tok::Punct(p)) => !matches!(p, b')' | b']' | b'}'),
        Some(Tok::Ident(w)) => matches!(
            w.as_str(),
            "return"
                | "typeof"
                | "instanceof"
                | "in"
                | "of"
                | "new"
                | "delete"
                | "void"
                | "throw"
                | "case"
                | "do"
                | "else"
                | "yield"
                | "await"
        ),
        Some(_) => false,
    }
}

/// A string whose prefix was just read; `i` is at the quote.
fn lex_prefixed(lang: Lang, b: &[u8], i: usize, raw: bool, out: &mut Vec<Tok>) -> usize {
    let quote = b[i];
    let triple =
        lang == Lang::Python && b.get(i + 1) == Some(&quote) && b.get(i + 2) == Some(&quote);
    let body = if triple { i + 3 } else { i + 1 };
    let (s, e, next) = scan_string(b, body, quote, triple, true, lang == Lang::Rust);
    out.push(Tok::Str(unescape(&b[s..e], raw)));
    next
}

/// A string or character literal at `i` (a quote): pushes it, returns
/// the index after.
fn lex_quoted(lang: Lang, b: &[u8], i: usize, out: &mut Vec<Tok>) -> usize {
    let quote = b[i];
    let n = b.len();
    match (lang, quote) {
        // An R backtick name is an identifier.
        (Lang::R, b'`') => {
            let (s, e, next) = scan_string(b, i + 1, b'`', false, false, false);
            out.push(Tok::Ident(String::from_utf8_lossy(&b[s..e]).into_owned()));
            next
        }
        // Go raw strings and JS template literals: to the next backtick.
        (_, b'`') => {
            let (s, e, next) = scan_string(b, i + 1, b'`', false, lang == Lang::Js, true);
            out.push(Tok::Str(String::from_utf8_lossy(&b[s..e]).into_owned()));
            next
        }
        // A character literal (Java, Go) or a Rust char or lifetime.
        (Lang::Java | Lang::Go | Lang::Rust, b'\'') => {
            let is_char = match lang {
                Lang::Rust => b.get(i + 1) == Some(&b'\\') || b.get(i + 2) == Some(&b'\''),
                _ => true,
            };
            if !is_char {
                out.push(Tok::Punct(b'\''));
                return i + 1;
            }
            let mut j = i + 1;
            while j < n && b[j] != b'\'' && b[j] != b'\n' {
                if b[j] == b'\\' {
                    j += 1;
                }
                j += 1;
            }
            out.push(Tok::Other);
            (j + 1).min(n)
        }
        // A Java text block.
        (Lang::Java, b'"') if b.get(i + 1) == Some(&b'"') && b.get(i + 2) == Some(&b'"') => {
            let (s, e, next) = scan_string(b, i + 3, b'"', true, true, true);
            out.push(Tok::Str(unescape(&b[s..e], false)));
            next
        }
        // A Python triple-quoted string.
        (Lang::Python, q) if b.get(i + 1) == Some(&q) && b.get(i + 2) == Some(&q) => {
            let (s, e, next) = scan_string(b, i + 3, q, true, true, true);
            out.push(Tok::Str(unescape(&b[s..e], false)));
            next
        }
        _ => {
            let (s, e, next) = scan_string(b, i + 1, quote, false, true, lang == Lang::Rust);
            out.push(Tok::Str(unescape(&b[s..e], false)));
            next
        }
    }
}

// ---- The call engine ----

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Read,
    Write,
    /// Python's `open`: the second string says which.
    OpenMode,
    /// Names a path without saying what is done with it
    /// (`Paths.get("x")`): the enclosing call decides, else a read.
    Neutral,
    Import,
    None,
}

/// String literals passed to a call that share one argument index and one
/// keyword: one literal of the call itself, or every literal that a bare
/// parenthesis inside passed up (they all take the index and the keyword
/// of the place where it closes).
struct Block {
    index: usize,
    keyword: Option<String>,
    texts: VecDeque<String>,
}

/// The string literals of a call, in order.
///
/// A bare parenthesis passes its strings to the frame around it, and a
/// run of nested ones passes them on at each level. The strings move as
/// one block, and `into_texts` keeps the largest block in place, so a
/// string moves a number of times that grows with the logarithm of the
/// count. Copying each string at each level took time that grew with the
/// square of the depth.
#[derive(Default)]
struct Strings {
    blocks: Vec<Block>,
    len: usize,
}

impl Strings {
    fn push(&mut self, index: usize, keyword: Option<String>, text: String) {
        self.blocks.push(Block {
            index,
            keyword,
            texts: VecDeque::from([text]),
        });
        self.len += 1;
    }

    /// Each string in order, with its argument index and keyword.
    fn iter(&self) -> impl Iterator<Item = (usize, Option<&str>, &String)> {
        self.blocks.iter().flat_map(|b| {
            b.texts
                .iter()
                .map(move |t| (b.index, b.keyword.as_deref(), t))
        })
    }

    /// The first string that reads as a path and has no keyword that
    /// names an option.
    fn first_path(&self) -> Option<String> {
        self.blocks
            .iter()
            .filter(|b| path_keyword(b.keyword.as_deref()))
            .find_map(|b| b.texts.iter().find(|t| path_like(t)))
            .cloned()
    }

    /// Every text in order. The texts of the largest block stay where
    /// they are; the others move to its front or its back.
    fn into_texts(self) -> VecDeque<String> {
        let mut blocks = self.blocks;
        let Some(big) = (0..blocks.len()).max_by_key(|&i| blocks[i].texts.len()) else {
            return VecDeque::new();
        };
        let mut texts = std::mem::take(&mut blocks[big].texts);
        for b in blocks[..big].iter_mut().rev() {
            while let Some(t) = b.texts.pop_back() {
                texts.push_front(t);
            }
        }
        for b in blocks[big + 1..].iter_mut() {
            texts.append(&mut b.texts);
        }
        texts
    }
}

/// Whether a string with this keyword can be a path (`mode="w"` and
/// `encoding="utf-8"` are options).
fn path_keyword(keyword: Option<&str>) -> bool {
    keyword.is_none_or(|k| !NON_PATH_KEYWORDS.contains(&k.to_ascii_lowercase().as_str()))
}

/// Appends `from` to `into`. The longer list stays where it is, so a path
/// that a run of nested frames passes up moves a number of times that
/// grows with the logarithm of the count, not with the depth.
fn append_pending(into: &mut VecDeque<(String, String)>, mut from: VecDeque<(String, String)>) {
    if from.len() > into.len() {
        while let Some(p) = into.pop_back() {
            from.push_front(p);
        }
        *into = from;
    } else {
        into.append(&mut from);
    }
}

struct Frame {
    chain: String,
    kind: Kind,
    /// Brackets and braces hold literals, not arguments.
    literal: bool,
    strings: Strings,
    /// Which argument the next token belongs to, and the name it was
    /// given (`mode="w"`).
    arg_index: usize,
    keyword: Option<String>,
    /// Paths named by Neutral calls inside, waiting for this call's
    /// kind.
    pending: VecDeque<(String, String)>,
}

const EXTENSIONS: &[&str] = &[
    "csv", "tsv", "psv", "json", "jsonl", "ndjson", "parquet", "pqt", "xlsx", "xls", "xlsb", "ods",
    "txt", "dat", "pkl", "pickle", "npy", "npz", "h5", "hdf5", "hdf", "feather", "arrow", "db",
    "sqlite", "sqlite3", "png", "jpg", "jpeg", "gif", "svg", "pdf", "html", "htm", "xml", "yaml",
    "yml", "toml", "ini", "md", "log", "sav", "dta", "rds", "rdata", "rda", "orc", "avro", "zip",
    "gz", "bz2", "xz", "sql", "py", "ipynb", "js", "ts", "r", "geojson", "shp", "gpkg", "mat",
    "nc", "fits", "bin", "pt", "pth", "ckpt", "onnx", "parq", "tif", "tiff", "bmp", "webp", "mp3",
    "mp4", "wav", "docx", "pptx", "rtf", "tex", "bib", "fasta", "fa", "fastq", "vcf", "bed", "gff",
    "sam", "bam", "xpt", "sas7bdat", "zst", "tar", "mbox", "eml", "ics", "vcf", "har", "plist",
    "msgpack", "cbor", "bson", "env", "cfg", "conf", "msg", "odt", "odp", "epub",
];

/// Whether a string reads as a path to a file: no URL scheme, a final
/// component with an extension that has a letter in it.
fn path_like(s: &str) -> bool {
    let t = s.trim();
    if t.is_empty()
        || t.len() > 300
        || t.contains("://")
        || t.chars()
            .any(|c| c.is_control() || matches!(c, '<' | '>' | '|' | '"'))
        || t.match_indices(':').any(|(i, _)| i != 1)
    {
        return false;
    }
    let last = t.rsplit(['/', '\\']).next().unwrap_or(t);
    match last.rsplit_once('.') {
        Some((stem, ext)) => {
            !ext.is_empty()
                && (ext.len() > 1 || EXTENSIONS.contains(&ext.to_ascii_lowercase().as_str()))
                && ext.len() <= 10
                && ext.bytes().all(|b| b.is_ascii_alphanumeric())
                && ext.bytes().any(|b| b.is_ascii_alphabetic())
                && (!stem.is_empty() || t.len() > last.len())
        }
        None => false,
    }
}

/// Whether a path with this extension is worth a node of its own when
/// nothing in the input has that name.
pub(crate) fn known_extension(path: &str) -> bool {
    path.rsplit(['/', '\\'])
        .next()
        .and_then(|f| f.rsplit_once('.'))
        .is_some_and(|(_, e)| EXTENSIONS.contains(&e.to_ascii_lowercase().as_str()))
}

fn classify(lang: Lang, name: &str, chain: &str) -> Kind {
    use Kind::*;
    let n = name.to_ascii_lowercase();
    let mut c = chain.to_ascii_lowercase();
    // `java.nio.file.Paths.get` is `Paths.get`.
    if lang == Lang::Java {
        let parts: Vec<&str> = c.split('.').collect();
        c = parts[parts.len().saturating_sub(2)..].join(".");
    }
    match lang {
        Lang::Python => match n.as_str() {
            "open" => OpenMode,
            "read_csv" | "read_table" | "read_excel" | "read_json" | "read_parquet"
            | "read_feather" | "read_pickle" | "read_fwf" | "read_hdf" | "read_stata"
            | "read_sas" | "read_spss" | "read_orc" | "read_xml" | "read_html" | "loadtxt"
            | "genfromtxt" | "load" | "load_workbook" | "read_file" | "read_text"
            | "read_bytes" | "imread" | "from_csv" | "open_workbook" | "fromfile"
            | "read_sql_table" | "read_gbq" | "read_netcdf" | "open_dataset" | "read_raster" => {
                Read
            }
            "to_csv" | "to_excel" | "to_json" | "to_parquet" | "to_feather" | "to_pickle"
            | "to_hdf" | "to_stata" | "to_html" | "to_latex" | "to_markdown" | "to_xml"
            | "to_file" | "to_orc" | "savefig" | "save" | "savez" | "savez_compressed"
            | "savetxt" | "dump" | "imwrite" | "write_text" | "write_bytes" | "write_table"
            | "write_csv" | "tofile" | "to_netcdf" | "to_zarr" => Write,
            "path" | "purepath" | "posixpath" | "windowspath" => Neutral,
            "join" if c.contains("path") => Neutral,
            "import_module" | "__import__" => Import,
            _ => None,
        },
        Lang::Js => match n.as_str() {
            "readfile" | "readfilesync" | "createreadstream" | "readjson" | "readjsonsync"
            | "readfilepromise" | "loadjson" | "readcsv" => Read,
            "writefile" | "writefilesync" | "appendfile" | "appendfilesync"
            | "createwritestream" | "outputfile" | "outputfilesync" | "writejson"
            | "writejsonsync" => Write,
            "csv" | "tsv" | "json" | "text" | "xml" | "html" | "image" if c.starts_with("d3.") => {
                Read
            }
            "fetch" => Read,
            "require" | "import" => Import,
            "join" | "resolve" if c.starts_with("path") => Neutral,
            _ => None,
        },
        Lang::Rust => match n.as_str() {
            "open" | "read_to_string" | "read" | "include_str" | "include_bytes" | "read_csv"
            | "from_path"
                if !(n == "from_path" && c.contains("writer")) =>
            {
                Read
            }
            "from_path" => Write,
            "create" | "write" | "write_csv" | "to_path" => Write,
            "new" if c.starts_with("path::") || c.starts_with("pathbuf::") => Neutral,
            "from" if c.contains("pathbuf") => Neutral,
            "join" => Neutral,
            _ => None,
        },
        Lang::Go => match n.as_str() {
            "open" | "readfile" | "openfile" => Read,
            "create" | "writefile" => Write,
            "join" if c.starts_with("filepath.") || c.starts_with("path.") => Neutral,
            _ => None,
        },
        Lang::Java => match n.as_str() {
            "filereader" | "fileinputstream" | "readalllines" | "readallbytes" | "readstring"
            | "lines" | "newbufferedreader" | "newinputstream" => Read,
            "filewriter" | "fileoutputstream" | "printwriter" | "writestring"
            | "newbufferedwriter" | "newoutputstream" => Write,
            "write" if c.starts_with("files") => Write,
            "file" => Neutral,
            "get" if c.starts_with("paths") => Neutral,
            "of" if c.starts_with("path") => Neutral,
            _ => None,
        },
        Lang::R => match n.as_str() {
            "read.csv" | "read.csv2" | "read.table" | "read.delim" | "read_csv" | "read_tsv"
            | "read_delim" | "read_excel" | "read_xlsx" | "readrds" | "load" | "fread"
            | "read_json" | "fromjson" | "read_parquet" | "read_feather" | "read_sas"
            | "read_spss" | "read_stata" | "read.xlsx" | "readlines" | "scan" | "read_rds"
            | "read_fwf" | "read_lines" | "read_file" | "readline" | "read_dta" => Read,
            "write.csv" | "write.csv2" | "write.table" | "write_csv" | "write_tsv"
            | "write_delim" | "write_xlsx" | "saverds" | "save" | "fwrite" | "ggsave"
            | "write_json" | "write_parquet" | "write_feather" | "write_rds" | "writelines"
            | "sink" | "png" | "pdf" | "jpeg" | "svg" | "tiff" | "bmp" | "write_lines"
            | "write.xlsx" => Write,
            "source" | "sys.source" => Import,
            "file.path" | "here" => Neutral,
            _ => None,
        },
        Lang::Sql => None,
    }
}

/// Words that put a `(` after them in a definition, not a call.
/// The path a join of string parts names: parts joined by `/`, a part
/// that is itself absolute starting over.
fn join_parts(parts: &[&str]) -> Option<String> {
    let mut out = String::new();
    for p in parts {
        if p.is_empty() {
            continue;
        }
        if out.is_empty() || p.starts_with('/') {
            out = (*p).to_string();
        } else {
            if !out.ends_with('/') {
                out.push('/');
            }
            out.push_str(p);
        }
    }
    (!out.is_empty()).then_some(out)
}

/// Keyword arguments whose strings are options, not paths.
const NON_PATH_KEYWORDS: &[&str] = &[
    "encoding",
    "mode",
    "errors",
    "newline",
    "sep",
    "delimiter",
    "compression",
    "engine",
    "sheet_name",
    "orient",
    "lineterminator",
    "quotechar",
    "na_rep",
    "float_format",
    "date_format",
    "decimal",
    "key",
    "dtype",
    "format",
    "index_label",
    "header",
    "comment",
    "na_values",
    "quote",
    "fileencoding",
    "enc",
    "colnames",
    "dec",
    "name",
    "label",
    "title",
    "xlabel",
    "ylabel",
    "usecols",
    "parse_dates",
    "storage_options",
    "protocol",
    "mime",
];

fn defines(prev: Option<&Tok>) -> bool {
    matches!(prev, Some(Tok::Ident(w)) if matches!(w.as_str(), "def" | "fn" | "func" | "function" | "class" | "interface" | "struct" | "enum" | "trait" | "impl"))
}

fn call_name(toks: &[Tok], open: usize, lang: Lang) -> Option<(String, String)> {
    let mut j = open;
    // Rust macros: name ! (
    if lang == Lang::Rust && j >= 2 && toks[j - 1] == Tok::Punct(b'!') {
        j -= 1;
    }
    let Tok::Ident(name) = toks.get(j.checked_sub(1)?)? else {
        return None;
    };
    // The parts before the name, nearest first. The chain is built once at
    // the end: building it by putting each part in front took time that
    // grew with the square of a long chain (`a.a.a...a(`).
    let mut parts: Vec<(&str, &str)> = Vec::new();
    let mut k = j - 1;
    loop {
        // `a.b` or `a::b`
        if k >= 2
            && toks[k - 1] == Tok::Punct(b'.')
            && lang != Lang::R
            && let Tok::Ident(prev) = &toks[k - 2]
        {
            parts.push((prev, "."));
            k -= 2;
            continue;
        }
        if k >= 3
            && toks[k - 1] == Tok::Punct(b':')
            && toks[k - 2] == Tok::Punct(b':')
            && let Tok::Ident(prev) = &toks[k - 3]
        {
            parts.push((prev, "::"));
            k -= 3;
            continue;
        }
        break;
    }
    if defines(k.checked_sub(1).and_then(|p| toks.get(p))) {
        return None;
    }
    let mut chain = String::new();
    for (prev, sep) in parts.iter().rev() {
        chain.push_str(prev);
        chain.push_str(sep);
    }
    chain.push_str(name);
    Some((name.clone(), chain))
}

/// Whether the token run after a closing paren is `.method(`: the
/// method then says what a path just named is used for.
fn chained_kind(toks: &[Tok], close: usize, lang: Lang) -> Option<Kind> {
    if toks.get(close + 1) == Some(&Tok::Punct(b'.'))
        && let Some(Tok::Ident(m)) = toks.get(close + 2)
        && toks.get(close + 3) == Some(&Tok::Punct(b'('))
        && let k @ (Kind::Read | Kind::Write | Kind::OpenMode) = classify(lang, m, m)
    {
        return Some(k);
    }
    None
}

fn push_access(out: &mut Vec<Access>, path: String, write: bool, call: String) {
    if out.len() < MAX_FACTS && !out.iter().any(|a| a.path == path && a.write == write) {
        out.push(Access { path, write, call });
    }
}

fn open_writes(mode: Option<&String>) -> bool {
    mode.is_some_and(|m| m.bytes().any(|b| matches!(b, b'w' | b'a' | b'x' | b'+')))
}

/// Runs the call engine over the tokens of one source file.
fn engine(lang: Lang, toks: &[Tok], facts: &mut CodeFacts, sql_strings: &mut Vec<String>) {
    let mut stack: Vec<Frame> = Vec::new();
    let mut modes = ModeStops::default();
    for i in 0..toks.len() {
        match &toks[i] {
            Tok::Punct(b'(') => {
                let (chain, kind) = match call_name(toks, i, lang) {
                    Some((name, chain)) => {
                        let kind = classify(lang, &name, &chain);
                        (chain, kind)
                    }
                    None => (String::new(), Kind::None),
                };
                stack.push(Frame {
                    chain,
                    kind,
                    literal: false,
                    strings: Strings::default(),
                    arg_index: 0,
                    keyword: None,
                    pending: VecDeque::new(),
                });
            }
            Tok::Punct(b'[') | Tok::Punct(b'{') => stack.push(Frame {
                chain: String::new(),
                kind: Kind::None,
                literal: true,
                strings: Strings::default(),
                arg_index: 0,
                keyword: None,
                pending: VecDeque::new(),
            }),
            Tok::Punct(b',') => {
                if let Some(top) = stack.last_mut() {
                    top.arg_index += 1;
                    top.keyword = None;
                }
            }
            Tok::Ident(w) => {
                // `name=` starting an argument.
                let starts_arg = matches!(
                    toks[..i].iter().rev().find(|t| **t != Tok::Newline),
                    Some(Tok::Punct(b'(' | b','))
                );
                if starts_arg
                    && toks.get(i + 1) == Some(&Tok::Punct(b'='))
                    && toks.get(i + 2) != Some(&Tok::Punct(b'='))
                    && let Some(top) = stack.last_mut()
                    && !top.literal
                {
                    top.keyword = Some(w.clone());
                }
            }
            Tok::Punct(b')') | Tok::Punct(b']') | Tok::Punct(b'}') => {
                let Some(f) = stack.pop() else { continue };
                finish(lang, toks, i, f, stack.last_mut(), facts, &mut modes);
            }
            Tok::Str(s) => {
                if looks_like_sql(s) {
                    sql_strings.push(s.clone());
                }
                if let Some(top) = stack.last_mut()
                    && !top.literal
                    && top.strings.len < 8
                {
                    top.strings
                        .push(top.arg_index, top.keyword.clone(), s.clone());
                }
            }
            _ => {}
        }
    }
    while let Some(f) = stack.pop() {
        let at = toks.len().saturating_sub(1);
        finish(lang, toks, at, f, stack.last_mut(), facts, &mut modes);
    }
}

/// Where the search for the mode of `Path("x").open(...)` stops, for each
/// token: the first token at or after it that is `)` or a string that can
/// be the mode (not the value of a keyword other than `mode`). Built once
/// for a file, the first time it is needed. A search from each call to the
/// next `)` took time that grew with the square of a run of such calls
/// with no `)` after them.
#[derive(Default)]
struct ModeStops(Option<Vec<usize>>);

impl ModeStops {
    /// The mode string that the search from token `from` finds.
    fn mode<'a>(&mut self, toks: &'a [Tok], from: usize) -> Option<&'a String> {
        let stops = self.0.get_or_insert_with(|| {
            let mut stops = vec![toks.len(); toks.len() + 1];
            for j in (0..toks.len()).rev() {
                let stop = match &toks[j] {
                    Tok::Str(_) => {
                        let keyword = j >= 2 && toks[j - 1] == Tok::Punct(b'=');
                        !keyword || matches!(&toks[j - 2], Tok::Ident(k) if k == "mode")
                    }
                    Tok::Punct(b')') => true,
                    _ => false,
                };
                stops[j] = if stop { j } else { stops[j + 1] };
            }
            stops
        });
        match toks.get(stops[from.min(toks.len())]) {
            Some(Tok::Str(m)) => Some(m),
            _ => None,
        }
    }
}

/// Whether the string given to an import call can name a module: a
/// partial name (`"pkg." + x`) or a sentence can't.
fn importable(lang: Lang, m: &str) -> bool {
    if m.is_empty() || m.len() > 200 || m.contains(char::is_whitespace) {
        return false;
    }
    match lang {
        Lang::Python => {
            !m.starts_with('.')
                && !m.ends_with('.')
                && m.split('.').all(|p| {
                    !p.is_empty()
                        && p.bytes()
                            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b >= 0x80)
                })
        }
        // A template literal with a substitution names no fixed module.
        Lang::Js => !m.contains("${"),
        _ => true,
    }
}

fn finish(
    lang: Lang,
    toks: &[Tok],
    close: usize,
    f: Frame,
    parent: Option<&mut Frame>,
    facts: &mut CodeFacts,
    modes: &mut ModeStops,
) {
    // The first path is looked for only by the calls that use it. A bare
    // parenthesis passes its strings up, and looking at them again at
    // each level of a deep nest took time that grew with the depth times
    // the length of the strings.
    match f.kind {
        Kind::Read | Kind::Write | Kind::OpenMode => {
            let write = match f.kind {
                Kind::Write => true,
                Kind::OpenMode => {
                    let mode = f
                        .strings
                        .iter()
                        .find(|(_, k, _)| *k == Some("mode"))
                        .or_else(|| f.strings.iter().find(|(i, k, _)| *i == 1 && k.is_none()));
                    open_writes(mode.map(|(_, _, t)| t))
                }
                _ => false,
            };
            for (path, _) in f.pending.iter() {
                push_access(&mut facts.accesses, path.clone(), write, f.chain.clone());
            }
            if let Some(p) = f.strings.first_path() {
                push_access(&mut facts.accesses, p, write, f.chain.clone());
            }
        }
        Kind::Neutral => {
            let mut paths: VecDeque<(String, String)> = f.pending;
            // `os.path.join("data", "raw", "x.csv")` names data/raw/x.csv.
            let parts: Vec<&str> = f
                .strings
                .iter()
                .filter(|(_, k, _)| path_keyword(*k))
                .map(|(_, _, t)| t.as_str())
                .collect();
            let joined = join_parts(&parts);
            match joined {
                Some(j) if parts.len() >= 2 && path_like(&j) => {
                    paths.push_back((j, f.chain.clone()))
                }
                _ => {
                    if let Some(p) = f.strings.first_path() {
                        paths.push_back((p, f.chain.clone()));
                    }
                }
            }
            match chained_kind(toks, close, lang) {
                Some(k) => {
                    let write = match k {
                        Kind::Write => true,
                        // `Path("x").open("w")`: the mode is in the next call.
                        Kind::OpenMode => open_writes(modes.mode(toks, close + 4)),
                        _ => false,
                    };
                    for (p, c) in paths {
                        push_access(&mut facts.accesses, p, write, c);
                    }
                }
                // Not read or written here: the enclosing call decides, and
                // a path nothing consumes is left to the plain file-name
                // references.
                None => {
                    if let Some(par) = parent {
                        append_pending(&mut par.pending, paths);
                    }
                }
            }
        }
        Kind::Import => {
            if let Some((_, _, m)) = f.strings.iter().next()
                && importable(lang, m)
                && facts.imports.len() < MAX_FACTS
            {
                facts.imports.push(Import {
                    module: m.clone(),
                    names: Vec::new(),
                    dots: 0,
                    dynamic: true,
                });
            }
        }
        Kind::None => {
            if let Some(par) = parent {
                append_pending(&mut par.pending, f.pending);
                // `(name + ".csv")` is one expression, not a call: its
                // strings belong to the call around it, with the argument
                // index and keyword that the call has there.
                if f.chain.is_empty() && !f.literal && !par.literal && f.strings.len > 0 {
                    let len = f.strings.len;
                    par.strings.blocks.push(Block {
                        index: par.arg_index,
                        keyword: par.keyword.clone(),
                        texts: f.strings.into_texts(),
                    });
                    par.strings.len += len;
                }
            }
        }
    }
}

// ---- Imports ----

fn python_imports(toks: &[Tok], facts: &mut CodeFacts) {
    let mut depth = 0i32;
    let mut stmt_start = true;
    let mut i = 0;
    while i < toks.len() {
        match &toks[i] {
            Tok::Newline => {
                if depth == 0 {
                    stmt_start = true;
                }
                i += 1;
                continue;
            }
            Tok::Punct(b'(' | b'[' | b'{') => depth += 1,
            Tok::Punct(b')' | b']' | b'}') => depth = (depth - 1).max(0),
            Tok::Punct(b';') | Tok::Punct(b':') if depth == 0 => {
                stmt_start = true;
                i += 1;
                continue;
            }
            Tok::Ident(w) if stmt_start && depth == 0 && w == "import" => {
                i = python_import_list(toks, i + 1, facts);
                stmt_start = false;
                continue;
            }
            Tok::Ident(w) if stmt_start && depth == 0 && w == "from" => {
                i = python_from_import(toks, i + 1, facts);
                stmt_start = false;
                continue;
            }
            _ => {}
        }
        stmt_start = false;
        i += 1;
    }
}

fn dotted(toks: &[Tok], mut i: usize) -> (String, usize) {
    let mut name = String::new();
    loop {
        match toks.get(i) {
            Some(Tok::Ident(p)) if p != "import" => {
                name.push_str(p);
                i += 1;
            }
            _ => break,
        }
        if toks.get(i) == Some(&Tok::Punct(b'.')) && matches!(toks.get(i + 1), Some(Tok::Ident(_)))
        {
            name.push('.');
            i += 1;
        } else {
            break;
        }
    }
    (name, i)
}

/// `import a.b as c, d.e`
fn python_import_list(toks: &[Tok], mut i: usize, facts: &mut CodeFacts) -> usize {
    loop {
        let (name, next) = dotted(toks, i);
        i = next;
        if !name.is_empty() && facts.imports.len() < MAX_FACTS {
            facts.imports.push(Import {
                module: name,
                names: Vec::new(),
                dots: 0,
                dynamic: false,
            });
        }
        if matches!(toks.get(i), Some(Tok::Ident(w)) if w == "as") {
            i += 2;
        }
        if toks.get(i) == Some(&Tok::Punct(b',')) {
            i += 1;
            continue;
        }
        return i;
    }
}

/// `from ..a.b import (c, d as e)`
fn python_from_import(toks: &[Tok], mut i: usize, facts: &mut CodeFacts) -> usize {
    let mut dots = 0;
    while toks.get(i) == Some(&Tok::Punct(b'.')) {
        dots += 1;
        i += 1;
    }
    let (module, next) = dotted(toks, i);
    i = next;
    if !matches!(toks.get(i), Some(Tok::Ident(w)) if w == "import") {
        return i;
    }
    i += 1;
    let paren = toks.get(i) == Some(&Tok::Punct(b'('));
    if paren {
        i += 1;
    }
    let mut names = Vec::new();
    let skip_nl = |i: &mut usize| {
        if paren {
            while matches!(toks.get(*i), Some(Tok::Newline)) {
                *i += 1;
            }
        }
    };
    loop {
        skip_nl(&mut i);
        match toks.get(i) {
            Some(Tok::Ident(n)) => {
                names.push(n.clone());
                i += 1;
                skip_nl(&mut i);
                if matches!(toks.get(i), Some(Tok::Ident(w)) if w == "as") {
                    i += 1;
                    skip_nl(&mut i);
                    i += 1;
                }
            }
            Some(Tok::Punct(b'*')) => {
                names.push("*".to_string());
                i += 1;
            }
            _ => break,
        }
        skip_nl(&mut i);
        if toks.get(i) == Some(&Tok::Punct(b',')) {
            i += 1;
            continue;
        }
        break;
    }
    skip_nl(&mut i);
    if paren && toks.get(i) == Some(&Tok::Punct(b')')) {
        i += 1;
    }
    if (!module.is_empty() || dots > 0) && facts.imports.len() < MAX_FACTS {
        facts.imports.push(Import {
            module,
            names,
            dots,
            dynamic: false,
        });
    }
    i
}

/// ES imports and re-exports: `import x from "m"`, `import "m"`,
/// `export * from "m"`.
fn js_imports(toks: &[Tok], facts: &mut CodeFacts) {
    let mut i = 0;
    while i < toks.len() {
        let is_import = matches!(&toks[i], Tok::Ident(w) if w == "import")
            && !matches!(toks.get(i + 1), Some(Tok::Punct(b'(' | b'.')));
        let is_export = matches!(&toks[i], Tok::Ident(w) if w == "export");
        if is_import || is_export {
            let mut j = i + 1;
            let mut seen_from = is_import && matches!(toks.get(j), Some(Tok::Str(_)));
            while j < toks.len() && j < i + 400 {
                match &toks[j] {
                    Tok::Punct(b';') => break,
                    Tok::Ident(w)
                        if j > i + 1
                            && matches!(
                                w.as_str(),
                                "import"
                                    | "export"
                                    | "function"
                                    | "class"
                                    | "const"
                                    | "let"
                                    | "var"
                                    | "interface"
                                    | "type"
                                    | "enum"
                            )
                            && toks[j - 1] == Tok::Newline =>
                    {
                        break;
                    }
                    Tok::Ident(w) if w == "from" => seen_from = true,
                    Tok::Str(m) if seen_from => {
                        if facts.imports.len() < MAX_FACTS {
                            facts.imports.push(Import {
                                module: m.clone(),
                                names: Vec::new(),
                                dots: 0,
                                dynamic: false,
                            });
                        }
                        break;
                    }
                    _ => {}
                }
                j += 1;
            }
        }
        i += 1;
    }
}

/// `mod name;` in Rust, `import a.b.C;` in Java.
fn item_imports(lang: Lang, toks: &[Tok], facts: &mut CodeFacts) {
    let mut i = 0;
    while i + 1 < toks.len() {
        match (lang, &toks[i]) {
            (Lang::Rust, Tok::Ident(w)) if w == "mod" => {
                if let (Some(Tok::Ident(name)), Some(Tok::Punct(b';'))) =
                    (toks.get(i + 1), toks.get(i + 2))
                    && facts.imports.len() < MAX_FACTS
                {
                    facts.imports.push(Import {
                        module: name.clone(),
                        names: Vec::new(),
                        dots: 0,
                        dynamic: false,
                    });
                }
            }
            (Lang::Java, Tok::Ident(w)) if w == "import" => {
                let mut j = i + 1;
                if matches!(toks.get(j), Some(Tok::Ident(s)) if s == "static") {
                    j += 1;
                }
                let (name, next) = dotted(toks, j);
                let wildcard = toks.get(next) == Some(&Tok::Punct(b'.'));
                if !name.is_empty() && !wildcard && facts.imports.len() < MAX_FACTS {
                    facts.imports.push(Import {
                        module: name,
                        names: Vec::new(),
                        dots: 0,
                        dynamic: false,
                    });
                }
            }
            _ => {}
        }
        i += 1;
    }
}

/// `//go:embed a.csv b/*.json` lines.
fn go_embeds(src: &str, facts: &mut CodeFacts) {
    for line in src.lines() {
        if let Some(rest) = line.trim_start().strip_prefix("//go:embed ") {
            for p in rest.split_whitespace() {
                if path_like(p) {
                    push_access(
                        &mut facts.accesses,
                        p.to_string(),
                        false,
                        "go:embed".to_string(),
                    );
                }
            }
        }
    }
}

/// What a source file says. `ext_lang` is from `language_of`.
pub(crate) fn analyze(lang: Lang, src: &str) -> CodeFacts {
    let mut facts = CodeFacts {
        language: lang.name().to_string(),
        ..CodeFacts::default()
    };
    if src.len() > MAX_FILE_BYTES {
        return facts;
    }
    if lang == Lang::Sql {
        facts.sql = sql_refs(src);
        facts.columns = sql_columns(src, &facts.sql);
        return facts;
    }
    let toks = lex(lang, src);
    let mut sql_strings = Vec::new();
    engine(lang, &toks, &mut facts, &mut sql_strings);
    match lang {
        Lang::Python => python_imports(&toks, &mut facts),
        Lang::Js => js_imports(&toks, &mut facts),
        Lang::Rust | Lang::Java => item_imports(lang, &toks, &mut facts),
        Lang::Go => go_embeds(src, &mut facts),
        Lang::R | Lang::Sql => {}
    }
    let mut columns: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for s in sql_strings {
        let refs = sql_refs(&s);
        columns.extend(sql_columns(&s, &refs));
        for r in refs {
            if facts.sql.len() < MAX_FACTS && !facts.sql.contains(&r) {
                facts.sql.push(r);
            }
        }
    }
    facts.columns = columns.into_iter().take(MAX_COLUMN_WORDS).collect();
    facts
}

// ---- SQL ----

/// Whether a string literal is a SQL statement rather than prose that
/// starts with a verb.
pub(crate) fn looks_like_sql(s: &str) -> bool {
    let t = s.trim_start();
    if t.len() < 12 {
        return false;
    }
    let lower: String = t
        .chars()
        .take(4096)
        .collect::<String>()
        .to_ascii_lowercase();
    let first = lower.split_whitespace().next().unwrap_or("");
    let has = |w: &str| lower.contains(w);
    match first {
        "select" => has(" from "),
        "with" => has(" as ") && has("select"),
        "insert" => has(" into ") || has(" overwrite "),
        "update" => has(" set "),
        "delete" => has(" from "),
        "create" => has(" table ") || has(" view "),
        "merge" => has(" using "),
        "drop" | "alter" | "truncate" => has(" table ") || has(" view "),
        _ => false,
    }
}

#[derive(Clone, Debug, PartialEq)]
enum SqlTok {
    Word(String),
    Quoted(String),
    Punct(u8),
    Other,
}

/// dbt's `{{ ref('a') }}` and `{{ source('s', 't') }}`, taken out
/// (a placeholder word is left so the statement still reads), and
/// every other Jinja block dropped.
fn dbt_pass(src: &str, refs: &mut Vec<SqlRef>) -> String {
    let mut out = String::with_capacity(src.len());
    let mut rest = src;
    // A search that finds nothing finds nothing in every later part of the
    // text too. These flags remember that, so a text of many `{%` with no
    // `{{`, or many `{{` with no `}}`, is read in linear time.
    let mut no_expr_left = false;
    let mut no_close_left = [false; 2];
    loop {
        let expr = if no_expr_left { None } else { rest.find("{{") };
        no_expr_left = expr.is_none();
        let Some(open) = expr.or_else(|| rest.find("{%")) else {
            break;
        };
        out.push_str(&rest[..open]);
        let is_expr = rest[open..].starts_with("{{");
        let close_pat = if is_expr { "}}" } else { "%}" };
        let which = usize::from(!is_expr);
        let end = if no_close_left[which] {
            None
        } else {
            let found = rest[open + 2..].find(close_pat);
            no_close_left[which] = found.is_none();
            found
        };
        let Some(end) = end else {
            rest = &rest[open + 2..];
            continue;
        };
        let body = &rest[open + 2..open + 2 + end];
        if is_expr {
            let literals: Vec<&str> = body
                .split(['\'', '"'])
                .enumerate()
                .filter(|(i, _)| i % 2 == 1)
                .map(|(_, s)| s)
                .collect();
            let call = body.trim_start().split('(').next().unwrap_or("").trim();
            match (call, literals.as_slice()) {
                ("ref", [name]) | ("ref", [_, name]) => refs.push(SqlRef {
                    table: (*name).to_string(),
                    write: false,
                    origin: "dbt ref".to_string(),
                    statement: 0,
                    fills: false,
                }),
                ("source", [schema, table]) => refs.push(SqlRef {
                    table: format!("{schema}.{table}"),
                    write: false,
                    origin: "dbt source".to_string(),
                    statement: 0,
                    fills: false,
                }),
                _ => {}
            }
            out.push_str(" __jinja__ ");
        } else {
            out.push(' ');
        }
        rest = &rest[open + 2 + end + 2..];
    }
    out.push_str(rest);
    out
}

fn sql_lex(src: &str) -> Vec<SqlTok> {
    let b = src.as_bytes();
    let n = b.len();
    let mut i = 0;
    let mut out = Vec::new();
    while i < n {
        let c = b[i];
        match c {
            b' ' | b'\t' | b'\r' | b'\n' => i += 1,
            b'-' if b.get(i + 1) == Some(&b'-') => {
                while i < n && b[i] != b'\n' {
                    i += 1;
                }
            }
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i += 2;
                while i < n && !(b[i] == b'*' && b.get(i + 1) == Some(&b'/')) {
                    i += 1;
                }
                i = (i + 2).min(n);
            }
            b'\'' => {
                i += 1;
                while i < n {
                    if b[i] == b'\'' {
                        if b.get(i + 1) == Some(&b'\'') {
                            i += 2;
                            continue;
                        }
                        break;
                    }
                    i += 1;
                }
                i = (i + 1).min(n);
                out.push(SqlTok::Other);
            }
            b'"' | b'`' | b'[' => {
                let close = if c == b'[' { b']' } else { c };
                let start = i + 1;
                i += 1;
                while i < n && b[i] != close {
                    i += 1;
                }
                let name = String::from_utf8_lossy(&b[start..i.min(n)]).into_owned();
                i = (i + 1).min(n);
                if c == b'['
                    && !name
                        .chars()
                        .all(|x| x.is_alphanumeric() || x == '_' || x == ' ')
                {
                    out.push(SqlTok::Other);
                } else {
                    out.push(SqlTok::Quoted(name));
                }
            }
            c if c.is_ascii_alphabetic() || c == b'_' || c >= 0x80 || c == b'#' || c == b'@' => {
                let start = i;
                i += 1;
                while i < n
                    && (b[i].is_ascii_alphanumeric()
                        || b[i] == b'_'
                        || b[i] == b'$'
                        || b[i] >= 0x80)
                {
                    i += 1;
                }
                let w = String::from_utf8_lossy(&b[start..i]).into_owned();
                if w.starts_with('#') || w.starts_with('@') {
                    out.push(SqlTok::Other);
                } else {
                    out.push(SqlTok::Word(w));
                }
            }
            c if c.is_ascii_digit() => {
                while i < n && (b[i].is_ascii_alphanumeric() || b[i] == b'.') {
                    i += 1;
                }
                out.push(SqlTok::Other);
            }
            c => {
                out.push(SqlTok::Punct(c));
                i += 1;
            }
        }
    }
    out
}

fn word_is(t: Option<&SqlTok>, w: &str) -> bool {
    matches!(t, Some(SqlTok::Word(x)) if x.eq_ignore_ascii_case(w))
}

/// Words that end a table list or can't be an alias.
const SQL_STOP: &[&str] = &[
    "where",
    "group",
    "order",
    "having",
    "limit",
    "offset",
    "union",
    "intersect",
    "except",
    "on",
    "using",
    "join",
    "inner",
    "left",
    "right",
    "full",
    "cross",
    "natural",
    "outer",
    "lateral",
    "set",
    "values",
    "select",
    "from",
    "into",
    "returning",
    "window",
    "qualify",
    "fetch",
    "for",
    "when",
    "then",
    "else",
    "end",
    "and",
    "or",
    "not",
    "tablesample",
    "pivot",
    "unpivot",
    "partition",
    "straight_join",
    "semi",
    "anti",
    "as",
    "with",
    "insert",
    "update",
    "delete",
    "merge",
    "create",
    "drop",
    "alter",
    "truncate",
    "table",
    "view",
    "if",
    "exists",
    "distinct",
    "all",
    "by",
    "asc",
    "desc",
    "is",
    "in",
    "like",
    "between",
    "case",
    "null",
    "true",
    "false",
    "only",
];

fn sql_stop(w: &str) -> bool {
    SQL_STOP.iter().any(|s| s.eq_ignore_ascii_case(w))
}

/// A table name starting at `i`: `a`, `a.b`, `"a"."b"`, up to three
/// parts. Returns the dotted name and the index after it.
fn sql_table_name(t: &[SqlTok], mut i: usize) -> Option<(String, usize)> {
    let mut parts: Vec<String> = Vec::new();
    loop {
        match t.get(i) {
            Some(SqlTok::Word(w)) if parts.is_empty() && sql_stop(w) => return None,
            Some(SqlTok::Word(w)) => parts.push(w.clone()),
            Some(SqlTok::Quoted(w)) => parts.push(w.clone()),
            _ => return None,
        }
        i += 1;
        if t.get(i) == Some(&SqlTok::Punct(b'.'))
            && matches!(t.get(i + 1), Some(SqlTok::Word(_) | SqlTok::Quoted(_)))
            && parts.len() < 3
        {
            i += 1;
            continue;
        }
        break;
    }
    if parts.is_empty() || parts.iter().any(String::is_empty) {
        return None;
    }
    Some((parts.join("."), i))
}

fn add_sql_ref(refs: &mut Vec<SqlRef>, ctes: &[String], name: String, write: bool, statement: u32) {
    let lower = name.to_ascii_lowercase();
    if name == "__jinja__" || ctes.contains(&lower) || refs.len() >= MAX_FACTS {
        return;
    }
    let r = SqlRef {
        table: name,
        write,
        origin: "sql".to_string(),
        statement,
        fills: false,
    };
    if !refs.contains(&r) {
        refs.push(r);
    }
}

/// The tables a SQL script reads and writes, each once.
pub(crate) fn sql_refs(src: &str) -> Vec<SqlRef> {
    let mut refs: Vec<SqlRef> = Vec::new();
    let cleaned = if src.contains("{{") || src.contains("{%") {
        dbt_pass(src, &mut refs)
    } else {
        src.to_string()
    };
    let t = sql_lex(&cleaned);
    let mut ctes: Vec<String> = Vec::new();
    let mut statement: u32 = 0;
    let mut statement_start = 0usize;
    // One scope per open paren (the first is the top level): the
    // function name before it, for `EXTRACT(x FROM y)`, and whether a
    // FROM clause is open in it, so a comma starts the next table.
    let mut scopes: Vec<(Option<String>, bool)> = vec![(None, false)];
    let mut i = 0;
    let mut delete_pending = false;
    while i < t.len() {
        // GRANT and REVOKE name tables but neither read nor write them.
        if (i == 0 || t[i - 1] == SqlTok::Punct(b';'))
            && (word_is(t.get(i), "grant") || word_is(t.get(i), "revoke"))
        {
            while i < t.len() && t[i] != SqlTok::Punct(b';') {
                i += 1;
            }
            continue;
        }
        match &t[i] {
            SqlTok::Punct(b';') => {
                ctes.clear();
                scopes.truncate(1);
                scopes[0].1 = false;
                delete_pending = false;
                mark_fills(&t[statement_start..i], &mut refs, statement);
                statement = statement.saturating_add(1);
                i += 1;
                statement_start = i;
                continue;
            }
            SqlTok::Punct(b'(') => {
                let prev = i.checked_sub(1).and_then(|p| t.get(p));
                let func = match prev {
                    Some(SqlTok::Word(w)) => Some(w.to_ascii_lowercase()),
                    _ => None,
                };
                // `FROM (a JOIN b ON ...)`: a parenthesized table list.
                let in_from = scopes.last().is_some_and(|s| s.1);
                let table_list = (word_is(prev, "from")
                    || word_is(prev, "join")
                    || (in_from && matches!(prev, Some(SqlTok::Punct(b',' | b'(')))))
                    && sql_table_name(&t, i + 1)
                        .is_some_and(|(_, next)| t.get(next) != Some(&SqlTok::Punct(b'(')));
                if table_list && let Some((name, _)) = sql_table_name(&t, i + 1) {
                    add_sql_ref(&mut refs, &ctes, name, false, statement);
                }
                scopes.push((func, table_list));
                i += 1;
                continue;
            }
            SqlTok::Punct(b')') => {
                if scopes.len() > 1 {
                    scopes.pop();
                }
                i += 1;
                continue;
            }
            SqlTok::Punct(b',') => {
                if scopes.last().is_some_and(|s| s.1)
                    && let Some((name, next)) = sql_table_name(&t, i + 1)
                    && t.get(next) != Some(&SqlTok::Punct(b'('))
                {
                    add_sql_ref(&mut refs, &ctes, name, false, statement);
                }
                i += 1;
                continue;
            }
            SqlTok::Word(w) => {
                let lw = w.to_ascii_lowercase();
                if matches!(
                    lw.as_str(),
                    "where"
                        | "group"
                        | "order"
                        | "having"
                        | "limit"
                        | "offset"
                        | "union"
                        | "intersect"
                        | "except"
                        | "window"
                        | "qualify"
                        | "fetch"
                        | "for"
                        | "returning"
                        | "set"
                        | "values"
                        | "select"
                        | "with"
                ) && let Some(s) = scopes.last_mut()
                {
                    s.1 = false;
                }
                match lw.as_str() {
                    "with" => {
                        // WITH [RECURSIVE] name [(cols)] AS [MATERIALIZED] ( ... ) [, ...]
                        let mut j = i + 1;
                        if word_is(t.get(j), "recursive") {
                            j += 1;
                        }
                        while let Some(SqlTok::Word(name) | SqlTok::Quoted(name)) = t.get(j) {
                            let name = name.to_ascii_lowercase();
                            let mut k = j + 1;
                            if t.get(k) == Some(&SqlTok::Punct(b'(')) {
                                k = skip_balanced(&t, k);
                            }
                            if !word_is(t.get(k), "as") {
                                break;
                            }
                            k += 1;
                            while word_is(t.get(k), "not") || word_is(t.get(k), "materialized") {
                                k += 1;
                            }
                            if t.get(k) != Some(&SqlTok::Punct(b'(')) {
                                break;
                            }
                            ctes.push(name);
                            k = skip_balanced(&t, k);
                            if t.get(k) == Some(&SqlTok::Punct(b',')) {
                                j = k + 1;
                                continue;
                            }
                            break;
                        }
                    }
                    "from" | "join" => {
                        let in_func = scopes.last().and_then(|f| f.0.as_deref()).is_some_and(|f| {
                            matches!(f, "extract" | "trim" | "substring" | "overlay")
                        });
                        let write = lw == "from" && delete_pending;
                        if lw == "from" {
                            delete_pending = false;
                        }
                        if !in_func {
                            if let Some(s) = scopes.last_mut() {
                                s.1 = true;
                            }
                            // A function (`unnest(...)`) is not a table.
                            if let Some((name, next)) = sql_table_name(&t, i + 1)
                                && t.get(next) != Some(&SqlTok::Punct(b'('))
                            {
                                add_sql_ref(&mut refs, &ctes, name, write, statement);
                            }
                        }
                    }
                    "into" => {
                        let mut j = i + 1;
                        if word_is(t.get(j), "table") {
                            j += 1;
                        }
                        if let Some((name, _)) = sql_table_name(&t, j) {
                            add_sql_ref(&mut refs, &ctes, name, true, statement);
                        }
                    }
                    "update" => {
                        let prev = i.checked_sub(1).and_then(|p| t.get(p));
                        let after_clause =
                            word_is(prev, "for") || word_is(prev, "do") || word_is(prev, "on");
                        if !after_clause {
                            let mut j = i + 1;
                            if word_is(t.get(j), "only") {
                                j += 1;
                            }
                            if let Some((name, _)) = sql_table_name(&t, j) {
                                add_sql_ref(&mut refs, &ctes, name, true, statement);
                            }
                        }
                    }
                    "delete" => delete_pending = true,
                    "table" => {
                        let prev = i.checked_sub(1).and_then(|p| t.get(p));
                        let ddl = matches!(prev, Some(SqlTok::Word(p)) if matches!(p.to_ascii_lowercase().as_str(), "create" | "alter" | "drop" | "truncate" | "temp" | "temporary" | "external" | "unlogged" | "global" | "local" | "transient" | "replace" | "overwrite" | "into" | "volatile" | "exists" | "if" | "iceberg" | "virtual"));
                        if ddl && !matches!(t.get(i + 1), Some(SqlTok::Punct(b'('))) {
                            let mut j = i + 1;
                            if word_is(t.get(j), "if") {
                                j += 1;
                                if word_is(t.get(j), "not") {
                                    j += 1;
                                }
                                if word_is(t.get(j), "exists") {
                                    j += 1;
                                }
                            }
                            if word_is(t.get(j), "only") {
                                j += 1;
                            }
                            // `INSERT INTO TABLE t` was already taken at INTO.
                            if !word_is(prev, "into")
                                && let Some((name, _)) = sql_table_name(&t, j)
                            {
                                add_sql_ref(&mut refs, &ctes, name, true, statement);
                            }
                        }
                    }
                    "view" => {
                        let mut back = 0;
                        let mut ddl = false;
                        while back < 5 && back < i {
                            back += 1;
                            if let SqlTok::Word(p) = &t[i - back] {
                                let p = p.to_ascii_lowercase();
                                if matches!(p.as_str(), "create" | "alter" | "drop") {
                                    ddl = true;
                                    break;
                                }
                                if !matches!(
                                    p.as_str(),
                                    "or" | "replace"
                                        | "materialized"
                                        | "temp"
                                        | "temporary"
                                        | "recursive"
                                        | "secure"
                                        | "if"
                                        | "not"
                                        | "exists"
                                ) {
                                    break;
                                }
                            }
                        }
                        if ddl {
                            let mut j = i + 1;
                            if word_is(t.get(j), "if") {
                                j += 1;
                                if word_is(t.get(j), "not") {
                                    j += 1;
                                }
                                if word_is(t.get(j), "exists") {
                                    j += 1;
                                }
                            }
                            if let Some((name, _)) = sql_table_name(&t, j) {
                                add_sql_ref(&mut refs, &ctes, name, true, statement);
                            }
                        }
                    }
                    "using" => {
                        // MERGE ... USING t, DELETE ... USING t; JOIN ... USING (col) has a paren.
                        if !matches!(t.get(i + 1), Some(SqlTok::Punct(b'(')))
                            && let Some((name, next)) = sql_table_name(&t, i + 1)
                            && t.get(next) != Some(&SqlTok::Punct(b'('))
                        {
                            add_sql_ref(&mut refs, &ctes, name, false, statement);
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
        i += 1;
    }
    mark_fills(&t[statement_start.min(t.len())..], &mut refs, statement);
    refs
}

/// Marks the written tables of statement `statement` as filled when the
/// statement creates or fills a table: its words include CREATE,
/// INSERT, MERGE or REPLACE, or it is a SELECT ... INTO.
fn mark_fills(tokens: &[SqlTok], refs: &mut [SqlRef], statement: u32) {
    let words: Vec<String> = tokens
        .iter()
        .filter_map(|t| match t {
            SqlTok::Word(w) => Some(w.to_ascii_lowercase()),
            _ => None,
        })
        .collect();
    let has = |w: &str| words.iter().any(|x| x == w);
    let fills = has("create")
        || has("insert")
        || has("merge")
        || has("replace")
        || (has("select") && has("into"));
    if !fills {
        return;
    }
    for r in refs.iter_mut() {
        if r.statement == statement && r.write {
            r.fills = true;
        }
    }
}

/// Words in SQL that are not keywords or functions of the kind a column
/// is never called.
const SQL_NOT_COLUMN: &[&str] = &[
    "select",
    "from",
    "where",
    "group",
    "order",
    "by",
    "having",
    "limit",
    "offset",
    "union",
    "intersect",
    "except",
    "all",
    "distinct",
    "as",
    "on",
    "using",
    "join",
    "inner",
    "left",
    "right",
    "full",
    "outer",
    "cross",
    "natural",
    "lateral",
    "and",
    "or",
    "not",
    "in",
    "is",
    "null",
    "like",
    "ilike",
    "between",
    "exists",
    "case",
    "when",
    "then",
    "else",
    "end",
    "asc",
    "desc",
    "with",
    "recursive",
    "insert",
    "into",
    "values",
    "update",
    "set",
    "delete",
    "merge",
    "create",
    "table",
    "view",
    "drop",
    "alter",
    "add",
    "truncate",
    "primary",
    "key",
    "foreign",
    "references",
    "default",
    "if",
    "unique",
    "index",
    "over",
    "partition",
    "rows",
    "range",
    "unbounded",
    "preceding",
    "following",
    "current",
    "row",
    "interval",
    "true",
    "false",
    "any",
    "some",
    "cast",
    "extract",
    "returning",
    "only",
    "window",
    "qualify",
    "fetch",
    "next",
    "first",
    "last",
    "nulls",
    "filter",
    "within",
    "int",
    "integer",
    "bigint",
    "smallint",
    "varchar",
    "char",
    "text",
    "real",
    "float",
    "double",
    "precision",
    "decimal",
    "numeric",
    "boolean",
    "bool",
    "date",
    "timestamp",
    "time",
    "json",
    "jsonb",
    "temp",
    "temporary",
    "replace",
    "materialized",
    "concurrently",
    "overwrite",
    "external",
    "location",
    "stored",
    "format",
    "partitioned",
    "clustered",
    "tablesample",
    "pivot",
    "unpivot",
    "for",
    "to",
    "of",
    "at",
    "zone",
    "both",
    "leading",
    "trailing",
    "collate",
    "escape",
    "similar",
    "glob",
    "regexp",
    "rlike",
    "div",
    "mod",
];

/// Words that may name a column in `src`'s SQL: not keywords, not
/// followed by `(` (functions) or `.` (a table or alias in front of a
/// column), and not the tables the statements name.
pub(crate) fn sql_columns(src: &str, refs: &[SqlRef]) -> Vec<String> {
    let cleaned = if src.contains("{{") || src.contains("{%") {
        dbt_pass(src, &mut Vec::new())
    } else {
        src.to_string()
    };
    let t = sql_lex(&cleaned);
    let tables: std::collections::BTreeSet<String> = refs
        .iter()
        .flat_map(|r| {
            r.table
                .rsplit('.')
                .map(str::to_lowercase)
                .collect::<Vec<_>>()
        })
        .collect();
    let mut out: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for (i, tok) in t.iter().enumerate() {
        let name = match tok {
            SqlTok::Word(w) => {
                if SQL_NOT_COLUMN.iter().any(|k| k.eq_ignore_ascii_case(w)) {
                    continue;
                }
                w
            }
            SqlTok::Quoted(w) => w,
            _ => continue,
        };
        if matches!(t.get(i + 1), Some(SqlTok::Punct(b'(' | b'.'))) {
            continue;
        }
        let lower = name.to_lowercase();
        if lower == "__jinja__" || tables.contains(&lower) || lower.is_empty() {
            continue;
        }
        out.insert(lower);
        if out.len() >= MAX_COLUMN_WORDS {
            break;
        }
    }
    out.into_iter().collect()
}

fn skip_balanced(t: &[SqlTok], open: usize) -> usize {
    let mut depth = 0i32;
    let mut i = open;
    while i < t.len() {
        match t[i] {
            SqlTok::Punct(b'(') => depth += 1,
            SqlTok::Punct(b')') => {
                depth -= 1;
                if depth == 0 {
                    return i + 1;
                }
            }
            _ => {}
        }
        i += 1;
    }
    t.len()
}

/// Regression tests for the findings of the fuzz run of phase 0c
/// (docs/history/34-graph-parser-fuzzing.md).
#[cfg(test)]
mod fuzz_regressions {
    use super::*;
    use std::time::{Duration, Instant};

    /// The first version of `unescape`: each `\u{` looks for its own `}`.
    fn reference_unescape(raw: &[u8], raw_string: bool) -> String {
        if raw_string || !raw.contains(&b'\\') {
            return String::from_utf8_lossy(raw).into_owned();
        }
        let hex = |s: &[u8]| -> Option<u32> {
            std::str::from_utf8(s)
                .ok()
                .and_then(|h| u32::from_str_radix(h, 16).ok())
        };
        let mut out: Vec<u8> = Vec::new();
        let mut i = 0;
        while i < raw.len() {
            if raw[i] != b'\\' || i + 1 >= raw.len() {
                out.push(raw[i]);
                i += 1;
                continue;
            }
            let c = raw[i + 1];
            let (ch, used): (Option<char>, usize) = match c {
                b'\\' | b'"' | b'\'' => (Some(c as char), 2),
                b'n' => (Some('\n'), 2),
                b't' => (Some('\t'), 2),
                b'r' => (Some('\r'), 2),
                b'0' => (Some('\0'), 2),
                b'x' => match raw.get(i + 2..i + 4).and_then(hex) {
                    Some(v) => (char::from_u32(v), 4),
                    None => (None, 0),
                },
                b'u' if raw.get(i + 2) == Some(&b'{') => {
                    match raw[i + 3..].iter().position(|&x| x == b'}') {
                        Some(end) => (
                            hex(&raw[i + 3..i + 3 + end]).and_then(char::from_u32),
                            end + 4,
                        ),
                        None => (None, 0),
                    }
                }
                b'u' => match raw.get(i + 2..i + 6).and_then(hex) {
                    Some(v) => (char::from_u32(v), 6),
                    None => (None, 0),
                },
                b'U' => match raw.get(i + 2..i + 10).and_then(hex) {
                    Some(v) => (char::from_u32(v), 10),
                    None => (None, 0),
                },
                _ => (None, 0),
            };
            match ch {
                Some(ch) => {
                    let mut buf = [0u8; 4];
                    out.extend_from_slice(ch.encode_utf8(&mut buf).as_bytes());
                    i += used;
                }
                None => {
                    out.push(b'\\');
                    i += 1;
                }
            }
        }
        String::from_utf8_lossy(&out).into_owned()
    }

    /// The first version of `dbt_pass`: each search starts again at the
    /// beginning of what is left.
    fn reference_dbt_pass(src: &str, refs: &mut Vec<SqlRef>) -> String {
        let mut out = String::with_capacity(src.len());
        let mut rest = src;
        while let Some(open) = rest.find("{{").or_else(|| rest.find("{%")) {
            out.push_str(&rest[..open]);
            let is_expr = rest[open..].starts_with("{{");
            let close_pat = if is_expr { "}}" } else { "%}" };
            let Some(end) = rest[open + 2..].find(close_pat) else {
                rest = &rest[open + 2..];
                continue;
            };
            let body = &rest[open + 2..open + 2 + end];
            if is_expr {
                let literals: Vec<&str> = body
                    .split(['\'', '"'])
                    .enumerate()
                    .filter(|(i, _)| i % 2 == 1)
                    .map(|(_, s)| s)
                    .collect();
                let call = body.trim_start().split('(').next().unwrap_or("").trim();
                match (call, literals.as_slice()) {
                    ("ref", [name]) | ("ref", [_, name]) => refs.push(SqlRef {
                        table: (*name).to_string(),
                        write: false,
                        origin: "dbt ref".to_string(),
                        statement: 0,
                        fills: false,
                    }),
                    ("source", [schema, table]) => refs.push(SqlRef {
                        table: format!("{schema}.{table}"),
                        write: false,
                        origin: "dbt source".to_string(),
                        statement: 0,
                        fills: false,
                    }),
                    _ => {}
                }
                out.push_str(" __jinja__ ");
            } else {
                out.push(' ');
            }
            rest = &rest[open + 2 + end + 2..];
        }
        out.push_str(rest);
        out
    }

    /// Random strings from a small alphabet, the same on every run.
    fn random_strings(alphabet: &[&str], count: usize, max_pieces: usize) -> Vec<String> {
        let mut state = 0x9E37_79B9_7F4A_7C15u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        (0..count)
            .map(|_| {
                let n = (next() % max_pieces as u64) as usize;
                (0..n)
                    .map(|_| alphabet[(next() % alphabet.len() as u64) as usize])
                    .collect()
            })
            .collect()
    }

    fn within(limit: Duration, what: &str, run: impl FnOnce()) {
        let start = Instant::now();
        run();
        let took = start.elapsed();
        assert!(took < limit, "{what} took {took:?}, the limit is {limit:?}");
    }

    #[test]
    fn unescape_reads_the_escapes_it_knows() {
        assert_eq!(
            unescape(br"a\u{41}b\x41B\U00000043\n\\", false),
            "aAbABC\n\\"
        );
        assert_eq!(unescape(br"\u{1F600}", false), "\u{1F600}");
        // No `}`, or not hex: left as written.
        assert_eq!(unescape(br"\u{41", false), r"\u{41");
        assert_eq!(unescape(br"\u{zz}", false), r"\u{zz}");
        assert_eq!(unescape(br"\u{\u{41}", false), r"\u{A");
        // Leading zeros and a `+` sign: `from_str_radix` takes both, so
        // the escape keeps its meaning however many zeros it has.
        assert_eq!(unescape(br"\u{00000000000000000041}", false), "A");
        assert_eq!(unescape(br"\u{+41}", false), "A");
        assert_eq!(unescape(br"\u{+}", false), r"\u{+}");
        assert_eq!(unescape(br"\u{1FFFFFFFFF}", false), r"\u{1FFFFFFFFF}");
    }

    #[test]
    fn unescape_gives_what_the_first_version_gave() {
        let pieces = [
            "\\",
            "u",
            "{",
            "}",
            "x",
            "U",
            "4",
            "1",
            "F",
            "0",
            "n",
            "\"",
            "a",
            " ",
            "\\u{",
            "{41}",
            "\\x4",
            "\\U0001",
            "é",
            "+",
            "00000000000000000000",
            "FFFFFFFFF",
        ];
        for s in random_strings(&pieces, 4000, 24) {
            assert_eq!(
                unescape(s.as_bytes(), false),
                reference_unescape(s.as_bytes(), false),
                "{s:?}"
            );
        }
    }

    /// A string of 150,000 `\u{` with no `}` made the first version look to
    /// the end of the string 150,000 times (found by `fuzz_tests`: the
    /// token `\u{` repeated 10,000 times, in every language).
    #[test]
    fn a_run_of_unicode_escape_openers_takes_linear_time() {
        let body = "\\u{".repeat(150_000);
        for lang in [
            Lang::Python,
            Lang::Js,
            Lang::Java,
            Lang::Go,
            Lang::Rust,
            Lang::R,
        ] {
            let src = format!("x = \"{body}\"\n");
            within(Duration::from_secs(10), lang.name(), || {
                let _ = analyze(lang, &src);
            });
        }
        // The same run, ending in one `}`: one scan finds it for all.
        let closed = format!("x = \"{body}41}}\"\n");
        within(Duration::from_secs(10), "closed", || {
            let _ = analyze(Lang::Python, &closed);
        });
    }

    #[test]
    fn adjacent_python_literals_are_one_string() {
        let f = analyze(
            Lang::Python,
            "pd.read_csv(\"data/\" \"x\"\n    \".csv\")\nopen(\"a\" 'b.csv', \"w\")\n",
        );
        let paths: Vec<&str> = f.accesses.iter().map(|a| a.path.as_str()).collect();
        assert_eq!(paths, ["data/x.csv", "ab.csv"]);
    }

    /// 300,000 adjacent literals: the first version copied the joined
    /// string for each one.
    #[test]
    fn a_run_of_adjacent_python_literals_takes_linear_time() {
        let src = format!("f = open({}\".csv\")\n", "\"abcdefgh\" ".repeat(300_000));
        within(Duration::from_secs(10), "adjacent literals", || {
            let _ = analyze(Lang::Python, &src);
        });
    }

    #[test]
    fn dbt_pass_gives_what_the_first_version_gave() {
        let pieces = [
            "{{",
            "}}",
            "{%",
            "%}",
            "{",
            "}",
            "%",
            " ",
            "ref(",
            "'a'",
            "\"b\"",
            ")",
            "source(",
            ",",
            "x",
            "\n",
            "SELECT ",
            "{{ ref('m') }}",
            "{% if x %}",
        ];
        for s in random_strings(&pieces, 4000, 20) {
            let (mut a, mut b) = (Vec::new(), Vec::new());
            let new = dbt_pass(&s, &mut a);
            let old = reference_dbt_pass(&s, &mut b);
            assert_eq!(new, old, "{s:?}");
            assert_eq!(a, b, "{s:?}");
        }
    }

    /// 100,000 `{{` with no `}}`, 100,000 `{%` blocks with no `{{`, and
    /// 100,000 `{%` with no `%}` each made the first version search to the
    /// end of the text for every opener (found by `fuzz_tests` in the
    /// target `code_sql`, which did not finish).
    #[test]
    fn dbt_markers_in_long_runs_take_linear_time() {
        for (what, src) in [
            ("open braces", "{{".repeat(100_000)),
            ("blocks", "{% x %}".repeat(100_000)),
            ("open blocks", "{%".repeat(100_000)),
            ("mixed", "{{ {% }} %}".repeat(30_000)),
        ] {
            within(Duration::from_secs(10), what, || {
                let _ = sql_refs(&src);
                let _ = analyze(Lang::Sql, &src);
            });
        }
    }

    // ---- The call engine of the first version, to check the new one ----

    /// A string literal passed directly to a call.
    struct RefArgStr {
        index: usize,
        keyword: Option<String>,
        text: String,
    }

    struct RefFrame {
        chain: String,
        kind: Kind,
        /// Brackets and braces hold literals, not arguments.
        literal: bool,
        strings: Vec<RefArgStr>,
        /// Which argument the next token belongs to, and the name it was
        /// given (`mode="w"`).
        arg_index: usize,
        keyword: Option<String>,
        /// Paths named by Neutral calls inside, waiting for this call's
        /// kind.
        pending: Vec<(String, String)>,
    }
    fn ref_call_name(toks: &[Tok], open: usize, lang: Lang) -> Option<(String, String)> {
        let mut j = open;
        // Rust macros: name ! (
        if lang == Lang::Rust && j >= 2 && toks[j - 1] == Tok::Punct(b'!') {
            j -= 1;
        }
        let Tok::Ident(name) = toks.get(j.checked_sub(1)?)? else {
            return None;
        };
        let mut chain = name.clone();
        let mut k = j - 1;
        loop {
            // `a.b` or `a::b`
            if k >= 2
                && toks[k - 1] == Tok::Punct(b'.')
                && lang != Lang::R
                && let Tok::Ident(prev) = &toks[k - 2]
            {
                chain = format!("{prev}.{chain}");
                k -= 2;
                continue;
            }
            if k >= 3
                && toks[k - 1] == Tok::Punct(b':')
                && toks[k - 2] == Tok::Punct(b':')
                && let Tok::Ident(prev) = &toks[k - 3]
            {
                chain = format!("{prev}::{chain}");
                k -= 3;
                continue;
            }
            break;
        }
        if defines(k.checked_sub(1).and_then(|p| toks.get(p))) {
            return None;
        }
        Some((name.clone(), chain))
    }
    /// Runs the call engine over the tokens of one source file.
    fn ref_engine(lang: Lang, toks: &[Tok], facts: &mut CodeFacts, sql_strings: &mut Vec<String>) {
        let mut stack: Vec<RefFrame> = Vec::new();
        for i in 0..toks.len() {
            match &toks[i] {
                Tok::Punct(b'(') => {
                    let (chain, kind) = match ref_call_name(toks, i, lang) {
                        Some((name, chain)) => {
                            let kind = classify(lang, &name, &chain);
                            (chain, kind)
                        }
                        None => (String::new(), Kind::None),
                    };
                    stack.push(RefFrame {
                        chain,
                        kind,
                        literal: false,
                        strings: Vec::new(),
                        arg_index: 0,
                        keyword: None,
                        pending: Vec::new(),
                    });
                }
                Tok::Punct(b'[') | Tok::Punct(b'{') => stack.push(RefFrame {
                    chain: String::new(),
                    kind: Kind::None,
                    literal: true,
                    strings: Vec::new(),
                    arg_index: 0,
                    keyword: None,
                    pending: Vec::new(),
                }),
                Tok::Punct(b',') => {
                    if let Some(top) = stack.last_mut() {
                        top.arg_index += 1;
                        top.keyword = None;
                    }
                }
                Tok::Ident(w) => {
                    // `name=` starting an argument.
                    let starts_arg = matches!(
                        toks[..i].iter().rev().find(|t| **t != Tok::Newline),
                        Some(Tok::Punct(b'(' | b','))
                    );
                    if starts_arg
                        && toks.get(i + 1) == Some(&Tok::Punct(b'='))
                        && toks.get(i + 2) != Some(&Tok::Punct(b'='))
                        && let Some(top) = stack.last_mut()
                        && !top.literal
                    {
                        top.keyword = Some(w.clone());
                    }
                }
                Tok::Punct(b')') | Tok::Punct(b']') | Tok::Punct(b'}') => {
                    let Some(f) = stack.pop() else { continue };
                    ref_finish(lang, toks, i, f, stack.last_mut(), facts);
                }
                Tok::Str(s) => {
                    if looks_like_sql(s) {
                        sql_strings.push(s.clone());
                    }
                    if let Some(top) = stack.last_mut()
                        && !top.literal
                        && top.strings.len() < 8
                    {
                        top.strings.push(RefArgStr {
                            index: top.arg_index,
                            keyword: top.keyword.clone(),
                            text: s.clone(),
                        });
                    }
                }
                _ => {}
            }
        }
        while let Some(f) = stack.pop() {
            let at = toks.len().saturating_sub(1);
            ref_finish(lang, toks, at, f, stack.last_mut(), facts);
        }
    }

    fn ref_finish(
        lang: Lang,
        toks: &[Tok],
        close: usize,
        f: RefFrame,
        parent: Option<&mut RefFrame>,
        facts: &mut CodeFacts,
    ) {
        let first_path = f
            .strings
            .iter()
            .find(|a| {
                path_like(&a.text)
                    && a.keyword.as_deref().is_none_or(|k| {
                        !NON_PATH_KEYWORDS.contains(&k.to_ascii_lowercase().as_str())
                    })
            })
            .map(|a| a.text.clone());
        match f.kind {
            Kind::Read | Kind::Write | Kind::OpenMode => {
                let write = match f.kind {
                    Kind::Write => true,
                    Kind::OpenMode => {
                        let mode = f
                            .strings
                            .iter()
                            .find(|a| a.keyword.as_deref() == Some("mode"))
                            .or_else(|| {
                                f.strings
                                    .iter()
                                    .find(|a| a.index == 1 && a.keyword.is_none())
                            });
                        open_writes(mode.map(|a| &a.text))
                    }
                    _ => false,
                };
                for (path, _) in f.pending.iter() {
                    push_access(&mut facts.accesses, path.clone(), write, f.chain.clone());
                }
                if let Some(p) = first_path {
                    push_access(&mut facts.accesses, p, write, f.chain.clone());
                }
            }
            Kind::Neutral => {
                let mut paths: Vec<(String, String)> = f.pending;
                // `os.path.join("data", "raw", "x.csv")` names data/raw/x.csv.
                let parts: Vec<&str> = f
                    .strings
                    .iter()
                    .filter(|a| {
                        a.keyword.as_deref().is_none_or(|k| {
                            !NON_PATH_KEYWORDS.contains(&k.to_ascii_lowercase().as_str())
                        })
                    })
                    .map(|a| a.text.as_str())
                    .collect();
                let joined = join_parts(&parts);
                match joined {
                    Some(j) if parts.len() >= 2 && path_like(&j) => {
                        paths.push((j, f.chain.clone()))
                    }
                    _ => {
                        if let Some(p) = first_path {
                            paths.push((p, f.chain.clone()));
                        }
                    }
                }
                match chained_kind(toks, close, lang) {
                    Some(k) => {
                        let write = match k {
                            Kind::Write => true,
                            Kind::OpenMode => {
                                // `Path("x").open("w")`: the mode is in the next call.
                                let mut j = close + 4;
                                let mut mode = None;
                                while let Some(t) = toks.get(j) {
                                    if let Tok::Str(m) = t {
                                        let keyword = j >= 2 && toks[j - 1] == Tok::Punct(b'=');
                                        if !keyword
                                            || matches!(&toks[j - 2], Tok::Ident(k) if k == "mode")
                                        {
                                            mode = Some(m.clone());
                                            break;
                                        }
                                    }
                                    if matches!(t, Tok::Punct(b')')) {
                                        break;
                                    }
                                    j += 1;
                                }
                                open_writes(mode.as_ref())
                            }
                            _ => false,
                        };
                        for (p, c) in paths {
                            push_access(&mut facts.accesses, p, write, c);
                        }
                    }
                    // Not read or written here: the enclosing call decides, and
                    // a path nothing consumes is left to the plain file-name
                    // references.
                    None => {
                        if let Some(par) = parent {
                            par.pending.extend(paths);
                        }
                    }
                }
            }
            Kind::Import => {
                if let Some(m) = f.strings.first().map(|a| &a.text)
                    && importable(lang, m)
                    && facts.imports.len() < MAX_FACTS
                {
                    facts.imports.push(Import {
                        module: m.clone(),
                        names: Vec::new(),
                        dots: 0,
                        dynamic: true,
                    });
                }
            }
            Kind::None => {
                if let Some(par) = parent {
                    par.pending.extend(f.pending);
                    // `(name + ".csv")` is one expression, not a call: its
                    // strings belong to the call around it.
                    if f.chain.is_empty() && !f.literal && !par.literal {
                        for a in f.strings {
                            par.strings.push(RefArgStr {
                                index: par.arg_index,
                                keyword: par.keyword.clone(),
                                text: a.text,
                            });
                        }
                    }
                }
            }
        }
    }

    /// Random nested expressions: strings, names, bare parentheses, calls
    /// that read, write or name paths, keyword arguments, lists and
    /// chained `.open(` calls. Some are cut at a random point, which
    /// leaves frames open at the end. The same on every run.
    fn nested_sources(count: usize) -> Vec<String> {
        struct Gen(u64);
        impl Gen {
            fn below(&mut self, n: usize) -> usize {
                self.0 ^= self.0 << 13;
                self.0 ^= self.0 >> 7;
                self.0 ^= self.0 << 17;
                (self.0 % n as u64) as usize
            }
            fn expr(&mut self, depth: usize, out: &mut String) {
                const STRINGS: &[&str] = &[
                    "\"a.csv\"",
                    "\"b.txt\"",
                    "\"data\"",
                    "\"w\"",
                    "\"r\"",
                    "\"/x.csv\"",
                    "\"\"",
                    "\"  y.json  \"",
                ];
                const CALLS: &[&str] = &[
                    "open",
                    "pd.read_csv",
                    "os.path.join",
                    "Path",
                    "f",
                    "importlib.import_module",
                    "df.to_csv",
                    "fs.readFileSync",
                    "require",
                    "np.save",
                ];
                let pick = if depth >= 5 {
                    self.below(2)
                } else {
                    self.below(9)
                };
                match pick {
                    0 => out.push_str(STRINGS[self.below(STRINGS.len())]),
                    1 => out.push('x'),
                    2 | 7 | 8 => {
                        out.push('(');
                        self.list(depth, " + ", out);
                        out.push(')');
                    }
                    3 | 4 => {
                        out.push_str(CALLS[self.below(CALLS.len())]);
                        out.push('(');
                        self.list(depth, ", ", out);
                        out.push(')');
                    }
                    5 => {
                        out.push('[');
                        self.list(depth, ", ", out);
                        out.push(']');
                    }
                    _ => {
                        out.push_str("Path(");
                        self.expr(depth + 1, out);
                        out.push_str(").open(");
                        self.list(depth, ", ", out);
                        out.push(')');
                    }
                }
            }
            fn list(&mut self, depth: usize, sep: &str, out: &mut String) {
                for k in 0..self.below(4) {
                    if k > 0 {
                        out.push_str(sep);
                    }
                    match self.below(6) {
                        0 => out.push_str("mode="),
                        1 => out.push_str("encoding="),
                        _ => {}
                    }
                    self.expr(depth + 1, out);
                }
            }
        }
        let mut g = Gen(0x2545_F491_4F6C_DD1D);
        (0..count)
            .map(|_| {
                let mut s = String::from("x = ");
                for _ in 0..1 + g.below(3) {
                    g.expr(0, &mut s);
                    s.push('\n');
                }
                if g.below(3) == 0 {
                    // Cut at a character boundary (the text is ASCII).
                    let at = g.below(s.len());
                    s.truncate(at);
                }
                s
            })
            .collect()
    }

    /// What the engine finds in a source: accesses, dynamic imports and
    /// SQL strings.
    fn engine_facts(
        lang: Lang,
        src: &str,
        first_version: bool,
    ) -> (Vec<Access>, Vec<Import>, Vec<String>) {
        let toks = lex(lang, src);
        let mut facts = CodeFacts::default();
        let mut sql = Vec::new();
        if first_version {
            ref_engine(lang, &toks, &mut facts, &mut sql);
        } else {
            engine(lang, &toks, &mut facts, &mut sql);
        }
        (facts.accesses, facts.imports, sql)
    }

    /// The new engine gives what the first version gave, on random mixes
    /// of calls, brackets, strings and keywords, and on the committed
    /// code fixtures.
    #[test]
    fn the_engine_gives_what_the_first_version_gave() {
        let pieces = [
            "(",
            ")",
            "[",
            "]",
            "{",
            "}",
            ",",
            " ",
            "\n",
            "\"a.csv\"",
            "\"data\"",
            "'b.txt'",
            "\"w\"",
            "\"r\"",
            "\"/x.csv\"",
            "\"\"",
            "\"  \"",
            "mode=",
            "encoding=",
            "sep=",
            "x",
            "=",
            ".",
            "::",
            "!",
            "open",
            "read_csv",
            "pd.",
            "os.path.join",
            "Path",
            ".open(",
            "to_csv",
            "fs.",
            "readFileSync",
            "require",
            "import_module",
            "importlib.",
            "\"SELECT a FROM t\"",
            "+",
            "def ",
            "fn ",
            "File",
            "new ",
            "d3.csv",
            "fetch",
            "Path(\"a.csv\").open(\"w\")",
        ];
        let langs = [
            Lang::Python,
            Lang::Js,
            Lang::Java,
            Lang::Go,
            Lang::Rust,
            Lang::R,
        ];
        let mut sources = random_strings(&pieces, 3000, 40);
        sources.extend(nested_sources(4000));
        // Blocks of strings that move through two levels, in each order.
        for s in [
            "pd.read_csv(((\"a.csv\" + \"b.txt\") + (\"c.csv\" + \"d.txt\")))",
            "pd.read_csv(((\"a.csv\" + \"b.txt\" + \"e.csv\") + (\"c.csv\" + \"d.txt\")))",
            "pd.read_csv(((\"a.csv\" + \"b.txt\") + (\"c.csv\" + \"d.txt\" + \"e.csv\")))",
            "os.path.join(((\"a\" + \"b\") + (\"c\" + \"d.csv\")))",
            "os.path.join(\"/r\", ((\"a\" + \"b\") + \"q\" + (\"c\" + \"/d.csv\")))",
            "open((\"a.csv\" + (\"b.txt\" + \"c.csv\")), mode=\"w\")",
            "open(x, ((\"w\" + \"r\") + (\"a\" + \"b\")))",
            "f(Path((\"a\" + \"b.csv\")), Path(\"c.csv\")).to_csv(((\"d.csv\" + \"e\") + \"f\"))",
            // Paths that Neutral calls name, passed up by bare parentheses.
            "open(((Path(\"a.csv\"), Path(\"b.csv\")), (Path(\"c.csv\"), Path(\"d.csv\"), Path(\"e.csv\"))))",
            "open(((Path(\"a.csv\"), Path(\"b.csv\"), Path(\"c.csv\")), (Path(\"d.csv\"), Path(\"e.csv\"))))",
            "df.to_csv((Path(\"a.csv\"), (Path(\"b.csv\"), (Path(\"c.csv\"), Path(\"d.csv\")))))",
        ] {
            sources.push(format!("x = {s}\n"));
            sources.push(format!("x = {}", &s[..s.len() - 2]));
        }
        for lang in langs {
            for s in &sources {
                assert_eq!(
                    engine_facts(lang, s, false),
                    engine_facts(lang, s, true),
                    "{} {s:?}",
                    lang.name()
                );
            }
        }
        let dir =
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/edge_graph_code");
        let mut checked = 0;
        let mut files = Vec::new();
        let mut dirs = vec![dir];
        while let Some(d) = dirs.pop() {
            for entry in std::fs::read_dir(&d).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    dirs.push(path);
                } else {
                    files.push(path);
                }
            }
        }
        files.sort();
        for path in files {
            let Some(lang) = path
                .extension()
                .and_then(|e| e.to_str())
                .and_then(language_of)
            else {
                continue;
            };
            if lang == Lang::Sql {
                continue;
            }
            let src = std::fs::read_to_string(&path).unwrap();
            assert_eq!(
                engine_facts(lang, &src, false),
                engine_facts(lang, &src, true),
                "{path:?}"
            );
            checked += 1;
        }
        assert!(checked >= 5, "{checked} code fixtures");
    }

    /// Nested bare parentheses that each hold a string, a long string
    /// inside many open parentheses, nested Neutral calls, a long dotted
    /// call, and a run of `Path(x].open(` with no string and no `)` after
    /// it: each took time that grew with the square of its size (found by
    /// `fuzz_tests`: `code_rust`, by the pair probe, and by review). Nested
    /// plain calls (`f("a.csv", `) are timed too.
    /// A string after each call (`Path("a.csv"].open(`) ends each search for
    /// the mode at once, so that shape was never slow.
    #[test]
    fn deep_frames_and_long_chains_take_linear_time() {
        let long = " ".repeat(200_000);
        let cases = [
            (
                "nested strings",
                format!("x = {}\n", "(\"a\" ".repeat(50_000)),
            ),
            (
                "nested paths",
                format!("x = {}\n", "(\"a.csv\" ".repeat(50_000)),
            ),
            (
                "open parens and a long string",
                format!("x = {}\"{long}x.csv\"\n", "(".repeat(20_000)),
            ),
            (
                "nested calls",
                format!("x = {}\n", "f(\"a.csv\", ".repeat(50_000)),
            ),
            (
                "nested neutral calls",
                format!("x = {}\n", "(Path(\"a.csv\") ".repeat(30_000)),
            ),
            (
                "dotted call",
                format!("x = {}f(\"a.csv\")\n", "a.".repeat(200_000)),
            ),
            (
                "chained open",
                format!("x = {}\n", "Path(x].open(".repeat(30_000)),
            ),
        ];
        for (what, src) in &cases {
            for lang in [Lang::Python, Lang::Js, Lang::Rust] {
                within(
                    Duration::from_secs(10),
                    &format!("{what} ({})", lang.name()),
                    || {
                        let _ = analyze(lang, src);
                    },
                );
            }
        }
    }
}
