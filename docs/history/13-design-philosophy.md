## Design philosophy: trust observed data, not declared types

Every format has some way of telling you what type a column is — a CSV
library's inference, a JSON value's own type, Parquet's schema, SQLite's
declared column affinity. This tool treats all of those as *hints*, and
verifies them against the actual values wherever verification is possible.
That's the whole reason for `Current Type` vs `Ideal Type` as separate
columns, and it has caught real, format-specific data-loss bugs during
development that a naive "just show me the schema" tool would have missed
entirely:

- **CSV**: `pd.read_csv()`-style naive parsing silently turns `"02134"`
  into `2134` before you ever see it — `has_leading_zero` catches this by
  checking the raw string, and the note distinguishes "already lost" (numeric
  current type) from "just a heads-up" (already a string, nothing lost).
- **Excel**: writing `"02134"` through openpyxl/Excel converts it to the
  number `2134` *when the file is written* — same symptom, different root
  cause, correctly flagged as already-lost since there's nothing to recover
  at read time.
- **Parquet/Avro string columns**: the same value stored as a proper string
  type has genuinely lost nothing, and the notes say so.
- **SQLite**: type affinity is a suggestion, not a constraint — a column
  declared `REAL` can legally hold `TEXT`. `describe_sql_kinds` tracks the
  *actual* storage class per value, so this shows up as
  `mixed(String: 1, f64: 2)` instead of silently trusting the schema.
- **JSON/Avro schema drift**: the same field can be a string in one record
  and an integer in another. `describe_kinds` reports every observed type
  *with counts* (`mixed(String: 2, bool: 1)`), not just a flag that
  something's inconsistent — the counts tell you whether it's one bad
  record or a real 50/50 split.
- **Missing values never fake a type change.** Pandas upcasts a
  `int64` column with one `NaN` to `float64`; this tool never does that
  fakery anywhere, because nothing here uses NumPy-style arrays — a column
  with missing values just gets a `has missing values -> wrap in Option<T>`
  note alongside its real type.
- **CSV/TSV/fixed-width missing-value sentinels**: these three formats have
  no native null - every field is plain text, so a genuinely-missing value
  can only be an empty field or one of a handful of well-established
  placeholder conventions (`NA`, `N/A`, `NULL`, `None`, `NaN`, `-`, `?`,
  `unknown`, ...) - the exact same tokens pandas' `read_csv` treats as
  missing by default. Left unrecognized, a single stray `"NA"` in an
  otherwise-clean integer column used to derail `i64` detection for the
  *whole column* and undercount `missing_pct` at the same time - a real,
  reproducible loss, not a guess. `is_missing_sentinel` (matched
  case-insensitively against the trimmed field) catches this at read time
  in `columns_from_csv`/`columns_from_fixed_width`, the same place an empty
  field already becomes `None`. Deliberately *not* applied to JSON or any
  other format with a real native null - a JSON string field that literally
  contains `"NA"` (Namibia's ISO country code, notably) is a value someone
  chose to write, not a stand-in for absence.
- **Semantic type detection (UUID/Email/IPv4/IPv6/URL)**: five more
  `ideal_type` values beyond the storage-level ones, each backed by a fixed,
  unambiguous grammar rather than a fuzzy pattern - `is_uuid` checks exact
  length and dash positions, `is_ipv4`/`is_ipv6` lean on
  `std::net::Ipv4Addr`/`Ipv6Addr`'s own strict parsers, `is_email`/`is_url`
  are deliberately conservative (not RFC 5322/full-URL-grammar complete) so
  they only fire when there's no real ambiguity. Checked *before* the
  leading-zero heuristic in `suggest_ideal_type`, since leading-zero only
  looks at the first two characters and would otherwise misfire on a UUID
  that happens to start with a digit-then-digit prefix. All five map to
  `json-schema.org`'s own standard `format` keywords (`uuid`, `email`,
  `ipv4`, `ipv6`, `uri`) in `--output-format json-schema`, the same way
  `NaiveDate / DateTime` already maps to `format: date-time`. No new
  dependency: hand-rolled rather than pulling in `regex` (or a `uuid`/`url`
  crate) as an unconditional dependency of the *default* build, which today
  needs nothing beyond `std` for CSV/TSV/JSON — see "No DuckDB" below for
  why this project treats default-build dependency weight as worth
  protecting deliberately, not just incidentally.
- **Numeric formatting robustness**: `normalize_numeric_str` (feeding the
  existing i64/f64 parse checks, in place of the old bare
  `.replace([',', '$'], "")`) now also trims stray surrounding whitespace,
  recognizes parenthesized negatives (`"(123.45)"` → `-123.45`, standard
  accounting notation for a loss/deduction), strips `€`/`£`/`¥` alongside
  the existing `$`, and strips a trailing `%`. A stripped `%` gets its own
  note (`"'%' stripped from percentage values"`), kept separate from the
  existing `"numeric strings"` note - unlike currency/thousands-separator
  noise, a percentage changes what the number *means* (a column of `"45%"`
  becoming `45` is not the same claim as a column of `"$45"` becoming
  `45`), so the note says so explicitly instead of treating both as the
  same kind of formatting noise.

- **RFC 3339 / ISO 8601 timestamps with a 'Z' suffix or numeric offset**,
  e.g. `"2023-01-01T12:00:00Z"` or `"...+00:00"` - ubiquitous in JSON APIs,
  but unmatched by the older, offset-less `DATE_FORMATS` entries (which
  only covered the bare `"...T12:00:00"` form). `%.f` tolerates a value
  with no fractional seconds at all, and `%z` accepts a colon offset
  (`"+00:00"`) as well as the bare form (`"+0000"`) - both verified
  empirically against real chrono behavior before being relied on, per this
  project's usual practice, rather than assumed.
- **A much wider `DATE_FORMATS` list**: European/international dot-
  separated dates (`"15.01.2024"`, `"2024.01.15"`), full month names
  alongside the existing abbreviated (`%b`) forms (`"January 15, 2024"`,
  `"15 January 2024"`), RFC 2822/1123 - the HTTP and email `Date` header's
  own format (`"Mon, 15 Jan 2024 10:00:00 +0000"`) - Unix `date`/`ctime()`'s
  default textual format (`"Mon Jan 15 10:00:00 2024"`, also git log's
  default), Oracle's own default `NLS_DATE_FORMAT` (`"15-Jan-2024"` /
  `"15-Jan-24"`), two-digit-year variants of the existing `%m/%d`/`%d/%m`
  forms, datetime combinations with no seconds field (including the
  literal shape an HTML5 `<input type="datetime-local">` submits), and
  compact/"Basic" ISO 8601 with no punctuation at all
  (`"20240115T100000"`). Verifying RFC 2822 surfaced a detail worth
  confirming rather than assuming: chrono actually cross-validates the
  `%a` weekday token against the parsed date, rejecting e.g. a date
  correctly computed as a Monday if the string itself claims Tuesday,
  rather than treating `%a` as a shape-only three-letter token.
  Adding the two-digit-year forms surfaced a real, pre-existing
  correctness gap in chrono itself, not something newly introduced: `%Y`
  accepts variable-width numeric input while *parsing* (it only zero-pads
  to 4 digits on *output*), so `NaiveDate::parse_from_str("01/15/24",
  "%m/%d/%Y")` silently succeeds as `0024-01-15` - year 24 AD - rather than
  failing outright. Confirmed directly, not assumed, alongside the
  corresponding fact that made the fix free: `%y` correctly *rejects* an
  actually-4-digit year with a "trailing input" error rather than
  truncating it. `DATE_FORMATS` places every `%y` form immediately before
  its `%Y` counterpart specifically so a genuinely 2-digit year matches
  the honest interpretation first, while an already-4-digit year still
  falls through to `%Y` exactly as before - this ordering constraint is
  general to any future `%Y`-anchored entry that gains a `%y` sibling, not
  just the ones added here.
- **Time-of-day values with no date component** (`"14:30:00"`,
  `"2:30 PM"`) previously fell through every check straight to `String` -
  there was no time-only detection at all, only date/datetime.
  `matching_time_format`/`TIME_FORMATS` (parallel to
  `matching_date_format`/`DATE_FORMATS`) add a `NaiveTime` ideal type,
  mapped to json-schema's `format: time`.
- **Date/time detection now runs before the leading-zero heuristic**, not
  after. This fixed a real, pre-existing bug the time-of-day work above
  surfaced: `has_leading_zero` only inspects a value's first two
  characters, so a value like `"01/15/2024"` or `"09:00:00"` was being
  misclassified as "a numeric ID that lost a leading zero" before the
  date/time checks ever got a chance to run - even though the value fully,
  unambiguously matches a known date/time grammar. The more specific match
  now wins, the same principle already applied to placing UUID/Email/IPv4/
  IPv6/URL ahead of leading-zero.
- **Base-prefixed integer literals** (`"0x1A"`, `"0b1010"`, `"0o17"`) used
  to fall through to plain `String` with no note at all - `i64::parse`
  doesn't understand these prefixes. `parse_prefixed_int` recognizes them
  and resolves to `i64`, but deliberately *only* with an explicit `0x`/
  `0b`/`0o` prefix - a bare hex string with no prefix is exactly as
  ambiguous as a hash/opaque ID (see the UUID note above), so it's left
  alone.
- **MAC addresses** (`"00:1A:2B:3C:4D:5E"`, dash- or colon-separated) are a
  fixed IEEE 802 grammar - six exactly-2-hex-digit groups - checked ahead
  of IPv6 for the same "more specific match wins" reason as everything
  else in this list. Verified separately (not assumed) that this shape
  never parses as a valid `Ipv6Addr` in the first place (6 groups with no
  `"::"` is rejected by `std`'s own strict parser), so the two checks can
  never actually disagree on a real value regardless of ordering - the
  ordering just documents the intent.
- **IBAN and credit card numbers are checksum-validated, not shape-only.**
  `is_iban` implements the ISO 7064 mod-97-10 check (move the first 4
  characters to the end, expand each letter to its two-digit value, the
  result must be ≡ 1 mod 97 - computed digit-by-digit via a running
  remainder, since the expanded number is too big for a `u64`).
  `is_credit_card_number` implements the Luhn (mod 10) check. Both are
  meaningfully stronger evidence than a length/shape regex: a random digit
  string passes Luhn only 1 time in 10, and mod-97 similarly rejects the
  overwhelming majority of non-IBAN strings, so combined with the length
  bound there's essentially no false-positive risk - the same category of
  confidence UUID's fixed grammar already has, just via a checksum instead
  of a fixed dash pattern. Verified against three real IBANs (UK/Germany/
  France, including France's letter-containing BBAN) plus a deliberately
  corrupted checksum, and against several widely-published test card
  numbers, before being relied on.
- **ISBN-10, ISBN-13, and EAN-13/UPC-A barcodes** share one checksum
  function (`ean_check_digit_valid`) for the latter two: UPC-A is exactly
  an EAN-13 with an implicit leading zero (0 contributes nothing to the
  weighted sum either way, verified by hand against a real UPC-A number),
  and ISBN-13 is just a 978/979-prefixed EAN-13. ISBN-10 uses an older,
  different mod-11 scheme (`is_isbn10`), including its own quirk - the
  check digit can be the letter `X`, standing for 10. All three checked
  *ahead* of the broader-range Credit Card Number check, since they only
  match an exact 10/12/13-digit length: the more narrowly-scoped match
  should win a tie. That tie is real, not hypothetical - a 13-digit number
  can in principle satisfy both a card issuer's Luhn check and EAN-13's
  mod-10 check by coincidence, which is genuinely undecidable from the
  digits alone without domain context, the same category of irreducible
  ambiguity as a dotted-quad value being valid as both IPv4 and a version
  string (see below). Every checksum here was hand-verified against known-
  real numbers (a real EAN-13, a real UPC-A, two real ISBNs of the same
  book in both formats) plus a deliberately tampered one, before being
  relied on - not derived and trusted on the first attempt, since check-
  digit weighting is exactly the kind of arithmetic that's easy to get
  subtly wrong (an off-by-one in which position gets which weight).
- **SemVer** (`"1.2.3"`, `"2.0.0-beta.1"`, `"1.0.0+build.5"`) - a
  reasonably faithful but not 100%-spec-exhaustive check of semver.org's
  own grammar (MAJOR.MINOR.PATCH, each numeric with no leading zero unless
  the identifier is literally `"0"`, plus an optional `-prerelease` and/or
  `+build` suffix). Deliberately requires exactly 3 dot-separated core
  components so it can never collide with `is_ipv4`'s 4-octet grammar -
  but it carries the exact same kind of irreducible ambiguity IPv4 already
  has with a dotted version string: a plain 3-part dotted numeric code
  that isn't actually a software version is indistinguishable from a real
  one at the string level, and there's no column-name-based guessing here
  to break the tie.
- **Embedded JSON in a text cell** - a CSV/text value that's itself a
  serialized JSON object or array (`is_embedded_json`, via `serde_json`,
  already a core dependency - no new one needed). Deliberately excludes a
  bare scalar (`"5"`, `"true"`, `"\"hello\""` are all technically valid
  JSON too), since those are already correctly handled by the numeric/bool
  checks - this only fires on the object/array case those can't already
  explain. `ideal_type` stays `String` (it genuinely still is one), but
  gets a note flagging it's worth parsing separately - the same treatment
  a genuinely-nested source column already gets in `profile_json_path`
  (`"nested value (array/object) - consider flattening before typing"`),
  just discovered from the string content instead of the format's own
  type system.
- **Literal `"infinity"`/`"nan"` text silently became a clean-looking f64
  column with zero warning** - a real bug found via adversarial testing,
  not a hypothetical. Rust's own `f64::from_str` accepts `"inf"`,
  `"infinity"`, and `"nan"` (any case, optionally signed) as legitimate
  IEEE-754 values, not a parse error, so a stray `"Infinity"` typed into an
  otherwise-clean numeric column (a serialization bug, an overflow marker
  from another system, a human data-entry mistake) sailed straight through
  to `ideal_type: f64` with nothing to indicate anything was unusual.
  `ideal_type` still resolves to `f64` - it genuinely is a legal float
  value, and some domains do use ±infinity deliberately - but the f64
  branch of `suggest_ideal_type` now checks `!f.is_finite()` on every
  parsed value and appends an explicit note when it fires, so the surprise
  is disclosed rather than hidden.
- **A column of digit strings too large for `i64` silently lost precision
  as f64, also with zero warning** - the second bug adversarial testing
  found. Once a value's magnitude overflows `i64` (~9.2e18) it falls
  through to the f64 check, but f64 can only represent integers *exactly*
  up to 2^53 (~9e15) - three orders of magnitude smaller - so the fallback
  silently rounds real digits away. `is_plain_integer_literal` identifies a
  value that's a bare integer literal (no `.`, no exponent) which
  *individually* failed `i64::parse` (not just present in a column some
  *other*, differently-shaped value blocked from the i64 branch - the two
  are easy to conflate and an earlier draft of this fix did exactly that,
  caught by `suggest_ideal_type_does_not_flag_precision_loss_for_ordinary_i64_sized_values`)
  and adds a note when it does, since by construction such a value is
  already too large for `i64`'s range, which is itself well past f64's
  exact-integer range - precision loss is guaranteed, not just risked.
- **A dedicated adversarial/robustness test suite** exists specifically to
  keep catching this class of bug. It covers three things distinct from
  the correctness tests above: (1) every validator survives a grab-bag of
  hostile input - empty strings, control characters, multi-byte unicode
  including 4-byte emoji, SQL/shell/template-injection-style payloads, and
  a 100,000-character string - without panicking, regardless of what it
  returns; (2) `is_iban` and `normalize_numeric_str` both do raw
  byte-offset string slicing (`&s[4..]`, `&s[1..len-1]`) that's only safe
  because a preceding check guarantees the bytes at those offsets are
  single-byte ASCII - proven directly with adversarial multi-byte input at
  exactly those code paths, not just reasoned about; (3) every checksum
  and fixed-grammar check is proven to genuinely discriminate, not just
  check shape - a real, valid IBAN/credit-card/ISBN-10/ISBN-13/EAN-13
  number with exactly one digit tampered is confirmed rejected, and
  `suggest_ideal_type`'s `.all(...)` semantics are confirmed to veto a
  whole column's classification on a single non-conforming value (a
  "mostly UUIDs" column is not a trustworthy UUID column) rather than
  taking a majority vote.
- **A deeply-nested XML document could crash the whole process with a real
  stack overflow, not a handled error** - a third bug this project's
  adversarial-testing practice found directly, the same way the infinity/
  NaN and i64-precision-loss bugs below were found: not reasoned about in
  advance, but discovered by deliberately trying to break the tool.
  `malformed_deeply_nested.json` already proved JSON survives unbounded
  nesting depth cleanly, so the natural adversarial question was whether
  every *other* nested format (TOML, YAML, MessagePack, CBOR, XML) had the
  same protection - each format's own parsing crate was checked directly
  rather than assumed safe by analogy, and every one of them does have an
  explicit recursion/depth guard **except** `xmltree`, confirmed by
  actually constructing a 50,000-level-deep adversarial XML document and
  watching the compiled binary abort with a genuine stack overflow.
  `xml_nesting_too_deep` (see the Architecture section's XML paragraph)
  closes this with a pre-parse scan that refuses anything nested past a
  fixed depth, restoring the same "clean error, never a crash" contract
  every other format already had - verified not to false-positive on
  legitimate complex XML either (comments/CDATA containing literal
  `<`/`>` characters, self-closing tags, thousands of wide-but-shallow
  siblings).
- **Avro's `timestamp-millis`/`-micros` logical types were silently reduced
  to opaque epoch integers, and `decimal` rendered as unusable Rust Debug
  output** - found while checking whether files produced by cloud-platform
  data services (Kinesis Firehose, Event Hubs Capture, Pub/Sub, all of
  which lean on Avro logical types for timestamps and precise numerics)
  actually read correctly, not by auditing the code in the abstract.
  `avro_value_to_json`'s old match arm merged `TimestampMillis`/
  `TimestampMicros` in with plain `Long` (`AvroValue::Long(i) |
  AvroValue::TimestampMillis(i) | ... => JsonValue::Number((*i).into())`),
  discarding the exact semantic information the schema's logical-type
  annotation exists to carry - a real, if quieter, cousin of the leading-
  zero and infinity/NaN bugs elsewhere on this list: the schema *told* the
  reader this was a timestamp, and the reader threw that away anyway. The
  Decimal case was worse - `apache_avro::types::Value`'s catch-all fallback
  (`other => JsonValue::String(format!("{other:?}"))`) rendered a decimal
  field as `"Decimal(Decimal { value: 12345, len: 2 })"`, confirmed by
  actually writing an Avro file with a `decimal` field and reading it back.
  Both are fixed now (see the Architecture section's Avro paragraph) and
  verified against positive, negative, zero, and zero-padded-fraction
  decimal values, plus the same logical type nested inside a record, an
  array, and a nullable union, to prove the schema co-recursion resolves
  scale correctly at every nesting shape it could plausibly appear in, not
  just the flat top-level case that was tested first.
- **`\N` (literal backslash-N) joined the missing-value sentinel list** -
  not a bug, but a genuine gap found the same way: checking what cloud
  data-warehouse export tools actually write for NULL. MySQL's `SELECT
  INTO OUTFILE`, Hive's default text SerDe, and Redshift's `UNLOAD ...
  NULL AS '\N'` all use it, and none of pandas' own default `na_values`
  (which the rest of this list deliberately mirrors) happen to include it -
  so this one entry is justified on its own real-world-convention merits
  rather than by that usual "matches pandas" reasoning.
- **Hex colors and IMEI** - two more precise, low-risk checks. `is_hex_color`
  is the `parse_prefixed_int` pattern again: a `#` prefix
  plus exactly 3/4/6/8 hex digits (RGB/RGBA/RRGGBB/RRGGBBAA) is essentially
  zero-ambiguity, checked at the very top of `suggest_ideal_type` alongside
  the other prefix-disambiguated checks. `is_imei` reuses
  `luhn_checksum_valid` directly rather than a second implementation - an
  IMEI is a 15-digit Luhn-checksummed identifier, the exact same algorithm
  a credit card number uses, just at a fixed length - checked ahead of the
  broader-range credit card check for the same narrower-match-wins-a-tie
  reason ISBN/EAN already are. Verified against a real, widely-cited
  reference IMEI (`"490154203237518"`) plus a tampered counterpart, and
  both fixtures (`type_detection.csv`, `adversarial.csv`) got matching
  valid/near-miss columns as part of the same change, not added later -
  every new type in this project now gets its near-miss coverage
  immediately, per the adversarial-testing section above.
- **JWT (JSON Web Tokens)** - three dot-separated base64url segments where
  the header and payload segments must each decode to a valid JSON
  *object* (RFC 7519 defines both as always objects). This is a much
  stronger signal than "three base64-ish segments separated by dots" -
  proven directly by a test where all three segments are individually
  valid base64url but decode to plain text, not JSON (`is_jwt` correctly
  rejects it). `base64url_decode` is hand-rolled (RFC 4648 §5) rather than
  adding the `base64` crate as an unconditional dependency of the default
  build - the same UUID/email/URL/hex-color tradeoff made throughout this
  file. The signature segment is intentionally only checked for a valid
  base64url charset, never decoded as JSON - it's arbitrary bytes by
  design (an HMAC or signature), not structured data. Verified against
  jwt.io's own canonical example token.
- **Geographic coordinate pairs** (`"40.7128,-74.0060"`) - deliberately the
  most conservative check in the file, and checked *last* among the
  "precise grammar" tier for exactly that reason. Unlike everything else
  above it, there's no checksum or fixed prefix ruling out coincidence: a
  plain pair of small decimals is structurally identical to a real
  coordinate. Requiring a decimal point in *both* components (real
  coordinate data essentially always carries fractional precision) plus
  the standard ±90/±180 range rules out plain integer pairs and
  out-of-range values, but doesn't eliminate the ambiguity - "1.5,2.5"
  still passes. This tradeoff was made deliberately and with the user's
  explicit awareness (flagged as the most ambiguous of a batch of four
  candidates before it was picked), the same spirit as the IPv4-vs-
  version-string and SemVer ambiguities already documented above:
  disclosed and accepted, not hidden.
- **Hash-digest length is a note, deliberately never a type promotion.**
  `hash_digest_kind` classifies a value by exact hex-digest length alone
  (MD5=32, SHA-1=40, SHA-256=64 hex chars) - checked *after* geographic
  coordinates, i.e. dead last, because there's even less signal here than
  anywhere else in the file: no checksum, no prefix, not even a range
  constraint, just "this many hex characters." A bare, undashed UUID is
  itself exactly 32 hex characters, so this would misfire constantly if
  promoted to a confident type the way UUID/IMEI/IBAN are. Instead it only
  ever adds a note to an otherwise-plain `String` column
  (`"matches MD5 hex-digest length (32 hex chars) - shape only, not a
  validated hash"`) - informative without asserting something the tool
  can't actually verify. Requires every value in the column to share the
  *same* digest length, not just "some hex-shaped length" - a column
  mixing a 32-char and a 40-char value doesn't get the note either,
  confirmed by a dedicated adversarial fixture column.
- **VIN (Vehicle Identification Number)** - the most algorithmically
  complex check in this file: 17 characters, transliterated through
  NHTSA's own letter-to-digit table (I/O/Q are never valid VIN characters
  at all, excluded from the standard itself to avoid confusion with
  1/0/0), each multiplied by a fixed per-position weight, summed and
  reduced mod 11 - the result must equal the check digit at position 9
  (itself weighted 0, since it's what's being checked against, not part of
  the sum). Given the complexity, this got extra-careful verification: the
  canonical reference VIN used throughout VIN-checksum documentation
  (`"1HGCM82633A004352"`) was recomputed *by hand*, digit by digit, not
  just trusted from `is_vin`'s own output - the full working is preserved
  as a comment directly above the test that encodes it
  (`is_vin_validates_the_canonical_reference_vin_and_rejects_a_tampered_one`).
  This is honestly a smaller verification set than IBAN/ISBN got (which
  were checked against 3+ independent real numbers) - a second recalled
  VIN failed validation during development and was discarded rather than
  investigated, specifically *because* it couldn't be confirmed as a real,
  correctly-issued VIN (recalled from memory, not sourced), so it wasn't
  trustworthy evidence either way. Checked ahead of the credit card number
  range for the same narrower-match-wins-a-tie reason as ISBN/EAN/IMEI.

- **CIDR notation** (`"192.168.1.0/24"`, `"2001:db8::/32"`) - the cheapest
  addition in this file: `is_cidr` reuses `is_ipv4`/`is_ipv6` directly for
  the address part, and just adds the prefix-length range CIDR notation
  itself defines (0-32 for IPv4, 0-128 for IPv6). No new parsing logic, no
  new ambiguity beyond what IPv4/IPv6 already carry.

- **ULID** - 26 Crockford-base32 characters encoding a 128-bit value (48-bit
  timestamp + 80 bits of randomness), a growing alternative to UUID.
  `26 * 5 = 130` bits, 2 more than the 128 actually used - those 2 extra
  bits live at the top of the first character, so a real, non-overflowing
  ULID's first character can only be `'0'`-`'7'`, never `'8'` or higher.
  This detail is checked (not just the alphabet and length), and is
  flagged honestly as a smaller-confidence detail than most of this file:
  it's widely documented in the ULID spec itself and the canonical example
  starts with `'0'`, but if it were ever misremembered the failure mode is
  a false negative (falls back to `String`), the safe direction. Checked
  *ahead of* `parse_prefixed_int` further down: a ULID beginning `"0X..."`
  (a real, valid Crockford digit sequence) would otherwise get intercepted
  by the `"0x"` hex-literal prefix check first, since that only needs a
  2-character match versus this check's full 26 - a concrete instance of
  the same "more specific match wins" principle applied throughout this
  file.

- **WKT (Well-Known Text) geometry** (`"POINT(30 10)"`,
  `"LINESTRING(30 10, 10 30, 40 40)"`) - a real OGC keyword followed by a
  balanced, parenthesized body containing only coordinate-safe characters.
  Deliberately structural, not a full WKT parser - it doesn't validate a
  well-formed ring/point-count, just that the keyword is real and the body
  is balanced. *(Superseded in Gap audit 3: `geometry_support` now reads the full recursive
grammar, collections included, so the exclusion below no longer holds.)*
**`GEOMETRYCOLLECTION` was deliberately excluded from the
  keyword list**, and this was found empirically, not just reasoned about
  in advance: unlike the other six WKT types, its body legitimately nests
  *other* geometry keywords (`"GEOMETRYCOLLECTION(POINT(4 6))"`), which
  isn't just coordinate characters - a real fixture value with it caused
  the whole test column to fail the coordinate-only character check the
  first time this was tried. Properly supporting it needs actual recursive
  parsing, a meaningfully bigger scope than "keyword + balanced coordinate
  body." Rather than either overclaim support that silently breaks on
  nesting, or loosen the character check for every keyword (raising
  false-positive risk for the other six), it's just left out - a
  `GEOMETRYCOLLECTION` value falls back to `String`, confirmed by its own
  test. Checked well ahead of the weaker `is_lat_lon_pair` check, since the
  OGC keyword is a much stronger, more specific signal.

- **Cron expressions** (`"0 0 * * *"`, `"*/15 * * * *"`) - a standard
  5-field schedule (minute/hour/day-of-month/month/day-of-week), each
  field a `*`, a number, a comma-separated list, a range `N-M`, or a step
  `*/N`/`N-M/N`, each checked against its field's real valid range (minute
  0-59, hour 0-23, day-of-month 1-31, month 1-12, day-of-week 0-7 where
  both 0 and 7 mean Sunday). Deliberately does not support named months/
  weekdays (`JAN`, `MON`, ...) - kept to the numeric grammar most cron
  implementations share, rather than a larger, harder-to-verify keyword
  table (a false negative just falls back to `String`). Checked at the
  same tier as `is_lat_lon_pair`, and carries the same kind of disclosed,
  irreducible ambiguity: five arbitrary small integers in range
  (`"1 2 3 4 5"`) are indistinguishable from a real cron schedule - no
  checksum or prefix rules out coincidence here either.

- **Boundary-value tests are a distinct category from near-miss tests, and
  both exist.** A near-miss test (already covered throughout this file)
  proves a value just *past* a valid range is rejected; a boundary test
  proves the *inclusive* edge of that same range is still accepted -
  every range check in this file uses `..=`, and that's exactly where an
  accidental `<` instead of `<=` would hide, silently. Covered: IPv4's
  `0.0.0.0`/`255.255.255.255`, IPv6's all-zero/all-`f` forms, CIDR's `/0`
  and `/32`/`/128`, a credit card at exactly 12 and exactly 19 digits
  (both Luhn-valid, constructed and verified via a throwaway harness, not
  assumed), an IBAN at exactly 15 and exactly 34 characters (mod-97-valid,
  same verification discipline), `is_lat_lon_pair` at exactly ±90/±180,
  every cron field at its real minimum and maximum simultaneously
  (`"0 0 1 1 0"` and `"59 23 31 12 7"` - note day-of-week 7 meaning Sunday,
  the same as 0, is exercised specifically), the actual decision
  boundary behind the i64-overflow precision-loss note (`i64::MAX` itself
  gets no note since it fits exactly, `i64::MAX + 1` does - not an
  arbitrary digit-count threshold, the literal boundary the code checks),
  and the category-detection threshold's two independent edges (unique
  value count crossing exactly 50 with the ratio held fixed and tiny; the
  uniqueness ratio crossing exactly 5% with the unique count held fixed at
  10 - the check is a strict `<`, so precisely 5.0% is confirmed to *not*
  count).

- **A title/banner row above the real header - a common shape in
  human-authored spreadsheets exported to CSV - used to silently become the
  header itself, demoting the real header row to a data value.** Found via
  real-world testing rather than reasoned about in advance: a public,
  35,000-row salary survey (Ask A Manager's) has an instructions banner
  line above its real header, and independently, the HPI Pollock data-
  loading benchmark's own `file_preamble.csv` fixture (from its survey of
  245,000+ real open-data-portal CSVs) showed the exact same shape - two
  unrelated real-world sources landing on one bug. `detect_preamble_rows`
  fixes this the same way every other heuristic in this file is held to a
  confident-signal bar: it only ever fires on row *structure*, never on
  cell content or column-name guessing. A leading row counts as preamble
  only if it has at least two fields and at most one of them is non-empty
  (a real header virtually always names every column; requiring >= 2
  fields specifically rules out misreading a genuine single-column
  dataset, whose every row is trivially "1 of 1 fields populated"), and
  the run of such rows must be immediately followed by a row where *every*
  field is populated - the strongest available signal that row is the
  real header rather than just another sparse one. `MAX_PREAMBLE_SCAN`
  (5) bounds the run so a genuinely sparse dataset can never have an
  unbounded chunk silently skipped, and a header that legitimately has an
  empty/unlabeled column correctly leaves auto-detection off rather than
  misfiring (verified via a dedicated test) - either signal failing to
  hold leaves `skip_rows` at 0, the same old behavior, rather than
  guessing. Auto-detection only runs when `--skip-rows` isn't given
  explicitly, and always discloses what it did to stderr (`detected N
  preamble row(s) before the header - skipping`) rather than silently
  changing the output - the same "never hidden" treatment every other
  auto-behavior in this file gets (compare content-based format sniffing).
  Implementing `--skip-rows` correctly surfaced a real, separate bug of
  its own along the way: seeking a fresh strict (non-flexible) `csv::Reader`
  to resume past the skipped rows calls the crate's own `byte_headers()`
  internally, which - confirmed directly against the `csv` crate's own
  source (`Reader::seek`, `ReaderState::add_record`), not assumed - reads
  a record from *byte 0 of the file* purely to populate its own cache
  before the seek happens, silently seeding the crate's internal
  ragged-row tracker from whatever that first record's field count was
  (the preamble's, not the header's) and never re-seeding it from the real
  header afterward. On a real file whose header and data rows happen to
  have different field counts (also found via the same real-world sweep,
  not hypothesized - three files hit this exact shape), this let a
  genuinely ragged row silently pass through instead of erroring, causing
  an out-of-bounds panic downstream rather than the clean error this
  project always guarantees for malformed CSV. The fix sidesteps the
  crate's internal state machine entirely rather than fighting it: the
  resumed reader is `flexible(true)`, and every record's length is checked
  explicitly against `headers.len()` in this project's own code - stating
  the actual invariant ("every row matches the header") directly instead
  of depending on which record happened to seed an internal tracker first.
  A follow-up, more exhaustive real-world pass (running the *entire*
  crawled-CSV survey rather than a sample, after an initial pass had
  mistakenly only sampled part of a related pollution corpus - see "Real-
  world corpus validation" below) went back to those same three files that
  had just been turned into a clean error by the fix above, and asked
  whether that error was actually correct or just the best this project
  could do at the time. It wasn't: all three are a genuine, common,
  parseable shape - a scientific/numeric export where line 1 is a row
  count, not a header (`"868\n0,0.0\n0.0025,0.0992676486197\n..."`), not
  corrupted data. Signal A above can't catch this - the line is a real,
  non-empty value, not padding, so it never qualifies as a candidate under
  that signal's rules. A second, independent signal (also gated behind
  `MAX_PREAMBLE_SCAN`) instead trusts a field-count mismatch between the
  leading row and a *stable* run of what immediately follows - every one
  of the next several rows sharing one consistent field count, not just
  the very next row, specifically so a single coincidentally-matching
  neighbor in an otherwise-genuinely-ragged file can't trigger it (a
  dedicated test locks this in: a body that agrees for two rows and then
  diverges on the third must not fire). Requiring at least 3 corroborating
  body rows before trusting the mismatch is the same "don't act on weak
  corroboration" discipline used elsewhere in this list (compare the
  hash-digest-length note, which never promotes to a real type on shape
  alone). With both signals in place, every one of the 3,712 real files in
  Pollock's own crawled survey now resolves successfully - zero errors,
  zero panics.

- **The JSON reader used to reject the majority of valid JSON documents it
  could have profiled - a top-level array of scalars, or a hand-authored/
  pretty-printed single object spanning multiple lines - with "expected an
  array of objects"/"expected one JSON object per line".** Found via a
  real-world sweep against `nst/JSONTestSuite`, a JSON parser conformance
  corpus (played the same role for the JSON reader this pass that the HPI
  Pollock benchmark played for CSV): only 13 of its 95 valid-JSON test
  files were accepted before this fix. Two distinct, additive gaps, both
  closed without weakening what the reader already correctly rejects
  (`serde_json` itself still does 100% of actual JSON *syntax* validation
  - nothing here second-guesses that):
    1. **Top-level array/stream of non-object values** (`[1, 2, 3]`, or
       one bare ID per line) has no field names to extract as columns, but
       is still a genuine single column of data - the same "no natural
       row-record shape, so treat what's there as one column" choice a
       headerless CSV (`file_no_header.csv`, see above) and NumPy's plain
       1D array (`columns_from_npy`) already make elsewhere in this file.
       `columns_from_json` now checks whether every top-level value is an
       object; if not, the whole set is profiled as a single `"value"`
       column through `profile_json_path` - the exact same recursive
       engine an already-nested array-of-scalars sub-column goes through,
       so a mixed scalar/object array gets the same documented "no partial
       credit" and object-fields-still-recursed treatment at the top level
       that it already got when nested. One real gotcha caught before it
       shipped: `profile_json_path` expects its caller to have already
       filtered nulls out of the `values` it's handed (its own existing
       recursive call site does this) - `unwrap_arrays` only drops nulls
       it finds *inside* a nested array, not from a flat top-level list -
       so the new top-level call site filters nulls itself; skipping that
       would have been a real, reproducible panic on `[1, null, 3]`, not
       a hypothetical, caught by reasoning through the existing contract
       before trusting it rather than after.
    2. **A single JSON document that doesn't start with `[`** (almost
       always an object) was unconditionally treated as JSON Lines mode
       and split by newline - fine for a *compact* single-line object,
       but a pretty-printed one (`{\n  "a": "b"\n}`, the overwhelmingly
       common shape for a hand-authored config or a response saved to
       disk by any JSON-pretty-printing tool) then fails line-by-line,
       since `"{"` alone isn't valid JSON. `read_json_values` now tries
       parsing the *whole* content as one JSON value first - the same
       "whole document = one record" choice TOML and YAML's single-
       mapping mode already make for their own single-document shapes -
       and only falls through to per-line parsing if that fails. This is
       provably a pure fallback, not a competing interpretation: a
       genuine multi-record JSON Lines stream *must* fail the whole-
       content parse, since `serde_json::from_str` rejects trailing
       content after a complete value ("trailing characters" - confirmed
       directly against the crate before relying on it, not assumed).
  With both fixes, `JSONTestSuite`'s valid-JSON files go to 95/95 accepted
  (its invalid-JSON and implementation-defined-edge-case files are
  unaffected - still 186/188 correctly rejected, and 35/35 survive without
  a panic, exactly as before), and a separate real-world sweep against 43
  genuinely nested JSON/JSONL datasets from the RealNest benchmark
  (real-world GitHub Archive events, AWS public blockchain and genomics
  data, OpenStreetMap, cord-19 research-paper parses - up to 14,703
  flattened columns on the deepest one) completed with zero failures and
  zero panics, confirming the recursive flattening engine holds up on
  real production-scale nested payloads, not just synthetic fixtures.

- **The YAML reader had the exact same "must be a mapping" gap the JSON
  reader had, found the same way** - a real-world sweep, this time against
  `yaml/yaml-test-suite` (the YAML spec compliance corpus, playing the
  same role for YAML this pass that JSONTestSuite played for JSON): a
  top-level sequence of scalars, or a bare top-level scalar document, was
  rejected with "expected each YAML document/record to be a mapping" even
  though both are real, valid, unambiguous YAML. Before the fix, only
  137/312 of the suite's valid-YAML cases were accepted; `columns_from_yaml`
  now applies the identical fallback the JSON reader already uses - bridge
  every document/sequence-element to `serde_json::Value` first via the
  existing `yaml_value_to_json`, then check whether *all* of them are
  objects; if not, profile the whole set as one `"value"` column through
  `profile_json_path`, same as a top-level JSON array of scalars. After:
  231/312 accepted (94 more, exactly the count of mapping-shape
  rejections found), zero panics throughout, and the invalid-YAML bucket
  essentially unaffected in spirit - still 72/94 correctly rejected by
  the underlying parser itself. `yaml_document_to_record`, the helper that
  used to enforce the mapping-only rule, is gone entirely rather than kept
  around unused - the mapping check it did is now just one path through
  the shared JSON-shaped dispatch, not a separate gate.

  The remaining gap is real but out of scope: 81 of the suite's valid-YAML
  cases still fail, and a further 22 of its invalid-YAML cases are
  incorrectly accepted - both are the underlying `serde_norway` crate's
  own YAML-1.2-spec-compliance limits (complex mapping keys, certain
  directive/tag combinations, lenient handling of missing whitespace
  before comments, tabs in block context, and similar corners), not a gap
  in this project's own code. Every remaining failure was checked
  individually (error text like `"did not find expected ..."`, `"found
  unknown directive"` - genuine parser-level rejections, not something
  downstream of a successful parse) to confirm this before accepting it
  as a boundary rather than chasing it - the same "delegate real parsing
  to the crate, don't reimplement it" principle behind not writing a CSV
  dialect sniffer or a second JSON validator anywhere else in this file.
  Separately verified against 128 real Kubernetes manifests from the
  ContainerSolutions/kubernetes-examples collection (ConfigMaps, Services,
  NetworkPolicies, Istio resources, and more) - zero failures, zero
  panics, confirming the fix holds on genuine production YAML and not
  just synthetic spec-compliance fixtures.

- **A Parquet/Arrow file with one Map column whose keys aren't strings
  used to fail to read entirely, losing every other column in the file
  along with it - even columns with nothing wrong with them.** Found via a
  real-world sweep against the official `apache/parquet-testing` corpus
  (its `data/` directory: 79 files that should all read cleanly). Root
  cause: `Map<Int32, T>` (or any non-UTF8 key type) is legal Parquet and
  Arrow, but `arrow::json::writer::ArrayWriter` - the crate's own JSON
  writer this project bridges nested columns through - refuses to
  serialize it at all ("Only UTF8 keys supported by JSON MapArray
  Writer"), and the old code ran that writer once over the *entire batch*
  (every nested column together), so one unsupported column's error
  aborted the whole read. `arrow_batch_to_json_rows` now tries that fast,
  whole-batch path first (the common case, unaffected), but on failure
  falls back to converting each nested column through its own isolated
  single-column `ArrayWriter` call - a column that still can't be
  converted gets a clean, disclosed note
  (`"nested content could not be converted for typing: ..."`) on just
  that column, while every other column in the file profiles normally.
  This is the same principle behind every other partial-failure case in
  this file (a "mostly UUID" column still isn't silently promoted, a
  mixed scalar/object array still types its object portion) applied to a
  new axis: one column's *format-level* unsupportability shouldn't cost
  the rest of an otherwise perfectly readable file.

  The same sweep also found a related but separately-caused failure:
  `nested_structs.rust.parquet` failed with `"Invalid timezone \"UTC\":
  only offset based timezones supported without chrono-tz feature"` -
  Arrow's JSON writer needs the IANA timezone database to resolve a
  *named* timezone (as opposed to a raw numeric offset like `+00:00`) on
  a Timestamp column, and this project's `arrow` dependency didn't enable
  that optional feature. Checked before assuming it was expensive
  (`cargo tree` before/after): enabling `chrono-tz` on the `arrow`
  dependency adds exactly three crates (`chrono-tz`, `phf`, `phf_shared`)
  - nothing like the DuckDB or SPSS dependency-weight tradeoffs elsewhere
  in this file - so it was simply turned on rather than worked around.

  The remaining 4 of the 79 `data/` files still fail (`alp_extended.zstd`
  - an experimental encoding this version of the `parquet` crate doesn't
  yet decode; `dict-page-offset-zero` and `large_string_map.brotli` -
  page/buffer-decoding errors; `nation.dict-malformed` - an `EOF: Invalid
  page header`, consistent with its name), and 7 of the 22 intentionally
  adversarial files in `bad_data/` (named after real `apache/arrow-rs`
  GitHub issues - corrupted dictionary sizes, out-of-range offsets,
  oversized primitives) are still accepted rather than rejected. Every
  one of these was confirmed to fail (or succeed) *before* this project's
  own bridging/typing code ever runs - inside the `parquet`/`arrow`
  crate's own metadata parsing or batch decoding - so, same as the
  YAML-1.2-spec-compliance gap above, these are the underlying crate's
  own decoding limits, not this project's, and zero panics were produced
  by any of them either way.

- **Two more real gaps, found the same way, this time for Avro**: a
  real-world sweep combining the Apache Avro project's own interop test
  data with the widely-used "userdata" sample Avro dataset (real-shaped
  synthetic user records - names, emails, IPs, credit card numbers,
  registration timestamps). Before any fix, 10 of 19 files read
  successfully, zero panics.
    1. **Every file compressed with Snappy - Avro's most common
       production codec, especially in Kafka/Hadoop pipelines - failed
       outright** (`"Codec 'snappy' is not supported/enabled"`), including
       all 5 real userdata files and the Apache Avro project's own
       `weather-snappy.avro`/`weather-zstd.avro` interop fixtures (zstd
       failed the same way). `apache-avro`'s `snappy` and `zstandard`
       features weren't enabled. Checked the cost before assuming it was
       expensive, the same discipline the Parquet `chrono-tz` fix above
       used: `zstd` dedupes for free (this project already depends on the
       exact same version, `0.13.3`, for its own top-level `--features
       zstd`), and enabling both together adds exactly two more crates
       (`crc32fast`, `snap`) - cheap enough to simply turn both on.
    2. **A non-record top-level Avro schema was rejected outright** - the
       same "must decode to an object" gap the JSON and YAML readers had,
       found in the exact same corpus: the Apache Avro project's own
       "hello world" RPC interop fixture decodes to the bare string
       `"Hello World"`, not an object, and `columns_from_avro` bailed with
       `"expected each Avro record to decode to an object"` rather than
       accepting it. Fixed with the identical fallback already used for
       JSON/YAML: collect every decoded value first, and if not all of
       them are objects, profile the whole set as one `value` column
       instead of rejecting a real, valid Avro file.
  With both fixes, all 19 files in the combined corpus succeed. Spot-
  checking the real userdata output by hand also confirmed something
  worth recording as a *non*-finding: its `email` column stays plain
  `String` rather than resolving to `Email`, which looked at first like a
  possible gap - checked directly (`is_email` correctly accepts every
  real domain shape in the dataset, including ones with digits and
  hyphens like `163.com`/`t-online.de`/`51.la`) before concluding the
  real cause is a handful of genuinely empty-string email values mixed
  into the column, which correctly veto the whole column under this
  project's existing "no partial credit" rule (see `is_email`'s entry in
  the list above) - the heuristic was already doing exactly the right
  thing, not a bug to fix.

- **MessagePack and CBOR had the exact same "must decode to a map" gap
  JSON, YAML, and Avro all had** - both bridge into the same
  `serde_json::Value` shape those three do, so once the bug class was
  known, checking the other two bridge formats directly (rather than
  assuming it was JSON/YAML/Avro-specific) was the obvious next step, and
  it was there in both. Found with genuine, real-shaped data: a bare
  top-level array of five sensor-reading floats
  (`[23.5, 24.1, 23.8, 22.9, 24.4]`, modeling the IoT/telemetry payloads
  both formats are commonly chosen for specifically because they're
  compact binary encodings) failed outright on both readers with
  `"expected each MessagePack/CBOR record to decode to a map"`, even
  though the identical shape had already been fixed for JSON and YAML.
  Fixed with the same fallback: collect every decoded top-level value
  first, and if not all of them are objects, profile the whole set as one
  `"value"` column via `profile_json_path` (with top-level nulls filtered
  out first, the same precondition every other caller of that function
  already satisfies) instead of rejecting a real, valid file.

  This pass also surfaced a genuine format-specific quirk in the existing
  adversarial coverage, not a new bug: `malformed_garbage.msgpack` (the
  "readable text, wrong structure" convention every other format's
  `malformed_garbage.<ext>` fixture relies on) turns out not to be invalid
  MessagePack at all. MessagePack's positive-fixint encoding defines the
  single-byte range `0x00`-`0x7f` as meaning the integer of that same
  value - byte-for-byte identical to the 7-bit ASCII range, so any plain
  ASCII text is, by construction, already a legal MessagePack value
  stream (a sequence of small non-negative integers: `'t'` = 116, `'h'` =
  104, `'i'` = 105, ...). The fixture's test only ever passed by accident,
  via the unrelated "must decode to a map" bail this fix removes - not
  because the bytes were genuinely malformed. `malformed_msgpack_fails_cleanly`
  now points at a new `malformed_truncated.msgpack` fixture (a `str8`
  header declaring a 200-byte string with only 3 bytes actually supplied -
  a real, verified-to-error truncation) instead, and the original
  fixture's surprising-but-correct decode is its own locked-in test rather
  than an accidental pass. CBOR's own `malformed_garbage.cbor` needed no
  equivalent fix - confirmed, not assumed, that it still fails cleanly
  after this change: CBOR's major-type encoding (the top 3 bits of each
  byte select the type) doesn't share MessagePack's coincidental overlap
  with printable ASCII.

- **RFC 2822 dates with a literal named zone (`"GMT"`) instead of a
  numeric offset were left as plain `String`.** Found via a real-world
  sweep of live RSS feeds: BBC News's `<pubDate>` field uses
  `"Mon, 15 Jan 2024 10:00:00 GMT"`, not the `+0000` form the existing
  RFC 2822 entry already handled - and this isn't an outlier convention,
  it's what RFC 7231's own HTTP `Date`-header "IMF-fixdate" grammar
  mandates. Confirmed directly before assuming it: chrono's `%z` rejects
  `"GMT"` outright ("input contains invalid characters" - it's a named
  zone, not a numeric offset, and `%Z` is display-only in chrono, not
  reliable for parsing), but a literal `"GMT"` written directly into the
  format string matches it as plain text, which is exactly correct here
  since GMT's offset is always zero - nothing is lost treating the result
  as naive. A new `DATE_FORMATS` entry
  (`"%a, %d %b %Y %H:%M:%S GMT"`) handles it, kept as a separate entry
  from the numeric-offset RFC 2822 form rather than trying to make one
  format string cover both (a column mixing the two shapes correctly
  matches neither, the same "no partial credit" rule the rest of this
  file already applies everywhere else - confirmed by a dedicated test).
  Two of the three real feeds swept (NASA, Hacker News) already used the
  numeric-offset form and needed no fix; only BBC's did - a reminder that
  "found in one real source out of three" is still worth fixing when the
  source in question is backed by the actual HTTP spec, not treated as
  too narrow a sample to act on.

- **A native Excel date/datetime cell was silently rendered as a
  meaningless raw integer (Excel's own internal day-count serial, e.g.
  `44652`) instead of a date - the single most impactful bug this whole
  real-world-testing effort found, because date columns are close to
  ubiquitous in real spreadsheets.** Found via a real-world sweep against
  three genuinely real `.xlsx` files (a cyclone-tracking dataset,
  Microsoft's own "Financial Sample" demo workbook, Kaggle's
  `MessyData.xlsx`) - every single one of them had at least one date
  column affected. `type_detection.xlsx`'s own `signup_date` column never
  caught this, because it was authored as a plain date-*shaped string*
  rather than a genuine native Excel date cell - a real gap between what
  the committed fixture tested and what the format actually produces in
  practice, not just a missing assertion. Root cause, confirmed directly
  against `calamine`'s own source rather than assumed: a date-formatted
  cell decodes to `calamine::Data::DateTime(ExcelDateTime)`, but that
  type's own `Display` impl is `write!(f, "{}", self.value)` - `self.value`
  being the *unresolved* numeric serial, not a calendar date - and this
  project's Excel reader was stringifying every cell via that same
  generic `Display` path (`cell.to_string()`), scalar and date-typed
  alike. `calamine` itself already carries the fix - `.as_datetime()`
  correctly resolves the serial to a real `chrono::NaiveDateTime` - but
  it's gated behind `calamine`'s own optional `chrono` Cargo feature,
  which this project hadn't enabled (checked the cost first, the same
  discipline as the Parquet `chrono-tz` and Avro codec dependency
  decisions above: exactly 2 more lines in `cargo tree`, since this
  project's own `chrono` dependency already satisfies calamine's version
  requirement and dedupes for free). `xlsx_cell_to_string` now checks
  whether calamine itself already flagged the cell as a date/time
  (`is_datetime`/`is_datetime_iso`) before resolving it - deliberately
  never applied to every numeric cell, so a plain integer column (a
  serial number, an ID) is never reinterpreted as a date just because its
  magnitude happens to look like one. Time-of-day is dropped from the
  rendered string only when it's exactly midnight, the closest available
  signal to "this cell's own format had no time component" that
  `calamine`'s resolved value actually exposes. Verified this was a real,
  regression-catchable fix rather than assumed: temporarily reverting to
  the old `cell.to_string()` call reproduced the exact original bug
  (raw serials `"45306"`/`"45306.4375"`) against the new
  `edge_xlsx_native_date_cells.xlsx` fixture (written with real
  `datetime.date`/`datetime.datetime` values via `openpyxl`, specifically
  because a string-based fixture can't exercise this code path at all)
  before the fix was restored.

- **A single `.npz` array with an unsupported shape used to abort every
  other array in the same archive, not just its own.** Found via a
  real-world sweep against TensorFlow's own MNIST dataset (the actual
  `mnist.npz` its own `tf.keras.datasets.mnist` API downloads): `x_train`/
  `x_test` are genuine 3-D image arrays (`(60000, 28, 28)`/
  `(10000, 28, 28)`) - correctly and deliberately rejected, per this
  file's own already-documented "anything higher-dimensional is a clear
  error rather than a guessed flattening" boundary, not a new bug - but
  `y_train`/`y_test` in that *exact same file* are perfectly ordinary 1-D
  label arrays that should read cleanly. Before this fix, hitting the
  first unreadable array (`columns_from_npz`'s loop propagated its error
  immediately via `?`) meant the whole archive read failed, so the two
  perfectly good label arrays never got profiled either - a real user
  pointing this tool at a real, extremely common ML dataset shape would
  have gotten nothing at all, not a partial, honest answer. Each array's
  read is now caught independently; one that fails gets a single
  disclosed placeholder column on its own table
  (`"array 'x_train' could not be profiled: ..."`) instead of taking
  every other array down with it - the same "one bad part shouldn't sink
  everything else" principle already applied to a single unconvertible
  nested Parquet/Arrow column above. `tests/fixtures/
  edge_npz_mixed_readable_and_unreadable.npz` (a genuinely 3-D array
  alongside an ordinary 1-D one, generated directly with `numpy` -
  mirroring MNIST's own shape at fixture scale) and its integration test
  lock this in.

- **RFC 3164 syslog required a `<PRI>` prefix that virtually no real
  on-disk syslog file actually has, and its `tag` grammar rejected any
  program name containing a space.** Found via a real-world sweep against
  `loghub`'s `Linux_2k.log` - a genuine excerpt of an actual production
  `/var/log/messages`-style file, not synthetic data. Two distinct gaps
  in the same 1,999-line file:
    1. **PRI.** RFC 3164 nominally includes `<PRI>` as part of every
       message, but PRI is fundamentally a wire-protocol artifact - it's
       how a receiving syslog daemon knows the sender's facility/severity
       over the network. The *local* syslog daemon writing its own file
       to disk (the overwhelming majority of real syslog data anyone
       would actually want to profile) has no reason to include it, and
       doesn't. The original regex made `<PRI>` mandatory, so it rejected
       essentially the single most common real-world shape this format
       appears in - confirmed directly against the real file, not
       theorized. `syslog_regex` now wraps `<PRI>` in a non-capturing
       optional group; when it's absent, `facility`/`severity` correctly
       come out as missing rather than a guessed value - the same
       "disclose the gap, don't guess" rule applied everywhere else in
       this file, just triggered by an absent field instead of an
       ambiguous one.
    2. **The tag grammar.** The same real file has a recurring line
       (7 times in fewer than 2,000 lines - not a one-off, since it's
       `sysklogd`'s own hardcoded restart announcement, which fires on
       every daemon restart): `"syslogd 1.4.1: restart."`. RFC 3164's
       `TAG` field is conventionally a single no-whitespace program name,
       and the old regex enforced exactly that - but here the "tag" is a
       program name *and version* separated by a space. Changed the tag
       capture from a whitespace-excluding character class to a
       non-greedy one that only excludes `:`/`[` (letting it span
       whitespace, matched non-greedily so it still stops at the
       earliest valid `tag[pid]:`/`tag:` boundary rather than swallowing
       message content). This is a real precision/coverage trade-off,
       disclosed rather than hidden: a genuinely malformed line with no
       colon anywhere still correctly fails to match at all (verified
       against the existing `syslog_line_that_does_not_match_the_grammar_
       is_an_actionable_error` test, unchanged), but a line with *some*
       colon somewhere now has a wider space of tag interpretations than
       before. Checked empirically before trusting it, the same
       discipline as everywhere else in this file: ran the *entire* real
       2,000-line file through the loosened grammar and read every
       resulting `tag` value by hand, not just confirmed it didn't error
       - 29 of 30 sampled values were unambiguously correct real program
         names (`sshd(pam_unix)`, `logrotate`, `syslogd 1.4.1`, `kernel`,
       `irqbalance`, ...); the one exception (a line with a genuinely
       missing tag field in the *source* log itself - a double space
       where a real program identifier should have been) reflects
       already-ambiguous source data, not a parsing defect introduced by
       the looser grammar.
  Separately, the same pass ran a real, unrelated 10,000-line Apache
  access log (Elastic's own published example dataset) through
  `--format combined-log` and found zero gaps in the *existing* reader -
  every field (IP, timestamp, method, status, referer as `URL`) resolved
  correctly, and the one line that failed to parse turned out to be
  genuine data corruption in the source file itself (a literal missing
  closing quote mid-line, confirmed by reading the raw bytes) - exactly
  the "hard error naming the line" contract this project already
  guarantees, working as intended on a real corrupted line, not a gap.

- **`"On"`/`"Off"` - a common real INI/config boolean convention (PHP's
  own directive style in `php.ini`, also seen in Apache and
  Windows-style configs) - wasn't recognized as boolean at all.** Found
  via a real-world sweep against `php.ini-production`, the actual file
  shipped and deployed as-is on countless real PHP servers: every
  `On`/`Off` directive (`engine = On`, `display_errors = Off`, dozens
  more) resolved to a plain untyped `enum / category` instead of `bool`,
  since `is_bool_word` only recognized `true`/`false`/`yes`/`no`/`y`/`n`.
  Added `on`/`off` to the same set - zero new ambiguity risk, since
  nothing else in this file's type-detection order would ever claim
  those two words for something else. A real, unrelated Samba
  `smb.conf` swept in the same pass needed no fix - its own boolean
  convention (`yes`/`no`) already worked.

If you're adding a heuristic, ask "does this catch a real, reproducible
loss-of-information event, or am I guessing at intent?" The leading-zero and
type-affinity checks are the former. There's deliberately no heuristic that
tries to guess column *meaning* from its name — that's what `description` is
for, and it's left to a human.
