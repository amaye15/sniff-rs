use std::fmt;

#[derive(Debug)]
pub(crate) struct RegexError(pub(crate) String);

impl fmt::Display for RegexError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

const MAX_PATTERN: usize = 512;
const MAX_DEPTH: usize = 64;
const MAX_REPEAT: u32 = 100;
const MAX_PROGRAM: usize = 20_000;

#[derive(Clone, Debug)]
enum ClassItem {
    Range(char, char),
    Digit(bool),
    Word(bool),
    Space(bool),
}

#[derive(Clone, Debug)]
struct Class {
    negated: bool,
    items: Vec<ClassItem>,
}

fn is_word(c: char) -> bool {
    c.is_ascii_alphanumeric() || c == '_'
}

fn is_space(c: char) -> bool {
    matches!(c, ' ' | '\t' | '\n' | '\r' | '\x0b' | '\x0c')
}

impl Class {
    fn item_matches(item: &ClassItem, c: char) -> bool {
        match item {
            ClassItem::Range(a, b) => *a <= c && c <= *b,
            ClassItem::Digit(neg) => c.is_ascii_digit() != *neg,
            ClassItem::Word(neg) => is_word(c) != *neg,
            ClassItem::Space(neg) => is_space(c) != *neg,
        }
    }

    fn matches(&self, c: char, fold: bool) -> bool {
        let hit = |x: char| self.items.iter().any(|i| Class::item_matches(i, x));
        let found = hit(c)
            || (fold && c.is_ascii_alphabetic() && {
                let other = if c.is_ascii_lowercase() {
                    c.to_ascii_uppercase()
                } else {
                    c.to_ascii_lowercase()
                };
                hit(other)
            });
        found != self.negated
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Assert {
    Start,
    End,
    WordBoundary,
    NotWordBoundary,
}

#[derive(Clone, Debug)]
enum Node {
    Empty,
    Char(char),
    Any,
    Class(Class),
    Assert(Assert),
    Cat(Vec<Node>),
    Alt(Vec<Node>),
    Repeat {
        node: Box<Node>,
        min: u32,
        max: Option<u32>,
        greedy: bool,
    },
}

struct Parser<'a> {
    chars: Vec<char>,
    pos: usize,
    _src: &'a str,
}

impl Parser<'_> {
    fn peek(&self) -> Option<char> {
        self.chars.get(self.pos).copied()
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn err<T>(&self, msg: &str) -> Result<T, RegexError> {
        Err(RegexError(format!("{msg} (at character {})", self.pos + 1)))
    }

    fn alternation(&mut self, depth: usize) -> Result<Node, RegexError> {
        if depth > MAX_DEPTH {
            return self.err("pattern is nested too deeply");
        }
        let mut branches = vec![self.concat(depth)?];
        while self.eat('|') {
            branches.push(self.concat(depth)?);
        }
        Ok(if branches.len() == 1 {
            branches.pop().expect("one branch")
        } else {
            Node::Alt(branches)
        })
    }

    fn concat(&mut self, depth: usize) -> Result<Node, RegexError> {
        let mut items = Vec::new();
        while let Some(c) = self.peek() {
            if c == '|' || c == ')' {
                break;
            }
            let atom = self.atom(depth)?;
            items.push(self.quantified(atom)?);
        }
        Ok(match items.len() {
            0 => Node::Empty,
            1 => items.pop().expect("one item"),
            _ => Node::Cat(items),
        })
    }

    fn number(&mut self) -> Option<u32> {
        let start = self.pos;
        while self.peek().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        if self.pos == start {
            return None;
        }
        self.chars[start..self.pos]
            .iter()
            .collect::<String>()
            .parse()
            .ok()
    }

    fn quantified(&mut self, atom: Node) -> Result<Node, RegexError> {
        let node = atom;
        {
            let (min, max) = match self.peek() {
                Some('*') => (0, None),
                Some('+') => (1, None),
                Some('?') => (0, Some(1)),
                Some('{') => {
                    let save = self.pos;
                    self.pos += 1;
                    let Some(lo) = self.number() else {
                        self.pos = save;
                        // Not a counted repeat: a literal `{`.
                        return Ok(node);
                    };
                    let hi = if self.eat(',') {
                        if self.peek() == Some('}') {
                            None
                        } else {
                            match self.number() {
                                Some(h) => Some(h),
                                None => {
                                    self.pos = save;
                                    return Ok(node);
                                }
                            }
                        }
                    } else {
                        Some(lo)
                    };
                    if self.peek() != Some('}') {
                        self.pos = save;
                        return Ok(node);
                    }
                    if lo > MAX_REPEAT || hi.is_some_and(|h| h > MAX_REPEAT) {
                        return self.err("a repeat count is over 100");
                    }
                    if hi.is_some_and(|h| h < lo) {
                        return self.err("a repeat's maximum is below its minimum");
                    }
                    // Leave the `}` for the common advance below.
                    (lo, hi)
                }
                _ => return Ok(node),
            };
            self.pos += 1;
            let greedy = !self.eat('?');
            if matches!(node, Node::Assert(_)) {
                return self.err("a quantifier cannot follow an assertion");
            }
            if matches!(self.peek(), Some('*' | '+' | '?')) {
                return self.err("a quantifier follows another quantifier");
            }
            Ok(Node::Repeat {
                node: Box::new(node),
                min,
                max,
                greedy,
            })
        }
    }

    fn escape_class(c: char) -> Option<ClassItem> {
        Some(match c {
            'd' => ClassItem::Digit(false),
            'D' => ClassItem::Digit(true),
            'w' => ClassItem::Word(false),
            'W' => ClassItem::Word(true),
            's' => ClassItem::Space(false),
            'S' => ClassItem::Space(true),
            _ => return None,
        })
    }

    fn escaped_char(&mut self, c: char) -> Result<char, RegexError> {
        Ok(match c {
            'n' => '\n',
            't' => '\t',
            'r' => '\r',
            'f' => '\x0c',
            'v' => '\x0b',
            c if c.is_ascii_alphanumeric() => {
                return self.err("an unknown escape (only \\d \\w \\s \\D \\W \\S \\b \\B \\n \\t \\r \\f \\v and escaped punctuation are read)");
            }
            c => c,
        })
    }

    fn atom(&mut self, depth: usize) -> Result<Node, RegexError> {
        let c = self.peek().expect("caller checked");
        self.pos += 1;
        match c {
            '(' => {
                if self.eat('?') && !self.eat(':') {
                    return self.err("only (?: ) groups are read");
                }
                let inner = self.alternation(depth + 1)?;
                if !self.eat(')') {
                    return self.err("a group is not closed");
                }
                Ok(inner)
            }
            '[' => self.class(),
            '.' => Ok(Node::Any),
            '^' => Ok(Node::Assert(Assert::Start)),
            '$' => Ok(Node::Assert(Assert::End)),
            '*' | '+' | '?' => {
                self.pos -= 1;
                self.err("a quantifier has nothing before it")
            }
            '\\' => {
                let Some(e) = self.peek() else {
                    return self.err("a pattern cannot end with a backslash");
                };
                self.pos += 1;
                if let Some(item) = Parser::escape_class(e) {
                    return Ok(Node::Class(Class {
                        negated: false,
                        items: vec![item],
                    }));
                }
                match e {
                    'b' => Ok(Node::Assert(Assert::WordBoundary)),
                    'B' => Ok(Node::Assert(Assert::NotWordBoundary)),
                    e => Ok(Node::Char(self.escaped_char(e)?)),
                }
            }
            c => Ok(Node::Char(c)),
        }
    }

    fn class(&mut self) -> Result<Node, RegexError> {
        let negated = self.eat('^');
        let mut items: Vec<ClassItem> = Vec::new();
        let mut first = true;
        loop {
            let Some(c) = self.peek() else {
                return self.err("a class is not closed");
            };
            self.pos += 1;
            if c == ']' && !first {
                break;
            }
            first = false;
            let lo = if c == '\\' {
                let Some(e) = self.peek() else {
                    return self.err("a pattern cannot end with a backslash");
                };
                self.pos += 1;
                if let Some(item) = Parser::escape_class(e) {
                    items.push(item);
                    continue;
                }
                if e == 'b' {
                    '\x08'
                } else {
                    self.escaped_char(e)?
                }
            } else {
                c
            };
            // A range `a-z`, unless the `-` is last or first.
            if self.peek() == Some('-') && self.chars.get(self.pos + 1).is_some_and(|n| *n != ']') {
                self.pos += 1;
                let hc = self.peek().expect("checked");
                self.pos += 1;
                let hi = if hc == '\\' {
                    let Some(e) = self.peek() else {
                        return self.err("a pattern cannot end with a backslash");
                    };
                    self.pos += 1;
                    if Parser::escape_class(e).is_some() {
                        return self.err("a class range cannot end in a class escape");
                    }
                    self.escaped_char(e)?
                } else {
                    hc
                };
                if hi < lo {
                    return self.err("a class range is backwards");
                }
                items.push(ClassItem::Range(lo, hi));
            } else {
                items.push(ClassItem::Range(lo, lo));
            }
        }
        Ok(Node::Class(Class { negated, items }))
    }
}

#[derive(Clone, Debug)]
enum Inst {
    Char(char),
    Any,
    Class(usize),
    Assert(Assert),
    /// Try the first target, then the second.
    Split(usize, usize),
    Jmp(usize),
    Match,
}

/// A compiled pattern.
#[derive(Clone, Debug)]
pub(crate) struct Regex {
    prog: Vec<Inst>,
    classes: Vec<Class>,
    fold: bool,
}

struct Compiler {
    prog: Vec<Inst>,
    classes: Vec<Class>,
}

impl Compiler {
    fn push(&mut self, i: Inst) -> Result<usize, RegexError> {
        if self.prog.len() >= MAX_PROGRAM {
            return Err(RegexError(
                "the pattern is too large (over 20,000 instructions)".to_string(),
            ));
        }
        self.prog.push(i);
        Ok(self.prog.len() - 1)
    }

    fn emit(&mut self, node: &Node) -> Result<(), RegexError> {
        match node {
            Node::Empty => {}
            Node::Char(c) => {
                self.push(Inst::Char(*c))?;
            }
            Node::Any => {
                self.push(Inst::Any)?;
            }
            Node::Class(c) => {
                self.classes.push(c.clone());
                let idx = self.classes.len() - 1;
                self.push(Inst::Class(idx))?;
            }
            Node::Assert(a) => {
                self.push(Inst::Assert(*a))?;
            }
            Node::Cat(items) => {
                for i in items {
                    self.emit(i)?;
                }
            }
            Node::Alt(branches) => {
                let mut jumps = Vec::new();
                for (i, b) in branches.iter().enumerate() {
                    if i + 1 < branches.len() {
                        let split = self.push(Inst::Split(0, 0))?;
                        self.emit(b)?;
                        jumps.push(self.push(Inst::Jmp(0))?);
                        let next = self.prog.len();
                        self.prog[split] = Inst::Split(split + 1, next);
                    } else {
                        self.emit(b)?;
                    }
                }
                let end = self.prog.len();
                for j in jumps {
                    self.prog[j] = Inst::Jmp(end);
                }
            }
            Node::Repeat {
                node,
                min,
                max,
                greedy,
            } => {
                for _ in 0..*min {
                    let before = self.prog.len();
                    self.emit(node)?;
                    if self.prog.len() == before {
                        // A body that emits nothing (`(?:)`, `a{0}`) emits
                        // nothing however often it repeats. Counting the
                        // repeats of nested empty bodies (`((?:){100}){100}`
                        // and so on) would take 100 to the power of the
                        // depth steps, and the size cap would never apply.
                        break;
                    }
                }
                let pick = |body: usize, exit: usize| {
                    if *greedy {
                        Inst::Split(body, exit)
                    } else {
                        Inst::Split(exit, body)
                    }
                };
                match max {
                    None => {
                        // x* after the required copies.
                        let split = self.push(Inst::Split(0, 0))?;
                        self.emit(node)?;
                        self.push(Inst::Jmp(split))?;
                        let exit = self.prog.len();
                        self.prog[split] = pick(split + 1, exit);
                    }
                    Some(max) => {
                        // (x(x(x)?)?)? for the optional copies.
                        let mut splits = Vec::new();
                        for _ in *min..*max {
                            splits.push(self.push(Inst::Split(0, 0))?);
                            self.emit(node)?;
                        }
                        let exit = self.prog.len();
                        for s in splits {
                            self.prog[s] = pick(s + 1, exit);
                        }
                    }
                }
            }
        }
        Ok(())
    }
}

/// The threads alive at one position, in priority order, and which
/// instructions already have one (so a position holds each once).
struct ThreadList {
    items: Vec<(usize, usize)>,
    seen: Vec<u32>,
    epoch: u32,
}

impl ThreadList {
    fn new(n: usize) -> ThreadList {
        ThreadList {
            items: Vec::new(),
            seen: vec![0; n],
            epoch: 0,
        }
    }

    /// Starts a new position: empty, nothing seen.
    fn begin(&mut self) {
        self.items.clear();
        if self.epoch == u32::MAX {
            // The lists live for a whole `find_all`, which can start more
            // positions than a `u32` counts.
            self.seen.iter_mut().for_each(|s| *s = 0);
            self.epoch = 0;
        }
        self.epoch += 1;
    }
}

/// The buffers of a search. `find_all` makes them once and keeps them for
/// every search it starts: making the two lists for each search cost the
/// length of the program, once for each match, and that work was outside
/// the step budget (a pattern of 257 characters took 2 to 6 s on 3,000
/// characters in a debug build).
struct Buffers {
    clist: ThreadList,
    nlist: ThreadList,
    stack: Vec<usize>,
}

impl Buffers {
    fn new(n: usize) -> Buffers {
        Buffers {
            clist: ThreadList::new(n),
            nlist: ThreadList::new(n),
            stack: Vec::new(),
        }
    }
}

impl Regex {
    pub(crate) fn new(pattern: &str) -> Result<Regex, RegexError> {
        if pattern.chars().count() > MAX_PATTERN {
            return Err(RegexError(
                "a pattern is limited to 512 characters".to_string(),
            ));
        }
        let (fold, body) = match pattern.strip_prefix("(?i)") {
            Some(rest) => (true, rest),
            None => (false, pattern),
        };
        let mut p = Parser {
            chars: body.chars().collect(),
            pos: 0,
            _src: body,
        };
        let ast = p.alternation(0)?;
        if p.pos < p.chars.len() {
            return p.err("an unmatched )");
        }
        let mut c = Compiler {
            prog: Vec::new(),
            classes: Vec::new(),
        };
        c.emit(&ast)?;
        c.push(Inst::Match)?;
        Ok(Regex {
            prog: c.prog,
            classes: c.classes,
            fold,
        })
    }

    fn assert_holds(a: Assert, text: &str, pos: usize) -> bool {
        let before = text[..pos].chars().next_back();
        let after = text[pos..].chars().next();
        match a {
            Assert::Start => pos == 0,
            Assert::End => pos == text.len(),
            Assert::WordBoundary | Assert::NotWordBoundary => {
                let b = before.is_some_and(is_word) != after.is_some_and(is_word);
                b == (a == Assert::WordBoundary)
            }
        }
    }

    /// Adds the threads reachable from `pc` without consuming input,
    /// in priority order.
    #[allow(clippy::too_many_arguments)]
    fn add_thread(
        &self,
        tl: &mut ThreadList,
        stack: &mut Vec<usize>,
        pc: usize,
        start: usize,
        text: &str,
        pos: usize,
        budget: &mut usize,
    ) {
        stack.clear();
        stack.push(pc);
        while let Some(pc) = stack.pop() {
            *budget = budget.saturating_sub(1);
            if tl.seen[pc] == tl.epoch {
                continue;
            }
            tl.seen[pc] = tl.epoch;
            match &self.prog[pc] {
                Inst::Jmp(t) => stack.push(*t),
                Inst::Split(a, b) => {
                    // The first target is tried first, so it is popped
                    // first.
                    stack.push(*b);
                    stack.push(*a);
                }
                Inst::Assert(a) => {
                    if Regex::assert_holds(*a, text, pos) {
                        stack.push(pc + 1);
                    }
                }
                _ => tl.items.push((pc, start)),
            }
        }
    }

    /// The leftmost-first match starting at or after byte `from`. Each
    /// thread that is looked at costs one step of `budget`; when the budget
    /// is gone the search ends with no match.
    fn find_at(
        &self,
        text: &str,
        from: usize,
        budget: &mut usize,
        bufs: &mut Buffers,
    ) -> Option<(usize, usize)> {
        let Buffers {
            clist,
            nlist,
            stack,
        } = bufs;
        let (mut clist, mut nlist) = (clist, nlist);
        clist.begin();
        let mut matched: Option<(usize, usize)> = None;
        let mut pos = from;
        loop {
            if *budget == 0 {
                return None;
            }
            if matched.is_none() {
                self.add_thread(clist, stack, 0, pos, text, pos, budget);
            }
            if clist.items.is_empty() {
                // Nothing alive here (an assertion failed, say): a match
                // may still start further on.
                match text[pos..].chars().next() {
                    Some(c) if matched.is_none() => {
                        pos += c.len_utf8();
                        clist.begin();
                        continue;
                    }
                    _ => break,
                }
            }
            let ch = text[pos..].chars().next();
            let width = ch.map_or(0, char::len_utf8);
            nlist.begin();
            for &(pc, start) in &clist.items {
                *budget = budget.saturating_sub(1);
                let advance = match &self.prog[pc] {
                    Inst::Match => {
                        matched = Some((start, pos));
                        break;
                    }
                    Inst::Char(c) => ch.is_some_and(|x| {
                        x == *c
                            || (self.fold
                                && x.is_ascii_alphabetic()
                                && c.is_ascii_alphabetic()
                                && x.eq_ignore_ascii_case(c))
                    }),
                    Inst::Any => ch.is_some_and(|x| x != '\n'),
                    Inst::Class(i) => ch.is_some_and(|x| self.classes[*i].matches(x, self.fold)),
                    _ => false,
                };
                if advance {
                    self.add_thread(nlist, stack, pc + 1, start, text, pos + width, budget);
                }
            }
            std::mem::swap(&mut clist, &mut nlist);
            if ch.is_none() {
                break;
            }
            pos += width;
        }
        matched
    }

    /// Whether the pattern matches the empty string (such a pattern
    /// finds nothing useful: empty matches are skipped).
    pub(crate) fn matches_empty(&self) -> bool {
        let mut unlimited = usize::MAX;
        let mut bufs = Buffers::new(self.prog.len());
        self.find_at("", 0, &mut unlimited, &mut bufs).is_some()
    }

    /// Every non-overlapping, non-empty match, leftmost-first, as byte
    /// ranges.
    ///
    /// One search reads the text once, but a pattern such as `a*b|a` keeps
    /// a thread alive to the end of the text before the match `a` is final,
    /// and the next search starts again right after that match. A text of
    /// `a` then takes the square of its length in time. The whole call
    /// has a budget of 16 full passes of the program over the text (and
    /// no more than that); a normal pattern uses a small part of one pass.
    /// When the budget is gone the call returns the matches that it has.
    pub(crate) fn find_all(&self, text: &str) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut from = 0;
        let mut budget = (text.len() + 1)
            .saturating_mul(self.prog.len() + 8)
            .saturating_mul(16);
        let mut bufs = Buffers::new(self.prog.len());
        while from <= text.len() {
            let Some((s, e)) = self.find_at(text, from, &mut budget, &mut bufs) else {
                break;
            };
            if e > s {
                out.push((s, e));
                from = e;
            } else {
                // An empty match: step over one character.
                match text[s..].chars().next() {
                    Some(c) => from = s + c.len_utf8(),
                    None => break,
                }
            }
        }
        out
    }
}

#[cfg(test)]
mod buffer_tests {
    use super::*;

    /// A thread list lives for a whole `find_all`, so its position counter
    /// can reach the top of `u32`. It then clears what it has seen and
    /// counts again from 1 (an overflow was a panic in a debug build).
    #[test]
    fn a_thread_list_counts_again_when_its_counter_is_full() {
        let mut tl = ThreadList::new(3);
        tl.epoch = u32::MAX - 1;
        tl.seen = vec![u32::MAX - 1, u32::MAX, 7];
        tl.begin();
        assert_eq!(tl.epoch, u32::MAX);
        tl.begin();
        assert_eq!(tl.epoch, 1);
        assert_eq!(tl.seen, [0, 0, 0]);
    }

    /// The buffers of one `find_all` serve every search in it: the results
    /// are those of a new set of buffers for each search.
    #[test]
    fn reused_buffers_give_the_same_matches() {
        for (pattern, text) in [
            ("a*b|a", "aab a aaab"),
            (r"\b\w+@\w+\.com\b", "x jo@ex.com, al@ab.com y"),
            ("(?i)inv-\\d+", "INV-1 inv-22 Inv-333"),
            ("x{2,3}?", "xxxxxxx"),
            ("", "abc"),
        ] {
            let re = Regex::new(pattern).unwrap();
            let mut fresh = Vec::new();
            let mut from = 0;
            let mut budget = usize::MAX;
            while from <= text.len() {
                let mut bufs = Buffers::new(re.prog.len());
                let Some((s, e)) = re.find_at(text, from, &mut budget, &mut bufs) else {
                    break;
                };
                if e > s {
                    fresh.push((s, e));
                    from = e;
                } else {
                    match text[s..].chars().next() {
                        Some(c) => from = s + c.len_utf8(),
                        None => break,
                    }
                }
            }
            assert_eq!(re.find_all(text), fresh, "{pattern}");
        }
    }
}
