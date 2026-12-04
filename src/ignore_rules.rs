//! The rules of `.gitignore` files (gitignore(5)) and of `.sniff-rs-ignore`
//! files, for the folder walk of `sniff-rs graph`. The design and its
//! verification are in `docs/history/37-graph-ignore-files.md`.
//!
//! The parser and the matcher follow git's own code (`dir.c` and
//! `wildmatch.c`), not only its manual page, because the manual leaves out
//! cases that git decides one way:
//!
//! - A line is cut at a NUL byte. A UTF-8 byte order mark at the start of a
//!   file is skipped. A carriage return before the line end is removed.
//! - Only spaces are trailing white space (not tabs). A backslash keeps the
//!   space after it.
//! - A pattern is a string of bytes, and a path is too: `?` matches one byte,
//!   not one character. The character classes (`[:alpha:]` ...) hold ASCII
//!   bytes only.
//! - An unclosed `[`, an unknown `[:name:]` and a pattern that ends in a
//!   backslash never match.
//! - `**` is special only after the start of the pattern or a `/`, and
//!   before its end, a `/` or `\/`. Any other run of stars is one `*`: so
//!   `a**/b` is `a*/b` (git 2.52, checked by the oracle).
//!
//! The matcher runs the pattern as a set of states over the path, so a
//! pattern with many `*` is never exponential.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};

pub(crate) const GITIGNORE: &str = ".gitignore";
pub(crate) const SNIFF_IGNORE: &str = ".sniff-rs-ignore";

/// git does not read an ignore file larger than this (100 MiB), and
/// neither does this walk.
const MAX_FILE_BYTES: u64 = 100 * 1024 * 1024;

/// The most bytes read of a `.git` file or a `commondir` file: each holds
/// one path.
const MAX_POINTER_BYTES: u64 = 64 * 1024;

// ---------------------------------------------------------------------------
// The glob matcher (wildmatch with WM_PATHNAME)
// ---------------------------------------------------------------------------

/// One step of a compiled glob.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Tok {
    /// One byte, exactly.
    Byte(u8),
    /// `?`: one byte that is not `/`.
    One,
    /// `[...]`: one byte of the set. A class never matches `/`.
    Class([u64; 4]),
    /// `*`: any bytes, but no `/`.
    Star,
    /// `**` at the end, or before `\/`: any bytes, `/` too.
    AnyStar,
    /// The start of `**/` (the slash included), which matches nothing, or
    /// any bytes that end in `/`. It reads no byte: it goes on to
    /// `DirsLoop`, or skips `DirsLoop` (no folder at all).
    DirsStart,
    /// The rest of `**/`: any bytes, and a `/` to end.
    DirsLoop,
}

fn set_has(set: &[u64; 4], b: u8) -> bool {
    set[usize::from(b >> 6)] & (1u64 << (b & 63)) != 0
}

fn set_add(set: &mut [u64; 4], b: u8) {
    set[usize::from(b >> 6)] |= 1u64 << (b & 63);
}

/// The length of the start of `p` that holds no `*`, `?`, `[` or `\`
/// (git's `simple_length`).
fn literal_len(p: &[u8]) -> usize {
    p.iter()
        .position(|b| matches!(b, b'*' | b'?' | b'[' | b'\\'))
        .unwrap_or(p.len())
}

/// The bytes of a named class, as git's `sane_ctype` table defines them
/// (ASCII only; `space` is tab, line feed, carriage return and space).
fn named_class(name: &[u8], set: &mut [u64; 4]) -> bool {
    let test: fn(u8) -> bool = match name {
        b"alnum" => |c| c.is_ascii_alphanumeric(),
        b"alpha" => |c| c.is_ascii_alphabetic(),
        b"blank" => |c| c == b' ' || c == b'\t',
        b"cntrl" => |c| c < 0x20 || c == 0x7f,
        b"digit" => |c| c.is_ascii_digit(),
        b"graph" => |c| (0x21..=0x7e).contains(&c),
        b"lower" => |c| c.is_ascii_lowercase(),
        b"print" => |c| (0x20..=0x7e).contains(&c),
        b"punct" => |c| c.is_ascii_punctuation(),
        b"space" => |c| matches!(c, b'\t' | b'\n' | b'\r' | b' '),
        b"upper" => |c| c.is_ascii_uppercase(),
        b"xdigit" => |c| c.is_ascii_hexdigit(),
        _ => return false,
    };
    for c in 0..=127u8 {
        if test(c) {
            set_add(set, c);
        }
    }
    true
}

/// For each index of `p`, the index of the first `]` at or after it
/// (`p.len()` when there is none).
fn next_closers(p: &[u8]) -> Vec<usize> {
    let mut out = vec![p.len(); p.len() + 1];
    for i in (0..p.len()).rev() {
        out[i] = if p[i] == b']' { i } else { out[i + 1] };
    }
    out
}

/// Reads the bracket expression that starts at `p[at]` (a `[`). Returns the
/// set and the index after its `]`, or `None` when git treats it as
/// invalid (no closing `]`, or an unknown `[:name:]`). A port of the `[`
/// case of git's `dowild`. `closers` is `next_closers(p)`: git scans for
/// the `]` of each `[:`, which costs (length)^2 on a line of `[:[:[:`;
/// the table gives the same index at once.
fn parse_class(p: &[u8], at: usize, closers: &[usize]) -> Option<([u64; 4], usize)> {
    let mut set = [0u64; 4];
    let mut k = at + 1;
    let mut c = *p.get(k)?;
    if c == b'^' {
        c = b'!';
    }
    let negated = c == b'!';
    if negated {
        k += 1;
        c = *p.get(k)?;
    }
    let mut prev: u8 = 0;
    loop {
        if c == b'\\' {
            k += 1;
            c = *p.get(k)?;
            set_add(&mut set, c);
        } else if c == b'-' && prev != 0 && p.get(k + 1).is_some_and(|&n| n != b']') {
            k += 1;
            c = p[k];
            if c == b'\\' {
                k += 1;
                c = *p.get(k)?;
            }
            for b in prev..=c {
                set_add(&mut set, b);
            }
            // The next item can't continue this range.
            c = 0;
        } else if c == b'[' && p.get(k + 1) == Some(&b':') {
            let s = k + 2;
            let e = closers[s.min(p.len())];
            if e >= p.len() {
                return None;
            }
            if e <= s || p[e - 1] != b':' {
                // Not `[:name:]`: the `[` is an ordinary member.
                set_add(&mut set, b'[');
                c = b'[';
            } else {
                if !named_class(&p[s..e - 1], &mut set) {
                    return None;
                }
                k = e;
                c = 0;
            }
        } else {
            set_add(&mut set, c);
        }
        prev = c;
        k += 1;
        c = *p.get(k)?;
        if c == b']' {
            break;
        }
    }
    if negated {
        for w in &mut set {
            *w = !*w;
        }
    }
    Some((set, k + 1))
}

/// Compiles a glob, as git's `wildmatch` reads it with `WM_PATHNAME`.
/// `None` means a pattern that never matches.
fn compile(p: &[u8]) -> Option<Vec<Tok>> {
    compile_after(p, None)
}

/// Compiles the part of a pattern after its literal start. `before` is the
/// last byte of that start (`None` when there is none): it decides whether
/// a `**` at the start of `p` follows a `/`.
fn compile_after(p: &[u8], before: Option<u8>) -> Option<Vec<Tok>> {
    let mut toks = Vec::new();
    let mut closers: Option<Vec<usize>> = None;
    let mut i = 0;
    while i < p.len() {
        match p[i] {
            b'\\' => {
                // A backslash at the end is invalid: it never matches.
                toks.push(Tok::Byte(*p.get(i + 1)?));
                i += 2;
            }
            b'?' => {
                toks.push(Tok::One);
                i += 1;
            }
            b'[' => {
                let closers = closers.get_or_insert_with(|| next_closers(p));
                let (set, next) = parse_class(p, i, closers)?;
                toks.push(Tok::Class(set));
                i = next;
            }
            b'*' => {
                let mut j = i;
                while j < p.len() && p[j] == b'*' {
                    j += 1;
                }
                // `**` is special only after the start or a `/`, and before
                // the end, a `/` or `\/`. Any other run of stars is one `*`.
                let after_slash = match i {
                    0 => before.is_none_or(|b| b == b'/'),
                    _ => p[i - 1] == b'/',
                };
                if j - i >= 2 && after_slash && j == p.len() {
                    toks.push(Tok::AnyStar);
                    i = j;
                } else if j - i >= 2 && after_slash && p[j] == b'/' {
                    // `**/**/` matches what one `**/` matches.
                    if toks.last() != Some(&Tok::DirsLoop) {
                        toks.push(Tok::DirsStart);
                        toks.push(Tok::DirsLoop);
                    }
                    i = j + 1;
                } else if j - i >= 2 && after_slash && p[j] == b'\\' && p.get(j + 1) == Some(&b'/')
                {
                    toks.push(Tok::AnyStar);
                    i = j;
                } else {
                    toks.push(Tok::Star);
                    i = j;
                }
            }
            b => {
                toks.push(Tok::Byte(b));
                i += 1;
            }
        }
    }
    Some(toks)
}

/// Adds the states that an empty match reaches from the states in
/// `lo..=hi`, and returns the new highest state. An empty match only moves
/// a state forward (one state, or two from `DirsStart`), so one forward
/// pass is enough.
fn close(toks: &[Tok], states: &mut [bool], lo: usize, hi: usize) -> usize {
    let mut hi = hi;
    let mut i = lo;
    while i <= hi && i < toks.len() {
        if states[i] {
            match toks[i] {
                // A star can match nothing.
                Tok::Star | Tok::AnyStar => {
                    states[i + 1] = true;
                    hi = hi.max(i + 1);
                }
                // `**/`: the loop, or no folder at all.
                Tok::DirsStart => {
                    states[i + 1] = true;
                    states[i + 2] = true;
                    hi = hi.max(i + 2);
                }
                _ => {}
            }
        }
        i += 1;
    }
    hi
}

/// What one byte does to a state: it stays, it moves to the next state.
fn step(tok: &Tok, c: u8) -> (bool, bool) {
    match tok {
        Tok::Byte(b) => (false, c == *b),
        Tok::One => (false, c != b'/'),
        Tok::Class(set) => (false, c != b'/' && set_has(set, c)),
        Tok::Star => (c != b'/', false),
        Tok::AnyStar => (true, false),
        Tok::DirsStart => (false, false),
        Tok::DirsLoop => (true, c == b'/'),
    }
}

/// Whether the compiled glob matches all of `text`. The live states are
/// always inside a window `lo..=hi` that grows by a few states for each
/// byte, so one match costs at most (path length x the smaller of the
/// pattern length and a few times the path length) steps.
fn run(toks: &[Tok], text: &[u8]) -> bool {
    let n = toks.len();
    let mut cur = vec![false; n + 1];
    let mut next = vec![false; n + 1];
    cur[0] = true;
    let mut lo = 0;
    let mut hi = close(toks, &mut cur, 0, 0);
    for &c in text {
        let (mut new_lo, mut new_hi) = (usize::MAX, 0);
        for i in lo..=hi.min(n.saturating_sub(1)) {
            if !cur[i] || i == n {
                continue;
            }
            let (stay, advance) = step(&toks[i], c);
            if stay {
                next[i] = true;
                new_lo = new_lo.min(i);
                new_hi = new_hi.max(i);
            }
            if advance {
                next[i + 1] = true;
                new_lo = new_lo.min(i + 1);
                new_hi = new_hi.max(i + 1);
            }
        }
        // Every live state of `cur` is in its window: clearing the window
        // clears it.
        cur[lo..=hi].fill(false);
        if new_lo == usize::MAX {
            return false;
        }
        new_hi = close(toks, &mut next, new_lo, new_hi);
        std::mem::swap(&mut cur, &mut next);
        lo = new_lo;
        hi = new_hi;
    }
    cur[n]
}

// ---------------------------------------------------------------------------
// Patterns and ignore files
// ---------------------------------------------------------------------------

/// One pattern line.
#[derive(Debug)]
pub(crate) struct Pattern {
    /// `!`: a match re-includes the path.
    negated: bool,
    /// A trailing `/`: the pattern matches directories only.
    dir_only: bool,
    /// No `/` in the pattern (a trailing one aside): it matches the last
    /// component of a path at any depth.
    basename: bool,
    /// The pattern without `!`, the trailing `/` and (for a path pattern)
    /// one leading `/`.
    text: Vec<u8>,
    /// The length of the start of `text` that has no wildcard.
    literal: usize,
    /// A basename pattern `*literal`: a test of the end of the name.
    ends_with: bool,
    /// The compiled glob: of all of `text` for a basename pattern, of the
    /// part after `literal` for a path pattern. `None`: the pattern never
    /// matches.
    glob: Option<Vec<Tok>>,
}

impl Pattern {
    /// Parses one line: its line end, NUL and trailing spaces already cut.
    fn parse(line: &[u8]) -> Pattern {
        let mut p = line;
        let negated = p.first() == Some(&b'!');
        if negated {
            p = &p[1..];
        }
        let dir_only = p.last() == Some(&b'/');
        if dir_only {
            p = &p[..p.len() - 1];
        }
        let basename = !p.contains(&b'/');
        let text: Vec<u8> = if !basename && p.first() == Some(&b'/') {
            p[1..].to_vec()
        } else {
            p.to_vec()
        };
        let literal = literal_len(&text);
        let ends_with =
            basename && text.first() == Some(&b'*') && literal_len(&text[1..]) == text.len() - 1;
        let glob = if basename {
            compile(&text)
        } else {
            let before = literal.checked_sub(1).map(|k| text[k]);
            compile_after(&text[literal..], before)
        };
        Pattern {
            negated,
            dir_only,
            basename,
            text,
            literal,
            ends_with,
            glob,
        }
    }

    /// Whether the pattern matches a path. `rel` is the path relative to
    /// the folder of the ignore file, `name` its last component.
    fn matches(&self, rel: &[u8], name: &[u8], is_dir: bool) -> bool {
        if self.dir_only && !is_dir {
            return false;
        }
        if self.basename {
            if self.literal == self.text.len() {
                return name == self.text.as_slice();
            }
            if self.ends_with {
                return name.ends_with(&self.text[1..]);
            }
            return self.glob.as_deref().is_some_and(|g| run(g, name));
        }
        let lit = self.literal;
        if lit > rel.len() || rel[..lit] != self.text[..lit] {
            return false;
        }
        self.glob.as_deref().is_some_and(|g| run(g, &rel[lit..]))
    }
}

/// The patterns of one ignore file, in file order.
#[derive(Debug, Default)]
pub(crate) struct RuleList {
    patterns: Vec<Pattern>,
}

/// git's `trim_trailing_spaces`: cuts the spaces at the end of a line,
/// unless a backslash comes before the first of them.
fn trim_trailing_spaces(line: &[u8]) -> &[u8] {
    let mut last_space: Option<usize> = None;
    let mut i = 0;
    while i < line.len() {
        match line[i] {
            b' ' => {
                if last_space.is_none() {
                    last_space = Some(i);
                }
            }
            b'\\' => {
                i += 1;
                if i >= line.len() {
                    return line;
                }
                last_space = None;
            }
            _ => last_space = None,
        }
        i += 1;
    }
    match last_space {
        Some(k) => &line[..k],
        None => line,
    }
}

impl RuleList {
    /// Parses the bytes of an ignore file.
    pub(crate) fn parse(bytes: &[u8]) -> RuleList {
        let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
        let mut patterns = Vec::new();
        for line in bytes.split(|&b| b == b'\n') {
            if line.is_empty() || line[0] == b'#' {
                continue;
            }
            let line = line.strip_suffix(b"\r").unwrap_or(line);
            let line = match line.iter().position(|&b| b == 0) {
                Some(nul) => &line[..nul],
                None => line,
            };
            let line = trim_trailing_spaces(line);
            if line.is_empty() {
                continue;
            }
            patterns.push(Pattern::parse(line));
        }
        RuleList { patterns }
    }

    /// The decision of the last pattern that matches: `Some(true)` for
    /// ignored, `Some(false)` for re-included by a `!` pattern, `None` when
    /// no pattern matches.
    pub(crate) fn decide(&self, rel: &[u8], name: &[u8], is_dir: bool) -> Option<bool> {
        self.patterns
            .iter()
            .rev()
            .find(|p| p.matches(rel, name, is_dir))
            .map(|p| !p.negated)
    }

    fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }
}

/// Reads an ignore file. A missing file, a symbolic link (git does not
/// follow one in the work tree), a file that is not a regular file and a
/// file larger than 100 MiB give no rules.
fn read_rules(path: &Path, follow_links: bool) -> Option<RuleList> {
    let meta = if follow_links {
        fs::metadata(path).ok()?
    } else {
        fs::symlink_metadata(path).ok()?
    };
    if !meta.is_file() || meta.len() > MAX_FILE_BYTES {
        return None;
    }
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_FILE_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    let rules = RuleList::parse(&bytes);
    (!rules.is_empty()).then_some(rules)
}

/// The first line of a small file that holds one path, or `None`.
fn read_pointer(path: &Path) -> Option<String> {
    let mut bytes = Vec::new();
    fs::File::open(path)
        .ok()?
        .take(MAX_POINTER_BYTES)
        .read_to_end(&mut bytes)
        .ok()?;
    let text = String::from_utf8(bytes).ok()?;
    let line = text.lines().next()?.trim_end();
    (!line.is_empty()).then(|| line.to_string())
}

/// `$GIT_COMMON_DIR/info/exclude` of the work tree whose root is `root`.
/// `.git` is a directory, or a file that says `gitdir: <path>` (a linked
/// worktree or a submodule); a `commondir` file in the git directory names
/// the shared one.
fn info_exclude_path(root: &Path) -> Option<PathBuf> {
    let dot_git = root.join(".git");
    let meta = fs::metadata(&dot_git).ok()?;
    let git_dir = if meta.is_dir() {
        dot_git
    } else {
        let target = read_pointer(&dot_git)?;
        let target = target.strip_prefix("gitdir: ")?;
        let target = PathBuf::from(target);
        if target.is_relative() {
            root.join(target)
        } else {
            target
        }
    };
    let common = match read_pointer(&git_dir.join("commondir")) {
        Some(c) => {
            let c = PathBuf::from(c);
            if c.is_relative() { git_dir.join(c) } else { c }
        }
        None => git_dir,
    };
    Some(common.join("info").join("exclude"))
}

/// Whether `dir` is the root of a git work tree: it holds a `.git`
/// directory or file.
fn is_work_tree_root(dir: &Path) -> bool {
    fs::symlink_metadata(dir.join(".git")).is_ok()
}

// ---------------------------------------------------------------------------
// The rules of a walk
// ---------------------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Source {
    /// `$GIT_COMMON_DIR/info/exclude`.
    Exclude,
    Gitignore,
    SniffIgnore,
}

/// The rules of one folder on the path from the anchor to the folder the
/// walk is in.
#[derive(Debug)]
struct Frame {
    /// The length of the folder's path relative to the anchor, with its
    /// trailing `/` (0 for the anchor itself).
    base: usize,
    /// The folder is the root of a git work tree: the `.gitignore` and
    /// `info/exclude` rules of the folders above it do not apply in it.
    git_root: bool,
    /// Lowest precedence first: `info/exclude`, `.gitignore`,
    /// `.sniff-rs-ignore`.
    lists: Vec<(Source, RuleList)>,
}

/// The ignore rules of one graph walk. The walk asks `is_ignored` for each
/// entry before it uses it, calls `enter` before it walks a folder, and
/// `leave` after.
#[derive(Debug)]
pub(crate) struct IgnoreRules {
    /// The input folder's path relative to the anchor (the root of its git
    /// work tree, else the input itself), with a trailing `/`, or empty.
    prefix: String,
    frames: Vec<Frame>,
    /// How many files and folders the rules skipped.
    pub(crate) skipped: usize,
}

impl IgnoreRules {
    /// The rules for a walk of the folder `input`: the `.gitignore` files
    /// from the root of its git work tree (found by a walk up to the
    /// nearest `.git`; git itself is not run) down to `input`, the work
    /// tree's `info/exclude`, and the ignore files of `input` itself.
    pub(crate) fn for_input(input: &Path) -> IgnoreRules {
        let canonical = fs::canonicalize(input).ok();
        let root = canonical
            .as_deref()
            .and_then(|c| c.ancestors().find(|a| is_work_tree_root(a)));
        let mut rules = IgnoreRules {
            prefix: String::new(),
            frames: Vec::new(),
            skipped: 0,
        };
        let (Some(canonical), Some(root)) = (canonical.as_deref(), root) else {
            rules.frames.push(Frame {
                base: 0,
                git_root: false,
                lists: folder_lists(input, true),
            });
            return rules;
        };
        let mut lists = Vec::new();
        if let Some(rules) = info_exclude_path(root).and_then(|p| read_rules(&p, true)) {
            lists.push((Source::Exclude, rules));
        }
        let parts: Vec<String> = canonical
            .strip_prefix(root)
            .unwrap_or(Path::new(""))
            .components()
            .map(|c| c.as_os_str().to_string_lossy().into_owned())
            .collect();
        lists.extend(folder_lists(root, parts.is_empty()));
        rules.frames.push(Frame {
            base: 0,
            git_root: true,
            lists,
        });
        let mut dir = root.to_path_buf();
        for (i, part) in parts.iter().enumerate() {
            dir.push(part);
            rules.prefix.push_str(part);
            rules.prefix.push('/');
            rules.frames.push(Frame {
                base: rules.prefix.len(),
                git_root: false,
                lists: folder_lists(&dir, i + 1 == parts.len()),
            });
        }
        rules
    }

    /// Whether the walk skips the entry at `rel` (relative to the input,
    /// `/`-separated). The rules of every folder above the entry must be
    /// loaded (`enter`); those of a folder are not used for the folder
    /// itself.
    pub(crate) fn is_ignored(&self, rel: &str, is_dir: bool) -> bool {
        let full = format!("{}{rel}", self.prefix);
        let full = full.as_bytes();
        let name = match full.iter().rposition(|&b| b == b'/') {
            Some(i) => &full[i + 1..],
            None => full,
        };
        let mut git_rules = true;
        for frame in self.frames.iter().rev() {
            let Some(here) = full.get(frame.base..) else {
                continue;
            };
            for (source, list) in frame.lists.iter().rev() {
                if !git_rules && *source != Source::SniffIgnore {
                    continue;
                }
                if let Some(ignored) = list.decide(here, name, is_dir) {
                    return ignored;
                }
            }
            if frame.git_root {
                git_rules = false;
            }
        }
        false
    }

    /// Loads the rules of the folder `dir` (at `rel` relative to the input)
    /// before the walk enters it. A folder with its own `.git` starts a new
    /// work tree.
    pub(crate) fn enter(&mut self, dir: &Path, rel: &str) {
        let git_root = is_work_tree_root(dir);
        let mut lists = Vec::new();
        if git_root && let Some(rules) = info_exclude_path(dir).and_then(|p| read_rules(&p, true)) {
            lists.push((Source::Exclude, rules));
        }
        lists.extend(folder_lists(dir, true));
        self.frames.push(Frame {
            base: self.prefix.len() + rel.len() + 1,
            git_root,
            lists,
        });
    }

    /// Drops the rules of the folder the walk leaves.
    pub(crate) fn leave(&mut self) {
        self.frames.pop();
    }
}

/// The `.gitignore` (and, inside the input, the `.sniff-rs-ignore`) rules
/// of one folder, lowest precedence first.
fn folder_lists(dir: &Path, with_sniff: bool) -> Vec<(Source, RuleList)> {
    let mut lists = Vec::new();
    if let Some(r) = read_rules(&dir.join(GITIGNORE), false) {
        lists.push((Source::Gitignore, r));
    }
    if with_sniff && let Some(r) = read_rules(&dir.join(SNIFF_IGNORE), false) {
        lists.push((Source::SniffIgnore, r));
    }
    lists
}

/// One pattern line against one path, for the fuzz tests of
/// `fuzz_tests.rs`: the decision of the line (`Some(true)` ignored).
#[cfg(test)]
pub(crate) fn fuzz_decide(file: &[u8], path: &[u8], is_dir: bool) -> Option<bool> {
    let list = RuleList::parse(file);
    let name = match path.iter().rposition(|&b| b == b'/') {
        Some(i) => &path[i + 1..],
        None => path,
    };
    list.decide(path, name, is_dir)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The decision of an ignore file's text for one path.
    fn decide(file: &str, path: &str, is_dir: bool) -> Option<bool> {
        fuzz_decide(file.as_bytes(), path.as_bytes(), is_dir)
    }

    fn ignored(file: &str, path: &str) -> bool {
        decide(file, path, false) == Some(true)
    }

    fn ignored_dir(file: &str, path: &str) -> bool {
        decide(file, path, true) == Some(true)
    }

    // --- PATTERN FORMAT, one test per rule of gitignore(5) ---

    #[test]
    fn a_blank_line_matches_no_files() {
        assert_eq!(decide("\n\n   \n", "a", false), None);
        assert!(RuleList::parse(b"\n\n").patterns.is_empty());
    }

    #[test]
    fn a_hash_starts_a_comment_and_a_backslash_escapes_it() {
        assert_eq!(decide("#a\n", "#a", false), None);
        assert!(ignored("\\#a\n", "#a"));
        // Only a hash at the start is a comment.
        assert!(ignored("a#\n", "a#"));
    }

    #[test]
    fn trailing_spaces_are_cut_unless_a_backslash_quotes_them() {
        assert!(ignored("a  \n", "a"));
        assert!(!ignored("a  \n", "a "));
        assert!(ignored("a\\ \n", "a "));
        assert!(!ignored("a\\ \n", "a"));
        // The escaped space stays, the one after it is cut.
        assert!(ignored("a\\  \n", "a "));
        // A tab is not a space: it stays in the pattern.
        assert!(!ignored("a\t\n", "a"));
        assert!(ignored("a\t\n", "a\t"));
    }

    #[test]
    fn a_bang_negates_and_a_backslash_escapes_it() {
        assert_eq!(decide("*.txt\n!keep.txt\n", "keep.txt", false), Some(false));
        assert_eq!(decide("*.txt\n!keep.txt\n", "other.txt", false), Some(true));
        assert!(ignored("\\!important!.txt\n", "!important!.txt"));
        // The last matching line decides.
        assert_eq!(decide("!a\na\n", "a", false), Some(true));
    }

    #[test]
    fn a_leading_or_middle_slash_anchors_the_pattern() {
        // `/hello.*` matches hello.txt and hello.c, not a/hello.java.
        assert!(ignored("/hello.*\n", "hello.txt"));
        assert!(ignored("/hello.*\n", "hello.c"));
        assert!(!ignored("/hello.*\n", "a/hello.java"));
        // `hello.*` matches at any depth.
        assert!(ignored("hello.*\n", "a/hello.java"));
        // `doc/frotz` and `/doc/frotz` have the same effect.
        for p in ["doc/frotz\n", "/doc/frotz\n"] {
            assert!(ignored_dir(p, "doc/frotz"));
            assert!(!ignored_dir(p, "a/doc/frotz"));
        }
    }

    #[test]
    fn a_trailing_slash_matches_directories_only() {
        // `foo/` matches a directory foo, not a file or a symbolic link foo.
        assert!(ignored_dir("foo/\n", "foo"));
        assert!(!ignored("foo/\n", "foo"));
        // `doc/frotz/` matches doc/frotz, not a/doc/frotz; `frotz/` both.
        assert!(ignored_dir("doc/frotz/\n", "doc/frotz"));
        assert!(!ignored_dir("doc/frotz/\n", "a/doc/frotz"));
        assert!(ignored_dir("frotz/\n", "frotz"));
        assert!(ignored_dir("frotz/\n", "a/frotz"));
    }

    #[test]
    fn a_star_and_a_question_mark_do_not_match_a_slash() {
        // `foo/*` matches foo/test.json and foo/bar, not foo/bar/hello.c.
        assert!(ignored("foo/*\n", "foo/test.json"));
        assert!(ignored_dir("foo/*\n", "foo/bar"));
        assert!(!ignored("foo/*\n", "foo/bar/hello.c"));
        assert!(ignored("a?c\n", "abc"));
        assert!(!ignored("a?c/d\n", "a/c/d"));
        assert!(ignored("x/a?c\n", "x/abc"));
        assert!(!ignored("x/a?c\n", "x/a/c"));
    }

    #[test]
    fn a_question_mark_matches_one_byte_not_one_character() {
        // As in git: é is two bytes in UTF-8.
        assert!(!ignored("?.txt\n", "é.txt"));
        assert!(ignored("??.txt\n", "é.txt"));
    }

    #[test]
    fn ranges_and_negated_classes() {
        assert!(ignored("[a-c]x\n", "bx"));
        assert!(!ignored("[a-c]x\n", "dx"));
        assert!(ignored("[!a]x\n", "bx"));
        assert!(!ignored("[!a]x\n", "ax"));
        assert!(ignored("[^a]x\n", "bx"));
        assert!(ignored("[]a]\n", "]"));
        assert!(ignored("[a-]\n", "-"));
        assert!(ignored("[[:digit:]]x\n", "7x"));
        assert!(!ignored("[[:digit:]]x\n", "ax"));
        assert!(ignored("[[:space:]]\n", "\r"));
        assert!(!ignored("[[:space:]]\n", "\x0b"));
        // `[:x` without `:]` is a set of its bytes.
        assert!(ignored("[[:a]\n", ":"));
        // A class never matches a slash.
        assert!(!ignored("a[/]b\n", "a/b"));
        assert!(!ignored("a[!x]b\n", "a/b"));
    }

    #[test]
    fn invalid_patterns_never_match() {
        // An unclosed bracket, an unknown class, a trailing backslash.
        assert_eq!(decide("a[b\n", "a[b", false), None);
        assert_eq!(decide("[\n", "[", false), None);
        assert_eq!(decide("[!]\n", "x", false), None);
        assert_eq!(decide("[[:bogus:]]\n", "a", false), None);
        assert_eq!(decide("a\\\n", "a\\", false), None);
        // The lines after an invalid one still count.
        assert!(ignored("a[b\nc\n", "c"));
    }

    #[test]
    fn a_backslash_escapes_any_character() {
        assert!(ignored("\\*\n", "*"));
        assert!(!ignored("\\*\n", "a"));
        assert!(ignored("\\a\n", "a"));
        assert!(ignored("x\\[y\n", "x[y"));
    }

    #[test]
    fn a_leading_double_star_matches_in_all_directories() {
        // `**/foo` matches foo anywhere; `**/foo/bar` matches bar directly
        // under a directory foo.
        for p in ["foo", "a/foo", "a/b/foo"] {
            assert!(ignored("**/foo\n", p), "{p}");
        }
        assert!(ignored("**/foo/bar\n", "foo/bar"));
        assert!(ignored("**/foo/bar\n", "x/foo/bar"));
        assert!(!ignored("**/foo/bar\n", "foo/x/bar"));
    }

    #[test]
    fn a_trailing_double_star_matches_everything_inside() {
        assert!(ignored("abc/**\n", "abc/x"));
        assert!(ignored("abc/**\n", "abc/x/y/z"));
        assert!(!ignored_dir("abc/**\n", "abc"));
        assert!(!ignored("abc/**\n", "x/abc/y"));
    }

    #[test]
    fn a_middle_double_star_matches_zero_or_more_directories() {
        for p in ["a/b", "a/x/b", "a/x/y/b"] {
            assert!(ignored("a/**/b\n", p), "{p}");
        }
        assert!(!ignored("a/**/b\n", "a/xb"));
    }

    #[test]
    fn other_double_stars_are_single_stars() {
        assert!(ignored("x**y\n", "xaby"));
        assert!(!ignored("q/x**y\n", "q/xa/by"));
        // Also right after the literal start of a path pattern (git 2.52
        // keeps q/xa/b/y for `q/x**/y`; the oracle checks it).
        assert!(!ignored("q/x**/y\n", "q/xa/b/y"));
        assert!(ignored("q/x**/y\n", "q/xa/y"));
        assert!(!ignored("q/x**\n", "q/xa/b"));
        assert!(ignored("q/x**\n", "q/xa"));
        // After a `/` it is special.
        assert!(ignored("q/**/y\n", "q/xa/b/y"));
        assert!(!ignored("q/**/y\n", "q/xy"));
    }

    #[test]
    fn the_examples_of_gitignore_5() {
        // info/exclude `*.[oa]`; Documentation/.gitignore `*.html` and
        // `!foo.html`.
        let exclude = "# ignore objects and archives, anywhere in the tree.\n*.[oa]\n";
        assert!(ignored(exclude, "file.o"));
        assert!(ignored(exclude, "lib.a"));
        assert!(ignored(exclude, "src/internal.o"));
        let docs = "# ignore generated html files,\n*.html\n# except foo.html which is maintained by hand\n!foo.html\n";
        assert!(ignored(docs, "gitignore.html"));
        assert_eq!(decide(docs, "foo.html", false), Some(false));
        // `vmlinux*` above, `!/vmlinux*` in arch/foo/kernel.
        assert!(ignored("vmlinux*\n", "arch/foo/kernel/vmlinux.lds.S"));
        assert_eq!(decide("!/vmlinux*\n", "vmlinux.lds.S", false), Some(false));
        // Everything except foo/bar.
        let only = "/*\n!/foo\n/foo/*\n!/foo/bar\n";
        assert!(ignored(only, "x"));
        assert_eq!(decide(only, "foo", true), Some(false));
        assert!(ignored_dir(only, "foo/baz"));
        assert_eq!(decide(only, "foo/bar", true), Some(false));
    }

    #[test]
    fn line_ends_bom_and_nul() {
        assert!(ignored("\u{feff}a\r\nb\r\n", "a"));
        assert!(ignored("\u{feff}a\r\nb\r\n", "b"));
        // The last line needs no line end.
        assert!(ignored("x\ny", "y"));
        // A NUL ends the pattern.
        assert!(ignored("ab\0cd\n", "ab"));
        // Only one carriage return goes.
        assert!(ignored("a\r\r\n", "a\r"));
    }

    // --- The rules of a walk ---

    struct Tree(PathBuf);

    impl Tree {
        fn new(name: &str) -> Tree {
            let dir = std::env::temp_dir()
                .join(format!("sniff-ignore-rules-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            fs::create_dir_all(&dir).unwrap();
            Tree(dir)
        }

        fn write(&self, rel: &str, text: &str) {
            let p = self.0.join(rel);
            fs::create_dir_all(p.parent().unwrap()).unwrap();
            fs::write(p, text).unwrap();
        }
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    /// The files a walk with these rules keeps, sorted.
    fn walk(input: &Path) -> Vec<String> {
        fn go(rules: &mut IgnoreRules, dir: &Path, rel: &str, out: &mut Vec<String>) {
            let mut entries: Vec<_> = fs::read_dir(dir).unwrap().flatten().collect();
            entries.sort_by_key(|e| e.file_name());
            for e in entries {
                let name = e.file_name().to_string_lossy().into_owned();
                if name == ".git" {
                    continue;
                }
                let r = if rel.is_empty() {
                    name
                } else {
                    format!("{rel}/{name}")
                };
                let is_dir = e.file_type().unwrap().is_dir();
                if rules.is_ignored(&r, is_dir) {
                    continue;
                }
                if is_dir {
                    rules.enter(&e.path(), &r);
                    go(rules, &e.path(), &r, out);
                    rules.leave();
                } else {
                    out.push(r);
                }
            }
        }
        let mut rules = IgnoreRules::for_input(input);
        let mut out = Vec::new();
        go(&mut rules, input, "", &mut out);
        out
    }

    #[test]
    fn deeper_files_override_shallower_ones() {
        let t = Tree::new("deeper");
        t.write(".gitignore", "*.log\n");
        t.write("a.log", "");
        t.write("sub/.gitignore", "!keep.log\n");
        t.write("sub/keep.log", "");
        t.write("sub/drop.log", "");
        assert_eq!(walk(&t.0), [".gitignore", "sub/.gitignore", "sub/keep.log"]);
    }

    #[test]
    fn a_file_under_an_excluded_directory_cannot_be_re_included() {
        let t = Tree::new("parent");
        t.write(".gitignore", "build/\n!build/keep.txt\n");
        t.write("build/keep.txt", "");
        t.write("build/.gitignore", "!keep.txt\n");
        t.write("src.txt", "");
        assert_eq!(walk(&t.0), [".gitignore", "src.txt"]);
    }

    #[test]
    fn sniff_rs_ignore_wins_over_gitignore_in_the_same_folder() {
        let t = Tree::new("sniff");
        t.write(".gitignore", "!a.csv\nb.csv\n");
        t.write(".sniff-rs-ignore", "*.csv\n!b.csv\n");
        t.write("a.csv", "");
        t.write("b.csv", "");
        assert_eq!(walk(&t.0), [".gitignore", ".sniff-rs-ignore", "b.csv"]);
        // A deeper .gitignore wins over a shallower .sniff-rs-ignore.
        t.write("sub/.gitignore", "!c.csv\n");
        t.write("sub/c.csv", "");
        assert!(walk(&t.0).contains(&"sub/c.csv".to_string()));
    }

    #[test]
    fn the_input_inside_a_work_tree_reads_the_rules_above_it() {
        let t = Tree::new("worktree");
        fs::create_dir_all(t.0.join(".git/info")).unwrap();
        t.write(".git/info/exclude", "*.tmp\n");
        t.write(".gitignore", "/data/raw/\n*.log\n");
        t.write("data/.gitignore", "!keep.log\n");
        t.write("data/.sniff-rs-ignore", "secret.csv\n");
        // A .sniff-rs-ignore above the input is not read.
        t.write(".sniff-rs-ignore", "*.csv\n");
        t.write("data/raw/x.csv", "");
        t.write("data/a.csv", "");
        t.write("data/a.tmp", "");
        t.write("data/a.log", "");
        t.write("data/keep.log", "");
        t.write("data/secret.csv", "");
        assert_eq!(
            walk(&t.0.join("data")),
            [".gitignore", ".sniff-rs-ignore", "a.csv", "keep.log"]
        );
        // The .gitignore of the work tree beats info/exclude.
        t.write("data/.gitignore", "!keep.log\n!a.tmp\n");
        assert!(walk(&t.0.join("data")).contains(&"a.tmp".to_string()));
    }

    #[test]
    fn an_ignored_input_folder_is_still_walked() {
        // The rules apply below the input, not to the input itself.
        let t = Tree::new("ignored-input");
        fs::create_dir_all(t.0.join(".git")).unwrap();
        t.write(".gitignore", "data/\n*.log\n");
        t.write("data/a.csv", "");
        t.write("data/b.log", "");
        assert_eq!(walk(&t.0.join("data")), ["a.csv"]);
    }

    #[test]
    fn a_nested_repository_starts_its_own_rules() {
        let t = Tree::new("nested");
        fs::create_dir_all(t.0.join(".git")).unwrap();
        t.write(".gitignore", "*.csv\n");
        t.write(".sniff-rs-ignore", "*.tmp\n");
        fs::create_dir_all(t.0.join("inner/.git/info")).unwrap();
        t.write("inner/.git/info/exclude", "*.bak\n");
        t.write("inner/a.csv", "");
        t.write("inner/a.tmp", "");
        t.write("inner/a.bak", "");
        t.write("inner/a.txt", "");
        t.write("b.csv", "");
        // The outer .gitignore stops at inner/; the .sniff-rs-ignore does not.
        assert_eq!(
            walk(&t.0),
            [
                ".gitignore",
                ".sniff-rs-ignore",
                "inner/a.csv",
                "inner/a.txt"
            ]
        );
    }

    #[test]
    fn a_gitdir_file_and_a_commondir_lead_to_the_shared_exclude_file() {
        let t = Tree::new("gitfile");
        t.write("main/.git/info/exclude", "*.tmp\n");
        t.write("main/.git/worktrees/w/commondir", "../..\n");
        let gitdir = t.0.join("main/.git/worktrees/w");
        t.write("w/.git", &format!("gitdir: {}\n", gitdir.display()));
        t.write("w/a.tmp", "");
        t.write("w/a.txt", "");
        assert_eq!(walk(&t.0.join("w")), ["a.txt"]);
    }

    #[cfg(unix)]
    #[test]
    fn a_gitignore_that_is_a_symbolic_link_is_not_read() {
        // gitignore(5), NOTES: git does not follow a symbolic link to a
        // .gitignore in the work tree.
        let t = Tree::new("symlink");
        t.write("rules.txt", "a.csv\n");
        t.write("a.csv", "");
        std::os::unix::fs::symlink(t.0.join("rules.txt"), t.0.join(GITIGNORE)).unwrap();
        assert_eq!(walk(&t.0), [".gitignore", "a.csv", "rules.txt"]);
        std::os::unix::fs::symlink(t.0.join("rules.txt"), t.0.join(SNIFF_IGNORE)).unwrap();
        assert_eq!(
            walk(&t.0),
            [".gitignore", ".sniff-rs-ignore", "a.csv", "rules.txt"]
        );
        // The same rules in a regular file are read.
        fs::remove_file(t.0.join(GITIGNORE)).unwrap();
        t.write(GITIGNORE, "a.csv\n");
        assert_eq!(walk(&t.0), [".gitignore", ".sniff-rs-ignore", "rules.txt"]);
    }

    // --- Equivalence with git's wildmatch ---

    /// A direct port of git's `dowild` (wildmatch.c, WM_PATHNAME, no
    /// case folding), as a reference for the set-of-states matcher.
    fn dowild(p: &[u8], t: &[u8]) -> i32 {
        const MATCH: i32 = 0;
        const NOMATCH: i32 = 1;
        const ABORT_ALL: i32 = -1;
        const ABORT_TO_STARSTAR: i32 = -2;
        let at = |s: &[u8], i: usize| s.get(i).copied().unwrap_or(0);
        let (mut pi, mut ti) = (0usize, 0usize);
        while at(p, pi) != 0 {
            let mut p_ch = at(p, pi);
            let t_ch = at(t, ti);
            if t_ch == 0 && p_ch != b'*' {
                return ABORT_ALL;
            }
            match p_ch {
                b'?' => {
                    if t_ch == b'/' {
                        return NOMATCH;
                    }
                }
                b'*' => {
                    let match_slash;
                    pi += 1;
                    if at(p, pi) == b'*' {
                        let prev_at_start = pi < 2;
                        let prev = if prev_at_start { 0 } else { p[pi - 2] };
                        while at(p, pi + 1) == b'*' {
                            pi += 1;
                        }
                        pi += 1;
                        let np = at(p, pi);
                        if (prev_at_start || prev == b'/')
                            && (np == 0 || np == b'/' || (np == b'\\' && at(p, pi + 1) == b'/'))
                        {
                            if np == b'/' && dowild(&p[pi + 1..], &t[ti..]) == MATCH {
                                return MATCH;
                            }
                            match_slash = true;
                        } else {
                            match_slash = false;
                        }
                    } else {
                        match_slash = false;
                    }
                    if at(p, pi) == 0 {
                        if !match_slash && t[ti..].contains(&b'/') {
                            return NOMATCH;
                        }
                        return MATCH;
                    } else if !match_slash && at(p, pi) == b'/' {
                        let Some(off) = t[ti..].iter().position(|&b| b == b'/') else {
                            return NOMATCH;
                        };
                        ti += off;
                        // The slash is consumed by the loop below.
                        pi += 1;
                        ti += 1;
                        continue;
                    }
                    let mut t_ch = at(t, ti);
                    loop {
                        if t_ch == 0 {
                            break;
                        }
                        let np = at(p, pi);
                        if !matches!(np, b'*' | b'?' | b'[' | b'\\') {
                            loop {
                                t_ch = at(t, ti);
                                if t_ch == 0 || (!match_slash && t_ch == b'/') {
                                    break;
                                }
                                if t_ch == np {
                                    break;
                                }
                                ti += 1;
                            }
                            if t_ch != np {
                                return NOMATCH;
                            }
                        }
                        let m = dowild(&p[pi..], &t[ti..]);
                        if m != NOMATCH {
                            if !match_slash || m != ABORT_TO_STARSTAR {
                                return m;
                            }
                        } else if !match_slash && t_ch == b'/' {
                            return ABORT_TO_STARSTAR;
                        }
                        ti += 1;
                        t_ch = at(t, ti);
                    }
                    return ABORT_ALL;
                }
                b'[' => {
                    pi += 1;
                    p_ch = at(p, pi);
                    if p_ch == b'^' {
                        p_ch = b'!';
                    }
                    let negated = p_ch == b'!';
                    if negated {
                        pi += 1;
                        p_ch = at(p, pi);
                    }
                    let mut prev_ch = 0u8;
                    let mut matched = false;
                    loop {
                        if p_ch == 0 {
                            return ABORT_ALL;
                        }
                        if p_ch == b'\\' {
                            pi += 1;
                            p_ch = at(p, pi);
                            if p_ch == 0 {
                                return ABORT_ALL;
                            }
                            if t_ch == p_ch {
                                matched = true;
                            }
                        } else if p_ch == b'-'
                            && prev_ch != 0
                            && at(p, pi + 1) != 0
                            && at(p, pi + 1) != b']'
                        {
                            pi += 1;
                            p_ch = at(p, pi);
                            if p_ch == b'\\' {
                                pi += 1;
                                p_ch = at(p, pi);
                                if p_ch == 0 {
                                    return ABORT_ALL;
                                }
                            }
                            if t_ch <= p_ch && t_ch >= prev_ch {
                                matched = true;
                            }
                            p_ch = 0;
                        } else if p_ch == b'[' && at(p, pi + 1) == b':' {
                            pi += 2;
                            let s = pi;
                            while at(p, pi) != 0 && at(p, pi) != b']' {
                                pi += 1;
                            }
                            if at(p, pi) == 0 {
                                return ABORT_ALL;
                            }
                            if pi <= s || p[pi - 1] != b':' {
                                pi = s - 2;
                                p_ch = b'[';
                                if t_ch == p_ch {
                                    matched = true;
                                }
                            } else {
                                let mut set = [0u64; 4];
                                if !named_class(&p[s..pi - 1], &mut set) {
                                    return ABORT_ALL;
                                }
                                if set_has(&set, t_ch) {
                                    matched = true;
                                }
                                p_ch = 0;
                            }
                        } else if t_ch == p_ch {
                            matched = true;
                        }
                        prev_ch = p_ch;
                        pi += 1;
                        p_ch = at(p, pi);
                        if p_ch == b']' {
                            break;
                        }
                    }
                    if matched == negated || t_ch == b'/' {
                        return NOMATCH;
                    }
                }
                b'\\' => {
                    pi += 1;
                    p_ch = at(p, pi);
                    if t_ch != p_ch {
                        return NOMATCH;
                    }
                }
                _ => {
                    if t_ch != p_ch {
                        return NOMATCH;
                    }
                }
            }
            pi += 1;
            ti += 1;
        }
        if at(t, ti) != 0 { NOMATCH } else { MATCH }
    }

    fn reference(p: &[u8], t: &[u8]) -> bool {
        dowild(p, t) == 0
    }

    fn compiled(p: &[u8], t: &[u8]) -> bool {
        compile(p).is_some_and(|g| run(&g, t))
    }

    #[test]
    fn the_matcher_agrees_with_a_port_of_git_wildmatch() {
        // Short random patterns and paths over a small alphabet, where the
        // backtracking reference is cheap.
        let pat_alpha: &[u8] = b"ab/*?[]!^-\\:";
        let classes: &[&[u8]] = &[b"[:alpha:]", b"[:digit:]", b"[:x:]", b"[:"];
        let txt_alpha: &[u8] = b"ab/-]:![";
        let mut state: u64 = 0x5eed;
        let mut next = || {
            state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        };
        let mut checked = 0;
        for _ in 0..200_000 {
            let plen = (next() % 9) as usize;
            let mut p = Vec::new();
            for _ in 0..plen {
                if next() % 12 == 0 {
                    p.extend_from_slice(classes[(next() % 4) as usize]);
                } else {
                    p.push(pat_alpha[(next() % pat_alpha.len() as u64) as usize]);
                }
            }
            let tlen = (next() % 8) as usize;
            let t: Vec<u8> = (0..tlen)
                .map(|_| txt_alpha[(next() % txt_alpha.len() as u64) as usize])
                .collect();
            assert_eq!(
                compiled(&p, &t),
                reference(&p, &t),
                "pattern {:?} text {:?}",
                String::from_utf8_lossy(&p),
                String::from_utf8_lossy(&t)
            );
            checked += 1;
        }
        assert_eq!(checked, 200_000);
    }

    #[test]
    fn many_stars_take_linear_time() {
        // A pattern that is exponential for a plain backtracking matcher.
        let pattern = format!("{}b", "*a".repeat(2000));
        let text = "a".repeat(5000);
        let start = std::time::Instant::now();
        assert!(!compiled(pattern.as_bytes(), text.as_bytes()));
        let dirs = format!("{}b", "**/a/".repeat(500));
        let path = "a/".repeat(2000);
        assert!(!compiled(dirs.as_bytes(), path.as_bytes()));
        assert!(start.elapsed().as_secs() < 20);
    }
}
