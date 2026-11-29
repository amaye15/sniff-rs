
use super::*;
use std::io::Read;

/// Same recursion-safety reasoning as `msgpack_support`/`cbor_support`:
/// a BSON-decoded `Value` tree bypasses `serde_json`'s own parse-time
/// recursion guard entirely (there's no JSON text involved at all), so
/// this reader's own recursive `decode_document`/`decode_array` need
/// their own depth cap. Matches the identical 256 both siblings
/// already settled on for the same underlying risk (a debug build's
/// larger, uninlined stack frames overflowing well under a naive
/// four-figure limit).
const MAX_DEPTH: u32 = 256;

/// A pre-allocation cap for one binary/string field's buffer - BSON's
/// own length fields are a plain `i32`, so a handful of bytes could
/// otherwise claim close to 2 GiB and force a huge upfront allocation
/// before a single real byte backs it up. MongoDB's own documented
/// document-size limit is 16 MiB; this is deliberately well past that
/// (generous headroom for a legitimate large field, the same
/// "generous, not tight" cap this project already uses elsewhere,
/// e.g. Stata's `MAX_ROW_LEN`) while still rejecting a wildly
/// implausible claimed length outright.
const PREALLOC_MAX: usize = 64 * 1024 * 1024;

fn hex_encode(bytes: &[u8]) -> String {
    let mut s = String::with_capacity(bytes.len() * 2);
    for b in bytes {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// A null-terminated UTF-8 string (BSON's own `cstring` production) -
/// used for element names and a few legacy field types. BSON cstrings
/// are documented to never contain an embedded NUL, so scanning for
/// the first `0x00` byte is always the real terminator, never part of
/// the content itself.
fn read_cstring(data: &[u8], pos: &mut usize) -> Result<String> {
    let start = *pos;
    let end = data[start..]
        .iter()
        .position(|&b| b == 0)
        .map(|i| start + i)
        .context("unterminated BSON cstring")?;
    let s = std::str::from_utf8(&data[start..end])
        .context("BSON cstring is not valid UTF-8")?
        .to_string();
    *pos = end + 1;
    Ok(s)
}

fn read_i32(data: &[u8], pos: &mut usize) -> Result<i32> {
    let b = data.get(*pos..*pos + 4).context("truncated BSON int32")?;
    *pos += 4;
    Ok(i32::from_le_bytes(b.try_into().unwrap()))
}

fn read_i64(data: &[u8], pos: &mut usize) -> Result<i64> {
    let b = data.get(*pos..*pos + 8).context("truncated BSON int64")?;
    *pos += 8;
    Ok(i64::from_le_bytes(b.try_into().unwrap()))
}

fn read_f64(data: &[u8], pos: &mut usize) -> Result<f64> {
    let b = data.get(*pos..*pos + 8).context("truncated BSON double")?;
    *pos += 8;
    Ok(f64::from_le_bytes(b.try_into().unwrap()))
}

fn read_bytes<'a>(data: &'a [u8], pos: &mut usize, n: usize) -> Result<&'a [u8]> {
    let b = data.get(*pos..*pos + n).context("truncated BSON data")?;
    *pos += n;
    Ok(b)
}

/// A length-prefixed BSON `string`: a 4-byte byte-count (*including*
/// the trailing NUL) followed by that many UTF-8 bytes, the last of
/// which must be the NUL. Used for the `string` element type, and for
/// the (deprecated) JavaScript-code and symbol types, which share the
/// identical on-disk shape.
fn read_string(data: &[u8], pos: &mut usize) -> Result<String> {
    let len = read_i32(data, pos)?;
    if len < 1 || (len as usize) > PREALLOC_MAX {
        bail!("invalid BSON string length {len}");
    }
    let len = len as usize;
    let bytes = read_bytes(data, pos, len)?;
    if bytes.last() != Some(&0) {
        bail!("BSON string is not NUL-terminated");
    }
    Ok(std::str::from_utf8(&bytes[..len - 1])
        .context("BSON string is not valid UTF-8")?
        .to_string())
}

/// A BSON Decimal128 value's 16 bytes, split into the low and high
/// 64-bit words (`high` holds bits 64-127 - the sign/combination/
/// exponent end; `low` holds bits 0-63) per IEEE 754-2008's binary
/// integer decimal (BID) encoding, the variant the BSON spec's own
/// text says to use (not the alternative densely-packed-decimal
/// encoding) - byte order is little-endian, like every other BSON
/// type.
///
/// The overall shape (a 5-bit combination field selecting between the
/// normal case, the "leading significand digit 8/9" alternate case,
/// and the two special values; a 14-bit biased exponent; a 113-bit
/// significand assembled from four 32-bit words) came from reading
/// the `libbson` reference implementation's own `bson_decimal128_to_
/// string`. The *exact* bit offsets did not survive that reading
/// intact, though, and this is worth recording rather than quietly
/// fixed: a first attempt used the offsets as read (combination at
/// `(high >> 26) & 0x1f`, e.g.) and produced a plausible-*looking*
/// but silently wrong result (a real `123.45` decoded as
/// `1.2345E-6172`) - caught immediately, not eventually, because this
/// project's own discipline is to check a hand-rolled binary decoder
/// against real encoded values before trusting it, not after
/// shipping it. Every offset below was instead derived by hand-
/// decoding `pymongo`'s own independently-encoded bytes for a battery
/// of real values (zero, negative zero with a real difference in
/// output, positive and negative exponents, a 34-digit maximum
/// significand, the leading-8/9 alternate encoding, NaN, and both
/// Infinity signs) bit by bit until the arithmetic matched - every
/// field here sits exactly 32 bits higher in `high` than a literal
/// reading of the reference source would suggest (`>> 58` for the
/// combination field, not `>> 26`; `>> 49`/`>> 47` for the two
/// exponent cases, not `>> 17`/`>> 15`; `>> 46` for the significand's
/// own top bits, not `>> 14`), which is consistent with the
/// reference's own arithmetic operating on a 32-bit half-word this
/// port's 64-bit `high` doesn't have a matching split for. The zero-
/// rendering rule was wrong too on a first pass for the identical
/// reason (a plausible-sounding claim - "zero always prints bare
/// `0`" - that `pymongo` itself disproves: `Decimal128("0.00")`
/// stringifies as `"0.00"`, not `"0"`) - fixed by *not* special-
/// casing zero at all and simply running it through the exact same
/// scientific/plain-notation logic every other value uses, with a
/// single digit "0" standing in for its (empty) significant-digit
/// sequence.
///
/// A third bug, found later while writing this function's own
/// dedicated edge-case tests rather than assumed away: combination
/// values 24..=29 (the "leading digit 8 or 9" alternate encoding)
/// were originally decoded as a real, bit-accurate significand, but
/// direct calculation shows that range's *smallest* possible value
/// (4 * 2^111) already exceeds decimal128's own maximum valid
/// 34-digit coefficient (10^34 - 1), so no legitimate encoder can
/// ever actually emit this combination range for an in-bounds value;
/// it's reachable only via corrupted or deliberately adversarial
/// bytes. Confirmed empirically, not just derived: feeding a wide,
/// random sample of raw bytes with the combination field forced into
/// this exact range to MongoDB's own `pymongo` driver
/// (`Decimal128.from_bid`) showed it always renders the significand
/// as a bare `0` here (sign and exponent still decode normally),
/// never a real 8/9-leading-digit value, so `force_zero_significand`
/// now reproduces that same observed degradation instead of
/// computing a technically-bit-accurate but always-too-large,
/// never-real number.
///
/// Deliberately out of scope: a NaN's own diagnostic payload bits
/// (rendered as bare `"NaN"` regardless) - genuinely never populated
/// by any real encoder this project could find to check against.
pub(crate) fn decimal128_to_string(bytes: &[u8]) -> Result<String> {
    let low = u64::from_le_bytes(bytes[0..8].try_into().unwrap());
    let high = u64::from_le_bytes(bytes[8..16].try_into().unwrap());

    let negative = (high >> 63) & 1 == 1;
    let combination = (high >> 58) & 0x1f;

    let (biased_exponent, significand_msb, force_zero_significand): (i64, u64, bool) =
        if (combination >> 3) == 3 {
            if combination == 0x1e {
                return Ok(if negative {
                    "-Infinity".to_string()
                } else {
                    "Infinity".to_string()
                });
            }
            if combination == 0x1f {
                return Ok("NaN".to_string());
            }
            // combination 24..=29: IEEE754-2008's own bit layout for
            // this range is well-defined (an implicit leading
            // significand of 0b100 plus one more explicit bit, then
            // the same 110-bit trailing field) - but its *smallest*
            // representable value, 4 * 2^111, already exceeds
            // decimal128's own maximum valid 34-digit coefficient
            // (10^34 - 1 = 9.99...e33, well under 2^113 <= anything
            // this range can produce - checked by direct
            // calculation, not assumed). No legitimate encoder can
            // ever emit this combination range for a real, in-range
            // value, which is exactly what this project's first
            // attempt at this function got wrong: it decoded a
            // technically bit-accurate, but always too-large and
            // never-real, significand out of these bits instead of
            // recognizing the range as inherently out of bounds.
            // Verified empirically, not just derived, before fixing
            // it: feeding a wide, random sample of raw bytes with
            // the combination field forced into this exact range to
            // MongoDB's own `pymongo` driver (`Decimal128.from_bid`)
            // showed it *always* renders the significand as a bare
            // "0" here - sign and exponent still decode normally,
            // but never a real 8/9-leading digit value - confirming
            // this is how a genuine reference decoder degrades this
            // out-of-range case, not an arbitrary choice.
            (((high >> 47) & 0x3fff) as i64, 0, true)
        } else {
            (((high >> 49) & 0x3fff) as i64, (high >> 46) & 0x7, false)
        };
    let exponent = biased_exponent - 6176;

    // Reassemble the 128-bit significand as four 32-bit words, most
    // significant first: `parts[0]` holds its own top 18 bits (14
    // bits from `high` just below the exponent field, plus
    // `significand_msb`'s own contribution shifted above them),
    // `parts[1]` the rest of `high`, `parts[2]`/`parts[3]` all of
    // `low`. `force_zero_significand` (the always-out-of-range
    // combination 24..=29 case above) skips reading any of these
    // bits at all, matching the reference decoder's own observed
    // "render 0" behavior rather than assembling a number that can
    // never be a real value in the first place.
    let mut parts: [u32; 4] = if force_zero_significand {
        [0, 0, 0, 0]
    } else {
        [
            (((high >> 32) & 0x3fff) as u32) + (((significand_msb & 0xf) as u32) << 14),
            high as u32,
            (low >> 32) as u32,
            low as u32,
        ]
    };

    // Convert the 128-bit integer to decimal by repeated division by
    // 10^9 (four 32-bit words need at most 4 such divisions to fully
    // drain - decimal128's own 34-digit format maximum comfortably
    // fits in 36 = 4*9 digits of headroom), most-significant chunk
    // last - each chunk is zero-padded into its own 9-digit window of
    // an all-zero buffer, skipping the digit-fill step entirely for a
    // chunk that comes out zero (the buffer's already zero there).
    let mut digits = [0u8; 36];
    for chunk in 0..4 {
        let mut remainder: u64 = 0;
        for part in parts.iter_mut() {
            let dividend = (remainder << 32) | u64::from(*part);
            *part = (dividend / 1_000_000_000) as u32;
            remainder = dividend % 1_000_000_000;
        }
        if remainder == 0 {
            continue;
        }
        let window = &mut digits[(3 - chunk) * 9..(3 - chunk) * 9 + 9];
        for slot in window.iter_mut().rev() {
            *slot = (remainder % 10) as u8;
            remainder /= 10;
        }
    }

    // A zero significand isn't special-cased - it flows through the
    // exact same scientific/plain-notation logic below as any other
    // value, with a single "0" digit standing in for what would
    // otherwise be its (empty) significant-digit sequence. This is
    // what makes `Decimal128("0.00")` correctly render as `"0.00"`
    // rather than losing its own declared precision.
    let first_nonzero = digits.iter().position(|&d| d != 0).unwrap_or(35);
    let sig_digits = &digits[first_nonzero..];
    let num_digits = sig_digits.len() as i64;
    let digit_str: String = sig_digits.iter().map(|&d| (b'0' + d) as char).collect();

    let mut out = String::new();
    if negative {
        out.push('-');
    }
    let scientific_exponent = num_digits - 1 + exponent;
    if scientific_exponent < -6 || exponent > 0 {
        out.push(digit_str.as_bytes()[0] as char);
        if digit_str.len() > 1 {
            out.push('.');
            out.push_str(&digit_str[1..]);
        }
        out.push('E');
        if scientific_exponent >= 0 {
            out.push('+');
        }
        out.push_str(&scientific_exponent.to_string());
    } else if exponent >= 0 {
        // Only reachable with exponent == 0 here (exponent > 0 always
        // takes the scientific branch above) - the plain digit string
        // with no trailing zeros to add and no decimal point needed.
        out.push_str(&digit_str);
    } else {
        let radix_position = num_digits + exponent;
        if radix_position > 0 {
            let split = radix_position as usize;
            out.push_str(&digit_str[..split]);
            out.push('.');
            out.push_str(&digit_str[split..]);
        } else {
            out.push_str("0.");
            for _ in 0..(-radix_position) {
                out.push('0');
            }
            out.push_str(&digit_str);
        }
    }
    Ok(out)
}

/// One BSON document's worth of `(key, value)` pairs - the `i32`
/// total-length prefix, then a run of `<type byte><cstring name>
/// <value>` elements, terminated by a bare `0x00` byte - plus how many
/// bytes of `data` that document actually occupied (its own declared
/// length), so a caller decoding an embedded document/array element
/// (where `data` is "the rest of the enclosing document from here
/// on", not sliced down to an exact end) knows exactly how far to
/// advance past it without re-parsing the length prefix a second
/// time. `decode_document`'s own declared-length check is a real,
/// corruption-catching cross-check against where the terminator
/// actually landed, not just bookkeeping.
fn decode_document(data: &[u8], depth: u32) -> Result<(json_support::Map, usize)> {
    if depth > MAX_DEPTH {
        bail!("BSON document nested past {MAX_DEPTH} levels");
    }
    let mut pos = 0usize;
    let declared_len = read_i32(data, &mut pos)?;
    if declared_len < 5 || (declared_len as usize) > data.len() {
        bail!("invalid or truncated BSON document (declared length {declared_len})");
    }
    let doc_end = declared_len as usize;
    let mut map = json_support::Map::with_capacity(8);
    loop {
        if pos >= doc_end {
            bail!("unterminated BSON document (missing 0x00 terminator)");
        }
        let tag = data[pos];
        pos += 1;
        if tag == 0x00 {
            break;
        }
        let key = read_cstring(data, &mut pos)?;
        let value = decode_element_value(tag, data, &mut pos, depth)?;
        map.insert(key, value);
    }
    if pos != doc_end {
        bail!("BSON document body did not match its own declared length");
    }
    Ok((map, doc_end))
}

/// A BSON `array` is wire-identical to a `document` whose keys are the
/// ascending string indices "0", "1", "2", ... - decode it exactly
/// that way and keep only the values, in the order they were written.
/// A real BSON writer always emits ascending indices, so this doesn't
/// re-validate the key text itself against its position - the same
/// "trust the structure, not an incidental key spelling" latitude
/// this project's own INI reader already takes for a comparably minor
/// convention.
fn decode_array(data: &[u8], depth: u32) -> Result<(Vec<JsonValue>, usize)> {
    let (map, len) = decode_document(data, depth)?;
    Ok((map.into_iter().map(|(_, v)| v).collect(), len))
}

/// Decodes one element's value given its type tag, advancing `pos`
/// past exactly that value's own bytes. `data` is the *enclosing*
/// document's full byte range (not sliced down per-element), since an
/// embedded document/array's own length prefix is what bounds it, not
/// anything the caller needs to compute up front.
fn decode_element_value(tag: u8, data: &[u8], pos: &mut usize, depth: u32) -> Result<JsonValue> {
    match tag {
        0x01 => Ok(JsonValue::from(read_f64(data, pos)?)),
        0x02 => Ok(JsonValue::from(read_string(data, pos)?)),
        0x03 => {
            let (doc, len) = decode_document(&data[*pos..], depth + 1)?;
            *pos += len;
            Ok(JsonValue::from(doc))
        }
        0x04 => {
            let (arr, len) = decode_array(&data[*pos..], depth + 1)?;
            *pos += len;
            Ok(JsonValue::from(arr))
        }
        0x05 => {
            let len = read_i32(data, pos)?;
            if len < 0 || (len as usize) > PREALLOC_MAX {
                bail!("invalid BSON binary length {len}");
            }
            let len = len as usize;
            let _subtype = *data.get(*pos).context("truncated BSON binary subtype")?;
            *pos += 1;
            let bytes = read_bytes(data, pos, len)?;
            // The raw payload's own meaning depends entirely on its
            // subtype (UUID, MD5, a driver-specific blob, ...) that
            // this reader doesn't interpret - a hex dump discloses
            // the real bytes without guessing at a structure, the
            // same fallback this project's NumPy reader already uses
            // for a field it can't render as a simple value.
            Ok(JsonValue::from(hex_encode(bytes)))
        }
        0x06 => Ok(JsonValue::Null), // undefined (deprecated)
        0x07 => {
            // ObjectId: 12 raw bytes, rendered as the canonical
            // 24-lowercase-hex-character form every MongoDB driver
            // already uses to display one.
            let bytes = read_bytes(data, pos, 12)?;
            Ok(JsonValue::from(hex_encode(bytes)))
        }
        0x08 => {
            let b = *data.get(*pos).context("truncated BSON boolean")?;
            *pos += 1;
            Ok(JsonValue::from(b != 0))
        }
        0x09 => {
            let ms = read_i64(data, pos)?;
            Ok(EpochDateTime::from_unix_millis(ms)
                .map_or(JsonValue::Null, |dt| JsonValue::from(dt.format_t_frac(3))))
        }
        0x0A => Ok(JsonValue::Null),
        0x0B => {
            // Regex: two cstrings (pattern, then options) - rendered
            // as the conventional `/pattern/options` slash notation.
            let pattern = read_cstring(data, pos)?;
            let options = read_cstring(data, pos)?;
            Ok(JsonValue::from(format!("/{pattern}/{options}")))
        }
        0x0C => {
            // DBPointer (deprecated): a string namespace followed by
            // a 12-byte ObjectId.
            let ns = read_string(data, pos)?;
            let oid = read_bytes(data, pos, 12)?;
            Ok(JsonValue::from(format!("{ns}:{}", hex_encode(oid))))
        }
        0x0D | 0x0E => Ok(JsonValue::from(read_string(data, pos)?)), // JS code / symbol (both deprecated)
        0x0F => {
            // JS code with scope (deprecated): i32 total length, then
            // a string (the code) and a document (its scope) - only
            // the code itself is kept, the same "cached value only,
            // not the full structure" scope this project's Avro
            // reader already gives its own rarer logical types.
            let _total_len = read_i32(data, pos)?;
            let code = read_string(data, pos)?;
            let (_scope, scope_len) = decode_document(&data[*pos..], depth + 1)?;
            *pos += scope_len;
            Ok(JsonValue::from(code))
        }
        0x10 => Ok(JsonValue::from(i64::from(read_i32(data, pos)?))),
        0x11 => {
            // Timestamp: an internal replication/sharding type - a
            // 4-byte increment then a 4-byte seconds-since-epoch,
            // both little-endian unsigned - genuinely compound, so
            // rendered as a small object naming its own two real
            // fields rather than forced into one scalar (the same
            // choice this project's Arrow IPC reader already makes
            // for its own Interval type).
            let inc = u32::from_le_bytes(read_bytes(data, pos, 4)?.try_into().unwrap());
            let secs = u32::from_le_bytes(read_bytes(data, pos, 4)?.try_into().unwrap());
            let mut m = json_support::Map::with_capacity(2);
            m.insert("t".to_string(), JsonValue::from(i64::from(secs)));
            m.insert("i".to_string(), JsonValue::from(i64::from(inc)));
            Ok(JsonValue::from(m))
        }
        0x12 => Ok(JsonValue::from(read_i64(data, pos)?)),
        0x13 => {
            let bytes = read_bytes(data, pos, 16)?;
            Ok(JsonValue::from(decimal128_to_string(bytes)?))
        }
        0xFF => Ok(JsonValue::from("MinKey")),
        0x7F => Ok(JsonValue::from("MaxKey")),
        other => bail!("unrecognized BSON element type 0x{other:02x}"),
    }
}

/// Reads one complete top-level document's raw bytes off `reader`
/// (its own `i32` length prefix tells this function exactly how many
/// more bytes to read), or `None` at a clean end-of-file between
/// documents. Streams off a plain `Read` the same way `msgpack_
/// support`/`cbor_support` do - a whole document has to be resident
/// to be decoded (BSON's own element layout isn't forward-streamable
/// below the document level), but never more than one document at a
/// time, and a `--nrows`-past-the-limit truncated/corrupt trailing
/// document still surfaces as a real error, matching every other
/// concatenated-records reader in this project.
fn read_one_document<R: Read>(reader: &mut R) -> Result<Option<Vec<u8>>> {
    let mut len_bytes = [0u8; 4];
    let mut filled = 0usize;
    while filled < 4 {
        let n = reader
            .read(&mut len_bytes[filled..])
            .context("I/O error while reading BSON")?;
        if n == 0 {
            if filled == 0 {
                return Ok(None); // clean EOF between documents
            }
            bail!("truncated BSON document length prefix");
        }
        filled += n;
    }
    let declared_len = i32::from_le_bytes(len_bytes);
    if declared_len < 5 || (declared_len as usize) > PREALLOC_MAX {
        bail!("invalid or implausible BSON document length {declared_len}");
    }
    let mut buf = vec![0u8; declared_len as usize];
    buf[0..4].copy_from_slice(&len_bytes);
    reader
        .read_exact(&mut buf[4..])
        .context("truncated BSON document body")?;
    Ok(Some(buf))
}

/// Reads a stream of top-level BSON documents, concatenated back to
/// back - the standard shape for a BSON *data file* (as opposed to
/// one document embedded inside some other container). Every document
/// is a genuine object by construction (BSON has no top-level-scalar
/// or top-level-array shape at all), so - unlike JSON/MessagePack/
/// CBOR's own readers - there's no "is this really an array of
/// records" fallback to consider here.
pub(crate) fn columns_from_bson(
    path: &Path,
    nrows: Option<usize>,
    n_samples: usize,
) -> Result<Vec<ColumnProfile>> {
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let mut reader = std::io::BufReader::new(file);
    let mut profiler = JsonRecordStreamProfiler::new(n_samples);
    while let Some(bytes) =
        read_one_document(&mut reader).with_context(|| format!("failed reading {path:?}"))?
    {
        let (map, _) = decode_document(&bytes, 0)
            .with_context(|| format!("failed decoding a BSON document from {path:?}"))?;
        if nrows.is_none_or(|n| profiler.total < n) {
            profiler.push(&JsonValue::from(map));
        } else {
            profiler.total += 1;
        }
    }
    Ok(profiler.finish())
}

/// The BSON row-source for `render_sql_inline_flat` (Phase 19, the
/// eighth format in the recursively-nested, JSON-bridge tier) - a
/// mechanical mirror of `columns_from_bson`'s own decode loop just
/// above, folding each decoded document into `json_emit_row_for_sql`
/// instead of the profiling accumulator. Every document is still
/// decoded regardless of `--nrows` (matching `columns_from_bson`'s
/// own decode-all-then-truncate convention - `--nrows` only bounds
/// what's *kept*, via `InlineRowSink::accept`'s own cap), the same
/// "decode always" shape dBase's own row-source already uses. BSON
/// has no top-level-scalar/top-level-array shape at all (every
/// top-level value is a genuine object by construction), so this
/// needs no records-mode/single-value fallback the way JSON/YAML/
/// TOML/MessagePack/CBOR's own row-sources do.
pub(crate) fn stream_bson_rows_for_sql(
    path: &Path,
    columns: &[(String, bool)],
    records_mode: bool,
    sink: &mut InlineRowSink<'_>,
) -> Result<()> {
    let file = fs::File::open(path).with_context(|| format!("failed to open {path:?}"))?;
    let mut reader = std::io::BufReader::new(file);
    while let Some(bytes) =
        read_one_document(&mut reader).with_context(|| format!("failed reading {path:?}"))?
    {
        let (map, _) = decode_document(&bytes, 0)
            .with_context(|| format!("failed decoding a BSON document from {path:?}"))?;
        json_emit_row_for_sql(&JsonValue::from(map), columns, records_mode, sink)?;
    }
    Ok(())
}
