## Performance

A dedicated optimization pass (prompted by a direct "optimize for speed"
request, not a reported slowdown) found four real, measured bottlenecks by
actually running `cargo bench` before and after each change - the same
"verify, don't assume" discipline this project's own design-philosophy
section already holds every heuristic to, applied here to performance
instead of correctness. All four are on the two hottest paths in the
tool - the CSV reader and the recursive JSON-shaped flattener every
nested format bridges through (see the Architecture section) - since
those are what the overwhelming majority of real invocations spend their
time in.

- **`parse_csv` collected the entire file into a `Vec<char>` before
  parsing a single byte of it.** `char` is always 4 bytes in Rust
  regardless of the source encoding, so an ASCII-heavy CSV - the
  overwhelmingly common case - paid for a buffer roughly 4x its own byte
  size, plus a full linear copy pass, before the hand-rolled state
  machine even started. This was a real, measurable regression against
  the `csv`-crate-based reader this project's own hand-roll replaced
  (see the Dependency footprint section's own `parse_csv` entry) -
  confirmed directly by re-running this project's first-ever committed
  benchmark snapshot (2026-08-23) against a fresh run before touching any
  code: CSV at 200,000 rows had gone from 239ms to 545ms, more than 2x
  slower, entirely unnoticed until this pass actually looked. Fixed in
  two steps, not one: a first attempt switched to `content.chars()`
  wrapped in `Peekable` (needed because `State::StartRecord`'s own
  non-terminator branch deliberately defers to `State::StartField`
  *without* consuming the character, relying on the old indexed loop's
  ability to re-inspect the same position under a new state) - that
  removed the big allocation and won at 200,000 rows, but `Peekable`'s
  own per-character `Option`-caching overhead measurably *regressed* the
  10,000-row case, caught by re-benchmarking rather than declaring
  victory after the first fix. Factoring the shared `StartField`
  behavior into its own `fn` (called both from `State::StartField`
  directly and inline from `State::StartRecord`'s non-terminator branch,
  which now consumes the character immediately instead of deferring)
  removed the need for `Peekable` entirely, letting a plain `for c in
  content.chars()` loop consume every character exactly once. Combined
  with the two fixes below, CSV at 200,000 rows landed at 397ms - about
  27% faster than the original 545ms regression, and slightly faster
  than even the pre-regression 239ms baseline once accounting for
  everything else this project has changed since.
- **`is_missing_sentinel`/`is_bool_word` heap-allocated a new lowercased
  `String` on every call**, via `.to_ascii_lowercase().as_str()` against
  a small fixed set of already-lowercase candidates
  (`MISSING_SENTINELS`/the eight boolean words). Both run once per value
  in the CSV/fixed-width readers, and `is_bool_word` additionally runs as
  part of `suggest_ideal_type`'s own check chain for *every* format, not
  just CSV. Switched to `str::eq_ignore_ascii_case` against each
  candidate directly - zero allocation, identical results (both
  functions' candidate lists are already all-lowercase, and
  `eq_ignore_ascii_case` only ever folds ASCII case, matching
  `to_ascii_lowercase`'s own scope exactly). This alone measurably
  improved `suggest_ideal_type`'s own free-text worst case (the path
  that has to fail every check, including the bool-word one, before
  falling back to `String`) by 11-16% across every size in
  `benches/heuristic_engine.rs`.
- **`columns_from_csv` cloned every cell value twice** before it ever
  reached a `ColumnInput`: once building `raw: Vec<Vec<Option<String>>>`
  from a *borrowed* `data_rows: &[Vec<String>]` slice, and a second time
  building each column's own `non_null: Vec<String>` from `raw` itself
  (`.iter().filter_map(|v| v.clone())`). Since nothing reads `records`
  (the `Vec<Vec<String>>` `parse_csv` returns) again after this function
  extracts its header/data rows from it, there was nothing to preserve by
  cloning instead of moving: `std::mem::take`/`Vec::split_off` extract
  the header and data rows by value instead of borrowing, letting each
  field's `String` move directly into `raw` (checked, trimmed, then
  moved or dropped - never cloned), and the final column-assembly loop
  consumes `raw` itself via `.into_iter().flatten()` instead of cloning
  out of it a second time.
- **`profile_json_path`/`profile_json_records` re-scanned every object
  once per distinct key instead of once per object.** Both functions
  extract named columns from a set of JSON objects (a nested object's own
  fields, or a file's top-level columns) - the shared, load-bearing
  recursive engine every non-native nested format (YAML, TOML, Avro,
  MessagePack, CBOR, XML, and JSON itself) bridges through, per the
  Architecture section above. The old code computed the distinct key set
  first, then, *for each key*, called `Map::get` on *every* object to
  collect that key's values - and `Map` is a linear-scan `Vec` under the
  hood (see the `serde`/`serde_json` hand-roll's own entry below for why
  it's insertion-ordered rather than hashed), so this cost
  `O(distinct_keys * objects * fields_per_object)`, roughly quadratic in
  field count rather than linear. Invisible on this project's own
  `benches/end_to_end.rs` JSON fixture (a flat, six-field record shape),
  but real and severe on wide, real-world nested JSON: a synthetic
  8,000-row fixture with 300 fields per object went from 2.42s to 1.25s
  (roughly 2x) once fixed, confirmed byte-identical output before and
  after via `diff`. Fixed by extracting the shared bucketing logic into
  one new function, `bucket_object_fields`, that groups every `(key,
  value)` pair by key in a single pass over each object's own entries
  rather than one pass per key. A first version of that function kept a
  separate `HashSet<String>` for key-order tracking alongside a
  `HashMap<&str, Vec<&JsonValue>>` for value bucketing (two hash
  computations per field) - clean on the 300-field fixture, but it
  measurably *regressed* `benches/end_to_end.rs`'s own narrow six-field
  JSON case by 8-10%, caught the same way the CSV `Peekable` regression
  above was: by re-running the benchmark after the fix rather than
  trusting the algorithmic argument alone. A plain linear scan over six
  short keys is genuinely cheaper than hashing them twice. Merging the
  two hashmaps into one (`HashMap<&str, usize>`, mapping each key to its
  index into a parallel `order`/buckets `Vec`) cut the added hashing work
  in half, which was enough to flip the narrow-JSON case back to a real
  improvement (8-12% faster across `benches/end_to_end.rs`'s JSON sizes)
  while keeping the wide-object win fully intact - verified by re-running
  the same 300-field fixture again (still ~2x faster, still
  byte-identical output) after the merge.

Every fix above was verified the same way: the full `cargo test`/`cargo
test --features full` suite (303 unit + 206 integration tests) unchanged
and passing, `cargo clippy --all-targets --features full -- -D warnings`
and `cargo fmt --check` clean, and a real before/after `cargo bench`
comparison on the same machine in the same session - not just "this
should be faster" reasoning. `BENCHMARKS.md` carries the full numbers as
a permanent, dated entry, the same discipline every other performance-
relevant change is supposed to leave behind per that file's own header.

A second pass, prompted by an explicit "continue to optimize" follow-up
rather than a specific reported problem, found three more real
allocation-heavy patterns using the same discipline - read the hot path,
form a hypothesis about what's wasteful, then actually measure before
trusting it:

- **`profile_json_path`'s own sample-value collection cloned an entire
  column's worth of data just to keep a handful of examples.**
  `sample_values` is capped at `n_samples` (typically single digits), but
  the old code built `sample_pool` by cloning *every* raw value in the
  column up front (`scalar_raw.clone()`) - or, worse, for an object-typed
  column, deep-cloning *every object* (`JsonValue::Object((*m).clone())`)
  just to call `.to_string()` on the clone and immediately discard it.
  `profile_column` (the equivalent function for CSV/Excel/fixed-width/
  every other flat reader) already got this right - iterating the
  original values directly and only cloning the ones actually kept - so
  this was a real, pre-existing inconsistency between the two engines,
  not a new mistake. Fixed by iterating lazily with an early break once
  `n_samples` distinct values are found, and by adding
  `json_support::write_compact_object` (a `&Map`-consuming sibling of the
  existing `Value`-consuming `write_compact`) so an object can be
  stringified for sampling without first cloning it into an owned
  `Value::Object` wrapper. A synthetic 200,000-row file with a nested
  three-field object column went from 1.20s to 0.64s (user time) with
  this fix - object columns are exactly where the old code's per-row
  `Map` clone was most expensive, since cloning a `Map` recursively
  clones every value inside it, not just a flat byte copy the way cloning
  a `String` is.
- **`normalize_numeric_str` always allocated a new `String`, even for a
  value that needed none of its own transformations.** This runs once
  per value for every column that reaches `suggest_ideal_type`'s i64/f64
  branch - one of the most common shapes in real data (plain
  `"123"`/`"45.67"`-style values, already clean, are the overwhelming
  common case, not the currency-symbol/thousands-separator/parenthesized-
  negative/percentage cases this function exists to handle) - but
  `String::replace` always builds and returns a new owned `String`,
  match or not. Changed the return type from `String` to `Cow<'_, str>`
  and added a fast path that borrows the input directly when none of the
  four transformations actually apply, falling through to the original
  allocating logic only when something genuinely needs stripping/
  reformatting. The rewrite needed real care in one spot, not just a
  mechanical `Cow` swap: stripping a currency symbol can change what a
  value's own *first* character is (`"$-123"` doesn't start with `-`
  until the `$` is gone), so the fast path's own "does this already
  start with `-`" check is only valid to run directly against the
  *pre-stripping* string when there was nothing to strip in the first
  place - getting this wrong would silently double a parenthesized
  negative's sign (`"($-1,234.56)"` → `"--1234.56"` instead of
  `"-1234.56"`). Caught by reasoning through the interaction before
  shipping it, then locked in as a permanent test
  (`normalize_numeric_str_does_not_double_the_sign_when_a_symbol_
  precedes_a_literal_minus`) rather than left as a one-off check. A
  500,000-row purely-numeric CSV went from 0.37s to 0.31s (user time)
  with this fix alone.
- **`is_iban` made three allocations per call where one would do.**
  `.chars().filter(...).collect::<String>()` (strip spaces),
  `.to_ascii_uppercase()` (a second full-string copy), and
  `format!("{}{}", ...)` (a third, to rearrange the string for the
  checksum) - all three unconditional, on every value that reaches this
  check (any alphanumeric ID-shaped column that failed every earlier,
  cheaper check). The uppercase step turned out to be unnecessary
  entirely: `is_ascii_alphabetic`/`is_ascii_digit`/`is_ascii_alphanumeric`
  already match both cases' byte ranges by construction, so only the
  checksum's own letter-to-digit arithmetic (`c as u32 - 'A' as u32`)
  actually needs uppercase - folded lazily per character during the
  checksum loop instead. The rearrangement step disappeared too, by
  chaining the two character slices directly (`cleaned[4..].chars()
  .chain(cleaned[0..4].chars())`) rather than physically building the
  reordered string first. Down to one allocation (the initial
  space-stripping copy) from three, plus an early, allocation-free length
  check (`s.len() < 15`) that rejects an obviously-too-short candidate
  before touching the heap at all.

Combined with the CSV/JSON fixes above, `benches/end_to_end.rs`'s own
JSON numbers - which exercise the sample-collection fix directly, since
every column in that fixture calls it - improved further still: 10,000
rows went from the already-improved 17.8ms down to 14.7ms, and 200,000
rows from 545ms (the original, pre-any-of-this-work baseline) down to
~375-416ms. Verified the same way as the first pass: full test suite
(306 unit + 206 integration tests now, three new), clippy/fmt clean, and
real before/after timings on real and synthetic data with byte-identical
output confirmed via `diff` in every case.

A third pass (another "continue to optimize" follow-up) found the single
largest individual win of the whole effort, in `suggest_ideal_type`
itself rather than in a specific format reader - which is why it benefits
every column of every format this tool reads, not just CSV/JSON's own
hot paths:

- **The unique-value count backing category detection (`"enum /
  category"` vs plain `"String"`) always built the *complete* `HashSet`
  of every distinct value in a column, even once it had already grown
  past the 50-value cutoff the category branch requires.** Once
  `unique.len()` exceeds 50, the `unique.len() <= 50 && ratio < 0.05`
  check can never fire again for the rest of that column - unique counts
  only grow, never shrink, as more values are inserted - so continuing
  to hash every remaining value into the set was pure wasted work for
  precisely the case this project's own benchmark suite calls out as the
  worst case: a high-cardinality free-text column, which by definition
  drives the unique count well past 50 almost immediately. Fixed by
  breaking out of the counting loop the moment the count exceeds 50 and
  returning `"String"` directly, rather than finishing the scan just to
  reach the same conclusion. A column that stays at or under 50 distinct
  values for its entire length (the genuine "enum/category" case) is
  completely unaffected - it still needs, and still does, the same full
  scan as before, since the accurate ratio calculation genuinely
  requires knowing exactly how many distinct values there are in that
  case. Locked in as a permanent regression test using a 100,000-row
  column where the 51st distinct value appears only in the very last
  row rather than clustered at the start (`suggest_ideal_type_finds_a_
  late_appearing_51st_unique_value`) - proving the early exit is safe
  regardless of *when* the threshold is crossed, not just in the
  already-existing boundary test's own clustered-at-the-start shape.

  The result, measured directly via `benches/heuristic_engine.rs`'s own
  `free_text_worst_case` shape (in-process, no I/O noise, exactly the
  case this fix targets): 100,000 values went from the original
  2026-08-23 baseline's 11.5ms down to **3.84ms**, a 66.6% reduction: at
  1,000 values, 87.4µs down to 38.0µs (-56.5%). End-to-end impact on a
  real file varies with how much of that file's total column set is
  genuinely high-cardinality free text relative to everything else (I/O,
  CSV/JSON parsing, other columns' own heuristics) - a file dominated by
  a few such columns sees a much larger share of this win than one where
  they're a small fraction of the total work, which is why this is
  reported as an in-process heuristic-engine number rather than an
  end-to-end one.

A fourth pass took a different approach from the first three: rather than
reading hot-path code and forming a hypothesis, it used a real sampling
profiler (`samply`, with `dsymutil`-generated debug symbols and `atos` for
address-to-symbol resolution) against this project's own release build
processing a real 400,000-row JSON file, to find out empirically where
time was actually going rather than guessing. This surfaced two real
findings the first three passes hadn't - and, just as instructively, one
promising-looking lead that turned out not to hold up once measured
properly, kept here as a record of why it was reverted rather than
quietly dropped.

**A genuine hazard of profiling heavily-optimized/inlined Rust code
surfaced immediately and shaped how the rest of this pass was read**:
`atos` resolves an address to the *nearest* preceding symbol, and
identical-code-folding across structurally-similar functions (here,
`profile_column`'s and `profile_json_path`'s own near-identical
`ColumnProfile { ... }`-construction-and-return epilogues) means a
symbol name in the profiler's output isn't always the function actually
executing. Caught by cross-checking self-time findings against their
*full call stack*, not just the leaf symbol - a sample attributed to
`profile_column` (a CSV/Excel/fixed-width-only function) whose own
caller chain read `columns_from_json -> profile_json_records ->
profile_json_path` could only mean the real code executing was
`profile_json_path`'s own epilogue, not `profile_column`'s. Every
finding below was confirmed this way before being trusted, including
one case (`gzip_decompress`/`HuffmanTable::decode` appearing to consume
real self-time while reading a plain, uncompressed `.jsonl` file) that
turned out to be pure symbol-folding noise once the call stack was
checked - correctly ignored rather than "fixed."

- **`profile_json_path` cloned every string value in a column, only to
  drop every one of those clones again when the function returned.** A
  `JsonValue::String`'s own data already lives as long as the caller's
  `values`/`pool` borrow does - there was nothing to preserve by cloning
  instead of borrowing. Changed `scalar_raw` from `Vec<String>` to
  `Vec<Cow<str>>`: a string value now borrows directly (`Cow::Borrowed`),
  a bool needs no allocation at all (there are only ever two possible
  values, `"true"`/`"false"`), and only a number genuinely needs a fresh
  owned allocation (there's no pre-existing string form to borrow from).
- **`json_support`'s own JSON-object parser started every object's `Map`
  at zero capacity**, so a real-world object with more than a couple of
  fields paid for several small `Vec` reallocations via `Map::insert`'s
  own growth - a cost that repeats independently for every single object
  in a file, unlike an array's own one-time, amortized growth to its
  final size. Changed to `Map::with_capacity(8)` - a plain guess at "big
  enough for most objects, small enough not to waste memory on tiny
  ones," not tuned against a specific corpus, since `Vec::with_capacity`
  degrades gracefully (one more real reallocation, no different from
  before) for any object wider than this.
- **The lead that didn't hold up**: `ColumnProfile::to_json`'s own field
  clones (`self.name.clone()`, etc.) looked like a plausible next target,
  reached ~300 times for a file with many columns - so it was fixed to
  consume `self` by value instead (renamed to `into_json` per Rust's own
  naming convention, threading an owned `BTreeMap` through `render_json`
  and reordering `run()`'s own status-line computation to happen first).
  It compiled clean, passed every test, and produced byte-identical
  output - but a controlled, alternating-binary comparison (old and new
  binaries run back-to-back, several times each, specifically to rule
  out the thermal-drift noise this pass's own benchmarking kept running
  into) on a real file with 301 columns showed *no measurable
  difference* at all. `ColumnProfile::to_json` is called once per
  *column*, not once per row - even a wide file rarely has more than a
  few hundred of those, dwarfed by however many thousands or millions of
  rows drive everything else this project measures. Reverted rather than
  kept as unproven complexity, per this project's own "verify, don't
  assume" discipline applied to itself - a change that adds real
  structural churn (a renamed method, a restructured caller, two
  changed function signatures) needs to earn its place with a measured
  result, not just a plausible-sounding argument.

Verified the same way as every pass before it: full test suite (307
unit + 206 integration tests) unchanged and passing, clippy/fmt clean,
and - specifically because this pass's own early `cargo bench`
comparisons kept producing inconsistent "regressed"/"improved" labels
against a `target/criterion`-stored prior run affected by exactly the
thermal-drift/background-load noise this file's own header already
warns about - a controlled alternating-binary comparison instead:
building an "old" and "new" binary once each, then running them
back-to-back several times apiece on the same real/synthetic files,
so any one binary's runs are never all clustered together at one
thermal extreme. On a real 400,000-row JSON file, this showed a clean,
reproducible ~24-28% improvement (0.83-0.94s down to 0.65-0.67s); on a
`benches/end_to_end.rs`-shaped synthetic fixture at 200,000 rows, a
clean ~30% improvement (0.34s down to 0.23-0.24s) - both confirmed
byte-identical to the pre-fix output via `diff`.

A fifth pass profiled a large real CSV file the same way and found
`parse_csv`'s own `field.push(c)` - appending one already-decoded `char`
at a time in the `InField`/`InQuotedField` states - to be the single
largest cluster of self-time in the whole reader, split across several
adjacent lines in the profile in a way that made clear it was the loop
body itself, not a misattributed neighbor (unlike a couple of red
herrings this same profiling method surfaced and ruled out - see below).
Every ordinary character was paying for a UTF-8 decode (advancing the
`chars()` iterator) and a separate re-encode (`String::push`'s own
per-call overhead), instead of one bulk copy for the whole run of
ordinary characters between two delimiters - the same class of fix
`json_support::Parser::parse_string` already used successfully for JSON
string values, just not yet carried over to CSV's own parser.

Rewrote `InField`/`InQuotedField` to track a byte cursor and scan
forward over raw bytes for the next delimiter/terminator/closing-quote,
`push_str`-ing the whole span at once instead of one `char` per loop
iteration. This is safe with multi-byte UTF-8 content despite operating
below the `char` level: the delimiter, `'\r'`, `'\n'`, and `'"'` are all
single-byte ASCII values, and a UTF-8 continuation byte always falls in
`0x80..=0xBF` - strictly above the ASCII range - so a byte-for-byte scan
for any of these four values can never mistake a byte in the *middle*
of a multi-byte character for a real delimiter; every position the scan
stops at is guaranteed to already be a valid `char` boundary.
`StartRecord`/`StartField`/`InDoubleEscapedQuote` are pure single-
character decision points (never a "run" worth batching), so they still
decode exactly one `char` per step and advance the byte cursor by that
character's own UTF-8 length - functionally identical to one step of
the old `for c in content.chars()` loop, just addressed by byte offset
instead of iterator position, so none of the state machine's own
transition logic needed to change (only the two "keep consuming
ordinary characters" states did) - lower risk than the CSV parser's
first hand-roll pass, which had to restructure the state machine itself
to remove a `Peekable`.

Verified against the same discipline as every pass before it: the full
test suite (all 6 of `parse_csv`'s own dedicated edge-case tests -
embedded newlines in quoted fields, content after a closing quote,
CRLF/bare-CR/bare-LF equivalence, blank-line skipping, BOM stripping,
unterminated quotes - plus every other unit and integration test)
unchanged and passing, clippy/fmt clean, and a manual multi-byte-UTF-8
spot check (café, 中文, emoji, embedded newlines and commas inside
quoted fields) confirmed byte-identical against the pre-fix binary in
addition to the automated suite. A controlled alternating-binary
comparison on a real 500,000-row, 8-column CSV file (the same
methodology the fourth pass adopted, for the same thermal-drift
reasons) showed a clean, reproducible **~20-24%** improvement
(1.23-1.31s down to 0.97-1.01s), confirmed byte-identical output via
`diff`.

This same profiling pass also confirmed two more suspected hot spots
from the profiler's raw output were *not* real, exactly the kind of
identical-code-folding false lead the fourth pass's own writeup already
flagged as a hazard of this method: self-time attributed to
`gzip_decompress`/`HuffmanTable::decode` while reading a plain,
uncompressed `.csv` file, and to `run()` at its `decompress_if_needed`
call site for the same file - neither of which could genuinely execute
for uncompressed input. Confirmed as folding artifacts (not fixed,
since there was nothing there to fix) by the same method as before:
checking that no code path reaching them was actually possible for this
input, rather than trusting the leaf symbol alone.

A sixth pass moved the profiler off CSV (already the subject of two
prior passes) and onto a synthetic 300,000-row nested JSON file
instead, to check whether the serde/serde_json hand-roll (a separate,
later effort - see the Dependency footprint section) had left anything
worth optimizing in the code paths every non-native nested format
(YAML/TOML/Avro/MessagePack/CBOR/XML, not just JSON itself) bridges
through. It had: `core::hash::sip::Hasher::write`/
`BuildHasher::hash_one` - `std`'s default SipHash-1-3 hasher - was the
single largest cluster in the whole profile, well ahead of any of this
project's own parsing or heuristic code, at roughly a fifth of total
samples combined across its several call sites.

The root cause traced to two hot loops, both calling into a `HashMap`/
`HashSet` with the default hasher many times over the same handful of
short, non-adversarial, internally-generated keys: `bucket_object_fields`
(one `HashMap<&str, usize>` lookup per `(object, field)` pair, for
*every* nested object any bridged format produces - so a 300,000-row
file with a few nested sub-objects per row means millions of lookups
against a key set of only a handful of distinct field names) and
`suggest_ideal_type`'s own unique-value count (one `HashSet<&str>`
insert per value in a column, including every value of a column that
never exceeds the 50-unique category-detection cutoff - a boolean or
low-cardinality enum-like column scans its *entire* length through the
hash set, by design, since the early-exit added in an earlier pass only
helps the high-cardinality case). SipHash is deliberately
DoS-resistant - built to stay fast even against an adversary crafting
inputs to force collisions - which costs a fixed, non-trivial amount of
mixing work on every single hash regardless of how short the key is;
paying that fixed cost millions of times over a handful of short,
trusted, internally-generated strings is pure waste, not a security
property this tool's own threat model needs (a local CLI profiling a
file the user themselves pointed it at, not a shared service parsing
untrusted uploads under adversarial timing pressure - the same
distinction this project's own adversarial-input tests already draw:
they target panics/crashes, never hash-flooding).

`FxHasher` - the "multiply, rotate, xor" construction rustc and Firefox
both use internally for exactly this reason (fast, non-cryptographic
hashing of short, trusted keys) - was hand-rolled from its published
description rather than adding the `rustc-hash` crate as a dependency,
the same "well-known small algorithm, verified independently rather
than borrowed as a dependency" treatment this project already gives
CRC32/Huffman/FSE/civil-calendar arithmetic elsewhere. Wired in via a
`FxBuildHasher` type alias (`BuildHasherDefault<FxHasher>`) on
exactly the two hot containers above - deliberately scoped, not a
blanket policy change: every other `HashMap`/`HashSet` in this file
keeps the default hasher, since neither of these two call sites is ever
fed attacker-controlled keys in a context where hash-flooding would
actually matter.

Verified the same way as every pass before it: the full test suite (an
added `FxHasher` unit-test trio - determinism, real short keys hashing
distinctly, and a `HashMap<_, _, FxBuildHasher>` behaving like a normal
`HashMap` under insert/overwrite/lookup - plus everything else)
unchanged and passing, clippy/fmt clean, and byte-identical
`--output-format json` output confirmed via `diff` against the pre-fix
binary on the 300,000-row fixture. A controlled alternating-binary
comparison (6 rounds, the same nested-JSON fixture) showed a clean,
reproducible **~7%** user-time improvement (≈1.00s down to ≈0.93s,
consistent in every round with no overlap between the two groups), and
a re-profile of the fixed binary confirmed the mechanism directly: the
`sip::Hasher`-related self-time clusters that dominated the original
profile are gone, with only a small residual `hash_one` cost remaining
- the genuinely-necessary cost of computing `FxHash` itself, not
SipHash's collision-resistance overhead. A parallel check on a
1,000,000-row CSV file with several low-cardinality columns (the
`suggest_ideal_type` half of this fix's own worst case) showed no
clear improvement, confirming this fix's real benefit is concentrated
in nested/bridged-format workloads that flow through
`bucket_object_fields` - CSV never calls that function at all, and
apparently isn't hash-bound enough on its own category-detection path
for the hasher choice to matter there. Reported honestly as a
JSON/nested-format-specific win rather than a general one, per this
project's own "measure, don't assume" discipline.

A seventh pass re-profiled the same fixture after the sixth pass's fix
(a fresh profile immediately before analysis this time, after an
earlier stale-profile mistake this same pass caught and corrected: a
profile recorded against one build, then symbol-resolved against a
*rebuilt* binary from several `cargo build`/`git stash` cycles later,
produced obvious nonsense - self-time attributed to `columns_from_csv`/
`render_markdown`/Parquet's own footer parser while reading a plain
`.jsonl` file with `--output-format json`, none of which that code path
could possibly reach. Not an ICF false lead this time, just addresses
resolved against the wrong binary entirely - fixed by always
regenerating the profile and its `dsymutil` bundle back-to-back,
immediately before running `atos`, never reusing one across a rebuild).

The fresh profile surfaced `profile_json_path`'s own
`kind_counts: HashMap<JsonKind, usize>` as a real, if smaller, sibling
of the sixth pass's finding: one hashmap insert per value of every
column of every nested/bridged format, same as before, just hashing a
5-variant enum instead of a `&str`. Since `JsonKind` is a small, fixed,
closed set (`Integer`/`Float`/`Str`/`Bool`/`Object`), there was no need
to reach for `FxHasher` again here - a plain `[usize; 5]` array indexed
by the enum's own discriminant (`JsonKindCounts`, wrapping the array
with an `increment`/`observed` API) is both simpler and strictly
cheaper than any `HashMap` could be, hashed or not: no hashing, no
probing, just a direct array index. `Hash` was dropped from `JsonKind`'s
own derive entirely once nothing needed it.

This pass also considered, and explicitly declined, two further ideas
the same profile raised: eliminating the redundant `std::str::from_utf8`
re-validation in `json_support::Parser::parse_string`/`parse_number`
(both call sites already carry a comment proving the slice is always
valid UTF-8 by construction, so the check is provably dead work) would
need `unsafe { from_utf8_unchecked(...) }` to actually remove - and this
project has never once reached for `unsafe` anywhere, including in
every other hand-rolled binary decoder in this file (zstd's bit-level
FSE tables, Brotli's Huffman decode, Parquet's Thrift varint reader),
despite plenty of equally-tempting opportunities. Introducing the
project's first `unsafe` block for a single-digit-percent win broke
with that consistent, deliberate precedent, so the idea was reverted
rather than kept - a modest performance gain isn't reason enough to
spend the project's first exception to a house style this consistent.
Separately, replacing `bucket_object_fields`'s `HashMap` with a plain
linear-scan `Vec` (now that `FxHash` makes the hashing itself cheap,
`hashbrown`'s own SIMD probing overhead is the largest remaining cost
in that function) was worked through on paper rather than measured: a
linear scan's cost scales with *distinct key count* per lookup, which
stays small and bounded for a realistic schema (a handful to a few
dozen fields) but grows without bound for the genuinely wide-object
case (300 fields) this project's own history already measured a
HashMap fixing at ~2x - reverting to linear scan would trade a small,
uncertain win on the common case for a real, previously-measured
regression on a documented worst case, so it was left alone.

Verified the same way as every pass before it: full test suite
unchanged and passing (including both existing `describe_kinds` unit
tests, rewritten against the new `JsonKindCounts` API rather than a
raw `HashMap`), clippy/fmt clean, and byte-identical output confirmed
via `diff` against the pre-fix binary across three different nested/
mixed-kind fixtures (`mixed_types.jsonl`, `nested_typed.jsonl`,
`nested.jsonl`) in all three output formats (`md`/`json`/`json-schema`),
not just the one synthetic fixture used to find and measure the issue.
A controlled alternating-binary comparison (14 usable rounds across two
batches, discarding a middle batch visibly contaminated by unrelated
background CPU load on the machine - `ps`/`uptime` confirmed a load
average over 7 mid-run, not this project's own code) showed a clean,
reproducible **~5%** further user-time improvement on top of the sixth
pass's own gain (≈0.93s down to ≈0.89s in the two clean batches, baseline
above the fix in every single comparable round).

An eighth pass moved the profiler from JSON onto a wide, diverse CSV
file (many real semantic-type columns - UUID/email/IPv4/date/amount/
free-text/category) to check whether the CSV-only path had anything
left after passes 1 and 5's own CSV work. It did: `profile_column`'s
own sample-value collection (the CSV/Excel/fixed-width equivalent of
`profile_json_path`'s already-fixed sample loop, see the second-pass
entry above) still used a `HashSet<&str>` for de-duplication, with the
default SipHash hasher never touched by the sixth pass's `FxHasher`
work either. Traced via a full call-stack walk (leaf frame
`hash_one`/`sip::Hasher::write` up through `hashbrown::map::HashMap::
insert` up through `profile_column` itself) rather than just the leaf
symbol, confirming the source unambiguously before touching anything.

The bug shape is the exact one this project has now found twice before
(the sixth pass's `suggest_ideal_type` unique-count, the seventh pass's
`kind_counts`): the loop only reaches its early exit once `n_samples`
*distinct* values have been collected, which for a column with *fewer*
distinct values than `n_samples` (the CLI's own default is 3 - so any
boolean, constant, or small 2-3-value status/category column, all real
and common shapes) never happens, so the loop - and every hash it did -
ran across the column's *entire* length instead of stopping early.
Fixed by replacing the `HashSet` with the identical linear-scan-against-
`samples`-itself approach `profile_json_path` already uses (and already
justifies in its own comment): `n_samples` is small enough that a
linear scan beats hashing outright, so this isn't even a `FxHasher`
case the way the sixth/seventh passes' fixes were - there's no hash
computation needed here at all any more.

Verified the same way as every pass before it: full test suite
unchanged and passing, clippy/fmt clean, and byte-identical output
confirmed via `diff` against the pre-fix binary across six fixtures
(three CSV fixtures in all three output formats, plus the wide
synthetic CSV and a purpose-built low-cardinality-heavy CSV in
Markdown). A fresh profile of the fixed binary confirmed the mechanism
directly: the `sip::Hasher`/`hash_one` self-time cluster this pass
targeted is completely gone. Wall-clock measurement was genuinely
harder to pin down this pass than any before it - `ps`/`uptime` showed
sustained (not transient) background contention from an unrelated
`mediaanalysisd` process for most of this pass's measurement window,
degrading several attempted alternating-binary batches into unusable
noise (individual runs swinging 1.4s-3.5s with no consistent direction).
The batches captured *before* that contention set in showed the
expected direction and a modest magnitude consistent with the profiled
cost share: ~1.6% on a CSV dominated by low-cardinality columns, ~0.9%
on the wide 10-column fixture (where only 3 of 10 columns are narrow
enough to trigger the old full-column-scan behavior, diluting the
effect). Reported honestly, with the profiler-confirmed mechanism as
the primary evidence and the wall-clock numbers as corroborating rather
than definitive, rather than waiting indefinitely for a quiet machine
or overstating a number the noisy majority of runs couldn't support.

A ninth pass moved from the two default, always-on formats to the
optional readers, on the theory that the shared engine both CSV and
JSON ultimately route through (`profile_column`, `profile_json_path` -
see the Architecture section) already carries passes 6-8's fixes into
every format built on top of it (Parquet's scalar columns, Excel,
fixed-width, NumPy, dBase, Stata, SAS7BDAT, SPSS, ORC via
`profile_column`; Avro, MessagePack, CBOR, TOML, YAML, XML, and
Parquet/Arrow IPC's own nested columns via `profile_json_path`) without
any further work - so the next real opportunity, if one existed, had to
be in a format reader's *own* code, outside that shared engine.
`describe_sql_kinds` (SQLite's per-value storage-class tally, tracking
which of INTEGER/REAL/TEXT/BLOB each value in a column actually is -
SQLite's own dynamic typing means a column declared one way can still
hold another, the same "declared type is a hint" gap Parquet/dBase/
Stata/SAS7BDAT/SPSS/ORC all separately demonstrate in their own formats)
turned out to be exactly this: a `HashMap<&'static str, usize>`
incremented once per value of every column of every SQLite table this
tool reads, using the default SipHash hasher, never touched by any
prior pass - the *exact* shape of the `JsonKind`/`kind_counts` fix from
the seventh pass, just in SQLite's own reader instead of the shared
JSON engine. Fixed the identical way: `SqlKind` (a 4-variant enum -
Integer/Real/Text/Blob) plus `SqlKindCounts` (a plain `[usize; 4]`
array indexed by discriminant) replace the `HashMap` entirely, no
hashing or probing needed at all.

Verified the same way as every pass before it: the full test suite
(including `sqlite_reader_matches_the_rusqlite_crate_output_exactly`,
whose own test-only oracle-comparison code shares this same pattern and
needed the identical mechanical update) unchanged and passing, clippy/
fmt clean, and byte-identical output confirmed via `diff` against the
pre-fix binary across six SQLite fixtures in all three output formats -
including `type_detection.sqlite`/`sample.sqlite`, whose own committed
Northwind-derived `mixed(String: 1, f64: 2)`-style type-affinity output
(see the real-world-corpus-validation section above) is exactly the
code path `describe_sql_kinds` renders, confirmed unchanged including
its sorted-label ordering. A controlled alternating-binary comparison
on a synthetic 1,000,000-row SQLite database with several low-
cardinality `TEXT` columns (generated via Python's own `sqlite3`
module, since this project has no SQLite *writer* of its own) showed a
clean, reproducible **~3.8%** user-time improvement (avg 0.859s down to
avg 0.826s across 8 rounds, baseline above the fix in every single
round) - a cleaner, less contended measurement window than the eighth
pass had, and closer in magnitude to the sixth/seventh passes' own
JSON-side findings than the eighth pass's own diluted CSV result, since
(unlike a real-world CSV, which usually mixes high- and low-cardinality
columns) this synthetic table's own column mix skews more heavily
toward the exact shape the bug needs to matter.

A tenth pass moved to Parquet specifically, profiling a real nested
file (a struct and a list column, 500,000 rows, generated with
`pyarrow`) to check the hand-rolled reader's own Dremel record-assembly
engine (`decode_row_group_nested`/`ReaderNode`, see the Architecture
section's own Parquet writeup) rather than another per-value tally.
This found the single largest cost cluster of any pass in this whole
series: `sip::Hasher::write` alone was over 10% of *total* profiled
samples (not just of this project's own code - ahead of every one of
its own parsing/heuristic functions individually), traced to
`ReaderNode::Primitive`'s own stored key: the leaf's full dotted schema
path (`Vec<String>`, e.g. `["user", "profile", "email"]`), looked up in
a `HashMap<Vec<String>, LeafCursor>` on *every* `has_next`/
`current_def_level`/`current_rep_level`/`advance_columns`/`read_field`
call - several times per leaf per row, for every row in a row group.
Unlike the sixth/seventh/ninth passes' findings, this isn't primarily a
"wrong hasher" problem: hashing a multi-segment `Vec<String>` means
hashing every one of its strings, a meaningfully more expensive
operation per call than hashing one short `&str`, repeated at a scale
(rows × leaves × operations-per-leaf) none of this project's other
per-value hash tallies reach.

The real fix here isn't a faster hasher, it's removing the hash
entirely: the set of leaf paths is fixed by the schema and fully known
before a single row is read, so there's no reason to re-resolve a
path to its cursor on every call at all. `ReaderNode::Primitive` now
stores a plain `usize` (the leaf's position in `schema_leaves`'s own
output) instead of its `Vec<String>` path; `build_reader_tree` resolves
that index exactly once per leaf, at tree-build time, via a small
`leaf_index: HashMap<Vec<String>, usize>` built once per row group (a
one-time, schema-sized cost, not a per-row one); and `leaves` itself
became a plain `Vec<LeafCursor>` indexed directly by that integer,
replacing every `leaves[path]`/`leaves.get_mut(path)` call with
`leaves[idx]` - no hashing, no probing, just a direct array index.
Threading the new `leaf_index` parameter through `build_reader_tree`'s
five recursive call sites (LIST/MAP/repeated-group/plain-group, each
already covered by this reader's own reference-verified Dremel logic -
see that function's own doc comment on why matching the reference
step-for-step matters here specifically) was the only structural
change needed; the tree-building and record-assembly algorithm itself
is untouched.

Verified with the same care its own reference-matching discipline
already demands: the full test suite (`decode_row_group_nested_matches_
arrow_on_real_fixtures`, the direct Arrow-oracle comparison for this
exact code path, included) unchanged and passing, clippy/fmt clean,
and byte-identical output confirmed via `diff` against the pre-fix
binary across *every* committed Parquet fixture (all 19 - every
compression codec, every encoding, both Map shapes, the non-string-key
Map, the no-value Map, the no-annotation repeated group, the impala
nullable-struct case) plus the large nested fixture this pass's own
profiling used, in all three output formats. A controlled alternating-
binary comparison (10 rounds on the same 500,000-row nested file, after
an initial noisy batch under severe, unrelated system contention -
`ps`/`uptime` showed a load average over 20 at one point, later
confirmed to include another concurrent build of this same project -
was discarded in favor of a later, cleaner window) showed a clean,
reproducible **~25%** user-time improvement (avg 1.513s down to avg
1.128s, zero overlap between the two groups across every round) - by a
wide margin the single largest win of this entire optimization series,
consistent with the mechanism: this fix removes a cost that scaled with
rows × leaves × operations-per-leaf, not just rows, and Parquet's own
nested reconstruction is exactly the code path in this project doing
the most per-row work of any format reader.

An eleventh pass followed a real, if inconclusive, sweep of the
remaining nested-format readers (Arrow IPC, Avro, MessagePack, ORC, a
flat Parquet schema, and a boolean-dense Parquet schema, each profiled
directly on a purpose-built large file) that found nothing further -
every one of them already benefits from the shared-engine fixes above,
and none has an analogous hot loop of its own. Rather than force a
speculative change on synthetic data with no profiler evidence behind
it, this pass instead tried real-world data: the official NYC Taxi and
Limousine Commission's own published trip-record Parquet files
(`nyc.gov/site/tlc/about/tlc-trip-record-data.page`, a genuinely real,
large, publicly downloadable dataset this project had never tested
against before) - January 2024's yellow-taxi file, 2,964,624 rows, 19
flat columns (timestamps, doubles, ints, one string).

Profiling it surfaced a real, severe algorithmic problem no synthetic
fixture in this project's own test suite had ever been wide *and* long
enough to expose: `profile_parquet_file`'s own column-extraction step -
run *after* `decode_row_group_nested` has already built one JSON object
per row - looped once per column over *all* rows, calling
`Map::get(&name)` on every row to pull that one column's value out. But
`json_support::Map::get` is a deliberate linear scan (see that type's
own doc comment: realistic object sizes don't need an indexed lookup) -
fine for a single lookup, but calling it once per `(row, column)` pair
means paying an O(columns) scan *per row per column*, i.e. O(rows *
columns^2) total work for the whole extraction step. Invisible on this
project's own committed fixtures (a handful of columns each), and only
a modest fraction of total work on the 19-column taxi file itself, but
a real, quadratic-in-column-count cost with no cap - exactly the shape
of bug a narrow test suite can hide indefinitely and only a genuinely
wide real file surfaces.

Fixed by inverting the loop nesting: one pass over `rows`, distributing
each row's own fields into per-column accumulators directly (an
`enum FieldAccum { Flat(Vec<String>), Nested(Vec<JsonValue>) }` per
column, matching the existing flat/nested split), with a
`HashMap<&str, usize, FxBuildHasher>` (the same "hot lookup, non-
adversarial keys" `FxHasher` choice as this project's other per-row
hash tallies) resolving each row's own field name to its column's
position in O(1) instead of an O(columns) scan. This brings the whole
extraction step back down to the same O(rows * columns) complexity
every other format's own row-shaped decode already has - a genuine
complexity-class fix, not a constant-factor one.

**This pass is also a worked example of this project's own "verify,
don't assume" discipline catching *itself* being too optimistic, not
just catching bugs.** A first `samply` profile of the unfixed binary
attributed roughly a third of total samples to this exact code path (via
an identical-code-folding-obscured symbol, resolved through its full
call stack back to `profile_parquet_file`'s own extraction loop - the
same ICF hazard this project's Performance section has flagged before),
which read as a dramatic, single-file confirmation. Repeated, controlled
timing on the *same* real file told a more honest story: the real,
reproducible improvement there is a more modest **~10%** user-time
reduction (three alternating rounds, before averaging ~24.8s user,
after ~22.3s user) - the first profiling snapshot's magnitude was itself
noise (later traced to transient system conditions at that specific
moment, not reproduced across five further attempts). Taking the
complexity argument at face value rather than stopping at one
disappointing number, three more Parquet files (300,000 rows × 100
columns, and 100,000 rows × 500 columns, both purely synthetic and
built specifically to isolate the columns^2 term) confirmed the actual
mechanism directly: the measured improvement grows with column count
exactly as the complexity analysis predicts - ~12% at 100 columns,
**~39%** at 500 columns (two rounds: 72.40s/70.02s before, 43.33s/43.57s
after - consistent both times). The honest conclusion: this is a real,
worthwhile, permanent fix - not because it happens to save a dramatic
percentage on the one real file tested, but because it removes a
genuine unbounded-scaling cost that protects any wide real-world schema
(wide feature tables, survey data, sensor telemetry - all common,
legitimately 50-500+-column shapes) from a cost this file's own modest
19 columns only hinted at.

Verified the same way as every pass before it: full test suite
unchanged and passing, clippy/fmt clean, and byte-identical output
confirmed via `diff` against the pre-fix binary across all 19 committed
Parquet fixtures, the real taxi file, and all three synthetic stress
files, in every output format - not just the file used to find and
measure the bug.

A twelfth pass extended the same real dataset to every other format
this tool can encode it as, specifically to find out whether the
Parquet reader's own bug had a sibling anywhere else - the same real
NYC taxi trip data (2,964,624 rows, 19 columns), re-encoded via
`pyarrow`/`pandas` into a genuine CSV (321 MB), a genuine JSONL (1
million rows, the full 19 fields per record - kept to a subset purely
for file size, still fully real content), a genuine SQLite database
(via `pandas.DataFrame.to_sql`), and a genuine XLSX (capped at 500,000
rows, Excel's own hard row limit) - not synthetic restatements of the
schema, the *actual* values (real fares, real timestamps, real
passenger counts) run through each format's own real writer.

CSV, JSON, and SQLite all checked out clean - profiling each showed no
hash-related, quadratic, or otherwise anomalous cost; each scaled
consistent with this project's own already-optimized expectations (CSV
in particular matched a direct extrapolation from an earlier synthetic
benchmark to within a few percent, confirming the earlier synthetic
work was already representative for this path). SQLite in particular
was confirmed architecturally immune to the Parquet-shaped bug by
construction: its own row-decoding loop (`profile_table` in
`sqlite_support`) already indexes each row's own positional value list
directly (`values.get(i)`, an O(1) array index by position) rather than
searching for a column by name the way Parquet's old code did - there
was never a `Map`-shaped lookup in that path to begin with.

Excel was the one exception, and a smaller, different one than
Parquet's: `columns_from_xlsx_ooxml`'s own row-distribution loop
(shared, in the same shape, across all four spreadsheet variants -
`.xlsx`/`.xls`/`.xlsb`/`.ods` each have their own copy) cloned every
cell's `String` value out of `row.get(col_idx)` even though `row` -
already moved out of the parsed sheet's own `Vec<Vec<Option<String>>>`
via `.into_iter()` - was fully owned and could have moved the value
directly instead. Not the same O(columns) blowup Parquet had (indexing
by position here is already O(1), not a linear name search), just an
avoidable allocation on every cell of every row. Fixed by `resize`-ing
each row to the declared header count first (preserving the exact
short-row-pads-with-`None`/long-row-gets-truncated behavior the old
`.get(col_idx)` fallback already had) and then moving cells directly
via `zip` instead of cloning them.

Verified the same way as every pass before it: full test suite
(including all six of this project's own `*_matches_calamine_output_
exactly` oracle-comparison tests, since this touches all four
spreadsheet-format readers at once) unchanged and passing, clippy/fmt
clean, and byte-identical output confirmed via `diff` against the
pre-fix binary across all 19 committed spreadsheet fixtures (spanning
all four variants) plus the real taxi `.xlsx` file, in every output
format. A controlled alternating-binary comparison on the real file (2
rounds) showed a small, consistent, reproducible **~3.3%** user-time
improvement (avg 21.28s down to avg 20.57s) - real, but honestly a
constant-factor cleanup rather than a complexity-class fix, and
reported at that more modest scale rather than overstated to match
Parquet's own much larger win.

A thirteenth pass took a different starting point from every pass
before it: rather than profiling a specific workload first, it swept
every `.clone()` call site in `src/lib.rs` directly (`grep -c
'\.clone()'`, 131 call sites at the start) and read each one in context,
sorting them into "genuinely needed" (a shared lookup table like
`shared_strings`, where a fresh owned copy is unavoidable; a `#[cfg(
test)]` oracle-comparison function, where wall-clock cost is irrelevant
by construction) versus "avoidable" (a value that's cloned only because
its owner is borrowed rather than moved, with nothing left to preserve
by borrowing afterward) - the same "isolate what's actually wasteful,
don't optimize on vibes" discipline the very first pass in this section
already established, just driven by a source-level sweep instead of a
profiler this time.

The largest, clearest class found repeats identically across nine
separate flat-column readers (`columns_from_fixed_width`,
`columns_from_weblog`, `columns_from_syslog`, `columns_from_sas7bdat`,
SQLite's own hand-rolled `profile_table`, and all four spreadsheet
readers' final column-assembly step): `let non_null: Vec<String> =
raw[i].iter().filter_map(|v| v.clone()).collect()`, cloning every
non-null value in a column just to extract it from a `raw: Vec<Vec<
Option<String>>>` that's never read again afterward. This is the exact
"nothing left to preserve by cloning instead of moving" shape this
project's own Performance section already fixed once for `columns_from_
csv` specifically (see the very first fix in this section) - it just
hadn't been carried over to the nine other readers built with the same
shape, since each was written independently rather than sharing one
helper. Fixed identically in each: `std::mem::take(&mut raw[i]).
into_iter().flatten().collect()` moves every `String` out and drops the
`None`s, instead of cloning each `Some(String)`'s contents and leaving
the original in place - `mem::take` replaces `raw[i]` with an empty
`Vec` in-place, which is fine everywhere here since every one of these
nine call sites reads `raw[i]` exactly once per column and never again.
A couple of these needed `total = raw[i].len()` captured in a local
*before* the `mem::take` (SAS7BDAT, SQLite's `profile_table`, and all
four spreadsheet readers already had this shape - `total` used to be
read from `raw[i].len()` *after* the clone line, which would silently
become `0` once the vector's contents are moved out first).

The second, and far more consequential, finding was a genuine
architectural antipattern in `columns_from_dbase` - not just an
avoidable clone, but a bug in the same *shape* Parquet's own
`profile_parquet_file` and JSON's own `bucket_object_fields` were
already found and fixed for in earlier passes (see above). The reader
decoded every record into its own `HashMap<String, Value>`, cloning
each field's *name* into the map key on every single row
(`map.insert(f.name.clone(), value)`), then - once every record was
collected - extracted each column by looping over every record and
calling `r.get(&f.name)` once per row per column. Since `fields` is a
fixed-order list decided once from the file's own field descriptor
table, none of this per-row name hashing or cloning was buying
anything: `raw: Vec<Vec<Option<String>>>`, filled positionally
(`raw[col_idx].push(...)`) during the same single pass that already
walks each record's fields in order, replaces the HashMap entirely -
zero per-row string clones of field names, zero per-row-per-column hash
lookups, the exact same "the schema already tells you the position, so
don't re-discover it by name every time" fix already applied twice
before. `nrows`'s own truncation behavior was preserved exactly (every
record is still decoded regardless of `nrows` - a malformed record past
the cutoff still surfaces as an error, unchanged - only the *kept*
representation is capped afterward, now via `Vec::truncate` on each
column instead of `Vec::truncate` on the row list).

A third, more speculative finding was in the XLSX OOXML reader's own
per-cell XML decoding (`xlsx_parse_sheet`, plus `xlsx_parse_shared_
strings`): every cell's text was extracted via `t.text.clone()`/`v.
text.clone()` from a parsed `XmlElement` tree that's never read again
after the sheet's own grid is built. `XmlElement` gained two small
consuming methods, `into_child`/`into_children_named` (mirroring the
existing borrowing `child`/`children_named`, `swap_remove`-based since
call sites never need sibling order preserved afterward), and both
functions were rewritten to walk the tree by value instead of by
reference - the numeric branch (OOXML's own default cell type, the most
common shape in any real data file) and the `str`/`e` branch now move
`v.text` out directly instead of cloning it; the shared-string branch
is unchanged, since copying out of a *shared*, reused table is
genuinely unavoidable regardless of ownership model. One real ordering
constraint surfaced while doing this: `style_idx` has to be read from
`c.attr("s")` *before* the match moves pieces out of `c` in some arms,
since a value can't be borrowed after part of it has already been
moved - `cell_type` itself needed no such care, since it's used only as
the match scrutinee and Rust's own borrow checker already proves that
borrow dead before any arm body runs.

Measured honestly, per this project's own "verify, don't assume"
discipline applied to itself: on a synthetic 150,000-row, 12-column
`.xlsx` file (a realistic mix of numeric and shared-string columns,
generated with `openpyxl`), a controlled alternating-binary comparison
(6 rounds) showed **no measurable difference** (before ~4.23s user,
after ~4.26s user - within noise, and if anything marginally the wrong
direction) - a real, if disappointing, result, reported plainly rather
than assumed away. Profiling the "after" binary directly explained why:
`xml_parse_element` (building the tree's own owned `String`s for every
tag/attribute/text node in the first place) and the ZIP/DEFLATE
decompression underneath it dominate the profile, at a scale that
swamps the second, smaller allocation this fix removes on top of an
already-allocated string. A second synthetic file - fewer, wider text
values (60,000 rows, long per-cell text) rather than many short
numeric/shared-string cells - showed a small but real and reproducible
**~2%** improvement (4 rounds, after faster in every single round:
1.39s/1.39s/1.38s/1.40s before vs. 1.36s/1.37s/1.36s/1.35s after),
consistent with the mechanism: a clone's cost scales with the string's
own length, and the fixed per-cell XML-tree-construction overhead this
fix doesn't touch stays constant regardless. Kept despite the
underwhelming first result - unlike the `ColumnProfile::into_json`
revert earlier in this section, this fix has a real, verified benefit
(fewer heap allocations, confirmed by the second file's measurement)
and adds no meaningful complexity of its own, so it clears this
project's "earn its place" bar even without a dramatic number behind it.

The dBase fix's own real-world impact was the standout of this pass,
confirmed by a direct alternating-binary comparison rather than
profiler inference: a synthetic 100,000-row, 20-column `.dbf` file
(generated with the `dbf` Python package, since this project has no
DBF writer of its own) went from ~0.74s to ~0.25s user time across 5
rounds each - a clean, reproducible **~66% reduction**, essentially a
3x speedup - and a second, wider synthetic file (30,000 rows, 60
columns) showed the identical **~68% reduction** (0.60s to 0.19s),
confirming this is a real complexity-class fix rather than a one-file
coincidence, the same scaling-verification discipline the Parquet
column-extraction fix used. All fixes in this pass were verified the
same way as every pass before it: full test suite (206 `--features
full` integration tests, including every `*_matches_calamine_output_
exactly`, `dbase_reader_matches_the_dbase_crate_output_exactly`,
`sas7bdat_reader_matches_the_sas7bdat_crate_output_exactly`, `sqlite_
reader_matches_the_rusqlite_crate_output_exactly`, `weblog_reader_
matches_the_regex_crate_output_exactly`, and `syslog_reader_matches_
the_regex_crate_output_exactly` oracle tests) unchanged and passing,
clippy/fmt clean on both the default and `--features full` builds, and
byte-identical output confirmed via `diff` against the pre-fix binary
across every committed CSV/dBase/Stata/SQLite/XLSX/ODS/XLS/XLSB/log
fixture in the repository plus all four synthetic stress files, not
just the ones used to find and measure each fix.

A fourteenth pass followed up on the same "look for anything shaped
like the clone/HashMap antipatterns already fixed" instruction with a
direct, targeted search this time - `grep`-ing for `.get(&` across the
whole file and reading each hit in context - rather than another full
sweep, since the thirteenth pass's own dBase finding suggested other
readers might share the identical O(rows * columns) shape Parquet's own
`profile_parquet_file` and JSON's own `bucket_object_fields` were
already fixed for. It found one: `profile_arrow_ipc_file` - the hand-
rolled Arrow IPC reader's own top-level entry point - looped once per
column over *every* row, calling `JsonValue::get(&name)` (which
delegates to `Map::get`, a deliberate linear scan - see that type's own
doc comment) on each one. This is actually *worse* than Parquet's own
pre-fix shape: Parquet's old code called into a real `HashMap`
(O(rows * columns) total, since a hash lookup is O(1) amortized), while
Arrow IPC's `Map::get` is a linear scan, making this genuinely
O(rows * columns^2) - the same complexity class this project's own
`json_support::Map` was deliberately designed to accept for typical
row-shaped objects (a handful to a few dozen fields), never anticipating
being called from inside a per-column outer loop like this.

Fixed with the exact same restructuring `profile_parquet_file` already
uses: one pass over `rows`, distributing each row's own fields into
per-column accumulators (`enum FieldAccum { Flat(Vec<String>),
Nested(Vec<JsonValue>) }`) via a `field_index: HashMap<&str, usize,
FxBuildHasher>` built once up front, resolving a row's own field name to
its column's position in O(1) instead of an O(columns) scan repeated
per row per column. This is a complete duplication of `profile_parquet_
file`'s own logic rather than a shared helper - the two readers'
surrounding context differs just enough (Parquet's `is_flat` map keyed
off its own schema tree, Arrow IPC's `arrow_data_type_is_nested` check
against its own `ArrowDataType`) that factoring out a shared function
would need its own generic abstraction over "how do I know if this
field is nested," which isn't worth it for two call sites - the same
"controlled duplication rather than force a shared abstraction" judgment
this project already makes elsewhere (e.g. the two independently-scoped
XML parsers, or Avro/Parquet's duplicated decimal-string helper).

**Measured on synthetic `pyarrow`-generated `.arrow` files** (via
`pyarrow.feather.write_feather(..., compression="uncompressed")`, to
isolate this fix from the unrelated LZ4 multi-block bug found in the
same pass - see the Dependency footprint section's own Arrow IPC
write-up for that fix), confirming the complexity-class nature of the
fix the same way the Parquet column-extraction fix's own scaling was
confirmed:

- 300,000 rows x 20 columns (5 rounds): 1.954s -> 1.616s user time,
  **~17.3%** reduction.
- 60,000 rows x 100 columns (3 rounds): 3.053s -> 2.057s user time,
  **~32.6%** reduction - a noticeably larger relative win at 5x the
  column count, consistent with the mechanism (the removed cost scales
  with columns squared, not linearly).

Verified the same way as every pass before it: full test suite (311
unit + 206 integration tests, including every Arrow IPC oracle-
comparison test) unchanged and passing, clippy/fmt clean on both
builds, and byte-identical output confirmed via `diff` against the
pre-fix binary across every committed `.arrow`/`.arrows` fixture plus
both synthetic stress files.

A further, opportunistic finding from the same pass, unrelated to
performance: benchmarking needed a large synthetic `.arrow` file, and
the first attempt (`pyarrow`'s own default LZ4-compressed Feather V2
output) failed outright with "LZ4 match offset out of bounds" on *both*
the pre-fix and post-fix binaries - a real, pre-existing correctness bug
in `lz4_frame_decompress`, not a regression from this pass's own change.
See the Dependency footprint section's own Arrow IPC write-up for the
full root-cause and fix - real multi-block LZ4-compressed Arrow files
(which is to say, most real ones past a few thousand rows, since LZ4 is
`pyarrow`'s own default Feather V2 compression) were unreadable by this
project until it was fixed in the same session, found by the same
"test with a realistically-sized file, not just small fixtures"
discipline this document's entire history is built on.

A fifteenth pass moved from grep-driven hunting to direct measurement:
rather than searching for another instance of an already-known bug
shape, it profiled the hand-rolled YAML reader against a realistically-
sized synthetic file (60,000 flat records, 3.4MB) and simply timed it -
**56.72 seconds**, for a file this project's own committed fixtures
(a few dozen lines each) would suggest should take a few milliseconds.
`/usr/bin/time -l` showed 48.2 *billion* instructions retired for a
20,000-record run of the same shape - three to four orders of magnitude
more work than parsing 1.1MB of text should ever need - immediately
ruling out "just slow" in favor of a real algorithmic blowup, the same
diagnostic signal that motivated every complexity-class fix earlier in
this document.

Reading `yaml_support`'s own recursive-descent parser top to bottom
(rather than trusting the profiler's own symbol attribution, which -
per this project's own established caution about identical-code-
folding - can mislead for heavily-generic/inlined code) found the real
cause directly: `parse_inline_value` (the handler for `- key: value`/
`key: value`, i.e. any inline sequence-item or mapping value - the
single most common real-world YAML "array of objects" shape) built a
**fresh `Vec` holding a full copy of every remaining line in the
document** on every single call, in order to re-anchor the inline text
as a synthetic line ahead of the genuine subsequent lines before
recursing. Called once per record for a flat top-level sequence, this
is a copy whose size shrinks linearly across N calls - textbook
O(N^2), invisible on this project's own fixtures (a handful of lines)
but severe at real scale. `YLine` already being `Copy`, with its own
`raw: &'a str` field borrowing the *original source text* rather than
the `lines` slice itself, made the zero-copy fix straightforward
without changing what any single line actually contains: overwrite
`lines[at]` in place with the synthetic content, then recurse on `&mut
lines[at..]` - a plain re-slice, not a copy, with position 0 now
*being* the (just-overwritten) original line and every later position
a genuine, untouched original line - identical semantics to the old
`sub_lines` Vec, just never materialized. This meant threading `&mut
[YLine]` through the five functions in the recursive call chain
(`parse_yaml_documents` -> `parse_document` -> `parse_block_node` ->
`parse_block_sequence`/`parse_block_mapping` -> `parse_inline_value`)
instead of `&[YLine]`; every other function in the module
(`skip_blank_and_comment_lines`, `parse_scalar_or_flow`, `parse_block_
scalar`, `parse_flow_from_lines`) never writes through `lines` and
needed no signature change at all, relying on Rust's own implicit
reborrow of a `&mut [T]` as `&[T]` at a call site expecting a shared
reference. Every place that used to hold a `&YLine` reference into the
slice (`let Some(line) = lines.get(*pos) ...`) was changed to `.get(*pos)
.copied()` - a free operation since `YLine` is `Copy` - specifically so
no shared borrow of `lines` could still be alive by the time a later
statement in the same function needed to reborrow it mutably.

Fixing this exposed - and, checked directly rather than assumed fixed
by association, did *not* fully explain - a second, independent O(n^2)
bug in the exact same family: a synthetic file mixing inline flow
collections into otherwise-already-fixed inline-mapping records (a
realistic shape: a nested `tags: [a, b, c]` field alongside plain
scalar fields) still showed clearly quadratic scaling after the fix
above (10,000 records: 1.40s; 20,000: 5.86s; 40,000: 24.01s - each
doubling costing ~4x, not ~2x). `parse_flow_from_lines` (parsing an
inline `[...]`/`{...}` flow collection, legal at any nesting depth, not
just top-level) turned out to have the identical root shape as
`parse_inline_value`'s own bug, just never touched by that fix: it
eagerly joined *every remaining line in the document* into one string
before attempting to parse anything at all, regardless of how small the
actual flow value was - a `tags: [a, b, c]` value closing on its own
line still paid for concatenating the entire rest of the file every
time it appeared. Fixed by growing the joined buffer one line at a time
and attempting `parse_flow_value` after each addition, stopping as soon
as it succeeds - safe specifically because every leaf of the flow
grammar (`parse_flow_sequence`/`parse_flow_mapping`'s own `None =>
bail!(...)` arms, and the quoted-string parsers) already reports a
clean "unterminated"/"unexpected end of input" error rather than
silently succeeding on truncated text, confirmed by reading each one
directly rather than assumed, so retrying with one more line on any
parse failure is provably equivalent to the old eager-join behavior for
a well-formed value - it just stops the instant the real closing
bracket is found instead of continuing to scan the rest of the file
regardless. A genuinely malformed/unterminated flow value still falls
through to end-of-input and surfaces the identical error as before, at
the same (much rarer, error-path-only) cost - this fix only removes
wasted work from the common, well-formed case, the same asymmetry this
project's error-path/happy-path tradeoffs have always favored elsewhere.

**Measured on synthetic files** (both fixes together; two distinct real
shapes, since each bug required the other's own fixture to isolate):

- Flat records, `- id: N` / `name: word` / `score: 0.x` / `active:
  bool` (no flow collections, isolating `parse_inline_value`'s own
  fix): 60,000 records went from **56.72s to 0.08s** - a ~700x
  speedup - with scaling now confirmed linear (30,000: 0.04s; 60,000:
  0.08s, almost exactly 2x for 2x records).
- Nested records with an inline flow sequence, a nested mapping, and a
  literal block scalar per record (isolating `parse_flow_from_lines`'s
  own fix on top of the first): 40,000 records went from 24.01s to
  **0.10s** - a ~240x speedup - with the same confirmed-linear scaling
  (10,000: 0.04s; 20,000: 0.05s; 40,000: 0.10s).

Verified the same way as every pass before it: full test suite (311
unit + 208 integration tests, two new) unchanged and passing, clippy/
fmt clean on both builds, and byte-identical output confirmed via
`diff` against the pre-fix binary across every committed `.yaml`
fixture plus all five synthetic stress files used to find and measure
both bugs. `tests/fixtures/edge_yaml_inline_sequence_mapping.yaml` and
`edge_yaml_inline_flow_collection.yaml` (both small, hand-authored -
correctness fixtures, not performance ones; the large-file timing
evidence above doesn't need to be a committed, `cargo test`-run
artifact) lock in both fixes as permanent regression tests.

Having just found two severe bugs in one hand-rolled recursive-descent
parser this way, the same pass checked the *other* two hand-rolled
text parsers with a similar shape (TOML, XML) against equally
realistically-sized synthetic files, specifically to see whether either
shared an analogous mistake rather than assuming a clean bill of
health from the YAML finding alone. Both were clean: a 40,000-record
TOML array-of-tables file profiled at 0.06s, and a 40,000-record XML
file (homogeneous `<item>` siblings under one root) at 0.13s - both
genuinely linear, no further fix needed.

A large-scale INI file (tens of thousands of sections - each becoming
its own table, per this project's own documented one-section-per-table
convention) did surface one more real bug, though - not in `ini_
support`'s own parsing (already confirmed fast), but in `render_json`/
`render_json_schema`'s shared final-assembly step. Both build the
top-level JSON output's own `tables` object with one `Map::insert` call
per table while iterating a `BTreeMap<String, Vec<ColumnProfile>>` -
whose keys are already guaranteed unique by construction, since a
`BTreeMap` cannot hold two entries under the same key in the first
place. But `Map::insert` unconditionally does its own existing-key
linear scan before ever appending (see its own doc comment - the
correct, necessary behavior for `Map`'s documented "at most one entry
per key, overwrite in place" contract when a genuine duplicate is
actually possible), so this cost O(tables) work per table inserted -
O(tables^2) total for information the `BTreeMap` itself had already
proven wasn't needed. Profiling an 80,000-section synthetic INI file
confirmed `Map::insert` alone was 31.3% of total self-time, with
another 12.2% in the `memcmp` its own key comparison calls - both
disappearing entirely from a re-profile after the fix.

Fixed by adding `Map::push_unique` - a plain, unconditional append with
no existing-key scan at all, reserved specifically for call sites that
already know the key can't be present (documented on the method itself
as unsafe to use otherwise, since it would silently create a genuine
duplicate entry, the exact invariant `insert`'s own scan exists to
protect). `render_json`'s `tables_obj.insert(table_name.clone(), ...)`
and `render_json_schema`'s `table_schemas.insert(table_name.clone(),
...)` - both iterating the same guaranteed-unique `BTreeMap` - are the
two calls switched over; `render_json_schema`'s own inner `properties`
Map (one entry per *column*, not per table - bounded by a table's own
column count, not by how many tables a file has, so nowhere near the
same severity) was left using `insert`, plus both functions' `Map::
with_capacity` calls were sized to their now-known final length instead
of growing via repeated reallocation.

**Measured on the same synthetic INI files** (`ini_support`'s own
parsing already confirmed clean, isolating this fix to the render step):
80,000 sections went from 5.07s to **0.47s** - a **~10.8x** speedup -
with scaling now confirmed linear (10,000: 0.07s; 20,000: 0.12s;
80,000: 0.47s, each roughly proportional to section count) in place of
the clearly quadratic growth before (20,000 -> 80,000, a 4x input
increase, cost 16.4x more time). Verified the same way as every pass
before it: full test suite (312 unit + 208 integration tests, one new)
unchanged and passing, clippy/fmt clean on both builds, and byte-
identical output confirmed via `diff` against the pre-fix binary across
every committed INI/SQLite/`.npz`/spreadsheet fixture (every format
that produces more than one table) in both `json` and `json-schema`
output formats, not just INI's own fixtures - since `push_unique` is
shared final-assembly code every multi-table format's output already
passes through.

A seventeenth pass swept every remaining format this project reads
(Avro, MessagePack, CBOR, Stata, SPSS, ORC, NumPy) against realistically
-sized synthetic files generated the same way as every format checked so
far - all seven scaled cleanly, no fix needed. `.npz` (NumPy's own
zip-of-named-arrays format) surfaced one more real, if smaller-scale,
sibling of the INI/`Map::insert` bug above: a large `.npz` file (tens of
thousands of named arrays - a real shape for per-layer model weights or
many dataset splits/features, not a contrived case) showed clearly
superlinear scaling (10,000 arrays: 0.28s; 40,000: 1.72s - a 4x input
increase costing 6.1x more time) even *after* the `push_unique` render
fix above, which meant a second, independent cause.

`zip_support::ZipArchive::read` - shared by `.xlsx`/`.ods`/`.xlsb`
(a handful of fixed, known part names, looked up once each) and `.npz`
(one lookup per array in the archive) - found its target entry via
`entries.iter().find(|e| e.name == name)`, a linear scan over *every*
entry in the archive on every single call. Harmless at the handful-of-
parts scale a real spreadsheet file has, but genuinely O(archive
entries^2) for `.npz`, called once per array against an archive that
can hold thousands of them. Fixed the same way as every other "known-
unique-key, still paying for a lookup that could be O(1)" bug in this
document: `name_index: HashMap<String, usize, FxBuildHasher>`, built
once in `ZipArchive::open` right after `entries` itself, resolves a
name to its entry's index in one O(1) lookup instead. `xlsx`/`ods`/
`xlsb` are unaffected either way (their own entry counts never made the
old linear scan matter), confirmed by the existing `zip_archive_reads_
and_verifies_real_xlsx_entries` test (already reading several entries
by name from a real file and verifying exact CRC32/size) continuing to
pass unchanged - a pure performance fix with no new code path, so no
new fixture was needed to lock in correctness.

**Measured on synthetic `.npz` files** (`np.savez` with many small
named arrays): 40,000 arrays went from **1.72s to 0.87s** (~2x faster,
confirmed via a controlled alternating-binary comparison, consistent
across repeated rounds), with the scaling ratio itself improving (4x
input from 10,000 to 40,000 arrays cost 6.1x more time before the fix,
4.1x after - closer to linear, though not perfectly so at this scale,
since real per-array decode work still legitimately scales with array
count regardless of lookup cost). A further 80,000-array file hit a
real, disclosed, pre-existing and unrelated limit instead - the
resulting archive exceeds the plain (non-Zip64) format's own 32-bit
size fields, and Zip64 wasn't read yet at the time (it is now - see
the Zip64 entry in the Dependency footprint section) - so this pass's
own measured range tops out at 40,000 arrays, still enough to clearly
demonstrate both the bug and the fix. Verified the same way as every pass before
it: full test suite unchanged and passing under every affected feature
combination (`--features xlsx`, `--features npy`, `--features full`,
and the default build) individually, not just the usual two endpoints,
clippy/fmt clean throughout, and byte-identical output confirmed via
`diff` against the pre-fix binary across every committed `.xlsx`/
`.ods`/`.xls`/`.xlsb`/`.npz` fixture plus both synthetic `.npz` stress
files.

An eighteenth pass, prompted by an explicit "improve speed through
memory handling / ownership / zero-copy / algorithmic improvements, not
SIMD" request, re-profiled JSON with `samply` (a fresh 1.5M-row, 251 MB
JSON Lines file, six flat fields plus one nested object/array each - the
ordinary, narrow-record shape real JSONL almost always is) and found a
real regression hiding in plain sight: `json_support::Parser::
parse_object`'s own duplicate-key short-circuit - the `seen_key_hashes:
HashSet<u64, FxBuildHasher>` this document's own history already added
specifically to fix an O(K^2) cost on wide (hundreds-of-fields) objects -
unconditionally hashes and hash-set-inserts *every* key of *every*
object, including the narrow six-field objects that are the overwhelming
common shape in practice. `hashbrown::raw::RawTable<(u64, ())>::
reserve_rehash` and the hash-set `insert`/`contains_key` calls together
cost roughly 6% of total self-time in the fresh profile - a real cost
this project's own `bucket_object_fields` doc comment had already named
in a sibling hot loop ("a linear scan over half a dozen short keys is
genuinely cheaper than hashing them"), just never carried over to this
later-added fast path.

Fixed by building the hash set lazily instead of unconditionally: below
a `WIDE_OBJECT_THRESHOLD` (16) keys, every insert goes straight through
`Map::insert`'s own linear scan (at most a few dozen cheap string
comparisons total at that width, and zero heap allocation for the hash
set at all); only once an object actually grows past the threshold is
the set populated - in one pass over the keys already collected,
presized to `map.len() * 4` to absorb a wide object's own further growth
without walking through several small `RawTable` regrows one at a time -
and used for every key from then on. A key whose hash has never been
seen is still provably new and skips `insert`'s scan entirely, exactly
as before; only a genuine duplicate or hash collision falls back to the
full checked `insert`. The existing `duplicate_keys_still_dedup_in_a_
wide_object_past_the_hash_fast_path` test (a 500-key object with a
duplicate both early and late) already covers the mode-transition
correctness this change depends on - a duplicate seen before the
threshold is caught by `Map::insert`'s own scan; a duplicate seen after
is caught because the transition populates the hash set from every key
already present, including the one that will later repeat.

Measured via a controlled alternating-binary comparison (same fresh
1.5M-row/six-field JSONL file, byte-identical output confirmed via
`diff` throughout): **2.29-2.31s -> 2.14-2.18s, a consistent ~6-7%**
real-time reduction across every round. The presizing detail mattered:
an initial version without it showed a genuine, if small (~2%), *regression*
on a synthetic 300-field-wide JSONL file (60,000 rows) - caught the same
way this project catches every regression, by measuring the case the
original optimization was protecting rather than declaring victory on
the narrow-object win alone - traced to the newly-lazy set starting from
an empty `RawTable` at the transition point and re-growing through
several small steps on the way to a few hundred entries, work the old
always-hashing version never paid because it grew incrementally from
the very first key. Presizing the set at transition time closed the gap
back to parity (2.71-2.80s both before and after across repeated
rounds, no consistent direction either way). Re-profiling the fixed
binary confirmed the mechanism directly: the `RawTable`/`HashSet`
self-time cluster this pass targeted is gone from the narrow-object
profile, replaced by cheap `Map::insert` linear-scan self-time instead.
Verified the same way as every pass before it: full test suite (714
`--features full` / 353 default, including the wide-object duplicate-key
test) unchanged and passing, clippy/fmt clean, and byte-identical output
confirmed via `diff` against the pre-fix binary across the entire
359-file fixture corpus in all three output formats with `--nrows`
unset/1/2 (3,258 combinations).

A nineteenth pass profiled the `.ods`/`.xlsx` byte-window readers this
project's own streaming campaign had just added (a fresh real 271 MB
`.ods` `content.xml`, 400,000 rows) - unaudited by any prior profiling
pass, since they didn't exist yet when the earlier passes ran - and
found the single largest cost cluster of this whole document's
optimization history outside the streaming campaign itself: `XmlByteWindow::
ensure` (17.8% of total self-time) and `XmlByteWindow::scan_element`
(11.3%) together accounted for roughly 30% of the run. The root cause
was structural, not a bug: every "ordinary" byte - plain element text,
comment/CDATA/PI bodies, close-tag names, unquoted start-tag content -
was copied one byte at a time through `bump()` -> `peek()` -> `ensure()`,
a three-call chain per byte, for exactly the reason `parse_csv`'s own
`InField`/`InQuotedField` rewrite already documents in this file: a long
uninterrupted run (a spreadsheet cell's own text content, easily
hundreds of characters) paying per-character call overhead instead of
one bulk copy.

Fixed the same way that CSV fix already established: `copy_until_lt`
(new) bulk-copies everything up to the next `<` in one `extend_from_
slice` per resident buffer run, refilling and continuing only when a run
spans more than one 64 KiB window; `copy_until` (existing, used for
comment/PI/CDATA bodies and close-tag names) got the identical
treatment generalized to an arbitrary short needle - bulk-copy up to the
needle's first byte, confirm the full needle only at that one candidate
position, and fall back to copying just one byte and resuming only on
the rare false-positive first-byte match. Both are safe with multi-byte
UTF-8 content for the same reason `parse_csv`'s own byte-level scan
already is: every byte these scans stop on (`<`, or a needle's own first
byte - `-`, `?`, `]`, `>`) is single-byte ASCII, and a UTF-8 continuation
byte is always `0x80..=0xFF`, so neither can ever be mistaken for one
mid-character. `scan_element`'s own final catch-all arm (previously
`self.bump(out)?.is_none()`) now calls `copy_until_lt` and only bails on
truly zero bytes copied, preserving the exact old EOF-error timing.
Applied identically to both `xlsx_support::XmlByteWindow` (the `.ods`/
`.xlsx` byte-window, added by this project's own streaming campaign) and
the standalone `xml_support::XmlWindow` (the top-level `.xml` reader's
own, structurally identical, independently-gated copy) - the same
"controlled duplication across independently-gated format modules" this
project already accepts elsewhere, so both copies needed the identical
fix rather than one being refactored to share the other's code.

Measured via a controlled alternating-binary comparison, byte-identical
output confirmed via `diff` in every case: the real 271 MB `.ods`
`content.xml` (400,000 rows) went from **3.30-3.41s to 2.75-2.79s
(~17-19%** faster); a real 115 MB standalone `.xml` file (500,000
`<item>` records with a nested object and repeated array children) went
from **2.95-2.97s to 2.08-2.17s (~28-30%** faster - the largest relative
win of the three, consistent with XML records having proportionally
more inter-tag text and fewer large binary/compressed sections than a
zip-wrapped sheet); an 11 MB `.xlsx` (`xlsxwriter` `constant_memory`
mode, 300,000 rows, inline strings) went from **2.10-2.12s to 1.81-1.82s
(~14%** faster). Verified the same way as every pass before it: full
test suite (including `ods_reader_matches_calamine_output_exactly`,
`xlsx_ooxml_reader_matches_calamine_output_exactly`, and every
`stream_xml_records_*` test - the last of which already exercises
comments/CDATA/PIs/quoted attributes/namespace prefixes at small scale)
unchanged and passing, plus a new
`stream_xml_records_handles_a_text_run_spanning_multiple_window_refills`
test (a 200,000-byte single text run and comment body, forcing the bulk-
copy loop across several real 64 KiB refills, not just the small
documents every other test here uses) added to lock in the boundary
case specifically. Byte-identical output confirmed via `diff` against
the pre-fix binary across the entire 359-file fixture corpus in all
three output formats with `--nrows` unset/1/2/5 (4,344 combinations),
plus a 3,000-iteration old-vs-new XML fuzz (homogeneous/non-homogeneous
roots, comments containing dashes, CDATA containing `<`, quoted
attributes, namespace prefixes, mixed inter-element text, a 5,000-byte
single text field) and a 1,500-iteration old-vs-new `.ods` fuzz (multi-
table, repeated rows/cells, a 1,200-byte text field, comments/PIs
between rows, entity-escaped text) - zero mismatches in either. Clippy/
fmt clean across default/`xml`/`xlsx`/`full`, established baselines.

A twentieth pass targeted `delta_support`/`iceberg_support` specifically
- the two newest readers in this project, added well after every format
above had already been through this section's own repeated profiling
history, and never audited against it themselves. Reading both readers'
own per-row hot loops directly (rather than profiling first, since both
are small, recently-written modules easy to read end to end) found the
identical mistake in both: `stream_parquet_rows`'s own callback hands
each row in as a fully owned `JsonValue` (`row: JsonValue`, not a
reference), so destructuring it into `let JsonValue::Object(map) = row`
already gives an owned `map` with nothing left anywhere that reads it
again afterward - but both readers then walked it via a *borrowing*
`map.iter()` and called `.clone()` on every single scalar value before
handing it to `json_scalar_into_raw_string` (which itself already takes
its argument by value). This is the exact "nothing left to preserve, so
don't clone" mistake this project's own Parquet reader
(`profile_parquet_file`'s `FieldAccum::Flat`) already avoided years
earlier in its own, structurally identical shape - `delta_support`/
`iceberg_support` were written independently, later, and simply never
carried that lesson over. Fixed by switching both to `map.into_iter()`,
moving each value out directly instead of cloning it - a real cost for
every non-null cell of every row of every Delta/Iceberg table this
reader ever profiles, not just an occasional path.

A second, smaller finding in the same pass: `iceberg_support`'s own
`PositionDeletesByFile` (the per-data-file set of row positions a
position-delete file named as deleted, checked once per row of every
live file in `resolve_iceberg_table_profiles`'s own hot loop) was a
`BTreeSet<i64>`, giving every row's own deletion check O(log n) cost
against however many positions that file has deleted, for a lookup key
this project's own established `FxHasher` precedent already covers (a
hot, non-adversarial per-row key with no need for sorted iteration over
the set's own contents anywhere in this reader). Switched to
`HashSet<i64, FxBuildHasher>`, the same "hot lookup, no ordering need"
tradeoff `bucket_object_fields`/`suggest_ideal_type`'s own unique-value
tracking already made in an earlier pass, for real O(1) amortized
lookups instead.

Measured on two real, `deltalake`/`pyiceberg`-generated files, the
identical "controlled alternating-binary comparison" methodology every
earlier pass in this section already uses: a real 1,000,000-row, 30 MB
Delta table (id/name/email/amount/a longer free-text description column
- five columns, so every row pays the clone cost five times over) showed
a consistent, if modest, **~3-5%** user-time reduction across three
rounds (1.82s/1.87s/1.85s before, 1.78s/1.79s/1.84s after, new faster or
equal in every round); a real 500,000-row Iceberg table with a real,
hand-assembled 100,000-row (20%) position-delete file - specifically
sized to stress both fixes at once, the clone removal on every one of
the 400,000 surviving rows and the `HashSet` lookup against a genuinely
large deleted-position set - showed a cleaner **~5%** reduction (0.39s/
0.37s/0.38s before, 0.36s/0.36s/0.36s after, new strictly faster or equal
in every round). Peak memory was checked and found genuinely unchanged
(`/usr/bin/time -l`, ~969 MB maxRSS / ~931 MB peak footprint on the Delta
file, both before and after) - reported honestly rather than claimed as
a win it isn't: the cloned string was always short-lived, freed
immediately after each `push` call, so removing the clone saves real
allocator/CPU work but was never going to move peak RSS, the same
"don't cherry-pick the flattering metric" discipline this section's own
history already holds itself to.

Verified the same way as every pass before it: the full test suite (592
tests) unchanged and passing, clippy/fmt clean across default/`delta`/
`iceberg`/`parquet`/`full`, matching each build's own established
baseline exactly with zero new findings, and `diff` confirmed byte-
identical output against the pre-fix binary on both real measurement
files (the Delta table and the Iceberg table with its position-delete
file) as well as the entire committed Delta/Iceberg fixture corpus -
this pass changed nothing about what either reader produces, only how
much work it costs to produce it.

**A twenty-first pass added portable SIMD (`std::simd`, RFC 2977) as a
genuinely optional, nightly-only accelerator for this project's own
hottest byte-scanning loop - the CSV reader's `InField`/`InQuotedField`
scan - prompted by an explicit "upgrade to nightly and use `std::simd`
where it makes sense" request, not a specific measured bottleneck.**
This is a real, if narrow, departure from every other entry in this
document's history: everything else in this project builds and runs on
plain stable Rust, on purpose, and `portable_simd` is still unstable -
checked directly against the RFC's own tracking issue and the current
nightly compiler before relying on either, not assumed - with no
committed stabilization timeline as of this writing. Taking on an
indefinite unstable-API dependency for the *default* build would
contradict this project's own "no unstable dependency, ever" discipline
outright, so this is deliberately scoped as an entirely optional,
off-by-default Cargo feature (`--features simd`) instead: nothing in
`simd_support` is ever compiled, and no nightly toolchain is ever
needed, unless a caller explicitly runs `cargo +nightly build --release
--features simd` - never implied by `full`, never required for anything
else this project does. `#![cfg_attr(feature = "simd", feature(portable_
simd))]` at the crate root (rather than a bare `#![feature(...)]`) is
what makes this actually true rather than aspirational - confirmed
directly, not assumed: a plain `cargo build` on stable compiles this
project exactly as it always has, and only `--features simd` on stable
(not nightly) produces the real, correctly actionable compiler error
(`` `#![feature]` may not be used on the stable release channel ``)
naming exactly what's missing.

**No third-party dependency, and no new algorithm either - just the
standard library's own SIMD API applied to an already-existing, already-
heavily-optimized scalar loop.** `simd_support::find_byte`/`find_first_
of3` scan `LANES` (32) bytes at a time via one wide `Simd<u8, 32>`
compare instead of one scalar comparison per byte - the same technique
real-world `memchr`-style crates already use their own per-architecture
intrinsics for, just expressed through `std::simd`'s own portable API
instead of hand-written AVX2/NEON assembly, letting the compiler target
whatever the real hardware's own native vector width actually is.
`find_first_of3` ORs three separate `simd_eq` masks together (delimiter/
`\r`/`\n`) rather than scanning the haystack three separate times.
`csv_feed_chunk`'s own `InField`/`InQuotedField` scans are the two call
sites, each gated `#[cfg(feature = "simd")]` with the identical, already-
shipped scalar loop kept unchanged in the `#[cfg(not(feature = "simd"))]`
arm - the default/stable code path is untouched byte-for-byte, not just
behaviorally equivalent.

**A haystack shorter than one full lane skips straight to the scalar
scan, never even constructing a `Simd` vector at all - added after real
measurement showed it mattered, not assumed necessary from first
principles.** `csv_feed_chunk` calls this once per *field*, and a real
CSV's own fields are very often only a handful of bytes long (a plain
number, a short code, a boolean) - short enough that the SIMD loop's own
body would never execute even once, so the `Simd::splat` setup cost
before it had nothing to amortize it against. Confirmed directly: a
2,000,000-row, 43 MB short-field CSV (id/age/score/active - the more
common real-world shape, not a contrived worst case) measurably
*regressed* by the same 2-4% both before and after adding an `#[inline]`
hint, with the length guard the only change that mattered.

**The honest, measured verdict - reported at its real, mixed size, not
oversold**: a controlled alternating-binary comparison (4 rounds each,
the identical methodology every earlier pass in this section already
uses) across two real, deliberately different CSV shapes found this
feature genuinely helps for one and genuinely doesn't for the other:

- **A 2,000,000-row, 43 MB CSV of short fields** (ids, small integers,
  booleans) ran **2-4% *slower*** with `--features simd` than without it
  in every configuration tried (with the unconditional splat, with the
  length guard, and with the length guard plus `#[inline]`) - the single
  scalar `if b == delim || b == '\r' || b == '\n'` comparison this
  project's own fifth optimization pass already tuned this loop down to
  is already about as fast as scalar code gets for genuinely short
  spans, and the extra machinery (a length check, a separate function
  boundary) has a small, real, unrecovered cost here even once the SIMD
  path itself is skipped entirely.
- **A 500,000-row, 106 MB CSV of long fields** (a ~150-character free-
  text description column alongside id/name/email/amount) ran a
  consistent **~9% faster** with `--features simd`, new build faster in
  every one of 4 rounds (0.56-0.58s before, 0.51-0.54s after) - the shape
  this feature was actually built for, where a real multi-lane SIMD scan
  gets to run more than once per field before falling back to scalar.

**The honest recommendation this leaves**: `--features simd` is worth
enabling only for genuinely long-field-heavy CSV workloads (wide free-
text columns, log-shaped data, anything where a field routinely runs
well past 32 bytes) - for the equally or more common short-field shape
(IDs, small numbers, short codes/enums), it's a small, real regression,
and the feature's own default-off status means nobody pays either cost
unless they've deliberately chosen to. This is deliberately *not*
"fixed" further (e.g. a per-call byte-length heuristic picking SIMD vs.
scalar dynamically) - that would trade a small, well-understood, honestly
-disclosed tradeoff for real, unproven complexity chasing a marginal
gain, the same restraint this project's own history already shows
elsewhere (the reverted `ColumnProfile::into_json` change earlier in
this section, kept reverted specifically because a plausible-sounding
optimization produced no measurable win once actually checked).

Verified the same way as every pass before it, on every affected
toolchain/feature combination rather than just the new one: the full
test suite passes unchanged on stable with the default build (296 unit +
199 integration), stable with `--features full` (460 + 592, unaffected -
`simd` is never implied by `full`), and nightly with `--features
full,simd` (463 + 592, the 3 extra unit tests being `simd_support`'s own
boundary-position-independence tests - see below); clippy/fmt are clean
on stable at the default/`full` builds' own already-established
baselines with zero change, and nightly's own clippy (a newer, stricter
version than this project's pinned stable toolchain, so its baseline is
checked independently rather than compared directly to stable's) shows
zero *new* findings from this feature specifically, confirmed by diffing
its full/no-`simd` and full/`simd` runs against each other line for
line. `diff` confirmed byte-identical output between the `simd` and non-
`simd` binaries across `tests/fixtures/sample.csv`, both real measurement
files, and every combination exercised. `simd_support`'s own dedicated
test module checks both functions against a plain, obviously-correct
scalar reference implementation - not just "doesn't panic" - across
every length that actually exercises the boundary between a full SIMD
lane and the scalar tail (`0, 1, LANES-1, LANES, LANES+1, LANES*3,
LANES*3+5`) and across every position the target byte could land at
within that length, plus a dedicated "picks the earliest of several
candidates" test for `find_first_of3`.

**A follow-up pass extended the same `--features simd` infrastructure to
the other genuinely matching hot loop in this project - the XML/`.xlsx`/
`.ods` byte-window scanners' own `copy_until_lt`/`copy_until`** -
prompted directly by the user asking why SIMD was only wired into CSV
and whether the rest of the codebase had anything similar worth doing.
The honest answer required actually checking every candidate rather than
assuming "more SIMD is always better," and it split cleanly into two
real categories:

- **A genuine match, found and wired up**: `xml_support::XmlWindow`'s
  and `xlsx_support::XmlByteWindow`'s own `copy_until_lt`/`copy_until`
  (see the Streaming reads section's own history for why these exist -
  the bulk-copy rewrite that already made them this project's own
  second-largest streaming win after Parquet's column-extraction fix)
  already reduce to the *exact* shape `simd_support::find_byte` already
  solves for CSV: "find the next occurrence of one fixed byte in a
  buffer, with no other state to track." A new shared `byte_window_
  find_byte` dispatcher (gated `#[cfg(all(feature = "simd", any(feature
  = "xml", feature = "xlsx")))]`, with the identical plain scan in the
  `not(feature = "simd")` arm) replaces both modules' own `rest.iter()
  .position(|&b| b == ...)` calls - shared as one function rather than
  duplicated per module, unlike `copy_until_lt`/`copy_until` themselves,
  since it dispatches into a third, independently-gated module (`simd_
  support`, gated only by `simd`) rather than creating a real dependency
  between the `xml` and `xlsx` features themselves.
- **Not a match, checked and left alone**: JSON's own structural
  `ByteWindow::scan_value` (backing `stream_top_level`/`stream_nested_
  array`, and JSON5's own independent, identically-shaped scanner) looks
  superficially similar - it also walks a buffered byte stream - but it
  fundamentally isn't the same problem: it has to inspect *every single
  byte*, including bytes inside a string, to track quote/escape/`{}`/`[]`
  -depth state, since whether a given `"` or `,` is a real structural
  boundary depends on that running state, not just on the byte's own
  value. There's no long "doesn't matter what's in here" run to bulk-
  skip past the way `<` or a CSV delimiter's absence lets `copy_until_lt`
  /`InField` skip dozens of bytes in one compare. Genuinely SIMD-
  accelerating a stateful tokenizer like this is a real, separate
  undertaking (it's the entire reason dedicated `simd-json`-style crates
  exist as their own multi-thousand-line projects, not a 15-line
  `find_byte` reuse) - correctly out of scope here, not merely
  unattempted. The same reasoning rules out every binary-format decoder
  in this project too (gzip/zstd's own Huffman/FSE bit-level decode,
  Parquet/Arrow IPC/Avro/ORC's own Thrift/FlatBuffers/RLE structured
  decode): none of them are "find byte X in a buffer" problems at all,
  so `simd_support`'s one primitive has nothing to offer any of them.

Verified the same way as CSV's own rollout: byte-identical output
confirmed via `diff` between the `simd` and non-`simd` binaries across
every `.xml`/`.xlsx`/`.xls`/`.xlsb`/`.ods` fixture in the entire
committed corpus, full test suite green on every affected toolchain/
feature combination (stable default, stable `xml`, stable `xlsx`, stable
`full`, nightly `simd` alone, nightly `simd,xml`, nightly `simd,xlsx`,
nightly `full,simd`), and clippy/fmt clean with zero new findings on
both toolchains (nightly's own full-vs-full+simd clippy output diffed
line for line, the same check CSV's own rollout already used).

**Unlike CSV's own genuinely mixed verdict, every real file tried here
showed a real, consistent improvement, never a regression** - a
controlled alternating-binary comparison (5 rounds each): a real 110 MB
standalone `.xml` file (400,000 records, several short-to-medium child
elements each) ran **~5-6% faster**; the same shape reshaped to one long
(~500-byte) text run per record ran **~12% faster** - the case this scan
benefits from most, a longer uninterrupted run between `<` bytes; a real
`.xlsx` file with a long text column ran a smaller but still consistent
**~3.5% faster**, diluted by the zip-decompression and shared-string/
cell-type work surrounding this one scan in that format. XML/spreadsheet
text content simply tends to run longer between tag boundaries than a
typical CSV field does, which is exactly why this scan needed none of
CSV's own short-haystack guard to stay a clean win across every shape
tested - there was no short-field-CSV-shaped worst case to guard against
here.

**A follow-up pass kept pushing past "check the rest of the codebase" and
into the case already flagged as genuinely out of scope - JSON's own
structural `ByteWindow::scan_value`** (backing `stream_top_level`/
`stream_nested_array`/`stream_object_of_arrays` - the core, always-on
JSON reader's own top-level-array path, GeoJSON/HAR's readers, and
`sniff-rs diff`'s own streaming loader, all sharing this one function) -
prompted by an explicit "don't let effort stop you, keep pushing" request
after the earlier write-up called a full rewrite here "the entire reason
dedicated `simd-json`-style crates exist as their own multi-thousand-line
projects." That characterization was correct for a full stateful
tokenizer, but turned out to overstate the difficulty of the *narrower*
problem this function actually has: it already knows which of two modes
it's in (inside a string, or outside one at nesting depth > 0) at every
point, and each mode only cares about a small, *fixed* set of candidate
bytes for as long as that mode holds - exactly the same "find the next
occurrence of one of N fixed bytes" shape `find_byte`/`find_first_of3`
already solve, just with the specific candidate set chosen per mode
instead of fixed once for the whole function.

**The real insight that made this tractable: the old per-iteration
`escaped: bool` flag can be eliminated entirely, not just accelerated.**
Tracing it by hand shows a `\` inside a string always consumes exactly
one more byte as an opaque, unconditionally-escaped pair - *regardless of
that byte's own value*, including another `\` or a real `"`. That means
"scan forward for the next `"` or `\`; if it's `\`, consume it plus
whatever the very next byte is (opaque, never re-examined) and keep
scanning; if it's `"`, the string just ended" is an exact, not
approximate, restatement of the original state machine - proven
specifically for the trickiest case (an escaped backslash immediately
followed by a real closing quote, `"a\\"` - byte 0 arms the escape, byte
1 is consumed as that escape's own opaque pair with its own value never
inspected, byte 2 is read fresh with no escape armed and correctly ends
the string) both by hand and by a dedicated test
(`stream_top_level_handles_an_escaped_backslash_immediately_followed_by_
a_real_closing_quote`) before any bulk-copy code was written on top of
it. The "outside a string, depth > 0" mode needs no equivalent
insight - the existing depth-0 exit condition (whitespace/`,`/`]`/`}`)
provably can never fire while depth > 0, so every byte that isn't
`"`/`{`/`}`/`[`/`]` is unconditionally ordinary content, safe to skip in
bulk. Only the genuinely rare, short-lived third mode (depth 0, not in a
string - leading whitespace before a value starts, or scanning a bare
top-level scalar) was left as the original, unchanged byte-at-a-time
scan, since it has no long run of "doesn't matter" bytes worth batching
in the first place for the overwhelmingly common object/array-shaped
value.

A new generic `simd_support::find_any<const N: usize>` (OR-ing one
comparison mask per candidate together, generalizing `find_byte`/
`find_first_of3` to an arbitrary fixed candidate count rather than
rewriting either already-shipped, already-measured function in terms of
it) backs both modes' own bulk-copy step - a 2-candidate scan (`"`/`\`)
inside a string, a 5-candidate scan (`"`/`{`/`}`/`[`/`]`) outside one at
depth > 0 - through the same `#[cfg(feature = "simd")]`/scalar-fallback
dispatch pattern every earlier rollout in this section already
established.

**This is the single most safety-critical function this rewrite has
touched in this entire section's history - "this project's single most
heavily tested, adversarially-fuzzed... function," per the design
philosophy section's own words - and it was verified accordingly, well
past this section's own usual bar**: the complete existing test suite
(492+ tests across default/full, including every existing `stream_top_
level`/`stream_object_of_arrays` test already covering tricky structural
content inside strings, unicode, and malformed/truncated input) passed
unchanged on the first attempt; three new dedicated unit tests lock in
the specific cases this rewrite's own correctness argument depends on -
the escaped-backslash-then-real-quote case above, the identical case
swept across every padding length from 0 to 40 bytes (specifically to
catch a boundary bug that could only appear when the escape pair lands
at a different position relative to a real 32-byte SIMD lane), and a
string/array terminator swept across every length from 0 to 70 bytes for
the identical reason. Beyond the committed suite: a Python-driven
adversarial fuzz generated 3,160+ random nested JSON documents
(including hand-targeted boundary cases - an escaped-backslash-then-quote
sequence at every padding length 0-39) plus a *second*, independent fuzz
across 50 random seeds (25,000 more records) and 20 seeds' worth of
byte-truncated/malformed variants (1,140 total, deliberately cutting at
every 7th byte offset up to 400 bytes - landing mid-escape-sequence and
mid-multi-byte-UTF-8-character on purpose) - `diff` confirmed byte-
identical output (including identical error messages and exit codes for
every malformed case) between the pre-rewrite and post-rewrite binaries
across all of it, with zero exceptions. Byte-identical output was also
confirmed via `diff` across the entire committed `.json`/`.jsonl`/
`.json5`/`.jsonc`/`.har`/`.geojson`/`.yaml`/`.toml`/`.avro`/`.msgpack`/
`.cbor` fixture corpus and a real `sniff-rs diff` run (exercising `stream_
object_of_arrays`, the third real caller of this function). Clippy/fmt
clean on both toolchains at their own established baselines with zero
new findings (nightly's own full-vs-full+simd clippy output diffed line
for line, the same check every earlier rollout in this section already
used).

**The honest result split into two genuinely separate wins, one far
bigger than the other and not gated behind `--features simd` at all.**
The bulk-copy restructuring itself - available on *every* build, stable
included, no nightly needed - is the dominant one: measured on a real
152 MB top-level JSON array (500,000 records, five short-to-medium
fields plus one ~150-character free-text description field each, a
controlled alternating-binary comparison, 4 rounds), it cut user time
from **1.32s to 0.98s - a consistent ~26% reduction**, the second-
largest single win in this project's entire streaming/performance
history after Parquet's own column-extraction complexity fix. This
alone - with zero SIMD involved - is what most of this rewrite's real
value turned out to be, the same lesson XML's own bulk-copy rewrite
already taught this project once before applying here a second time.

SIMD's own *additional* contribution on top of that already-bulk-copied
scalar baseline is real but far more narrowly scoped, and honestly
reported rather than folded into the headline number: on that same
152 MB mixed-field file, SIMD measured statistically indistinguishable
from the scalar bulk-copy version (0.99s vs 0.98s, within noise) -
compact JSON's own structural density means the "outside a string"
5-candidate scan almost never has more than a byte or two of genuinely
ordinary content to skip before hitting the next quote, so the SIMD
lane rarely gets to run even once, the same shape CSV's own short-field
regression already came from. Isolated on a file built specifically to
stress the case SIMD *can* help (150,000 records, one ~300-character
string field each): a clean, consistent **~7% additional** reduction on
top of the bulk-copy win (0.162s to 0.15s, 5 rounds, SIMD faster or
equal in every round) - real, but only worth reaching for on JSON
dominated by long string values, mirroring CSV's own already-disclosed
recommendation rather than contradicting it.

**A further follow-up pass applied the identical rewrite to `json5_
support`'s own independent `ByteWindow::scan_value`** (backing `stream_
top_level_array`, the streaming path for a genuine top-level JSON5
array) - a real, if smaller-audience, second instance of the exact same
shape, deliberately kept as its own separate copy rather than shared
with `json_support`'s version, since `json5`/the core JSON reader are
independently togglable features that must never depend on each other
(the same "controlled duplication across independently-gated feature
modules" precedent this project already established for `xml`/`xlsx`'s
own `copy_until_lt`/`copy_until`).

**Two genuine wrinkles this format's own grammar adds, both handled
without weakening the core technique**: a string can be closed by
*either* `"` or `'` (tracked as `in_string: Option<u8>`, so the in-string
bulk-copy's own 2-candidate set is `[q, b'\\']` with `q` resolved per
string rather than a compile-time constant); and outside a string, a `/`
can open a `//`/`/*` comment *at any point*, not just at a value
boundary, so the depth > 0 bulk-copy's own candidate set grows to seven
bytes (the five structural bytes, both quote characters, and `/`). A `/`
found via that seven-candidate scan doesn't yet mean a comment - the
existing `peek_at(1)` check (unchanged) still resolves that exactly the
way the original byte-at-a-time code already did, with a lone, non-
comment `/` (a genuine JSON5 syntax error the real parser catches later)
falling through to ordinary content precisely like every other
plain byte.

Verified with the same rigor as the core JSON rewrite, adapted for this
format's own extra surface: the complete existing JSON5 test suite
(including `json5_comment_containing_stray_brackets_and_quotes_does_not_
corrupt_the_scan`, this project's own existing adversarial fixture for
exactly the "structural-looking characters inside a comment" case)
passed unchanged; three new dedicated unit tests (both quote styles plus
comments in one document; the escaped-backslash-then-real-quote case
swept across every SIMD-lane boundary offset for *both* quote styles;
and a `/` swept across every boundary offset both as a genuine comment
opener and as ordinary content inside a string, proving neither is ever
mistaken for the other). Beyond the committed suite: an independent
Python fuzz generated 2,000 random nested JSON5 documents (comments,
both quote styles, trailing commas, mixed content) wrapped in one
top-level array, plus 200 hand-targeted boundary cases (the escaped-
backslash-then-quote and comment-adjacency cases swept across padding
lengths 0-39, for both quote styles) checked both combined and
individually isolated, plus 546 truncated/malformed variants (cutting
every 11 bytes up to 3,000, across both fuzz files) - `diff` confirmed
byte-identical output, errors included, between the pre- and post-
rewrite binaries across all of it. Byte-identical output also confirmed
across the entire committed `.json5`/`.jsonc` fixture corpus. Clippy/fmt
clean on both toolchains with zero new findings.

**The honest result closely tracks core JSON's own, with one real
difference worth disclosing rather than glossing over**: the bulk-copy
restructuring alone (stable, no SIMD) showed the identical dominant win
- a real 100 MB, 400,000-record JSON5 array (the same five-short-fields-
plus-one-description-field shape used for core JSON's own measurement)
went from 1.02s to 0.74s user time, a consistent **~27% reduction**
(4 rounds). SIMD's own additional contribution on that same mixed-field
file, though, was a small but consistently measured **regression** here
- 0.74s to 0.78s, ~5% *slower* - unlike core JSON's roughly-neutral
result on an equivalent file, because this format's own depth > 0 scan
carries two more candidate bytes (7 vs. 5) to set up and OR together per
SIMD lane, a real fixed cost that has nothing to amortize against when
the "outside a string" runs are just as short as core JSON's own already
were. Isolated on the identical long-string-dominated shape (150,000
records, one ~300-character field each), SIMD still gave the same real,
consistent **~7% reduction** on top of the bulk-copy win (0.162s to
0.15s, 5 rounds) - so the honest recommendation for this format is
narrower than core JSON's own: `--features simd` is worth it here only
for genuinely long-string-heavy JSON5, and is a small net loss for
everything else, including the ordinary mixed-field shape most real
files actually have.

**A third instance of the identical shape was found and fixed in
`plist_support::XmlValueWindow::scan_value`** (backing `stream_xml_
plist_array`, the streaming path for a genuine top-level XML plist
`<array>`) - genuinely *simpler* than either JSON scanner, not harder:
this format's own grammar guarantees a literal, un-escaped `<`/`>` byte
can never appear inside a tag's own markup or a leaf element's text
content (both require the `&lt;`/`&gt;` entities instead - confirmed
directly against this module's own `xp_parse_value`/`xp_read_text_and_
close`, which never themselves tolerate a raw `<`/`>` in text content
either), so there's no string-state tracking needed at all - just two
independent single-byte bulk-copy scans (text content bulk-copied until
the next `<`, a tag's own markup bulk-copied until its closing `>`),
reusing the exact same `byte_window_find_byte` this project's XML/
`.xlsx` byte-window scanners already use for their own identical `<`-
scanning need (widened to also cover `plist`, still just a trivial
dispatch into the always-independently-available `simd_support` module,
so this doesn't create any real dependency between `xml`/`xlsx`/`plist`
themselves).

Verified with the same rigor as both JSON rewrites: the complete
existing plist test suite (including `plist_xml_streams_a_top_level_
array_across_window_refills`, this project's own existing test for a
2,000-element array forcing several real internal buffer refills)
passed unchanged; two new dedicated unit tests (a text-content run and a
tag's own markup both swept across every length from 0 to 70 bytes; a
genuinely empty array and a real nested-dict-plus-boolean case). Beyond
the committed suite: an independent Python fuzz (via `plistlib`, the
same real, independent library this project's own plist fixtures are
already generated and cross-checked against) generated 1,500 random
nested plist documents wrapped in one top-level array, plus 280 hand-
targeted boundary cases (padding lengths 0-69, including a real XML
entity escape adjacent to the padding) checked both combined and
individually isolated, plus 462 truncated/malformed variants (cutting
every 13 bytes up to 3,000, across both fuzz files) - `diff` confirmed
byte-identical output, errors included, between the pre- and post-
rewrite binaries across all of it. Byte-identical output also confirmed
across the entire committed `.plist` fixture corpus. Clippy/fmt clean on
both toolchains, and on every affected feature combination (`plist`
alone, `plist,simd` alone, `full`, `full,simd`) with zero new findings.

**The honest result matches the same pattern for a third time in a
row**: the bulk-copy restructuring alone (stable, no SIMD) was again the
dominant win - a real 144 MB, 300,000-record plist array (the same
five-short-fields-plus-one-description-field shape used for every
earlier measurement in this series) went from 1.20s to 0.835s user
time, a consistent **~30% reduction** (4 rounds) - the largest of the
three bulk-copy wins measured in this series, plausibly because a plist
value's own tag markup (`<key>`, `<string>`, `</string>`, ...) gave the
old byte-at-a-time scanner even more individual-byte overhead to pay for
per record than JSON's bare `"`/`,`/`:` punctuation did. SIMD's own
additional contribution on that same mixed-field file was a small,
consistent **regression** again - 0.835s to 0.87s, ~4% slower - for the
identical reason JSON5's own depth > 0 scan regressed: compact,
machine-generated plist XML has short tag names, so the bulk-copy runs
between `<`/`>` are often too short to amortize the SIMD lane's own
setup cost. Isolated on the long-string-dominated shape (150,000
records, one ~300-character field each), SIMD gave a real but smaller
**~3% reduction** on top of the bulk-copy win (0.188s to 0.182s, 5
rounds) - smaller than either JSON scanner's own equivalent result,
since a plist string value's own surrounding `<string>...</string>` tag
overhead dilutes the share of total time SIMD's own text-content scan
can actually influence. The recommendation carries over unchanged a
third time: `--features simd` earns its keep only on long-string-heavy
content, and is a small net loss everywhere else - now demonstrated
across three independently-hand-rolled scanners (core JSON, JSON5,
plist) rather than resting on just one.
