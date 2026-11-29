
use super::*;

/// A sanity cap on the decompressed length a Snappy stream's own
/// header varint claims, guarding against a corrupted/adversarial
/// length forcing a huge allocation before any real data backs it up,
/// the same class of guard this project's other hand-rolled binary
/// readers already apply to their own untrusted length fields (see
/// `avro_support`'s own identically-named, identically-valued
/// constant, kept separate since this module has no other reason to
/// depend on `avro_support`'s own internals).
const MAX_ALLOC: usize = 512 * 1024 * 1024;

/// Verified directly against the `snap` crate's own
/// `decompress.rs`/`build.rs` (which generates its tag lookup table
/// from the exact bit-layout rules this function encodes directly): a
/// header varint (plain, not zigzagged) giving the total decompressed
/// length, then a sequence of literal/copy elements. A tag byte's low
/// 2 bits select the element: `00` is a literal (length in the top 6
/// bits, or - if that field is 60-63 - the real length minus one
/// follows as 1-4 little-endian bytes); `01`/`10`/`11` are back-
/// reference copies with a 1/2/4-byte offset respectively.
pub(crate) fn snappy_decompress(input: &[u8]) -> Result<Vec<u8>> {
    let mut pos = 0usize;
    let mut shift = 0u32;
    let mut decompressed_len: u64 = 0;
    loop {
        let b = *input
            .get(pos)
            .context("truncated Snappy stream: missing length header")?;
        pos += 1;
        decompressed_len |= u64::from(b & 0x7F) << shift;
        if b & 0x80 == 0 {
            break;
        }
        shift += 7;
        if shift > 35 {
            bail!("malformed Snappy length header");
        }
    }
    let decompressed_len =
        usize::try_from(decompressed_len).context("Snappy decompressed length overflow")?;
    if decompressed_len > MAX_ALLOC {
        bail!("Snappy decompressed length {decompressed_len} exceeds the sanity cap");
    }

    let mut out = Vec::with_capacity(decompressed_len.min(MAX_ALLOC));
    while pos < input.len() {
        let tag = input[pos];
        pos += 1;
        match tag & 0x03 {
            0b00 => {
                let mut len = usize::from(tag >> 2) + 1;
                if len > 60 {
                    let n = len - 60;
                    if pos + n > input.len() {
                        bail!("truncated Snappy literal length");
                    }
                    let mut raw = 0u64;
                    for i in 0..n {
                        raw |= u64::from(input[pos + i]) << (8 * i);
                    }
                    pos += n;
                    len = usize::try_from(raw + 1).context("Snappy literal length overflow")?;
                }
                if pos + len > input.len() {
                    bail!("truncated Snappy literal");
                }
                out.extend_from_slice(&input[pos..pos + len]);
                pos += len;
            }
            0b01 => {
                let len = usize::from((tag >> 2) & 0x07) + 4;
                let offset_hi = usize::from((tag >> 5) & 0x07);
                let next = *input.get(pos).context("truncated Snappy copy offset")?;
                pos += 1;
                let offset = (offset_hi << 8) | usize::from(next);
                copy_from_offset(&mut out, offset, len)?;
            }
            0b10 => {
                let len = usize::from(tag >> 2) + 1;
                if pos + 2 > input.len() {
                    bail!("truncated Snappy copy offset");
                }
                let offset = usize::from(input[pos]) | (usize::from(input[pos + 1]) << 8);
                pos += 2;
                copy_from_offset(&mut out, offset, len)?;
            }
            0b11 => {
                let len = usize::from(tag >> 2) + 1;
                if pos + 4 > input.len() {
                    bail!("truncated Snappy copy offset");
                }
                let offset = usize::from(input[pos])
                    | (usize::from(input[pos + 1]) << 8)
                    | (usize::from(input[pos + 2]) << 16)
                    | (usize::from(input[pos + 3]) << 24);
                pos += 4;
                copy_from_offset(&mut out, offset, len)?;
            }
            _ => unreachable!("2-bit tag"),
        }
    }
    if out.len() != decompressed_len {
        bail!(
            "Snappy stream decoded to {} bytes, header declared {decompressed_len}",
            out.len()
        );
    }
    Ok(out)
}

/// Appends `len` bytes to `out`, each copied from `offset` bytes
/// before the current end - a back-reference that may legitimately
/// overlap itself (e.g. offset 1, len 10 repeats the last byte 10
/// times). `lz_back_copy` handles both the non-overlapping case (a
/// single `memcpy`) and the overlapping RLE case (`memcpy` in
/// `offset`-sized chunks) after this function's own bounds check.
fn copy_from_offset(out: &mut Vec<u8>, offset: usize, len: usize) -> Result<()> {
    if offset == 0 || offset > out.len() {
        bail!(
            "invalid Snappy back-reference offset {offset} at output length {}",
            out.len()
        );
    }
    lz_back_copy(out, offset, len);
    Ok(())
}
