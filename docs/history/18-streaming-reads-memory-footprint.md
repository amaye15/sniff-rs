## Streaming reads / memory footprint

A deliberate, ongoing effort - prompted directly by the user, who wants
this tool to scale to arbitrarily large files while keeping type
detection genuinely exhaustive (every non-null value in a column, never
a sample) - to stop loading whole files into memory before profiling
them. Checked before assuming anything about the current state: every
one of this project's 25 format-reader modules calls `fs::read`/
`fs::read_to_string` - the *entire* file - before parsing a single byte,
confirmed by grepping for those calls directly rather than trusted from
memory. A compressed file pays for this twice over: `decompress_if_needed`
fully decompresses gzip/zstd into one in-memory buffer, writes *that
whole buffer* to a temp file, and the downstream reader then reads the
temp file fully into memory again. `--nrows` doesn't reduce memory
today either - it truncates *after* the whole file is already read and
parsed, not before.

**The real constraint, made explicit before any code changed**: even
with a fully-streamed file read, peak memory can't drop below "one copy
of every non-null value per column," because non-sampled typing
genuinely needs to see the whole column - `suggest_ideal_type` takes the
complete `&[&str]` slice, confirmed directly (nothing truncates
`raw_values`/`non_null` before that call except an explicit,
user-requested `--nrows`). This splits the problem into two genuinely
different, separately-scoped wins:

1. **Stop double-buffering** - never hold the raw file text *and* the
   fully-parsed columnar structure in memory at the same time. This is
   what's been done so far (CSV/TSV below); it's safe, doesn't touch any
   type-detection logic, and is a real, measured reduction, not a
   symbolic one.
2. **Make `suggest_ideal_type` itself incremental** - a running
   accumulator instead of a stored slice - which is what would actually
   get peak memory *below* one-column's-worth of data. Genuinely
   achievable in principle (almost every check in that function is
   already `.all()`/count-shaped, which streams naturally; category
   detection's unique-value tracking and sample-value collection are
   already bounded to ~51 entries and `n_samples` respectively, not
   unbounded) - but `suggest_ideal_type` is the single most heavily
   tested, adversarially-fuzzed, real-world-corpus-validated function in
   this entire codebase (see the design-philosophy section above), so
   rewriting its internals is deliberately treated as a separate, later,
   higher-scrutiny phase rather than bundled into the read-streaming work.

**CSV/TSV (`columns_from_csv`) is the first format converted**, chosen
for being always-compiled (no `--features` needed) and the shape most
likely to actually be huge in practice. The old `fs::read_to_string` +
`parse_csv` pipeline is replaced by three pieces:

- `stream_utf8_chunks` - reads a file in fixed `STREAM_CHUNK_SIZE`
  (256 KiB) pieces via a plain `File`, never materializing the whole
  file. A raw byte read can, and routinely will, land mid-character; any
  incomplete trailing UTF-8 sequence is carried over and prepended to
  the *next* read rather than ever handed to a caller, using
  `Utf8Error::valid_up_to()`/`error_len()` to tell "just need more
  bytes" apart from "this is genuinely invalid UTF-8" - the same
  distinction that API's own documented contract exists to support. A
  caller's callback returns `Ok(false)` to stop reading early without
  touching the rest of the file - what makes `--nrows` bound real disk
  I/O now, not just how many rows end up profiled afterward, confirmed
  directly: a file with deliberately invalid UTF-8 bytes appended far
  past the `--nrows` cutoff succeeds cleanly with `--nrows`, and fails
  with an actionable error without it, on the identical file.
- `csv_feed_chunk` - `parse_csv`'s own state machine (already verified
  directly against `csv-core`'s `transition_nfa`, see the Dependency
  footprint section), extracted so the *exact* same logic can drive
  either a single whole-buffer call (`parse_csv` itself, feeding all
  content as one "chunk" - a pure refactor, byte-identical output,
  confirmed by every existing `parse_csv` test passing unchanged) or a
  real chunked file stream. `state`/`field`/`record` are threaded in and
  mutated in place specifically so a field, or an in-progress quoted
  value, can resume correctly across a chunk boundary - the same way it
  already could across an internal line boundary within one buffer.
  Verified with a dedicated boundary-position-independence test: a
  string exercising quoted fields with embedded newlines, content after
  a closing quote, CRLF/bare-CR/bare-LF terminators, an unterminated
  quote, and multi-byte UTF-8 content is fed through at chunk sizes of
  1, 2, 3, 5, 7, 11, 17, 64, and 10,000 *characters* - proving the result
  is identical to `parse_csv`'s own whole-buffer output regardless of
  exactly where a boundary happens to fall, including deliberately
  mid-field and mid-quoted-value.
- `CsvColumnAccumulator` - folds each record straight into per-column
  storage as `csv_feed_chunk` recognizes it, replacing the old
  `records.split_off`-based two-pass split into header/data rows with an
  index-based one (`record_index < skip_rows` / `== skip_rows` / `>
  skip_rows`) that works incrementally as records arrive one at a time
  instead of all at once.

**Measured, not assumed**: a real 2,000,000-row, 155 MB synthetic CSV
(5 columns - int, string, email, float, free text) through the old and
new binaries side by side. Peak RSS (`/usr/bin/time -l`): **1,196 MB
old, 693 MB new - a ~42% reduction** - and slightly faster too (1.98s
real time old, 1.59s new, likely from no longer paying for a full extra
allocation-and-copy of the raw file text), with output confirmed
byte-identical via `diff`. Full test suite (345 unit + 233 integration
on `--features full`, 211 + 83 on the default build) passing unchanged,
fmt/clippy clean.

**Fixed-width text (`columns_from_fixed_width`) went next**, and turned
out much simpler than CSV: no quoting/escaping, and (one row per line,
by construction) no field can ever span multiple lines, so it needs none
of `stream_utf8_chunks`'s own chunk-boundary-carrying machinery at all.
`std::io::BufReader::lines()` already streams a line at a time, and its
own byte-level `\n` scan is exactly as UTF-8-safe as `csv_feed_chunk`'s
for the identical reason (`0x0A` can never appear as a UTF-8
continuation byte). `--nrows` gets the same early-stop benefit for free
here, even more directly than CSV's - the `for line in lines { ...
break; }` loop simply stops pulling from the underlying reader, with no
callback-based "done" signal needed. Measured on a real 2,000,000-row,
95 MB fixed-width file: peak RSS 538 MB -> 483 MB (~10% - a smaller win
than CSV's, since fixed-width's raw text is already closer in size to
its parsed form, with no delimiter/quote overhead to strip away), output
confirmed byte-identical via `diff`. Two new integration tests (one for
CSV, one for fixed-width) lock in the `--nrows`-bounds-real-I/O
behavior directly: a file with invalid UTF-8 appended well past the
`--nrows` cutoff succeeds with `--nrows`, fails without it, on the
identical file - the CSV version specifically needs its valid prefix to
exceed `STREAM_CHUNK_SIZE` (256 KiB), or the garbage would land in the
same first chunk as row 0 and fail UTF-8 validation before `--nrows`
ever gets a chance to matter; the fixed-width version has no such
constraint, since `BufRead::lines()` validates one line at a time
regardless of its own internal buffer size.

**JSON Lines (`read_json_values`) went third**, and needed real care:
unlike CSV/fixed-width, a `.json`/`.jsonl` file can be *three* genuinely
different shapes (a top-level array, a single possibly-multi-line
document, or true JSON Lines), and only the last one is actually
streamable - the other two are one nested `Value` the hand-rolled parser
has no incremental/pull mode for extracting piece by piece, so they
stay a deliberate, disclosed whole-buffer read. The old detection order
("does the *whole* content parse as one value, then fall back to
per-line") is unavoidably whole-buffer by construction - it can't decide
without having already read everything. The fix: check only whether the
*first non-blank line* parses as a complete JSON value on its own. This
is a sound substitute, not just a convenient heuristic - proven, not
assumed: JSON's own grammar means a value that parses completely can
never be "continued" by further tokens after it, so whatever follows a
first line that already parses as one complete value can only be more
independent top-level values (genuine JSON Lines) or invalid trailing
content - exactly the case the old whole-document-first check would
have failed on and fallen through to identical per-line parsing for
anyway. `first_non_blank_line` peeks a bounded prefix (the same
"peek, don't buffer the whole file" shape `detect_preamble_rows` already
uses for CSV) to find that line; if it starts with `[`, or fails to
parse alone, `read_json_values` falls back to the old whole-file read
unchanged. Every existing edge case (a pretty-printed single object, a
genuine multi-record stream, a top-level array of scalars, a fully
empty file) still resolves identically - confirmed by the complete
existing `read_json_values` test suite passing unchanged, not just
reasoned through.

`--nrows` gets the same real-I/O-bound benefit CSV/fixed-width's own
readers already give it, but only for the genuinely streamable JSON
Lines path (`stream_json_lines`) - the array/single-document paths still
read the whole file regardless, so `columns_from_json`'s own post-hoc
`.truncate()` stays in place as the backstop that bounds *their* output.

Measured on a real 1,000,000-row, 125 MB JSONL file: peak RSS
901 MB -> 835 MB (~7% - the smallest of the three formats streamed so
far, since a parsed JSON `Value` tree already carries meaningfully more
structural overhead per record than a `Vec<String>` row does, making the
eliminated raw-text buffer a smaller share of total memory here), output
confirmed byte-identical via `diff`. A new integration test locks in the
`--nrows`-bounds-I/O behavior the same way as CSV/fixed-width's own -
unlike CSV, this needs no minimum file size, since `stream_json_lines`
validates one line at a time via `BufRead::lines()` (the same mechanism
fixed-width's own reader uses), so there's no risk of trailing garbage
landing in the same read-buffer chunk as row 0 regardless of how small
the valid prefix is.

**The gzip compression layer went fourth**, and needed genuinely
different reasoning than the three record-oriented readers before it:
LZ77-family decompression (DEFLATE) resolves back-references into its
*own already-produced output*, so it can't simply stream forward without
a way to answer "what did I output N bytes ago" - naively "streaming"
the decoder's output straight to the temp file, with no memory at all,
would just break every back-reference more than the read-buffer's own
size back. The actual fix is a **sliding window**: RFC 1951 caps any
DEFLATE back-reference distance at exactly 32,768 bytes (`DEFLATE_WINDOW`)
- a hard protocol limit, not an implementation choice - so once that many
bytes have been produced, anything older can never be referenced again
and is safe to flush to the real output and drop from memory. This
turns what used to be "decompress the whole file into one `Vec<u8>`,
*then* write that whole buffer to the temp file" into a bounded,
constant-memory operation regardless of the file's own decompressed size.

Implementation: a new `DeflateSink` trait - `push_literal`/`push_slice`/
`back_copy`/`available_len` - lets `inflate_block`'s own Huffman-decode
loop (unchanged in every other respect) drive either a plain `Vec<u8>`
(every *other* caller of `inflate`/`inflate_to` - Avro's own deflate
codec, ORC's ZLIB codec, ZIP archive entries - all decompress one
already-bounded block/chunk/entry at a time and are completely
unaffected by any of this) or the new `GzipStreamSink`, which keeps a
plain growable `Vec` as its own window, draining it back down to exactly
`DEFLATE_WINDOW` bytes once it grows past `DEFLATE_FLUSH_THRESHOLD` (4x
the window) - batching the O(n) drain cost across many pushes rather
than paying it on every single one. `crc32` was similarly split into a
one-shot wrapper over a new `Crc32Incremental` accumulator, since gzip's
own trailer verifies the CRC-32 and total length against the *complete*
decompressed stream for that member - a check `GzipStreamSink` can still
do correctly by updating that running state as each chunk is flushed
out, never needing the complete stream held in memory to compute it.
`gzip_decompress_to`/`gzip_decompress` follow the same "extract the real
engine, keep the old function as a thin wrapper" shape as every other
phase - `decompress_if_needed`'s own gzip branch now calls
`gzip_decompress_to` directly into the temp file, while `gzip_decompress`
(still `Vec<u8>`-returning, used by Parquet's own GZIP codec and this
function's own test suite) stays exactly as it always behaved.

Verified far more heavily than the previous three phases, given this
touches decompression correctness directly: the complete existing test
suite (dynamic Huffman blocks, every optional gzip header field,
corrupted-checksum detection, concatenated members, empty input)
unchanged and passing - strong evidence on its own, since several of
those fixtures are large enough to force at least one real flush cycle.
Beyond that: a real ~163 MB gzip-compressed CSV forcing roughly 1,200
flush cycles, byte-identical output confirmed via `diff`; the identical
file with its CRC-32 and, separately, its ISIZE footer field corrupted,
both still correctly caught as errors *after* that many flushes (proving
the incremental checksum genuinely carries its running state across
flush boundaries, not just within one); and a 300-iteration bit-flip
fuzz pass against a real fixture with zero panics. Two new committed
fixtures (`edge_gzip_multi_flush.csv.gz`, ~665 KB decompressed - several
multiples of the flush threshold - and its corrupted-checksum sibling)
lock the multi-flush case in as a permanent regression test, rather than
relying only on the large ad-hoc file used to find and measure this.

**A real regression was found and fixed before this shipped, by checking
feature combinations beyond the usual two endpoints** - a habit this
project has needed before (see the Dependency footprint section's own
`chrono`-removal writeup) and needed again here: once
`decompress_if_needed` no longer called the `Vec<u8>`-returning
`gzip_decompress`/`inflate`/`crc32` directly, those three became
genuinely unreachable from production code in *any* build that doesn't
also enable `parquet` or `avro` or `xlsx`/`npy` (their only other real
callers) - which includes the bare **default build**, the single most
common way this project is built. `cargo clippy --release -- -D
warnings` on the plain default build - not just `--features full` -
caught this immediately as three new dead-code errors; each function
now carries a narrow, specific `#[allow(dead_code)]` explaining exactly
which feature combinations still need it, the same treatment this
project already gives a handful of Parquet/Arrow IPC fields for the
identical "genuinely used, just not in every build" reason. Confirmed
clean afterward across every individually plausible combination
(default, `zstd`, `parquet`, `avro`, `xlsx`, `npy`, `full`), not just
the two that were already being checked.

**The web access log and syslog readers (`columns_from_weblog`/
`columns_from_syslog`) went fifth**, and - like fixed-width text before
them - turned out to need none of `stream_utf8_chunks`'s own chunk-
boundary-carrying machinery at all: a log line is always one complete,
independent record with no possibility of spanning multiple lines
(exactly the same reasoning fixed-width's own streaming rewrite already
established), so `std::io::BufReader::with_capacity(STREAM_CHUNK_SIZE,
file).lines()` is the whole change - `fs::read_to_string` plus
`content.lines().enumerate()` becomes a real streaming line iterator,
with the three downstream `parse_line`/`parse_rfc5424_line`/
`parse_rfc3164_line` call sites updated to pass `&line` instead of
`line`, since each is now an owned `String` from the iterator rather
than a borrowed `&str` slice of an in-memory buffer. `--nrows` already
got the same real-I/O-bounding benefit CSV/fixed-width/JSONL's own
readers already have, and for free: both readers' existing `if
nrows.is_some_and(|limit| total >= limit) { break; }` check already ran
*before* attempting to parse each line (needed regardless of streaming,
so a line past the row cutoff was never required to even be
well-formed) - once the underlying reads are genuinely lazy, that same
early `break` now also stops pulling further bytes from disk, with zero
additional code needed to get that property.

Measured on two real, synthetic 2,000,000-row files generated the same
way as every other phase's own measurement: a 168 MB Common Log file
(`peak memory footprint`, `/usr/bin/time -l`) went from 872 MB to 690 MB
(a ~21% reduction; `maximum resident set size` 1,135 MB -> 932 MB, ~18%),
and a 155 MB RFC 3164 syslog file went from 792 MB to 649 MB peak
footprint (~18%; RSS 1,007 MB -> 911 MB, ~10% - smaller than the Common
Log file's own reduction, since syslog's own per-row column count is
lower, making the eliminated raw-text buffer a proportionally smaller
share of total memory here, the same pattern JSON Lines' own smaller
reduction already showed relative to CSV's). Both confirmed
byte-identical via `diff`. Two new integration tests
(`weblog_nrows_stops_reading_before_a_malformed_line_past_the_cutoff`,
`syslog_nrows_stops_reading_before_a_malformed_line_past_the_cutoff`)
lock in the `--nrows`-bounds-real-I/O behavior the same way as every
earlier streaming phase's own version - neither needs the CSV version's
minimum-file-size constraint, for the identical reason fixed-width/JSONL's
own tests don't: `BufRead::lines()` validates one line at a time
regardless of internal buffer size, so there's no risk of a malformed
line past the cutoff landing in the same read-buffer chunk as row 0.

**The zstd compression layer went sixth**, and needed real, distinct
care beyond gzip's own sliding-window fix, per the reasoning already
flagged above: RFC 8878's maximum back-reference distance
(`Window_Size`) is declared per-*frame* in its own header rather than a
fixed protocol constant, so the window has to be sized dynamically
instead of reusing a single constant the way `DEFLATE_WINDOW` could.
`LzWindowSink` (renamed from `DeflateSink`, since it's no longer
DEFLATE-specific - see below) is the same trait gzip's own
`GzipStreamSink` already implements, generalized so zstd's sequence
executor (`decode_sequences_section`) can drive it too: `ZstdStreamSink`
is `GzipStreamSink`'s direct sibling, just with `window_size`/
`flush_threshold` resolved from that frame's own `Window_Descriptor`
byte (`window_size_from_descriptor`, RFC 8878 3.1.1.1.2's exponent/
mantissa formula) instead of a fixed constant - or, for a
Single_Segment-flagged frame (RFC 8878's own "the whole content is one
segment" mode, typically used for small one-shot buffers rather than
large streamed files), from `Frame_Content_Size` directly, since the
RFC defines Window_Size as exactly that in this mode. A frame declaring
a window past `1 << 27` (128 MiB) is rejected outright
(`ZSTD_WINDOW_LIMIT`), matching the real zstd library's own default
`windowLogMax` safety limit rather than letting an unusually- or
maliciously-large declared window force an unbounded allocation before
a single real byte is decoded.

The one piece with no DEFLATE/gzip equivalent to generalize: zstd's
optional Content_Checksum (XXH64) is computed over the frame's *entire*
content, not just whatever's still retained in the sliding window - the
same problem gzip's own CRC32 trailer already had, solved the same way.
`Xxh64Incremental` mirrors xxHash's own streaming state machine
(`XXH64_reset`/`_update`/`_digest`) the same way `Crc32Incremental`
already does for CRC32, verified two ways before being trusted: against
several known reference digests generated with the independent
`xxhash` Python package (not recalled from memory), and against the
existing one-shot `xxh64` function (now `#[cfg(test)]`-only, kept
specifically as this type's own oracle) at many different input-chunking
boundaries - the same "boundary-position-independence" proof
`csv_feed_chunk`'s own streaming rewrite already used. `ZstdStreamSink`
updates this hash the instant new bytes are appended to its window -
before any possible trim - rather than deferring to flush time, since
the checksum has to reflect the complete frame regardless of how much
of it has already been flushed out and dropped.

**A real, pre-existing correctness bug was found while measuring this
phase - not introduced by it - the same way several other bugs
elsewhere in this file were found: by testing against a real, sizeable
file rather than trusting the existing (small) fixture suite.** A
100 MB real CSV compressed with the actual `zstd` CLI failed to decode
at all, on `main`, before any streaming changes - `"malformed zstd
Huffman table: implied last weight isn't a clean power of 2"`.
`HuffmanTable::parse`'s `max_bits` formula
(`32 - (weight_total - 1).leading_zeros()`) computes `ceil(log2(weight_
total))` correctly whenever `weight_total` isn't itself an exact power
of 2, but is silently one bit too small whenever it is - the correct
formula, verified against zstd's own `HUF_readStats`
(`tableLog = BIT_highbit32(weightTotal) + 1`), always adds one more bit
regardless (`32 - weight_total.leading_zeros()`, dropping the erroneous
`- 1`). This is the exact same *shape* of off-by-one this project's own
zstd hand-roll already found and fixed once before, in a different
function (`fse_read_ncount`'s own accuracy-log recompute) - a `bit_
length(x - 1)` where `bit_length(x)` was needed, invisible on every
small fixture because none happened to have a literals alphabet whose
weight total landed exactly on a power of 2, and only found here because
measuring this phase's own memory footprint required a real, much
larger file than anything previously tested against. Bisecting row
count against the pre-fix binary found a much smaller, permanent
reproduction: `tests/fixtures/edge_zstd_huffman_power_of_two_weight_
total.csv.zst` (4,500 rows, ~13 KB compressed) and its own integration
test lock the fix in.

Measured on the real 100 MB file (95.8 MB decompressed, one frame, a
real `Window_Size` of 2 MiB from its own header) with the bug fixed on
both sides of the comparison, to isolate the streaming rewrite's own
effect from the correctness fix required just to read the file at all:
the *full* pipeline (decompress + the already-streaming CSV reader)
showed a real maxRSS improvement (699 MB -> 585 MB, ~16%) but, measured
three times each, a small, consistent, honestly-reported *increase* in
macOS's own separate "peak memory footprint" metric (481 MB -> 515 MB) -
because for this file the *downstream* CSV column-typing phase (already
established, unaffected by this work, and inherently proportional to
the decompressed content regardless of how it got there - see this
section's own "real constraint" framing above) dominates total process
memory, masking whatever the decompression phase itself did either way.
Isolating the decompression phase directly (via `--nrows 1`, which
still fully decompresses the file - `--nrows` only ever bounds the
*downstream* row-reading, not decompression itself - while making the
CSV phase's own memory trivial) shows the real, unmasked effect
cleanly, in both metrics, three rounds each: peak footprint 206 MB ->
13 MB (~94%), maxRSS 209 MB -> 23 MB (~89%). Reported both ways
deliberately, the same "don't cherry-pick the flattering metric"
discipline this project's own Performance section already holds itself
to (compare the eighth optimization pass's own honestly-reported,
smaller-than-expected CSV win) - the small full-pipeline regression in
one metric is real, understood, and an acceptable tradeoff for a
dramatic, unmasked win in the case this phase actually targets (a large
decompressed payload), not swept under the rug.

Every fix verified the same way as every phase before it: full test
suite (347 unit + 241 integration on `--features full`, 211 + 88 on the
default build, two new) unchanged and passing, clippy/fmt clean across
every individually plausible feature combination that touches
`zstd_support` (default, `zstd`, `avro`, `parquet`, `orc`, `xlsx`,
`npy`, `full`) matching each one's own established baseline exactly,
and byte-identical output confirmed via `diff` against a pre-streaming-
but-bugfixed baseline across every committed `.zst` fixture, not just
the new one.

**Auditing the rest of the originally-planned list came seventh, before
writing any more code** - checking each remaining format's actual read
pattern directly (grepping for `fs::read`/`fs::read_to_string`/
`read_to_end` and reading the surrounding function) rather than assuming
every format on the original list still needed work. It didn't:
`columns_from_msgpack`/`columns_from_cbor` already decode one value at a
time straight off a `BufReader`, never buffering the raw byte stream at
all; `columns_from_avro` already reads one block at a time (each
independently size-bounded by the format itself) and its own `--nrows`
check already breaks out of the block loop early, bounding real I/O
already; `columns_from_dbase`/`columns_from_stata` already read
sequentially through a `BufReader` with `read_exact` per record, and
Stata's own `--nrows` check already runs before reading each row. None
of these five needed any change at all - they'd already been written
this way from the start, just never audited against this specific
"stop double-buffering" lens before.

Two genuine gaps turned up in the remaining two, both fixed:

- **SPSS (`columns_from_spss`)** read its header/dictionary via
  `BufReader` correctly, but then called `r.read_to_end(&mut rest)` -
  the entire remainder of the file - before ever decoding a single case
  (row). Fixed by converting `CaseSource`/`BytecodeDecompressor` from
  operating over a borrowed `&'a [u8]` slice to a generic `R: Read`
  stream - safe because neither one ever needs to look backward; both
  are purely forward, single-pass consumers of case data, confirmed by
  reading each one's own `next_slot` logic line by line before making
  the change. `read_slot` (a new small helper) reads exactly one 8-byte
  slot from a real stream, distinguishing a clean end-of-data (`Ok(None)`,
  nothing left to read at all) from a genuine mid-slot truncation (an
  error) - the same "zero bytes before any were read is EOF, zero bytes
  after some were already read is truncation" distinction this project's
  other streaming readers already draw at the line/chunk level, just
  applied here at the level of `Read::read`'s own byte count.
  `columns_from_spss` now hands `CaseSource` the same `BufReader` the
  header was already read from, continuing from wherever that left off,
  instead of a fresh in-memory buffer - and `read_cases`'s own existing
  `if nrows.is_some_and(...) { break; }` check, which already ran before
  pulling the next row's slots, now genuinely stops reading from disk
  once the limit is reached, the same free `--nrows`-bounds-I/O property
  every other phase's own early-break check already picked up once its
  underlying read became lazy.
- **NumPy (`columns_from_npy_reader`)'s plain (non-structured) dtype
  path** read the *entire* array body into one `Vec<u8>` before decoding
  a single element, regardless of `--nrows` - correct for Fortran
  (column-major) order, where a single row's elements are genuinely
  scattered stride-`n_rows` apart through the file, but unnecessary for
  the far more common row-major (`C`) order, where rows are exactly as
  contiguous as a structured dtype's own already-streaming records are.
  Row-major (and 1D, where "order" makes no real difference at all) now
  streams one row at a time via `reader.read_exact`, identical in shape
  to the structured-dtype path a few lines above it; Fortran order with
  more than one column stays a deliberate, disclosed whole-buffer read -
  `reader` isn't guaranteed to support seeking (a `.npz` entry is a
  decompression stream, not a real file), so skipping the unneeded
  trailing rows of each column without reading them isn't available
  here the way it would be for a plain `File`.

Measured on two real files, generated the same way as every other
phase's own real-file measurement:

A 64 MB uncompressed SPSS file (2,000,000 rows, 3 columns), 3 rounds
each: peak footprint 435 MB -> 371 MB (~15%), maxRSS 540 MB -> 471 MB
(~13%) - both confirmed byte-identical via `diff`. No `--nrows`-specific
isolation was needed to see this cleanly, unlike zstd's own phase - SPSS
has no separate "decompress, then re-parse" step for a downstream reader
to mask the win behind; reading cases and building the typed column
accumulator happen in the same single pass.

A 160 MB NumPy file (2,000,000 x 10 row-major `float64` array) showed
the *same* full-pipeline masking phenomenon zstd's own phase already
documented, for the identical reason: the array body (160 MB) is small
relative to the downstream `columns: Vec<Vec<String>>` accumulator
(20,000,000 stringified floats, the same inherent Tier-2 cost every
format pays regardless of how the source bytes were read) that ends up
dominating total process memory either way, so the full pipeline showed
no clean win either direction (maxRSS +8%, peak footprint -1% - both
within the range this kind of measurement noise already produces
elsewhere in this project). Isolating the array-reading phase directly
via `--nrows 1` (which, now that the C-order path is genuinely lazy,
reads only the first row's 80 bytes instead of the whole 160 MB body)
shows the real, unmasked mechanism cleanly: peak footprint 161 MB ->
0.85 MB (~99.5%), maxRSS 162 MB -> 2.0 MB (~99%) - confirmed
byte-identical via `diff` across every committed `.npy`/`.npz` fixture,
not just the new measurement file.

Two new integration tests
(`spss_nrows_stops_reading_before_a_truncated_tail`,
`npy_nrows_stops_reading_before_a_truncated_tail`) lock in the
`--nrows`-bounds-real-I/O behavior the same way as every earlier phase's
own version, adapted to these two binary formats: rather than invalid
UTF-8 appended past a text cutoff, each generates a real file (via
`pyreadstat`/`numpy`, matching this project's own established real-tool
fixture-generation convention) then truncates it well before its own
declared row count is satisfied - a small `--nrows` still succeeds
(only that many rows are ever read), while omitting `--nrows` fails,
on the identical truncated file. Full test suite (347 unit + 243
integration on `--features full`, 211 + 88 on default, two new)
unchanged and passing, clippy/fmt clean across every individually
plausible feature combination (default, `spss`, `npy`, `full`) matching
each one's own established baseline exactly.

**One item from the original list, SAS7BDAT, turned out to belong in
the harder tier below rather than this one, found by reading its own
metadata-parsing logic rather than assumed simple by category.**
`parse_metadata` walks *every* page in the file once to collect
scattered subheaders (a `ROW_SIZE` subheader carrying `rows_per_page` -
needed to correctly bound a later `Mix` page's own trailing row - can
appear on any page in the metadata region, not just the first one), and
`collect_rows` then walks the file a *second* time, from the start
again, now that metadata is fully known, to actually extract rows -
including re-reading data embedded in `Mix` pages the first pass already
visited. This is a genuine two-pass-over-the-whole-file structure, not
a simple sequential scan - converting it to real streaming would mean
either `Seek`-based re-reading (bounding memory to one page at a time
but reading the file twice from disk) or buffering just the `Mix`-page
row data found during the metadata pass, either way a materially bigger
rewrite than anything done in this or the preceding six phases, and
closer in spirit to Parquet's own tail-footer problem than to a plain
`BufReader` swap. Moved to the harder tier below rather than attempted
here.

**SQLite (`columns_from_sqlite`) went eighth**, the first of the
`Seek`-needing tier actually attempted - and it turned out more
tractable than SAS7BDAT's own two-pass problem, not because it needs
less random access, but because it needs a *different kind*: SQLite's
own page-graph structure (a table b-tree's interior pages point to
child pages by number, resolved one at a time as the walk descends)
already makes per-page random access the *natural* way to read it, not
a complication layered on top of an otherwise-sequential format the way
a genuine two-pass rewrite would be. `read_page` replaces `page_slice`
(which used to index directly into a `data: &[u8]` holding the *entire*
database file) with a real `Seek`-then-`read_exact` of exactly one page
off a `fs::File` - the file is opened once, its first 100 bytes read for
the header, and nothing else is ever loaded eagerly.

That alone would only bound *page* memory, not the real target: a full
`SELECT *`-shaped table scan still visits every leaf page eventually, so
without a second change the b-tree walk would just collect every row's
decoded payload into one giant `Vec<(i64, Vec<u8>)>` before profiling
any of it - the identical double-buffering problem every earlier phase
in this section has fixed, just shaped like a tree walk instead of a
byte stream this time. `collect_table_rows` (the recursive b-tree
walker) was restructured to call back per row (`on_row: &mut dyn FnMut(
i64, Vec<u8>) -> Result<()>`) instead of appending into a `Vec`, and
`profile_table` now decodes and folds each row straight into its
per-column accumulators from inside that callback as the walk visits
it - the same "fold into per-column storage as records arrive" shape
`CsvColumnAccumulator` already uses for CSV, just driven by a page-tree
traversal instead of a linear byte stream. `read_schema` (which walks
`sqlite_master`'s own tiny b-tree at a fixed page 1) got the identical
treatment for consistency, though its own table is small enough that
the win there is immaterial - real memory only ever needs to hold one
row's own decoded values, a small handful of small per-column
accumulators, and whatever's currently in the `File`'s own OS-level read
buffer, never the whole database.

`--nrows` gets a large, genuinely new win here, not just the "stops
pulling further bytes" property every earlier phase's own early-break
check already had for free: `collect_table_rows`'s existing `limit`
check already stopped visiting *further pages* once enough rows were
found, even in the old whole-file-buffer version - but since the whole
file was already resident in memory before the b-tree walk ever started
in that version, `--nrows` never bounded a single byte of *disk I/O*
there. Now that a page is only ever read from disk the moment the walk
actually visits it, a small `--nrows` genuinely means only a handful of
pages are ever read at all, regardless of how large the rest of the
database is.

Measured on a real 107 MB SQLite file (2,000,000 rows, 4 columns,
generated via Python's own `sqlite3` module), 3 rounds: full-table-scan
maxRSS 732-763 MB -> 636-650 MB (~13%), peak footprint 507-573 MB ->
510 MB (roughly flat - old's own footprint varied more round to round
here than new's did, consistent with the old version's memory profile
being dominated by one large, variably-timed `fs::read` allocation
rather than many small, steady page-sized ones). Isolating the effect
via `--nrows 1` (which now reads only the first few pages instead of
the whole 107 MB file) shows the real, unmasked mechanism cleanly: peak
footprint 108 MB -> 0.85 MB (~99%), maxRSS 109 MB -> 2.0 MB (~98%).
Output confirmed byte-identical via `diff`, and the complete existing
SQLite test suite - overflow-page reassembly, a table-level `PRIMARY
KEY` rowid alias, a `WITHOUT ROWID` table's disclosed placeholder, a
zero-row table, multi-table output with a real type-affinity violation,
UUID/Email/IPv4/date recognition - passed unchanged against the new
`Seek`-based implementation with zero test changes needed, strong
evidence on its own that the rewrite preserved every existing behavior
exactly. Clippy/fmt clean across the default, `sqlite`, and `full`
builds, each matching its own established baseline.

**Auditing ORC came ninth, before writing any more code** - the same
"check the actual read pattern before assuming it needs work" discipline
the seventh phase's audit already used for MessagePack/CBOR/Avro/dBase/
Stata. It didn't need any: `columns_from_orc` already reads its
postscript and footer via targeted `Seek`+`read_exact` calls from the
tail of the file, and - the part that actually matters for a full table
scan - walks stripes one at a time, seeking to each stripe's own file
offset and reading only that stripe's own declared byte range, never the
whole file. This was true from the day ORC support was first hand-
rolled, not something this pass changed - the format's own "postscript
at the tail, footer just before it, stripes as independent byte ranges
elsewhere in the file" layout made a whole-file read simply unnecessary
to begin with, the same way MessagePack/CBOR's own streaming decode
never needed one either.

**`ZipArchive` (shared by `.xlsx`/`.ods`/`.xlsb`/`.npz`, per this file's
own Dependency footprint section) went tenth**, and turned out to share
SQLite's own "already naturally random-access, just needs its I/O made
lazy" shape rather than needing a genuine rewrite: a zip's own central
directory already exists specifically so a reader can jump straight to
any entry's own data without scanning the whole archive first - `open`
used to defeat that by reading the *entire* compressed archive into one
`data: Vec<u8>` regardless, then slicing into it later. `open` now reads
only two genuinely small, bounded things: the end-of-central-directory
record's own search window (at most 22 + 65,535 trailing bytes, per the
format's own comment-length limit - never the whole file) via a `Seek`
to the tail, and the central directory itself (proportional to entry
*count*, never entry *content*) via a `Seek` to wherever it lives. Every
entry's own compressed bytes are now read fresh, on demand, only when
`read(name)` is actually called for that entry - a `Seek` to its local
header, then exactly its own declared `compressed_size` bytes, instead
of a slice into an already-fully-resident whole-archive buffer.
`read`'s own signature had to move from `&self` to `&mut self` (seeking
a shared `File` handle needs a mutable borrow the same as any other
`Read`/`Seek` call), which every call site across `xlsx_support`'s
three OOXML/BIFF8/ODF readers and `npy_support`'s `.npz` reader picked
up as a one-line `let mut` change - none of them ever held a live borrow
of the archive across a `read` call, so this needed no other structural
change anywhere.

One real, disclosed boundary this phase does *not* close: each entry's
own DEFLATE-compressed bytes are still decompressed all at once via the
existing whole-buffer `inflate`, not streamed the way gzip's own
`GzipStreamSink` (Phase 4 above) streams its output - so a single
*enormous* sheet or array inside an otherwise-modest archive still needs
its own fully-decompressed size in memory for the moment it's being
read. The win here is specifically in no longer holding *every other
entry's* compressed bytes resident for the archive's entire lifetime,
which is the more common real shape (an `.npz` with many named arrays,
each read and released in turn) - true per-entry streaming decompression
would be a further, separate phase, on the same "confidently scoped
today, further work disclosed rather than assumed" footing every other
partial win in this section already stands on.

Measured on a real 74 MB `.npz` archive (5 arrays, ~15 MB of random
`float64` data each, DEFLATE-compressed via `numpy.savez_compressed` -
random data compresses poorly, so the compressed archive stays close to
the raw 75 MB, a realistic stand-in for "many sizable entries" rather
than a best-case number), 3 rounds: peak footprint 347 MB -> 262 MB
(~24%), maxRSS 397-457 MB -> 321-344 MB (~19-25%) - both consistent
across rounds, unlike some earlier phases' own noisier full-pipeline
measurements, since every array here is read and profiled through the
identical code path with nothing else competing for the "biggest single
consumer of memory" role. Output confirmed byte-identical via `diff`.
The complete existing `.xlsx`/`.xlsb`/`.ods`/`.npz` test suite - real
multi-sheet workbooks, native date-cell resolution, a genuinely large
ODS repeated-empty-row block (a real stress test of this exact reader's
own seek-heavy access pattern), per-array `.npz` isolation, and the
direct `zip_archive_reads_and_verifies_real_xlsx_entries` cross-check
against real fixture CRC32/size values - passed unchanged with zero test
modifications needed. Clippy/fmt clean across the default, `xlsx`,
`npy`, and `full` builds, each matching its own established baseline.

**Parquet went eleventh**, and turned out to need a meaningfully smaller
change than its own decode logic's size would suggest - the payoff of
this reader's own careful, phase-by-phase construction (see the
Dependency footprint section's own multi-phase writeup): every internal
decode function already treated `data_page_offset`/`dictionary_page_offset`
as nothing more than "where to start reading pages from *this buffer*",
never assuming anything about what else the buffer might contain or how
large it is relative to the whole file. That meant the fix didn't need
to touch `decode_column_chunk_triples`, the RLE/dictionary/delta
decoders, or the nested Struct/List/Map reconstruction at all - only
*what buffer, and what offsets, `profile_parquet_file`'s own row-group
loop hands them*.

`open_and_read_footer` replaces `read_footer`'s own whole-file
`fs::read` for the production entry point (kept, unchanged, for this
module's own test suite, which wants a full resident buffer for its
oracle comparisons) with a `Seek`-based read of just the trailing magic/
footer-length/footer bytes - the same bounded "read only the tail"
shape Parquet's own footer-last layout was already designed around.
`row_group_byte_range` computes the min/max byte span a row group's own
column chunks actually occupy (each chunk's own start - its dictionary
page offset if it has one, else its data page offset - plus its own
`total_compressed_size`, which already covers every page in that
chunk); `read_row_group_bytes` then does exactly one `Seek`+`read_exact`
of that span into a small, row-group-sized buffer, and
`shift_row_group_offsets` returns a cloned `RowGroup` with every
column's own offsets rebased to be relative to that buffer's own start
instead of the whole file's. The existing decode functions run
completely unmodified against this smaller buffer and its adjusted
offsets - correct for exactly the reason above, and proven so by the
complete existing Parquet test suite (19 fixtures, every compression
codec, every encoding, nested Struct/List/Map reconstruction, the real-
world NYC taxi/`parquet-testing` corpus tests) passing unchanged with
zero test modifications needed, since they all still exercise the same
underlying decoders through `read_footer`'s own unchanged whole-buffer
path.

`--nrows` picked up the identical "stops touching further data" property
the flat path already had, extended to the nested path too: both now
check the row/value limit *before* reading the next row group's own
bytes from disk, not just before decoding the *next row* once a row
group's bytes are already resident - a genuinely new bound for the
nested path (which previously read and fully decoded an entire row
group's worth of rows before its own per-row limit check ever ran), and
one that scales with however many row groups a real, large Parquet file
actually has (a NYC-taxi-shaped file can easily have dozens).

Real-world testing (not just the existing fixture suite) proved the
one part of this rewrite with no existing single-row-group fixture to
exercise it: whether `row_group_byte_range`'s min/max-across-columns
computation is actually correct once there's more than one row group to
get wrong relative to another. Two real, `pyarrow`-generated multi-
row-group files (10 row groups each, one flat 3-column/50,000-row
schema, one nested struct+list/20,000-row schema, `row_group_size` set
explicitly low specifically to force multiple groups from a modest row
count) both produced byte-identical output to the pre-change binary,
including with `--nrows` set to a value that spans a row-group boundary
mid-group - proving the per-row-group early-stop and the byte-range
computation both hold up across a real multi-group file, not just the
single-row-group shape every committed fixture happens to have.

Measured on a real 55 MB Parquet file (3,000,000 rows, 4 columns, 30
row groups via `pyarrow`), 3 rounds: full-scan peak footprint 691-710 MB
-> 630-636 MB (~10%), maxRSS roughly flat (792-877 MB -> 772-803 MB,
noisy either direction - the same downstream-column-storage masking
effect zstd's/NumPy's own full-pipeline measurements already
documented, here with 30 row groups' worth of accumulated column data
dominating regardless of how each row group's own bytes were read).
Isolating a single row group's own read via `--nrows 1` shows the real,
unmasked mechanism cleanly: peak footprint 97-100 MB -> 35-42 MB
(~60%), maxRSS 103-110 MB -> 46-52 MB (~53%). Both confirmed byte-
identical via `diff`. Clippy/fmt clean across the default, `parquet`,
and `full` builds, each matching its own established baseline.

**Arrow IPC went twelfth, and confirmed the prediction from Parquet's
own phase**: it really was the most similar remaining problem to
Parquet's, right down to the fix needing even less structural change.
Both share the same "footer/schema first, scattered per-batch buffers
after" layout - a file footer lists every `RecordBatch`/`DictionaryBatch`
as a `Block { offset, metaDataLength, bodyLength }`, FlatBuffers' own
direct equivalent of Parquet's Thrift-encoded row-group column-chunk
offsets. The one thing that made this conversion *simpler* than
Parquet's own: every buffer-region offset *inside* a decoded message
(`ArrowBufferRegion.offset` in `read_ipc_buffer`) was already relative
to that message's own body slice, never to the whole file - unlike
Parquet's page offsets, which needed an explicit rebase
(`shift_row_group_offsets`) once a smaller buffer replaced the whole
file, an Arrow IPC block's own bytes can be read via `Seek` straight
into a fresh buffer and handed to the *completely unmodified*
`read_message_at`/`decode_record_batch_columns` with a plain literal
`0` in place of the block's own absolute file offset - no metadata
cloning or offset arithmetic needed at all.

`parse_footer_table` is the shared FlatBuffers-`Footer`-table parser
factored out of the old `read_footer` (kept, unchanged, as the
whole-buffer form this module's own test suite still uses for its
oracle comparisons) - once footer bytes are in hand, every `fb_*`
accessor already addresses positions relative to *that* buffer alone,
so the same parsing logic serves both `read_footer`'s slice and
`open_and_read_footer`'s freshly-`Seek`-read one unchanged.
`read_block_bytes` reads one block's own `metaDataLength + bodyLength`
span; `resolve_dictionaries_streaming`/`read_arrow_ipc_file_columns_
streaming` are the production, `Seek`-based siblings of
`read_arrow_ipc_footer_and_dicts`/`read_arrow_ipc_file_columns` (both
kept, unchanged, since the former is still needed by the latter's own
`#[cfg(test)]`-only row-oriented sibling, `read_arrow_ipc_file_rows`).

`--nrows` picked up the identical per-block early-stop Parquet's own
nested path just gained: checked *before* reading the next record
batch's own bytes from disk, not just before keeping its rows once
already decoded - genuinely bounding how many of a file's batches ever
get touched, the same "row-group"-shaped granularity Parquet's own
phase established, just called a "batch" here.

Verified the same way Parquet's own multi-row-group gap was closed:
every committed `.arrow` fixture happens to have exactly one
`RecordBatch`, so a real, `pyarrow`-generated 10-batch file (written via
repeated `writer.write_batch` calls) was used to prove the block-reading
loop and the `--nrows`-spanning-a-batch-boundary case both hold up
correctly - byte-identical to the pre-change binary in both the whole-
file and `--nrows`-truncated cases. All 24 existing `arrow_ipc_support`
unit tests (dictionary encoding with/without nulls, LZ4/Zstd-compressed
batches including the multi-block-LZ4 cross-block-back-reference
regression test, the Streaming format, Union/RunEndEncoded/View types,
Duration/Interval/Time) and all 4 integration tests passed unchanged
with zero test modifications needed, since they all still exercise the
same underlying decoders through the unchanged whole-buffer path.

Measured on a real 175 MB Arrow IPC file (3,000,000 rows, 4 columns, 30
record batches via `pyarrow`), 3 rounds: full-scan maxRSS 958-985 MB ->
818-822 MB (~15%), peak footprint 820-846 MB -> 646-671 MB (~20%) - a
real, visible win even in the full-scan case here, less masked by
downstream column storage than Parquet's own equivalent measurement
was, plausibly because Arrow IPC's uncompressed columnar body needs
less CPU/allocation overhead to decode than Parquet's RLE/dictionary
encodings do, leaving relatively more of total memory attributable to
the *input* buffer this phase actually shrank. Isolating a single
batch's own read via `--nrows 1` shows an even larger effect than
Parquet's own isolated case: maxRSS 737-745 MB -> 36-45 MB (~94%), peak
footprint 629-630 MB -> ~31 MB (~95%). Both confirmed byte-identical via
`diff`. Clippy/fmt clean across the default, `parquet` (the shared
feature gate both Parquet and Arrow IPC build under), and `full` builds,
each matching its own established baseline.

**SAS7BDAT went thirteenth, and turned out considerably more tractable
than its own "genuine two-pass structure" framing (see this section's
own sixth-phase entry above) initially suggested** - re-reading
`parse_metadata`/`collect_rows` specifically to check *why* two passes
were needed, rather than assuming that automatically meant random
access, found the real shape: both walk `0..header.page_count` in
strictly increasing order with no backward jumps at all. A subheader
pointer is always an offset *local to the page it's found on* - never a
reference to some other page number the way SQLite's own b-tree child
pointers are - so neither pass ever needs anything but a plain forward
`Seek` to the next page. The "two-pass" part is real (metadata scattered
anywhere in the file has to be fully collected - specifically
`rows_per_page` from the ROW_SIZE subheader - before a second pass can
correctly bound a `Mix` page's own trailing row count) and stays exactly
as real as before, but it turned out to be a separate concern from
*memory* entirely: two sequential forward-only page scans, one page
resident at a time, are no harder to stream than the earlier single-pass
formats already converted - the file just gets read from disk twice
instead of once, a real, disclosed I/O-time tradeoff traded for a real
memory bound, not a compromise on correctness.

`read_page` replaces `page_slice` with the identical `Seek`+`read_exact`
shape `sqlite_support`'s own version already established; `parse_metadata`/
`collect_rows` both changed from taking `data: &[u8]` to `file: &mut
fs::File`, with their one internal `page_slice(data, ...)` call site each
becoming `read_page(file, ...)` - no other structural change needed in
either function, since both already built their own output (a `Metadata`
struct, a `Vec<Vec<u8>>` of raw rows) incrementally per page rather than
needing the whole file's pages simultaneously. `columns_from_sas7bdat`
now reads only a small, fixed-size (512-byte, generously covering the
format's own largest possible header layout) prefix up front via
`Read::take` rather than a fixed-size `read_exact` - specifically so a
genuinely too-small file still reaches `read_header`'s own existing
"file too small for a SAS7BDAT header" check with whatever short prefix
it actually got, instead of failing on a generic I/O error first from a
`read_exact` that couldn't fill a fixed buffer.

**No quantitative real-file measurement was possible for this phase -
disclosed honestly rather than skipped without comment.** Every other
phase in this section measured a real, large file; SAS7BDAT is the one
format in this entire project with no tool available anywhere in this
environment that can *write* one at all (confirmed again here, not just
assumed from the earlier hand-roll's own finding) - `pyreadstat`, the
library used to generate every other statistical-format fixture in this
project, only reads SAS7BDAT, never writes it. Verification here is
correctness-only: the complete existing test suite (213 unit + 127
integration tests against the clean baseline, including the direct
`sas7bdat_reader_matches_the_sas7bdat_crate_output_exactly` oracle
comparison and the one real vendored fixture this format has,
`sas7bdat_people_nonascii.sas7bdat`) passed unchanged with zero test
modifications, and a controlled old-vs-new binary comparison against
both real fixtures plus a deliberately truncated copy (to exercise
`read_page`'s own new "out of range" error path) produced byte-identical
output in every successful case and the same actionable error - modulo
a cosmetically different `Caused by:` chain from `read_exact`'s own I/O
error type, the identical harmless difference SQLite's own phase already
disclosed - in the truncated one. The structural argument stands on the
same footing as every other phase's own real-file evidence: peak memory
now scales with one page (typically a few KB to tens of KB) rather than
whole file size, for a format whose page-forward-only access pattern
makes this the same class of guarantee SQLite's own measured phase
already proved out, just not independently re-confirmed at scale here
for lack of a file to scale to. Clippy/fmt clean across the default,
`sas7bdat`, and `full` builds, each matching its own established
baseline.

**Old-style `.xls` (OLE2/CFB) went fourteenth, and turned out more
tractable than its own "genuinely non-sequential chain-walk" framing
(this section's own prior write-up, above) initially suggested** -
re-reading `CfbFile`'s own `read_chain`/`read_mini_chain` plus
`columns_from_xls`'s call site specifically to check whether that
framing actually held, rather than trusting the earlier assessment,
found a real, safe, tractable path: `read_chain`'s per-sector FAT
lookups genuinely can jump to any sector (unlike every other phase
converted so far, SAS7BDAT included, which all turned out to be
forward-only or independently-addressable-chunk access patterns), but
*this* format's own actual usage never needed the chain-walk itself to
become lazy at all - it only ever needed to stop reading the *whole
file* into one resident `Vec<u8>` up front, alongside the metadata/
directory/mini-stream structures that same buffer's own bytes get
copied out of during `open()`. `read_chain`/`open`/`read_stream` moved
from indexing a resident `data: &[u8]` to a `Seek`+`read_exact` per
sector off a real `fs::File` (`CfbFile.file`), the identical shape
`sqlite_support::read_page`/`sas7bdat_support::read_page` already
established for their own page-by-page reads - `read_mini_chain` needed
no equivalent change, since it only ever slices the already-resident
`mini_stream` (itself populated via one `read_chain` call during
`open()`, not re-read per stream). `has_stream` (used only by
`sniff_format`'s own content-detection dispatch) stayed `&self`
throughout, since it never touches sector data at all - only
`read_chain`/`read_stream`/`open`'s own three internal call sites needed
`&mut self`.

**The real, honest, disclosed scope of this fix is "stop double-
buffering the whole file alongside the separately-extracted Workbook
stream," not full BIFF8-record-level streaming** - the same class of
fix as the very first CSV/gzip Tier-1 conversions at the top of this
section, confirmed directly by re-reading `columns_from_xls`: it calls
`cfb.read_stream("Workbook").or_else(|_| cfb.read_stream("Book"))`
exactly once into a fully-materialized `stream: Vec<u8>`, after which
`cfb` (and the underlying file) is never touched again - every
subsequent parse (`xls_parse_workbook_globals`, per-sheet
`xls_parse_sheet`) operates on random byte-position slices *within*
that one already-resident stream, because BOUNDSHEET8 records address
sheet data by absolute byte position scattered throughout it. That
stream has to stay fully materialized regardless of how it's read off
disk, so this phase's real win is eliminating the redundant whole-file
buffer that used to sit alongside it, not eliminating the Workbook
stream's own memory cost.

Measured on a real 17.5 MB `.xls` file (65,000 rows, 10 columns -
LibreOffice's own "MS Excel 97" export filter converting a
`openpyxl`-generated `.xlsx`, the same real-conversion provenance every
other `.xls` fixture in this project already has, since no tool in this
environment can write a genuine `.xls` file directly), 1 round each (a
small, tight comparison window - see below for why a larger round count
wasn't needed here): full-scan maxRSS 180 MB -> 138 MB (~23%), peak
footprint 155 MB -> 117 MB (~25%). Isolating via `--nrows 1` shows
essentially the *same* reduction rather than a larger, unmasked one the
way every `Seek`-tier phase before this one showed (maxRSS 172 MB ->
128 MB, ~26%; peak footprint 152 MB -> 117 MB, ~23%) - direct,
consistent confirmation of the "stop double-buffering" framing above:
since the Workbook stream itself is always fully read regardless of
`--nrows`, there's no further row-level win left to unmask the way
there was for SQLite/Parquet/Arrow IPC's own genuinely page/row-group/
batch-bounded reads. Output confirmed byte-identical via `diff` in both
cases. Full test suite (348 unit tests on `--features full`, including
the existing `cfb_reader_extracts_the_real_workbook_stream` byte-exact
CFB test, unchanged and passing with zero test modifications needed)
and 308 integration tests verified against a clean baseline (see this
project's own concurrent-editing note elsewhere in this file - a
duplicate test name in another in-progress session's own edits to
`tests/integration.rs` blocked a direct `cargo test` run, worked around
by temporarily swapping in the last-committed `tests/integration.rs`
for verification, then restoring the working copy exactly). Clippy/fmt
clean across the default, `xlsx`, and `full` builds, each matching its
own already-established baseline (default=1, xlsx=4, full=5) exactly -
zero new warnings introduced.

With the `.xls` phase, every format on the original streaming roadmap
(Tier 1: stop double-buffering a whole-file read alongside its own parsed
structure) has now been converted or audited-and-found-already-streaming.
Two items remained explicitly deferred at that point: per-entry streaming
decompression inside `ZipArchive::read`, and the much bigger Tier 2 win -
making `suggest_ideal_type` itself incremental, so peak memory could drop
*below* one column's worth of values, not just stop double-buffering it.
The user picked Tier 2 next.

**`suggest_ideal_type` went incremental (Tier 2) in two phases - the
accumulator engine itself, then wiring exactly one reader (CSV) through
it - deliberately not both readers and engine at once**, given this is,
by this file's own account, the single most heavily tested,
adversarially-fuzzed, real-world-corpus-validated function in the entire
codebase (53 references, 50 of them direct test call sites).

**Phase A: `IdealTypeAccumulator`.** Every one of `suggest_ideal_type`'s
~30 checks turned out to reduce to one of three shapes, all commutative/
associative and therefore safe to compute one value at a time with
results identical to the original whole-slice version regardless of
what order values arrive in: an AND across every value of a stateless
per-value predicate (the 23 precise-grammar checks, bool-word, and the
34+4 date/time candidate formats - one running `bool` per check, ANDed
on `push`, with a skip-forever-once-false early exit that reproduces
`.all()`'s own short-circuit cost exactly - a check that fails on value 0
still costs O(1) for the whole column, same as before); an OR across
every value (`has_leading_zero`); and a handful of genuinely stateful
mini-accumulators - the category/enum `HashSet` (already written inline
in exactly this "insert incrementally, bail past a 50-cap" shape, just
never fed one value at a time before), the hash-digest-kind "first value
sets a candidate, every later value must equal it" check, and the i64/f64
numeric branch's own flags (`any_percent`/`any_nonfinite`/
`any_precision_loss`, all computed off one shared `normalize_numeric_str`
call per value regardless of which type ultimately wins). One real
optimization fell out for free: the old `first_parses_numeric` gate
(skip building two full-length `Vec`s if `values.first()` doesn't parse
as f64) turned out to be provably redundant, not just fast - if the
first value fails f64, it necessarily fails i64 too, so the branch would
fail via `.all()` anyway - so the incremental version needs no
equivalent gate at all.

`suggest_ideal_type` itself became a thin wrapper (`let mut acc =
IdealTypeAccumulator::new(); for v in values { acc.push(v); }
acc.finish(current)`) - this is the safety-critical move: the public
signature and all 50 existing direct tests keep exercising the exact
same entry point, so there's no second, divergent implementation to
drift out of sync. Verified four ways before trusting it: the complete
existing test suite (347 unit tests on `--features full`, 211 default,
zero modifications needed) passing unchanged; a temporary, development-
only fuzz-equivalence test (not committed) that reimplemented the old
whole-slice logic under a different name and compared it against the
new accumulator across 200,000 randomly generated columns spanning
eight different value shapes (random ASCII/unicode, digit strings,
formatted floats, UUID-like values, near-miss UUIDs, dates, leading-zero
codes) crossed with four different `current` strings - zero mismatches;
a byte-identical `--output-format json` `diff` against the pre-change
binary across the *entire* committed fixture corpus (359 files, every
format this project reads, not just CSV/JSON) - zero mismatches; and
clippy/fmt clean across default/`full`, matching established baselines
exactly (`matching_date_format`/`matching_time_format` picked up
`#[allow(dead_code)]` - kept for their own direct unit tests, but no
longer called from `suggest_ideal_type`, which now tracks the same
34+4 candidate formats as running per-format booleans instead of
re-scanning the whole slice per candidate).

**Phase B: wiring CSV through it.** Scope deliberately narrowed to CSV
alone, matching every earlier phase's own "one format, fully verified,
then stop" discipline - Excel, fixed-width, NumPy, dBase, Stata,
SAS7BDAT, SPSS, ORC (all `profile_column`-based) and every JSON-shaped
nested format (all `profile_json_path`-based) are explicitly not
touched here; `ColumnInput`/`profile_column` themselves are untouched,
still used unchanged by every other reader. A new `NaiveTypeAccumulator`
(a 3-flag bool/i64/f64 incremental mirror of `naive_current_type`, used
only by CSV) and `CsvColumnState` (bundling an `IdealTypeAccumulator`, a
`NaiveTypeAccumulator`, a running non-null count, and an `n_samples`-
capped `samples` list) replace `CsvColumnAccumulator`'s old
`col_values: Vec<Vec<String>>` - each qualifying field is folded
straight into its column's `CsvColumnState` as `csv_feed_chunk`
recognizes it (sample collection first, since it needs to clone before
the value is borrowed into the two type accumulators; the same linear-
scan-dedup-capped-at-`n_samples` shape `profile_column`'s own sample
loop already uses), rather than ever being pushed onto a `Vec<String>`
that lives for the rest of the read. `columns_from_csv` now returns
`Vec<ColumnProfile>` directly via `CsvColumnState::into_profile`
(replicating `profile_column`'s exact remaining logic - missing_pct,
the empty-column special case, the missing-values note suffix) -
bypassing `ColumnInput`/`profile_column` entirely for CSV, so no other
reader's code path is touched at all.

This is the first phase in this whole section where the *full, whole-
file* measurement is the clean, unmasked number - every earlier
Seek-tier phase's own full-scan measurement was partly or fully masked
by exactly this downstream per-column storage cost (documented
repeatedly throughout this section as "the real constraint"), so this
phase's numbers are, structurally, what all of those were always
waiting on. Measured on two real files: a 180 MB, 500,000-row CSV with
a deliberately extreme 300-character free-text column (id/uuid/
description/amount/category) - full-scan maxRSS 346 MB -> 3.5 MB
(~99%), peak footprint 282 MB -> 2.4 MB (~99%), consistent across 3
repeated rounds (342-324 MB -> 3.3-3.7 MB each round); and a more
realistic 318 MB, 2,000,000-row file (id/name/email/amount/free-text,
matching Tier 1's own original CSV-phase fixture shape) - maxRSS 856 MB
-> 3.9 MB (~99.5%), peak footprint 824 MB -> 2.8 MB (~99.7%). The
realistic file's reduction is just as dramatic as the deliberately
extreme one because every column in it - not just the free-text one -
is naturally high-cardinality (sequential ids, per-row unique emails,
word-combination free text), so under Tier 1 every single column still
paid for one heap-allocated `String` per row regardless of content;
Tier 2 removes all of that for CSV, not just the column that happens to
look obviously unbounded. Output confirmed byte-identical via `diff` in
both cases, and separately across every `--samples`/`--nrows`
combination tested (1/3/5/10 samples, with and without `--nrows 5`) on
`type_detection.csv`, plus every committed `.csv` fixture at two
different `--samples` settings (48 files x 2 - zero mismatches).
Full test suite (347 unit + 308 integration against a clean baseline,
two unit tests updated - `raw_values` assertions became `sample_values`
ones, since `ColumnInput` is no longer part of CSV's own pipeline -
zero other changes needed) and clippy/fmt clean across default/`full`,
matching established baselines exactly.

**Fixed-width text went second, right after CSV** - matching the exact
order Tier 1 already used for these two formats, since they share the
same shape (no quoting, one row per line) that made CSV's own conversion
tractable. `ColumnAccumulatorState` (renamed from `CsvColumnAccumulator`'s
former `CsvColumnState` - nothing about it was ever CSV-specific, so
this is a straight rename plus a doc-comment update, not a rewrite) is
now genuinely shared: `columns_from_fixed_width` folds each qualifying
field straight into it exactly the way `CsvColumnAccumulator::accept`
already does, replacing its own old `Vec<Vec<Option<String>>>` (every
value held resident for the whole read, then flattened into
`ColumnInput.raw_values`) and bypassing `ColumnInput`/`profile_column`
the same way CSV's own phase did. `naive_current_type` - no longer
called by CSV or fixed-width, both now using the incremental
`NaiveTypeAccumulator` instead - picked up `#[allow(dead_code)]`, since
it's genuinely unused in the bare default build but still the
whole-slice current-type source for `weblog_support`/`syslog_support`
and the hand-rolled `.xls` reader, none of which are compiled into that
build.

Measured on a real 180 MB, 500,000-row fixed-width file (id/name/email/
a 300-character free-text description column, matching the same shape
used to measure CSV's own phase): maxRSS 309-324 MB -> 2.6 MB (~99%),
peak footprint 249-257 MB -> 1.5 MB (~99%), consistent across 3 rounds.
Output confirmed byte-identical via `diff` against the pre-change
binary across the entire 359-file fixture corpus (every format, not
just fixed-width), and separately across every committed `.fwf`
fixture at every combination of 3 `--samples` settings and with/without
`--nrows 2` (54 combinations, using each fixture's own already-
established `--widths` from its existing tests) - zero mismatches.
Full test suite (347 unit + 360 integration, zero test modifications
needed this time - fixed-width had no direct unit tests calling
`columns_from_fixed_width` the way CSV's two did) and clippy/fmt clean
across default/`full`, matching established baselines exactly.

**dBase went third**, picked next because its own read pattern is the
closest remaining match to CSV/fixed-width's shape (sequential
`read_exact` per record, no random access) among the readers still
using `ColumnInput`/`profile_column` - considerably more tractable than
Excel's own `SheetGrid`, which already fully materializes every cell of
a sheet into a sparse `data_rows` structure *before* `into_column_inputs`
ever runs (a real, deliberate, already-optimized design replacing an
even more wasteful dense grid - see that struct's own doc comment) -
converting that further would mean restructuring all four spreadsheet
parsers' own cell-extraction loops to fold rows in as they're read
rather than collecting every cell first, a materially bigger, separately
-scoped undertaking left for its own future phase rather than attempted
here.

One real design wrinkle `ColumnAccumulatorState` didn't originally
handle: dBase's `current_type` comes from the file's own declared field
type (`field_type_label`), never inferred from values the way CSV/
fixed-width's `NaiveTypeAccumulator` does - the same "declared type is a
hint, not the truth" split this project's design philosophy already
documents for this exact field. `into_profile` (the CSV/fixed-width
entry point) and a new sibling, `into_profile_with_declared_type` (for a
reader that already knows its own current_type), now both delegate to a
shared `finish_profile` - the incremental `NaiveTypeAccumulator` still
runs during `push` regardless of which entry point a reader will
eventually call, since there's no way to know in advance, but its
result is simply never consulted for a declared-type reader like dBase.
`columns_from_dbase` also has an existing, deliberate behavior worth
preserving exactly: every non-deleted record is always fully read and
decoded regardless of `nrows` (so a malformed record past the cutoff
still surfaces as an error, unchanged from before) - only whether a
decoded value gets *accumulated* is now bounded by `nrows`, a "decode
always, keep conditionally" split that preserves this exact error-
surfacing behavior while still capping what the accumulators ever hold.

Measured on a real 52 MB, 200,000-row `.dbf` file (id/name/email/a
200-character free-text column, generated via the `dbf` Python package
per this project's own established fixture-generation convention):
maxRSS 94-101 MB -> ~2.1-2.2 MB (~98%), peak footprint 77-78 MB ->
0.87-1.0 MB (~98.7%), consistent across 3 rounds. Output confirmed
byte-identical via `diff` against the pre-change binary across the
entire 359-file fixture corpus, and separately across every committed
`.dbf` fixture at every combination of 3 `--samples` settings and
with/without `--nrows 2` (54 combinations) - zero mismatches. Full test
suite (347 unit + 360 integration, zero test modifications needed,
including the direct `dbase_reader_matches_the_dbase_crate_output_
exactly` oracle test passing unchanged) and clippy/fmt clean across
default/`dbase`/`full`, matching established baselines exactly.

**Stata went fourth**, and turned out to be the simplest conversion of
the four so far: its own read loop already checked `nrows` *before*
reading each observation (`if nrows.is_some_and(|limit| total >= limit)
{ break; }`), so - unlike dBase - there was no "decode always,
accumulate conditionally" split to preserve; `--nrows` already bounded
real I/O here, and continues to unchanged. `current_type` again comes
from the file's own declared variable type (`type_label`), so this
reuses `into_profile_with_declared_type`/`finish_profile` exactly as
dBase's own phase already established, needing no further additions to
`ColumnAccumulatorState` itself - the second consumer of that split is
what confirms it was worth generalizing rather than writing a
dBase-only method.

Measured on a real 32 MB, 200,000-row `.dta` file (id/amount/a
150-character free-text description column, generated via `pandas`'
`to_stata` at release 118, since this project's own tooling has no
native Stata writer): maxRSS 76-83 MB -> ~2.1 MB (~97%), peak footprint
59-64 MB -> ~0.95-1.0 MB (~98.4%), consistent across 3 rounds. Output
confirmed byte-identical via `diff` against the pre-change binary
across the entire 359-file fixture corpus, and separately across every
committed `.dta` fixture at every combination of 3 `--samples` settings
and with/without `--nrows 2` (30 combinations) - zero mismatches. Full
test suite (347 unit + 360 integration, including the direct `stata_
reader_matches_the_dta_crate_output_exactly` oracle test, zero
modifications needed) and clippy/fmt clean across default/`stata`/
`full`, matching established baselines exactly.

**SPSS went fifth.** Its own `read_cases` already streamed case data off
the same `BufReader` the header/dictionary were read from (a Tier 1 win
from an earlier phase), but still built and returned a full
`Vec<Vec<Option<String>>>` before `columns_from_spss` ever touched it -
`read_cases` now returns `(Vec<ColumnAccumulatorState>, usize)` instead,
folding each decoded, non-missing value straight into its column's
accumulator as `nominal_case_size`-wide rows are decoded, the identical
bypass pattern the four prior conversions established. `current_type`
for SPSS is neither inferred from values nor a per-field label read off
the file - it's a fixed `"f64"`/`"String"` chosen by the variable's own
`VarType` - so this is the *second* genuinely different shape
`into_profile_with_declared_type` had to accommodate, and needed no
further changes to accept it: a hardcoded string is just as valid a
"declared type" as dBase's field-type byte or Stata's variable-type
label. One real, if minor, lint surfaced while writing this phase's own
doc comment: a line starting with `- ` immediately after unrelated
existing prose was misread by `clippy::doc_lazy_continuation` as an
unindented list continuation (the same lint class - `doc_lazy_
continuation` - this project's earlier `IdealTypeAccumulator` doc
comment already hit once during the CSV/fixed-width phase) - reworded
rather than suppressed, since the sentence didn't need the dash at all.

Measured on a real 34 MB, 200,000-row `.sav` file (id/amount/a
150-character free-text description column, via `pyreadstat`'s
`write_sav`): maxRSS 80-87 MB -> ~2.4 MB (~97%), peak footprint 58-63 MB
-> ~1.2 MB (~98%), consistent across 3 rounds. Output confirmed
byte-identical via `diff` against the pre-change binary across the
entire 359-file fixture corpus, and separately across every committed
`.sav` fixture (both bytecode-compressed and uncompressed variants,
exercising both `CaseSource` branches) at every combination of 3
`--samples` settings and with/without `--nrows 2` (48 combinations) -
zero mismatches. Full test suite (347 unit + 360 integration, including
both `spss_reader_matches_the_ambers_crate_output_exactly` and
`spss_reader_agrees_with_the_ambers_crate_on_malformed_input`, zero
modifications needed) and clippy/fmt clean across default/`spss`/
`full`, matching established baselines exactly.

**NumPy went sixth.** `columns_from_npy_reader` already streamed its row
data lazily off the underlying reader (a Tier 1 win from an earlier
phase - one row's worth of bytes read at a time in the structured/
row-major cases, with a disclosed whole-buffer exception for Fortran-
order multi-column arrays, see that phase's own writeup above), but
still collected every decoded value into a plain `Vec<Vec<String>>`
before handing each column to `ColumnInput`/`profile_column`. That
`Vec<Vec<String>>` is now `Vec<ColumnAccumulatorState>`, filled the
identical way for all three of the reader's existing branches
(structured/record, row-major C-order, and the Fortran-order fallback) -
`column.push(value, n_samples)` in place of `column.push(value)`, one
line changed per branch, with no other restructuring needed since the
per-row loop shape was already exactly right. `current_type` for NumPy
comes from the array's own declared dtype (`npy_type_label`), a third
distinct flavor of the same "declared type is a hint" split dBase's
field-type byte and Stata's variable-type label already established -
`into_profile_with_declared_type` needed no changes to accept it,
further confirming the abstraction's generality. `total` for
`finish_profile` is `rows_to_read` directly (every one of NumPy's three
branches pushes exactly one value per row read, with no format-level
concept of a missing/null element at all, so `total_non_null` always
equals `total` here).

Measured on a real 163 MB, 200,000-row structured `.npy` file (id/name/
email/amount/a 150-character free-text description field, generated via
`numpy.save`): maxRSS 91-98 MB -> ~2.0 MB (~98%), peak footprint
69-72 MB -> ~1.1-1.2 MB (~98%), consistent across 3 rounds. Output
confirmed byte-identical via `diff` against the pre-change binary
across the entire 359-file fixture corpus, and separately across every
committed `.npy`/`.npz` fixture (plain 1D, structured, big-endian,
sub-array fields, Fortran-order, and the per-array-isolation `.npz`
fixture) at every combination of 3 `--samples` settings and with/without
`--nrows 2` (78 combinations) - zero mismatches. Full test suite (347
unit + 360 integration, zero modifications needed) and clippy/fmt clean
across default/`npy`/`full`, matching established baselines exactly
(a handful of pre-existing `chunks_exact`-lint/question-mark-operator
clippy findings on unrelated lines, from a newer clippy version than
this baseline was last checked against, are unrelated to this change -
confirmed identical on unmodified `main` via `git stash`).

**SAS7BDAT went seventh.** Its Tier 1 phase (see the sixth streaming
phase above) had already made both metadata- and row-reading passes
walk one page at a time via `read_page` - but `collect_rows` still
returned a `Vec<Vec<u8>>` holding *every* decoded row's raw bytes, and
`columns_from_sas7bdat` then built a second full copy as
`Vec<Vec<Option<String>>>` before handing each column to
`ColumnInput`/`profile_column`. `collect_rows` now takes an
`impl FnMut(&[u8]) -> Result<u64>` callback and invokes it per row as
each row is produced (from any of its three row sources - a compressed-
data subheader's inline rows, a compression-mode-4 subheader, or the
Data/Mix page trailing-row fallback), returning the running accepted-row
count the callback reports so its own `want` (row-limit) cap checks
still work without a `rows.len()` it no longer has. The caller's
callback folds each row's cells straight into one
`ColumnAccumulatorState` per column via `cell_to_string`, so peak memory
is now one page plus one row plus the bounded accumulators, not the
whole table twice over. `current_type` comes from the file's own
declared column type (`logical_type_label` over the format-metadata type
code plus optional format name) - the same declared-type path dBase/
Stata/SPSS/NumPy already use, `into_profile_with_declared_type`
unchanged. Unlike NumPy, SAS7BDAT does have a real per-cell missing
concept (`cell_to_string` returns `Option<String>`), so a `None` cell is
simply not pushed and `total` for `finish_profile` is the row count the
callback saw, exactly as `raw[i].len()` gave it before.

**No quantitative real-file measurement was possible, disclosed the same
way the Tier 1 SAS7BDAT phase already had to**: no tool anywhere in this
environment can *write* a `.sas7bdat` file (`pyreadstat` only reads
them), so there's no way to generate a large real fixture to measure a
before/after footprint against. Verification is correctness-only: the
full test suite (including the direct
`sas7bdat_reader_matches_the_sas7bdat_crate_output_exactly` oracle
comparison, zero modifications needed) passes unchanged, and a
controlled old-vs-new binary comparison produced byte-identical
`--output-format json` output across every committed `.sas7bdat` fixture
(`sas7bdat_people_nonascii`, `edge_sas_copy`, `malformed_garbage`) plus a
deliberately truncated copy (to exercise `read_page`'s own "out of
range" error path) at every combination of 3 `--samples` settings and
with/without `--nrows 2`, and across the entire 359-file fixture corpus.
The memory claim rests on the same structural argument every other
callback-converted phase in this section made: nothing is ever held
beyond one page, one row, and the per-column accumulators, for a
page-forward-only access pattern the Tier 1 phase already proved out at
scale for SQLite (whose own `collect_table_rows` got the identical
callback treatment). Clippy/fmt clean across default/`sas7bdat`/`full`,
matching established baselines (the same pre-existing `chunks_exact`/
question-mark clippy findings on unrelated lines, from a newer clippy
version, confirmed identical on unmodified `main` via `git stash`).

**ORC went eighth**, and - like Parquet's own streaming phase before it -
took a smaller relative reduction than the seven pure-`Vec`-of-values
readers before it, for a structural reason worth stating plainly rather
than glossing. `columns_from_orc` already builds its output stripe by
stripe (a real ORC file's rows are split across independent stripes,
each with its own compressed byte ranges - see the Architecture section),
but held `accumulated: Vec<Vec<Option<String>>>` - *every* stripe's
decoded values for *every* top-level column - resident until the last
stripe was read. That's now `Vec<ColumnAccumulatorState>`, fed value by
value as each stripe's `read_scalar_column` output is produced and then
dropped, so the cross-stripe accumulation is gone: peak memory is now
one stripe's decompressed streams plus one stripe's worth of one
column's decoded strings, not the whole table. What's *not* removed is
that per-stripe granularity itself - `read_scalar_column` still returns
a `Vec<Option<String>>` for a whole stripe's rows before they're folded
in - so the floor here is one stripe, the same way Parquet's own
streaming floor is one row group. Going below that would mean pushing
the accumulator down into the RLE decoders themselves, a separately-
scoped further phase. `current_type` is a hardcoded `&str` per
`OrcTypeKind` (bool/i64/f64/String/Decimal/Date/Timestamp) - the
declared-type path, `into_profile_with_declared_type` unchanged. A
compound (Struct/List/Map/Union) or unrecognized column is still a
disclosed placeholder `ColumnProfile` built directly, exactly as before
- it just no longer pads `accumulated` with `num_rows` `None`s to keep
lengths aligned; a single `row_count` counter (advanced once per stripe,
by every column alike) now carries what `accumulated[..].len()` used to,
and is what both the `--nrows` cap and every column's final `total` are
measured against.

Measured on a real 84 MB, 500,000-row ORC file (id/amount/a
25-word free-text description/a 4-value category column, generated via
`pyarrow.orc`): maxRSS 390-398 MB -> 224-227 MB (~43%), peak footprint
~213 MB -> ~155 MB (~27%), consistent across 3 rounds - a real,
worthwhile reduction, honestly smaller than the ~98% the row-oriented
readers got because ORC's own stripe-at-a-time decode granularity, not
the cross-stripe buffer this phase removed, is what now dominates.
Output confirmed byte-identical via `diff` against the pre-change binary
across the entire 359-file fixture corpus, and separately across every
committed `.orc` fixture (every compression codec, dictionary strings,
decimals, timestamps, RLEv2 encodings, and the missing-values fixture -
the last exercising the per-value `None`-not-pushed path directly) at
every combination of 3 `--samples` settings and `--nrows` unset/2/3 (135
combinations) - zero mismatches. Full test suite (347 unit + 360
integration, including `orc_reader_matches_the_orc_rust_crate_output_exactly`,
zero modifications needed) and clippy/fmt clean across default/`orc`/
`full`, matching established baselines (the same pre-existing
`chunks_exact`/question-mark clippy findings on unrelated lines, from a
newer clippy version, confirmed identical on unmodified `main`).

**The `profile_json_path` engine went incremental next - the nested-format
equivalent of the `suggest_ideal_type` Tier 2 conversion, and done in the
same two-phase shape (engine first, then wire one reader).** This is the
shared recursive flattener every non-native nested format bridges through
(JSON, YAML, TOML, Avro, MessagePack, CBOR, XML, Parquet/Arrow's nested
columns - see the Architecture section), so it's the single highest-
leverage remaining target, but also a genuinely different shape from the
per-column readers above: it's a per-*path* recursive engine that, at
each path, needs every value at that path across all records at once (to
bucket object fields, to pool array scalars, to run `suggest_ideal_type`
over them).

**Phase A: `JsonPathAccumulator`.** Every step of the old whole-slice
`profile_json_path` reduces to something a per-path accumulator tree can
compute one value at a time: the `unwrap_arrays` flatten becomes a
`push` that walks arrays inline (setting a `saw_array` flag, recursing
into non-null elements); `JsonKindCounts` is already incremental; the
scalar case feeds an `IdealTypeAccumulator` (whose own equivalence to
`suggest_ideal_type` was already established in the CSV Tier 2 phase) and
an `n_samples`-capped sample list; the object case get-or-creates one
child `JsonPathAccumulator` per key in first-seen order (mirroring
`bucket_object_fields`), pushing each object's non-null field value into
it; `write_compact_object` samples for the object-only case are collected
bounded during `push` too, since the branch that needs them isn't known
until `finish`. `finish(name, total)` walks the same four-way branch
(empty-array / object-only / scalar-only / mixed) in the same order,
builds the same notes, and recurses children with `child_total =
object_count` (the old `object_maps.len()`), exactly as before.
`profile_json_path` itself became a thin wrapper - `new(); for v { push }
; finish` - so all 50-plus direct callers and unit tests keep exercising
the same entry point with no second implementation to drift.
`unwrap_arrays` is deleted outright (its whole job is now `push`'s
array-walk).

**Phase B: streaming JSON Lines through it.** `columns_from_json`
detects the JSON Lines shape exactly as before (first non-blank line
doesn't start with `[` and parses whole on its own) and now routes it to
`profile_json_lines_streaming`, which reads a line at a time via
`BufReader::lines()`, parses each, and pushes each non-null record
straight into a root `JsonPathAccumulator` - never collecting the record
set. At end-of-stream it reproduces `columns_from_json`'s old whole-set
decision exactly: zero records -> an empty column list (matching
`profile_json_records(&[])`); every non-null line a plain object with no
array seen -> the root's children finished directly, no `value.` prefix
and no root row (the `profile_json_records` shape); anything else (a
scalar line, an array line, a mix, or any `null` lines mixed in) -> the
root finished as one `value` column, with `total` counting the `null`
lines for missing-% just as the old `values.len()` did. A top-level
array or a single multi-line document still can't stream (the hand-
rolled JSON parser has no pull mode) and stay a whole-buffer read -
`read_json_values` is now only those two cases, and `stream_json_lines`
(which returned a materialized `Vec<JsonValue>`) is deleted.

Measured on a real 230 MB, 1,000,000-record nested JSONL file (id/email/
amount/a 3-element string array/a 2-field nested object/bool/an RFC 3339
timestamp): maxRSS 1.66-1.68 GB -> ~2.5 MB (~99.8%), peak footprint
~1.56 GB -> ~1.4 MB (~99.9%), 3 rounds - the largest single reduction of
this whole section, since a parsed JSON `Value` tree carries far more
per-record overhead than a flat row does, so eliminating the resident
record set matters proportionally more here than for CSV. Output
confirmed byte-identical via `diff` against the pre-change binary across
the entire 359-file fixture corpus in all three output formats with and
without `--nrows` (2,154 combinations), plus a 400-iteration randomized
nested-JSON structure fuzz (arrays/objects/scalars/nulls to depth 4) and
a 500-iteration JSON-Lines-specific fuzz (blank lines, literal `null`
lines, `--nrows`, `--samples`, object/scalar/array/mixed line shapes) -
zero mismatches in either. Full test suite (347 unit + 360 integration;
one unit test renamed and rewritten from asserting on `read_json_values`
directly to asserting the JSONL shape through `columns_from_json`, since
`read_json_values` no longer handles JSON Lines at all) and clippy/fmt
clean across default/`full`, matching established baselines (the same
pre-existing `chunks_exact`/question-mark clippy findings, confirmed
identical on unmodified `main`).

**Avro went next, the first `profile_json_records`-based reader wired
through the new engine.** Its old tail was the exact same collect-then-
branch code `columns_from_json` had - `Vec<JsonValue>`, then
`all(is_object)` -> `profile_json_records` else `profile_json_path("value",
...)` - so that ending was factored into a small shared
`JsonRecordStreamProfiler` (a root `JsonPathAccumulator` plus a `total`
counter; `push` counts `null`s toward `total` for missing-% but never
feeds them in; `finish` picks the all-object-records shape or the single
`value` column exactly as before). `profile_json_lines_streaming` was
refactored onto it (a pure no-op, verified by the full suite), then
Avro's own block loop was changed to `profiler.push(&value)` per decoded
record instead of `values.push(value)` - so a decompressed block's bytes
plus the bounded accumulator tree are all that's ever resident, never
the whole record set. Avro already read one block at a time (a Tier 1
audit finding), so this needed no I/O change, only the accumulation
target.

Measured on a real 500,000-record deflate-compressed nested Avro file
(id/email/amount/a 3-element string array/a 2-field nested record/bool -
13.5 MB on disk, far larger decompressed): maxRSS 471-480 MB -> ~2.5 MB
(~99.5%), peak footprint ~453-456 MB -> ~1.2-1.3 MB (~99.7%), 3 rounds.
Output byte-identical via `diff` against the pre-change binary across
the entire 359-file fixture corpus in all three output formats with and
without `--nrows` (2,154 combinations); full test suite unchanged
(including `avro_reader_matches_the_apache_avro_crate_output_exactly`),
clippy/fmt clean across default/`avro`/`full`, established baselines.

**MessagePack and CBOR went next, together** - they share this exact
reader shape verbatim (a stream of concatenated self-delimiting values,
with a "single top-level value that's an array -> use its elements as
the records" transform). The old code collected `Vec<Value>`, applied
that transform, then built a *second* full `Vec<JsonValue>` copy before
the dual-mode branch. Both now decode one top-level `Value` at a time
and fold it straight into a `JsonRecordStreamProfiler` via
`value_to_json`. The single-array transform is resolved with a
one-value lookahead: decode the first value, peek `fill_buf().is_empty()`
- if that's the only value and it's an array, its elements are the
records; otherwise the first value plus every subsequent one are the
concatenated records. Every value is still fully decoded regardless of
`--nrows` (matching the old decode-all-then-`truncate`), so a malformed
trailing record past the cutoff still errors exactly as before -
`--nrows` only bounds what's *pushed* into the profiler. The
single-top-level-array shape still decodes that one array whole
(`read_value` has no pull mode), but even then this drops the redundant
second copy.

Measured on real 500,000-record concatenated-record files (id/email/
amount/a 3-element array/a 2-field nested map/bool, ~70 MB each):
MessagePack maxRSS 1.15-1.18 GB -> ~2.3 MB (~99.8%), peak footprint
~1.16 GB -> ~1.0-1.1 MB (~99.9%); CBOR maxRSS 1.05-1.06 GB -> ~2.2 MB
(~99.8%), peak footprint ~1.04 GB -> ~0.9-1.0 MB (~99.9%); 3 rounds
each. Output byte-identical via `diff` against the pre-change binary
across the entire 359-file fixture corpus in all three output formats
with `--nrows` unset/1/2 (3,231 combinations), plus a 400-iteration
fuzz over concatenated-records / concatenated-scalars / single-array
shapes crossed with `--nrows`/`--samples` - zero mismatches. Full test
suite unchanged (including `msgpack_reader_matches_the_rmpv_crate_output_exactly`
and `cbor_reader_matches_the_ciborium_crate_output_exactly`, plus the
concatenated-records, top-level-array, malformed, and deeply-nested
tests for both), clippy/fmt clean across default/`msgpack`/`cbor`/
`full`, established baselines.

**Excel (`.xlsx`/OOXML) went next - the `SheetGrid` restructuring this
section kept deferring.** All four spreadsheet readers first got the
small shared step: `SheetGrid::into_column_inputs` (which built one
`Vec<String>` per column, then `profile_column` over each) became
`into_column_profiles`, folding each cell straight into a
`ColumnAccumulatorState` (Excel's `current_type` is value-inferred, the
`into_profile`/`NaiveTypeAccumulator` path CSV and fixed-width already
use). On its own that only removed the per-column `Vec` copy - a real
~2% on the file measured, because `SheetGrid.data_rows` (every non-empty
cell) and, for OOXML, the whole-sheet XML DOM `xml_parse` builds before
`SheetGrid` is even populated, are what actually dominate.

So the OOXML reader got the real change: `xlsx_parse_sheet_profiles`
streams `<sheetData>` one `<row>` subtree at a time - each row's own
small DOM is parsed via the existing `xml_parse_element`, its cells
extracted by the unchanged per-cell value logic (factored into
`xlsx_extract_row`), folded into the per-column accumulators, then
dropped. The whole sheet's XML is never one tree, and no `SheetGrid` or
`Vec<Vec<String>>` of values is built. Output is byte-identical to the
old DOM-then-`SheetGrid` path: the header is the row numbered 1,
`n_data_rows` is `(largest 1-based row number seen) - 1` (blank rows
counted for `missing_pct`), a data row's index is `row_num - 2`, the
per-column accumulator vector grows as wider rows appear, and an empty
value or a cell past the header width contributes nothing. `.ods`/`.xls`/
`.xlsb` still build a `SheetGrid` (their inputs - a decompressed zip
entry, the OLE2 `Workbook` stream - are already fully resident, so
per-row streaming there saves far less) but share `into_column_profiles`.

Measured on a real 300,000-row, 6-column `.xlsx` (id/name/email/amount/a
12-word free-text description/a 4-value category, ~16 MB on disk):
maxRSS 2.24-2.30 GB -> ~155-205 MB (~91-93%), peak footprint ~2.27 GB ->
~145-196 MB (~91-94%), 3 rounds. The residual ~150-200 MB is the sheet
XML `String` itself (`ZipArchive::read` still returns the whole
decompressed entry - the per-entry-streaming-decompression gap below)
plus any shared-strings table. Output confirmed byte-identical via
`diff` against the pre-change binary across the entire 359-file fixture
corpus in all three output formats with `--nrows` unset/1/2/5 (4,308
combinations), plus a 120-iteration `.xlsx` fuzz (row gaps, sparse
cells, stray wide cells, blank rows, multi-sheet, empty header cells,
mixed types) crossed with `--nrows`/`--samples`/output format - zero
mismatches. Full test suite unchanged (all four
`*_matches_calamine_output_exactly` oracle tests, the stray-cell
no-dense-grid test, hidden/empty sheets, multi-sheet dates), clippy/fmt
clean across default/`xlsx`/`full`, established baselines.

**A top-level JSON array (`[ ... ]`) went next** - the largest remaining
JSON shape that was still fully materialized. `json_support` gained
`from_str_top_array_each`: it parses `[`, then one element at a time via
the same `Parser::parse_value` the whole-document path uses, handing
each `Value` to a callback and freeing it before the next - the same
grammar and the same trailing-content rule as `from_str`, just yielding
instead of collecting into a `Vec<Value>`. `columns_from_json` routes
the array shape (first non-blank line starts with `[`) through it into a
`JsonRecordStreamProfiler`, byte-identical to the old "parse the whole
array into a `Vec<Value>`, `truncate` to `--nrows`, then the all-object-
records vs. single-`value`-column branch". Every element is still parsed
(a malformed one still errors) even past `--nrows`, which only bounds
what's pushed. `read_json_values` (which had handled the array and
single-document shapes) shrank to `read_json_single_document` -
`columns_from_json` now dispatches all three shapes itself.

Measured on a real 144 MB, 1,000,000-element JSON array (id/email/
amount/a 3-element array/a 1-field nested object/bool): maxRSS
1.35-1.68 GB -> ~299-357 MB (~78-82%), peak footprint ~1.6-1.67 GB ->
~289-348 MB (~83%), 3 rounds. Smaller than the ~99% the record-stream
formats got, and honestly so: this parser is `&str`-based, so the whole
file's text stays resident (`fs::read_to_string`) - that ~290-350 MB
residual *is* the file copy, and going below it would need the
streaming-parser rewrite described next. Output byte-identical via `diff`
against the pre-change binary across the entire 359-file fixture corpus
in all three output formats with `--nrows` unset/1/2 (3,231
combinations), plus a 400-iteration fuzz over array shapes (all-object /
mixed / scalar / nested, with nulls) crossed with `--nrows`/`--samples`/
output format - zero mismatches. Full test suite unchanged (two unit
tests renamed/moved to assert through `columns_from_json` since
`read_json_values` no longer exists), clippy/fmt clean across
default/`full`, established baselines.

**A YAML `---`-multi-document stream went next** - the last genuinely
streamable shape. `parse_yaml_documents` (which returned
`Vec<JsonValue>`, every document's tree resident at once) is now a
`#[cfg(test)]`-only wrapper over `parse_yaml_documents_each`, which hands
each document to a callback and frees it before parsing the next (the
source `content` still fully resident - a line-based `&str` parser).
`columns_from_yaml` streams documents into a `JsonRecordStreamProfiler`,
holding back exactly one non-null document until it knows whether a
second follows: a lone non-null document that's a sequence unwraps to
its elements as records (the old "single top-level sequence = array of
records" branch), otherwise every non-null document is a record. Null
documents are dropped (the old `documents.retain(|v| !v.is_null())`),
`--nrows` bounds what's pushed while every document is still parsed
(errors preserved), and the dual-mode ending (all-object records vs. one
`value` column) is the profiler's own - byte-identical to the old
collect-then-branch.

Measured on a real 25 MB, 200,000-document multi-doc YAML stream
(id/email/amount/a free-text note/bool per document): maxRSS
213-238 MB -> ~74-83 MB (~65%), peak footprint ~196-223 MB -> ~65-73 MB
(~67%), 3 rounds. The residual is `content` plus `split_lines`'s
`Vec<YLine>` of every line's `&str` slice - the `&str`-parser floor
again. Output byte-identical via `diff` against the pre-change binary
across the entire 359-file fixture corpus in all three output formats
with `--nrows` unset/1/2 (3,231 combinations), plus a 400-iteration
fuzz over multi-doc / single-mapping / top-level-sequence / mixed-shape
streams with sprinkled null documents crossed with `--nrows`/`--samples`/
output format - zero mismatches. Full test suite unchanged (every
`yaml_parser_*` and `columns_from_yaml_*` test still exercises the same
entry points), clippy/fmt clean across default/`yaml`/`full`,
established baselines.

**The JSON reader then dropped its own `&str`-parser floor entirely - it
now reads straight off a byte stream, holding no copy of the source.**
The user asked for genuine full streaming for the shapes still capped at
one file copy, and for JSON the trick turned out not to need a
streaming rewrite of the recursive `Parser` at all: `json_support`
gained `stream_top_level`, a *structural* boundary scanner over a
`ByteWindow` (a bounded 64 KiB-refill window over any `Read`, discarding
its consumed prefix). The scanner never parses meaning - it tracks only
string state (with `\` escapes) and `{}`/`[]` nesting depth to find
where each top-level value's bytes end, then hands that one complete
byte span to the existing `from_str` for the real parse and validation.
So `[ {...}, {...}, ... ]` yields one element's span at a time (fed into
a `JsonRecordStreamProfiler`, parsed, dropped), and a single
multi-line document yields one span; trailing non-whitespace after the
document is still the same hard error `from_str` enforces, and a
structurally-scanned element that isn't valid JSON (`[1, 2 3]`, `[01]`)
still errors when the real parser sees it. `columns_from_json` now has
exactly two branches: JSON Lines (unchanged, line-streamed) and
everything else (`stream_top_level` over a `BufReader`).
`from_str_top_array_each` and `read_json_single_document` are both
deleted; `profile_json_path`/`profile_json_records`/`bucket_object_fields`
pick up `#[allow(dead_code)]` since the JSON reader no longer calls them
(the feature-gated nested readers still do).

Measured on the same 147 MB, 1,000,000-element JSON array: maxRSS
149 MB -> ~2.6 MB (~98%), peak footprint 148 MB -> ~1.5 MB (~99%), 3
rounds - the residual is now just the bounded read window plus one
element's span/tree/accumulator, no file copy at all. Output confirmed
byte-identical via `diff` against the pre-change binary across the
entire 359-file fixture corpus in all three output formats with
`--nrows` unset/1/2 (3,231 combinations), plus a 600-iteration fuzz over
array / single-object / single-scalar shapes with deliberately tricky
string contents (`]`, `,`, `{`, tabs, multi-byte unicode, `\"` escapes),
`indent` variations, and leading/trailing whitespace, crossed with
`--nrows`/`--samples`/output format - zero mismatches. Full test suite
(four new `stream_top_level` unit tests, two renamed) and clippy/fmt
clean across default/`full`, established baselines.

**YAML then got the same treatment - a `---`-multi-document stream now
reads document-at-a-time straight off a `Read`, holding no copy of the
file.** `parse_yaml_documents_stream` reads lines via `BufReader::lines()`
(replicating `split_lines`'s exact lexing: strip a trailing `\r`, measure
the leading-space indent, reject tab indentation) and accumulates the
current document's owned line strings, flushing them into the existing
`parse_document` at each column-0 `---` / `--- ...` / `...` marker - the
same document-boundary rule `parse_yaml_documents_each` uses, just fed
line by line instead of over one resident `Vec<YLine>`. `split_lines` and
`parse_yaml_documents_each` are now `#[cfg(test)]`-only (kept as the
whole-buffer oracle a new equivalence unit test checks the stream against
across directive/comment/blank/inline-marker/`...`/indented-doc/CRLF/
empty-doc-region cases). `columns_from_yaml` opens a `File` and drives
`parse_yaml_documents_stream`; its own hold-back-one-document lookahead
(for the single-sequence-unwrap case) and dual-mode ending are unchanged.

Measured on a real 46 MB, 300,000-document multi-doc YAML stream
(id/email/amount/a 2-element sequence/a 2-field nested mapping/bool per
document): maxRSS 188-221 MB -> ~2.5 MB (~99%), peak footprint
178-212 MB -> ~1.4-1.5 MB (~99%), 3 rounds - no file copy resident, only
the current document's lines and tree. Output byte-identical via `diff`
against the pre-change binary across the entire 359-file fixture corpus
in all three output formats with `--nrows` unset/1/2 (3,231
combinations), plus a 500-iteration fuzz (multi-doc / single-mapping /
indented-mapping / top-level-sequence / directive+comment / CRLF /
leading-blank / block-scalar / nested-mapping / stray-`...` shapes)
crossed with `--nrows`/`--samples`/output format - zero mismatches. Full
test suite (one new stream/whole-buffer equivalence test) and clippy/fmt
clean across default/`yaml`/`full`, established baselines.

**XML then got the same structural-boundary-scanner treatment - a
homogeneous `<root><item>...</item>...</root>` records file now streams
each child element straight off a `Read`, holding no copy of the source.**
`stream_xml_records` runs two O(1)-memory forward passes over an
`XmlWindow` (a bounded 64 KiB-refill byte window, discarding its consumed
prefix, the direct sibling of the JSON reader's own `ByteWindow`): pass 1
verifies the root is a `>= 2`-child element whose children all share one
tag name (via a `skip_noise` + `scan_element` walk that never parses
meaning - it tracks only quote state and `<...>`/comment/CDATA/PI framing
to find where each child's bytes end); pass 2 re-opens the file, skips the
root start tag, and hands each child's complete byte span to the existing
`xml_parse_element` (via `xml_parse_one_element`, at `start_depth` 2 so
the `MAX_XML_DEPTH` guard fires at exactly the nesting a whole-DOM parse
would) -> `xml_element_to_json` -> `on_record`, freeing each record before
scanning the next. `columns_from_xml` drives that into a
`JsonRecordStreamProfiler` (`--nrows` parses every child but pushes only
the first `n`); a root that isn't that shape - or can't be cleanly
scanned - makes `stream_xml_records` return `Ok(false)`, and the
whole-DOM `xml_parse` fallback stays the authority on malformed input and
the single-record path for a non-homogeneous root. Two forward passes
means the file is read from disk twice, a disclosed I/O-time tradeoff for
a real memory bound - the same framing YAML's and SAS7BDAT's own
two-pass phases already carry.

Measured on a real 101 MB, 500,000-record `<catalog><item>...</item>
</catalog>` file (id/active attrs, an email, an amount, a 2-field nested
`<meta>`, repeated `<tag>` children): maxRSS 1,491 MB -> 3.1 MB (~99.8%),
peak footprint 1,466 MB -> 2.0 MB (~99.9%) - no file copy resident, only
the bounded window plus one child's span/tree/accumulator; ~40% slower
wall time (1.95s -> 2.94s user) from the second pass plus the byte
scanner. Output byte-identical via `diff` against the pre-change binary
across the entire 359-file fixture corpus in all three output formats
with `--nrows` unset/1/2 (3,258 combinations), plus a 4,000-iteration
old-vs-new fuzz over homogeneous / non-homogeneous / single-child /
self-closing-root / mixed-inter-element-text / comment-CDATA-PI-DOCTYPE /
namespace-prefixed / empty-root shapes crossed with `--nrows`/`--samples`/
output format - zero mismatches. Full test suite (two new
`stream_xml_records` tests - a whole-DOM equivalence check across
refill-straddling shapes, and a declines-non-homogeneous-roots check) and
clippy/fmt clean across default/`xml`/`full`, established baselines.

**`.ods` then got the per-row treatment the OOXML `.xlsx` reader already
had - it no longer parses `content.xml` into one DOM.** `ods_parse_sheet`
(which built a `SheetGrid` of sparse cells from a whole `xml_parse` tree)
is gone; `columns_from_ods` now byte-walks the decompressed `content.xml`,
consuming only each container's own start tag (`<office:document-content>`
-> `<office:body>` -> `<office:spreadsheet>`) and discarding non-matching
siblings, then for each `<table:table>` streams its `<table:table-row>`
children one `xml_parse_element` subtree at a time
(`ods_stream_table_profiles`), folding cells into per-column
`ColumnAccumulatorState`s. Output is byte-identical to the old
`ods_parse_sheet` + `SheetGrid::from_cells` + `into_column_profiles` path,
including every quirk that shape had: logical row 0 is the header, a
repeated first row also seeds data rows, `table:number-rows-repeated` /
`-columns-repeated` advance logical position without materializing an
empty repeat (the real-scale trailing-empty-block case stays instant),
`ncol` is `max_col + 1` and `n_data_rows` is the 0-based max non-empty
row (trailing blank rows invisible), and `--nrows` bounds folding while
still scanning every row for `max_row`/`max_col`. `content.xml` itself is
still fully resident (the `ZipArchive::read` gap below), so this is the
same "stop double-buffering the DOM on top of the decompressed entry"
win the OOXML reader got, not per-entry streaming.

Measured on a hand-built 11 MB, 400,000-row `.ods` (271 MB decompressed
`content.xml` - id/name/email/amount/a long free-text description/a
4-value category): maxRSS 2,645-2,651 MB -> 301-351 MB (~87-89%), peak
footprint 2,620-2,666 MB -> 291-342 MB (~87-89%), 3 rounds; also faster
(4.1s -> 2.5s real, no DOM build). The residual is the resident
`content.xml` string plus the per-column accumulators. Output confirmed
byte-identical via `diff` against the pre-change binary across the entire
359-file fixture corpus in all three output formats with `--nrows`
unset/1/2 (3,258 combinations), plus a 3,000-iteration old-vs-new fuzz
over hand-built `.ods` files (1-3 tables, repeated rows/cells, covered
cells, mixed value types, blank rows, comments between rows, a
`<table:table-column>` header, an empty/self-closing table, a
`<table:calculation-settings>` sibling, an `<office:automatic-styles>`
prelude, a 1,048,570-row trailing empty repeat) crossed with
`--nrows`/`--samples`/output format - zero mismatches. Full test suite
(`ods_reader_matches_calamine_output_exactly` and the real-scale
repeated-cells test unchanged and passing) and clippy/fmt clean across
default/`xlsx`/`full`, established baselines.

**`ZipArchive` then got a per-entry streaming-decompression path, and
`.npz` was wired through it** - the shared floor under every zip-based
format (`.xlsx`/`.ods`/`.xlsb`/`.npz`). `ZipArchive::read` returns one
resident `Vec<u8>` of an entry's whole decompressed content;
`ZipArchive::read_to_temp` instead inflates the entry straight into a
`TempFile`, reusing the already-tested `inflate_to` + `GzipStreamSink`
(the same windowed sink the streaming `.gz`-file path uses), so peak
memory during decompression is the ~128 KiB DEFLATE flush window plus a
64 KiB read buffer, not the uncompressed size. CRC-32 and uncompressed
length are verified incrementally against the entry's central-directory
record (via `GzipStreamSink`'s own `Crc32Incremental`, or a direct
running CRC for a stored entry), exactly as `read` checks them over a
whole buffer; the returned `TempFile` is rewound and ready to `Read`.
`columns_from_npz` now calls `read_to_temp` and hands the temp file's
`File` straight to `read_npy_header` + `columns_from_npy_reader` (both
already `Read`-based), in place of a `Cursor` over the resident bytes -
so a `.npz` holding many large arrays never materializes more than one
array's decompressed bytes on disk (not in RAM) at a time. This is the
`decompress_if_needed` temp-file pattern (already used for whole `.gz`/
`.zst` files) applied per zip entry: it trades a bounded disk write for
an unbounded RAM buffer.

Measured on a 69 MB `.npz` (40x 200k-element `float64` arrays, a
2M-element int array, a 2-D array, a structured array, a 3-D array that
stays a disclosed per-array error): maxRSS 59-67 MB -> ~4.2 MB (~93%),
peak footprint 29-33 MB -> ~3.0 MB (~90%), 3 rounds. Output confirmed
byte-identical via `diff` against the pre-change binary across the entire
359-file fixture corpus in all three output formats with `--nrows`
unset/1/2 (3,258 combinations), plus a 600-iteration old-vs-new fuzz over
`np.savez` / `np.savez_compressed` archives (1-6 arrays each, mixed
dtypes, 1-D/2-D/structured/3-D/empty shapes - both stored and
DEFLATE-compressed zip entries) crossed with `--nrows`/output format -
zero mismatches. `zip_archive_reads_and_verifies_real_xlsx_entries` gains
a direct `read_to_temp`-vs-`read` byte-equality check on every entry of
`sample.xlsx`. Full test suite and clippy/fmt clean across
default/`npy`/`xlsx`/`full` (each individually), established baselines -
`read` carries a narrow `#[allow(dead_code)]` since a bare `--features
npy` build's only zip consumer (`.npz`) now takes `read_to_temp`.

**`.ods` then dropped its `content.xml` residual - it now walks a bounded
byte window over the decompressed temp file, holding no copy of it.**
`columns_from_ods` calls `ZipArchive::read_to_temp("content.xml")` (Phase
above) and drives an `OdsXmlWindow` - a 64 KiB-refill byte window over
the temp `File`, the direct sibling of `xml_support`'s `XmlWindow` and
the JSON reader's `ByteWindow` (a deliberate small duplication, since
`xml` and `xlsx` are independently gated). The container walk
(`<office:document-content>` -> `<office:body>` -> `<office:spreadsheet>`)
now consumes each container's start tag off the window and `scan_element`
-skips non-matching siblings' whole subtrees without materializing them;
each `<table:table-row>` is `scan_element`-ed into a reused buffer, then
handed to the existing `xml_parse_element` -> the unchanged cell-folding
logic. Output stays byte-identical to the resident-`String` byte-walk the
previous phase established (same repeated-row/col semantics, header =
logical row 0, `--nrows` bounds folding not the `max_row`/`max_col`
scan). The one behavior change: the old whole-file `String::from_utf8`
gate becomes a per-row `from_utf8` on each scanned span (plus the start
tags), so invalid UTF-8 outside any row is no longer a hard error up
front - the same "streaming reader isn't the malformed-input authority"
tradeoff the top-level XML/YAML byte-window phases already carry.

Measured on the same hand-built 11 MB, 400,000-row `.ods` (271 MB
decompressed `content.xml`), stacking on the previous phase's own
`content.xml`-resident result: maxRSS 292-351 MB -> ~2.8 MB (~99%), peak
footprint 283-342 MB -> ~1.5 MB (~99.5%), 3 rounds - the full `.ods`
journey across both phases is 2,648 MB -> 2.8 MB (~99.9%). Output
byte-identical via `diff` against the pre-change binary across the entire
359-file fixture corpus in all three output formats with `--nrows`
unset/1/2 (3,258 combinations), plus a 3,000-iteration old-vs-new fuzz
over hand-built `.ods` files (1-3 tables, repeated rows/cells, covered
cells, comments and PIs between rows, `<table:table-column>` headers,
empty/self-closing tables, `<table:calculation-settings>` /
`<table:named-expressions>` / `<office:automatic-styles>` /
`<office:scripts>` siblings, a 1,048,570-row trailing empty repeat, both
stored and DEFLATE-compressed `content.xml` entries) crossed with
`--nrows`/`--samples`/output format - zero mismatches. Full test suite
(`ods_reader_matches_calamine_output_exactly` and the real-scale
repeated-cells test unchanged and passing) and clippy/fmt clean across
default/`xlsx`/`npy`/`full`, established baselines.

**`.xlsx` (OOXML) then got the same treatment for its worksheet XML.**
`OdsXmlWindow` was renamed `XmlByteWindow` (it was never ODS-specific)
and `xlsx_parse_sheet_profiles` now takes `&mut XmlByteWindow<R>` instead
of `xml: &str`; `columns_from_xlsx_ooxml` `read_to_temp`s each
`xl/worksheets/sheetN.xml` and drives the window over it - the root/
`<sheetData>` walk and the per-`<row>` `scan_element` -> `xml_parse_element`
-> `xlsx_extract_row` fold are the same shape `.ods` uses. Output is
byte-identical to the resident-`String` version, every quirk intact
(header = row numbered 1, `n_data_rows` = largest 1-based row number
minus 1 with blank rows counted, `--nrows` bounds folding not the
`max_row`/`max_col` scan, a `max_col == 0` sheet still returns `None`).
`xl/sharedStrings.xml` and `xl/styles.xml` deliberately stay whole
`read`s - a cell references the shared-strings table by index in
arbitrary order, so it can't be streamed; that table (bounded by unique-
string count, not row count) is the remaining `.xlsx` residual.

Measured on an 11 MB, 300,000-row `.xlsx` written by `xlsxwriter` in
`constant_memory` mode (inline strings, so a 114 MB decompressed
`sheet1.xml` and no shared-strings table - the case this phase actually
targets): maxRSS 162 MB -> ~3.0 MB (~98%), peak footprint 152 MB ->
~1.7 MB (~99%), 3 rounds. Output confirmed byte-identical via `diff`
against the pre-change binary across the entire 359-file fixture corpus
in all three output formats with `--nrows` unset/1/2 (3,258
combinations), plus a 400-iteration old-vs-new fuzz over
`openpyxl`-written `.xlsx` files (1-3 sheets, mixed string/number/bool/
date/blank/empty cells, short rows, blank gap rows - exercising the
shared-strings path `constant_memory` mode skips) crossed with
`--nrows`/`--samples`/output format - zero mismatches. Full test suite
(`xlsx_ooxml_reader_matches_calamine_output_exactly` unchanged and
passing) and clippy/fmt clean across default/`xlsx`/`npy`/`full`,
established baselines.

**`.xls` and `.xlsb` then dropped their `SheetGrid` intermediate.**
`xls_parse_sheet`/`xlsb_parse_sheet` built a resident
`Vec<(row, col, String)>` (`sparse`) that `SheetGrid::from_cells` then
bucketed into a `BTreeMap` before `into_column_profiles` folded it - two
full copies of every cell value on top of the already-resident record
stream. Both now fold each cell straight into per-column
`ColumnAccumulatorState`s via a shared `biff_fold_cell` (row 0 ->
`header`, a data row -> its column's accumulator unless `--nrows` caps
it, `max_row`/`max_col` tracked for every cell) and finish through
`biff_finalize_profiles`, which reproduces `SheetGrid` + the shared
`into_column_profiles` byte for byte (`ncol` = `max_col + 1`,
`n_data_rows` = the 0-based max row index, `--nrows` caps `total`,
`None` iff no cells). `SheetGrid`, `from_cells`, `is_empty_sheet`, and
`into_column_profiles` are all deleted - nothing built one any more once
`.ods`/`.xlsx` moved to their own byte-window folds and these two moved
here. The one disclosed assumption: `biff_fold_cell` folds in record
order, where `SheetGrid`'s `BTreeMap` sorted by row first - so a
genuinely row-out-of-order BIFF stream could reorder a column's
`sample_values`. Every real BIFF8/BIFF12 writer emits rows in ascending
order, and no fixture or corpus file exercises anything else.

This removes the `sparse` + `SheetGrid` copies (roughly 2x the cell
data) but not the resident record stream itself - the OLE2 `Workbook`
stream (`.xls`, the CFB reader has no per-stream streaming) and the
whole-entry `ZipArchive::read` of each `.bin` part (`.xlsb`) both stay.
No large-file measurement was possible - `.xls` tops out around a few MB
in practice and no tool in this environment writes `.xlsb` at all (the
committed fixtures are the vendored POI ones, a few KB each) - so
verification is correctness-only, the same honest boundary the SAS7BDAT
Tier-2 phase drew: byte-identical `--output-format json` via `diff`
against the pre-change binary across the entire 359-file fixture corpus
in all three output formats with `--nrows` unset/1/2/5 (4,344
combinations), plus `xls_reader_matches_calamine_output_exactly`,
`xlsb_reader_matches_calamine_output_exactly`, and the three
`xlsb_reader_*` real-bug regression tests all unchanged and passing.
Clippy/fmt clean across default/`xlsx`/`npy`/`full`, established
baselines.

**`.xlsb`'s worksheet `.bin` then stopped being resident too.**
`Biff12RecordIter` (over `&[u8]`) gained a streaming sibling,
`Biff12StreamIter<R>` - the same 1-2 byte record type + 1-4 byte LEB128
length framing read off any `Read`, each record's body into one reused
buffer (a `BIFF12_MAX_RECORD` = 256 MiB cap - the length varint's own
ceiling - rejects a corrupt length before it allocates). A caller loops
`while let Some((typ, body)) = it.next_record()?`; the body borrows the
iterator, valid until the next call - exactly how the slice iter's
borrow already worked in practice. `xlsb_parse_sheet_profiles` takes
`impl Read` instead of `&[u8]` and `columns_from_xlsb` `read_to_temp`s
each `xl/worksheets/sheetN.bin` and drives the stream iterator over it.
`xl/workbook.bin` / `xl/sharedStrings.bin` / `xl/styles.bin` stay
slice-based whole `read`s (small; the string table is indexed by cell in
arbitrary order). The slice `Biff12RecordIter` is untouched - it still
serves those three parts, and the `xlsb_reader_*` regression-test
comment about its "every record's length is consumed" property still
holds.

This one *was* measurable, via a real POI `.xlsb` with its
`xl/worksheets/sheet2.bin` swapped for a hand-built 89.6 MB one (300,000
rows of `BrtRowHdr` + `BrtCellReal`/`BrtCellSt`/`BrtCellRk` records) -
the rest of the archive (workbook, rels, styles) left intact so the
reader accepts it: maxRSS 103-178 MB -> ~2.6 MB (~97-99%), peak
footprint 97-172 MB -> ~1.3-1.5 MB (~99%), 3 rounds. Output
byte-identical via `diff` against the pre-change binary across the entire
359-file fixture corpus in all three output formats with `--nrows`
unset/1/2/5 (4,344 combinations), plus a 200-iteration old-vs-new fuzz
over hand-built `.xlsb` worksheet streams (1-5 columns, 0-40 rows, mixed
`BrtCellReal`/`BrtCellRk`/`BrtCellSt`/`BrtCellBool`/`BrtCellError`/blank
cells, blank rows, trailing rows) swapped into the same POI archive,
crossed with `--nrows`/`--samples`/output format - zero mismatches. Full
suite (`xlsb_reader_matches_calamine_output_exactly` and the three
`xlsb_reader_*` regression tests unchanged) and clippy/fmt clean across
default/`xlsx`/`npy`/`full`, established baselines.

**Every streamable JSON, YAML, homogeneous-records XML, `.ods`, `.xlsx`,
`.xls`, `.xlsb`, and `.npz` shape now folds cells straight into the
type-detection accumulators with no intermediate row/grid/DOM copy on
top of its source bytes.** What remains materialized:
- `.xlsx`'s shared-strings table (`xl/sharedStrings.xml`, parsed to a
  resident `Vec<String>`) - indexed by cell in arbitrary order, so not
  streamable; bounded by distinct-string count, not row count.
- `.xls`'s OLE2 `Workbook` stream stays fully resident - the CFB reader
  reads a whole named stream at once (`cfb.read_stream("Workbook")`),
  and `xls_parse_workbook_globals` + each sheet substream need random
  access into it (BOUNDSHEET8 gives byte positions). Streaming it would
  mean a `Seek`-based CFB stream reader (decompress the stream to a temp
  file, then `Seek(pos)` per sheet) plus a `Read`-based BIFF8 record
  iterator; `.xls` tops out around a few MB in practice, and the only
  way to write one in this environment is LibreOffice's `.xlsx` ->
  `.xls` export, so a large fixture would itself be a build step.
- **A single TOML or YAML document, or an XML tree with a non-
  homogeneous root**: one value with no internal record boundary.
  `toml_support`/`xml_support` are still `&str`-buffer parsers for these
  shapes (YAML's own single-document path shares `parse_document`, which
  needs the whole document's lines at once for indentation lookahead).
  The parse tree is the irreducible cost for a lone document; the
  source-text copy on top is bounded by one document's size, and these
  inputs are rarely large enough for it to matter.

**The eight formats added in the BSON/plist/JSON5/HAR and GeoJSON/vCard/
iCalendar/MBOX passes got the identical streaming treatment as a direct
follow-up**, prompted by a user question ("are these new formats
streaming like the others?") whose honest answer at the time was "only
BSON is" - every other one of the eight read the whole file into memory
via `fs::read`/`fs::read_to_string` and profiled through the older
whole-slice `profile_json_records`/`profile_json_path` rather than the
incremental accumulator engine. Converted in one pass, each verified the
same way as every earlier streaming phase in this section - real
300,000-row synthetic files (30-55 MB each), a controlled old-vs-new
binary comparison, byte-identical `--output-format json` output
confirmed via `diff`, and a 300-600-iteration bit-flip fuzz pass per
format with zero panics:

- **GeoJSON and HAR** share one new core primitive,
  `json_support::stream_nested_array` - the sibling of `stream_top_level`
  for the "array nested one or more keys deep inside a wrapping object"
  shape (`log.entries` for HAR, `features` for GeoJSON) rather than a
  bare top-level array. It descends through a fixed key path via the
  same byte-span "find where a value ends, don't parse what it means"
  technique `stream_top_level`'s own `ByteWindow` already uses, skipping
  every sibling key's own value the identical way, and returns `Ok(false)`
  (not an error) if the path isn't found in an otherwise well-formed
  object - GeoJSON uses this to fall back to a whole-file read for its
  other two legal top-level shapes (a bare `Feature`, a bare `Geometry` -
  both inherently single-record documents with nothing to stream
  regardless); HAR, which has no other legal shape, turns `false` into
  its own disclosed error. Measured on a real 45 MB/300,000-feature
  GeoJSON file: maxRSS 601 MB -> 2.7 MB (~99.5%), peak footprint 585 MB
  -> 1.6 MB (~99.7%); a 32 MB/100,000-entry HAR file: maxRSS 269 MB ->
  2.4 MB (~99.1%), peak footprint 265 MB -> 1.3 MB (~99.5%).
- **vCard and iCalendar** share a new streaming line-unfolder,
  `vobject_support::UnfoldingLines` (replacing the old `unfold_lines`,
  which built a `Vec<String>` of every logical line in the document up
  front) - an `Iterator` over a `BufRead` that un-folds RFC 5545/6350
  continuation lines with only a single physical line of lookahead
  buffered, never the whole file. Both readers already folded each
  completed record into a `Vec` before profiling; that became a direct
  push into `JsonRecordStreamProfiler` the instant a card's `END:VCARD`
  or an event's `END:VEVENT`/`END:VTODO` is found. `--nrows` now stops
  reading the file entirely once enough records are kept (the same
  real-I/O-bounding early stop weblog/syslog's own readers already have)
  - for iCalendar this meant threading a `stopped_early` flag through to
  skip the "is anything left unterminated" check afterward, since a real
  file's own enclosing `VCALENDAR` is necessarily still open on the
  stack at that point. Measured on real 200,000-record files (~20 MB
  each): vCard maxRSS 180 MB -> 2.7 MB (~98.5%); iCalendar maxRSS 170 MB
  -> 2.7 MB (~98.4%).
- **MBOX** streams a line at a time via `BufRead::lines()` (the same
  mechanism weblog/syslog already use), folding one message's own
  accumulated headers/body into the profiler the instant the next
  message's own `From ` boundary is found (or at EOF, for the last
  message) - never a whole-file `String` or a `Vec` of every message's
  own byte range the way the pre-conversion reader built. `--nrows`
  gets the same real-I/O-bounding early stop. Measured on a real 48 MB/
  200,000-message file: maxRSS 231 MB -> 2.4 MB (~99.0%).
- **JSON5/JSONC** got its own byte-window scanner, a second, independent
  copy of `json_support::ByteWindow`'s technique rather than a shared
  one (matching this module's own established "deliberately separate
  parser" scoping) - with one genuinely new piece of complexity neither
  core-JSON scanner needs: a JSON5 comment can legally appear *inside*
  an object or array's own span (`{a: 1, // note\n b: 2}`), and a naive
  depth/string scanner with no comment awareness could be corrupted by a
  stray bracket or quote character inside that comment's own text - so
  `scan_value` recognizes and copies `//`/`/* */` comments through
  verbatim without ever depth- or string-tracking their content. Only a
  top-level *array* streams (the one JSON5 shape realistically large -
  a config list, not a config object); a top-level object or scalar
  falls back to a whole-file read, the same boundary TOML's own single-
  document shape already has. Verified directly against a hand-built
  adversarial case (comments containing stray `]`/`{`/`"` characters,
  nested inside an array element) before trusting it, cross-checked
  against Python's own independent `json5` package. Measured on a real
  18 MB/300,000-element file: maxRSS 186 MB -> 2.5 MB (~98.7%).
- **Property List** is the one format in this batch with a genuine,
  disclosed non-streaming boundary rather than an unattempted one: the
  binary (`bplist00`) variant's own trailer - the sole source for its
  object/offset table's location - lives in the *last* 32 bytes of the
  file, and any object can reference any other by index regardless of
  file position, so there is no forward-only traversal order this
  format's own design permits at all; the whole file must be resident to
  resolve even one reference. A top-level XML `<dict>` (by far the most
  common real plist shape - preferences files, `Info.plist`) is a
  second, differently-caused non-streaming case: it's already a single
  record, the same "single document" boundary TOML's own shape already
  has. Only a top-level XML `<array>` actually streams - found via a
  bounded 64 KiB prefix read (a real file's own prolog plus `<plist ...>`
  opening tag are always tiny), which locates where the array begins and
  confirms it really is one before seeking a fresh reader there and
  streaming its children one at a time with a dedicated `XmlValueWindow`.
  That scanner needs no "are we inside a string" tracking the way JSON's
  own span scanners require: XML's grammar guarantees a literal `<`/`>`
  byte can never appear inside a tag's own markup or a leaf element's
  text content (both require the `&lt;`/`&gt;` entities instead,
  confirmed directly against this module's own existing `xp_parse_value`,
  which never itself tolerates a raw `<`/`>` in text content either) -
  so a plain tag-depth count is enough. Measured on a real 55 MB/
  300,000-element top-level array: maxRSS 256 MB -> 2.5 MB (~99.0%);
  wall time rose modestly (0.39s -> 0.48s, the two-pass prefix-then-seek
  cost), an honestly-reported tradeoff for the memory win, the same
  asymmetry this project's own zstd streaming phase already accepted for
  an analogous reason. A committed 367 KB fixture with 2,000 records
  (`edge_plist_array_spans_multiple_window_refills.plist`) locks in
  correctness across several real internal buffer refills, the same
  "small but big enough to force the boundary case" discipline
  `edge_gzip_multi_flush.csv.gz` already established.
