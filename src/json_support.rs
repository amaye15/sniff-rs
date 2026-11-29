// -----------------------------------------------------------------
// Value
// -----------------------------------------------------------------

/// The same six variants `serde_json::Value` has, in the same names -
/// this is what let the ~117 existing match/construction call sites
/// across every format reader keep compiling with minimal edits once
/// the crate-wide `JsonValue` alias was repointed here.
#[derive(Clone, Debug)]
pub(crate) enum Value {
    Null,
    Bool(bool),
    Number(Number),
    String(String),
    Array(Vec<Value>),
    Object(Map),
}

impl Value {
    pub(crate) fn is_null(&self) -> bool {
        matches!(self, Value::Null)
    }

    #[allow(dead_code)] // feature-gated nested readers + tests; not the default build
    pub(crate) fn is_object(&self) -> bool {
        matches!(self, Value::Object(_))
    }

    // Only called from feature-gated readers (e.g. Avro's schema
    // parser) - unused in a plain default build, same as several
    // other accessors on this type kept for API parity.
    #[allow(dead_code)]
    pub(crate) fn as_object(&self) -> Option<&Map> {
        match self {
            Value::Object(m) => Some(m),
            _ => None,
        }
    }

    /// Convenience wrapper matching `serde_json::Value::get`'s own
    /// by-key lookup (a non-object, or a missing key, both just give
    /// `None` - no panic, matching upstream). Only called from
    /// feature-gated readers today.
    #[allow(dead_code)]
    pub(crate) fn get(&self, key: &str) -> Option<&Value> {
        match self {
            Value::Object(m) => m.get(key),
            _ => None,
        }
    }

    // API parity with `serde_json::Value` - no known call site needs
    // this on `Value` directly today (every real use goes through an
    // already-matched `&Vec<Value>` or `as_array`).
    #[allow(dead_code)]
    pub(crate) fn is_array(&self) -> bool {
        matches!(self, Value::Array(_))
    }

    // Only called from feature-gated readers - unused in a plain
    // default build.
    #[allow(dead_code)]
    pub(crate) fn as_array(&self) -> Option<&Vec<Value>> {
        match self {
            Value::Array(a) => Some(a),
            _ => None,
        }
    }

    pub(crate) fn as_str(&self) -> Option<&str> {
        match self {
            Value::String(s) => Some(s.as_str()),
            _ => None,
        }
    }

    pub(crate) fn as_bool(&self) -> Option<bool> {
        match self {
            Value::Bool(b) => Some(*b),
            _ => None,
        }
    }

    pub(crate) fn as_f64(&self) -> Option<f64> {
        match self {
            Value::Number(n) => n.as_f64(),
            _ => None,
        }
    }

    // Thin forwarders for API parity with `serde_json::Value` - no
    // known call site needs these on `Value` directly today (every
    // real use goes through an already-matched `&Number`), but
    // they're free and match upstream's own surface.
    #[allow(dead_code)]
    pub(crate) fn as_i64(&self) -> Option<i64> {
        match self {
            Value::Number(n) => n.as_i64(),
            _ => None,
        }
    }

    #[allow(dead_code)]
    pub(crate) fn as_u64(&self) -> Option<u64> {
        match self {
            Value::Number(n) => n.as_u64(),
            _ => None,
        }
    }
}

// -----------------------------------------------------------------
// Number
// -----------------------------------------------------------------

/// Mirrors `serde_json::Number`'s real internal representation
/// exactly (verified directly against its own `number.rs`) - a
/// proven design, not worth deviating from: every non-
/// `arbitrary_precision` `Number` is in exactly one of these three
/// states, never a hybrid.
#[derive(Clone, Copy, Debug)]
enum N {
    /// A non-negative integer, up to the full range of `u64`.
    PosInt(u64),
    /// A negative integer - always strictly less than zero (a
    /// non-negative value is always represented as `PosInt` instead,
    /// matching upstream's own invariant).
    NegInt(i64),
    /// A floating-point value - always finite (`from_f64` rejects
    /// NaN/infinity at construction, matching upstream exactly).
    Float(f64),
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct Number(N);

impl Number {
    /// A real, deliberate quirk of `serde_json::Number`'s own accessor
    /// API, preserved here rather than "fixed": any integer in
    /// `0..=i64::MAX` is stored as a single `PosInt`, but answers
    /// `true` to *both* `is_i64()`/`as_i64()` *and*
    /// `is_u64()`/`as_u64()` simultaneously - there's no ambiguity in
    /// the underlying storage (it's still one value), just a
    /// deliberately double-classifying accessor surface. This
    /// project's own `profile_json_path` already relies on
    /// `n.is_i64() || n.is_u64()` being redundant-but-harmless in
    /// exactly this range.
    pub(crate) fn is_i64(&self) -> bool {
        match self.0 {
            N::PosInt(v) => v <= i64::MAX as u64,
            N::NegInt(_) => true,
            N::Float(_) => false,
        }
    }

    pub(crate) fn is_u64(&self) -> bool {
        matches!(self.0, N::PosInt(_))
    }

    #[allow(dead_code)]
    pub(crate) fn is_f64(&self) -> bool {
        matches!(self.0, N::Float(_))
    }

    pub(crate) fn as_i64(&self) -> Option<i64> {
        match self.0 {
            N::PosInt(v) if v <= i64::MAX as u64 => Some(v as i64),
            N::NegInt(v) => Some(v),
            _ => None,
        }
    }

    pub(crate) fn as_u64(&self) -> Option<u64> {
        match self.0 {
            N::PosInt(v) => Some(v),
            _ => None,
        }
    }

    pub(crate) fn as_f64(&self) -> Option<f64> {
        match self.0 {
            N::PosInt(v) => Some(v as f64),
            N::NegInt(v) => Some(v as f64),
            N::Float(v) => Some(v),
        }
    }

    /// `None` iff `f` is NaN or infinite - the exact gate upstream's
    /// own `Number::from_f64` uses (`number.rs`, confirmed directly:
    /// `if f.is_finite() { Some(..) } else { None }`).
    pub(crate) fn from_f64(f: f64) -> Option<Number> {
        if f.is_finite() {
            Some(Number(N::Float(f)))
        } else {
            None
        }
    }
}

macro_rules! number_from_signed {
        ($($ty:ty),* $(,)?) => {
            $(
                impl From<$ty> for Number {
                    fn from(v: $ty) -> Self {
                        let v = v as i64;
                        if v < 0 {
                            Number(N::NegInt(v))
                        } else {
                            Number(N::PosInt(v as u64))
                        }
                    }
                }
            )*
        };
    }
macro_rules! number_from_unsigned {
        ($($ty:ty),* $(,)?) => {
            $(
                impl From<$ty> for Number {
                    fn from(v: $ty) -> Self {
                        Number(N::PosInt(v as u64))
                    }
                }
            )*
        };
    }
number_from_signed!(i8, i16, i32, i64, isize);
number_from_unsigned!(u8, u16, u32, u64, usize);

impl std::fmt::Display for Number {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.0 {
            N::PosInt(v) => write!(f, "{v}"),
            N::NegInt(v) => write!(f, "{v}"),
            // Verified directly (probe against the real `zmij` crate
            // this project's own `serde_json` dependency actually
            // used for float formatting, cross-checked byte-for-byte
            // against `f64`'s own `Debug` output across an
            // adversarial set including subnormals, `f64::MAX`,
            // `-0.0`, and the hardest shortest-round-trip cases):
            // Rust's own `{:?}` formatting for `f64` already produces
            // the identical shortest-round-trippable digit sequence,
            // always containing a `.` or `e` (so a whole-number float
            // like `40.0` never collides textually with the integer
            // `40`). The only differences from `zmij`'s own output
            // are purely cosmetic (no `+` on a positive exponent; a
            // one-order-of-magnitude difference in the small-value
            // scientific-notation threshold) and never affect JSON
            // validity or round-trip correctness - not worth chasing,
            // since no test in this project pins down exact float
            // text (every JSON-mode test parses output back through a
            // real JSON parser before asserting anything).
            N::Float(v) => write!(f, "{v:?}"),
        }
    }
}

impl PartialEq for Number {
    // Same-variant-only, matching upstream's own manual impl exactly:
    // a `Number` parsed from the text "40" (`PosInt(40)`) is *not*
    // `==` a `Number` built via `Number::from_f64(40.0)`
    // (`Float(40.0)`), even though both convert to `40.0` via
    // `as_f64()`. This is upstream's real, documented behavior, not a
    // bug to "fix" - `Value`'s own numeric `PartialEq` (below) is
    // what makes `assert_eq!(v, 40.0)`-style comparisons work
    // regardless of which variant backs a given `Number`.
    fn eq(&self, other: &Self) -> bool {
        match (self.0, other.0) {
            (N::PosInt(a), N::PosInt(b)) => a == b,
            (N::NegInt(a), N::NegInt(b)) => a == b,
            (N::Float(a), N::Float(b)) => a == b,
            _ => false,
        }
    }
}

// -----------------------------------------------------------------
// Map (insertion-ordered - see docs/history for why this deliberately
// diverges from `serde_json::Map`'s own `BTreeMap`-backed, always-
// alphabetical behavior)
// -----------------------------------------------------------------

/// An ordered map from `String` to `Value`, backed by a plain
/// `Vec<(String, Value)>` with linear-scan lookups - realistic object
/// sizes in this tool's domain are rows/records (a handful to a few
/// dozen fields), not huge flat dictionaries, so an indexed/hashed
/// lookup structure would be real added complexity for no measurable
/// benefit (the "up to 14,703 flattened columns" scale this project's
/// own real-world testing has hit comes from *accumulating* many
/// small objects' worth of dot-notation column names across a deeply
/// nested document, never from one single `Object` with that many
/// direct sibling keys).
#[derive(Clone, Debug, Default)]
pub(crate) struct Map {
    entries: Vec<(String, Value)>,
}

impl Map {
    pub(crate) fn new() -> Self {
        Map {
            entries: Vec::new(),
        }
    }

    pub(crate) fn with_capacity(cap: usize) -> Self {
        Map {
            entries: Vec::with_capacity(cap),
        }
    }

    /// If `key` already exists, overwrites its value **in place at
    /// its existing position** and returns the old value - the
    /// conventional "ordered dict" contract (matching
    /// `indexmap::IndexMap::insert`'s own documented behavior).
    /// Otherwise appends `(key, value)` at the end and returns
    /// `None`.
    pub(crate) fn insert(&mut self, key: String, value: Value) -> Option<Value> {
        if let Some(slot) = self.entries.iter_mut().find(|(k, _)| *k == key) {
            Some(std::mem::replace(&mut slot.1, value))
        } else {
            self.entries.push((key, value));
            None
        }
    }

    pub(crate) fn get(&self, key: &str) -> Option<&Value> {
        self.entries.iter().find(|(k, _)| k == key).map(|(_, v)| v)
    }

    /// Appends `(key, value)` without `insert`'s own existing-key
    /// linear scan - only ever correct when the caller already knows
    /// `key` isn't already present (e.g. building a `Map` one entry
    /// per key of an already-deduplicated source like a `BTreeMap`).
    /// A real, severe bug used to live at exactly this shape: building
    /// the top-level JSON output's own `tables` object called
    /// `insert` once per table while iterating a `BTreeMap` (whose
    /// keys are already guaranteed unique by construction), so every
    /// insertion re-scanned every table already added - O(tables^2)
    /// for what only ever needed O(tables). A real INI file profiled
    /// with tens of thousands of sections (one `Map` entry per
    /// section) took 5+ seconds because of this alone, most of it in
    /// `Map::insert`'s own linear scan (profiler-confirmed - 31% of
    /// self time, plus another 12% in the `memcmp` it calls).
    /// Reserved for genuinely known-unique call sites only - calling
    /// this with a `key` that's already present creates a real
    /// duplicate entry, silently breaking `Map`'s own "at most one
    /// entry per key" invariant that `get`/`insert`/`iter` all rely
    /// on, which `insert` itself is what normally guarantees.
    pub(crate) fn push_unique(&mut self, key: String, value: Value) {
        self.entries.push((key, value));
    }

    // Currently unused (its last caller, INI's duplicate-key
    // pooling, was rewritten to a one-pass `&str -> index` map to
    // drop its per-key linear scan) - kept as the natural mutable
    // counterpart to `get`.
    #[allow(dead_code)]
    pub(crate) fn get_mut(&mut self, key: &str) -> Option<&mut Value> {
        self.entries
            .iter_mut()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v)
    }

    // Only exercised from `#[cfg(test)]` code today (an oracle
    // comparison's own key-shape check) - real API parity with
    // `serde_json::Map`, not dead weight.
    #[allow(dead_code)]
    pub(crate) fn contains_key(&self, key: &str) -> bool {
        self.entries.iter().any(|(k, _)| k == key)
    }

    pub(crate) fn len(&self) -> usize {
        self.entries.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    // Only called from `#[cfg(test)]` code today (oracle-comparison
    // key-set unions) - `profile_json_path`/`profile_json_records`
    // switched to `.iter()` so they can bucket values in one pass
    // instead of a second per-key lookup (see their own comments).
    #[allow(dead_code)]
    pub(crate) fn keys(&self) -> impl Iterator<Item = &String> {
        self.entries.iter().map(|(k, _)| k)
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&String, &Value)> {
        self.entries.iter().map(|(k, v)| (k, v))
    }
}

impl FromIterator<(String, Value)> for Map {
    fn from_iter<I: IntoIterator<Item = (String, Value)>>(iter: I) -> Self {
        let iter = iter.into_iter();
        let mut map = Map::with_capacity(iter.size_hint().0);
        // Same trick `parse_object` uses: a key whose hash is new is
        // provably not a duplicate, so it skips `insert`'s per-key
        // linear scan (which would make collecting a K-pair map
        // O(K^2) - real on a wide MessagePack/CBOR record). Only a
        // hash collision or a genuine duplicate key falls through to
        // the checked `insert`, which keeps "last value wins".
        let mut seen: std::collections::HashSet<u64, crate::FxBuildHasher> =
            std::collections::HashSet::default();
        for (k, v) in iter {
            if seen.insert(hash_object_key(&k)) {
                map.push_unique(k, v);
            } else {
                map.insert(k, v);
            }
        }
        map
    }
}

impl IntoIterator for Map {
    type Item = (String, Value);
    type IntoIter = std::vec::IntoIter<(String, Value)>;
    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

impl<'a> IntoIterator for &'a Map {
    type Item = (&'a String, &'a Value);
    type IntoIter = std::iter::Map<
        std::slice::Iter<'a, (String, Value)>,
        fn(&'a (String, Value)) -> (&'a String, &'a Value),
    >;
    fn into_iter(self) -> Self::IntoIter {
        self.entries.iter().map(|(k, v)| (k, v))
    }
}

impl PartialEq for Map {
    // Deliberately order-independent (map/set semantics: same
    // length, and every (k, v) in `self` has an equal `v` in
    // `other.get(k)`) - NOT the derived positional `Vec` equality.
    // This isn't optional polish: dozens of existing
    // `assert_eq!(v, json!({...}))` whole-tree comparisons in this
    // project's own test suite compare a parsed document against a
    // hand-typed literal with no guaranteed relationship between the
    // source's real key order and the order the test author typed
    // the literal in - today's `BTreeMap`-backed equality is
    // *already* order-independent in exactly this sense (a
    // `BTreeMap` has no concept of insertion order at all), so this
    // preserves that property even though the new `Map` itself now
    // *does* track order (for iteration/display purposes only).
    fn eq(&self, other: &Self) -> bool {
        self.len() == other.len() && self.entries.iter().all(|(k, v)| other.get(k) == Some(v))
    }
}

// -----------------------------------------------------------------
// Index - matching `serde_json::Value`'s real panic-free contract
// exactly: a static `Null` sentinel for anything that doesn't
// resolve (missing key, non-object indexed by string, out-of-bounds
// index, non-array indexed by usize). No `IndexMut` - confirmed no
// mutation-via-index exists anywhere in this project's own code.
// -----------------------------------------------------------------

static NULL: Value = Value::Null;

impl std::ops::Index<&str> for Value {
    type Output = Value;
    fn index(&self, key: &str) -> &Value {
        match self {
            Value::Object(m) => m.get(key).unwrap_or(&NULL),
            _ => &NULL,
        }
    }
}

impl std::ops::Index<usize> for Value {
    type Output = Value;
    fn index(&self, idx: usize) -> &Value {
        match self {
            Value::Array(a) => a.get(idx).unwrap_or(&NULL),
            _ => &NULL,
        }
    }
}

/// Same panic-free contract as `Value`'s own `Index<&str>` above -
/// matches `serde_json::Map`'s real `Index` impl, which a handful of
/// call sites index into directly (`&o["value"]`) rather than going
/// through `Value::Object(..)` first.
impl std::ops::Index<&str> for Map {
    type Output = Value;
    fn index(&self, key: &str) -> &Value {
        self.get(key).unwrap_or(&NULL)
    }
}

// -----------------------------------------------------------------
// Display (compact JSON) - shared string-escaping with the
// pretty-printer (json_support::ser, added in a later phase) rather
// than duplicated.
// -----------------------------------------------------------------

pub(crate) fn write_escaped_string(out: &mut String, s: &str) {
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            '\u{08}' => out.push_str("\\b"),
            '\u{0C}' => out.push_str("\\f"),
            c if (c as u32) < 0x20 => {
                out.push_str(&format!("\\u{:04x}", c as u32));
            }
            c => out.push(c),
        }
    }
    out.push('"');
}

fn write_compact(out: &mut String, v: &Value) {
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => write_escaped_string(out, s),
        Value::Array(items) => {
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(',');
                }
                write_compact(out, item);
            }
            out.push(']');
        }
        Value::Object(map) => write_compact_object(out, map),
    }
}

/// Renders a `&Map` in the same compact-JSON shape `write_compact`'s
/// own `Value::Object` arm does, without needing to own the map (that
/// arm delegates here) - `pub(crate)` so a caller that only has a
/// `&Map` on hand (e.g. a set of sample values it doesn't want to
/// take ownership of) can stringify it directly, rather than first
/// cloning into an owned `Value::Object` just to call `.to_string()`.
pub(crate) fn write_compact_object(out: &mut String, map: &Map) {
    out.push('{');
    for (i, (k, v)) in map.iter().enumerate() {
        if i > 0 {
            out.push(',');
        }
        write_escaped_string(out, k);
        out.push(':');
        write_compact(out, v);
    }
    out.push('}');
}

impl std::fmt::Display for Value {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut s = String::new();
        write_compact(&mut s, self);
        f.write_str(&s)
    }
}

// -----------------------------------------------------------------
// PartialEq - full ergonomic surface, matching `serde_json::Value`'s
// real one (`value/partial_eq.rs`, read directly) rather than a
// guessed-at subset, since getting this wrong silently breaks a
// specific comparison *direction* rather than failing to compile.
// -----------------------------------------------------------------

impl PartialEq for Value {
    fn eq(&self, other: &Self) -> bool {
        match (self, other) {
            (Value::Null, Value::Null) => true,
            (Value::Bool(a), Value::Bool(b)) => a == b,
            (Value::Number(a), Value::Number(b)) => a == b,
            (Value::String(a), Value::String(b)) => a == b,
            (Value::Array(a), Value::Array(b)) => a == b,
            (Value::Object(a), Value::Object(b)) => a == b,
            _ => false,
        }
    }
}

macro_rules! partialeq_str {
        ($($ty:ty),* $(,)?) => {
            $(
                impl PartialEq<$ty> for Value {
                    fn eq(&self, other: &$ty) -> bool {
                        self.as_str() == Some(other as &str)
                    }
                }
                impl PartialEq<Value> for $ty {
                    fn eq(&self, other: &Value) -> bool {
                        other.as_str() == Some(self as &str)
                    }
                }
                impl<'a> PartialEq<$ty> for &'a Value {
                    fn eq(&self, other: &$ty) -> bool {
                        self.as_str() == Some(other as &str)
                    }
                }
            )*
        };
    }
partialeq_str!(str, String);
impl PartialEq<&str> for Value {
    fn eq(&self, other: &&str) -> bool {
        self.as_str() == Some(*other)
    }
}
impl PartialEq<Value> for &str {
    fn eq(&self, other: &Value) -> bool {
        other.as_str() == Some(*self)
    }
}
// No explicit `impl PartialEq<&str> for &Value`: core's own blanket
// `impl<A, B> PartialEq<&B> for &A where A: PartialEq<B>` already
// derives it from `Value: PartialEq<str>` (via `partialeq_str!`
// above) - writing it by hand would conflict with that blanket impl.

macro_rules! partialeq_numeric {
        ($($ty:ty, $conv:ident, $cmp:ty);* $(;)?) => {
            $(
                impl PartialEq<$ty> for Value {
                    fn eq(&self, other: &$ty) -> bool {
                        self.$conv().is_some_and(|v| v == *other as $cmp)
                    }
                }
                impl PartialEq<Value> for $ty {
                    fn eq(&self, other: &Value) -> bool {
                        other.$conv().is_some_and(|v| v == *self as $cmp)
                    }
                }
                impl<'a> PartialEq<$ty> for &'a Value {
                    fn eq(&self, other: &$ty) -> bool {
                        self.$conv().is_some_and(|v| v == *other as $cmp)
                    }
                }
            )*
        };
    }
partialeq_numeric! {
    i8, as_i64, i64; i16, as_i64, i64; i32, as_i64, i64; i64, as_i64, i64; isize, as_i64, i64;
    u8, as_u64, u64; u16, as_u64, u64; u32, as_u64, u64; u64, as_u64, u64; usize, as_u64, u64;
    f32, as_f64, f64; f64, as_f64, f64;
}

impl PartialEq<bool> for Value {
    fn eq(&self, other: &bool) -> bool {
        matches!(self, Value::Bool(b) if b == other)
    }
}
impl PartialEq<Value> for bool {
    fn eq(&self, other: &Value) -> bool {
        matches!(other, Value::Bool(b) if b == self)
    }
}
impl PartialEq<bool> for &Value {
    fn eq(&self, other: &bool) -> bool {
        matches!(self, Value::Bool(b) if b == other)
    }
}

// -----------------------------------------------------------------
// From<T>
// -----------------------------------------------------------------

impl From<bool> for Value {
    fn from(b: bool) -> Self {
        Value::Bool(b)
    }
}

macro_rules! value_from_integer {
        ($($ty:ty),* $(,)?) => {
            $(
                impl From<$ty> for Value {
                    fn from(v: $ty) -> Self {
                        Value::Number(Number::from(v))
                    }
                }
            )*
        };
    }
value_from_integer!(i8, i16, i32, i64, isize, u8, u16, u32, u64, usize);

impl From<f32> for Value {
    fn from(f: f32) -> Self {
        Number::from_f64(f as f64).map_or(Value::Null, Value::Number)
    }
}
impl From<f64> for Value {
    fn from(f: f64) -> Self {
        Number::from_f64(f).map_or(Value::Null, Value::Number)
    }
}
impl From<String> for Value {
    fn from(s: String) -> Self {
        Value::String(s)
    }
}
impl From<&str> for Value {
    fn from(s: &str) -> Self {
        Value::String(s.to_string())
    }
}
impl From<Number> for Value {
    fn from(n: Number) -> Self {
        Value::Number(n)
    }
}
impl From<Map> for Value {
    fn from(m: Map) -> Self {
        Value::Object(m)
    }
}
impl<T: Into<Value>> From<Vec<T>> for Value {
    fn from(v: Vec<T>) -> Self {
        Value::Array(v.into_iter().map(Into::into).collect())
    }
}

// A real addition beyond `serde_json::Value`'s own `From` surface:
// this codebase's `json!` macro fallback arm interpolates a few
// borrowed values directly (e.g. `k: &i64` from a `.iter()` over
// `&[i64]`) - upstream handles this generically via `Serialize`,
// which this project deliberately doesn't reimplement (see docs/history).
// A single blanket impl over `Copy` types covers every such site in
// one shot with no coherence conflict (it can never overlap the
// reflexive `impl<T> From<T> for T`, since `Value` itself isn't
// `Copy`).
impl<T: Copy> From<&T> for Value
where
    Value: From<T>,
{
    fn from(v: &T) -> Self {
        Value::from(*v)
    }
}

// -----------------------------------------------------------------
// Parser
// -----------------------------------------------------------------
//
// A recursive-descent parser over `&str` - this project already
// reads whole files into memory for every other format, so streaming
// isn't a real requirement. Every grammar edge case below was
// verified directly against `serde_json`'s own `de.rs`/`read.rs`
// before being trusted, the same "read the real crate's source as
// the spec" discipline every other hand-roll in this project follows
// - this parser also runs on genuinely untrusted arbitrary text at
// two real call sites (`is_embedded_json` on raw CSV cell contents,
// `is_jwt` on base64url-decoded JWT segments), so correctness and
// panic-freedom on malformed/adversarial input is a real requirement,
// not just fidelity to well-formed files this tool would itself
// produce.

/// A recursion/nesting-depth guard matching `serde_json`'s own
/// confirmed constant exactly (128 levels of nested `[`/`{`) - a real
/// safety requirement, not just fidelity: two call sites run this
/// parser on untrusted text, so an unbounded native recursion risks
/// an uncatchable stack-overflow process abort rather than a clean
/// parse error.
const MAX_DEPTH: u32 = 128;

#[derive(Debug)]
pub(crate) struct ParseError {
    message: String,
    line: usize,
    column: usize,
}

impl std::fmt::Display for ParseError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} at line {} column {}",
            self.message, self.line, self.column
        )
    }
}

impl std::error::Error for ParseError {}

struct Parser<'a> {
    bytes: &'a [u8],
    pos: usize,
    depth: u32,
}

/// Non-cryptographic hash of an object key, used only to short-
/// circuit `Map::insert`'s per-key linear duplicate scan while
/// parsing (see `parse_object`). A collision is harmless here - it
/// just routes that one key through the full checked `insert`.
fn hash_object_key(key: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut h = crate::FxHasher::default();
    key.hash(&mut h);
    h.finish()
}

impl<'a> Parser<'a> {
    fn new(s: &'a str) -> Self {
        Parser {
            bytes: s.as_bytes(),
            pos: 0,
            depth: 0,
        }
    }

    /// One-based line/column at the current byte offset - computed
    /// on demand (only ever needed once, at the point an error is
    /// raised), by scanning from the start. This project's own hand-
    /// rolled CSV/TOML/YAML parsers all take the identical "just
    /// rescan for the error message, don't track it on every byte"
    /// approach.
    fn error_at(&self, pos: usize, message: impl Into<String>) -> ParseError {
        let mut line = 1;
        let mut col = 1;
        for &b in &self.bytes[..pos.min(self.bytes.len())] {
            if b == b'\n' {
                line += 1;
                col = 1;
            } else {
                col += 1;
            }
        }
        ParseError {
            message: message.into(),
            line,
            column: col,
        }
    }

    fn error(&self, message: impl Into<String>) -> ParseError {
        self.error_at(self.pos, message)
    }

    fn peek(&self) -> Option<u8> {
        self.bytes.get(self.pos).copied()
    }

    fn bump(&mut self) -> Option<u8> {
        let b = self.peek()?;
        self.pos += 1;
        Some(b)
    }

    /// Exactly `' ' | '\t' | '\n' | '\r'` - `serde_json`'s own real
    /// whitespace set, verified directly against `de.rs` (nothing
    /// else: no form feed, no vertical tab, no Unicode whitespace).
    fn skip_whitespace(&mut self) {
        while matches!(self.peek(), Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
    }

    fn expect(&mut self, byte: u8) -> std::result::Result<(), ParseError> {
        if self.peek() == Some(byte) {
            self.pos += 1;
            Ok(())
        } else {
            Err(self.error(format!(
                "expected {:?}, found {:?}",
                byte as char,
                self.peek().map(|b| b as char)
            )))
        }
    }

    fn parse_value(&mut self) -> std::result::Result<Value, ParseError> {
        self.skip_whitespace();
        match self.peek() {
            Some(b'n') => self.parse_literal("null", Value::Null),
            Some(b't') => self.parse_literal("true", Value::Bool(true)),
            Some(b'f') => self.parse_literal("false", Value::Bool(false)),
            Some(b'"') => self.parse_string().map(Value::String),
            Some(b'[') => self.parse_array(),
            Some(b'{') => self.parse_object(),
            Some(b'-' | b'0'..=b'9') => self.parse_number(),
            Some(other) => Err(self.error(format!("unexpected character {:?}", other as char))),
            None => Err(self.error("unexpected end of input")),
        }
    }

    fn parse_literal(&mut self, lit: &str, value: Value) -> std::result::Result<Value, ParseError> {
        let start = self.pos;
        if self.bytes[start..].starts_with(lit.as_bytes()) {
            self.pos += lit.len();
            Ok(value)
        } else {
            Err(self.error(format!("expected literal {lit:?}")))
        }
    }

    fn enter(&mut self) -> std::result::Result<(), ParseError> {
        self.depth += 1;
        if self.depth > MAX_DEPTH {
            return Err(
                self.error("recursion limit exceeded (128 levels of nested arrays/objects)")
            );
        }
        Ok(())
    }

    fn parse_array(&mut self) -> std::result::Result<Value, ParseError> {
        self.enter()?;
        self.pos += 1; // consume '['
        let mut items = Vec::new();
        self.skip_whitespace();
        if self.peek() == Some(b']') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(Value::Array(items));
        }
        loop {
            items.push(self.parse_value()?);
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b']') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(self.error("expected ',' or ']' in array")),
            }
        }
        self.depth -= 1;
        Ok(Value::Array(items))
    }

    fn parse_object(&mut self) -> std::result::Result<Value, ParseError> {
        self.enter()?;
        self.pos += 1; // consume '{'
        // A small non-zero starting capacity rather than `Map::new()`
        // (0 capacity) - found via real profiling (`samply`/`atos`
        // against this project's own release build) that `Map::
        // insert`'s own `Vec` growth was a genuine, repeated cost
        // here: real-world JSON objects overwhelmingly have more than
        // one or two fields, so starting at 0 and doubling up through
        // several small reallocations per object adds up once a file
        // has hundreds of thousands of records. 8 is a plain guess at
        // "big enough for most objects, small enough not to waste
        // memory on tiny ones" - not tuned against a specific corpus,
        // since `Vec::with_capacity` still degrades gracefully (one
        // more real reallocation, no different from today) for any
        // object wider than this.
        let mut map = Map::with_capacity(8);
        // `Map::insert`'s duplicate-key check is a linear scan of
        // everything inserted so far, so calling it once per key
        // makes parsing a K-field object O(K^2) - real at a few
        // hundred fields, but real-world JSON is overwhelmingly
        // narrow (a handful of fields per record), and hashing every
        // key to guard against a width that almost never happens is
        // its own real cost there: a `HashSet` allocates on its first
        // insert regardless of how few keys ever go in, and hashing
        // (even with `FxHasher`) plus probing a handful of short keys
        // is measurably *more* work than the linear scan it exists to
        // avoid - the identical lesson `bucket_object_fields`'s own
        // doc comment already draws for a sibling hot loop. So the
        // hash set is built lazily: below `WIDE_OBJECT_THRESHOLD`
        // keys, every insert just goes straight through `Map::insert`
        // (its own scan is at most a few dozen cheap string
        // comparisons total at that width); only once an object
        // actually grows past the threshold does paying for the hash
        // set start being worth it, so it's populated in one pass
        // over the keys already collected and used for every key from
        // then on. A key whose hash has never been seen is provably
        // new and skips `insert`'s scan entirely; only a hash
        // *collision* (astronomically rare for short keys in one
        // object) or a genuine duplicate key falls back to the full
        // checked `insert`, which does the right thing either way
        // (overwrite in place / append).
        const WIDE_OBJECT_THRESHOLD: usize = 16;
        let mut seen_key_hashes: Option<std::collections::HashSet<u64, crate::FxBuildHasher>> =
            None;
        self.skip_whitespace();
        if self.peek() == Some(b'}') {
            self.pos += 1;
            self.depth -= 1;
            return Ok(Value::Object(map));
        }
        loop {
            self.skip_whitespace();
            if self.peek() != Some(b'"') {
                return Err(self.error("expected a string key in object"));
            }
            let key = self.parse_string()?;
            self.skip_whitespace();
            self.expect(b':')?;
            let value = self.parse_value()?;
            // Last value wins on a duplicate key - falls out of
            // `Map::insert`'s own overwrite behavior, matching
            // `serde_json`'s own confirmed "last value silently
            // wins" duplicate-key convention.
            match &mut seen_key_hashes {
                Some(seen) => {
                    if seen.insert(hash_object_key(&key)) {
                        map.push_unique(key, value);
                    } else {
                        map.insert(key, value);
                    }
                }
                None => {
                    map.insert(key, value);
                    if map.len() > WIDE_OBJECT_THRESHOLD {
                        // A wide object rarely stops growing right at
                        // the threshold, so seed the table a few
                        // multiples past what's already known to
                        // avoid the first several rehashes an object
                        // that ends up hundreds of fields wide would
                        // otherwise walk through one small grow at a
                        // time.
                        let mut seen = std::collections::HashSet::with_capacity_and_hasher(
                            map.len() * 4,
                            crate::FxBuildHasher::default(),
                        );
                        for (k, _) in map.iter() {
                            seen.insert(hash_object_key(k));
                        }
                        seen_key_hashes = Some(seen);
                    }
                }
            }
            self.skip_whitespace();
            match self.peek() {
                Some(b',') => {
                    self.pos += 1;
                }
                Some(b'}') => {
                    self.pos += 1;
                    break;
                }
                _ => return Err(self.error("expected ',' or '}' in object")),
            }
        }
        self.depth -= 1;
        Ok(Value::Object(map))
    }

    /// Parses a JSON string literal (the opening `"` must still be
    /// the current byte) into a `String`. Handles the standard 8
    /// escapes plus `\uXXXX`, with strict UTF-16 surrogate-pair
    /// handling verified directly against `serde_json`'s own
    /// `read.rs`: a lone leading surrogate not immediately followed
    /// by a valid trailing surrogate, or a lone trailing surrogate on
    /// its own, is a hard parse error - never a silent `U+FFFD`
    /// substitution.
    fn parse_string(&mut self) -> std::result::Result<String, ParseError> {
        self.pos += 1; // consume opening '"'
        let mut out = String::new();
        loop {
            let start = self.pos;
            while let Some(b) = self.peek() {
                if b == b'"' || b == b'\\' || b < 0x20 {
                    break;
                }
                self.pos += 1;
            }
            // Bytes `start..self.pos` are plain UTF-8 content with no
            // escapes or control characters - this project's own
            // `&str` input is already valid UTF-8, so this slice is
            // guaranteed valid UTF-8 too (it never splits a
            // multi-byte sequence, since none of the three stop
            // conditions above can occur mid-sequence: continuation
            // bytes are always >= 0x80).
            out.push_str(std::str::from_utf8(&self.bytes[start..self.pos]).unwrap());
            match self.peek() {
                Some(b'"') => {
                    self.pos += 1;
                    return Ok(out);
                }
                Some(b'\\') => {
                    self.pos += 1;
                    self.parse_escape(&mut out)?;
                }
                Some(b) if b < 0x20 => {
                    return Err(self.error(format!(
                        "control character {b:#04x} must be escaped in a JSON string"
                    )));
                }
                _ => return Err(self.error("unterminated string")),
            }
        }
    }

    fn parse_escape(&mut self, out: &mut String) -> std::result::Result<(), ParseError> {
        let esc = self
            .bump()
            .ok_or_else(|| self.error("unterminated escape"))?;
        match esc {
            b'"' => out.push('"'),
            b'\\' => out.push('\\'),
            b'/' => out.push('/'),
            b'b' => out.push('\u{08}'),
            b'f' => out.push('\u{0C}'),
            b'n' => out.push('\n'),
            b'r' => out.push('\r'),
            b't' => out.push('\t'),
            b'u' => {
                let cp = self.parse_hex4()?;
                if (0xD800..=0xDBFF).contains(&cp) {
                    // A leading surrogate must be immediately
                    // followed by a `\u` trailing surrogate.
                    if self.peek() != Some(b'\\') {
                        return Err(self.error("unpaired UTF-16 surrogate in \\u escape"));
                    }
                    self.pos += 1;
                    if self.peek() != Some(b'u') {
                        return Err(self.error("unpaired UTF-16 surrogate in \\u escape"));
                    }
                    self.pos += 1;
                    let low = self.parse_hex4()?;
                    if !(0xDC00..=0xDFFF).contains(&low) {
                        return Err(self.error("invalid low surrogate in \\u escape pair"));
                    }
                    let combined = 0x10000 + ((cp - 0xD800) << 10) + (low - 0xDC00);
                    let c = char::from_u32(combined)
                        .ok_or_else(|| self.error("invalid surrogate pair codepoint"))?;
                    out.push(c);
                } else if (0xDC00..=0xDFFF).contains(&cp) {
                    // A lone trailing surrogate with no preceding
                    // leading surrogate is always an error.
                    return Err(self.error("lone trailing UTF-16 surrogate in \\u escape"));
                } else {
                    let c = char::from_u32(cp)
                        .ok_or_else(|| self.error("invalid \\u escape codepoint"))?;
                    out.push(c);
                }
            }
            other => {
                return Err(self.error(format!("invalid escape character {:?}", other as char)));
            }
        }
        Ok(())
    }

    fn parse_hex4(&mut self) -> std::result::Result<u32, ParseError> {
        let mut cp = 0u32;
        for _ in 0..4 {
            let b = self
                .bump()
                .ok_or_else(|| self.error("unterminated \\u escape"))?;
            let digit = match b {
                b'0'..=b'9' => b - b'0',
                b'a'..=b'f' => b - b'a' + 10,
                b'A'..=b'F' => b - b'A' + 10,
                _ => return Err(self.error("invalid hex digit in \\u escape")),
            };
            cp = (cp << 4) | u32::from(digit);
        }
        Ok(cp)
    }

    /// Numbers: `-? int frac? exp?`. Leading zeros (other than a
    /// bare `0`) are rejected; a digit is required on both sides of
    /// a decimal point; an integer literal too large for `u64` falls
    /// back to `f64` (only erroring if even `f64` overflows to
    /// infinity); `-0` with no fraction/exponent is a `Float(-0.0)`,
    /// not an integer - all verified directly against `serde_json`'s
    /// own `de.rs` rather than assumed from RFC 8259 alone.
    fn parse_number(&mut self) -> std::result::Result<Value, ParseError> {
        let start = self.pos;
        let negative = self.peek() == Some(b'-');
        if negative {
            self.pos += 1;
        }
        let int_start = self.pos;
        match self.peek() {
            Some(b'0') => {
                self.pos += 1;
                if matches!(self.peek(), Some(b'0'..=b'9')) {
                    return Err(self.error("invalid number: leading zero"));
                }
            }
            Some(b'1'..=b'9') => {
                while matches!(self.peek(), Some(b'0'..=b'9')) {
                    self.pos += 1;
                }
            }
            _ => return Err(self.error("invalid number: expected a digit")),
        }
        let int_end = self.pos;
        let mut is_float = false;
        if self.peek() == Some(b'.') {
            is_float = true;
            self.pos += 1;
            let frac_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == frac_start {
                return Err(self.error("invalid number: expected a digit after '.'"));
            }
        }
        if matches!(self.peek(), Some(b'e' | b'E')) {
            is_float = true;
            self.pos += 1;
            if matches!(self.peek(), Some(b'+' | b'-')) {
                self.pos += 1;
            }
            let exp_start = self.pos;
            while matches!(self.peek(), Some(b'0'..=b'9')) {
                self.pos += 1;
            }
            if self.pos == exp_start {
                return Err(self.error("invalid number: expected a digit in exponent"));
            }
        }
        let text = std::str::from_utf8(&self.bytes[start..self.pos]).unwrap();

        // `-0` with no fraction/exponent is a genuine `serde_json`
        // quirk: it parses as `Float(-0.0)`, not as the integer 0 -
        // replicated exactly rather than "fixed", since real files
        // and this project's own oracle test both need to agree with
        // it.
        if !is_float && negative && int_end - int_start == 1 && self.bytes[int_start] == b'0' {
            return Ok(Value::Number(Number(N::Float(-0.0))));
        }

        if !is_float {
            // Plain integer literal - try to fit it into i64/u64
            // exactly first; only fall back to f64 (matching
            // `serde_json`'s own overflow behavior) if it doesn't.
            let digits = &text[if negative { 1 } else { 0 }..];
            if let Ok(u) = digits.parse::<u64>() {
                return Ok(Value::Number(if negative {
                    if u == 0 {
                        Number(N::PosInt(0))
                    } else if u <= (i64::MAX as u64) + 1 {
                        Number(N::NegInt((-(u as i128)) as i64))
                    } else {
                        // Too negative even for i64::MIN - fall
                        // through to f64 below.
                        return self.number_as_f64(text);
                    }
                } else {
                    Number(N::PosInt(u))
                }));
            }
            return self.number_as_f64(text);
        }
        self.number_as_f64(text)
    }

    fn number_as_f64(&self, text: &str) -> std::result::Result<Value, ParseError> {
        let f: f64 = text
            .parse()
            .map_err(|_| self.error("invalid number literal"))?;
        if f.is_infinite() {
            return Err(self.error("number out of range"));
        }
        Ok(Value::Number(Number(N::Float(f))))
    }
}

/// Parses `s` into a `Value`. Requires the entire input (aside from
/// trailing whitespace) to be consumed - trailing non-whitespace
/// content after a complete top-level value is a hard error,
/// matching `serde_json`'s own confirmed behavior and exactly what
/// this project's own `read_json_values` single-document-vs-JSON-
/// Lines fallback logic already depends on.
pub(crate) fn from_str(s: &str) -> std::result::Result<Value, ParseError> {
    let mut parser = Parser::new(s);
    let value = parser.parse_value()?;
    parser.skip_whitespace();
    if parser.pos != parser.bytes.len() {
        return Err(parser.error("trailing characters after a complete JSON value"));
    }
    Ok(value)
}

/// `scan_value`'s own shared multi-byte scan dispatcher - routes to
/// `simd_support::find_any`'s wide-lane scan by default (nightly),
/// or the identical plain scalar scan `--no-default-features`
/// (stable, no-SIMD) builds use, when `simd` is off.
#[cfg(feature = "simd")]
fn json_scan_find_any<const N: usize>(haystack: &[u8], needles: [u8; N]) -> Option<usize> {
    super::simd_support::find_any(haystack, needles)
}

#[cfg(not(feature = "simd"))]
fn json_scan_find_any<const N: usize>(haystack: &[u8], needles: [u8; N]) -> Option<usize> {
    haystack.iter().position(|&x| needles.contains(&x))
}

/// A bounded byte-window over a `Read`, used by `stream_top_level`
/// below to find each top-level value's exact byte span without ever
/// holding the whole source resident. Keeps at most `CHUNK` unconsumed
/// bytes buffered (plus whatever a single in-progress value's span
/// needs); the consumed prefix is discarded on refill.
struct ByteWindow<R> {
    reader: R,
    buf: Vec<u8>,
    pos: usize,
    eof: bool,
}

impl<R: std::io::Read> ByteWindow<R> {
    const CHUNK: usize = 64 * 1024;

    fn new(reader: R) -> Self {
        ByteWindow {
            reader,
            buf: Vec::new(),
            pos: 0,
            eof: false,
        }
    }

    /// Ensures at least one unconsumed byte is available if the stream
    /// isn't exhausted. Returns `Err` only on a genuine I/O failure.
    fn fill(&mut self) -> std::result::Result<(), ParseError> {
        while self.pos >= self.buf.len() && !self.eof {
            if self.pos > 0 {
                self.buf.drain(..self.pos);
                self.pos = 0;
            }
            let start = self.buf.len();
            self.buf.resize(start + Self::CHUNK, 0);
            match self.reader.read(&mut self.buf[start..]) {
                Ok(0) => {
                    self.buf.truncate(start);
                    self.eof = true;
                }
                Ok(n) => self.buf.truncate(start + n),
                Err(e) => {
                    return Err(ParseError {
                        message: format!("I/O error while reading JSON: {e}"),
                        line: 0,
                        column: 0,
                    });
                }
            }
        }
        Ok(())
    }

    fn peek(&mut self) -> std::result::Result<Option<u8>, ParseError> {
        self.fill()?;
        Ok(self.buf.get(self.pos).copied())
    }

    fn bump(&mut self) -> std::result::Result<Option<u8>, ParseError> {
        let b = self.peek()?;
        if b.is_some() {
            self.pos += 1;
        }
        Ok(b)
    }

    fn skip_ws(&mut self) -> std::result::Result<(), ParseError> {
        while matches!(self.peek()?, Some(b' ' | b'\t' | b'\n' | b'\r')) {
            self.pos += 1;
        }
        Ok(())
    }

    fn err(&self, message: impl Into<String>) -> ParseError {
        ParseError {
            message: message.into(),
            line: 0,
            column: 0,
        }
    }

    /// Consumes exactly one complete JSON value's bytes into `out`
    /// (which is cleared first), by tracking string state and
    /// `{}`/`[]` nesting depth - it never parses the value's meaning,
    /// only finds where it ends. The caller then hands `out` to
    /// `from_str` for real parsing/validation. A value is complete
    /// once the scanner is outside any string, back at depth 0, has
    /// consumed at least one byte, and the next byte is EOF,
    /// whitespace, or one of `,` `]` `}`.
    ///
    /// Three genuinely different scan modes, each bulk-copying
    /// however many "ordinary" bytes it can before reacting to the
    /// next byte that actually matters - the same "batch the common
    /// case" idea `parse_csv`'s own `InField` rewrite and the XML
    /// byte-window scanners' own `copy_until_lt` already established,
    /// carried over here to close this project's last remaining
    /// byte-at-a-time hot loop of this shape:
    ///
    /// - **Inside a string**: only `"` (ends the string) and `\`
    ///   (arms an escape) matter. A `\` always consumes exactly one
    ///   more byte as an opaque, unconditionally-escaped pair,
    ///   *regardless of that byte's own value* - this is what makes
    ///   dropping the old per-iteration `escaped` flag sound rather
    ///   than an approximation: `\\` followed by a real `"` is traced
    ///   through explicitly in this function's own test module
    ///   (`scan_value_handles_an_escaped_backslash_immediately_
    ///   followed_by_a_real_closing_quote`) to confirm the escaped
    ///   backslash is consumed as its own atomic pair and the
    ///   following quote is still correctly recognized as real.
    /// - **Outside a string, at depth > 0**: only `"`/`{`/`}`/`[`/`]`
    ///   matter - the depth-0 exit condition (whitespace/`,`/`]`/`}`)
    ///   can never fire while depth > 0, so every other byte is
    ///   genuinely ordinary content safe to skip over in bulk.
    /// - **Outside a string, at depth 0** (leading whitespace before
    ///   the value starts, or scanning a bare top-level scalar like a
    ///   plain number/bool/null): unchanged from the original byte-
    ///   at-a-time scan - this state is inherently short-lived for
    ///   the overwhelmingly common "value is an object/array" case
    ///   (depth reaches 1 on the very first non-whitespace byte and
    ///   never returns to 0 until the value's own last byte), so
    ///   there's no real hot loop here worth the added complexity of
    ///   bulk-copying it too.
    fn scan_value(&mut self, out: &mut Vec<u8>) -> std::result::Result<(), ParseError> {
        out.clear();
        let mut depth: i64 = 0;
        let mut in_string = false;
        loop {
            if in_string {
                self.fill()?;
                let rest = &self.buf[self.pos..];
                if rest.is_empty() {
                    return Err(self.err("unexpected end of input inside a JSON value"));
                }
                match json_scan_find_any(rest, *b"\"\\") {
                    Some(off) => {
                        out.extend_from_slice(&rest[..off]);
                        self.pos += off;
                    }
                    None => {
                        let n = rest.len();
                        out.extend_from_slice(rest);
                        self.pos += n;
                        continue;
                    }
                }
                let b = self.buf[self.pos];
                self.pos += 1;
                out.push(b);
                if b == b'\\' {
                    // The next byte is always part of this escape,
                    // no matter what it is - never re-examined for
                    // its own meaning, matching the old `escaped`
                    // flag's own behavior exactly.
                    match self.bump()? {
                        Some(esc) => out.push(esc),
                        None => {
                            return Err(self.err("unexpected end of input inside a JSON value"));
                        }
                    }
                } else {
                    in_string = false;
                }
            } else if depth > 0 {
                self.fill()?;
                let rest = &self.buf[self.pos..];
                if rest.is_empty() {
                    return Err(self.err("unexpected end of input inside a JSON value"));
                }
                match json_scan_find_any(rest, *b"\"{}[]") {
                    Some(off) => {
                        out.extend_from_slice(&rest[..off]);
                        self.pos += off;
                    }
                    None => {
                        let n = rest.len();
                        out.extend_from_slice(rest);
                        self.pos += n;
                        continue;
                    }
                }
                let b = self.buf[self.pos];
                self.pos += 1;
                out.push(b);
                match b {
                    b'"' => in_string = true,
                    b'{' | b'[' => depth += 1,
                    b'}' | b']' => {
                        depth -= 1;
                        if depth < 0 {
                            return Err(self.err("unbalanced ']' or '}' in JSON"));
                        }
                    }
                    _ => unreachable!(
                        "json_scan_find_any only ever returns an offset to one of the five bytes just matched on above"
                    ),
                }
            } else {
                match self.peek()? {
                    None => {
                        if out.is_empty() {
                            return Err(self.err("unexpected end of input inside a JSON value"));
                        }
                        return Ok(());
                    }
                    Some(b) => {
                        if !out.is_empty()
                            && matches!(b, b' ' | b'\t' | b'\n' | b'\r' | b',' | b']' | b'}')
                        {
                            return Ok(());
                        }
                        self.pos += 1;
                        out.push(b);
                        match b {
                            b'"' => in_string = true,
                            b'{' | b'[' => depth += 1,
                            b'}' | b']' => {
                                depth -= 1;
                                if depth < 0 {
                                    return Err(self.err("unbalanced ']' or '}' in JSON"));
                                }
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    /// Reads one JSON string literal at the current position (which
    /// must be `"`), with escapes decoded - used by `stream_nested_
    /// array`'s and `stream_object_of_arrays`'s own key-matching
    /// loops, which need the string's real value to compare against
    /// a known field name, unlike `scan_value`'s own span-only
    /// tracking. Byte-safe for multi-byte UTF-8 content: every
    /// unescaped byte is pushed straight through (a continuation
    /// byte is always `>= 0x80`, never one of the single-byte ASCII
    /// structural characters this scan branches on), and a `\uXXXX`
    /// escape's resulting codepoint is encoded to UTF-8 before being
    /// appended - the same "decode once, byte-safe" discipline this
    /// project's other hand-rolled string scanners already use.
    fn scan_string(&mut self) -> std::result::Result<String, ParseError> {
        if self.bump()? != Some(b'"') {
            return Err(self.err("expected '\"' to start a JSON string"));
        }
        let mut bytes: Vec<u8> = Vec::new();
        loop {
            match self.bump()? {
                None => return Err(self.err("unexpected end of input inside a JSON string")),
                Some(b'"') => {
                    return String::from_utf8(bytes)
                        .map_err(|_| self.err("invalid UTF-8 in JSON string"));
                }
                Some(b'\\') => match self.bump()? {
                    Some(b'"') => bytes.push(b'"'),
                    Some(b'\\') => bytes.push(b'\\'),
                    Some(b'/') => bytes.push(b'/'),
                    Some(b'b') => bytes.push(0x08),
                    Some(b'f') => bytes.push(0x0c),
                    Some(b'n') => bytes.push(b'\n'),
                    Some(b'r') => bytes.push(b'\r'),
                    Some(b't') => bytes.push(b'\t'),
                    Some(b'u') => {
                        let mut cp: u32 = 0;
                        for _ in 0..4 {
                            let d = self
                                .bump()?
                                .ok_or_else(|| self.err("truncated \\u escape"))?;
                            let digit = (d as char)
                                .to_digit(16)
                                .ok_or_else(|| self.err("invalid \\u escape"))?;
                            cp = cp * 16 + digit;
                        }
                        match char::from_u32(cp) {
                            Some(c) => {
                                let mut buf = [0u8; 4];
                                bytes.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
                            }
                            None => return Err(self.err("invalid \\u escape codepoint")),
                        }
                    }
                    _ => return Err(self.err("invalid escape sequence in JSON string")),
                },
                Some(b) => bytes.push(b),
            }
        }
    }
}

impl ParseError {
    /// Lets a caller outside this module (a format reader built on
    /// `stream_nested_array`/`stream_object_of_arrays`, whose own
    /// record-building can fail for reasons this parser knows
    /// nothing about - a `Feature` whose `properties` isn't an
    /// object, say, or `sniff-rs diff`'s own "this table's value
    /// isn't an array" check) signal its own error through the same
    /// channel `on_value`/`on_entry` already reports parse errors
    /// through, rather than needing a second, parallel error path.
    pub(crate) fn custom(message: impl Into<String>) -> Self {
        ParseError {
            message: message.into(),
            line: 0,
            column: 0,
        }
    }
}

/// Streams the array found by descending through a fixed sequence of
/// object keys from the document's own top level (e.g. `&["log",
/// "entries"]` for HAR, `&["features"]` for GeoJSON) - the same
/// technique `stream_top_level` already uses for a bare top-level
/// array, just preceded by a "find the right key, skip every other
/// one" object walk. A sibling key's own value is skipped via the
/// same byte-span scan `scan_value` already does for a whole
/// top-level value - its content is never parsed, only walked past -
/// so a large, unrelated sibling field costs a linear scan of its
/// own bytes, never an allocation proportional to its size.
///
/// Returns `Ok(false)` (not an error) if the top-level value is a
/// well-formed JSON object but the requested path isn't found in it,
/// which callers that have another shape to fall back to (GeoJSON's
/// own bare-Feature/bare-Geometry top-level shapes, which have no
/// `"features"` key at all) use to decide whether to retry as a
/// whole document; a caller with no fallback (HAR) treats `false` as
/// its own format-specific error instead.
///
/// Once the target array is found and fully streamed, this returns
/// immediately without validating whatever the rest of the document
/// contains - a narrower guarantee than `stream_top_level`'s own
/// "the whole document must be well-formed" contract, accepted here
/// since nothing past the one field this project's own readers
/// actually need would ever surface as a meaningful error anyway.
// Only reachable from geojson_support/har_support, each behind its
// own optional feature - genuinely unused in the bare default build.
#[allow(dead_code)]
pub(crate) fn stream_nested_array<R: std::io::Read>(
    reader: R,
    path: &[&str],
    mut on_value: impl FnMut(Value) -> std::result::Result<(), ParseError>,
) -> std::result::Result<bool, ParseError> {
    fn descend<R: std::io::Read>(
        win: &mut ByteWindow<R>,
        span: &mut Vec<u8>,
        path: &[&str],
        on_value: &mut impl FnMut(Value) -> std::result::Result<(), ParseError>,
    ) -> std::result::Result<bool, ParseError> {
        win.skip_ws()?;
        if win.bump()? != Some(b'{') {
            return Err(win.err(format!(
                "expected a JSON object while looking for \"{}\"",
                path[0]
            )));
        }
        win.skip_ws()?;
        if win.peek()? == Some(b'}') {
            win.pos += 1;
            return Ok(false); // empty object - path not found
        }
        loop {
            win.skip_ws()?;
            let key = win.scan_string()?;
            win.skip_ws()?;
            if win.bump()? != Some(b':') {
                return Err(win.err("expected ':' after an object key"));
            }
            win.skip_ws()?;
            let mut matched = false;
            if key == path[0] {
                if path.len() == 1 {
                    if win.bump()? != Some(b'[') {
                        return Err(win.err(format!("expected \"{key}\" to be an array")));
                    }
                    win.skip_ws()?;
                    if win.peek()? == Some(b']') {
                        win.pos += 1;
                    } else {
                        loop {
                            win.scan_value(span)?;
                            let s = std::str::from_utf8(span).map_err(|e| ParseError {
                                message: format!("invalid UTF-8 in JSON: {e}"),
                                line: 0,
                                column: 0,
                            })?;
                            on_value(from_str(s)?)?;
                            win.skip_ws()?;
                            match win.bump()? {
                                Some(b',') => win.skip_ws()?,
                                Some(b']') => break,
                                _ => return Err(win.err("expected ',' or ']' in a JSON array")),
                            }
                        }
                    }
                    return Ok(true);
                }
                matched = descend(win, span, &path[1..], on_value)?;
            } else {
                win.scan_value(span)?; // not the field we're looking for - skip it
            }
            if matched {
                return Ok(true);
            }
            win.skip_ws()?;
            match win.bump()? {
                Some(b',') => continue,
                Some(b'}') => return Ok(false),
                _ => return Err(win.err("expected ',' or '}' in a JSON object")),
            }
        }
    }

    let mut win = ByteWindow::new(reader);
    let mut span: Vec<u8> = Vec::new();
    descend(&mut win, &mut span, path, &mut on_value)
}

/// Streams a top-level object's `target_key` value, which must
/// itself be an object whose own values are arrays - the exact
/// shape `sniff-rs diff`'s own dictionary documents have
/// (`{"tables": {name: [...], ...}}`). Every sibling key at the top
/// level (`"file"`/`"format"`/`"directory"`, or anything else) is
/// skipped via the same byte-span scan `scan_value` already uses to
/// walk past an unrelated field in `stream_nested_array` above, so
/// it's never parsed into a `Value` at all; once `target_key` is
/// found, each of *its own* keys' array values is parsed one at a
/// time via `from_str` and handed to `on_entry`, then dropped before
/// the next one is read - so peak memory during this walk is one
/// entry's own array span and parsed tree, never the whole
/// `target_key` object's tree at once. A real, measured concern this
/// exists to fix, not a hypothetical one - see `load_dictionary_
/// tables`'s own doc comment for the before/after numbers on a
/// large, multi-table dictionary.
///
/// Returns `Ok(false)` (not an error) if the top-level value is a
/// well-formed JSON object but has no `target_key` at all - the same
/// "no fallback needed here, but don't conflate with a real parse
/// error" contract `stream_nested_array` already has. Once
/// `target_key` is found and fully streamed, this returns
/// immediately without validating whatever the rest of the document
/// contains - the identical narrower guarantee `stream_nested_array`
/// already accepts, for the same reason.
pub(crate) fn stream_object_of_arrays<R: std::io::Read>(
    reader: R,
    target_key: &str,
    mut on_entry: impl FnMut(String, Value) -> std::result::Result<(), ParseError>,
) -> std::result::Result<bool, ParseError> {
    let mut win = ByteWindow::new(reader);
    let mut span: Vec<u8> = Vec::new();

    win.skip_ws()?;
    if win.bump()? != Some(b'{') {
        return Err(win.err("expected a top-level JSON object"));
    }
    win.skip_ws()?;
    if win.peek()? == Some(b'}') {
        win.pos += 1;
        return Ok(false); // empty object - target_key not found
    }
    loop {
        win.skip_ws()?;
        let key = win.scan_string()?;
        win.skip_ws()?;
        if win.bump()? != Some(b':') {
            return Err(win.err("expected ':' after an object key"));
        }
        win.skip_ws()?;
        if key == target_key {
            if win.bump()? != Some(b'{') {
                return Err(win.err(format!("expected \"{target_key}\" to be an object")));
            }
            win.skip_ws()?;
            if win.peek()? == Some(b'}') {
                win.pos += 1; // empty object - zero entries, still found
            } else {
                loop {
                    win.skip_ws()?;
                    let entry_key = win.scan_string()?;
                    win.skip_ws()?;
                    if win.bump()? != Some(b':') {
                        return Err(win.err("expected ':' after an object key"));
                    }
                    win.skip_ws()?;
                    win.scan_value(&mut span)?;
                    let s = std::str::from_utf8(&span).map_err(|e| ParseError {
                        message: format!("invalid UTF-8 in JSON: {e}"),
                        line: 0,
                        column: 0,
                    })?;
                    on_entry(entry_key, from_str(s)?)?;
                    win.skip_ws()?;
                    match win.bump()? {
                        Some(b',') => continue,
                        Some(b'}') => break,
                        _ => return Err(win.err("expected ',' or '}' in a JSON object")),
                    }
                }
            }
            return Ok(true);
        }
        win.scan_value(&mut span)?; // not the field we're looking for - skip it
        win.skip_ws()?;
        match win.bump()? {
            Some(b',') => continue,
            Some(b'}') => return Ok(false),
            _ => return Err(win.err("expected ',' or '}' in a JSON object")),
        }
    }
}

/// Reads a JSON document straight off a byte stream, handing each
/// top-level value to `on_value` and freeing it before reading the
/// next - so peak memory is one bounded read buffer plus one value's
/// span and tree, never the whole source.
///
/// A top-level array `[ ... ]` calls `on_value` once per element; any
/// other single top-level value calls it once. Trailing
/// non-whitespace after the document is a hard error, the same rule
/// `from_str` enforces. Each value's bytes are handed to `from_str`
/// for the real parse, so a malformed value still errors.
pub(crate) fn stream_top_level<R: std::io::Read>(
    reader: R,
    mut on_value: impl FnMut(Value) -> std::result::Result<(), ParseError>,
) -> std::result::Result<(), ParseError> {
    let mut win = ByteWindow::new(reader);
    let mut span: Vec<u8> = Vec::new();
    win.skip_ws()?;

    let parse_span = |span: &[u8]| -> std::result::Result<Value, ParseError> {
        let s = std::str::from_utf8(span).map_err(|e| ParseError {
            message: format!("invalid UTF-8 in JSON: {e}"),
            line: 0,
            column: 0,
        })?;
        from_str(s)
    };

    if win.peek()? == Some(b'[') {
        win.pos += 1; // consume '['
        win.skip_ws()?;
        if win.peek()? == Some(b']') {
            win.pos += 1;
        } else {
            loop {
                win.scan_value(&mut span)?;
                on_value(parse_span(&span)?)?;
                win.skip_ws()?;
                match win.bump()? {
                    Some(b',') => {
                        win.skip_ws()?;
                    }
                    Some(b']') => break,
                    _ => return Err(win.err("expected ',' or ']' in JSON array")),
                }
            }
        }
    } else {
        win.scan_value(&mut span)?;
        on_value(parse_span(&span)?)?;
    }

    win.skip_ws()?;
    if win.peek()?.is_some() {
        return Err(win.err("trailing characters after a complete JSON value"));
    }
    Ok(())
}

/// What `stream_object_members` does with one member of the top-level
/// object.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MemberMode {
    /// Walk past the value without parsing it.
    Skip,
    /// Parse the value whole and hand it over.
    Whole,
    /// The value must be an array: parse and hand over one element at a
    /// time, freeing each before the next is read.
    Elements,
}

/// Reads a top-level JSON object straight off a byte stream, member by
/// member. `mode` picks what to do with each key; `on_value` receives
/// the key and the parsed value (or element). Peak memory is one
/// bounded read window plus one value's span and tree, however large
/// the members that are skipped or streamed are. The whole document
/// must be well-formed JSON, with nothing but whitespace after it -
/// the rule `from_str` enforces - but a skipped member is walked, not
/// parsed, so a malformed number inside one is not caught.
pub(crate) fn stream_object_members<R: std::io::Read>(
    reader: R,
    mut mode: impl FnMut(&str) -> MemberMode,
    mut on_value: impl FnMut(&str, Value) -> std::result::Result<(), ParseError>,
) -> std::result::Result<(), ParseError> {
    let mut win = ByteWindow::new(reader);
    let mut span: Vec<u8> = Vec::new();
    let parse_span = |span: &[u8]| -> std::result::Result<Value, ParseError> {
        let s = std::str::from_utf8(span).map_err(|e| ParseError {
            message: format!("invalid UTF-8 in JSON: {e}"),
            line: 0,
            column: 0,
        })?;
        from_str(s)
    };

    win.skip_ws()?;
    if win.bump()? != Some(b'{') {
        return Err(win.err("expected a top-level JSON object"));
    }
    win.skip_ws()?;
    if win.peek()? == Some(b'}') {
        win.pos += 1;
    } else {
        loop {
            win.skip_ws()?;
            let key = win.scan_string()?;
            win.skip_ws()?;
            if win.bump()? != Some(b':') {
                return Err(win.err("expected ':' after an object key"));
            }
            win.skip_ws()?;
            match mode(&key) {
                MemberMode::Skip => win.scan_value(&mut span)?,
                MemberMode::Whole => {
                    win.scan_value(&mut span)?;
                    on_value(&key, parse_span(&span)?)?;
                }
                MemberMode::Elements => {
                    if win.bump()? != Some(b'[') {
                        return Err(win.err(format!("expected \"{key}\" to be an array")));
                    }
                    win.skip_ws()?;
                    if win.peek()? == Some(b']') {
                        win.pos += 1;
                    } else {
                        loop {
                            win.scan_value(&mut span)?;
                            on_value(&key, parse_span(&span)?)?;
                            win.skip_ws()?;
                            match win.bump()? {
                                Some(b',') => win.skip_ws()?,
                                Some(b']') => break,
                                _ => {
                                    return Err(win.err("expected ',' or ']' in a JSON array"));
                                }
                            }
                        }
                    }
                }
            }
            win.skip_ws()?;
            match win.bump()? {
                Some(b',') => continue,
                Some(b'}') => break,
                _ => return Err(win.err("expected ',' or '}' in a JSON object")),
            }
        }
    }
    win.skip_ws()?;
    if win.peek()?.is_some() {
        return Err(win.err("trailing characters after a complete JSON value"));
    }
    Ok(())
}

// Only called from feature-gated readers (Avro's schema bytes, and
// several oracle tests) - unused in a plain default build.
#[allow(dead_code)]
pub(crate) fn from_slice(bytes: &[u8]) -> std::result::Result<Value, ParseError> {
    let s = std::str::from_utf8(bytes).map_err(|e| ParseError {
        message: format!("invalid UTF-8: {e}"),
        line: 0,
        column: 0,
    })?;
    from_str(s)
}

#[cfg(test)]
mod parser_tests {
    use super::*;

    #[test]
    fn stream_object_members_skips_wholes_and_streams_elements() {
        let doc = br#" {"skip": {"a": [1, "]", {"b": "}"}]}, "one": {"x": 1},
                "many": [10, {"y": 2}, "z"], "empty": [], "tail": true} "#;
        let mut seen: Vec<(String, Value)> = Vec::new();
        stream_object_members(
            &doc[..],
            |k| match k {
                "one" => MemberMode::Whole,
                "many" | "empty" => MemberMode::Elements,
                _ => MemberMode::Skip,
            },
            |k, v| {
                seen.push((k.to_string(), v));
                Ok(())
            },
        )
        .unwrap();
        let keys: Vec<&str> = seen.iter().map(|(k, _)| k.as_str()).collect();
        assert_eq!(keys, ["one", "many", "many", "many"]);
        assert_eq!(seen[0].1.get("x").and_then(Value::as_u64), Some(1));
        assert_eq!(seen[1].1.as_u64(), Some(10));
    }

    #[test]
    fn stream_object_members_rejects_bad_shapes() {
        let run = |doc: &str, mode: MemberMode| {
            stream_object_members(doc.as_bytes(), |_| mode, |_, _| Ok(()))
        };
        assert!(run("{}", MemberMode::Skip).is_ok());
        assert!(run("[1]", MemberMode::Skip).is_err());
        assert!(run("{\"a\": 1} x", MemberMode::Skip).is_err());
        assert!(run("{\"a\": 1", MemberMode::Skip).is_err());
        assert!(run("{\"a\": 1}", MemberMode::Elements).is_err());
        assert!(run("{\"a\": [1 2]}", MemberMode::Elements).is_err());
        // A callback error stops the walk and comes back as it was raised.
        let err = stream_object_members(
            &b"{\"a\": [1, 2]}"[..],
            |_| MemberMode::Elements,
            |_, _| Err(ParseError::custom("stop here")),
        )
        .unwrap_err();
        assert!(err.to_string().contains("stop here"));
    }

    fn stream_collect(bytes: &[u8]) -> std::result::Result<Vec<Value>, ParseError> {
        let mut out = Vec::new();
        stream_top_level(bytes, |v| {
            out.push(v);
            Ok(())
        })?;
        Ok(out)
    }

    #[test]
    fn stream_top_level_yields_array_elements_and_handles_tricky_strings() {
        // Structural characters inside strings must not affect the
        // element-boundary scan (depth/string tracking, `\"` escapes).
        let got =
            stream_collect(r#"[ 1, {"k": "a]b,c{d"}, "x\"y", [true, null], "café" ]"#.as_bytes())
                .unwrap();
        assert_eq!(got.len(), 5);
        assert_eq!(got[0], Value::from(1i64));
        assert_eq!(got[2], Value::String("x\"y".to_string()));
        assert_eq!(got[4], Value::String("café".to_string()));
    }

    /// `scan_value`'s own bulk-copy rewrite drops the old per-
    /// iteration `escaped` flag entirely, relying instead on "a `\`
    /// always consumes exactly one more byte as an opaque pair,
    /// whatever that byte is" - this is the one case that actually
    /// proves that's sound rather than an approximation: an escaped
    /// backslash (`\\`) immediately followed by a *real* closing
    /// quote. Traced by hand: byte 0 `\` arms an escape; byte 1 `\`
    /// is consumed as that escape's own opaque pair (its own value
    /// never inspected); byte 2 `"` is then read fresh, with no
    /// escape armed, and correctly ends the string. A reader that
    /// mishandled this would either see the string end one byte too
    /// early (at the escaped backslash) or swallow the real closing
    /// quote as still more escaped content.
    #[test]
    fn stream_top_level_handles_an_escaped_backslash_immediately_followed_by_a_real_closing_quote()
    {
        let got = stream_collect(br#"["a\\", "b"]"#).unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0], Value::String("a\\".to_string()));
        assert_eq!(got[1], Value::String("b".to_string()));
    }

    /// The same escaped-backslash-then-quote case, but repeated at
    /// every padding length from 0 to 40 bytes before it - `simd_
    /// support::find_any`'s own 32-byte lane width means this is the
    /// one dimension a purely-scalar test can't exercise: the escape
    /// pair needs to be checked landing at every possible position
    /// relative to a real SIMD lane boundary, not just "somewhere in
    /// a short string" the way the test above already covers on its
    /// own. Found and fixed via exactly this kind of boundary-swept
    /// fuzz before this feature ever shipped, not after.
    #[test]
    fn stream_top_level_handles_escaped_backslash_then_quote_at_every_lane_boundary_offset() {
        for pad_len in 0..40 {
            let pad = "x".repeat(pad_len);
            let doc = format!(r#"["{pad}\\", "after"]"#);
            let got =
                stream_collect(doc.as_bytes()).unwrap_or_else(|e| panic!("pad_len={pad_len}: {e}"));
            assert_eq!(got.len(), 2, "pad_len={pad_len}");
            assert_eq!(
                got[0],
                Value::String(format!("{pad}\\")),
                "pad_len={pad_len}"
            );
            assert_eq!(
                got[1],
                Value::String("after".to_string()),
                "pad_len={pad_len}"
            );
        }
    }

    /// A run of ordinary string content, or ordinary non-string
    /// content at depth > 0, spanning exactly one/several full SIMD
    /// lanes with the real terminating byte landing at every offset
    /// within the following lane - the same "boundary-position-
    /// independence" proof `csv_feed_chunk`'s own streaming rewrite
    /// already required of itself, applied here to `scan_value`.
    #[test]
    fn stream_top_level_finds_string_and_structural_terminators_at_every_boundary_offset() {
        for len in 0..70 {
            let filler = "y".repeat(len);
            // A string whose own closing quote lands at every offset.
            let doc = format!(r#"["{filler}"]"#);
            let got =
                stream_collect(doc.as_bytes()).unwrap_or_else(|e| panic!("string len={len}: {e}"));
            assert_eq!(got, vec![Value::String(filler.clone())], "string len={len}");

            // A nested array whose own closing bracket lands at every
            // offset, with a run of repeated comma-separated numbers
            // in between (depth > 0, not in a string - the second
            // bulk-copy mode, which treats a comma as ordinary
            // content since it's only a real terminator at depth 0).
            let doc2 = format!("[[{}1]]", "5,".repeat(len));
            let got2 =
                stream_collect(doc2.as_bytes()).unwrap_or_else(|e| panic!("array len={len}: {e}"));
            let mut expected: Vec<Value> = vec![Value::from(5i64); len];
            expected.push(Value::from(1i64));
            assert_eq!(got2, vec![Value::Array(expected)], "array len={len}");
        }
    }

    #[test]
    fn stream_top_level_reads_a_pretty_printed_single_object_across_newlines() {
        let got = stream_collect(b"\n  {\n    \"a\": 1,\n    \"b\": [2, 3]\n  }\n").unwrap();
        assert_eq!(got.len(), 1);
        assert_eq!(got[0], json!({"a": 1, "b": [2, 3]}));
    }

    #[test]
    fn stream_top_level_empty_array_yields_nothing() {
        assert_eq!(stream_collect(b"  [ ]  ").unwrap().len(), 0);
    }

    #[test]
    fn stream_top_level_rejects_trailing_content_and_malformed_elements() {
        // Trailing junk after a complete document.
        assert!(stream_collect(b"[1, 2] 3").is_err());
        assert!(stream_collect(b"{\"a\":1} extra").is_err());
        // A structurally-scanned element that isn't valid JSON still
        // errors when handed to the real parser.
        assert!(stream_collect(b"[1, 2 3]").is_err());
        assert!(stream_collect(b"[01]").is_err()); // leading zero
        // Unbalanced / unterminated.
        assert!(stream_collect(b"[1, 2").is_err());
        assert!(stream_collect(b"{\"a\": [1, 2}").is_err());
    }

    fn stream_object_of_arrays_collect(
        bytes: &[u8],
        key: &str,
    ) -> std::result::Result<Option<Vec<(String, Value)>>, ParseError> {
        let mut out = Vec::new();
        let found = stream_object_of_arrays(bytes, key, |name, v| {
            out.push((name, v));
            Ok(())
        })?;
        Ok(if found { Some(out) } else { None })
    }

    #[test]
    fn stream_object_of_arrays_yields_every_entry_in_order() {
        let got = stream_object_of_arrays_collect(
            br#"{"file": "x.json", "tables": {"b": [1, 2], "a": [3]}, "format": "csv"}"#,
            "tables",
        )
        .unwrap()
        .unwrap();
        assert_eq!(got.len(), 2);
        assert_eq!(got[0].0, "b");
        assert_eq!(
            got[0].1,
            Value::Array(vec![Value::from(1i64), Value::from(2i64)])
        );
        assert_eq!(got[1].0, "a");
        assert_eq!(got[1].1, Value::Array(vec![Value::from(3i64)]));
    }

    #[test]
    fn stream_object_of_arrays_skips_sibling_keys_with_tricky_structural_content() {
        // A sibling field's own value contains brackets/braces/commas
        // and an escaped quote *inside a string* - none of that may be
        // mistaken for real structure while skipping past it to reach
        // the real target key.
        let got = stream_object_of_arrays_collect(
            br#"{"noise": ["a]b,c{d", {"x\"y": [1,2,3]}], "tables": {"t": [42]}}"#,
            "tables",
        )
        .unwrap()
        .unwrap();
        assert_eq!(
            got,
            vec![("t".to_string(), Value::Array(vec![Value::from(42i64)]))]
        );
    }

    #[test]
    fn stream_object_of_arrays_returns_false_when_the_key_is_missing() {
        assert_eq!(
            stream_object_of_arrays_collect(br#"{"file": "x.json"}"#, "tables").unwrap(),
            None
        );
        // A genuinely empty top-level object has no key to find either.
        assert_eq!(
            stream_object_of_arrays_collect(b"{}", "tables").unwrap(),
            None
        );
    }

    #[test]
    fn stream_object_of_arrays_handles_a_genuinely_empty_target_object() {
        let got = stream_object_of_arrays_collect(br#"{"tables": {}}"#, "tables")
            .unwrap()
            .unwrap();
        assert!(got.is_empty());
    }

    #[test]
    fn stream_object_of_arrays_rejects_a_non_object_top_level_value() {
        assert!(stream_object_of_arrays_collect(b"[1, 2, 3]", "tables").is_err());
        assert!(stream_object_of_arrays_collect(b"42", "tables").is_err());
    }

    #[test]
    fn stream_object_of_arrays_propagates_a_callback_error() {
        let err = stream_object_of_arrays(
            br#"{"tables": {"t": [1]}}"#.as_slice(),
            "tables",
            |_name, _v| Err(ParseError::custom("boom")),
        )
        .unwrap_err();
        assert!(err.to_string().contains("boom"));
    }

    #[test]
    fn parses_every_literal_and_container_shape() {
        assert_eq!(from_str("null").unwrap(), Value::Null);
        assert_eq!(from_str("true").unwrap(), Value::Bool(true));
        assert_eq!(from_str("false").unwrap(), Value::Bool(false));
        assert_eq!(
            from_str(r#""hi""#).unwrap(),
            Value::String("hi".to_string())
        );
        assert_eq!(from_str("[]").unwrap(), Value::Array(vec![]));
        assert_eq!(from_str("{}").unwrap(), Value::Object(Map::new()));
        assert_eq!(
            from_str("[1, 2, 3]").unwrap(),
            Value::Array(vec![
                Value::from(1i64),
                Value::from(2i64),
                Value::from(3i64)
            ])
        );
    }

    #[test]
    fn whitespace_is_exactly_the_four_json_characters() {
        assert!(from_str(" \t\n\r{ \t\n\r} \t\n\r").is_ok());
        // Vertical tab is not valid JSON whitespace - must fail.
        assert!(from_str("{\u{0B}}").is_err());
    }

    #[test]
    fn leading_zero_is_rejected_but_zero_alone_is_fine() {
        assert!(from_str("01").is_err());
        assert!(from_str("00").is_err());
        assert!(from_str("0").is_ok());
        assert!(from_str("0.5").is_ok());
        assert!(from_str("0e1").is_ok());
    }

    #[test]
    fn bare_dot_five_and_trailing_dot_are_both_rejected() {
        assert!(from_str(".5").is_err());
        assert!(from_str("5.").is_err());
    }

    #[test]
    fn negative_zero_parses_as_a_float() {
        let v = from_str("-0").unwrap();
        match v {
            Value::Number(n) => assert!(!n.is_i64() && !n.is_u64()),
            other => panic!("expected a Number, got {other:?}"),
        }
    }

    #[test]
    fn u64_range_integer_beyond_i64_max_parses_as_posint() {
        let v = from_str("18446744073709551615").unwrap();
        match v {
            Value::Number(n) => {
                assert!(n.is_u64());
                assert!(!n.is_i64());
                assert_eq!(n.to_string(), "18446744073709551615");
            }
            other => panic!("expected a Number, got {other:?}"),
        }
    }

    #[test]
    fn absurdly_long_digit_run_overflowing_even_f64_is_a_clean_error() {
        let huge = "1".to_string() + &"0".repeat(400);
        assert!(from_str(&huge).is_err());
    }

    #[test]
    fn lone_surrogates_are_hard_errors_but_a_real_pair_decodes() {
        assert!(from_str(r#""\ud800""#).is_err());
        assert!(from_str(r#""\udc00""#).is_err());
        // A real surrogate pair (U+1F600, 😀).
        assert_eq!(
            from_str(r#""\ud83d\ude00""#).unwrap(),
            Value::String("\u{1F600}".to_string())
        );
    }

    #[test]
    fn a_129_level_deep_nested_array_is_a_clean_error_not_a_stack_overflow() {
        let deep = "[".repeat(129) + &"]".repeat(129);
        assert!(from_str(&deep).is_err());
        let shallow = "[".repeat(127) + &"]".repeat(127);
        assert!(from_str(&shallow).is_ok());
    }

    #[test]
    fn duplicate_object_keys_overwrite_not_append() {
        let v = from_str(r#"{"a":1,"a":2}"#).unwrap();
        match &v {
            Value::Object(m) => {
                assert_eq!(m.len(), 1);
                assert_eq!(m.get("a"), Some(&Value::from(2i64)));
            }
            other => panic!("expected an Object, got {other:?}"),
        }
    }

    #[test]
    fn duplicate_keys_still_dedup_in_a_wide_object_past_the_hash_fast_path() {
        // Wide enough that the hash-set fast path is doing the work,
        // with a duplicate key both early and late in the object -
        // last value must still win, and no phantom extra entry.
        let mut s = String::from("{");
        for i in 0..500 {
            s.push_str(&format!(r#""k{i}":{i},"#));
        }
        s.push_str(r#""k7":9001,"k499":9002}"#);
        let v = from_str(&s).unwrap();
        let Value::Object(m) = &v else {
            panic!("expected an Object");
        };
        assert_eq!(m.len(), 500);
        assert_eq!(m.get("k7"), Some(&Value::from(9001i64)));
        assert_eq!(m.get("k499"), Some(&Value::from(9002i64)));
        assert_eq!(m.get("k123"), Some(&Value::from(123i64)));
    }

    #[test]
    fn trailing_content_after_a_complete_value_is_a_hard_error() {
        assert!(from_str("1 2").is_err());
        assert!(from_str("{} garbage").is_err());
        assert!(from_str("1   ").is_ok()); // trailing whitespace is fine
    }

    #[test]
    fn no_bom_handling_of_any_kind() {
        // A leading UTF-8 BOM is just invalid input - neither
        // stripped nor accepted, matching `serde_json`'s own
        // behavior exactly.
        assert!(from_str("\u{FEFF}{}").is_err());
    }

    #[test]
    fn floats_round_trip_through_from_f64_display_and_reparse() {
        for f in [
            0.1,
            1.0 / 3.0,
            f64::MIN_POSITIVE,
            5e-324,
            f64::MAX,
            -0.0,
            40.0,
        ] {
            let n = Number::from_f64(f).unwrap();
            let text = n.to_string();
            let reparsed = from_str(&text).unwrap();
            assert_eq!(
                reparsed.as_f64(),
                Some(f),
                "round-trip failed for {f} via {text:?}"
            );
        }
    }

    #[test]
    fn malformed_input_never_panics() {
        // A small adversarial corpus covering the two genuinely
        // untrusted-input call sites (`is_embedded_json`, `is_jwt`) -
        // panic-freedom matters more here than exact error text.
        let corpus: &[&str] = &[
            "",
            "{",
            "[",
            "\"",
            "\\",
            "{\"a\"",
            "{\"a\":",
            "-",
            "-.",
            "1.",
            ".1",
            "01",
            "1e",
            "1e+",
            "{,}",
            "[,]",
            "{\"a\":1,}",
            "[1,]",
            "nul",
            "tru",
            "fals",
            "\"\\u\"",
            "\"\\uZZZZ\"",
            "\"\\",
            "\u{0}",
            "\u{1}",
        ];
        for s in corpus {
            let _ = from_str(s); // must not panic, result value not asserted
        }
        // Non-UTF-8 bytes, via from_slice.
        let _ = from_slice(&[0xff, 0xfe, 0x00, 0x01]);
        // A long run of open brackets with no closes at all.
        let _ = from_str(&"[".repeat(10_000));
    }
}

/// Cross-verification oracle for this hand-rolled JSON parser against
/// the real `serde_json` crate - the same "verify against a real,
/// independent implementation before trusting it" discipline every
/// other hand-roll in this project already follows. `serde_json` is
/// still a normal (non-dev) dependency at this point in the
/// migration, so this comparator can run from the moment the parser
/// exists rather than being deferred to after the final cutover.
/// "Matches exactly" means *structurally* - object key order is a
/// deliberate, disclosed divergence (this project's own `Map` is
/// insertion-ordered; `serde_json::Map` is `BTreeMap`-backed and
/// always alphabetical), not a bug to chase - so object comparison is
/// order-independent by design, exactly like `Map`'s own `PartialEq`.
#[cfg(test)]
mod oracle_tests {
    use super::*;

    fn structurally_equal(ours: &Value, theirs: &serde_json::Value) -> bool {
        match (ours, theirs) {
            (Value::Null, serde_json::Value::Null) => true,
            (Value::Bool(a), serde_json::Value::Bool(b)) => a == b,
            (Value::String(a), serde_json::Value::String(b)) => a == b,
            (Value::Number(a), serde_json::Value::Number(b)) => {
                // Compare via the widest lossless representation
                // available on both sides, matching real serde_json
                // Number's own same-variant-only PartialEq spirit -
                // both readers must agree on integer-vs-float
                // classification, not just the final f64 value.
                if let (Some(x), Some(y)) = (a.as_u64(), b.as_u64()) {
                    return x == y;
                }
                if let (Some(x), Some(y)) = (a.as_i64(), b.as_i64()) {
                    return x == y;
                }
                a.as_f64() == b.as_f64()
            }
            (Value::Array(a), serde_json::Value::Array(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .zip(b.iter())
                        .all(|(x, y)| structurally_equal(x, y))
            }
            (Value::Object(a), serde_json::Value::Object(b)) => {
                a.len() == b.len()
                    && a.iter()
                        .all(|(k, v)| b.get(k).is_some_and(|bv| structurally_equal(v, bv)))
            }
            _ => false,
        }
    }

    fn assert_parses_like_real_serde_json(text: &str) {
        let ours = from_str(text);
        let theirs: std::result::Result<serde_json::Value, _> = serde_json::from_str(text);
        match (ours, theirs) {
            (Ok(a), Ok(b)) => assert!(
                structurally_equal(&a, &b),
                "structural mismatch on {text:?}: ours={a:?}"
            ),
            (Err(_), Err(_)) => {} // both correctly reject - exact error text needn't match
            (a, b) => panic!(
                "disagreement on {text:?}: ours={:?} theirs={:?}",
                a.is_ok(),
                b.is_ok()
            ),
        }
    }

    #[test]
    fn matches_real_serde_json_on_a_representative_corpus() {
        let corpus = [
            "null",
            "true",
            "false",
            "0",
            "-0",
            "42",
            "-42",
            "3.14",
            "-3.14",
            "1e10",
            "1E10",
            "1e+10",
            "1e-10",
            "0.001",
            r#""hello""#,
            r#""with \"escapes\" \\ \/ \n \t""#,
            r#""é""#,
            r#""😀""#,
            "[]",
            "{}",
            "[1,2,3]",
            r#"{"a":1,"b":2}"#,
            r#"{"nested":{"a":[1,2,{"b":true}]}}"#,
            "18446744073709551615",
            "-9223372036854775808",
            "9223372036854775807",
            "  42  ",
            "01",
            ".5",
            "5.",
            "{",
            "[",
            r#"{"a":}"#,
            "nul",
            "",
        ];
        for text in corpus {
            assert_parses_like_real_serde_json(text);
        }
    }

    #[test]
    fn matches_real_serde_json_on_every_committed_json_fixture() {
        let fixtures_dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let Ok(entries) = std::fs::read_dir(&fixtures_dir) else {
            return; // no fixtures directory in this checkout - nothing to compare
        };
        let mut checked = 0;
        for entry in entries.flatten() {
            let path = entry.path();
            let ext = path.extension().and_then(|e| e.to_str());
            if !matches!(ext, Some("json") | Some("jsonl") | Some("ndjson")) {
                continue;
            }
            let Ok(content) = std::fs::read_to_string(&path) else {
                continue;
            };
            // Try the whole file as one document first (matching
            // this project's own `read_json_values` convention);
            // fall back to line-by-line for a genuine JSON-Lines
            // file.
            if from_str(&content).is_ok()
                && serde_json::from_str::<serde_json::Value>(&content).is_ok()
            {
                assert_parses_like_real_serde_json(&content);
                checked += 1;
                continue;
            }
            for line in content.lines() {
                let line = line.trim();
                if line.is_empty() {
                    continue;
                }
                if serde_json::from_str::<serde_json::Value>(line).is_ok() {
                    assert_parses_like_real_serde_json(line);
                    checked += 1;
                }
            }
        }
        assert!(
            checked > 0,
            "expected at least one committed .json/.jsonl fixture to check against"
        );
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn value_index_returns_null_sentinel_for_anything_missing() {
        let v = Value::Object(Map::new());
        assert_eq!(v["missing"], Value::Null);
        let a = Value::Array(vec![]);
        assert_eq!(a[0], Value::Null);
        assert_eq!(Value::Null["anything"], Value::Null);
        assert_eq!(Value::Bool(true)[0], Value::Null);
    }

    #[test]
    fn map_insert_overwrites_in_place_and_preserves_order() {
        let mut m = Map::new();
        m.insert("a".to_string(), Value::from(1i64));
        m.insert("b".to_string(), Value::from(2i64));
        m.insert("a".to_string(), Value::from(99i64));
        let keys: Vec<&String> = m.keys().collect();
        assert_eq!(keys, vec!["a", "b"]);
        assert_eq!(m.get("a"), Some(&Value::from(99i64)));
    }

    #[test]
    fn map_push_unique_appends_without_scanning_for_an_existing_key() {
        let mut m = Map::new();
        m.push_unique("a".to_string(), Value::from(1i64));
        m.push_unique("b".to_string(), Value::from(2i64));
        let keys: Vec<&String> = m.keys().collect();
        assert_eq!(keys, vec!["a", "b"]);
        assert_eq!(m.get("a"), Some(&Value::from(1i64)));
        assert_eq!(m.get("b"), Some(&Value::from(2i64)));
    }

    #[test]
    fn map_partial_eq_is_order_independent() {
        let mut a = Map::new();
        a.insert("x".to_string(), Value::from(1i64));
        a.insert("y".to_string(), Value::from(2i64));
        let mut b = Map::new();
        b.insert("y".to_string(), Value::from(2i64));
        b.insert("x".to_string(), Value::from(1i64));
        assert_eq!(Value::Object(a), Value::Object(b));
    }

    #[test]
    fn number_double_classification_matches_upstream_quirk() {
        let n = Number::from(40i64);
        assert!(n.is_i64());
        assert!(n.is_u64());
        let n = Number::from(-1i64);
        assert!(n.is_i64());
        assert!(!n.is_u64());
        let n = Number(N::PosInt(u64::MAX));
        assert!(!n.is_i64());
        assert!(n.is_u64());
    }

    #[test]
    fn number_from_f64_rejects_non_finite() {
        assert!(Number::from_f64(f64::NAN).is_none());
        assert!(Number::from_f64(f64::INFINITY).is_none());
        assert!(Number::from_f64(f64::NEG_INFINITY).is_none());
        assert!(Number::from_f64(0.0).is_some());
    }

    #[test]
    fn number_partial_eq_is_variant_sensitive() {
        // A real upstream quirk, preserved deliberately: same
        // numeric value, different variant, not equal to each other
        // as `Number`s (though both equal `40.0` via `Value`'s own
        // numeric `PartialEq`, tested separately).
        let a = Number::from(40i64);
        let b = Number::from_f64(40.0).unwrap();
        assert_ne!(a, b);
        assert_eq!(Value::Number(a), 40.0);
        assert_eq!(Value::Number(b), 40.0);
    }

    #[test]
    fn u64_max_round_trips_exactly_through_display() {
        let n = Number::from(u64::MAX);
        assert_eq!(n.to_string(), "18446744073709551615");
    }

    #[test]
    fn value_partial_eq_against_literals() {
        let v = Value::from("i64".to_string());
        assert_eq!(v, "i64");
        assert_eq!(v, "i64".to_string());
        let f = Value::from(40.0);
        assert_eq!(f, 40.0);
        // A `Number::Float`, even a whole-number one, never
        // satisfies `as_i64()` - matching real serde_json's own
        // stricter semantics (verified directly against its source):
        // `as_i64()` only ever returns `Some` for a `PosInt`/`NegInt`
        // variant, never by truncating/converting a `Float`.
        assert_ne!(f, 40i64);
        let i = Value::from(40i64);
        assert_eq!(i, 40i64);
        assert_eq!(i, 40.0); // the reverse direction *does* widen via as_f64()
        let b = Value::from(true);
        assert_eq!(b, true);
    }

    #[test]
    fn display_produces_valid_compact_json() {
        let mut m = Map::new();
        m.insert("name".to_string(), Value::from("zip_code".to_string()));
        m.insert("missing_pct".to_string(), Value::from(0.0));
        let v = Value::Object(m);
        assert_eq!(v.to_string(), r#"{"name":"zip_code","missing_pct":0.0}"#);
    }

    #[test]
    fn display_escapes_control_characters_and_quotes() {
        let v = Value::from("a\"b\\c\nd\te".to_string());
        assert_eq!(v.to_string(), r#""a\"b\\c\nd\te""#);
    }
}

// -----------------------------------------------------------------
// Serializer (pretty-printer)
// -----------------------------------------------------------------
//
// Matches `serde_json::to_string_pretty`'s own real formatting
// (verified directly against its `ser.rs`): 2-space indent, `,\n`
// between array/object elements, one space after `:`, an empty
// `[]`/`{}` collapsed to one line, no trailing newline on the whole
// output. No test in this project asserts on exact JSON-mode output
// bytes (every JSON-mode test round-trips through a real JSON parser
// before asserting anything structural), so this has real freedom to
// differ from `serde_json`'s own choices in ways that don't affect
// validity - but it doesn't take that freedom anywhere it isn't
// needed, since matching a well-understood, already-familiar output
// shape costs nothing extra here.

/// Appends `n` spaces to `out` without allocating - the old
/// `out.push_str(&" ".repeat(n))` built and threw away a fresh
/// `String` for every indent of every array element and object entry
/// at every nesting level, which on a wide/deeply-nested document
/// (this tool routinely produces thousands of flattened columns) is
/// hundreds of thousands of transient allocations for nothing. A
/// `&'static str` of spaces sliced to length covers every realistic
/// indent in one `push_str`; the `while` only loops for a document
/// nested past 32 levels.
fn push_indent(out: &mut String, n: usize) {
    const SPACES: &str = "                                                                ";
    let mut left = n;
    while left > 0 {
        let take = left.min(SPACES.len());
        out.push_str(&SPACES[..take]);
        left -= take;
    }
}

fn write_pretty(out: &mut String, v: &Value, indent: usize) {
    const STEP: usize = 2;
    match v {
        Value::Null => out.push_str("null"),
        Value::Bool(true) => out.push_str("true"),
        Value::Bool(false) => out.push_str("false"),
        Value::Number(n) => out.push_str(&n.to_string()),
        Value::String(s) => write_escaped_string(out, s),
        Value::Array(items) => {
            if items.is_empty() {
                out.push_str("[]");
                return;
            }
            out.push('[');
            for (i, item) in items.iter().enumerate() {
                out.push_str(if i == 0 { "\n" } else { ",\n" });
                push_indent(out, indent + STEP);
                write_pretty(out, item, indent + STEP);
            }
            out.push('\n');
            push_indent(out, indent);
            out.push(']');
        }
        Value::Object(map) => {
            if map.is_empty() {
                out.push_str("{}");
                return;
            }
            out.push('{');
            for (i, (k, v)) in map.iter().enumerate() {
                out.push_str(if i == 0 { "\n" } else { ",\n" });
                push_indent(out, indent + STEP);
                write_escaped_string(out, k);
                out.push_str(": ");
                write_pretty(out, v, indent + STEP);
            }
            out.push('\n');
            push_indent(out, indent);
            out.push('}');
        }
    }
}

/// Renders `v` as pretty-printed JSON text - the hand-rolled
/// replacement for `serde_json::to_string_pretty`. Never fails (a
/// `Value` tree, once built, always serializes successfully - there's
/// no `Serialize`-can-error case the way an arbitrary `T: Serialize`
/// could have had), unlike the old `serde_json`-based call sites,
/// which is why the two real call sites (`render_json`,
/// `render_json_schema`) can drop the `Result`/`.context(...)`
/// wrapping that used to surround this step.
pub(crate) fn to_pretty_string(v: &Value) -> String {
    let mut out = String::new();
    write_pretty(&mut out, v, 0);
    out
}

/// Appends `v` pretty-printed as if it sat `indent` spaces deep inside a
/// larger document. A caller that writes a big document one element at a
/// time uses this to get the exact text `to_pretty_string` would give
/// for the whole, without holding the whole tree.
pub(crate) fn write_pretty_at(out: &mut String, v: &Value, indent: usize) {
    write_pretty(out, v, indent);
}

// -----------------------------------------------------------------
// The `json!` macro
// -----------------------------------------------------------------
//
// A direct port of the real `serde_json::json!`/`json_internal!`
// tt-muncher (`macros.rs` in the vendored crate, read in full before
// adapting) - it's a self-contained `macro_rules!` with no external
// dependency beyond the `Value`/`Map` types it constructs, so every
// arm except the final catch-all carries over completely unchanged.
// The one substantive change: the catch-all "any other expression"
// arm goes through `Value::from($other)` instead of upstream's
// `to_value(&$other).unwrap()`, since this project deliberately
// doesn't reimplement `serde::Serialize` (see docs/history) - covered by
// the `From<T>` impls above for every concrete type this codebase's
// own ~65 `json!(...)` call sites actually interpolate.
//
// `pub(crate) use ...;` re-exports both macros so the crate root can
// `use json_support::json;` exactly parallel to the old
// `use serde_json::json;`, keeping every existing bare `json!(...)`
// call site working unchanged after the cutover.
macro_rules! json_internal {
        //////////////////////////////////////////////////////////////
        // TT muncher for the inside of an array [...].
        //////////////////////////////////////////////////////////////
        (@array [$($elems:expr,)*]) => {
            vec![$($elems,)*]
        };
        (@array [$($elems:expr),*]) => {
            vec![$($elems),*]
        };
        (@array [$($elems:expr,)*] null $($rest:tt)*) => {
            $crate::json_support::json_internal!(@array [$($elems,)* $crate::json_support::json_internal!(null)] $($rest)*)
        };
        (@array [$($elems:expr,)*] true $($rest:tt)*) => {
            $crate::json_support::json_internal!(@array [$($elems,)* $crate::json_support::json_internal!(true)] $($rest)*)
        };
        (@array [$($elems:expr,)*] false $($rest:tt)*) => {
            $crate::json_support::json_internal!(@array [$($elems,)* $crate::json_support::json_internal!(false)] $($rest)*)
        };
        (@array [$($elems:expr,)*] [$($array:tt)*] $($rest:tt)*) => {
            $crate::json_support::json_internal!(@array [$($elems,)* $crate::json_support::json_internal!([$($array)*])] $($rest)*)
        };
        (@array [$($elems:expr,)*] {$($map:tt)*} $($rest:tt)*) => {
            $crate::json_support::json_internal!(@array [$($elems,)* $crate::json_support::json_internal!({$($map)*})] $($rest)*)
        };
        (@array [$($elems:expr,)*] $next:expr, $($rest:tt)*) => {
            $crate::json_support::json_internal!(@array [$($elems,)* $crate::json_support::json_internal!($next),] $($rest)*)
        };
        (@array [$($elems:expr,)*] $last:expr) => {
            $crate::json_support::json_internal!(@array [$($elems,)* $crate::json_support::json_internal!($last)])
        };
        (@array [$($elems:expr),*] , $($rest:tt)*) => {
            $crate::json_support::json_internal!(@array [$($elems,)*] $($rest)*)
        };
        (@array [$($elems:expr),*] $unexpected:tt $($rest:tt)*) => {
            $crate::json_support::json_unexpected!($unexpected)
        };

        //////////////////////////////////////////////////////////////
        // TT muncher for the inside of an object {...}.
        //////////////////////////////////////////////////////////////
        (@object $object:ident () () ()) => {};
        (@object $object:ident [$($key:tt)+] ($value:expr) , $($rest:tt)*) => {
            let _ = $object.insert(($($key)+).into(), $value);
            $crate::json_support::json_internal!(@object $object () ($($rest)*) ($($rest)*));
        };
        (@object $object:ident [$($key:tt)+] ($value:expr) $unexpected:tt $($rest:tt)*) => {
            $crate::json_support::json_unexpected!($unexpected);
        };
        (@object $object:ident [$($key:tt)+] ($value:expr)) => {
            let _ = $object.insert(($($key)+).into(), $value);
        };
        (@object $object:ident ($($key:tt)+) (: null $($rest:tt)*) $copy:tt) => {
            $crate::json_support::json_internal!(@object $object [$($key)+] ($crate::json_support::json_internal!(null)) $($rest)*);
        };
        (@object $object:ident ($($key:tt)+) (: true $($rest:tt)*) $copy:tt) => {
            $crate::json_support::json_internal!(@object $object [$($key)+] ($crate::json_support::json_internal!(true)) $($rest)*);
        };
        (@object $object:ident ($($key:tt)+) (: false $($rest:tt)*) $copy:tt) => {
            $crate::json_support::json_internal!(@object $object [$($key)+] ($crate::json_support::json_internal!(false)) $($rest)*);
        };
        (@object $object:ident ($($key:tt)+) (: [$($array:tt)*] $($rest:tt)*) $copy:tt) => {
            $crate::json_support::json_internal!(@object $object [$($key)+] ($crate::json_support::json_internal!([$($array)*])) $($rest)*);
        };
        (@object $object:ident ($($key:tt)+) (: {$($map:tt)*} $($rest:tt)*) $copy:tt) => {
            $crate::json_support::json_internal!(@object $object [$($key)+] ($crate::json_support::json_internal!({$($map)*})) $($rest)*);
        };
        (@object $object:ident ($($key:tt)+) (: $value:expr , $($rest:tt)*) $copy:tt) => {
            $crate::json_support::json_internal!(@object $object [$($key)+] ($crate::json_support::json_internal!($value)) , $($rest)*);
        };
        (@object $object:ident ($($key:tt)+) (: $value:expr) $copy:tt) => {
            $crate::json_support::json_internal!(@object $object [$($key)+] ($crate::json_support::json_internal!($value)));
        };
        (@object $object:ident ($($key:tt)+) (:) $copy:tt) => {
            $crate::json_support::json_internal!();
        };
        (@object $object:ident ($($key:tt)+) () $copy:tt) => {
            $crate::json_support::json_internal!();
        };
        (@object $object:ident () (: $($rest:tt)*) ($colon:tt $($copy:tt)*)) => {
            $crate::json_support::json_unexpected!($colon);
        };
        (@object $object:ident ($($key:tt)*) (, $($rest:tt)*) ($comma:tt $($copy:tt)*)) => {
            $crate::json_support::json_unexpected!($comma);
        };
        (@object $object:ident () (($key:expr) : $($rest:tt)*) $copy:tt) => {
            $crate::json_support::json_internal!(@object $object ($key) (: $($rest)*) (: $($rest)*));
        };
        (@object $object:ident ($($key:tt)*) (: $($unexpected:tt)+) $copy:tt) => {
            $crate::json_support::json_expect_expr_comma!($($unexpected)+);
        };
        (@object $object:ident ($($key:tt)*) ($tt:tt $($rest:tt)*) $copy:tt) => {
            $crate::json_support::json_internal!(@object $object ($($key)* $tt) ($($rest)*) ($($rest)*));
        };

        //////////////////////////////////////////////////////////////
        // The main implementation.
        //////////////////////////////////////////////////////////////
        (null) => {
            $crate::json_support::Value::Null
        };
        (true) => {
            $crate::json_support::Value::Bool(true)
        };
        (false) => {
            $crate::json_support::Value::Bool(false)
        };
        ([]) => {
            $crate::json_support::Value::Array(vec![])
        };
        ([ $($tt:tt)+ ]) => {
            $crate::json_support::Value::Array($crate::json_support::json_internal!(@array [] $($tt)+))
        };
        ({}) => {
            $crate::json_support::Value::Object($crate::json_support::Map::new())
        };
        ({ $($tt:tt)+ }) => {
            $crate::json_support::Value::Object({
                let mut object = $crate::json_support::Map::new();
                $crate::json_support::json_internal!(@object object () ($($tt)+) ($($tt)+));
                object
            })
        };
        // Any other expression - covered by the `From<T>` impls above
        // for every concrete type this codebase's own call sites
        // interpolate (this is the one arm that genuinely diverges from
        // upstream, which routes through `Serialize` instead).
        ($other:expr) => {
            $crate::json_support::Value::from($other)
        };
    }

#[allow(unused_macros)]
macro_rules! json_unexpected {
    () => {};
}

#[allow(unused_macros)]
macro_rules! json_expect_expr_comma {
    ($e:expr , $($tt:tt)*) => {};
}

macro_rules! json {
        ($($json:tt)+) => {
            $crate::json_support::json_internal!($($json)+)
        };
    }

pub(crate) use json;
#[allow(unused_imports)]
pub(crate) use json_expect_expr_comma;
#[allow(unused_imports)]
pub(crate) use json_internal;
#[allow(unused_imports)]
pub(crate) use json_unexpected;

#[cfg(test)]
mod json_macro_tests {
    use super::{Map, Value};

    #[test]
    fn literals_and_containers() {
        assert_eq!(json!(null), Value::Null);
        assert_eq!(json!(true), Value::Bool(true));
        assert_eq!(json!(false), Value::Bool(false));
        assert_eq!(json!([]), Value::Array(vec![]));
        assert_eq!(json!({}), Value::Object(Map::new()));
        assert_eq!(
            json!([1, 2, 3]),
            Value::Array(vec![
                Value::from(1i64),
                Value::from(2i64),
                Value::from(3i64)
            ])
        );
    }

    #[test]
    fn nested_object_literal_matches_the_real_macros_shape() {
        let v = json!({
            "code": 200,
            "success": true,
            "payload": {
                "features": ["serde", "json"],
                "homepage": null
            }
        });
        let expected_via_parse = super::from_str(
                r#"{"code":200,"success":true,"payload":{"features":["serde","json"],"homepage":null}}"#,
            )
            .unwrap();
        assert_eq!(v, expected_via_parse);
    }

    #[test]
    fn interpolates_variables_and_expressions() {
        let code = 200;
        let features = ["serde", "json"];
        let v = json!({
            "code": code,
            "success": code == 200,
            "payload": {
                features[0]: features[1]
            }
        });
        assert_eq!(v["code"], 200);
        assert_eq!(v["success"], true);
        assert_eq!(v["payload"]["serde"], "json");
    }

    #[test]
    fn trailing_commas_are_allowed() {
        let v = json!(["a", "b", "c",]);
        assert_eq!(
            v,
            Value::Array(vec![Value::from("a"), Value::from("b"), Value::from("c")])
        );
        let v = json!({"a": 1, "b": 2,});
        assert_eq!(v["a"], 1);
        assert_eq!(v["b"], 2);
    }

    #[test]
    fn interpolates_a_borrowed_reference_via_the_copy_blanket_impl() {
        // Mirrors the confirmed real call site: `.map(|k: &i64| json!({"key": k, "value": null}))`.
        let keys: Vec<i64> = vec![1, 2, 3];
        let v: Vec<Value> = keys
            .iter()
            .map(|k| json!({"key": k, "value": null}))
            .collect();
        assert_eq!(v[0]["key"], 1);
        assert_eq!(v[1]["key"], 2);
    }

    #[test]
    fn interpolates_an_already_built_value() {
        let inner = json!({"a": 1});
        let v = json!({"outer": inner});
        assert_eq!(v["outer"]["a"], 1);
    }
}

#[cfg(test)]
mod ser_tests {
    use super::*;

    #[test]
    fn empty_array_and_object_collapse_to_one_line() {
        assert_eq!(to_pretty_string(&Value::Array(vec![])), "[]");
        assert_eq!(to_pretty_string(&Value::Object(Map::new())), "{}");
    }

    #[test]
    fn pretty_output_has_no_trailing_newline() {
        let s = to_pretty_string(&Value::from(1i64));
        assert!(!s.ends_with('\n'));
    }

    #[test]
    fn pretty_output_matches_the_documented_shape() {
        let mut m = Map::new();
        m.insert("name".to_string(), Value::from("zip_code".to_string()));
        m.insert("missing_pct".to_string(), Value::from(0.0));
        let expected = "{\n  \"name\": \"zip_code\",\n  \"missing_pct\": 0.0\n}";
        assert_eq!(to_pretty_string(&Value::Object(m)), expected);
    }

    #[test]
    fn pretty_output_round_trips_through_real_serde_json() {
        let mut inner = Map::new();
        inner.insert("a".to_string(), Value::from(1i64));
        inner.insert(
            "b".to_string(),
            Value::Array(vec![Value::from(1.5), Value::Null, Value::from(true)]),
        );
        let mut outer = Map::new();
        outer.insert("nested".to_string(), Value::Object(inner));
        let v = Value::Object(outer);
        let text = to_pretty_string(&v);
        // Prove it's valid, standards-conformant JSON via a
        // genuinely independent parser this project never wrote.
        serde_json::from_str::<serde_json::Value>(&text).unwrap_or_else(|e| {
            panic!("hand-rolled pretty-printer produced invalid JSON: {e}\n{text}")
        });
        // And prove no information was lost, via this project's own
        // parser (already independently oracle-tested above) plus
        // `Value`'s own order-independent-on-objects `PartialEq`.
        let reparsed = from_str(&text).unwrap();
        assert_eq!(reparsed, v);
    }
}
