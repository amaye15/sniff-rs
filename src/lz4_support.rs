
use super::*;

/// Reads LZ4's "linear small integer code" (LSIC): a run of `0xFF`
/// bytes, each contributing 255, terminated by (and including) the
/// first byte under 255 - verified directly against `lz4_flex`'s own
/// `read_integer` (`block/decompress_safe.rs`), the exact function
/// name and doc comment it uses for this.
fn lz4_read_lsic(data: &[u8], pos: &mut usize) -> Result<usize> {
    let mut n = 0usize;
    loop {
        let b = *data.get(*pos).context("truncated LZ4 length byte")?;
        *pos += 1;
        n += usize::from(b);
        if b != 0xFF {
            return Ok(n);
        }
    }
}

/// Decodes one complete LZ4 frame from the start of `input`, appending
/// to `out`, and returns how many input bytes the frame took - see
/// `arrow_ipc_support::lz4_frame_decompress`'s own doc comment for the
/// format and for why every block decodes into one frame-wide buffer
/// (linked blocks). The header and content checksums are skipped, not
/// verified. Shared by Arrow IPC's `LZ4_FRAME` body compression and
/// the `.lz4` file wrapper (`decompress_if_needed`).
pub(crate) fn lz4_frame_decode(input: &[u8], out: &mut Vec<u8>) -> Result<usize> {
    const LZ4_FRAME_MAGIC: u32 = 0x184D_2204;
    let magic_bytes = input
        .get(0..4)
        .context("truncated LZ4 frame magic number")?;
    let magic = u32::from_le_bytes(magic_bytes.try_into().unwrap());
    if magic != LZ4_FRAME_MAGIC {
        bail!("not a valid LZ4 frame (bad magic number)");
    }
    let flg = *input.get(4).context("truncated LZ4 frame descriptor")?;
    let version = (flg >> 6) & 0b11;
    if version != 1 {
        bail!("unrecognized LZ4 frame version {version}");
    }
    let block_checksum_flag = (flg >> 4) & 1 == 1;
    let content_size_flag = (flg >> 3) & 1 == 1;
    let content_checksum_flag = (flg >> 2) & 1 == 1;
    let dict_id_flag = flg & 1 == 1;

    // FLG + BD = 2 bytes, then the optional fields, then a 1-byte
    // header checksum - all fixed-width, so the header's total length
    // is fully determined by the flag bits alone.
    let mut pos = 6usize;
    if content_size_flag {
        pos += 8;
    }
    if dict_id_flag {
        pos += 4;
    }
    pos += 1; // header checksum, unverified
    if input.len() < pos {
        bail!("truncated LZ4 frame header");
    }

    loop {
        let size_bytes = input
            .get(pos..pos + 4)
            .context("truncated LZ4 frame block size")?;
        let size_word = u32::from_le_bytes(size_bytes.try_into().unwrap());
        pos += 4;
        if size_word == 0 {
            break;
        }
        let is_uncompressed = size_word & 0x8000_0000 != 0;
        let block_len = (size_word & 0x7FFF_FFFF) as usize;
        let block = input
            .get(pos..pos + block_len)
            .context("truncated LZ4 frame block data")?;
        pos += block_len;
        if is_uncompressed {
            out.extend_from_slice(block);
        } else {
            lz4_block_decompress_into(block, out)?;
        }
        if block_checksum_flag {
            pos += 4;
        }
    }
    if content_checksum_flag {
        pos += 4;
    }
    if pos > input.len() {
        bail!("truncated LZ4 frame checksum");
    }
    Ok(pos)
}

/// Decodes a raw LZ4 block (RFC-less, but a small, stable, widely
/// implemented format - LZ4_Block_format.md in the reference `lz4`
/// project) until the input is exhausted, which is how a decoder
/// recognizes the final, match-free sequence (there's no separate end
/// marker) - the core loop shared by Parquet's `LZ4`/`LZ4_RAW`/Hadoop-
/// framed pages and Arrow IPC's `LZ4_FRAME` body compression (which
/// only know where a block's compressed bytes end, not its
/// decompressed size, until the block is actually decoded) and ORC's
/// own `LZ4` compression codec (which, like Parquet, always knows the
/// exact decompressed size up front - from ORC's own chunk header -
/// and validates against it). Verified directly against `lz4_flex`'s
/// own safe decoder (`block/decompress_safe.rs::decompress_internal`,
/// the exact function this project's own `parquet`/`arrow` dependency
/// already uses for this at runtime) rather than assumed from a
/// general description: a sequence of "sequences" - [token byte: high
/// nibble literal length, low nibble match length - 4, either half
/// `0xF` meaning "read more via LSIC"] [literal bytes] [if any input
/// remains: 2-byte little-endian match offset (never 0), then a
/// match-length copy from `output[pos-offset..]` copied byte-by-byte
/// so an offset smaller than the match length still produces the
/// correct RLE-style repeat].
pub(crate) fn lz4_block_decompress_core(input: &[u8]) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(input.len());
    lz4_block_decompress_into(input, &mut out)?;
    Ok(out)
}

/// Same block decoder as `lz4_block_decompress_core`, but appends into
/// a caller-supplied buffer instead of always starting from an empty
/// one - needed by the LZ4 Frame format's own "linked blocks" mode
/// (block independence flag unset in the frame descriptor, the LZ4
/// CLI/library's own default), where a block's matches can reference
/// up to 64KB of history from *previous* blocks in the same frame, not
/// just its own already-decoded bytes. `lz4_block_decompress_core`
/// (Parquet's/ORC's own per-page/per-chunk callers, where each block
/// really is standalone with no cross-block window) is unaffected -
/// it's now just this function starting from an empty `out`, the same
/// behavior it always had.
pub(crate) fn lz4_block_decompress_into(input: &[u8], out: &mut Vec<u8>) -> Result<()> {
    let mut pos = 0usize;
    loop {
        let token = *input.get(pos).context("truncated LZ4 token")?;
        pos += 1;
        let mut literal_len = usize::from(token >> 4);
        if literal_len == 15 {
            literal_len += lz4_read_lsic(input, &mut pos)?;
        }
        let literal = input
            .get(pos..pos + literal_len)
            .context("truncated LZ4 literal")?;
        out.extend_from_slice(literal);
        pos += literal_len;

        if pos >= input.len() {
            break;
        }
        let offset_bytes = input
            .get(pos..pos + 2)
            .context("truncated LZ4 match offset")?;
        let offset = usize::from(u16::from_le_bytes(offset_bytes.try_into().unwrap()));
        pos += 2;
        if offset == 0 || offset > out.len() {
            bail!("LZ4 match offset out of bounds");
        }
        let mut match_len = 4 + usize::from(token & 0x0F);
        if match_len == 19 {
            match_len += lz4_read_lsic(input, &mut pos)?;
        }
        lz_back_copy(out, offset, match_len);
    }
    Ok(())
}
