
use super::*;

const BLOCK_MAGIC: u64 = 0x3141_5926_5359;
const END_MAGIC: u64 = 0x1772_4538_5090;
const MAX_CODE_LEN: usize = 20;
const GROUP_SIZE: usize = 50;
const MAX_ALPHA: usize = 258;
/// A selector list holds one entry per 50 symbols of a block.
const MAX_SELECTORS: usize = 18_002;

/// The MSB-first bit reader bzip2 uses.
struct Bits<R: std::io::BufRead> {
    inner: R,
    buf: u64,
    count: u32,
}

impl<R: std::io::BufRead> Bits<R> {
    fn new(inner: R) -> Self {
        Bits {
            inner,
            buf: 0,
            count: 0,
        }
    }

    /// Reads `n` (at most 32) bits.
    fn read(&mut self, n: u32) -> Result<u32> {
        while self.count < n {
            let mut byte = [0u8; 1];
            self.inner
                .read_exact(&mut byte)
                .context("unexpected end of bzip2 data")?;
            self.buf = (self.buf << 8) | u64::from(byte[0]);
            self.count += 8;
        }
        self.count -= n;
        Ok(((self.buf >> self.count) & ((1u64 << n) - 1)) as u32)
    }

    fn bit(&mut self) -> Result<bool> {
        Ok(self.read(1)? == 1)
    }

    fn read48(&mut self) -> Result<u64> {
        let hi = u64::from(self.read(24)?);
        let lo = u64::from(self.read(24)?);
        Ok((hi << 24) | lo)
    }

    /// Drops the rest of the current byte: a stream ends byte-aligned.
    fn align(&mut self) {
        self.count -= self.count % 8;
    }

    /// Whether any input remains past the bits already buffered.
    fn at_end(&mut self) -> Result<bool> {
        if self.count >= 8 {
            return Ok(false);
        }
        Ok(self
            .inner
            .fill_buf()
            .context("failed to read bzip2 data")?
            .is_empty())
    }
}

/// The table-driven MSB-first CRC-32 (polynomial 0x04C11DB7) bzip2 uses
/// - not the reflected one gzip and zip use.
fn crc_table() -> &'static [u32; 256] {
    static TABLE: std::sync::OnceLock<[u32; 256]> = std::sync::OnceLock::new();
    TABLE.get_or_init(|| {
        let mut table = [0u32; 256];
        for (i, slot) in table.iter_mut().enumerate() {
            let mut c = (i as u32) << 24;
            for _ in 0..8 {
                c = if c & 0x8000_0000 != 0 {
                    (c << 1) ^ 0x04C1_1DB7
                } else {
                    c << 1
                };
            }
            *slot = c;
        }
        table
    })
}

/// One Huffman table in bzip2's `limit`/`base`/`perm` form.
struct Huffman {
    min_len: usize,
    limit: [i32; MAX_CODE_LEN + 2],
    base: [i32; MAX_CODE_LEN + 2],
    perm: [u16; MAX_ALPHA],
}

impl Huffman {
    fn new(lengths: &[u8]) -> Self {
        let min_len = usize::from(*lengths.iter().min().unwrap_or(&1));
        let max_len = usize::from(*lengths.iter().max().unwrap_or(&1));
        let mut perm = [0u16; MAX_ALPHA];
        let mut pp = 0;
        for len in min_len..=max_len {
            for (sym, l) in lengths.iter().enumerate() {
                if usize::from(*l) == len {
                    perm[pp] = sym as u16;
                    pp += 1;
                }
            }
        }
        let mut base = [0i32; MAX_CODE_LEN + 2];
        for l in lengths {
            base[usize::from(*l) + 1] += 1;
        }
        for i in 1..base.len() {
            base[i] += base[i - 1];
        }
        let mut limit = [0i32; MAX_CODE_LEN + 2];
        let mut vec = 0i32;
        for i in min_len..=max_len {
            vec += base[i + 1] - base[i];
            limit[i] = vec - 1;
            vec <<= 1;
        }
        for i in (min_len + 1)..=max_len {
            base[i] = ((limit[i - 1] + 1) << 1) - base[i];
        }
        Huffman {
            min_len,
            limit,
            base,
            perm,
        }
    }

    fn decode<R: std::io::BufRead>(&self, bits: &mut Bits<R>) -> Result<u16> {
        let mut len = self.min_len;
        let mut code = bits.read(len as u32)? as i32;
        loop {
            if len > MAX_CODE_LEN {
                bail!("corrupt bzip2 data (a Huffman code is longer than 20 bits)");
            }
            if code <= self.limit[len] {
                let index = code - self.base[len];
                return usize::try_from(index)
                    .ok()
                    .and_then(|i| self.perm.get(i).copied())
                    .context("corrupt bzip2 data (Huffman index out of range)");
            }
            len += 1;
            code = (code << 1) | bits.read(1)? as i32;
        }
    }
}

/// Decodes one block's symbols into the BWT `tt` array (low byte =
/// the byte, high 24 bits filled in later by the inverse transform).
/// Returns the block length, the byte counts, and `origPtr`.
fn read_block<R: std::io::BufRead>(
    bits: &mut Bits<R>,
    block_max: usize,
    tt: &mut Vec<u32>,
) -> Result<(usize, [usize; 256], usize)> {
    if bits.bit()? {
        bail!("this bzip2 file uses the obsolete randomised block mode, which isn't supported");
    }
    let orig_ptr = bits.read(24)? as usize;

    // Which byte values occur, as a 16x16 bitmap.
    let groups_used = bits.read(16)?;
    let mut seq_to_unseq: Vec<u8> = Vec::with_capacity(256);
    for group in 0..16u32 {
        if groups_used & (0x8000 >> group) != 0 {
            let used = bits.read(16)?;
            for k in 0..16u32 {
                if used & (0x8000 >> k) != 0 {
                    seq_to_unseq.push((group * 16 + k) as u8);
                }
            }
        }
    }
    if seq_to_unseq.is_empty() {
        bail!("corrupt bzip2 data (a block uses no byte values)");
    }
    let n_in_use = seq_to_unseq.len();
    let alpha_size = n_in_use + 2;

    let n_groups = bits.read(3)? as usize;
    if !(2..=6).contains(&n_groups) {
        bail!("corrupt bzip2 data (invalid number of Huffman tables)");
    }
    let n_selectors = bits.read(15)? as usize;
    if n_selectors == 0 {
        bail!("corrupt bzip2 data (a block has no selectors)");
    }
    // Selectors are move-to-front coded, each a unary number.
    let mut order: Vec<u8> = (0..n_groups as u8).collect();
    let mut selectors: Vec<u8> = Vec::with_capacity(n_selectors.min(MAX_SELECTORS));
    for _ in 0..n_selectors {
        let mut j = 0usize;
        while bits.bit()? {
            j += 1;
            if j >= n_groups {
                bail!("corrupt bzip2 data (selector out of range)");
            }
        }
        let value = order[j];
        order.copy_within(0..j, 1);
        order[0] = value;
        // bzip2 1.0.8 accepts (and ignores) selectors past the limit.
        if selectors.len() < MAX_SELECTORS {
            selectors.push(value);
        }
    }

    // The delta-coded code lengths of each table.
    let mut tables: Vec<Huffman> = Vec::with_capacity(n_groups);
    for _ in 0..n_groups {
        let mut current = bits.read(5)? as i32;
        let mut lengths = vec![0u8; alpha_size];
        for slot in lengths.iter_mut() {
            loop {
                if !(1..=MAX_CODE_LEN as i32).contains(&current) {
                    bail!("corrupt bzip2 data (invalid Huffman code length)");
                }
                if !bits.bit()? {
                    break;
                }
                current += if bits.bit()? { -1 } else { 1 };
            }
            *slot = current as u8;
        }
        tables.push(Huffman::new(&lengths));
    }

    // Symbols: RUNA/RUNB spell zero-run lengths in bijective base 2,
    // the rest are move-to-front indices (offset by one), then EOB.
    let eob = (n_in_use + 1) as u16;
    let mut mtf: Vec<u8> = (0..n_in_use as u32).map(|i| i as u8).collect();
    let mut counts = [0usize; 256];
    tt.clear();
    let mut group_no = 0usize;
    let mut group_left = 0usize;
    let mut table = &tables[0];
    let mut next_symbol = |bits: &mut Bits<R>| -> Result<u16> {
        if group_left == 0 {
            let selector = *selectors
                .get(group_no)
                .context("corrupt bzip2 data (ran out of selectors)")?;
            group_no += 1;
            group_left = GROUP_SIZE;
            table = &tables[usize::from(selector)];
        }
        group_left -= 1;
        table.decode(bits)
    };
    let mut symbol = next_symbol(bits)?;
    while symbol != eob {
        if symbol <= 1 {
            let mut run = 0usize;
            let mut weight = 1usize;
            while symbol <= 1 {
                run += weight << symbol;
                weight <<= 1;
                if weight >= 2 * 1024 * 1024 {
                    bail!("corrupt bzip2 data (a zero run is too long)");
                }
                symbol = next_symbol(bits)?;
            }
            let byte = seq_to_unseq[usize::from(mtf[0])];
            if tt.len() + run > block_max {
                bail!("corrupt bzip2 data (block larger than its declared size)");
            }
            counts[usize::from(byte)] += run;
            tt.extend(std::iter::repeat_n(u32::from(byte), run));
            continue;
        }
        if tt.len() >= block_max {
            bail!("corrupt bzip2 data (block larger than its declared size)");
        }
        let index = usize::from(symbol) - 1;
        if index >= n_in_use {
            bail!("corrupt bzip2 data (move-to-front index out of range)");
        }
        let value = mtf[index];
        mtf.copy_within(0..index, 1);
        mtf[0] = value;
        let byte = seq_to_unseq[usize::from(value)];
        counts[usize::from(byte)] += 1;
        tt.push(u32::from(byte));
        symbol = next_symbol(bits)?;
    }
    if orig_ptr >= tt.len().max(1) && !tt.is_empty() {
        bail!("corrupt bzip2 data (BWT origin pointer out of range)");
    }
    Ok((tt.len(), counts, orig_ptr))
}

/// Inverts the BWT and the initial run-length pass of one block,
/// appending the original bytes to `out` and returning their CRC.
fn unbwt_and_unrle(
    tt: &mut [u32],
    counts: &[usize; 256],
    orig_ptr: usize,
    out: &mut Vec<u8>,
) -> u32 {
    let n = tt.len();
    if n == 0 {
        return 0;
    }
    let mut starts = [0usize; 256];
    let mut sum = 0usize;
    for (slot, count) in starts.iter_mut().zip(counts) {
        *slot = sum;
        sum += count;
    }
    for i in 0..n {
        let byte = (tt[i] & 0xFF) as usize;
        let at = starts[byte];
        starts[byte] += 1;
        tt[at] |= (i as u32) << 8;
    }
    let table = crc_table();
    let mut crc = 0xFFFF_FFFFu32;
    let mut emit = |byte: u8, out: &mut Vec<u8>| {
        crc = (crc << 8) ^ table[((crc >> 24) as u8 ^ byte) as usize];
        out.push(byte);
    };
    let mut pos = (tt[orig_ptr] >> 8) as usize;
    let mut prev: Option<u8> = None;
    let mut run = 0u32;
    for _ in 0..n {
        let entry = tt[pos];
        let byte = (entry & 0xFF) as u8;
        pos = (entry >> 8) as usize;
        if run == 4 {
            for _ in 0..byte {
                emit(prev.unwrap_or(0), out);
            }
            run = 0;
            prev = None;
            continue;
        }
        if prev == Some(byte) {
            run += 1;
        } else {
            run = 1;
            prev = Some(byte);
        }
        emit(byte, out);
    }
    !crc
}

/// Decompresses every bzip2 stream in `input` into `out`.
pub(crate) fn bzip2_decompress_to<R: std::io::Read>(
    input: R,
    out: &mut dyn std::io::Write,
) -> Result<()> {
    let mut bits = Bits::new(std::io::BufReader::new(input));
    let mut tt: Vec<u32> = Vec::new();
    let mut block_out: Vec<u8> = Vec::new();
    let mut first_stream = true;
    loop {
        if !first_stream && bits.at_end()? {
            return Ok(());
        }
        first_stream = false;
        if bits.read(8)? != u32::from(b'B')
            || bits.read(8)? != u32::from(b'Z')
            || bits.read(8)? != u32::from(b'h')
        {
            bail!("not a bzip2 stream (missing the BZh header)");
        }
        let level = bits.read(8)?;
        if !(u32::from(b'1')..=u32::from(b'9')).contains(&level) {
            bail!("corrupt bzip2 header (invalid block size)");
        }
        let block_max = (level - u32::from(b'0')) as usize * 100_000;
        let mut combined = 0u32;
        loop {
            let magic = bits.read48()?;
            if magic == END_MAGIC {
                let stored = bits.read(32)?;
                if stored != combined {
                    bail!("bzip2 stream CRC mismatch (the data is corrupt)");
                }
                bits.align();
                break;
            }
            if magic != BLOCK_MAGIC {
                bail!("corrupt bzip2 data (bad block header)");
            }
            let stored_crc = bits.read(32)?;
            let (_, counts, orig_ptr) = read_block(&mut bits, block_max, &mut tt)?;
            block_out.clear();
            let crc = unbwt_and_unrle(&mut tt, &counts, orig_ptr, &mut block_out);
            if crc != stored_crc {
                bail!("bzip2 block CRC mismatch (the data is corrupt)");
            }
            combined = combined.rotate_left(1) ^ crc;
            out.write_all(&block_out)?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn decode(data: &[u8]) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        bzip2_decompress_to(data, &mut out)?;
        Ok(out)
    }

    /// `bz2.compress(b"hello world\n" * 3)` from CPython.
    const HELLO: &[u8] = &[
        0x42, 0x5a, 0x68, 0x39, 0x31, 0x41, 0x59, 0x26, 0x53, 0x59, 0xa3, 0x54, 0x56, 0x92, 0x00,
        0x00, 0x07, 0x51, 0x80, 0x00, 0x10, 0x40, 0x00, 0x06, 0x44, 0x90, 0x80, 0x20, 0x00, 0x22,
        0xbf, 0xd5, 0x43, 0x4f, 0x44, 0x20, 0xc9, 0x88, 0xe2, 0x22, 0x29, 0x6b, 0x56, 0x98, 0x8c,
        0x7c, 0x5d, 0xc9, 0x14, 0xe1, 0x42, 0x42, 0x8d, 0x51, 0x5a, 0x48,
    ];

    #[test]
    fn decodes_a_known_stream() {
        assert_eq!(
            decode(HELLO).unwrap(),
            b"hello world\nhello world\nhello world\n"
        );
    }

    #[test]
    fn decodes_concatenated_streams() {
        let doubled = [HELLO, HELLO].concat();
        let expected = b"hello world\nhello world\nhello world\n".repeat(2);
        assert_eq!(decode(&doubled).unwrap(), expected);
    }

    #[test]
    fn corruption_is_an_error_not_a_panic() {
        for i in 0..HELLO.len() * 8 {
            let mut data = HELLO.to_vec();
            data[i / 8] ^= 1 << (i % 8);
            let _ = decode(&data);
        }
        for cut in 0..HELLO.len() {
            assert!(decode(&HELLO[..cut]).is_err(), "cut at {cut}");
        }
        assert!(decode(b"BZh0").is_err());
        assert!(decode(b"not bzip2").is_err());
    }
}
