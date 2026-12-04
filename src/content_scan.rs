use super::*;
use std::cell::{Cell, RefCell};
use std::sync::Arc;

thread_local! {
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    static KNOWN_FILES: RefCell<Option<Arc<KnownFiles>>> = const { RefCell::new(None) };
    static WORD_LOG: RefCell<Option<WordLog>> = const { RefCell::new(None) };
}

/// The most distinct words a `WordLog` keeps. Past it, the log is
/// saturated.
pub(crate) const MAX_LOGGED_WORDS: usize = 8192;

/// The words a scan looked up as file names (see `ref_token`), as
/// hashes (`word_hash`). The graph's cache keeps them: a file named
/// later can change this scan only when its last word is one of them.
#[derive(Default)]
pub(crate) struct WordLog {
    pub(crate) hashes: HashSet<u64>,
    /// More than `MAX_LOGGED_WORDS` distinct words: `hashes` is not
    /// complete.
    pub(crate) saturated: bool,
}

impl WordLog {
    fn add(&mut self, word: &str) {
        if self.saturated {
            return;
        }
        let h = word_hash(word);
        if self.hashes.len() >= MAX_LOGGED_WORDS && !self.hashes.contains(&h) {
            self.saturated = true;
            self.hashes = HashSet::new();
            return;
        }
        self.hashes.insert(h);
    }
}

/// The hash of one lowercase word, as a `WordLog` keeps it (FNV-1a).
pub(crate) fn word_hash(word: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in word.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

/// Logs the words that the scans on this thread look up, until it is
/// dropped (see `WordLog`). Guards nest: the outer log comes back.
pub(crate) struct WordLogGuard {
    was: Option<WordLog>,
    done: bool,
}

impl WordLogGuard {
    pub(crate) fn new() -> Self {
        WordLogGuard {
            was: WORD_LOG.with(|w| w.replace(Some(WordLog::default()))),
            done: false,
        }
    }

    /// The log so far.
    pub(crate) fn finish(mut self) -> WordLog {
        self.done = true;
        let was = self.was.take();
        WORD_LOG.with(|w| w.replace(was)).unwrap_or_default()
    }
}

impl Drop for WordLogGuard {
    fn drop(&mut self) {
        // Only when `finish` did not run (a panic): put the outer log
        // back.
        if !self.done {
            let was = self.was.take();
            WORD_LOG.with(|w| *w.borrow_mut() = was);
        }
    }
}

/// Whether content scanning is on for this thread.
pub(crate) fn enabled() -> bool {
    ENABLED.with(Cell::get)
}

/// The file names a scan may report as references: only names of
/// files that really exist in the input are ever collected, so a
/// scanned value never fills its bounded reference list with
/// `np.array`-style dotted tokens that name nothing. Names are
/// lowercased. A name containing whitespace (`lecture 1.pdf`) can't be
/// found by splitting text on whitespace, so it is also indexed by its
/// last whitespace-separated word, and a match on that word checks the
/// text right before it for the rest of the name.
#[derive(Default)]
pub(crate) struct KnownFiles {
    names: HashSet<String>,
    by_last_word: HashMap<String, Vec<String>>,
    /// The project's own identifier patterns (see `CustomPattern`).
    patterns: Vec<CustomPattern>,
}

/// How a custom identifier's match is written into the graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Normalize {
    /// As matched.
    None,
    Lower,
    Upper,
}

/// A `[[identifier]]` from the config file: matches of `regex` in any
/// scanned text are identifiers of `kind`.
#[derive(Clone)]
pub(crate) struct CustomPattern {
    pub(crate) kind: EntityKind,
    pub(crate) regex: regex_lite::Regex,
    pub(crate) normalize: Normalize,
}

impl KnownFiles {
    pub(crate) fn with_patterns(mut self, patterns: Vec<CustomPattern>) -> Self {
        self.patterns = patterns;
        self
    }

    pub(crate) fn new<'a>(names: impl IntoIterator<Item = &'a str>) -> Self {
        let mut known = KnownFiles::default();
        for name in names {
            let lower = name.to_lowercase();
            if lower.chars().count() < 3 || !lower.contains('.') {
                continue;
            }
            if lower.contains(char::is_whitespace) {
                if let Some(last) = lower.split_whitespace().last()
                    && last.contains('.')
                {
                    let entry = known.by_last_word.entry(last.to_string()).or_default();
                    if !entry.contains(&lower) {
                        entry.push(lower);
                    }
                }
            } else {
                known.names.insert(lower);
            }
        }
        known
    }

    /// Each name a scan can find, with the word it is looked up by:
    /// `(last word, name)`. A name without whitespace is its own last
    /// word. Sorted.
    pub(crate) fn lookup_names(&self) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .names
            .iter()
            .map(|n| (n.clone(), n.clone()))
            .chain(
                self.by_last_word
                    .iter()
                    .flat_map(|(last, fulls)| fulls.iter().map(move |f| (last.clone(), f.clone()))),
            )
            .collect();
        out.sort();
        out
    }

    /// Whether a scan against these names finds `reference`, given that
    /// a scan against other names found it in the same text. A
    /// reference holds the token as written (`data/Orders.csv`,
    /// lowercase); `ref_token` matched its last path component against
    /// the names. A reference with whitespace is a whole multi-word
    /// name.
    pub(crate) fn still_names(&self, reference: &str) -> bool {
        if reference.contains(char::is_whitespace) {
            reference
                .split_whitespace()
                .last()
                .and_then(|last| self.by_last_word.get(last))
                .is_some_and(|fulls| fulls.iter().any(|f| f == reference))
        } else {
            self.names
                .contains(reference.rsplit('/').next().unwrap_or(reference))
        }
    }
}

/// Turns content scanning on for the current thread until dropped,
/// restoring whatever was there before (so guards nest).
pub(crate) struct ScanGuard {
    was: bool,
    known_was: Option<Arc<KnownFiles>>,
}

impl ScanGuard {
    pub(crate) fn new(known: Option<Arc<KnownFiles>>) -> Self {
        let was = ENABLED.with(|e| e.replace(true));
        let known_was = KNOWN_FILES.with(|k| k.replace(known));
        ScanGuard { was, known_was }
    }
}

impl Drop for ScanGuard {
    fn drop(&mut self) {
        ENABLED.with(|e| e.set(self.was));
        let previous = self.known_was.take();
        KNOWN_FILES.with(|k| *k.borrow_mut() = previous);
    }
}

/// What kind of shared identifier a scan found. Everything but `Code`
/// and `Id` is recognized by a fixed grammar or a checksum (the same
/// validators type detection uses); `Code` (course/product codes like
/// `SIT720`) and `Id` (long reference/account-number-shaped tokens) are
/// shape heuristics, reported as inferred rather than extracted.
#[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Debug)]
pub(crate) enum EntityKind {
    Email,
    Domain,
    Url,
    Doi,
    Isbn,
    Uuid,
    Ip,
    Vin,
    Iban,
    Card,
    Code,
    Id,
    /// An identifier the project named itself (`[[identifier]]` in the
    /// config file): an index into the registry of such names.
    Custom(u16),
}

/// Names of the custom identifier kinds, by `EntityKind::Custom` index.
/// Names are registered once per process, before any file is read, and
/// live as long as it does.
static CUSTOM_KINDS: std::sync::RwLock<Vec<&'static str>> = std::sync::RwLock::new(Vec::new());

/// The kind for a custom identifier name, registering it on first use.
/// At most 256 custom kinds.
pub(crate) fn register_custom_kind(name: &str) -> Result<EntityKind> {
    let mut kinds = CUSTOM_KINDS.write().expect("kind registry poisoned");
    if let Some(i) = kinds.iter().position(|k| *k == name) {
        return Ok(EntityKind::Custom(i as u16));
    }
    if kinds.len() >= 256 {
        bail!("at most 256 custom identifier kinds are supported");
    }
    kinds.push(Box::leak(name.to_string().into_boxed_str()));
    Ok(EntityKind::Custom((kinds.len() - 1) as u16))
}

impl EntityKind {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            EntityKind::Custom(i) => CUSTOM_KINDS
                .read()
                .expect("kind registry poisoned")
                .get(i as usize)
                .copied()
                .unwrap_or("custom"),
            EntityKind::Email => "email",
            EntityKind::Domain => "domain",
            EntityKind::Url => "url",
            EntityKind::Doi => "doi",
            EntityKind::Isbn => "isbn",
            EntityKind::Uuid => "uuid",
            EntityKind::Ip => "ip",
            EntityKind::Vin => "vin",
            EntityKind::Iban => "iban",
            EntityKind::Card => "card",
            EntityKind::Code => "code",
            EntityKind::Id => "id",
        }
    }

    pub(crate) fn parse(s: &str) -> Option<EntityKind> {
        let builtin = [
            EntityKind::Email,
            EntityKind::Domain,
            EntityKind::Url,
            EntityKind::Doi,
            EntityKind::Isbn,
            EntityKind::Uuid,
            EntityKind::Ip,
            EntityKind::Vin,
            EntityKind::Iban,
            EntityKind::Card,
            EntityKind::Code,
            EntityKind::Id,
        ]
        .into_iter()
        .find(|k| k.as_str() == s);
        builtin.or_else(|| {
            let kinds = CUSTOM_KINDS.read().expect("kind registry poisoned");
            kinds
                .iter()
                .position(|k| *k == s)
                .map(|i| EntityKind::Custom(i as u16))
        })
    }

    /// Recognized by a grammar or checksum, not a shape guess.
    pub(crate) fn is_validated(self) -> bool {
        !matches!(self, EntityKind::Code | EntityKind::Id)
    }
}

const MAX_ENTITIES: usize = 1024;
pub(crate) const MAX_REFS: usize = 256;
const TERM_CAP: usize = 4096;
pub(crate) const TERMS_KEPT: usize = 256;
pub(crate) const SKETCH_K: usize = 64;
const SKETCH_MAX_VALUE_LEN: usize = 128;
const MAX_TERM_CHARS: usize = 24;
/// A value this long with no whitespace in it is a blob (base64 image
/// data in a notebook's outputs, a hex dump), not text: it can't hold
/// words, and scanning it for them only fills the term counter with
/// noise.
const BLOB_LEN: usize = 256;

/// Word-frequency counting with a bounded map: when it fills, every
/// term at or below a rising floor count is dropped (lossy counting),
/// so frequent terms survive a long document while one-offs cycle
/// through. Deterministic for a given input order.
#[derive(Default)]
struct TermCounter {
    counts: HashMap<String, u32, FxBuildHasher>,
    floor: u32,
}

impl TermCounter {
    fn add(&mut self, term: &str) {
        if let Some(c) = self.counts.get_mut(term) {
            *c += 1;
            return;
        }
        if self.counts.len() >= TERM_CAP {
            self.prune();
        }
        self.counts.insert(term.to_string(), 1);
    }

    fn prune(&mut self) {
        loop {
            self.floor += 1;
            let floor = self.floor;
            self.counts.retain(|_, c| *c > floor);
            if self.counts.len() <= TERM_CAP * 3 / 4 {
                break;
            }
        }
    }

    fn finish(self) -> Vec<(String, u32)> {
        let mut terms: Vec<(String, u32)> = self.counts.into_iter().collect();
        terms.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        terms.truncate(TERMS_KEPT);
        terms
    }
}

/// Everything one column's scan produced, bounded.
#[derive(Clone, Debug, Default)]
pub(crate) struct ColumnContent {
    /// `(kind, normalized value, occurrences)`, sorted by kind and value.
    pub(crate) entities: Vec<(EntityKind, String, u32)>,
    pub(crate) entities_truncated: bool,
    /// Most frequent words, most frequent first.
    pub(crate) terms: Vec<(String, u32)>,
    /// Lowercased references to real input files, as written
    /// (`data/sales.csv` or `sales.csv`), in first-seen order.
    pub(crate) refs: Vec<String>,
    /// The `SKETCH_K` smallest distinct value hashes, ascending.
    pub(crate) sketch: Vec<u64>,
    pub(crate) sketch_values: u64,
    pub(crate) text_chars: u64,
    pub(crate) unmapped_chars: u64,
}

impl ColumnContent {
    /// Distinct values seen (exact below `SKETCH_K`, the standard
    /// k-minimum-values estimate above it).
    pub(crate) fn distinct_estimate(&self) -> f64 {
        if self.sketch.len() < SKETCH_K {
            return self.sketch.len() as f64;
        }
        let kth = *self.sketch.last().expect("sketch is full") as f64 / u64::MAX as f64;
        if kth <= 0.0 {
            return self.sketch.len() as f64;
        }
        (SKETCH_K as f64 - 1.0) / kth
    }
}

/// Jaccard similarity of two value sets from their bottom-k sketches:
/// of the k smallest hashes in the union, the share present in both.
/// Exact when both sketches hold every distinct value.
pub(crate) fn jaccard_estimate(a: &[u64], b: &[u64]) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let (mut i, mut j, mut taken, mut both) = (0, 0, 0usize, 0usize);
    while taken < SKETCH_K && (i < a.len() || j < b.len()) {
        if j >= b.len() || (i < a.len() && a[i] < b[j]) {
            i += 1;
        } else if i >= a.len() || b[j] < a[i] {
            j += 1;
        } else {
            both += 1;
            i += 1;
            j += 1;
        }
        taken += 1;
    }
    both as f64 / taken as f64
}

/// How much of `a`'s value set appears in `b` (and vice versa), from
/// the Jaccard estimate and each side's distinct-count estimate:
/// `|A∩B| = J/(1+J) * (|A|+|B|)`.
pub(crate) fn containment_estimates(a: &ColumnContent, b: &ColumnContent) -> (f64, f64) {
    let j = jaccard_estimate(&a.sketch, &b.sketch);
    let (na, nb) = (a.distinct_estimate(), b.distinct_estimate());
    if j <= 0.0 || na <= 0.0 || nb <= 0.0 {
        return (0.0, 0.0);
    }
    let inter = j / (1.0 + j) * (na + nb);
    ((inter / na).min(1.0), (inter / nb).min(1.0))
}

/// FNV-1a, then MurmurHash3's 64-bit finalizer, so the low and high
/// bits are both well mixed - a bottom-k sketch reads the hash as a
/// uniform fraction of `u64::MAX`, which plain FNV isn't.
pub(crate) fn value_hash(value: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in value.bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h ^= h >> 33;
    h = h.wrapping_mul(0xff51_afd7_ed55_8ccd);
    h ^= h >> 33;
    h = h.wrapping_mul(0xc4ce_b9fe_1a85_ec53);
    h ^= h >> 33;
    h
}

/// `1.0` and `1` are the same value to a join; `007` and `7` are not,
/// so only a value with a decimal point is canonicalized.
fn sketch_key(value: &str) -> std::borrow::Cow<'_, str> {
    if value.contains('.')
        && let Ok(f) = value.parse::<f64>()
        && f.is_finite()
        && f.fract() == 0.0
        && f.abs() < 1e15
    {
        return std::borrow::Cow::Owned((f as i64).to_string());
    }
    std::borrow::Cow::Borrowed(value)
}

/// Per-column scanning state. See the module comment.
pub(crate) struct ContentAccumulator {
    entities: HashMap<(EntityKind, String), u32, FxBuildHasher>,
    entities_truncated: bool,
    terms: Option<TermCounter>,
    refs: Vec<String>,
    refs_seen: HashSet<String, FxBuildHasher>,
    sketch: Vec<u64>,
    sketch_values: u64,
    text_chars: u64,
    unmapped_chars: u64,
    known: Option<Arc<KnownFiles>>,
    with_sketch: bool,
}

impl ContentAccumulator {
    /// A new accumulator when scanning is on for this thread.
    pub(crate) fn maybe_new() -> Option<Box<ContentAccumulator>> {
        enabled().then(|| Box::new(ContentAccumulator::new(true)))
    }

    pub(crate) fn new(with_sketch: bool) -> Self {
        ContentAccumulator {
            entities: HashMap::default(),
            entities_truncated: false,
            terms: None,
            refs: Vec::new(),
            refs_seen: HashSet::default(),
            sketch: Vec::new(),
            sketch_values: 0,
            text_chars: 0,
            unmapped_chars: 0,
            known: KNOWN_FILES.with(|k| k.borrow().clone()),
            with_sketch,
        }
    }

    /// One value, as the column saw it.
    pub(crate) fn push(&mut self, value: &str) {
        let v = value.trim();
        if v.is_empty() {
            return;
        }
        if self.with_sketch && v.len() <= SKETCH_MAX_VALUE_LEN {
            self.sketch_insert(value_hash(&sketch_key(v)));
            self.sketch_values += 1;
        }
        // A long run with no whitespace is a blob, unless it is text in a
        // script written without spaces (a Chinese paragraph is one run).
        if v.len() >= BLOB_LEN
            && !v.contains(char::is_whitespace)
            && !v.starts_with("http")
            && !v.chars().any(|c| c.is_alphabetic() && spaceless_script(c))
        {
            return;
        }
        self.scan(v, v);
    }

    /// Scan `raw` for entities and file references and `words` for
    /// terms - the same text for a data value, but markup files pass
    /// their raw text (where `src="app.js"` lives) and their
    /// tag-stripped text (where the words live) separately.
    pub(crate) fn scan(&mut self, raw: &str, words: &str) {
        self.scan_entities(raw);
        self.scan_custom(raw);
        self.scan_refs(raw);
        self.scan_terms(words);
    }

    /// The project's own identifier patterns, over the raw text.
    fn scan_custom(&mut self, raw: &str) {
        let Some(known) = self.known.clone() else {
            return;
        };
        for pat in &known.patterns {
            for (a, b) in pat.regex.find_all(raw) {
                let m = &raw[a..b];
                let value = match pat.normalize {
                    Normalize::None => m.to_string(),
                    Normalize::Lower => m.to_lowercase(),
                    Normalize::Upper => m.to_uppercase(),
                };
                self.emit(pat.kind, value);
            }
        }
    }

    fn sketch_insert(&mut self, h: u64) {
        super::kmv_insert(&mut self.sketch, h, SKETCH_K);
    }

    fn emit(&mut self, kind: EntityKind, value: String) {
        let len = self.entities.len();
        match self.entities.entry((kind, value)) {
            std::collections::hash_map::Entry::Occupied(mut o) => {
                *o.get_mut() = o.get().saturating_add(1);
            }
            std::collections::hash_map::Entry::Vacant(v) => {
                if len < MAX_ENTITIES {
                    v.insert(1);
                } else {
                    self.entities_truncated = true;
                }
            }
        }
    }

    /// Words, from each whitespace-separated chunk that reads as
    /// prose: a chunk holding an email, a URL, a DOI, or letters mixed
    /// with digits (`SIT720`, `ORD-1001`) is an identifier - scanned as
    /// an entity, never split into fake words like `acme` and `corp`.
    fn scan_terms(&mut self, text: &str) {
        for chunk in text.split(char::is_whitespace) {
            if chunk.is_empty() {
                self.text_chars += 1;
                continue;
            }
            if is_identifier_chunk(chunk) {
                let chars = chunk.chars().count() as u64;
                self.text_chars += chars + 1;
                self.unmapped_chars += chunk.chars().filter(|c| *c == '\u{FFFD}').count() as u64;
                continue;
            }
            self.scan_chunk_terms(chunk);
            self.text_chars += 1;
        }
        // The loop counted one separator per chunk; a text has one fewer.
        self.text_chars = self.text_chars.saturating_sub(1);
    }

    fn scan_chunk_terms(&mut self, text: &str) {
        let mut word = String::new();
        let mut chars = 0usize;
        let mut vowel = false;
        let mut non_ascii = false;
        // The previous character of a run in a script written without
        // spaces (Chinese, Japanese, Thai ...): such a run has no words
        // to split on, so its overlapping character pairs are the terms.
        let mut run_prev: Option<char> = None;
        for c in text.chars() {
            self.text_chars += 1;
            if c == '\u{FFFD}' {
                self.unmapped_chars += 1;
            }
            if c.is_alphabetic() && spaceless_script(c) {
                if chars > 0 {
                    self.flush_word(&word, chars, vowel || non_ascii);
                    word.clear();
                    chars = 0;
                    vowel = false;
                    non_ascii = false;
                }
                if let Some(p) = run_prev {
                    let mut pair = String::with_capacity(8);
                    pair.push(p);
                    pair.push(c);
                    self.terms
                        .get_or_insert_with(TermCounter::default)
                        .add(&pair);
                }
                run_prev = Some(c);
                continue;
            }
            run_prev = None;
            if c.is_alphabetic() {
                if chars < MAX_TERM_CHARS {
                    for lc in c.to_lowercase() {
                        word.push(lc);
                    }
                }
                chars += 1;
                if !c.is_ascii() {
                    non_ascii = true;
                } else if matches!(c.to_ascii_lowercase(), 'a' | 'e' | 'i' | 'o' | 'u' | 'y') {
                    vowel = true;
                }
            } else if chars > 0 {
                self.flush_word(&word, chars, vowel || non_ascii);
                word.clear();
                chars = 0;
                vowel = false;
                non_ascii = false;
            }
        }
        if chars > 0 {
            self.flush_word(&word, chars, vowel || non_ascii);
        }
    }

    fn flush_word(&mut self, word: &str, chars: usize, pronounceable: bool) {
        if !(3..=MAX_TERM_CHARS).contains(&chars) || !pronounceable || is_stopword(word) {
            return;
        }
        self.terms
            .get_or_insert_with(TermCounter::default)
            .add(word);
    }

    fn scan_refs(&mut self, text: &str) {
        let Some(known) = self.known.clone() else {
            return;
        };
        if !text.contains('.') {
            return;
        }
        let mut start = None;
        for (i, c) in text
            .char_indices()
            .chain(std::iter::once((text.len(), ' ')))
        {
            if is_ref_delim(c) {
                if let Some(s) = start.take() {
                    self.ref_token(&known, text, s, i);
                }
            } else if start.is_none() {
                start = Some(i);
            }
        }
    }

    /// One delimited token, `text[s..e]`: a reference if its last path
    /// component names a known file, or if it is the last word of a
    /// known multi-word name whose other words sit right before it.
    fn ref_token(&mut self, known: &KnownFiles, text: &str, s: usize, e: usize) {
        let raw = &text[s..e];
        if raw.len() < 3 || raw.len() > 512 || !raw.contains('.') {
            return;
        }
        let trimmed = raw.trim_end_matches(['.', ':', ',', ';', '!', '?']);
        let lead = trimmed.len() - trimmed.trim_start_matches(['.', '/']).len();
        let tok = &trimmed[lead..];
        let tok_start = s + lead;
        let base = tok.rsplit(['/', '\\']).next().unwrap_or(tok);
        if base.len() < 3 {
            return;
        }
        let base_lower = base.to_lowercase();
        // The graph's cache keeps the words looked up: a file named
        // later can only change this result through one of them.
        WORD_LOG.with(|w| {
            if let Some(log) = w.borrow_mut().as_mut() {
                log.add(&base_lower);
            }
        });
        if known.names.contains(&base_lower) {
            self.add_ref(tok.replace('\\', "/").to_lowercase());
        }
        if base.len() != tok.len() {
            return;
        }
        if let Some(candidates) = known.by_last_word.get(&base_lower) {
            for full in candidates {
                let prefix_len = full.len() - base_lower.len();
                if let Some(begin) = tok_start.checked_sub(prefix_len)
                    && text.is_char_boundary(begin)
                    && text[begin..tok_start].to_lowercase() == full[..prefix_len]
                {
                    let full = full.clone();
                    self.add_ref(full);
                }
            }
        }
    }

    fn add_ref(&mut self, reference: String) {
        if self.refs.len() < MAX_REFS && self.refs_seen.insert(reference.clone()) {
            self.refs.push(reference);
        }
    }

    fn scan_entities(&mut self, text: &str) {
        if text.len() < 4 {
            return;
        }
        let chunks: Vec<&str> = text
            .split(is_entity_delim)
            .filter(|c| !c.is_empty())
            .collect();
        let mut i = 0;
        while i < chunks.len() {
            i += self.entity_at(&chunks, i).max(1);
        }
    }

    /// The entity (if any) starting at chunk `i`, returning how many
    /// chunks it spans (an IBAN written in groups spans several).
    fn entity_at(&mut self, chunks: &[&str], i: usize) -> usize {
        let tok = trim_token(chunks[i]);
        let b = tok.as_bytes();
        if b.len() < 4 {
            return 1;
        }
        if tok.contains('@') {
            self.try_email(tok);
            return 1;
        }
        if starts_with_ignore_case(tok, "http://")
            || starts_with_ignore_case(tok, "https://")
            || starts_with_ignore_case(tok, "ftp://")
            || starts_with_ignore_case(tok, "www.")
        {
            self.try_url(tok);
            return 1;
        }
        if let Some(doi) = doi_candidate(tok) {
            self.emit(EntityKind::Doi, doi);
            return 1;
        }
        if b.len() == 36 && is_uuid(tok) {
            self.emit(EntityKind::Uuid, tok.to_ascii_lowercase());
            return 1;
        }
        if (7..=15).contains(&b.len())
            && b.iter().all(|c| c.is_ascii_digit() || *c == b'.')
            && b.iter().filter(|c| **c == b'.').count() == 3
        {
            if is_ipv4(tok) && !reserved_ipv4(tok) {
                self.emit(EntityKind::Ip, tok.to_string());
            }
            return 1;
        }
        if let Some(isbn) = isbn_candidate(chunks, i, tok) {
            self.emit(EntityKind::Isbn, isbn);
            return 1;
        }
        if b.len() == 17 && b.iter().all(u8::is_ascii_alphanumeric) {
            let upper = tok.to_ascii_uppercase();
            if is_vin(&upper)
                && b.iter().any(u8::is_ascii_digit)
                && b.iter().any(u8::is_ascii_alphabetic)
            {
                self.emit(EntityKind::Vin, upper);
                return 1;
            }
        }
        if b[0].is_ascii_uppercase()
            && b[1].is_ascii_uppercase()
            && b[2].is_ascii_digit()
            && b[3].is_ascii_digit()
            && let Some((iban, spanned)) = iban_at(chunks, i, tok)
        {
            self.emit(EntityKind::Iban, iban);
            return spanned;
        }
        if is_course_code(tok) {
            self.emit(EntityKind::Code, tok.to_string());
            return 1;
        }
        if let Some((kind, value)) = identifier(tok) {
            self.emit(kind, value);
        }
        1
    }

    fn try_email(&mut self, tok: &str) {
        let tok = strip_prefix_ignore_case(tok, "mailto:").unwrap_or(tok);
        if tok.matches('@').count() != 1 || !is_email(tok) {
            return;
        }
        let email = tok.to_lowercase();
        let domain = email.rsplit_once('@').map(|(_, d)| d.to_string());
        self.emit(EntityKind::Email, email);
        if let Some(domain) = domain
            && valid_host(&domain)
            && !WEBMAIL_DOMAINS.contains(&domain.as_str())
        {
            self.emit(EntityKind::Domain, domain);
        }
    }

    fn try_url(&mut self, tok: &str) {
        // ASCII lowercasing keeps byte offsets, so positions found in
        // `lower` index the original too.
        let lower = tok.to_ascii_lowercase();
        let scheme_len = ["https://", "http://", "ftp://"]
            .iter()
            .find(|p| lower.starts_with(**p))
            .map_or(0, |p| p.len());
        let rest = &lower[scheme_len..];
        let host_end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
        let mut host = &rest[..host_end];
        if let Some(at) = host.rfind('@') {
            host = &host[at + 1..];
        }
        if let Some(colon) = host.find(':') {
            host = &host[..colon];
        }
        let host = host.strip_prefix("www.").unwrap_or(host);
        if !valid_host(host) || NAMESPACE_HOSTS.contains(&host) {
            return;
        }
        let host = host.to_string();
        let path = &tok[scheme_len + host_end..];
        let path = path.split('#').next().unwrap_or("").trim_end_matches('/');
        if (host == "doi.org" || host == "dx.doi.org")
            && let Some(doi) = doi_candidate(path.trim_start_matches('/'))
        {
            self.emit(EntityKind::Doi, doi);
        }
        let url = format!("{host}{path}");
        if url.len() <= 200 && !path.is_empty() {
            self.emit(EntityKind::Url, url);
        }
        self.emit(EntityKind::Domain, host);
    }

    /// The finished summary. `ideal_type` is the column's resolved
    /// type: an `Id`/`Card` found in a numeric, date, or boolean
    /// column is a measurement, not an identifier, and is dropped.
    pub(crate) fn finish(self, ideal_type: &str) -> ColumnContent {
        let base = ideal_type
            .strip_prefix("Vec<")
            .and_then(|s| s.strip_suffix('>'))
            .unwrap_or(ideal_type);
        let measured = matches!(
            base,
            "i64" | "f64" | "bool" | "NaiveDate / DateTime" | "NaiveTime"
        );
        let mut entities: Vec<(EntityKind, String, u32)> = self
            .entities
            .into_iter()
            .filter(|((k, _), _)| !(measured && matches!(k, EntityKind::Id | EntityKind::Card)))
            .map(|((k, v), c)| (k, v, c))
            .collect();
        entities.sort_by(|a, b| (a.0, &a.1).cmp(&(b.0, &b.1)));
        ColumnContent {
            entities,
            entities_truncated: self.entities_truncated,
            terms: self.terms.map(TermCounter::finish).unwrap_or_default(),
            refs: self.refs,
            sketch: self.sketch,
            sketch_values: self.sketch_values,
            text_chars: self.text_chars,
            unmapped_chars: self.unmapped_chars,
        }
    }
}

/// Whether `domain` is a generic webmail provider.
pub(crate) fn is_webmail_domain(domain: &str) -> bool {
    WEBMAIL_DOMAINS.contains(&domain)
}

/// Generic webmail providers: an address there says nothing about an
/// organization, so it links as an email but not as a domain.
const WEBMAIL_DOMAINS: [&str; 24] = [
    "126.com",
    "163.com",
    "aol.com",
    "bigpond.com",
    "gmail.com",
    "gmx.com",
    "gmx.de",
    "googlemail.com",
    "hotmail.co.uk",
    "hotmail.com",
    "icloud.com",
    "live.com",
    "mac.com",
    "mail.com",
    "me.com",
    "msn.com",
    "optusnet.com.au",
    "outlook.com",
    "proton.me",
    "protonmail.com",
    "qq.com",
    "yahoo.com",
    "yahoo.com.au",
    "yandex.com",
];

/// Hosts that appear in XML namespace and schema declarations
/// (`xmlns="http://www.w3.org/2000/svg"`), in every file of a format
/// rather than because of what any file says.
const NAMESPACE_HOSTS: [&str; 8] = [
    "ns.adobe.com",
    "openxmlformats.org",
    "purl.org",
    "schema.org",
    "schemas.microsoft.com",
    "schemas.openxmlformats.org",
    "w3.org",
    "xmlns.com",
];

/// English function words, plus URL fragments that tokenize as words.
/// Sorted, for `binary_search`.
const STOPWORDS: &[&str] = &[
    "about",
    "above",
    "after",
    "again",
    "against",
    "all",
    "also",
    "although",
    "always",
    "among",
    "and",
    "another",
    "any",
    "are",
    "around",
    "because",
    "been",
    "before",
    "being",
    "below",
    "between",
    "both",
    "but",
    "can",
    "cannot",
    "com",
    "could",
    "did",
    "does",
    "doing",
    "done",
    "down",
    "during",
    "each",
    "either",
    "else",
    "even",
    "ever",
    "every",
    "few",
    "for",
    "from",
    "further",
    "get",
    "gets",
    "got",
    "had",
    "has",
    "have",
    "having",
    "her",
    "here",
    "hers",
    "herself",
    "him",
    "himself",
    "his",
    "how",
    "however",
    "html",
    "http",
    "https",
    "into",
    "its",
    "itself",
    "just",
    "least",
    "less",
    "let",
    "like",
    "made",
    "make",
    "many",
    "may",
    "might",
    "more",
    "most",
    "much",
    "must",
    "near",
    "neither",
    "net",
    "never",
    "nor",
    "not",
    "now",
    "off",
    "often",
    "once",
    "one",
    "only",
    "onto",
    "org",
    "other",
    "others",
    "our",
    "ours",
    "ourselves",
    "out",
    "over",
    "own",
    "per",
    "perhaps",
    "quite",
    "rather",
    "said",
    "same",
    "see",
    "seen",
    "several",
    "she",
    "should",
    "since",
    "some",
    "such",
    "than",
    "that",
    "the",
    "their",
    "theirs",
    "them",
    "themselves",
    "then",
    "there",
    "these",
    "they",
    "this",
    "those",
    "though",
    "through",
    "thus",
    "too",
    "toward",
    "towards",
    "two",
    "under",
    "unless",
    "until",
    "upon",
    "use",
    "used",
    "uses",
    "using",
    "very",
    "via",
    "was",
    "way",
    "well",
    "were",
    "what",
    "when",
    "whenever",
    "where",
    "whether",
    "which",
    "while",
    "who",
    "whom",
    "whose",
    "why",
    "will",
    "with",
    "within",
    "without",
    "would",
    "www",
    "yet",
    "you",
    "your",
    "yours",
    "yourself",
    "yourselves",
];

fn is_identifier_chunk(chunk: &str) -> bool {
    let b = chunk.as_bytes();
    chunk.contains('@')
        || chunk.contains("://")
        || starts_with_ignore_case(chunk, "www.")
        || starts_with_ignore_case(chunk, "doi:")
        || (b.iter().any(u8::is_ascii_digit) && b.iter().any(u8::is_ascii_alphabetic))
}

/// Scripts whose words are not separated by spaces: Han, kana, Hangul,
/// Thai, Lao, Myanmar and Khmer. A run of these is cut into overlapping
/// character pairs instead of being one long "word".
pub(crate) fn spaceless_script(c: char) -> bool {
    matches!(c as u32,
        0x0E00..=0x0EFF      // Thai, Lao
        | 0x1000..=0x109F    // Myanmar
        | 0x1100..=0x11FF    // Hangul Jamo
        | 0x1780..=0x17FF    // Khmer
        | 0x2E80..=0x2FDF    // CJK radicals
        | 0x3005..=0x3007 | 0x3021..=0x3029 | 0x3038..=0x303B
        | 0x3040..=0x30FF    // Hiragana, Katakana
        | 0x3130..=0x318F    // Hangul compatibility Jamo
        | 0x31F0..=0x31FF    // Katakana extensions
        | 0x3400..=0x4DBF    // CJK extension A
        | 0x4E00..=0x9FFF    // CJK unified ideographs
        | 0xA960..=0xA97F    // Hangul Jamo extended A
        | 0xAC00..=0xD7FF    // Hangul syllables, Jamo extended B
        | 0xF900..=0xFAFF    // CJK compatibility ideographs
        | 0xFF66..=0xFF9F    // halfwidth Katakana
        | 0x20000..=0x323AF  // CJK extensions B-H
    )
}

fn is_stopword(word: &str) -> bool {
    STOPWORDS.binary_search(&word).is_ok()
}

fn is_entity_delim(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            ',' | ';'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '<'
                | '>'
                | '"'
                | '\''
                | '`'
                | '|'
                | '\\'
        )
}

fn is_ref_delim(c: char) -> bool {
    c.is_whitespace()
        || matches!(
            c,
            '"' | '\''
                | '`'
                | '('
                | ')'
                | '['
                | ']'
                | '{'
                | '}'
                | '<'
                | '>'
                | ','
                | ';'
                | '='
                | '|'
                | '!'
                | '?'
                | '*'
        )
}

fn trim_token(tok: &str) -> &str {
    tok.trim_start_matches([':', '*', '#', '~', '!', '?'])
        .trim_end_matches(['.', ':', '!', '?', '*', '#', '~', ','])
}

fn starts_with_ignore_case(s: &str, prefix: &str) -> bool {
    s.len() >= prefix.len()
        && s.is_char_boundary(prefix.len())
        && s[..prefix.len()].eq_ignore_ascii_case(prefix)
}

fn strip_prefix_ignore_case<'a>(s: &'a str, prefix: &str) -> Option<&'a str> {
    starts_with_ignore_case(s, prefix).then(|| &s[prefix.len()..])
}

/// A DNS host name with an alphabetic top-level label - not an IP
/// address, not a bare word.
fn valid_host(host: &str) -> bool {
    if !(4..=253).contains(&host.len()) || !host.contains('.') {
        return false;
    }
    let labels: Vec<&str> = host.split('.').collect();
    let tld = labels.last().copied().unwrap_or("");
    tld.len() >= 2
        && tld.bytes().all(|c| c.is_ascii_alphabetic())
        && labels.iter().all(|l| {
            !l.is_empty()
                && !l.starts_with('-')
                && !l.ends_with('-')
                && l.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
}

/// `10.<4-9 digits>/<suffix>`, optionally prefixed `doi:`.
fn doi_candidate(tok: &str) -> Option<String> {
    let t = strip_prefix_ignore_case(tok, "doi:").unwrap_or(tok);
    let rest = t.strip_prefix("10.")?;
    let digits = rest.bytes().take_while(u8::is_ascii_digit).count();
    if !(4..=9).contains(&digits) || rest.as_bytes().get(digits) != Some(&b'/') {
        return None;
    }
    if rest.len() <= digits + 1 {
        return None;
    }
    Some(t.to_lowercase())
}

fn reserved_ipv4(ip: &str) -> bool {
    ip == "0.0.0.0" || ip == "255.255.255.255" || ip.starts_with("127.")
}

/// An ISBN, normalized to its 13 digits. Accepted only with an `ISBN`
/// label right before it (or glued to it), or written hyphenated the
/// way ISBNs are printed - a bare 10- or 13-digit number passes the
/// checksum by chance too often to trust on its own.
fn isbn_candidate(chunks: &[&str], i: usize, tok: &str) -> Option<String> {
    let label = |s: &str| {
        let s = s.trim_end_matches(':').to_ascii_lowercase();
        matches!(
            s.as_str(),
            "isbn" | "isbn-10" | "isbn-13" | "isbn10" | "isbn13"
        )
    };
    let mut body = tok;
    let mut context = false;
    if let Some(rest) = strip_prefix_ignore_case(tok, "isbn") {
        let rest = rest
            .strip_prefix("-13")
            .or_else(|| rest.strip_prefix("-10"))
            .or_else(|| rest.strip_prefix("13"))
            .or_else(|| rest.strip_prefix("10"))
            .filter(|r| r.starts_with(':'))
            .unwrap_or(rest);
        body = rest.trim_start_matches([':', '-']);
        context = true;
    }
    if !body.bytes().next().is_some_and(|c| c.is_ascii_digit()) {
        return None;
    }
    if i > 0 && label(trim_token(chunks[i - 1])) {
        context = true;
    }
    if i > 1 {
        let prev = trim_token(chunks[i - 1]).trim_end_matches(':');
        if (prev == "10" || prev == "13") && label(trim_token(chunks[i - 2])) {
            context = true;
        }
    }
    let hyphenated = body.matches('-').count() >= 3;
    if !(context || hyphenated) {
        return None;
    }
    let cleaned: String = body.chars().filter(|c| *c != '-').collect();
    if cleaned.len() == 13 && is_isbn13(&cleaned) {
        return Some(cleaned);
    }
    if cleaned.len() == 10 && is_isbn10(&cleaned) {
        return Some(isbn10_to_13(&cleaned));
    }
    None
}

/// The ISBN-13 form of a valid ISBN-10: `978`, the first nine digits,
/// and a recomputed EAN check digit, so both printings of the same
/// book link.
pub(crate) fn isbn10_to_13(isbn10: &str) -> String {
    let mut digits: Vec<u32> = vec![9, 7, 8];
    digits.extend(isbn10.chars().take(9).filter_map(|c| c.to_digit(10)));
    let sum: u32 = digits
        .iter()
        .enumerate()
        .map(|(i, d)| if i % 2 == 0 { *d } else { d * 3 })
        .sum();
    digits.push((10 - sum % 10) % 10);
    digits.iter().map(|d| char::from(b'0' + *d as u8)).collect()
}

/// An IBAN at chunk `i`, whole or printed in groups of up to four
/// (`GB82 WEST 1234 5698 7654 32`), as its compact uppercase form plus
/// the number of chunks it spans. The longest valid run wins.
fn iban_at(chunks: &[&str], i: usize, tok: &str) -> Option<(String, usize)> {
    let upper = tok.to_ascii_uppercase();
    if upper.len() >= 15 {
        return (upper.len() <= 34 && is_iban(&upper)).then_some((upper, 1));
    }
    if !upper.bytes().all(|c| c.is_ascii_alphanumeric()) {
        return None;
    }
    let mut compact = upper;
    let mut best = None;
    let mut j = i + 1;
    while j < chunks.len() && j <= i + 9 {
        let next = trim_token(chunks[j]);
        if next.is_empty() || next.len() > 4 || !next.bytes().all(|c| c.is_ascii_alphanumeric()) {
            break;
        }
        compact.push_str(&next.to_ascii_uppercase());
        if compact.len() > 34 {
            break;
        }
        if compact.len() >= 15 && is_iban(&compact) {
            best = Some((compact.clone(), j - i + 1));
        }
        j += 1;
    }
    best
}

/// `SIT720`, `COMP1511`, `MATH1131A`: two to five capital letters and
/// three to five digits, the shape of course and product codes.
fn is_course_code(tok: &str) -> bool {
    let b = tok.as_bytes();
    let letters = b.iter().take_while(|c| c.is_ascii_uppercase()).count();
    let digits = b[letters..]
        .iter()
        .take_while(|c| c.is_ascii_digit())
        .count();
    let tail = b.len() - letters - digits;
    (2..=5).contains(&letters)
        && (3..=5).contains(&digits)
        && (tail == 0 || (tail == 1 && b[b.len() - 1].is_ascii_uppercase()))
}

/// A reference-number-shaped token: 8-20 digits (optionally grouped
/// with `-`/`_`) that isn't a date, or an uppercase reference like
/// `INV-2024-00123` (a capital letter first, no lowercase, at least
/// five digits). Lowercase or hex-like mixes (`9a7f3e...`, CSS and
/// minified-code fragments) are not identifiers. A Luhn-valid 13-19
/// digit number is kept as a `Card`, keyed by a hash and labelled by
/// its last four digits so the full number never leaves the scan.
fn identifier(tok: &str) -> Option<(EntityKind, String)> {
    let b = tok.as_bytes();
    if !(8..=40).contains(&b.len())
        || !b
            .iter()
            .all(|c| c.is_ascii_alphanumeric() || *c == b'-' || *c == b'_')
        || !b[0].is_ascii_alphanumeric()
    {
        return None;
    }
    let digits = b.iter().filter(|c| c.is_ascii_digit()).count();
    let letters = b.iter().filter(|c| c.is_ascii_alphabetic()).count();
    if letters == 0 {
        if date_shaped(tok) {
            return None;
        }
        let d: String = tok.chars().filter(char::is_ascii_digit).collect();
        let first = d.as_bytes().first().copied()?;
        if !(8..=20).contains(&d.len()) || d.bytes().all(|c| c == first) {
            return None;
        }
        if d.len() == 8 && yyyymmdd(&d) {
            return None;
        }
        if (13..=19).contains(&d.len()) {
            let ds: Vec<u32> = d.chars().filter_map(|c| c.to_digit(10)).collect();
            if luhn_checksum_valid(&ds) {
                let last4 = &d[d.len() - 4..];
                return Some((
                    EntityKind::Card,
                    format!("…{last4}#{:08x}", value_hash(&d) >> 32),
                ));
            }
        }
        return Some((EntityKind::Id, d));
    }
    if digits < 5
        || letters > 8
        || !b[0].is_ascii_uppercase()
        || b.iter().any(u8::is_ascii_lowercase)
    {
        return None;
    }
    Some((EntityKind::Id, tok.to_string()))
}

/// `2024-01-15`, `15-01-2024`, `2019-2020`: digit groups shaped like a
/// date or a year range.
fn date_shaped(tok: &str) -> bool {
    let groups: Vec<usize> = tok.split(['-', '_']).map(str::len).collect();
    matches!(
        groups.as_slice(),
        [4, 2, 2] | [2, 2, 4] | [4, 4] | [4, 1, 1] | [1, 1, 4]
    )
}

fn yyyymmdd(d: &str) -> bool {
    let n = |r: std::ops::Range<usize>| d[r].parse::<u32>().unwrap_or(0);
    (1900..=2100).contains(&n(0..4)) && (1..=12).contains(&n(4..6)) && (1..=31).contains(&n(6..8))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan(text: &str) -> ColumnContent {
        let mut acc = ContentAccumulator::new(true);
        acc.push(text);
        acc.finish("String")
    }

    /// The refs of `text` against `names`, and the words the scan looked
    /// up.
    fn scan_logged(names: &[&str], text: &str) -> (Vec<String>, WordLog) {
        let known = Arc::new(KnownFiles::new(names.iter().copied()));
        let _scan = ScanGuard::new(Some(known));
        let log = WordLogGuard::new();
        let mut acc = ContentAccumulator::new(false);
        acc.push(text);
        let refs = acc.finish("String").refs;
        (refs, log.finish())
    }

    #[test]
    fn the_word_log_holds_every_word_looked_up_as_a_name() {
        let (refs, log) = scan_logged(
            &["orders.csv", "plan 3.md"],
            "See ./Data/Orders.CSV, Plan 3.md and e.g. ab x.y",
        );
        assert_eq!(refs, ["data/orders.csv", "plan 3.md"]);
        let want: HashSet<u64> = ["orders.csv", "3.md", "e.g", "x.y"]
            .iter()
            .map(|w| word_hash(w))
            .collect();
        assert_eq!(log.hashes, want);
        assert!(!log.saturated);
        // No log outside a guard, and a guard restores the one outside it.
        let outer = WordLogGuard::new();
        let (_, inner) = scan_logged(&[], "a.csv");
        assert_eq!(inner.hashes.len(), 1);
        assert!(outer.finish().hashes.is_empty());
        WORD_LOG.with(|w| assert!(w.borrow().is_none()));
    }

    #[test]
    fn the_word_log_saturates_past_its_cap() {
        let text: String = (0..MAX_LOGGED_WORDS + 1)
            .map(|i| format!("w{i}.x "))
            .collect();
        let (_, log) = scan_logged(&[], &text);
        assert!(log.saturated);
        assert!(log.hashes.is_empty());
        let text: String = (0..MAX_LOGGED_WORDS).map(|i| format!("w{i}.x ")).collect();
        let (_, log) = scan_logged(&[], &text);
        assert!(!log.saturated);
        assert_eq!(log.hashes.len(), MAX_LOGGED_WORDS);
    }

    #[test]
    fn a_reference_is_still_named_only_while_its_name_is_known() {
        let known = KnownFiles::new(["Orders.csv", "plan 3.md", "x"]);
        assert_eq!(
            known.lookup_names(),
            [
                ("3.md".to_string(), "plan 3.md".to_string()),
                ("orders.csv".to_string(), "orders.csv".to_string()),
            ]
        );
        assert!(known.still_names("orders.csv"));
        assert!(known.still_names("data/orders.csv"));
        assert!(known.still_names("plan 3.md"));
        assert!(!known.still_names("week 3.md"));
        assert!(!known.still_names("3.md"));
        assert!(!known.still_names("data/other.csv"));
        // Every reference a scan finds is still named by the same names.
        let names = ["a.csv", "lecture 1.pdf", "1.pdf", "Δelta.md"];
        let (refs, _) = scan_logged(
            &names,
            "x/A.csv lecture 1.pdf 1.pdf ./ΔELTA.md lecture  1.pdf",
        );
        assert_eq!(refs.len(), 4, "{refs:?}");
        let known = KnownFiles::new(names);
        assert!(refs.iter().all(|r| known.still_names(r)), "{refs:?}");
    }

    fn entities(text: &str) -> Vec<(EntityKind, String)> {
        scan(text)
            .entities
            .into_iter()
            .map(|(k, v, _)| (k, v))
            .collect()
    }

    #[test]
    fn stopwords_are_sorted_for_binary_search() {
        assert!(STOPWORDS.windows(2).all(|w| w[0] < w[1]));
        assert!(WEBMAIL_DOMAINS.windows(2).all(|w| w[0] < w[1]));
        assert!(NAMESPACE_HOSTS.windows(2).all(|w| w[0] < w[1]));
    }

    #[test]
    fn emails_link_their_organization_domain_but_not_webmail() {
        let found = entities("Contact Alice.Smith@Example.edu.au or bob@gmail.com.");
        assert!(found.contains(&(EntityKind::Email, "alice.smith@example.edu.au".into())));
        assert!(found.contains(&(EntityKind::Domain, "example.edu.au".into())));
        assert!(found.contains(&(EntityKind::Email, "bob@gmail.com".into())));
        assert!(!found.contains(&(EntityKind::Domain, "gmail.com".into())));
    }

    #[test]
    fn urls_yield_domain_url_and_doi() {
        let found = entities(
            "See (https://www.Example.com/data/x.csv). Paper: https://doi.org/10.1000/XYZ123.",
        );
        assert!(found.contains(&(EntityKind::Domain, "example.com".into())));
        assert!(found.contains(&(EntityKind::Url, "example.com/data/x.csv".into())));
        assert!(found.contains(&(EntityKind::Doi, "10.1000/xyz123".into())));
        assert!(found.contains(&(EntityKind::Domain, "doi.org".into())));
    }

    #[test]
    fn bare_and_prefixed_dois() {
        assert_eq!(
            entities("doi:10.1038/nphys1170 and 10.1145/3292500.3330701"),
            vec![
                (EntityKind::Doi, "10.1038/nphys1170".into()),
                (EntityKind::Doi, "10.1145/3292500.3330701".into()),
            ]
        );
        assert!(entities("version 10.5 and 10.12/ab").is_empty());
    }

    #[test]
    fn isbns_need_a_label_or_hyphens_and_normalize_to_13_digits() {
        // 0306406152 is the ISBN-10 of 9780306406157.
        assert_eq!(
            entities("ISBN 0-306-40615-2"),
            vec![(EntityKind::Isbn, "9780306406157".into())]
        );
        assert_eq!(
            entities("isbn: 9780306406157"),
            vec![(EntityKind::Isbn, "9780306406157".into())]
        );
        assert_eq!(
            entities("ISBN-13: 978-0-306-40615-7"),
            vec![(EntityKind::Isbn, "9780306406157".into())]
        );
        // Unlabelled and unhyphenated: a checksum-valid number alone is
        // not trusted as an ISBN (it falls through to a plain id).
        assert_eq!(
            entities("ref 9780306406157"),
            vec![(EntityKind::Id, "9780306406157".into())]
        );
    }

    #[test]
    fn ibans_are_found_whole_and_in_printed_groups() {
        assert_eq!(
            entities("IBAN: GB82 WEST 1234 5698 7654 32."),
            vec![(EntityKind::Iban, "GB82WEST12345698765432".into())]
        );
        assert_eq!(
            entities("pay DE89370400440532013000 now"),
            vec![(EntityKind::Iban, "DE89370400440532013000".into())]
        );
        // A tampered check digit is not an IBAN.
        assert!(
            !entities("GB83 WEST 1234 5698 7654 32")
                .iter()
                .any(|(k, _)| *k == EntityKind::Iban)
        );
    }

    #[test]
    fn uuid_ip_vin_and_codes() {
        let found = entities(
            "id 123E4567-E89B-12D3-A456-426614174000 host 10.1.2.3 loop 127.0.0.1 car 1HGCM82633A004352 unit SIT720",
        );
        assert!(found.contains(&(
            EntityKind::Uuid,
            "123e4567-e89b-12d3-a456-426614174000".into()
        )));
        assert!(found.contains(&(EntityKind::Ip, "10.1.2.3".into())));
        assert!(!found.iter().any(|(_, v)| v == "127.0.0.1"));
        assert!(found.contains(&(EntityKind::Vin, "1HGCM82633A004352".into())));
        assert!(found.contains(&(EntityKind::Code, "SIT720".into())));
    }

    #[test]
    fn identifiers_skip_dates_and_mask_card_numbers() {
        let found = entities(
            "ref 00412345678 on 2024-01-15 or 20240115, acct 12345678, card 4111111111111111",
        );
        assert!(found.contains(&(EntityKind::Id, "00412345678".into())));
        assert!(found.contains(&(EntityKind::Id, "12345678".into())));
        assert!(!found.iter().any(|(_, v)| v.contains("2024")));
        let card = found
            .iter()
            .find(|(k, _)| *k == EntityKind::Card)
            .expect("card found");
        assert!(card.1.starts_with("…1111#"));
        assert!(!found.iter().any(|(_, v)| v.contains("4111111111111111")));
    }

    #[test]
    fn identifiers_in_a_numeric_column_are_measurements() {
        let mut acc = ContentAccumulator::new(true);
        acc.push("12345678");
        acc.push("87654321");
        assert!(acc.finish("i64").entities.is_empty());
    }

    #[test]
    fn terms_skip_stopwords_short_words_and_blobs() {
        let content = scan("The neural network and THE network's weights: a b cd");
        let terms: Vec<&str> = content.terms.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(terms, vec!["network", "neural", "weights"]);
        assert_eq!(content.terms[0].1, 2);
        let blob = "iVBORw0KGgoAAAANSUhEUgAA".repeat(20);
        assert!(scan(&blob).terms.is_empty());
        // A long paragraph of Chinese has no spaces and is not a blob.
        let long = "医院医生患者治疗药物手术护士诊断症状疫苗".repeat(10);
        assert!(long.len() >= BLOB_LEN);
        assert!(!scan(&long).terms.is_empty());
    }

    #[test]
    fn spaceless_runs_are_read_as_overlapping_pairs() {
        let content = scan("数据分析 数据库");
        let got: Vec<(&str, u32)> = content
            .terms
            .iter()
            .map(|(t, c)| (t.as_str(), *c))
            .collect();
        assert_eq!(
            got,
            vec![("数据", 2), ("分析", 1), ("据分", 1), ("据库", 1),]
        );
        // Punctuation, spaces and other scripts end a run; a lone character is no term.
        let content = scan("数，据 a数 カ。");
        assert!(content.terms.is_empty());
        // Latin words next to them are still words.
        let content = scan("neural网络network");
        let terms: Vec<&str> = content.terms.iter().map(|(t, _)| t.as_str()).collect();
        assert_eq!(terms, vec!["network", "neural", "网络"]);
    }

    /// 600 texts in ten scripts and what their pairs are, with each
    /// character's script taken from its Unicode name
    /// (`oracles cjk-vectors`, tools/oracles).
    #[test]
    fn pairs_match_the_unicode_name_vectors() {
        let text = include_str!("../tests/fixtures/cjk_bigram_vectors.jsonl");
        let mut checked = 0;
        for line in text.lines() {
            let v = json_support::from_str(line).unwrap();
            let input = v.get("text").and_then(|t| t.as_str()).unwrap();
            let want = v.get("terms").and_then(|t| t.as_object()).unwrap();
            let content = scan(input);
            let mut got: Vec<(String, u64)> = content
                .terms
                .iter()
                .map(|(t, c)| (t.clone(), u64::from(*c)))
                .collect();
            got.sort();
            let mut expect: Vec<(String, u64)> = want
                .iter()
                .map(|(t, c)| (t.clone(), c.as_u64().unwrap()))
                .collect();
            expect.sort();
            assert_eq!(got, expect, "{input:?}");
            checked += 1;
        }
        assert_eq!(checked, 600);
    }

    #[test]
    fn unmapped_characters_are_counted() {
        let content = scan("ab\u{FFFD}\u{FFFD} cd");
        assert_eq!(content.unmapped_chars, 2);
        assert_eq!(content.text_chars, 7);
    }

    #[test]
    fn file_references_resolve_only_to_known_names() {
        let known = Arc::new(KnownFiles::new(["sales.csv", "Lecture 1.pdf", "notes.txt"]));
        let _guard = ScanGuard::new(Some(known));
        let mut acc = ContentAccumulator::new(false);
        acc.push("df = pd.read_csv('data/Sales.csv'); np.array(x)");
        acc.push("see lecture 1.pdf, and notes.txt.");
        acc.push("unknown.csv");
        let refs = acc.finish("String").refs;
        assert_eq!(refs, vec!["data/sales.csv", "lecture 1.pdf", "notes.txt"]);
    }

    #[test]
    fn scanning_is_off_without_a_guard() {
        assert!(!enabled());
        assert!(ContentAccumulator::maybe_new().is_none());
        {
            let _guard = ScanGuard::new(None);
            assert!(enabled());
            assert!(ContentAccumulator::maybe_new().is_some());
        }
        assert!(!enabled());
    }

    #[test]
    fn sketches_estimate_overlap() {
        let mut a = ContentAccumulator::new(true);
        let mut b = ContentAccumulator::new(true);
        for i in 0..1000 {
            a.push(&format!("K{i}"));
        }
        for i in 500..1500 {
            b.push(&format!("K{i}"));
        }
        let (a, b) = (a.finish("String"), b.finish("String"));
        let j = jaccard_estimate(&a.sketch, &b.sketch);
        // True Jaccard: 500 / 1500.
        assert!((j - 1.0 / 3.0).abs() < 0.15, "jaccard {j}");
        let est = a.distinct_estimate();
        assert!((est - 1000.0).abs() < 400.0, "distinct {est}");
        let (ca, cb) = containment_estimates(&a, &b);
        assert!(
            (ca - 0.5).abs() < 0.2 && (cb - 0.5).abs() < 0.2,
            "{ca} {cb}"
        );
        // Small sets are exact.
        let mut c = ContentAccumulator::new(true);
        let mut d = ContentAccumulator::new(true);
        for v in ["a", "b", "c", "d"] {
            c.push(v);
        }
        for v in ["c", "d", "1.0"] {
            d.push(v);
        }
        d.push("1");
        let (c, d) = (c.finish("String"), d.finish("String"));
        assert_eq!(d.sketch.len(), 3, "1.0 and 1 are one value");
        assert_eq!(jaccard_estimate(&c.sketch, &d.sketch), 2.0 / 5.0);
    }

    #[test]
    fn isbn10_converts_to_isbn13() {
        assert_eq!(isbn10_to_13("0306406152"), "9780306406157");
        assert_eq!(isbn10_to_13("097522980X"), "9780975229804");
    }
}
